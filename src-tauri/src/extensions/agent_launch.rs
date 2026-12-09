//! Preparing extension agents for launch (extensions plan §3.3; deltas D16,
//! D70): the root crate's `PreparedAgentLaunch`, injected into `codeg-acp`
//! through `ext_bridge` (`codeg-acp/acp/ext_agent.rs` calls it and spawns
//! the command inside the gate).
//!
//! Owner after wave 0: P3 (with `codeg-acp/acp/{ext_agent,agent_process,
//! binary_cache}.rs`). It lives in the root crate next to the other trait
//! implementations; it needs only the gate and the extensions layout.
//!
//! Only the entry prepared for the declaration ever runs: nothing here looks
//! at `PATH` for the agent, at npm's global prefix, at a system install of
//! the agent's CLI or at another cached version.
//!
//! - `npx`: the exact version installed (no install scripts, D16) into
//!   `agents/<ext_id>/<agent_id>/<key>/` (key from `layout::npx_prefix_key`),
//!   staged then renamed; on reuse `package.json`'s name and version are
//!   checked; runs the package's `bin` entry — a JavaScript entry through the
//!   absolute node path with the shebang's options (only `env node`,
//!   `env -S VAR=… node`, `<path>/node`; quotes, `\`, `$`, `#` refused), a
//!   native one by its absolute path.
//! - `uvx`: the exact version installed with `uv tool install` into its own
//!   directory (key from `layout::uvx_prefix_key`), no warm-up run; its
//!   console script runs by absolute path.
//! - `binary`: downloaded, checked against the declared sha256 before it is
//!   unpacked, unpacked under `agents/<ext_id>/<agent_id>/<sha256>/files/`
//!   with a record of the archive and tree hashes (`prepared.json`); a cache
//!   hit is checked against the record and the tree hash again (D70).
//! - `bundled`: the artifact inside the revision.
//!
//! Each prepared directory is prepared under a per-key lock. The whole
//! preparation is an in-flight item of the entry's activation
//! (`InFlightKind::AgentProcess`), and so is every npm or uv process it
//! starts (through `spawn_owned`, in the gate's effect): revoking the
//! activation ends them, and the preparation fails with
//! [`AgentLaunchError::Revoked`] instead of handing out a command.

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::ffi::OsString;
use std::future::Future;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use async_trait::async_trait;
use codeg_extension::agents::{
    AgentLaunchCommand, AgentLaunchError, ExtensionAgentEntry, ExtensionAgentId,
    PreparedAgentLaunch,
};
use codeg_extension::atomic;
use codeg_extension::gate::{CommitError, InFlightGuard, InFlightKind, RevocationGate};
use codeg_extension::layout::{self, ExtensionsLayout};
use codeg_extension::manifest::{
    AgentDistribution, BinaryArtifact, BundledDistribution, Manifest, NpxDistribution, RuntimeSpec,
    UvxDistribution, VersionRange,
};
use codeg_extension::platform_key::PlatformKey;
use codeg_extension::tree_hash;
use codeg_extension::unpack::{self, UnpackOptions};
use codeg_extension::{ActivationRef, ExtError};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::extensions::runtime::process::{find_node, NodeRuntime};

/// The Node.js an npx or bundled-script agent needs when the extension
/// declares no `runtime.node` range (plan §5).
const DEFAULT_NODE_RANGE: &str = ">=20";

/// `format` of the records written next to prepared files.
const RECORD_FORMAT: u32 = 1;

/// The record of a prepared binary or uvx directory, inside it.
const PREPARED_RECORD: &str = "prepared.json";

/// Where a binary archive is unpacked, inside its cache directory (the tree
/// hash covers exactly this directory).
const BINARY_FILES_DIR: &str = "files";

/// How long an npm or uv process gets between the polite stop and the kill.
const TOOL_GRACE: Duration = Duration::from_secs(2);

/// How much of an npm or uv process's output is kept for the error message.
const OUTPUT_TAIL_BYTES: usize = 16 * 1024;

/// How much of a `bin` entry is read to tell a script from a native file.
const ENTRY_HEAD_BYTES: u64 = 1024;

const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Same as the agent installs in `codeg-acp/commands/acp.rs`: Node ≥ 24's
/// own `fetch` honors the proxy variables only with it.
const NODE_ENV_PROXY_VAR: &str = "NODE_USE_ENV_PROXY";

/// What the launcher talks to. Only tests change it (a local fake registry,
/// a private npm cache, no proxy for `127.0.0.1`).
#[derive(Debug, Clone)]
struct LaunchSettings {
    /// `--registry` for npm: always the official one, like every other agent
    /// install (mirrors lag behind pinned versions).
    npm_registry: String,
    /// `--cache` for npm; `None`: npm's own.
    npm_cache: Option<PathBuf>,
    /// Bypass the proxy for downloads and npm (tests against `127.0.0.1`).
    direct: bool,
}

impl Default for LaunchSettings {
    fn default() -> Self {
        Self {
            npm_registry: crate::commands::acp::NPM_OFFICIAL_REGISTRY.to_owned(),
            npm_cache: None,
            direct: false,
        }
    }
}

/// The extension agent launcher. One per host.
pub struct AgentLauncher {
    gate: Arc<RevocationGate>,
    layout: ExtensionsLayout,
    settings: LaunchSettings,
    /// One lock per prepared directory, so two preparations of the same key
    /// in this process never install over each other (D70). Entries whose
    /// lock nobody holds any more are dropped on the next lookup.
    locks: Mutex<HashMap<PathBuf, Weak<tokio::sync::Mutex<()>>>>,
}

impl AgentLauncher {
    /// A launcher preparing under `layout`'s `agents/` directory.
    pub fn new(gate: Arc<RevocationGate>, layout: ExtensionsLayout) -> Arc<Self> {
        Self::with_settings(gate, layout, LaunchSettings::default())
    }

    fn with_settings(
        gate: Arc<RevocationGate>,
        layout: ExtensionsLayout,
        settings: LaunchSettings,
    ) -> Arc<Self> {
        Arc::new(Self {
            gate,
            layout,
            settings,
            locks: Mutex::new(HashMap::new()),
        })
    }
}

#[async_trait]
impl PreparedAgentLaunch for AgentLauncher {
    async fn prepare(
        &self,
        entry: &ExtensionAgentEntry,
        cancel: CancellationToken,
    ) -> Result<AgentLaunchCommand, AgentLaunchError> {
        let Some(declared) = entry.manifest.agent(entry.id.agent()) else {
            return Err(unsupported_entry(
                &entry.id,
                "its extension's manifest does not declare it",
            ));
        };
        // The preparation itself is in flight under the activation: a
        // revocation cancels it (and its drain waits for it to stop).
        let (_, preparing) = self
            .gate
            .commit(
                std::slice::from_ref(&entry.activation),
                InFlightKind::AgentProcess,
                |_| Ok::<(), Infallible>(()),
            )
            .map_err(|_| AgentLaunchError::Revoked {
                agent: entry.id.clone(),
            })?
            .into_parts();
        let stop = Stop::new(entry.id.clone(), cancel, preparing.cancellation().clone());
        let prepared = match &declared.distribution {
            AgentDistribution::Npx(npx) => self.prepare_npx(entry, npx, &stop).await,
            AgentDistribution::Uvx(uvx) => self.prepare_uvx(entry, uvx, &stop).await,
            AgentDistribution::Binary(artifacts) => {
                self.prepare_binary(entry, artifacts, &stop).await
            }
            AgentDistribution::Bundled(bundled) => {
                self.prepare_bundled(entry, bundled, &stop).await
            }
        };
        // Revoked or cancelled while the work ran: that is the answer, even
        // when the work itself finished (it is never started).
        stop.check()?;
        let prepared = prepared?;
        check_runs_as_named(&entry.id, &prepared)?;
        if !self.gate.is_valid(&entry.activation) {
            return Err(AgentLaunchError::Revoked {
                agent: entry.id.clone(),
            });
        }
        drop(preparing);
        Ok(AgentLaunchCommand {
            agent: entry.id.clone(),
            activation: entry.activation.clone(),
            program: prepared.program,
            args: prepared.args,
            env: prepared.env,
        })
    }
}

/// What one distribution prepared.
struct Prepared {
    program: PathBuf,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    /// `program` is the node [`find_node`] found (a JavaScript entry): it
    /// passed the rules every Node launch of an extension shares (a
    /// `node.cmd` included, E2E-E W-2), not the stricter ones for an entry
    /// the package or a download supplies.
    found_node: bool,
}

/// Refuses a prepared command Windows would not start as named
/// ([`runs_literally`]). The node [`find_node`] found is checked by
/// `find_node` itself, with the same rules as the extension's process and
/// its MCP servers: a `node.cmd` runs there as it does for them.
fn check_runs_as_named(
    agent: &ExtensionAgentId,
    prepared: &Prepared,
) -> Result<(), AgentLaunchError> {
    if prepared.found_node || runs_literally(&prepared.program) {
        return Ok(());
    }
    Err(unsupported_entry(
        agent,
        format!(
            "Windows would not start its executable {} as named (a batch \
             file, or one with a sibling `.exe` started in its place)",
            prepared.program.display()
        ),
    ))
}

impl AgentLauncher {
    // ── bundled ─────────────────────────────────────────────────────────

    async fn prepare_bundled(
        &self,
        entry: &ExtensionAgentEntry,
        bundled: &BundledDistribution,
        stop: &Stop,
    ) -> Result<Prepared, AgentLaunchError> {
        let agent = &entry.id;
        if let Some(script) = &bundled.node {
            let node = self.node(entry, stop).await?;
            let path = script.to_path(&entry.package_dir);
            if !path.is_file() {
                return Err(unsupported_entry(
                    agent,
                    format!("its script `{}` is not in the package", script.as_str()),
                ));
            }
            let mut args = vec![path_arg(agent, &path)?];
            args.extend(bundled.args.iter().cloned());
            return Ok(Prepared {
                program: node.path,
                args,
                env: bundled.env.clone(),
                found_node: true,
            });
        }
        let Some(file) = PlatformKey::current().and_then(|platform| bundled.binary.get(&platform))
        else {
            return Err(unsupported_platform(agent));
        };
        let path = file.to_path(&entry.package_dir);
        if !path.is_file() {
            return Err(unsupported_entry(
                agent,
                format!("its executable `{}` is not in the package", file.as_str()),
            ));
        }
        Ok(Prepared {
            program: path,
            args: bundled.args.clone(),
            env: bundled.env.clone(),
            found_node: false,
        })
    }

    // ── npx ─────────────────────────────────────────────────────────────

