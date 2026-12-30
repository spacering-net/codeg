//! Install, upgrade and uninstall of the agents; install progress events.

use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use super::*;

pub(super) const AGENT_INSTALL_EVENT: &str = "app://agent-install";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentInstallEventKind {
    Started,
    Log,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentInstallEvent {
    pub task_id: String,
    pub kind: AgentInstallEventKind,
    pub payload: String,
}

pub(super) fn emit_agent_install_event(
    emitter: &EventEmitter,
    task_id: &str,
    kind: AgentInstallEventKind,
    payload: impl Into<String>,
) {
    crate::web::event_bridge::emit_event(
        emitter,
        AGENT_INSTALL_EVENT,
        AgentInstallEvent {
            task_id: task_id.to_string(),
            kind,
            payload: payload.into(),
        },
    );
}

pub(super) fn is_version_like(value: &str) -> bool {
    value.chars().any(|c| c.is_ascii_digit()) && value.contains('.')
}

pub(super) fn normalize_version_candidate(value: &str) -> Option<String> {
    let normalized = value.trim().trim_start_matches('v');
    if is_version_like(normalized) {
        Some(normalized.to_string())
    } else {
        None
    }
}

pub(super) fn version_from_package_spec(package: &str) -> Option<String> {
    let (_, maybe_version) = package.rsplit_once('@')?;
    let version = maybe_version.trim();
    if version.is_empty() || version.eq_ignore_ascii_case("latest") {
        return None;
    }
    normalize_version_candidate(version)
}

pub fn package_name_from_spec(package: &str) -> String {
    let normalized = package.trim();
    if normalized.is_empty() {
        return String::new();
    }

    if let Some(index) = normalized.rfind('@') {
        if index > 0 {
            let version_part = normalized[index + 1..].trim();
            if !version_part.is_empty() {
                return normalized[..index].to_string();
            }
        }
    }

    normalized.to_string()
}

/// Validate and normalize a user-supplied custom version for install.
///
/// Stricter than [`normalize_version_candidate`]: tolerates a leading `v`/`V`,
/// then requires the first character to be a digit and the rest to be drawn from
/// `[0-9A-Za-z.-+]` (covers semver pre-release/build metadata and calendar
/// versions like `2026.5.20`). This rejects npm dist-tags (`latest`, `next`) and
/// anything containing whitespace, `@`, or path separators, so the result is
/// safe to interpolate into an npm package spec (`name@<v>`) and to substitute
/// into a binary download URL. Returns the version without the leading `v`.
pub fn sanitize_custom_version(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let normalized = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let mut chars = normalized.chars();
    if !chars.next()?.is_ascii_digit() {
        return None;
    }
    // Require a dotted version (e.g. `1.2.3`) so the validator agrees with the
    // detection fallback `version_from_package_spec`, which needs a `.` — and so
    // a "custom version" is a concrete version rather than an npm range (`2`).
    if !normalized.contains('.') {
        return None;
    }
    let all_allowed = normalized
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
    all_allowed.then(|| normalized.to_string())
}

/// Build the `npm install -g` spec for an agent.
///
/// `version_override` of `None` or all-whitespace yields the registry-pinned
/// `package` spec unchanged (current behavior). A non-empty override is
/// validated via [`sanitize_custom_version`] and combined with the registry
/// package *name* (its pinned version is dropped) to form `name@<version>`. An
/// override that fails validation is rejected with an error.
pub(super) fn build_npm_install_spec(
    package: &str,
    version_override: Option<&str>,
) -> Result<String, AcpError> {
    match version_override {
        Some(raw) if !raw.trim().is_empty() => {
            let version = sanitize_custom_version(raw).ok_or_else(|| {
                AcpError::protocol(format!("invalid custom version: {}", raw.trim()))
            })?;
            Ok(format!("{}@{version}", package_name_from_spec(package)))
        }
        _ => Ok(package.to_string()),
    }
}

/// Substitute a custom version into a registry binary download URL by replacing
/// every occurrence of the registry version string. The registry version is
/// embedded in the GitHub release URL (the path tag, and for some agents the
/// asset filename), so a plain replace yields the URL for the requested version
/// — assuming the upstream release reuses the same asset-naming convention.
pub fn apply_custom_version_to_url(
    url: &str,
    registry_version: &str,
    custom_version: &str,
) -> String {
    url.replace(registry_version, custom_version)
}

/// Pre-fetch a `Uvx` agent's pinned package into uvx's cache by running
/// `uvx --from <package> <cmd> --version`, so the first real connect doesn't
/// pay the download cost. Streams progress to the install event stream.
pub(super) async fn prewarm_uvx_agent(
    agent_name: &str,
    package: &str,
    cmd: &str,
    python: Option<&str>,
    task_id: &str,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    // uv must already be installed; provision it separately via the "Install
    // uv" preflight action. We deliberately do NOT auto-install it here so the
    // two steps stay separate — the Settings UI disables this agent-install
    // action until uv is ready, so a normal user never reaches this error.
    let uvx = resolve_uvx_command().ok_or_else(|| {
        AcpError::SdkNotInstalled("uv is not installed; install the uv runtime first".to_string())
    })?;
    let python_args = uvx_python_args(python);
    let python_display = if python_args.is_empty() {
        String::new()
    } else {
        format!("{} ", python_args.join(" "))
    };
    emit_agent_install_event(
        emitter,
        task_id,
        AgentInstallEventKind::Log,
        format!("$ uvx {python_display}--from {package} {cmd} --version"),
    );
    let output = crate::process::tokio_command(&uvx)
        .args(&python_args)
        .arg("--from")
        .arg(package)
        .arg(cmd)
        .arg("--version")
        .output()
        .await
        .map_err(|e| AcpError::SpawnFailed(format!("failed to run uvx: {e}")))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    for line in stderr.lines().chain(stdout.lines()) {
        if !line.trim().is_empty() {
            emit_agent_install_event(
                emitter,
                task_id,
                AgentInstallEventKind::Log,
                line.to_string(),
            );
        }
    }
    if !output.status.success() {
        return Err(AcpError::protocol(format!(
            "uvx prepare for {agent_name} failed: {}",
            stderr.lines().last().unwrap_or("unknown error")
        )));
    }
    Ok(())
}

/// The refusal every install / upgrade / uninstall entry point returns for a
/// [`registry::AgentDistribution::System`] agent. The Settings page never
/// offers those actions for one (it has no version card to hang them on), so
/// this is the backstop for a direct API call — and it names where the user
/// CAN manage the install instead of a bare "unsupported".
pub(super) fn system_agent_is_user_managed(name: &str, install_url: &str) -> AcpError {
    AcpError::protocol(format!(
        "{name} is installed and updated by its own installer ({install_url}); \
         codeg launches that install and does not install, upgrade or remove it"
    ))
}

type FolderLock = Arc<tokio::sync::Mutex<()>>;

/// One lock per agent, for the folder of its downloaded versions.
static DOWNLOADED: LazyLock<Mutex<HashMap<AgentType, FolderLock>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Waits until no version of `agent_type` is being downloaded or removed: two
/// downloads of one version write to the same place, and one that replaces the
/// others would take a download's folder away.
async fn downloaded_versions(agent_type: AgentType) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = Arc::clone(
        DOWNLOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(agent_type)
            .or_default(),
    );
    lock.lock_owned().await
}

