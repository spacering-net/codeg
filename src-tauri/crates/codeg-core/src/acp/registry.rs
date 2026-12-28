pub use codeg_history::acp::registry::*;

use crate::models::agent::AgentType;

#[derive(Debug, Clone)]
pub enum AgentDistribution {
    Npx {
        version: &'static str,
        package: &'static str,
        /// The command name provided by this npx package (e.g. "gemini", "openclaw").
        cmd: &'static str,
        args: &'static [&'static str],
        env: &'static [(&'static str, &'static str)],
        /// Minimum Node.js version required, e.g. "22.12.0". None means no specific requirement.
        node_required: Option<&'static str>,
    },
    Binary {
        version: &'static str,
        /// Command name on PATH (fallback launch + `which` probes). For
        /// single-file archives this is also the file name copied out of the
        /// archive into the cache. On Windows a bare command (every built-in)
        /// gets `.exe` appended, while one that already ends in `.exe` (a
        /// custom agent's registry entry) is used as-is: see
        /// `binary_cache::executable_file_name`.
        cmd: &'static str,
        args: &'static [&'static str],
        env: &'static [(&'static str, &'static str)],
        platforms: &'static [PlatformBinary],
        /// `None`: the archive contains one self-contained binary named `cmd`,
        /// which is copied out into the cache (OpenCode). `Some`: the archive
        /// is a whole directory tree that must stay intact (bundled runtime,
        /// e.g. Cursor's agent-cli-package); everything is extracted into the
        /// per-version cache dir and the entry path inside it is launched.
        dir_entry: Option<BinaryDirEntry>,
    },
    /// Python agents launched through `uvx` (the `uv` tool runner), which
    /// fetches + caches the pinned package on first use — analogous to npx.
    /// Used for custom ACP agents distributed as PyPI packages (Hermes shipped
    /// this way through 0.19.0, before upstream retired its PyPI channel and
    /// the registry entry moved to the npm bridge — see `AgentType::Hermes`).
    Uvx {
        version: &'static str,
        /// The `uvx --from` package spec, e.g. "some-agent[extra]==1.2.0".
        package: &'static str,
        /// The console-script entry point to run.
        cmd: &'static str,
        args: &'static [&'static str],
        env: &'static [(&'static str, &'static str)],
        /// Minimum `uv` version required, e.g. "0.5.0". None means no specific requirement.
        uv_required: Option<&'static str>,
        /// Interpreter to pin via `uvx --python <ver>`, e.g. `Some("3.13")`.
        /// `None` lets uvx pick its default interpreter. Set this when the
        /// package (or a transitive dep) does not support the machine's default
        /// Python — uv auto-downloads a managed build of the pinned version.
        python: Option<&'static str>,
        /// Fallback command resolvable on PATH when `uvx` is unavailable —
        /// lets users who installed the agent's own CLI (pipx, `uv tool
        /// install`, an official installer) launch it without `uv`.
        system_cmd: Option<(&'static str, &'static [&'static str])>,
    },
    /// An agent codeg never installs or pins: the vendor ships it only through
    /// an installer of its own (a signed `.dmg`, an `.msi`, a shell script that
    /// also wires up shell integrations), which the binary cache cannot
    /// reproduce. The one supported install is the user's, found on PATH the
    /// way [`AgentDistribution::Binary`]'s system fallback finds a CLI — PATH,
    /// then `~/.local/bin`, then [`binary_system_dirs`] — and the Settings page
    /// points at `install_url` instead of offering an Install button. Its
    /// version is whatever `<cmd> --version` reports.
    ///
    /// UPGRADES go through the vendor's own updater when it has one
    /// (`update_args`), so the copy the user's terminal runs and the copy codeg
    /// launches stay one and the same install.
    System {
        /// Command name on PATH.
        cmd: &'static str,
        args: &'static [&'static str],
        env: &'static [(&'static str, &'static str)],
        /// The vendor's own install instructions.
        install_url: &'static str,
        /// Arguments that make `cmd` update ITSELF in place without prompting,
        /// or `None` when the CLI has no such command (no Upgrade button then).
        update_args: Option<&'static [&'static str]>,
    },
    /// Claude Code, Codex and Pi: the vendor's own CLI, run by a native driver
    /// and never over ACP, so there is no package, argument or variable to
    /// launch here. Which copy runs (the user's own, else the one Codeg
    /// installed beside it) and how Codeg's copy is installed, upgraded and
    /// removed is `runtime_store`'s in `codeg-acp`; its versions are the
    /// catalog's ([`crate::agents::catalog`]).
    Native {
        /// The CLI's command name, e.g. "claude".
        cmd: &'static str,
    },
}

#[derive(Debug, Clone)]
pub struct PlatformBinary {
    pub platform: &'static str,
    pub url: &'static str,
    /// Expected hex SHA-256 of the downloaded archive, verified before the
    /// archive is unpacked; `None` disables the check for that platform.
    ///
    /// Custom agents download from user-supplied URLs, so the ACP registry's
    /// `sha256` is carried through and enforced whenever it is published. Most
    /// built-ins leave it `None`: their URLs are repository constants reviewed
    /// with the code, and several agents publish no digest at all. Antigravity
    /// carries the release's published digests instead — its archives are large
    /// third-party downloads whose bytes nothing else in codeg pins, and the
    /// release page does publish a SHA-256 per asset.
    pub sha256: Option<&'static str>,
}

/// A set of archive-relative paths that differ between platform families
/// (typically only by a `.exe` suffix). Paths are '/'-separated.
#[derive(Debug, Clone, Copy)]
pub struct PlatformFiles {
    pub unix: &'static [&'static str],
    pub windows: &'static [&'static str],
}

impl PlatformFiles {
    pub const NONE: PlatformFiles = PlatformFiles {
        unix: &[],
        windows: &[],
    };

    pub fn for_current_platform(&self) -> &'static [&'static str] {
        if cfg!(windows) {
            self.windows
        } else {
            self.unix
        }
    }
}

/// Launch entry inside an extracted directory-tree archive (see
/// [`AgentDistribution::Binary::dir_entry`]). Paths are relative to the
/// archive root, '/'-separated; `windows` names the `.cmd`/`.bat` shim.
#[derive(Debug, Clone, Copy)]
pub struct BinaryDirEntry {
    pub unix: &'static str,
    pub windows: &'static str,
    /// Files that must sit beside `unix`/`windows` for the install to be
    /// USABLE, not merely present — the cache treats a version dir missing any
    /// of them as not installed, and installing fails loudly rather than
    /// leaving a half-tree behind.
    ///
    /// This is what stops a stale single-file cache from being adopted. Before
    /// an agent becomes a built-in, the same ACP-registry entry can be added as
    /// a CUSTOM agent, and a FLAT archive (`cmd: "./foo"`, no `/`) installs
    /// through the single-file copy-out path — leaving exactly the entry file,
    /// under exactly the same `<registry id>/<version>/<platform>` key the
    /// built-in later uses. Probing for the entry alone would then report that
    /// cache as installed and launch a tree with its helpers missing.
    pub required_siblings: PlatformFiles,
}

impl BinaryDirEntry {
    /// Entry path for the current platform.
    pub fn for_current_platform(&self) -> &'static str {
        if cfg!(windows) {
            self.windows
        } else {
            self.unix
        }
    }
}

#[derive(Debug, Clone)]
pub struct AcpAgentMeta {
    pub agent_type: AgentType,
    /// 是否经 ACP 线缆（session/new 的 `mcpServers` 字段）向该 agent 转发 MCP
    /// 服务器——既包括用户配置的服务器，也包括内置 codeg-mcp 伴生进程。
    /// OpenClaw 拒绝 `mcpServers` 中的任何服务器条目（会使 session/new 失败），
    /// 故置 false。注意空列表 `[]` 仍会按 ACP schema 序列化、OpenClaw 可接受——
    /// 闸门只是保证该列表对 OpenClaw 恒为空（不含任何条目）。
    pub supports_mcp: bool,
    pub name: &'static str,
    pub description: &'static str,
    pub distribution: AgentDistribution,
}

impl AcpAgentMeta {
    pub fn registry_version(&self) -> Option<&'static str> {
        match &self.distribution {
            AgentDistribution::Npx { version, .. }
            | AgentDistribution::Binary { version, .. }
            | AgentDistribution::Uvx { version, .. } => Some(*version),
            // Nothing is pinned: the user's own install is the only version.
            AgentDistribution::System { .. } => None,
            // The version Codeg is tested with. The signed compatibility
            // manifest may name a newer one, which is what an install takes.
            AgentDistribution::Native { .. } => crate::agents::catalog::record(self.agent_type)
                .and_then(|record| record.tested_version.as_deref()),
        }
    }

    /// Whether asking for a version other than the pinned one can actually
    /// FETCH that version on this machine.
    ///
    /// Having a `registry_version` does not imply it: a binary agent's custom
    /// install works by substituting the requested version into the pinned
    /// download URL (`apply_custom_version_to_url`), which only produces a
    /// different URL when the pinned version is a substring of it. An agent
    /// whose archives are named after an opaque build id rather than the
    /// release is therefore excluded: the substitution is a no-op, and the
    /// "install 1.2.3" the user asked for would download the SAME bytes and
    /// cache them under the new number. That is worse than refusing —
    /// `installed_version` then reports a build that was never fetched.
    /// Antigravity was that case while Google's ACP-registry archives carried
    /// an opaque build id; its own releases name the archives after the tag, so
    /// it pins a templatable URL now. No built-in agent is the untemplatable
    /// shape today, so the rule is covered by a synthetic entry in the tests
    /// rather than a real one.
    ///
    /// Judged per-platform, because only the current platform's URL is ever
    /// downloaded and a future agent may template one target but not another.
    /// An unsupported platform answers `false` — there is nothing to install.
    ///
    /// Uvx pins its version inside the package spec and the download path
    /// rejects it outright, so it is `false` rather than "ignored silently".
    pub fn supports_custom_version(&self) -> bool {
        match &self.distribution {
            // The vendors keep every release: the runtime store fetches any
            // version it does not refuse (too old, or marked broken).
            AgentDistribution::Npx { .. } | AgentDistribution::Native { .. } => true,
            AgentDistribution::Uvx { .. } | AgentDistribution::System { .. } => false,
            AgentDistribution::Binary {
                version, platforms, ..
            } => platforms
                .iter()
                .find(|p| p.platform == current_platform())
                .is_some_and(|p| p.url.contains(version)),
        }
    }
}

/// The Antigravity CLI release codeg installs and pins.
///
/// Google publishes the CLI as one self-contained binary per target under a
/// plain release tag (`1.6.4`), which is exactly the shape the binary cache
/// installs — the same bytes its own `install.sh` / `install.ps1` fetch.
const ANTIGRAVITY_CLI_VERSION: &str = "1.6.4";

/// The six release archives for [`ANTIGRAVITY_CLI_VERSION`], one per target
/// `current_platform()` can name.
///
/// Every digest is the one the GitHub release publishes for that asset AND was
/// recomputed from the downloaded file; the archives hold exactly one entry,
/// `antigravity` (`antigravity.exe` on Windows) — no wrapper directory, no
/// helper binaries — so the entry installs through the single-file copy-out
/// path (`dir_entry: None`).
///
/// Linux ships a statically linked musl build as well. The glibc one is pinned
/// because it is what Google's own `install.sh` picks on every host that is
/// not musl-based (it switches to `_musl` only when it finds a musl loader),
/// and codeg's own Linux builds are glibc too (see the repository Dockerfile),
/// so a host that runs codeg runs this build.
const ANTIGRAVITY_PLATFORMS: &[PlatformBinary] = &[
    PlatformBinary {
        platform: "darwin-aarch64",
        url: "https://github.com/google-antigravity/antigravity-cli/releases/download/1.6.4/agy_cli_mac_arm64.tar.gz",
        sha256: Some("3efb2d78bd8f0d22fa8114b04c915b242511fe7c857ebba16ab70a7126fa5ad8"),
    },
    PlatformBinary {
        platform: "darwin-x86_64",
        url: "https://github.com/google-antigravity/antigravity-cli/releases/download/1.6.4/agy_cli_mac_x64.tar.gz",
        sha256: Some("9429e0cc40d6c7cca1318101afb1896cfd5ac841b27ae7100b5293fa034ef5d7"),
    },
    PlatformBinary {
        platform: "linux-aarch64",
        url: "https://github.com/google-antigravity/antigravity-cli/releases/download/1.6.4/agy_cli_linux_arm64.tar.gz",
        sha256: Some("eeade1b2b4f13bb950c1eceea202ba3ed3476ddc09a356ee442c711293361564"),
    },
    PlatformBinary {
        platform: "linux-x86_64",
        url: "https://github.com/google-antigravity/antigravity-cli/releases/download/1.6.4/agy_cli_linux_x64.tar.gz",
        sha256: Some("67034c90fbd89a50bf474a1031c2aef8a4af9233ee9bab085a103636cd417ff0"),
    },
    PlatformBinary {
        platform: "windows-aarch64",
        url: "https://github.com/google-antigravity/antigravity-cli/releases/download/1.6.4/agy_cli_windows_arm64.zip",
        sha256: Some("6be256cb9d37cab785113119020a53035896c51cea8f431652ca4518f5c77df1"),
    },
    PlatformBinary {
        platform: "windows-x86_64",
        url: "https://github.com/google-antigravity/antigravity-cli/releases/download/1.6.4/agy_cli_windows_x64.zip",
        sha256: Some("a8b1416142140342d262122c5047fc48a34d7dd8f9f0eb13f7454a5f528b1883"),
    },
];

/// The CLI's own opt-out from its BACKGROUND auto-updater.
///
/// `agy` normally replaces itself during a run: it stages a `<exe dir>/.new`
/// and swaps it in (measured with `agy update`). A managed copy sits inside
/// codeg's per-version cache dir, where a self-replacement would leave the
/// version directory holding bytes that are not the release it is named after —
/// and `.new` litter that nothing ever reclaims. codeg therefore launches its
/// copy with this set, so the pinned build stays the pinned build; upgrading is
/// the Settings page's Install/Upgrade action. (Measured: the explicit
/// `agy update` subcommand ignores it — that is not what this gates.)
///
/// A system install codeg merely falls back to gets the same env, so it is not
/// swapped mid-session either; the user's own `agy` in a terminal still
/// self-updates. The managed copy moves only with this pin — the same policy
/// as Cline (`CLINE_NO_AUTO_UPDATE`) and Grok (`--no-auto-update`): codeg runs
/// the release it was checked against, and keeping the pin close to upstream
/// is what keeps a terminal `agy` (which shares the conversation store and
/// the cached credential) from running far ahead of it.
///
/// Set to `true`, the one value every release honours: through 1.6.1 anything
/// else, `1` included, was ignored (1.6.2 release notes).
const ANTIGRAVITY_DISABLE_AUTO_UPDATE_ENV: &str = "AGY_CLI_DISABLE_AUTO_UPDATE";

/// Where the Settings page sends a user who has no `kiro-cli` yet. The CLI's
/// own `/docs/cli/installation/` redirects here.
const KIRO_INSTALL_URL: &str = "https://kiro.dev/docs/getting-started/installation/";

pub fn current_platform() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "darwin-aarch64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "darwin-x86_64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "linux-aarch64"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux-x86_64"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "windows-aarch64"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "windows-x86_64"
    }
}

/// The twenty-one built-in agents. Excludes user-registered custom agents — use
/// [`all_acp_agents`] for the live set.
pub fn builtin_acp_agents() -> Vec<AgentType> {
    vec![
        AgentType::ClaudeCode,
        AgentType::Codex,
        AgentType::Gemini,
        AgentType::OpenClaw,
        AgentType::OpenCode,
        AgentType::Cline,
        AgentType::Hermes,
        AgentType::CodeBuddy,
        AgentType::KimiCode,
        AgentType::Pi,
        AgentType::Grok,
        AgentType::Cursor,
        AgentType::DeepSeek,
        AgentType::Qoder,
        AgentType::Antigravity,
        AgentType::Kiro,
        AgentType::ZCode,
        AgentType::Trae,
        AgentType::CommandCode,
        AgentType::MiniMaxCode,
        AgentType::Copilot,
    ]
}

/// Every agent codeg can currently drive: the twenty-one built-ins followed by
/// the user's registered custom ACP agents (sorted by id).
pub fn all_acp_agents() -> Vec<AgentType> {
    let mut agents = builtin_acp_agents();
    agents.extend(crate::acp::custom_registry::all());
    agents
}

pub fn from_registry_id(id: &str) -> Option<AgentType> {
    match id {
        "claude-acp" => Some(AgentType::ClaudeCode),
        "codex-acp" => Some(AgentType::Codex),
        "gemini" => Some(AgentType::Gemini),
        "openclaw-acp" => Some(AgentType::OpenClaw),
        "opencode" => Some(AgentType::OpenCode),
        "cline" => Some(AgentType::Cline),
        "hermes" => Some(AgentType::Hermes),
        "codebuddy-code" => Some(AgentType::CodeBuddy),
        "kimi-code" => Some(AgentType::KimiCode),
        "pi-acp" => Some(AgentType::Pi),
        "grok-build" => Some(AgentType::Grok),
        "cursor" => Some(AgentType::Cursor),
        "deepseek-acp" => Some(AgentType::DeepSeek),
        "qoder-cli" => Some(AgentType::Qoder),
        "antigravity-acp" => Some(AgentType::Antigravity),
        "kiro-cli" => Some(AgentType::Kiro),
        "codeg-zcode-acp" => Some(AgentType::ZCode),
        "codeg-trae-cli" => Some(AgentType::Trae),
        "codeg-command-code" => Some(AgentType::CommandCode),
        "codeg-minimax-code" => Some(AgentType::MiniMaxCode),
        "codeg-copilot" => Some(AgentType::Copilot),
        // Only ids the user has actually registered resolve. An unregistered
        // id must stay `None` so the ACP-registry picker still offers it as
        // "addable" rather than treating it as already supported.
        other => crate::acp::custom_registry::is_registered(other)
            .then(|| AgentType::custom(other))
            .flatten(),
    }
}

/// The vendor CLI wrapped by a codeg entry that is really a THIRD-PARTY ACP
/// *adapter*.
///
/// Every other built-in runs the vendor's own CLI, so a user's existing install
/// is found as it is. ZCode is the exception: `zcode` does not speak ACP, so
/// codeg installs a community bridge (`zcode-acp-server`) whose command name
/// has nothing to do with the vendor CLI's, and the bridge needs the official
/// ZCode runtime besides. Preflight and diagnostics probe the vendor CLI too
/// and explain the split, so a user who has `zcode` learns why codeg still says
/// "not installed".
#[derive(Debug, Clone, Copy)]
pub struct AcpAdapterRelation {
    /// The vendor CLI users install themselves, e.g. "zcode".
    pub native_cmd: &'static str,
    /// Display name for that CLI, e.g. "ZCode CLI".
    pub native_label: &'static str,
    /// Config/credential dir BOTH the vendor CLI and the adapter read, so
    /// installing the adapter needs no second login.
    pub shared_config_dir: &'static str,
    /// Home-relative dirs the vendor's own installers use that a GUI app's PATH
    /// commonly lacks. Probed after PATH and the npm global prefix.
    pub extra_dirs: &'static [&'static str],
    /// Where the "learn more" action points.
    pub docs_url: &'static str,
}

/// Adapter relation for an agent, or `None` when codeg runs the vendor's own
/// CLI.
///
/// Adding an entry here changes what preflight/diagnostics report — keep the
/// `acp_adapter_relation_covers_only_wrapper_agents` test in sync.
pub fn acp_adapter_relation(agent_type: AgentType) -> Option<AcpAdapterRelation> {
    match agent_type {
        AgentType::ZCode => Some(AcpAdapterRelation {
            native_cmd: "zcode",
            native_label: "ZCode CLI",
            shared_config_dir: "~/.zcode",
            extra_dirs: &[".local/bin"],
            docs_url: "https://github.com/william0wang/zcode-acp",
        }),
        _ => None,
    }
}

/// Home-relative directories a vendor's OWN installer drops the agent binary
/// into, for agents codeg can also manage itself.
///
/// Distinct from [`AcpAdapterRelation::extra_dirs`], which describes a vendor
/// CLI codeg never launches; these are launchable binaries, just not where a
/// GUI-inherited PATH can see them. OpenCode's official install script uses
/// `INSTALL_DIR=$HOME/.opencode/bin` and appends it to the user's shell rc — a
/// file a desktop app launched from Finder or the Dock never reads, which is
/// exactly how a working install reads as missing.
///
/// Probed after PATH and `~/.local/bin`, so a codeg-managed copy and anything
/// genuinely on PATH still win.
///
/// Npx agents are not listed here: their native-installer fallback (Grok's
/// `~/.grok/bin`) is `npx_native_install` in `commands/acp.rs`.
pub fn binary_system_dirs(agent_type: AgentType) -> &'static [&'static str] {
    match agent_type {
        AgentType::OpenCode => &[".opencode/bin"],
        #[cfg(not(windows))]
        AgentType::MiniMaxCode => &[".minimax-code/bin"],
        #[cfg(windows)]
        AgentType::MiniMaxCode => &[".minimax-code"],
        // `install.ps1` / `install.cmd` put `agy.exe` in
        // `%LOCALAPPDATA%\agy\bin` and add it to the user PATH, which a codeg
        // already running (or launched before the next sign-in) does not see.
        // On macOS and Linux `install.sh` uses `~/.local/bin`, which the
        // system resolver already probes.
        #[cfg(windows)]
        AgentType::Antigravity => &["AppData/Local/agy/bin"],
        _ => &[],
    }
}

/// Minimum adapter version whose `_session/steering` honors the
/// `_meta.steering.idleBehavior = "promptRequired"` opt-in — one of the three
/// gates for codeg's NATIVE live-feedback push channel (synthesized into
/// `SessionState.native_steering_available` at initialize; see
/// `connection.rs::init_advertises_steering`).
///
/// `None` means "never steer natively" even when the adapter advertises
/// `_meta.steering.supported`: an adapter that ignores the opt-in falls back
/// to `startedNewTurn` on the turn-end race — a detached turn no host request
/// owns, which codeg's turn-scoped runtime must never trigger. Claude Code,
/// Codex and Pi steer through their native drivers and never ask this. A
/// custom agent has no policy, whatever its adapter calls itself.
///
/// Honoring the opt-in is necessary but not sufficient: the ACTIVE path must
/// also keep the owning `session/prompt` in flight across the steered work
/// (see the per-arm rationale below).
///
/// The static policy alone is NOT enough — launch prefers a PATH-resolved,
/// user-installed adapter over the pinned npx package (see
/// `commands::acp::acp_get_agent_status_core`, "Launch already prefers the
/// PATH resolution"), so the synthesis must ALSO prove the running binary's
/// `agent_info.version` meets this minimum.
pub fn steering_prompt_required_min_version(agent_type: AgentType) -> Option<&'static str> {
    match agent_type {
        // 0.14.0 adds `_session/steering` (advertised as
        // `_meta.steering.supported` to every client) together with the
        // opt-in: on an idle session `{idleBehavior: "promptRequired"}` answers
        // `{outcome:"promptRequired", reason:"noRunningTurn"}` and starts
        // nothing (measured live with codeg's exact params, no model call). A
        // steer that lands while images are still being admitted for a turn
        // that has meanwhile ended is answered `promptRequired` too, opt-in or
        // not. The ACTIVE path is `agent.steer` → the inbox's `next-step`
        // lane: the note is consumed at the next step boundary of the SAME
        // turn, and `session/prompt` settles only on whole-agent idle plus the
        // persistence flush (`driver.whenIdle`; upstream
        // `tests/steering.spec.ts` asserts one turn across both messages).
        //
        // One narrow window remains (read from source, not measured):
        // `handleSteering` routes on `record.inflight`, which stays set while
        // `whenIdle` awaits the flush AFTER the agent went idle, so a steer in
        // those milliseconds wakes the idle agent into a turn no prompt owns.
        // The note is still consumed and logged, and codeg's out-of-turn guard
        // takes that turn; the window is the flush, not a whole continuation
        // as in claude's #934. A release that answers `promptRequired` once
        // the agent itself is idle closes it, and can raise this floor.
        // Earlier versions advertise no steering at all and stay on the pull
        // channel.
        AgentType::DeepSeek => Some("0.14.0"),
        // Copilot advertises `_meta.steering.supported`. Measured over stdio
        // on 1.0.129: with nothing running it answers `{outcome:
        // "promptRequired", reason: "noRunningTurn"}` and starts nothing,
        // whatever the opt-in says; a steer during a turn is answered
        // `injected`, and the one `session/prompt` settles after the reply to
        // it. The same holds while the prompt only waits for a background
        // command: the note is answered inside it. 1.0.125 is the first
        // release codeg drives this way.
        AgentType::Copilot => Some("1.0.125"),
        // Kimi Code 2.11.0 adds `_session/steering` (#6483, advertised as
        // `_meta.steering.supported`); 2.10.2 advertises nothing and answers
        // the method with -32601. The contract comes without an opt-in: with
        // no prompt of the client's running it answers
        // `{outcome:"promptRequired", reason:"noRunningTurn"}` and starts
        // nothing, which covers a turn Kimi started itself (a background
        // task's notification) and a prompt already cancelled.
        //
        // Measured over stdio with codeg's params against a scripted
        // chat-completions server on the 2.11.0 release. A steer is answered
        // `injected` within a few ms, images and embedded resources included.
        // It cuts a streaming reply at once, ends a blocking `TaskOutput`
        // wait early and waits for any other running tool call; Kimi runs it
        // as a turn of its own, and `session/prompt` answers once, after that
        // turn. Of 180 steers sent around a turn's end, 18 were `injected`
        // and all were answered before the prompt settled; the rest were
        // `promptRequired`, and no reply followed the prompt. A steer sent
        // right behind the prompt joins its first model request.
        //
        // `session/cancel` drops a note Kimi has not taken yet. An
        // open approval, question or plan card does not lose one, whatever
        // the answer.
        AgentType::KimiCode => Some("2.11.0"),
        _ => None,
    }
}

/// Whether this agent's resolved launch recipe runs Cursor's ACP adapter
/// (`cursor-agent … acp`). Custom agents that wrap the same binary as the
/// built-in Cursor entry must advertise the same client capabilities.
pub fn uses_cursor_acp_backend(agent_type: AgentType) -> bool {
    distribution_uses_cursor_acp(&get_agent_meta(agent_type).distribution)
}

fn distribution_uses_cursor_acp(distribution: &AgentDistribution) -> bool {
    match distribution {
        AgentDistribution::Npx { cmd, args, .. }
        | AgentDistribution::Binary { cmd, args, .. }
        | AgentDistribution::System { cmd, args, .. } => launch_spec_uses_cursor_acp(cmd, args),
        AgentDistribution::Uvx {
            cmd,
            args,
            system_cmd,
            ..
        } => {
            launch_spec_uses_cursor_acp(cmd, args)
                || system_cmd.is_some_and(|(c, a)| launch_spec_uses_cursor_acp(c, a))
        }
        AgentDistribution::Native { .. } => false,
    }
}

/// True when the resolved executable basename is `cursor-agent` and the
/// process is launched in ACP mode (`acp` argument present).
fn launch_spec_uses_cursor_acp(cmd: &str, args: &[&str]) -> bool {
    let trimmed = cmd.trim();
    let base = std::path::Path::new(trimmed)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(trimmed);
    base.eq_ignore_ascii_case("cursor-agent") && args.contains(&"acp")
}

/// Where the launch metadata of an agent an extension contributes comes from
/// (`ext~<ext_id>~<agent_id>`, see `codeg_protocol::models::agent`; plan
/// deltas D2). Such an agent is never in [`crate::acp::custom_registry`]:
/// [`get_agent_meta`] and `custom_registry::is_registered` ask this resolver
/// for those ids instead, so every caller sees an active extension's agent as
/// registered, and a disabled one as unregistered.
///
/// Set once, when the extension bridge is installed (`codeg-acp`'s
/// `ext_bridge::install`); unset, every `ext~` id is unregistered.
static EXTENSION_AGENT_META: std::sync::OnceLock<fn(&str) -> Option<AcpAgentMeta>> =
    std::sync::OnceLock::new();

/// Installs the resolver [`extension_agent_meta`] asks. The first call wins.
///
/// The resolver is called synchronously from [`get_agent_meta`] (about 65
/// call sites, some under locks): it must be cheap, must not block, and must
/// return metadata whose `agent_type` is `AgentType::Custom(<the same id>)`.
/// Its `distribution` is only descriptive: an extension agent is never
/// started from it (the launch seam in `codeg-acp`'s `build_agent` runs
/// first).
pub fn set_extension_agent_meta_resolver(resolve: fn(&str) -> Option<AcpAgentMeta>) {
    let _ = EXTENSION_AGENT_META.set(resolve);
}

/// The metadata of `registry_id` when it is an extension agent's id and an
/// active extension contributes it; `None` for every other id, without asking
/// anything (a user's custom ids never reach the resolver).
pub fn extension_agent_meta(registry_id: &str) -> Option<AcpAgentMeta> {
    if !crate::models::agent::is_reserved_extension_agent_id(registry_id) {
        return None;
    }
    EXTENSION_AGENT_META
        .get()
        .and_then(|resolve| resolve(registry_id))
}

pub fn get_agent_meta(agent_type: AgentType) -> AcpAgentMeta {
    if let AgentType::Custom(id) = agent_type {
        return crate::acp::custom_registry::get(id)
            .cloned()
            .or_else(|| extension_agent_meta(id))
            .unwrap_or_else(|| crate::acp::custom_registry::unregistered_meta(id));
    }
    debug_assert_eq!(
        from_registry_id(registry_id_for(agent_type)),
        Some(agent_type)
    );
    match agent_type {
        AgentType::ClaudeCode => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "Claude Code",
            description: "Anthropic's coding agent",
            distribution: AgentDistribution::Native { cmd: "claude" },
        },
        AgentType::Codex => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "Codex CLI",
            description: "OpenAI's coding agent",
            distribution: AgentDistribution::Native { cmd: "codex" },
        },
        AgentType::Gemini => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "Gemini CLI",
            description: "Google's official CLI for Gemini",
            // 0.59.0 → 0.60.0 is a sandbox / path-security release and touches
            // nothing codeg reads. Verified by slicing both bundles on their
            // `// packages/<pkg>/src/<file>.ts` source markers and diffing per
            // source file, after normalising two esbuild artefacts that make an
            // unnormalised diff useless here: identifier renumbering (`fs30` →
            // `fs32`) and inconsistent const-enum inlining (`"proceed_once" /*
            // ProceedOnce */` on one side, `ToolConfirmationOutcome.ProceedOnce`
            // on the other — the dispatcher shows BOTH directions at once, which
            // is what proves it is bundling noise and not a rename). That takes
            // 425 changed files down to 41 real ones.
            //
            // What survives is all sandbox managers (new, per-OS), the
            // extensions registry, MCP OAuth, the policy engine and path
            // security. Of the surfaces codeg depends on:
            //
            // - `loadConversationRecord` (the parser's contract — the four
            //   record kinds) is byte-identical modulo the renumbering.
            // - All four `packages/cli/src/acp/*` files normalise to identical:
            //   the permission option IDs, `toAcpToolKind` and the auth methods
            //   are unchanged.
            // - `tokenLimits.ts` does not appear in the diff at all, so the
            //   1 << 20 window still holds.
            // - `--acp` and `--skip-trust` are both still registered, and the
            //   sandbox is opt-in (`argv.sandbox ?? settings.tools?.sandbox`,
            //   undefined by default), so the launch line is unaffected.
            //
            // One change is worth naming because it is adjacent to us:
            // `mcp-client.ts` now drops MCP-server env entries whose key is in
            // `BLOCKED_EXECUTION_ENVS`. That list is loader/interpreter hijacks
            // (`NODE_OPTIONS`, `LD_PRELOAD`, `DYLD_*`, `PYTHONPATH`, `BASH_ENV`,
            // …); codeg injects `codeg-mcp` with `CODEG_*`, so nothing we send
            // is dropped. `engines.node` stays `>=20`.
            distribution: AgentDistribution::Npx {
                version: "0.60.0",
                package: "@google/gemini-cli@0.60.0",
                cmd: "gemini",
                args: &["--acp", "--skip-trust"],
                env: &[],
                node_required: Some("20.0.0"),
            },
        },
        AgentType::OpenClaw => AcpAgentMeta {
            agent_type,
            // OpenClaw 拒绝 `mcpServers` 中的任何服务器条目（会使 session/new 失败），
            // 故不向其转发任何 MCP 条目（含 codeg-mcp 伴生进程）。详见 supports_mcp 字段注释。
            supports_mcp: false,
            name: "OpenClaw",
            description: "OpenClaw is a personal AI assistant you run on your own devices.",
            distribution: AgentDistribution::Npx {
                version: "2026.9.8",
                package: "openclaw@2026.9.8",
                cmd: "openclaw",
                args: &["acp"],
                env: &[],
                // 2026.9.3 DROPPED the Node 22 lane: `engines.node` went from
                // `>=22.22.3 <23 || >=24.15.0 <25 || >=25.9.0` to
                // `>=24.16.0 <25 || >=26.1.0`, and this is not just metadata —
                // the package ships `node-version.mjs`, a runtime guard both
                // the source and the packaged entry points call, whose
                // `NODE_RELEASE_FLOORS` are literally `{24,16,0}` and
                // `{26,1,0}`. A Node 22 user with the old floor would pass
                // preflight and then hard-fail at launch, so the floor tracks
                // the LOWEST supported release. (codeg's `node_required` is a
                // single minimum, so it cannot express the excluded 25.x and
                // 26.0.x windows.) 2026.9.4 through 2026.9.8 leave that range
                // and those floors untouched (`node-version.mjs` is
                // byte-identical), and the `supports_mcp: false` anchor still
                // reads verbatim: `assertSupportedSessionSetup` throws "ACP
                // bridge mode does not support per-session MCP servers" from
                // `dist/server-*.mjs` at the same 3 call sites (`newSession`,
                // `loadSession`, `resumeSession`), with `acp` registered in
                // `dist/acp-cli-*.mjs`.
                //
                // 2026.9.8 moves nothing codeg touches. Its ACP bridge
                // (`dist/server-*.mjs`) matches 2026.9.7's line for line apart
                // from the order and hashed names of its imports;
                // `dist/acp-cli-*.mjs`, which defines the `--url`, `--session`
                // and `--reset-session` flags codeg passes, is unchanged; and
                // `@agentclientprotocol/sdk` stays at 1.4.0. The one launch-path
                // change is Windows-only: a compile-cache path longer than 200
                // characters now turns the cache off and says so on stderr.
                //
                // 2026.9.7 leaves `initialize` and the update kinds alone and
                // changes two paths codeg only sees through their output. A
                // streamed reply is merged from delta-only gateway frames
                // (`mergeChatStreamMessage`), still reaching codeg as message
                // and thought chunks. And a prompt cut off by a gateway
                // disconnect is now rebuilt from the session's chat history;
                // when that fails, the bridge sends an `agent_message_chunk`
                // "[OpenClaw interruption] Full reply recovery unavailable
                // (<reason>). Check the session history." and fails the
                // `session/prompt` with that message, which codeg reports like
                // any other failed prompt.
                //
                // 2026.9.6's one wire-visible change is ORDER: `session/update`s
                // for a session are now held until that session's
                // `session/new` answer has been written
                // (`AcpSessionNewOrdering`). The ACP SDK writes a result only
                // after its handler returns, so updates sent from inside
                // `session/new` used to reach the wire first. codeg is
                // indifferent to which order it gets: it can only register a
                // session's router once the answer names the id, and anything
                // that arrives before then is parked and replayed into that
                // router (see `acp/agent_session.rs`), so both orders deliver
                // the same updates.
                node_required: Some("24.16.0"),
            },
        },
        AgentType::Cline => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "Cline",
            description: "Autonomous coding agent CLI",
            // 3.0.66 moved cline's build from Bun 1.3.13 to 1.4.2, and from
            // then on its darwin-arm64 binary passes `codesign --verify
            // --strict` (3.0.77's still does, still on Bun 1.4.2). Its
            // darwin-x64 binary fails that check from 3.0.66 through 3.0.77: it
            // keeps the Developer ID signature of Bun's own runtime over a file
            // that no longer matches it; whether macOS kills it was not tested.
            // The earlier pins checked (3.0.55, 3.0.60–3.0.65) all shipped
            // Bun's broken ad-hoc signature (the last, partial page hashed as
            // if zero-padded), and macOS 27 SIGKILLs such a binary when its
            // exit path reads that page (`atexit` → `dladdr`): there even
            // `cline --version` exited 137, and ACP sessions died within a
            // second of `initialize`.
            //
            // 3.0.74 changes one thing on the ACP surface: the `provider`
            // selector's `category` moves from `model` to `_provider` (the
            // Account selector's from `account` to `_account`), so `model` is
            // now the only `category: "model"` option. Before, on a sign-in
            // launch, where codeg leaves the provider selector visible, the
            // provider came first under that category, so the model codeg
            // records for each turn (`current_model_id_from_opts`) was the
            // provider id (`cline`); it is now the model. codeg's own handling of
            // `provider` goes by its id, which did not change.
            // Otherwise `initialize` (`protocolVersion: 1`), `session/new`,
            // `session/load` and prompt turns (text, a `read_files` call with
            // its permission request, failed turns) match 3.0.73 but for the
            // version, as do the session files those turns write. A session
            // still gets thinking only from an explicit `--thinking` (3.0.71
            // made the flag count there, not reasoning saved in cline's
            // provider settings), which codeg does not pass, so it runs with
            // thinking off and no effort. `--acp` still sets
            // `enableAgentTeams: false`, and the SDK still scans a workspace's
            // `.claude/skills`, which codeg's skill spec for Cline lists.
            //
            // What else 3.0.74 changes reaches codeg through its SDK, which went
            // from 0.0.95 to 0.2.0 only so that `@cline/ui` can share its
            // version. A request that fails with a retryable HTTP error is now
            // retried 3 times instead of 5 (live, an HTTP 500 failed the prompt
            // after 4 attempts and about 14 s, where 3.0.73 made 6 attempts over
            // about 62 s). A turn whose connection drops after the model has
            // streamed only reasoning is now retried instead of failing the
            // prompt: codeg keeps the reasoning it already received and then
            // gets the retry's, while cline stores only the retry's. The model
            // catalog changed: the `cline` provider drops 17 ids and adds 8, and
            // `cline-pass` drops 4, adds 6 and now defaults to
            // `cline-pass/kimi-k3.1-pro`; a saved pick of a dropped id is no
            // longer offered.
            // Since 3.0.73 a request whose model id names gpt-6 through gpt-9
            // (`gpt-6-sol`, `gpt-6.1-sol`) sends its token limit as
            // `max_completion_tokens`, which gpt-5 ids already did, on the
            // `cline` and `cline-pass` providers and the OpenAI-compatible ones
            // (seen live again on an OpenAI-compatible model on 3.0.74).
            //
            // Since 3.0.72 a provider error that arrives after a reply has
            // started streaming is retried up to 3 times, back to back, and
            // what the failed attempt already streamed is not taken back: codeg
            // receives that partial text followed by the retry's full reply,
            // cline stores the two as one assistant message, and later turns
            // send the model that message. When every attempt fails, the
            // partial text repeats once per attempt. A provider's HTTP error
            // ends its message with "(Request ID: <x-request-id>)", in the
            // `session/prompt` error and in the display-only error record
            // alike. A 3.0.74 `cline --acp` loads and continues the sessions
            // 3.0.73 wrote.
            //
            // 3.0.75 leaves the ACP agent (`apps/cli/src/acp`) untouched:
            // `initialize` (`protocolVersion: 1`), `session/new` (the same
            // provider, model and mode values from the store codeg writes),
            // `session/load` and prompt turns (text, a `read_files` call with
            // its permission request, failed turns) match 3.0.74 but for the
            // version, as do the session files, and a 3.0.75 `cline --acp`
            // loads and continues the sessions 3.0.74 wrote. Its SDK (0.2.1)
            // changes what reaches the model. A model codeg registers in
            // `models.json` (capabilities but no `supportsReasoning`) now
            // counts as reasoning-capable, so with thinking off every request
            // carries `reasoning_effort: "none"`, where 3.0.74 sent no effort;
            // upstream did this for chat-completions endpoints that reject tool
            // calls unless reasoning is turned off, and an endpoint that
            // rejects the field instead fails every turn (live against a
            // stand-in that does: -32603 with its message, no retry). The tool
            // list gains `ux_verifier`, a sub-agent-backed check enabled with
            // `spawn_agent`. The binary no longer reads `.env` or `bunfig.toml`
            // from the directory it starts in, which for codeg is the
            // workspace (live, a workspace `.env` setting
            // `CLINE_MCP_SETTINGS_PATH` redirected 3.0.74's MCP settings away
            // from the file codeg writes; 3.0.75 ignores it). The `cline`
            // provider's bundled default with no saved model is now its first
            // free model (`cline-free/nemotron-3.5-super-vl`; it drops 28 ids
            // and adds 35), and `cline-pass` drops 9 ids, still defaulting to
            // `cline-pass/kimi-k3.1-pro`; a saved pick of a dropped id is not
            // replayed.
            //
            // 3.0.76 again leaves the ACP agent untouched, and the SDK's MCP,
            // hub and runtime code too: `initialize` (`protocolVersion: 1`),
            // `session/new` (the same provider, model and mode values from the
            // store codeg writes), `session/load` and prompt turns (text, a
            // `read_files` call with its permission request, failed turns)
            // match 3.0.75 but for the version, as do the session files, and a
            // 3.0.76 `cline --acp` loads and continues the sessions 3.0.75
            // wrote. The npm wrapper only gains a `THIRD_PARTY_NOTICES.txt`
            // (hence its 2.3 MB); its launcher and postinstall are unchanged.
            // The SDK (0.2.2) drops Langfuse tracing, and its newer zod sends
            // nullable tool arguments as `type: ["string", "null"]` instead of
            // `anyOf`. The catalog drops OpenAI ids upstream marks deprecated
            // (`gpt-4o`, `gpt-4.1`, `gpt-5`, `gpt-5.1`, `gpt-5.3-codex`, `o3`,
            // …; `openai-native` goes from 36 ids to 24), and a `CLINE_MODEL`
            // naming one now starts the session on the provider's default
            // (`gpt-5.4` on `openai-native`) instead; the `cline` provider drops
            // 10 ids and adds 4, and `cline-pass` is unchanged.
            //
            // 3.0.77 touches the ACP agent in two places, both behind a stage
            // flag cline's PostHog sets while it retires its own inference
            // (by its notice, Cline credits and ClinePass end on January 15,
            // 2027). In the `removed` stage the `cline` and `cline-pass` auth
            // methods and `provider` values drop out (the selector keeps
            // `cline` as its current value with only `openai-codex` offered),
            // and a turn on either fails with -32603 whose `data.details`
            // reads "Cline credits and ClinePass ended on January 15, 2027.
            // Choose another provider with /settings or `cline auth` to
            // continue. …". `--acp` never fetches the flag; it reads only what
            // a plain `cline` run cached in
            // `~/.cline/data/cache/feature-flags.json` (up to 30 days old), so
            // without that cache nothing changes (live, a cache set to
            // `removed` did all of the above on 3.0.77 and nothing on 3.0.76).
            // The new workspace-trust check (`CLINE_TRUST_WORKSPACE`) runs
            // after the `--acp` branch, so it never gates codeg's sessions,
            // and the SDK still loads the skills of a folder never trusted
            // (live). Otherwise `initialize` (`protocolVersion: 1`),
            // `session/new` (the same provider, model and mode values from
            // the store codeg writes), `session/load` and prompt turns (text,
            // a `read_files` call with its permission request, failed turns)
            // match 3.0.76 but for the version, as do the session files, and
            // a 3.0.77 `cline --acp` loads and continues the sessions 3.0.76
            // wrote. The npm wrapper's launcher and postinstall are unchanged.
            // The SDK (0.2.3) changes what the model sees of skills: the
            // `skills` tool now lists each skill with its description, and
            // its result carries a `<skill-root>` line naming the skill's
            // folder for every skill, not only plugin ones; codeg gets that
            // text as the tool call's `rawOutput`, and cline stores it in the
            // tool result. Compaction summaries now keep `run_commands` and
            // `read_files` output, and on the `anthropic` provider the
            // request-level cache breakpoint, which the AI SDK used to drop,
            // reaches the request (source only). In the catalog the `cline`
            // provider drops 40 ids and adds 34, `cline-pass` drops
            // `cline-pass/muse-spark-1.3-contributor`, `openai-native` drops
            // the two `gpt-daybreak-*-latest` ids and `gemini` drops
            // `gemini-4-argon`; no provider codeg's panel lists changes its
            // default model.
            //
            // codeg runs each Cline session inside the `cline --acp` process it
            // spawned (`CLINE_SESSION_BACKEND_MODE=local` below, unless a
            // per-agent env row overrides it), not on cline's hub daemon,
            // because a model switch is lost there. By
            // default ("auto") a session runs on whatever compatible hub is
            // already up, normally the detached one an earlier `cline --acp`
            // started (only a process that finds none runs its session itself).
            // The hub runtime has no `updateSessionModel`, so once a session
            // has started (its first prompt, or `session/load`) the ACP agent's
            // call to it does nothing: `session/set_config_option` and
            // `config_option_update` report the new model while every request
            // keeps the old one, and a reopened session never takes the model
            // codeg re-applies. The in-process runtime applies the switch to
            // the next request. Both seen live on 3.0.72 and 3.0.73; on 3.0.74
            // the in-process switch was seen live again (and on 3.0.75 through 3.0.77), and the hub
            // runtime still has no `updateSessionModel`. In local mode, with the updater
            // below off, cline neither looks for a hub nor starts one (live on
            // 3.0.74 through 3.0.77, nothing connected to the hub port), so codeg leaves no hub
            // daemon behind and never replaces one the user's own cline is
            // running (live, a 3.0.72 hub kept its pid while 3.0.73 sessions
            // ran). A `plan`/`act` mode switch after the first prompt is still
            // lost on either runtime: the ACP agent only records it, and a mode
            // reaches the model's prompt and tools only when the session is
            // built. Since each session now lives and dies with its own process,
            // the next Cline launch closes it for that dead process (`status:
            // "failed"`, `ended_at` = the launch), and `parsers::cline` keeps the
            // transcript's last write as its end.
            //
            // Every `cline` process, `--acp` included, also asks npm for a newer
            // release at startup, and on a normal exit (its stdin closing) with
            // one found it spawns a detached `npm update -g cline --tag latest`
            // unless another CLI is attached to a hub. Under codeg's `npm
            // install -g` that moves the pinned install to an unaudited release
            // (live, a 3.0.72 install was on 3.0.73 about 48 s after its
            // session ended), and in-process sessions are attached to no hub,
            // so it could swap the binary under the Cline sessions codeg still
            // runs. `CLINE_NO_AUTO_UPDATE=1` turns the updater off (live,
            // nothing is spawned and the install stays put); Cline upgrades
            // through this pin.
            //
            // MCP reaches cline only through its own settings file. Its ACP
            // agent keeps the `mcpServers` of `session/new` and `session/load`
            // and never connects them (the same in every release from 3.0.55
            // through 3.0.77; live on 3.0.71 through 3.0.77, a stdio server sent
            // there is never started), so codeg forwards none and injects no
            // codeg-mcp companion (see `agent_delivers_wire_mcp`). The servers
            // codeg's MCP settings write to
            // `~/.cline/data/settings/cline_mcp_settings.json` are started, and
            // their tools reach the model. Their connect budget has been 10 s
            // since 3.0.69 (`DEFAULT_MCP_CONNECT_TIMEOUT_MS`, still 10 s in
            // 3.0.77).
            //
            // Earlier releases moved what reaches codeg through the SDK. Since
            // 3.0.69 a reply whose finish reason the AI SDK does not recognise
            // is continued once, and the nudge cline sends for it ("Previous
            // turn ended unexpectedly. Continue from where you left off.") is
            // persisted as a `role:"user"` message flagged `displayRole:
            // "system"`, which `parsers::cline` keeps out of the transcript
            // along with cline's other model-only messages; live, the two
            // halves arrive as one message. What moved in 3.0.66 is token
            // accounting; see `outputTokens` in `parsers::cline`.
            distribution: AgentDistribution::Npx {
                version: "3.0.77",
                package: "cline@3.0.77",
                cmd: "cline",
                args: &["--acp"],
                // In-process runtime, not the hub, and no self-update: see
                // above. A per-agent env row still overrides either.
                env: &[
                    ("CLINE_SESSION_BACKEND_MODE", "local"),
                    ("CLINE_NO_AUTO_UPDATE", "1"),
                ],
                node_required: Some("22.0.0"),
            },
        },
        AgentType::OpenCode => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "OpenCode",
            description: "The open source coding agent",
            // OpenCode 2. 2.2.0 (2026-10-27) is the first 2.x release on
            // GitHub, and the ACP registry's `opencode` entry moved to it the
            // same day. This pin is 2.6.7 (2026-12-22), which the registry
            // entry names too, with the same sha256s; GitHub's "latest" marks
            // it as well (it still marked 1.19.6 when 2.4.3 was pinned). The
            // archives keep the 1.x names and layout, a single `opencode` /
            // `opencode.exe` at the root, and the darwin binaries carry the
            // Developer ID signature 1.18.34 introduced: 2.6.7's darwin-arm64
            // and darwin-x64 pass `codesign --verify --strict`.
            //
            // codeg no longer runs 1.x (`opencode_launch` refuses it). 2.x
            // reads only `opencode.json` / `opencode.jsonc` and normalizes the
            // 1.x keys it still accepts in memory, keeps credentials in the
            // `credential` table of `opencode.db` (it imports `auth.json` when
            // it first upgrades a 1.x database and, since 2.2.7, when it creates
            // a fresh one), and stores sessions in
            // `session_v2` / `session_message`, into which it migrates 1.x
            // sessions once. codeg's settings write the 2.x shapes. Since 2.2.5
            // it also reads an assistant message's content from a
            // `session_part` table when the message has rows there. 2.2.6
            // writes such rows only with `experimental.part_rows: true` (off by
            // default, and not among the flags `OPENCODE_FLAGS=all` turns on),
            // so none of the 29 databases 2.2.5 and 2.2.6 wrote in testing had
            // any; the parser reads them first all the same, the way 2.2.6
            // does (the rows, then any inline content). 2.4.0 turns
            // `part_rows` on by default: every assistant part now goes to a
            // row and the message's own `content` stays `[]` (measured on
            // 2.4.1), which that order reads as it is.
            //
            // `acp` takes no options besides `--login` (an interactive `auth
            // login`). It starts a private `serve --stdio` server on an
            // automatic loopback port that reads no `server.*` config, so the
            // listen flags 1.x needed (codeg#860) are gone, and the CLI would
            // reject them. It never runs the self-updater, which only the
            // default (TUI) command starts. The ACP bridge is byte-identical
            // between 2.1.4 and 2.2.0 and differs from 2.0.28 only in how the
            // server is wired up; 2.2.5 changes one call, registering an MCP
            // server through `client.experimental.mcp.add`, the same
            // `PUT /api/experimental/mcp/:server`. 2.2.6 changes only
            // `service.ts`, so that `session/close` deletes a session that
            // `session/new` created and nothing ever prompted. 2.2.7 adds the
            // `_session/steering` extension, advertised as
            // `_meta.steering.supported` in `initialize`: it answers
            // `promptRequired` (`noRunningTurn`) when no turn runs and
            // otherwise feeds the text to the running turn, whose
            // `session/prompt` stays open. codeg does not steer OpenCode
            // natively (`steering_prompt_required_min_version`): by the source
            // a session kept busy without a prompt, as `/goal` keeps it, would
            // answer `injected` too.
            //
            // Two launch details moved in 2.2.4. The CLI now puts
            // `127.0.0.1,localhost,::1` into both `NO_PROXY` spellings of its
            // own environment at startup (`cli/src/index.ts`). codeg already
            // exports those hosts, so its value passes through, except `*`,
            // which codeg sends alone because Python and curl skip a `*`
            // inside a list: OpenCode turns it into
            // `*,127.0.0.1,localhost,::1`. If the commands the agent runs
            // inherit that value (not checked), then with a proxy configured
            // and a `*` bypass list, their Python and curl requests go through
            // the proxy again. And every server process, the private one `acp`
            // starts and codeg's credential helper alike, runs the automation
            // loop (scheduled prompts until 2.3.1 renamed them). Through 2.3.x
            // it fired only where `experimental.automations` (or the older
            // `experimental.schedules`) was on and automations existed; 2.4.0
            // turns them on by default (see the 2.4.1 paragraph). It fires from
            // whichever process holds the 60 s `automation:leader` lease, and
            // otherwise does one kv write and delete per start (read in the
            // 2.3.2 source).
            //
            // A live A/B against 2.2.0, with codeg's client capabilities and
            // a stdio MCP server handed over on `session/new`, matched on
            // `initialize` (`protocolVersion: 1`), the model, effort and mode
            // values, the tool, permission, question and sub-agent frames,
            // Stop, `/compact`, the credential API calls codeg makes, and
            // `session/load`, including a database the other version wrote,
            // in both directions (2.2.0 opens one 2.2.5 migrated without a
            // warning). What differs: `/goal` (2.2.1) joins the slash
            // commands (below); a call to a tool named `bash` runs as `shell`
            // where 2.2.0 failed it, the row keeping the name and its output
            // gaining a note saying so; `read` in a missing folder names the
            // nearest folder that exists; and a code-mode `execute` row gets
            // one progress update fewer. With a provider that has an image
            // model, `experimental_image_generate` (2.2.2; `generate_image`
            // since 2.4.0, and only inside Code Mode since 2.4.2) is offered by
            // default. Its job, like a command moved to the background (2.2.0
            // too), ends in a message ACP does not forward, so the call's card
            // settles only when the parser reads that message back. The new
            // `claude-agent` integration (2.2.3) offers only an external
            // `claude auth login` method, so codeg's connect dialog, which
            // connects with keys, does not list it. `compaction.buffer` also
            // takes a share of the window ("20%"), which 2.2.0 dropped with a
            // warning; codeg's settings write either form.
            //
            // A live A/B of 2.2.6 against 2.2.5, set up the same way, matched on
            // `initialize` (`protocolVersion: 1`), the model, effort and mode
            // values, the slash commands, every frame of the scripted tool turn
            // except one config update that arrives a frame later, Stop,
            // `/compact`, the credential API calls, the error texts codeg
            // classifies, and `session/load` of a database the other version
            // wrote, in both directions (no new migrations). What differs: a
            // model call now waits up to 2 s for MCP servers still connecting,
            // so the server handed over on `session/new` reaches the first
            // request, where 2.2.5 failed a code-mode call to it in the first
            // step and offered its tools only from the next. And `session/close`
            // of a session created with `session/new` and never prompted now
            // deletes it; a loaded, resumed or forked session closed the same
            // way stays. codeg closes only the session a fork left, and OpenCode
            // refuses to fork an empty session, so none of codeg's is removed.
            // The new per-server `pool` is on by default since 2.5.0 (remote
            // servers on the 2026-07-28 revision only), and codeg writes none.
            // The flags 2.2.6 moved behind `Flag.resolve` (`todo`,
            // `background_compaction`, `media_blob`, `schedules`) stay off in
            // this `latest`-channel build unless `experimental.<flag>`,
            // `experimental.all_flags` or `OPENCODE_FLAGS` turns them on
            // (2.3.1 retired `background_compaction` for `compaction.background`
            // and renamed `schedules` to `automations`). A turn
            // whose provider host cannot be resolved now retries for up to an
            // hour (read in the source, not run).
            //
            // A live A/B of 2.2.7 against 2.2.6, set up the same way, matched on
            // `initialize` (`protocolVersion: 1`, plus the steering `_meta`),
            // the model, effort and mode values, the slash commands, the tool,
            // permission and question frames, Stop, `/compact`, `/goal` (it
            // still answers `end_turn` at once, sends no `session/update` and
            // keeps running after `session/cancel`), the
            // credential API calls, the error texts codeg classifies, the
            // background shell and image job rows, and `session/load` of a
            // database the other version wrote, in both directions (no new
            // migrations). What differs: a command's closing notice reads `Exit
            // code: 3` where 2.2.6 said `Exited with code 3`, and a command a
            // signal ended or a timeout stopped reads `Exit code: 143
            // (SIGTERM)`. A numeric exit still rides `metadata.exit`; a signal
            // rides `metadata.signal` (now also on a timeout) with no `exit`,
            // and codeg, which lifts only `exit` into the card's `_meta`,
            // reads the signal from that closing line
            // (`extractAgentReportedExit`). `read` takes a negative offset
            // (lines counted from the end), answers an offset past the end with
            // the file's last lines and a header saying so, where 2.2.6 failed
            // both, and suggests close names for a missing file. An MCP result
            // that does not match its tool's output schema no longer fails the
            // call. And the integration list no longer waits for the plugins,
            // so asked first thing it answers an empty list (22 entries on
            // 2.2.6); codeg's helper asks for the default model first, which
            // still waits, and then gets the same 22 (2.4.0 stopped that wait
            // too, see the 2.4.1 paragraph).
            //
            // codeg lists `/goal` like any other command and leaves it to
            // OpenCode to make it work over ACP. It keeps the session working
            // on an objective, up to 50 rounds with a reviewer call after
            // each, until the reviewer judges it met
            // (`core/src/plugin/goal.ts`), but the ACP bridge answers every
            // server command as soon as OpenCode has taken it
            // (`cli/src/acp/turn.ts`: `if (prompt.command) return
            // "succeeded"`), so nothing the command sets off reaches codeg
            // except, since 2.4.6, the goal's state (see the 2.4.6
            // paragraph).
            // Measured on 2.2.5, and again on 2.2.6, with codeg's client
            // capabilities: `/goal …`
            // answers `end_turn` within 10 ms, before the first model request;
            // the rounds then run with no `session/update`; `session/cancel`
            // does not stop them (the model was called 4 times before it and
            // 43 times a minute later), only `/goal pause` or `/goal clear`
            // does; and an approval a round needs is never asked, so the
            // session hangs and the next prompt gets no answer. `/init` and
            // `/review` go the same way (2.2.0 and 2.2.5 alike), though each
            // is one prompt.
            //
            // 2.3.0 (2026-11-13) follows 2.2.7 directly; the registry entry
            // names it with the same sha256s, the six archives keep one
            // `opencode` / `opencode.exe` at the root, and both darwin builds
            // pass `codesign --verify --strict`. Measured over stdio with
            // codeg's client capabilities against 2.2.7: `initialize` and
            // `session/new` match apart from the version (the steering and
            // child-session `_meta`, the model, effort and mode values, the
            // four slash commands, the tool list), the database schema and its
            // 59 migrations are unchanged, and `session/load` reads a database
            // the other version wrote in both directions. Only `translate.ts`
            // and `turn.ts` of the ACP bridge changed, and none of the
            // credential and integration routes codeg's helper calls.
            //
            // What moved is the sub-agent. `subagent` lost its `background`
            // input: every launch now returns at once, completed with
            // `metadata.status: "running"`, and the child's work, and its end,
            // arrive afterwards as `opencode/session/child_update`, in the
            // same shapes as 2.2.7's background launches. codeg keys a
            // background launch on that status, not on the input, so the path
            // built for them now carries every launch. What is new on the
            // wire: when the child reports back, OpenCode wakes the parent,
            // and since 2.3.0 the bridge forwards that turn's updates (2.2.7's
            // background follow-up dropped them). They come after the
            // prompt's `end_turn`, with no frame before or after to say where
            // that turn starts or ends (measured: the answer to the report
            // arrived 3 s after `end_turn`, then nothing). On the idle loop
            // the frontend drops such chunks and offers to load the
            // background activity, which re-reads the session through
            // `parsers::opencode`; the parser already renders that shape (the
            // launch, the `<subagent>` notice it settles the card with (since
            // 2.4.0 `<background-result kind="subagent">`), and
            // the parent's answer). Nothing marks the end of such a turn, so
            // it cannot be shown as a turn of its own the way Grok's is.
            //
            // Shell commands now run under the process daemon bundled in the
            // binary, which 2.3.0 extracts to
            // `$XDG_CACHE_HOME/opencode/bin/opencode-pty/<version>-<hash>/` on
            // the first command (2.2.7 never extracted it on this path; when
            // it cannot start, the server spawns the command itself, as
            // before). A command is the daemon's child, not the server's, but
            // the daemon stops with its owner: killing `opencode acp` with a
            // command running leaves neither alive (measured, as on 2.2.7). A
            // Stop still ends the call `failed` and kills the command; its
            // result is now the output so far, where the full output was saved
            // and `Command interrupted by the user (shell ID: …).`, with
            // `metadata.interrupted`, where 2.2.7 said `Tool execution
            // interrupted`, and nothing in codeg reads either text. A stdio
            // MCP server handed over on `session/new` and called from
            // code-mode `execute` gives the same frames as on 2.2.7. Read in
            // the source, not run: every fork now gets a synthetic
            // `<fork-notice>` row, which the parser skips like any synthetic
            // row; a report's text may end in a "Background work still
            // running:" list, and its tag may say `running` while
            // `metadata.state`, which codeg reads, keeps the real status; and
            // `/goal`, `/init` and `/review` still answer at once.
            //
            // 2.3.2 (2026-11-18) comes 78 minutes after 2.3.1 and adds only a
            // change to how Responses-API models get the system prompt and a
            // slimmer structured `webfetch` result, which neither the wire nor
            // the database carries. Measured over stdio against 2.3.0, set up
            // the same way: `initialize` (`protocolVersion: 1`) and
            // `session/new` match apart from the version, as do the scripted
            // tool turn, Stop, `/compact`, `/goal`, the error texts codeg
            // classifies and the credential calls, and the MCP server handed
            // over on `session/new` reaches the model. Three migrations (62 in
            // all) replace the `schedule` table with `automation`; the session
            // tables keep their shapes, `session/load` reads the other
            // version's database in both directions, and 2.3.0 opens a
            // migrated one without a warning. A request the server fails on
            // now answers 500 with a JSON `message` (and a `ref`) where it
            // sent an empty body, and the credential helper shows that message.
            //
            // What moved is the shell timeout. A foreground command still
            // running when its `timeout` runs out (120 s by default, which
            // `timeout: 0` now means too) is no longer killed with `Exit code:
            // 143 (SIGTERM)`: the call completes at once as a background
            // launch, `Command moved to the background (shell ID: …)` with
            // `metadata.status: "running"`, a `shellID` and no exit, which
            // codeg already reads as one, and the command's result arrives
            // later in the stored `<shell>` notice (`<background-result
            // kind="shell">` since 2.4.0) the parser settles the card with. Such a command outlives Stop (read in the source). The
            // turn its end wakes is now forwarded after `end_turn`, like a
            // sub-agent's report and with no frame to mark it either (2.3.0
            // woke the model but sent nothing; measured: one chunk 4 s after
            // `end_turn`, then nothing). Background compaction is on by
            // default (`compaction.background`), and
            // `experimental.background_compaction`, which the behaviour
            // section used to write, is dropped without a word; the section
            // now writes the new key and lists the old one as ignored.
            // OpenCode again reads a directory's `CLAUDE.md` where it has no
            // `AGENTS.md`, and `~/.claude/CLAUDE.md` where the global
            // `AGENTS.md` is missing (measured: the marker reached 2.3.2's
            // model only), unless `OPENCODE_DISABLE_CLAUDE_CODE` or
            // `OPENCODE_DISABLE_CLAUDE_CODE_PROMPT` is set; codeg sets neither.
            //
            // 2.4.1 (2026-11-23) follows 2.4.0 the same day, which could not
            // save assistant messages with macOS 12's SQLite. Measured over
            // stdio with codeg's client capabilities against 2.3.2:
            // `initialize` (`protocolVersion: 1`) and the model, effort and
            // mode values match, the slash commands gain `/automation`, and a
            // mode change once also pushed a `config_option_update` (not seen
            // again on 2.4.1 or 2.4.2, so it depends on timing). The scripted
            // tool turn, the shell results (exit 0, `Exit code: 3`, `Exit
            // code: 143 (SIGTERM)`, and a timeout moved to the background with
            // its woken chunk after `end_turn`), `/goal` and the error texts
            // codeg classifies match. The ACP bridge changed in one place
            // only, no longer rebuilding diffs for `execute`. A stdio MCP
            // server handed over on `session/new` is now first sent
            // `server/discover` (protocol 2026-07-28); codeg-mcp answers it
            // with -32601, gets the legacy `initialize` next, and its tools
            // reach the model, as do a server's that knows only 2024-11-05 or
            // 2025-06-18. Two migrations (64 in all) add a `machine` table; the
            // session tables keep their shapes, `session/load` reads the other
            // version's database in both directions, and 2.3.2 opens a
            // migrated one without a warning. Three changes reached codeg:
            //   * The image tool is now `generate_image` (also the `source` of
            //     its notice), and `generate_video` is new, a background job
            //     that ends the same way. The parser keys both names, and
            //     the video job, on the notice's `jobID`
            //     (`background_job_of_call`).
            //   * Every background notice, a command's, an image or video
            //     job's or a sub-agent's report, is now wrapped in
            //     `<background-result kind="…" …>` with the old attributes
            //     after the kind and the same metadata; the parser strips it
            //     as it stripped `<shell>`, `<image>` and `<subagent>`, which
            //     older sessions keep.
            //   * No endpoint waits for the plugins any more, so the default
            //     model answers `null` at once and the integration list, asked
            //     first thing, held 0, 9 or 14 entries where 2.3.2 had 22, and
            //     connecting a key answered 404 (5 of 5 fresh starts). The
            //     credential helper now also polls the plugin list until it is
            //     non-empty, as OpenCode's own CLI does
            //     (`opencode_credentials`); the two lists fill together.
            // Automations are now on unless the config says
            // `"automations": false`, which codeg does not write: the
            // `automation` tools and `/automation` are offered, and one the
            // model created to run a prompt 5 s later fired into the same
            // session and ran a turn, tools included, that sent nothing over
            // ACP. codeg shows such a run only when it reads the session back.
            //
            // 2.4.2 (2026-11-26) follows 2.4.1. Measured over stdio with
            // codeg's client capabilities against 2.4.1: `initialize`
            // (`protocolVersion: 1`), the model, effort and mode values, the
            // slash commands, the scripted tool turn, the shell results, the
            // error texts codeg classifies, the credential calls and an
            // automation run match, and a stdio MCP server handed over on
            // `session/new` (codeg-mcp too) still reaches the model. There are
            // no new migrations (64), and `session/load` reads the other
            // version's database in both directions. The ACP bridge changed
            // only how it builds an added file's diff. "Always allow" for
            // `webfetch` now saves the site (`origin` and `origin/*`), not `*`.
            // Plan mode's rules are stored as `system` rows instead of
            // synthetic `<system-update>` rows; the parser reads neither. Stop
            // before the model's first byte still keeps the user's message:
            // the release's "Esc takes back your last message" is the TUI's
            // own revert, and `session/cancel` only interrupts (measured: the
            // message stays in the database and `session/load` replays it).
            // What reached codeg: `generate_image` and `generate_video` run
            // only inside Code Mode now, so a job is an `execute` call whose
            // `metadata.toolCalls` names the tool, with no `jobID`, and the
            // tool's result is a plain string. Its `<background-result>`
            // notice is unchanged, and only the "Image job <id> started …" /
            // "Video job <id> started …" text the script returns links the two;
            // the parser settles the script's card from it
            // (`code_mode_background_jobs`). A script that does not return
            // that text leaves its jobs unlinked.
            // A plugin given as a package name that follows a version
            // (`@latest`, a range, a git branch) now updates itself every
            // 24 h; the plugins the Harness installs are absolute local paths,
            // which OpenCode never updates.
            //
            // 2.4.3 (2026-11-29) follows 2.4.2. Measured over stdio with
            // codeg's client capabilities against 2.4.2: `initialize`
            // (`protocolVersion: 1`), the model, effort and mode values, the
            // scripted tool turn, Stop, `/compact`, the shell results, the
            // error texts codeg classifies (a load from another directory now
            // also names the session's `directory` in `data`), the
            // credential calls, an automation run, webfetch's "Always
            // allow", a Stop before the model's first byte (the message
            // stays) and a Code Mode image job match, and a stdio MCP server
            // handed over on `session/new` (codeg-mcp too) still reaches the
            // model. One migration (65 in all) adds a `space` table; the
            // session tables keep their shapes, `session/load` reads the
            // other version's database in both directions, and 2.4.2 opens a
            // migrated one without a warning. What reached codeg:
            //   * The model options name the provider by its display name
            //     (`Fake / Test Model`, 2.4.2: `fake/Test Model`); the values
            //     are unchanged, and the picker groups on those.
            //   * Every skill the session loads is now a command too, unless
            //     a command already has its name: the built-in `opencode` and
            //     `report`, plugin skills and the ones on disk. `/<skill> …`
            //     sends the text as written with the skill attached, so the
            //     model gets its `<skill_content>` in front of the message and
            //     calls no `skill` tool, and the user row keeps the text plus
            //     a `skills` list the parser does not show. A `/<name>` that
            //     is neither still reaches the model as written. codeg's disk
            //     skills leave the `/` menu as duplicates once the commands
            //     arrive (`skillsForMenu`).
            //   * A session's new title reaches codeg as
            //     `session_info_update.title` once OpenCode names it (or a
            //     client renames it): the title, at most 100 characters, that
            //     the parser reads from `session_v2`.
            // Read in the source, not run: a session moved into a worktree of
            // the project now loads from the project's directory; a command
            // OpenCode cannot find or run answers -32602 or the command's own
            // message where it failed with an internal error; a failed turn's
            // `data` may carry `status` and `retryAfterMs`; `usage_update`'s
            // `cost` now adds the sub-agents' spend (codeg reads no cost
            // there); MCP servers handed over on `session/new` are added again
            // after the session's location shuts down; and Code Mode lists a
            // `Bun.file` / `Bun.Glob` / `Bun.write` call as `read` / `glob` /
            // `write` where it said `Bun`, which codeg shows as given.
            //
            // 2.4.5 (2026-12-04) follows 2.4.4 (2026-12-03), and both are
            // covered here. Measured over stdio with codeg's client
            // capabilities against 2.4.3: `initialize` (`protocolVersion: 1`),
            // the model, effort and mode values, the slash commands, the
            // scripted tool turn and its permission options, a rejection,
            // Stop, `/compact`, the shell results, the error texts codeg
            // classifies, the credential calls, an automation run, webfetch's
            // "Always allow", a Stop before the model's first byte and a Code
            // Mode image job match, the stored token counts are the same, and
            // a stdio MCP server handed over on `session/new` (codeg-mcp too)
            // still reaches the model. The ACP bridge changed in one place: a
            // permission request OpenCode could not save as a rule leaves out
            // "Always allow" (every request measured still offered it). Five
            // migrations (70 in all) add `blob_v2` and a `session_inbox`
            // column and replace `session_v2`'s parent index with one on
            // `parent_id` and `time_updated`; the session tables keep their
            // columns, `session/load` reads the other version's database in
            // both directions, and 2.4.3 opens a migrated one without a
            // warning. What reached codeg:
            //   * With no `model` configured, a new session starts on the
            //     model the latest session anywhere ran on, where 2.4.3 took
            //     the provider's default (measured: after one session ran
            //     `other-model`, the next `session/new` reported it as the
            //     current value), and a session keeps the model it last ran
            //     on. codeg shows the value OpenCode reports.
            //   * A command that prints nothing and exits 0 now reads `(no
            //     output, exit code 0)` (2.4.3: `(no output)`), live and in the
            //     database; a failing one keeps `(no output)` and `Exit code:
            //     N`. A call's `cwd` is now taken as its `workdir`.
            //   * A session run in the global config directory now reads the
            //     `.claude`, `.agents` and `.opencode` folders inside it, still
            //     none above it (measured), which `opencode_skills` mirrors.
            //   * Code Mode's catalog lists only pinned tools, and no MCP tool
            //     is pinned: codeg-mcp shows as `<name> (4 tools, none shown)`
            //     (2.4.3 listed one), so the model finds its tools with
            //     `search` first.
            // Read in the source, not run: a dropped MCP server stays listed
            // and reconnects on the next call, and a new session starts from
            // a listing saved in `kv` for 30 days, keyed by the server's
            // command line, so codeg-mcp's per-launch arguments add a row per
            // launch (4 after one measured run); the new `cancel` tool, which
            // ends background work with no `<background-result>`, exists only
            // under the `full_codemode` flag; a shell result's `outputPath` is
            // now `fullOutputPath`, which codeg does not read; and each
            // model's recommended API from models.dev is now the default.
            //
            // 2.4.6 (2026-12-08) follows 2.4.5. Measured over stdio with
            // codeg's client capabilities against 2.4.5: `initialize`
            // (`protocolVersion: 1`), the model, effort and mode values, the
            // slash commands, the scripted tool turn and its permission
            // options, a rejection, Stop, `/compact`, the shell results, the
            // error texts codeg classifies, the credential calls, an
            // automation run, webfetch's "Always allow", a Code Mode image
            // job and the model a new session starts on match, the stored
            // rows differ only in ids and times, and a stdio MCP server handed
            // over on `session/new` (codeg-mcp too) still reaches the model.
            // The ACP bridge changed only in `sessions.ts` (the goal below).
            // Four migrations (74 in all) add an `artifact` table and three
            // `codemode_repl_*` tables; the session tables keep their shapes,
            // `session/load` reads the other version's database in both
            // directions, and 2.4.5 opens a migrated one without a warning.
            // What reached codeg:
            //   * Each change to a session's `/goal` now arrives as a
            //     `session_info_update` carrying the goal in
            //     `_meta["opencode/goal"]` (`id`, `objective`, `status`:
            //     `active`, `paused` or `complete`, `reason`, `rounds`,
            //     `maxRounds`, ...) and `null` once it is cleared (measured:
            //     one each for the new goal, a round's review, `/goal pause`
            //     and `/goal clear`), all after the command's turn has ended,
            //     and the rounds themselves still send nothing. codeg turns
            //     each into a goal card (`opencode_goal_value`), which raises
            //     the out-of-turn notice, and history draws the cards from the
            //     plugin's `synthetic` notices (`source: "goal"`) and the goal
            //     it keeps in `kv` (`parsers::opencode`'s `V2GoalRuns`). There
            //     is no control request, so the cards offer no Pause or Clear;
            //     `/goal pause`, `/goal resume` and `/goal clear` do it.
            //   * A 403 whose body carries OpenCode Console's Go refusal
            //     (`metadata.workspace` and `metadata.reason`) now fails the
            //     turn with -32603, `data.errorName: "provider.go-access"` and
            //     the provider's message, where 2.4.5 answered -32000; codeg
            //     shows a failed turn instead of asking to sign in. Any other
            //     403 still answers -32000 (both measured with a fake model).
            //   * Code Mode's `opencode` namespace lists 10 tools (2.4.5: 9);
            //     by the source the new one is `session.interrupt`, which no
            //     longer needs `full_codemode` and stops a session's
            //     background jobs without a `<background-result>`.
            // Read in the source, not run: `read` of an audio or video file
            // (Gemini's native APIs only) answers `Audio read successfully` /
            // `Video read successfully`, which the parser keeps as text like
            // `Image read successfully`; a native compaction window stored
            // with `providerMetadata` is renamed to `native` as it is read;
            // and the experimental `/speed` and `/fast` commands are gone
            // (never offered over ACP here).
            //
            // 2.5.1 (2026-12-09) follows 2.5.0 the same day; there was no
            // 2.4.7, and both are covered here. Measured over stdio with
            // codeg's client capabilities against 2.4.6: `initialize`
            // (`protocolVersion: 1`), the model, effort and mode values, the
            // slash commands, the scripted tool turn and its permission
            // options, a rejection, Stop, `/compact`, the shell results, the
            // error texts codeg classifies (the Go refusal too), the
            // credential calls, an automation run, a Code Mode image job,
            // `/goal` and its `_meta["opencode/goal"]` updates, and the model
            // a new session starts on match, the stored rows differ only in
            // ids and times, and a stdio MCP server handed over on
            // `session/new` (codeg-mcp too) still reaches the model. The ACP
            // bridge (`cli/src/acp`) is byte-identical to 2.4.6's. One
            // migration (75 in all) adds an `env_secret` table for the
            // experimental `request_secret` tool (off unless `env_secrets` is
            // on); the session tables keep their shapes, `session/load` reads
            // the other version's database in both directions, and 2.4.6
            // opens a migrated one without a warning. The integration list
            // gains `google-ai-plan` (no longer behind a flag; 23 entries),
            // which offers only `oauth`, so codeg's connect dialog, which
            // lists integrations with a key method, does not show it. What
            // reached codeg:
            //   * A Code Mode call still pending when its script ends is now
            //     `interrupted` in `metadata.toolCalls`, live and in the
            //     database, where 2.4.6 said `error` (measured with a call
            //     the script did not await); the script's card shows it as
            //     interrupted (`codeModeCalls`). A row may also carry the
            //     call's own `metadata` (a `generate_image` row: `jobID`,
            //     `model`, `path`), which the parser reads to link the
            //     script's jobs (`code_mode_background_jobs`).
            //   * A structured refusal (`delta.refusal`, on OpenAI-compatible
            //     hosts too) now ends the turn with `stopReason: "refusal"`
            //     where 2.4.6 answered `end_turn`, and the message is stored
            //     with `finish: "content-filter"` and `error.type:
            //     "provider.content-filter"` ("Provider blocked the
            //     response"), which history shows after the refusal's text
            //     (measured with a fake model).
            //   * The models.dev catalog is cached as `models-dev:v7:catalog`
            //     (2.4.6–2.5.0: v5), `base` holding the gzipped normalized
            //     provider list (since 2.4.6; `body` before);
            //     `opencode_context_window` reads the newest key present in
            //     either shape. It had read only v2's `body`, so since 2.4.3
            //     the context gauge had fallen back to the bundled snapshot.
            // Read in the source, not run: remote MCP servers that negotiate
            // the 2026-07-28 revision now share one connection across
            // directories unless `pool: false` (stdio servers, such as the
            // ones codeg hands over, never do); a Claude Agent plan limit
            // fails as a quota error with its reset instead of being retried;
            // `identities`, and `identity` on a provider or remote MCP server,
            // are new keys behind the `identities` flag, which codeg writes
            // none of; and forks and reverts rebuild the instruction state
            // from an `instructionDelta` on the `system` notice rows the
            // parser skips.
            //
            // 2.6.6 (2026-12-20) is the sixth 2.6 release since 2.6.0
            // (2026-12-17; there was no 2.6.2), all covered here; most of
            // 2.6 is the new Rust desktop app. Measured over stdio with
            // codeg's client capabilities against 2.5.1: `initialize`
            // (`protocolVersion: 1`), the model, effort and mode values, the
            // slash commands (only `/automation`'s description changed), the
            // scripted tool turn and its permission options, a rejection,
            // Stop, `/compact`, the shell results, the error texts codeg
            // classifies (the Go refusal too), the credential calls, an
            // automation run, a Code Mode image job and an `interrupted`
            // call, a refusal, and `/goal` with its `_meta["opencode/goal"]`
            // updates match, the stored rows differ only in ids and times,
            // and a stdio MCP server handed over on `session/new` (codeg-mcp
            // too) still reaches the model. The ACP bridge (`cli/src/acp`)
            // is byte-identical to 2.5.1's. Four migrations (79 in all) add
            // the `blob_ref_v2` and `session_asset` tables (empty unless the
            // `media_blob` / `session_asset` flags are on), a `timeout`
            // column on `automation` and a `doorbell` column on
            // `session_v2`; the session tables keep their other columns,
            // `session/load` reads the other version's database in both
            // directions, and 2.5.1 opens a migrated one without a warning.
            // The integration list gains `kong`, `litellm` (no longer behind
            // a flag) and `perplexity` (26 entries); Kong and LiteLLM offer a
            // key method with a base-URL field. Code Mode's catalog lists an
            // MCP server (codeg-mcp too) as a bare namespace line, without
            // the tool counts 2.4.5 showed. What reached codeg:
            //   * The models.dev catalog is cached as `models-dev:v9:catalog`
            //     (2.6.0 on; no release wrote v8) in the same `base` shape,
            //     and 2.6.x deletes the older keys when it starts (measured:
            //     a database a 2.5.1 run had cached under v7 held only v9
            //     after a 2.6.6 run). `opencode_context_window` read v7 at
            //     newest, so every reopened session's gauge would have fallen
            //     back to the bundled snapshot; it now reads v9 first.
            //   * A Claude model (`family` starting `claude`) whose input
            //     window passes 432,000 tokens now runs with a 432,000-token
            //     `limit.context` (`opencode.provider.claude-context-caps`),
            //     which `usage_update.size` reports: measured 432000 for a 1M
            //     `claude-opus` catalog model (2.5.1: 1000000), while a window
            //     the config declares is kept. The history gauge caps a
            //     catalog's Claude windows the same way
            //     (`catalog_model_window`); the bundled snapshot has no
            //     `family`, so its windows stay as listed.
            //   * The sub-agent depth defaults to 2 (was 1), so a sub-agent
            //     may launch its own: measured, a child's `subagent` call ran
            //     a grandchild whose `opencode/session/child_update` frames
            //     carry `depth: 2` and the child as `parentID`, the shape
            //     codeg nests under the child's launch (2.5.1 offered the
            //     child no `subagent` tool). The behaviour section's
            //     placeholder for `experimental.subagent_depth` now says 2.
            // Read in the source, not run: the OpenAI caps plugin now also caps
            // metered GPT models at their first price-tier increase and Sol /
            // Terra on direct API keys at 500k, which codeg mirrors no more
            // than it mirrored the ChatGPT sign-in cap; a foreground command
            // waits at most 10 minutes before it moves to the background; long
            // tool output keeps its head and tail around one marker in the
            // middle, where it kept only the head (codeg shows the text as
            // given); MCP server skills (`<server>:<skill>`) and `identities`
            // are on by default (codeg-mcp offers no skills, and codeg writes
            // no `identities`); OpenCode Console's workspace config now applies
            // `model`, `compaction` and more beneath the user's own; and
            // Windows Group Policy (`HKLM\SOFTWARE\Policies\opencode`) is a new
            // managed config source, which the gauge's config walk leaves out
            // like MDM preferences.
            //
            // 2.6.7 (2026-12-22) follows 2.6.6 directly. Run beside it with
            // codeg's client capabilities, `initialize` (`protocolVersion: 1`),
            // the config options, the scripted tool turn and its permission
            // options, a rejection, Stop, `/compact`, the shell results, the Go
            // refusal, a Code Mode call and an interrupted one, a refusal, the
            // credential calls and the stdio MCP servers (codeg-mcp too) match.
            // One migration (80 in all) only empties the `env_secret` table;
            // `session/load` reads the other version's database in both
            // directions. What moved:
            //   * The models.dev catalog is cached as `models-dev:v10:catalog`,
            //     in v9's shape, and the older keys are deleted at start
            //     (measured: a 2.6.7 run leaves only v10), so
            //     `opencode_context_window` reads v10 first; without it every
            //     reopened session's gauge falls back to the bundled snapshot.
            //   * An exhausted provider quota rejects the prompt with -32003 "You
            //     exceeded your current quota" (`data.errorName:
            //     "provider.quota"`), where 2.6.6 answered -32603 "Internal
            //     error: ...". It still ends only the turn
            //     (`prompt_rejection_is_terminal`).
            //   * The bridge keeps forwarding a session's events after a turn has
            //     ended. An automation that fires between turns, a custom slash
            //     command and `/goal` (a command prompt answers `end_turn` at
            //     once in both versions) now send their tool calls and reply out
            //     of turn, where 2.6.6 sent nothing. codeg records them like any
            //     agent's work between turns.
            // Read in the source, not run: the `wait` tool and the `env_secrets`
            // and `idle_compaction` experiments are gone and `identity_status` is
            // no longer one (codeg writes none of them); a Responses-API model
            // that declares the `disabled` effort gains a `persistent` variant,
            // one more value in the effort option; and Code Mode caps a shell
            // call's output at 1 MiB.
            distribution: AgentDistribution::Binary {
                version: "2.6.7",
                cmd: "opencode",
                args: &["acp"],
                env: &[],
                platforms: &[
                    PlatformBinary {
                        platform: "darwin-aarch64",
                        url: "https://github.com/anomalyco/opencode/releases/download/v2.6.7/opencode-darwin-arm64.zip",
                        sha256: None,
                    },
                    PlatformBinary {
                        platform: "darwin-x86_64",
                        url: "https://github.com/anomalyco/opencode/releases/download/v2.6.7/opencode-darwin-x64.zip",
                        sha256: None,
                    },
                    PlatformBinary {
                        platform: "linux-aarch64",
                        url: "https://github.com/anomalyco/opencode/releases/download/v2.6.7/opencode-linux-arm64.tar.gz",
                        sha256: None,
                    },
                    PlatformBinary {
                        platform: "linux-x86_64",
                        url: "https://github.com/anomalyco/opencode/releases/download/v2.6.7/opencode-linux-x64.tar.gz",
                        sha256: None,
                    },
                    PlatformBinary {
                        platform: "windows-aarch64",
                        url: "https://github.com/anomalyco/opencode/releases/download/v2.6.7/opencode-windows-arm64.zip",
                        sha256: None,
                    },
                    PlatformBinary {
                        platform: "windows-x86_64",
                        url: "https://github.com/anomalyco/opencode/releases/download/v2.6.7/opencode-windows-x64.zip",
                        sha256: None,
                    },
                ],
                dir_entry: None,
            },
        },
        AgentType::Hermes => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "Hermes Agent",
            description: "Nous Research's self-improving agent (ACP)",
            // DISTRIBUTION STORY (since 0.20.0): upstream retired the pip/PyPI
            // wheel channel (PyPI stops at 0.19.0), ships no wheels on the
            // GitHub release, and blocks git-tag source builds with an
            // install-channel guard (HERMES_NIX_BUILD) — shell installer /
            // Docker / Nix are the supported channels. The npm `hermes-agent`
            // package is a COMMUNITY bridge (wyrtensi/hermes-agent-npm, not
            // Nous Research), pinned here at an exact, audited version: its
            // postinstall clones the OFFICIAL repo at tag v1.1.0 verifying the
            // full commit SHA (064c0c9d…), bootstraps an isolated, uv-managed
            // Python 3.14 venv with a checksum-pinned uv, and runs `uv sync
            // --frozen --extra all --no-dev` (⊇ the acp+mcp extras) from
            // upstream's lockfile — all inside the npm package directory;
            // config/credentials stay in `~/.hermes`. Its `hermes` bin execs
            // the venv's real upstream console script, so `hermes acp` is the
            // same adapter the official install runs. Since 0.22.3 that bin,
            // finding no venv (an install that skipped the postinstall), first
            // provisions it the same way, writing its progress to stderr only
            // (`HERMES_NPM_AUTO_SETUP=0` turns that off). Keep the pin EXACT on
            // version bumps and re-audit the wrapper diff — the exact pin is
            // what bounds the third-party trust surface. `--frozen` (since
            // 0.21.4, which replaced `--locked`) still installs strictly from
            // upstream's `uv.lock` with its per-artifact hashes and never
            // re-resolves; it only skips the assertion that the lock is in sync
            // with `pyproject.toml`, a check whose strictness varies by uv
            // version. Since the checkout is pinned to an exact commit, that
            // lockfile is fixed content, so the installed dependency set is
            // exactly the pinned one, and `fetchAndVerifyPinnedTag` still
            // hard-compares `rev-parse <tag>^{commit}` against the 40-hex pin
            // before the `checkout --detach`.
            //
            // 1.0.3 audited (0.23.6 to 1.0.3; 1.0.0, 1.0.1 and 1.0.2 differ
            // from 0.23.6 the same way): only `package.json` moves (version,
            // description, upstream tag and commit), so `bin/`,
            // `scripts/postinstall.js` and `lib/` (uv 0.12.13 and its digest
            // table, the first-launch provisioning in `lib/provision.js`) are
            // still 0.23.0's; `engines.node` stays >=20, `pythonVersion` 3.14,
            // and the install marker still keys on the npm version, tag,
            // commit, Python and uv versions, so upgrading rebuilds the
            // checkout and its venv. The annotated tag v1.0.3 dereferences to
            // exactly 0d114645…, tagged by "Hermes Release Automation" on
            // 2026-12-12 (tag and commit both unsigned), 8,005 commits after
            // v0.23.6 by GitHub's count (v0.23.6 is its ancestor): upstream's
            // 1.0.0 (2026-12-08) and three patch releases. Despite the major
            // number, `acp_adapter/` changes little: imports move
            // (`tools/builtin/files/`, `tools/mcp/manager`), an edit on a
            // terminal backend other than the local one is proposed without
            // the host file's content, a `/steer` the turn ended before taking
            // runs as the session's next prompt, as literal text (and comes
            // back as a message if the turn was stopped), a permission card
            // answered elsewhere is closed as `failed`, and a session recorded
            // on a relay URL several custom entries share is restored on the
            // entry serving its model. `uv.lock` drops `semver` and five
            // `vercel-*` packages, adds `hypothesis`, `sortedcontainers` and
            // `vercel-workers`, and moves `av`, `ty` and `vercel`; `--extra
            // all` installs the same 105 packages on macOS arm64. `state.db`
            // moves to schema version 35: `sessions.project_id`,
            // `delivery_obligations.routing_metadata` and four indexes are
            // added, nothing removed. npm 11.17 runs the postinstall under
            // codeg's `--allow-scripts` (npm 12.2.3 did on 0.23.4); an install
            // that skipped it is provisioned by the first `hermes acp`, with
            // its progress on stderr only (about 55 s with uv's caches warm,
            // measured on 0.23.4).
            //
            // 1.0.4 audited (1.0.3 to 1.0.4): again only `package.json` moves
            // (version, description, upstream tag and commit); `bin/`,
            // `scripts/postinstall.js` and `lib/` are byte for byte 1.0.3's.
            // The annotated tag v1.0.4 dereferences to exactly 3158e077…,
            // tagged by "Hermes Release Automation" on 2026-12-14 (tag and
            // commit both unsigned), 481 commits after v1.0.3 by GitHub's count
            // (v1.0.3 is its ancestor). None of its 1,353 changed files is in
            // `acp_adapter/`, `tools/mcp/`,
            // `hermes_cli/gateway_runtime_start.py`, the `state.db` schema
            // (`persistence/sqlite/_schema*.py`) or `uv.lock`, and
            // `pyproject.toml` only adds a pytest setting, so `--extra all`
            // installs the same 105 packages at the same versions on macOS
            // arm64 and `state.db` stays at schema version 35. Three defaults
            // change: the daemon keeps a 16 MiB file of random bytes,
            // `.disk_reserve`, in the Hermes root (measured), which by its
            // source is deleted when the disk fills so Hermes can still start
            // (`runtime.disk_reserve_mb`, 0 turns it off; codeg's backup copies
            // only `state.db`); plugin auto-update is on
            // (`plugins.auto_apply`), so the daemon's plugin check applies
            // catalog updates to installed plugins; and a `/goal` runs up to
            // 250 continuation turns (`goals.max_turns`, was 20). By its
            // source, a `/compress` without a focus topic on a Codex-OAuth or
            // xAI Responses route now asks the provider for a native compaction
            // checkpoint before the local summary; `custom:codeg` never takes
            // that path. npm 11.17 still runs the postinstall under codeg's
            // `--allow-scripts`.
            //
            // 1.0.8 audited (1.0.4 to 1.0.8): again only `package.json` moves
            // (version, description, upstream tag and commit; 1.0.5 to 1.0.7
            // differ from 1.0.4 the same way); `bin/`, `scripts/postinstall.js`
            // and `lib/` are byte for byte 1.0.4's, and all 18 uv 0.12.13
            // digests in `lib/uv-installer.js` match astral's release (its
            // asset digests and `dist-manifest.json`). The annotated tag v1.0.8
            // dereferences to exactly a6a70598…, tagged by "Hermes Release
            // Automation" on 2026-12-20 (tag and commit both unsigned), 4,354
            // commits after v1.0.4 by GitHub's count (v1.0.4 is its ancestor).
            // `--extra all` installs the same 105 packages on macOS arm64, 32
            // of them at new versions (`nemo-relay` 0.11 to 1.0 among them);
            // `pyproject.toml` now says version 1.0.6, which only the venv's
            // package list shows (`agentInfo.version` is still "0.0.0").
            // `state.db` stays at schema version 35 and gains a
            // `tool_attempts` table, a `sessions_change_journal` table and
            // `session_admissions.transcript_mark`, nothing `parsers::hermes`
            // reads; a session 1.0.4 wrote loads, resumes and continues on
            // 1.0.8 after its daemon died. The daemon's spawner,
            // `hermes_cli/gateway_runtime_start.py`, is byte for byte 1.0.4's.
            // npm 11.17 still runs the postinstall under codeg's
            // `--allow-scripts`.
            //
            // Three changes in 1.0.8 reach codeg, all measured. (a)
            // `initialize` now advertises `sessionCapabilities.close`, so after
            // a fork codeg sends `session/close` for the parent
            // (`close_forked_parent`). Hermes answers `{}` in about 3 s, stops
            // the parent's codeg-mcp process and stamps the parent row
            // `ended_at` (`end_reason` `acp_disconnect`); a prompt on the
            // parent from the same viewer then fails with -32603 `not_found`,
            // while a second viewer loads it, prompts it and calls codeg-mcp in
            // it as before, and that prompt clears `ended_at`. The forked
            // session is the same with or without the close: on 1.0.4 and
            // 1.0.8 alike its calls to codeg-mcp fail ("… is not a known tool
            // name"), though `tool_search` lists them, whether the fork or the
            // resume names the servers. (b) The config.yaml MCP regression is
            // fixed (#172734): with codeg-mcp riding along, a config.yaml
            // server answers again in a new session and in a forked one. (c) A
            // turn whose provider cannot be reached at all no longer ends (by
            // its source any connection error with no HTTP answer whose first
            // hop fails a TCP connect; measured with the provider's port
            // closed): once the retries are spent it waits for the network for
            // up to `agent.offline_wait_minutes` (360 by default, 0 restores
            // the old failure), and no message reaches codeg while it waits
            // (none in 300 s), where 1.0.4 failed after about 308 s with -32603
            // `admitted_turn_failed` and "custom didn't respond in time on any
            // of 3 attempts …". codeg's Stop still ends it at once:
            // `session/cancel` answered the prompt `cancelled` in 0.5 s, with
            // "Operation interrupted: waiting for the network to come back.".
            // By its source 1.0.8 also turns `lsp.enabled` off and
            // `lsp.install_strategy` to `manual` by default, and matches a
            // tool result to its card by Hermes' call id rather than oldest
            // first. Otherwise the stdio A/B against 1.0.4 matches phase for
            // phase (see below).
            //
            // 1.1.0 audited (1.0.8 to 1.1.0): again only `package.json` moves
            // (version, description, upstream tag and commit); `bin/`,
            // `scripts/postinstall.js` and `lib/` are byte for byte 1.0.8's.
            // The annotated tag v1.1.0 dereferences to exactly 064c0c9d…,
            // tagged by "Hermes Release Automation" on 2026-12-23 (tag and
            // commit both unsigned), 2,187 commits after v1.0.8 (its ancestor).
            // `--extra all` installs 106 packages on macOS arm64: `quickjs-ng`,
            // a wheel for `computer_use`, is new. The old in-process ACP server
            // (`acp_adapter/server.py`, `commands.py`) is gone and
            // `gateway_server.py`, which already served codeg, reworks Stop and
            // Close: by its source a stop also cancels prompts still queued or
            // being submitted. `hermes_cli/gateway_runtime_start.py` is byte
            // for byte 1.0.8's. `state.db` stays at schema version 35 and gains
            // a `message_rare_rows` table and two triggers, nothing
            // `parsers::hermes` reads; a session 1.0.8 wrote loads, resumes and
            // continues on 1.1.0. The stdio A/B against 1.0.8 (new, load,
            // resume, fork with the parent closed) matches phase for phase but
            // for how many `config_option_update`s a turn pushes, by timing. An
            // unreachable provider was not re-measured. By its source also: an
            // MCP server that answers 401 to a request without credentials
            // counts as needing sign-in, tool errors carry the HTTP rejection's
            // detail, and `approvals.tools` sets approval per tool (empty by
            // default). npm 11.17 still runs the postinstall under codeg's
            // `--allow-scripts`.
            //
            // Known regression on 1.1.0, measured and as on 0.23.1. From
            // 0.22.3 `hermes acp` is a viewer: sessions, turns and MCP
            // servers run in a shared `gateway run --idle-exit` daemon, which
            // the first viewer for a `HERMES_HOME` starts with its own
            // environment and later viewers share; with no viewer left it exits
            // after `gateway.unmanaged_idle_exit_seconds` (600 by default; about
            // 650 s as measured on 0.22.7). Where the daemon is a child of the
            // viewer that started it (on
            // Linux and Windows by its source, and on macOS when launchd refuses
            // the one-off job Hermes asks it to run), codeg's process-tree stop
            // takes the daemon down with that viewer: another Hermes
            // conversation's next prompt starts a new one (history kept), a turn
            // it is running ends `cancelled`, and a prompt sent right after
            // fails with -32603 ("Gateway disconnected; turn outcome is
            // unknown…" or "Gateway draining: not_ready", by timing), while one
            // sent seconds later works. When launchd takes the job, the daemon
            // runs outside the viewer's tree and the stop reaches only that
            // viewer (both setups measured on macOS on 0.23.4; on 1.0.3, 1.0.4,
            // 1.0.8 and 1.1.0 the child setup was re-measured, and the code
            // that spawns the daemon, `hermes_cli/gateway_runtime_start.py`,
            // only moved its choice of Python into `_daemon_python` in 1.0.3
            // (measured: the npm venv's) and now reaps the child from a thread,
            // and 1.0.4, 1.0.8 and 1.1.0 leave it byte for byte: still detached
            // into its own session as the viewer's child on POSIX, and through
            // launchd first on macOS). Re-check it on the next bump.
            // Through 1.0.4, in a session that also got MCP servers over the
            // wire, as every session with codeg-mcp injected does, each call to
            // a config.yaml `mcp_servers` entry failed with "MCP server
            // '<name>' is not connected", while the same server answered in a
            // session with none (upstream issue #143502); codeg hands Hermes
            // the user's own servers only through config.yaml, so they were cut
            // off whenever codeg-mcp rode along. #172734, in 1.0.8, fixes it:
            // measured, both kinds answer in one session.
            //
            // A daemon outlives an upgrade (measured on macOS, 0.23.6 to 1.0.3;
            // the attach again at each bump through 1.0.8 to 1.1.0): a viewer
            // attaches to whatever daemon already serves its `HERMES_HOME`,
            // with no version check, so after codeg upgrades the npm package,
            // a daemon of the old version that outlived its viewers (a launchd
            // job, or a viewer that exited by itself) keeps serving every new
            // session until it idles out. With the old install removed, as codeg's clean
            // reinstall does first, the old daemon cannot import the modules it
            // loads lazily: the first turn that called a tool failed with
            // -32603 `admitted_turn_failed` (`ModuleNotFoundError` in its
            // `agent.log`). `hermes gateway stop` ends an idle daemon in about
            // 1 s (without a terminal it refuses while sessions are live,
            // unless given `-y`). Nothing here is new in 1.1.0 (viewers have
            // attached this way since 0.22.3), and codeg does nothing about it.
            //
            // Otherwise 1.1.0 answers as 1.0.8, 1.0.4, 1.0.3, 0.23.6 and 0.23.1
            // did (except `sessionCapabilities.close`, above), as far as
            // checked:
            // `initialize` is the same (`protocolVersion: 1`,
            // `agentInfo.version` "0.0.0"); the session reply (legacy `models`
            // and `modes`, and Hermes' own `edit_approval_policy` / `model` /
            // `reasoning_effort` with the same value ids), the answers to
            // `session/set_model`, `session/set_mode` and
            // `session/set_config_option`, load, resume and list, the 14 slash
            // commands and the approval request for a terminal command (the
            // same five options) match phase for phase, so they fold into
            // codeg's selectors (`acp::connection`) as before. The model sees
            // 19 top-level tools: `manage_connections`, moved into the
            // `tool_search` catalog in 0.23.2, is back (1.0.0 dropped it from
            // `tools.tool_search.defer`). Hermes resends its whole option list,
            // unchanged, in a `config_option_update` at the end of every turn
            // and once or twice (by timing) after each model switch. A model
            // picked during a turn is answered `{}`, Hermes says "<model>
            // applies from your next message." and runs the next turn on it,
            // but until that turn its pushes still name the running model, so
            // codeg's selector shows that one until the turn ends; the saved
            // pick is untouched. By its source Hermes also offers a
            // `service_tier` option, only on first-party fast-mode routes
            // (Anthropic, xAI, OpenAI) and never on `custom:codeg` (measured
            // absent there); codeg passes it through like any other option.
            // With codeg's own provider config (`model.provider: custom:codeg`
            // and `providers.codeg`), the model a session starts on is listed
            // as `custom:codeg:<model>` (0.22.2: `custom:<model>`), so a pick
            // saved under the old id is not replayed; the session still starts
            // on the configured model. codeg-mcp's tools are
            // `mcp__editor_codeg_mcp_<8 hex>__<tool>`, which codeg still
            // recognises, reached through `tool_search` / `tool_call`, and
            // every stdio MCP server gets the same environment keys,
            // `HERMES_HOME` included and no plugin session values (from 0.23.2
            // Hermes withholds credentials it reads itself from `.env` unless a
            // server's `env` names them). `state.db` is at schema version 35
            // (34 on 0.23.6, unchanged through 1.1.0) with every column
            // `parsers::hermes` reads; 0.23.2 added
            // `sessions.prompt_cache_clock` and a `resumable_subagents` table,
            // and 0.23.3 moved Hermes' own store access behind a persistence
            // interface without moving the file. A session 0.23.6 wrote loads,
            // resumes and continues on 1.0.3 after its daemon died, the open
            // migrating the file to 35, and one 1.0.3 wrote does the same on
            // 1.0.4, one 1.0.4 wrote on 1.0.8, and one 1.0.8 wrote on 1.1.0.
            // Sessions are `local-<64 hex>` with `source = 'local'`.
            // Load and resume neither rewrite message rows nor clear `ended_at`
            // (the next prompt does), and a literal `\x00json:` message stays
            // escaped; through 0.22.2 load and resume did both and stored such
            // a message decoded, and `parsers::hermes` reads either shape,
            // taking a session's last activity from its newest message rather
            // than `ended_at`. By its source 0.23.1 also takes a turn the
            // provider refused for safety out of the model context (`active =
            // 0`, which `parsers::hermes` skips like a rewound turn), while its
            // own load replay still shows the refused ask with a notice (not
            // re-checked since 0.23.1). From 0.23.2 each viewer and the daemon
            // may start a detached default-plugin installer that fetches the
            // plugin catalog; it is the viewer's child, so codeg's stop ends it
            // too. On 1.0.3 the first launch also adds the `google` plugin
            // (Gemini moved there) to config.yaml's `plugins.enabled`. By its
            // source, the daemon of 1.0.3 can also compact an idle session in
            // the background, but only when
            // `compression.idle_compact_after_seconds` is set (0 by default;
            // codeg never sets it), and what that writes is the same
            // compression continuation a `/compress` writes; from 1.0.0
            // `compression.prepare_ahead` is on by default, so a compaction's
            // summary is written ahead, in the background, near the threshold.
            // By its source, from 0.23.4 a profile that a host plugin marks as
            // run elsewhere makes `hermes acp` print a refusal to stderr and
            // exit 1 before `initialize`; codeg's own config never does that.
            // `hermes --version` prints `Hermes Agent v1.1.0 (2026.9.24) ·
            // stable · local 064c0c9df2d1` first, which is the line codeg
            // parses; the update check it runs next took 4 to 5 s with a route to
            // GitHub (33 to 36 s the first times, on a busy machine) and 11.7 s
            // with the proxy black-holed (5 to 8 s and 11.4 s on 1.0.8). From
            // 1.0.0 the official installers and `hermes setup` offer to start
            // Hermes at login, on by default; neither the npm postinstall nor
            // `hermes acp --setup` (still `hermes model` plus a browser-tools
            // prompt) does, and no LaunchAgent was written.
            //
            // Launch preference: `resolve_npx_command("hermes")` checks PATH,
            // then `~/.local/bin` (the official installer's target), then the
            // npm global prefix. Whatever is on the app's PATH wins first; past
            // that, an official-installer `hermes` (which self-updates)
            // outranks the npm-managed copy even when the app's PATH lacks
            // `~/.local/bin`. The npm global install is the managed/one-click
            // channel codeg's Install button drives.
            distribution: AgentDistribution::Npx {
                version: "1.1.0",
                package: "hermes-agent@1.1.0",
                cmd: "hermes",
                args: &["acp"],
                env: &[],
                // The wrapper declares engines.node >=20; its bins are plain
                // passthrough scripts (no build step at require time).
                node_required: Some("20.0.0"),
            },
        },
        AgentType::CodeBuddy => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "CodeBuddy",
            description: "Tencent Cloud's official AI coding assistant (ACP)",
            // 2.160.0 through 2.161.2 loaded `esbuild` unguarded at startup
            // while listing it only as an OPTIONAL dependency, so an install
            // that skipped optional deps died on `--acp` ("Cannot find module
            // 'esbuild'"); codeg's own `npm install -g` passes
            // `--include=optional`, so managed installs always had it. 2.161.3
            // dropped `esbuild` entirely (no dependency lists it, no bundle
            // loads it), and 2.168.2 still answers `initialize`, and runs whole
            // turns, from an install without optional dependencies. Neither
            // declared dependency is loaded at runtime: the bundles carry their
            // own copies of `@openai/agents-core` and of the ACP TypeScript
            // SDK. 2.167.0 swapped `@agentclientprotocol/sdk-server` (an alias
            // of `@agentclientprotocol/sdk@1.4.0`) for
            // `@agentclientprotocol/sdk@1.7.0` and moved the inlined copy to
            // 1.7.0 with it. `--acp` runs `dist/codebuddy-headless.js`, which
            // the launcher picks for it, not `dist/codebuddy.js`.
            //
            // The 1.7.0 transport caps an incoming line at 32 MiB, and a longer
            // one gets no error reply: 2.168.0 and 2.168.2 stop reading stdin
            // and never answer again, though the process stays up, where
            // 2.164.0 read and answered the same 33 MiB line. A prompt reaches that size with
            // roughly 24 MiB of images, which codeg's attachment limits allow.
            // The transport also honours `$/cancel_request` now, but a
            // `session/prompt` it names keeps running until `session/cancel`,
            // as before.
            //
            // Otherwise 2.167.0 and 2.168.0 (2.165.0 and 2.166.0 were never
            // published) leave the wire codeg reads alone: `initialize` and the
            // unauthenticated `session/new` answer match 2.164.0, no
            // `sessionUpdate` kind or `session/*` method came or went, and
            // argument streaming is the same code. Recorded turns (text, a Read
            // over `fs/read_text_file`, a Bash call over `terminal/create`, a
            // sub-agent, an MCP tool behind `DeferExecuteTool`) match 2.164.0
            // frame for frame apart from usage numbers and the notifications
            // below. Argument-streaming `tool_call_update` frames carry the
            // sub-agent link (`codebuddy.ai/parentToolCallId`) inside `_meta`,
            // where codeg nests child calls from, and after a call's first frame
            // they are merged over a 100 ms window (flushed early at 64 KiB),
            // each merged frame carrying the latest `rawInput` and `_meta`.
            //
            // 2.168.2 (2.168.1 was never published; 2.168.2 republishes it)
            // leaves that wire alone too: the inlined ACP SDK is the same 1.7.0
            // copy, no `sessionUpdate` kind, `session/*` method or
            // `_codebuddy.ai/*` notification came or went, and the recorded
            // turns, `/init` with its `session/load` replay, a denied
            // permission, both cancel paths and the 33 MiB stall match 2.168.0
            // frame for frame apart from usage numbers. It ships sandbox-cli
            // 5.9.0-beta.8, an older build than 2.168.0's beta.9, which runs
            // only while a session's `sandbox` config option is on (off by
            // default); Bash goes over `terminal/create` either way.
            //
            // Mods (function hooks) load by default. While loaded they send
            // `_codebuddy.ai/modRenderInvalidate` to every connection and, since
            // 2.167.0, `_codebuddy.ai/modSlots` only to connections that hold a
            // session; neither names one, so they are never parked for a
            // session router. 2.167.0 added `_codebuddy.ai/modResidentInvalidate`
            // `{sessionId, generation}`, sent whenever the mods reload,
            // including right after `session/new` and `session/load` with no mod
            // installed. It names the session, so it reaches that session's
            // router, which ignores it like any ext notification codeg does not
            // know. 2.168.0 and 2.168.2 also repeat `available_commands_update`
            // (same list) about two seconds after `session/new`.
            //
            // Three changes reach the history parser. 2.162.0 through 2.164.0
            // persisted task-list reminders for the model as `<system-reminder>`
            // user records flagged `isMeta`; 2.167.0 stopped writing them but
            // leaves those already on disk, which `parsers::codebuddy` drops like
            // every injected record. Since 2.167.0 a built-in prompt command
            // such as `/init` is stored as its `<command-message>` /
            // `<command-name>` (and `<command-args>`) tags followed by the prompt
            // it expands to, where 2.164.0 stored the expansion alone; custom
            // commands were already stored that way. CodeBuddy's own replay
            // shows the command as typed, and `parsers::codebuddy` folds the
            // record back to it the same way. And `--acp` no longer prunes old
            // sessions: the 30-day cleanup runs only when
            // `CODEBUDDY_SESSION_HISTORY_CLEANUP` is `1`/`true`, which the
            // launcher sets for interactive launches only, so CodeBuddy's own
            // interactive runs still clean the directory codeg reads. The usage
            // writer is the same code from 2.164.0 through 2.168.2: a Chat
            // Completions model's records carry the provider's `prompt_tokens`
            // / `completion_tokens`, a custom Responses-API model's (2.163.0+)
            // the agents SDK's `inputTokens` / `outputTokens`, on the last item
            // of each response (a `function_call` when the request ends in a
            // tool call); the parser reads both. 2.168.2 adds a
            // `providerData.contextTokens` to the compaction summary record,
            // which the parser does not read, and a `request-recovery` record
            // that only CodeBuddy's SDK server writes, never `--acp`; the
            // parser skips it like any record type it does not know.
            //
            // 2.168.2's interactive TUI starts a new blank session in PTC mode
            // (Code Mode), where the model's only direct tool is `REPL`, whose
            // JavaScript calls the other tools. `--acp` sessions skip that
            // default, and a host that does not declare `mainAgentSupport`
            // (codeg does not) gets standard mode even for a session the TUI
            // ran in PTC: `session/load` and `session/resume` then offer the
            // standard tools, and the load replay announces the old `REPL`
            // calls like any tool call. On disk a PTC step is one
            // `function_call` named `REPL`, with `code` and `description` as
            // its arguments, and a result whose text is a `{result, stdout,
            // stderr}` JSON object; the tools that code called leave no records
            // of their own (2.171.0 adds a `replToolCalls` list of them to the
            // result, which the parser does not read). The `session-meta`
            // records keep saying `codebuddy.ai/mainAgent: "ptc"` after
            // standard turns join the file; each record's `providerData.agent`
            // (`ptc`, then `cli`) is what tells the turns apart.
            // `parsers::codebuddy` shows each step as a `REPL` tool card and
            // skips `session-meta`.
            //
            // 2.170.0, after 2.168.3 and 2.169.0, keeps `bin/codebuddy` and the
            // inlined ACP SDK byte for byte. It still answers `initialize` with
            // `protocolVersion: 1` and runs whole turns from an install without
            // optional dependencies, and no `sessionUpdate` kind, `session/*`
            // method or `_codebuddy.ai/*` notification came or went. Recorded
            // turns (text, Read and Write/Edit over `fs/*`, Bash over
            // `terminal/create`, a sub-agent, an MCP tool behind
            // `DeferExecuteTool`, a denied permission, both cancel paths, `/init`
            // with its `session/load` replay) match 2.168.2 frame for frame apart
            // from usage numbers and a new `_meta.effortOptions` list on each
            // `models.availableModels` entry, which codeg does not read, and the
            // 33 MiB line still stalls stdin. `session/load` now replays an image
            // the user attached as a `resource_link` to its file under
            // `~/.codebuddy/blobs/` rather than a base64 `image` block, whatever
            // the client advertises; codeg drains that replay unread. The
            // transcript records the parser reads keep their shape, and
            // sandbox-cli 5.11.0-beta.1 still runs only while a session's
            // `sandbox` option is on. A codeg-launched CodeBuddy does not update
            // itself: the auto-update scheduler, and the `autoUpdates` /
            // `DISABLE_AUTOUPDATER` gate on it, ship only in the interactive
            // `dist/codebuddy.js`, not in the headless bundle `--acp` runs.
            //
            // 2.171.0 keeps `bin/codebuddy` byte for byte, and its inlined ACP
            // SDK is the same 1.7.0 copy apart from minified names;
            // `package.json` changes only its version. `initialize` answers
            // exactly as before (`protocolVersion: 1`), no `sessionUpdate`
            // kind, `session/*` method or `_codebuddy.ai/*` notification came or
            // went, and the recorded turns (2.170.0's set, plus an attached
            // image and a sandboxed Bash) match 2.170.0 frame for frame apart
            // from usage numbers. So do the transcripts and blob store the
            // parser reads. The 33 MiB line still stalls stdin, the headless
            // bundle still has no auto-update scheduler, and an install without
            // optional dependencies still runs whole turns. A turn can now take
            // longer: a model request that fails before generation starts is
            // retried as the gateway's `retry_policy` allows or, without one,
            // on 429, 408, 409 and 5xx other than 570–579, up to 8 times with
            // waits from 1 s doubling to 32 s (longer when the server's
            // `Retry-After` asks). Nothing new reaches the wire while it waits,
            // and stopping the turn ends the wait.
            //
            // 2.177.0 (after 2.172.1, 2.173.0, 2.174.0, 2.175.0 and 2.176.0;
            // 2.172.0 was never published) changes `bin/codebuddy` only by a
            // `daemon status` shortcut behind `CODEBUDDY_DAEMON_STATUS_BRIEF=1`;
            // `--acp` still runs `dist/codebuddy-headless.js`. Its inlined ACP
            // SDK is now 1.9.0 with the same transport, so the 33 MiB line still
            // stalls stdin and `$/cancel_request` still leaves a prompt running
            // until `session/cancel`. One SDK change is stricter: a
            // `session/new` or `session/load` whose `mcpServers` holds an entry
            // that fails the schema is now refused whole (-32602) where 2.171.0
            // dropped that entry. codeg's typed entries always pass, and a stdio
            // server handed over on `session/new` still starts and reaches the
            // model. `initialize` still answers `protocolVersion: 1` (adding
            // `codeModeSupport`), no `sessionUpdate` kind or `session/*` method
            // came or went, and an install without optional dependencies still
            // runs whole turns. `delegate` left the modes and the `mode` option
            // (`session/set_mode` to it now fails; codeg skips a saved mode the
            // session no longer lists), `/delegate` joined the commands, and a
            // `codeMode` option (`off` by default, `all` for PTC) joined the
            // selectors; it locks after the first reply. With `all`, the calls
            // the REPL makes arrive as tool calls of their own, without their
            // input and linked to the REPL call only by
            // `_meta["codebuddy.ai"].toolMetaData.replOrigin.containerToolCallId`.
            // codeg nests a CodeBuddy tool call only under a sub-agent's Agent
            // call (`codebuddy.ai/parentToolCallId`), so they show as cards of
            // their own. Models, `thought_level`, `sandbox` and `multitask` keep
            // their values. Otherwise the recorded turns match 2.171.0 frame for
            // frame apart from usage numbers, a `timestamp` in a cancelled
            // prompt's `_meta`, and a sandboxed Bash's `tool_executing` phase
            // update arriving when the command starts. Transcripts gain
            // `session-meta` records with a `contextWindow` and, in Code Mode, a
            // `replPresentation` in the REPL result; the parser reads neither.
            // The headless bundle still has no auto-update scheduler, and a
            // retry now waits 90–110% (was 75–100%) of 1 s doubling to 32 s.
            //
            // 2.177.1 changes `bin/codebuddy` only by a comment, and `--acp`
            // still runs `dist/codebuddy-headless.js` with the same inlined ACP
            // SDK 1.9.0, so the 33 MiB line still stalls stdin and
            // `$/cancel_request` still leaves a prompt running until
            // `session/cancel`. `initialize` and the unauthenticated
            // `session/new` answer exactly as before (`protocolVersion: 1`),
            // every selector offers the same values, no `sessionUpdate` kind or
            // `session/*` method came or went, and an install without optional
            // dependencies still runs whole turns. The recorded turns (2.177.0's
            // set, plus a Stop while a permission request is pending) and their
            // transcripts match 2.177.0 apart from usage numbers. One
            // notification is new: when an auxiliary model call (the Explore
            // sub-agent's, say) on a lite model the user set in
            // `variantModels.lite` fails with HTTP 401, CodeBuddy deletes that
            // setting and sends `_codebuddy.ai/liteModelReset` `{sessionId,
            // previousModelId, defaultModelId}`, possibly after the turn's
            // answer. It names the session, so that session's router ignores it
            // like any ext notification codeg does not know. The headless bundle
            // still has no auto-update scheduler, the retry policy is unchanged,
            // and the new background-session prewarm pool serves only the
            // daemon's job workers.
            //
            // Two behaviours around a Stop, the same in 2.171.0, 2.177.0, 2.177.1,
            // 2.179.0, 2.179.2, 2.179.3, 2.180.0, 2.181.0, 2.182.0, 2.183.0,
            // 2.184.0, 2.185.0, 2.186.0, 2.187.0, 2.188.0, 2.188.1, 2.189.0,
            // 2.190.0, 2.191.1, 2.191.3 and 2.191.6, need codeg's help.
            // CodeBuddy answers a `session/prompt` that starts within 500 ms of a
            // `session/cancel` it took mid-turn with `cancelled`, without running
            // the prompt or keeping it in its history, so codeg holds the first
            // prompt after a Stop until 600 ms after the cancelled prompt's answer
            // (`CODEBUDDY_CANCEL_BARRIER` in `acp::connection`). And after a Stop
            // that caught a permission request, CodeBuddy answers the next prompt
            // it runs `cancelled` although it finished, with
            // `_meta["codebuddy.ai/finishReason"]: "stop"`, which codeg ends as
            // `end_turn` (`codebuddy_stop_reason`).
            //
            // 2.179.0 (after 2.178.0 and 2.178.1) fixes the MCP ask that held
            // the pin at 2.177.1. The model reaches an MCP tool through
            // `DeferExecuteTool`, which 2.178.1 ran inside the run's tool catalog:
            // the MCP call asked a second time under the same `toolCallId` and
            // resolved that ask as a denial whatever the client answered, so the
            // server's tool was never called. 2.179.0 keeps a
            // `DeferExecuteTool` approved through the ACP permission request out
            // of that catalog (outside Code Mode): it asks once, for
            // `DeferExecuteTool`, and Allow runs the tool. Measured with a stdio
            // MCP server handed over on `session/new`, the way codeg-mcp arrives:
            // Allow, Always Allow, Allow after 1.5 s, and Allow in the
            // `acceptEdits` and `plan` modes each ask once and reach the server;
            // Reject answers `cancelled` with `codebuddy.ai/outcome:
            // "PERMISSION_DENIED"`, as 2.177.1 does. `--acp` still runs
            // `dist/codebuddy-headless.js` with the same inlined ACP SDK 1.9.0, so
            // the 33 MiB line still stalls stdin and `$/cancel_request` still
            // leaves a prompt running until `session/cancel`, and `initialize`
            // still answers `protocolVersion: 1`. As in 2.178.1, a client that
            // does not declare `mainAgentSupport`, as codeg does not, gets
            // neither Code Mode nor the tool-mode option (`codeModeSupport` and
            // `toolModeSupport` false; setting `codeMode` fails -32602), so the
            // `codeMode` selector 2.177.0 added is gone. The modes, models,
            // `thought_level`, `sandbox` and `multitask` keep their values, and no
            // `sessionUpdate` kind, `session/*` method or `_codebuddy.ai/*`
            // notification came or went. Each tool start now also sends a
            // `session_info_update` with a `tool_executing` phase, which codeg
            // does not read, and `_codebuddy.ai/liteModelReset` follows any failed
            // lite-model call (retried once first), not only HTTP 401.
            // `bin/codebuddy` turns the 30-day session cleanup on with an
            // in-process marker instead of an environment variable, and still
            // not for `--acp`: a 60-day-old session survives unless
            // `CODEBUDDY_SESSION_HISTORY_CLEANUP` is set. Transcripts keep the
            // shapes the parser reads, 2.179.0 loads a session 2.177.1 wrote with
            // the same replay, and an install without optional dependencies still
            // runs whole turns.
            //
            // 2.179.2 (after 2.179.1) keeps `bin/codebuddy` byte for byte, and
            // its inlined ACP SDK is the same 1.9.0 copy with the same transport,
            // so the 33 MiB line still stalls stdin and `$/cancel_request` still
            // leaves a prompt running until `session/cancel`; `package.json`
            // changes only its version. `initialize` and the unauthenticated
            // `session/new` answer exactly as 2.179.0 does (`protocolVersion:
            // 1`), every selector offers the same values, and no `sessionUpdate`
            // kind, `session/*` method or `_codebuddy.ai/*` notification came or
            // went; 2.179.1 only adds a `_codebuddy.ai/syncWorkspaceDirs` request
            // for the client to send, which codeg does not. The recorded turns
            // (2.179.0's set, plus an empty model reply to the agent and to a
            // sub-agent, and a Stop during a sub-agent) and their transcripts
            // match 2.179.0, and 2.179.2 loads a session 2.179.0 wrote with the
            // same replay. An MCP tool still asks once, for `DeferExecuteTool`,
            // and Allow runs it. 2.179.1 lets a Stop wait up to 3 s for a running
            // sub-agent's round to settle; measured, the cancelled prompt was
            // still answered within 80 ms. When a slow background summary
            // request held that answer back (12 to 24 s, in 2.179.0 too), the
            // prompt codeg's hold releases 5 s after the cancel ran normally.
            // In the bundle, not triggered: a run that ends on an internal
            // empty-output error (the changelog names a resumed team member) now
            // answers `refusal`, with the cause in
            // `_meta["codebuddy.ai/errorMessage"]`, which codeg reports as a
            // refusal; an empty reply from the model still answers `cancelled`,
            // as before. The headless bundle still has no auto-update scheduler,
            // `--acp` still does not prune sessions, and an install without
            // optional dependencies still runs whole turns.
            //
            // 2.179.3 keeps `bin/codebuddy` byte for byte, and its inlined ACP
            // SDK is the same 1.9.0 copy with the same transport, so the 33 MiB
            // line still stalls stdin and `$/cancel_request` still leaves a
            // prompt running until `session/cancel`; `package.json` changes only
            // its version. The SDK now loads when the stdio connection is set up
            // rather than at server start, and an `initialize` sent right after
            // spawn still gets the same answer (`protocolVersion: 1`) with no
            // frame before it. The unauthenticated `session/new` answer is
            // unchanged, every selector offers the same values, and no
            // `sessionUpdate` kind, `session/*` method or `_codebuddy.ai/*`
            // notification came or went. The recorded turns (2.179.2's set, plus
            // a model request failing with HTTP 400 and a session directory
            // deleted between two prompts) and their transcripts match 2.179.2
            // apart from usage numbers, how much text a cancelled turn streamed
            // before the cancel landed, and two harmless differences: a model
            // error that gives its code as a digit string now carries that code
            // (503, was 0) inside the `_meta["codebuddy.ai/errorMessage"]` of its
            // `refusal` answer and in the failed turn's record, neither of which
            // codeg reads, and some `session/load` replays send the same
            // `available_commands_update` list one time fewer. 2.179.3 loads a
            // session 2.179.2 wrote with the same replay, an MCP tool still asks
            // once, for `DeferExecuteTool`, and Allow runs it, and the new
            // enterprise checks (scanning a file for sensitive content before it
            // is read, sandbox rules from the enterprise console) stay off
            // without an enterprise policy. The headless bundle still has no
            // auto-update scheduler, `--acp` still does not prune sessions, and an
            // install without optional dependencies still runs whole turns.
            //
            // 2.180.0 keeps `bin/codebuddy` byte for byte, and its inlined ACP
            // SDK is the same 1.9.0 copy with the same transport, so the 33 MiB
            // line still stalls stdin and `$/cancel_request` still leaves a
            // prompt running until `session/cancel`; `package.json` changes only
            // its version and the sandbox-cli pins (5.12.0-beta.5 to beta.7).
            // `initialize` and the unauthenticated `session/new` answer exactly
            // as 2.179.3 does (`protocolVersion: 1`), every selector offers the
            // same values, and no `sessionUpdate` kind, `session/*` method or
            // `_codebuddy.ai/*` notification came or went. The new model
            // `toolMode` setting cannot turn on Code Mode for codeg: a client
            // that does not declare `mainAgentSupport` stays in the standard
            // mode (CodeBuddy logs `reason=gate_off`), even with
            // `CODEBUDDY_CODE_MODE_ENABLED=1`, and the model gets the same 23
            // tools, without `REPL`. `AskUserForStructuredInput` still needs
            // `CODEBUDDY_ENABLE_ASK_USER_FOR_STRUCTURED_INPUT` and a client that
            // declares form elicitation, so codeg never gets it. An MCP tool
            // that returns only `structuredContent` now shows that JSON to the
            // model, in the tool card and in the transcript, instead of "(No
            // output)"; codeg-mcp's results, which carry text as well, are
            // unchanged. In the `auto` mode an MCP call is judged by
            // CodeBuddy's own reviewer, which now retries more, but the card and
            // answer codeg sees are the same. With saved memories, the first
            // prompt now also hands the model a summary of them, which is not
            // written to the transcript. The recorded turns (2.179.3's set,
            // plus the `auto` mode and structured MCP results) and their
            // transcripts match 2.179.3 apart from usage numbers and timing, and
            // 2.180.0 loads a session 2.179.3 wrote with the same replay. An MCP
            // tool still asks once, for `DeferExecuteTool`, and Allow runs it.
            // Of seven Stops during a sub-agent, six were answered within 230
            // ms or after the background summary request's 12 to 14 s hold, as
            // before, and one after 2.7 s, within the 3 s 2.179.1 allows for a
            // running round. The headless bundle still has no auto-update
            // scheduler, `--acp` still does not prune sessions, and an install
            // without optional dependencies still runs whole turns.
            //
            // 2.181.0 changes `bin/codebuddy` only to send two new commands
            // (`plugin test` and `--eval-mock-server`) to the headless bundle, so
            // `--acp` still runs `dist/codebuddy-headless.js`; `package.json`
            // changes only its version. Its inlined ACP SDK is the same 1.9.0
            // code, minified differently, with the same 32 MiB line limit, so the
            // 33 MiB line still stalls stdin and `$/cancel_request` still leaves
            // a prompt running until `session/cancel`. `initialize` and the
            // unauthenticated `session/new` answer exactly as 2.180.0 does
            // (`protocolVersion: 1`), every selector offers the same values, and
            // no `sessionUpdate` kind, `session/*` method or `_codebuddy.ai/*`
            // notification came or went. A client can now ask for the tool-mode
            // option with a `toolModeSupport` flag of its own; codeg sends
            // neither that nor `mainAgentSupport`, so it still gets neither Code
            // Mode nor the option (CodeBuddy logs `reason=gate_off`, even with
            // `CODEBUDDY_CODE_MODE_ENABLED=1`), and the model the same 23 tools,
            // without `REPL`. Two MCP results change, measured with a stdio
            // server named `codeg-mcp` handed over on `session/new`: a result
            // with `isError` now ends its card `failed` (it was `completed`) and
            // is written to the transcript with the server's text as
            // `toolResult.error`, which `parsers::codebuddy` already reads as a
            // failure; and an argument the tool's schema does not name now
            // reaches the server unless that schema says `additionalProperties:
            // false` (2.180.0 refused the call). The tools are still named
            // `mcp__codeg-mcp__<tool>`, and each call still asks once, for
            // `DeferExecuteTool`, and Allow runs it. A Bash run in the background
            // still runs in codeg's terminal, and whatever exit status codeg
            // reports for it (a code, a signal or none), CodeBuddy sends nothing
            // more for it. A custom model that answers that the account has no
            // balance or is in arrears (余额不足, 账户已欠费) is no longer retried:
            // the prompt answers `refusal` at once instead of after 8 retries
            // over about 2 minutes. Apart from those MCP results and that retry,
            // the recorded turns (text, Read and Write over `fs/*`, Bash, a
            // sub-agent, MCP Allow and Reject, a denied permission, both cancel
            // paths, images, `/init` with its replay, empty replies and the 33
            // MiB line, plus background shells and a reload while a background
            // task runs; the `auto` mode was not re-run) and their transcripts
            // match 2.180.0 apart from usage numbers and timing, and 2.181.0
            // loads a session 2.180.0 wrote with the same replay. Of three Stops during a sub-agent, the
            // cancelled prompt was answered after 35 ms, 638 ms and, behind the
            // background summary request, 12.2 s. The headless bundle still has
            // no auto-update scheduler, `--acp` still does not prune sessions,
            // and an install without optional dependencies still runs whole
            // turns.
            //
            // 2.182.0 keeps `bin/codebuddy` byte for byte and its inlined ACP
            // SDK transport (1.9.0, 32 MiB line limit) too, so the 33 MiB line
            // still stalls stdin and `$/cancel_request` still leaves a prompt
            // running until `session/cancel`; `package.json` changes only its
            // version. `initialize` and the unauthenticated `session/new` answer
            // exactly as 2.181.0 does (`protocolVersion: 1`), every selector
            // offers the same values, and no `sessionUpdate` kind, `session/*`
            // method or `_codebuddy.ai/*` notification came or went. The command
            // list adds `/new`, which starts a fresh conversation the way
            // `/clear` does. Rejecting a permission still answers `cancelled`
            // with `PERMISSION_DENIED`: handing a rejection back to the model
            // instead is new only for WorkBuddy's desktop host with
            // `WORKBUDDY_UNATTENDED=1`. The `goal-state` record `/goal` now
            // writes is skipped by the parser like any record type it does not
            // know. The recorded turns (2.181.0's set, plus a rejected Bash; the
            // `auto` mode's MCP call fails the same way on both against the fake
            // reviewer) and their transcripts match 2.181.0 apart from usage
            // numbers, timing and one fewer idle `session_info_update` per turn,
            // and 2.182.0 loads a session 2.181.0 wrote with the same replay. A
            // stdio server named `codeg-mcp` still asks once per call, for
            // `DeferExecuteTool`, and Allow once runs it. Of three Stops during
            // a sub-agent, the cancelled prompt was answered after 77 ms, 34 ms
            // and, behind the background summary request, 13.4 s. The headless
            // bundle still has no auto-update scheduler, `--acp` still does not
            // prune sessions, and an install without optional dependencies
            // still runs whole turns.
            //
            // 2.183.0 keeps `bin/codebuddy` byte for byte and its inlined ACP
            // SDK transport (1.9.0, 32 MiB line limit), so the 33 MiB line
            // still stalls stdin and `$/cancel_request` still leaves a prompt
            // running until `session/cancel`; `package.json` changes its
            // version and the sandbox-cli pins (5.12.0-beta.7 to beta.9).
            // `initialize` and the unauthenticated `session/new` answer exactly
            // as 2.182.0 does (`protocolVersion: 1`), every selector offers the
            // same values, the command list is the same, and no
            // `sessionUpdate` kind, `session/*` method or `_codebuddy.ai/*`
            // notification came or went. The new refusal to switch the
            // permission mode while a background task runs ("Sandbox rules can
            // only change after background tasks finish") applies only to
            // CodeBuddy's server sessions: under `--acp`, with a background
            // Bash still running in codeg's terminal, `session/set_mode` and
            // `session/set_config_option` still answer `{}` and the mode
            // changes. The command approvals now reused by prefix within a
            // session are the sandbox's own: with the sandbox off, each Bash
            // call, a repeat or a prefix match of one allowed once included,
            // still asks. An empty model reply's transcript record gains a
            // `providerData.error.category`, which the parser does not read.
            // The recorded turns (2.182.0's set, plus repeated Bash approvals
            // and mode switches during a background task) and their
            // transcripts match 2.182.0 apart from usage numbers and timing,
            // and 2.183.0 loads a session 2.182.0 wrote with the same replay. A
            // stdio server named `codeg-mcp` still asks once per call, for
            // `DeferExecuteTool`, and Allow once runs it. Of three Stops during
            // a sub-agent, the cancelled prompt was answered after 34 ms, 33 ms
            // and, behind the background summary request, 12.1 s. The headless
            // bundle still has no auto-update scheduler, `--acp` still does not
            // prune sessions, and an install without optional dependencies
            // still runs whole turns.
            //
            // 2.184.0 keeps `bin/codebuddy` byte for byte and its inlined ACP
            // SDK transport (1.9.0, 32 MiB line limit), so the 33 MiB line
            // still stalls stdin and `$/cancel_request` still leaves a prompt
            // running until `session/cancel`; `package.json` changes its
            // version and the sandbox-cli pins (5.12.0-beta.9 to
            // 5.13.0-beta.2). `initialize` and the unauthenticated
            // `session/new` answer exactly as 2.183.0 does (`protocolVersion:
            // 1`), the modes, `thought_level`, `sandbox`, `multitask` and the
            // command names are unchanged, and no `sessionUpdate` kind,
            // `session/*` method or `_codebuddy.ai/*` notification came or
            // went. The default model's id is now `auto` (was `default-model`,
            // still named Auto); a saved `default-model` is no longer listed,
            // so codeg skips it and the session starts on `auto`, and 2.184.0
            // loads a 2.183.0 session on `auto`. A Read result now ends with a
            // `<system-reminder data-role="tool-hint">` line for the model
            // ("Read lines 1-2 of 2.", or a truncation notice naming the next
            // offset for a partial read), live, in the `session/load` replay
            // and in the transcript's `output.text`, and its `_meta` gains
            // `codebuddy.ai/rawResponse`. codeg takes that line off before it
            // numbers the card (`parsers::codebuddy::strip_read_range_hint`,
            // live and in history), which leaves exactly what 2.183.0 sent. A
            // model's native refusal still answers `refusal`, now with
            // `_meta["codebuddy.ai/providerRefusal"]: true` and the refusal
            // text as an agent message instead of an internal-error
            // `errorMessage`. Transcripts add a `model_calls` list to
            // `providerData.rawUsage`, which the parser does not read, and
            // `usage_update` is unchanged because codeg does not ask for those
            // metrics. After a Stop that cancels a pending permission request,
            // one `session_info_update` (`permissionResolved`) is no longer
            // sent; codeg never read it. Apart from these, the recorded turns
            // (2.183.0's set, plus partial and out-of-cwd reads, a refusal and
            // back-to-back prompts) and their transcripts match 2.183.0 apart
            // from usage numbers and timing. A stdio server named `codeg-mcp`
            // still asks once per call, for `DeferExecuteTool`, and Allow once
            // runs it. Of three Stops during a sub-agent, the cancelled prompt
            // was answered after 27 ms, 20 ms and, behind the background
            // summary request, 12.1 s. The headless bundle still has no
            // auto-update scheduler, `--acp` still does not prune sessions, and
            // an install without optional dependencies still runs whole turns.
            //
            // 2.185.0 keeps `bin/codebuddy` byte for byte and the inlined ACP
            // SDK transport (the same module once minified names are
            // normalized); `package.json` changes only its version.
            // `initialize` and the unauthenticated `session/new` answer exactly
            // as 2.184.0 does (`protocolVersion: 1`), the modes,
            // `thought_level`, `sandbox` and `multitask` values are unchanged,
            // and no `sessionUpdate` kind, `session/*` method or
            // `_codebuddy.ai/*` notification came or went. The default model's
            // id is `default-model` again (was `auto`, still named Auto); a
            // saved `auto` is no longer listed, so codeg skips it and the
            // session starts on `default-model`, and 2.185.0 loads a 2.184.0
            // session on `default-model`. A Read result still ends with the
            // same tool-hint line, live, in the `session/load` replay and in the
            // transcript, no other tool's result carries one, and
            // `strip_read_range_hint` still removes it. A context overflow the
            // agent fails to recover from now answers with a -32005 "Context
            // overflow" error (`category: context_overflow`), which codeg shows
            // like any other (not triggered: a prompt-too-long reply was still
            // compacted and retried on both). The fs, terminal and permission
            // requests, the recorded turns (2.184.0's set) and their
            // transcripts match 2.184.0 apart from the model id, usage numbers
            // and timing. A stdio server handed over on `session/new` is
            // started and its tool reaches the model, and one named `codeg-mcp`
            // still asks once per call, for `DeferExecuteTool`. Of three Stops
            // during a sub-agent, the cancelled prompt was answered after 60 ms,
            // 65 ms and, behind the background summary request, 12.1 s. An
            // install without optional dependencies still runs whole turns.
            //
            // 2.186.0 keeps `bin/codebuddy` byte for byte and the inlined ACP
            // SDK module (transport included); `package.json` changes its
            // version and the sandbox-cli pins (5.13.0-beta.2 to beta.14).
            // `initialize` and the unauthenticated `session/new` answer exactly
            // as 2.185.0 does (`protocolVersion: 1`), the models (default
            // `default-model`), modes, `thought_level`, `sandbox` and
            // `multitask` keep their values, and no `sessionUpdate` kind,
            // `session/*` method or `_codebuddy.ai/*` notification came or
            // went. A Read result still ends with the same tool-hint line, live,
            // in the `session/load` replay and in the transcript, and
            // `strip_read_range_hint` still removes it. The compaction divider
            // (two `agent_message_chunk`s flagged
            // `_meta["codebuddy.ai/isCompactInternal"]`, sent on `/compact` and
            // on automatic compaction) now carries one content block instead of
            // an array, so it parses and would have reached the chat as reply
            // text; `codebuddy_compaction_divider` in `acp::connection` turns it
            // into the compaction card and drops the rest of the compaction. A
            // manual `/compact` now answers with only that divider and writes
            // `/compact` plus a `<cb_summary>` boundary record, which the
            // history parser draws as the same card. A prompt answered
            // `cancelled` inside the 500 ms barrier is now kept in the history
            // with an "Interrupted by user" reply and gets a `userMessageId`;
            // codeg's hold keeps its prompts out of the barrier (a prompt sent
            // 600 ms after the cancelled prompt's answer ran). After a Stop that
            // caught a permission request, the next prompt still answers
            // `cancelled` with `codebuddy.ai/finishReason: "stop"`. A stdio
            // server handed over on `session/new` is started and its tool
            // reaches the model, and one named `codeg-mcp` still asks once per
            // call, for `DeferExecuteTool`. Of three Stops during a sub-agent,
            // the cancelled prompt was answered after 40 ms, 39 ms and, behind
            // the background summary request, 12.1 s. 2.186.0 loads a 2.185.0
            // session on `default-model`, and an install without optional
            // dependencies still runs whole turns.
            //
            // 2.187.0 adds a block at the top of `bin/codebuddy` that maps a
            // branded environment prefix onto `CODEBUDDY_*` when a
            // `customization.json` declares one; the npm package ships none, so
            // it does nothing, and `--acp` still runs
            // `dist/codebuddy-headless.js`. The inlined ACP SDK is the same
            // 1.9.0 code split across shared modules, with the same 32 MiB line
            // limit; a copy of the SDK's v2 API now rides along, loaded only by
            // the new `_codebuddy.ai/conversations/fork` request, which codeg
            // does not send. `package.json` changes its version and the
            // sandbox-cli pins (5.13.0-beta.14 to 5.14.0-beta.1). `initialize`
            // and `session/new` answer as 2.186.0 does (`protocolVersion: 1`),
            // the models (default `default-model`), modes, `thought_level`,
            // `sandbox` and `multitask` keep their values, no `sessionUpdate`
            // kind or `session/*` method came or went, and the command list
            // drops `model:text-to-video` and `model:image-to-video`. The Read
            // tool-hint line, the compaction divider (on `/compact` and on
            // automatic compaction), the `<cb_summary>` boundary record and its
            // `session/load` replay are byte for byte as in 2.186.0, and the
            // recorded turns and their transcripts match 2.186.0 apart from
            // usage numbers and timing. The barrier still answers a prompt sent
            // within 500 ms of a cancelled answer `cancelled` (one sent 600 ms
            // after ran), and after a Stop that caught a permission request the
            // next prompt still answers `cancelled` with `finishReason:
            // "stop"`. A stdio server handed over on `session/new` is started
            // and its tool reaches the model, and one named `codeg-mcp` still
            // asks once per call, for `DeferExecuteTool`. Of three Stops during
            // a sub-agent, the cancelled prompt was answered after 79 ms, 39 ms
            // and, behind the background summary request, 12.1 s. 2.187.0 loads
            // a 2.186.0 session on `default-model`, and an install without
            // optional dependencies still runs whole turns.
            //
            // 2.188.0 keeps all of `bin/` byte for byte, and the inlined ACP
            // SDK module (1.9.0, 32 MiB line limit) and the modules it loads
            // are the same code once minified names are normalized;
            // `package.json` changes its version and the sandbox-cli pins
            // (5.14.0-beta.1 to beta.3), and the package adds a native
            // device-fingerprint addon under `vendor/turing/` for macOS and
            // Windows. `initialize` and `session/new` answer as 2.187.0 does
            // (`protocolVersion: 1`), the models (default `default-model`),
            // modes, `thought_level`, `sandbox`, `multitask` and the command
            // list keep their values, and no `sessionUpdate` kind or
            // `session/*` method came or went; some model entries gain a
            // `_meta.contextWindowOptions` list, which codeg does not read. A
            // failed model request (HTTP 400, measured) now rejects the
            // `session/prompt` with a JSON-RPC error (-32603, the provider's
            // message and status in `data`) where 2.187.0 answered `refusal`
            // with `_meta["codebuddy.ai/errorMessage"]`; codeg ends that turn
            // `rejected`, shows CodeBuddy's error and keeps the session. A
            // model's own refusal still answers `refusal`, an empty reply
            // `cancelled`, and a prompt-too-long reply is compacted and
            // retried. A model or `thought_level` picked mid-turn now takes
            // effect at the turn's next model call (2.187.0 waited for the
            // next prompt); the `session/set_config_option` answer reports the
            // pick as the current value, with
            // `_meta["codebuddy.ai/pendingSelection"]`, so codeg sees it
            // honoured. Each finished turn appends a `context-usage` record to
            // the transcript, which `parsers::codebuddy` skips like any record
            // type it does not know, and 2.187.0 and 2.188.0 load a session
            // holding them with the same replay. The Read tool-hint line, the
            // compaction divider and the `<cb_summary>` boundary record keep
            // their shapes, and the recorded turns and their transcripts match
            // 2.187.0 apart from usage numbers, timing, a `requestId` in the
            // turn's `usage_update` `_meta`, and an MCP-failure turn's
            // `codebuddy.ai/outcome` (`PARTIAL_SUCCESS`), which codeg does not
            // read. The barrier still answers a prompt sent within 500 ms of a
            // cancelled answer `cancelled`, and after a Stop that caught a
            // permission request the next prompt still answers `cancelled`
            // with `finishReason: "stop"`. A stdio server handed over on
            // `session/new` is started and its tool reaches the model, and one
            // named `codeg-mcp` still asks once per call, for
            // `DeferExecuteTool`. Of three Stops during a sub-agent, the
            // cancelled prompt was answered after 51 ms, 52 ms and, behind the
            // background summary request, 12.1 s. 2.188.0 loads a 2.187.0
            // session on `default-model`, the headless bundle still has no
            // auto-update scheduler, and an install without optional
            // dependencies still runs whole turns.
            //
            // 2.188.1 keeps all of `bin/` and `vendor/` byte for byte, and the
            // inlined ACP SDK module (1.9.0, 32 MiB line limit) and the modules
            // it loads are the same code once minified names are normalized;
            // `package.json` changes its version and the sandbox-cli pins
            // (5.14.0-beta.3 to beta.5). `initialize` and `session/new` answer
            // as 2.188.0 does (`protocolVersion: 1`), the models (default
            // `default-model`), modes, `thought_level`, `sandbox`, `multitask`
            // and the command list keep their values, and no `sessionUpdate`
            // kind or `session/*` method came or went. The resumable prompt
            // stream it adds (`_codebuddy.ai/resumePromptStream`) is served
            // only over CodeBuddy's HTTP transport, not stdio. The
            // automatic-compaction divider its changelog mentions is unchanged
            // on the wire: a prompt-too-long reply still brings the same
            // `emergency-auto` divider pair, and the new lifecycle event goes
            // only to CodeBuddy's own event stream. MCP tools whose folded
            // names collide now get a hash suffix for the model; a stdio server
            // named `codeg-mcp` keeps `mcp__codeg-mcp__<tool>`, its tools reach
            // the model, and each call still asks once, for `DeferExecuteTool`.
            // A failed model request still rejects the `session/prompt` with
            // -32603 and the provider's message, status and error fields in
            // `data` (HTTP 400 at once, HTTP 500 after 8 retries). The recorded
            // turns (text, Read, Write/Edit, Bash, a sub-agent, MCP Allow and
            // Reject, a Stop with and without a pending permission, images, a
            // refusal, `/compact` and automatic compaction) and their
            // transcripts match 2.188.0 apart from ids and timing. The barrier
            // still answers a prompt sent within 500 ms of a cancelled answer
            // `cancelled`, and after a Stop that caught a permission request
            // the next prompt still answers `cancelled` with `finishReason:
            // "stop"`. Of three Stops during a sub-agent, the cancelled prompt
            // was answered after 37 ms, 47 ms and, behind the background
            // summary request, 12.1 s. 2.188.1 loads a 2.188.0 session (images
            // and both kinds of compaction included) with the same replay, the
            // headless bundle still has no auto-update scheduler, and an
            // install without optional dependencies still runs whole turns.
            //
            // 2.189.0 changes `bin/codebuddy` only to send `--cron-run-task`
            // (or `CODEBUDDY_CRON_TASK_RUNNER=1`) to the headless bundle, so
            // `--acp` still runs `dist/codebuddy-headless.js`; the inlined ACP
            // SDK module (1.9.0, 32 MiB line limit) and the modules it loads
            // are the same code once minified names are normalized, and the 33
            // MiB line still stalls stdin. `package.json` changes its version
            // and the sandbox-cli pins (5.14.0-beta.5 to beta.9). `initialize`
            // and `session/new` answer as 2.188.1 does (`protocolVersion: 1`),
            // the models (default `default-model`), modes, `thought_level`,
            // `sandbox`, `multitask` and the `context_window` selector a
            // long-context model brings keep their values, and no
            // `sessionUpdate` kind or `session/*` method came or went. Each
            // `model` option now carries the `_meta` its `models` entry has,
            // which codeg does not read, and the command list adds
            // `/context-window` and `/tool-mode` (`/agent-mode` is now its
            // alias). A custom skill typed as `/name args` is no longer
            // expanded into the prompt: the user record keeps only its
            // `<command-message>` / `<command-name>` / `<command-args>` tags,
            // which `parsers::codebuddy` folds back to the command as before,
            // and the model gets a `<skill>` reference and loads the skill with
            // a `Skill` tool call, which codeg shows as a tool card, live and
            // in history (no permission asked in the default mode). A streamed
            // model reply that is a JSON error body now rejects the
            // `session/prompt` with -32603 and the provider's message, as an
            // HTTP error does, where 2.188.1 answered `cancelled` and said
            // nothing. The daily cleanup no longer deletes session transcripts,
            // even with `CODEBUDDY_SESSION_HISTORY_CLEANUP` set (a 60-day-old
            // session 2.188.1 deleted survived); only `codebuddy cleanup` does.
            // With no model picked, the `usage_update` 2.188.1 sent at the
            // first prompt is now skipped like the later ones. A session with
            // the sandbox on can also send
            // `_codebuddy.ai/sandboxApproval/committed` `{sessionId, grant}`,
            // which that session's router ignores (not triggered). Otherwise
            // the recorded turns (text, Read, Write/Edit, a Write after a
            // partial Read, Bash, a sub-agent, MCP Allow and Reject, a Stop
            // with and without a pending permission, images, a refusal,
            // `/init`, `/compact` and automatic compaction, HTTP 400 and 500
            // failures) and their transcripts match 2.188.1 apart from ids and
            // timing. The barrier still answers a prompt sent within 500 ms of
            // a cancelled answer `cancelled` (one sent 600 ms after ran), and
            // after a Stop that caught a permission request the next prompt
            // still answers `cancelled` with `finishReason: "stop"`. A stdio
            // server named `codeg-mcp` keeps `mcp__codeg-mcp__<tool>`, its
            // tools reach the model, and each call still asks once, for
            // `DeferExecuteTool`. Of three Stops during a sub-agent, the
            // cancelled prompt was answered after 38 ms, 36 ms and, behind the
            // background summary request, 12.1 s. 2.189.0 loads a 2.188.1
            // session (images and both kinds of compaction included) with the
            // same replay, the headless bundle still has no auto-update
            // scheduler, and an install without optional dependencies still
            // runs whole turns.
            //
            // 2.190.0 keeps `bin/codebuddy` and `vendor/` byte for byte, so
            // `--acp` still runs `dist/codebuddy-headless.js`, and the inlined
            // ACP SDK module (1.9.0, 32 MiB line limit) and the modules it
            // loads are the same code once minified names are normalized, so
            // the 33 MiB line still stalls stdin. `package.json` changes its
            // version and adds a second bin, `codebuddy-acp-server`, which
            // hands an ACP v1 client to the Agent Harness the package now ships
            // under `harness/` (the unpacked package grows from 233 to 292 MB);
            // codeg runs `codebuddy --acp` and never starts it. `initialize`
            // and `session/new` answer as 2.189.0 does (`protocolVersion: 1`),
            // the models (default `default-model`), modes, `thought_level`,
            // `sandbox`, `multitask`, the `context_window` selector and the
            // command list keep their values, and no `sessionUpdate` kind or
            // `session/*` method came or went. Live message, tool-call, phase
            // and usage frames now carry
            // `_meta["codebuddy.ai/requestModelId"]`, as the `session/load`
            // replay already did; codeg does not read it, and
            // `parsers::codebuddy` still takes the model from the transcript's
            // `providerData`. Parallel Reads now ask for all their permissions
            // before the first `fs/read_text_file` (2.189.0 interleaved the
            // two), with the same cards and results. A Stop that cancels a
            // pending permission request no longer sends the
            // `permissionResolved` `session_info_update`, and the first prompt
            // after a model pick no longer repeats an unchanged
            // `config_option_update`; codeg read neither. An HTTP 422 from a
            // custom model still rejects the `session/prompt` with -32603 and
            // the provider's message; the new `content_rejected` code is not on
            // that path. A Write over a file whose Read codeg's
            // `fs/read_text_file` refused (not UTF-8) still overwrites it once
            // allowed, as in 2.189.0, and a background Bash that codeg reports
            // ended by a signal still brings nothing more. Otherwise the
            // recorded turns (text, Read, parallel Reads, Write/Edit, a Write
            // after a partial Read, Bash, background Bash, a sub-agent, MCP
            // Allow and Reject, a Stop with and without a pending permission,
            // images, a refusal, a skill, `/init`, `/compact` and automatic
            // compaction, HTTP 400, 422 and 500 failures and a JSON error body)
            // and their transcripts match 2.189.0 apart from ids and timing.
            // The barrier still answers a prompt sent within 500 ms of a
            // cancelled answer `cancelled` (one sent 600 ms after ran), and
            // after a Stop that caught a permission request the next prompt
            // still answers `cancelled` with `finishReason: "stop"`. A stdio
            // server named `codeg-mcp` keeps `mcp__codeg-mcp__<tool>`, its
            // tools reach the model, and each call still asks once, for
            // `DeferExecuteTool`. Of three Stops during a sub-agent, the
            // cancelled prompt was answered after 58 ms, 29 ms and, behind the
            // background summary request, 12.1 s. 2.190.0 loads a 2.189.0
            // session (images and both kinds of compaction included) with the
            // same replay, the daily cleanup still keeps transcripts with
            // `CODEBUDDY_SESSION_HISTORY_CLEANUP` set, the headless bundle
            // still has no auto-update scheduler, and an install without
            // optional dependencies still runs whole turns.
            //
            // 2.191.1 (after 2.191.0) keeps `bin/codebuddy` byte for byte, so
            // `--acp` still runs `dist/codebuddy-headless.js`. 2.191.0 moved
            // `@agentclientprotocol/sdk` from 1.9.0 to 2.13.2, and the inlined
            // copy with it: the connection is now the SDK's app API, which
            // CodeBuddy hands initialize, `session/new`, `session/load`,
            // `session/resume`, `session/prompt`, `session/cancel`,
            // `session/set_mode`, `session/set_config_option`, `authenticate`
            // and an extension fallback. The bundle has no v1/v2 router, so
            // `initialize` still answers `protocolVersion: 1` and the
            // changelog's ACP v2 submission keys cannot be reached.
            // `session/set_model` still goes through the fallback and answers
            // as before, an unknown `_codebuddy.ai/*` request still gets
            // -32601, and bad params still get -32602 with the same details.
            // `session/list`, `session/fork`, `session/delete`, `session/close`
            // and `logout`, which it never advertised and 2.190.0 answered
            // -32601, now answer -32603 with `data.details: "Method not found:
            // …"`; codeg sends none of them, as `sessionCapabilities` is still
            // absent. The transport keeps its 32 MiB line limit, so the 33 MiB
            // line still stalls stdin with the process up, and
            // `$/cancel_request` still leaves a prompt running until
            // `session/cancel`. `initialize` adds
            // `agentCapabilities._meta["codebuddy.ai"].requestChangesDiff`, a
            // per-turn diff notification sent only to a client that advertises
            // the same key and asks for it in the prompt `_meta`, and 2.191.1's
            // per-turn credit alert waits only on a prompt that carries
            // `_meta["codebuddy.ai/turnCreditAlert"]`; codeg sends neither.
            // `session/new` answers as 2.190.0 does, and no `sessionUpdate`
            // kind or `session/*` method codeg reads came or went. The
            // `waiting_for_permission` `session_info_update` now comes before
            // the `session/request_permission` it announces rather than after
            // its answer, frames' `_meta.baggage` gains
            // `workbuddy.client_platform=pc`, and the first prompt after a
            // model pick again repeats an unchanged `config_option_update`, as
            // 2.189.0 did; codeg reads none of these. On `session/load` a user
            // skill may join the command list one `available_commands_update`
            // later, with the same final list. Transcripts'
            // `function_call_result` records gain a boolean
            // `providerData.contextStatusApplied`, which `parsers::codebuddy`
            // ignores. Otherwise the recorded turns (text, Read, parallel
            // Reads, Write/Edit, a Write after a partial Read and over a file
            // codeg's `fs/read_text_file` refused, Bash, background Bash, a
            // sub-agent, MCP Allow and Reject, a Stop with and without a
            // pending permission, images, a refusal, a skill, `/init`,
            // `/compact` and automatic compaction, HTTP 400, 422 and 500
            // failures and a JSON error body) and their transcripts match
            // 2.190.0 apart from ids and timing; an unauthenticated
            // `session/new` still fails -32000 `Authentication required` with
            // `data.category: "auth"`. The barrier still answers a prompt sent
            // within 500 ms of a cancelled answer `cancelled` (one sent 600 ms
            // after ran), and after a Stop that caught a permission request the
            // next prompt still answers `cancelled` with `finishReason:
            // "stop"`. A stdio server named `codeg-mcp` keeps
            // `mcp__codeg-mcp__<tool>`, its tools reach the model, and each
            // call still asks once, for `DeferExecuteTool`. Of three Stops
            // during a sub-agent, the cancelled prompt was answered after 55
            // ms, 53 ms and, behind the background summary request, 12.5 s.
            // 2.191.1 loads a 2.190.0 session (images and both kinds of
            // compaction included) with the same replay, the daily cleanup
            // still keeps transcripts with `CODEBUDDY_SESSION_HISTORY_CLEANUP`
            // set, the headless bundle still has no auto-update scheduler, and
            // an install without optional dependencies still runs whole turns.
            //
            // 2.191.3 (after 2.191.2) keeps `bin/` and `vendor/` byte for byte,
            // so `--acp` still runs `dist/codebuddy-headless.js`, and the
            // inlined ACP SDK module (2.13.2) and the modules it loads are the
            // same code once minified names are normalized, so the 33 MiB line
            // still stalls stdin and `$/cancel_request` still leaves a prompt
            // running until `session/cancel`. `package.json` changes its
            // version and the sandbox-cli pins (5.14.0-beta.17 to beta.21).
            // `initialize` and the unauthenticated `session/new` answer exactly
            // as 2.191.1 does (`protocolVersion: 1`; -32000 `Authentication
            // required`), the other methods codeg probes answer the same, every
            // selector and the command list keep their values, and no
            // `sessionUpdate` kind, `session/*` method or `_codebuddy.ai/*`
            // notification came or went; the `_codebuddy.ai/syncWorkspaceDirs`
            // request, which codeg never sent, is gone. A model reply whose
            // reasoning keeps repeating one short fragment (8 times or more,
            // 192 characters or more) before any text or tool call is now cut
            // off and not retried: the `session/prompt` is rejected with -32001
            // and `data.category: "empty_model_response"`, which codeg ends
            // `rejected` with CodeBuddy's message, keeping the session, and the
            // transcript gets the same `incomplete` assistant record an empty
            // reply writes (2.191.1 ran the same stream to its answer). With a
            // model picked, each model response now also sends an earlier
            // `usage_update` carrying the provider's usage in `_meta`, with the
            // same `used` and `size` as the one that follows; codeg reads only
            // those two. Read and Bash `function_call` records gain a
            // `__codebuddyLocal` queue stamp, which `parsers::codebuddy` does
            // not read. Otherwise the recorded turns (text, Read, Bash, mode
            // and model switches, `/init` with its `session/load` replay, MCP
            // Allow behind `DeferExecuteTool`, an empty reply, a Stop with and
            // without a pending permission) and their transcripts match 2.191.1
            // apart from ids and timing. A stdio server named `codeg-mcp` keeps
            // `mcp__codeg-mcp__<tool>`, its tools reach the model, and each
            // call still asks once, for `DeferExecuteTool`; a stdio server that
            // takes 6 s to answer `initialize` is offered to the model from the
            // next prompt on, as in 2.191.1. The barrier still answers a prompt
            // sent within 500 ms of a cancelled answer `cancelled` (one sent
            // 600 ms after ran), and after a Stop that caught a permission
            // request the next prompt still answers `cancelled` with
            // `finishReason: "stop"`. 2.191.3 loads a 2.191.1 session with the
            // same replay, the headless bundle still has no auto-update
            // scheduler, and an install without optional dependencies still
            // runs whole turns.
            //
            // 2.191.6 (after 2.191.4 and 2.191.5) keeps `bin/` byte for byte, so
            // `--acp` still runs `dist/codebuddy-headless.js`. `package.json`
            // changes its version and the sandbox-cli pins (5.14.0-beta.21 to
            // 5.15.0-beta.2006); the ACP SDK stays 2.13.2. `initialize` adds only
            // `_meta["codebuddy.ai"].imageLocalPath`, which codeg does not read,
            // and no `sessionUpdate` kind, `session/*` method or `_codebuddy.ai/*`
            // notification came or went. In the built-in model list "Hy4 preview"
            // (`hy4-preview`) is now "Hy4" (`hy4`). Frames gain a `traceparent` in
            // `_meta`, and a model pick no longer shows about 1k tokens used on the
            // context gauge. After `/new` or `/clear` a prompt on the old session
            // is answered at once with -32602 and `data.code:
            // "SESSION_RESET"`, where 2.191.3 never answered it; codeg ends the
            // connection on it (`codebuddy_session_reset`), and a new process
            // loads that session with its history and goes on. Otherwise the
            // recorded turns (text, Read, parallel Reads, an image, Write, Bash,
            // background Bash, a sub-agent, a skill, a refusal, `/init`,
            // `/compact`, mode and model switches, MCP Allow and Reject behind
            // `DeferExecuteTool`, an empty reply, HTTP 400, 422 and 500, a queued
            // prompt, a Stop with and without a pending permission) and the record
            // shapes of their transcripts match 2.191.3, and it loads a 2.191.3
            // session with the same replay. The barrier still answers a prompt sent
            // within 500 ms of a cancelled answer `cancelled` (one sent 600 ms
            // after ran), and after a Stop that caught a permission request the
            // next prompt still answers `cancelled` with `finishReason: "stop"`. A
            // stdio server named `codeg-mcp` keeps `mcp__codeg-mcp__<tool>`, one
            // that takes 6 s to answer `initialize` is offered from the next prompt
            // on, and an install without optional dependencies still runs whole
            // turns.
            distribution: AgentDistribution::Npx {
                version: "2.191.6",
                package: "@tencent-ai/codebuddy-code@2.191.6",
                cmd: "codebuddy",
                args: &["--acp"],
                env: &[],
                node_required: Some("22.0.0"),
            },
        },
        AgentType::KimiCode => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "Kimi Code",
            description: "Moonshot AI's official CLI coding assistant (ACP)",
            // NEVER PIN INTO 0.37.0–0.38.0. Those releases hard-fail
            // `session/new` (and `session/load` / `session/resume`) with "ACP
            // stdio MCP server <name> does not declare a runtime identity" as
            // soon as any stdio server rides the wire — for Kimi that is always
            // the codeg-mcp companion, so the whole agent was unusable, not
            // just delegation. codeg sat on 0.36.1 until 0.39.0 restored it.
            //
            // Root cause, if it ever regresses: 0.37.x added a SECOND converter
            // (`acpMcpServersToConfigRecord`), pointed the three session entry
            // points at it, and left the old `acpMcpServersToConfigs` in the
            // bundle as dead code. The new one handled only `http`/`sse` and
            // threw on an absent `type` — which is how ACP spells stdio. 0.39.0
            // gives it a stdio arm again (`{transport:"stdio", …,
            // runtime_id:"local"}`), feeding the `runtime_id` that Kimi's own
            // session-scoped connection manager demands; codeg sends nothing
            // extra. Diffing the old converter or the handshake proves nothing
            // — both were byte-identical across the break.
            //
            // 0.39.0 was verified live before adopting it rather than assumed
            // from the version number: a stdio server handed over on
            // `session/new` is spawned, its tools reach the model as
            // `mcp__<server>__<tool>`, `tools/call` runs, and the result comes
            // back — same for a server in Kimi's own `~/.kimi-code/mcp.json`.
            // From 0.39.1 on the check is the cheaper source-level one, since
            // the failure is a single missing match arm: `dist/main.mjs` still
            // gives `acpMcpServersToConfigRecord` its absent-`type` arm
            // emitting `{transport:"stdio", …, runtime_id:"local"}`, and the
            // "does not declare a runtime identity" throw is nowhere in the
            // bundle. Any future bump must re-check at least this much.
            //
            // 0.41.0 passes that check unchanged: the converter's absent-`type`
            // arm still emits `{transport:"stdio", command, args, env,
            // runtime_id:"local"}`, all three session entry points still route
            // through it (`session/fork` deliberately warns and ignores
            // `mcpServers`, inheriting the source session's), and the "does not
            // declare a runtime identity" throw is nowhere in the bundle. The
            // rest of the surface codeg touches is unmoved too: the same
            // `mcp.json` Zod schema (see `commands/mcp.rs`) and an `initialize`
            // answering `sessionCapabilities: {list, resume, close, delete,
            // fork, additionalDirectories}` with image + embeddedContext
            // prompts and MCP http+sse. Reading those off the bundle is safe
            // again only because 0.40.0 deleted the legacy ACP server class
            // that still called the dead `acpMcpServersToConfigs`: before that,
            // grepping capabilities without checking which class you landed in
            // found the stale copy first and reported `sessionCapabilities:
            // {list, resume}` — a phantom regression. Both names are gone from
            // the bundle now, so a single hit is the live one.
            //
            // 0.42.0 is the first bump where that check earns its keep. The
            // release is a large INTERNAL rewrite — the agent loop is rebuilt
            // on xstate actors and the whole LLM provider layer is replaced
            // (`KimiChatProvider` and friends are gone as named classes), which
            // drops ~2.2 MB off `dist/main.mjs` and moves hundreds of symbols.
            // None of it reaches codeg: every surface we touch is byte-identical
            // once bundler renumbering (`init_src$7` → `init_src$8`) is ignored.
            // The mandated check passes verbatim — same absent-`type` stdio arm
            // with `runtime_id:"local"`, same three entry points routing through
            // it, no "does not declare a runtime identity" throw, and
            // `acpMcpServersToConfigs` still absent. Because the rewrite is this
            // large the source-level check was backed by a live one, as for
            // 0.39.0: driving `kimi acp` with a stdio server on `session/new`
            // returns a `sessionId`, and the server is spawned and answers
            // `initialize` → `notifications/initialized` → `tools/list`. Beyond
            // it, the entire `packages/acp-server` region set is unchanged
            // except `convert.ts`, which stops gating image formats at the ACP
            // edge and defers to the engine's per-provider gate (same
            // user-visible outcome: rejected parts become a text notice,
            // accepted MIME aliases are canonicalized). `initialize` still
            // answers the same capabilities;
            // config.toml's provider/model Zod schemas are identical (so
            // `max_context_size` is still mandatory — see `commands/acp.rs`);
            // `mcp.json`, `KIMI_MODEL_*`, the skill roots (all four of them —
            // see `commands/acp.rs::skill_storage_spec`), and the
            // `agents/main/wire.jsonl` event log our parser reads are all
            // untouched. What is new is inert for us: a `NotifyUser` tool behind
            // `KIMI_CODE_EXPERIMENTAL_NOTIFY_USER` (default false) and a
            // remote-control tunnel. The sub-agent story is unmoved too — the
            // ACP session still follows main-agent events only, so live nested
            // tool calls remain a history-side concern (`parsers/kimi_code.rs`).
            //
            // 0.43.1 is back to the cheap kind, so the source-level check is the
            // whole story: the converter's absent-`type` arm still emits
            // `{transport:"stdio", command, args, env, runtime_id:"local"}`; the
            // same three session entry points still route through it
            // (`newSession`, `loadSession`, `resumeSession` — `session/fork`
            // keeps inheriting the source session's); `acpMcpServersToConfigs`
            // is still absent from the bundle, and so is the "does not declare
            // a runtime identity" throw. `engines.node` is unmoved at >=22.19.0.
            //
            // 2.0.0 IS NOT A BREAKING RELEASE — do not let the major bump
            // trigger a rewrite hunt. Upstream uses changesets, and the only
            // entry filed as "major" is a new `/desktop` slash command plus a
            // `kimi install-app` subcommand that print a URL and open a
            // browser. The mandated check passes verbatim (same absent-`type`
            // stdio arm with `runtime_id:"local"`, same three entry points,
            // neither `acpMcpServersToConfigs` nor the runtime-identity throw
            // anywhere in the bundle), and `engines.node` is still >=22.19.0.
            // Region-by-region the whole `packages/acp-server` set is
            // byte-identical to 0.43.1 except one line of `slash.ts`, and every
            // other surface codeg touches (`config.toml`'s provider/model Zod
            // schemas — `max_context_size` still `int().min(1)` and still the
            // same six provider types; `mcp.json`; the credentials gate;
            // `skillRoots`; `wire/wireService`) differs only by bundler
            // renumbering (`init_dist$4` → `init_dist$5`).
            //
            // That one `slash.ts` line is the only user-visible delta and it is
            // an improvement: skills carrying the new `scopes: ("tui"|"web")[]`
            // field are dropped from ACP `availableCommands`, so the TUI-only
            // `custom-theme` theme editor (and the new `/desktop`) stop showing
            // up in codeg's slash menu. Live A/B confirms it — 17 commands on
            // 0.43.1, the same 16 minus `custom-theme` on 2.0.0.
            //
            // Backed by a live run as for 0.39.0 and 0.42.0, because a major
            // bump deserves one: `kimi acp` driven with the codeg-managed
            // config.toml block and the synthetic gate token answers
            // `initialize` / `session/new` / `session/prompt` / `session/list`
            // with byte-identical payloads (same capabilities, same four modes,
            // same `configOptions`, same `session_update` kinds), spawns a
            // stdio MCP server handed over on `session/new`, and lands its tools
            // in the model's tool list as `mcp__<server>__<tool>`. The
            // `agents/main/wire.jsonl` our parser reads comes out structurally
            // identical too — same `protocol_version 1.5`, same record types,
            // same `context.append_loop_event` event types, same on-disk home
            // layout. The upstream steering fixes in this release ride on
            // `transcript`'s `groupTurns`, which the ACP replay does not use
            // (`replay.ts` projects the raw context history), so they do not
            // reach codeg.
            //
            // 2.0.1 is a patch release and reads like one. The mandated check
            // passes verbatim — the converter's absent-`type` arm is
            // byte-identical (`{transport: "stdio", command, args, env,
            // runtime_id: "local"}`), the same three entry points
            // (`newSession` / `loadSession` / `resumeSession`) still route
            // through it while `session/fork` still ignores `mcpServers`, and
            // neither `acpMcpServersToConfigs` nor the "does not declare a
            // runtime identity" throw is anywhere in the bundle.
            // `engines.node` is unmoved at >=22.19.0. Region-by-region, 109 of
            // the 121 changed regions differ only by bundler renumbering; the
            // 12 real ones are all TUI/CLI (a `kimi provider` custom-registry
            // import refactor, the survey controller, editor keyboard, TUI
            // session-event handler, `catalog-fetch`) plus a rename of the
            // `install-app` subcommand region to `install-desktop`. Nothing
            // under the ACP server path moved: the regions holding the
            // converter, `max_context_size`, `skillRoots`, `availableCommands`
            // and `protocol_version` are byte-identical, so no live run was
            // needed this time.
            //
            // 2.0.2 is another patch and the mandated check passes verbatim
            // again: byte-identical converter body (`{transport: "stdio",
            // command, args, env, runtime_id: "local"}`), the same three entry
            // points routing through it with `session/fork` still ignoring
            // `mcpServers`, and neither `acpMcpServersToConfigs` nor the "does
            // not declare a runtime identity" throw anywhere in the bundle.
            // `engines.node` is unmoved at >=22.19.0. The region diff is much
            // larger than 2.0.1's but every bit of it points away from us: 315
            // of 339 changed regions are bundler renumbering, and 52 regions
            // are DELETED outright — all of them `packages/kap-server/` (ws v3,
            // projection, protocol messages, history routes). That is the
            // `kimi web` server, booted only from `cli/sub/web` and the TUI
            // `/web` command; codeg drives `kimi acp` over stdio and never
            // reaches it. Every `packages/acp-server/` region is renumber-only,
            // as are `wire/record` + `wireService`, `skillRoots`, config.toml's
            // `max_context_size` Zod and `mcp.json`. The 24 real regions are
            // engine-internal: a steering dedupe (`loopService` no longer
            // dispatches `TurnSteer` when the nudge message IS the active
            // prompt's own message — strictly one duplicate fewer, and
            // `parsers/kimi_code.rs` reads `context.append_loop_event` records,
            // not `turn.steer`), a resume fix that seeds the synthetic
            // `turnEnded` by appending to a non-empty journal instead of
            // skipping it (with `nextTurnId` now advancing monotonically),
            // pre-shrinking history to the window budget before compaction, an
            // additive optional `goods_version` on the managed userinfo, one
            // dropped sentence in the built-in system prompt, and a models.dev
            // catalog refresh (21 models added, 8 dropped, 19 limit tweaks)
            // that leaves all 378 kimi rows untouched — `moonshotai` still
            // reads `kimi-k3` = 1048576 and `kimi-k2.*` = 262144, so the
            // `parsers/mod.rs::infer_context_window_max_tokens` mirror still
            // holds. No live run, same as 2.0.1.
            //
            // 2.1.0 is a minor release and the mandated check passes verbatim:
            // byte-identical converter body (`{transport: "stdio", command,
            // args, env, runtime_id: "local"}`), the same three entry points
            // routing through it, and neither `acpMcpServersToConfigs` nor the
            // "does not declare a runtime identity" throw anywhere in the
            // bundle. `engines.node` is unmoved at >=22.19.0. Every
            // `packages/acp-server/` region is renumber-only, and so are the
            // engine's `wire/*` regions, the auth gate (`server.ts` →
            // `authService.summarize()`), `skillRoots` and `mcp.json`. What
            // does reach disk is additive: `tool.result` gains
            // `result.durationMs`, the sub-agent lifecycle events
            // (`subagent.spawned` … `subagent.cancelled`) become durable wire
            // records that `parsers/kimi_code.rs` passes over, and config.toml
            // gains an optional `auto_session_title` that `dist/main.mjs` only
            // parses — the `kimi web` UI shows a toggle for it, but nothing in
            // the engine acts on it yet. File watching is now OFF by default
            // (`KIMI_CODE_WATCH=1` or `[watch] enabled = true` turn it back
            // on), so config.toml, `mcp.json` and skill roots are no longer
            // watched mid-process.
            // Nothing codeg does at launch depends on that — config.toml is
            // written before the spawn and codeg-mcp rides `session/new` — but
            // an MCP server or skill added from codeg's settings while a Kimi
            // session is open now lands on the next connect. The bundled
            // models.dev catalog grew, yet its `moonshotai` rows are untouched,
            // so the `infer_context_window_max_tokens` mirror still holds. A
            // live A/B against 2.0.2 matched on `initialize`, the
            // `session/update` kinds, a stdio MCP server handed over on
            // `session/new` (spawned, listed, called as
            // `mcp__<server>__<tool>`), and the `agents/main/wire.jsonl` record
            // and loop-event type sets.
            //
            // ONE change does reach codeg: a new symlink-escape guard in the
            // `Read` / `Glob` / `Grep` / `ReadMediaFile` / `Edit` / `Write`
            // tools refuses a path that is lexically inside `cwd` +
            // `additionalDirectories` + the skill roots but whose real path
            // lands outside all of them ("… through a symbolic link that
            // points outside the working directory. Access is blocked; use the
            // real path directly or add the target directory to the
            // workspace."). codeg builds two things in exactly that shape, and
            // 2.0.2 read through both: a multi-folder workspace's folders are
            // real symlinks under the cwd (codeg sends no
            // `additionalDirectories`), and an expert or office skill is
            // `~/.kimi-code/skills/<id>` linked to `~/.codeg/skills/<id>` —
            // still listed as `skill:<id>`, but a `Read` of the skill's own
            // supporting files through the link is now refused. Both degrade
            // rather than break: the error names the real path, and reading
            // the real path goes through with no approval prompt. Passing the
            // link targets as `additionalDirectories` on `session/new` lifts
            // the block for that process only — `session/resume` and
            // `session/load` ignore the field and nothing persists it, so
            // every reconnect would lose it again. The one persistent lever is
            // the project's `.kimi-code/local.toml` (`[workspace]
            // additional_dir`), which 2.1.0 reads only for a trusted
            // workspace.
            //
            // 2.1.1 ROLLS BOTH BACK — upstream's own words are "Roll back some
            // of the overly defensive changes in 2.1.0", plus a separate
            // "Revert filesystem watchers for config and workspace files to on
            // by default". The symlink-escape guard's region
            // is deleted outright: no `checkRealPathWithinWorkspace` /
            // `checkRealPathWriteTarget` call and no "through a symbolic link"
            // message is left anywhere in the bundle. The six file tools,
            // `path-access`, `workspaceDirsService`, `projectLocalConfigService`
            // and `watch` are back to their 2.0.2 regions once bundler
            // renumbering is ignored — the build that read through both of
            // codeg's link shapes — and `local.toml` is read without the trust
            // gate again. With watching back on, the 2.1.0 note above about
            // settings changes landing only on the next connect no longer
            // applies. The same rollback also drops 2.1.0's hardening of
            // Kimi's background git calls against repository git config.
            // The mandated check passes verbatim (byte-identical converter
            // body, the same three entry points, `session/fork` still ignoring
            // `mcpServers`, neither `acpMcpServersToConfigs` nor the
            // runtime-identity throw anywhere), `engines.node` is unmoved at
            // >=22.19.0, and all 25 `packages/acp-server/` regions are
            // byte-identical to 2.1.0. The bundled models.dev refresh lifts
            // `kimi-k3`'s output cap but leaves every `moonshotai` context
            // window as it was, so the `infer_context_window_max_tokens`
            // mirror still holds.
            //
            // 2.2.0 leaves the ACP server alone: `packages/acp-server` differs
            // from 2.1.1 only in its changelog and version. The mandated check
            // passes verbatim (byte-identical converter body with
            // `runtime_id: "local"`, the same three entry points,
            // `session/fork` still ignoring `mcpServers`, neither
            // `acpMcpServersToConfigs` nor the runtime-identity throw in the
            // bundle). `engines.node` (>=22.19.0) and the runtime dependencies
            // are unmoved. So are the sources of everything else codeg mirrors:
            // config.toml's provider/model schemas, `KIMI_MODEL_*`, the skill
            // roots, the auth gate, the bundled models.dev rows and the
            // `wire.jsonl` writer. A live A/B against 2.1.1, driven with
            // codeg's config.toml block, gate token and client capabilities,
            // matched on `initialize`, `session/new` (modes, config options,
            // slash commands), the `session/update` kinds and the wire record
            // types. A stdio server handed over on `session/new` is spawned,
            // listed and called, and 2.2.0 resumes and loads a session that
            // 2.1.1 wrote.
            //
            // Four engine changes still reach codeg:
            //
            // - `UserPromptSubmit` hook output is folded into the prompt
            //   message, tagged `meta.source = "user prompt submit hook"`,
            //   instead of a separate `hook_result` message. It now sits in
            //   `turn.prompt`'s input ahead of the typed text, so
            //   `parsers/kimi_code.rs` projects that record the way Kimi does
            //   (`prompt_display`).
            // - The stdio MCP `executor` enum drops the never-implemented
            //   `kaos`. An entry still naming it now fails the whole `mcp.json`
            //   at load, where 2.1.1 refused only that server, so
            //   `commands/mcp.rs` drops it from any entry it saves. An entry
            //   codeg does not touch stays as written: failing the file is
            //   upstream's choice, and quietly turning a `kaos` server into a
            //   local launch is not codeg's to make.
            // - The output cap no longer comes from the declared context size
            //   for a model with no output limit of its own. An `openai` /
            //   `openai_responses` provider then sends no cap at all, a `kimi`
            //   one caps output at the window minus what is in use, and
            //   `anthropic` keeps a default that drops from 128000 to 64000 for
            //   a model Kimi does not recognize. 2.1.1 used codeg's declared
            //   `max_context_size` (`llm.request.maxTokens = 262144`), which an
            //   OpenAI-compatible server rejects when it is above the model's
            //   own output limit. See `KIMI_DEFAULT_MAX_CONTEXT_SIZE`.
            // - `WaitFor`, on by default, caps a wait at 90 s and tells the
            //   model to move on instead of waiting again. More replies
            //   therefore land in a turn Kimi opens itself when a background
            //   task finishes. ACP never forwards such a turn; the parser keeps
            //   its reply and does not show the task `<notification>` as a user
            //   message.
            //
            // One new lever stays unused. `KIMI_CODE_TRUST_WORKSPACE=1` marks
            // the workspace trusted, and trust is what loads a repository's own
            // `.mcp.json` and `.kimi-code/mcp.json`, i.e. commands the
            // repository chooses. Set from codeg, it would start them on the
            // next session with nobody approving them, the hole codeg's old
            // seeding of pi's trust opened (see
            // `commands::acp::pi_project_trust_launch_block`). A user who wants
            // it sets it in the agent's environment. The rest is inert for
            // codeg. NotifyUser now also needs a host that declares the
            // `update_panel` UI capability, which ACP never does. Tower mode,
            // `kimi app`, the TUI work and the opt-in
            // `KIMI_CODE_LLM_HEADERS_TIMEOUT_MS` do not touch `kimi acp`.
            //
            // 2.3.0 passes the mandated check verbatim (the same converter arm
            // with `runtime_id: "local"`, the same three entry points,
            // `session/fork` still ignoring `mcpServers`, neither
            // `acpMcpServersToConfigs` nor the runtime-identity throw in the
            // bundle), and `engines.node` stays at >=22.19.0. One runtime
            // dependency is new: `chokidar`, which earlier releases bundled and
            // `dist/main.mjs` now imports, so the package needs its
            // dependencies installed, as npx does. `packages/acp-server` changes
            // only to map two new session errors, and the sources of the rest
            // of what codeg mirrors are unchanged: config.toml's provider and
            // model schemas (bar two optional keys), `KIMI_MODEL_*`, the skill
            // roots, the auth gate, the `mcp.json` schema, the prompt
            // projection and title rule, the output cap and the `moonshotai`
            // models.dev rows. The `wire.jsonl` writer adds one record type,
            // `changeNotifier.snapshot`, which the parser skips like any record
            // it does not read. A live A/B against 2.2.0, driven like the last
            // one, matched on `initialize` (`protocolVersion: 1`),
            // `session/new`, text and Bash turns, a stdio server handed over on
            // `session/new`, and resuming and loading a session 2.2.0 wrote.
            //
            // What reaches codeg is a session lock: one process at a time holds
            // a session, from opening it or starting a turn until 3 s after it
            // goes idle. Opening a held session from another process fails, and
            // codeg shows that as a busy session with Reload instead of
            // replacing it with a new one (`classify_session_load_failure`). A
            // prompt while another process holds the session answers
            // `session.occupied`, which costs only that turn. Once another
            // process has written the session, every prompt on a connection
            // that opened it earlier answers `session.stale`, so codeg drops
            // that connection and the next one loads the other process's turns
            // (`kimi_session_stale`).
            //
            // 2.3.3 (with 2.3.1 and 2.3.2 in between) passes the mandated check
            // verbatim, and `engines.node` (>=22.19.0), the runtime dependencies
            // and `bin` are unmoved. All 25 `packages/acp-server` regions are
            // byte-identical to 2.3.0, and so are the sources of the rest of what
            // codeg mirrors: config.toml's provider and model schemas,
            // `KIMI_MODEL_*`, the skill roots, the auth gate, the `mcp.json`
            // schema, the prompt projection and title rule, the output cap and
            // the `wire.jsonl` writer. The bundled models.dev catalog adds
            // `kimi-k3.1-pro` and `kimi-k3.1-pro-highspeed` at 1048576 under
            // `moonshotai` and leaves the existing rows alone; the `kimi-k3`
            // prefix in `infer_context_window_max_tokens` already covers them. A
            // live A/B against 2.3.0 matched on `initialize` (`protocolVersion:
            // 1`), `session/new` (the model, thinking and mode values, the slash
            // commands), text, Bash and MCP turns, and the `wire.jsonl` record
            // and loop-event types; neither version sends `max_tokens` to an
            // `openai` provider, and 2.3.3 resumes and loads a session 2.3.0
            // wrote.
            //
            // What reaches codeg is the wording of the session lock. From 2.3.1
            // the holder writes its client's name into the lock file, and opening
            // a held session from another process answers "This session is in
            // use by another Kimi Code CLI instance. Stop the session in that
            // instance or exit it, then try again." (`kimi acp` and the TUI say
            // "Kimi Code CLI"); only a holder that records no name still gets the
            // 2.3.0 sentence, and `classify_session_load_failure` matches the
            // stem both share. The error codes, the 3 s idle release,
            // `session.occupied` and `session.stale` are unchanged. New and
            // unused by codeg: `KIMI_CODE_SESSION_LOCK=0` turns the lock off, the
            // TUI and `kimi web` can take over a lock another process holds, and
            // a zombie holder no longer keeps its lock. Since 2.3.2 the model
            // cannot start an `AgentSwarm` by itself: the tool stays in the list
            // but returns an error until the user turns swarm mode on, and ACP
            // offers no command for that.
            //
            // 2.4.0 is a minor release, and the mandated check passes verbatim:
            // the converter's absent-`type` arm still emits `{transport:
            // "stdio", command, args, env, runtime_id: "local"}`, `newSession`,
            // `loadSession` and `resumeSession` still route through it,
            // `session/fork` still ignores `mcpServers`, and neither
            // `acpMcpServersToConfigs` nor the runtime-identity throw is in the
            // bundle. `engines.node` (>=22.19.0), `bin` and the runtime
            // dependencies are unmoved. The optional `node-pty` is gone with its
            // only user, the `kimi web` terminal panel, which `kimi acp` never
            // loaded, and Bash still runs through ACP `terminal/*`.
            // `packages/acp-server` changes only in bundler output and a no-op
            // edit, and the sources of the rest of what codeg mirrors are
            // unchanged: config.toml's provider and model schemas (`[mcp]` gains
            // two optional reconnect delays), `KIMI_MODEL_*`, the skill roots,
            // the auth gate, the `mcp.json` schema, the prompt projection and
            // title rule, the output cap, the `moonshotai` models.dev rows and
            // the `wire.jsonl` writer. A live A/B against 2.3.3, driven like the
            // last one, matched on `initialize` (`protocolVersion: 1`),
            // `session/new` (the model, thinking and mode values, the 14 slash
            // commands), text, Bash, MCP and question turns, a turn cancelled
            // mid-tool, the plan approval request, the wire record and
            // loop-event types, and the session lock (the same codes, bodies and
            // 3 s release). Neither version sends `max_tokens` to an `openai`
            // provider, and 2.4.0 resumes and loads a session 2.3.3 wrote.
            //
            // The model can no longer enter plan mode itself: `EnterPlanMode` is
            // gone from its tools, so plan mode starts only from the `plan` mode,
            // and a plan still arrives as a `session/request_permission` with
            // Approve, Revise and Reject and Exit (2.3.3 let the model enter plan
            // mode in `auto` and approved its plan without asking). That one way
            // in never worked through codeg: in plan mode Kimi reads its plan
            // file before every model request and tool call, the model writes the
            // file only once it has a plan, and the `fs/read_text_file` of a plan
            // not written yet failed and ended the turn at its first tool call.
            // codeg now reads a missing plan file as empty, as Kimi does from its
            // own disk (see `file_system_runtime::kimi_sessions_roots`). A server
            // from `mcp.json` that fails to start is now retried with backoff,
            // and Kimi logs `mcp.server_failed` / `mcp.server_failure_resolved`
            // in `wire.jsonl`, which the parser skips; a stdio server handed over
            // on `session/new`, like codeg-mcp, is not retried. `/import-sessions`
            // belongs to the TUI: over ACP it answers "Unknown ACP command". The
            // interrupted-turn and cancelled-question fixes live in the `kimi
            // web` transcript and change nothing on disk, and only the TUI's
            // terminal writes OSC 7501 status reports.
            //
            // 2.4.1 is a patch release, and the mandated check passes verbatim.
            // `package.json` changes only its version, all 25
            // `packages/acp-server` modules are byte-identical to 2.4.0, and so
            // are the sources of the rest of what codeg mirrors: config.toml's
            // provider and model schemas, `KIMI_MODEL_*`, the skill roots, the
            // auth gate, the `mcp.json` schema, the prompt projection and title
            // rule, the output cap, the plan file read, the session lock and the
            // `wire.jsonl` writer. The bundled models.dev snapshot was
            // refreshed, but its `moonshotai` rows are unchanged. A live A/B
            // against 2.4.0, driven like the last one, matched on `initialize`
            // (`protocolVersion: 1`), `session/new` (the model, thinking and mode
            // values, the 14 slash commands), text, Bash, MCP, question and
            // sub-agent turns, a turn cancelled mid-tool, the plan round trip, the
            // wire record and loop-event types, and the session lock (the same
            // codes, bodies and 3 s release). Neither version sends `max_tokens`
            // to an `openai` provider, and 2.4.1 resumes and loads a session 2.4.0
            // wrote.
            //
            // What changed is what the model sees. A `Read` returns at most
            // 100,000 characters and about 25,000 estimated tokens, each non-ASCII
            // character counted as a token, so a page of CJK text holds under a
            // third of what 2.4.0 returned; `max_chars` can no longer raise that
            // (2.4.0 allowed 500,000), and a `Read` whose `n_lines` would exceed
            // the token budget fails and says how many lines to ask for.
            // `[read] max_chars` in config.toml raises both limits; codeg writes
            // no `[read]`, and Kimi checks each config section on its own, so a
            // bad one is ignored without touching codeg's block. Kimi still
            // fetches the whole file over `fs/read_text_file` and cuts it
            // afterwards, so codeg lets its reads fill the file size limit (see
            // `file_system_runtime::read_response_limit`); before, a file over
            // 2 MiB failed to read with only "Invalid params" for the model, in
            // 2.4.0 as in 2.4.1. Tool descriptions and reminders are shorter, and
            // goal reminders after the first are brief, their origin gaining a
            // `disclosure`, but they are still `origin.kind == "injection"`
            // records. Write and Edit results gain a note telling the model not to
            // read the file back; it lands only in `tool.result`'s `note`, which
            // the parser does not read, and the ACP updates are unchanged.
            //
            // 2.5.1 (with the minor 2.5.0 in between) renames Kimi's runtimes
            // to environments, so the mandated check no longer passes verbatim,
            // though what it guards holds: the converter's absent-`type` arm
            // now emits `{transport: "stdio", command, args, env,
            // environment_id: "local"}`, `newSession`, `loadSession` and
            // `resumeSession` still route through it, `session/fork` still
            // ignores `mcpServers`, and neither `acpMcpServersToConfigs` nor
            // the runtime-identity throw is in the bundle. The throw to watch
            // for now is "MCP stdio requires environment_id and environment
            // binding". Live, a stdio server handed over on `session/new` is
            // spawned, listed and called as `mcp__<server>__<tool>`, also after
            // resume and load. `engines.node`, `bin` and the runtime
            // dependencies are unmoved. Eight `packages/acp-server` modules
            // changed, mostly for the rename, and requests sent while the
            // server is still starting now wait for it (40 spawns of the two
            // versions all answered `initialize` with `protocolVersion: 1`).
            // config.toml's provider and model schemas, `KIMI_MODEL_*`, the four
            // skill roots, the auth gate, the prompt projection and title rule,
            // the output cap, the plan file read, the session lock (the same
            // codes, bodies and 3 s release) and the `moonshotai` rows are
            // unchanged. A live A/B against 2.4.1 matched on `initialize`,
            // `session/new` (the model, thinking and mode values for all four
            // block shapes codeg writes, the 14 slash commands), text, Bash, MCP
            // and question turns, a turn cancelled mid-tool, the plan round
            // trip, Reads up to 3 MB, model errors (both answer `end_turn` with
            // no text) and switching model, thinking or mode mid-turn, which
            // takes effect from the next turn on both. Neither version sends
            // `max_tokens`, and 2.5.1 resumes and loads a session 2.4.1 wrote.
            //
            // What reaches codeg is MCP. A stdio `mcp.json` entry now selects
            // its environment with `environment_id`, `runtime_id` is ignored,
            // and `executor: "kaos"` fails only that server instead of the
            // whole file; codeg's writer keeps `environment_id`, as it keeps the
            // `deferred` flag Kimi also models (see `commands/mcp.rs`). A stdio
            // server handed over on `session/new`, like codeg-mcp, is now
            // started again when it exits, about 5 s later (which of its tools
            // the model then sees is settled under 2.5.2 below).
            // `wire.jsonl` renames `runtime.set_binding` to
            // `environment.set_binding`, adds `tool_select.*` records and drops
            // `token_counting.measured`, all of which the parser skips, and
            // `usage.record` leaves out `inputCacheRead` when the provider
            // reports no cached tokens, which the parser reads as 0. Forking a
            // running session now works, where 2.4.1 refused it.
            //
            // 2.5.2 is a patch release, and the mandated check passes verbatim:
            // the converter's absent-`type` arm still emits `{transport:
            // "stdio", command, args, env, environment_id: "local"}`,
            // `newSession`, `loadSession` and `resumeSession` still route through
            // it, `session/fork` still ignores `mcpServers`, neither
            // `acpMcpServersToConfigs` nor the runtime-identity throw is in the
            // bundle, and the "MCP stdio requires environment_id and environment
            // binding" guard is unchanged. `package.json` changes only its
            // version and the order of three devDependencies. Seven of the
            // bundle's 3652 modules changed: the tool registry, tool selection
            // and MCP tool registration, plus a models.dev refresh that leaves
            // the `moonshotai` rows alone. All 25 `packages/acp-server` modules
            // are byte-identical, and so are the sources of the rest of what
            // codeg mirrors. A live A/B against a fresh 2.5.1 matched on
            // `initialize` (`protocolVersion: 1`), `session/new` (the model,
            // thinking and mode values for all four block shapes, the 14 slash
            // commands), text, Bash, MCP and question turns, a turn cancelled
            // mid-tool, the plan round trip, the wire record and loop-event
            // types, and the session lock (the same codes, bodies and 3 s
            // release). Neither version sends `max_tokens`, and 2.5.2 resumes and
            // loads a session 2.5.1 wrote.
            //
            // What changed is how Kimi treats an MCP tool whose definition
            // changes while a session runs. The model keeps the definition it saw
            // first, as in 2.5.1, and 2.5.2 now tells it so once per process in a
            // `<system-reminder>` ("Tool "…" has an update, but the update is not
            // applied in this session."). The reminder is a
            // `context.append_message` record with `origin.kind == "injection"`,
            // which the parser skips; it never reaches ACP live, and the
            // `session/load` replay that carries it is drained. In the same
            // process every call to such a tool first fails on the old
            // connection, and Kimi reports "MCP connection lost —
            // reconnecting…" before the call reaches the new server. Kimi shows
            // a tool's status as an update carrying only a `title` and never puts
            // the call's own title back, so codeg brings that title back when the
            // call settles (`KimiToolTitles` in `acp::dialect::kimi_code`); by Kimi's
            // source the statuses of an MCP server's `authenticate` tool arrive
            // the same way. The upstream `select_tools` fix (#4728) sits behind
            // `KIMI_CODE_EXPERIMENTAL_TOOL_SELECT`, which codeg does not set.
            //
            // The respawn question left open on 2.5.1 is settled, and 2.5.1
            // behaves the same way: the tools the model sees are fixed at a
            // session's first model request and kept across resume and load. A
            // stdio server that was up then and restarts after it exits (3 to 5 s
            // later) keeps its tools in front of the model, and the calls reach
            // the new process. A server whose tools first appear later is started
            // and listed, but its tools never reach the model: one that failed
            // its first start, or one first handed over on resume or load. A tool
            // that is gone still shows, and calling it answers "Tool "…" not
            // found" (measured with probe servers). By the same rule a codeg tool
            // group turned on after a Kimi session's first request would not
            // reach the model in that session, even after a reopen.
            //
            // 2.5.3 is a patch release, and the mandated check passes verbatim.
            // `package.json` changes only its version and the order of two
            // devDependencies. 15 of the bundle's 3662 modules changed and
            // cross-spawn joined it, for steering (#4762), the Windows MCP
            // spawn fix (#4804) and a models.dev refresh that leaves the
            // `moonshotai` rows alone; no `packages/acp-server` module changed,
            // and neither did the sources of the rest of what codeg mirrors.
            // Steering now cuts a streaming model request short and carries on
            // in the same turn, but only steers from Kimi's own TUI, web UI and
            // HTTP API take that path. Over ACP a second `session/prompt` during
            // a turn is still refused at once with -32600 `turn.agent_busy` and
            // never reaches the model (measured on 2.5.2 and 2.5.3 alike), and
            // codeg queues such a prompt itself; `initialize` advertises no
            // steering. On Windows a stdio MCP command now starts through
            // cross-spawn: by its source an absolute `.exe` path, like
            // codeg-mcp's, is spawned as before, while a script command such as
            // `npx` from a user's `mcp.json` now runs through `cmd.exe` (not
            // run). A live A/B against a fresh 2.5.2 matched on `initialize`
            // (`protocolVersion: 1`), `session/new` (the model, thinking and
            // mode values for all four block shapes, the 14 slash commands),
            // text, Bash, MCP and question turns, a turn cancelled mid-tool, the
            // plan round trip, the model requests, the wire record and
            // loop-event types, and the session lock texts. Neither version
            // sends `max_tokens`, and 2.5.3 resumes and loads a session 2.5.2
            // wrote. The MCP tool-update and respawn behaviour above was not
            // re-run; the modules behind it are unchanged.
            //
            // 2.6.0 is a minor release, and the mandated check passes verbatim.
            // `package.json` changes its version and three bundled
            // devDependencies; the runtime dependencies are unchanged. About
            // 390 of the bundle's 3676 modules changed once renumbered names are
            // stripped. Three of them are in `packages/acp-server`: a tool
            // card's status text now comes from the `tool.updated` event, and
            // the same status is no longer sent twice, still as an update that
            // carries only a `title`. The config.toml provider and model
            // schemas, the `mcp.json` schema, the four skill roots, the auth
            // gate, the output cap and the session lock source are unchanged,
            // and the lock texts match 2.5.3's. A live A/B against a fresh
            // 2.5.3 matched on `initialize` (`protocolVersion: 1`),
            // `session/new` (the model, thinking and mode values for all four
            // block shapes, the 14 slash commands), text, Bash, MCP, question
            // and Skill turns, two Edits to one file in one turn (which 2.5.3
            // already allowed), a turn cancelled mid-tool and the steering
            // refusal (`turn.agent_busy`). Neither version sends `max_tokens`,
            // and 2.6.0 resumes and loads a session 2.5.3 wrote. Three things
            // changed. `[[permission.rules]]` in the user's own config.toml now
            // apply over ACP: a deny rule fails the tool with "Tool "…" was
            // denied by permission rule." and no permission request, where
            // 2.5.3 asked. Approving for the session still writes no file.
            // Every answered plan review now settles its `ExitPlanMode` call
            // `failed`, with `isError` on its `tool.result` in `wire.jsonl`,
            // including an approved plan. The review's own answer is only an
            // error for a rejection, so codeg reads it off the result's
            // wording, live (`plan_review_misreported_failure` in
            // `acp::dialect::kimi_code`) and in history
            // (`parsers::kimi_code::kimi_plan_review_kept_ok`). The model still
            // gets the approval behind Kimi's tool-failure prefix. Finally,
            // `wire.jsonl` adds `min_protocol_version` and a `turn.prompt`
            // `trigger`, and drops `agent.message.appended`, `llm.request` and
            // `turn.step.interrupted`, none of which the parser reads. The MCP
            // respawn and tool-update probes were not re-run, and this time the
            // modules behind them changed.
            //
            // 2.6.1 is a patch release, and the mandated check passes verbatim.
            // `package.json` changes only its version and the order of its
            // devDependencies. 10 of the bundle's 3676 modules changed, for
            // faster reopening of long sessions (#4888) and for compaction and
            // context counting that also use the model's reported usage
            // (#4907); no `packages/acp-server`, tool, MCP, session-lock or
            // `wire.jsonl` writer module changed, and the models.dev refresh
            // leaves the `moonshotai` rows alone. By its source Kimi may now
            // compact a long session earlier, which codeg sees only as the same
            // "Compacting conversation context…" and "Compaction completed."
            // text (not reproduced live). A live A/B against a fresh 2.6.0
            // matched on `initialize` (`protocolVersion: 1`), `session/new`
            // (the model, thinking and mode values for all four block shapes,
            // the 14 slash commands), text, Bash, MCP, question and Skill turns,
            // the deny rule, a turn cancelled mid-tool, the lock texts, the
            // steering refusal, the model requests and the wire record types.
            // 2.6.1 resumes and loads a session 2.6.0 wrote, with the same
            // replay as 2.6.0's own, and codeg's parser reads the sessions both
            // versions wrote alike. An approved or dismissed plan review still
            // settles `ExitPlanMode` `failed` with `isError`, so the 2.6.0
            // workaround above stays.
            //
            // 2.6.2 is another patch release, and the mandated check passes
            // verbatim: `acpMcpServersToConfigRecord` is byte-identical (the
            // absent-`type` arm still emits `{transport: "stdio", …,
            // environment_id: "local"}`) and the "does not declare a runtime
            // identity" throw is still nowhere in the bundle. `package.json`
            // changes only its version and `engines.node` stays `>=22.19.0`.
            // 33 of the bundle's ~3600 modules changed and none is in
            // `packages/acp-server`, a tool, MCP, session-lock or `wire.jsonl`
            // writer: the feedback service moved into `agent-core-v2` and the
            // SDK gained feedback calls, request ids are now kept across
            // turns for error reports, durable-participant replay was
            // refactored, and a provider entry may carry optional `searchUrl`
            // and `feedbackUrl` keys (codeg writes neither). The models.dev
            // `moonshotai`, `moonshotai-cn` and `kimi-code-plan-*` rows are
            // unchanged, and no plan-review module changed, so (by the source,
            // not re-run) an answered plan review still settles
            // `ExitPlanMode` `failed` and the workaround stays. A live A/B
            // against a fresh 2.6.1, against a stand-in OpenAI endpoint,
            // matched on `initialize` (`protocolVersion: 1`), `session/new`,
            // text, Bash (approval and terminal), a stdio MCP tool handed over
            // on `session/new` (`mcp__probe__ping`), a turn cancelled
            // mid-tool and the stop reasons, apart from the order of
            // `terminal/output` and `terminal/kill` around a cancel. Both
            // versions wrote the same `wire.jsonl` record types and session
            // files, and 2.6.2 loads a session 2.6.1 wrote with the same
            // replay as 2.6.1's own.
            //
            // 2.6.3 is a patch release, and the mandated check passes verbatim
            // again. `package.json` changes its version and one
            // devDependency; the runtime dependencies and `engines.node`
            // (`>=22.19.0`) are unchanged. 28 of 3677 modules changed. The
            // only `packages/acp-server` one adds a field to replayed tool
            // calls, and the replay comes out the same; the Shell-output fix
            // (#4994) is TUI-only. One fix reaches codeg: a background task
            // still running when the process died no longer starts a model
            // turn on `session/load`. 2.6.2 streamed a reply nobody asked for
            // during the load; 2.6.3 records the task's notification as a turn
            // with no model call (`turn.ended` gains `stopReason:
            // "prompt_only"`, which the parser does not read). A user's own
            // Stop hook now runs after each completed ACP turn (2.6.2 never
            // ran it), and a blocking one starts a follow-up turn that reaches
            // `wire.jsonl` but not the live stream; codeg writes no hooks. A
            // provider stream that ends without a finish event is now retried
            // (up to 10 attempts, about 2.5 minutes against the stand-in), the
            // partial text streaming again on each, and the prompt still
            // answers `end_turn`. A live A/B against a fresh 2.6.2 matched on
            // `initialize` (`protocolVersion: 1`), `session/new` (the model,
            // thinking and mode values for all four block shapes, the 14 slash
            // commands), text, Bash, MCP (`mcp__probe__echo` reached the
            // server), question, Edit, Skill and deny-rule turns, a turn
            // cancelled mid-tool, a second prompt mid-turn (`turn.agent_busy`)
            // and the `wire.jsonl` record types, and 2.6.3 loads a session
            // 2.6.2 wrote with the same replay as 2.6.2's own. An approved or
            // dismissed plan review still settles `ExitPlanMode` `failed` with
            // `isError` (now re-run live), so the workaround stays.
            //
            // 2.7.2 (the minor 2.7.0 in between) passes the mandated check
            // verbatim: `acpMcpServersToConfigRecord` still gives an entry
            // without `type` `{transport: "stdio", …, environment_id:
            // "local"}`, and the "does not declare a runtime identity" throw
            // is still absent. `package.json` changes its version, one
            // devDependency and a build script; the runtime dependencies and
            // `engines.node` (`>=22.19.0`) are unchanged. The bundle grows from
            // 3677 to 4223 modules, mostly the AWS SDK behind the new
            // `bedrock` provider type (codeg writes none). In
            // `packages/acp-server` only the environment wiring changed: a
            // session keeps the `local` environment with codeg's fs and
            // terminal laid over it, instead of moving to its own
            // `acp:<session>` one, so a new `wire.jsonl` has one
            // `environment.set_binding` record instead of two (the parser reads
            // neither) and resuming a session no longer swaps its tools out and
            // back in. Bash's `terminal/create` also sets
            // `KIMI_CODE_SESSION_ID` and `KIMI_CODE_WORKSPACE_ID`, which codeg
            // passes to the child. Resuming a session another client holds
            // (#4910) does not reach ACP: `session/load` and `session/resume`
            // are still refused with the same session-lock texts. A live A/B
            // against a fresh 2.6.3 matched on `initialize`
            // (`protocolVersion: 1`), `session/new` (the model, thinking and
            // mode values for all four block shapes, the 14 slash commands),
            // text, Bash, MCP (`mcp__probe__echo` reached the server),
            // question, Edit, Skill, deny-rule, subagent, provider-error, fork
            // and mid-turn switch turns, a turn cancelled mid-tool, a prompt
            // sent mid-turn or right after a cancel (`turn.agent_busy`), the
            // session-lock refusals (`session.occupied`, `session.stale`) and
            // the `wire.jsonl` record types, and 2.7.2 loads a session 2.6.3
            // wrote with the same replay as 2.6.3's own. An approved or
            // dismissed plan review still settles `ExitPlanMode` `failed` with
            // `isError`, so the workaround stays.
            //
            // 2.7.3 is a patch release, and the mandated check passes verbatim.
            // `package.json` changes its version and three devDependencies; the
            // runtime dependencies and `engines.node` (`>=22.19.0`) are
            // unchanged. 37 of the bundle's 4228 modules changed and none is in
            // `packages/acp-server`. The fix for sessions whose model is no
            // longer configured (#5212) lives in the `kimi web` server only:
            // over ACP, 2.7.2 and 2.7.3 alike open such a session with the old
            // alias as the model's current value (not among its options),
            // answer its first prompt `end_turn` with no text (`config.invalid`
            // in `wire.jsonl`), and work again once another model is picked;
            // with no `default_model` at all both answer `Authentication
            // required`. `wire.jsonl`'s `turn.ended` gains `replyModel` and
            // `modelSteps`, which the parser does not read. A live A/B against a
            // fresh 2.7.2 matched on `initialize` (`protocolVersion: 1`),
            // `session/new` (the model, thinking and mode values for all four
            // block shapes, the 14 slash commands), text, Bash, MCP
            // (`mcp__probe__echo` reached the server), question, Edit, Skill,
            // deny-rule and provider-error turns, a turn cancelled mid-tool, the
            // session-lock texts and codes, and the `wire.jsonl` record types,
            // and 2.7.3 loads and resumes a session 2.7.2 wrote with the same
            // replay. An approved or dismissed plan review still settles
            // `ExitPlanMode` `failed` with `isError`, so the workaround stays.
            //
            // 2.8.0 is a minor release, and the mandated check passes verbatim:
            // `acpMcpServersToConfigRecord` still gives an entry without `type`
            // `{transport: "stdio", …, environment_id: "local"}`, and the "does
            // not declare a runtime identity" throw is still absent.
            // `engines.node` (`>=22.19.0`), `bin` and the postinstall are
            // unchanged, but `ws`, `qrcode` and `chokidar` are bundled into
            // `dist/main.mjs` again, so an install fetches only the optional
            // clipboard package and the 2.3.0 note about needing the
            // dependencies installed no longer applies. 367 of 4320 modules
            // changed; the only `packages/acp-server` one awaits disposal at
            // shutdown. A live A/B against a fresh 2.7.3 matched on
            // `initialize` (`protocolVersion: 1`), `session/new` (the model,
            // thinking and mode values for all four block shapes, the 14 slash
            // commands), text, MCP (`mcp__probe__echo` reached the server),
            // question, Edit, Skill, deny-rule and provider-error turns, a turn
            // cancelled mid-tool, the session-lock texts and codes, the
            // missing-model behaviour described under 2.7.3 and the
            // `wire.jsonl` record types, and 2.8.0 loads and resumes a session
            // 2.7.3 wrote. An approved plan review now settles `ExitPlanMode`
            // `completed`; a dismissed one still settles `failed` with
            // `isError`, so the workaround stays. In `default` mode a Bash
            // command Kimi proves read-only (`echo`, `ls`) runs without a
            // permission request, while `touch` still asks. A stdio server
            // handed over on `session/new` that answers within its startup
            // timeout (30 s) now reaches the model on the first turn, which
            // waits for it; one that fails its first start still does not. A
            // lock recorded under another hostname is taken over, and the old
            // holder's next prompt answers `session.stale`. `wire.jsonl` adds
            // `turn.ended.continuation` and `tool.call.argsRaw`, and resuming an
            // older session appends `tool_update_pending` reminders; the parser
            // reads none of them.
            //
            // 2.8.1 is a patch release, and the mandated check passes verbatim.
            // `engines.node`, `bin`, the dependencies and the postinstall are
            // unchanged. 5 of 4320 modules changed, none in
            // `packages/acp-server`: two only refresh the bundled models.dev
            // catalog (the Kimi rows are untouched), two make cancelling a
            // `google-genai` or `vertexai` request abort the HTTP call and keep
            // its token usage, and one fixes `unloaded_tool` errors (#5516):
            // with the `kimi` provider and a model that has
            // `dynamically_loaded_tools`, 2.8.0 kept sending `{role: "system",
            // unload_tools: […]}` after a session was resumed without an MCP
            // server it had been created with, naming tools the model never
            // loaded, and 2.8.1 no longer does (live). A live A/B against a
            // fresh 2.8.0 matched on `initialize` (`protocolVersion: 1`),
            // `session/new` (the model, thinking and mode values for all four
            // block shapes, the 14 slash commands), text, Bash, MCP, question,
            // Edit, Skill, deny-rule, plan and provider-error turns, a turn
            // cancelled mid-tool, the session-lock texts and codes, the
            // missing-model behaviour, the `fs` and `terminal` requests and the
            // `wire.jsonl` record types, and 2.8.1 loads and resumes a session
            // 2.8.0 wrote. An approved plan review still settles `ExitPlanMode`
            // `completed` and a dismissed one `failed` with `isError`, so the
            // workaround stays.
            //
            // 2.9.0 is a minor release, and the mandated check passes verbatim:
            // `acpMcpServersToConfigRecord` still gives an entry without `type`
            // `{transport: "stdio", …, environment_id: "local"}` from
            // `newSession`, `loadSession` and `resumeSession`, and the "does
            // not declare a runtime identity" throw is still absent.
            // `engines.node` (`>=22.19.0`), `bin`, the postinstall and the
            // runtime dependencies are unchanged. 10 of the 25
            // `packages/acp-server` modules changed, and a live A/B against a
            // fresh 2.8.1 matched on `initialize` (`protocolVersion: 1`),
            // `session/new` (the model, thinking and mode values for all four
            // block shapes, the 14 slash commands), text, Bash, MCP, question,
            // Edit, Skill, deny-rule and plan turns, a turn cancelled mid-tool,
            // the session-lock texts and codes, and 2.9.0 loads and resumes a
            // session 2.8.1 wrote. An approved plan review still settles
            // `ExitPlanMode` `completed` and a dismissed one `failed` with
            // `isError`, so the workaround stays.
            //
            // What reaches codeg:
            //
            // - A failed turn answers `session/prompt` with -32603, the
            //   provider's own message and `data.code` (`provider.rate_limit`,
            //   `provider.api_error`, …) where 2.8.1 answered `end_turn` with
            //   no text; an auth failure is still `AuthRequired`. codeg keeps
            //   such a rejection turn-scoped.
            // - Each model request Kimi retries is reported, as a `notice` when
            //   the client declares `session.notices` and otherwise as reply
            //   text ("Model request failed; retrying (attempt N) · …") that
            //   never reaches `wire.jsonl`, so codeg declares it
            //   (`build_client_capabilities`) and shows each such notice as
            //   the retry banner (`dialect::kimi_code::retry_event`); Kimi sends
            //   no other notice.
            // - A turn Kimi starts itself (a background task's notification, a
            //   blocking Stop hook's continuation, a cron job) now streams over
            //   ACP outside any prompt, ending with a `usage_update`, and a
            //   `session/prompt` sent while it runs answers -32600
            //   `turn.agent_busy`; 2.8.1 accepted that prompt, answered
            //   `end_turn` at once and ran it after the other turn.
            //   `session/cancel` does not stop such a turn. With `WaitFor` now
            //   off unless `KIMI_CODE_EXPERIMENTAL_WAIT_FOR=1`, a background
            //   task's result always comes back this way. codeg shows such a
            //   turn as one the agent started (`connection::kimi_idle_frame`)
            //   and sends a prompt Kimi refused for it again once it has ended
            //   (`connection::resend_after_kimi_turn`).
            // - The first model request waits only 2 s for MCP servers
            //   (`KIMI_MCP_STARTUP_WAIT_MS`, `[mcp] startup_wait_ms`), not the
            //   30 s startup timeout: a stdio server handed over on
            //   `session/new` that answered `initialize` after 3 s reached the
            //   model on 2.8.1 and never on 2.9.0. For a model with
            //   `dynamically_loaded_tools`, MCP tools are deferred by default
            //   and announced in a reminder for `select_tools`.
            // - `session/request_permission` for a command adds the command and
            //   "Working directory\n<cwd>" ahead of Kimi's own sentence, plus
            //   `locations`; an approved plan pushes `current_mode_update`
            //   back to `default`; a tool without a terminal streams its
            //   output as content-only `tool_call_update`s; and the Auto and
            //   YOLO descriptions were reworded (the permission modes behind
            //   them are unchanged).
            // - A session started inside a git repository or worktree is filed
            //   under the repository's root (`wd_<root>_…`);
            //   `session_index.jsonl` still names the session's own `workDir`
            //   and adds `projectRoot`, and `wire.jsonl` adds `tools.settled`
            //   and `tool.call.callIndex`, none of which the parser reads.
            //
            // 2.9.1 is a patch release, and the mandated check passes verbatim.
            // `engines.node`, `bin`, the dependencies and the postinstall are
            // unchanged. 29 of 4415 modules changed beyond bundler
            // renumbering, none in `packages/acp-server` (all 25 are
            // byte-identical, so the retry notices, the turns Kimi starts
            // itself and `turn.agent_busy` described under 2.9.0 are unmoved,
            // and were re-run live). Two only refresh the bundled models.dev
            // catalog (the `moonshotai` rows are untouched); the rest are
            // upstream's three fixes:
            //
            // - A tool call whose arguments are not JSON, or fail the tool's
            //   schema, is no longer retried behind the turn. 2.9.0 sent a
            //   `tool_call` for each of 10 attempts and left all of them
            //   `pending`, reported 9 retries ("… · immediately ·
            //   invalid_tool_arguments · …") and then answered -32603
            //   `provider.api_error`. 2.9.1 settles the call once as
            //   `failed` with "Invalid args for tool "<name>": … Received
            //   arguments: … Update the arguments and call the tool again."
            //   and the turn goes on to `end_turn`. `wire.jsonl` now keeps
            //   such a call: `tool.call` gains `argumentsError` (with `args`
            //   `{}`), and its `tool.result` has `isError: true` and the text
            //   as a one-part `[{type: "text", text}]` array, which the
            //   parser reads as that text.
            // - A tool that fails before it runs reports its error over ACP
            //   as plain text, `rawOutput` included, instead of the JSON of
            //   its content parts.
            // - Fields an OpenAI-compatible provider adds to a tool call or a
            //   text part are sent back on the next request (2.9.0 dropped
            //   them; live) and kept in `wire.jsonl` as `passthrough`, keyed
            //   by `<base_url>#<model>`, which the parser does not read.
            // - A tool schema without `type` reaches the model as an object
            //   schema. A stdio MCP server does not benefit: one `inputSchema`
            //   without `type` still fails its whole `tools/list`, on 2.9.0
            //   and 2.9.1 alike.
            //
            // A live A/B against a fresh 2.9.0 matched on `initialize`
            // (`protocolVersion: 1`), `session/new` (the model, thinking and
            // mode values, the 14 slash commands), text, Bash, MCP, question,
            // Edit, Skill, deny-rule, plan, sub-agent, fork and mid-turn
            // switch turns, a turn cancelled mid-tool, provider errors with
            // and without `session.notices`, a background task's own turn
            // and a prompt sent during it, a blocking Stop hook, a slow stdio
            // server, the session-lock texts and codes and the `wire.jsonl`
            // record types, and 2.9.1 loads and resumes a session 2.9.0 wrote
            // with the same replay. An approved plan review still settles
            // `ExitPlanMode` `completed` and a dismissed one `failed` with
            // `isError`, so the workaround stays.
            //
            // 2.10.0 is a minor release, and the mandated check passes
            // verbatim: `acpMcpServersToConfigRecord` is byte-identical (an
            // entry without `type` still becomes `{transport: "stdio", …,
            // environment_id: "local"}`) and still serves `newSession`,
            // `loadSession` and `resumeSession`, and neither
            // `acpMcpServersToConfigs` nor the "does not declare a runtime
            // identity" throw is in the bundle. `bin`, the postinstall and the
            // runtime dependencies are unchanged, but `engines.node` rises from
            // `>=22.19.0` to `>=24.15.0`, because the session index moved from
            // Kimi's own minidb store to Node's `node:sqlite` (#4845), so
            // `node_required` follows. Nothing enforces it at run time: driven
            // on Node 22.19.0, 2.10.0 ran the whole live scenario below as it
            // does on Node 24, printing only "ExperimentalWarning: SQLite is an
            // experimental feature" to stderr, and codeg uses the floor only in
            // the settings check and the diagnostics verdict.
            //
            // Four of the 25 `packages/acp-server` modules changed. Text,
            // thought and streamed tool-call arguments now come from the
            // engine's loop event bus (`llm.delta.part`) instead of separate
            // delta events, and `session/list` asks only for sessions visible
            // to ACP clients, which codeg never sends. `session_index.jsonl`
            // lines and `state.json` gain `clientKind` and `visibility`
            // (`["acp"]` for a session `kimi acp` opened), which the parser
            // does not read, and the index database moves from
            // `cache/query-store/` to `database/session-index-v5.sqlite`. Since
            // #5850 a `kimi acp` stopped with SIGTERM deletes its session lock
            // and presence files; 2.9.1 left the lock behind when it was killed
            // within 3 s of going idle. The config.toml provider and model
            // schemas (moved, byte-identical), `KIMI_MODEL_*`, the `mcp.json`
            // schema, the four skill roots, the session lock texts and codes,
            // the retry notice, the plan review tool, the 2 s MCP startup wait
            // and the `moonshotai` models.dev rows are unchanged. The Skill
            // tool drops its nesting limit, so a model's skill activation is
            // always `trigger: "model-tool"` (no more `nested-skill`).
            //
            // A live A/B against a fresh 2.9.1 matched on `initialize`
            // (`protocolVersion: 1`), `session/new` (the model, thinking and
            // mode values, the 14 slash commands), text, thought, Bash, MCP,
            // question, Edit, Skill, deny-rule, plan, sub-agent, fork and
            // mid-turn switch turns, a tool call whose arguments stream in
            // pieces, invalid tool arguments, provider errors with and without
            // `session.notices`, a background task's own turn and a prompt sent
            // during it (`turn.agent_busy`), a blocking Stop hook, a slow stdio
            // server (still not in the first turn's tools), a Stop sent 0 or 20
            // ms after a prompt (answered `cancelled` with no model call by
            // both, so #5831 shows nothing over ACP) and the `wire.jsonl`
            // record types and keys. Neither version sends `max_tokens`, and
            // 2.10.0 loads and resumes a session 2.9.1 wrote with the same
            // replay. The two-process session-lock probes were not run; the
            // lock module only gained an internal `required` flag and its texts
            // are unchanged. An approved plan review still settles
            // `ExitPlanMode` `completed` and a dismissed one `failed`, so the
            // workaround stays.
            //
            // 2.10.1 is a patch release, and the mandated check passes
            // verbatim: `acpMcpServersToConfigRecord` is byte-identical and
            // still serves `newSession`, `loadSession` and `resumeSession`, and
            // neither `acpMcpServersToConfigs` nor the "does not declare a
            // runtime identity" throw is in the bundle. `engines.node`
            // (`>=24.15.0`), `bin`, the postinstall and the runtime
            // dependencies are unchanged. 593 of 4414 modules changed beyond
            // bundler renumbering, eight of them in `packages/acp-server`. The
            // config.toml provider and model schemas, the `mcp.json` schema,
            // the four skill roots, the auth gate, the session lock, the plan
            // review tool and the `moonshotai` models.dev rows are unchanged.
            //
            // What reaches codeg is prompt images. The ACP server no longer
            // shrinks an image or writes a caption for it: it keeps the
            // original in the session's media store (`media/<fileId>.<ext>`,
            // named in `media/meta/<fileId>.json`), and `wire.jsonl` names it
            // `kimi-file://<fileId>` where 2.10.0 held the bytes, so the parser
            // reads the file back (`parsers::kimi_code::stored_image`); the
            // `session/load` replay carries no image on either version. Each
            // request then fits the image to the model, and sends it only to a
            // model that declares `image_in` or that Kimi recognizes by name.
            // Any other gets "[image omitted: the current model does not
            // support image input; …]", where 2.10.0 sent every image, so codeg
            // now declares the input modalities on its managed model whatever
            // the reasoning setting (`commands::acp::KIMI_BASE_CAPABILITIES`;
            // live: omitted with no `capabilities`, sent with them or for
            // `gpt-4o`, and no Thinking option appears either way). A config
            // saved before this keeps no `capabilities` key until the next
            // save from the settings page.
            //
            // The rest is inert for codeg. A turn Kimi continues after a
            // blocking Stop hook still streams after the prompt's `end_turn`
            // and ends with a `usage_update`, as on 2.10.0 (#6234 only orders
            // it behind a prompt still being launched). A Bash `tool_call` now
            // arrives before its `terminal/output`. `/compact` during a turn
            // answers "Context compaction scheduled — it will run right after
            // the current turn finishes." A server added to `mcp.json` while a
            // session runs (#6250) is started and announced to the model in a
            // `<tools_added>` reminder, but its tools still do not reach the
            // request, as on 2.10.0, and neither do those of a server first
            // handed over on resume or load or one slower than the 2 s wait. A
            // stdio server that sends more than 32 MiB in one message is
            // disconnected (`KIMI_MCP_MAX_STDIO_MESSAGE_BYTES`). `wire.jsonl`
            // stops writing `token_counting.turn_recorded`, and `step.end`
            // gains `model` and `provider`; the parser reads neither.
            //
            // A live A/B against a fresh 2.10.0 matched on `initialize`
            // (`protocolVersion: 1`), `session/new` (the model, thinking and
            // mode values, the 14 slash commands), text, Bash, MCP, question,
            // Edit, Skill, deny-rule, plan, sub-agent, fork and mid-turn switch
            // turns, invalid tool arguments, provider errors with
            // `session.notices`, a background task's own turn, a blocking Stop
            // hook, a Stop sent 0, 20 or 150 ms after a prompt and the
            // `wire.jsonl` record types, and 2.10.1 loads and resumes a session
            // 2.10.0 wrote with the same replay. The session-lock probes were
            // not run; the lock module only lost a registration line. An
            // approved plan review still settles `ExitPlanMode` `completed` and
            // a dismissed one `failed`, so the workaround stays.
            //
            // 2.10.2 is a patch release, and the mandated check passes
            // verbatim: `acpMcpServersToConfigRecord` is byte-identical and
            // still serves `newSession`, `loadSession` and `resumeSession`, and
            // neither `acpMcpServersToConfigs` nor the "does not declare a
            // runtime identity" throw is in the bundle. `engines.node`
            // (`>=24.15.0`), `bin`, the postinstall and the runtime
            // dependencies are unchanged. 27 of 4414 modules changed beyond
            // bundler renumbering, none in `packages/acp-server` (all 25 are
            // byte-identical); two only refresh the models.dev catalog (the
            // `moonshotai` and `kimi-code-plan-*` rows are untouched), and 11
            // serve only `kimi web`, the TUI, print mode or the SDK. The
            // config.toml provider and model schemas, the `mcp.json` schema,
            // the four skill roots, the auth gate, the session lock, the plan
            // review tool and the image path from 2.10.1 are unchanged. What
            // reaches codeg:
            //
            // - A `kimi` provider now caps output at the whole declared
            //   `max_context_size` (`max_completion_tokens: 262144` with
            //   codeg's default, on every request) where 2.10.1 sent the
            //   window minus the context in use (240715 on a first turn), and
            //   a compaction request still sends 131072 (#6707). `openai`
            //   sends no cap on either version. See
            //   `KIMI_DEFAULT_MAX_CONTEXT_SIZE`.
            // - An empty or thinking-only response that stops on `length`
            //   within 1000 tokens of the window is no longer retried: where
            //   2.10.1 sent two "Model request failed; retrying" notices
            //   (`empty_response`), 2.10.2 compacts and goes on, streaming
            //   "Compacting conversation context…", "Compaction is blocked by
            //   the current turn; retry when the turn is idle." and
            //   "Compaction completed. …" as reply text before the answer,
            //   and the turn ends `end_turn`. `wire.jsonl` gains the usual
            //   `full_compaction.*` and `context.apply_compaction` records,
            //   which the parser skips. Far from the window, both versions
            //   retry alike.
            // - A prompt now waits for the agent's startup barrier, MCP
            //   startup included, before it is queued (#6697), so the first
            //   `available_commands_update` can arrive before the title; a
            //   stdio server slower than the wait still misses the first
            //   turn, and a later one, as on 2.10.1.
            // - A tool that changes only its description no longer gets a
            //   `<system-reminder>` (#6713), and Anthropic `redacted_thinking`
            //   is sent back as such (#6716; a think part gains `redacted`,
            //   which the parser does not read).
            //
            // A live A/B against a fresh 2.10.1 matched on `initialize`
            // (`protocolVersion: 1`), `session/new` (the model, thinking and
            // mode values, the 14 slash commands), text, Bash, MCP, question,
            // Edit, Skill, deny-rule, plan, image, sub-agent, fork and
            // mid-turn switch turns, invalid tool arguments, provider errors
            // with `session.notices`, a background task's own turn, a
            // blocking Stop hook, servers handed over late or on resume, a
            // Stop sent 0, 20 or 150 ms after a prompt and the `wire.jsonl`
            // record types and keys, and 2.10.2 loads and resumes a session
            // 2.10.1 wrote with the same replay. The session-lock probes were
            // not run; no lock module changed. An approved plan review still
            // settles `ExitPlanMode` `completed` and a dismissed one `failed`,
            // so the workaround stays.
            //
            // 2.11.0 passes the mandated check (`acpMcpServersToConfigRecord`
            // unchanged and still serving `newSession`, `loadSession` and
            // `resumeSession`; neither `acpMcpServersToConfigs` nor "does not
            // declare a runtime identity" in the bundle). `engines.node`, the
            // bin and the optional dependency are unchanged; the postinstall
            // acts on global installs only. What reaches codeg:
            //
            // - `initialize` advertises `_meta.steering.supported`, and
            //   `_session/steering` works (#6483): live feedback is steered
            //   natively. See `steering_prompt_required_min_version`.
            // - Message, thought and user chunks carry a `messageId`, which
            //   codeg reads for Codex and OpenCode only.
            // - `WaitFor` is deprecated and its experimental flag gone.
            //   `TaskOutput` takes a `timeout` instead, on by default, and a
            //   waiting call retitles itself every second ("Waiting 5s / 20s ·
            //   1 background task still running"): the title-only frame
            //   `kimi_status_frame` reads.
            // - A second notice exists, "Tool approval review unavailable",
            //   sent only with the experimental `auto_review` on. It is not a
            //   retry, so it shows as an ordinary toast.
            // - Near the window, the compaction 2.10.2 announced no longer
            //   streams "Compaction is blocked by the current turn; …".
            // - A prompt sent while MCP servers still start is no longer
            //   refused as busy (#6738), and a background Bash has no default
            //   10-minute limit (#6466).
            // - A command whose output outgrows the client terminal's buffer
            //   gets "[ACP terminal snapshot boundary: output may be missing
            //   or repeated.]" in its result (read in the bundle, not run).
            //
            // A live A/B against 2.10.2 differed in nothing else codeg reads:
            // text, image, Bash, MCP (slow, late and on resume), question,
            // plan, sub-agent, fork, hook, background task, invalid arguments,
            // provider errors, mid-turn switch and early Stop. The
            // `wire.jsonl` protocol (1.5), record types and index keys are
            // unchanged, and 2.11.0 loads and resumes a session 2.10.2 wrote
            // with the same replay. The session-lock probes were not run.
            distribution: AgentDistribution::Npx {
                version: "2.11.0",
                package: "@moonshot-ai/kimi-code@2.11.0",
                cmd: "kimi",
                args: &["acp"],
                env: &[],
                // `engines.node` is `>=24.15.0` from 2.10.0 (`>=22.19.0`
                // before); see the 2.10.0 note above.
                node_required: Some("24.15.0"),
            },
        },
        AgentType::Pi => AcpAgentMeta {
            agent_type,
            // Pi has no MCP client of its own; its servers reach it through an
            // extension (the catalog's `mcp_delivery`), not a session request.
            supports_mcp: true,
            name: "Pi",
            description: "Self-extensible coding agent",
            distribution: AgentDistribution::Native { cmd: "pi" },
        },
        AgentType::Grok => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "Grok",
            description: "xAI's official coding agent and CLI (ACP via grok agent stdio)",
            // `@xai-official/grok` ships each platform's native binary as a
            // brotli-compressed **optional dependency** (`@xai-official/grok-<os>-<arch>`);
            // the package's `postinstall` decompresses it into `$GROK_HOME/bin`
            // (default `~/.grok/bin`) during `npm install`, and the npm
            // `bin/grok` trampoline does so on first run if that never happened.
            // Only the postinstall moves `~/.grok/bin/grok` on to the build
            // just installed (the trampoline runs whatever is there) and records
            // that copy as npm's, and npm 12 blocks it unless told to allow it,
            // so codeg's install lets it run (`npm_package_requires_scripts` in
            // commands/acp.rs).
            // Public mirrors (e.g. registry.npmmirror.com, a common CN default)
            // lag behind this package and are incomplete: re-checked for the
            // 1.0.116 bump, its `latest` there is still 0.1.4, which predates
            // the `grok agent stdio` ACP subcommand. It serves the six platform
            // packages at 1.0.116 but not the main package (it has 1.0.115 and
            // 1.0.117, not 1.0.116), so a pin may still resolve only on
            // registry.npmjs.org.
            //
            // Both concerns are handled by codeg's shared `npm install -g` path
            // (`install_npm_global_package_streaming` in commands/acp.rs), which
            // always passes `--include=optional` (pulls the platform binary) and
            // `--registry=https://registry.npmjs.org` (bypasses lagging mirrors)
            // for every npx agent — so no per-agent launch env is needed here.
            // (It couldn't live here anyway: the launch env is serialized as
            // leading `KEY=value` argv and the spawn layer's `parse_env_var` only accepts
            // `[A-Za-z0-9_]` env names, which npm's `@scope:registry` key is not.)
            //
            // 1.0.0 changed ONE thing that reaches codeg without any code change
            // here: its `initialize` advertises `sessionCapabilities.resume`
            // (0.2.118 advertised only `list`), so reconnecting to an existing
            // Grok session takes `connect_agent`'s resume → load → new chain at
            // the FIRST rung instead of the second. Verified live against the
            // 1.0.0 binary: `session/resume` restores conversation context, its
            // reply carries the `_meta["x.ai/sessionConfig"]` and per-model
            // `models` that the composer's selectors and context ring read, and
            // prompting straight after it works. It also skips `session/load`'s
            // history replay, which codeg only drained to discard. The 1.0.1–
            // 1.0.77 patches add nothing further here: re-probed live against
            // the 1.0.77 binary (with 1.0.70 as the A/B; both refuse
            // `session/new` and `session/resume` without a credential, so those
            // ran with a placeholder `XAI_API_KEY`, and the turns ran on a local
            // `[model.<id>]` endpoint), `initialize` still answers
            // `protocolVersion: 1` and `sessionCapabilities: {list, resume,
            // close}` plus the same `promptCapabilities.embeddedContext` (and
            // `mcpCapabilities` http+sse, `loadSession: true`, and `image:
            // true`, which 1.0.70 began advertising where 1.0.62 said `false`
            // and which changes nothing because codeg already treats Grok as
            // image-capable), and `session/resume` from a fresh process still
            // restores the conversation without replaying it and carries
            // `x.ai/sessionConfig` and the per-model `models`, so the resume
            // rung stands. Every scenario probed (turns with foreground and
            // background commands, a permission request, grok's ask-question
            // and exit-plan-mode requests, resume and load, a wire stdio MCP
            // server's tool call) gives the same frames on both once ids,
            // timing, the number of terminal-output polls, the order of
            // `terminal/create`'s env entries and the interleaving of grok's
            // asynchronous notifications are normalized, except three additions
            // codeg does not read: 1.0.77's `session/resume` and `session/load`
            // replies carry `_meta["x.ai/session/turnCount"]`, its
            // `task_backgrounded` updates (live and in `updates.jsonl`) carry
            // `background_reason` (`"requested"` for a `block_until_ms: 0`
            // launch), and a background launch's `rawOutput.retrieval_hint` adds
            // how to stop the task. (Since 1.0.70 an answered ask-question
            // result also carries a structured `rawOutput.UserAnswered.answers`
            // list beside its `message`, which codeg does not read either.) That
            // includes the turn grok starts by itself
            // over ACP a few seconds after a background command finishes,
            // which is why 1.0.62's fix for headless `grok -p` (it now waits
            // for that turn before exiting) does not reach codeg. The `_meta`
            // keys added since 1.0.0 are ones codeg does not read:
            // `x.ai/memoryNotesWritable` in those replies (1.0.51, in place of
            // `x.ai/memoryMode`), and from 1.0.52 `requestTrimmedTokens` beside
            // `totalTokens` on `session/update` and `x.ai/requestingSessionId`
            // on a permission request's tool call; no probe of 1.0.53–1.0.77
            // saw another apart from `x.ai/session/turnCount` and, from 1.0.75,
            // `x.ai/permissionRuleWarnings`: a list of messages on the reply
            // that opens a session (`session/new`, `session/resume`,
            // `session/load`) when permission rules fail to load, such as an
            // invalid `.claude/settings.json` in a trusted folder (nothing in an
            // untrusted one). grok skips those rules either way, and codeg does
            // not show the list. The binary also knows an `x.ai/hostInitiated`
            // key beside `x.ai/requestingSessionId`, which no probe of 1.0.62,
            // 1.0.70 or 1.0.77 produced, not even a permission request inside
            // that self-started turn. Nor
            // does codeg map the two status updates 1.0.50 added on
            // `_x.ai/session/update`, `login_refused` (with a `remedy` text)
            // and `backend_responsive`, any more than grok's other status
            // updates. A session's directory, its `summary.json` keys and the
            // `updates.jsonl` envelope are unchanged after a turn; by 1.0.60
            // the directory also holds a `usage.json.lock` beside `usage.json`,
            // neither of which codeg reads. A stdio MCP server handed over on
            // `session/new` is started once, and the model reaches its tools
            // through grok's `search_tool` and `use_tool`; a `session/load` or
            // `session/resume` of that session in the same process does not
            // restart it, and a result whose text differs from its
            // `structuredContent`, as codeg-mcp's do, reaches the model as the
            // text followed by the structured JSON (seen on 1.0.70 and 1.0.77).
            // All six `@xai-official/grok-<os>-<arch>` optional deps are
            // published at 1.0.116 — they are OPTIONAL, so a platform that lags
            // would fail only for that platform's users, at run time, in the
            // trampoline. The pin tracks `dist-tags.latest`, NOT the highest
            // version number, since `alpha` often runs ahead of it; 1.0.116 is
            // `latest` while `alpha` is 1.0.117.
            //
            // The 1.0.78–1.0.89 patches change little here: re-probed live
            // against 1.0.89 with 1.0.77 as the A/B, set up as above, the npm
            // wrapper differs only in its version pins, `initialize` answers the
            // same (`protocolVersion: 1`), `session/new` offers the same model
            // and effort ids and permission option ids, and turns, edits over
            // `fs/*`, cancel, a background sub-agent (spawned, progress,
            // finished) and a wire stdio MCP server give the same frames once
            // normalized. Three small differences, none read by codeg:
            // `terminal/create`'s env no longer sets `CI=true` (codeg runs those
            // commands with stdin closed, so one that would prompt gets EOF),
            // the edit request's session-wide option is now named for the
            // folder ("Yes, allow edits in <dir>/ for this session"), and
            // `updates.jsonl` lines add `timestamp_us` beside `timestamp`. A
            // session 1.0.77 wrote loads and resumes on 1.0.89, and the error
            // texts codeg matches are unchanged. What moved (1.0.88): a loaded
            // or resumed session whose `[model.<id>]` table is gone keeps its
            // saved model, where 1.0.77 switched it to the default with a
            // `model_auto_switched` notice; the answer then marks no
            // `x.ai/sessionConfig` row `selected`, sends no effort rows and
            // names the saved id only in `models.currentModelId`, which
            // `synthesize_grok_config_options` (`acp::dialect::grok::selectors`)
            // now reads instead of falling back to the first row. One whose
            // model a fetched xAI model list no longer offers is still switched
            // to the default with that notice and a `selected` row (1.0.89,
            // 1.0.92, 1.0.97, 1.0.98, 1.0.104, 1.0.106, 1.0.112 and 1.0.116
            // alike).
            //
            // The 1.0.90–1.0.92 patches change nothing here: re-probed live
            // against 1.0.92 with a fresh 1.0.89 as the A/B, set up as above,
            // the npm wrapper again differs only in its version pins,
            // `initialize` answers the same (`protocolVersion: 1`),
            // `session/new` offers the same model and effort ids and permission
            // option ids, and text, shell, permission, edit, cancel, background
            // sub-agent and wire stdio MCP turns give the same frames once
            // normalized; the saved-model cases above answer the same. A
            // session 1.0.89 wrote loads and resumes on 1.0.92, the session
            // files are unchanged, and so are the error texts codeg matches.
            // 1.0.91's truncation of oversized MCP results into a spill file was
            // already in 1.0.89's binary (the same text live on both), and
            // 1.0.92's headless prompt flags leave `agent stdio` and its root
            // flags as they were.
            //
            // The 1.0.93–1.0.97 patches change nothing here either (x.ai's
            // changelog for 1.0.96 lists 1.0.93–1.0.95 with its own, so those
            // three never reached `latest`): re-probed live against 1.0.97 with
            // a fresh 1.0.92 as the A/B, set up as above, the npm wrapper again
            // differs only in its version pins, `initialize` answers the same
            // (`protocolVersion: 1`), `session/new` offers the same model and
            // effort ids, slash commands and permission option ids, and text,
            // shell, permission (default, auto, plan, bypassPermissions),
            // ask-question, exit-plan, edit, cancel, background sub-agent and
            // wire stdio MCP turns give the same frames and `totalTokens` once
            // normalized; the saved-model cases above answer the same. A
            // session 1.0.92 wrote loads and resumes on 1.0.97, the session
            // files are unchanged, and so are the error texts codeg matches.
            // Two small differences, neither needing a change here: the edit
            // request's session-wide option is now named "Yes, allow edits in
            // <dir>/ and memory for this session" (same id), and a
            // `[ui].permission_mode = "bypassPermissions"` in config.toml now
            // takes effect under `agent stdio` (1.0.92 ignored it and asked),
            // which matches the root `--permission-mode` codeg passes alongside
            // it.
            //
            // The 1.0.98 patch changes one thing that reaches codeg, and it
            // needs no change here: the root `--permission-mode plan` codeg
            // passes for the Grok panel's Plan mode now puts an `agent stdio`
            // session in plan mode. Re-probed live against 1.0.98 with a
            // fresh 1.0.97 as the A/B, set up as above: 1.0.97 ignored that
            // value under `agent stdio` (the model got no plan-mode reminder,
            // an ask-question request carried `mode: "default"`, and the
            // session's `plan_mode.json` stayed `Inactive`), while 1.0.98
            // tells the model plan mode is active, answers `session/new`,
            // `session/resume` and `session/load` with ACP `modes`
            // (`currentModeId: "plan"`; `default` "Agent" and `plan` "Plan")
            // plus a `current_mode_update` to `plan`, and sends one to
            // `default` once an `_x.ai/exit_plan_mode` request is approved;
            // both updates also land in `updates.jsonl`, which
            // `parsers::grok` skips. No other permission mode, and no launch
            // without the flag, advertises `modes`, and `[ui].permission_mode
            // = "plan"` alone enters plan mode on neither version. codeg
            // emits those modes and mode changes as for any agent, but the
            // composer, automations and option editors show a standalone mode
            // selector only for an agent with no config options, and Grok
            // always has its model picker, so nothing new is shown; Grok's
            // establishment never replays a saved mode, and its effort ids
            // (`low`…`xhigh`, also `category: "mode"`) never match
            // `default`/`plan`. Everything else answers the same:
            // `initialize` (`protocolVersion: 1`), `session/new`'s model and
            // effort ids, slash commands and permission option ids, `agent
            // stdio --help`, and text, shell, permission (default, auto,
            // acceptEdits, dontAsk, bypassPermissions), ask-question, edit,
            // cancel, background sub-agent and wire stdio MCP turns once
            // normalized; the saved-model cases above answer the same, a
            // session 1.0.97 wrote loads and resumes on 1.0.98, a session
            // launched without plan mode writes the same files (a plan one
            // adds `plan_mode.json`, which codeg does not read), and the
            // error texts codeg matches are unchanged. 1.0.98 also accepts a
            // repeated root flag (1.0.97 rejected a second `--no-auto-update`
            // or `--permission-mode`); codeg passes each once.
            //
            // The 1.0.99–1.0.104 patches change nothing here (x.ai's changelog
            // for 1.0.104 lists 1.0.99–1.0.103 with its own, so those five
            // never reached `latest`; most entries are TUI, headless or "Grok
            // Build 2.0" fixes): re-probed live against 1.0.104 with a fresh
            // 1.0.98 as the A/B, set up as above, the npm wrapper differs only
            // in its version pins and the postinstall's console lines,
            // `initialize` answers the same (`protocolVersion: 1`),
            // `session/new` offers the same model and effort ids, slash
            // commands and permission option ids, the model is offered the
            // same tools, and text, shell, permission (default, auto, plan,
            // bypassPermissions), ask-question, exit-plan, edit, cancel,
            // background sub-agent and wire stdio MCP turns give the same
            // frames once normalized; the plan-mode `modes` and the
            // saved-model cases above answer the same, `agent stdio --help` and
            // the root flags are unchanged, a session 1.0.98 wrote loads and
            // resumes on 1.0.104, the session files are unchanged, and so are
            // the error texts codeg matches. A prompt's text, `resource_link`,
            // image and `resource` blocks land in `updates.jsonl` and replay on
            // `session/load` in the order they were sent on both versions, so
            // 1.0.99's fix to that order does not reach `parsers::grok`. One
            // difference codeg does not read: `_x.ai/mcp/servers_updated`,
            // which lists the servers grok loads from config files (a stdio
            // server in `~/.cursor/mcp.json` starts on both versions), now
            // shows their `args` and `env` values as `[redacted]`.
            //
            // The 1.0.105–1.0.106 patches change nothing here (x.ai's changelog
            // for 1.0.106 lists 1.0.105 with its own; its entries are TUI,
            // session-search and "Grok Build 2.0" fixes plus the `gork` alias):
            // re-probed live against 1.0.106 with a fresh 1.0.104 as the A/B,
            // set up as above, `initialize` answers the same (`protocolVersion:
            // 1`), `session/new` offers the same model and effort ids, slash
            // commands and permission option ids, the model is offered the same
            // tools, and text, shell, permission (default, auto, plan,
            // bypassPermissions), ask-question, exit-plan, edit, cancel,
            // background sub-agent and wire stdio MCP turns give the same
            // frames once normalized; the plan-mode `modes` and the saved-model
            // cases above answer the same, `agent stdio --help` and the root
            // flags are unchanged, a session 1.0.104 wrote loads and resumes on
            // 1.0.106, the session files are unchanged, and so are the error
            // texts codeg matches. The npm wrapper's postinstall now also links
            // `gork` beside npm's `grok` launcher (only for an npm client, and
            // never over another program's `gork`) and beside
            // `~/.grok/bin/grok`; `gork` is not in the package's `bin` map, so
            // `npm uninstall -g` leaves `<prefix>/bin/gork` dangling (a later
            // install re-adopts it). codeg resolves and probes only `grok`, so
            // neither matters. One thing the 1.0.104 bump missed does reach
            // codeg, and `grok_config_permission_mode` (commands/acp.rs) now
            // handles it: from 1.0.104 on (1.0.98 still started), `grok
            // --permission-mode acceptEdits agent stdio` exits 1 before
            // answering `initialize`, printing "--permission-mode acceptEdits
            // is only supported when the session runs on the daemon". The flag
            // never took effect over ACP anyway: on 1.0.98 an edit still asked.
            // So that mode now launches without the flag; with
            // `[ui].permission_mode = "acceptEdits"` left in config.toml,
            // 1.0.104 and 1.0.106 start and ask for edits.
            //
            // The 1.0.107–1.0.112 patches change nothing here (x.ai's
            // changelog for 1.0.112 lists 1.0.107–1.0.111 with its own; its
            // entries are TUI, sandbox-profile, team, Remote Control and "Grok
            // Build 2.0" fixes): re-probed live against 1.0.112 with a fresh
            // 1.0.106 as the A/B, set up as above, the npm wrapper differs only
            // in its version pins, `initialize` answers the same
            // (`protocolVersion: 1`), `session/new` offers the same model and
            // effort ids, slash commands and permission option ids, the model
            // is offered the same tools, and text, shell, permission (default,
            // auto, plan, bypassPermissions), ask-question, exit-plan, edit,
            // cancel, background sub-agent and wire stdio MCP turns give the
            // same frames once normalized; the plan-mode `modes` and the
            // saved-model cases above answer the same, `agent stdio --help` and
            // the root flags are unchanged, `--permission-mode acceptEdits`
            // still exits before `initialize` (and `[ui].permission_mode =
            // "acceptEdits"` alone still starts and asks for edits), a session
            // 1.0.106 wrote loads and resumes on 1.0.112, the session files
            // are unchanged, and so are the error texts codeg matches. A
            // background sub-agent's `subagent_spawned` still follows the
            // launch call's completion and precedes `turn_completed` (on
            // 1.0.112 it also came after the reply chunk between them), and
            // codeg pairs it with the launch call either way.
            //
            // The 1.0.113–1.0.116 patches change nothing on the wire here
            // (x.ai's changelog for 1.0.116 lists 1.0.113–1.0.115 with its
            // own; its entries are TUI, login, Windows console, sidebar and
            // "Grok Build 2.0" fixes, plus a root `--fork` flag that `grok
            // --help` now lists and `agent stdio` does not take): re-probed
            // live against 1.0.116 with a fresh 1.0.112 as the A/B, set up as
            // above, `initialize` answers the same (`protocolVersion: 1`,
            // still no `fork` in `sessionCapabilities`), `session/new` offers
            // the same model and effort ids, slash commands and permission
            // option ids, the model is offered the same tools, and text,
            // shell, permission (default, auto, plan, bypassPermissions),
            // ask-question, exit-plan, edit, cancel, background sub-agent and
            // wire stdio MCP turns give the same frames once normalized; the
            // plan-mode `modes` and the saved-model cases above answer the
            // same, `agent stdio --help` is unchanged, `--permission-mode
            // acceptEdits` still exits before `initialize`, a session 1.0.112
            // wrote loads and resumes on 1.0.116, the session files are
            // unchanged, and so are the error texts codeg matches. The binary
            // knows one new `_meta` key, `x.ai/takeOver`, which no probe
            // produced. What did change is the npm wrapper: a global install
            // no longer takes over a `~/.grok` that holds a "unified" grok
            // (`[cli] channel` naming a unified channel, or a
            // `channel-switch.json`, without `installer = "npm"`; a `bin/grok`
            // linked to a sibling build not named `grok-<version>`; or a
            // `config.toml` it cannot read). It then leaves `bin/` and
            // `config.toml` as they were, and npm's `grok` becomes the node
            // launcher, which runs that grok. (A local install unpacks its
            // own `grok-native` and never touches `~/.grok`.) Measured in a
            // scratch `GROK_HOME` holding a stand-in unified grok: 1.0.112's
            // postinstall replaced it and rewrote `installer` to `"npm"`,
            // while 1.0.116's left both, and npm's `grok --version` ran the
            // stand-in. On such a machine codeg shows the npm version (`npm
            // list`) but launches the user's unified build, and
            // `grok_native_install` keeps counting that build after an
            // uninstall, as its config never says `"npm"`; both follow the
            // user's own install. A fresh `GROK_HOME` (measured), or one npm
            // or the official installer set up (per the script's rules), gets
            // the 1.0.112 layout: `grok -> grok-1.0.116`, `installer = "npm"`
            // and npm's `grok` linked to `grok-native`.
            //
            // Since 1.0.64 a `[model.<id>]` table without a `context_window`
            // takes the window of another table that sends the same model,
            // where it used to get 200,000; `parsers::grok` reads `config.toml`
            // the same way for a history view's ring (seen live on 1.0.70 and
            // 1.0.77, see
            // `grok_context_window_from_config_toml`), while a live ring reads
            // the window grok reports on the wire.
            //
            // One tool input codeg renders did change after 1.0.41:
            // `run_terminal_command` dropped `background` and `timeout` for
            // `block_until_ms` (how long to wait before backgrounding the
            // command: 30000 by default, 0 at once), so a grok shell card no
            // longer has a timeout to show; 1.0.77 still takes it. A background
            // launch answers with the text "Background task <id> started"
            // (seen live through 1.0.77), which is what codeg's launch matcher
            // (`parseBackgroundLaunch`) reads. Since 1.0.52 a background task's
            // `command` (its poll card title, result and completion snapshot)
            // is the command the model wrote rather than the `/bin/bash -lc
            // '…'` line that runs it; codeg shows it as it arrives.
            //
            // 1.0.40 DID add one thing that reaches codeg, and it needed a fix
            // on our side: it narrates `session/new` progress on the
            // `_x.ai/session/setup` notification, whose first five phases carry
            // `"sessionId": null` because they run before the id exists. The
            // runtime routes on field PRESENCE, and under sacp 11 it then failed
            // to parse the null, which tore the connection down with `Invalid
            // params: "invalid type: null, expected a string"` (#794). The 2.x
            // runtime survives the parse, but nothing would ever claim such a
            // frame and it would sit in the retry queue for the connection's
            // life. `ClaimNullSessionIds` in connection.rs claims
            // those frames before they can be parked, so this bump is safe only
            // together with that guard. 1.0.77 still sends exactly those five
            // (`auth`, `resolve_workspace`, `folder_trust`, `plugin_registry`,
            // `mcp_merge`), also ahead of a `session/new` it then
            // refuses for want of a credential; every later phase, from
            // `persistence_init` on (`agent_build` among them), carries the id.
            // `_x.ai/mcp/servers_updated` has no `sessionId` field at all, and
            // it follows the MCP servers' own startup rather than those phases,
            // so where it lands is a race: on 1.0.62 and 1.0.70 it came either
            // right after `persistence_init` or ahead of the phases (straight
            // after the `initialize` answer), on 1.0.77 most often right after
            // `mcp_merge` (before `persistence_init`), and when no session was
            // being created, after `initialize` or once `session/resume` or
            // `session/load` was sent (those two narrate no phases). codeg does
            // not read it, and a frame without the field is never parked, so
            // where it lands changes nothing.
            distribution: AgentDistribution::Npx {
                version: "1.0.116",
                package: "@xai-official/grok@1.0.116",
                cmd: "grok",
                // Only the ACP subcommand lives here. Grok's ROOT-level launch
                // flags (`--no-auto-update` always, `--permission-mode <value>`
                // only for a mode other than default/acceptEdits) MUST precede
                // this subcommand — `grok agent stdio` itself rejects them
                // (re-verified against 1.0.116: it still only accepts
                // --debug/--debug-file/--leader-socket) — so `build_agent`
                // inserts them ahead of these args rather than appending
                // after. Since 1.0.3 `grok --help` no longer LISTS
                // `--no-auto-update`, but it is still accepted:
                // clap hard-errors on an unknown argument, and
                // `grok --no-auto-update agent stdio` initializes clean. The
                // root `--permission-mode` still parses the six values
                // `GrokSettings::permission_mode` can hold (default/acceptEdits/
                // auto/dontAsk/bypassPermissions/plan), but since 1.0.104 an
                // `agent stdio` launch with `acceptEdits` exits before
                // `initialize`, so codeg never passes that one (see the
                // 1.0.105–1.0.106 note above).
                args: &["agent", "stdio"],
                env: &[],
                // `@xai-official/grok@1.0.116` declares `engines.node: ">=20"`;
                // surface that in preflight so Node 18 isn't silently accepted.
                node_required: Some("20.0.0"),
            },
        },
        AgentType::Cursor => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "Cursor",
            description: "Cursor's coding agent (ACP via cursor-agent acp)",
            // Cursor's CLI ships as a ~230MB directory-tree archive (webpack
            // chunks + bundled Node runtime + ripgrep); the `cursor-agent`
            // entry is a shell script that resolves its own directory and
            // execs the sibling `node`, so the tree must stay intact —
            // `dir_entry` switches the binary cache to whole-tree extraction.
            // codeg deliberately does NOT run Cursor's official install
            // script: it symlinks `~/.local/bin/agent`, which collides with
            // Grok's CLI of the same name (observed overwriting it).
            // URL layout follows the ACP registry's `cursor` entry
            // (downloads.cursor.com/lab/<version>/<os>/<arch>/...); custom
            // versions substitute into the same pattern.
            //
            // 2026.10.14-0f9edde changes the ACP layer, though `initialize` and
            // the unauthenticated `session/new` answer are identical to
            // 2026.10.01-14929f9's. Compared module by module with minified
            // names normalized, three changes reach codeg:
            //
            // * The completion drain at the end of a prompt (now
            //   `background-completion-drain.ts`, formerly
            //   `subagent-completion-drain.ts`) also runs for shells the model
            //   asked to watch (a shell call with an `outputNotification`
            //   pattern), on every client, where it used to run only for a
            //   client that negotiated `subagents`, which codeg never does.
            //   While a watched shell runs, `session/prompt` stays open and
            //   Cursor shows a `watch-<uuid>` tool call (kind `other`, titled
            //   "Watching: <reason>" or "Watching N shells", `rawInput.shells`
            //   listing them) that it completes when the watch ends. When the
            //   shell's output matches, Cursor runs a follow-up turn
            //   (`backgroundTaskCompletionAction`) inside the same request; a
            //   follow-up that fails puts the completion back in the queue and
            //   fails the request. `cursor_acp_retry_compat` gives each
            //   follow-up its own retry policy, as the TUI does.
            // * `newSession`, `loadSession` and `prompt` first check that the
            //   account's effective team is still the one the agent started
            //   with. If it is not, they answer -32603 "Your team has switched
            //   to <team>. Create a new session to continue." and the process
            //   exits with status 0 ten milliseconds later. codeg keeps the
            //   connection over a rejected prompt, then loses it when the agent
            //   exits.
            // * A new `generateVideoToolCall` presents as kind `other`, titled
            //   "Generate Video: <prompt>", with `rawInput._toolName:
            //   "generateVideo"`; codeg shows it as a generic tool card.
            //
            // 2026.10.14-941492e is a second build of that day. Its 19 ACP
            // modules match 0f9edde's in all six archives once build paths, the
            // version string and chunk numbers are normalized, and `initialize`
            // and the unauthenticated `session/new` answer are identical. Its
            // one code change is in the private-worker controller (`cursor-agent
            // worker`), which codeg never runs: `--identity-audience <aud>` asks
            // each claim for a signed identity token and hands it to the spawn
            // hook. Because the two builds share a date, the agent settings page
            // tells them apart by build (`isBehindRecommended`): compared by
            // numbers alone they tie, so an install of 0f9edde would read
            // "Already latest" while connect, which never downloads, kept
            // launching it.
            //
            // 2026.10.16-e3cb207, checked against 941492e in all six archives:
            // `initialize` and the unauthenticated `session/new` answer are
            // identical, and with minified names, build paths and chunk
            // numbers normalized the ACP modules differ in three places.
            // `generateVideoToolCall`'s `rawInput` gains `lastFramePath`, which
            // codeg still shows on the generic card, and the shell executor is
            // now imported from `shell-exec/dist/api`. The third is the ACP
            // SDK's import path, and it marks the larger change: the ACP SDK
            // (still 0.14.1), the MCP SDK and Cursor's own config schemas moved
            // from zod 3.25.76 to zod 4.6.5. Replayed against unauthenticated
            // processes of both builds, every request codeg sends Cursor
            // (`initialize`, `session/new` and `session/load` carrying
            // codeg-mcp, `session/prompt` with each content block kind,
            // `session/set_mode`, `session/set_config_option` with a select
            // value, `session/cancel`) gets the same answer. Only a
            // request that fails validation is reported differently: -32602
            // "Invalid params" with zod's formatted tree, where 941492e
            // answered -32603 with the raw issue list, because the SDK's
            // `ZodError` check now names the class its schemas throw. codeg's
            // requests never take that path. The `cli-config.json` schema still
            // reads `sandbox.mode` and `permissions.allow`/`deny`, the keys the
            // Cursor panel writes, and `mcp.json` stdio entries gain an
            // optional `startupTimeoutSec`.
            //
            // 2026.10.18-ea085cb, checked against e3cb207 in all six archives:
            // `initialize` and the unauthenticated `session/new` answer are
            // identical (`protocolVersion: 1`), the ACP SDK and zod versions are
            // unchanged, and with minified names, build paths and chunk numbers
            // normalized the only ACP module that differs is the tool-call
            // presenter: `generateVideoToolCall`'s `rawInput` gains `keyframes`
            // (image path and timestamp pairs), which codeg still shows on the
            // generic card. The agent protobufs only gain messages and fields
            // (voice calls, video keyframes, a `thinkingNote` interaction update
            // the ACP presenter does not forward), which `parsers::cursor` skips
            // like any field it does not read. Outside the ACP layer, the MCP
            // SDK's local patch now retries OAuth client registration with other
            // redirect URIs (remote servers only), and the shells Cursor runs no
            // longer inherit `AGENT_HOST_DAEMON_*` variables. The
            // `cli-config.json` schema and the `mcp.json` loader and entry schema
            // are unchanged.
            //
            // 2026.10.19-6bbf2c4, checked against ea085cb in all six archives:
            // `initialize` and the unauthenticated `session/new` answer are
            // identical (`protocolVersion: 1`), the bundled package versions are
            // unchanged, and with minified names, build paths and chunk numbers
            // normalized no ACP module differs. Replayed against unauthenticated
            // darwin/arm64 processes of both builds, every request codeg sends
            // Cursor gets the same answer. The code changes are all in the
            // private worker (`cursor-agent worker start` and `worker debug`),
            // which codeg never runs: a worker now sends the team picked with
            // `team switch` as `x-cursor-team-id`, and stops with a message when
            // the bridge refuses it because that team denies the user cloud
            // agents.
            //
            // 2026.10.22-27dcf5f, checked against 6bbf2c4 in all six archives,
            // is a larger build: 242 modules differ once minified names, build
            // paths and chunk numbers are normalized. `initialize` and the
            // unauthenticated `session/new` answer are still identical
            // (`protocolVersion: 1`), and the ACP SDK is still 0.14.1. Seven ACP
            // modules changed, the same seven in every archive, and they now
            // read their inputs through shared type guards; the tool titles and
            // kinds, the `session/update` kinds and the `cursor/*` extension
            // methods are unchanged, an MCP call announced before its arguments
            // is still titled `MCP: tool`, and the `mcpServers` of `session/new`
            // and `session/load` convert to server configs exactly as before. The
            // one new setting: the terminal executor now runs PowerShell with a
            // UTF-8 console and child environment. The MCP SDK no longer ships as
            // its own package (its code is in the MCP executor module), and
            // signed out, `cursor-agent mcp list-tools` sends a stdio server from
            // `~/.cursor/mcp.json` the same `initialize` (protocol 2025-11-25),
            // `notifications/initialized` and `tools/list` on both builds; the
            // `mcp.json` loader and entry schema and the `cli-config.json` schema
            // are unchanged. The `agent.v1` protobufs drop the `pi_*` tools
            // (`ToolCall` fields 61–67) and add `update_tracked_task_tags`,
            // `stop_project_updates` and `start_project_updates` (91, 93, 94); no
            // other `ToolCall` field moved, and `parsers::cursor` names every
            // variant this build declares. The rest (computer use, canvas, WSL
            // support, the private worker) is outside the ACP layer.
            //
            // 2026.11.05-86047df, checked against 27dcf5f, is again a larger
            // build: 713 modules differ on darwin/arm64 once minified names,
            // build paths and chunk numbers are normalized. `initialize` and the
            // unauthenticated `session/new` answer are identical
            // (`protocolVersion: 1`), the ACP SDK is still 0.14.1, and replayed
            // against unauthenticated darwin/arm64 processes of both builds,
            // every request codeg sends Cursor gets the same answer. Four of the
            // 19 ACP modules changed, the same four on darwin/arm64 and
            // linux/x64, and the session, its run options and the tool-call
            // presenter are not among them: the agent's sign-in check moved
            // unchanged into a module of its own, the MCP config loader takes an
            // option that redacts shared payment tokens from its logs, and the
            // error of a session MCP server that fails to load is redacted the
            // same way. The
            // MCP SDK ships as its own package again (1.25.1), and signed out,
            // `cursor-agent mcp list` and `mcp list-tools` start the same
            // `~/.cursor/mcp.json` stdio servers, in the entry's `cwd` and with
            // its `env`, list the same tools and reject the same malformed
            // files as 27dcf5f; the MCP `initialize` they send now also offers
            // the MCP Apps UI extension (`io.modelcontextprotocol/ui`). The
            // `agent.v1` `ToolCall` message adds `manage_access` (95) and
            // `execute` (1000, a call that runs model-written code); no other
            // `ToolCall` field moved, and `parsers::cursor` names both. Every
            // launch, `acp` included, now first reconciles a switch that makes
            // the `agent` command run Grok's agent host instead of the Cursor
            // CLI; with no switch made, a launch writes the same files into a
            // fresh home as 27dcf5f's. The rest (the private worker, computer
            // use, canvas, the updater and installers) is outside the ACP
            // layer.
            //
            // 2026.11.11-b912975, checked against 86047df in all six archives:
            // `initialize` and the unauthenticated `session/new` answer are
            // identical (`protocolVersion: 1`), the ACP SDK (0.14.1), the MCP
            // SDK (1.25.1) and zod (4.6.7) are unchanged, and replayed against
            // unauthenticated darwin/arm64 processes of both builds, every
            // request codeg sends Cursor gets the same answer. With minified
            // names, build paths and chunk numbers normalized, 85 modules
            // differ on darwin/arm64, and of the 19 ACP modules only the
            // launcher does: it now feeds Cursor's own telemetry. The session,
            // its run options, the tool-call presenter and every string the ACP
            // layer sends are unchanged. Stdio MCP servers now start with
            // Cursor's `TMPDIR` (the entry's `env` still wins) and
            // `NODE_DISABLE_COMPILE_CACHE=1`. Apart from that, signed out,
            // `cursor-agent mcp list` and `mcp list-tools` start the same
            // `~/.cursor/mcp.json` servers, in the entry's `cwd` and with its
            // `env`, list the same tools and reject the same malformed files,
            // and the `mcp.json` and `cli-config.json` schemas are unchanged.
            // The `agent.v1` `ToolCall` message is unchanged, so
            // `parsers::cursor` still names every variant, and a launch writes
            // the same files into a fresh home. The rest (proxy-error wording,
            // stall detection across sleep, MCP OAuth for remote servers, the
            // Grok agent-host switch and a gated import of Grok sessions in the
            // TUI) is outside the ACP layer.
            //
            // 2026.11.13-eacade1, checked against b912975: `initialize`, the
            // unauthenticated `session/new`, `session/list` and `session/load`
            // answers, the unknown-method error and the files a launch writes
            // into a fresh home are byte-identical, replayed against
            // unauthenticated darwin/x64 processes of both builds. The ACP SDK
            // (0.14.1), the MCP SDK (1.25.1), zod (4.6.7) and the bundled Node
            // (26.12.1) are unchanged. With minified names, build paths and
            // chunk numbers normalized, about 150 modules differ on darwin/x64
            // and linux/x64, most of them because several workspace packages
            // (`agent-exec`, `agent-kv`, `agent-client`, `hooks`,
            // `cursor-plugins`) are now bundled file by file rather than
            // through their `index.js`. Of the 19 ACP modules, the session,
            // its store and its resources change only for that, plus a
            // statsig-gated encoding telemetry option handed to the local
            // executor; the run options, the tool-call presenter and every
            // string the ACP layer sends are unchanged. Signed out,
            // `cursor-agent mcp list` and `mcp list-tools` start the same
            // `~/.cursor/mcp.json` stdio server, in the entry's `cwd` and with
            // its `env` (and `TMPDIR`, `NODE_DISABLE_COMPILE_CACHE=1`), send
            // the same MCP `initialize`, list the same tools and reject the
            // same malformed file as b912975. The `agent.v1` `ToolCall` message
            // is unchanged, so `parsers::cursor` still names every variant, and
            // the store's `blobs` / `meta` tables are the same; the `agent.v1`
            // protobufs only append fields (a turn's and a sent message's
            // `thread_id`, thread summaries and replies on the conversation
            // state, `narration` on a thinking message, two exec flags), none
            // of which the parser reads. Not measured: a signed-in turn, so no
            // store.db this build wrote was parsed. The rest (threads and
            // voice calls in the protobufs, plugin marketplaces, the Grok
            // agent-host switch, the worker, the sandbox's `cd` fallback,
            // computer use) is outside the ACP layer.
            //
            // 2026.11.22-e9042b2, checked against eacade1 in all six archives:
            // `initialize` and the unauthenticated `session/new`,
            // `session/list` and `session/load` answers are identical
            // (`protocolVersion: 1`), the ACP SDK (0.14.1), the MCP SDK
            // (1.25.1), zod (4.6.7) and the bundled Node (26.12.1) are
            // unchanged, and replayed against unauthenticated darwin/arm64
            // processes of both builds, every request codeg sends Cursor gets
            // the same answer. Four of the 19 ACP modules changed, the same
            // four on darwin/arm64, darwin/x64, linux/x64 and windows/x64; the
            // run options, the tool-call presenter and the config store are
            // not among them. A `resource_link` to a file in a credential store
            // is no longer inlined into the prompt, ACP `authenticate` (which
            // codeg never sends Cursor) now signs in with a key-bound login,
            // session MCP errors are always redacted, and team admins can cap
            // MCP tools. Signed out, `cursor-agent mcp list` and
            // `mcp list-tools` start the same `~/.cursor/mcp.json` stdio
            // servers, in the entry's `cwd` and with its `env`, send the same
            // MCP `initialize`, list the same tools and reject the same
            // malformed files; the `mcp.json` stdio entry and the
            // `cli-config.json` schema are unchanged (a remote entry's OAuth
            // gains `redirectUris`). `cursor-agent status --format json` and
            // `models` answer the same signed out. The `agent.v1` `ToolCall`
            // message is unchanged, so `parsers::cursor` still names every
            // variant, the store's `blobs` / `meta` tables are the same, and
            // the protobufs it reads only gain fields (`turns_cleared` and
            // `project_prompt_turn_count` on the conversation state,
            // `unfolded_step_indices` on a turn), none of which the parser
            // reads; a launch writes the same files into a fresh home. Not
            // measured: a signed-in turn. The rest (plugin marketplace
            // content, the Grok-bot worker, a process memory guard, the
            // installer and updater) is outside the ACP layer.
            //
            // 2026.11.30-6facbbb, checked against e9042b2 in all six archives:
            // `initialize` and the unauthenticated `session/new`,
            // `session/list` and `session/load` answers are identical
            // (`protocolVersion: 1`), the ACP SDK (0.14.1), the MCP SDK
            // (1.25.1) and zod (4.6.7) are unchanged, the bundled Node moves
            // from 26.12.1 to 26.13.1, and replayed against unauthenticated
            // darwin/arm64 processes of both builds, every request codeg sends
            // Cursor gets the same answer. Six of the 19 ACP modules changed,
            // the same six in all six archives, and one was added; the session,
            // its run options, the tool-call presenter and the config store are
            // not among them. The `cursor/ask_question` and
            // `cursor/create_plan` handlers moved their "method not supported"
            // test, unchanged, into the new module, the sign-in check can
            // refresh a key-bound login, team admins' MCP tool limits are
            // always enforced, and the API key is now read from
            // `GROK_BUILD_API_KEY` ahead of `CURSOR_API_KEY`: a launch with
            // only `GROK_BUILD_API_KEY` set tries an API-key sign-in where
            // e9042b2 answered "Authentication required", so codeg blanks an
            // inherited one (`apply_cursor_env_policy`). Signed out,
            // `cursor-agent mcp list` and `mcp list-tools` start the same
            // `~/.cursor/mcp.json` stdio servers, in the entry's `cwd` and with
            // its `env`, send the same MCP `initialize`, list the same tools
            // and reject the same malformed files, and the `mcp.json` and
            // `cli-config.json` schemas are unchanged. `cursor-agent status
            // --format json` and `models` answer the same signed out. The
            // `agent.v1` `ToolCall` message is unchanged, so `parsers::cursor`
            // still names every variant, the store's `blobs` / `meta` tables
            // are the same, and `UserMessage` only gains
            // `system_written_kickoff` (40), which the parser does not read; a
            // launch writes the same files into a fresh home. Not measured: a
            // signed-in turn. The rest (Grok Bot and worker commands, the
            // agent-host switch, canvas, computer use, the installer and
            // updater) is outside the ACP layer.
            //
            // 2026.12.02-5c6ebdc, checked against 6facbbb in all six archives:
            // `initialize` and the unauthenticated `session/new`,
            // `session/list` and `session/load` answers are identical
            // (`protocolVersion: 1`), the ACP SDK (0.14.1), the MCP SDK
            // (1.25.1, only its local patch rebuilt), zod (4.6.7) and the
            // bundled Node (26.13.1) are unchanged, and replayed against
            // unauthenticated darwin/arm64 processes of both builds, every
            // request codeg sends Cursor gets the same answer. Of the 20 ACP
            // modules only the launcher changed, the same one in all six
            // archives: its launch event now reports whether stderr is a
            // terminal. The session, its run options, the tool-call presenter,
            // the config store and the `cursor/*` methods are unchanged. The
            // API key is still read from `GROK_BUILD_API_KEY` ahead of
            // `CURSOR_API_KEY` (a launch with only either one set tries the
            // same API-key sign-in on both builds), though no other setting
            // reads a `GROK_BUILD_` name any more; the scrub in
            // `apply_cursor_env_policy` stays. Signed out, `cursor-agent mcp
            // list` and `mcp list-tools` start the same `~/.cursor/mcp.json`
            // stdio servers, in the entry's `cwd` and with its `env`, send the
            // same MCP `initialize`, list the same tools and reject the same
            // malformed files, and the `mcp.json` and `cli-config.json`
            // schemas are unchanged. `cursor-agent status --format json`,
            // `models` and `--help` answer the same signed out. The `agent.v1`
            // `ToolCall` message is unchanged, so `parsers::cursor` still
            // names every variant, the store's tables are the same, and of
            // the protobufs it reads none changed (`ThinkingNoteUpdate` gains
            // `worker_id` and `clear`, which the ACP presenter does not
            // forward); a launch writes the same files into a fresh home. Not
            // measured: a signed-in turn. The rest (Grok Bot and worker
            // commands, the agent-host switch, admin MCP policy, canvas,
            // session conversion telemetry, the updater) is outside the ACP
            // layer.
            //
            // 2026.12.04-3564be9, checked against 5c6ebdc in all six archives:
            // `initialize` and the unauthenticated `session/new`,
            // `session/list` and `session/load` answers are identical
            // (`protocolVersion: 1`), the ACP SDK (0.14.1), the MCP SDK
            // (1.25.1), zod (4.6.7) and the bundled Node (26.13.1) are
            // unchanged, and replayed against unauthenticated darwin/arm64
            // processes of both builds, every request codeg sends Cursor gets
            // the same answer. Of the 20 ACP modules only the shared services
            // changed, the same one in all six archives: requests now also
            // carry `x-cursor-client-app: sdk` and `x-cursor-app-domain:
            // agent`. The session, its run options, the tool-call presenter,
            // the config store and the `cursor/*` methods are unchanged. A
            // launch with only `GROK_BUILD_API_KEY` or `CURSOR_API_KEY` set
            // tries the same API-key sign-in on both builds, so the scrub in
            // `apply_cursor_env_policy` stays; the new `CURSOR_TOKEN_COMMAND`
            // and `CURSOR_REFRESH_TOKEN` sign-ins are not tried by `acp` (a
            // launch with either set answers `session/new` the same, and the
            // token command never runs). The `mcp.json` entry schema gains
            // `executionTarget` (`"box"` or `"desktop"`, both transports),
            // which this CLI validates but never reads, and a remote entry
            // may now carry `startupTimeoutSec`; a bad `executionTarget`, or
            // `null`, fails the whole file, where 5c6ebdc dropped the key
            // (see the Cursor section of `commands::mcp`). Otherwise, signed
            // out, `cursor-agent mcp list` and `mcp list-tools` start the
            // same `~/.cursor/mcp.json` stdio servers, in the entry's `cwd`
            // and with its `env`, send the same MCP `initialize`, list the
            // same tools and reject the same malformed files. The
            // `cli-config.json` schema only gains an optional `tokenCommand`,
            // and `cursor-agent status --format json`, `models` and `--help`
            // answer the same signed out. The `agent.v1` `ToolCall` message
            // is unchanged, so `parsers::cursor` still names every variant,
            // the store's tables are the same, and none of the protobufs it
            // reads changed; a launch writes the same files into a fresh
            // home. Not measured: a signed-in turn. The rest (proxy and CA
            // handling for Cursor's own requests, trusted-issuer and
            // refresh-token sign-in, Grok Bot and worker commands, the
            // agent-host switch, admin MCP policy, plugin installs, the
            // updater) is outside the ACP layer.
            //
            // 2026.12.10-bbb5732, checked against 3564be9 in all six archives:
            // `initialize` and the unauthenticated `session/new`,
            // `session/list` and `session/load` answers are identical
            // (`protocolVersion: 1`), the ACP SDK (0.14.1), the MCP SDK
            // (1.25.1, only its local patch rebuilt) and zod (4.6.7) are
            // unchanged, the bundled Node moves from 26.13.1 to 26.15.0, and
            // replayed against unauthenticated darwin/arm64 processes of both
            // builds, every request codeg sends Cursor gets the same answer.
            // Of the 20 ACP modules three changed, the same three in all six
            // archives: the session, the tool-call presenter and the agent.
            // The session and the presenter now cut a prompt resource over
            // 20,000 characters and a Generate Image or Video title without
            // splitting a surrogate pair; the session's run options and the
            // run closure the completion drain reuses are unchanged but for
            // local names. The agent keeps the last model list it fetched
            // and answers with it when a refetch fails, where 3564be9
            // answered with none; it also offers variantless gateway models,
            // but only in the `variants` model picker, and codeg asks for the
            // parameterized one. Its `authenticate` (which codeg never sends
            // Cursor) no longer logs the login URL's query. The config store
            // and the `cursor/*` methods are unchanged. A launch with only
            // `GROK_BUILD_API_KEY` or `CURSOR_API_KEY` set tries the same
            // API-key sign-in on both builds, so the scrub in
            // `apply_cursor_env_policy` stays, and `CURSOR_TOKEN_COMMAND` and
            // `CURSOR_REFRESH_TOKEN` are still not tried by `acp`. Signed
            // out, `cursor-agent mcp list` and `mcp list-tools` start the
            // same `~/.cursor/mcp.json` stdio servers, in the entry's `cwd`
            // and with its `env`, send the same MCP `initialize`, list the
            // same tools and reject the same malformed files, and the
            // `mcp.json` and `cli-config.json` schemas are unchanged. The
            // CLI's MCP loader now always keeps one of several streamable
            // HTTP servers that share a URL, where a feature gate decided
            // before; signed out, `mcp list` still lists two such
            // `~/.cursor/mcp.json` entries on both builds. `cursor-agent
            // status --format json`, `models` and `--help` answer the same
            // signed out. The `agent.v1` `ToolCall` message is unchanged, so
            // `parsers::cursor` still names every variant, the store's
            // `blobs` / `meta` tables are the same, and the protobufs it
            // reads only gain fields (`reaction_only_emoji` on a turn,
            // `reaction_only_turn_indices` and `turns_cleared_count` on the
            // conversation state, `voice_call_id`, `sent_by_grok_bot` and
            // `dedupe_key` on `UserMessage`), none of which the parser reads;
            // a launch writes the same files into a fresh home. Not measured:
            // a signed-in turn. The rest (Grok Bot and worker commands, the
            // agent-host switch's hand-off to Grok, the updater, computer
            // use, canvas, the agent store's sync, MCP OAuth providers) is
            // outside the ACP layer.
            //
            // 2026.12.14-b001b4d, checked against bbb5732 in all six archives:
            // `initialize` and the unauthenticated `session/new`,
            // `session/list` and `session/load` answers are identical
            // (`protocolVersion: 1`), the ACP SDK (0.14.1), the MCP SDK
            // (1.25.1), zod (4.6.7) and each archive's bundled Node (26.15.0
            // on darwin, 24.24.0 on linux and windows) are unchanged, and
            // replayed against unauthenticated darwin/arm64 processes of both
            // builds, every request codeg sends Cursor gets the same answer.
            // Of the 20 ACP modules three changed, the same three in all six
            // archives (the agent, the session and the session resources),
            // and four are new: three moved out of the session resources
            // unchanged (the decision provider, the session MCP loader, the
            // subagent publisher), and the fourth is a workspace trust gate
            // the agent now calls. That gate is what reaches codeg: signed
            // in, `session/new` and `session/load` refuse a folder Cursor
            // does not trust, with -32600 "Invalid request: Workspace Trust
            // Required: <path> is not trusted. Run 'agent' in this folder
            // interactively to decide, or start the ACP server with --trust,
            // --yolo, or -f if you trust it." and the path in
            // `data.workspacePath`. A folder is trusted when it, or a parent
            // other than the home folder, carries Cursor's trust marker
            // (`~/.cursor/projects/<slug>/.workspace-trusted`, written by the
            // CLI's interactive prompt or by `--trust`), or when the process
            // was started with `--trust`, `--force` or `--yolo` and the
            // session's real path lies inside the folder it was started in.
            // codeg starts Cursor in the session's folder and passes
            // `--force` only for Run Everything, so in Ask mode a folder
            // nobody has trusted from a terminal no longer opens; bbb5732
            // never checked. (Measured by loading this build's own trust
            // module under its bundled Node with an isolated home: an
            // untrusted folder, a sibling of a trusted one and a missing one
            // are refused; a trusted launch folder, its subfolders and a
            // marked folder pass.) `acp` also reads a project's
            // `.cursor/cli.json` only from a trusted folder now, and the
            // session resources work in the real path of `cwd`. The session's
            // run options and the run closure the completion drain reuses
            // are unchanged but for local names, and its only other change is
            // how it builds the session-naming request. The tool-call
            // presenter, the config store and the `cursor/*` methods are
            // unchanged. A launch with only `GROK_BUILD_API_KEY` or
            // `CURSOR_API_KEY` set tries the same API-key sign-in on both
            // builds, so the scrub in `apply_cursor_env_policy` stays, and
            // `CURSOR_TOKEN_COMMAND` and `CURSOR_REFRESH_TOKEN` are still not
            // tried by `acp`. Signed out, `cursor-agent mcp list` and `mcp
            // list-tools` start the same `~/.cursor/mcp.json` stdio servers,
            // in the entry's `cwd` and with its `env`, send the same MCP
            // `initialize`, list the same tools and reject the same malformed
            // files, and the `mcp.json` and `cli-config.json` schemas are
            // unchanged. `cursor-agent status --format json`, `models` and
            // `--help` answer the same signed out. The `agent.v1` `ToolCall`
            // message is unchanged, so `parsers::cursor` still names every
            // variant, the store's `blobs` / `meta` tables are the same, and
            // of the protobufs it reads only the turn gains a field
            // (`send_message_and_dispatch_steps_recorded`, 21), which the
            // parser does not read; a launch writes the same files into a
            // fresh home. Not measured: a signed-in turn. The rest (Grok Bot
            // and worker commands, computer use, canvas, the agent store's
            // sync, the undici and ws updates, MCP transport internals) is
            // outside the ACP layer.
            // codeg never trusts a folder on the user's behalf and does not
            // pass `--trust`: a refused open ends as the coded error
            // `cursor_workspace_trust_required` (no session-load banner, no
            // `session/new` fallback), whose notification offers to trust the
            // folder, which writes the marker Cursor's interactive prompt
            // writes (`acp::cursor_workspace_trust`) and reconnects.
            //
            // 2026.12.15-99da7c2, checked against b001b4d in all six archives:
            // `initialize` and the unauthenticated `session/new`,
            // `session/list` and `session/load` answers are identical
            // (`protocolVersion: 1`), the ACP SDK (0.14.1), the MCP SDK
            // (1.25.1, only its local patch rebuilt), zod (4.6.7) and each
            // archive's bundled Node (26.15.0 on darwin, 24.24.0 on linux and
            // windows) are unchanged, and replayed against unauthenticated
            // darwin/arm64 processes of both builds, every request codeg sends
            // Cursor gets the same answer. Of the 24 ACP modules three changed,
            // the same three in all six archives. The session only renames a
            // local. The agent builds its "Authentication required" refusal in
            // one place now, and when a hardware-bound login key cannot be
            // loaded its `data.message` says so instead; the code is still
            // -32000, which is what codeg classifies (`agent_auth_required`).
            // The decision provider no longer offers "Allow always" for an MCP
            // tool its team's connector settings govern, and such a tool now
            // asks even under Run Everything; codeg shows the options offered.
            // The workspace trust gate, the session resources, the tool-call
            // presenter, the config store and the `cursor/*` methods are
            // unchanged: loaded under its bundled Node with an isolated home,
            // this build's trust module refuses and admits the same folders as
            // b001b4d's, with the same -32600 text and `data.workspacePath`,
            // and reads the same `<projects>/<slug>/.workspace-trusted` marker.
            // A login now creates a hardware-bound key (Secure Enclave, TPM or
            // the OS key store, through a native addon new in each archive)
            // where one is available. The new `--api-key-file` /
            // `CURSOR_API_KEY_FILE` is not read by `acp` (a launch with only it
            // set answers `session/new` like one with nothing set), so
            // `apply_cursor_env_policy` needs no new name; a launch with only
            // `GROK_BUILD_API_KEY` or `CURSOR_API_KEY` set tries the same
            // API-key sign-in on both builds, and `CURSOR_TOKEN_COMMAND` and
            // `CURSOR_REFRESH_TOKEN` are still not tried by `acp`. Signed out,
            // `cursor-agent mcp list` and `mcp list-tools` start the same
            // `~/.cursor/mcp.json` stdio servers, in the entry's `cwd` and with
            // its `env`, send the same MCP `initialize`, list the same tools
            // and reject the same malformed files, but for three keys the entry
            // schema gains: `envSecretKeys` (stdio), `headerSecretKeys` and
            // `connectFrom: "worker"` (remote), which this CLI validates but
            // never reads, so a bad value of one fails the whole file where
            // b001b4d dropped the key (see the Cursor section of
            // `commands::mcp`). The `cli-config.json` schema is unchanged, and
            // `cursor-agent status --format json` answers the same signed out
            // (`models` and `--help` now also name the key file). The
            // `agent.v1` `ToolCall` message adds `send_feedback` (1004), which
            // `parsers::cursor` names; the store's `blobs` / `meta` tables are
            // the same, and of the other protobufs it reads only the
            // conversation state (59, 60) and `UserMessage` (1000–1004) gain
            // fields, none of which the parser reads; a launch writes the same
            // files into a fresh home. Not measured: a signed-in turn, or a
            // hardware-bound login. The rest (hardware-key sign-in, team MCP
            // connector policy, Grok Bot and worker commands, canvas, the agent
            // store's sync, shiki 4.6.0) is outside the ACP layer.
            //
            // Every pin still has to be triaged in `cursor_acp_retry_compat`.
            distribution: AgentDistribution::Binary {
                version: "2026.12.15-99da7c2",
                cmd: "cursor-agent",
                args: &["acp"],
                env: &[],
                platforms: &[
                    PlatformBinary {
                        platform: "darwin-aarch64",
                        url: "https://downloads.cursor.com/lab/2026.12.15-99da7c2/darwin/arm64/agent-cli-package.tar.gz",
                        sha256: None,
                    },
                    PlatformBinary {
                        platform: "darwin-x86_64",
                        url: "https://downloads.cursor.com/lab/2026.12.15-99da7c2/darwin/x64/agent-cli-package.tar.gz",
                        sha256: None,
                    },
                    PlatformBinary {
                        platform: "linux-aarch64",
                        url: "https://downloads.cursor.com/lab/2026.12.15-99da7c2/linux/arm64/agent-cli-package.tar.gz",
                        sha256: None,
                    },
                    PlatformBinary {
                        platform: "linux-x86_64",
                        url: "https://downloads.cursor.com/lab/2026.12.15-99da7c2/linux/x64/agent-cli-package.tar.gz",
                        sha256: None,
                    },
                    PlatformBinary {
                        platform: "windows-aarch64",
                        url: "https://downloads.cursor.com/lab/2026.12.15-99da7c2/windows/arm64/agent-cli-package.zip",
                        sha256: None,
                    },
                    PlatformBinary {
                        platform: "windows-x86_64",
                        url: "https://downloads.cursor.com/lab/2026.12.15-99da7c2/windows/x64/agent-cli-package.zip",
                        sha256: None,
                    },
                ],
                dir_entry: Some(BinaryDirEntry {
                    unix: "dist-package/cursor-agent",
                    windows: "dist-package/cursor-agent.cmd",
                    // Cursor's tree ships a bundled `node` the entry shim
                    // execs, but the shim resolves it at RUN time and the
                    // package layout is upstream's to change, so it is
                    // chmod'd opportunistically rather than required here.
                    required_siblings: PlatformFiles::NONE,
                }),
            },
        },
        AgentType::ZCode => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "ZCode",
            description: "Official ZCode runtime via the community ACP bridge",
            // Validated end to end on Windows with ZCode CLI 0.16.9 and bridge
            // 0.69.2. The bridge requires an existing official ZCode
            // installation; zcode::resolve_runtime supplies explicit Node/CLI
            // paths. Codeg owns history through its ACP transcript in this
            // phase.
            //
            // Bridge 0.72.0 keeps everything codeg's launch and session handling
            // rely on: `dist/cli.js`, the runtime selection (Bun re-exec unless
            // `ZCODE_ACP_RUNTIME=node`) and the backend resolver are
            // byte-identical to 0.69.2's, and `initialize` answers the same
            // apart from the version. The mode gate still works as codeg drives
            // it (`set_mode`, then `set_config_option("mode")` echoing the
            // mode), and fork, attachments and MCP forwarding are unchanged.
            // Since 0.69.3 a new session's placeholder reports the configured
            // initial mode (the bridge config's `session.mode`, then
            // `ZCODE_ACP_MODE`, else `yolo`) where it reported `yolo`
            // regardless; codeg's gate confirms its own choice either way.
            // 0.72.0 adds `usage` and `turnMs` to the `_zcode/turnState`
            // notification that ends a turn; codeg records these as per-turn
            // metadata without adding context-occupancy usage updates. The
            // rest (quota cards, CLIProxy, sandbox pacing when a workspace arms
            // the sandbox) is opt-in and outside what codeg drives.
            //
            // Bridge 0.75.0, after 0.73.0 and 0.74.0, still ships `dist/cli.js`,
            // the runtime selection, the backend resolver and the backend client
            // byte for byte as 0.72.0 did, and `initialize` answers the same
            // apart from the version, with `protocolVersion: 1`. Against a
            // stand-in backend given codeg's env and capabilities, `session/new`
            // (with and without `ZCODE_ACP_MODE`), the mode gate and stdio MCP
            // forwarding produce the same client and backend frames as 0.72.0's.
            // Since 0.73.0 the bridge writes the disabled
            // `.zcode/acp/sandbox.json` template into a workspace only while the
            // sandbox is armed globally (`sandbox.enabled` in the bridge's user
            // config, or `ZCODE_ACP_SANDBOX=1`), so a bridge codeg starts no
            // longer creates it unless the user arms the sandbox (since 0.87.0
            // no workspace file is written at all; see below). 0.75.0 adds a
            // `messageId` to the tool calls it replays from history. codeg
            // reconnects through `session/resume`, which replays nothing, and its
            // `session/load` fallback records a replay only for a session codeg
            // has no transcript of, as typed updates whose tool calls carry no
            // `messageId` field. The remaining changes (the remote hub, an
            // Opencode Go quota source read from `OPENCODE_GO_API_KEY`, a
            // CLIProxy User-Agent) are outside what codeg drives.
            //
            // Bridge 0.76.2, after 0.76.0 and 0.76.1, differs from 0.75.0 on the
            // stdio path codeg launches by two lines. `package.json` changes only
            // its version (the dependency tree resolves the same), `initialize`
            // answers the same apart from the version (`protocolVersion: 1`),
            // and against the stand-in backend `session/new`, the mode gate (the
            // plan mirror still needs `set_mode` first) and stdio MCP forwarding
            // produce the same client and backend frames as 0.75.0's. The two
            // lines are 0.76.1's: the `_zcode/turnState` report that opens a
            // prompt and the ones that close each of its rounds no longer name a
            // target, so they reach every attached client. Over stdio the
            // recipients stay the same, because the only `session/prompt`
            // handler already passed the client registry's broadcast proxy as
            // that target, and an untargeted report goes through the same proxy.
            // codeg therefore still gets each start and end once under each
            // name, with the `usage` and `turnMs` on the end that `zcode_turn`
            // sums. The rest (a settings API that edits provider endpoints and
            // probes model connectivity, the hub's Desktop Presence tier and
            // heartbeat) runs only in the separate hub process or in the remote
            // endpoint, which codeg's launch turns off with `ZCODE_ACP_REMOTE=0`
            // unless the user's own bridge config turns it back on.
            //
            // Bridge 0.76.3 changes what one backend request carries, and the
            // client side not at all. `package.json` changes only its version,
            // and against the stand-in backend `initialize` (`protocolVersion:
            // 1`), `session/new`, the mode gate (the plan mirror still needs
            // `set_mode` first) and stdio MCP forwarding give the client the same
            // frames as 0.76.2. The backend's `session/create`
            // and `session/resume` now carry the bridge's tool denylist as
            // `toolDenylist`: by the bridge's account the backend's `app-server`
            // parses the `--disallowed-tools` flag it was launched with but never
            // applies it, and upstream ZCode's `session/create` turns the key into
            // the session's tool disallow list. codeg sets neither
            // `ZCODE_DISALLOWED_TOOLS` nor `ZCODE_ENABLE_AUTOMATION_TOOLS`, so the
            // list is the bridge's default, `CronCreate`, `CronList`, `CronUpdate`
            // and `CronDelete`, and a ZCode session codeg starts no longer offers
            // the model those four tools. A backend too old for the key gets the
            // request again without it, and the bridge warns once on stderr. The
            // other change keeps the remote endpoint from advertising a
            // conversation again after a remote close.
            //
            // Bridge 0.78.0, after 0.77.0, changes `package.json` only in its
            // version, and against the stand-in backend `initialize`
            // (`protocolVersion: 1`), `session/new`, the mode gate (the plan
            // mirror still needs `set_mode` first) and stdio MCP forwarding give
            // the client and the backend the same frames as 0.76.3, apart from
            // the auth method's description. The bridge now answers
            // `authenticate` as a readiness check: `{}` when it finds a ZCode
            // credential, else -32000 saying how to get one. codeg never sends
            // it to ZCode. Two credential sources are new. A Coding Plan key the
            // desktop app saved through "Use API key" (`provider_config.json`)
            // now entitles that plan's models and supplies their request key.
            // The new `zcode-acp setup` terminal command saves an individual
            // Coding Plan key in `~/.zcode/v2/acp-accounts.json`, which
            // overrides the desktop's key and enablement for that plan in
            // memory. A `session/load` whose `_meta.zcode.intent` is `"auto"` no
            // longer re-advertises a remotely closed conversation; codeg sends
            // no intent, which keeps the old behaviour. A replayed tool call
            // keeps its `messageId` only when its message also carries text, and
            // codeg records a replay without that field. The rest (the hub's
            // close tombstones, an orderly exit after a remote close) runs only
            // in the separate hub process or in the remote endpoint.
            //
            // Bridge 0.79.1, after 0.79.0, changes `package.json` only in its
            // version, and against the stand-in backend `initialize`
            // (`protocolVersion: 1`), `session/new`, the mode gate (the plan
            // mirror still needs `set_mode` first), stdio MCP forwarding,
            // `session/fork`, `authenticate` and a completed prompt give the
            // client and the backend the same frames as 0.78.0, apart from the
            // version and each turn's `turnMs`. What moved is how a failed turn
            // ends. A `turn.failed` whose cause is `model_request_failed`,
            // `invalid_model_request` or `provider_not_configured` is now resent
            // even when the backend marks it non-retryable, where 0.78.0
            // rejected the prompt at once with -32603 "ZCode turn failed: …".
            // And once the bridge has sent a prompt six times over about 15
            // seconds, with a "[Network error, retrying (n/5)…]" text before
            // each of the five resends, it answers `end_turn` after a "[Request
            // failed: …. The session is still usable — please resend.]" text,
            // where 0.78.0 rejected the prompt with -32603. A
            // failure the bridge does not retry, such as an exceeded context
            // window, still rejects the prompt at once. codeg treats neither
            // ending specially: the error or the text shows in the turn. The
            // rest runs only in the remote endpoint or the hub: a remote close
            // (or, from 0.79.1, the hub's shutdown route) now records the
            // conversation in `~/.zcode/v2/acp-closed-sessions.json`, which only
            // a `session/load` whose `_meta.zcode.intent` is `"auto"` consults,
            // and codeg sends no intent.
            //
            // Bridge 0.80.1, after 0.80.0, changes `package.json` only in its
            // version, and against the stand-in backend `initialize`
            // (`protocolVersion: 1`), `session/new`, the mode gate (the plan
            // mirror still needs `set_mode` first), stdio MCP forwarding,
            // `session/fork`, `authenticate` and completed, retried and failed
            // prompts give the client and the backend the same frames as 0.79.1,
            // apart from the version, each turn's `turnMs` and the command
            // list. 0.80.0 makes the `session/load` replay valid ACP: a replayed
            // tool call keeps the stored call id as its `toolCallId`, its status
            // is an ACP one (`in_progress` and `failed` where 0.79.1 sent
            // `running` and `error`), a failed call carries its error text, and
            // the ids the store lacks are derived from message and part
            // positions instead of drawn at random, so a second replay repeats
            // them.
            // 0.80.1 adds a `/rename <title>` command the bridge answers itself:
            // it renames the backend session and sends a `session_info_update`
            // with the title and a "✓ session renamed to …" reply, without
            // usage. codeg takes that title like any the agent sends
            // (`acp::session_title`), so the conversation is renamed unless its
            // title was set in codeg. The bridge also adopts only the first
            // title the backend generates, and its session list shows renamed
            // titles.
            //
            // Bridge 0.82.0, after 0.81.0, changes `package.json` only in its
            // version, and against the stand-in backend `session/new`, the mode
            // gate (the plan mirror still needs `set_mode` first), stdio MCP
            // forwarding, `session/fork`, `session/load`, `/rename`,
            // `authenticate` and completed, retried and failed prompts give the
            // client the same frames as 0.80.1, apart from the version, each
            // turn's `turnMs` and random message ids. `initialize` (still
            // `protocolVersion: 1`) now also advertises `_meta.steering`
            // (`supported: true`, timings `now` and `next`) for a new
            // `_session/steering` request that injects text into the running
            // turn. codeg has no steering floor for ZCode
            // (`steering_prompt_required_min_version`), so it keeps its own
            // feedback channel and never sends that request; by the bridge's own
            // account the request still starts a turn of its own
            // (`startedNewTurn`) when the running one ends just before the
            // backend takes it. The bridge's default tool denylist adds
            // `CronPauseSelf`: the backend's `session/create` and
            // `session/resume` now carry `CronCreate`, `CronList`, `CronUpdate`,
            // `CronDelete` and `CronPauseSelf`. When the backend reports
            // `turn.steerDrained` (an input steered into a running turn, which
            // the backend stores as a user message), the bridge now sends each
            // drained text as a `user_message_chunk` to every client that has not
            // steered in that session itself, during a turn and also after the
            // turn ended or was stopped. Read in the backend's source, a session
            // codeg starts gets such input only if the user opts in: codeg sends
            // no steering, the bridge answers a plan approval only with approve
            // or decline, the backend's session mailbox stays off unless
            // `ZCODE_MESSAGE_ENABLED` is set, and another client could steer only
            // through the remote endpoint codeg's launch turns off. codeg records
            // such a chunk, so once the turn has output it would show in the
            // reopened history as a user message, as in ZCode's own transcript,
            // though not live.
            // Before reusing a session whose residency stamp is more than five
            // minutes old, the bridge now asks the backend
            // `session/lifecycle/getState`: `ready` skips the reload, a backend
            // without the method keeps the old reload, and a session the backend
            // no longer has fails the prompt at once with the same "no longer
            // exists in the backend" error the failed reload gave. The rest
            // (background-notification text keyed by the backend's message ids,
            // a device id on the app-update request, which only the remote
            // endpoint sends) changes nothing codeg reads.
            //
            // Bridge 0.82.1 changes `package.json` only in its version, and
            // against the stand-in backend `initialize` (`protocolVersion: 1`),
            // `session/new`, the mode gate (the plan mirror still needs
            // `set_mode` first), stdio MCP forwarding, `session/fork`,
            // `session/load`, `/rename`, `authenticate` and completed, retried
            // and failed prompts give the client and the backend the same
            // frames as 0.82.0, apart from each turn's `turnMs` and random ids.
            // What is new serves the ZCode desktop app from 3.15 on, which keeps
            // no Coding Plan key on disk after an OAuth sign-in. Read in the
            // source: when no `config.json` provider is usable, the model list
            // now offers the individual Coding Plan models that sign-in
            // entitles before it falls back to the fresh-install default, and
            // the bridge answers the backend's request for provider headers by
            // trading the desktop's login token for a short-lived project token
            // at api.z.ai or bigmodel.cn, kept in memory only. A key from any
            // other source still wins, and a failed exchange reaches the backend
            // as a message saying to sign in again or save a key with
            // `zcode-acp setup`. A home without desktop credentials, as in the
            // stand-in runs, still gets the old default. The rest (the hub's
            // Desktop Presence check, now made before it sets the boot
            // variables of a session it opens) runs only in the separate hub
            // process.
            //
            // Bridge 0.82.3, after 0.82.2 (both 2026-11-07), changes
            // `package.json` only in its version. Installed fresh on
            // 2026-11-10, 0.82.1 and 0.82.3 resolve the same dependencies (ACP
            // SDK 1.9.0), and against the stand-in backend `initialize`
            // (`protocolVersion: 1`), `session/new`, the mode gate, stdio MCP
            // forwarding, `session/fork`, `session/load`, `/rename`,
            // `authenticate` and completed, retried and failed prompts give the
            // client and the backend the same frames as 0.82.1, apart from each
            // turn's `turnMs` and random ids. The two releases change only how
            // the bridge reads the ZCode desktop app's model settings. Read in
            // the source: the model list now also offers the Coding Plan models
            // an OAuth sign-in entitles when `config.json` lists other
            // providers, a custom provider the 3.12+ desktop app turned off or
            // edited in `provider_config.json` is offered as that file says
            // rather than as the frozen `config.json` does, and the 3.12 to 3.14
            // availability cache is no longer read. For the backend's request
            // for provider headers, a Coding Plan key saved in the desktop app
            // now outranks one left in `config.json`, and with an active 3.15+
            // OAuth sign-in a leftover static key is skipped in favour of the
            // exchanged project token. A home without desktop credentials, as in
            // the stand-in runs, gets the same list as before.
            //
            // Bridge 0.83.3, after 0.83.0 to 0.83.2 (all 2026-11-10), changes
            // `package.json` only in its version. Installed fresh on
            // 2026-11-11, 0.82.3 and 0.83.3 resolve the same dependencies (ACP
            // SDK 1.9.0), and against the stand-in backend `initialize`
            // (`protocolVersion: 1`), `session/new`, the mode gate, stdio MCP
            // forwarding, `session/fork`, `session/load`, `/rename`,
            // `authenticate` and completed, retried and failed prompts give the
            // client the same frames as 0.82.3, apart from each turn's `turnMs`
            // and random ids. The one backend frame that moved: looking up a
            // loaded session's stored title, the bridge now asks
            // `session/list` for that session id, and repeats the bare listing
            // (the 50 newest sessions) only if the backend refuses the filter,
            // so an older conversation now gets its title. The rest, read in
            // the source: Start Plan models are offered and answered with the
            // ZCode desktop app's stored sign-in token when its connection is
            // Start Plan, where 0.82.3 always declined them; `ZCODE_APP_VERSION`
            // is read from a desktop app bundled next to the CLI, which a
            // home without the desktop app, as in the stand-in runs, does not
            // have; `/resume` now pushes the adopted conversation's title as a
            // `session_info_update`, which codeg applies like `/rename`'s; and
            // the hub's stale-code check and the CLIProxyAPI quota cache run
            // only in the hub and the CLI.
            //
            // Bridge 0.84.2, after 0.84.1 (both 2026-11-12; 0.84.0 was tagged
            // but never published to npm), adds one dependency,
            // `@napi-rs/keyring` 2.1.2, a native module shipped as per-platform
            // optional packages; a platform where it does not load only loses
            // the credentials below. Installed fresh on 2026-11-12,
            // 0.83.3 and 0.84.2 otherwise resolve the same dependencies (ACP
            // SDK 1.9.0), and against the stand-in backend `initialize`
            // (`protocolVersion: 1`), `session/new`, the mode gate, stdio MCP
            // forwarding, `session/fork`, `session/load`, `/rename`,
            // `authenticate` and completed, retried and failed prompts give the
            // client and the backend the same frames as 0.83.3, apart from each
            // turn's `turnMs` and random ids. The rest, read in the source: the
            // bridge now reads the `enc:v2:os:` credentials the 3.18+ ZCode
            // desktop app migrates to, with the key the app keeps in the system
            // credential store under "ZCode Credential Encryption", and serves
            // the backend's `interaction/requestCredentialCipher` asks with it;
            // 0.83.3 handed such values on still encrypted, and every turn then
            // failed. When the store holds no key, it skips those entries and
            // declines the asks instead of passing ciphertext on. History loaded
            // from a 3.18+ backend, which spells message ids `messageId`, is
            // mapped onto the ids the bridge dedups by, and at the end of a turn
            // text that already streamed live is no longer sent a second time.
            // A turn the backend starts on its own (a background sub-agent
            // waking it, a `subagent_message`) now reports `_zcode/turnState`
            // running and ended. codeg reads those reports only inside its own
            // prompt, and a prompt that ends while such a turn still runs ends
            // on `running: true` with no usage, so codeg keeps its own measured
            // time for that prompt and records no billed usage for it. A
            // `file:` link that is not a local path on the bridge's platform
            // stays a link instead of failing the prompt, and on Windows the
            // bridge finds `zcode` and a Node with SQLite through `PATH` and
            // `PATHEXT`, hides the backend's console and stops it with
            // `taskkill /T`.
            //
            // Bridge 0.85.2, after 0.84.3, 0.85.0 and 0.85.1 (2026-11-13 to
            // 2026-11-15), changes `package.json` only in its version and its
            // `smoke` script. Installed fresh on 2026-11-15, 0.84.2 and 0.85.2
            // resolve the same dependencies (ACP SDK 1.9.0), and `dist/cli.js`
            // only adds a `doctor` subcommand. Against a stand-in backend given
            // codeg's env (`ZCODE_BIN`, `ZCODE_NODE`, `ZCODE_ACP_RUNTIME=node`,
            // `ZCODE_ACP_REMOTE=0`) and capabilities, `initialize`
            // (`protocolVersion: 1`, apart from the version), `session/new` with
            // a stdio MCP server, the mode gate (`set_mode`, then
            // `set_config_option("mode")`) and the backend frames it sends
            // (`session/create` with the same tool denylist, `session/read`,
            // `session/setMode`) match 0.84.2's. The `model` option is what
            // moved, in 0.85.1. Once a session is materialized it lists only the
            // backend's own model snapshot, labelling a third-party model
            // `<provider> › <model>`, where 0.84.2 also appended the local
            // fresh-install default; and a backend read that reports no current
            // model now drops the `model` option rather than claim that default
            // (with no model set up locally, the lazy `session/new` answer
            // omits it too). The first prompt of a lazy session now sends a
            // `config_option_update` for `model` once the backend session
            // exists, which codeg applies like any other. Read in the source:
            // on macOS, when `ZCODE_BIN` is the ZCode desktop app's own
            // `zcode.cjs` at an audited version (3.18.0 or 3.18.2, pinned by
            // its SHA-256) and the bridge's own Node can open `node:sqlite`,
            // `session/new` also starts a separate, short-lived backend to read
            // the real model list (a `deferred` session it then closes), and
            // sends it as a `config_option_update` to the client that made the
            // session, if the session is still an unprompted placeholder; any
            // other build or platform skips the probe. A bare model id (no
            // `provider\model`) now switches only if it names one provider's
            // model; codeg sends the values ZCode offered. The rest runs in the
            // hub, the serve bridge or the remote endpoint, which codeg's
            // launch turns off: tombstone retirement and an opt-in hard delete
            // (`delete.purge` / `ZCODE_ACP_DELETE_PURGE`) behind the remote
            // delete route (0.84.3), a serve-mode workspace check and a remote
            // terminal relay off unless `remote.exec.enabled` /
            // `ZCODE_ACP_REMOTE_EXEC` is set (0.85.0), and that relay's fixes
            // (0.85.2).
            //
            // Bridge 0.92.0, after 0.85.3 to 0.91.0 (2026-11-15 to 2026-11-23;
            // 0.88.1 was pinned unaudited), changes `package.json` since 0.85.2
            // only in its version and its postinstall, which now runs
            // `scripts/postinstall.mjs` (the same best-effort hub notice).
            // Installed fresh on 2026-11-23, 0.85.2, 0.88.1 and 0.92.0 resolve
            // the same dependencies (ACP SDK 1.9.0), and `dist/cli.js` is
            // byte-identical. Against the stand-in backend given codeg's env
            // and capabilities, `initialize` (`protocolVersion: 1`),
            // `session/new` (same mode, thought and model values), the mode
            // gate, stdio MCP forwarding, text, tool and permission turns,
            // completed, retried, failed and cancelled prompts, backend
            // steering, `/rename` and `session/load` give the client the same
            // frames as 0.88.1, apart from a `_meta.zcode.mid` on replayed
            // history; the backend also gets `ZCODE_BASE_URL`. Since 0.85.2:
            // the lazy session's model is pinned with `session/setModel` right
            // after `session/create` (0.85.3); with the desktop's provider
            // table present the lazy `session/new` lists coding-plan models
            // under the backend's `account:` ids (0.87.0); the answer and the
            // `model` option carry `_meta.zcode` provider metadata (0.88.0);
            // and a new session starts on the newest model of the first listed
            // plan (0.91.0), which codeg's saved-model replay still overrides.
            // A backend read that reports no current model keeps the `model`
            // option again and advertises the default (0.91.0, read in the
            // source). The first backend start creates
            // `~/.config/zcode-acp/sandbox.json` (the allowlist; the sandbox
            // stays off) and workspaces are never written (0.87.0). Read in the
            // source: the catalog probe also runs on Windows with the same
            // audited 3.18.0/3.18.2 `zcode.cjs`; rewind requests
            // (`_meta.zcode.rewind`), official MCP auth headers and settings
            // routes are new and unused by codeg. Not measured: whether the
            // official CLI starts a forwarded stdio MCP server (no ZCode install
            // here); the bridge forwards `mcpServers` to `session/create`
            // unchanged.
            //
            // Bridge 0.93.1, after 0.93.0 (both 2026-11-24), changes
            // `package.json` only in its version. Installed fresh on
            // 2026-11-25, 0.92.0 and 0.93.1 resolve the same dependencies (ACP
            // SDK 1.9.0), and `dist/cli.js` is byte-identical. Against the
            // stand-in backend given codeg's env and capabilities,
            // `initialize` (`protocolVersion: 1`), `session/new` (same mode,
            // thought and model values), the mode gate, stdio MCP forwarding,
            // text, tool and permission turns, completed, retried, failed and
            // cancelled prompts, backend steering, `/rename` and
            // `session/load` give the client the same frames as 0.92.0, with
            // two exceptions. When the bridge cannot fetch ZCode's client
            // config (as in the stand-in runs), the dynamic-workflow gate now
            // reads `onDemand` instead of off: the backend gets a workflow
            // policy and `dynamicWorkflowEnabled` on `session/create`, and the
            // command list gains `workflow` and `workflows`, which codeg lists.
            // And when a turn leaves a background sub-agent task running,
            // `session/prompt` now stays open until the task ends and takes the
            // backend's follow-up turn into the same prompt, where 0.92.0
            // answered at the end of the first turn and sent the follow-up text
            // outside any prompt. Such a prompt ends with one
            // `_zcode/turnState` end whose `usage` sums both turns and whose
            // `turnMs` spans them, which `zcode_turn` records as one window. A
            // Stop while the prompt waits answers `cancelled`, and a failed
            // follow-up ends `end_turn` after a "[A background follow-up turn
            // failed; …]" text, both without usage. By the bridge's account
            // ZCode 4.0 runs every Agent call in the background by default, so
            // with a 4.0 desktop app such prompts hold whenever the model
            // starts a sub-agent (the bridge config's
            // `subagents.alwaysBackground: false` turns that off). Read in the
            // source: the catalog probe also accepts the desktop's 4.0.0
            // `zcode.cjs`; the backend's `session/readReplyLanguage` ask is
            // answered from `~/.zcode/v2/setting.json`; and the Node that runs
            // the backend must also load `node:sea`, so a `ZCODE_NODE` that
            // cannot is skipped for the next Node the bridge finds. Not
            // measured: whether the official CLI starts a forwarded stdio MCP
            // server; the bridge still forwards `mcpServers` unchanged.
            //
            // Bridge 0.94.0 (2026-11-25) changes `package.json` only in its
            // version. Installed fresh on 2026-11-26, 0.93.1 and 0.94.0 resolve
            // the same dependencies (ACP SDK 1.9.0), and `dist/cli.js` is
            // byte-identical. Against the stand-in backend given codeg's env
            // and capabilities, the same scenarios as for 0.93.1 (the
            // background sub-agent prompt included) give all three channels
            // the same frames as 0.93.1 apart from ids and timings. The one
            // addition is an opt-in `session.defaultThoughtLevel` in the
            // bridge's own `~/.config/zcode-acp/config.json`, which codeg does
            // not write: when set, a new session advertises that level and,
            // once created, gets `session/setThoughtLevel` if the model offers
            // it (a level the model lacks is only warned about on stderr);
            // codeg's saved thought, replayed after the mode gate, still lands
            // over it. Its settings routes are remote-only and unused by codeg.
            //
            // Bridge 0.96.4, after 0.94.1 through 0.96.3 (2026-11-26 to
            // 2026-11-28), changes `package.json` only in its version.
            // Installed fresh on 2026-11-28, 0.94.0 and 0.96.4 resolve the same
            // dependencies (ACP SDK 1.9.0), and `dist/cli.js` is byte-identical.
            // Against the stand-in backend given codeg's env and capabilities,
            // `initialize` (`protocolVersion: 1`), `session/new` (the same
            // mode, thought and model values and commands), the mode gate,
            // `/rename`, steering, `session/load`, permission turns, retried
            // and cancelled prompts, the background sub-agent prompt and
            // `session.defaultThoughtLevel` give the client the same frames as
            // 0.94.0, except that an unchanged mode is no longer repeated at
            // each turn end, and for four changes:
            //   * A failure the bridge does not retry, such as an exceeded
            //     context window, no longer rejects the prompt with -32603
            //     "ZCode turn failed: …": the bridge sends a "[Turn failed: ….
            //     This reply was not completed — resolve the cause above, then
            //     resend.]" text and answers `end_turn` without usage. A
            //     provider content-safety refusal (code 1301) gets a "[Request
            //     blocked by the provider's content-safety check: …]" text the
            //     same way and is never resent (0.96.3). Read as it comes, such
            //     a turn completed; codeg ends it as a refusal instead, the
            //     notice staying as its reply (`acp::dialect::zcode::turn_failed`),
            //     so an automation run or a delegation that hits one fails as it
            //     did on 0.94.0. The same goes for the "[Request failed: …]" text
            //     the bridge already ended a turn with when a transient
            //     failure ran out of retries. The content-safety text counts
            //     only as the turn's sole reply: it also ends a prompt whose
            //     reply was done when the background follow-up the bridge held
            //     it open for is refused, which the bridge counts as completed.
            //   * An Edit, Write or ApplyPatch diff and the todo `plan` now
            //     arrive at the end of the turn; the diff comes as a second
            //     `tool_call` with the same id, which codeg merges into the card
            //     it already drew, live and in the transcript (0.94.1).
            //   * The backend now gets, after codeg's `mcpServers`, the enabled
            //     servers of the official CLI's `~/.zcode/cli/config.json` whose
            //     names codeg's list lacks (a non-empty list only), where 0.94.0
            //     forwarded codeg's list alone, and its `session/resume` no
            //     longer carries `workspace` (0.95.0).
            //   * The turn-end `_zcode/turnState` and the prompt's
            //     `_meta.zcode.usage` gain `llmMs`, which codeg ignores
            //     (`zcode_turn` reads `usage` and `turnMs`, unchanged) (0.96.0).
            // Read in the source: a mode switch whose confirming read fails
            // leaves `mode` out of the answer instead of guessing (0.95.0); the
            // catalog probe and the desktop-version gates also run on Linux for
            // the official bundles, `/usr/lib/zcode/glm/zcode.cjs` (Arch's
            // `zcode-bin`) included, which codeg's own lookup now lists too
            // (0.96.1); Project Memory stays off unless `memory.enabled` or
            // `ZCODE_ACP_MEMORY_ENABLED` is set, which codeg does not; and
            // per-project sandbox grants apply only with the sandbox on
            // (0.96.0). Not measured: whether the official CLI starts a
            // forwarded stdio MCP server.
            //
            // Bridge 0.100.1, after 0.97.0 to 0.100.0 (2026-11-28 to
            // 2026-12-01), moves the ACP SDK from `^1.3.0` (1.9.0) to an
            // exact 2.12.0 and serves an ACP V2 face beside V1: each
            // connection's `initialize` picks one, and codeg's
            // `protocolVersion: 1` keeps it on V1, which answers
            // `protocolVersion: 1`. The bundled TUI (`zcode-acp-martty`)
            // goes to 0.3.1-zcode.2; installed fresh on 2026-12-01 the rest
            // of the tree resolves as for 0.96.4, and `dist/cli.js`, the
            // runtime selection, the postinstall and the CLI lookup paths
            // are unchanged. Against the stand-in backend given codeg's env
            // and capabilities, the scenarios measured for 0.96.4 (mode,
            // thought and model values, commands, the mode gate, stdio MCP
            // forwarding, text, tool and permission turns, completed,
            // retried, failed, refused and cancelled prompts, steering,
            // `/rename`, `session/load`, background sub-agents) give the
            // client and the backend the same frames as 0.96.4, the failure
            // notices `zcode::turn_failed` matches included: `src/i18n.ts`
            // only adds compaction lines and rewords the queued-prompt one,
            // none of them bracketed. Each version resumes and prompts the
            // sessions the other wrote. What moved:
            //   * `initialize` adds `_meta.zcode.pendingBackgroundWork`,
            //     naming a read-only `_zcode/pendingBackgroundWork` query,
            //     and a background task's card adds
            //     `_meta.backgroundTask.description`; codeg reads neither
            //     (0.100.0).
            //   * `mcpServers` are rewritten into the backend's strict shape
            //     before `session/create`. codeg's entries reach it as
            //     before; an entry's `_meta` is now dropped, and an entry with
            //     an unknown key is refused with -32602 naming it (0.99.0).
            //   * A ZCode 4.0 backend reports a sub-agent first as a spawn
            //     without a task kind; the bridge now classifies it from that
            //     spawn, so the prompt is held until the sub-agent ends, as
            //     the 0.93.1 note describes. Through 0.99.0 such a prompt
            //     ended with the first turn and the follow-up turn arrived
            //     outside any prompt (measured with a stand-in that sends the
            //     spawn first) (0.100.0).
            //   * `session/fork` answers in the ACP shape (`sessionId`,
            //     `modes`, `configOptions`) instead of the backend's
            //     `forkedSessionId` (0.99.0); codeg still offers no fork for
            //     ZCode.
            //   * `session/load` and `session/resume` subscribe to the
            //     backend's session events at once, and a `session/cancel`
            //     with no prompt running now sends the backend
            //     `session/stop` and a v4 stop command (0.100.1).
            // Read in the source: a bare `/compact` now sends the backend a
            // must-keep instruction list and reports the context size before
            // and after, or that it did not shrink; the post-turn
            // auto-compact, still off unless the user sets
            // `autoCompact.threshold`, also runs after a cancelled turn
            // (0.97.0). With a 4.0+ desktop app, a Coding Plan key that
            // cannot sign requests is skipped for the next credential
            // source (0.98.0). The backend's stderr, ignored before, is kept
            // and written to the bridge's stderr when the backend exits on
            // its own (0.100.0). Not measured: whether the official CLI
            // starts a forwarded stdio MCP server.
            //
            // Bridge 0.101.0, after 0.100.2 and 0.100.3 (all 2026-12-02),
            // changes `package.json` only in its version. Installed fresh on
            // 2026-12-03, 0.100.1 and 0.101.0 resolve the same dependencies
            // (ACP SDK 2.12.0, `zcode-acp-martty` 0.3.1-zcode.2), and
            // `dist/cli.js`, the runtime selection and CLI lookup
            // (`backend/resolve.js`), the postinstall, the MCP merge and the
            // skill discovery are byte-identical. `initialize` still answers
            // `protocolVersion: 1`. Against the stand-in backend given codeg's
            // env and capabilities, the scenarios measured for 0.96.4 and
            // 0.100.1 (mode, thought and model values, commands, the mode
            // gate, stdio MCP forwarding and the `~/.zcode/cli/config.json`
            // merge, text, edit, tool and permission turns, completed,
            // retried, failed, refused and cancelled prompts, steering,
            // `/rename`, `session/load`, background sub-agents) give all three
            // channels the same frames as 0.100.1 apart from random ids, the
            // failure notices `zcode::turn_failed` matches included: the
            // bracketed messages of `src/i18n.ts` are unchanged. What moved:
            //   * `/compact` now streams a "🔄 compacting conversation
            //     context…" line ("🔄 正在压缩上下文…") under the message id
            //     of the verdict that follows, so its reply reads as two
            //     lines; the verdicts are unchanged, and a compaction the
            //     backend refuses still rejects the prompt with -32603, now
            //     after that line (0.100.3).
            //   * The bridge records each connection's
            //     `clientCapabilities.session`, and sends `compaction_update`
            //     (`in_progress`, then `completed`, `failed` or `cancelled`)
            //     to a V1 client that advertised `session.compaction` and the
            //     turn status line as a `notice` to one that advertised
            //     `session.notices`; 0.100.1 sent compaction updates to V2
            //     clients only (0.101.0). codeg advertises neither to ZCode
            //     (`build_client_capabilities`), so it still gets the status
            //     line as an `agent_message_chunk` (on an early stop, or when
            //     the user's bridge config sets `session.showCompletionStatus`)
            //     and no compaction updates. With both advertised, the same
            //     `/compact` adds an `in_progress`/`completed` pair and no
            //     summary chunk.
            // Read in the source: a session subscribe waits up to 15 s per
            // attempt instead of 5 s, and a stale `prompt_failed` broadcast no
            // longer ends a turn the backend still reports running (0.100.3);
            // a compaction whose backend dies now fails instead of reading as
            // done (0.101.0); a backend-owned turn now arms the post-turn
            // auto-compact, still off unless the user sets
            // `autoCompact.threshold`, and once stderr breaks the bridge logs
            // only to its diary (0.100.2). Not measured: whether the official
            // CLI starts a forwarded stdio MCP server.
            //
            // Bridge 0.105.0, after 0.102.0 to 0.104.0 (2026-12-03 to
            // 2026-12-05), changes `package.json` only in its version.
            // Installed fresh on 2026-12-05, 0.101.0 and 0.105.0 resolve the
            // same dependencies (ACP SDK 2.12.0, `zcode-acp-martty`
            // 0.3.1-zcode.2), and the runtime selection, the CLI lookup
            // (`backend/resolve.js`), the postinstall and `src/i18n.ts` are
            // byte-identical; `initialize` still answers `protocolVersion: 1`.
            // Against the stand-in backend given codeg's env and capabilities,
            // the scenarios measured for 0.101.0 give all three channels the
            // same frames apart from random ids and the tool names below, and
            // each version resumes (`session/resume`) and prompts the sessions
            // the other wrote. What moved, all in 0.102.0:
            //   * Every `tool_call` (live, replayed by `session/load`, and the
            //     card before a permission request) and the request's
            //     `toolCall` now carry the ACP `name`, which codeg does not
            //     read (`AcpEvent::ToolCall` keeps no name); the tool still
            //     rides `_meta.claudeCode.toolName` as before.
            //   * When the backend's canonical name differs from the one a
            //     card opened with (a streamed `bash` started as `Bash`), or a
            //     card opened unnamed and the turn's history names it, the
            //     bridge sends a `tool_call_update` carrying only `name`, which
            //     changes nothing in codeg, and the call's later updates carry
            //     the canonical name in `_meta.claudeCode.toolName` where
            //     0.101.0 repeated the first one. An unnamed card now carries
            //     no `_meta` instead of the tool name `unknown`; its title
            //     still reads `unknown: …`.
            //   * A failed or backend-cancelled turn with such a card reads the
            //     backend's `session/messages` once more, for names only,
            //     before the failure notice, which stays the turn's last reply
            //     chunk for `zcode::turn_failed`.
            // Read in the source: V1 `subagent_update`, child-session replay
            // and `plan_update` / `plan_removed` go only to a client that
            // advertises `clientCapabilities.subagents` or `plan` (0.103.0),
            // and question forms only to one that advertises
            // `elicitation.form` (0.102.0). codeg advertises none of them to
            // ZCode, so it keeps the `[background]` cards, the legacy `plan`
            // and a `session/request_permission` per question. The catalog
            // probe also accepts the desktop's 4.1.2 `zcode.cjs` (0.102.0).
            // The rest runs only in the hub, the remote endpoint, the V2 face
            // or a bridge started on another engine: the V4 queue drain after
            // a compaction (0.103.1); a generic V2-only ACP relay that
            // `server --backend <kind>` or `ZCODE_ACP_BACKEND` runs for
            // Antigravity or a custom agent instead of ZCode (0.104.0), where
            // codeg passes neither; and the hub's Antigravity quota section,
            // read by running `agy -p /usage` (0.105.0). Not measured: whether
            // the official CLI starts a forwarded stdio MCP server.
            //
            // Bridge 0.109.1, after 0.106.0 to 0.109.0 (2026-12-05 to
            // 2026-12-08), changes `package.json` only in its version.
            // Installed fresh on 2026-12-08, 0.105.0 and 0.109.1 resolve the
            // same dependencies (ACP SDK 2.12.0, `zcode-acp-martty`
            // 0.3.1-zcode.2), and the runtime selection, the CLI lookup
            // (`backend/resolve.js`), the postinstall, `dist/server.js` and
            // `src/i18n.ts` are byte-identical; `initialize` still answers
            // `protocolVersion: 1`. Against the stand-in backend given codeg's
            // env and capabilities, the scenarios measured for 0.105.0 give all
            // three channels the same frames apart from random ids and the
            // command lists below, and each version resumes (`session/resume`)
            // and prompts the sessions the other wrote. What moved:
            //   * The stdio connection now runs through an engine router
            //     (0.106.0): until a thread's first prompt, a prompt that reads
            //     only `/engine:<name>` moves it to another agent the bridge
            //     hosts as a child relay, `agy` (`agy acp`), `dsh` (`dsh
            //     --profile acp`), `pi` (the bridge's adapter over the pi
            //     coding agent) or a `custom:<id>` from the bridge's own
            //     config. To an ACP v1 client other than its TUI, as codeg is,
            //     the router appends `engine:agy`, `engine:pi` and `engine:dsh`
            //     to the command list of a session `session/new` made, whether
            //     or not those agents are installed, and sends the plain list
            //     again when the first prompt goes out; a session codeg
            //     resumes, or a `session/load` that replays history, gets none.
            //     codeg lists them like any command; a moved thread runs on
            //     another agent under ZCode's name, without its modes,
            //     `_zcode/turnState` reports or failure notices. `/engine:agy`
            //     with no `agy` on PATH is answered by the router
            //     itself, never by ZCode: a "Could not move this thread to
            //     Antigravity: …" reply and `end_turn` without usage, after
            //     which that engine leaves the list for ten minutes; an unknown
            //     name gets "No engine named …". 0.105.0 sent such text to the
            //     backend as a prompt. A `session/list`, which codeg does not
            //     send, now also starts a relay of every other engine to list
            //     its sessions.
            //   * With an audited desktop `zcode.cjs`, `session/new` now waits
            //     for the cold catalog probe (15 s at most) and answers with
            //     the probed model list, where 0.105.0 answered at once and
            //     sent that list later as a `config_option_update` (0.107.0,
            //     read in the source; the probe needs the pinned desktop
            //     bundle).
            // Read in the source: a turn the user stops no longer arms the
            // post-turn auto-compact, still off unless the user sets
            // `autoCompact.threshold` (0.109.1); a load or resume during a
            // notification turn the backend started waits at most 8 s instead
            // of 45 s, and not at all while a permission request is open
            // (0.106.0); Team Coding Plan models with team-scoped project
            // tokens and `enc:v2:env` credentials on Linux (0.107.0); a
            // project-token scope that no longer follows the desktop's rotating
            // login token, and `ZCODE_DATA_BASE_DIR` (the desktop's relocated
            // data root, the parent of `.zcode`), read after `ZCODE_HOME`,
            // neither of which codeg sets (0.109.0). The rest runs only in the
            // hub, the V2 face or a relay: the hub catalogs for every engine
            // and the quota dock (0.107.0), the Antigravity relay's history and
            // queue (0.108.0), and the `zcode-acp agents` subcommand (0.106.0).
            // Not measured: whether the official CLI starts a forwarded stdio
            // MCP server.
            //
            // Bridge 0.116.5, after 0.110.0 to 0.116.4 (2026-12-09 to
            // 2026-12-13), changes `package.json` only in its version.
            // Installed fresh on 2026-12-15, 0.109.1 and 0.116.5 resolve the
            // same dependencies (ACP SDK 2.12.0, `zcode-acp-martty`
            // 0.3.1-zcode.2), and `dist/cli.js`, the runtime selection and the
            // postinstall are byte-identical; `initialize` still answers
            // `protocolVersion: 1`. Against the stand-in backend given codeg's
            // env and capabilities, the scenarios measured for 0.109.1 give all
            // three channels the same frames apart from random ids and a `tps`
            // (output tokens per second of LLM time) that the turn-end
            // `_zcode/turnState` and the prompt's `_meta.zcode.usage` now carry
            // (0.116.0). codeg reads neither: `zcode_turn` takes `usage` and
            // `turnMs`, and `zcode::turn_failed` only whether
            // `_meta.zcode.usage` is there. Each version resumes
            // (`session/resume`) and prompts the sessions the other wrote. What
            // moved:
            //   * Before it starts the CLI, the bridge now asks each Node it
            //     knows (`ZCODE_NODE`, PATH's `node`, its own) whether it can
            //     run it: ZCode CLI 0.18.4 reads `DatabaseSync#isTransaction`,
            //     which Node 22.15 and older lack, and the 4.0 CLI imports
            //     `node:sea` (0.113.1). With none that can (measured with Node
            //     22.14 as `ZCODE_NODE`, on PATH and running the bridge),
            //     `session/new` still answers, and the first prompt is rejected
            //     with -32603 "Internal error" whose `data.details` lists each
            //     refused Node and says to upgrade; 0.109.1 started the CLI on
            //     22.14, where the real CLI fails its SQLite migration (the
            //     bridge's #509, not measured here). codeg's own lookup
            //     (`zcode::node_supports_zcode`) now asks the same of each
            //     candidate, so an older Node first on PATH no longer hides a
            //     newer one from a version manager.
            //   * The version gates now read the bundle the bridge launches: a
            //     `ZCODE_BIN` naming a desktop bundle's `glm/zcode.cjs` with
            //     the app's metadata beside it, on every platform, else the
            //     first install location found, `~/Applications` and, on
            //     Windows, Program Files and the Registry's included; the
            //     catalog probe still runs only from the fixed install layouts
            //     (0.113.0).
            // Read in the source: the catalog probe accepts the desktop's 4.2.0
            // `zcode.cjs`, so with that bundle `session/new` waits for the cold
            // probe as described for 0.107.0 (0.111.0); on a revision tie the
            // runtime provider table now wins over the bundled one, so a CLI
            // under Program Files no longer stalls on its table lock past
            // `session/create`'s 15 s (0.112.1); a text delta the background
            // listener already forwarded is not sent again (0.114.2); an
            // absent legacy `~/.zcode/v2/config.json` reads as no providers,
            // and a failed backend session create is logged to stderr
            // (0.114.3). A declined sandbox ask now continues on the same
            // backend, with a new "[Sandbox grant declined, but the automatic
            // continuation failed: …]" notice when that fails, after which
            // the prompt ends `cancelled` (0.114.3); the sandbox stays off
            // unless the user arms it. The rest runs only in the hub, the V2
            // face or a relay engine: pi modes and titles (0.110.0), relay turn
            // clocks, compaction and forks (0.111.0, 0.114.0), the hub's
            // task-index sweep and queued purges (0.112.0, 0.115.0), V2 replay,
            // queue and live-rate fixes (0.114.1 to 0.116.5), and a Windows
            // PATH install read for version checks when `ZCODE_BIN` is unset
            // (0.116.5).
            // Not measured: whether the official CLI starts a forwarded stdio
            // MCP server.
            //
            // Bridge 0.118.3, after 0.116.6 to 0.118.2 (2026-12-16 to
            // 2026-12-18), drops the bundled TUI, and with it
            // `zcode-acp-martty` (0.117.0): installed fresh on 2026-12-21 its
            // lock lists 16 packages (ACP SDK 2.12.0, `@napi-rs/keyring`
            // 2.1.3, `ws`, `zod`) where 0.116.5's lists 68. `engines.node`
            // rises from `>=22.0.0` to `>=24.0.0` (0.118.0), but only the
            // declaration and upstream's CI moved: npm on Node 22.16 installs
            // it with an EBADENGINE warning, and on Node 22.16 (as
            // `ZCODE_NODE` and running the bridge, which
            // `zcode::node_supports_zcode` accepts) twelve of the scenarios
            // below give the same frames as 0.116.5 there. The CLI's own
            // floor in `backend/resolve.js` (22.16 and `node:sea`) is
            // unchanged, so codeg's Node probe and `node_required` stay.
            // `initialize` still answers `protocolVersion: 1`, as 0.116.5
            // apart from the version.
            // Against the stand-in backend given codeg's env and
            // capabilities, the scenarios measured for 0.116.5 give all three
            // channels the same frames apart from random ids and `tps`, and
            // each version resumes (`session/resume`) and prompts the sessions
            // the other wrote. What moved:
            //   * A Bash call whose tool result succeeds but whose command
            //     exited non-zero, timed out or reports `status: "failed"`
            //     now ends `failed` instead of `completed` (0.118.3; measured
            //     with a result carrying `perf.detail.command.exitCode: 2`);
            //     exit code 0 still ends `completed`. codeg shows the card as
            //     failed, so a Bash `grep` that matched nothing (exit 1) does
            //     too.
            //   * The launcher prefers an executable compiled from the package
            //     with Bun 1.4+ (under `~/.zcode/v2/acp-compiled`), then Bun,
            //     then Node; the postinstall builds it when it finds such a Bun
            //     (waiting up to 60 s), and a launch that finds none builds it
            //     in the background (0.117.0). `ZCODE_ACP_RUNTIME=node`, which
            //     `ZCodeRuntime::apply` sets unless the agent env picks a
            //     runtime, turns off both the handover and that background
            //     build, so a bridge codeg starts stays on the validated Node:
            //     the home holds the same files as with 0.116.5. Only codeg's
            //     `npm install`, on a machine with Bun 1.4+, may leave an
            //     executable there that codeg's launches never use. Bare
            //     `zcode-acp` now opens the desktop app; codeg runs
            //     `dist/cli.js server`, still the stdio server.
            // Read in the source: on Windows the backend is no longer started
            // detached, so console programs it runs share the bridge's hidden
            // console instead of opening windows (0.118.2); a CLI-only
            // install without the desktop's `setting.json` now finds a
            // standalone Coding Plan OAuth sign-in (0.118.2); the catalog
            // probe accepts the desktop's 4.2.1 `zcode.cjs` (0.118.1); and a
            // failed session subscribe no longer reports the session idle
            // while another of its turns runs (0.116.6). The bracketed lines
            // of the bridge's messages are unchanged (two TUI strings left),
            // so `zcode::turn_failed` and the notice list still match. The
            // rest runs only in the hub, the V2 face, a relay engine or the
            // desktop-app launcher. Not measured: whether the official CLI
            // starts a forwarded stdio MCP server.
            //
            // Bridge 0.118.5, after 0.118.4 (both 2026-12-22), changes nothing in
            // `package.json` but the version, and a fresh install resolves the
            // same dependencies. Against the stand-in backend with codeg's env and
            // capabilities every scenario measured for 0.118.3 gives the same
            // frames apart from random ids and `tps`, and each version resumes the
            // sessions the other wrote. One result differs: a backend line that
            // holds a raw U+2028 or U+2029 is no longer lost. 0.118.3 split the
            // backend's stdout there as well, so a reply or tool result with
            // either character never arrived; 0.118.5 splits only at LF
            // (`backend/ndjson-lines.js`) and logs a line it cannot parse to
            // stderr.
            // Read in the source: the provider table, the personal rules and the
            // release choice are read again when their file is rewritten within
            // the same second (0.118.4), and a malformed session-alias record no
            // longer hides the others. `i18n.js`, the runtime choice and the
            // postinstall are unchanged. The rest runs only in the hub, the V2
            // face or a relay engine. Not measured: whether the official CLI
            // starts a forwarded stdio MCP server.
            distribution: AgentDistribution::Npx {
                version: "0.118.5",
                package: "zcode-acp-server@0.118.5",
                cmd: "zcode-acp-server",
                args: &["server"],
                env: &[],
                node_required: Some("22.0.0"),
            },
        },
        AgentType::DeepSeek => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "DeepSeek Harness",
            description: "Editor-facing DeepSeek Harness agent (ACP via deepseek-acp)",
            // `deepseek-acp` is the community editor bridge for DeepSeek
            // Harness (DSH): the harness's own `@deepseek-ai/dsh-acp` is an
            // automation-only transport (no streaming, no tool presentation,
            // rejects MCP), so codeg drives this adapter instead. It speaks
            // ACP over stdio with NO arguments; auth is the `DEEPSEEK_API_KEY`
            // env (or `~/.dsh/.credentials.yaml`), and per-session model /
            // reasoning-effort / sandbox selection arrives through standard
            // `configOptions`, so the composer selectors need no per-agent
            // code. Session logs land under `$DSH_HOME/sessions` (default
            // `~/.dsh/sessions`), which `parsers::deepseek` reads for history.
            // It advertises loadSession + sessionCapabilities.list/resume and
            // accepts wire `mcpServers` (stdio + streamable HTTP; SSE and the
            // `acp` transport are explicitly rejected), so both the resume rung
            // and the codeg-mcp companion work out of the box. Since 0.3.0 it
            // mounts the upstream skills chain (`skill_storage_spec` mirrors
            // its roots) and, since 0.2.0, offers `--setup` terminal auth for
            // storing the key in `$DSH_HOME/.credentials.yaml`.
            //
            // 0.4.0 guards chunked tool-call headers whose later fragments
            // repeat an explicit null/empty name (which used to overwrite the
            // first fragment's id/name and dispatch an empty tool name); 0.5.0
            // sends a terminal `tool_call`'s `rawInput` as the
            // `{command, description?, cwd?}` OBJECT rather than a bare command
            // string, i.e. the codex-acp shape codeg's tool cards already parse.
            //
            // 0.6.0 is the first bump that MOVES the handshake, because its
            // `dsh-*` deps went 0.1.0-rc.7 → 0.1.1-rc.2 and it wired up what
            // that unlocked. Four of the five new capabilities cost codeg
            // nothing — they land on paths that already read the agent's own
            // advertisement:
            //
            // * `sessionCapabilities.fork` is now advertised unconditionally,
            //   so `supports_fork` flips on by itself and `acp::fork`'s
            //   `{sessionId, cwd}` request is exactly what it accepts (it
            //   rejects `additionalDirectories`, which codeg never sends).
            // * `promptCapabilities.image` went from a hardwired `false` to
            //   "true whenever the attachment store is mounted", which the
            //   stock composition always does — so the composer's upload path
            //   un-gates through `effective_prompt_capabilities` with no
            //   per-agent branch. Sending pixels to a text-only model is
            //   refused by the agent with a message naming the model to switch
            //   to, which is a better failure than hiding the button.
            // * Multi-provider deployments re-encode the model config value as
            //   `provider::model` and ship SERVER-SIDE `configOptions` groups.
            //   `deriveModelGroups` already yields to server groups verbatim,
            //   and single-provider installs (i.e. nearly all of them) keep
            //   emitting bare model ids, so the selector is unaffected either
            //   way. codeg does not drive the new `providers/*` UNSTABLE plane;
            //   routes are configured in `settings.yaml`, and the DeepSeek
            //   settings panel still owns `DEEPSEEK_BASE_URL`/`DEEPSEEK_API_KEY`
            //   for the built-in `deepseek-official` route.
            // * `session/load` + `session/resume` + `session/fork` now answer
            //   `-32002 Resource not found` (was `-32603`) for a session id with
            //   no log, which `classify_load_failure` already maps to the
            //   `resource_not_found` copy — a stale workspace id stops looking
            //   like an agent crash.
            //
            // The fifth, context compaction, stays off for DEEPSEEK
            // specifically — and the reason is no longer "the pinned schema
            // can neither advertise nor deserialize it", which is what this
            // entry used to say (`build_client_capabilities` advertises it and
            // `session_compaction_event` reads the variants back). It stays off
            // because `build_client_capabilities` only advertises it to the two
            // agents that BUILT these — the same "advertise nothing an agent
            // hasn't implemented" rule every other opt-in follows. (Correction,
            // recorded at 0.14.0: deepseek-acp HAS implemented the RFD since
            // this very release — `clientSupportsCompaction` gates
            // `compaction_update` / `compaction_summary_chunk`. Joining that
            // arm would add a live compaction card; it has not been verified
            // against `session_compaction_event` yet, so it stays out.)
            // Meanwhile compaction still HAPPENS (auto at the window limit, or
            // `/compact`) and still lands in the log, so `parsers::deepseek`
            // renders it from there — see its `compaction/*` arm.
            //
            // What `parsers::deepseek` did have to learn is the log's two new
            // shapes: `image` content blocks (bytes live in the content-
            // addressed `$DSH_HOME/attachments/v1` store, the log keeps only a
            // `sha256:` ref) and the `compaction/*` lifecycle. The three
            // upstream layouts codeg mirrors — `dsh-home-paths`'
            // `resolveDshHome`, `dsh-skill-filesystem`'s roots,
            // `dsh-session-persistence-jsonl`'s `session.jsonl[.zstd]` tree —
            // are unchanged across rc.7 → rc.2, so nothing else moved.
            //
            // 0.7.0 moves NOTHING on the wire — `protocol/initialize.js`差异
            // 只有 `AGENT_INFO.version` 一行，`@agentclientprotocol/sdk` 和上面
            // 那三个被镜像的 `dsh-*` 依赖都停在原版本，所以上述能力断言与
            // `parsers::deepseek` 都不用动。两处值得知道的行为变化：
            //
            // * `session/load` + `session/fork` 的 cwd 校验从裸字符串相等换成
            //   `sameWorkspace()`（realpath.native，fail-closed）。这是**放宽**：
            //   codeg 送的工作区路径以前只要拼写与日志里记的不同就被拒——macOS
            //   的 `/var` → `/private/var`、Windows 8.3 短名——恢复会莫名失败。
            //   `session/list` 的 cwd 过滤同样改成按目录判定。
            // * Windows 上模型面向的 shell 工具从 `bash` 换成 `pwsh`
            //   (`composition/shell.js` 的 `mountNativeShell`)；非 Windows 仍是
            //   `bash`。`dsh-tool-pwsh` 的 `presentCall` 与 `dsh-tool-bash` 逐字
            //   同形（前台 `card: "terminal"` + `{title, description, cwd?}`，
            //   后台才是 `card: "generic"` + 裸字符串 `rawInput`），所以 codeg
            //   的终端工具卡在两个平台上拿到的形状一致。
            //
            // 0.8.0 加的是**消息级 fork**，读的就是 claude-agent-acp 0.73.0 与
            // codex-acp 1.8.0 那个 `_meta.jetbrains.air.fork` 块（同样先剥
            // `:segment:\d+$`，块缺席时仍退化成尾部 fork），所以接线全在
            // `acp::fork::resolve_fork_point` 的新 arm 里，协议层不用动：
            //
            // * id 侧**两种都认**：它自己盖在 message/thought chunk 上的 wire id
            //   （`<turn>:<step>`），以及会话日志里那条 `message.id`。后者是
            //   `parsers::deepseek` 现在记进 `agent_message_id` 的那个——上游把它
            //   明写成「留给直接读 JSONL 的客户端」，codeg 正是。
            //   `dependencies` 与 0.7.0 逐字节相同（`dsh-*` 全停在 0.1.1-rc.2，
            //   `@agentclientprotocol/sdk` 停在 1.4.0），日志布局因此没动。
            // * 指纹侧**同时按逐条消息和逐回合两种口径算**，两边都中且指向不同回合
            //   时报 `-32602`（而不是被 `rethrowMissingSession` 误判成 `-32002`，
            //   那会让客户端把一条好会话从列表里摘掉）。codeg 一个日志回合只渲染
            //   一条 assistant 气泡，命中的是逐回合那一档；id 命中时指纹压根不看，
            //   所以那条歧义路径实际走不到。
            // * `initialize.js` 的 diff 只有 `AGENT_INFO.version` 一行，
            //   `sessionCapabilities`（含无条件的 `fork: {}`）与
            //   `promptCapabilities` 都没动，上面那串能力断言仍然成立。
            // * `agent_message_chunk` / `agent_thought_chunk` / `user_message_chunk`
            //   现在带 `messageId`。对 codeg 是**惰性**的：1.x schema 里它是稳定的
            //   `ContentChunk::message_id`（当年 pin 的 0.11 把它放在没开的
            //   `unstable_message_id` feature 后面、被 serde 当未知字段丢掉），但
            //   codeg 不读它——分叉点取自解析出来的日志而不是 live 转写。
            //
            // 0.9.0 唯一需要 codeg 跟着改的是**模型目录**，而它落在设置面板那条线上
            // （`commands::deepseek_settings`），不在协议层：
            //
            // * 目录的来源换人了。`boot.ts` 现在把自己的 `DEEPSEEK_MODELS` 作为
            //   **composition base** 传给 `LlmDeepSeek`，而 `dsh-settings` 的分层是
            //   「schema 默认 → composition base → 用户文档 section」——于是没配
            //   `llm-deepseek.models` 时继承到的是 agent 这份（`deepseek-flash` 收图
            //   + `deepseek-v4-pro`），**不是**适配器 schema 默认那份。后者还留着
            //   `deepseek-v4-flash` 与 `deepseek-v4-flash-vision-exp` 两个已下线 id，
            //   照抄它等于给用户列出两个不存在的模型。默认启动模型同步改成
            //   `deepseek-flash`。用户文档仍然压过一切，面板的写入路径不受影响。
            // * `imageDetail` **被撤销成硬报错**：`resolveModels` 第一行就
            //   `throw` on `Object.hasOwn(model, "imageDetail")`，而拒绝一条等于
            //   整份 section 无法 resolve、agent 退回 last-good（= 内置目录）——
            //   用户的模型列表一条都不生效且不报错。替代品是 `imagePixelBudget`
            //   现在接受字面量 `"low"`（= 512×512）。
            // * 新增 `systemPromptUpdate: "in-history"`，agent 自己的默认条目就带着
            //   它；漏写不报错，只是让那个模型静默换一种系统提示投递方式。
            // * prompt 现在等 `sessions.flush()` 才结算，落盘失败以 `-32603` 拒绝
            //   而不是照回 `end_turn`。codeg 把它渲染成一次失败的回合，正是要的
            //   结局——回成功再把这一轮历史丢掉才是无声的。
            // * **`assistant/chunk` / `*-chunks` 不再逐条落库**（紧凑流搬进
            //   `assistant/message` 的 `stream` 字段）。`parsers::deepseek` 里那条
            //   跳过列表**要留着**：旧日志里还有那些行，而新形状是 `assistant/message`
            //   自己的一个字段，本来就不会被当成事件行读。
            //
            // 0.11.0 跳过了 0.10.0，两版合起来看。大动作全在 0.10.0：`dsh-*` 从
            // 0.1.5-rc.1 整体跳到 0.2.2-rc.3（DSH 0.2），`engines.node` 收紧成
            // `>=22.19.0`，`node_required` 跟着上调；0.11.0 的依赖与 0.10.0 逐项相同，
            // 自身只改了三个文件。`initialize` 与 0.9.0 除版本号外逐字段相同（两版
            // 实测），`@agentclientprotocol/sdk` 仍是 1.4.0。codeg 这边的落点：
            //
            // * **设置面板的模型目录失效**。DSH 0.2 删了 `dsh-settings-file`，适配器不再
            //   把 `$DSH_HOME/settings.yaml` 叠到插件配置上：官方路由直接吃
            //   `DEEPSEEK_PROVIDER_CONFIG` 里内置的目录，适配器自己的文档改放
            //   `$DSH_HOME/deepseek-acp/settings.yaml`，而且只装 `llm-pi-ai` 一段。实测：
            //   同一份两条模型的 `llm-deepseek.models`，0.9.0 的模型下拉换成这两条，
            //   0.11.0 仍是内置的 `deepseek-flash` / `deepseek-v4-pro`，也没有任何环境
            //   变量能改这份目录。所以设置页对 0.10.0 与 0.11.0 不显示目录编辑器
            //   （`deepseekReadsHarnessCatalog`；0.12.0 又读这一段，见下）。0.10.0 及以后显示的是
            //   `commands::deepseek_settings` 的**路由编辑器**：它写
            //   `$DSH_HOME/deepseek-acp/settings.yaml` 的 `llm-pi-ai.providers`，
            //   每条路由把一个 pi-ai provider 的目录加进同一个模型下拉——那是这些
            //   版本上唯一还能扩充可选模型的入口。codeg 不调用 `providers/*` 那套
            //   UNSTABLE 协议面，只写同一个文档，行为一致而少一层依赖。
            // * **官方路由换了协议**：从 OpenAI Chat Completions
            //   （`{baseURL}/chat/completions`，默认 `https://api.deepseek.com`）换成
            //   DeepSeek 兼容 Anthropic 的 Messages API（`{root}/v1/messages`，路径
            //   已以 `/v1` 结尾时不再补，`x-api-key` 鉴权，默认
            //   `https://api.deepseek.com/anthropic`）。`DEEPSEEK_BASE_URL` 仍按请求
            //   解析，但填的端点得讲 Messages；面板的占位符与示例改成新默认值。用户
            //   以前填过的 Chat Completions 网关，升级后会对着 `/v1/messages` 失败——
            //   这是上游的协议变化，codeg 只能在提示文案里说清楚。
            // * **凭据优先级反过来**：`--setup` 写进 `$DSH_HOME/.credentials.yaml` 的
            //   key 现在压过客户端传入的 `DEEPSEEK_API_KEY`（两者不同时适配器在日志里
            //   提示，`shadowedApiKeyNotice`），面板的 key 提示照此改写。
            // * **会话日志升到 v4**（`session.v4.jsonl.zstd`）：工具结果从用户消息里的
            //   `tool-result` 块变成独立的 `role: "tool"` 消息，注入消息的 `source`
            //   从 `{kind: "plugin", plugin}` 改成按生产者命名的 kind（`runtime-context`、
            //   `skill-catalog`、`compact-checkpoint`……）。`parsers::deepseek` 早已按
            //   最高代号选文件、两种工具结果形状都认、只收 `kind: "user"`，所以只补了
            //   文档与一条 v4 用例。v3 日志只有被写打开时才在旁边生成 v4（v3 留着），
            //   新出现的 `agent/inbox/spliced`（提示词排队，每条仍另记一条
            //   `user/message`）、`model/selection`、`llm/retry` 都不渲染。0.11.0
            //   实写的日志与一份 0.9.0 日志被 0.11.0 迁出的 v4，codeg 都按原样读出。
            // * `session/list` 的标题索引落在会话根**旁边**
            //   （`$DSH_HOME/deepseek-acp/session-index-<hash>.json`），不进会话根，
            //   不影响 `parsers::deepseek` 的目录遍历与备份源。
            // * 0.11.0 的 `elicitation/create`：问题带 `header` 时，正文进字段的
            //   `description`（以前只剩标题，正文丢了，上游 issue #10）。codeg 对这类
            //   表单本来就把 `description` 当问题、`title` 当标签，所以多问题表单的
            //   正文现在能显示出来，代码不用动；单问题照旧走 `message`。
            // * 其余不碰 codeg：官方路由多重试一个 `STREAM_CLOSED`，重试时实时流里
            //   插一行重试提示（只在实时里，历史不显示）；`apply_patch` 走的三个新文件
            //   系统方法原样转发；模型选择改由 `agent.model` 落盘，恢复与 fork 沿用日志
            //   里的模型。实测（替身 Anthropic 端点 + codeg 的客户端能力）：文本、bash、
            //   `session/new` 交来的 stdio MCP 工具三种回合都正常结束。
            //
            // 0.12.0 的 `dsh-*` 从 0.2.2-rc.3 升到 rc.5（代码差异只有新增的
            // `CONTENT_REFUSED`），`@agentclientprotocol/sdk` 仍是 1.4.0，
            // `engines.node` 仍是 `>=22.19.0`；`initialize` 除版本号外逐字段相同（两版
            // 实测），三个被镜像的 `dsh-*` 包除版本号外不变，会话日志仍是
            // `session.v4.jsonl.zstd`，两版写出的记录类型与字段形状逐条相同，0.12.0 能
            // `session/load` 0.11.0 的会话。codeg 这边的落点：
            //
            // * **`llm-deepseek` 段又生效了**（#13/#19，`mountDeepSeekProvider`）：
            //   依次在 `$DSH_HOME/deepseek-acp/settings.yaml`、`$DSH_HOME/settings.yaml`、
            //   `settings.yaml.imported` 里取第一份根上有这个键的（读不懂的跳过，不跨文件
            //   合并），映射逐层叠到内置配置上，`models` 数组则整体换掉内置两项；段不合法
            //   时退回内置配置，只在 stderr 留一行 warn。实测：codeg 目录编辑器写进
            //   `$DSH_HOME/settings.yaml` 的两条模型，0.11.0 下拉仍是内置两项，0.12.0
            //   换成这两条，并与 `llm-pi-ai` 路由合成同一个分组下拉。所以设置页对 0.12.0
            //   及以后同时显示目录编辑器与路由编辑器；目录编辑器按版本（`CatalogReader`）
            //   读写上游实际取段的那份文档，「使用智能体默认」连带清掉后面文档里的列表
            //   （否则会落到它们身上），继承时显示的是 0.12.0 自己的 `DEEPSEEK_MODELS`
            //   （两条都是 1,048,576 上下文，Flash 带 `toolUpdate: addition-only`，不钉
            //   图片像素预算）。`toolUpdate` 是 DSH 0.2 的新字段，编辑器原样带着；0.9.0
            //   的 schema 放过它、不读它。
            // * 推理档位的 `category` 从 `model` 改成 `thought_level`，取值仍是
            //   `off/low/high/max`；没配默认档的多档 pi-ai 路由多一个首项
            //   `provider-default`（「由提供方决定」，请求不带档位）。codeg 的 composer
            //   与 `codeg-cli --effort` 都按 `thought_level` 认推理选项（读代码），所以
            //   0.11.0 被当成模型类选项的那个下拉现在归到推理档位，代码不用改。
            // * 挂进来的 MCP server 单次工具调用期限从 60 s 改成定时器上限（约 24.8 天，
            //   #15）：实测 75 s 的 MCP 工具在 0.11.0 第 60 秒以 `Request timed out`
            //   失败，在 0.12.0 正常返回；`session/cancel` 仍能立刻结束卡住的调用。
            //   codeg-mcp 的 `ask_user_question`、无限等待的 `get_delegation_status`
            //   以前在 DeepSeek 上满 60 秒就被掐断，现在不会了。
            // * 内容安全拒答以 `end_turn` 结算，并追加一段不带 `messageId` 的说明文字
            //   （0.11.0 是 `-32603`）。
            // * 新增的 `DEEPSEEK_ACP_PLUGINS` codeg 不设置。实测（替身 Anthropic 端点
            //   + codeg 的客户端能力）：文本、bash、`session/new` 交来的 stdio MCP 工具
            //   三种回合都正常结束，停止后立即再发也正常。
            //
            // 0.13.0 只改了一处（#20）：`boot.ts` 挂上 `dsh-tool-call-timeout-policy`
            // （新增依赖，同为 0.2.2-rc.5，其余依赖与 0.12.0 逐项相同），`grep` / `glob`
            // 自己声明的 30 s `timeoutMs` 从此真的生效——到点中止并回一条
            // `isError: true`、`code: TOOL_TIMEOUT` 的普通工具结果；shell、read/write/edit
            // 不声明预算，不受影响。npm 包与 tag 只差 `boot.js` 与 README。实测（同一替身
            // 端点 + codeg 的客户端能力）：`initialize`、`session/new` 除版本号与会话 id
            // 外逐字段相同，文本、bash、stdio MCP 工具、停止后再发都正常结束，会话日志的
            // 记录类型与字段形状与 0.12.0 逐条相同。超时结果走 `parsers::deepseek` 现有的
            // `isError` 分支与实时的失败工具卡，代码不用动。
            //
            // 0.14.0 加了中途引导、编辑重发、预测下一条输入，`dsh-*` 仍是 0.2.2-rc.5（三个
            // 被镜像的布局不变），`engines.node` 不变，`@agentclientprotocol/sdk`
            // 1.4.0 → 2.12.1（线上仍是 ACP v1）。codeg 的落点：
            //
            // * **预测下一条输入**：没人输入的连接（自动化、个人助理、codeg-cli、一次性
            //   生成、聊天渠道）由 `DEEPSEEK_ACP_PROMPT_SUGGESTIONS=false` 关掉
            //   （`dialect::deepseek`）。
            // * **编辑重发**（`_session/rewind`，游标 `before:<user/message 的 data.id>`）：
            //   `parsers::deepseek` 给开启日志回合的那条用户消息记 `agent_message_id`
            //   （中途引导进去的消息上游拒绝回退，不给 id），并按回退落下的 tombstone
            //   （下一轮第一步写的空 `system/message` + 顶层 `surfaceOp.replace`，遮住的
            //   源里有非 system 事件）隐藏被撤回的回合，费用照计。tombstone 没落盘（下一次
            //   prompt 前进程退出、或那条消息先被压缩）时两支都保留，与上游一致。
            //   `session.cursors` / `cursor_update` 与 fork 的 `cursorId` 不接。
            // * **回合中途引导**（`_session/steering`）：见
            //   `steering_prompt_required_min_version` 的 DeepSeek 分支（下限 0.14.0）。
            //   引导进去的消息在日志里落在同一回合的两步之间，`parsers::deepseek` 在那里
            //   把回答拆成两段，否则它会排在整段回答之后。
            // * 不接的：`PromptResponse.usage` / `_meta.quota`（内置 agent 的用量以日志
            //   为准，再读会重复计）；`session/set_title`（codeg 对谁都不发，改名留在 codeg
            //   的库里；上游改名写的仍是 `session/title`，解析器已按 last-wins 读）。
            // * MCP：起不来的 server 不再让 `session/new` 失败，而是一张
            //   `mcp__<name>__startup` 的失败工具卡（id 前缀 `mcp_startup.`，与 codex 同形，
            //   前端按前缀通用处理）并在后台重连；`/mcp` 只在挂了 MCP 的会话里出现、不进
            //   日志。SSE 实测仍整条 `-32602`，两道过滤保留。
            //
            // 0.15.0 去掉了 JetBrains AIR：以前只给 AIR 客户端的东西改以标准或普通扩展的
            // 形式给每个客户端，codeg 也不再向它声明 AIR。读法都在 `dialect::deepseek`：
            //
            // * 失败的一轮是 `session/prompt` 的 JSON-RPC 错误：`-32000`（没登录）、
            //   `-32003`（额度用完，带 `data.resetsAt`）、`-32004`（过载）是标准码，其余
            //   仍是 `-32603`；每个都带 `data.failure = {code?, category, actions}`。
            // * 声明了 `session.notices` 后，请求重试是一条实时 `notice`，不再以
            //   `（模型请求失败：…）` 拼进回答。
            // * `_session/rewind` 对谁都开，由 `initialize` 顶层的
            //   `_meta.rewind.supported` 说明；更早的版本只给 AIR 客户端，所以拿不到。
            // * 提问表单的 `<id>_custom`「其他」字段给每个支持表单的客户端，带共用的
            //   `_meta._askUserQuestionCustomAnswer` 标记。
            // * 模型 / 推理档位条目不再带 `recommendedValue`，默认项看 `currentValue`。
            //
            // Keep `version` and `package` moving together: `version` is what
            // the agents list shows as the upgrade target beside the installed
            // version, so a drift leaves the Upgrade button installing one
            // version while the row keeps calling it stale.
            distribution: AgentDistribution::Npx {
                version: "0.15.0",
                package: "deepseek-acp@0.15.0",
                cmd: "deepseek-acp",
                args: &[],
                env: &[],
                // package.json declares `engines.node: ">=22.19.0"` (since
                // 0.10.0; `>=22` before).
                node_required: Some("22.19.0"),
            },
        },
        AgentType::Qoder => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "Qoder",
            description: "Alibaba's Qoder coding agent CLI (native ACP via --acp)",
            // `qoder --acp` is the CLI's OWN first-party ACP server (not a
            // community bridge): verified handshake advertises `loadSession`
            // plus the full `sessionCapabilities` set (list/resume/fork/close/
            // delete/additionalDirectories), image + embeddedContext prompts,
            // and MCP http+sse — so the resume rung and the codeg-mcp
            // companion work with no adapters in between. Auth is the qoder
            // account (`qoder login`, or the IDE's qoder-browser flow); there
            // is no API-key env to manage. Model, mode and reasoning effort
            // arrive through standard `configOptions`, so the composer
            // selectors need no per-agent code. The modes are default/
            // acceptEdits/auto/dontAsk/yolo, `yolo` being the one labelled
            // "Bypass Permissions" (`bypassPermissions` is accepted as an alias
            // for it, `plan` is rejected) — re-read live on 1.1.64, 1.1.65,
            // 1.1.67, 1.1.71, 1.1.72, 1.1.73, 1.1.74, 1.1.75, 1.1.81, 1.1.83,
            // 1.1.84, 1.1.86, 1.1.87, 1.1.88 and 1.1.89, and nothing in codeg
            // names them.
            // Session logs land as
            // `$QODER_CONFIG_DIR/projects/<encoded-cwd>/<sessionId>.jsonl`
            // (default `~/.qoder/...`) in the Claude-Code-style chunk-log
            // envelope, which `parsers::qoder` reads for history — including
            // the `custom-title` / `ai-title` records that carry the session's
            // name in plaintext (the sibling `<sessionId>/state.json` keeps its
            // own copy AES-GCM-encrypted under the machine key, so it is not
            // the source). `engines.node: ">=20.9.0"` (since 1.1.110;
            // `">=20.0.0"` before).
            //
            // 1.1.66 and 1.1.67 change only the two bundles and the version
            // strings (`postinstall.cjs` and the npm dispatcher are
            // byte-identical). A live A/B against 1.1.65 under the CLI's
            // `--fake-responses` replay gives identical `initialize`,
            // `session/new`, `set_mode` and config-option answers, and a
            // scripted turn writes the same transcript record types and
            // shapes; `/rename` still writes a plaintext `custom-title` record
            // (`ai-title` comes only from the interactive TUI, never an ACP
            // session). The one protocol change is in 1.1.67: the
            // `reasoning_effort` option moves from `category: "model"` to
            // `"thought_level"`. codeg needs nothing for it: the model-label
            // store finds the model selector by its `model` id first, the
            // composer's model-only handling (search, provider groups) never
            // applied to a short effort list, and saved preferences still
            // replay `model` before the effort.
            //
            // 1.1.68 through 1.1.71 change the bundles, the version strings and
            // the vendored qoder-security plugin (0.9.5 from 1.1.68, which keeps
            // its data in `~/.qodersec` whatever `QODERSEC_HOME` says);
            // `postinstall.cjs` and the npm dispatcher are still
            // byte-identical. A live A/B of 1.1.71 against 1.1.67 under
            // `--fake-responses` (a read, a write behind a permission request,
            // an `AskUserQuestion` form, a foreground sub-agent and `/rename`,
            // then `session/load` from a new process) gives identical answers,
            // update streams, load replay and transcript records once ids,
            // times and paths are normalized.
            //
            // 1.1.72 changes only the two bundles and the version strings: the
            // vendored qoder-security plugin is still the byte-identical 0.9.5,
            // and `postinstall.cjs`, the npm dispatcher and the macOS and Linux
            // ripgrep binaries are byte-identical (the Windows `rg.exe` differs
            // only in its signature: with the Authenticode table and PE
            // checksum stripped, the 1.1.71, 1.1.72 and 1.1.73 images are
            // identical). Its code changes sit outside the ACP layer (WebSearch
            // and VideoGenRetrieve move into the built-in `qoder-tools` plugin
            // and stay available over ACP, `/model` and `/release-notes` move
            // into the account plugin, the model catalog cache becomes
            // `catalog-v7`), and the ACP module is structurally unchanged. A
            // live A/B of 1.1.72 against 1.1.71 under `--fake-responses` (the
            // same scenario, with the `AskUserQuestion` form answered once with
            // an option and once with free text) gives identical answers,
            // update streams, load replay and transcript records once ids,
            // times, paths and the per-request `requestTokenAnchor` hashes are
            // normalized. The token-usage gate below and the `AskUserQuestion`
            // form handling are the same code in every release from 1.1.67 to
            // 1.1.75, and the config-dir resolution in every release from 1.1.67
            // to 1.1.74.
            //
            // 1.1.73 changes the two bundles, the version strings and how Qoder
            // Sites ships, and the ACP module is structurally unchanged.
            // `postinstall.cjs`, the npm dispatcher, qoder-security 0.9.5 and
            // the macOS and Linux ripgrep binaries are still byte-identical, and
            // `engines.node` is unchanged. Sites used to be a plugin running its
            // own MCP server and is now built in: every session, ACP ones
            // included, gets four `sites:*` skills (the advertised commands go
            // from 18 to 22, the transcript's skill listing from 11 to 15), and
            // the CLI creates `<config dir>/sites/{resources,sessions}`. A live
            // A/B of 1.1.73 against 1.1.72 under `--fake-responses` (the same
            // scenario) gives identical answers, update streams, load replay and
            // transcript records once ids, times, paths, `requestTokenAnchor`
            // hashes and `promptId`s are normalized, apart from those skills and
            // one field: a Bash result now carries `processStarted: true`, which
            // codeg does not read. On both versions a stdio MCP server sent in
            // `session/new` is started with the session and its tools reach the
            // model as `mcp__<server>__<tool>`.
            //
            // 1.1.74 changes the two bundles (`qodercli.js` and
            // `qoder-worker-runtime.mjs`) and the version strings.
            // `postinstall.cjs`, the npm dispatcher, qoder-security 0.9.5 and the
            // macOS and Linux ripgrep binaries are byte-identical, `engines.node`
            // is unchanged, and both versions answer `initialize` with
            // `protocolVersion: 1`. Unlike 1.1.72 and 1.1.73, it changes the ACP
            // agent itself. `session/new` now writes the session's transcript
            // before any prompt: null `active-leaf` markers,
            // `workspace-directories` and `worktree-state`. A session nobody
            // prompted, such as a draft codeg opened and left, therefore shows in
            // Qoder's own session list as "Empty conversation" and can be
            // loaded; 1.1.73 wrote nothing for it and refused the load.
            // `parsers::qoder` lists no transcript without content, so codeg's
            // history is unchanged. And a prompt whose run throws after it was
            // cancelled now answers `stopReason: "cancelled"` instead of
            // rejecting the request. A live A/B of 1.1.74 against 1.1.73 under
            // `--fake-responses` (the same scenario) gives identical answers,
            // update streams, load replay and transcript records once ids, times,
            // paths, `requestTokenAnchor` hashes and `promptId`s are normalized,
            // apart from a new `imagegen` skill (23 advertised commands) and
            // those leading `active-leaf` markers. A stdio MCP server sent in
            // `session/new` still starts with the session.
            //
            // 1.1.75 changes the two bundles and the version strings again.
            // `postinstall.cjs`, the npm dispatcher, qoder-security 0.9.5 and the
            // macOS and Linux ripgrep binaries are byte-identical (the Windows
            // `rg.exe` differs only in its signature), `engines.node` is
            // unchanged, and both versions answer `initialize` with
            // `protocolVersion: 1`. The change codeg follows is the home lookup:
            // 1.1.75 no longer falls back to `GEMINI_CLI_HOME`, so
            // `parsers::qoder` stopped reading it too (see
            // `resolve_qoder_config_dir`). A live A/B of 1.1.75 against 1.1.74
            // under `--fake-responses` (the same scenario, plus `session/resume`
            // from a new process, a prompt carrying `resource_link` files,
            // `session/fork` and a never-prompted session) gives identical
            // answers, update streams, load and resume replay, and transcript
            // records once ids, times, paths, `requestTokenAnchor` hashes and
            // `promptId`s are normalized. The one record that differs: a fork's
            // transcript now ends with an `active-leaf` marker on its last
            // message, and `parsers::qoder` shows both versions' forks the same.
            // A stdio MCP server sent in `session/new` still starts with the
            // session.
            //
            // 1.1.81 follows 1.1.76 to 1.1.80, which codeg skipped. It changes
            // the two bundles and the version strings and adds
            // `bundle/codemode-worker.mjs`; `postinstall.cjs`, the npm
            // dispatcher, qoder-security 0.9.5 and the macOS and linux-x64
            // ripgrep binaries are byte-identical (linux-arm64's is now a
            // static musl build, and the Windows `rg.exe` differs only in its
            // signature), and `engines.node` is unchanged. The bundle's ACP
            // agent is a rewrite from 1.1.76. From 1.1.76 to 1.1.80 Bypass
            // Permissions could not be selected: `setSessionMode` mapped the
            // `bypassPermissions` alias to `yolo` and handed that to a
            // permission manager that accepts only `bypassPermissions`, so
            // `session/set_mode` and the `mode` config option answered -32603
            // "unknown permission_mode: yolo". 1.1.81 maps it back first, and
            // live both switch to `yolo` again and a Write under it asks
            // nothing. Against 1.1.75 under `--fake-responses`, 1.1.81 gives
            // the same answers, update streams, `AskUserQuestion` forms and
            // answers, commands, load and resume replay, config-dir cases and
            // token gate, and `parsers::qoder` shows its sessions, sub-agents
            // included, as it shows 1.1.75's, except that a fork now takes its
            // source's title. Its new Code Mode stays off unless
            // `QODER_ENABLE_CODE_MODE` is set or Qoder's config service turns
            // on `code_mode`.
            //
            // Three changes matter to codeg. The turn Qoder runs by itself when
            // a background sub-agent finishes after the prompt that launched it
            // has been answered is no longer streamed. 1.1.75 sends that turn's
            // reply; 1.1.80 and 1.1.81 run it and record it in the transcript
            // without sending codeg a frame (the rewrite dropped the agent's
            // task-notification turns), so the reply shows only once the
            // conversation is reopened (no ACP agent's out-of-turn activity is
            // followed). Re-check this on the next bump. 1.1.81 also waits only 5 seconds
            // for MCP servers before it answers `session/new`, where 1.1.75
            // waits 30 (`QODERCLI_MCP_INIT_BUDGET_MS` sets it): a server that
            // takes longer comes up later in the session, and a call to its
            // tools before then fails as not found. And it leaves a tool call
            // open when a Stop cancels the call's permission request, which
            // codeg then closes itself (`stopped_call_reports` in
            // `acp::connection`).
            //
            // 1.1.83 follows 1.1.82, which codeg skipped. It changes the two
            // bundles, `bundle/codemode-worker.mjs`, the version strings and
            // `postinstall.cjs`, and drops `bundle/proto/chat.proto` along with
            // the gRPC chat transport that loaded it. The npm dispatcher,
            // qoder-security 0.9.5 and the macOS and Linux ripgrep binaries are
            // byte-identical (the Windows `rg.exe` again differs only in its
            // signature), and `engines.node` is unchanged. Run by an npm that
            // runs install scripts, the new `postinstall.cjs` writes on macOS
            // what 1.1.81's did (the `QODER_DISPATCHER_PATH` block in the shell
            // rc files, `~/.qoder/entry/qoder`); on Windows it now reads the
            // user PATH through `reg export` and writes it back with its
            // original value type, where 1.1.81 rewrote it as `REG_EXPAND_SZ`
            // and could garble a PATH with Chinese directory names under a
            // non-UTF-8 code page. 1.1.83 no longer replays `--fake-responses`
            // model output (every prompt then fails with `Session model "auto"
            // is unavailable in ModelProvider.`), so the A/B against 1.1.81
            // stops short of a model turn. Up to there, `initialize`
            // (`protocolVersion: 1`), `session/new`, the modes and config
            // options, `set_mode` and `set_config_option` (`bypassPermissions`
            // still lands on `yolo`, `plan` is still refused), the 23 commands,
            // `/rename`, a prompt carrying `resource_link` files, a
            // never-prompted session, the config-dir cases, a stdio MCP server
            // starting within the same 5-second budget, and loading, resuming
            // and forking a session 1.1.81 wrote all match once ids, times and
            // paths are normalized. `auto` no longer needs a classifier model
            // to be selected, and user records gain `businessIdentity` and
            // `businessModelKey`, which `parsers::qoder` does not read. With
            // minified names stripped, the code of the ACP update pump, the
            // permission requests, the `AskUserQuestion` form and answer, the
            // token gate and the config-dir resolution is unchanged from
            // 1.1.81, so the background sub-agent turn and the call a Stop
            // leaves open should behave as above; re-check both live on the
            // next bump. New in the session code are size budgets for reading a
            // transcript back (64 MiB, 50,000 entries, 8 MiB a line), beyond
            // which a resume answers "Transcript resume failed: …", and a check
            // that fails every prompt whose session model is missing from the
            // model catalog.
            //
            // 1.1.84 changes the two bundles, `bundle/codemode-worker.mjs`, the
            // version strings and `postinstall.cjs` (two added copyright comment
            // lines). The npm dispatcher, qoder-security 0.9.5 and the macOS and
            // Linux ripgrep binaries are byte-identical (the Windows `rg.exe`
            // again differs only in its signature), and `engines.node` is
            // unchanged. It still does not replay `--fake-responses`, and
            // without a Qoder login no model, not even a custom provider's, is
            // reachable over ACP, so the A/B against 1.1.83 again stops short of
            // a model turn. Up to there, `initialize` (`protocolVersion: 1`),
            // `session/new`, the modes and config options, `set_mode` and
            // `set_config_option` (`bypassPermissions` lands on `yolo`, `plan`
            // is refused), the 23 commands, `/rename`, a prompt carrying
            // `resource_link` files, a never-prompted session, the config-dir
            // cases, a stdio MCP server starting within the same 5-second
            // budget, and loading, resuming and forking a session 1.1.83 wrote
            // all match once ids, times and paths are normalized. With minified
            // names stripped, the ACP agent (only how it builds its name and
            // title changed, to the same values), the permission and elicitation
            // code, the token gate and the config-dir resolution are unchanged,
            // so the background sub-agent turn and the call a Stop leaves open
            // should still behave as above; neither was re-checked live. The
            // limits on reading a transcript back are gone (every default is now
            // unlimited), and child processes, MCP servers among them, now also
            // inherit six `CLI_BRAND_*` variables.
            //
            // One change needs codeg. MCP lazy loading is now on unless a
            // settings source sets `mcp.lazyLoad`: every session then logs
            // `lazy=true`, the model is handed `mcp_list` / `mcp_get` /
            // `mcp_call` instead of the servers' tools (all but those marked
            // `alwaysLoad`), and the transcript gains
            // an `mcp_lazy_tools_delta` reminder to reach them through
            // `mcp_call`, a call that names no tool codeg can see. So codeg
            // launches Qoder with `--settings '{"mcp":{"lazyLoad":false}}'`
            // (`QODER_LAUNCH_SETTINGS` in `acp::connection`), which brings back
            // `lazy=false` and 1.1.83's transcript. On Windows the launch first
            // resolves past the cmd wrappers `qoder` points at — they strip
            // inline JSON's quotes on the way to the CLI — and spawns the real
            // CLI directly (see `acp::qoder`). An option `qoder --acp` does
            // not know makes it exit, but each release tried from 1.1.0 to
            // 1.2.3 (1.1.0, 1.1.30, 1.1.50, 1.1.64, 1.1.75, 1.1.81, 1.1.83,
            // 1.1.84, 1.1.86, 1.1.87, 1.1.88, 1.1.89, 1.1.91, 1.1.98, 1.1.100,
            // 1.1.103, 1.1.104, 1.1.105, 1.1.106, 1.1.107, 1.1.112, 1.2.1,
            // 1.2.3) takes the flag, and 1.1.30 and 1.1.64 open sessions with it
            // as without it.
            //
            // 1.1.86 follows 1.1.85, which codeg skipped. Both change only the
            // two bundles and the version strings: `postinstall.cjs`, the npm
            // dispatcher, `bundle/codemode-worker.mjs`, qoder-security 0.9.5 and
            // the macOS and Linux ripgrep binaries are byte-identical (the
            // Windows `rg.exe` again differs only in its signature), and
            // `engines.node` and the dependencies are unchanged. 1.1.85 changes
            // only login and BYOK model-list code outside the ACP layer. In
            // 1.1.86 the ACP agent also takes extra directories as
            // `_meta.additionalRoots` and ignores a `null` list, neither of
            // which codeg sends. A permission request for a call Qoder will not
            // let the user save now offers only allow-once and reject, and
            // refuses any other answer; codeg answers with an option from the
            // offered list. Qoder's permission engine is rebuilt per session,
            // with organization policy able to disable a mode. It still does not
            // replay `--fake-responses` and still reaches no model without a
            // Qoder login, so the A/B against 1.1.84 again stops short of a
            // model turn. Up to there, launched as codeg launches it,
            // `initialize` (`protocolVersion: 1`), `session/new`, the modes and
            // config options, `set_mode` and `set_config_option`, the 23
            // commands, `/rename`, a prompt carrying `resource_link` files, a
            // never-prompted session, the config-dir cases, a stdio MCP server
            // starting within the same 5-second budget, and loading, resuming
            // and forking a session 1.1.84 wrote all match once ids, times and
            // paths are normalized, and so do the transcripts. Every session
            // still logs `lazy=false` with the flag above and no transcript
            // carries `mcp_lazy_tools_delta`. With minified names stripped, the
            // lazy-load gate, the `mcp__<server>__<tool>` naming, the
            // `AskUserQuestion` form and answer, the token gate, the compaction
            // records and the config-dir resolution are unchanged. The
            // background sub-agent turn and the call a Stop leaves open were
            // again not re-checked live.
            //
            // 1.1.87 again changes only the two bundles and the version
            // strings, with the same files byte-identical as above and the
            // Windows `rg.exe` again differing only in its signature. The
            // inline `--settings` JSON is now kept in memory instead of being
            // written to a `qoder-settings-<hash>.json` temp file, and is parsed
            // and validated as before. A turn budget that Qoder's own service
            // can switch on for its hosted models adds `attachment` records
            // (`turn_budget_guidance` and others) that `parsers::qoder` does
            // not render; it could not be triggered without a login. With
            // minified names stripped, the ACP agent's 53 methods, its
            // `sessionUpdate` kinds and `session/*` methods, the permission
            // option filtering and `_meta.additionalRoots` are unchanged. The
            // A/B against 1.1.86 stops short of a model turn for the same two
            // reasons, and up to there the same requests, transcripts and
            // config-dir cases match, as do loading, resuming and forking a
            // session 1.1.86 wrote. Every session logs `lazy=false` with the
            // flag.
            //
            // 1.1.88 again changes only the two bundles and the version
            // strings, with the same files byte-identical as above and the
            // Windows `rg.exe` again differing only in its signature. Qoder's
            // changelog lists a new title-generation prompt and two TUI fixes
            // (MCP tools after `/new` or `/clear`, prompt suggestions); the rest
            // is telemetry, enterprise BYOK inference that needs an enterprise
            // login, and skill and hook error handling. With minified names
            // stripped, the ACP agent's 53 methods, its `sessionUpdate` kinds
            // and `session/*` methods, the transcript record types (the turn
            // budget attachments included; only the budget's prompt text
            // changed), the compaction records, the permission options and the
            // lazy-load gate are unchanged. The A/B against 1.1.87 again stops
            // short of a model turn for the same two reasons, and up to there
            // the same requests, transcripts and config-dir cases match, as do
            // loading, resuming and forking a session 1.1.87 wrote. Every
            // session logs `lazy=false` with the flag.
            //
            // 1.1.89 changes the two bundles, the version strings and the
            // vendored qoder-security plugin (0.9.5 to 0.9.6, whose bootstrap
            // now checks the downloaded scanner against a SHA-256 manifest and
            // refuses it without one). `postinstall.cjs`, the npm dispatcher,
            // `bundle/codemode-worker.mjs` and the macOS and Linux ripgrep
            // binaries are byte-identical (the Windows `rg.exe` again differs
            // only in its signature), and `engines.node`, the `bin` map and the
            // dependencies are unchanged. With minified names stripped, the
            // ACP agent and the 150 KB around it are unchanged apart from one
            // entry in the capability list it reports to Qoder's own SDK
            // (`goal_max_turns_unlimited_v1`: `/goal --turns -1` now means no
            // turn limit). The rest is outside the ACP layer: enterprise BYOK
            // providers connected directly also take the `openai-responses`
            // format and are checked directly, server-side experiments also
            // apply to the SDK surface and are re-applied before each main-model
            // request, and the bundled `sdk` and memory skills can no longer be
            // invoked by the model on its own (users still can). Launched as
            // codeg launches it, against 1.1.88 on the same login, `initialize`
            // (`protocolVersion: 1`, the same capabilities and
            // `_meta.qoder.promptQueueing`), `session/new` (the five modes, the
            // `mode` and `model` options) and the command list match apart from
            // `security-scan`'s description, every session logs `lazy=false`,
            // and 1.1.89 lists and loads a session 1.1.88 wrote. No model turn
            // was run, so the background sub-agent turn and the call a Stop
            // leaves open were again not re-checked live.
            //
            // 1.1.91 follows 1.1.90, which codeg skipped (1.1.90 changes only
            // the two bundles and the version strings; its fix to reading old
            // sessions still loads, resumes and forks a 1.1.89 session as
            // 1.1.89 does). 1.1.91 also changes `bundle/codemode-worker.mjs`
            // and `postinstall.cjs` (a literal moved into a variable), and adds
            // `bundle/worker-runtime.mjs`, which the CLI does not reference,
            // and a `bundle/qoder` copy of the built-in skills; the npm
            // dispatcher, qoder-security 0.9.6, `engines.node`, the
            // dependencies and the macOS and Linux ripgrep binaries are
            // unchanged (the Windows `rg.exe` again differs only in its
            // signature). Its MCP client first sends each stdio server
            // `server/discover`; when the server answers "method not found", as
            // codeg-mcp does, Qoder stops that process and starts a second one
            // for the usual `initialize`, so codeg-mcp runs twice per session,
            // the first copy for a few milliseconds and before any tool call.
            // Without a Qoder login no session opens at all now, even under
            // `--fake-responses`, so the A/B against 1.1.89 stops at
            // `initialize` (`protocolVersion: 1`, the same capabilities and
            // `promptQueueing`), which matches; `session/new` and
            // `session/list` answer the same "Authentication required" as
            // before, and every session logs `lazy=false` with the flag. With
            // minified names stripped, the ACP agent differs in three methods,
            // none reaching codeg: `authenticate` rejects every method (codeg
            // sends it to Qoder never), `prompt` uses a client-sent `messageId`
            // if there is one (codeg sends none), and opening a session no
            // longer refreshes the account status. A failed prompt's error may
            // now carry the provider's HTTP status as its code, with a fixed
            // text for 429; codeg branches on neither. Its update kinds,
            // `session/*` methods, modes, config option ids, permission
            // options, `AskUserQuestion` form, `_meta.qoder.toolName`, the
            // lazy-load gate and the config-dir resolution read the same in the
            // bundle; the session-level frames were not re-run live on 1.1.91.
            //
            // 1.1.98 follows 1.1.92 to 1.1.97, which codeg skipped (audited
            // 2026-11-26). From 1.1.94 a sub-agent the model starts without
            // setting `run_in_background` runs in the background ("Changed the
            // default Subagent execution strategy to run in the background";
            // the Agent tool's `executeLocal` gains `void
            // 0===this.params.run_in_background`, and its description tells
            // the model to leave agents in the background unless its very next
            // step needs the result). The prompt then ends at the launch, and
            // when the sub-agent finishes Qoder runs the turn that reports its
            // result by itself, streaming it as ordinary `session/update`s with
            // no prompt pending (read in the 1.1.91 and 1.1.98 bundles; the
            // ACP layer that does it is token-identical between them, so the
            // 1.1.81 note above that such turns send no frame no longer holds).
            // codeg follows no ACP agent's out-of-turn activity and the
            // frontend drops such deltas, so that reply would show only after
            // the conversation is reopened. codeg therefore launches Qoder with
            // `QODER_ENABLE_AGENT_SESSIONS=0`, the one input of that default:
            // `function uE(){return"0"!==process.env[ese]}` with `ese =
            // fo("ENABLE_AGENT_SESSIONS")` gates the background branch in
            // `executeLocal`, and no settings key, CLI option or ACP capability
            // feeds it. With it every sub-agent runs in the foreground and
            // reports in the same prompt, and the model is no longer offered
            // `run_in_background` or `name` (the tool description says agent
            // sessions are disabled and all agents run synchronously);
            // `/subtask`, background forks and named teammates go with it. That
            // is stricter than 1.1.91, where an agent the model asked to run in
            // the background did, but such a reply also showed only on reopen
            // there. 1.1.91 already reads the variable the same way. A user who
            // wants background agents back sets `QODER_ENABLE_AGENT_SESSIONS=1`
            // in the agent's env settings (`merge_agent_env`). Launched as codeg
            // launches it, 1.1.98 answers `initialize` like 1.1.91
            // (`protocolVersion: 1`), refuses `session/new` and `session/list`
            // with the same "Authentication required" (and "Not logged in"
            // under `--fake-responses`), still probes stdio MCP servers with
            // `server/discover`, and logs `lazy=false`, with the variable set or
            // not; the ACP agent's 65 members, its update kinds and the
            // config-dir resolution read the same in the bundle. 1.1.97 parks a
            // stdio MCP server that fails to connect until its config changes
            // (HTTP servers retry with a 30 s to 300 s backoff); the rest of
            // 1.1.97 and 1.1.98 (model-switch hooks, `-p` and CodeMode
            // background fixes, TUI fixes) stays away from codeg. Without a
            // Qoder login no session opens, so no sub-agent was run live.
            //
            // 1.1.100 follows 1.1.99, which codeg skipped (audited
            // 2026-11-28). Both change the three bundles and the version
            // strings; 1.1.100 also adds a built-in PDF reader
            // (`bundle/pdf-process.mjs` and a 5.3 MB PDFium
            // `pdfium.esm.wasm`, most of its 6.8 MB growth), which Read runs as
            // a short-lived Node child for `.pdf` files. `postinstall.cjs`, the
            // npm dispatcher, `engines.node`, the `bin` map, the dependencies
            // and the macOS and Linux ripgrep binaries are unchanged.
            // `QODER_ENABLE_AGENT_SESSIONS=0` still keeps sub-agents in the
            // foreground: the resolver (`function zE(){return"0"!==
            // process.env[Oae]}`, `Oae = yo("ENABLE_AGENT_SESSIONS")`) and the
            // Agent tool from its schema to `executeLocal` are token-identical
            // to 1.1.98, and no new input feeds that branch. Launched as codeg
            // launches it, 1.1.100 answers `initialize` exactly like 1.1.98
            // (`protocolVersion: 1`), refuses `session/new` and `session/list`
            // with the same "Authentication required" (and "Not logged in"
            // under `--fake-responses`), starts the stdio MCP server handed
            // over on `session/new` after a `server/discover` probe, and logs
            // `lazy=false` with the `--settings` flag (`lazy=true` without it).
            // With minified names stripped, the ACP agent's 65 members differ
            // only in telemetry and in `forkSession` no longer refusing a
            // session over the resume size limit; the modes, config options,
            // permission options, `fs`/`terminal` calls, update kinds and
            // config-dir resolution read the same. Edit no longer requires a
            // prior Read (it reads the file from disk, not over
            // `fs/read_text_file`). The Workflow tool, which the model calls
            // only when the user asks for a workflow ("ultracode" and the
            // like), still runs in the background and reports out of turn, as
            // it did in 1.1.98: `QODER_ENABLE_AGENT_SESSIONS` does not cover it,
            // and 1.1.100's new `QODER_FEATURE_WORKFLOWS_DISABLE=1`, which
            // codeg does not set, would remove it with the `/workflows`
            // commands and workflow skills. Without a Qoder login no session
            // opens, so no model turn was run live.
            //
            // 1.1.103 follows 1.1.101 and 1.1.102, which codeg skipped (audited
            // 2026-12-01). The three change the bundles (`qodercli.js`, the two
            // worker runtimes and `pdf-process.mjs`) and the version strings,
            // and 1.1.101 also `bundle/codemode-worker.mjs`; `postinstall.cjs`,
            // the npm dispatcher, qoder-security 0.9.6, the PDFium wasm,
            // `engines.node`, the `bin` map, the dependencies and the macOS and
            // Linux ripgrep binaries are unchanged (the Windows `rg.exe` again
            // differs only in its signature). With minified names stripped,
            // the 270 KB of ACP code that ends with the agent class differs
            // from 1.1.100 in one telemetry field, and the
            // `QODER_ENABLE_AGENT_SESSIONS` resolver (`function th(){return"0"
            // !==process.env[nce]}`, `nce = ko("ENABLE_AGENT_SESSIONS")`), the
            // Agent tool's background branch, the `AskUserQuestion` form, the
            // token gate, the lazy-load gate and the config-dir resolution read
            // the same. Launched as codeg launches it, 1.1.103 answers
            // `initialize` exactly like 1.1.100 (`protocolVersion: 1`), takes
            // `--settings` (and still exits on an option it does not know),
            // refuses `session/new` and `session/list` with the same
            // "Authentication required" (and "Not logged in" under
            // `--fake-responses`), starts the stdio MCP server handed over on
            // `session/new` after a `server/discover` probe, and logs
            // `lazy=false` with the flag (`lazy=true` without it). Transcripts
            // gain two attachment kinds `parsers::qoder` does not render:
            // `teammate_mailbox` (named teammates, which
            // `QODER_ENABLE_AGENT_SESSIONS=0` turns off) and
            // `async_hook_response` (async hooks). A turn of a `/goal` session
            // that ends while background work is still running no longer
            // counts against the goal, which continues when that work reports
            // back, out of turn like the Workflow tool above (read in the
            // bundle and changelog). Without a Qoder login no session opens, so
            // no model turn was run live.
            //
            // 1.1.104 changes the bundles (`qodercli.js`, the two worker
            // runtimes, and `pdf-process.mjs` only in its version string) and
            // the version strings; `postinstall.cjs`, the npm dispatcher,
            // `bundle/codemode-worker.mjs`, qoder-security 0.9.6, the PDFium
            // wasm, `engines.node`, the `bin` map, the dependencies and the
            // macOS and Linux ripgrep binaries are unchanged (the Windows
            // `rg.exe` again differs only in its signature), and Qoder's
            // changelog has no entry for it yet. With minified names stripped,
            // the ACP agent changes in one place: `prompt` now reads the
            // session's credit tally after the turn and adds it as
            // `_meta.quota` (`{total_credits, credits_by_model}`, or
            // `{credits_history_incomplete: true}`) to the response and to the
            // error of a rejected prompt. codeg reads neither tally (Qoder's
            // prompt usage stays unsupported in `acp::reported_usage`), but it
            // shows a rejection's `data` after its message, so "Rate limit
            // exceeded. Try again later." would read on with that JSON once
            // the session has spent credits; `agent_error_text` leaves `_meta`
            // out. The `QODER_ENABLE_AGENT_SESSIONS` resolver (`function th(){
            // return"0"!==process.env[oce]}`, `oce =
            // ko("ENABLE_AGENT_SESSIONS")`), the Agent tool, the
            // `AskUserQuestion` form, the modes, the token gate, the lazy-load
            // gate, the config-dir resolution and the transcript record types
            // read the same. The rest stays away from codeg: proxy,
            // DNS-fallback and BYOK connection changes
            // (`QODER_BYOK_CHECK_ENABLED=0` skips the BYOK check), restoring
            // files after compaction, enterprise MCP policy sync, AI-code
            // statistics, and the built-in `deep-research` workflow, which the
            // model can no longer start on its own. Launched as codeg launches
            // it, 1.1.104 answers `initialize` exactly like 1.1.103
            // (`protocolVersion: 1`), takes `--settings` (and still exits on an
            // option it does not know), refuses `session/new` and
            // `session/list` with the same "Authentication required" (and "Not
            // logged in" under `--fake-responses`), starts the stdio MCP server
            // handed over on `session/new` after a `server/discover` probe,
            // logs `lazy=false` with the flag (`lazy=true` without it), and
            // keeps its config dir where 1.1.103 does under `QODER_CONFIG_DIR`,
            // `QODER_CLI_HOME`, `QODER_CONFIG_DIR_NAME` and `GEMINI_CLI_HOME`.
            // Without a Qoder login no session opens, so no model turn was run
            // live.
            //
            // 1.1.106 follows 1.1.105, which codeg skipped (audited
            // 2026-12-05). Both change the bundles (`qodercli.js`, the two
            // worker runtimes and `pdf-process.mjs`, whose log 1.1.105 starts
            // rotating at 50 MiB) and the version strings; `postinstall.cjs`,
            // the npm dispatcher, `bundle/codemode-worker.mjs`, qoder-security
            // 0.9.6, the PDFium wasm, `engines.node`, the `bin` map, the
            // dependencies and the macOS and Linux ripgrep binaries are
            // unchanged (the Windows `rg.exe` again differs only in its
            // signature). With minified names stripped, the ACP agent class
            // (67 members) and the 300 KB of ACP code before it are unchanged
            // in 1.1.106 and differ in 1.1.105 only in how a stopped Monitor
            // task is ended; the `QODER_ENABLE_AGENT_SESSIONS` resolver
            // (`function th(){return"0"!==process.env[gce]}`, `gce =
            // ko("ENABLE_AGENT_SESSIONS")`), the token gate, the lazy-load
            // gate, the `mcp__<server>__<tool>` naming, the `_meta.quota`
            // tally, the text Qoder records for a stopped call, the
            // config-dir resolution and the transcript record types read the
            // same. One change reaches codeg-mcp. From 1.1.105 Qoder keeps
            // the stdio MCP server it probed with `server/discover` for the
            // `initialize` that follows a "method not found", so codeg-mcp
            // runs once per session again (1.1.91 to 1.1.104 started it
            // twice), and it ends a server by signalling its process tree
            // (SIGTERM, then SIGKILL) instead of closing its stdin, through a
            // detached `node --eval` helper that also kills the servers when
            // Qoder itself dies and then exits. codeg-mcp therefore no longer
            // sees stdin close, but codeg ends Qoder's whole process tree on
            // disconnect, helper included, as before, and its
            // `cancel_by_parent` cascade settles delegations either way.
            // Compaction now first records the messages it has not yet
            // written (the changelog's lost tool results on resume),
            // background-task status attachments are written between turns,
            // and project AGENTS.md and rules files are injected only up to a
            // cap (24 KiB a file and 32 KiB in all; 8 and 16 KiB for rules;
            // the global AGENTS.md codeg edits is not capped), all of which
            // `parsers::qoder` reads as before. The rest stays away from codeg:
            // stream errors prefixed in English instead of Chinese, a proxy
            // 403 retry fix, Monitor capped at 30 minutes, musl installer
            // packages, plugin MCP servers shared across sessions, and a fix
            // for requests with thinking off. Launched as codeg launches them,
            // 1.1.105 and 1.1.106 answer `initialize` exactly like 1.1.104
            // (`protocolVersion: 1`), take `--settings`, refuse `session/new`
            // and `session/list` with the same "Authentication required" (and
            // "Not logged in" under `--fake-responses`), start the stdio MCP
            // server handed over on `session/new` and log `lazy=false` with
            // the flag; 1.1.106 also still exits on an option it does not
            // know, logs `lazy=true` without the flag and keeps its config dir
            // where 1.1.104 does under `QODER_CONFIG_DIR`, `QODER_CLI_HOME`,
            // `QODER_CONFIG_DIR_NAME` and `GEMINI_CLI_HOME`. Without a Qoder
            // login no session opens, so no model turn was run live.
            //
            // 1.1.107 changes the bundles (`qodercli.js`, the two worker
            // runtimes, and `pdf-process.mjs` only in its version string) and
            // the version strings; `postinstall.cjs`, the npm dispatcher,
            // `bundle/codemode-worker.mjs`, qoder-security 0.9.6, the PDFium
            // wasm, `engines.node`, the `bin` map, the dependencies and the
            // macOS and Linux ripgrep binaries are unchanged (the Windows
            // `rg.exe` again differs only in its signature). With minified
            // names stripped, the ACP agent class (67 members) and the 400 KB
            // of ACP code before it are unchanged, and the
            // `QODER_ENABLE_AGENT_SESSIONS` resolver
            // (`function nh(){return"0"!==process.env[mce]}`,
            // `mce = ko("ENABLE_AGENT_SESSIONS")`), the Agent tool's background
            // branch, the token gate, the lazy-load gate, the `_meta.quota`
            // tally, the config-dir resolution and the transcript record types
            // read the same. Most of the change is the agent loop's
            // output-limit recovery: a response that stops at `max_tokens` is
            // now retried once with the output limit doubled (at most 128000
            // tokens) behind Qoder's "Output token limit hit" continuation
            // prompt (1.1.106 either re-sent it with a raised limit or added
            // that prompt up to twice). The prompt is still an `isMeta` user
            // record, which `parsers::qoder` hides, and a turn that cannot
            // recover still fails with the same "The model reached its output
            // token limit" error. The rest stays away from codeg: session
            // teardown that frees memory when SDK and ACP sessions close, skill
            // marketplace metadata, hook and telemetry attribution, enterprise
            // policy sync every 10 minutes instead of 30, the BYOK
            // context-window override and prompt-too-long retry, and compaction
            // frames in headless JSON output. Launched as codeg launches it,
            // 1.1.107 answers `initialize` exactly like 1.1.106
            // (`protocolVersion: 1`), takes `--settings` (and still exits on an
            // option it does not know), refuses `session/new` and
            // `session/list` with the same "Authentication required" (and "Not
            // logged in" under `--fake-responses`), starts the stdio MCP server
            // handed over on `session/new` once, after a `server/discover`
            // probe, logs `lazy=false` with the flag (`lazy=true` without it),
            // and keeps its config dir where 1.1.106 does under
            // `QODER_CONFIG_DIR`, `QODER_CLI_HOME`, `QODER_CONFIG_DIR_NAME` and
            // `GEMINI_CLI_HOME`. Without a Qoder login no session opens, so no
            // model turn was run live.
            //
            // 1.1.112 follows 1.1.108 to 1.1.111, which codeg skipped (audited
            // 2026-12-15). All five change the bundles (`qodercli.js`, the two
            // worker runtimes and `pdf-process.mjs`) and the version strings,
            // and 1.1.110 also `bundle/codemode-worker.mjs` (Code Mode's
            // `describeTool`); `postinstall.cjs`, the npm dispatcher,
            // qoder-security 0.9.6, the PDFium wasm, the `bin` map and the
            // macOS and Linux ripgrep binaries are unchanged (the Windows
            // `rg.exe` again differs only in its signature). 1.1.110 moves to
            // sharp 0.35.5 and with it to `engines.node: ">=20.9.0"`, which
            // `node_required` follows. 1.1.112 adds koffi 3.5.0, which Qoder
            // loads only on Windows, to read its enterprise MDM policy from the
            // registry (1.1.107 ran `reg.exe`); a failure there is logged and
            // ignored, and koffi's install script only checks that the prebuilt
            // `@koromix/koffi-<platform>` package, which codeg's
            // `--include=optional` install brings along, loads (it builds from
            // source with CMake only when that fails). With minified names
            // stripped, the ACP agent class (67 members) is unchanged in all
            // five releases and the ACP code around it differs only in TUI and
            // headless-output code; the `QODER_ENABLE_AGENT_SESSIONS` resolver
            // (`function ih(){return"0"!==process.env[Xce]}`, `Xce =
            // no("ENABLE_AGENT_SESSIONS")`), the Agent tool's background
            // branch, the token gate, the lazy-load gate, the
            // `mcp__<server>__<tool>` naming, the `_meta.quota` tally, the
            // config-dir resolution, the transcript record types and the 58
            // attachment kinds read the same. One change reaches codeg-mcp.
            // From 1.1.111 a stdio MCP server gets half its connect timeout, at
            // most 5 seconds, to answer the `server/discover` probe; one that
            // has not answered by then is stopped and started again for a plain
            // `initialize`. Against a server that starts reading after 7
            // seconds, 1.1.112 ran two processes and had its tools after 12
            // seconds where 1.1.107 ran one and had them after 7. codeg-mcp
            // answers the probe at once, so it still runs once per session;
            // only a start slowed past 5 s (a first-run malware scan, say)
            // would run it twice, the first copy stopped before any tool call.
            // 1.1.110 also caps the server `instructions` Qoder injects
            // (`QODER_MAX_MCP_DESCRIPTION_LENGTH`); codeg-mcp sends none. The
            // rest stays away from codeg: enterprise multimodal models,
            // compaction that restores paths instead of tool output, rules from
            // plugins, `--mcp-config` surviving `/mcp reload`, Windows console
            // and Git Bash fixes, remote-control fixes,
            // `--forward-subagent-text` for headless stream-json and headless
            // memory extraction
            // (`QODER_MEMORY_HEADLESS_EXTRACTION_EVERY_N_TURNS`). Launched as
            // codeg launches it, 1.1.112 answers `initialize` exactly like
            // 1.1.107 (`protocolVersion: 1`), takes `--settings` (and still
            // exits on an option it does not know), refuses `session/new` and
            // `session/list` with the same "Authentication required" (and "Not
            // logged in" under `--fake-responses`), starts the stdio MCP server
            // handed over on `session/new` once, after a `server/discover`
            // probe, with the same `QODER_*` environment, logs `lazy=false`
            // with the flag (`lazy=true` without it), waits the same 5 seconds
            // for a slow MCP server before answering `session/new`, and keeps
            // its config dir where 1.1.107 does under `QODER_CONFIG_DIR`,
            // `QODER_CLI_HOME`, `QODER_CONFIG_DIR_NAME` and `GEMINI_CLI_HOME`.
            // Without a Qoder login no session opens, so no model turn was run
            // live.
            //
            // 1.2.1 follows 1.1.113, 1.1.114 and 1.2.0, which codeg skipped
            // (audited 2026-12-21). All four change the bundles (`qodercli.js`,
            // the two worker runtimes and `pdf-process.mjs`) and the version
            // strings, and 1.1.114 also `bundle/codemode-worker.mjs` and adds a
            // built-in `dataviz` skill under `bundle/qoder`; `postinstall.cjs`,
            // the npm dispatcher, qoder-security 0.9.6, the PDFium wasm,
            // `engines.node`, the `bin` map, the dependencies and the macOS and
            // Linux ripgrep binaries are unchanged (the Windows `rg.exe` again
            // differs only in its signature), so the minor version brings no
            // packaging change. With minified names stripped, the ACP agent
            // class goes from 67 to 72 members: five hooks
            // (`resolveNewSessionId`, `resolveForkSessionId`,
            // `decorateUserMessage`, `getCallContext`, `onThreadEvent`) whose
            // bodies return what 1.1.112 computed inline (a random UUID, the
            // message as built, nothing), which `newSession`, `forkSession`,
            // `executePrompt` and `createSessionState` now call; the
            // authenticated subclass the CLI runs (27 members) is unchanged and
            // overrides none of them. The `QODER_ENABLE_AGENT_SESSIONS`
            // resolver (`function Wm(){return"0"!==process.env[Wle]}`, `Wle =
            // No("ENABLE_AGENT_SESSIONS")`), the Agent tool's background
            // branch, the token gate, the lazy-load gate, the
            // `mcp__<server>__<tool>` naming, the config-dir resolution, the
            // `sessionUpdate` kinds and the `session/*` methods read the same.
            // Transcripts gain two attachment kinds, `model` (a reminder of the
            // model's identity, rewritten after a model switch) and `language`
            // (a reply-language preference), which `parsers::qoder` indexes and
            // does not render, like the other 58. From 1.1.114 an MCP tool
            // description longer than 4096 characters reaches the model cut to
            // 4096 and ending in "... [truncated]"
            // (`QODER_MAX_MCP_DESCRIPTION_LENGTH` moves the limit; `mcp_get`
            // under lazy loading allows 16384). codeg-mcp's longest,
            // `prefs_update`, has 2335, so none of codeg's is cut; an extension
            // tool with a longer description would be. 1.1.114 also names a
            // skill in a nested directory `/<dir>:<name>`; codeg installs
            // skills one level deep, so their names do not change. The rest
            // stays away from codeg: TUI and terminal-restore (OSC 7577) work,
            // BYOK and enterprise fixes, compaction and prompt-context changes,
            // `sed` writes now asking for approval in the default mode, a
            // PreToolUse hook's approval no longer skipped in Auto/Yolo,
            // Monitor watching WebSockets, and MCP OAuth renewal. Launched as
            // codeg launches it, 1.2.1 answers `initialize` exactly like
            // 1.1.112 apart from its version (`protocolVersion: 1`), prints the
            // same `--help`, takes `--settings` (and still exits on an option
            // it does not know), refuses `session/new` and `session/list` with
            // the same "Authentication required" (and "Not logged in" under
            // `--fake-responses`), starts the stdio MCP server handed over on
            // `session/new` once, after a `server/discover` probe, with the
            // same `QODER_*` environment, logs `lazy=false` with the flag
            // (`lazy=true` without it), waits the same 5 seconds for a slow MCP
            // server before answering `session/new`, and keeps its config dir
            // where 1.1.112 does under `QODER_CONFIG_DIR`, `QODER_CLI_HOME`,
            // `QODER_CONFIG_DIR_NAME` and `GEMINI_CLI_HOME`. The one
            // difference: an MCP server that connects only after its session
            // failed to open is now stopped at once, where 1.1.112 left it
            // running until Qoder exited. Without a Qoder login no session
            // opens, so no model turn was run live.
            //
            // 1.2.3 follows 1.2.2, which codeg skipped. Apart from the version
            // strings, 1.2.2 changes the bundles and `bundle/codemode-worker.mjs`,
            // and 1.2.3 the bundles and qoder-security (0.9.6 to 0.9.8, whose hook
            // now has a 60 second timeout and no longer asks about a scan on a
            // plain push). `postinstall.cjs`, the npm dispatcher, the macOS and
            // Linux ripgrep binaries, `engines.node` and the dependencies are
            // unchanged (the Windows `rg.exe` differs only in its signature). In
            // the bundles the ACP agent has the same members, the `sessionUpdate`
            // kinds and the environment variable names are the same sets, and the
            // `mcp__<server>__<tool>` naming, the config-dir resolution, the MCP
            // description limit, the `ENABLE_AGENT_SESSIONS` and
            // `EXPOSE_TOKEN_USAGE` gates and the title records read the same.
            // Launched as codeg launches it, 1.2.3 gives every result listed for
            // 1.2.1 above, the late MCP server's stop included. The release notes
            // name only work inside the CLI: `/review` levels, `@` completion,
            // skill prompts, auto-compaction no longer misfiring in a forked long
            // session, MCP services held back until sign-in, WebFetch through a
            // proxy, and TUI fixes. Without a Qoder login no session opens, so no
            // model turn was run live.
            //
            // 1.2.4 changes only the three bundles, `pdf-process.mjs` and the
            // version strings (and the signature of the Windows `rg.exe`). With
            // the bundle's string obfuscation, whose key changes every build,
            // undone, the ACP agent has the same members and code, and the
            // `sessionUpdate` kinds, `session/*` methods, environment variable
            // names and command-line flags are the same sets. Launched as codeg
            // launches it, 1.2.4 gives every result listed for 1.2.1 above, the
            // late MCP server's stop included. Without a Qoder login no session
            // opens, so no model turn was run live.
            //
            // 1.2.5 changes the three bundles, `pdf-process.mjs`, two built-in
            // skills' texts, the license list and `package.json`, where the
            // `koffi` dependency gives way to two optional Windows-only
            // packages (`@koromix/koffi-win32-x64` and `-arm64`), so macOS and
            // Linux installs lose that package and its install script. Compared
            // as above, the ACP agent has the same members and code, and the
            // `sessionUpdate` kinds, `session/*` methods and environment
            // variable names are the same sets; one flag is new,
            // `--associate-account`. By its source a synchronous
            // `PreModelSwitch` hook of the user's can now refuse a model change
            // (`MODEL_SWITCH_BLOCKED_BY_HOOK`). Launched as codeg launches it,
            // 1.2.5 gives every result listed for 1.2.1 above. Without a Qoder
            // login no session opens, so no model turn was run live.
            //
            // `QODER_EXPOSE_TOKEN_USAGE` turns OFF qoder's own token-count
            // redaction, and without it every qoder session reports zero tokens
            // everywhere codeg can see. The CLI passes each response's usage
            // through a sanitizer that keeps the real counters only when the
            // model came from a BYO/custom provider or that env is truthy
            // (`1`/`true`/`yes`); otherwise it rewrites `input_tokens`,
            // `output_tokens` and both cache counters to 0 before the usage
            // reaches the transcript, leaving `credits` and
            // `context_usage_ratio` as the only surviving signal. Its own
            // process log is redacted by the same pass, so the zeros there are
            // not evidence that the backend returned none. Verified on the
            // 1.1.54 bundle: `-p` with the env set writes
            // `input_tokens: 2803, output_tokens: 19` where the default run
            // writes zeros.
            //
            // The name is assembled at runtime from a prefix (`QODER_`, which
            // through 1.1.83 could also be `QODERCN_`): `Sr(A) = `${vv}${A}``
            // and `ebA = Sr("EXPOSE_TOKEN_USAGE")` in 1.1.54, `yr` / `CRA` in
            // 1.1.67, `Dr` / `qMA` in 1.1.71, `yr` / `VMA` in 1.1.72, `Or` /
            // `m1A` in 1.1.73, `Or` / `_1A` in 1.1.74, `Lr` / `xGA` in 1.1.75,
            // `xr` / `K4A` in 1.1.81, `Ii` / `POA` in 1.1.83, `ki` / `ROA` in
            // 1.1.84, `Ri` / `QJA` in 1.1.86, `wi` / `bJA` in 1.1.87, `yi` /
            // `w9A` in 1.1.88, `yi` / `k9A` in 1.1.89, `xo` / `vtn` in
            // 1.1.91, `fo` / `ijt` in 1.1.98, `yo` / `Zjt` in 1.1.100, `ko` /
            // `K8t` in 1.1.103, `ko` / `e1t` in 1.1.104, `ko` / `U1t` in
            // 1.1.105, `ko` / `A4t` in 1.1.106, `ko` / `c4t` in 1.1.107,
            // `no` / `vVt` in 1.1.112, `No` / `aZt` in 1.2.1, `Fo` / `qKt` in
            // 1.2.3, `xo` / `QZt` in 1.2.4 and `bo` / `r5t` in 1.2.5 (the
            // minified names change every build), so grepping the bundle for
            // the full literal returns nothing — grep the bare suffix instead,
            // the same trap `parsers::qoder` documents for the config-dir vars.
            //
            // Registry env is only the base: `merge_agent_env` lets a per-agent
            // `runtime_env` override it, so a user who wants the redaction back
            // sets `QODER_EXPOSE_TOKEN_USAGE=0` in the agent's env settings.
            distribution: AgentDistribution::Npx {
                version: "1.2.5",
                package: "@qoder-ai/qodercli@1.2.5",
                cmd: "qoder",
                // The launch adds `--settings` after these (see 1.1.84 above).
                args: &["--acp"],
                env: &[
                    ("QODER_EXPOSE_TOKEN_USAGE", "1"),
                    // Sub-agents in the foreground (see 1.1.98 above).
                    ("QODER_ENABLE_AGENT_SESSIONS", "0"),
                ],
                // package.json declares `engines.node: ">=20.9.0"` (since
                // 1.1.110, which moved to sharp 0.35.5; `">=20.0.0"` before).
                node_required: Some("20.9.0"),
            },
        },
        AgentType::Antigravity => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "Google Antigravity",
            description: "Google's AI coding agent (native ACP via agy acp)",
            // `agy acp` is the Antigravity CLI's OWN ACP server — the entry
            // point Google documents for Zed/JetBrains/Xcode, and one the CLI
            // has shipped since 1.5.0 (`agy --help` lists `acp`). codeg
            // launches that subcommand rather than the standalone
            // `agy_acp_server` archive it used before:
            //
            //   * one install, one login. The CLI stores its credential in
            //     the system keyring and reuses it for `agy acp`; the
            //     standalone server kept a second credential under
            //     `<GEMINI_HOME>/antigravity-acp/` that had to be signed in
            //     again.
            //   * sessions land in `~/.gemini/antigravity-cli/conversations`
            //     (SQLite, the same schema the standalone server wrote), so
            //     the parser reads one tree.
            //
            // Verified handshake against 1.6.4 (the pin below): `agentInfo =
            // {name: "Antigravity ACP Server", version: "1.6.4"}`,
            // `loadSession`, `sessionCapabilities`
            // list/resume/close/additionalDirectories/fork, image, audio
            // (1.5.27+) and embeddedContext prompts, MCP http (1.5.26+),
            // `auth.logout`, three auth methods (the standalone server's four
            // less `oauth-business`, gone in 1.5.29), and the standard
            // `model` / `thought_level` / `mode` configOptions.
            // `session/new` succeeds without any settings.json when the CLI
            // is signed in; with no credential it fails `-32000
            // Authentication required`, and `agy acp --login` (1.5.0+) is
            // the terminal flow codeg's headless sign-in drives.
            //
            // 1.5.21, A/B against 1.5.20 on darwin-aarch64 (isolated HOME, a
            // local fake Gemini / OpenAI gateway, no Google account): the ACP
            // layer is the same code — all 1,294 functions in the
            // `cli/acp/*` packages keep their exact sizes — and `agy acp
            // --help`, `initialize`, `session/new` (configOptions, modes,
            // models, the eleven slash commands) and the `--login` prompt
            // text are unchanged. A scripted turn with an MCP server handed
            // over on `session/new` (read_file, run_command, write_file,
            // edit_file, the MCP tool, update_steps, invoke_subagent, then
            // `/compact`) sent the same frames and tool titles and wrote the
            // same trajectory: same step types and protobuf field paths,
            // `CHECKPOINT` on field 30, the sub-agent beside its parent, the
            // same `steps` schema. Each release `session/load`s the other's
            // sessions with the same replay. The trajectory proto gains one
            // `Step` arm, `config` (field 160, step type 141 `CONFIG`); no
            // probe saw one written, and the parser skips an arm it does not
            // know. The gateway path (Bearer key, `AGY_LLM_GATEWAY_MODELS`
            // grouping, base id + `reasoning_effort` per variant, the cached
            // auth-method routing, loopback past a dead proxy) and the MCP
            // tool budget (30 of 60 ~2 KB tools kept) are unchanged too.
            // New in the model's system prompt, `agy acp` included: a
            // `<cli_overrides>` block (no `sidecar://` links, no desktop-only
            // UI). Release notes: proxy-aware sign-in code exchange, ZWJ/ZWNJ
            // kept in prompts, a compaction fix after switching models.
            //
            // 1.5.22, A/B against 1.5.21 on darwin-aarch64 (isolated HOME, a
            // local fake Gemini / OpenAI gateway, no Google account): `agy acp
            // --help`, `initialize`, `session/new` (configOptions, modes,
            // models, the eleven slash commands), the `--login` prompt text,
            // the unauthenticated `-32000`, a cancel mid-command and mid-reply,
            // and an `ask_question` turn send the same frames. In the
            // `cli/acp/*` packages 8 of 1,294 functions changed size and one is
            // new (`permissionDiffContent`); what reaches codeg is the
            // permission preview. `edit_file` gained `Edits: [{Target,
            // Replacement}]`, several non-overlapping replacements applied
            // atomically in one call (1.5.21 rejects the argument), and
            // `request_permission` now previews it as one `diff` block per
            // edit, each holding just that edit's Target / Replacement. Its
            // completion frame still carries one whole-file diff and its
            // trajectory step has the same field paths as a single edit, so
            // `parsers::antigravity::canonical_file_tool_input` folds `Edits`
            // into one old/new pair joined with `HUNK_SEPARATOR` (live and
            // history alike), and the permission card joins the blocks the same
            // way. `update_steps` now arrives as one `tool_call` already
            // `completed`, with no update after it. A scripted turn with an MCP
            // server handed over on `session/new` (read_file, run_command,
            // write_file, edit_file single and multi, the MCP tool,
            // update_steps, invoke_subagent, then `/compact`) otherwise sent
            // the same frames and titles and wrote the same trajectory: same
            // step types and protobuf field paths, `CHECKPOINT` on field 30,
            // the sub-agent beside its parent, an unchanged trajectory proto.
            // Each release `session/load`s the other's sessions with the same
            // replay, the multi-edit included. The gateway path (Bearer key,
            // `AGY_LLM_GATEWAY_MODELS` grouping, base id + `reasoning_effort`
            // for the seven split-verified models, the cached auth-method
            // routing, loopback past a dead proxy), the MCP tool budget (26 of
            // 60 ~2 KB tools kept by both) and the updater behind
            // `AGY_CLI_DISABLE_AUTO_UPDATE` are unchanged. Release notes
            // otherwise: an `agy usage` subcommand, PowerShell 5.1 guidance,
            // sub-agent, hook and memory fixes.
            //
            // 1.5.25 (1.5.23 and 1.5.24 skipped), A/B against 1.5.22 on
            // darwin-aarch64 (isolated HOME, a local fake Gemini / OpenAI
            // gateway, no Google account). `initialize` gains
            // `sessionCapabilities.fork` (1.5.23) and
            // `_meta.antigravity.autoReview: true` (1.5.25); `agy acp --help`,
            // `session/new` (configOptions, modes, models, the eleven slash
            // commands), the `--login` prompt text, the unauthenticated
            // `-32000`, a cancel mid-command and mid-reply and an
            // `ask_question` turn send the same frames. The fork turns
            // `supports_fork` on by itself. Driven the way codeg drives it
            // (`session/fork` naming no MCP servers, `session/resume` of the
            // child with them, `session/close` of the parent, a prompt on the
            // child) it works: the child's model calls carry codeg-mcp's tools,
            // its trajectory holds the parent's steps and then its own, a fresh
            // process `session/load`s parent and child each with its own
            // history, and the child's `trajectory_metadata_blob` has no field
            // 5, so the parser does not take it for a sub-agent (the link is a
            // `parent_references` row it does not read). The request takes no
            // fork point: every fork is of the whole conversation, so "fork
            // from here" on an earlier reply forks at the tail. In
            // `accept-edits` the `tool_call_update` that settles each
            // permission, and the `request_permission` tool call, carry
            // `_meta.antigravity.autoReview` (`decision` approved / escalated,
            // `mode`, and a `trigger` on escalations other than protected
            // paths); codeg reads none of it. From 1.5.24, `default` and
            // `accept-edits` ask before reading or writing a protected
            // workspace path (measured on `.env`, which 1.5.22 read unasked in
            // both and wrote unasked in `accept-edits`);
            // `--dangerously-skip-permissions` still asks nothing. An unknown
            // `sessionId` on `session/prompt`, `set_model`, `set_mode`,
            // `set_config_option` and `session/fork` now answers `-32002`
            // "Session not found" (was `-32602`, same text), terminal for a
            // prompt either way. `run_command` results no longer open with the
            // harness's `Created At` / `Completed At` lines, live or on disk;
            // `strip_tool_timing_header` still cleans older steps. 1.5.24
            // imports a standalone `agy_acp_server` session by itself:
            // `session/list` includes `antigravity-acp/conversations`, and
            // `session/load` of such an id copies it into
            // `antigravity-cli/conversations` under the same id (its
            // `agency_tool_call` steps rewritten to the generic arm, field 140,
            // which the parser reads; the workspace backfilled into
            // `trajectory_metadata_blob`), leaves the original untouched and
            // drops a marker in `antigravity-cli/legacy_imported/`. A copy
            // `migrate_legacy_session_to_cli` already made is left
            // byte-for-byte as is, so that migration stays for older CLIs. A
            // scripted turn with an MCP server handed over on `session/new`
            // (read_file, run_command, write_file, edit_file single and multi,
            // the MCP tool, update_steps, invoke_subagent, then `/compact`)
            // otherwise sent the same frames and wrote the same step types and
            // field paths (`CHECKPOINT` on field 30, the sub-agent beside its
            // parent), and each release `session/load`s the other's sessions
            // with the same replay. The gateway path (`AGY_LLM_GATEWAY_MODELS`
            // grouping, base id + `reasoning_effort` for the seven
            // split-verified models, the cached auth-method routing, loopback
            // past a dead proxy), the MCP tool budget (26 of 60 ~2 KB tools
            // kept by both) and the updater behind
            // `AGY_CLI_DISABLE_AUTO_UPDATE` are unchanged. Release notes
            // otherwise: `/theme`, a system-proxy fallback when no
            // `HTTP(S)_PROXY` is set (loopback and `NO_PROXY` still bypass it),
            // `CLI_GRAPHICS` renamed `AGY_CLI_GRAPHICS` (codeg sets neither),
            // hook, Remote Control and swarm fixes.
            //
            // 1.5.26, A/B against 1.5.25 on darwin-aarch64 (isolated HOME, a
            // local fake Gemini / OpenAI gateway, no Google account). In the
            // `cli/acp/*` packages 13 of 1,384 functions changed size and 36
            // are new (MCP name reservation, eager servers, header parsing,
            // remote credentials); none went away. `initialize` gains
            // `mcpCapabilities.http: true` (1.5.25 advertised no
            // `mcpCapabilities`); codeg forwards no user server to agy (see
            // `load_mcp_servers_for_agent_with_env`), so only the MCP page's
            // transport note moves. Client MCP servers now load LAZILY by
            // default: the model gets one `call_mcp_tool` (`ServerName`,
            // `ToolName`, `Arguments`) and a `Lazy:` list of tool names, and
            // reads `<appDataDir>/mcp/<server>/<tool>.json` for a schema. Such
            // a call reaches codeg named `call_mcp_tool`, titled `MCP Tool
            // <tool>`, kind `execute`, with no server in the name — none of
            // codeg-mcp's cards, its read-only auto-allow or its tool
            // descriptions survive that. codeg therefore marks its own entry
            // `_meta.antigravity.forceAllToolsEager`
            // (`keep_antigravity_codeg_mcp_eager`), which brings the 1.5.25
            // shape back on `session/new`, on the `session/resume` of a fork's
            // child and on a later `session/load` alike: `mcp_codeg-mcp_<tool>`
            // declarations, the same frames and titles, the same trajectory,
            // and the same MCP tool budget (26 of 60 ~2 KB tools kept; lazy
            // lists all 60). 1.5.25 ignores the key. A wire server whose name
            // is also in `mcp_config.json` was hidden behind the file's
            // through 1.5.25; 1.5.26 loads both and renames the wire one
            // `<name>_<8 hex>` (a hash of its spec). The user-input step now
            // also records the session's MCP server specs (field 57, env
            // values included); the parser does not read it. `agy acp
            // --help`, `session/new` (configOptions, modes, models, the eleven
            // slash commands), the `--login` prompt text, the unauthenticated
            // `-32000`, a cancel mid-command and mid-reply, an `ask_question`
            // turn and the protected-path ask in `default` send the same
            // frames. A scripted turn with an MCP server handed over on
            // `session/new` (read_file, run_command, write_file, edit_file
            // single and multi, the MCP tool, update_steps, invoke_subagent,
            // then `/compact`) sent the same frames and wrote the same step
            // types and field paths, and each release `session/load`s the
            // other's sessions with the same replay. The gateway path
            // (`AGY_LLM_GATEWAY_MODELS` grouping, base id + `reasoning_effort`
            // for the seven split-verified models, the cached auth-method
            // routing, loopback past a dead proxy) and a signed-out `agy usage
            // --json` are unchanged. Release notes otherwise: `/credentials`
            // and other `--remote-agent` work, the model stream idle timeout
            // back to 5 minutes, JSON-RPC reader fixes (a last message without
            // a newline, case-varied `Content-Length`), transcript-log and
            // terminal hyperlink fixes.
            //
            // 1.5.28 (1.5.27 skipped), A/B against 1.5.26 on darwin-aarch64
            // (isolated HOME, a local fake Gemini / OpenAI gateway, no Google
            // account). In the `cli/acp/*` packages 52 functions are new, 6
            // went away and 188 changed size (audio and media prompts, a fork
            // point, step-keyed message ids). `initialize` differs by one
            // field, `promptCapabilities.audio: true` (1.5.27, which also
            // takes embedded `audio/*`, `video/*` and `application/pdf`
            // resources); codeg's composers send no audio block. Message and
            // thought chunks now carry a top-level `messageId`, `step-<n>`
            // with `n` the trajectory step's `idx`, live and on `session/load`
            // replay alike; codeg reads no chunk id. `session/fork` now
            // honours `_meta.jetbrains.air.fork.messageId` (the id alone:
            // `messageFingerprint` / `messageOccurrence` are ignored and a
            // `:segment:<n>` suffix is not stripped) and forks after the turn
            // that holds that step: a two-turn session forked at `step-1` gave
            // a child of steps 0–1 whose next prompt sent only the first
            // exchange, and an id that is not `step-<n>` or names no step
            // answers `-32602`. A conversation that has invoked a sub-agent
            // refuses every fork point (`-32603` "forking is not supported for
            // conversations that have invoked subagents") while a tail fork of
            // it still works, in both releases. codeg uses it: the parser names
            // each reply by its last step's `idx` (`agent_message_id` =
            // `step-<idx>`), `acp::fork::resolve_fork_point` sends that id
            // alone, and the tail reply forks bare (`requested_fork_point`),
            // so a conversation with a sub-agent still forks at its tail and
            // refuses, with agy's error, only an earlier reply; a running agy
            // older than 1.5.28 is refused a fork point
            // (`check_fork_point_support`) rather than forking at the tail
            // unasked. The CLI
            // gains top-level `agy login` / `agy logout`; `agy acp --help`, the
            // `agy acp --login` prompt text and the unauthenticated `-32000`
            // are unchanged. `session/new` (configOptions, modes, models, the
            // eleven slash commands), a cancel mid-command and mid-reply, an
            // `ask_question` turn, the protected-path ask in `default` and the
            // unknown-`sessionId` errors send the same frames. Client MCP
            // servers still load lazily by default, and `forceAllToolsEager`
            // still brings back the eager `mcp_codeg-mcp_<tool>` declarations
            // and the same MCP tool budget (26 of 60 ~2 KB tools kept). A
            // scripted turn with an MCP server handed over on `session/new`
            // (read_file, run_command, write_file, edit_file single and multi,
            // the MCP tool, update_steps, invoke_subagent, then `/compact`)
            // sent the same frames and wrote the same step types, field paths
            // and table schema; the only new fields are flags the parser does
            // not read (the sub-agent-idle system message is marked
            // `render_info.hidden` and `agent_message.hide_from_user`, and the
            // user config gains a `trusted_cli_grants` entry). Each release
            // `session/load`s the other's sessions with the same replay. The
            // gateway path (`AGY_LLM_GATEWAY_MODELS` grouping, base id +
            // `reasoning_effort` for the seven split-verified models, loopback
            // past a dead `HTTP(S)_PROXY`, and past a dead `ALL_PROXY`, which
            // 1.5.28 now honours) is unchanged. Release notes otherwise: `agy
            // acp` no longer resumes unrelated interrupted conversations in
            // the background at startup (that could race `session/resume`),
            // `GOMAXPROCS` capped at 4, `/codesearch` removed, atomic writes
            // for file-backed OAuth credentials, quota-exceeded responses no
            // longer retried, an unknown model on resume falling back to the
            // default, MCP OAuth and Remote Control fixes.
            //
            // 1.5.30 (1.5.29 skipped), A/B against 1.5.28 on darwin-aarch64
            // (isolated HOME, a local fake Gemini / OpenAI gateway, no Google
            // account), with 1.5.29 run beside them to date each change. In
            // the `cli/acp/*` packages 55 functions are new, 14 went away and
            // 64 changed size, mostly sign-in, usage reporting and settings.
            // 1.5.29 drops the `oauth-business` auth method: `initialize`
            // advertises three (`oauth-personal`, now named "Continue with
            // Google", `gemini-api-key`, `agent-platform`), `authenticate
            // oauth-business` answers `-32602` "Unsupported auth method", and
            // a cached `oauth-business` (or `terminal-login`) in
            // `acp-auth-state.json` is read as `oauth-personal` (its
            // `normalizePersistedMethod`, disassembled). Gemini Enterprise is
            // now a business plan of that one Google sign-in (1.5.30, no
            // account, a fake `open`): `authenticate oauth-personal` opens the
            // CLI's own onboarding page,
            // `127.0.0.1:<port>/onboarding?login=true&acpOnboarding=1`, where
            // (by the binary) the plan is picked, and the request waits; with
            // `SSH_CONNECTION` set it answers `-32603` "No browser is available
            // here (this is a remote (SSH) session, …). Run `agy acp --login`
            // in a terminal on this machine (personal Google accounts), then
            // retry; …"; by the disassembly it answers a sign-in with no plan
            // `-32000` "billing plan selection is required; run 'agy login' or
            // launch interactively to select a plan". `agy acp --login` is
            // still the personal sign-in (the consumer OAuth client and scopes,
            // no plan step; it records `oauth-personal`) and, by the
            // disassembly, refuses before printing a link when a unified
            // sign-in is stored ("unified Google session is active; run 'agy
            // login' to sign in again", or the plan message). `agy login
            // --no-browser` is the terminal sign-in that can pick a plan: the
            // unified client (`flexible-api` scope, measured), then
            // (disassembled) a numbered "Select a plan for <email>:" prompt.
            // None of these reads `GOOGLE_CLOUD_PROJECT` /
            // `GOOGLE_CLOUD_LOCATION` (only `agent-platform` and `AGY_ADC_AUTH`
            // do; a plan brings its own project). So the panel has no
            // Enterprise method: a row saved with `oauth-business` reads as
            // Google sign-in (`antigravity_panel_auth_method`), its project and
            // location scrubbed, and a cached `oauth-business` /
            // `terminal-login` needs no `authenticate`
            // (`antigravity_cached_auth_method`); with a gateway bound,
            // `authenticate oauth-personal` answers `{}` at once and rewrites
            // the cache to `oauth-personal`. 1.5.30 adds
            // `_meta.antigravity.turnUsage: true` to `initialize` and sends a
            // `usage_update` after every model call (1.5.28: once per turn),
            // each carrying `_meta.antigravity.turnUsage` (the turn's running
            // input / output / thought / cached token totals); `used` and
            // `size` mean what they did, and codeg reads only those. `agy acp
            // --help`, the `agy acp --login` prompt text, the unauthenticated
            // `-32000`, `session/new` (configOptions, modes, models, the
            // eleven slash commands), `session/list`, a cancel mid-command and
            // mid-reply, an `ask_question` turn, the protected-path asks in
            // `default` and `accept-edits`, the unknown-`sessionId` errors and
            // the fork-point answers send the same frames. A scripted turn
            // with an MCP server handed over on `session/new` (read_file,
            // run_command, write_file, edit_file single and multi, the MCP
            // tool, update_steps, invoke_subagent, then `/compact`) sent the
            // same frames and wrote the same step types, field paths and
            // table schema, and each release `session/load`s the other's
            // sessions with the same replay. `forceAllToolsEager` still brings
            // back the eager `mcp_codeg-mcp_<tool>` declarations; the MCP tool
            // budget now keeps 28 of 60 ~2 KB tools (26 through 1.5.29). The
            // gateway path (`AGY_LLM_GATEWAY_MODELS` grouping, base id +
            // `reasoning_effort` for the seven split-verified models, a cached
            // `oauth-business` routed like a Google sign-in, loopback past a
            // dead `HTTP(S)_PROXY` and `ALL_PROXY`) and a signed-out `agy
            // usage --json` are unchanged. Release notes otherwise: `agy acp`
            // now applies the `permissions` rules in its `settings.json`
            // (1.5.30), `mcp_config.json` is written `0600` (1.5.29), MCP HTTP
            // requests send `User-Agent: antigravity-client/<version>`,
            // symlink-safe file-permission matching, Flash-Lite moved off a
            // retired model id, Remote Control and swarm fixes.
            //
            // 1.5.31, A/B against 1.5.30 on darwin-aarch64 (isolated HOME, a
            // local fake Gemini / OpenAI gateway, no Google account). In the
            // `cli/acp/*` packages 57 functions are new, 1 went away and 53
            // changed size, mostly a `/usage` command and turn bookkeeping.
            // `initialize` is unchanged. `available_commands_update` gains a
            // twelfth command, `usage` ("Show session token usage and account
            // quota"). A prompt that is exactly `/usage` is answered by agy
            // itself, with no model call: one `agent_message_chunk` with no
            // `messageId` (a "### Session" block with the context fill and the
            // session's cumulative token totals, then "### Quota", e.g.
            // "Account quota is not available with a Gemini API key; …" or "…
            // with AI API Gateway auth.") and `end_turn` with no `usage`. It
            // writes no trajectory step, so the exchange is live only:
            // `session/load` replays nothing of it and the parser does not see
            // it (a conversation of only `/usage` keeps a `.db` with no steps
            // and is left out of `session/list`); `/usage <text>` still goes to
            // the model. `agy acp --help`, the `agy acp --login` prompt text,
            // the unauthenticated `-32000`, `session/new` (configOptions,
            // modes, models, a model switch keeping the current `thought_level`
            // on the built-in catalog), `session/list`, a cancel mid-command
            // and mid-reply, an `ask_question` turn, the protected-path asks in
            // `default` and `accept-edits`, the unknown-`sessionId` errors and
            // the fork and fork-point answers send the same frames. A scripted
            // turn with an MCP server handed over on `session/new` (read_file,
            // run_command, write_file, edit_file single and multi, the MCP
            // tool, update_steps, invoke_subagent, then `/compact`) sent the
            // same frames and wrote the same step types, field paths and table
            // schema, except that the user-input step now also records
            // `client_message_id` (field 19, a UUID), which the parser does not
            // read; each release `session/load`s the other's sessions with the
            // same replay. `forceAllToolsEager` still brings back the eager
            // `mcp_codeg-mcp_<tool>` declarations, and the MCP tool budget
            // still keeps 28 of 60 ~2 KB tools. The gateway path
            // (`AGY_LLM_GATEWAY_MODELS` grouping, base id + `reasoning_effort`
            // for the seven split-verified models, a cached `oauth-business`
            // routed like a Google sign-in, loopback past a dead
            // `HTTP(S)_PROXY` and `ALL_PROXY`) and a signed-out `agy usage
            // --json` are unchanged. Release notes otherwise: a newly picked
            // model family starts at its server-configured default effort (was
            // `medium`; not reachable without a Google account), unsupported
            // media attachments replaced by text placeholders and empty MP4 /
            // MOV rejected up front, prompts and pending permission or
            // `ask_question` requests no longer left hanging across an auth
            // rebind or shutdown, narrower persistent permission grants, MCP
            // servers reset across sign-out and account switches, Remote
            // Control and swarm fixes.
            //
            // 1.5.32, A/B against 1.5.31 on darwin-aarch64 (isolated HOME, a
            // local fake Gemini / OpenAI gateway, no Google account). In the
            // `cli/acp/*` packages 16 functions are new, none went away and 18
            // changed size, mostly `session/list` cwd handling and permission
            // requests. `initialize`, `agy acp --help`, the `agy acp --login`
            // prompt text, the unauthenticated `-32000`, `session/new`
            // (configOptions, modes, models, the twelve slash commands),
            // `/usage`, a cancel mid-command and mid-reply, an `ask_question`
            // turn, the protected-path asks in `default` and `accept-edits`
            // (whether a call opens `pending` or `in_progress` before its ask
            // varies from run to run on both releases), the unknown-`sessionId`
            // errors and the fork and fork-point answers send the same frames.
            // A scripted turn with an MCP server handed over on `session/new`
            // (read_file, run_command, write_file, edit_file single and multi,
            // the MCP tool, update_steps, invoke_subagent, then `/compact`)
            // sent the same frames, tool declarations and system prompt, and
            // wrote the same step types, field paths and table schema, except
            // that the system-message steps relaying between a conversation and
            // its sub-agent now carry `metadata.source_steps` (field 40: the
            // other conversation's id and step index), which the parser does
            // not read; each release `session/load`s the other's sessions with
            // the same replay, and `conversation_summaries.db` is written at
            // the same points. A prompt's image is no longer kept in the
            // transcript: the user-input step's `media` (field 9) leaves
            // `inline_data` (field 2) empty and names only the file agy saved,
            // `.user_uploaded/uploaded_media_<ms>.<ext>` under
            // `<cli>/brain/<conversation>/` (`uri`, field 5, a plain path;
            // again as `source_uri`, field 25), with its SHA-256 and size in
            // `intrinsic_metadata` (field 23). 1.5.31 saved the same file and
            // wrote the same `uri` beside the bytes, and steps it wrote keep
            // their bytes when 1.5.32 continues the session. The model still
            // gets the image inline and `session/load` still replays only the
            // text, so the parser reads the image back from that file while
            // it exists (`read_saved_upload`). `session/list` now applies
            // `cwd`: another folder's sessions are left out, and a relative
            // path or a `file://` URI answers `-32602` "Invalid cwd …: must be
            // an absolute path" (codeg sends no `session/list`). A `resource`
            // whose `application/pdf` bytes lack a `%PDF-` header is refused up
            // front, `-32602` "Invalid prompt: prompt[1]: resource …: invalid
            // application/pdf payload: …" (1.5.31 sent it on). On the gateway
            // path the model list gains "Orchestrator"
            // (`gemini-pro-orchestrator`), which the gateway does not list:
            // picked, the turn goes to one of the gateway's own models
            // (`gemini-4-argon` of `gpt-5` and `gemini-4-argon`) with one more
            // tool, `exit_plan_mode`; 1.5.31 answers that value `-32602`
            // "Unknown model ID". The rest of the gateway path
            // (`AGY_LLM_GATEWAY_MODELS` grouping, base id + `reasoning_effort`
            // for the seven split-verified models, a cached `oauth-business`
            // routed like a Google sign-in, loopback past a dead
            // `HTTP(S)_PROXY` and `ALL_PROXY`), `forceAllToolsEager`, the MCP
            // tool budget (28 of 60 ~2 KB tools) and a signed-out `agy usage
            // --json` are unchanged, and `install.sh` / `install.ps1` /
            // `install.cmd` are byte-identical. Release notes otherwise: `agy
            // acp` applies `AGY_CLI_AUTO_COMPACT_OVERRIDE` (codeg sets none), a
            // top-level `--hub` web UI, MDM-deployed `admin_settings.json`
            // governance, `settings.json` no longer rewritten on read,
            // workspace-rule `@` includes kept inside the workspace, reverts in
            // a forked conversation stopped at the fork point, MCP media
            // validated up front, Remote Control and swarm fixes.
            //
            // 1.6.1 (1.6.0 skipped), A/B against 1.5.32 on darwin-aarch64
            // (isolated HOME, a local fake Gemini / OpenAI gateway, no Google
            // account). In the `cli/acp/*` packages 51 functions are new, 21
            // went away and 22 changed size, mostly persistent-agent hooks
            // renamed and `session/load` cwd handling. `initialize` (but for
            // `agentInfo.version`), `agy acp --help`, `agy login --help`, the
            // `agy acp --login` prompt text, the unauthenticated `-32000`,
            // `session/new` (configOptions, modes, models, the twelve slash
            // commands), `/usage`, `session/list`, a cancel mid-command and
            // mid-reply, an `ask_question` turn, the protected-path asks in
            // `default` and `accept-edits`, the unknown-`sessionId` errors and
            // the fork and fork-point answers send the same frames. A scripted
            // turn with an MCP server handed over on `session/new` (read_file,
            // run_command, write_file, edit_file single and multi, the MCP
            // tool, update_steps, invoke_subagent, then `/compact`) sent the
            // same frames and wrote the same step types, field paths and table
            // schema, `gen_metadata` and `conversation_summaries.db` included,
            // but for three things. `read_file` text no longer numbers its
            // lines (`Showing lines 1-3 of 3\none\n…`, was `1: one`), live and
            // on disk; steps 1.5.32 wrote keep the numbers, and codeg shows the
            // text as it comes either way. Its declaration gains
            // `DocumentOptions`, `SpreadsheetOptions`, `ImageOptions`,
            // `AudioOptions` and `VideoOptions` objects, which
            // `canonical_file_tool_input` passes through as they are; reading
            // an image or a PDF still answers one text block, and its step now
            // names a copy under
            // `<cli>/brain/<conversation>/.tempmediaStorage/` instead of
            // holding the bytes (the parser reads only the result text). And a
            // sub-agent's model calls no longer offer `ask_question` or
            // `update_steps` (1.6.0). The user-input step's config also records
            // `view_file.include_line_numbers`, and `run_command.working_dir`
            // after a `session/load` in another folder; the parser reads
            // neither. A prompt image is still saved to `.user_uploaded/` with
            // the same `media` fields, so `read_saved_upload` is unchanged.
            // Each release `session/load`s the other's sessions with the same
            // replay, and a load alone rewrites no step. 1.6.1 runs commands in
            // the `cwd` that `session/load` names (1.5.32 kept the folder the
            // session started in); the workspace the trajectory records, which
            // the parser reads, does not move. No probe saw a `config` step
            // (field 160) written, model switches before the first prompt
            // included, and `"sharedServer": "auto-start"` in `settings.json`
            // does not make `agy acp` start or attach to the new shared server
            // (`agy server`). The gateway path (`AGY_LLM_GATEWAY_MODELS`
            // grouping, base id + `reasoning_effort` for the seven
            // split-verified models, "Orchestrator", a cached `oauth-business`
            // routed like a Google sign-in, loopback past a dead
            // `HTTP(S)_PROXY` and `ALL_PROXY`), `forceAllToolsEager`, the MCP
            // tool budget (28 of 60 ~2 KB tools), and a signed-out or
            // gateway-bound `agy usage --json` are unchanged, and no run with
            // `AGY_CLI_DISABLE_AUTO_UPDATE` set touched the binary. Release
            // notes otherwise: Agent View, a shared local CLI server and the
            // `--hub` web UI (1.6.0), Auto mode approving read-only MCP tools
            // on consumer accounts, Keychain contention between `agy`, `agy
            // acp` and the desktop app no longer signing sessions out,
            // `--process-per-session` workers kept alive under PID 1, Agent
            // Plugins 1.1.0 hooks, Remote Control and swarm fixes.
            //
            // 1.6.2, A/B against 1.6.1 on darwin-aarch64 (isolated HOME, a
            // local fake Gemini / OpenAI gateway, no Google account). The
            // step, trajectory and `conversation_summaries.db` schemas the
            // parser reads are unchanged. `initialize` (but for
            // `agentInfo.version`), `agy acp --help`, `agy login --help`, the
            // `agy acp --login` prompt text, the twelve slash commands, the
            // mode list, `/usage`, a cancel, an `ask_question` turn, the
            // protected-path asks, the unknown-`sessionId` errors, the fork
            // and fork-point answers, `session/load` of each other's
            // sessions, the MCP tool budget and the gateway path (model
            // grouping, base id + `reasoning_effort`, sign-in routing, dead
            // proxies) send the same frames. What moved:
            //   * With a Gemini API key `session/new` starts on Gemini 4 Neon
            //     (High), was Gemini 3.1 Pro (Low). The catalog itself is the
            //     same eight models; their levels are `KNOWN_LEVELS` in
            //     `antigravity-model-levels.tsx`.
            //   * Consecutive `read_file` / `run_command` calls of one model
            //     answer run at once: their `tool_call`s open together, two
            //     `session/request_permission` can wait side by side, and they
            //     settle in any order. MCP calls and edits still take turns.
            //     The stored steps keep the order they were called in.
            //   * A command typed after the start of a prompt (`do it /plan`)
            //     is stored in place, `[do it ][/plan]`; 1.6.1 stored
            //     `[do it /plan][/plan]`. A command that opens the prompt is an
            //     item in both (`parsers::antigravity::prompt_items_text`).
            //   * After a `PreToolUse` hook rewrites a call, the updates and
            //     the permission request carry the rewritten arguments and
            //     title. Both releases store it as `modified_tool_call`
            //     (metadata field 29) beside the original.
            //   * `edit_file` without a `Replacement` fails ("Replacement is
            //     required; use an empty string to delete the Target")
            //     instead of deleting the target, and `write_file` keeps a
            //     file's CRLF.
            //   * A model the organization's policy disallows is told as a
            //     sentence in `user_error_message`, and the reply chunk says
            //     that instead of the raw executor error.
            // An `ask_question` answered over `elicitation/create` sends the
            // same frames and stores its typed answers in the same place
            // (`Step.140.2.6`), and two asks of one answer still take turns.
            // A model call that fails on the way (429, 5xx, no connection) is
            // made again up to eight times over two and a half minutes. Both
            // releases say nothing of it on the wire and store each failed try
            // as a step at once, which `parsers::antigravity::background`
            // reads for the retry line.
            // An MCP server's own elicitation is still answered `cancel`
            // without reaching the client, `elicitation.form` declared or not.
            // Release notes otherwise, not measured: sub-agents on any model
            // of the picker and 64 MiB of media per request (both personal
            // Google accounts only), `ask` rules winning over saved `allow`
            // ones, `useG1Credits` in `settings.json` honoured by `agy acp`
            // (the settings panel's AI credits switch),
            // Application Default Credentials outliving their first token,
            // the browser sign-in's blank page, sessions no longer hanging
            // when the conversation stream closes, comments and a BOM in
            // `mcp_config.json`, folders linked by a Windows junction loaded,
            // no stray console windows on Windows, and
            // `AGY_CLI_DISABLE_AUTO_UPDATE` taking `1` and `on` besides `true`.
            //
            // 1.6.3, A/B against 1.6.2 on darwin-aarch64 (isolated HOME, a local
            // fake Gemini / OpenAI gateway, no Google account). No message or enum
            // in the binary's protobuf schemas changed. `initialize` (but for
            // `agentInfo.version`), the help texts, `session/new`, the scripted
            // tool turn with an MCP server and `/compact`, parallel calls, hooks,
            // slash commands, `ask_question`, an MCP server's elicitation, the
            // protected-path asks, a cancel, the unknown-`sessionId` errors, the
            // fork and fork-point answers, `session/load` of each other's sessions,
            // the MCP tool budget and the gateway path send the same frames, and
            // the tool turn's steps hold the same fields. What moved:
            //   * More failures get a sentence of agy's own in
            //     `user_error_message`: an exhausted quota, an account to verify, a
            //     model the account may not use, no AI credits left, servers under
            //     load, a timeout and a TLS certificate error (which also is no
            //     longer retried). The reply chunk says that sentence, and for
            //     servers under load the raw error behind it in brackets.
            //     "You have exhausted your quota on this model." and "Verification
            //     Required" leave out the reset time and the link the raw error
            //     holds, so the failure line keeps codeg's own account there
            //     (`failure::says_more_than_agy`).
            //   * A first prompt that is only a greeting gets no title
            //     (`session_info_update`).
            // Release notes otherwise: the terminal UI, Agent View, remote agents,
            // plugin MCP servers no longer starting during an install, worktrees
            // for sub-agents in a repository with nested ones, and Windows file
            // locks.
            //
            // 1.6.4, A/B against 1.6.3 on darwin-aarch64, set up the same way.
            // The scenarios listed for 1.6.3 send the same frames apart from
            // `agentInfo.version`, the description of agy's built-in guide
            // skill, and where updates interleave or an in-progress one
            // repeats; the failed turns (19 kinds of provider error) end in the
            // same words, and the stored steps hold the same fields; the
            // protobuf messages of the trajectory the parser reads did not
            // change. What moved:
            //   * An `ask_question` a `PreToolUse` hook answers with "ask" now
            //     sends `session/request_permission` (allow / deny) and, once
            //     allowed, puts its questions as it does without the hook;
            //     1.6.3 hung after the `pending` update. Its `toolCallId` is a
            //     plain UUID, not an `interaction_*` one, so by codeg's code it
            //     gets the ordinary approval card, and the question card
            //     follows from the `elicitation/create` (not run through
            //     codeg).
            //   * `conversation_summaries.db` gains five columns
            //     (`spawner_conversation_id`, `non_top_level`, `pinned`,
            //     `coordinator`, `has_waiting_steps`), indexes and a
            //     `summarystore_meta` table, still at `user_version` 3.
            //     `parsers::antigravity` names the columns it reads, and they
            //     are all there.
            // Release notes otherwise, not measured: sub-agents nest five
            // levels deep by default (was ten), `session/list` leaves out
            // headless runs nobody resumed, an MCP tool whose schema is
            // malformed is disabled (every property codeg-mcp's schemas require
            // is declared), out-of-quota hints name the plan, fixes to
            // `authenticate` / `logout` in `agy acp`, to canceled MCP loads and
            // to worktrees, and the terminal UI.
            // AUTH IS THE CLI'S. Unlike the standalone server, `agy acp` does
            // not read `<GEMINI_HOME>/antigravity-acp/settings.json`;
            // `apply_antigravity_env_policy` still filters GEMINI_API_KEY /
            // GOOGLE_* by the method chosen in the panel, and the ACP
            // `authenticate` / `logout` requests plus `agy acp --login` are
            // the only supported ways to change the cached Google account.
            //
            // BINARY, WITH THE USER'S OWN INSTALL STILL HONOURED. Google
            // publishes the CLI as one self-contained executable per target
            // under a plain release tag, exactly what the binary cache
            // installs, so codeg downloads and pins it (see
            // [`ANTIGRAVITY_CLI_VERSION`]) — the Settings page gets a real
            // Install button and a download progress log, and a fresh machine
            // needs nothing else. The cache is only the FIRST candidate: the
            // launch falls back to whatever `agy` the user already installed
            // (the official `install.ps1` / `install.sh`, `%LOCALAPPDATA%\agy\bin`
            // on Windows, `~/.local/bin` elsewhere).
            //
            // `--dangerously-skip-permissions`（Turbo 模式）仍由设置面板的权限模式开关
            // `AGY_DANGEROUSLY_SKIP_PERMISSIONS` 控制，在 `build_agent` 中按需附加，
            // 保持默认启动行为与 CLI 一致，不破坏原生 4 个会话 mode。
            distribution: AgentDistribution::Binary {
                version: ANTIGRAVITY_CLI_VERSION,
                // The file name inside every archive; on Windows
                // `binary_cache::executable_file_name` makes it `antigravity.exe`.
                cmd: "antigravity",
                args: &["acp"],
                // Stops the copy inside codeg's per-version cache dir from
                // replacing itself — see [`ANTIGRAVITY_DISABLE_AUTO_UPDATE_ENV`].
                env: &[(ANTIGRAVITY_DISABLE_AUTO_UPDATE_ENV, "true")],
                platforms: ANTIGRAVITY_PLATFORMS,
                // Flat archive: one self-contained executable, copied out.
                dir_entry: None,
            },
        },
        AgentType::Kiro => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "Kiro CLI",
            description: "Amazon's Kiro agent in the terminal (native ACP via kiro-cli acp)",
            // `kiro-cli acp` is the CLI's OWN ACP server. Verified handshake
            // against 2.24.1: `agentInfo.name = "Kiro CLI Agent"`,
            // `loadSession: true`, empty `sessionCapabilities`, image prompts
            // (no embeddedContext), MCP http but NOT sse, and no
            // `authMethods` — sign-in is the CLI's own `kiro-cli login`, which
            // the ACP server reuses. `session/new` answers with standard
            // `modes` (the agent configs: kiro_default / kiro_planner /
            // kiro_guide, plus any user agent under `~/.kiro/agents`) and the
            // pre-config-options `models`, but no `configOptions`; reasoning
            // effort and thinking arrive on `_kiro.dev/metadata`. The composer
            // selectors are therefore built by its dialect
            // (`acp::dialect::kiro::selectors`, see
            // `synthesize_kiro_model_option`).
            //
            // SYSTEM, NOT BINARY. Kiro ships only through its own installers:
            // a universal `Kiro CLI.dmg` on macOS (an app bundle that links
            // its binaries into `~/.local/bin` on first launch), an `.msi` on
            // Windows, and Linux archives whose bundled `install.sh` places
            // them in `~/.local/bin`. The binary cache can do none of the
            // first two, and `kiro-cli` is a dispatcher that execs a sibling
            // `kiro-cli-chat` (the ACP server itself), so it is not a
            // single-file install either. A codeg-managed copy would also
            // diverge from the one the user's terminal runs, while both share
            // `~/.kiro` (sessions, settings, agents, sign-in) and the CLI
            // updates itself in place (`kiro-cli update`). So codeg launches
            // the user's install and never pins one; `~/.local/bin` is probed
            // by the system resolver even when a Finder-launched app's PATH
            // lacks it.
            //
            // Sessions land in `~/.kiro/sessions/cli/<id>.json` (metadata) +
            // `<id>.jsonl` (the event log) for every entrypoint, ACP included,
            // which `parsers::kiro` reads for history. MCP servers come from
            // `~/.kiro/settings/mcp.json`, which the CLI loads natively, so
            // codeg manages that file and does not forward the same servers
            // over `session/new` (see `load_mcp_servers_for_agent`).
            distribution: AgentDistribution::System {
                cmd: "kiro-cli",
                args: &["acp"],
                env: &[],
                install_url: KIRO_INSTALL_URL,
                // `kiro-cli update --non-interactive` checks Kiro's release
                // channel and installs a newer build without asking (2.24.1:
                // "No updates available, 2.24.1 is the latest version." when
                // current, exit 0) — the same updater `kiro-cli update` runs
                // in the terminal, so the install stays the vendor's.
                update_args: Some(&["update", "--non-interactive"]),
            },
        },
        AgentType::Trae => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "TRAE CLI",
            description: "ByteDance's TRAE coding agent in the terminal (native ACP via traecli acp serve)",
            // `traecli acp serve` is the CLI's OWN ACP server (the docs also
            // accept `traecli --acp`; codeg uses the subcommand they lead
            // with). Verified handshake against 0.209.1: `agentInfo =
            // {name: "traecli-acp", title: "TRAE CLI"}`, `loadSession: true`,
            // `sessionCapabilities` with list / additionalDirectories / fork /
            // resume / close, image + embeddedContext prompts, MCP http but
            // NOT sse, and two auth methods (`trae-tob-browser`, the
            // enterprise SSO browser flow, and `trae-tob-pat`; see
            // `acp::trae`). `session/new` answers with standard `configOptions`
            // — `mode` (default "Workspace Edit" / plan / auto /
            // bypass_permissions "Full Access"), `model`, `reasoning_effort` —
            // beside the older `modes` / `models`, so the composer's generic
            // selectors cover it. Tool calls, permission requests, diffs and
            // `usage_update` use the plain ACP shapes (its ACP layer descends
            // from codex-acp): with codeg's default capabilities it runs
            // commands and edits files itself and reports them as `execute` /
            // `read` / `edit` tool calls.
            //
            // SYSTEM, NOT BINARY. TRAE CLI 2.0 ships only through its own
            // install scripts (`install_v2.sh` / `install_v2.ps1`), which stage
            // each release under `~/.local/share/traecli/releases`, flip a
            // `current` symlink and link `traex` plus the `traecli` command
            // into `~/.local/bin`. On Windows the script uses
            // `%LOCALAPPDATA%\Programs\TraeCLI\bin` instead, adds it to the
            // user PATH, and writes `traecli.cmd` wrappers that `which`
            // resolves through PATHEXT. A codeg-managed copy would diverge
            // from the one the user's terminal runs while both share `~/.trae`
            // (login, config, skills, sessions). So codeg launches the user's
            // install and pins none; `~/.local/bin` is probed by the system
            // resolver even when a Finder-launched app's PATH lacks it.
            //
            // Message history is codeg's own ACP transcript
            // (`AgentType::uses_acp_transcript`); only exact
            // `token_usage_record` rows are read from TRAE CLI's rollouts —
            // see `acp::trae` for why. MCP servers
            // come from `<TRAE_HOME>/traecli.toml`, which the CLI loads itself
            // and codeg's MCP settings manage, so codeg does not forward the
            // same servers over `session/new` (see `load_mcp_servers_for_agent`).
            distribution: AgentDistribution::System {
                cmd: "traecli",
                args: &["acp", "serve"],
                env: &[],
                install_url: crate::acp::trae::TRAE_INSTALL_URL,
                // `traecli update` asks the release service for the newest
                // build and, when there is one, re-runs the official installer
                // with `TRAECLI_INSTALL_ASSUME_YES=1` (0.209.1's `--dry-run`
                // prints exactly that command), so nothing prompts. Current
                // already: "TRAE CLI is already up to date (0.209.1).", exit 0.
                update_args: Some(&["update"]),
            },
        },
        AgentType::CommandCode => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "Command Code",
            description: "Command Code's coding agent in the terminal (native ACP via command-code acp)",
            // `command-code acp` is the CLI's OWN ACP server, the one its docs
            // (https://commandcode.ai/docs/acp) have editors launch. Verified
            // handshake against 1.84.0: `agentInfo = {name: "Command Code",
            // version}`, `loadSession: true`, `sessionCapabilities` with list /
            // resume / close (no fork), image + embeddedContext prompts, MCP
            // http but NOT sse, and one auth method, `command-code-cli`, which
            // only checks that a login exists. (A second, terminal-auth method
            // that runs `cmd login` is offered only to clients advertising
            // `auth.terminal`, which codeg does not.) `session/new` answers with
            // standard `modes` (default "Standard" / auto-accept / plan /
            // dont-ask / bypass "Bypass Permissions") and two `configOptions`,
            // `model` and `effort` (category `thought_level`), so the
            // composer's generic selectors cover it. Tool calls, permission
            // requests (allow or reject, once or always — "always" per tool for
            // the thread), diffs, plans (from `todo_write`, when the user has
            // Command Code's todos mod on), `usage_update` with the thread's
            // cost and `session_info_update` titles all use the plain ACP
            // shapes; its questions arrive as `session/request_permission` with
            // one option per answer. With codeg's default capabilities it reads,
            // writes and runs commands itself, never through `fs/*` or
            // `terminal/*`.
            //
            // NPX. The vendor ships the CLI as the npm package `command-code`
            // (`npm i -g command-code`, which is exactly codeg's install), with
            // four bins for one entry point: `cmd`, `cmdc`, `commandcode` and
            // `command-code`. codeg launches `command-code`, the only name that
            // works on every platform: on Windows `cmd` is the system shell
            // (the docs switch to `cmdc` there), and a PATH probe for `cmd`
            // would find `cmd.exe` and report the agent installed. In the
            // terminal the CLI updates itself in the background (a staged
            // `npm i -g command-code@<latest>`), but `acp` is on its own list of
            // commands that never run the updater, so a launch from codeg
            // changes nothing; a copy newer than the pin just reads as current.
            //
            // Sign-in is the CLI's own `command-code login` (browser sign-in or
            // a pasted API key, kept in `~/.commandcode/auth.json`), which the
            // ACP server reuses; `COMMAND_CODE_API_KEY` in its environment
            // outranks that file (see `acp::command_code`). With neither,
            // `session/new` answers `authRequired`, which reaches the user as
            // "sign in from the agent's settings".
            //
            // Sessions are Command Code's own (`~/.commandcode/projects/<slug>/
            // <id>.jsonl`, the ones `cmd --resume` lists) and `session/load`
            // replays them, but codeg's history is its own ACP transcript
            // (`AgentType::uses_acp_transcript`), as for TRAE CLI. MCP servers
            // come from `~/.commandcode/mcp.json`, which the CLI loads itself and
            // codeg's MCP settings manage, so codeg does not forward the same
            // servers over `session/new` (see `load_mcp_servers_for_agent`).
            //
            // 1.88.0, after 1.87.0–1.87.3, changes only its version and two
            // dev-only `@byokkit` provider pins in `package.json` (the same
            // engines, bins and dependencies, still no install scripts), and
            // `acp` is still on the updater's skip list. `initialize` and the
            // signed-out `session/new` answer as 1.86.3 did apart from the
            // version (`protocolVersion: 1`). Zero-cost turns (text, Shell behind
            // a permission, Read and Edit, a question, MCP calls, the title and
            // usage, a `session/load` replay in a new process) match 1.86.3 frame
            // for frame, still without a single `fs/*` or `terminal/*` request,
            // and so do the modes, the `effort` values, the MCP sources, the
            // skill roots and the session store. The one difference is in the
            // `model` option: the bundled catalog drops `xiaomi/mimo-v2.5-pro`
            // and `xiaomi/mimo-v2.5`, selecting either now fails with "Unknown
            // model", and a saved pick of one is skipped like any value the list
            // no longer offers. Since 1.85.1 the `model` option, and
            // `models.availableModels`, also list the user's own-key models from
            // `providers.json` (as `<provider>/<model>`, or `<catalog
            // id>@byok-<provider>` for a catalog model served that way), and
            // selecting one over ACP works; the composer's generic model selector
            // lists them like any other. 1.86.0's artifact tools, which publish a
            // workspace HTML file to Command Code's service, load in every session
            // that is not local-only unless `artifactsEnabled: false` turns them
            // off, and would reach codeg as ordinary tool calls. `command-code
            // acp` also takes the global `--mod` / `--safe-mode` /
            // `--mod-option` flags since 1.87.2; codeg passes none of them. The
            // rest (`/btw`, Claude Code's permission-mode names for
            // `--permission-mode` while `session/set_mode` still takes only the
            // advertised ids, background tasks on a free session model, provider
            // error text, updater messages) is outside what codeg drives.
            //
            // 1.88.1 changes only its version and one dev-only `@byokkit`
            // provider pin in `package.json`, and `acp` is still on the
            // updater's skip list. `initialize` and the signed-out
            // `session/new` answer as 1.88.0 did apart from the version
            // (`protocolVersion: 1`). The same zero-cost turns, plus turns with
            // one and with eight attached images, match 1.88.0 frame for frame,
            // still without an `fs/*` or `terminal/*` request, and so do the
            // modes, the `effort` values, the MCP sources, the skill roots and
            // the session store. The `model` option gains `gpt-6.1-terra` and
            // `moonshotai/Kimi-K3.1-Pro` and drops nothing. What changed is how
            // images reach the model. Before each model request Command Code
            // walks the conversation's images oldest first, and whenever their
            // running total passes 20 MiB of base64 it replaces the oldest ones
            // still in (the current prompt's included) with an "[image left
            // out: …]" note until the total is back under 10 MiB, so up to
            // 20 MiB can remain. That happens in the request only: the session
            // file and a `session/load` replay keep every image, and no ACP
            // frame reports it. When the provider refuses a request as too large
            // (HTTP 413 or its wording), Command Code drops older images to a
            // 4 MiB budget and retries, or compacts the conversation when there
            // is no image to drop, and says so in an `agent_message_chunk` ("The
            // server could not take this request as sent: …"), where 1.88.0
            // failed the prompt with -32603. Once a retry that dropped images
            // succeeds, the session keeps the 4 MiB budget while the process
            // runs; it is not saved. Images an MCP tool returns are compressed
            // toward 2048 px, and a resized one adds a "(resized from …)" text
            // block to its `tool_call_update`. One that does not shrink stays
            // as it was, or is left out when it is over 5,000,000 base64
            // characters. Below the budget, images codeg attaches reach the
            // model unchanged. Sub-agents now also run the user's own tool
            // hooks, which codeg never configures.
            //
            // 1.88.2 fixes a crash at launch, and a fresh install of 1.88.1 no
            // longer runs at all. The package ships no lockfile, so its
            // dependencies resolve at install time, and
            // `@opentelemetry/semantic-conventions` 1.44.0 (published
            // 2026-10-28, inside 1.88.1's `^1.30.0`) is an ES module without a
            // default export. 1.88.1 imports that package and three other
            // OpenTelemetry packages by their default export, so a copy
            // installed since then exits before it starts, `acp` included:
            // "SyntaxError: The requested module
            // '@opentelemetry/semantic-conventions' does not provide an export
            // named 'default'". 1.88.2 imports the names it uses instead. With
            // the minified names normalized, those imports and the version
            // string are the only change in `dist/cli.mjs`, and `package.json`
            // changes only its version. `initialize` and the signed-out
            // `session/new` answer as 1.88.1 did apart from the version
            // (`protocolVersion: 1`). Zero-cost turns (text, Shell behind a
            // permission, Read and Edit, a question, MCP calls), the
            // `session/load` replay and the model and effort selections match
            // 1.88.1 frame for frame, still without an `fs/*` or `terminal/*`
            // request. So do the modes, the `effort` values, the MCP sources,
            // the skill roots and the session store.
            //
            // 1.88.4, after 1.88.3, changes in `package.json` only its version
            // and `glob` (^13.0.5 to ^14.0.3), which the bundle never imports.
            // Installed fresh on 2026-11-06, 1.88.2 and 1.88.4 both start, with
            // the same OpenTelemetry versions, and `acp` is still on the
            // updater's skip list. `initialize` and the signed-out
            // `session/new` answer as 1.88.2 did apart from the version
            // (`protocolVersion: 1`). Zero-cost turns (text, Shell behind a
            // permission, Read and Edit, a question, MCP calls, two attached
            // images, the title and usage) and a `session/load` replay in a new
            // process match 1.88.2 frame for frame, still without an `fs/*` or
            // `terminal/*` request, and so do the modes, the `effort` values,
            // the own-key models, the MCP sources, the skill roots and the
            // session store. What changed is the model catalog. The `model`
            // option gains `stealth/crouton-alpha` and
            // `inclusionai/ling-3.1-flash-1019` and drops
            // `poolside/laguna-s-2.1-free`, which the catalog now hides:
            // selecting it fails with "Unknown model", and a saved pick of it is
            // skipped like any value the list no longer offers. A session that
            // last used it still reopens on it, though: `session/load` answers
            // it as the current value although the list no longer offers it,
            // and the next prompt goes out on it until the user picks another
            // model. Without a configured model, a local-only session now
            // starts on `deepseek/deepseek-v4.1-flash` instead of
            // `deepseek/deepseek-v4-flash`, which stays selectable.
            //
            // 1.88.5 changes in `package.json` only its version. With the
            // minified names normalized, `dist/cli.mjs` adds one model to the
            // catalog and makes `command-code login` and `/login` check a saved
            // API key with Command Code's server first: a key the server rejects
            // starts a new sign-in, and one it cannot check is reported as
            // unverified. Only the login commands run that check, not `acp`.
            // Installed fresh on 2026-11-10, 1.88.4 and 1.88.5 both start, with
            // the same dependency versions. `initialize` (`protocolVersion: 1`)
            // and the signed-out `session/new` answer as 1.88.4 did apart from
            // the version. Zero-cost turns (text, Shell behind a permission, Read
            // and Edit, a question, MCP calls, two attached images) and a
            // `session/load` replay in a new process match 1.88.4 frame for
            // frame, still without an `fs/*` or `terminal/*` request, and so do
            // the modes, the `effort` values and `mcp list`. The `model` option
            // gains `deepseek/deepseek-v4.1-flash-ultrafast` (effort off, low,
            // high or max), which 1.88.4 refused as "Unknown model"; no value
            // was dropped and the others keep their order.
            //
            // 1.89.1, after 1.89.0, changes in `package.json` only its version
            // and two dev-only `@byokkit` provider pins, still without install
            // scripts. Installed fresh on 2026-11-15, 1.88.5 and 1.89.1 resolve
            // the same dependency versions, and `acp` is still on the updater's
            // skip list. With the minified names normalized, the ACP server is
            // unchanged, and `initialize` (`protocolVersion: 1`) and the
            // signed-out `session/new` answer as 1.88.5 did apart from the
            // version; with an API key in the environment, `session/new` gives
            // the same modes and `effort` values and the same default model
            // (`deepseek/deepseek-v4.1-flash`). The `model` option gains
            // `claude-fable-5-2`, `google/gemini-4-carbon`, `meta/muse-ember`
            // and `thinkingmachines/inkling-2-small:free`, and drops
            // `reflection/beam:free` (the free Beam 1.0, retired) and
            // `stealth/crouton-alpha`, which the catalog now hides; a saved
            // pick of either is skipped like any value the list no longer
            // offers. 1.89.0's background sub-agents that wake the main agent
            // when they finish, and their panel and ctrl+b, are the terminal
            // UI's: only the TUI subscribes to those wake-ups, so over ACP a
            // sub-agent started with `run_in_background` still reports through
            // the `agent_output` tool, as on 1.88.5. The sub-agent turn limit's
            // default rises from 100 to 200 everywhere. 1.89.1's startup
            // announcements are fetched only by the interactive launch, not by
            // `acp`. No turn was run (no Command Code login on this machine).
            //
            // 1.93.2, audited from 1.89.1 (1.89.2 to 1.93.1 in between; 1.93.1
            // shipped without its `dist/` and cannot run), changes nothing in
            // `package.json` but its version, and `dist/index.mjs` is
            // unchanged. Installed fresh on 2026-11-23, 1.90.0 and 1.93.2
            // resolve the same dependency versions, and `acp` is still on the
            // updater's skip list. With the minified names normalized, the ACP
            // server is unchanged, and `initialize` (`protocolVersion: 1`) and
            // the signed-out `session/new` answer as 1.90.0 did apart from the
            // version. Zero-cost turns in local-only mode against a keyless
            // BYOK provider (text, Shell behind a permission, Read and Edit, a
            // question, MCP calls including a server passed on `session/new`,
            // two attached images, a cancel, a failed request) match 1.90.0
            // frame for frame, still without an `fs/*` or `terminal/*`
            // request, and so do the modes, the `effort` values, the MCP
            // sources, the skill roots and the session files; a `session/load`
            // of a 1.90.0 session in 1.93.2 replays it identically. The `model`
            // option gains `Qwen/Qwen4-Max`, `gpt-6.2-astra`, `gpt-6.2-sol`,
            // `recursive/flint-v1.0:free`, `tencent/hy4` and `tencent/hy4-flash`
            // (1.90.0), `google/gemini-4-neon` (1.92.0) and
            // `thinkingmachines/inkling-2-mini` (1.93.2), and drops
            // `thinkingmachines/inkling-2-small:free`, which the catalog hides
            // since 1.93.0: selecting it fails with "Unknown model", a saved
            // pick of it is skipped, and a session that last used it still
            // reopens on it. `/goal` auto-continue, the terminal tips and the
            // `/design` work are the terminal UI's or the bundled skill's; a
            // sub-agent that hits its turn limit now ends with a status report
            // inside its tool result.
            //
            // 1.93.3, after 1.93.2, changes nothing in `package.json` but its
            // version, and `dist/index.mjs` is unchanged. Installed fresh on
            // 2026-11-24, 1.93.2 and 1.93.3 resolve the same dependency
            // versions, and `acp` is still on the updater's skip list. With the
            // minified names normalized, the ACP server and the model catalog
            // are unchanged, and `initialize` (`protocolVersion: 1`) and the
            // signed-out `session/new` answer as 1.93.2 did apart from the
            // version. The same zero-cost turns match 1.93.2 frame for frame,
            // still without an `fs/*` or `terminal/*` request, and so do the
            // modes, the `model` ids and each model's `effort` values, the MCP
            // sources and the session files; a `session/load` of a 1.93.2
            // session in 1.93.3 replays it identically. `--effort` now sets the
            // effort for that launch only, a flag codeg never passes, and
            // `/connect`, the cloud `/model` fixes and the update error log are
            // the terminal UI's. Under `CMD_ZDR=1` a custom provider can opt in
            // with `"zdr": true`, and the refusal for one that has not now names
            // that opt-in; codeg passes the text through unclassified.
            //
            // 1.93.5, after 1.93.4, changes in `package.json` only its version
            // and one dev-only `@byokkit` provider pin, and `dist/index.mjs` is
            // unchanged. Installed fresh on 2026-11-28, 1.93.3 and 1.93.5
            // resolve the same dependency versions, and `acp` is still on the
            // updater's skip list. With the minified names normalized, the ACP
            // server, its permission options and the model catalog are
            // unchanged, and `initialize` (`protocolVersion: 1`) and the
            // signed-out `session/new` answer as 1.93.3 did apart from the
            // version. The same zero-cost turns, MCP servers from `mcp.json`
            // and from `session/new` included, match 1.93.3 frame for frame,
            // still without an `fs/*` or `terminal/*` request, and so do the
            // modes, the `model` ids, each model's `effort` values, the skill
            // roots and the session files; a `session/load` of a 1.93.3
            // session in 1.93.5 replays it identically. When the model calls
            // several tools at once and the user rejects one, the calls the
            // user approved now run before the turn ends (1.93.3 skipped them
            // and left their tool calls pending). An `effort` in a project's
            // `.commandcode/settings.json` now outranks the saved per-model
            // effort in the effort a new session reports; codeg writes no such
            // file. Deny-and-steer, plan mode answering an open prompt, queued
            // prompts and terminal clipboard copy are the terminal UI's.
            //
            // 1.93.6, after 1.93.5, changes in `package.json` only its version,
            // and `dist/index.mjs` is unchanged. Installed fresh on 2026-12-01,
            // 1.93.5 and 1.93.6 resolve the same dependency versions, and `acp`
            // is still on the updater's skip list. `initialize`
            // (`protocolVersion: 1`) and the signed-out `session/new` answer as
            // 1.93.5 did apart from the version. The same zero-cost turns, MCP
            // servers from `mcp.json` and from `session/new` included, match
            // 1.93.5 frame for frame apart from the two changes below, still
            // without an `fs/*` or `terminal/*` request, and so do the modes,
            // the slash commands, each model's `effort` values and the session
            // files; a `session/load` of a 1.93.5 session in 1.93.6 replays it
            // identically. A prompt's `usage` is now that turn's own (its
            // `inputTokens` still counting cache reads, `totalTokens` input
            // plus output), where 1.93.5 sent the running total since the
            // session was opened, which moves to `_meta.sessionUsage`; codeg
            // records neither (see `acp::reported_usage`). A prompt that fails
            // on a provider's 429 for a plan usage limit now adds `kind:
            // "usage_limit"`, `window` and `resetsAt` to the error's `data`,
            // which codeg shows after the unchanged message as it did `status`.
            // The `model` option gains `stepfun/Step-5` and drops
            // `stepfun/Step-5-Preview`, which the catalog now hides: selecting
            // it fails with "Unknown model". `/autocompact` and its setting are
            // the terminal UI's; the ACP command list does not offer it.
            //
            // 1.94.0 changes in `package.json` only its version and drops
            // `dotenv` from its dependencies, still without install scripts.
            // Installed fresh on 2026-12-03, 1.93.6 and 1.94.0 resolve the
            // same versions of everything else, and `acp` is still on the
            // updater's skip list. With the minified names normalized, the ACP
            // server is unchanged, and `initialize` (`protocolVersion: 1`) and
            // the signed-out `session/new` answer as 1.93.6 did apart from the
            // version. The same zero-cost turns, MCP servers from `mcp.json`
            // and from `session/new` included, match 1.93.6 frame for frame
            // (a prompt's `usage` still that turn's own, cache reads counted),
            // still without an `fs/*` or `terminal/*` request, and so do the
            // modes, each model's `effort` values, the skill roots, the system
            // prompt and the session files; a `session/load` of a 1.93.6
            // session in 1.94.0 replays it identically. Three changes reach a
            // codeg session. A project folder no longer configures the CLI
            // until the user trusts it: in a folder missing from
            // `~/.commandcode/trusted-projects.json`, `acp` leaves off the
            // project's `.mcp.json` and project-settings MCP servers, the hooks
            // in its `.commandcode/settings.json` and `settings.local.json`,
            // and the provider modules those settings name, and says so only
            // on stderr. A folder is approved only from a terminal (the trust
            // prompt of `command-code`, or `command-code -p --trust`), except
            // that the first 1.94.0 launch trusts every folder that already
            // has Command Code sessions. Trust is per folder, so a new worktree
            // starts untrusted. `~/.commandcode/mcp.json` (codeg's MCP
            // settings), `~/.commandcode/projects/<slug>/mcp.json`, the servers
            // `session/new` carries (the codeg-mcp companion) and project
            // skills load either way. The CLI also no longer reads a `.env`
            // file from the folder it starts in, which is the session's folder
            // when codeg launches it: 1.93.6 took `COMMAND_CODE_API_KEY`, or a
            // variable a provider's key names, from the project's `.env`, where
            // 1.94.0 answers `session/new` with "Not authenticated"; those
            // belong in the agent's environment settings. And sessions on one
            // machine can now find and message each other: the model gets
            // `list_sessions` and `send_message` (ordinary tool calls, the
            // second behind a permission) and the command list gains `/peers`.
            // Only terminal sessions take messages, so a session codeg runs can
            // send one but never receives one or starts a turn by itself (a
            // message left in its inbox stays unread); `CMD_PEERS=0` turns the
            // feature off. The `model` option gains `zai-org/GLM-5.4` and
            // `amazon/ergo-1.0` and drops nothing. Starting without an account
            // (`withoutAccount` in `config.json`) is the terminal UI's: `acp`
            // still asks for a login or `COMMAND_CODE_API_KEY`.
            //
            // 1.95.0 changes in `package.json` only its version, still
            // without install scripts. Installed fresh on 2026-12-05, 1.94.0
            // and 1.95.0 resolve the same dependency versions, and `acp` is
            // still on the updater's skip list. `initialize`
            // (`protocolVersion: 1`) and the signed-out `session/new` answer
            // as 1.94.0 did apart from the version. The same zero-cost turns,
            // MCP servers from `mcp.json` and from `session/new` included,
            // match 1.94.0 frame for frame apart from the changes below, still
            // without an `fs/*` or `terminal/*` request, and so do the modes,
            // each model's `effort` values, the skill roots, what an untrusted
            // folder leaves off and the session files; a `session/load` of a
            // 1.94.0 session in 1.95.0 replays it identically. Command Code now
            // loads Agent Plugins: each folder with a `plugin.json` under
            // `~/.commandcode/plugins` (where `command-code plugins` installs
            // them) or `~/.agents/plugins` adds the skills in its `skills/` and
            // the servers in its `mcp.json`, in every folder, trusted or not.
            // Its skills join the command list and the model's skills like any
            // other, its servers reach the model as
            // `mcp__<plugin>_<server>__<tool>`, and the permission request for
            // one of their tools is titled "<tool name> from Agent Plugin
            // <plugin>" while the tool call keeps the bare name. codeg's MCP
            // and skills settings list neither; plugins stay Command Code's.
            // A shell command that writes to both streams now returns
            // "stdout:\n…\nstderr:\n…" where 1.94.0 joined the two
            // unlabelled; a failure's result still opens with "Exit code: N".
            // Messaging between sessions keeps its two tools but leaves the
            // command list (no `/peers`), its off switch is now
            // `CMD_SESSION_MESSAGES=0` (`CMD_PEERS` is no longer read), and a
            // session codeg runs still sends but never receives. The `model`
            // option gains `minimax/minimax-m4`,
            // `thinkingmachines/inkling-2-small`, `recursive/flint-v1.1:free`,
            // `reflection/beam-contributor:free` and
            // `subquadratic/subq-savant-1.4`, and drops
            // `recursive/flint-v1.0:free`, which the catalog now hides:
            // selecting it fails with "Unknown model". On SIGINT, SIGTERM or
            // SIGHUP, `acp` now stops the session and its stdio MCP servers
            // before it exits (within 5 s; SIGTERM exits 143), where 1.94.0
            // died at once. Either way no MCP server outlived it, and closing
            // its input still ends both cleanly. The CLI's calls to Command
            // Code's service move from `/alpha` to `/v1`; codeg makes none.
            //
            // 1.96.0 changes in `package.json` only its version, still
            // without install scripts. Installed fresh on 2026-12-08, 1.95.0
            // and 1.96.0 resolve the same dependency versions, and `acp` is
            // still on the updater's skip list. With the minified names
            // normalized, the ACP server is unchanged, and `initialize`
            // (`protocolVersion: 1`) and the signed-out `session/new` answer
            // as 1.95.0 did apart from the version. The same zero-cost turns,
            // MCP servers from `mcp.json` and from `session/new` included,
            // match 1.95.0 frame for frame and send the same model requests,
            // still without an `fs/*` or `terminal/*` request, and so do the
            // MCP servers each session starts (an Agent Plugin's included),
            // the modes, the slash commands, each model's `effort` values and
            // the session files; a `session/load` of a 1.95.0 session in
            // 1.96.0 replays it identically. The `model` option gains
            // `stealth/tinsel-alpha:free` (no effort), which 1.95.0 refused as
            // "Unknown model", and drops nothing;
            // `subquadratic/subq-savant-1.4` turns free in the catalog under
            // the same id. The rest is the terminal UI's: on a Go plan it shows
            // a "Sponsored" line after a turn on a Command Code model, fetched
            // from the service's `/v1/ads` with the latest prompt and reply
            // (never for local-only, BYOK or `CMD_ZDR` sessions), and `acp`
            // never loads it.
            //
            // 1.96.2, after 1.96.1, changes in `package.json` only its version,
            // still without install scripts. Installed fresh on 2026-12-15,
            // 1.96.0, 1.96.1 and 1.96.2 resolve the same dependency versions,
            // and `acp` is still on the updater's skip list. `initialize`
            // (`protocolVersion: 1`) and the signed-out `session/new` answer
            // as 1.96.0 did apart from the version. The same zero-cost turns,
            // MCP servers from `mcp.json` and from `session/new` included,
            // match 1.96.0 frame for frame apart from the model list and send
            // the same model requests, still without an `fs/*` or `terminal/*`
            // request, and so do the modes, the slash commands, the MCP
            // servers each session starts and the session files; a
            // `session/load` of a 1.96.0 session in 1.96.2 replays it
            // identically. What changed is where the `model` option comes
            // from. `acp` now loads Command Code's live model catalog: unless
            // the session is local-only or `CMD_DISABLE_REMOTE_MODEL_CATALOG=1`
            // is set, it fetches `/provider/v1/models` from Command Code's
            // service at launch, without credentials and signed in or not
            // (cached under `~/.commandcode/cache/model-catalog`, rechecked
            // every 15 minutes), and `session/new` and `session/load` list
            // that catalog, waiting at most 2 s for a fetch still in flight (a
            // 6 s fetch held the first `session/new` 2.1 s). Against a fake
            // service, a model the catalog adds is listed and selectable, one
            // it drops is refused as "Unknown model", and one that needs a
            // newer CLI is left out; local-only or offline, the list is the
            // catalog bundled with the release. Either way it now follows the
            // catalog's order (DeepSeek, Kimi, GLM and other open models first,
            // Claude and GPT further down) where 1.96.0 led with Claude. The
            // `model` option gains `stealth/crux-alpha:free` (1.96.1),
            // `gpt-6.3-astra`, `meta/muse-ember-1.1`, `meta/muse-ember-1.1:free`
            // and `subquadratic/subq-savant-1.4:free`, and drops
            // `stealth/tinsel-alpha:free`: selecting it fails with "Unknown
            // model", and a session that last used it still reopens on it. MiMo
            // V2.6 Pro, Pro UltraSpeed and Flash gain an `effort` of off or
            // high (1.96.1). A request the service refuses as
            // `upgrade_required` now starts the updater in the terminal UI and
            // in `-p`, not in `acp`, where the prompt still fails with the
            // service's message (-32603, `data.status`). Grouped tool calls and
            // the 5-minute credit check are the terminal UI's.
            //
            // 1.100.1, audited from 1.96.2 (1.96.3 to 1.100.0 in between),
            // changes in `package.json` only its version and one dev-only
            // `@commandcode/design-canvas` pin, still without install
            // scripts; the package adds the `/design` canvas's web app under
            // `dist/design-canvas`. Installed fresh on 2026-12-21, 1.96.2 and
            // 1.100.1 resolve the same dependency versions, and `acp` is still
            // on the updater's skip list. With the minified names normalized,
            // the ACP server is unchanged, and `initialize`
            // (`protocolVersion: 1`) and the signed-out `session/new` answer
            // as 1.96.2 did apart from the version. The same zero-cost turns,
            // MCP servers from `mcp.json` and from `session/new` included,
            // match 1.96.2 frame for frame apart from the two changes below
            // and send the model the same tools, still without an `fs/*` or
            // `terminal/*` request, and so do the modes, the slash commands,
            // each model's `effort` values, the MCP servers each session
            // starts, the session files and the live catalog fetch; a
            // `session/load` of a 1.96.2 session in 1.100.1 replays it
            // identically. A tool call that fails a third time in a row with
            // the same input and the same error now ends the turn (1.98.0):
            // that call's failed `tool_call_update` carries the error and a
            // "Stopped: <tool> failed 3 times in a row …" note, and the prompt
            // answers `end_turn` with no closing `agent_message_chunk`, where
            // 1.96.2 let the model go on. The `model` option gains
            // `mistral/mistral-5-flash`, `mistral/mistral-5-nano` and
            // `google/gemini-helium`, and drops `meta/muse-ember-1.1:free`,
            // `meta/muse-spark-1.2-contributor`,
            // `meta/muse-spark-1.3-contributor` and
            // `subquadratic/subq-savant-1.4:free`, which the catalog now
            // hides: selecting one fails with "Unknown model", and a session
            // that last used one still reopens on it. A request refused with
            // an unexplained HTTP 400 while the conversation is near the
            // model's context window is now compacted and retried instead of
            // failing the prompt (1.99.0; read from the bundle, not
            // reproduced). The `/design` canvas and its `canvas_*` tools
            // (offered only once the canvas is open in the terminal),
            // `/wrapped`, MOAT credits, send-now and the Esc stop note are the
            // terminal UI's; the `acp` hints now say `cmdc` on Windows, while
            // the sign-in error keeps its code and text.
            //
            // 1.100.3, audited from 1.100.1 (1.100.2 in between), changes in
            // `package.json` only its version, still without install scripts;
            // the package adds `dist/design-canvas-headless`. Installed fresh
            // on 2026-12-24, both resolve the same dependency versions. The
            // same zero-cost turns, signed-out answers, `session/load` replays,
            // MCP servers, session files and catalog fetch match 1.100.1 apart
            // from the model list and when one `available_commands_update`
            // arrives, and each release loads a session the other wrote. The
            // `model` option gains `claude-opus-5-6` and `claude-sonnet-5-6`
            // (`effort` low to max) and `subquadratic/subq-savant-1.5` (low,
            // high, max) and drops none; `amazon/ergo-1.0` loses its `effort`
            // option, and a session left on one of its levels still reopens.
            // The rest of the changelog is the terminal UI's and the `/design`
            // canvas's, apart from a `CommandCode-Session-Id` header for a
            // custom provider pointed at Command Code's own API.
            distribution: AgentDistribution::Npx {
                version: "1.100.3",
                package: "command-code@1.100.3",
                cmd: "command-code",
                args: &["acp"],
                env: &[],
                // package.json declares `engines.node: ">=22"`, and the bin
                // refuses to start on anything older.
                node_required: Some("22.0.0"),
            },
        },
        AgentType::MiniMaxCode => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "MiniMax Code",
            description: "MiniMax's terminal coding agent (native ACP via mcode acp)",
            // Launch the user's installation, retaining its native login and
            // config. No wrapper, copied credentials or managed binary cache.
            // Models/modes, streaming and permission requests use the generic
            // ACP pipeline. Models are advertised through configOptions, not
            // a hard-coded catalogue or the legacy session/set_model method.
            // History is the Codeg-owned ACP transcript; native CLI history
            // is deliberately not scanned without a stable import contract.
            distribution: AgentDistribution::System {
                cmd: "mcode",
                args: &["acp"],
                env: &[],
                install_url: "https://github.com/MiniMax-AI/minimax-code#quick-start",
                // Leave upgrades to the official CLI installer until an
                // unattended updater contract is verified.
                update_args: None,
            },
        },
        AgentType::Copilot => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "GitHub Copilot",
            description: "GitHub's coding agent (native ACP via copilot --acp)",
            // The CLI signs in on its own (`copilot login`, or a token in the
            // environment it reads itself); codeg never sees the credential.
            //
            // 1.0.129, driven over stdio against a scripted model server: modes,
            // models and `allow_all` as `configOptions`, steering, a prompt
            // whose answer waits for background commands and sub-agents,
            // `session/load`, and Stop (see `acp::dialect::copilot`).
            distribution: AgentDistribution::Npx {
                version: "1.0.129",
                package: "@github/copilot@1.0.129",
                cmd: "copilot",
                args: &["--acp"],
                // The CLI replaces itself by default; the pinned install is
                // codeg's to move.
                env: &[("COPILOT_AUTO_UPDATE", "false")],
                // package.json declares no `engines`, but the bin finds the
                // platform's executable with `import.meta.resolve`: on an older
                // Node it reports a missing platform package instead.
                node_required: Some("20.6.0"),
            },
        },
        // Handled by the early return above; keep this match exhaustive.
        AgentType::Custom(_) => unreachable!("custom agents resolve via custom_registry"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_npx_version(
        agent_type: AgentType,
        expected_version: &str,
        expected_package: &str,
        expected_node_required: Option<&str>,
    ) {
        let meta = get_agent_meta(agent_type);
        match meta.distribution {
            AgentDistribution::Npx {
                version,
                package,
                node_required,
                ..
            } => {
                assert_eq!(version, expected_version);
                assert_eq!(package, expected_package);
                assert_eq!(node_required, expected_node_required);
                assert_eq!(meta.registry_version(), Some(expected_version));
            }
            other => {
                panic!("expected npx distribution for {agent_type:?}, got {other:?}");
            }
        }
    }

    fn assert_binary_version(
        agent_type: AgentType,
        expected_version: &str,
        expected_release_path: &str,
    ) {
        let meta = get_agent_meta(agent_type);
        match meta.distribution {
            AgentDistribution::Binary {
                version, platforms, ..
            } => {
                assert_eq!(version, expected_version);
                assert_eq!(meta.registry_version(), Some(expected_version));
                for platform in platforms {
                    assert!(
                        platform.url.contains(expected_release_path),
                        "{} URL did not use {expected_release_path}: {}",
                        platform.platform,
                        platform.url
                    );
                }
            }
            other => {
                panic!("expected binary distribution for {agent_type:?}, got {other:?}");
            }
        }
    }

    /// Antigravity is a MANAGED binary again: Google publishes the CLI as one
    /// self-contained executable per target under a plain release tag, which is
    /// exactly what the binary cache installs, so codeg downloads and pins it.
    ///
    /// What must not drift: every platform `current_platform()` can name has an
    /// archive with a digest; the pinned URL carries the pinned version (that
    /// is what `supports_custom_version` keys off, and the same substitution
    /// really does fetch another release); the archive is FLAT, so `dir_entry`
    /// is `None`; and the launch is `acp` with the auto-update opt-out in env.
    #[test]
    fn antigravity_pins_one_self_contained_cli_per_platform() {
        let meta = get_agent_meta(AgentType::Antigravity);
        assert!(meta.supports_mcp);
        assert_eq!(registry_id_for(AgentType::Antigravity), "antigravity-acp");
        assert_eq!(meta.registry_version(), Some(ANTIGRAVITY_CLI_VERSION));
        assert_eq!(ANTIGRAVITY_CLI_VERSION, "1.6.4");
        match meta.distribution {
            AgentDistribution::Binary {
                version,
                cmd,
                args,
                env,
                platforms,
                dir_entry,
            } => {
                assert_eq!(version, ANTIGRAVITY_CLI_VERSION);
                // The file name INSIDE the archives; Windows gets `.exe`
                // appended by `binary_cache::executable_file_name`.
                assert_eq!(cmd, "antigravity");
                assert_eq!(args, &["acp"]);
                // The managed copy must not replace itself inside codeg's
                // per-version cache dir.
                assert_eq!(env, &[(ANTIGRAVITY_DISABLE_AUTO_UPDATE_ENV, "true")]);
                // Flat archive: one executable, copied out — no tree.
                assert!(
                    dir_entry.is_none(),
                    "the release archive holds a single file, so the dir-tree path must not be used"
                );
                assert_eq!(platforms.len(), 6);
                for platform in [
                    "darwin-aarch64",
                    "darwin-x86_64",
                    "linux-aarch64",
                    "linux-x86_64",
                    "windows-aarch64",
                    "windows-x86_64",
                ] {
                    let binary = platforms
                        .iter()
                        .find(|p| p.platform == platform)
                        .unwrap_or_else(|| panic!("no archive for {platform}"));
                    assert!(
                        binary.url.contains(ANTIGRAVITY_CLI_VERSION),
                        "{platform} URL does not name the pinned release: {}",
                        binary.url
                    );
                    // Every archive IS digested: these URLs no longer live in
                    // the repository as reviewable constants only, they are
                    // fetched from a release page like a custom agent's.
                    let digest = binary
                        .sha256
                        .unwrap_or_else(|| panic!("no digest for {platform}"));
                    assert_eq!(digest.len(), 64, "{platform}: {digest}");
                    assert!(
                        digest.chars().all(|c| c.is_ascii_hexdigit()),
                        "{platform}: {digest}"
                    );
                }
                // The Linux lane is the glibc build, the one Google's own
                // `install.sh` picks on every host without a musl loader;
                // codeg's own Linux builds are glibc too (see the Dockerfile).
                for platform in ["linux-aarch64", "linux-x86_64"] {
                    let url = platforms
                        .iter()
                        .find(|p| p.platform == platform)
                        .unwrap()
                        .url;
                    assert!(
                        !url.contains("musl"),
                        "{platform} must not pin the musl build: {url}"
                    );
                }
            }
            other => panic!("expected binary distribution for Antigravity, got {other:?}"),
        }
        // The pinned URL carries the version, so Custom install genuinely
        // selects another release (the tag names the archives).
        assert!(meta.supports_custom_version());
    }

    /// A binary agent whose archives are named after an opaque build id rather
    /// than the release: substituting a requested version into its URL is a
    /// no-op, so the same archive would come down and get cached under whatever
    /// number was typed. Every platform carries the same build id so the
    /// assertion below holds whichever one `current_platform()` resolves to.
    ///
    /// Antigravity was this shape until Google renamed its archives after the
    /// release (it pins them now — see its entry); the entry is kept synthetic
    /// so the rule stays covered without waiting for another agent to ship an
    /// untemplatable URL.
    const BUILD_ID_URL_PLATFORMS: &[PlatformBinary] = &[
        PlatformBinary {
            platform: "darwin-aarch64",
            url: "https://example.invalid/agent_20260818_01_RC01-darwin-arm64.zip",
            sha256: None,
        },
        PlatformBinary {
            platform: "darwin-x86_64",
            url: "https://example.invalid/agent_20260818_01_RC01-darwin-x64.zip",
            sha256: None,
        },
        PlatformBinary {
            platform: "linux-aarch64",
            url: "https://example.invalid/agent_20260818_01_RC01-linux-arm64.zip",
            sha256: None,
        },
        PlatformBinary {
            platform: "linux-x86_64",
            url: "https://example.invalid/agent_20260818_01_RC01-linux-x86_64.zip",
            sha256: None,
        },
        PlatformBinary {
            platform: "windows-aarch64",
            url: "https://example.invalid/agent_20260818_01_RC01-windows-arm64.zip",
            sha256: None,
        },
        PlatformBinary {
            platform: "windows-x86_64",
            url: "https://example.invalid/agent_20260818_01_RC01-windows-x86_64.zip",
            sha256: None,
        },
    ];

    /// The URL is what decides whether a custom version can be installed, not
    /// the presence of a `version`.
    ///
    /// An agent can have both a registry version and download URLs that never
    /// mention it, and then substituting a requested version into the URL is a
    /// no-op: the same archive comes down and gets cached under whatever number
    /// was typed, leaving `installed_version` describing a build that was never
    /// fetched. The settings page used to offer the control to every binary
    /// agent with a version, which is exactly that inference.
    #[test]
    fn custom_version_install_follows_the_url_not_the_version_field() {
        let build_id_agent = AcpAgentMeta {
            agent_type: AgentType::Custom("build-id-agent"),
            supports_mcp: true,
            name: "Build Id Agent",
            description: "an agent whose archives are named after a build id",
            distribution: AgentDistribution::Binary {
                version: "1.0.0",
                cmd: "agent",
                args: &[],
                env: &[],
                platforms: BUILD_ID_URL_PLATFORMS,
                dir_entry: None,
            },
        };
        assert!(
            !build_id_agent.supports_custom_version(),
            "a build-id URL carries no version, so one cannot be templated in"
        );
        // Cursor is the control: a binary agent whose release path IS its
        // pinned version, so the substitution genuinely selects a build.
        assert!(get_agent_meta(AgentType::Cursor).supports_custom_version());
        // Antigravity is too, now that Google names its archives after the
        // release tag (`.../download/1.6.4/agy_cli_windows_x64.zip`).
        assert!(get_agent_meta(AgentType::Antigravity).supports_custom_version());
        // npx installs `<package>@<version>` directly — no URL involved.
        assert!(get_agent_meta(AgentType::Codex).supports_custom_version());
    }

    // Cursor is one of two dir-tree binary agents: the archive must be kept
    // intact (bundled Node runtime) and launched via the in-tree entry
    // script, never copied out as a single file.
    #[test]
    fn cursor_pins_dir_tree_binary() {
        let meta = get_agent_meta(AgentType::Cursor);
        assert_binary_version(
            AgentType::Cursor,
            "2026.12.15-99da7c2",
            "/lab/2026.12.15-99da7c2/",
        );
        match meta.distribution {
            AgentDistribution::Binary {
                cmd,
                args,
                platforms,
                dir_entry,
                ..
            } => {
                assert_eq!(cmd, "cursor-agent");
                assert_eq!(args, &["acp"]);
                assert_eq!(platforms.len(), 6);
                let entry = dir_entry.expect("cursor must use dir-tree extraction");
                assert_eq!(entry.unix, "dist-package/cursor-agent");
                assert_eq!(entry.windows, "dist-package/cursor-agent.cmd");
            }
            other => panic!("expected binary distribution for Cursor, got {other:?}"),
        }
        // OpenCode stays on the single-binary copy-out path.
        match get_agent_meta(AgentType::OpenCode).distribution {
            AgentDistribution::Binary { dir_entry, .. } => assert!(dir_entry.is_none()),
            other => panic!("expected binary distribution for OpenCode, got {other:?}"),
        }
    }

    // Kiro is the one SYSTEM agent: its installers (a .dmg, an .msi, a Linux
    // install.sh) are nothing the binary cache can replay, so there is no pin,
    // no custom version, and the launch is the user's own `kiro-cli acp` —
    // upgraded in place by the CLI's own updater.
    #[test]
    fn kiro_launches_the_system_cli_without_a_pin() {
        let meta = get_agent_meta(AgentType::Kiro);
        assert_eq!(registry_id_for(AgentType::Kiro), "kiro-cli");
        assert_eq!(from_registry_id("kiro-cli"), Some(AgentType::Kiro));
        assert_eq!(meta.registry_version(), None);
        assert!(!meta.supports_custom_version());
        assert!(!uses_cursor_acp_backend(AgentType::Kiro));
        match meta.distribution {
            AgentDistribution::System {
                cmd,
                args,
                env,
                install_url,
                update_args,
            } => {
                assert_eq!(cmd, "kiro-cli");
                assert_eq!(args, &["acp"]);
                assert!(env.is_empty());
                assert!(install_url.starts_with("https://kiro.dev/"));
                assert_eq!(update_args, Some(&["update", "--non-interactive"][..]));
            }
            other => panic!("expected system distribution for Kiro, got {other:?}"),
        }
        // Kiro, TRAE CLI and MiniMax Code use the system distribution; every
        // other built-in has a pinned version codeg installs itself
        // (Antigravity included — its CLI ships as a plain executable per
        // release target).
        for agent_type in builtin_acp_agents() {
            if !matches!(
                agent_type,
                AgentType::Kiro | AgentType::Trae | AgentType::MiniMaxCode
            ) {
                assert!(
                    get_agent_meta(agent_type).registry_version().is_some(),
                    "{agent_type:?} lost its pin"
                );
            }
        }
    }

    // TRAE CLI is the second SYSTEM agent: only its own install scripts set it
    // up, so there is no pin, the launch is the user's `traecli acp serve`,
    // and Upgrade runs the CLI's own `traecli update`. Its registry id must
    // stay clear of every id a hand-registered custom TRAE entry could carry.
    #[test]
    fn minimax_code_launches_native_acp_without_overriding_configuration() {
        let meta = get_agent_meta(AgentType::MiniMaxCode);
        assert_eq!(meta.name, "MiniMax Code");
        assert!(meta.supports_mcp);
        assert_eq!(
            registry_id_for(AgentType::MiniMaxCode),
            "codeg-minimax-code"
        );
        assert_eq!(
            from_registry_id("codeg-minimax-code"),
            Some(AgentType::MiniMaxCode)
        );
        assert!(meta.registry_version().is_none());
        assert!(!meta.supports_custom_version());
        assert!(acp_adapter_relation(AgentType::MiniMaxCode).is_none());
        match meta.distribution {
            AgentDistribution::System {
                cmd,
                args,
                env,
                install_url,
                update_args,
            } => {
                assert_eq!(cmd, "mcode");
                assert_eq!(args, &["acp"]);
                assert!(env.is_empty());
                assert_eq!(
                    install_url,
                    "https://github.com/MiniMax-AI/minimax-code#quick-start"
                );
                assert!(update_args.is_none());
            }
            other => panic!("expected native system distribution, got {other:?}"),
        }
        #[cfg(not(windows))]
        assert_eq!(
            binary_system_dirs(AgentType::MiniMaxCode),
            &[".minimax-code/bin"]
        );
        #[cfg(windows)]
        assert_eq!(
            binary_system_dirs(AgentType::MiniMaxCode),
            &[".minimax-code"]
        );
    }

    #[test]
    fn trae_launches_the_system_cli_without_a_pin() {
        let meta = get_agent_meta(AgentType::Trae);
        assert!(meta.supports_mcp);
        assert_eq!(meta.name, "TRAE CLI");
        assert_eq!(registry_id_for(AgentType::Trae), "codeg-trae-cli");
        assert_eq!(from_registry_id("codeg-trae-cli"), Some(AgentType::Trae));
        for hand_registered in ["trae", "traecli", "trae-cli"] {
            assert_ne!(registry_id_for(AgentType::Trae), hand_registered);
        }
        assert_eq!(meta.registry_version(), None);
        assert!(!meta.supports_custom_version());
        assert!(!uses_cursor_acp_backend(AgentType::Trae));
        assert!(acp_adapter_relation(AgentType::Trae).is_none());
        match meta.distribution {
            AgentDistribution::System {
                cmd,
                args,
                env,
                install_url,
                update_args,
            } => {
                assert_eq!(cmd, "traecli");
                assert_eq!(args, &["acp", "serve"]);
                assert!(env.is_empty());
                assert!(install_url.starts_with("https://docs.trae.cn/"));
                assert_eq!(update_args, Some(&["update"][..]));
            }
            other => panic!("expected system distribution for TRAE CLI, got {other:?}"),
        }
    }

    // Command Code is an npm CLI whose own `acp` subcommand is the server. It
    // must launch as `command-code`, never `cmd` (Windows' shell), and its
    // registry id must stay clear of every id a hand-registered custom entry
    // could carry.
    #[test]
    fn command_code_launches_the_portable_bin_with_the_acp_subcommand() {
        let meta = get_agent_meta(AgentType::CommandCode);
        assert!(meta.supports_mcp);
        assert_eq!(meta.name, "Command Code");
        assert_eq!(
            registry_id_for(AgentType::CommandCode),
            "codeg-command-code"
        );
        assert_eq!(
            from_registry_id("codeg-command-code"),
            Some(AgentType::CommandCode)
        );
        for hand_registered in ["command-code", "commandcode", "command_code", "cmd", "cmdc"] {
            assert_ne!(registry_id_for(AgentType::CommandCode), hand_registered);
        }
        assert!(!uses_cursor_acp_backend(AgentType::CommandCode));
        assert!(acp_adapter_relation(AgentType::CommandCode).is_none());
        match meta.distribution {
            AgentDistribution::Npx { cmd, args, env, .. } => {
                assert_eq!(cmd, "command-code");
                assert_eq!(args, &["acp"]);
                assert!(env.is_empty());
            }
            other => panic!("expected npx distribution for Command Code, got {other:?}"),
        }
    }

    // The executable behind `copilot` is the CLI itself, so it launches with its
    // own flag and codeg's pin must not move under it. Its registry id must stay
    // clear of every id a hand-registered custom entry could carry.
    #[test]
    fn copilot_launches_the_pinned_cli_without_its_own_updater() {
        let meta = get_agent_meta(AgentType::Copilot);
        assert!(meta.supports_mcp);
        assert_eq!(meta.name, "GitHub Copilot");
        assert_eq!(registry_id_for(AgentType::Copilot), "codeg-copilot");
        assert_eq!(from_registry_id("codeg-copilot"), Some(AgentType::Copilot));
        for hand_registered in ["copilot", "github-copilot", "github-copilot-cli"] {
            assert_ne!(registry_id_for(AgentType::Copilot), hand_registered);
        }
        assert!(!uses_cursor_acp_backend(AgentType::Copilot));
        assert!(acp_adapter_relation(AgentType::Copilot).is_none());
        match meta.distribution {
            AgentDistribution::Npx { cmd, args, env, .. } => {
                assert_eq!(cmd, "copilot");
                assert_eq!(args, &["--acp"]);
                assert_eq!(env, &[("COPILOT_AUTO_UPDATE", "false")]);
            }
            other => panic!("expected npx distribution for Copilot, got {other:?}"),
        }
    }

    #[test]
    fn steering_prompt_required_min_version_gates_the_agents_that_honor_it() {
        // The native-steering policy bit: only an adapter that honors the
        // `promptRequired` opt-in AND keeps the owning prompt in flight across
        // a steered turn gets a minimum version: the release that does both,
        // not the one that introduced the opt-in.
        // Everyone else stays None and rides the MCP pull channel (Claude Code,
        // Codex and Pi steer through their native drivers). Flipping an agent on here
        // without the runtime `agent_info.version` proof is not enough by
        // design.
        // deepseek-acp shipped `_session/steering` and the opt-in together.
        assert_eq!(
            steering_prompt_required_min_version(AgentType::DeepSeek),
            Some("0.14.0")
        );
        // Kimi Code ships steering, `promptRequired` included, in 2.11.0.
        assert_eq!(
            steering_prompt_required_min_version(AgentType::KimiCode),
            Some("2.11.0")
        );
        assert_eq!(
            steering_prompt_required_min_version(AgentType::Copilot),
            Some("1.0.125")
        );
        for agent in [
            AgentType::ClaudeCode,
            AgentType::Codex,
            AgentType::Pi,
            AgentType::Gemini,
            AgentType::OpenClaw,
            AgentType::Grok,
            AgentType::Antigravity,
            AgentType::Custom("acme"),
        ] {
            assert_eq!(steering_prompt_required_min_version(agent), None);
        }
    }

    #[test]
    fn cline_launch_env_keeps_sessions_in_process_and_the_pin_in_place() {
        // On cline's hub runtime a model switch after a session's first prompt
        // never reaches the requests, and in "auto" mode a session lands on the
        // hub whenever an earlier `cline --acp` left one running. Every launch
        // pins the in-process runtime instead (see the registry entry).
        let AgentDistribution::Npx { env, .. } = get_agent_meta(AgentType::Cline).distribution
        else {
            panic!("Cline is an npx agent");
        };
        // Nor may a session's exit move codeg's pinned install: cline's own
        // updater would `npm update -g cline` to whatever is latest.
        assert_eq!(
            env,
            &[
                ("CLINE_SESSION_BACKEND_MODE", "local"),
                ("CLINE_NO_AUTO_UPDATE", "1"),
            ]
        );
    }

    #[test]
    fn registry_pins_current_acp_agent_versions() {
        assert_npx_version(
            AgentType::Gemini,
            "0.60.0",
            "@google/gemini-cli@0.60.0",
            Some("20.0.0"),
        );
        // OpenClaw's floor is a RUNTIME gate (`node-version.mjs`), not just
        // `engines` metadata: 2026.9.3 retired the Node 22 lane and 2026.9.8
        // keeps that range, so this must stay at the lowest release the guard
        // admits (see the registry entry).
        assert_npx_version(
            AgentType::OpenClaw,
            "2026.9.8",
            "openclaw@2026.9.8",
            Some("24.16.0"),
        );
        assert_npx_version(
            AgentType::Cline,
            "3.0.77",
            "cline@3.0.77",
            Some("22.0.0"),
        );
        assert_npx_version(
            AgentType::CodeBuddy,
            "2.191.6",
            "@tencent-ai/codebuddy-code@2.191.6",
            Some("22.0.0"),
        );
        // Kimi Code must never land on 0.37.0–0.38.0: every session in that
        // range dies on the codeg-mcp stdio entry (see the registry entry).
        assert_npx_version(
            AgentType::KimiCode,
            "2.11.0",
            "@moonshot-ai/kimi-code@2.11.0",
            Some("24.15.0"),
        );
        assert_npx_version(
            AgentType::Grok,
            "1.0.116",
            "@xai-official/grok@1.0.116",
            Some("20.0.0"),
        );
        assert_npx_version(
            AgentType::DeepSeek,
            "0.15.0",
            "deepseek-acp@0.15.0",
            Some("22.19.0"),
        );
        assert_npx_version(
            AgentType::Qoder,
            "1.2.5",
            "@qoder-ai/qodercli@1.2.5",
            Some("20.9.0"),
        );
        assert_npx_version(
            AgentType::CommandCode,
            "1.100.3",
            "command-code@1.100.3",
            Some("22.0.0"),
        );
        assert_npx_version(
            AgentType::Copilot,
            "1.0.129",
            "@github/copilot@1.0.129",
            Some("20.6.0"),
        );
        assert_binary_version(AgentType::OpenCode, "2.6.7", "/releases/download/v2.6.7/");
        // Hermes rides the community npm bridge (upstream retired its PyPI
        // channel at 0.19.0; see the registry entry). The npm package version
        // tracks the upstream version 1:1, and the pin must stay EXACT — the
        // audited wrapper code is only what the pinned version ships.
        assert_npx_version(
            AgentType::Hermes,
            "1.1.0",
            "hermes-agent@1.1.0",
            Some("20.0.0"),
        );
    }

    /// Claude Code, Codex and Pi name their CLI and nothing an ACP launch
    /// could start; their versions are the catalog's.
    #[test]
    fn the_native_agents_name_a_cli_and_nothing_to_launch_over_acp() {
        for (agent, command) in [
            (AgentType::ClaudeCode, "claude"),
            (AgentType::Codex, "codex"),
            (AgentType::Pi, "pi"),
        ] {
            let meta = get_agent_meta(agent);
            let record = crate::agents::catalog::record(agent).expect("a catalog record");
            assert!(
                matches!(meta.distribution, AgentDistribution::Native { cmd } if cmd == command),
                "{agent:?}: {:?}",
                meta.distribution
            );
            assert_eq!(record.command, command, "{agent:?}");
            assert_eq!(meta.registry_version(), record.tested_version.as_deref());
            assert!(meta.registry_version().is_some(), "{agent:?}");
            assert!(meta.supports_custom_version(), "{agent:?}");
        }
        for agent in builtin_acp_agents() {
            let native = matches!(
                get_agent_meta(agent).distribution,
                AgentDistribution::Native { .. }
            );
            assert_eq!(
                native,
                matches!(
                    agent,
                    AgentType::ClaudeCode | AgentType::Codex | AgentType::Pi
                ),
                "{agent:?}"
            );
        }
    }

    // The Hermes launch command must be the wrapper's `hermes` bin with the
    // `acp` subcommand — the package's OTHER bins (`hermes-agent`,
    // `hermes-npm`) map to different console scripts (`agent.legacy_cli:main`
    // and the bridge maintenance CLI), not the ACP adapter. `resolve_npx_command`
    // checks PATH and `~/.local/bin` before the npm prefix, so an
    // official-installer `hermes` keeps outranking the npm-managed copy
    // without any policy bit.
    #[test]
    fn hermes_launches_the_hermes_bin_with_acp_subcommand() {
        let meta = get_agent_meta(AgentType::Hermes);
        match meta.distribution {
            AgentDistribution::Npx { cmd, args, .. } => {
                assert_eq!(cmd, "hermes");
                assert_eq!(args, &["acp"]);
            }
            other => panic!("expected npx distribution for Hermes, got {other:?}"),
        }
    }

    // qoder redacts its own token counters unless this env is truthy, and a
    // transcript full of zeros parses cleanly — the gauge just reads 0 forever
    // with nothing to flag it. Pin the pair so dropping it fails loudly here
    // instead of silently in the UI.
    #[test]
    fn qoder_launches_with_token_usage_exposed() {
        let meta = get_agent_meta(AgentType::Qoder);
        match meta.distribution {
            AgentDistribution::Npx { env, .. } => {
                assert!(
                    env.contains(&("QODER_EXPOSE_TOKEN_USAGE", "1")),
                    "qoder must launch with token redaction off, got {env:?}"
                );
            }
            other => panic!("expected npx distribution for Qoder, got {other:?}"),
        }
    }

    // From 1.1.94 qoder runs model-started sub-agents in the background and
    // streams the reply out of turn, where codeg drops it; this env keeps them
    // in the foreground so the reply lands in the prompt that started them.
    #[test]
    fn qoder_launches_with_sub_agents_in_the_foreground() {
        let meta = get_agent_meta(AgentType::Qoder);
        match meta.distribution {
            AgentDistribution::Npx { env, .. } => {
                assert!(
                    env.contains(&("QODER_ENABLE_AGENT_SESSIONS", "0")),
                    "qoder must launch with background agent sessions off, got {env:?}"
                );
            }
            other => panic!("expected npx distribution for Qoder, got {other:?}"),
        }
    }

    #[test]
    fn uses_cursor_acp_backend_matches_resolved_launch_spec() {
        assert!(uses_cursor_acp_backend(AgentType::Cursor));
        assert!(!uses_cursor_acp_backend(AgentType::Codex));
        assert!(!uses_cursor_acp_backend(AgentType::ClaudeCode));
        assert!(!uses_cursor_acp_backend(AgentType::Custom("acme")));

        assert!(launch_spec_uses_cursor_acp("cursor-agent", &["acp"]));
        assert!(launch_spec_uses_cursor_acp("cursor-agent.cmd", &["acp"]));
        assert!(launch_spec_uses_cursor_acp(
            "./dist-package/cursor-agent.cmd",
            &["acp"]
        ));
        assert!(!launch_spec_uses_cursor_acp("cursor-agent", &[]));
        assert!(!launch_spec_uses_cursor_acp("codex-acp", &[]));
        assert!(!launch_spec_uses_cursor_acp("cursor-agent", &["stdio"]));
    }

    // Only ZCode ships as a third-party ACP adapter wrapping a vendor CLI of a
    // different name. Every other agent runs the vendor CLI itself, so claiming
    // an adapter relation for one would make preflight explain a split that
    // doesn't exist.
    #[test]
    fn acp_adapter_relation_covers_only_wrapper_agents() {
        for agent_type in all_acp_agents() {
            let relation = acp_adapter_relation(agent_type);
            assert_eq!(
                relation.is_some(),
                agent_type == AgentType::ZCode,
                "unexpected adapter relation for {agent_type:?}"
            );
            // The whole point is that the vendor CLI's name differs from the
            // adapter command codeg actually launches.
            if let Some(relation) = relation {
                match get_agent_meta(agent_type).distribution {
                    AgentDistribution::Npx { cmd, .. } => {
                        assert_ne!(cmd, relation.native_cmd, "{agent_type:?}")
                    }
                    other => panic!("expected npx distribution for {agent_type:?}, got {other:?}"),
                }
            }
        }
    }

    // OpenClaw rejects MCP server entries inside `mcpServers` (the empty `[]`
    // field is still serialized and tolerated) and fails session/new on any
    // entry, so it must be the only BUILT-IN with `supports_mcp == false`.
    // Every other built-in (current and future) keeps it `true`, so a newly
    // added agent that wrongly opts out — or a regression flipping OpenClaw
    // back on — trips this assert. Custom agents are deliberately out of
    // scope: their flag is a stored, user-set declaration
    // (`CustomAgentDef::supports_mcp`), so a registry hydrated by another test
    // may legitimately hold an opted-out one.
    #[test]
    fn only_builtin_openclaw_opts_out_of_mcp() {
        for agent_type in builtin_acp_agents() {
            let meta = get_agent_meta(agent_type);
            assert_eq!(
                meta.supports_mcp,
                agent_type != AgentType::OpenClaw,
                "unexpected supports_mcp for {agent_type:?}"
            );
        }
    }
}