    async fn prepare_npx(
        &self,
        entry: &ExtensionAgentEntry,
        npx: &NpxDistribution,
        stop: &Stop,
    ) -> Result<Prepared, AgentLaunchError> {
        let agent = &entry.id;
        let (name, version) = match (npx.name_and_version(), npx.exact_version()) {
            (Some(parts), Some(_)) => parts,
            _ => {
                return Err(unsupported_entry(
                    agent,
                    format!(
                        "`{}` does not name an exact version (`<package>@<x.y.z>`)",
                        npx.package
                    ),
                ))
            }
        };
        // npm runs on it, and so does a JavaScript entry.
        let node = self.node(entry, stop).await?;
        let key = layout::npx_prefix_key(name, version, npx.cmd.as_deref());
        let prefix = self
            .layout
            .agent_prefix_dir(agent.extension(), agent.agent(), &key);
        let Some(package_dir) = npm_package_dir(&prefix, name) else {
            return Err(unsupported_entry(
                agent,
                format!("`{name}` is not an npm package name"),
            ));
        };
        let held = Arc::new(self.lock_key(&prefix, stop).await?);
        let installed =
            package_json(&package_dir).is_some_and(|json| package_is(&json, name, version));
        if !installed {
            // Missing, half there, or not the declared package: prepared
            // again from scratch.
            self.discard(&prefix).map_err(|error| {
                install_failed(
                    agent,
                    format!(
                        "removing the stale prefix {} failed: {error}",
                        prefix.display()
                    ),
                )
            })?;
            self.install_npm(entry, stop, &node, (name, version), &prefix, &held)
                .await?;
        }
        let Some(json) = package_json(&package_dir) else {
            return Err(install_failed(
                agent,
                format!("{} has no readable package.json", package_dir.display()),
            ));
        };
        let bin = bin_entry(&json, name, npx.cmd.as_deref())
            .map_err(|reason| unsupported_entry(agent, reason))?;
        let Some(script) = join_relative(&package_dir, &bin) else {
            return Err(unsupported_entry(
                agent,
                format!("its `bin` entry `{bin}` is not a path inside the package"),
            ));
        };
        let head = read_head(&script).map_err(|error| {
            unsupported_entry(
                agent,
                format!(
                    "its `bin` entry {} cannot be read: {error}",
                    script.display()
                ),
            )
        })?;
        match classify_entry(&head) {
            Ok(EntryKind::Node(shebang)) => {
                let mut args = shebang.node_args;
                // Ends node's options: nothing in them can take the script
                // as its value, and the script is the program.
                args.push("--".to_owned());
                args.push(path_arg(agent, &script)?);
                args.extend(npx.args.iter().cloned());
                // The shebang's variables first; what the declaration sets
                // explicitly wins.
                let mut env = shebang.env;
                env.extend(npx.env.iter().map(|(k, v)| (k.clone(), v.clone())));
                Ok(Prepared {
                    program: node.path,
                    args,
                    env,
                    found_node: true,
                })
            }
            Ok(EntryKind::Native) => Ok(Prepared {
                program: script,
                args: npx.args.clone(),
                env: npx.env.clone(),
                found_node: false,
            }),
            Err(reason) => Err(unsupported_shebang(agent, reason)),
        }
    }

    /// Installs `name@version` into a fresh staging prefix with npm, checks
    /// what landed, and renames it to `prefix`.
    ///
    /// `held` is the prefix's lock: npm keeps it (with the staging directory)
    /// until it has been reaped, even when this future is dropped.
    async fn install_npm(
        &self,
        entry: &ExtensionAgentEntry,
        stop: &Stop,
        node: &NodeRuntime,
        (name, version): (&str, &str),
        prefix: &Path,
        held: &Arc<tokio::sync::OwnedMutexGuard<()>>,
    ) -> Result<(), AgentLaunchError> {
        let agent = &entry.id;
        let spec = format!("{name}@{version}");
        let Some(mut command) = npm_command(&node.path) else {
            return Err(install_failed(
                agent,
                format!(
                    "npm was not found next to Node.js at {}",
                    node.path.display()
                ),
            ));
        };
        let staging = Arc::new(Staging::create(&self.layout).map_err(|error| {
            install_failed(
                agent,
                format!("creating a staging directory failed: {error}"),
            )
        })?);
        command
            .args(npm_install_args(&spec, staging.path(), &self.settings))
            .current_dir(staging.path());
        if self.settings.direct {
            command.env("NO_PROXY", "127.0.0.1,localhost");
            command.env("no_proxy", "127.0.0.1,localhost");
        }
        tracing::info!(
            target: "codeg_lib::extensions::agents",
            "[extensions] installing {spec} for extension agent {agent}"
        );
        let output = self
            .run_tool(
                entry,
                stop,
                "npm",
                command,
                vec![keep_alive(held), keep_alive(&staging)],
            )
            .await?;
        if !output.status.success() {
            return Err(install_failed(
                agent,
                format!(
                    "`npm install {spec}` failed ({}): {}",
                    output.status,
                    output.message()
                ),
            ));
        }
        let staged = npm_package_dir(staging.path(), name).and_then(|dir| package_json(&dir));
        if !staged.is_some_and(|json| package_is(&json, name, version)) {
            return Err(install_failed(agent, format!("npm did not install {spec}")));
        }
        if let Some(parent) = prefix.parent() {
            atomic::create_dir_all_durable(parent).map_err(|error| {
                install_failed(
                    agent,
                    format!("creating {} failed: {error}", parent.display()),
                )
            })?;
        }
        match atomic::move_dir(staging.path(), prefix) {
            Ok(()) => Ok(()),
            // Another Codeg process prepared the same key meanwhile.
            Err(_)
                if npm_package_dir(prefix, name)
                    .and_then(|dir| package_json(&dir))
                    .is_some_and(|json| package_is(&json, name, version)) =>
            {
                Ok(())
            }
            Err(error) => Err(install_failed(
                agent,
                format!(
                    "moving the install into {} failed: {error}",
                    prefix.display()
                ),
            )),
        }
    }

    // ── uvx ─────────────────────────────────────────────────────────────