/// Download `agent_type`'s program. The recommended version joins the ones
/// that are there; one asked for by number takes their place, once it is
/// there itself.
#[codeg_macros::boxed_async]
pub async fn acp_download_agent_binary_core(
    agent_type: AgentType,
    version_override: Option<String>,
    task_id: String,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    emit_agent_install_event(emitter, &task_id, AgentInstallEventKind::Started, "");

    let meta = registry::get_agent_meta(agent_type);
    let result = match meta.distribution {
        registry::AgentDistribution::Binary {
            version,
            cmd,
            platforms,
            ..
        } => {
            // A custom version substitutes into the pinned download URL and the
            // cache key; `None`/empty keeps the registry-pinned version.
            let custom = match version_override.as_deref() {
                Some(raw) if !raw.trim().is_empty() => {
                    let sanitized = sanitize_custom_version(raw).ok_or_else(|| {
                        AcpError::protocol(format!("invalid custom version: {}", raw.trim()))
                    })?;
                    // Asking for the version that is already pinned is a normal
                    // install, not a custom one. Keeping it as `Some` would make
                    // the substitution below a no-op and trip the "not
                    // templatable" refusal on the one request that is trivially
                    // satisfiable — and would drop the registry's digest for a
                    // URL that has not changed.
                    (sanitized != version).then_some(sanitized)
                }
                _ => None,
            };

            let platform = registry::current_platform();
            let fallback = platforms
                .iter()
                .find(|p| p.platform == platform)
                .ok_or_else(|| {
                    AcpError::PlatformNotSupported(format!(
                        "{} is not available on {platform}",
                        meta.name
                    ))
                })?;

            let effective_version = custom.as_deref().unwrap_or(version);
            let archive_url = match &custom {
                Some(c) => {
                    let substituted = apply_custom_version_to_url(fallback.url, version, c);
                    // The substitution is the whole mechanism: when the pinned
                    // version is not a substring of the URL, asking for another
                    // one downloads the SAME archive and caches it under the
                    // requested number, so `installed_version` reports a build
                    // that was never fetched. Refuse instead of lying — the UI
                    // hides the control for these agents
                    // (`supports_custom_version`), and this is the backstop for
                    // a direct API call.
                    if substituted == fallback.url {
                        return Err(AcpError::protocol(format!(
                            "{} publishes no version-templated download URL, so it cannot install \
                             a custom version ({c}); its pinned build is {version}",
                            meta.name
                        )));
                    }
                    substituted
                }
                None => fallback.url.to_string(),
            };

            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Log,
                format!(
                    "Downloading {} v{effective_version} for {platform}",
                    meta.name
                ),
            );

            let _versions = downloaded_versions(agent_type).await;
            let emitter_clone = emitter.clone();
            let task_id_clone = task_id.clone();
            let _ = binary_cache::ensure_binary_for_agent_with_progress(
                agent_type,
                effective_version,
                &archive_url,
                cmd,
                // A custom version rewrites the URL, so the registry's digest
                // no longer describes what we are about to fetch — only verify
                // against the pinned release.
                custom.is_none().then_some(fallback.sha256).flatten(),
                move |msg| {
                    emit_agent_install_event(
                        &emitter_clone,
                        &task_id_clone,
                        AgentInstallEventKind::Log,
                        msg,
                    );
                },
            )
            .await?;
            // The newest one there is would be launched, not the one asked
            // for. A download that fails takes nothing away.
            if version_override.is_some_and(|raw| !raw.trim().is_empty()) {
                binary_cache::clear_other_versions(agent_type, effective_version)?;
            }
            crate::readiness::agent_installed(agent_type).await;
            emit_acp_agents_updated(emitter, "binary_downloaded", Some(agent_type));
            Ok(())
        }
        registry::AgentDistribution::Npx { .. } => Err(AcpError::protocol(
            "download is only supported for binary agents",
        )),
        registry::AgentDistribution::Uvx { .. } | registry::AgentDistribution::Native { .. } => {
            Err(AcpError::protocol(
                "download is only supported for binary agents",
            ))
        }
        registry::AgentDistribution::System { install_url, .. } => {
            Err(system_agent_is_user_managed(meta.name, install_url))
        }
    };

    match &result {
        Ok(()) => {
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Completed,
                format!("{} installed successfully", meta.name),
            );
        }
        Err(e) => {
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Failed,
                e.to_string(),
            );
        }
    }
    result
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_download_agent_binary(
    agent_type: AgentType,
    version: Option<String>,
    task_id: String,
    app: tauri::AppHandle,
) -> Result<(), AcpError> {
    let emitter = EventEmitter::from_app(&app);
    acp_download_agent_binary_core(agent_type, version, task_id, &emitter).await
}