    async fn prepare_uvx(
        &self,
        entry: &ExtensionAgentEntry,
        uvx: &UvxDistribution,
        stop: &Stop,
    ) -> Result<Prepared, AgentLaunchError> {
        let agent = &entry.id;
        let Some((name, version)) = uvx.name_and_version() else {
            return Err(unsupported_entry(
                agent,
                format!(
                    "`{}` does not name an exact version (`<package>==<version>`)",
                    uvx.package
                ),
            ));
        };
        let bare_name = name.split('[').next().unwrap_or(name);
        // Never an option to uv: the contract allows a leading `-`.
        if !bare_name
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric())
        {
            return Err(unsupported_entry(
                agent,
                format!("`{}` is not a Python package name", uvx.package),
            ));
        }
        let cmd = uvx.cmd.as_deref().unwrap_or(bare_name);
        if !is_plain_name(cmd) {
            return Err(unsupported_entry(
                agent,
                format!("`{cmd}` is not a console script name"),
            ));
        }
        let key = layout::uvx_prefix_key(name, version, uvx.cmd.as_deref());
        let prefix = self
            .layout
            .agent_prefix_dir(agent.extension(), agent.agent(), &key);
        let program = uv_entry_path(&prefix, cmd);
        let held = Arc::new(self.lock_key(&prefix, stop).await?);
        let reusable = read_record::<UvxRecord>(&prefix).is_some_and(|record| {
            record.format == RECORD_FORMAT && record.package == uvx.package && record.cmd == cmd
        }) && program.is_file();
        if !reusable {
            self.discard(&prefix).map_err(|error| {
                install_failed(
                    agent,
                    format!(
                        "removing the stale prefix {} failed: {error}",
                        prefix.display()
                    ),
                )
            })?;
            // uv's tool environments hold absolute paths, so they cannot be
            // staged elsewhere and renamed: they are installed in place, and
            // the record written last is what makes the directory count.
            let installed = self.install_uvx(entry, stop, uvx, &prefix, &held).await;
            let installed = installed.and_then(|()| {
                if program.is_file() {
                    Ok(())
                } else {
                    Err(install_failed(
                        agent,
                        format!(
                            "uv installed {} without a `{cmd}` console script",
                            uvx.package
                        ),
                    ))
                }
            });
            let recorded = installed.and_then(|()| {
                atomic::write_json(
                    &prefix.join(PREPARED_RECORD),
                    &UvxRecord {
                        format: RECORD_FORMAT,
                        package: uvx.package.clone(),
                        cmd: cmd.to_owned(),
                    },
                )
                .map_err(|error| {
                    install_failed(agent, format!("writing the install record failed: {error}"))
                })
            });
            if let Err(error) = recorded {
                let _ = self.discard(&prefix);
                return Err(error);
            }
        }
        Ok(Prepared {
            program,
            args: uvx.args.clone(),
            env: uvx.env.clone(),
            found_node: false,
        })
    }

    /// `held` is the prefix's lock: uv keeps it until it has been reaped,
    /// even when this future is dropped, so a retry never clears the prefix
    /// under it.
    async fn install_uvx(
        &self,
        entry: &ExtensionAgentEntry,
        stop: &Stop,
        uvx: &UvxDistribution,
        prefix: &Path,
        held: &Arc<tokio::sync::OwnedMutexGuard<()>>,
    ) -> Result<(), AgentLaunchError> {
        let agent = &entry.id;
        // uv is a tool here, not the agent: finding it the usual way is fine.
        let Some(uv) = crate::commands::acp::resolve_uvx_command().and_then(|uvx| uv_beside(&uvx))
        else {
            return Err(install_failed(
                agent,
                "uv was not found; install uv (https://docs.astral.sh/uv/) to run this agent",
            ));
        };
        atomic::create_dir_all_durable(prefix).map_err(|error| {
            install_failed(
                agent,
                format!("creating {} failed: {error}", prefix.display()),
            )
        })?;
        let mut command = crate::process::tokio_command(&uv);
        command
            .args(uv_install_args(&uvx.package))
            .env("UV_TOOL_DIR", prefix.join("tools"))
            .env("UV_TOOL_BIN_DIR", prefix.join("bin"))
            .current_dir(prefix);
        tracing::info!(
            target: "codeg_lib::extensions::agents",
            "[extensions] installing {} for extension agent {agent}",
            uvx.package
        );
        let output = self
            .run_tool(entry, stop, "uv", command, vec![keep_alive(held)])
            .await?;
        if output.status.success() {
            Ok(())
        } else {
            Err(install_failed(
                agent,
                format!(
                    "`uv tool install {}` failed ({}): {}",
                    uvx.package,
                    output.status,
                    output.message()
                ),
            ))
        }
    }

    // ── binary ──────────────────────────────────────────────────────────

    async fn prepare_binary(
        &self,
        entry: &ExtensionAgentEntry,
        artifacts: &BTreeMap<PlatformKey, BinaryArtifact>,
        stop: &Stop,
    ) -> Result<Prepared, AgentLaunchError> {
        let agent = &entry.id;
        let Some(artifact) = PlatformKey::current().and_then(|platform| artifacts.get(&platform))
        else {
            return Err(unsupported_platform(agent));
        };
        let sha256 = artifact.sha256.trim().to_ascii_lowercase();
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(unsupported_entry(
                agent,
                "its sha256 is not 64 hexadecimal digits",
            ));
        }
        let dir = self
            .layout
            .agent_prefix_dir(agent.extension(), agent.agent(), &sha256);
        let Some(program) = join_relative(&dir.join(BINARY_FILES_DIR), &artifact.cmd) else {
            return Err(unsupported_entry(
                agent,
                format!(
                    "its command `{}` is not a path inside the archive",
                    artifact.cmd
                ),
            ));
        };
        let _held = self.lock_key(&dir, stop).await?;
        // A hit is checked too: the record must name this archive and the
        // files must still hash to what was unpacked.
        let cached = {
            let (dir, sha256, cmd) = (dir.clone(), sha256.clone(), artifact.cmd.clone());
            blocking(move || binary_cache_holds(&dir, &sha256, &cmd))
                .await
                .unwrap_or(false)
        };
        if !(cached && program.is_file()) {
            self.discard(&dir).map_err(|error| {
                install_failed(
                    agent,
                    format!("removing the stale cache {} failed: {error}", dir.display()),
                )
            })?;
            self.install_binary(entry, stop, artifact, &sha256, &dir)
                .await?;
        }
        Ok(Prepared {
            program,
            args: artifact.args.clone(),
            env: artifact.env.clone(),
            found_node: false,
        })
    }

    /// Downloads the archive, checks its sha256, unpacks it, writes the
    /// record, and renames the staged directory to `dir`.
    async fn install_binary(
        &self,
        entry: &ExtensionAgentEntry,
        stop: &Stop,
        artifact: &BinaryArtifact,
        sha256: &str,
        dir: &Path,
    ) -> Result<(), AgentLaunchError> {
        let agent = &entry.id;
        let staging = Staging::create(&self.layout).map_err(|error| {
            install_failed(
                agent,
                format!("creating a staging directory failed: {error}"),
            )
        })?;
        let archive = staging.path().join("archive.download");
        tracing::info!(
            target: "codeg_lib::extensions::agents",
            "[extensions] downloading {} for extension agent {agent}",
            artifact.archive
        );
        let actual = stop
            .guard(self.download(&artifact.archive, &archive, agent))
            .await?;
        if actual != sha256 {
            return Err(AgentLaunchError::Integrity {
                agent: agent.clone(),
                expected: sha256.to_owned(),
                actual,
            });
        }
        let files = staging.path().join(BINARY_FILES_DIR);
        let Some(entry_path) = join_relative(&files, &artifact.cmd) else {
            return Err(unsupported_entry(
                agent,
                format!(
                    "its command `{}` is not a path inside the archive",
                    artifact.cmd
                ),
            ));
        };
        let record_path = staging.path().join(PREPARED_RECORD);
        let record = BinaryRecord {
            format: RECORD_FORMAT,
            archive_sha256: sha256.to_owned(),
            tree_sha256: String::new(),
            cmd: artifact.cmd.clone(),
        };
        let cancel = stop.either.clone();
        let unpacked = blocking(move || -> Result<(), String> {
            std::fs::create_dir_all(&files)
                .map_err(|error| format!("creating {} failed: {error}", files.display()))?;
            let options = UnpackOptions {
                cancel: Some(cancel),
                ..UnpackOptions::default()
            };
            unpack::unpack_archive_file(&archive, &files, &options)
                .map_err(|error| format!("unpacking the archive failed: {error}"))?;
            std::fs::remove_file(&archive)
                .map_err(|error| format!("removing the archive failed: {error}"))?;
            if !entry_path.is_file() {
                return Err(format!("the archive has no `{}`", record.cmd));
            }
            unpack::ensure_executable(&entry_path).map_err(|error| {
                format!("making {} executable failed: {error}", entry_path.display())
            })?;
            let tree = tree_hash::hash_tree(&files)
                .map_err(|error| format!("hashing the unpacked files failed: {error}"))?;
            let record = BinaryRecord {
                tree_sha256: tree.as_str().to_owned(),
                ..record
            };
            atomic::write_json(&record_path, &record)
                .map_err(|error| format!("writing the cache record failed: {error}"))
        })
        .await;
        stop.check()?;
        match unpacked {
            Some(Ok(())) => {}
            Some(Err(message)) => {
                return Err(AgentLaunchError::Download {
                    agent: agent.clone(),
                    message,
                })
            }
            None => {
                return Err(AgentLaunchError::Download {
                    agent: agent.clone(),
                    message: "unpacking the archive was interrupted".to_owned(),
                })
            }
        }
        if let Some(parent) = dir.parent() {
            atomic::create_dir_all_durable(parent).map_err(|error| {
                install_failed(
                    agent,
                    format!("creating {} failed: {error}", parent.display()),
                )
            })?;
        }
        if let Err(error) = atomic::move_dir(staging.path(), dir) {
            // Another Codeg process prepared the same archive meanwhile.
            let landed = {
                let (dir, sha256, cmd) =
                    (dir.to_path_buf(), sha256.to_owned(), artifact.cmd.clone());
                blocking(move || binary_cache_holds(&dir, &sha256, &cmd))
                    .await
                    .unwrap_or(false)
            };
            if !landed {
                return Err(install_failed(
                    agent,
                    format!("moving the download into {} failed: {error}", dir.display()),
                ));
            }
        }
        Ok(())
    }

    /// Streams `url` into `dest` and returns the lowercase hex sha256 of the
    /// bytes. No content decoding: the digest is of the bytes the server
    /// sent, which is what the declaration pins.
    async fn download(
        &self,
        url: &str,
        dest: &Path,
        agent: &ExtensionAgentId,
    ) -> Result<String, AgentLaunchError> {
        use sha2::{Digest as _, Sha256};
        use std::io::Write as _;

        let failed = |message: String| AgentLaunchError::Download {
            agent: agent.clone(),
            message,
        };
        let mut builder = reqwest::Client::builder()
            .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
            .user_agent(concat!("codeg/", env!("CARGO_PKG_VERSION")))
            .no_gzip()
            .no_brotli();
        if self.settings.direct {
            builder = builder.no_proxy();
        }
        let client = builder
            .build()
            .map_err(|error| failed(format!("creating the HTTP client failed: {error}")))?;
        let mut response = client
            .get(url)
            .send()
            .await
            .map_err(|error| failed(format!("requesting {url} failed: {error}")))?;
        if !response.status().is_success() {
            return Err(failed(format!("HTTP {} for {url}", response.status())));
        }
        let mut file = std::fs::File::create(dest)
            .map_err(|error| failed(format!("creating {} failed: {error}", dest.display())))?;
        let mut hasher = Sha256::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| failed(format!("reading {url} failed: {error}")))?
        {
            hasher.update(&chunk);
            file.write_all(&chunk)
                .map_err(|error| failed(format!("writing {} failed: {error}", dest.display())))?;
        }
        file.sync_all()
            .map_err(|error| failed(format!("writing {} failed: {error}", dest.display())))?;
        Ok(tree_hash::hex_lower(hasher.finalize().as_slice()))
    }

    // ── shared ──────────────────────────────────────────────────────────

    /// The Node.js for `entry`: the extension's `runtime.node` range, or
    /// ≥ 20; one absolute path, also used to start the agent.
    async fn node(
        &self,
        entry: &ExtensionAgentEntry,
        stop: &Stop,
    ) -> Result<NodeRuntime, AgentLaunchError> {
        let required = node_range(&entry.manifest)?;
        stop.guard(async {
            find_node(&required)
                .await
                .map_err(|error| AgentLaunchError::Ext(error.into()))
        })
        .await
    }

    /// Waits for the lock of the prepared directory `dir` (held for the
    /// whole check-and-install, across awaits: hence a Tokio mutex).
    async fn lock_key(
        &self,
        dir: &Path,
        stop: &Stop,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>, AgentLaunchError> {
        let lock = self.key_lock(dir);
        stop.guard(async move { Ok(lock.lock_owned().await) }).await
    }

    fn key_lock(&self, dir: &Path) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(dir).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(dir.to_path_buf(), Arc::downgrade(&lock));
        lock
    }

    /// Moves `dir` out of sight and deletes it; a missing one is fine.
    fn discard(&self, dir: &Path) -> std::io::Result<()> {
        atomic::discard_dir(dir, &self.layout.trash_dir())
    }

    /// Runs an npm or uv process for `entry` (see [`run_committed`]).
    async fn run_tool(
        &self,
        entry: &ExtensionAgentEntry,
        stop: &Stop,
        tool: &'static str,
        command: tokio::process::Command,
        keep: KeepAlive,
    ) -> Result<ToolOutput, AgentLaunchError> {
        run_committed(&self.gate, &entry.activation, stop, tool, command, keep).await
    }
}

/// Starts `command` inside the gate, committed against `activation`
/// (`InFlightKind::AgentProcess`) and owned as a process group or Job
/// (`spawn_owned`), and waits for it. A revocation of the activation, or the
/// caller's cancellation, ends the whole tree (polite stop, then the kill
/// [`TOOL_GRACE`] later) and fails with `Revoked` or `Cancelled`; the
/// in-flight item ends only once the process has.
///
/// The child and its in-flight item belong to a task of their own
/// ([`supervise_tool`]): if this future is dropped (the connection's
/// handshake gave up), that task still ends the tree and reaps it before the
/// item ends, so nothing the tool started outlives a revocation's drain.
/// `keep` (the prefix lock, a staging directory) goes with it and is
/// released only after that.
async fn run_committed(
    gate: &RevocationGate,
    activation: &ActivationRef,
    stop: &Stop,
    tool: &'static str,
    command: tokio::process::Command,
    keep: KeepAlive,
) -> Result<ToolOutput, AgentLaunchError> {
    stop.check()?;
    let committed = gate
        .commit(
            std::slice::from_ref(activation),
            InFlightKind::AgentProcess,
            move |_| crate::process_tree::spawn_owned(command),
        )
        .map_err(|error| match error {
            CommitError::Revoked { .. } => AgentLaunchError::Revoked {
                agent: stop.agent.clone(),
            },
            CommitError::Effect(error) => {
                install_failed(&stop.agent, format!("starting {tool} failed: {error}"))
            }
        })?;
    let (child, guard) = committed.into_parts();
    let abandoned = CancellationToken::new();
    let _abandon_on_drop = abandoned.clone().drop_guard();
    let supervised = tokio::spawn(supervise_tool(
        child,
        guard,
        stop.cancel.clone(),
        abandoned,
        tool,
        stop.agent.clone(),
        keep,
    ));
    let run = supervised
        .await
        .map_err(|error| install_failed(&stop.agent, format!("{tool} was interrupted: {error}")))?;
    match run {
        ToolRun::Exited {
            status,
            stdout,
            stderr,
        } => {
            let status = status.map_err(|error| {
                install_failed(&stop.agent, format!("waiting for {tool} failed: {error}"))
            })?;
            Ok(ToolOutput {
                status,
                stdout,
                stderr,
            })
        }
        ToolRun::Revoked => Err(AgentLaunchError::Revoked {
            agent: stop.agent.clone(),
        }),
        ToolRun::Stopped => Err(stop.error()),
    }
}

/// How a supervised npm or uv run ended.
enum ToolRun {
    /// It exited by itself (or waiting for it failed).
    Exited {
        status: std::io::Result<std::process::ExitStatus>,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    /// The activation was revoked; the tree has been ended.
    Revoked,
    /// The caller cancelled or gave up; the tree has been ended.
    Stopped,
}

/// Owns an npm or uv process and its in-flight item until the process is
/// gone: waits for it, or ends its tree on revocation (`guard`), cancellation
/// (`cancel`) or abandonment (`abandoned`). The item is released last.
async fn supervise_tool(
    mut child: crate::process_tree::OwnedChild,
    guard: InFlightGuard,
    cancel: CancellationToken,
    abandoned: CancellationToken,
    tool: &'static str,
    agent: ExtensionAgentId,
    keep: KeepAlive,
) -> ToolRun {
    // Nothing is ever typed into an installer.
    drop(child.stdin.take());
    let stdout = child.stdout.take().map(|out| tokio::spawn(read_tail(out)));
    let stderr = child.stderr.take().map(|err| tokio::spawn(read_tail(err)));
    let waited = tokio::select! {
        biased;
        _ = guard.cancelled() => None,
        _ = cancel.cancelled() => None,
        _ = abandoned.cancelled() => None,
        status = child.wait() => Some(status),
    };
    let Some(status) = waited else {
        let revoked = guard.is_cancelled();
        if let Err(io) = child.shutdown(TOOL_GRACE).await {
            tracing::warn!(
                target: "codeg_lib::extensions::agents",
                "[extensions] stopping {tool} for extension agent {agent} failed: {io}"
            );
        }
        for reader in [stdout, stderr].into_iter().flatten() {
            reader.abort();
        }
        drop(guard);
        drop(keep);
        return if revoked {
            ToolRun::Revoked
        } else {
            ToolRun::Stopped
        };
    };
    // Whatever the tool left running in its group goes with it, before the
    // pipes are drained (a straggler would hold them open).
    let _ = child.group().kill();
    let stdout = joined(stdout).await;
    let stderr = joined(stderr).await;
    drop(guard);
    drop(keep);
    ToolRun::Exited {
        status,
        stdout,
        stderr,
    }
}

/// What an npm or uv process keeps alive until it has been reaped.
type KeepAlive = Vec<Arc<dyn std::any::Any + Send + Sync>>;

fn keep_alive<T: Send + Sync + 'static>(value: &Arc<T>) -> Arc<dyn std::any::Any + Send + Sync> {
    let kept: Arc<T> = Arc::clone(value);
    kept
}

/// What an npm or uv run left.
struct ToolOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl ToolOutput {
    /// The end of its output, for an error message.
    fn message(&self) -> String {
        let text = String::from_utf8_lossy(&self.stderr);
        let text = if text.trim().is_empty() {
            String::from_utf8_lossy(&self.stdout)
        } else {
            text
        };
        let text = text.trim();
        let mut start = text.len().saturating_sub(2000);
        while !text.is_char_boundary(start) {
            start += 1;
        }
        if text.is_empty() {
            "no output".to_owned()
        } else {
            text[start..].to_owned()
        }
    }
}

async fn read_tail<R>(mut reader: R) -> Vec<u8>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt as _;
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                kept.extend_from_slice(&buf[..read]);
                if kept.len() > OUTPUT_TAIL_BYTES * 2 {
                    let cut = kept.len() - OUTPUT_TAIL_BYTES;
                    kept.drain(..cut);
                }
            }
        }
    }
    if kept.len() > OUTPUT_TAIL_BYTES {
        let cut = kept.len() - OUTPUT_TAIL_BYTES;
        kept.drain(..cut);
    }
    kept
}

async fn joined(reader: Option<tokio::task::JoinHandle<Vec<u8>>>) -> Vec<u8> {
    match reader {
        Some(reader) => reader.await.unwrap_or_default(),
        None => Vec::new(),
    }
}

/// Runs blocking file work off the async threads; `None` when it panicked.
async fn blocking<T, F>(work: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    tokio::task::spawn_blocking(work).await.ok()
}

// ── stopping ───────────────────────────────────────────────────────────

/// Why a preparation must stop: the caller cancelled (`cancel`), or the
/// activation was revoked (`revoked`, the preparation item's token).
/// `either` fires with whichever comes first, for blocking work that takes
/// one token (unpacking); dropping the `Stop` ends the task that links them.
struct Stop {
    agent: ExtensionAgentId,
    cancel: CancellationToken,
    revoked: CancellationToken,
    either: CancellationToken,
}

impl Stop {
    fn new(agent: ExtensionAgentId, cancel: CancellationToken, revoked: CancellationToken) -> Self {
        let either = CancellationToken::new();
        {
            let (cancel, revoked, either) = (cancel.clone(), revoked.clone(), either.clone());
            tokio::spawn(async move {
                tokio::select! {
                    _ = cancel.cancelled() => {}
                    _ = revoked.cancelled() => {}
                    _ = either.cancelled() => {}
                }
                either.cancel();
            });
        }
        Self {
            agent,
            cancel,
            revoked,
            either,
        }
    }

    /// The error for a stop that happened (revocation wins).
    fn error(&self) -> AgentLaunchError {
        if self.revoked.is_cancelled() {
            AgentLaunchError::Revoked {
                agent: self.agent.clone(),
            }
        } else {
            AgentLaunchError::Cancelled
        }
    }

    fn check(&self) -> Result<(), AgentLaunchError> {
        if self.revoked.is_cancelled() || self.cancel.is_cancelled() {
            Err(self.error())
        } else {
            Ok(())
        }
    }

    /// `work`, abandoned (dropped) as soon as a stop happens.
    async fn guard<T, F>(&self, work: F) -> Result<T, AgentLaunchError>
    where
        F: Future<Output = Result<T, AgentLaunchError>>,
    {
        tokio::select! {
            biased;
            _ = self.revoked.cancelled() => Err(AgentLaunchError::Revoked {
                agent: self.agent.clone(),
            }),
            _ = self.cancel.cancelled() => Err(AgentLaunchError::Cancelled),
            result = work => result,
        }
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        self.either.cancel();
    }
}

/// A fresh directory under the extensions root's `.staging/`, removed when
/// dropped unless it was moved away.
struct Staging {
    dir: PathBuf,
}

impl Staging {
    fn create(extensions: &ExtensionsLayout) -> std::io::Result<Self> {
        let dir = extensions.staging_dir(&layout::new_op_id());
        atomic::create_dir_all_durable(&dir)?;
        Ok(Self { dir })
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if let Err(error) = atomic::remove_dir_all_if_exists(&self.dir) {
            tracing::debug!(
                target: "codeg_lib::extensions::agents",
                "[extensions] removing staging directory {}: {error}",
                self.dir.display()
            );
        }
    }
}

// ── records ────────────────────────────────────────────────────────────

/// `prepared.json` of a binary cache directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BinaryRecord {
    format: u32,
    /// The archive's sha256: the declared one it was checked against.
    archive_sha256: String,
    /// The tree hash of `files/` right after unpacking.
    tree_sha256: String,
    /// The declared command, inside `files/`.
    cmd: String,
}

/// `prepared.json` of a uvx prefix, written once `uv tool install` finished.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UvxRecord {
    format: u32,
    package: String,
    cmd: String,
}

fn read_record<T: serde::de::DeserializeOwned>(dir: &Path) -> Option<T> {
    let bytes = atomic::read_if_exists(&dir.join(PREPARED_RECORD))
        .ok()
        .flatten()?;
    serde_json::from_slice(&bytes).ok()
}

/// Whether the binary cache `dir` holds what the archive `sha256` unpacked
/// to: its record names that archive and `cmd`, and `files/` still has the
/// recorded tree hash. Blocking.
fn binary_cache_holds(dir: &Path, sha256: &str, cmd: &str) -> bool {
    let Some(record) = read_record::<BinaryRecord>(dir) else {
        return false;
    };
    if record.format != RECORD_FORMAT || record.archive_sha256 != sha256 || record.cmd != cmd {
        return false;
    }
    tree_hash::hash_tree(&dir.join(BINARY_FILES_DIR))
        .is_ok_and(|tree| tree.as_str() == record.tree_sha256)
}

// ── npm ────────────────────────────────────────────────────────────────

/// The arguments of the prefix install: the exact version, never an
/// install script (D16), npm's official registry and optional dependencies
/// (platform binaries) like every other agent install.
fn npm_install_args(spec: &str, prefix: &Path, settings: &LaunchSettings) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "install".into(),
        "--ignore-scripts".into(),
        "--include=optional".into(),
        "--no-audit".into(),
        "--no-fund".into(),
        "--no-update-notifier".into(),
        format!("--registry={}", settings.npm_registry).into(),
        "--prefix".into(),
        prefix.as_os_str().to_owned(),
    ];
    if let Some(cache) = &settings.npm_cache {
        args.push("--cache".into());
        args.push(cache.as_os_str().to_owned());
    }
    if settings.direct {
        args.push("--noproxy=127.0.0.1,localhost".into());
    }
    args.push(spec.into());
    args
}

/// npm as it belongs to the Node.js at `node`: its `npm-cli.js` run by that
/// node (no shim, no `PATH` lookup), or else the `npm` launcher beside it.
/// `node`'s directory goes first on the child's `PATH`, so anything npm
/// starts by name finds the same node.
fn npm_command(node: &Path) -> Option<tokio::process::Command> {
    let mut command = match npm_cli_script(node) {
        Some(script) => {
            let mut command = crate::process::tokio_command(node);
            command.arg(script);
            command
        }
        None => crate::process::tokio_command(npm_beside(node)?),
    };
    if let Some(dir) = node.parent() {
        let mut paths = vec![dir.to_path_buf()];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        if let Ok(joined) = std::env::join_paths(paths) {
            command.env("PATH", joined);
        }
    }
    if std::env::var_os(NODE_ENV_PROXY_VAR).is_none() {
        command.env(NODE_ENV_PROXY_VAR, "1");
    }
    Some(command)
}

/// `npm-cli.js` of the npm bundled with the Node.js at `node`: next to it on
/// Windows (`node_modules/npm`), under `../lib/node_modules/npm` on Unix;
/// tried for the path as found and for the file it links to.
fn npm_cli_script(node: &Path) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = node.parent().map(Path::to_path_buf).into_iter().collect();
    if let Some(dir) = std::fs::canonicalize(node)
        .ok()
        .and_then(|real| real.parent().map(Path::to_path_buf))
    {
        dirs.push(dir);
    }
    dirs.into_iter().find_map(|dir| {
        let windows = dir.join("node_modules").join("npm");
        let unix = dir.join("..").join("lib").join("node_modules").join("npm");
        [windows, unix]
            .into_iter()
            .map(|npm| npm.join("bin").join("npm-cli.js"))
            .find(|script| script.is_file())
    })
}

/// The `npm` launcher in `node`'s directory (`npm.cmd` on Windows).
fn npm_beside(node: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) { "npm.cmd" } else { "npm" };
    let npm = node.with_file_name(name);
    npm.is_file().then_some(npm)
}

/// `<root>/node_modules/<name>` (a scoped name is two directories), or
/// `None` when `name` is not an npm package name.
fn npm_package_dir(root: &Path, name: &str) -> Option<PathBuf> {
    let segments: Vec<&str> = name.split('/').collect();
    let shaped = match segments.as_slice() {
        [single] => !single.starts_with('@'),
        [scope, _] => scope.starts_with('@'),
        _ => false,
    };
    if !shaped {
        return None;
    }
    if name.len() > 214 {
        return None;
    }
    // An unscoped name starts with a letter or digit (npm refuses `.` and
    // `_`; refusing `-` too keeps `<name>@<version>` from ever reading as an
    // npm option). A scoped name starts with `@`, which no option does; its
    // parts only must not be `.`-led path components.
    let valid = match segments.as_slice() {
        [single] => single
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric()),
        [scope, rest] => scope
            .strip_prefix('@')
            .is_some_and(|scope| !scope.starts_with('.') && !rest.starts_with('.')),
        _ => false,
    };
    if !valid {
        return None;
    }
    let mut dir = root.join("node_modules");
    for segment in segments {
        let bare = segment.strip_prefix('@').unwrap_or(segment);
        if !is_npm_name_part(bare) {
            return None;
        }
        dir.push(segment);
    }
    Some(dir)
}