/// Upper bound on a vendor updater run. Generous — it downloads a full build
/// (Kiro's are 150–360 MB) — but bounded, so a wedged updater cannot hold the
/// Settings page's package lock forever.
pub(super) const SYSTEM_UPDATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Run `program args…`, streaming every stdout/stderr line as an install-log
/// event. Returns whether it exited successfully, plus its stderr for the error
/// message. Killed (and reported as a failure) past `timeout`.
pub(super) async fn run_streaming_command(
    program: &std::path::Path,
    args: &[&str],
    task_id: &str,
    emitter: &EventEmitter,
    timeout: std::time::Duration,
) -> Result<(bool, String), AcpError> {
    use tokio::io::BufReader;

    let mut cmd = crate::process::tokio_command(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| AcpError::protocol(format!("failed to spawn {}: {e}", program.display())))?;

    let pump = |reader: Option<Box<dyn tokio::io::AsyncRead + Unpin + Send>>| {
        let emitter = emitter.clone();
        let task_id = task_id.to_string();
        tokio::spawn(async move {
            match reader {
                Some(reader) => {
                    crate::process::collect_lines_lossy(BufReader::new(reader), |line| {
                        emit_agent_install_event(&emitter, &task_id, AgentInstallEventKind::Log, line);
                    })
                    .await
                }
                None => String::new(),
            }
        })
    };
    let stdout = pump(child.stdout.take().map(|s| Box::new(s) as _));
    let stderr = pump(child.stderr.take().map(|s| Box::new(s) as _));

    let run = async {
        let (_, stderr) = tokio::join!(stdout, stderr);
        let status = child.wait().await;
        (status, stderr.unwrap_or_default())
    };
    match tokio::time::timeout(timeout, run).await {
        Ok((Ok(status), stderr)) => Ok((status.success(), stderr)),
        Ok((Err(e), _)) => Err(AcpError::protocol(format!(
            "failed to wait for {}: {e}",
            program.display()
        ))),
        Err(_) => Err(AcpError::protocol(format!(
            "{} did not finish within {} minutes",
            program.display(),
            timeout.as_secs() / 60
        ))),
    }
}