/// One part of an npm package name (the scope without its `@`, or the
/// name): npm's URL-safe characters, at least one.
fn is_npm_name_part(part: &str) -> bool {
    !part.is_empty()
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

fn package_json(dir: &Path) -> Option<serde_json::Value> {
    let bytes = atomic::read_if_exists(&dir.join("package.json"))
        .ok()
        .flatten()?;
    serde_json::from_slice(&bytes).ok()
}

/// Whether `json` is the package.json of `name` at `version`.
fn package_is(json: &serde_json::Value, name: &str, version: &str) -> bool {
    if json.get("name").and_then(serde_json::Value::as_str) != Some(name) {
        return false;
    }
    let installed = json
        .get("version")
        .and_then(serde_json::Value::as_str)
        .and_then(|v| semver::Version::parse(v).ok());
    match (installed, semver::Version::parse(version).ok()) {
        (Some(installed), Some(declared)) => installed == declared,
        _ => false,
    }
}

/// The `bin` path to run: the one named `cmd`; without `cmd`, the one named
/// like the package (scope dropped), or the only one.
fn bin_entry(json: &serde_json::Value, name: &str, cmd: Option<&str>) -> Result<String, String> {
    let unscoped = name.rsplit('/').next().unwrap_or(name);
    match json.get("bin") {
        Some(serde_json::Value::String(path)) => match cmd {
            Some(cmd) if cmd != unscoped => Err(format!(
                "the package has no `{cmd}` command (its only one is `{unscoped}`)"
            )),
            _ => Ok(path.clone()),
        },
        Some(serde_json::Value::Object(map)) => {
            let picked = match cmd {
                Some(cmd) => map
                    .get(cmd)
                    .ok_or_else(|| format!("the package has no `{cmd}` command in `bin`"))?,
                None => match map.get(unscoped) {
                    Some(path) => path,
                    None if map.len() == 1 => map
                        .values()
                        .next()
                        .ok_or_else(|| "the package's `bin` is empty".to_owned())?,
                    None => {
                        return Err(
                            "the package has several commands in `bin`; name one with `cmd`"
                                .to_owned(),
                        )
                    }
                },
            };
            picked
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| "a `bin` entry of the package is not a path".to_owned())
        }
        _ => Err("the package's package.json has no `bin` entry".to_owned()),
    }
}

// ── entry points ───────────────────────────────────────────────────────

/// How a `bin` entry is started.
#[derive(Debug, PartialEq, Eq)]
enum EntryKind {
    /// A script, run by Codeg's node with these options and variables.
    Node(NodeShebang),
    /// A native executable, run by its absolute path.
    Native,
}

/// What a supported shebang asks of node.
#[derive(Debug, Default, PartialEq, Eq)]
struct NodeShebang {
    /// Options before the script, one per whitespace-separated word.
    node_args: Vec<String>,
    /// `VAR=value` of `env -S`.
    env: BTreeMap<String, String>,
}

/// Tells a script from a native executable by its first bytes. A file with
/// a shebang must name node (see [`parse_node_shebang`]); one without, and
/// without an executable header, is a script for node.
fn classify_entry(head: &[u8]) -> Result<EntryKind, String> {
    if head.starts_with(b"#!") {
        let Some(end) = head.iter().position(|b| *b == b'\n') else {
            // Without its end the line may go on with anything; only a file
            // shorter than what was read is known to be all there.
            if head.len() as u64 >= ENTRY_HEAD_BYTES {
                return Err("its shebang line is too long".to_owned());
            }
            let line = std::str::from_utf8(head)
                .map_err(|_| "its shebang is not UTF-8 text".to_owned())?;
            return parse_node_shebang(line).map(EntryKind::Node);
        };
        let line = &head[..end];
        let line =
            std::str::from_utf8(line).map_err(|_| "its shebang is not UTF-8 text".to_owned())?;
        return parse_node_shebang(line).map(EntryKind::Node);
    }
    if is_native_executable(head) {
        Ok(EntryKind::Native)
    } else {
        Ok(EntryKind::Node(NodeShebang::default()))
    }
}

fn is_native_executable(head: &[u8]) -> bool {
    const MAGICS: [&[u8]; 7] = [
        b"\x7fELF",
        &[0xfe, 0xed, 0xfa, 0xce],
        &[0xfe, 0xed, 0xfa, 0xcf],
        &[0xce, 0xfa, 0xed, 0xfe],
        &[0xcf, 0xfa, 0xed, 0xfe],
        &[0xca, 0xfe, 0xba, 0xbe],
        b"MZ",
    ];
    MAGICS.iter().any(|magic| head.starts_with(magic))
}

/// Parses a script's shebang line (plan §3.3). Supported:
///
/// - `#!/usr/bin/env node [options…]`;
/// - `#!/usr/bin/env -S [VAR=value…] node [options…]` (the variables become
///   the child's environment);
/// - `#!<some path>/node [options…]`.
///
/// Options are split on whitespace, one argument each. Quotes, backslashes,
/// `$` (`env -S` would expand `${VAR}`, which is not done here), `#` (a
/// comment to `env -S`), other `env` flags and any interpreter but node are
/// refused: the reason is returned.
fn parse_node_shebang(line: &str) -> Result<NodeShebang, String> {
    let Some(body) = line.strip_prefix("#!") else {
        return Err("it has no shebang".to_owned());
    };
    let body = body.trim_end_matches(['\r', '\n']);
    if let Some(bad) = body
        .chars()
        .find(|c| matches!(c, '"' | '\'' | '\\' | '$' | '#'))
    {
        return Err(format!(
            "its shebang contains `{bad}`, which Codeg does not interpret"
        ));
    }
    let words: Vec<&str> = body.split_ascii_whitespace().collect();
    let Some((&interpreter, rest)) = words.split_first() else {
        return Err("its shebang names no interpreter".to_owned());
    };
    if !interpreter.starts_with('/') {
        return Err(format!(
            "its shebang interpreter `{interpreter}` is not an absolute path"
        ));
    }
    let program = interpreter.rsplit('/').next().unwrap_or(interpreter);
    let mut env = BTreeMap::new();
    let options: &[&str] = match program {
        "node" => rest,
        "env" => {
            let mut words = rest;
            if words.first() == Some(&"-S") {
                words = &words[1..];
                while let Some((word, after)) = words.split_first() {
                    let Some((key, value)) = word.split_once('=') else {
                        break;
                    };
                    if !is_env_name(key) {
                        return Err(format!(
                            "its shebang sets `{key}`, which is not a variable name"
                        ));
                    }
                    env.insert(key.to_owned(), value.to_owned());
                    words = after;
                }
            }
            match words.split_first() {
                Some((&"node", options)) => options,
                Some((other, _)) => {
                    return Err(format!("its shebang runs `{other}` through env, not node"))
                }
                None => return Err("its shebang names no program after env".to_owned()),
            }
        }
        other => {
            return Err(format!("its shebang interpreter is `{other}`, not node"));
        }
    };
    check_node_options(options)?;
    Ok(NodeShebang {
        node_args: options.iter().map(|option| (*option).to_owned()).collect(),
        env,
    })
}

/// Node options that run or print something other than the script, or turn
/// it into input (`--prof-process` reads it as a profile).
const ENTRY_REPLACING_NODE_OPTIONS: [&str; 19] = [
    "--eval",
    "--print",
    "--check",
    "--interactive",
    "--test",
    "--run",
    "--watch",
    "--prof-process",
    "--v8-options",
    "--version",
    "--help",
    "--completion-bash",
    "--build-snapshot",
    "-e",
    "-p",
    "-c",
    "-i",
    "-v",
    "-h",
];

/// Node's options that take a string or number value, which may also
/// be written as the next word (`-r ./register.cjs`,
/// `--redirect-warnings ./warnings.log`). Any other option taking a value
/// must attach it with `=`: Codeg cannot tell a bare value from the word
/// node would run instead of the script.
const VALUE_NODE_OPTIONS: [&str; 48] = [
    "-r",
    "-C",
    "--require",
    "--import",
    "--loader",
    "--experimental-loader",
    "--env-file",
    "--env-file-if-exists",
    "--conditions",
    "--input-type",
    "--experimental-default-type",
    "--experimental-config-file",
    "--watch-path",
    "--watch-kill-signal",
    "--inspect-port",
    "--debug-port",
    "--inspect-publish-uid",
    "--title",
    "--redirect-warnings",
    "--disable-warning",
    "--unhandled-rejections",
    "--dns-result-order",
    "--diagnostic-dir",
    "--report-dir",
    "--report-directory",
    "--report-filename",
    "--report-signal",
    "--cpu-prof-dir",
    "--cpu-prof-name",
    "--cpu-prof-interval",
    "--heap-prof-dir",
    "--heap-prof-name",
    "--heap-prof-interval",
    "--heapsnapshot-signal",
    "--heapsnapshot-near-heap-limit",
    "--icu-data-dir",
    "--openssl-config",
    "--tls-cipher-list",
    "--tls-keylog",
    "--secure-heap",
    "--secure-heap-min",
    "--max-http-header-size",
    "--trace-event-categories",
    "--trace-event-file-pattern",
    "--use-largepages",
    "--localstorage-file",
    "--allow-fs-read",
    "--allow-fs-write",
];

/// An option's name as node reads it: `_` and `-` alike.
fn node_option_spelling(name: &str) -> String {
    match name.strip_prefix("--") {
        Some(long) => format!("--{}", long.replace('_', "-")),
        None => name.to_owned(),
    }
}

/// The shebang's node options must leave the prepared script the program
/// node runs: options only (`--name`, `--name=value`, or a known option and
/// its value as two words); no other positional word (node would run it),
/// no unknown short option (`-pe` …), nothing that evaluates, checks,
/// prints or profiles instead (see [`ENTRY_REPLACING_NODE_OPTIONS`]), no
/// `--`. The launcher also puts `--` before the script, so an unknown long
/// option written without `=` can never take the script as its value.
fn check_node_options(options: &[&str]) -> Result<(), String> {
    let mut words = options.iter();
    while let Some(&option) = words.next() {
        let refused = |why: &str| format!("its shebang passes `{option}` to node, {why}");
        let (name, attached) = match option.strip_prefix("--") {
            Some(body) => match body.split_once('=') {
                Some((name, _)) => (format!("--{name}"), true),
                None => (option.to_owned(), false),
            },
            None if option.starts_with('-') && option.len() == 2 => (option.to_owned(), false),
            None => {
                return Err(refused(
                    "which is not an option (node would run it instead of the script)",
                ))
            }
        };
        if name == "--" {
            return Err(refused("which ends node's options"));
        }
        // Both `--<name>` and its negation `--no-<name>` of an
        // entry-replacing option are refused (node expands some of them
        // with an end-of-options marker of its own).
        let spelled = node_option_spelling(&name);
        let base = spelled
            .strip_prefix("--no-")
            .map_or_else(|| spelled.clone(), |rest| format!("--{rest}"));
        if ENTRY_REPLACING_NODE_OPTIONS.contains(&base.as_str()) {
            return Err(refused("which would not run the script as the program"));
        }
        if VALUE_NODE_OPTIONS.contains(&spelled.as_str()) {
            if !attached {
                match words.next() {
                    Some(value) if !value.starts_with('-') => {}
                    _ => return Err(refused("without its value")),
                }
            }
            continue;
        }
        if !name.starts_with("--") {
            return Err(refused("a short option Codeg does not know"));
        }
    }
    Ok(())
}

fn is_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    matches!(bytes.next(), Some(b) if b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn read_head(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut head = Vec::new();
    std::fs::File::open(path)?
        .take(ENTRY_HEAD_BYTES)
        .read_to_end(&mut head)?;
    Ok(head)
}

/// `relative` (`/`- or `\`-separated, `./` allowed) under `root`; `None`
/// when it would leave `root` or names nothing.
fn join_relative(root: &Path, relative: &str) -> Option<PathBuf> {
    let mut out = root.to_path_buf();
    let mut named = false;
    for part in relative.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return None,
            part if part.contains(':') => return None,
            part => {
                out.push(part);
                named = true;
            }
        }
    }
    named.then_some(out)
}

// ── uv ─────────────────────────────────────────────────────────────────

fn uv_install_args(package: &str) -> Vec<String> {
    vec!["tool".to_owned(), "install".to_owned(), package.to_owned()]
}

/// The `uv` next to a `uvx`.
fn uv_beside(uvx: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) { "uv.exe" } else { "uv" };
    let uv = uvx.with_file_name(name);
    uv.is_file().then_some(uv)
}

/// The console script `cmd` uv put in the prefix's `bin/`.
fn uv_entry_path(prefix: &Path, cmd: &str) -> PathBuf {
    let file = if cfg!(windows) {
        format!("{cmd}.exe")
    } else {
        cmd.to_owned()
    };
    prefix.join("bin").join(file)
}

fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

// ── small helpers ──────────────────────────────────────────────────────

/// The Node.js range the extension declares for its runtime, or ≥ 20.
fn node_range(manifest: &Manifest) -> Result<VersionRange, AgentLaunchError> {
    if let Some(RuntimeSpec::Node { node, .. }) = &manifest.runtime {
        return Ok(node.clone());
    }
    VersionRange::parse(DEFAULT_NODE_RANGE).map_err(|error| {
        AgentLaunchError::Ext(ExtError::internal(format!(
            "the default Node.js range does not parse: {error}"
        )))
    })
}

/// Whether `program` starts exactly as named. On Windows, Rust's `Command`
/// starts `<path>.exe` in place of a `<path>` not ending in `.exe` whenever
/// such a sibling exists; without one it starts `<path>` itself. So there a
/// prepared program either ends in `.exe` or has no `.exe` sibling (the
/// directories it lives in are the prepared ones, not written by anyone
/// else while it starts).
fn runs_literally(program: &Path) -> bool {
    if cfg!(windows) && is_batch_file(program) {
        return false;
    }
    if !cfg!(windows)
        || program
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
    {
        return true;
    }
    let mut sibling = program.as_os_str().to_owned();
    sibling.push(".exe");
    !Path::new(&sibling).exists()
}

/// Whether Windows would run `program` through `cmd.exe` (a `.bat` or
/// `.cmd`, compared the way Windows compares names: case aside and trailing
/// dots and spaces dropped). `cmd.exe` expands `%VAR%` in the path, so such
/// an entry may not start the file that was checked.
fn is_batch_file(program: &Path) -> bool {
    let name = program.to_string_lossy();
    let name = name.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    name.ends_with(".bat") || name.ends_with(".cmd")
}

fn path_arg(agent: &ExtensionAgentId, path: &Path) -> Result<String, AgentLaunchError> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        AgentLaunchError::Ext(ExtError::internal(format!(
            "the path {} of extension agent {agent} is not valid UTF-8",
            path.display()
        )))
    })
}

fn unsupported_platform(agent: &ExtensionAgentId) -> AgentLaunchError {
    AgentLaunchError::UnsupportedPlatform {
        agent: agent.clone(),
        platform: PlatformKey::current()
            .map_or("unknown", PlatformKey::as_str)
            .to_owned(),
    }
}

fn unsupported_entry(agent: &ExtensionAgentId, reason: impl std::fmt::Display) -> AgentLaunchError {
    AgentLaunchError::UnsupportedEntry {
        agent: agent.clone(),
        message: reason.to_string(),
    }
}

/// A `bin` entry Codeg will not run as declared, with the way out.
fn unsupported_shebang(
    agent: &ExtensionAgentId,
    reason: impl std::fmt::Display,
) -> AgentLaunchError {
    AgentLaunchError::UnsupportedEntry {
        agent: agent.clone(),
        message: format!(
            "{reason}; publish the agent as `bundled`, or point its `bin` at a native executable"
        ),
    }
}