/// Upgrade a [`registry::AgentDistribution::System`] agent in place through
/// the vendor's own updater (`update_args` — `kiro-cli update
/// --non-interactive` for Kiro), streaming its output on the shared
/// agent-install topic like every other install action. The install stays the
/// user's own: the same copy their terminal runs is the one updated, and codeg
/// still launches whatever `<cmd>` resolves to afterwards.
///
/// An updater that finds nothing newer also succeeds; the re-probed version is
/// what tells the caller whether anything changed. Sessions already running
/// keep the build they started with until they reconnect.
#[codeg_macros::boxed_async]
pub async fn acp_update_system_agent_core(
    agent_type: AgentType,
    task_id: String,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<Option<String>, AcpError> {
    emit_agent_install_event(emitter, &task_id, AgentInstallEventKind::Started, "");
    let meta = registry::get_agent_meta(agent_type);

    let result: Result<Option<String>, AcpError> = async {
        let registry::AgentDistribution::System {
            cmd,
            update_args,
            install_url,
            ..
        } = meta.distribution
        else {
            return Err(AcpError::protocol(format!(
                "{} is not updated through its own CLI",
                meta.name
            )));
        };
        let Some(update_args) = update_args else {
            return Err(system_agent_is_user_managed(meta.name, install_url));
        };
        // INVARIANT: "is not installed" is the stable substring the frontend
        // matches to surface its install prompt (see `verify_agent_installed`).
        let bin = resolve_system_agent_binary_for(agent_type, cmd).ok_or_else(|| {
            AcpError::SdkNotInstalled(format!(
                "{} is not installed. Please install it in Agent Settings.",
                meta.name
            ))
        })?;
        emit_agent_install_event(
            emitter,
            &task_id,
            AgentInstallEventKind::Log,
            format!("$ {} {}", bin.display(), update_args.join(" ")),
        );
        let (success, stderr) =
            run_streaming_command(&bin, update_args, &task_id, emitter, SYSTEM_UPDATE_TIMEOUT)
                .await?;
        if !success {
            let detail = stderr.trim();
            return Err(AcpError::protocol(if detail.is_empty() {
                format!("{} update failed", meta.name)
            } else {
                format!("{} update failed: {detail}", meta.name)
            }));
        }
        // The probe cache is keyed by the binary's mtime, so an update that
        // replaced it is re-probed rather than served the old answer.
        let version = system_probed_version(agent_type, &bin, None).await;
        agent_setting_service::set_installed_version(&db.conn, agent_type, version.clone())
            .await
            .map_err(|e| AcpError::protocol(e.to_string()))?;
        emit_acp_agents_updated(emitter, "system_agent_updated", Some(agent_type));
        Ok(version)
    }
    .await;

    match &result {
        Ok(version) => emit_agent_install_event(
            emitter,
            &task_id,
            AgentInstallEventKind::Completed,
            match version {
                Some(v) => format!("{} {v}", meta.name),
                None => meta.name.to_string(),
            },
        ),
        Err(e) => emit_agent_install_event(
            emitter,
            &task_id,
            AgentInstallEventKind::Failed,
            e.to_string(),
        ),
    }
    result
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_update_system_agent(
    agent_type: AgentType,
    task_id: String,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<Option<String>, AcpError> {
    let emitter = EventEmitter::from_app(&app);
    acp_update_system_agent_core(agent_type, task_id, &db, &emitter).await
}

/// Provision ONLY the uv toolchain (uvx) into codeg's cache — independent of
/// installing any `Uvx` agent's package. Streams progress over the shared
/// agent-install event stream so the Settings page shows a live log. Backs the
/// uv preflight check's "Install uv" fix. After this succeeds,
/// `resolve_uvx_command()` resolves the cached uvx, so a subsequent preflight /
/// agent-status reports uv as available.
#[codeg_macros::boxed_async]
pub async fn acp_install_uv_tool_core(
    task_id: String,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    emit_agent_install_event(emitter, &task_id, AgentInstallEventKind::Started, "");

    let emitter_clone = emitter.clone();
    let task_id_clone = task_id.clone();
    let result = crate::acp::binary_cache::ensure_uv_tool(move |msg| {
        emit_agent_install_event(
            &emitter_clone,
            &task_id_clone,
            AgentInstallEventKind::Log,
            msg.to_string(),
        );
    })
    .await
    .map(|_| ());

    match &result {
        Ok(()) => {
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Completed,
                "uv runtime installed successfully".to_string(),
            );
            // uv is shared across all uvx agents, so its arrival flips their
            // availability — notify every client to refetch the agent list.
            emit_acp_agents_updated(emitter, "uv_installed", None);
        }
        Err(e) => {
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Failed,
                e.to_string(),
            );
        }
    }
    result
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_install_uv_tool(
    task_id: String,
    app: tauri::AppHandle,
) -> Result<(), AcpError> {
    let emitter = EventEmitter::from_app(&app);
    acp_install_uv_tool_core(task_id, &emitter).await
}

#[codeg_macros::boxed_async]
pub async fn acp_prepare_npx_agent_core(
    agent_type: AgentType,
    registry_version: Option<String>,
    version_override: Option<String>,
    clean_first: bool,
    task_id: String,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<String, AcpError> {
    emit_agent_install_event(emitter, &task_id, AgentInstallEventKind::Started, "");

    let meta = registry::get_agent_meta(agent_type);
    let result = prepare_npx_agent(
        agent_type,
        registry_version,
        version_override,
        clean_first,
        &task_id,
        db,
        emitter,
    )
    .await;

    match &result {
        Ok(version) => {
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Completed,
                format!("{} v{version} installed successfully", meta.name),
            );
        }
        // Over, and nothing failed.
        Err(e) if was_cancelled(e) => {
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Completed,
                "Cancelled",
            );
        }
        Err(e) => {
            // When clean_first was true the uninstall step may already have
            // succeeded by the time install failed, leaving the DB pointing at
            // a version that no longer exists on disk. Resync the DB to the
            // actual filesystem state so the UI doesn't mislead the user into
            // thinking they can connect.
            if clean_first {
                let detected = detect_local_version(agent_type).await;
                if let Err(sync_err) =
                    agent_setting_service::set_installed_version(&db.conn, agent_type, detected)
                        .await
                {
                    tracing::error!(target: "codeg_lib::commands::acp", 
                        "[acp] failed to resync installed_version after clean upgrade failure: {sync_err}"
                    );
                }
                emit_acp_agents_updated(emitter, "npx_prepare_failed", Some(agent_type));
            }
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Failed,
                e.to_string(),
            );
        }
    }
    result
}

/// [`acp_prepare_npx_agent_core`] without what is told and put right when it
/// is over.
async fn prepare_npx_agent(
    agent_type: AgentType,
    registry_version: Option<String>,
    version_override: Option<String>,
    clean_first: bool,
    task_id: &str,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<String, AcpError> {
    let meta = registry::get_agent_meta(agent_type);
    match meta.distribution {
        registry::AgentDistribution::Npx { package, cmd, .. } => {
            // `version_override` of None/empty keeps the registry-pinned spec;
            // a custom version installs `<name>@<version>` instead.
            let install_spec = build_npm_install_spec(package, version_override.as_deref())?;
            let _npm = npm_global().await;

            let default = agent_setting_service::AgentDefaultInput {
                agent_type,
                registry_id: registry::registry_id_for(agent_type).to_string(),
                default_sort_order: i32::MAX / 2,
            };
            agent_setting_service::ensure_defaults(&db.conn, &[default])
                .await
                .map_err(|e| AcpError::protocol(e.to_string()))?;

            let existing = agent_setting_service::get_by_agent_type(&db.conn, agent_type)
                .await
                .ok()
                .flatten()
                .and_then(|m| m.installed_version);

            // What is there goes only once the new one is on this computer: a
            // download that fails leaves the agent as it was.
            if clean_first {
                download_npm_package_streaming(&install_spec, task_id, emitter).await?;
                crate::readiness::agent_replacing(agent_type);
            }

            // Best-effort uninstall before reinstall. Forces npm to re-resolve
            // the dependency graph from scratch, which is required for
            // platform-specific optionalDependencies (e.g. native CLI binaries
            // shipped as `<pkg>-darwin-x64`) to be picked up after an upgrade.
            // Failures here are logged and swallowed so we still attempt the
            // install — for example when nothing is currently installed.
            // A bootstrap wrapper has none of those, and its install downloads
            // on: npm puts the version before back when that fails, if it is
            // still there.
            if clean_first && !npm_package_bootstraps_runtime(&install_spec) {
                let package_name = package_name_from_spec(package);
                emit_agent_install_event(
                    emitter,
                    task_id,
                    AgentInstallEventKind::Log,
                    format!("$ npm uninstall -g {package_name} (clean reinstall)"),
                );
                if let Err(e) = uninstall_npm_global_package(package).await {
                    emit_agent_install_event(
                        emitter,
                        task_id,
                        AgentInstallEventKind::Log,
                        format!("(warning) uninstall step failed, continuing: {e}"),
                    );
                }
            }

            emit_agent_install_event(
                emitter,
                task_id,
                AgentInstallEventKind::Log,
                format!("Installing {} ({install_spec})", meta.name),
            );
            install_npm_global_package_streaming(&install_spec, clean_first, task_id, emitter)
                .await
                .map_err(|e| annotate_npm_bootstrap_failure(&install_spec, e))?;

            // For a bootstrap-wrapper package (hermes-agent), npm metadata
            // existing does NOT mean the agent can run: a skipped or broken
            // postinstall leaves a shim that exits "runtime is not ready".
            // Verify the binary a launch would resolve actually answers
            // `--version` BEFORE recording success — the same resolution
            // order connect uses, so an official-installer CLI (on PATH or in
            // `~/.local/bin`) legitimately satisfies the check. Without this,
            // a broken install is recorded as installed and only fails at
            // connect time with an opaque error.
            if npm_package_bootstraps_runtime(&install_spec) {
                emit_agent_install_event(
                    emitter,
                    task_id,
                    AgentInstallEventKind::Log,
                    format!("Verifying the {} runtime...", meta.name),
                );
                let runtime_ok = match resolve_npx_command_for(agent_type, cmd).await {
                    Some(bin) => system_probed_version(agent_type, &bin, None)
                        .await
                        .is_some(),
                    None => false,
                };
                if !runtime_ok {
                    return Err(AcpError::protocol(format!(
                        "{} installed, but its runtime did not bootstrap (`{cmd} --version` \
                         does not answer). If your npm config sets ignore-scripts, allow \
                         scripts for this package and reinstall; otherwise retry, or use \
                         the official installer and codeg will pick up the PATH `{cmd}`.",
                        meta.name
                    )));
                }
            }

            emit_agent_install_event(
                emitter,
                task_id,
                AgentInstallEventKind::Log,
                "Detecting installed version...",
            );
            let resolved = detect_local_version(agent_type)
                .await
                .or_else(|| version_from_package_spec(&install_spec))
                .or_else(|| {
                    registry_version
                        .as_deref()
                        .and_then(normalize_version_candidate)
                })
                .or(existing)
                .ok_or_else(|| {
                    AcpError::protocol(
                        "npm global install succeeded but failed to determine local version",
                    )
                })?;

            agent_setting_service::set_installed_version(
                &db.conn,
                agent_type,
                Some(resolved.clone()),
            )
            .await
            .map_err(|e| AcpError::protocol(e.to_string()))?;

            crate::readiness::agent_installed(agent_type).await;
            emit_acp_agents_updated(emitter, "npx_prepared", Some(agent_type));

            // Installed, but no launch would start it.
            let is_started = version_from_package_spec(&install_spec).as_ref() == Some(&resolved);
            let program = match is_started {
                true => None,
                false => resolve_npx_command_for(agent_type, cmd).await,
            };
            if let Some(program) = program {
                let unused = unused_npm_install(agent_type, cmd, package, &program, true).await;
                if let Some(version) = unused {
                    // INVARIANT: "which it finds first" is matched by the
                    // frontend (`src/lib/agent-install-error.ts`).
                    return Err(AcpError::protocol(format!(
                        "{} {version} was installed, but Codeg starts {} (version {resolved}), \
                         which it finds first. Remove or rename that one to use {version}.",
                        meta.name,
                        program.display()
                    )));
                }
            }
            Ok(resolved)
        }
        registry::AgentDistribution::Binary { .. } => Err(AcpError::protocol(
            "prepare is only supported for npx agents",
        )),
        registry::AgentDistribution::System { install_url, .. } => {
            Err(system_agent_is_user_managed(meta.name, install_url))
        }
        registry::AgentDistribution::Uvx {
            package,
            cmd,
            version,
            python,
            ..
        } => {
            let default = agent_setting_service::AgentDefaultInput {
                agent_type,
                registry_id: registry::registry_id_for(agent_type).to_string(),
                default_sort_order: i32::MAX / 2,
            };
            agent_setting_service::ensure_defaults(&db.conn, &[default])
                .await
                .map_err(|e| AcpError::protocol(e.to_string()))?;

            // Pre-fetch the pinned package into uvx's cache so the first
            // connect doesn't pay the download cost. The version is pinned in
            // the package spec, so `version_override` does not apply here.
            prewarm_uvx_agent(meta.name, package, cmd, python, task_id, emitter).await?;

            let resolved = version.to_string();
            binary_cache::mark_uvx_agent_prepared(agent_type, &resolved)?;
            agent_setting_service::set_installed_version(
                &db.conn,
                agent_type,
                Some(resolved.clone()),
            )
            .await
            .map_err(|e| AcpError::protocol(e.to_string()))?;
            crate::readiness::agent_installed(agent_type).await;
            emit_acp_agents_updated(emitter, "uvx_prepared", Some(agent_type));
            Ok(resolved)
        }
        // Versions sit side by side and a new one is switched to only once it
        // runs, so there is nothing to clean first.
        registry::AgentDistribution::Native { .. } => match native_service(agent_type) {
            Ok((service, cli)) => {
                install_native_cli(
                    &service,
                    cli,
                    version_override.as_deref(),
                    task_id,
                    db,
                    emitter,
                )
                .await
            }
            Err(e) => Err(e),
        },
    }
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_prepare_npx_agent(
    agent_type: AgentType,
    registry_version: Option<String>,
    version: Option<String>,
    clean_first: Option<bool>,
    task_id: String,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<String, AcpError> {
    let emitter = EventEmitter::from_app(&app);
    acp_prepare_npx_agent_core(
        agent_type,
        registry_version,
        version,
        clean_first.unwrap_or(false),
        task_id,
        &db,
        &emitter,
    )
    .await
}

/// A binary agent's or a native CLI's "installed" version can come from the
/// user's OWN install (the status/list paths probe it when codeg has no copy),
/// so Settings offers Uninstall for it too. Clearing codeg's removes nothing
/// then, and reporting success would be a lie the next refresh tells on — the
/// user's copy is detected again. Refuse the way a `System` agent's uninstall
/// does, naming what is still there, and keep the recorded version.
pub(super) fn binary_uninstall_left_user_install(
    name: &str,
    had_cached: bool,
    system: Option<PathBuf>,
) -> Option<AcpError> {
    if had_cached {
        return None;
    }
    let system = system?;
    Some(AcpError::protocol(format!(
        "{name} is not installed by codeg: the copy it runs is your own install at {}. \
         Remove it with the tool you installed it with",
        system.display()
    )))
}

pub async fn acp_uninstall_agent_core(
    agent_type: AgentType,
    task_id: String,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    emit_agent_install_event(emitter, &task_id, AgentInstallEventKind::Started, "");

    let meta = registry::get_agent_meta(agent_type);
    emit_agent_install_event(
        emitter,
        &task_id,
        AgentInstallEventKind::Log,
        format!("Uninstalling {}...", meta.name),
    );
    crate::readiness::agent_removing(agent_type);

    let result: Result<(), AcpError> = async {
        // The version launches still run afterwards.
        let mut left = None;
        match meta.distribution {
            registry::AgentDistribution::Binary { cmd, .. } => {
                let _versions = downloaded_versions(agent_type).await;
                // The read-only probe, not `find_best_cached_binary_for_agent`:
                // that one also patches Cursor's bundle, pointless right
                // before deleting it.
                let had_cached = binary_cache::detect_installed_version(agent_type, cmd)
                    .ok()
                    .flatten()
                    .is_some();
                // Cleared regardless: an incomplete version directory is
                // still codeg's to reclaim.
                binary_cache::clear_agent_cache(agent_type)?;
                if let Some(err) = binary_uninstall_left_user_install(
                    meta.name,
                    had_cached,
                    resolve_system_agent_binary_for(agent_type, cmd),
                ) {
                    return Err(err);
                }
            }
            registry::AgentDistribution::Npx { package, .. } => {
                let _npm = npm_global().await;
                uninstall_npm_global_package(package).await?;
            }
            registry::AgentDistribution::Uvx { .. } => {
                binary_cache::clear_uvx_agent_prepared(agent_type)?;
            }
            // Removing the user's own install is their installer's job; codeg
            // owns nothing on disk for this agent. Refusing (rather than
            // "succeeding" at nothing) also keeps the DB version below intact,
            // so the agent does not flip to "not installed" while it still is.
            registry::AgentDistribution::System { install_url, .. } => {
                return Err(system_agent_is_user_managed(meta.name, install_url));
            }
            registry::AgentDistribution::Native { .. } => {
                let (service, cli) = native_service(agent_type)?;
                left = uninstall_native_cli(&service, cli).await?;
            }
        }

        agent_setting_service::set_installed_version(&db.conn, agent_type, left)
            .await
            .map_err(|e| AcpError::protocol(e.to_string()))?;
        emit_acp_agents_updated(emitter, "agent_uninstalled", Some(agent_type));
        Ok(())
    }
    .await;

    match &result {
        Ok(()) => {
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Completed,
                format!("{} uninstalled successfully", meta.name),
            );
        }
        Err(e) => {
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Failed,
                e.to_string(),
            );
        }
    }
    result
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_uninstall_agent(
    agent_type: AgentType,
    task_id: String,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<(), AcpError> {
    let emitter = EventEmitter::from_app(&app);
    acp_uninstall_agent_core(agent_type, task_id, &db, &emitter).await
}