fn install_failed(agent: &ExtensionAgentId, message: impl Into<String>) -> AgentLaunchError {
    AgentLaunchError::Install {
        agent: agent.clone(),
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use codeg_extension::gate::{ExpectedActivation, Revocation};
    use codeg_extension::testing::{activation, ext_id};

    fn agent_id() -> ExtensionAgentId {
        ExtensionAgentId::new(ext_id("acme.board"), "helper").expect("valid agent id")
    }

    // E2Efix6 (E2E-E W-2): the node `find_node` found runs the agent even
    // when it is a `node.cmd` (as it runs the extension's process and its MCP
    // servers); a batch file the package supplies is still refused on
    // Windows.
    #[test]
    fn agent_launch_found_node_batch_file_passes_the_entry_check() {
        let prepared = |program: &str, found_node: bool| Prepared {
            program: PathBuf::from(program),
            args: vec!["C:/pkg/agent.js".to_owned()],
            env: BTreeMap::new(),
            found_node,
        };
        assert!(
            check_runs_as_named(&agent_id(), &prepared("C:/mise/shims/node.cmd", true)).is_ok()
        );
        assert!(check_runs_as_named(&agent_id(), &prepared("C:/pkg/agent.exe", false)).is_ok());
        let supplied = check_runs_as_named(&agent_id(), &prepared("C:/pkg/agent.cmd", false));
        if cfg!(windows) {
            assert!(
                matches!(&supplied, Err(AgentLaunchError::UnsupportedEntry { .. })),
                "{supplied:?}"
            );
        } else {
            assert!(supplied.is_ok(), "Unix runs the file it names");
        }
    }

    fn entry_for(
        activation: ActivationRef,
        package_dir: PathBuf,
        distribution: serde_json::Value,
    ) -> ExtensionAgentEntry {
        let value = serde_json::json!({
            "format": 1,
            "id": "acme.board",
            "version": "1.0.0",
            "codeg": ">=0.0.0",
            "api": 1,
            "title": { "en": "Board" },
            "contributes": {
                "agents": [{
                    "id": "helper",
                    "name": "Board Helper",
                    "distribution": distribution
                }]
            }
        });
        ExtensionAgentEntry {
            id: agent_id(),
            activation,
            package_dir,
            manifest: Arc::new(serde_json::from_value(value).expect("manifest with an agent")),
            name: "Board Helper".to_owned(),
        }
    }

    fn published_gate(activation: &ActivationRef) -> Arc<RevocationGate> {
        let gate = Arc::new(RevocationGate::new());
        gate.publish(activation.clone(), || Ok::<(), ()>(()))
            .expect("published");
        gate
    }

    fn revoke(gate: &RevocationGate, activation: &ActivationRef) -> Revocation {
        gate.revoke(
            &activation.instance,
            &ExpectedActivation::Exactly(activation.activation.clone()),
        )
        .expect("revoked")
    }

    fn test_launcher(gate: &Arc<RevocationGate>, root: &Path) -> Arc<AgentLauncher> {
        AgentLauncher::with_settings(
            Arc::clone(gate),
            ExtensionsLayout::new(root.join("extensions")),
            LaunchSettings {
                npm_cache: Some(root.join("npm-cache")),
                direct: true,
                ..LaunchSettings::default()
            },
        )
    }

    /// A gzip-compressed tar of `(path, bytes, mode)`.
    fn tgz(files: &[(&str, &[u8], u32)]) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for (path, data, mode) in files {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(data.len() as u64);
            header.set_mode(*mode);
            header.set_cksum();
            builder
                .append_data(&mut header, path, *data)
                .expect("tar entry");
        }
        builder.into_inner().expect("tar").finish().expect("gzip")
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        tree_hash::sha256_hex(bytes)
    }

    type Routes = Arc<Mutex<HashMap<String, Vec<u8>>>>;

    /// A one-request-per-connection HTTP server on `127.0.0.1` serving its
    /// routes by path; with `stall`, it accepts and never answers.
    struct FakeServer {
        base: String,
        routes: Routes,
        hits: Arc<Mutex<Vec<String>>>,
        accepted: Arc<tokio::sync::Notify>,
        task: tokio::task::JoinHandle<()>,
    }

    impl FakeServer {
        async fn start(stall: bool) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            let base = format!("http://{}", listener.local_addr().expect("address"));
            let routes: Routes = Arc::default();
            let hits: Arc<Mutex<Vec<String>>> = Arc::default();
            let accepted = Arc::new(tokio::sync::Notify::new());
            let task = {
                let (routes, hits, accepted) = (
                    Arc::clone(&routes),
                    Arc::clone(&hits),
                    Arc::clone(&accepted),
                );
                tokio::spawn(async move {
                    while let Ok((stream, _)) = listener.accept().await {
                        tokio::spawn(serve_one(
                            stream,
                            Arc::clone(&routes),
                            Arc::clone(&hits),
                            Arc::clone(&accepted),
                            stall,
                        ));
                    }
                })
            };
            Self {
                base,
                routes,
                hits,
                accepted,
                task,
            }
        }

        fn serve(&self, path: &str, body: Vec<u8>) {
            self.routes
                .lock()
                .expect("routes")
                .insert(path.to_owned(), body);
        }

        fn hits(&self, path: &str) -> usize {
            self.hits
                .lock()
                .expect("hits")
                .iter()
                .filter(|hit| *hit == path)
                .count()
        }
    }

    impl Drop for FakeServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn serve_one(
        mut stream: tokio::net::TcpStream,
        routes: Routes,
        hits: Arc<Mutex<Vec<String>>>,
        accepted: Arc<tokio::sync::Notify>,
        stall: bool,
    ) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let mut request = Vec::new();
        let mut buf = [0u8; 4096];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(read) => request.extend_from_slice(&buf[..read]),
            }
            if request.len() > 64 * 1024 {
                return;
            }
        }
        let text = String::from_utf8_lossy(&request).into_owned();
        let path = text
            .split_whitespace()
            .nth(1)
            .unwrap_or("/")
            .replace("%2f", "/")
            .replace("%2F", "/");
        hits.lock().expect("hits").push(path.clone());
        accepted.notify_one();
        if stall {
            std::future::pending::<()>().await;
        }
        let found = routes.lock().expect("routes").get(&path).cloned();
        let (status, body) = match found {
            Some(body) => ("200 OK", body),
            None => ("404 Not Found", Vec::new()),
        };
        let content_type = if path.ends_with(".tgz") {
            "application/octet-stream"
        } else {
            "application/json"
        };
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: {content_type}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.write_all(&body).await;
        let _ = stream.shutdown().await;
    }

    /// A process that runs until it is ended.
    fn long_running() -> tokio::process::Command {
        if cfg!(windows) {
            let mut cmd = tokio::process::Command::new("ping");
            cmd.args(["-n", "60", "127.0.0.1"]);
            cmd
        } else {
            let mut cmd = tokio::process::Command::new("sleep");
            cmd.arg("60");
            cmd
        }
    }

    #[tokio::test]
    async fn agent_launch_bundled_runs_the_package_artifact() {
        let Some(platform) = PlatformKey::current() else {
            eprintln!("skipped: no platform key for this target");
            return;
        };
        let root = tempfile::tempdir().expect("tempdir");
        let package = root.path().join("package");
        let file_name = if cfg!(windows) {
            "helper.exe"
        } else {
            "helper"
        };
        let relative = format!("bin/{}/{file_name}", platform.as_str());
        let artifact = package.join("bin").join(platform.as_str()).join(file_name);
        std::fs::create_dir_all(artifact.parent().expect("parent")).expect("bin dir");
        std::fs::write(&artifact, b"\x7fELF fake").expect("artifact");

        let activation = activation("acme.board", "a1");
        let gate = published_gate(&activation);
        let launcher = test_launcher(&gate, root.path());
        let mut binary = serde_json::Map::new();
        binary.insert(platform.as_str().to_owned(), relative.clone().into());
        let entry = entry_for(
            activation.clone(),
            package.clone(),
            serde_json::json!({
                "bundled": { "binary": binary, "args": ["--acp"], "env": { "HELPER_MODE": "acp" } }
            }),
        );
        let command = launcher
            .prepare(&entry, CancellationToken::new())
            .await
            .expect("prepared");
        assert_eq!(command.program, artifact);
        assert!(command.program.is_absolute());
        assert_eq!(command.args, ["--acp"]);
        assert_eq!(
            command.env.get("HELPER_MODE").map(String::as_str),
            Some("acp")
        );
        assert_eq!(command.agent, entry.id);
        assert_eq!(command.activation, activation);
        assert_eq!(gate.in_flight(&activation), 0, "nothing left in flight");

        // Another platform only: nothing to run here.
        let other = PlatformKey::ALL
            .iter()
            .copied()
            .find(|key| *key != platform)
            .expect("another platform");
        let mut binary = serde_json::Map::new();
        binary.insert(
            other.as_str().to_owned(),
            format!("bin/{}/helper", other.as_str()).into(),
        );
        let elsewhere = entry_for(
            activation.clone(),
            package.clone(),
            serde_json::json!({ "bundled": { "binary": binary } }),
        );
        let error = launcher
            .prepare(&elsewhere, CancellationToken::new())
            .await
            .expect_err("unsupported platform");
        assert!(
            matches!(error, AgentLaunchError::UnsupportedPlatform { .. }),
            "{error:?}"
        );

        // A declared artifact missing from the package.
        std::fs::remove_file(&artifact).expect("removed");
        let error = launcher
            .prepare(&entry, CancellationToken::new())
            .await
            .expect_err("missing artifact");
        assert!(
            matches!(error, AgentLaunchError::UnsupportedEntry { .. }),
            "{error:?}"
        );

        // A revoked activation prepares nothing.
        let revocation = revoke(&gate, &activation);
        let _ = revocation.drain().await;
        let error = launcher
            .prepare(&entry, CancellationToken::new())
            .await
            .expect_err("revoked");
        assert!(
            matches!(error, AgentLaunchError::Revoked { .. }),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn agent_launch_npx_prefix_is_keyed_and_reverified() {
        // The install command itself: exact version, no install scripts
        // (D16), the official registry by default.
        let defaults = LaunchSettings::default();
        let args = npm_install_args("acme-helper@1.2.3", Path::new("/prefix"), &defaults);
        let args: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|arg| arg == "--ignore-scripts"), "{args:?}");
        assert!(
            !args.iter().any(|arg| arg.starts_with("--ignore-scripts=")),
            "{args:?}"
        );
        assert!(
            !args.iter().any(|arg| arg.starts_with("--allow-scripts")),
            "{args:?}"
        );
        assert!(
            args.iter()
                .any(|arg| *arg
                    == format!("--registry={}", crate::commands::acp::NPM_OFFICIAL_REGISTRY)),
            "{args:?}"
        );
        assert_eq!(args.last().map(String::as_str), Some("acme-helper@1.2.3"));
        // Another package (same version, same command) is another prefix.
        assert_ne!(
            layout::npx_prefix_key("acme-helper", "1.2.3", None),
            layout::npx_prefix_key("other-helper", "1.2.3", None)
        );
        assert_ne!(
            layout::npx_prefix_key("acme-helper", "1.2.3", None),
            layout::npx_prefix_key("acme-helper", "1.2.4", None)
        );
        // `bin` resolution.
        let json = serde_json::json!({ "bin": { "acme-helper": "bin/a.js", "other": "bin/b.js" } });
        assert_eq!(
            bin_entry(&json, "acme-helper", None).as_deref(),
            Ok("bin/a.js")
        );
        assert_eq!(
            bin_entry(&json, "acme-helper", Some("other")).as_deref(),
            Ok("bin/b.js")
        );
        assert!(bin_entry(&json, "@x/y", None).is_err());
        assert_eq!(
            bin_entry(&serde_json::json!({ "bin": "cli.js" }), "@x/y", None).as_deref(),
            Ok("cli.js")
        );
        assert!(join_relative(Path::new("/p"), "../escape.js").is_none());
        // Package names never read as npm options or leave node_modules.
        for bad in [
            "--ignore-scripts=false",
            "-x",
            "_x",
            ".hidden",
            "@acme/.hidden",
            "@acme/../y",
            "@/y",
            "a/b/c",
        ] {
            assert!(npm_package_dir(Path::new("/p"), bad).is_none(), "{bad}");
        }
        assert!(npm_package_dir(Path::new("/p"), "@scope/_adapter").is_some());
        assert_eq!(
            npm_package_dir(Path::new("/p"), "@acme/helper"),
            Some(
                Path::new("/p")
                    .join("node_modules")
                    .join("@acme")
                    .join("helper")
            )
        );

        // The real install needs Node.js with its npm.
        let required = VersionRange::parse(DEFAULT_NODE_RANGE).expect("range");
        let node = match find_node(&required).await {
            Ok(node) => node,
            Err(error) => {
                eprintln!("skipped the npm install: {error}");
                return;
            }
        };
        if npm_command(&node.path).is_none() {
            eprintln!(
                "skipped the npm install: no npm next to {}",
                node.path.display()
            );
            return;
        }

        let declared = serde_json::json!({
            "name": "acme-helper",
            "version": "1.2.3",
            "bin": { "acme-helper": "bin/helper.js" },
            "scripts": {
                "preinstall": "node -e \"require('fs').writeFileSync('preinstall-ran','')\"",
                "postinstall": "node -e \"require('fs').writeFileSync('postinstall-ran','')\""
            }
        });
        let script: &[u8] =
            b"#!/usr/bin/env -S NODE_OPTIONS=--no-warnings node --max-old-space-size=256\nconsole.log('hi')\n";
        let manifest_bytes = declared.to_string().into_bytes();
        let tarball = tgz(&[
            ("package/package.json", manifest_bytes.as_slice(), 0o644),
            ("package/bin/helper.js", script, 0o755),
        ]);
        let server = FakeServer::start(false).await;
        let integrity = {
            use base64::Engine as _;
            let digest = <sha2::Sha512 as sha2::Digest>::digest(&tarball);
            format!(
                "sha512-{}",
                base64::engine::general_purpose::STANDARD.encode(digest.as_slice())
            )
        };
        let shasum =
            tree_hash::hex_lower(<sha1::Sha1 as sha1::Digest>::digest(&tarball).as_slice());
        let mut version = declared.clone();
        version["dist"] = serde_json::json!({
            "tarball": format!("{}/acme-helper/-/acme-helper-1.2.3.tgz", server.base),
            "integrity": integrity,
            "shasum": shasum,
        });
        let packument = serde_json::json!({
            "name": "acme-helper",
            "dist-tags": { "latest": "1.2.3" },
            "versions": { "1.2.3": version }
        });
        server.serve("/acme-helper", packument.to_string().into_bytes());
        server.serve("/acme-helper/-/acme-helper-1.2.3.tgz", tarball);

        let root = tempfile::tempdir().expect("tempdir");
        let activation = activation("acme.board", "a1");
        let gate = published_gate(&activation);
        let launcher = AgentLauncher::with_settings(
            Arc::clone(&gate),
            ExtensionsLayout::new(root.path().join("extensions")),
            LaunchSettings {
                npm_registry: server.base.clone(),
                npm_cache: Some(root.path().join("npm-cache")),
                direct: true,
            },
        );
        let entry = entry_for(
            activation.clone(),
            root.path().join("package"),
            serde_json::json!({ "npx": { "package": "acme-helper@1.2.3", "args": ["--acp"] } }),
        );

        let command = launcher
            .prepare(&entry, CancellationToken::new())
            .await
            .expect("prepared");
        let prefix = launcher.layout.agent_prefix_dir(
            entry.id.extension(),
            "helper",
            &layout::npx_prefix_key("acme-helper", "1.2.3", None),
        );
        let installed = prefix.join("node_modules").join("acme-helper");
        let script_path = installed.join("bin").join("helper.js");
        assert_eq!(command.program, node.path, "Codeg's node, by absolute path");
        assert_eq!(
            command.args,
            [
                "--max-old-space-size=256".to_owned(),
                "--".to_owned(),
                script_path.to_string_lossy().into_owned(),
                "--acp".to_owned()
            ]
        );
        assert_eq!(
            command.env.get("NODE_OPTIONS").map(String::as_str),
            Some("--no-warnings")
        );
        assert!(
            !installed.join("preinstall-ran").exists(),
            "no install script ran"
        );
        assert!(
            !installed.join("postinstall-ran").exists(),
            "no install script ran"
        );

        // A prefix whose package.json no longer matches is prepared again.
        let tampered = serde_json::json!({ "name": "acme-helper", "version": "9.9.9" });
        std::fs::write(installed.join("package.json"), tampered.to_string()).expect("tamper");
        let again = launcher
            .prepare(&entry, CancellationToken::new())
            .await
            .expect("prepared again");
        assert_eq!(again, command);
        let restored = package_json(&installed).expect("package.json");
        assert!(package_is(&restored, "acme-helper", "1.2.3"), "{restored}");
    }

    #[test]
    fn agent_launch_shebang_rules() {
        let ok = |line: &str| parse_node_shebang(line).unwrap_or_else(|e| panic!("{line}: {e}"));
        assert_eq!(ok("#!/usr/bin/env node"), NodeShebang::default());
        assert_eq!(ok("#!/usr/bin/env node\r"), NodeShebang::default());
        assert_eq!(
            ok("#!/usr/bin/env node --max-old-space-size=4096 --no-warnings").node_args,
            ["--max-old-space-size=4096", "--no-warnings"]
        );
        let with_env = ok("#!/usr/bin/env -S NODE_OPTIONS=--x _A1=1 node --inspect");
        assert_eq!(with_env.node_args, ["--inspect"]);
        assert_eq!(
            with_env.env.get("NODE_OPTIONS").map(String::as_str),
            Some("--x")
        );
        assert_eq!(with_env.env.get("_A1").map(String::as_str), Some("1"));
        assert_eq!(
            ok("#!/usr/bin/env -S node --experimental-vm-modules").node_args,
            ["--experimental-vm-modules"]
        );
        assert_eq!(
            ok("#!/usr/local/bin/node --harmony").node_args,
            ["--harmony"]
        );

        for refused in [
            "#!/usr/bin/env -S node \"--x\"",
            "#!/usr/bin/env -S node '--x'",
            "#!/usr/bin/env -S node --x\\ y",
            "#!/usr/bin/env -S NODE_OPTIONS=${X} node",
            "#!/usr/bin/env -S node # comment",
            "#!/usr/bin/env python3",
            "#!/usr/bin/env -S deno run",
            "#!/bin/sh",
            "#!/usr/bin/env -S 1BAD=x node",
            "#!/usr/bin/env -i node",
            "#!/usr/bin/env",
            "#!node",
            "#!",
            // Anything but a long option that keeps the script the program.
            "#!/usr/bin/env node other.js",
            "#!/usr/bin/env node -e",
            "#!/usr/bin/env node -pe",
            "#!/usr/bin/env node -x",
            "#!/usr/bin/env node --eval",
            "#!/usr/bin/env node --print=1",
            "#!/usr/bin/env node --prof-process",
            "#!/usr/bin/env node --prof_process",
            "#!/usr/bin/env node --no-prof-process",
            "#!/usr/bin/env node --require",
            "#!/usr/bin/env node -r --inspect",
            "#!/usr/bin/env node --",
            "#!/usr/local/bin/node --test",
        ] {
            assert!(parse_node_shebang(refused).is_err(), "{refused}");
        }
        assert_eq!(
            ok("#!/usr/bin/env node --require=./setup.js --inspect").node_args,
            ["--require=./setup.js", "--inspect"]
        );
        assert_eq!(
            ok("#!/usr/bin/env -S node -r ./register.cjs --import ./x.mjs").node_args,
            ["-r", "./register.cjs", "--import", "./x.mjs"]
        );
        assert_eq!(
            ok("#!/usr/bin/env -S node --redirect-warnings ./w.log --no-warnings").node_args,
            ["--redirect-warnings", "./w.log", "--no-warnings"]
        );
        assert!(is_batch_file(Path::new("C:/x/agent.CMD")));
        assert!(is_batch_file(Path::new("C:/x/agent.bat. ")));
        assert!(!is_batch_file(Path::new("C:/x/agent.com")));
        // A shebang cut off by the read is refused, not trusted.
        let mut long = b"#!/usr/bin/env node --a".to_vec();
        long.resize(ENTRY_HEAD_BYTES as usize, b'a');
        assert!(classify_entry(&long).is_err());
        assert_eq!(
            classify_entry(b"#!/usr/bin/env node"),
            Ok(EntryKind::Node(NodeShebang::default()))
        );

        // How a whole entry is told apart.
        assert_eq!(
            classify_entry(b"#!/usr/bin/env node\nrequire('x')\n"),
            Ok(EntryKind::Node(NodeShebang::default()))
        );
        assert_eq!(
            classify_entry(b"'use strict';\n"),
            Ok(EntryKind::Node(NodeShebang::default()))
        );
        assert_eq!(classify_entry(b"\x7fELF\x02\x01"), Ok(EntryKind::Native));
        assert_eq!(classify_entry(b"MZ\x90\x00"), Ok(EntryKind::Native));
        assert_eq!(
            classify_entry(&[0xcf, 0xfa, 0xed, 0xfe, 7]),
            Ok(EntryKind::Native)
        );
        assert!(classify_entry(b"#!/usr/bin/env bash\n").is_err());

        // The refusal reaches the connect as UnsupportedEntry naming the fix.
        let error = unsupported_shebang(&agent_id(), "its shebang contains `$`");
        assert!(
            matches!(&error, AgentLaunchError::UnsupportedEntry { message, .. } if message.contains("bundled")),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn agent_launch_binary_checks_sha256_also_on_cache_hit() {
        let Some(platform) = PlatformKey::current() else {
            eprintln!("skipped: no platform key for this target");
            return;
        };
        let agent_script: &[u8] = b"#!/bin/sh\necho agent\n";
        let data: &[u8] = b"original";
        let exe = if cfg!(windows) { "agent.exe" } else { "agent" };
        let cmd = format!("./{exe}");
        let archive = tgz(&[(exe, agent_script, 0o755), ("lib/data.txt", data, 0o644)]);
        let sha256 = sha256_hex(&archive);
        let server = FakeServer::start(false).await;
        server.serve("/agent.tgz", archive);

        let root = tempfile::tempdir().expect("tempdir");
        let activation = activation("acme.board", "a1");
        let gate = published_gate(&activation);
        let launcher = test_launcher(&gate, root.path());
        let binary_entry = |sha256: &str| {
            let mut binary = serde_json::Map::new();
            binary.insert(
                platform.as_str().to_owned(),
                serde_json::json!({
                    "archive": format!("{}/agent.tgz", server.base),
                    "sha256": sha256,
                    "cmd": cmd,
                    "args": ["acp"]
                }),
            );
            entry_for(
                activation.clone(),
                root.path().join("package"),
                serde_json::json!({ "binary": binary }),
            )
        };
        let entry = binary_entry(&sha256);
        let dir = launcher
            .layout
            .agent_prefix_dir(entry.id.extension(), "helper", &sha256);
        let program = dir.join(BINARY_FILES_DIR).join(exe);

        let command = launcher
            .prepare(&entry, CancellationToken::new())
            .await
            .expect("prepared");
        assert_eq!(command.program, program);
        assert_eq!(command.args, ["acp"]);
        assert_eq!(server.hits("/agent.tgz"), 1);
        let record: BinaryRecord = read_record(&dir).expect("record");
        assert_eq!(record.archive_sha256, sha256);
        assert!(binary_cache_holds(&dir, &sha256, &cmd));

        // A hit is checked, not trusted: an intact cache is reused…
        launcher
            .prepare(&entry, CancellationToken::new())
            .await
            .expect("cache hit");
        assert_eq!(server.hits("/agent.tgz"), 1);

        // …a changed file is prepared again from the archive…
        let data = dir.join(BINARY_FILES_DIR).join("lib").join("data.txt");
        std::fs::write(&data, b"tampered").expect("tamper");
        launcher
            .prepare(&entry, CancellationToken::new())
            .await
            .expect("prepared again");
        assert_eq!(server.hits("/agent.tgz"), 2);
        assert_eq!(std::fs::read(&data).expect("data"), b"original");

        // …and so is a cache whose record names another archive.
        let mut forged = record.clone();
        forged.archive_sha256 = "b".repeat(64);
        atomic::write_json(&dir.join(PREPARED_RECORD), &forged).expect("forge");
        launcher
            .prepare(&entry, CancellationToken::new())
            .await
            .expect("prepared again");
        assert_eq!(server.hits("/agent.tgz"), 3);

        // A download that does not have the declared digest is refused before
        // anything is unpacked or cached.
        let wrong = "0".repeat(64);
        let error = launcher
            .prepare(&binary_entry(&wrong), CancellationToken::new())
            .await
            .expect_err("integrity");
        assert!(
            matches!(&error, AgentLaunchError::Integrity { expected, actual, .. } if *expected == wrong && *actual == sha256),
            "{error:?}"
        );
        assert!(!launcher
            .layout
            .agent_prefix_dir(entry.id.extension(), "helper", &wrong)
            .exists());
        let staged = std::fs::read_dir(launcher.layout.staging_root())
            .map(|dir| dir.count())
            .unwrap_or(0);
        assert_eq!(staged, 0, "no staging directory left behind");
    }

    #[tokio::test]
    async fn agent_launch_revocation_or_cancel_ends_preparation() {
        // A download in progress: revoked → Revoked, nothing cached, the
        // revocation's drain returns once the preparation stopped.
        if let Some(platform) = PlatformKey::current() {
            let server = FakeServer::start(true).await;
            let root = tempfile::tempdir().expect("tempdir");
            let entry_with = |activation: &ActivationRef| {
                let mut binary = serde_json::Map::new();
                binary.insert(
                    platform.as_str().to_owned(),
                    serde_json::json!({
                        "archive": format!("{}/agent.tgz", server.base),
                        "sha256": "a".repeat(64),
                        "cmd": "./agent"
                    }),
                );
                entry_for(
                    activation.clone(),
                    root.path().join("package"),
                    serde_json::json!({ "binary": binary }),
                )
            };

            let first = activation("acme.board", "a1");
            let gate = published_gate(&first);
            let launcher = test_launcher(&gate, root.path());
            let entry = entry_with(&first);
            let pending = {
                let (launcher, entry) = (Arc::clone(&launcher), entry.clone());
                tokio::spawn(
                    async move { launcher.prepare(&entry, CancellationToken::new()).await },
                )
            };
            server.accepted.notified().await;
            let revocation = revoke(&gate, &first);
            let result = tokio::time::timeout(Duration::from_secs(20), pending)
                .await
                .expect("the preparation stops")
                .expect("joined");
            assert!(
                matches!(result, Err(AgentLaunchError::Revoked { .. })),
                "{result:?}"
            );
            let report = tokio::time::timeout(Duration::from_secs(5), revocation.drain())
                .await
                .expect("drained");
            assert_eq!(report.drained, 1);
            assert_eq!(gate.in_flight(&first), 0);
            assert!(!launcher
                .layout
                .agent_prefix_dir(entry.id.extension(), "helper", &"a".repeat(64))
                .exists());

            // The caller's cancellation: Cancelled.
            let second = activation("acme.board", "a2");
            let gate = published_gate(&second);
            let launcher = test_launcher(&gate, root.path());
            let entry = entry_with(&second);
            let cancel = CancellationToken::new();
            let pending = {
                let (launcher, entry, cancel) =
                    (Arc::clone(&launcher), entry.clone(), cancel.clone());
                tokio::spawn(async move { launcher.prepare(&entry, cancel).await })
            };
            server.accepted.notified().await;
            cancel.cancel();
            let result = tokio::time::timeout(Duration::from_secs(20), pending)
                .await
                .expect("the preparation stops")
                .expect("joined");
            assert!(
                matches!(result, Err(AgentLaunchError::Cancelled)),
                "{result:?}"
            );
            assert_eq!(gate.in_flight(&second), 0);
        }

        // An npm or uv process: committed against the activation while it
        // runs, ended with its tree when the activation is revoked.
        let third = activation("acme.board", "a3");
        let gate = published_gate(&third);
        let stop = Stop::new(
            agent_id(),
            CancellationToken::new(),
            CancellationToken::new(),
        );
        let pending = {
            let (gate, third) = (Arc::clone(&gate), third.clone());
            tokio::spawn(async move {
                run_committed(&gate, &third, &stop, "sleep", long_running(), Vec::new()).await
            })
        };
        while gate.in_flight(&third) == 0 {
            assert!(!pending.is_finished(), "the process did not start");
            tokio::task::yield_now().await;
        }
        let revocation = revoke(&gate, &third);
        let result = tokio::time::timeout(Duration::from_secs(20), pending)
            .await
            .expect("the process is ended")
            .expect("joined");
        assert!(
            matches!(result, Err(AgentLaunchError::Revoked { .. })),
            "{:?}",
            result.as_ref().err()
        );
        let report = tokio::time::timeout(Duration::from_secs(5), revocation.drain())
            .await
            .expect("drained");
        assert_eq!(report.drained, 1);

        // Cancelled by the caller instead.
        let fourth = activation("acme.board", "a4");
        let gate = published_gate(&fourth);
        let cancel = CancellationToken::new();
        let stop = Stop::new(agent_id(), cancel.clone(), CancellationToken::new());
        let pending = {
            let (gate, fourth) = (Arc::clone(&gate), fourth.clone());
            tokio::spawn(async move {
                run_committed(&gate, &fourth, &stop, "sleep", long_running(), Vec::new()).await
            })
        };
        while gate.in_flight(&fourth) == 0 {
            assert!(!pending.is_finished(), "the process did not start");
            tokio::task::yield_now().await;
        }
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(20), pending)
            .await
            .expect("the process is ended")
            .expect("joined");
        assert!(
            matches!(result, Err(AgentLaunchError::Cancelled)),
            "{:?}",
            result.as_ref().err()
        );
        assert_eq!(gate.in_flight(&fourth), 0);
    }
}
