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
            AgentDistribution::Npx { .. } => true,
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
/// plain release tag (`1.6.2`), which is exactly the shape the binary cache
/// installs — the same bytes its own `install.sh` / `install.ps1` fetch.
const ANTIGRAVITY_CLI_VERSION: &str = "1.6.2";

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
        url: "https://github.com/google-antigravity/antigravity-cli/releases/download/1.6.2/agy_cli_mac_arm64.tar.gz",
        sha256: Some("4efcdc73c64d8b4021f0eab2b448da902fad8d7398c632fc32de66964e82e59a"),
    },
    PlatformBinary {
        platform: "darwin-x86_64",
        url: "https://github.com/google-antigravity/antigravity-cli/releases/download/1.6.2/agy_cli_mac_x64.tar.gz",
        sha256: Some("a721cb3281d1e503a5e176f2ad6747f163e4a9c89b2293fcc5b2105f1967c2e3"),
    },
    PlatformBinary {
        platform: "linux-aarch64",
        url: "https://github.com/google-antigravity/antigravity-cli/releases/download/1.6.2/agy_cli_linux_arm64.tar.gz",
        sha256: Some("857296f25ea145a2f435690a67bb9b5ffabcf1d6d9841be3d03a3a0cd0b25a69"),
    },
    PlatformBinary {
        platform: "linux-x86_64",
        url: "https://github.com/google-antigravity/antigravity-cli/releases/download/1.6.2/agy_cli_linux_x64.tar.gz",
        sha256: Some("5d27b2b25f8a142815bf412d9a0bbde5e0cba4839f04616e6032f142b190736a"),
    },
    PlatformBinary {
        platform: "windows-aarch64",
        url: "https://github.com/google-antigravity/antigravity-cli/releases/download/1.6.2/agy_cli_windows_arm64.zip",
        sha256: Some("4a05a46e86a8edbb3a340d2f5f217d6b528b0d46bee37599c5054327e9c79dc1"),
    },
    PlatformBinary {
        platform: "windows-x86_64",
        url: "https://github.com/google-antigravity/antigravity-cli/releases/download/1.6.2/agy_cli_windows_x64.zip",
        sha256: Some("901fb1050c3806a5acd1143b4c7d3a1a74f7b355976e2d7de6a5782e563d54f1"),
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

/// The twenty built-in agents. Excludes user-registered custom agents — use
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
    ]
}

/// Every agent codeg can currently drive: the twenty built-ins followed by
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
/// All but three of the built-ins distribute the vendor's own CLI, so a user's
/// existing global install is found by the launch gate as-is. Claude Code and
/// Codex wrap their CLIs through ACP adapters: neither `claude` nor `codex` speaks ACP, so codeg
/// installs a separate adapter package (`claude-agent-acp` / `codex-acp`,
/// maintained by the Agent Client Protocol org) whose command name has nothing
/// to do with the vendor CLI's. That mismatch is the single most reported
/// confusion ("I have claude installed, why does codeg say it isn't?"), so
/// preflight and diagnostics probe the vendor CLI too and explain the split.
/// ZCode uses a community adapter which requires the official ZCode runtime.
#[derive(Debug, Clone, Copy)]
pub struct AcpAdapterRelation {
    /// The vendor CLI users install themselves, e.g. "claude".
    pub native_cmd: &'static str,
    /// Display name for that CLI, e.g. "Claude Code CLI".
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

/// Adapter relation for an agent, or `None` when codeg's entry IS the vendor's
/// own CLI. ZCode also requires a separate community adapter.
///
/// Adding an entry here changes what preflight/diagnostics report — keep the
/// `acp_adapter_relation_covers_only_wrapper_agents` test in sync.
pub fn acp_adapter_relation(agent_type: AgentType) -> Option<AcpAdapterRelation> {
    match agent_type {
        AgentType::ClaudeCode => Some(AcpAdapterRelation {
            native_cmd: "claude",
            native_label: "Claude Code CLI",
            shared_config_dir: "~/.claude",
            // The native installer targets ~/.local/bin; older builds used
            // ~/.claude/local.
            extra_dirs: &[".local/bin", ".claude/local"],
            docs_url: ACP_ADAPTER_DOCS_URL,
        }),
        AgentType::Codex => Some(AcpAdapterRelation {
            native_cmd: "codex",
            native_label: "Codex CLI",
            shared_config_dir: "~/.codex",
            extra_dirs: &[".local/bin"],
            docs_url: ACP_ADAPTER_DOCS_URL,
        }),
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

/// Docs anchor explaining the adapter/vendor-CLI split. The zh mirror carries
/// the same explicit `{#acp-adapters}` anchor.
const ACP_ADAPTER_DOCS_URL: &str = "https://docs.codeg.app/guide/supported-agents#acp-adapters";

/// The oldest pi codeg supports with the pinned pi-acp. Opening a session needs
/// pi 0.81.0: pi-acp 0.0.34 asks pi for the current model's thinking levels
/// (`get_available_thinking_levels`, new in pi 0.81.0) on every `session/new`
/// and `session/load`, and fails the open without it; 0.0.35 and 0.0.36 still
/// do (the failure text is unchanged, see `pi_runtime_is_outdated`). Native
/// steering (pi-acp 0.0.36) needs pi 0.84.4, whose `clear_queue` RPC is how a
/// Stop drops a steered note pi has not taken yet (see
/// `steering_prompt_required_min_version`), so the floor is 0.84.4. (0.0.35's session naming needs nothing newer:
/// it reads `get_state`'s `sessionName` when there is one, and a pi without
/// `set_session_name` only leaves the session unnamed.) pi-acp 0.0.36's README
/// asks for pi 0.99.0, whose `prompt` response carries a `disposition`: on an
/// older pi a session opens and runs normally, but an extension command that
/// starts no model run never ends its turn (as every such command did under
/// 0.0.35). Move it with the pin (see `AgentType::Pi` below); the settings panel
/// warns with the same value (`PI_MIN_RUNTIME_VERSION` in `src/lib/pi-config.ts`,
/// held equal by a test).
pub const PI_MIN_RUNTIME_VERSION: &str = "0.84.4";

/// The `@openai/codex` the pinned codex-acp drives (`AgentType::Codex` below),
/// for when the installed copy's own package.json cannot be read. A runtime
/// resolved to this value is marked unconfirmed (`codex_runtime`), so it never
/// counts as the version a catalog was checked against. Move it with the pin.
pub const CODEX_NESTED_VERSION_FALLBACK: &str = "0.177.4";

/// The npm package the built-in Claude Code entry runs — and the name the
/// adapter reports as `agentInfo.name` at `initialize`, which is its
/// `packageJson.name` (read from the 0.58.1 to 0.98.0 sources). A custom agent
/// whose running adapter reports exactly this name follows the Claude Code
/// steering policy (`connection.rs::steering_policy_agent`).
pub const CLAUDE_AGENT_ACP_PACKAGE: &str = "@agentclientprotocol/claude-agent-acp";

/// Minimum adapter version whose `_session/steering` honors the
/// `_meta.steering.idleBehavior = "promptRequired"` opt-in — one of the three
/// gates for codeg's NATIVE live-feedback push channel (synthesized into
/// `SessionState.native_steering_available` at initialize; see
/// `connection.rs::init_advertises_steering`).
///
/// `None` means "never steer natively" even when the adapter advertises
/// `_meta.steering.supported`: an adapter that ignores the opt-in falls back
/// to `startedNewTurn` on the turn-end race — a detached turn no host request
/// owns, which codeg's turn-scoped runtime must never trigger. codex-acp
/// shipped `_session/steering` without the opt-in from 1.1.6 through 2.3.0;
/// 2.4.0 implements it (see the codex arm below).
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
        // 0.64.0 (#919) added the `promptRequired` opt-in, but the ACTIVE path
        // stayed unsound until 0.65.0 (#958): steering is delivered at priority
        // `now`, which makes the CLI ABORT the running cycle, and that cycle's
        // ordinary result settled the owning `session/prompt` as a clean
        // `end_turn` while the steered work was still going — the continuation
        // then streamed with no turn in flight (#934, reported and reproduced
        // from codeg). 0.65.0 records a steered turn's results instead of
        // settling on them and settles at the SDK `idle` spanning both cycles,
        // so the floor is the FIRST release carrying that fix, not the one that
        // introduced the opt-in. Every 0.64.x — including 0.64.2, which only
        // reverted an unrelated ExitPlanMode change — still carries the bug and
        // is held to the pull channel by the runtime version gate.
        //
        // Claude Code 2.1.286 (claude-agent-acp 0.85.0) narrows the abort to
        // generation: a steer that lands during a foreground TOOL call moves
        // the tool to the background and may join the running cycle (one result
        // naming both messages). The prompt still settles on the result that
        // answers the steer — measured live; see the claude entry's (qq) for
        // what moving the tool cost codeg.
        //
        // claude-agent-acp 0.117.0 (#1809) sends the steer at priority `next`
        // instead of `now`: the CLI moves no tool and cuts no reply, and takes
        // the steer at the next tool boundary of the same turn (or right after
        // the cycle when no tool follows). The prompt still settles once, on
        // the result that answers the steer — measured live (see the 0.117.0
        // notes in the claude entry), so the floor does not move.
        AgentType::ClaudeCode => Some("0.65.0"),
        // 2.4.0 (#593) adds the opt-in: when no turn can take the steer, the
        // adapter answers `{outcome:"promptRequired", reason:"noRunningTurn"}`
        // at once, consumes nothing and starts no turn. That includes the
        // window where the prompt waits on its plan-review card. Up to 2.3.0
        // the opt-in was ignored: an idle steer started a detached turn
        // (`startedNewTurn`), and one sent during plan review was answered only
        // after the prompt ended, which wedged codeg's connection loop (the
        // card's answer queues behind the inline await).
        //
        // The ACTIVE path keeps the owning prompt in flight on 2.3.0 and
        // 2.4.0 alike: `turn/steer` answers `injected` within a few ms, the
        // steer preempts the streaming response (codex 0.164 turned
        // `instant_interrupt` on by default), the steered work runs in the
        // same turn, and the prompt answers after it. A steer sent before
        // codex reports the prompt's turn waits for the turn to start (about
        // 40 ms) and is injected. Measured live over stdio with codeg's
        // `clientCapabilities` against a scripted Responses server: idle,
        // plan review, a running turn, the instant after a prompt, and an
        // open approval. The floor is 2.4.0 itself; 2.3.1-preview.* builds
        // stay on the pull channel. An open approval needs one more rule,
        // see [`steering_waits_out_open_permission`].
        AgentType::Codex => Some("2.4.0"),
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
        // pi-acp 0.0.36 adds `_session/steering` (advertised as
        // `_meta.steering.supported`) together with the opt-in: on an idle
        // session it answers `{outcome:"promptRequired",
        // reason:"noRunningTurn"}` and starts nothing (no model call). While
        // a run is going it hands the note to pi's `steer` RPC and answers
        // `injected` within a few ms; pi takes it at the next step boundary
        // of the SAME run, once the streaming reply or the running tool call
        // has finished (neither is cut), before the next model request.
        // pi-acp settles `session/prompt` only on pi's `agent_settled`, so
        // the prompt answers once, after the steered work, and nothing
        // follows it. A steer sent right behind the prompt is answered after
        // pi's prompt preflight (about 40 ms) and lands in that run. Under an
        // open `ctx.ui.select`/`confirm` card it is injected at once; "No" or
        // a cancelled card blocks the gated tool and the next step takes the
        // note (see `steering_waits_out_open_permission`). Measured live over
        // stdio with codeg's `clientCapabilities` and params against a
        // scripted chat-completions server, on pi 1.10.0 and 0.87.1.
        //
        // One narrow window remains, measured: pi-acp still counts the run
        // as going until it reads pi's `agent_settled`, but pi has taken its
        // last steering poll a few ms earlier. A steer in that gap (7 of 86
        // sent within 25 ms of the turn end) is answered `injected`, pi keeps
        // it queued, and the prompt ends without it. No turn starts and no
        // frame follows; the note reaches the model with the next
        // `session/prompt`, after that prompt's text, and is lost if none
        // comes before the pi process exits.
        //
        // pi itself should be 0.84.4 or newer (`PI_MIN_RUNTIME_VERSION`, which
        // the settings panel warns below): on `session/cancel` pi-acp drops
        // the notes pi has not taken with pi's `clear_queue` RPC (pi 0.84.4).
        // Without it (measured on 0.81.0 and 0.84.3) the note outlives the
        // cancel, and a cancel that lands while the model streams lets pi run
        // the note anyway: a model request and a 2 s tool call after
        // `session/cancel`, the prompt answering `cancelled` only once they
        // finished. codeg does not ask pi its version on connect (see
        // `pi_launch_preflight`), so on such a pi this stays a warning.
        AgentType::Pi => Some("0.0.36"),
        _ => None,
    }
}

/// Whether a live-feedback note that would be steered natively goes to the
/// next-turn queue instead while a permission card is open on the session
/// (`ConnectionManager::submit_feedback_native` answers `NoActiveTurn`, the
/// reroute the composer already handles).
///
/// codex holds a steer injected during an approval as the turn's pending
/// input until the model's next step. Its command and file-change approvals
/// offer `cancel` ("No, and tell Codex what to do differently"), which aborts
/// the turn and drops that input unseen. Measured on codex-acp 2.4.0 with
/// codex 0.165.0: a steer during an exec approval came back `injected` in
/// 4 ms. After "Yes" the note reached the next model request. After the
/// `cancel` answer the prompt ended `cancelled`, and neither the rollout nor
/// any later request carried the note, which codeg had already recorded as
/// delivered. Queued, the note becomes the next prompt, which is what that
/// button asks the user for. The pull channel needs no such rule: an unread
/// note outlives its turn and offers to be resent.
///
/// Only codex is known to drop an injected note this way, so only codex waits.
/// deepseek-acp 0.14.0's approval cards offer only allow / reject once, and a
/// rejection does not end the turn, so a note injected under one is consumed
/// at the next step like any other.
pub fn steering_waits_out_open_permission(agent_type: AgentType) -> bool {
    matches!(agent_type, AgentType::Codex)
}

/// Whether this adapter's goal-control request reaches the agent OUT OF BAND —
/// i.e. it changes the goal through its own channel instead of riding the
/// session's prompt stream.
///
/// This is what decides whether pausing/clearing a goal may ALSO interrupt the
/// turn that is running. Neither adapter's control request stops a turn on its
/// own: codex's `pause` is `thread/goal/set{status:"paused"}` and its `clear`
/// is `thread/goal/clear` — pure app-server metadata that only takes effect at
/// the next idle point, so the agent visibly keeps working for as long as the
/// current turn lasts (which, mid goal loop, is "forever" as far as the user is
/// concerned). Interrupting is the missing half of the button, and it is safe
/// there precisely because the goal RPC already landed before the interrupt.
///
/// claude is the counter-example and the reason this is a policy bit rather
/// than an unconditional behavior: `claude-agent-acp`'s `_session/goal` handler
/// rewrites the request into the text `"/goal clear"` and delivers it as a
/// STEERING message (falling back to a fresh `session/prompt` when idle).
/// Cancelling the turn would kill the very message that carries the clear, so
/// the goal would stay armed — strictly worse than doing nothing. Everything
/// else, custom agents included, fails closed onto `false`: an unknown
/// adapter's control channel is not something to guess at with a destructive
/// action.
pub fn goal_control_is_out_of_band(agent_type: AgentType) -> bool {
    matches!(agent_type, AgentType::Codex)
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
            description: "ACP wrapper for Anthropic's Claude",
            // 0.63.0 (claude-agent-sdk 0.3.220) adds the opt-in
            // `clientCapabilities._meta["subagent-transcript"]` capability
            // (#881): when advertised (see `build_client_capabilities`),
            // subagent text/thought chunks stream with update-level
            // `_meta.claudeCode.parentToolUseId` instead of being filtered;
            // codeg routes them into the live Agent capsule. Independent of
            // the capability, every tool_call now carries
            // `_meta.claudeCode.subagent: true` on Agent/Task launches and
            // `_meta.claudeCode.title` (the Bash `description` input) on
            // normal AND eager-permission tool calls. 0.63.0 also fixes
            // phantom `tool_progress` heartbeat entries under never-announced
            // ids (#916), Bash terminal metas keyed off an empty id (#917),
            // and `permission_denied` resolving unannounced tool calls
            // (#923). Fast mode's config option now folds the SDK's
            // `fast_mode_disabled_reason` into its description (#921).
            // 0.64.0 carries the SAME claude-agent-sdk (0.3.220) and ACP SDK
            // (1.3.0), so Claude Code's own behavior is unchanged. It adds an
            // opt-in host-owned steering fallback (#919): a `_session/steering`
            // request may carry `_meta.steering.idleBehavior = "promptRequired"`,
            // and when the turn it meant to steer already settled the adapter
            // returns `{outcome:"promptRequired", reason:"noRunningTurn"}`
            // WITHOUT consuming the content, so the host resubmits it through a
            // normal `session/prompt` it owns. 0.64.0 also marks the
            // per-question
            // free-text "Other" elicitation field with the deliberately
            // un-namespaced `_meta._askUserQuestionCustomAnswer` (#929, omitted
            // from the release notes) — see `question::is_custom_answer_property`.
            // 0.64.1 (#930, likewise absent from its notes) adopts the
            // option-level `_meta.permission = {version, changes[]}` contract
            // codex already speaks, so Claude permission cards now spell out
            // what each button grants; its `lifetime` is what
            // `parsePermissionOptionChanges` reads for the duration, since
            // Claude — unlike codex — never states it in the description.
            // 0.65.0 (#958) completes the steering contract the opt-in started:
            // a steered turn's results now only RECORD their outcome and the
            // turn settles at the SDK `idle` spanning both the interrupted and
            // the steered cycle, so the owning prompt stays in flight until the
            // steered work is actually done. That is the fix for #934, which
            // had forced codeg's native push channel off; it is back on for
            // Claude alone via `steering_prompt_required_min_version` (see
            // `manager::submit_feedback` for the two channels). Its other
            // releases carry nothing else for codeg: 0.64.2 reverted #938's
            // ExitPlanMode `plan_update` experiment outright, and 0.65.0's
            // remaining commits are devDependency bumps — the runtime deps and
            // the Node floor still match 0.64.0's.
            // 0.66.0 (#964) introduces the provider-neutral goal extension:
            // initialize advertises `_meta.goal = {version: 1, controlMethod:
            // "_session/goal", actions}` (claude offers ["set", "clear"]) and
            // goal state arrives as `session_info_update._meta.goal` snapshots
            // — {objective, status (active|paused|blocked|limited|complete),
            // iterations?, lastReason?, createdAt/updatedAt (Unix ms),
            // tokenBudget?, tokensUsed?, timeUsedSeconds?, controlMethod},
            // `goal: null` clears. codeg picks the goal channel per connection
            // at initialize (advertised ⇒ neutral only; see the
            // SessionInfoUpdate arm in connection.rs), the same selection that
            // keeps codex goals alive after its silent 1.2.0 switch. #967
            // fixes goal publish/replace reliability.
            // 0.67.0 bumps claude-agent-sdk 0.3.220→0.3.232 and joins the
            // JetBrains AIR extension codex 1.2.0 speaks (#979; record shape
            // finalized in 0.68.0/#992): typed session failures ride
            // `session_info_update._meta.jetbrains.air.sessionFailure` as
            // {id, revision (per-id from 1), category (connection|access|
            // limit|request|service|unknown), severity (warning|error), title,
            // details?, actions (subset of retry|login|new_session)} — upsert
            // records ONLY, no resolve/tombstone wire; publication is STRICTLY
            // gated on the client advertising
            // `clientCapabilities._meta.jetbrains.air = {version >= 1,
            // capabilities: ["sessionFailure"]}`. codeg advertises it
            // (`build_client_capabilities`) and projects the records into the
            // session-failure banner (`AcpEvent::SessionFailure`); on
            // session/load the adapter re-publishes still-active failures
            // (deliberate; id+revision merging absorbs it). A model fallback
            // (`model_refusal_fallback`)
            // publishes an AIR "advisory" record behind the same gate (#990).
            // Skill tool calls now carry `_meta.claudeCode.skill` plus
            // `skillPath` when a SKILL.md is located (#986) — input for a
            // future dedicated card. Task plans survive across prompts
            // (#974), file-preparing tool calls get a pending title (#978),
            // and the default model option description names the resolved
            // model (#982) — all through existing generic render paths.
            // Compaction remains plain text ("Compacting...") with NO
            // `contextCompaction` meta, so the compaction card stays a
            // codex/grok surface. 0.68.0 (#992) only realigns the failure
            // record (categories narrowed to the six above, actions to the
            // three above). The steering `promptRequired` path is intact
            // across 0.66–0.68 (tarball-verified), so the 0.65.0 floor keeps
            // holding, and `engines.node` stays ">=22".
            // 0.69.0 adds exactly ONE thing (tarball-diffed: the only new
            // string literals in `acp-agent.js` are "collecting",
            // "notReported", "providerError", plus the new
            // `dist/file-change-audit.js`) — the AIR `agentFileChangeReport`
            // capability, shipped in lockstep with codex-acp 1.4.0. It is
            // OFF unless the client asks for it twice, and codeg deliberately
            // asks for neither; see `build_client_capabilities` in
            // connection.rs for the reasoning. The only ambient change is that
            // `airSessionFailureCapabilityMeta` became variadic so the agent
            // can advertise `["sessionFailure", "agentFileChangeReport"]` — an
            // ADDITIVE element in an array codeg only ever membership-tests,
            // so the session-failure gate is unaffected.
            //
            // 0.70.0–0.73.0 is a large release (the package grows 692K → 1.1M
            // and gains twelve modules), but the `initialize` response barely
            // moves: a function-body diff shows ONLY
            // `sessionCapabilities.subagents: {}` and two new AIR capability
            // names. `sessionCapabilities.fork` was already there in 0.69.0, so
            // `supports_fork` has been on for Claude all along. Wire-visible
            // changes, in the order they matter to codeg:
            //
            // (a) The permission layer was rebuilt into `dist/permissions/**`
            // and option-level `_meta.permission.changes[]` is GONE — the whole
            // subtree contains exactly ONE `_meta`, the REQUEST-level
            // `{version: 1, title, description?}` that `presentation.js` emits
            // (`description` is `Reason: <decisionReason>`). This is the same
            // move codex made in 1.7.0, so `hoist_request_permission_meta` in
            // connection.rs already carries it onto the card — and it is now
            // the ONLY source of a Claude permission heading, because
            // `buildClaudePermissionPresentation` builds its tool call from
            // `toolInfoFromToolUse`, which returns `{title, kind, content}` and
            // no `_meta.claudeCode` at all. What is genuinely lost is the
            // per-option scope chip (`lifetime.scope`), and that is ACCEPTED:
            // 0.73.0 writes the grant AND its duration into the option NAME
            // instead ("Yes, and always allow access to <paths> from this
            // project", "Yes, during this session", "Yes, and don't ask again
            // for <prefix> commands"), which the button already renders. The
            // option IDs were renamed too (`allow-once`, `allow-with-updates`,
            // `allow-skill-exact`, `allow-skill-prefix`, `exit-plan-*`,
            // `reject`) — inert, codeg only echoes the selected id back.
            // `parsePermissionOptionChanges` is NOT dead code: `supports_custom_version()`
            // is true for npx, so a user pinned to 0.64.1–0.72.0 still gets
            // `changes[]`.
            //
            // (b) `session-titles.js`: Claude Code's own auto-title generation
            // never runs under the Agent SDK (the latch that arms it is pre-set
            // on the headless path), so `SDKSessionInfo.summary` degraded to the
            // raw first prompt. 0.73.0 asks the CLI for a real title via the
            // `generate_session_title` control request and publishes it as
            // `session_info_update.title` — the channel `acp::session_title`
            // already consumes. It generates at most ONCE per session and adopts
            // `info.customTitle` (a user `/rename` or an earlier generated title)
            // without re-titling, so codeg needs no extra guard.
            //
            // (c) `fork-session.js` reads the SAME AIR fork point codex 1.8.0
            // does — `_meta.jetbrains.air.fork = {version: 1, messageId}`, with
            // the same `:segment:\d+$` suffix stripped before matching — and
            // falls back to a tail fork when the block is absent. It ignores
            // `messageFingerprint`/`messageOccurrence` (codex reads those), so
            // sending all three is forward-compatible. The `messageId` to send
            // is the top-level one `applyMessageId` stamps on message/thought
            // chunks (present since ≤0.69.0; typed as the stable
            // `ContentChunk::message_id` in the 1.x schema). codeg derives it
            // from the parsed transcript rather than the live chunks — see
            // `acp::fork::ForkPoint`.
            //
            // (d) The AIR capability array grew to `["sessionFailure",
            // "agentFileChangeReport", "nativeSubagentSessions", "asyncTasks"]`
            // (0.76.0 appends a fifth, "recommendedValue" — see (k)). codeg
            // adopted `asyncTasks` and deliberately leaves the other two out, so
            // `native-subagents.js` and `file-change-audit.js` stay dark. See
            // `build_client_capabilities` for why each is in or out.
            //
            // Also new and reachable through existing generic paths:
            // `exit-plan.js` + `clear-context-coordinator.js` give ExitPlanMode
            // its own option set, including three "accept the plan AND clear
            // context" variants (`exit-plan-clear-{auto,bypass,accept-edits}`,
            // named `Yes, clear context (N% used) and …`) that swap Claude's
            // private conversation while the ACP turn stays open;
            // `tool-result-meta.js` parses the SDK's `tool_result_meta` sidecar
            // (`nonExecutionKind` + `userFeedback`) but only feeds exit-plan's
            // internal reconciliation. `engines.node` stays ">=22".
            //
            // 0.74.0 is a small, focused release (`diff -rq` against 0.73.0:
            // `acp-agent.js`, `session-failure-extension.js`, one new
            // `hide-claude-auth.js`, and `package.json`). `initialize` does not
            // move at all — same `sessionCapabilities`, same AIR capability
            // array, same `engines.node`, same `@anthropic-ai/claude-agent-sdk`
            // 0.3.257 — so every capability decision above still holds. What
            // DOES change, in the order it matters:
            //
            // (e) BREAKING for AIR clients, and the reason this bump needed
            // code: `auth_required` no longer settles the turn. 0.73.0's
            // `failActiveWithSessionFailure` resolved an AIR client's prompt
            // with a disguised `end_turn` carrying the record on the response
            // `_meta`; 0.74.0 special-cases the kind BEFORE that path and does
            // both halves instead — it publishes ONE session-scoped `access`
            // record (severity `error`, `actions: ["login"]`, title
            // "Sign in to continue using Claude.", the CLI's own
            // "… Please run /login" prose demoted to `details`) on the UPDATE
            // channel, and then REJECTS the prompt with the `authRequired`
            // JSON-RPC error, because ACP defines that rejection as the signal
            // that starts a client's own auth flow. Both halves already have a
            // consumer here — `air_session_failure` renders the strip with its
            // Login button — but the rejection did not: `run_conversation_loop`
            // propagated every prompt error, so a mid-session sign-out would
            // have torn the whole connection down (terminal `Error` →
            // `Disconnected`, conversation row flipped to Cancelled) where
            // 0.73.0 just ended the turn. `run_conversation_loop` now keeps an
            // `ErrorCode::AuthRequired` prompt rejection turn-scoped; see the
            // `Err(e) if e.code == AuthRequired` arm there.
            //
            // (f) Three fixes that land for free. A 401 no longer publishes a
            // "Retrying Claude, attempt N of M" WARNING before the sign-out
            // error (upstream #1072) — that strip used to outlive the refusal
            // with no action to clear it. A record whose `recoveryPolicy` is
            // `auth_status` now also clears (agent-side bookkeeping; nothing
            // goes on the wire) when a real model answers, so an out-of-band
            // sign-in no longer leaves a stale row that makes the adapter
            // dedupe away the NEXT sign-out — and codeg's `login` action is
            // exactly that case, since it opens /settings/agents and the
            // credential is then fixed outside the query process. And
            // `createSession` now discards a query it spawned but never
            // registered, so a failed `session/new` stops leaking a live CLI
            // child.
            //
            // (g) Inert here. `--hide-claude-auth` (new `hide-claude-auth.js`:
            // refuse turns a claude.ai subscription would pay for, plus the
            // sign-out respawn machinery) is argv-gated and `args` below is
            // empty — codeg has no per-agent argv override, and a user who
            // builds a CUSTOM agent around that flag gets `AgentType::Custom`,
            // which is not advertised AIR at all. That also makes the record's
            // new `reason` field unreachable: `CLAUDE_SUBSCRIPTION_NOT_SUPPORTED_REASON`
            // is its only producer, so `parse_session_failure_record`
            // deliberately does not read it. Likewise the hardening of the
            // legacy gateway `authenticate` (an absent payload still succeeds;
            // a PRESENT one must now carry an absolute http(s) `baseUrl`) and
            // the containment of a per-session failure during
            // `providers/set`/`providers/disable` — codeg calls neither method
            // on claude.
            //
            // 0.75.0 + 0.75.1 (four feature commits) are additive: an
            // `initialize` handshake replayed against both 0.74.0 and 0.75.1
            // with codeg's own `clientCapabilities` differs by exactly two
            // things — the version string and a new
            // `agentCapabilities._meta.authStatus: {}`. `sessionCapabilities`,
            // the AIR capability array, `steering`, `goal` and
            // `promptCapabilities` are byte-identical, so every decision above
            // still holds.
            //
            // (h) Context compaction became an ACP tool-call lifecycle
            // (upstream #991) instead of untyped "Compacting…" prose. The frames
            // are provider-neutral — the SAME `_meta.contextCompaction` key
            // codex-acp 1.3.0 introduced: a `tool_call` (title "Compact
            // conversation", kind `think`, `status: in_progress`) followed by a
            // `tool_call_update` carrying `{version: 1, trigger, preTokens,
            // postTokens, durationMs, error?}`. `isContextCompactionMeta`
            // matches on the `_meta` key and is not agent-gated, so
            // `<ContextCompactionCard>` lights up for claude with no wiring —
            // and claude is the FIRST agent to actually populate the token/
            // duration fields (codex sends a bare `{version: 1}`). The SDK's
            // `compact_boundary` also drives a fresh `usage_update {used:
            // post_tokens, size: contextWindowSize}`, so the occupancy bar
            // snaps to the compacted value instead of staying stale. The
            // matching HISTORY card is synthesized in `parsers::claude` from the
            // transcript's own `compact_boundary` record; see the
            // `"compact_boundary"` arm there for the field mapping (the
            // transcript is camelCase where the wire is snake_case, and
            // `trigger: "auto"` maps to `"automatic"` exactly as the adapter's
            // `contextCompactionMetadataFromBoundary` does).
            //
            // (i) `fork-session.js` grew a third resolution level (upstream
            // #1089), which retires the note in (c) that claude "ignores
            // `messageFingerprint`". Resolution is now: live `messageId` map →
            // `getSessionMessages` (the ACTIVE parentUuid chain only) →
            // `resolveFromFullHistory`, which imports the full persisted
            // transcript INCLUDING abandoned branches, retries the id there, and
            // only then falls back to `messageFingerprint` + `messageOccurrence`
            // (both required, or it bails; a single fingerprint match wins
            // regardless of occurrence). The hash semantics are the ones
            // `acp::fork` already computes: `sha256:<hex>` over the concatenated
            // text blocks, occurrence counted along the parentUuid chain
            // including the target. So `acp::fork` now sends all three for
            // claude, which turns a fork point sitting on an abandoned branch
            // from a silent tail-fork into an exact hit. Same release also cuts
            // `session/load` on a forked session from ~20–29s to ~1.9s.
            //
            // (j) `authStatus` (upstream #1080) — the agent pushes its own
            // sign-in identity over `_auth/status_update`, the connection-level
            // notification codex-acp 1.9.0 introduced. codeg registers that
            // handler unconditionally (not per agent), so claude's pushes are
            // already claimed and nothing changes; see `handle_auth_status_update`
            // for what claude adds over codex (a per-prompt probe, so a push can
            // land mid-turn). 0.75.1 additionally drops the automatic
            // `getContextUsage` control requests, and `/usage` output now comes
            // back as Markdown, which the transcript renderer already handles.
            //
            // 0.76.0 + 0.77.0 are sixteen commits, and the bundled SDK moves
            // 0.3.257 → 0.3.270 with it — i.e. the Claude Code CLI behind the
            // adapter goes 2.1.257 → 2.1.270 (`manifest.json` `version`).
            //
            // (k) `recommendedValue` (upstream #1111), the release's headline
            // and a NEW AIR capability codeg now advertises — to claude here,
            // and to codex from 1.11.0, which shipped its own half of the same
            // capability (see the codex entry (a)); 1.10.0's bundle contained
            // zero occurrences of the string, so this was claude-only for
            // exactly one pin. It is opt-in in both directions: the adapter
            // transforms nothing unless the client names it in
            // `clientCapabilities._meta.jetbrains.air.capabilities`, and it
            // re-advertises the same name in its own initialize `_meta`.
            //
            // Captured off a live 0.77.0 over stdio — identical `session/new`,
            // the capability withheld and then sent:
            //
            //   WITHOUT: model  options ["default", "opus[1m]", "sonnet", …]
            //            effort options ["default", "low", "medium", …]
            //            …and `set_config_option(model, "default")` → Ok.
            //   WITH:    model  options ["opus[1m]", "sonnet", …]
            //                   + _meta.jetbrains.air.recommendedValue "opus[1m]"
            //            effort options ["low", "medium", …]
            //                   + _meta.jetbrains.air.recommendedValue "medium"
            //            …and the same set → `Invalid value for config option
            //            model: default`.
            //
            // The ambiguous row is the point. `current_model_id_from_opts` reads
            // the model selector's `current_value`, and that is the model id
            // `record_turn_end` stamps onto every turn codeg journals — on the
            // `default` row it is the literal string `"default"`, which no
            // consumer can resolve to a model. With the capability on, a session
            // still riding the SDK default reports the concrete model instead.
            //
            // The cost, stated: a user with NO effort setting anywhere now gets
            // the recommendation (`medium`) applied to the SDK at session
            // creation and on every model switch, where a legacy client let the
            // SDK resolve automatic effort. Everybody else is unaffected — the
            // adapter's `settingsEffortForModel` reads per-model
            // `modelSettings.effortLevel` first, then the legacy top-level one,
            // and only falls through to the recommendation when both are absent.
            //
            // Stale `"default"` picks in `codeg:selector-prefs` are the
            // migration hazard: the connect-time replay would re-send a value
            // the agent now rejects, on every connect, forever, and the row the
            // user would have to re-pick to overwrite it is the one that went
            // away. `config_option_rejects_value` handles it off the agent's
            // OWN advertised value list rather than off this pin — which
            // matters, because the pin only governs what codeg installs, while
            // `resolve_npx_command` launches whatever `claude-agent-acp` is on
            // PATH.
            //
            // Label normalization needs no opt-in and lands for legacy clients
            // too (same capture): `opus[1m]` renders "Opus 5" instead of "Opus
            // (1M context)" (the context stays in the description), and a custom
            // `haiku` alias pointing at `claude-sonnet-5` renders "Sonnet 5"
            // with "Custom Haiku model (claude-sonnet-5)" beneath it, where
            // 0.75.1 put the raw model id in the NAME.
            //
            // (l) BREAKING (upstream #1112): the main-thread `agent` config
            // option is gone, along with custom-agent discovery. This one is NOT
            // gated on the capability — 0.77.0 answers `set_config_option(agent,
            // …)` with `Unknown config option: agent` no matter what the client
            // advertised (verified on the same live build). codeg never built a
            // picker for it, but the option WAS advertised (and rendered by the
            // generic selector path) whenever the cwd had a custom agent
            // configured, so a user who picked a persona has it saved in
            // `codeg:selector-prefs`.
            //
            // That preference is deliberately left alone. The option is no
            // longer advertised at all, so `config_option_rejects_value` cannot
            // and must not judge it — the generic rule there is that an
            // unadvertised id belongs to the agent — and pruning it on the
            // agent id instead would silently discard a still-working persona
            // for anyone whose PATH still holds a ≤0.76 adapter. The cost of
            // leaving it is one `set_config_option` error log per connect on
            // 0.77.0. ACP subagent sessions and the `Agent`/`Task` tool are
            // untouched — only the main-thread selector went away.
            //
            // (m) `_meta.permission.defaultToNo` (SDK 0.3.268+, forwarded by
            // `presentation.js`): "the ask must not be approvable by a stray
            // keystroke". The adapter already lists the reject options FIRST for
            // such an ask, and codeg renders options in wire order and
            // pre-selects nothing, so the hard half was free. What codeg adds is
            // the emphasis: `PermissionDialog` paints the decline as the primary
            // button and demotes every approve option to an outline, so the one
            // accent-coloured control on a dangerous card is not "Allow". Read
            // under the same `version: 1` gate as the sibling `description`.
            //
            // Its companion `suppressAlwaysAllowRule` needs nothing: it is
            // consumed inside `buildClaudePermissionOptions`, so the
            // always-allow button simply is not offered.
            //
            // (n) `<system-reminder>` blocks are stripped from replayed prompts
            // (upstream #1040) — a codeg-visible fix that arrives for free. The
            // CLI appends them to a user turn to steer the model; live they
            // never reach a client, but `session/load` replayed them verbatim
            // INSIDE the user's own bubble. `parsers::claude` has stripped them
            // from the history path all along (see `STRIP_PATTERNS`), so 0.75.1
            // drew the same turn two different ways depending on which path fed
            // it. Nothing to do here beyond the bump.
            //
            // (o) Inert. Tool calls now carry the standard ACP `name` field
            // (#1128, the tool-call-name RFD) — but the value is the same SDK
            // tool name `_meta.claudeCode.toolName` already carries, which
            // `inferLiveToolName` reads, and upstream explicitly keeps that key
            // populated "for clients that key off it". Schema 1.9 types it
            // (`ToolCall::name`, stable), so reading it no longer needs a raw
            // reader — it would simply be a second source for information codeg
            // already has, and one the other agents fill differently (see the
            // codex entry's (d)). The
            // multi-select custom-answer fix (#1031) lands in `elicitation.ts`,
            // which claude never reaches: codeg advertises
            // `elicitation.form` for Codex and DeepSeek only. The `TaskList`
            // ReDoS fix (#1006) and the `allowDangerouslySkipPermissions: false`
            // host opt-out (#1129) are adapter-internal — codeg WANTS the
            // `bypassPermissions` mode in the catalog, so it deliberately does
            // not send the opt-out.
            //
            // 0.78.0 is four upstream changes and the bundled
            // `@anthropic-ai/claude-agent-sdk` does NOT move (0.3.270 on both
            // sides), so the CLI behind the adapter is the same 2.1.270 0.77.0
            // shipped and `engines.node` stays ">=22". A set diff of the QUOTED
            // STRING LITERALS in the emitted bundle (`dist/**/*.js`; the
            // qualifier matters, see below) adds exactly six — "PostCompact",
            // "compaction_update", "compaction_summary_chunk", "diffStats",
            // plus "invalidOutput" and "timeout", which 0.77.0 already listed in
            // `file-change-audit.d.ts` as `FileChangeReportUnavailableReason`
            // members and used `timeout` for as a plain identifier, but never
            // emitted as a value — and removes seven, all
            // of them the retired file-change audit's vocabulary
            // ("claude_agent_acp", "report_changed_files",
            // "claude-agent-acp-file-change-audit", "anthropic/alwaysLoad",
            // "claude/endTurn", plus the "PreToolUse"/"Stop" hook names it was
            // the only user of). So (p)–(s) below enumerate the entire
            // wire-visible delta. None of it needs code beyond this bump; two of
            // the four invalidate a reason recorded elsewhere, which is why they
            // are written down rather than skipped.
            //
            // (p) `compaction_update` (#1134), the release headline.
            // `clientSupportsCompactionUpdates` gates on
            // `clientCapabilities.session.compaction` being an object — a real
            // typed field, NOT an `_meta` key, so unlike every other opt-in on
            // this list it cannot be smuggled through `ClientCapabilities.meta`:
            // the `agent-client-protocol-schema` 0.11.7 codeg pinned at the
            // time had no `session` field on `ClientCapabilities` at all, and no
            // `CompactionUpdate` / `CompactionSummaryChunk` on `SessionUpdate`
            // (both arrived in schema 1.9 behind `unstable_session_compaction`).
            //
            // ⚠️ THIS ENTRY USED TO CALL THAT "out of reach at this schema pin".
            // It is not, and the correction is worth stating because the same
            // wrong inference was drawn twice more below. The pin limits what
            // the TYPED STRUCTS can say, not what codeg can put on the wire:
            // `session/new` and `session/load` already go out as
            // `UntypedMessage`s, and `air_async_task_delta` already reads three
            // variants this very `SessionUpdate` cannot deserialize. Opting in
            // cost exactly those two established moves — an untyped
            // `initialize` that grafted the capability on, and a raw
            // pre-dispatch reader (`session_compaction_event`). The move to the
            // official `agent-client-protocol` 2.2 runtime (schema 1.9.1) has
            // since made the capability a typed `ClientSessionCapabilities`
            // member, set in `build_client_capabilities`; the reader stays raw
            // by choice (see its doc).
            //
            // The `nativeSubagentSessions` trade does NOT repeat here, which is
            // what makes this one worth taking. True: with the capability on,
            // `ContextCompactionLifecycle` returns before its `tool_call`
            // branch, so the `_meta.contextCompaction` call that
            // `<ContextCompactionCard>` renders from stops being sent. But
            // unlike a subagent capsule, that call carries no information the
            // new frames lack — `compaction_update` repeats the same `_meta`
            // block — so the reader translates it straight back into the legacy
            // shape and the card, the timeline's `"compaction"` render kind and
            // all four history parsers keep working untouched. What it buys on
            // top: the retained summary text (`summary` plus streaming
            // `compaction_summary_chunk`s, which the legacy presentation never
            // carries — `recordSummary` early-returns unless the presentation
            // is `compaction_update`), and real `failed`/`cancelled` states.
            // The summary rides the synthetic call's `raw_output` under a
            // `codeg.compactionSummary` claim and opens behind the divider's
            // "Summary" toggle; the history divider opens onto the same summary,
            // folded in by `parsers::claude` from the transcript's continuation
            // record.
            //
            // (q) The file-change report went native (#1138), and with it the
            // COST half of the "agentFileChangeReport stays out" record in
            // `build_client_capabilities` expires on the claude side too —
            // codex-acp 1.12.0 did the same thing two weeks earlier. The hidden
            // `claude_agent_acp` SDK MCP server, its `report_changed_files`
            // tool, the PreToolUse/Stop hook pair and the whole hidden model
            // continuation are GONE (that is the seven removed literals above);
            // `createNativeFileChangeReporter` now answers from Claude Code's
            // own checkpoint store via `query.rewindFiles(promptUuid,
            // { dryRun: true })` under a 2s budget, with no model round-trip.
            //
            // It stays out, and this release strengthens the reason that
            // actually mattered rather than weakening it: `declaredComplete` is
            // now hard-coded `false`, upstream's own comment being that
            // checkpoints "cover Claude file tools, but not every mutation
            // source (notably Bash and most subagents)" — the same widening
            // codex's hard-coded `uncertainty` string made. Two costs are also
            // NEW here and did not exist under the audit: the adapter flips
            // `enableFileCheckpointing: true` on the SDK for any client that
            // negotiates the report, so every turn pays snapshot I/O; and
            // `settleActive` became async specifically to await the bounded
            // preview BEFORE the prompt response settles, which puts up to 2s on
            // the end of every turn — paid on turns that changed no file at all.
            //
            // (r) `diffStats` (#1122) — the twin of the codex-acp 1.12.0 key
            // (see the codex entry), and likewise NOT consumed.
            // `AIR_DIFF_STATS_KEY` is a plain `_meta` key rather than a
            // capability, so it is ungated: every Edit/Write `diff` content
            // block whose `structuredPatch` coordinates, line prefixes and EOF
            // markers all validate now carries
            // `_meta.jetbrains.air.diffStats = {version: 1, added, removed}`.
            //
            // These blocks DO reach the card, which is worth stating precisely
            // because it is easy to get backwards. Claude's opening `tool_call`
            // carries `rawInput` (a deep clone of the SDK tool input), but the
            // `tool_call_update` the PostToolUse hook emits for Edit/Write
            // carries the diff content and NO `rawInput` at all. codeg's update
            // arm reads `raw_input` off THAT frame, finds none, and so runs
            // `synthesize_edit_input_from_diffs`, whose result REPLACES the
            // opening frame's input — so the card's "+N −M" ends up being
            // `estimateChangedLineStats` over the very old/new text these
            // `diffStats` describe.
            //
            // It is still declined, for the same reason as on codex's side. The
            // collapsed count and the expanded body are held to a per-input
            // parity contract by the shared `exceedsLineDiffBudget` gate, and
            // both sides of it re-diff that text here; taking the adapter's
            // numbers for the header while the body stays codeg's own re-diff
            // reintroduces exactly the drift the gate exists to prevent, for a
            // number codeg can already compute exactly. And it would help
            // precisely where it is absent: the per-hunk blocks it marks are far
            // too small to reach the LCS budget, while the whole-file `Write`
            // fallback (`oldText: originalFile`) — the one shape that could — is
            // the branch that deliberately emits no `_meta` at all.
            //
            // Inert as received, which is why nothing had to change: the
            // schema's `Diff` does carry `_meta`, but every consumer drops the
            // content-level block —`synthesize_edit_input_from_diffs` and
            // `serialize_tool_call_content` both ignore `Diff.meta`, live
            // (connection.rs) and on the `session/load` projection
            // (`parsers::acp_native::upsert_tool_call`) alike — and the only
            // generic `jetbrains.air` reader on the consuming side
            // (`toolCallMovedToBackground`) reads CALL-level `_meta` and demands
            // `asyncTasks.backgrounded === true`.
            //
            // One PRE-EXISTING limitation of that synthesis, noted here because
            // this is where the shape is written down and it long predates
            // 0.78.0 (0.77.0's `toolUpdateFromDiffToolResponse` already emitted
            // one block per hunk): a multi-hunk Edit — `replaceAll` across
            // several sites — sends N `Diff` blocks that all carry the SAME
            // path, and the multi-diff arm of `synthesize_edit_input_from_diffs`
            // builds a `changes` map KEYED BY PATH, so the hunks overwrite each
            // other and only the last survives. The serialized diff text is
            // suppressed on that same branch (`include_diffs` is false once an
            // edit was synthesized), so the earlier hunks are not shown
            // elsewhere either. Out of scope for a pin bump; `diffStats` would
            // not fix it, since the counts collapse with the blocks.
            //
            // (s) Inert, for the same reason (o) gave one release earlier
            // (#1131): a single-select AskUserQuestion no longer lets typed
            // custom text REPLACE the picked option — the pick stays the answer
            // and the text rides beside it as the tool's own
            // `annotations[question].notes` — and the "Other" box is relabelled
            // to say so. It lands in `elicitation.ts`, which claude never
            // reaches, because codeg advertises `elicitation.form` for Codex and
            // DeepSeek only. Recorded because it is the near-twin of codex-acp
            // 1.12.0's `request_user_input` reshape (codex entry (a)): the same
            // "a free-text note must not eat the selection" idea, arriving in
            // the same fortnight, on the one adapter where codeg is not the
            // client that sees it.
            //
            // 0.79.0 is two upstream changes (#1070, #1143) plus the release
            // chore, touching three emitted files — `tools.js`,
            // `permissions/presentation.js`, `acp-agent.js`. The set diff of
            // QUOTED STRING LITERALS over `dist/**/*.js` that (p)–(s) leaned on
            // adds and removes NOTHING here: `"PowerShell"` was already in the
            // bundle (0.78.0 read it in `buildClaudePermissionPresentation`
            // alone), so the whole wire-visible delta is control flow and the
            // literal diff cannot see it. `@anthropic-ai/claude-agent-sdk` moves
            // 0.3.270 → 0.3.274, i.e. CLI 2.1.270 → 2.1.274 (`manifest.json`);
            // `engines.node` stays ">=22".
            //
            // (t) **A shell approval's heading is now the COMMAND, not the
            // model's summary** (#1070, upstream #1068) — the one delta in this
            // release that costs codeg code. Through 0.78.0
            // `buildClaudePermissionPresentation` gave a `Bash`/`PowerShell`
            // request `shellTitle = compactText(input.description) ?? toolName`
            // and used it for BOTH the presentation's `toolCall.title` and its
            // `_meta.permission.title`. 0.79.0 drops `shellTitle`: the title is
            // `info.title` (i.e. `input.command`), and for those two tools it is
            // no longer passed through `humanText` at all — upstream's stated
            // reason being that "shell titles are executable input", so
            // whitespace compaction would move quoting and comment boundaries
            // and a length cap could hide what runs.
            //
            // One half of that is pure gain here. `ensureToolCallEmitted` emits
            // the presentation's `toolCall`, and when the command actually runs
            // `toolCallNotification` refines the SAME id from
            // `toolInfoFromToolUse` — the command. Through 0.78.0 those two
            // disagreed, so an approved Bash card silently renamed itself from
            // the summary to the command the moment it started. They are now the
            // same string.
            //
            // The other half is a regression codeg has to absorb, and it lands
            // exactly where the client was most careful. `_meta.permission.title`
            // is now byte-identical to `toolCall.title` AND to the command
            // codeg renders in the card's own block; `parsePermissionToolCall`
            // prefers that meta title over the title precisely BECAUSE the title
            // used to be the command. So the heading turns into a second copy of
            // the command block, and the model's one-line label leaves the card
            // altogether: with no `terminal_output` capability advertised (see
            // `build_client_capabilities`) the adapter still puts
            // `input.description` in `toolCall.content`, but the dialog shows
            // `contentText` only when NO structured view exists, and a command
            // card always has one. The fix is in `permission-request.ts`, keyed
            // on the shape rather than on a version: a meta heading equal to the
            // command being displayed is not a heading, so it yields to
            // `rawInput.description` — the same field 0.78.0's `shellTitle` read.
            //
            // (u) **PowerShell joins Bash everywhere else** (same PR). On
            // Windows without Git Bash the CLI's shell tool IS `PowerShell` —
            // SDK 0.3.274 spells the failure mode out in
            // `SDKStartupFailureReason.shell_tool_missing` ("Git Bash is
            // missing, and PowerShell is missing or turned off by
            // CLAUDE_CODE_USE_POWERSHELL_TOOL"). Until now it fell through
            // `toolInfoFromToolUse`'s default arm to `{title: "PowerShell",
            // kind: "other", content: []}`, so a Windows user's every shell call
            // arrived with no command on it. It now shares Bash's arm in all
            // four places: `toolInfoFromToolUse` (`title` = the command, `kind:
            // "execute"`, the description as `content`), `claudeCodeMetaFromToolUse`
            // (`_meta.claudeCode.title` = the description), the terminal
            // `_meta` on the opening frame, and the error-result arm that yields
            // to the terminal channel. The terminal half is gated on the client
            // `_meta.terminal_output` capability, which codeg does not advertise,
            // so it stays inert and the description keeps riding `content`.
            //
            // codeg only half-knew the name, and the halves it knew were the
            // cheap ones. `getToolIcon` and `classifyToolKind` both carried a
            // `powershell` arm (added for pi, which swaps the same name in on
            // Windows), but `normalizeToolName` did not — so every dispatch
            // keyed on the NORMALIZED name (`isCommandTool`, `deriveToolTitle`,
            // `StructuredToolInput`) missed it, and the card rendered a terminal
            // icon over a raw-JSON dump with no command line and no terminal
            // body. One alias entry in `tool-call-normalization.ts` settles live
            // claude, `parsers::claude` history (the CLI's JSONL names the tool
            // `PowerShell` verbatim, so this was broken there independently of
            // any adapter version) and pi at once.
            //
            // (v) Two things that arrive free and need no code.
            //
            // `#1143` also carries "hold through placeholder task results": CLI
            // 2.1.274+ answers background-task completions that were already
            // QUEUED with one model call, so every queued notification still
            // gets a result but all except the last are placeholders
            // (`num_turns: 0`, empty text) emitted BEFORE the shared followup
            // runs. Settling the deferred turn on one of those would release
            // `session/prompt` with the promised text still ahead — the
            // out-of-turn delivery class upstream fixed in #864–#866 — so the
            // hold now waits for `num_turns > 0`. codeg advertises `asyncTasks`
            // and runs claude background shells/workflows/monitors through it,
            // so this is a fix codeg gets by bumping.
            //
            // `_meta.claudeCode.mcpServer` (SDK 0.3.274's `McpServerProvenance`,
            // `{name, source}`) is NOT consumed. It answers "which server serves
            // this `mcp__*` tool, and was it registered in-process by the host
            // (`source: "sdk"`) or configured"; codeg injects codeg-mcp over
            // stdio, which is a configured source and never reads `sdk`, and the
            // only trust question codeg asks of an MCP tool call — is this one of
            // the companions I minted? — it already answers from the tool name
            // it chose itself. What DOES change without asking is its sibling:
            // the block is now emitted when `mcpServer` is present even with no
            // `parentToolUseId`, so `_meta.claudeCode.toolName` reaches a
            // top-level MCP tool's PERMISSION frame for the first time. That is
            // the signal `inferLiveToolName` resolves the codeg-mcp companion
            // cards on, so a pending MCP approval now shows the right card
            // instead of flipping to it once the call runs and the streamed
            // frame (which always carried `toolName`) refines it.
            //
            // 0.80.0 + 0.81.0 are four upstream changes (#1150, #1147, #1154,
            // #1155) plus an SDK bump, and `@agentclientprotocol/sdk` moves
            // 1.4.0 → 1.5.0 on both adapters in lockstep. The bundled
            // `@anthropic-ai/claude-agent-sdk` goes 0.3.274 → 0.3.280, i.e. CLI
            // 2.1.274 → **2.1.280** (`manifest.json`); `engines.node` stays
            // ">=22". Three of the four need nothing here; the fourth is the
            // only item in this whole bump that costs codeg code, and it costs
            // it in the HISTORY parser rather than on the wire.
            //
            // (w) **The subagent hand-back frame** (CLI-side, arrives with the
            // SDK bump — `CLAUDE_CODE_HANDBACK_PROVENANCE`, default on, CLI
            // 2.1.277+). The CLI now prefixes a subagent's report inside the raw
            // `Agent`/`Task` tool_result with a ~470-char model-directed
            // provenance paragraph and indents every line of the report two
            // spaces. 0.81.0's `tools.ts` unwraps it (`unwrapHandbackFrame`)
            // before the report reaches a client, so the LIVE path is clean by
            // bumping — but codeg also renders `Agent`/`Task` results from the
            // CLI's own JSONL (`parsers::claude::extract_tool_result_text` takes
            // the tool_result text; `toolUseResult` is only mined for
            // `structuredPatch` and agent stats), and there the frame is still
            // sitting on the record. Without a matching unwrap every subagent
            // card in history opens with the paragraph and shows the report
            // indented underneath. `parsers::claude` now carries the same
            // verbatim-anchored unwrap, with the header copied byte-for-byte out
            // of the 2.1.280 binary rather than transcribed from the adapter.
            // Note this is NOT gated on the adapter: a user whose standalone
            // Claude Code CLI reaches 2.1.277 writes the frame into every
            // transcript codeg imports, adapter or no adapter.
            //
            // (x) `terminal_output_delta` (#1150, the twin of codex-acp 1.13.0's
            // #528). A client may now advertise `_meta.terminal_output_delta`
            // instead of `_meta.terminal_output`; the adapter treats EITHER as
            // "this client takes terminal output" and renames the key it emits.
            // codeg advertises neither to claude, deliberately — see
            // `build_client_capabilities`, and (u) above for what the `content`
            // channel is still carrying because of it. Inert.
            //
            // (y) Compaction lifecycles now close on interrupt (#1154). A
            // cancelled or errored turn calls `ContextCompactionLifecycle
            // ::interrupt()`, which settles the entity and refuses the late,
            // uncorrelated hooks the abandoned work keeps emitting until a new
            // turn's dispatch calls `resume()`. codeg renders compaction from
            // the legacy `_meta.contextCompaction` tool call (the
            // the `compaction_update` presentation too, see (p)),
            // and that call is exactly what used to be left `in_progress`
            // forever when a `/compact` was interrupted. A free fix.
            //
            // (z) **A resumed session's first result no longer charges the whole
            // pre-resume history to one turn** (#1147, SDK 0.3.277+). The CLI
            // continues `result.modelUsage`'s running total from the totals the
            // transcript saved, so the first reading after a resume has no
            // predecessor to subtract from; `modelUsageIncrement` used to treat
            // that as "the running total restarted" and take the reading itself
            // as the increment. `lastModelUsageReading` is now `undefined` on a
            // resumed session and the first result's rows come from its own
            // per-turn `usage` instead. This lands straight in codeg's
            // `_meta.quota.model_usage` consumer — the per-model rows on the
            // first turn after a resume were inflated by the entire prior
            // session. Nothing to do beyond the bump.
            //
            // (aa) Session Notices (#1155), the release headline, and taken —
            // by the same two moves as `compaction_update` in (p), which see
            // for why the "out of reach at this schema pin" reading this entry
            // originally carried was wrong. `clientSupportsNotices` gates on
            // `clientCapabilities.session.notices` being an object, so
            // `build_client_capabilities` advertises it (grafted onto an untyped
            // `initialize` until schema 1.9.1 made it a typed member) and
            // `session_notice` reads the variant ahead of the typed pipeline.
            // Probed live over stdio against 0.81.0:
            // the handshake is accepted and the `initialize` RESPONSE is
            // byte-identical to the same run with the block withheld.
            //
            // Advertising is not a pure win, and both halves of the trade are
            // paid for rather than absorbed:
            //
            // * It takes over the AIR lane. The model-fallback advisory is
            //   `if (!supportsNotices && supportsAirSessionFailures(...))`, so
            //   turning notices on stops feeding codeg's existing
            //   `SessionFailure` banner; codex-acp says the same in its
            //   readme-dev ("notices take precedence over AIR advisory
            //   records"). ACCEPTED: advisories become notifications (a
            //   toast, kept in the alert list — `lib/session-notices.ts`);
            //   mirroring them into the banner as well showed every one
            //   twice. Only
            //   ADVISORY-class records move — the real failures that carry
            //   `retry`/`login` actions never went through this lane (the
            //   extension doc: a `warning` "may still succeed and normally has
            //   no actions"), so no button is lost.
            // * It DROPS `informational` frames at `level === "info"` outright
            //   (`if (message.level === "info") break;`). Those are plain
            //   transcript text today. ACCEPTED: upstream's reason is that
            //   they only show in Claude Code's own transcript mode, and
            //   `warning`, `notice` and `suggestion` all still arrive.
            //   Everything else that becomes a notice — model fallback,
            //   Auto-mode fallback, Fast mode turned off, hook block reasons,
            //   "Task stopped by user" — is currently a `**bold label:** …`
            //   agent message, which is the presentation worth replacing.
            //
            // 0.81.1 is fourteen upstream fixes (#968, #1032, #1035, #1055,
            // #1097, #1103, #1104, #1132, #1146, #1161, #1163, #1164, #1165,
            // #1166) and moves NO dependency: `@anthropic-ai/claude-agent-sdk`
            // stays 0.3.280 (so the CLI is still 2.1.280), the ACP SDK stays
            // 1.5.0, `engines.node` stays ">=22", and the `initialize` response
            // to codeg's handshake matches 0.81.0's field for field apart from
            // the version (both probed live over stdio). Two items cost
            // codeg code, (bb) and (cc). The rest arrive free or are inert, and
            // they are written down because three of them settle something
            // codeg reported upstream or already works around.
            //
            // (bb) **File-tool argument aliases** (#1161). CLI 2.1.280 accepts
            // `path` for Write's `file_path` and `file_text` / `file_content`
            // for its `content`, and renames them for itself (`coerceInput`)
            // — but only on the copy it executes. The streamed `tool_use`
            // block, and with it `rawInput` and the JSONL, keeps the model's
            // spelling. The adapter fixed only its OWN title, diff and
            // locations (`normalizeWriteInput`); `rawInput` is still the raw
            // clone, and every codeg card reads `rawInput`, so an aliased
            // Write rendered with no path and no body. Edit has carried the
            // same kind of renames for longer — `path`, `old_str`, `new_str`,
            // `replace_name`, all already in the 2.1.274 binary — and the
            // adapter has never handled those at all.
            //
            // `parsers::claude::canonical_file_tool_input` applies the CLI's
            // renames for both tools (read out of the 2.1.280 binary, not the
            // adapter) on the history path — `extract_assistant_content` and
            // subagent transcripts — and live, in `tool_call_raw_input_text`,
            // keyed on `_meta.claudeCode.toolName`. A permission request needs
            // nothing: the CLI parses, and so coerces, the input before
            // `canUseTool` sees it. Like (w), this is not gated on the adapter:
            // any 2.1.280 CLI writes these spellings into the transcripts codeg
            // reads. On success the CLI also appends a model-directed note to
            // the Write result ("Note: Write's parameters are named `file_path`
            // and `content`. …"); it is short and true, and stays visible.
            //
            // (cc) **`permissions.disableBypassPermissionsMode` is honoured**
            // (#1165). `allowBypass` now also requires that no settings tier,
            // project included, sets it to "disable" — the CLI refuses the mode
            // then too — and that one value drives the mode catalog, the SDK's
            // `allowDangerouslySkipPermissions` and the spawn-time mode clamp.
            // Measured live: with the setting in the cwd's
            // `.claude/settings.json`, `session/new` lists default /
            // acceptEdits / plan / auto only, and `session/set_mode
            // bypassPermissions` fails with `Mode bypassPermissions is not
            // available in this session`; the control run without it lists
            // and accepts the mode.
            //
            // The composer already falls back to the agent's current mode for
            // a pick the agent no longer offers (`selectedModeId`), and a saved
            // `mode` CONFIG value was already screened by
            // `config_option_rejects_value` — but a saved `preferred_mode_id`
            // was replayed blind, i.e. one failing `set_mode` on every connect,
            // for good. `session_modes_reject_id` screens it off the session's
            // own mode list, the same way.
            //
            // (dd) Plan approval: two of the three defects codeg reported as
            // #1077 are fixed, and the third is not. #1163 — an allowed
            // ExitPlanMode now publishes the mode it leaves the session in, as
            // a `current_mode_update` plus a `mode` `config_option_update`, and
            // publishes it AFTER `applyPermissionFallback`, so an Auto that
            // fell back to acceptEdits reads as acceptEdits. Through 0.81.0
            // only the clear-context options did, and the composer kept
            // showing Plan while the session ran in Auto. Both frames land on
            // paths codeg already has; claude's composer is driven by its
            // `mode` config option, which is not re-asserted at send time, so
            // the published mode holds for the rest of the connection. #1164 —
            // bypass is offered NEXT TO Auto instead of being dead code behind
            // it: Auto leads unless the session was in bypass before it
            // entered plan (`prePlanMode`), and the clear-context row takes
            // the same lead. The dialog renders options generically, in wire
            // order, so the extra row needs nothing. Still open: clear-context
            // still gives the Claude-side session a fresh uuid
            // (`options.sessionId = publicSessionId ? randomUUID() :
            // sessionId`), so a later `session/load` of the public id is
            // silently truncated at the plan. codeg still does not work
            // around it.
            //
            // (ee) A steered turn settles on the result that answers the steer
            // (#1166). codeg steers claude natively
            // (`steering_prompt_required_min_version`), and through 0.81.0 a
            // steered turn settled only at an SDK `idle` after the steer's
            // echo — so a steer the CLI never replayed, or an idle swallowed by
            // the owed-idle debt of an aborted autonomous follow-up, left
            // `session/prompt` parked until cancel or the next prompt (#1114).
            // A result whose `user_message_uuids` names the steer now settles
            // it, and the idle stays as the fallback. A free fix to exactly
            // the turn boundary codeg's in-flight tracking keys on.
            //
            // (ff) Usage. #1132: the CLI's synthetic frames (spend limit,
            // sign-in prompt, local command output — `model: "<synthetic>"`,
            // all-zero usage) no longer overwrite the last real context
            // measurement, and a turn with no real frame sends no
            // `usage_update` at all; that used to drop the context ring to
            // zero right as a quota ran out. `composer-context-usage.tsx`
            // keeps reading a live `used: 0` as "no data" (an older adapter
            // on PATH still sends one), and `parsers::claude` already keeps
            // `<synthetic>` records out of turns and stats
            // (`is_synthetic_assistant`). #1032: every `usage_update` now
            // names the model it measured, as `_meta["_claude/model"]` — the
            // PR text's top-level `model` field did not ship, since ACP's
            // `usage_update` has none. Not consumed: the ring reads only
            // `used` / `size`, and per-model token attribution comes from the
            // transcript's own `message.model`, never from the live stream.
            //
            // (gg) Inert: a warm `session/load` / `session/resume` now rebuilds
            // the query whenever ANY session-defining parameter changed
            // (#968, #1097) — additionalDirectories, `_meta.additionalRoots` /
            // `systemPrompt` / `disableBuiltInTools`,
            // `_meta.claudeCode.emitRawSDKMessages` and every process-level
            // `_meta.claudeCode.options` key, skills normalized as a set — not
            // just cwd and MCP servers. codeg sends the same `_meta`
            // (`emitRawSDKMessages: true`, nothing else) on new, load and
            // resume, and the resume that follows a fork creates its session
            // cold (`unstable_forkSession` never enters the adapter's session
            // map, so there is no fingerprint to compare), so no codeg flow
            // rebuilds a query it did not rebuild before.
            //
            // (hh) The rest need nothing. #1035: a marker-only custom slash-
            // skill prompt (`<command-name>/skill</command-name>` plus
            // `<command-args>`) now replays over `session/load` as `/skill
            // args` instead of vanishing — what
            // `parsers::claude::slash_command_display` has always shown on the
            // history path, so the two paths now agree. #1055 tags the
            // informational fallback line with `_meta.claudeCode.kind =
            // "informational"`, which only a client WITHOUT the notices
            // capability ever receives; codeg advertises it (see (aa)). #1103:
            // a successful result that merely MENTIONS `Please run /login` no
            // longer fails the turn as `auth_required`, nor rolls a goal back.
            // #1104 touches only `providers/set`, which codeg never sends.
            // #1146: an unreadable managed-policy tier no longer kills the
            // adapter before it answers `initialize`.
            //
            // 0.81.2 + 0.82.0 are four upstream changes (#1170, #1173, #1153,
            // #1179) and move no dependency that reaches codeg:
            // `@anthropic-ai/claude-agent-sdk` stays 0.3.280 (CLI 2.1.280), the
            // ACP SDK 1.5.0, `engines.node` ">=22"; the one new runtime
            // dependency is `diff` (the adapter now builds Git patches). The
            // effect on codeg was MEASURED rather than read: both versions' own
            // scenario harness (`src/tests/acp-scenarios`, a mocked SDK, 40
            // scenarios) re-run with codeg's exact `clientCapabilities`, and the
            // two recordings diffed frame by frame.
            //
            // (ii) **The AIR tool-call contract** (#1153) — BREAKING for codeg,
            // because codeg is an AIR client: the adapter switches the whole
            // contract on the mere presence of
            // `clientCapabilities._meta.jetbrains.air` (`isAirClient`), which
            // codeg sends for `sessionFailure` / `asyncTasks` /
            // `recommendedValue`. Plain and Zed clients keep the old fields.
            // For an AIR client, and where codeg absorbs it
            // (`crate::acp::air_contract` unless named otherwise):
            //   * a `tool_call_update`'s `_meta` carries only the keys that
            //     changed, per key inside `claudeCode` and `jetbrains.air`, so
            //     `toolName` / `parentToolUseId` ride the OPENING frame only.
            //     Merged per call by `ToolCallMetaLedger`; codeg replaces a
            //     call's `_meta` whole, so the first partial update used to
            //     un-nest a subagent's child from its capsule.
            //   * `claudeCode.title` / `subagent` / `skill` / `skillPath` go to
            //     NO client; AIR reads `jetbrains.air.commandTitle` /
            //     `subagent` / `skill {name, path}`. Re-derived under the old
            //     names (`translate_air_meta`).
            //   * `rawInput` loses the file text — Edit keeps `{file_path,
            //     replace_all}`, Write `{file_path}` — which then lives only in
            //     the diff block of the same frame. Every edit card reads the
            //     input, so `claude_complete_file_edit_input` (connection.rs)
            //     rebuilds it from that block.
            //   * the permission request's `toolCall` shrinks to `{toolCallId,
            //     title, rawInput}` — an update to merge into the call the
            //     client already holds — and the request-level record moves to
            //     `_meta.jetbrains.air.permission`. Read from both homes
            //     (`permission_record`); the edit text is filled from the live
            //     call on the frontend (`fillStrippedEditInput`).
            //   * a Read, and a Grep/Glob that names a path, completes with NO
            //     result text ("AIR shows … the list of viewed files"). codeg
            //     already subscribes to the raw SDK stream
            //     (`emitRawSDKMessages`), where the `tool_result` arrives just
            //     before the completion: `claude_viewed_results` fills a BARE
            //     completion from it, with the transcript parser's own text
            //     extraction, so live and reloaded cards read the same.
            //   * `rawOutput` goes out only when no other field carries the
            //     result, and the first `tool_call` no longer sends `rawInput:
            //     {}`. Nothing to do: the cards read `content` either way.
            //   * `_meta.contextCompaction` → `_meta.jetbrains.air.
            //     contextCompaction`, on `compaction_update` too, and a completed
            //     update no longer repeats the summary its chunks carried.
            //     Hoisted in `session_compaction_event`; an absent summary keeps
            //     the streamed one.
            //   * the goal extension (`initialize._meta.goal`,
            //     `session_info_update._meta.goal`) → `_meta.jetbrains.air.goal`.
            //     `init_advertises_goal` / `session_info_goal_value` read both.
            //   * mode `_meta.kind`, the `_askUserQuestionCustomAnswer` marker
            //     (→ `customAnswer`) and `diffStats` move or go. codeg maps no
            //     mode meta, never reaches claude's elicitation, and never read
            //     `diffStats`; `question.rs` reads both marker spellings anyway.
            //   Free with it: a subagent's streamed text is no longer re-sent in
            //   full after its chunks (codeg's capsule transcript showed that
            //   paragraph twice), and a plan that repeats the previous one is
            //   not re-sent.
            //
            // The new opt-in AIR capabilities stay OUT for claude:
            // `diffPatch` puts the approval preview patch in the PERMISSION
            // REQUEST, whose `oldText: null` placeholders the permission card
            // would read as an emptied file, and shows a live Write no diff at
            // all until approval; `rawInputRendering` and `planFile` remove the
            // description / prompt / plan copies codeg's cards render.
            //
            // (jj) #1179: a sign-in failure is ONLY the ACP `authRequired`
            // rejection now — no AIR `access` record with a `login` action,
            // which is where the Sign in button on codeg's notification came
            // from. The `turn_failed_auth_required` verdict carries that button
            // itself now (frontend `notifyTurnFailure`), for every agent.
            //
            // (kk) 0.81.2, both free: #1170 continues a clear-context plan
            // approved in a background followup instead of settling the held
            // turn (the plan was dropped with the mode still `plan`); #1173
            // announces a resumed native subagent generation on time — native
            // subagent sessions stay unadopted, so inert here.
            //
            // 0.83.0 + 0.84.0 are two upstream changes (#1186, #1189), both
            // dependency bumps: `@anthropic-ai/claude-agent-sdk` 0.3.280 →
            // 0.3.283 → 0.3.284, i.e. the bundled CLI 2.1.280 → 2.1.284; the
            // ACP SDK 1.5.0 → 1.5.1; `engines.node` still ">=22". The ACP
            // traffic codeg reads was measured the same way as for 0.82.0 and
            // did not move: the adapter's scenario harness (40 scenarios, mocked
            // SDK) re-run on both tags with codeg's exact `clientCapabilities`,
            // and with each opt-in AIR capability added, is byte-identical, and
            // so is `initialize` minus the version. What moved is the CLI behind
            // it — including the raw SDK stream codeg also reads, see (nn) —
            // measured live over stdio with no model call (a `UserPromptSubmit`
            // hook blocks the prompt).
            //
            // (ll) **Sonnet 5.5** (`claude-sonnet-5-5`, CLI 2.1.284): the
            // default `sonnet` alias and `latest_per_family.sonnet` move to it —
            // a natively 1M-context model whose default effort is `medium`. The
            // per-provider Sonnet aliases (Bedrock / Vertex / Foundry …) are
            // unchanged from 2.1.280. The picker's `sonnet` / `sonnet[1m]` rows
            // keep their ids and simply resolve to 5.5 (measured through an
            // `ANTHROPIC_BASE_URL` gateway), so there is no saved pick to
            // migrate. The settings panels' model placeholders name it.
            //
            // (mm) The Opus row can drop its `[1m]` spelling (CLI 2.1.283): the
            // adapter's own live test records `opus[1m]` "Opus (1M context)"
            // becoming plain `opus` "Opus" (Opus is natively 1M), while the same
            // gateway on 2.1.284 still lists `opus[1m]` (measured) — the CLI
            // builds either row depending on the account. A pick saved
            // as `opus[1m]` would then be screened out by
            // `config_option_rejects_value` on every connect, landing the user
            // on the default model; `heal_retired_context_lane_pick` replays it
            // as `opus` instead, off the agent's own list.
            //
            // (nn) Plugin load failures (CLI 2.1.283, `system/init`'s
            // `plugin_errors`) have "no ACP surface": the adapter only writes
            // them to its stderr. codeg reads them off the raw SDK stream it
            // already takes (`claude_plugin_load_failures`) and raises one
            // warning per new list. Measured: an ENABLED plugin that is merely
            // absent — an unknown marketplace plugin, or the `<id>@local` MCP
            // gate markers `commands::mcp` writes into `enabledPlugins` — is not
            // reported; a plugin that exists and fails to load (bad manifest,
            // hooks that do not parse, a missing path) is.
            //
            // (oo) ⚠️ An accepted cost, fixable only upstream. #1186 refines a
            // guessed context window with a BACKGROUND `getContextUsage()` after
            // `session/new` and after every model switch. The window is a free
            // fix (the context ring stops reading 200K until the first result),
            // but the call takes the default `detail: 'full'`, which sends a
            // burst of `count_tokens` requests (about 20 per call, counted at a
            // local gateway; 0.82.0 sends none), and SDK control requests are
            // serialized — so the NEXT control request waits for it, and so
            // does a prompt. Measured with codeg's connect-time replay shape:
            // the first `set_config_option` after `session/new` took ~0.5 s
            // (fast local gateway) / ~2 s (a remote gateway) instead of ~0.03 s,
            // the effort replay after a model switch the same again, and a
            // first prompt sent right after `session/new` 2.2–2.5 s instead of
            // 0.05 s; against a gateway that never answers `count_tokens`, both
            // were still blocked when the probe gave up (90–120 s).
            // `getContextUsage({ detail: "summary" })` returns the same
            // `rawMaxTokens` in ~0.1 s with no request at all (measured on both
            // gateways), so the fix is a one-liner in the adapter. codeg has no
            // lever on the call: the adapter is a global npm install, and the
            // CLI offers no setting for the default `detail`. Reported upstream
            // with a repro as agentclientprotocol/claude-agent-acp#1192; check
            // it on the next bump.
            //
            // (pp) Inert: managed `deniedModels` now also filters the picker
            // (#1186); the adapter ignores the new `mcp_tool_listing` stream
            // event; `conversation_reset` gains `trigger` / `user_message_uuid`
            // / `timestamp` and `system/init` gains `view_mode` — codeg reads
            // none of those frames.
            //
            // 0.85.0 is three upstream changes (#1208, #1210, #1211). The
            // bundled `@anthropic-ai/claude-agent-sdk` goes 0.3.284 → 0.3.286,
            // i.e. CLI 2.1.284 → **2.1.286**; the ACP SDK stays 1.5.1 and
            // `engines.node` ">=22". As on 0.84.0, the adapter's own traffic did
            // not move for codeg — its scenario harness (40 scenarios, mocked
            // SDK) re-run on both tags with codeg's exact `clientCapabilities`
            // is byte-identical, and so is `initialize` minus the version — but
            // the CLI behind it did. (qq) and (rr) were measured live over stdio
            // against a local fake Anthropic API (no model call), 0.84.0 and
            // 0.85.0 side by side.
            //
            // (qq) **A steer no longer waits on a foreground tool** (CLI
            // 2.1.286, #1211). codeg steers claude natively, and a
            // `_session/steering` that lands while a foreground Bash, MCP or
            // Agent call runs now moves that call to the background and lets the
            // steer through. 2.1.284 held a Bash steer until the command
            // finished, and interrupted an MCP call outright. Measured: a 10 s
            // `sleep` steered after 1.5 s completes at once with "Command was
            // moved to the background (ID: …) so that a message that arrived
            // while it was running can reach you; it was not interrupted. …" and
            // `_meta.jetbrains.air.asyncTasks.backgrounded`; an
            // `async_task_spawned` (shell) takes over, the steer is answered and
            // the prompt settles; when the command exits, the CLI runs a turn of
            // its own on the task notification. Two consequences for codeg:
            //   * The command card printed that notice as its output.
            //     `parseBackgroundLaunch` (frontend) now knows all four wordings
            //     the CLI acknowledges a background command with —
            //     `run_in_background`, Ctrl+B, a steer, a timeout — so the card
            //     shows its Background badge and one line instead, live and from
            //     history alike.
            //   * An MCP call moves the same way ("MCP tool "…" was moved to the
            //     background as task …"), and codeg's own blocking
            //     `ask_user_question` is one. Steering while its card was up left
            //     the question parked past the turn: the card gone with the
            //     turn, the one-per-connection slot held, every later ask on the
            //     connection declined. The Steer arm of `run_conversation_loop`
            //     now declines a parked question before the steer goes out —
            //     what 2.1.284's interrupt amounted to — and every turn end sweeps
            //     whatever is still parked. Only a main-thread MCP call moves,
            //     never a subagent's, and in an SDK session only on a steer
            //     unless the user's environment sets `CLAUDE_AUTO_BACKGROUND_TASKS`,
            //     which adds a timer (120 s by default); all three read from the
            //     2.1.286 binary.
            //   A steered Agent call answers with the `async_launched` shape a
            //   `run_in_background` agent always had (read from the binary).
            //
            // (rr) The gateway model picker loses its `[1m]` rows. CLI 2.1.285's
            // changelog: sessions behind a custom `ANTHROPIC_BASE_URL` "use the
            // 1M context window of models that have one (Opus 4.7+, Sonnet 5+,
            // Fable)". Measured through one gateway: 0.84.0 lists `opus[1m]`,
            // Fable, `sonnet`, `sonnet[1m]`, `haiku` and recommends `opus[1m]`;
            // 0.85.0 lists `opus`, Fable, `sonnet`, `haiku` and recommends
            // `opus`. `heal_retired_context_lane_pick` already replays a saved
            // `[1m]` pick as its plain twin — the same model on the same 1M
            // window now — and a test pins the measured list. The CLI's advice
            // for a gateway that stops at 200K is `/autocompact 200k`.
            //
            // (ss) Inert here, each checked:
            //   * #1208 hides other agents' and sessions' messages (`is_meta`
            //     user records whose `origin.kind` is peer, channel, observer,
            //     observer-activity or slack-ping) from `session/load` replay.
            //     codeg never renders claude's replay (it resumes, and discards
            //     a load's), and `parsers::claude` skips every `isMeta` record;
            //     the 2.1.286 binary writes peer and channel messages with
            //     `isMeta: true`.
            //   * #1208's other half keeps a settings-enabled `ultracode` on
            //     across the adapter's effort applies; codeg writes neither key.
            //   * #1210 sends the root `_askUserQuestionCustomAnswer` marker to
            //     AIR again. codeg advertises no elicitation to claude, so the
            //     adapter disallows AskUserQuestion here.
            //   * SDK 0.3.286: a `system/session_title_changed` raw frame (new
            //     in the binary, not seen on the probes; no consumer, and
            //     `_claude/sdkMessage` stays quiet), `usage.fallback_credit`
            //     (usage is read by key), `provider_not_allowed` as a startup
            //     failure (the managed-only `allowedProviders`), Artifact
            //     pin/unpin (generic card). A background Bash now stops at its
            //     `timeout` (30 min by default, 2 h at most), and the task
            //     notification says it "stopped after reaching its background
            //     time limit" (read from the binary).
            //   * The hand-back header (w), `SDKAPIRetryMessage` and
            //     `latest_per_family` are unchanged in 2.1.286.
            // (oo) still holds: 0.85.0's background `getContextUsage()` still
            // takes the default `detail` (15 `count_tokens` on a measured
            // `session/new`, the same as 0.84.0), and the fix (#1201) is still
            // open.
            //
            // 0.85.1 is four upstream changes (#1212, #1205, #1216, #1217) and
            // the ACP SDK 1.5.1 → 1.6.0. The Claude SDK stays 0.3.286, so the
            // CLI is the same 2.1.286 binary (byte-identical in both installs),
            // and `engines.node` stays ">=22". The scenario harness is again
            // byte-identical on both tags with codeg's `clientCapabilities`,
            // and so are `initialize` and `session/new` over stdio. The probes
            // below ran live against the local fake Anthropic API, 0.85.0 and
            // 0.85.1 side by side.
            //
            // (tt) #1212 fails a turn that ends `end_turn` while one of its
            // foreground tool calls never got a result. Read from the source:
            // each such call gets a `failed` update ("Claude ended the turn
            // without returning a result for this tool."), and with AIR session
            // failures negotiated the prompt settles `end_turn` carrying an
            // `internal_error` `sessionFailure` titled "Claude ended the turn
            // without returning results for tool calls: <ids>" — the generic
            // failure banner shows it like any other. No probe trips it: a
            // steered Bash or MCP call completes with its background notice
            // before the turn ends; a tool call cut off at the output limit gets
            // an `InputValidationError` result from 2.1.286; approving or
            // cancelling a plan answers `ExitPlanMode` (codeg is offered no
            // clear-context option); and a CLI killed mid-tool ends with "The
            // connection to Claude was lost.", as on 0.85.0. A steer that lands
            // while a tool call is still streaming does trip it, see (fff). The
            // transcript keeps no trace of the failure, so a reload shows such a
            // call with no result.
            //
            // (uu) #1205 restores background-task stops on `session/load`
            // replay instead of showing the `<task-notification>` as a prompt.
            // codeg never renders that replay, and `parsers::claude` already
            // hides those records and strips one embedded in a prompt. But a
            // background shell's notification names the `Bash` call that started
            // it in `<tool-use-id>` — the probes show it, and so do transcripts
            // from 2.1.257 on — and codeg's live settle path took every named
            // call for a sub-agent launch: it rewrote a background command's
            // card into the sub-agent lifecycle marker, which the command card
            // printed raw. Since 2.1.286 a steer that lands during a command
            // sends it to the background, so this hit whenever such a command
            // finished. The runtime store now rewrites launch cards only
            // (`applyBackgroundSettlementToTurns`).
            //
            // (vv) #1216 answers `session/close` without awaiting the interrupt
            // reply: a fresh session closed in 519 ms on 0.85.0 and 2 ms on
            // 0.85.1. codeg sends one close only, for the parent a fork leaves,
            // and never awaits its answer, so the parent's CLI just exits
            // sooner.
            //
            // (ww) #1217's draft ACP v2 is opt-in
            // (`CLAUDE_AGENT_ACP_EXPERIMENTAL_V2=1`) and routes by the protocol
            // version `initialize` asks for. codeg asks for 1; with the variable
            // set, a whole codeg turn is frame-for-frame the same.
            //
            // (oo) still holds on 0.85.1: 15 `count_tokens` per `session/new`,
            // and #1201 is still open.
            //
            // 0.86.0 moves the Claude SDK 0.3.286 → 0.3.287, i.e. CLI 2.1.286 →
            // **2.1.287**, and the ACP SDK 1.6.0 → 1.7.0; `engines.node` stays
            // ">=22". Most of its commits build the draft ACP v2 surface, which
            // stays opt-in (see (ww)); the rest add `/mcp` (#1218) and fix the
            // cancel, close and context-window paths. The scenario harness
            // re-run on both tags with codeg's exact `clientCapabilities`
            // differs in one frame, the same in all 40 scenarios:
            // `available_commands_update` now ends with the adapter's own `mcp`
            // entry. `initialize` is the same minus the version. The probes
            // below ran live against the local fake Anthropic API (no model
            // call), 0.85.1 and 0.86.0 side by side.
            //
            // (oo) is closed: #1258 has the background `getContextUsage` ask
            // for `detail: "summary"`, and a measured `session/new` sends no
            // `count_tokens` at all (15 on 0.85.1).
            //
            // (xx) **The Fable row is re-spelled `fable`** (CLI 2.1.287). Both
            // of the CLI's model-row builders now value a Fable row by the
            // family alias, as Opus, Sonnet and Haiku already were. Through a
            // gateway the row goes from `claude-fable-5-1` to `fable` under the
            // same name and description. A Fable pick codeg saved before is
            // `claude-fable-5-1`, which the selector no longer lists, so every
            // connect would have dropped it for the default model (Opus there).
            // `heal_respelled_model_pick` replays it as the one row that names
            // the same model, and a test pins the measured list.
            //
            // (yy) `/mcp` is answered in chat (#1218). The adapter advertises
            // its own `mcp` command (hint `[reconnect|enable|disable
            // [<server>|all]]`), replaces Claude Code's one-line summary with a
            // server list, and runs a reconnect, enable or disable through the
            // SDK control API, which 2.1.286 refused in an SDK session.
            // Measured: `/mcp` lists the probe server with its tool count, and
            // `/mcp reconnect probe` reconnects it. codeg's slash menu lists it
            // like any other command, and the reply renders as Markdown. The
            // transcript keeps only the command and Claude Code's own text, and
            // `parsers::claude` hides a local command with its output, so a
            // reload shows neither, as for `/usage`. A reconnect starts OAuth
            // only for a client with URL elicitation, which codeg does not
            // advertise.
            //
            // (zz) The main-thread `agent` option is back (#1250, undoing
            // 0.77.0's #1112). With a custom agent defined (an `agents/*.md` of
            // the user, the project or a plugin), `session/new` lists `agent`
            // with `default` and each custom agent, and a pick applies that
            // agent's prompt from the next turn (measured: the persona reaches
            // the system prompt). codeg renders it as any other select and
            // replays a saved pick through `config_option_rejects_value`, so an
            // agent no longer defined is skipped. With no custom agent the
            // option is absent, and an `agent` pick saved before 0.77.0 is still
            // sent and refused ("Unknown config option: agent", logged).
            //
            // (aaa) A resume continues in the transcript's permission mode
            // (#1218): the mode of the last prompt, unless a plan was exited
            // after it. Measured: set `acceptEdits`, prompt, resume in a new
            // process — 0.85.1 comes back in `default`, 0.86.0 in `acceptEdits`.
            // codeg still sets the saved composer mode at connect when it
            // differs (`apply_preferred_session_options`), so only a user who
            // never picked a mode sees the transcript's.
            //
            // (bbb) Cancel and close (#1228, #1229, #1242, #1243). A cancel now
            // drops the user messages it abandons from Claude Code's queue
            // before the interrupt, so they no longer run after all. Measured
            // with a prompt queued behind a slow turn: 0.85.1 still sent it to
            // the model after the cancel, 0.86.0 did not. codeg never queues a
            // prompt behind a running turn (the `turn_in_flight` gate), so what
            // it gains is a steer the CLI still holds when the user stops (read
            // from the source); a steer the CLI has already taken in runs on
            // both, as measured. `session/close` now answers after the turns it
            // cancels have ended (5 s at most); codeg's one close is for an idle
            // fork parent and is never awaited. Read from the source: a held
            // turn cancelled mid-follow-up now ends at its interrupt's idle,
            // after the follow-up's flushed output, and a force-cancel that
            // fires while an update is being sent no longer leaves the turn
            // open.
            //
            // (ccc) Nothing to change in codeg, each checked:
            //   * #1241 counts a subagent's permission request as the turn
            //     waiting on the user. Over v1 that only makes a steer sent
            //     while such a card is open non-interrupting, as the main
            //     thread's cards already did.
            //   * #1252 reports an exit code only when the result states one,
            //     but an AIR client keeps the numbers it always got: 1 for a
            //     failed or interrupted command, else the code, else 0.
            //   * An AIR skill command now carries
            //     `_meta.jetbrains.air.{kind: "skill", skillPath}`. Not adopted:
            //     the adapter resolves SKILL.md only under the session cwd and
            //     the home directory, so plugin and bundled skills never carry
            //     it, and a marker in the slash menu would split codeg's skills
            //     into two looks. (0.99.1 marks them all; adopted, see (uuuu).)
            //   * Write/Edit diffs and permission titles change only for the v2
            //     surface or a `diffPatch` client, and codeg is neither for
            //     Claude.
            //   * CLI 2.1.287 offers MCP servers on the 2025-11-25 protocol
            //     `elicitation: {form, url}` where 2.1.286 sent `{}`. codeg-mcp
            //     answers 2024-11-05 and reads no client capability, and a probe
            //     server with the same handshake still lists its tools.
            //   * A `context: fork` skill typed as `/<skill>` now streams its
            //     fork, parented to a synthetic `forked-command-<skill>` id that
            //     no tool call carries. codeg drops parented text whose parent
            //     never arrived, and shows such tool calls as ordinary cards
            //     (under an Agent card instead while one is still running, by
            //     the positional fallback); the main thread's answer still
            //     arrives once, and the transcript is unchanged.
            //   * The changelog's "a message sent with priority now no longer
            //     cancels a running web fetch or web search" does not reach a
            //     `_session/steering`: on both CLIs a steer still cancels
            //     WebFetch (`nonExecutionKind: "interrupted"`) and ends
            //     WebSearch with no results.
            //   * A 300 KB MCP result is persisted and reported in the same
            //     `<persisted-output>` form as on 2.1.286.
            //   * The hand-back header (w), `api_retry` and `latest_per_family`
            //     are unchanged in 2.1.287.
            //
            // 0.87.0 changes the adapter only (#1249, #1233; #1260 bumps dev
            // dependencies). 0.88.0 (#1276) moves the Claude SDK 0.3.287 →
            // 0.3.293, i.e. CLI 2.1.287 → **2.1.293**. The ACP SDK stays 1.7.0
            // and `engines.node` stays ">=22". 0.88.0's scenario harness, run
            // on the sources of both tags with codeg's exact
            // `clientCapabilities`, is byte-identical in all 40 scenarios; the
            // Monitor scenario it replaced differs as (eee) says. The probes
            // below ran live against the local fake Anthropic API (no model
            // call), 0.86.0 and 0.88.0 side by side.
            //
            // (ddd) **A prompt folded into a turn Claude Code started itself
            // now settles** (#1233). When a background task's notification
            // starts a turn and the user's prompt arrives while that turn runs
            // a tool, the CLI folds the prompt into the running turn and
            // answers it with that turn's result. The transcript records the
            // prompt as a `queued_command` attachment, which `parsers::claude`
            // renders as a user turn (`queued_human_prompt`) and the background
            // watcher matches against the prompts codeg sent, so the rest of
            // the turn stays off the overlay. 0.86.0 took the result for an
            // autonomous one and left the prompt open: measured, no answer in
            // 45 s, so codeg's turn kept spinning. 0.88.0 settles it
            // (`end_turn`, 4.8 s after the send). A prompt that arrives while
            // the autonomous turn is still waiting on the model is not folded
            // on either version; it runs as its own turn afterwards.
            //
            // (eee) **Monitor tasks leave the async-task channel** (#1249;
            // 0.98.0 brings them back as monitors, see (mmmm)). The
            // task of a `Monitor` call (the SDK reports it as `local_bash`) and
            // a `local_monitor` task are no longer published. codeg's task strip
            // therefore lists no running monitor and offers no stop for one,
            // and codeg cannot bring the control back:
            // `_session/async_task/stop` refuses a task the adapter does not
            // publish. Measured on 0.86.0's Monitor scenario: 0.86.0 sends
            // `async_task_spawned` and two progress frames, 0.88.0 neither. The
            // rest of #1249 stays inside the adapter: a task now comes only from
            // structured data (a result's `backgroundTaskId` or the SDK's task
            // events), never from result text; a late frame of an earlier run
            // (`run_id`, SDK 0.3.292+) is dropped; and a subagent's task keeps
            // reporting to the subagent's session after the subagent finished.
            // codeg's Bash card reads the launch text itself
            // (`parseBackgroundLaunch`), so a backgrounded command looks the
            // same.
            //
            // (fff) **A steer during a streamed tool call no longer fails the
            // turn** (#1249). A steer that lands while a `tool_use` is still
            // streaming cuts that stream, and the CLI starts over with the
            // steer, so the half-streamed call never runs. 0.86.0 then failed
            // the turn through (tt): the prompt settled `end_turn` with an AIR
            // `sessionFailure` titled "Claude ended the turn without returning
            // results for tool calls: <id>" (actions retry and new session),
            // and codeg's failure banner showed it over a turn that went fine.
            // 0.88.0 reports no failure. It closes only that card as `failed`,
            // with "Claude stopped this tool call before it ran." The call never
            // reaches a complete assistant message, so the transcript has no
            // trace of it and a reload drops the card.
            //
            // (ggg) **Haiku 5.5** (`claude-haiku-5-5`, CLI 2.1.293) becomes the
            // first-party Haiku: `latest_per_family.haiku` moves to it from
            // `claude-haiku-4-5`, which stays the per-provider default (Bedrock,
            // Vertex, Foundry, Mantle and the catalog's `gateway` key). Through
            // an `ANTHROPIC_BASE_URL` gateway the `haiku` row keeps its value
            // and now reads "Haiku 5.5 · Fastest for quick answers ·
            // $0.10/$0.50 per Mtok ($0.50/$2.50 for prompts over 100k)", so a
            // saved `haiku` pick replays as is. The model is natively 1M and
            // takes effort: with `haiku` picked, 0.86.0 drops the `effort`
            // option and 0.88.0 keeps low to max. The settings panels' Haiku
            // placeholders name it, and the shared history gauge
            // (`parsers::infer_context_window_max_tokens`) now sizes it and the
            // other natively 1M Claude models at 1M.
            //
            // (hhh) **Tool inputs** (CLI 2.1.290, 2.1.292). Grep accepts
            // `file_path` for `path`, through the same `coerceInput` hook (bb)
            // found for Write and Edit (read from the 2.1.293 binary): the CLI
            // repairs only the copy it runs (`path` from a non-empty
            // `file_path` when `path` is absent, a repeat dropped), while the
            // stream, `rawInput` and the JSONL keep the model's spelling, and
            // the result gains "Note: Grep's parameter for where to search is
            // named `path`. …", which codeg's search parser keeps as a note.
            // `canonical_file_tool_input` makes the same repair, so the search
            // card shows the path. The native CLI offers no Grep tool by
            // default (it searches through Bash), so no probe reached it and
            // few setups will. The
            // Agent tool takes `effort`, and WebFetch takes `offset` to read on
            // past 100,000 characters. The adapter adds both to its own titles,
            // which codeg does not show, so codeg's Agent and WebFetch cards
            // read them from `rawInput`.
            //
            // (iii) **MCP handshake** (CLI 2.1.292). A stdio server is first
            // offered protocol 2026-07-28 through a `server/discover` probe, with
            // up to 3 s to answer before the 2025-11-25 `initialize`. codeg-mcp
            // answers it at once with -32601 (method not found), and the CLI
            // falls back at once. Measured with the real binary: `initialize`
            // follows 6 ms after the probe, and `session/new` takes as long as
            // on 0.86.0.
            //
            // (jjj) Nothing to change in codeg, each checked:
            //   * A resume and a load both come back in plan mode after a plan
            //     mode prompt, on both versions.
            //   * An async Agent launch keeps its result text; the structured
            //     result adds `canContinueAgent: true`.
            //   * `latest_per_family` keeps Fable 5.1, Opus 5.5 and Sonnet 5.5,
            //     and the Fable row keeps the value `fable`.
            //   * 2.1.292 honours `NO_PROXY` for the CLI's own sign-in and
            //     policy requests, so the bypass list codeg exports with its
            //     proxy setting now reaches them too.
            //
            // 0.89.0 changes the adapter only: the Claude SDK stays 0.3.293
            // (CLI 2.1.293), the ACP SDK moves 1.7.0 → 1.8.0 and
            // `engines.node` stays ">=22". Each tag's own scenario harness, run
            // with codeg's exact `clientCapabilities`, is byte-identical in all
            // 40 scenarios apart from `initialize`, whose AIR capability list
            // gains "customInstructions" (codeg reads nothing off that list).
            // A live conversation against the local fake Anthropic API (a new
            // session, a Bash turn, then resume and load in fresh processes)
            // matches 0.88.0's frame for frame apart from timing.
            //
            // (kkk) **Archived titles** (#1268). JetBrains AIR archives a
            // session by appending its title again as `[archived] <title>` (a
            // `custom-title` and an `agent-name` record). The adapter now
            // publishes such a title to an AIR client, which codeg is, without
            // the marker, while the transcript keeps it: measured live, 0.88.0
            // publishes "[archived] Probe title" and 0.89.0 "Probe title" (the
            // prefixed one still to a client that is not AIR). codeg's two
            // title producers, the wire and the transcript, would then disagree
            // and the sidebar row flip between them, so both read a title
            // through `parsers::claude::displayed_session_title`, which drops
            // the marker by AIR's rule.
            //
            // (lll) The session index (`sessionIndex`, #1268: an indexed
            // `session/list`, `_session/rename` / `archive` / `unarchive` and a
            // pushed `_session/list/subscribe`) is not adopted. It lives inside
            // a running adapter, while codeg's list is read offline from the
            // transcripts, for every agent, and must work with none running.
            // Undeclared it is inert: a live trace shows the same one settings
            // watcher as 0.88.0, no timer and no extra scan of the projects
            // directory, about 0.6 MB more heap, and the new methods answer
            // -32601. Without it an AIR client's `session/delete` ARCHIVES
            // (appends the title records above and keeps the transcript) and
            // `session/list` hides archived sessions; codeg sends neither.
            //
            // (mmm) Custom instructions (#1177: `_meta.jetbrains.air.
            // customInstructions` on `session/new`, appended to the
            // `claude_code` preset, honoured from any client) are not adopted:
            // no codeg surface supplies session-level instructions. Measured
            // live, CLI 2.1.293 freezes a session's system prompt at its first
            // model request (a `prompt_snapshot` attachment replayed on every
            // resume, load and fork, and across a `/compact`), so instructions
            // sent later never apply; 0.88.0's CLI does the same.
            // `_meta.systemPrompt` replaces them outright and is the knob to
            // reach for if a feature ever needs one: it also works on 0.88.0
            // and takes `snapshot: false`.
            //
            // (nnn) The ACP SDK 1.8.0 checks `session/new` / `load` / `resume`
            // strictly: a malformed `mcpServers` entry (a stdio server without
            // `args` or `env`, an http one without `headers`, `env` as an
            // object) or a non-string `additionalDirectories` item now fails the
            // request with -32602 where 0.88.0 dropped it. codeg builds its
            // entries through the Rust crate's typed constructors, which always
            // write those fields, and they pass on both versions.
            //
            // (ooo) Nothing else reaches codeg. `session/close` of a session
            // that is not loaded answers `{}` instead of -32603
            // (`close_forked_parent` only logs either way). The message drain
            // yields to the event loop every 8 ms: timing only, and a
            // 30,000-delta flood with a cancel measured no difference. #1278
            // recreates live sessions on the ACP `logout`, which codeg never
            // sends to Claude, and #1288–#1290 change the experimental ACP v2
            // surface only.
            //
            // 0.89.1 changes the adapter's session index only (#1293). Its
            // dependencies are 0.89.0's exactly (the Claude SDK 0.3.293, so the
            // CLI binary is byte for byte the same 2.1.293; the ACP SDK 1.8.0)
            // and `engines.node` stays ">=22". The published package differs
            // from 0.89.0's in `dist/session-index/*` and `package.json`, as
            // the tag diff does. Each tag's scenario harness, run with codeg's
            // exact `clientCapabilities`, is byte-identical in all 40
            // scenarios, `initialize` included. A live conversation against the
            // local fake Anthropic API (a new session, three turns, then a
            // resume in a fresh process and a turn) sends the same ACP frames
            // in the same order on both, apart from timing and paths.
            //
            // (ppp) #1293 sends a session this connection renamed, archived,
            // unarchived or deleted to a `_session/list/subscribe` subscriber
            // at once; lets the page after a `session/list` cursor reuse the
            // previous page's enumeration for up to 30 s while no listed
            // directory changed; and reads each listed transcript's titles
            // itself rather than through the SDK's `getSessionInfo`, whose
            // lookup listed the whole project directory per row and could read
            // another copy of the session. All of it serves a client that
            // declared `sessionIndex` (see (lll)), or the archive behind an
            // AIR client's `session/delete`, which has no subscriber. codeg
            // declares neither and sends none of these requests.
            //
            // (qqq) The rule the index now applies itself is the SDK's title
            // rule, which the live `session_info_update.title` follows too:
            // the custom title (the last in the transcript's last 64 KB, cut
            // line included, then the `<session id>/custom-title.json` sidecar
            // the CLI writes beside the transcript, then the first 64 KB),
            // else the AI title, else the newest `last-prompt` record, a
            // `summary` record or the first prompt. The adapter then collapses
            // white space and cuts at 256 UTF-16 units (`sanitizeTitle`).
            // codeg's history parser titles an untitled session by its first
            // prompt, reference links folded, and both of codeg's transcript
            // readers keep a stored title's spacing. Measured with the CLI's
            // title request refused (a gateway may refuse it), adopting the
            // wire title flipped the row against every detail fetch: after
            // the first turn the wire published "Fix the login flow please
            // look at [auth.ts](file:///tmp/auth.ts) first" (the `last-prompt`
            // record of a two-line prompt with a file mention), on the next
            // two turns nothing (this run's CLI rewrote that record after
            // each process's first turn and at exit), after a resume and a turn
            // "and one more turn after resume", while the parser read "Fix the
            // login flow\n\nplease  look at auth.ts first" throughout. A
            // generated title that came back with a double space was stored
            // with it as an `ai-title` record and published collapsed. So for
            // Claude codeg no longer writes the wire title while it can read
            // the transcript: the notification loop holds it and wakes the
            // transcript watcher, which drops it, publishing it only while it
            // has no transcript it can read, as with a `CLAUDE_CONFIG_DIR` set
            // only in the agent's environment
            // (`session_title::accept_wire_title`). Every title the wire
            // reports apart from that fallback is a transcript record too: the
            // CLI appends a custom title before it writes the sidecar, and
            // stores a generated one as an `ai-title` record.
            // codeg keeps its first-prompt fallback; showing the SDK's newest
            // prompt instead would be a separate choice.
            //
            // 0.90.0 moves the Claude SDK 0.3.293 → 0.3.296, i.e. CLI 2.1.293 →
            // **2.1.296**. The ACP SDK stays 1.8.0 and `engines.node` stays
            // ">=22". The published package differs from 0.89.1's in exactly
            // the files the tag diff touches. 0.90.0's scenario harness, run on
            // the sources of both tags with codeg's exact `clientCapabilities`,
            // is byte-identical in all 40 scenarios, `initialize` included
            // (live, the handshake differs only in the version). The harness has
            // no cancel and no fork scenario, which is where this release moved;
            // the probes below ran live against the local fake Anthropic API (no
            // model call), 0.89.1 and 0.90.0 side by side.
            //
            // (rrr) **A fork starts its session** (#1317). The fork now starts
            // the forked session, a Claude Code process of its own, from the
            // request's `cwd`, MCP servers and `_meta`, and answers with its
            // modes and config options, so the client can prompt it at once. A
            // later `session/resume` returns that session only when it names the
            // same settings (the adapter's session fingerprint); otherwise it
            // tears the session down and starts another. codeg's fork named
            // only the `cwd` while its resume names the connection's servers
            // and `_meta.claudeCode` too, so, measured live, every fork started
            // two processes, the resume spending ~240 ms on the restart. The fork
            // now names exactly what the resume names
            // (`crate::acp::fork::build_fork_request`): one process, and the
            // resume answers in 1 ms. 0.73.0 through 0.89.x read neither field
            // on a fork, so one request serves them all, and there the resume
            // is still what makes the fork usable.
            //
            // (sss) **Cancel** (#1309, #1313, #1327, #1221). A cancelled prompt
            // settles at its interrupted result instead of waiting out the
            // follow-up Claude Code queued behind it, and that follow-up (the
            // summary turn of a background command that finished meanwhile)
            // now streams after the `cancelled` response rather than inside the
            // cancelled turn: measured, 0.89.1 sent its text before the
            // response and 0.90.0 after. Streamed output of prompts the cancel
            // abandoned is dropped. Before the response, every tool call still
            // open is closed, where 0.89.1 left them open: a root Bash with
            // Claude Code's own result (`failed`, the CLI's "The user doesn't
            // want to proceed with this tool use. …" text and
            // `nonExecutionKind: "user-rejected"`, as the transcript records
            // it), a foreground subagent's call with "The turn was cancelled
            // before this tool call returned a result." codeg emits its own
            // `TurnComplete` the moment the user stops a turn, so the closings
            // and the follow-up arrive out of turn. The frontend folds the
            // closings into the stopped turn's message and settles the cards of
            // the turn it already promoted with them, as they would have
            // settled inside it (`cancelledTurn`; before that, a stopped
            // command read as completed until the conversation was reloaded
            // from the transcript, which carries the same results). The
            // follow-up is a turn Claude Code started on its own, as when a
            // background command finishes while idle. A background subagent's
            // calls get no closing on either version (it may run on through a
            // cancel), and the CLI reports its stop after the response.
            //
            // (ttt) The subagents RFD form (#1320–#1322, #1324, #1328) goes only
            // to a client that declares `subagents` and is not AIR. An AIR
            // client keeps the earlier draft whichever signal it sends, so
            // `build_client_capabilities` still declares neither. #1312 (a
            // background command's terminal exits when its task ends) applies
            // to terminal-rendering clients that are not AIR; AIR keeps the
            // exit at the tool result. #1265 merges `CLAUDE_MODEL_CONFIG` into
            // `_meta.claudeCode.options.settings`, neither of which codeg sets.
            // #1266 relabels an API key helper in `_auth/status_update`, which
            // codeg only logs. An approved ExitPlanMode plan becomes a
            // `plan_update` only for a client with plan operations, which codeg
            // does not declare. The rest changes the experimental ACP v2
            // surface.
            //
            // (uuu) **CLI 2.1.294–2.1.296.** The tool list and the
            // `latest_per_family` catalog (Fable 5.1, Opus 5.5, Sonnet 5.5,
            // Haiku 5.5, unchanged through 2.1.299) are 2.1.293's, so the
            // settings panels' model placeholders stand; the probes'
            // transcripts use the same record and attachment types. What
            // reaches codeg:
            //   * Tool inputs (2.1.295, read from the 2.1.296 binary). Bash
            //     takes `command_description` for `description`, and Grep reads
            //     grep's `-l` / `-c` as `output_mode` and drops `-r`, repaired
            //     only on the copy the CLI runs, as with (bb) and (hhh).
            //     `canonical_file_tool_input` makes the same repairs, and Bash's
            //     older `timeout_ms` alias with them. Read takes `allow_large`
            //     to read a text file past the usual size limits; the read card
            //     shows it as a badge.
            //   * Assistant records gain `requestedModel`, the model Claude
            //     Code asked for, beside `message.model`, the one that
            //     answered. It keeps a `[1m]` suffix (`claude-sonnet-4-6[1m]`),
            //     but its absence proves nothing, since a gateway session runs
            //     at 1M without one, so the history gauge keeps assuming 1M and
            //     labels and pricing keep the answering model.
            //
            // 0.91.0 moves the Claude SDK 0.3.296 → 0.3.300, i.e. CLI 2.1.296 →
            // **2.1.300** (the CLI changelog has no 2.1.297 or 2.1.298). The
            // ACP SDK stays 1.8.0 and `engines.node` stays ">=22". The
            // published package differs from 0.90.0's in exactly the files the
            // tag diff touches (`turn-events.ts` changed a comment only and
            // compiles the same). The scenario harness, the same in both tags,
            // is byte-identical in all 40 scenarios with codeg's exact
            // `clientCapabilities`, `initialize` included. It has no cancel,
            // fork or self-started-cycle scenario, which is where the adapter
            // moved; the probes below ran live against the local fake Anthropic
            // API (no model call), 0.90.0 and 0.91.0 side by side.
            //
            // (vvv) **Cancel** (#1334, #1336, #1339, #1342, #1344, #1345).
            // Measured with codeg's capabilities: a root Bash and a foreground
            // subagent's command are closed before the `cancelled` response
            // exactly as on 0.90.0. A background subagent the cancel stops
            // (an AIR client's interrupt still stops them; #1348 spares them
            // only for a subagents RFD client) now gets its open command
            // closed `failed`, with "The turn was cancelled before this tool
            // call returned a result.", after the response, where 0.90.0 left
            // it open for good. codeg ends the turn itself when the user stops
            // it, so this closing lands out of turn like (sss)'s, but the call
            // sits in the subagent's launch card, which settled when the launch
            // was acknowledged and which such closings never revise
            // (`applyLateToolCallReports`): it reads as before until a reload.
            // #1339, #1342 and #1344 close the tool calls of a model cycle
            // Claude Code started on its own (its follow-up after a background
            // task) at the cycle's end, which a cancel codeg sends between its
            // prompts can stop (a `/goal` that lands, say); codeg renders those
            // cycles from the transcript (`background_watch`), never from the
            // wire, so the closings change nothing it shows. #1334 (read from
            // the source and its tests, a race no probe hits on demand): a tool
            // that the stopped work asks to run after the cancel was reported,
            // such as one of a steer the CLI had already taken in, is denied
            // with "The user cancelled this prompt." and shows nothing, where
            // it used to raise a permission request with no tool call behind
            // it.
            //
            // (www) Nothing to change in codeg, each checked:
            //   * The subagents RFD surface (#1332, #1337, #1347, #1348) and
            //     the ACP v2 one (#1346) serve neither an AIR client nor v1;
            //     see (ttt).
            //   * #1340 narrows the model picker to what a `providers/set`
            //     gateway lists. codeg routes Claude through a gateway with
            //     `ANTHROPIC_BASE_URL`, which the adapter does not list, and
            //     the picker is the same on both versions, values included
            //     (`opus` recommended, `fable`, `sonnet`, `haiku`).
            //   * #1338 races an elicitation against Claude Code withdrawing
            //     it. codeg declares no elicitation to Claude, and a withdrawn
            //     permission request (`$/cancel_request`) already closes its
            //     card.
            //   * #1335 ends a terminal for a client that renders terminals;
            //     codeg takes no terminal `_meta` from Claude (see
            //     `hosted_terminal_output_key`).
            //   * #1351 (`session/delete`) and #1352 (`agentWorktree`, for a
            //     `sessionIndex` client) answer requests codeg never sends.
            //   * #1353 keeps a live session that was never prompted when a
            //     resume or load names other settings. codeg's resume of a fork
            //     names the settings the fork did (see (rrr)); measured, a fork
            //     and its resume run one CLI process on both versions, and the
            //     resume answers in 2 to 4 ms.
            //   * The SDK now runs adaptive thinking for `MAX_THINKING_TOKENS=0`
            //     on a model that cannot turn thinking off; codeg never sets it.
            //
            // (xxx) **CLI 2.1.299 and 2.1.300.** What reaches codeg:
            //   * Transcripts record each main-loop API request (2.1.300):
            //     `api-request-shape` (the system prompt and tools, once per
            //     shape; 69 KB in the probe), `api-request-blob` (the messages
            //     the transcript does not already hold, the prompt as sent with
            //     its system reminders among them) and `api-request` (the
            //     parameters and a digest), and the reply's assistant records
            //     name theirs in `requestRef`. Title and compaction requests are
            //     not recorded (measured: 4 of the probe's 11 requests). Every
            //     codeg reader of a Claude transcript dispatches on the record
            //     `type`, so none of these is conversation, though a blob
            //     carries a user `message`; a parser test pins that such a
            //     transcript parses exactly as the same session without them.
            //   * A background sub-agent that ends its run while background work
            //     of its own still runs notifies `completed`, then notifies
            //     again once that work is done and the agent has finished
            //     (measured on both CLIs). The first notification's note says
            //     its result "may be interim", 2.1.300 words its summary "… is
            //     waiting on its own background work", and 2.1.300's note says
            //     an agent resumed with messages that reached it too late "will
            //     notify again". codeg took the first one for the end: the card
            //     read "Background task completed" over that summary, a
            //     "finished" notification went out, and the task left the count
            //     that holds off the idle sweeps (the adapter's async-task table
            //     still covers a background shell of the sub-agent, not a
            //     sub-agent of its own). `task_notification_is_interim` reads
            //     the note: the card reads as an interim result, nothing is
            //     announced, and the task stays counted until the final one.
            //   * A `/compact` writes the same records as on 2.1.296. Tool
            //     inputs and the `latest_per_family` catalog are unchanged (the
            //     one new input repair is the Claude Projects `project_write`
            //     tool's), so the model placeholders stand.
            //   * A steered message now keeps its documents and sends its images
            //     at reduced size, and `ScheduleWakeup` fires while a background
            //     task runs in an SDK session. codeg already sends both kinds of
            //     attachment with a steer and renders such wakeups from the
            //     transcript.
            //
            // 0.92.0 moves the ACP SDK 1.8.0 → 1.9.0 and keeps the Claude SDK
            // at 0.3.300, so the CLI is the same 2.1.300 binary. The published
            // package differs from 0.91.0's in exactly the files the tag diff
            // touches. The scenario harness, the same in both tags, is
            // byte-identical in all 40 scenarios with codeg's exact
            // `clientCapabilities` except for two additions: `initialize`
            // advertises `sessionCapabilities.systemPrompt`, and an MCP tool
            // call carries `_meta.jetbrains.air.mcp`. No scenario predicts a
            // prompt, so (yyy) was measured live against the local fake
            // Anthropic API (no model call), 0.91.0 and 0.92.0 side by side.
            //
            // (yyy) **Predicted follow-up prompt** (#1356). The adapter turns
            // the SDK's `promptSuggestions` on for every session and forwards
            // the prediction to an AIR client as `session_info_update._meta.
            // promptSuggestions = {suggestions: [{text}]}`, cleared with
            // `suggestions: []` when the next prompt arrives. Measured: 0.91.0
            // sends no prediction request, and 0.92.0 sends one after every
            // turn but the first, with the whole conversation, the main model,
            // its adaptive thinking and every tool, so that it reads the turn's
            // prompt cache. Claude Code predicts nothing before the
            // conversation holds two assistant messages, after an API error, in
            // plan mode, or at the usage limit, and does predict after a turn
            // the user stopped. The prediction is never written to the
            // transcript (both versions write the same records, line for line)
            // and `session/load` and `session/resume` do not replay it. It
            // lands 10 to 100 ms after the turn's response. A prompt sent before
            // it lands aborts the request, and the adapter drops the late
            // answer. A `session/close` with one in flight still answers in
            // 5 ms. codeg offers it as gray text in the empty composer, where
            // Tab fills it in (`AcpEvent::PromptSuggestion`). The sessions of
            // an automation run and of a chat-channel bot, which nobody types
            // into, ask for none (`_meta.claudeCode.options.promptSuggestions:
            // false`, see `claude_raw_sdk_session_meta`). A user who wants none
            // anywhere sets Claude Code's own `promptSuggestionEnabled: false`
            // or `CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=false` (each measured: no
            // request).
            //
            // (zzz) Nothing to change in codeg, each checked:
            //   * `_meta.jetbrains.air.mcp = {server, tool}` (#1359) names an MCP
            //     call's server and tool, split from `mcp__<server>__<tool>` the
            //     way Claude Code splits it. codeg reads the same name from
            //     `claudeCode.toolName`, which the history parsers keep as well,
            //     so a live card and its reloaded twin stay alike.
            //   * `sessionCapabilities.systemPrompt` (ACP SDK 1.9.0, #1366)
            //     accepts a client system prompt (`append` or `override`) on
            //     session requests. codeg sends none, and the schema crate skips
            //     the capability it does not know (pinned by a parse test of this
            //     version's `initialize`).
            //   * #1366 also ends a stopped turn `cancelled` when the cancel's
            //     abort kills the stream (it failed with the stream's error
            //     before), and a `session/close` that lands while a prompt
            //     starts ends that prompt `cancelled`. codeg ends a stopped turn
            //     itself (see (sss)), and closes a session only when a fork
            //     leaves it, which happens between turns.
            //   * #1357 (subagent edits in the file-change report) and #1364
            //     (resumed subagents restored after a restart, in the AIR
            //     native-subagent form) serve capabilities codeg does not
            //     declare (see `build_client_capabilities`). The rest of #1366
            //     changes the experimental ACP v2 surface.
            //
            // 0.93.0 keeps the Claude SDK at 0.3.300 and the ACP SDK at 1.9.0,
            // so the CLI is the same 2.1.300 binary, and `engines.node` stays
            // ">=22". The published package differs from 0.92.0's in exactly
            // the files the tag diff touches. The scenario harness, the same in
            // both tags, is byte-identical in all 40 scenarios with codeg's
            // exact `clientCapabilities`; its mocked SDK query cannot enable
            // Remote Control, so no scenario reaches the new command. A live
            // `initialize` differs from 0.92.0's in the version only, so the
            // 0.92.0 parse test in connection.rs covers it. (aaaa) was measured
            // live against the local fake Anthropic API (no model call), 0.92.0
            // and 0.93.0 side by side.
            //
            // (aaaa) **`/remote-control`** (#1197). The adapter offers a
            // `remote-control` command (hint `[session name | off]`) whenever
            // the SDK query can enable Remote Control, which 0.3.300's can. It
            // answers a prompt that is exactly `/remote-control`,
            // `/remote-control <name>` or `/remote-control off`, in one text
            // block, by itself and without a model turn: one
            // `agent_message_chunk`, then `end_turn` with no usage. On success
            // the chunk carries the session's claude.ai/code link. Measured:
            // 0.92.0 passed the text on to Claude Code, which answered
            // "/remote-control isn't available in this environment." and wrote
            // two `local_command` records, while 0.93.0 writes nothing to the
            // transcript, so the exchange is gone from a reloaded conversation.
            // Through a custom `ANTHROPIC_BASE_URL` (codeg's gateway providers)
            // Claude Code refuses ("Remote Control is only available when using
            // Claude via api.anthropic.com …") and the reply says so. While a
            // turn, or a cycle Claude Code started on its own, is running, the
            // prompt is rejected with -32600 "Remote Control can't be changed
            // while Claude is working. Try again when the turn ends.", which
            // codeg reports and survives like any rejected prompt
            // (`prompt_rejection_is_terminal`). The CLI also emits
            // `system/bridge_state` frames, but they reach the client only with
            // the next model turn (held back 10 s and more while idle), so they
            // cannot carry live state. What codeg does with it:
            //   * The reply and the response leave the adapter back to back,
            //     and the turn loop's select could take the response first: the
            //     turn ended `empty` (an error toast) and the reply landed on the
            //     idle loop, where a Claude chunk is dropped (a test of 40 such
            //     turns failed on its second). The select now takes queued
            //     updates first (`biased`), for every agent.
            //   * Remote Control lives in the CLI process, and the idle sweeps
            //     disconnect a connection that no open tab shows (the frontend
            //     after a minute idle, the backend after three without a
            //     touch), which ended it soon after the user closed the tab or
            //     the page. `remote_control_command` and `remote_control_reply`
            //     read the command and the adapter's reply into
            //     `AcpEvent::RemoteControl`; while it is on, both sweeps leave
            //     the connection alone (`manager::sweep_idle`), and a strip
            //     above the transcript keeps the link, a QR code for the phone
            //     and a way to turn it off.
            // Read from the CLI binary, not measurable without a claude.ai
            // account: a message sent from claude.ai/code or the app is queued
            // into Claude Code as a turn of its own, which codeg renders from
            // the transcript like the other cycles Claude Code starts
            // (`background_watch`), and a permission request goes to both
            // sides, an answer from the phone withdrawing codeg's card with
            // `$/cancel_request`.
            //
            // (bbbb) Nothing to change in codeg: #1368 holds a fork back from
            // `session/list` and `_session/list/subscribe` until its
            // `session/fork` response is out, and codeg sends neither. Its own
            // import is a scan the user starts, so no list of codeg's can show
            // a fork before the fork's response binds it.
            //
            // 0.94.0 moves the Claude SDK 0.3.300 → 0.3.303 (CLI 2.1.300 →
            // 2.1.303) and the ACP SDK 1.9.0 → 2.0.0, and keeps `engines.node`
            // at ">=22". Each tag's scenario harness (they differ only in the
            // SDK import paths) is byte-identical in all 40 scenarios with
            // codeg's exact `clientCapabilities`, and a live `initialize`
            // differs from 0.93.0's in the version only, so the 0.92.0 parse
            // test in connection.rs covers it. (cccc) was measured live against
            // the local fake Anthropic API (no model call), 0.93.0 and 0.94.0
            // side by side.
            //
            // (cccc) **Fork subagents.** CLI 2.1.302 offers
            // `subagent_type: "fork"` in every Agent SDK session, as the
            // terminal has since 2.1.232 (`CLAUDE_CODE_FORK_SUBAGENT=0` turns it
            // off); 0.93.0's CLI answered such a call "Agent type 'fork' not
            // found". A fork inherits the conversation and ignores the call's
            // `model` and `effort` (the tool's schema says so; measured: the
            // fork's requests name the parent's model). One the main thread
            // launches runs in the background (an `async_launched` result, then
            // a task notification, like any background agent) unless the call
            // passes `run_in_background: false`, which 2.1.303 honours with a
            // foreground result (`agentType: "fork"`); one a subagent launches
            // runs in the foreground (measured on 2.1.303, and on 0.93.0's
            // 2.1.300 with forks turned on). The fork's transcript opens with
            // what it inherited — a `fork-context-ref` record and a copy of the
            // launching record (the parent's `message.id` and usage), or a copy
            // of the launching subagent's whole history, original timestamps
            // included — then the `<fork-boilerplate>` directive. What codeg
            // does:
            //   * `parse_subagent_tool_calls` reads a fork from its directive on
            //     (`is_fork_directive_record`). Read whole, the parent's own
            //     `Agent` call showed in the fork's card with "Fork started —
            //     processing in background" as its result, the copied usage was
            //     counted again in the session's spend (11,000 input tokens for
            //     the 10,000 the probe's gateway served), and the clock started
            //     at the copied history. The token-usage facts are rebuilt once
            //     (`FACT_SCHEMA_VERSION` 6): the terminal has written such
            //     transcripts since 2.1.232.
            //   * A fork in the foreground: the adapter streams the copied
            //     directive as the fork's own output and reports its "Fork
            //     started" result as the launching call's, so the card completed
            //     when the fork began, and the real result then found the call
            //     settled and was never sent (#1384 fixes the same copy for the
            //     `session/load` replay only; the live frame is reported as
            //     agentclientprotocol/claude-agent-acp#1389). codeg drops that
            //     update (`claude_fork_inherited_result`: a call is never its own
            //     child) and completes the card from the raw SDK message that
            //     carries the real result (`take_claude_fork_results`), while
            //     the turn is live. Replayed from both recordings, the card now
            //     completes with the fork's report.
            //   * The Agent card shows neither `model` nor `effort` for a fork.
            //
            // (dddd) **`loadReplayEnd`** (#1361) stays undeclared. A client that
            // lists it in `_meta.jetbrains.air.capabilities` gets one more
            // `session_info_update` (`_meta.jetbrains.air.loadReplayEnd: true`)
            // after the whole `session/load` replay, before the response (the
            // harness with it declared differs by that update alone). codeg
            // opens a Claude session with `session/resume`, which replays
            // nothing, and loads only when the resume fails; the adapter starts
            // the CLI the same way for both, so they fail together. And codeg
            // drains a replay only once the load has answered, when the whole
            // replay has already arrived, so its 100 ms quiet window cannot cut
            // one short.
            //
            // (eeee) **ACP SDK 2.0.0 and the draft ACP v2** (#1386). The SDK's
            // default exports are now its stable v1 schema; the adapter imports
            // `@agentclientprotocol/sdk/unstable`, keeping every v1 method codeg
            // calls, and the v1 wire is unchanged (above). Its draft v2 surface
            // (since 0.85.1, #1217) still needs `CLAUDE_AGENT_ACP_EXPERIMENTAL_V2=1`
            // on the adapter AND a client that asks for protocol 2 in
            // `initialize`. Measured: without the variable a protocol-2 request
            // is answered in v1; with it the v2 answer drops `_meta.steering`
            // (the v2 surface does not serve `_session/steering` yet), which
            // codeg's live-feedback channel needs, and the session model changes
            // (no client file system or terminals, subagents as child
            // sessions). codeg sets neither; not adopted while the protocol is a
            // draft.
            //
            // (ffff) Nothing to change in codeg, each checked:
            //   * #1365 matches OpenRouter's model ids
            //     (`anthropic/claude-opus-5.5:batch[1m]`) in the gateway model
            //     listing, so the model selector behind OpenRouter is no longer
            //     empty. codeg shows the list the adapter sends.
            //   * #1372 finds a skill's SKILL.md by its declared `name`, so more
            //     skills carry a SKILL.md path. codeg reads only a Skill call's
            //     name and still does not mark skills in the slash menu (see
            //     (ccc)): built-in skills carry no path. (Marked from 0.99.1,
            //     see (uuuu).)
            //   * CLI 2.1.301–2.1.303 otherwise: a full disk's login error no
            //     longer says "Please run /login" (the adapter answers it as a
            //     plain error, not `auth_required`), an omitted permission mode
            //     starts in `default` on third-party providers (the adapter
            //     always names one), and switching to a model with a smaller
            //     context window summarizes first. Both CLIs write the same
            //     record types (2.1.300 with forks turned on); a fork's own
            //     transcript adds a `fork-context-ref` record, and 2.1.303 adds
            //     `finished` to its `.meta.json`, both of which codeg ignores.
            //
            // 0.97.0 (over 0.95.0 and 0.96.0) moves the Claude SDK 0.3.303 →
            // 0.3.310 (CLI 2.1.303 → 2.1.310) and the ACP SDK 2.0.0 → 2.0.2,
            // and keeps `engines.node` at ">=22". Its scenario harness is
            // byte-identical to 0.94.0's recording in all 40 scenarios with
            // codeg's exact `clientCapabilities`, but for one entry: the
            // `initialize` response lists `backgroundSubagents` among the
            // agent's AIR capabilities (see (iiii)). A live `initialize`
            // differs from 0.94.0's in that entry and the version only, and a
            // live `session/new` only adds the `ultracode` option (see (hhhh));
            // model rows and slash commands are unchanged. No harness scenario
            // reaches the paths this release changed, so (gggg)–(kkkk) were
            // measured live against the local fake Anthropic API (no model
            // call), 0.94.0 and 0.97.0 side by side.
            //
            // (gggg) **Autonomous turns as async tasks** (#1390, #1413). A turn
            // Claude Code starts on its own after the prompt ended (for the
            // notification of a finished background task, a ScheduleWakeup or a
            // cron fire) is announced to a client with `asyncTasks` as
            // `async_task_spawned {asyncTaskId: "autonomous-turn-<uuid>", name:
            // "Claude is working", taskType: "turn", showInTranscript: false,
            // canStop: true}`, with no tool call. Its description is the
            // notification's summary (measured: `Background command "…"
            // completed (exit code 0)`) or one of a few fixed sentences. It ends
            // with the turn's result (`completed` or `failed`), or when a prompt
            // is folded into the turn. `_session/async_task/stop` on it
            // interrupts the turn. Measured: `{stopped: true}`, the task
            // `stopped`, the turn's running Bash rejected, a "Task stopped by
            // user" notice, and the next prompt answered normally. While a
            // prompt waits to be folded in, it answers `{stopped: false}`.
            // 0.94.0 sent nothing for the same turn. codeg reads the channel
            // already (`air_async_task_delta`), so the turn gets a row in the
            // async-task strip, and a live row keeps the connection from the
            // idle sweeps (`has_live_async_task`), which is right while the
            // CLI works. The strip names the agent in the user's language and
            // words the fixed causes itself (`AUTONOMOUS_TURN_TASK_TYPE` and
            // `autonomousTurnCause` in `src/lib/async-tasks.ts`). The turn's
            // content still comes from the transcript (`background_watch`).
            //
            // (hhhh) **Ultracode** (#1438): an `ultracode` On/Off select
            // (`category: "model_config"`), which turns on dynamic workflows
            // for every task. It is a boolean only for a client that declares
            // `session.configOptions.boolean`, which codeg does not (see
            // `build_client_capabilities`). The adapter offers it while dynamic
            // workflows are enabled and the model supports `xhigh` effort.
            // Measured through the gateway: it is offered on all four model
            // rows, where Fast mode is offered on Opus only, and an effort
            // change leaves it on (the adapter now sends the toggle with every
            // effort change; before, an effort pick turned it off). The
            // composer shows it as a switch, as it does Fast mode, with no
            // change. A saved "on" replays at connect like any preference. On a
            // model that hides the option the adapter answers "Unknown config
            // option", which `apply_preferred_session_options` logs and skips,
            // as it already does for Fast mode.
            //
            // (iiii) **`backgroundSubagents`** (#1262) stays undeclared. With
            // it, a turn ends at its result while its background subagents
            // still run, and their updates, permission requests and the model's
            // follow-up go out after the prompt response, as a cycle Claude
            // Code runs on its own. Without it the adapter keeps the hold codeg
            // is built on (#864, #866): the turn stays open until the subagents
            // settle, their tool calls nest under the Agent card as they run,
            // and their permission requests come inside the turn. codeg draws a
            // Claude cycle outside a turn from the transcript only, so opting in
            // would trade that live card for one that fills in later.
            //
            // (jjjj) **Advisor results** (#1247). With the `advisorModel`
            // setting (or `--advisor`), the model can call the `advisor` server
            // tool, whose result comes back inside the response as an
            // `advisor_tool_result` block. 0.94.0 dropped the block: the call
            // ended `failed` ("Claude ended the turn without returning a result
            // for this tool.") and the prompt response carried a session
            // failure. 0.97.0 completes the call with the advice (measured with
            // a scripted advisor call). Claude Code writes the block as an
            // assistant record of its own, which codeg's history parser
            // dropped, so a reloaded session showed the call without a result.
            // `parsers::claude::advisor_tool_result` now reads it as the
            // adapter does, in the main transcript and in a subagent's.
            //
            // (kkkk) **Foreground forks** (#1431) fix the live frame of
            // agentclientprotocol/claude-agent-acp#1389, which codeg reported:
            // the fork's copied "Fork started" result is no longer reported as
            // the launching call's result, and the call completes with the
            // fork's report (measured: one completion, with the report). The fix
            // codeg carries for it (`claude_fork_inherited_result`, see (cccc))
            // never arms on 0.97.0, and stays for an older adapter. CLI 2.1.307
            // rewords the copied results ("Fork started — that fork is you." for
            // the fork's own call), while the `<fork-boilerplate>` directive
            // that `is_fork_directive_record` reads is unchanged.
            //
            // (llll) Nothing to change in codeg, each checked:
            //   * ACP v2 is served by default (#1400): the adapter connects
            //     through the SDK's protocol router and answers a client that
            //     asks for protocol 2 in v2 (`CLAUDE_AGENT_ACP_PROTOCOL` limits
            //     it to one version). codeg asks for 1 and gets v1; every live
            //     probe above went through that router.
            //   * #1371 forwards a message typed in another Remote Control
            //     client as a `user_message_chunk`, and starts reading the SDK
            //     stream right after `/remote-control`. codeg drops user chunks
            //     and draws a turn it did not prompt from the transcript, which
            //     has the message too (see (aaaa)).
            //   * #1406 asks for the session title as the prompt is sent, so
            //     the title arrives mid-turn. codeg holds Claude's wire title
            //     for the transcript's `ai-title` record anyway
            //     (`acp::session_title`), and the CLI writes that record within
            //     seconds.
            //   * #1185 settles a steer folded into a cycle Claude Code started,
            //     which left `session/prompt` pending. #1377 keeps a usage-limit
            //     failure that arrives after a compaction in the same turn.
            //     #1286 appends the model value to duplicate model labels, which
            //     only an `availableModels` allowlist of aliases produces. #1392
            //     fixes the auth-status probe of a session with
            //     `options.settings`, as codeg's model-picker rows send; codeg
            //     does not read `_auth/status_update`.
            //   * #1399, #1405, #1417, #1423, #1424 and #1432–#1434 serve the
            //     session index and native subagent sessions, which codeg does
            //     not declare (see `build_client_capabilities`). Measured with a
            //     foreground subagent: the same frames as 0.94.0, and no
            //     `config_option_update`.
            //   * CLI 2.1.304–2.1.310 otherwise: transcripts add a
            //     `deferred_tools_delta` attachment (tool search is on by
            //     default behind a custom `ANTHROPIC_BASE_URL`, so the model may
            //     call `ToolSearch` before using a deferred tool) and a
            //     `sandboxed` key on tool-result records, both of which codeg
            //     ignores. Per the changelog, subagent transcripts now record
            //     real usage for streamed responses, and the Monitor tool is
            //     offered on more providers.
            //
            // 0.98.0 keeps every dependency of 0.97.0 (Claude SDK 0.3.310, so
            // CLI 2.1.310; ACP SDK 2.0.2; `engines.node` ">=22"), so only the
            // adapter moves. Its scenario harness, run on the 0.98.0 sources
            // with codeg's exact `clientCapabilities`, is byte-identical to
            // 0.97.0's recording in 39 of the 40 scenarios; the
            // `network-permission` one adds the update (nnnn) describes. A
            // live `initialize` and `session/new` differ from 0.97.0's in the
            // version only. No harness scenario runs a Monitor, so (mmmm) was
            // measured live against the local fake Anthropic API (no model
            // call), 0.97.0 and 0.98.0 side by side, and both through
            // codeg-server in a browser.
            //
            // (mmmm) **Monitor tasks are published again, as monitors**
            // (#1452), undoing what (eee) recorded. The task of a `Monitor`
            // call (the SDK reports it as `local_bash`) and a `local_monitor`
            // task arrive as `async_task_spawned {taskType: "monitor",
            // showInTranscript: false, canStop: false, toolCallId: <the Monitor
            // call>}`, named by the call's `description`, and end `completed`
            // when the script exits (a second update adds the output file).
            // Measured: 0.97.0 sends nothing for the same monitor; on both, each
            // event starts an autonomous turn, a `turn` task of its own (see
            // (gggg)). The strip shows the monitor's row with no Stop, as
            // `can_stop` says, and `_session/async_task/stop` on it answers
            // `{stopped: false}` (stopping it would only end the agent's wait;
            // the agent's own TaskStop still ends it). A live monitor now also
            // holds its connection off the idle sweeps (`has_live_async_task`),
            // as a background shell does. Before, nothing did: its result
            // (`toolUseResult {taskId, timeoutMs, persistent}`) has no
            // `backgroundTaskId` for the transcript watcher to count, so a quiet
            // monitor died with a connection whose tab was closed. The Monitor
            // call itself was drawn as a shell command while it ran (its
            // `command` input won the input-shape rule) and as a generic tool
            // after a reload; the activity timeline now draws it as a monitor on
            // both paths (`META_NAMED_TOOLS` and the `monitor` step kind in
            // `src/lib/activity`), by the task id its result names.
            //
            // (nnnn) **A SandboxNetworkAccess call settles** (#1448). With
            // `sandbox.enabled`, Claude Code asks before a sandboxed command
            // reaches a new host: the adapter announces a `tool_call`
            // `SandboxNetworkAccess {host}` under a synthetic id, then asks with
            // a bare request (`{toolCallId, title: <host>, rawInput: {host}}`).
            // 0.97.0 left that call pending for good; 0.98.0 settles it as soon
            // as the request is answered, `completed` when allowed and `failed`
            // when denied (measured both ways, a curl through the sandbox
            // proxy). codeg's live approval record draws the denied one as
            // declined. The transcript never records the call, so a reload
            // drops the row, while the Bash result keeps a denial in its
            // `<sandbox_violations>` block. The row and the permission card now
            // name it as a network request for the host; the card used to dump
            // the request as JSON (it reads the tool from the live call,
            // `mergePermissionToolCallWithLiveInfo`).
            //
            // (oooo) Nothing to change in codeg, each checked:
            //   * #1408 adds `_session/batch_get` and the `sessionBatchGet`
            //     capability for a client that declares `sessionIndex`, which
            //     codeg does not (see (lll) and `build_client_capabilities`).
            //   * #1447 leaves the status out of a permission subject for a
            //     client that is not AIR and speaks ACP v2. codeg is an AIR
            //     client on v1, whose branch is unchanged.
            //
            // 0.99.0 moves both SDKs: the Claude Agent SDK to 0.3.312 (CLI
            // 2.1.310 → 2.1.312) and the ACP SDK to 2.1.0 (schema v1.27.0),
            // whose new peer dependency `@modelcontextprotocol/server` is
            // optional, so npm does not install it. `engines.node` stays
            // ">=22". The scenario harness, run on the 0.99.0 sources with
            // codeg's exact `clientCapabilities`, is byte-identical to
            // 0.98.0's recording in all 40 scenarios, and a live `initialize`
            // and `session/new` differ in the version only. What changed for
            // codeg is on paths no harness scenario runs, measured live
            // against the local fake Anthropic API (no model call), 0.98.0
            // and 0.99.0 side by side:
            //
            // (pppp) **Embedded blob resources reach Claude** (#1460). A blob
            // resource used to be dropped from the prompt whole. Now an image
            // (PNG, JPEG, GIF, WebP) becomes an image block and a PDF a
            // document block, each right after the link `formatUriAsLink`
            // writes for the resource, and a text type is decoded and sent
            // like a text resource. Any other type (zip, docx) is still
            // dropped on v1. codeg sends a blob for a file pasted with no path
            // on disk, so a pasted PDF now reaches the model; 0.98.0 sent the
            // typed text alone (measured on the request both times). Two codeg
            // readers followed the old shape:
            //   * the transcript watcher's prompt fingerprint
            //     (`background_watch::first_transcript_texts`) assumed a blob
            //     writes no text. A PDF sent with nothing typed, whose record
            //     now opens with its `clipboard://` link, read as a turn codeg
            //     did not send, and the overlay drew it a second time. The
            //     ledger now keeps both readings of such a prompt.
            //   * the history parser dropped the document block and kept the
            //     link as prose. It now reads the link as the attachment the
            //     live turn shows (`parsers::claude::user_content_blocks`).
            //
            // (qqqq) **Thinking summaries on request** (#1081).
            // `CLAUDE_CODE_THINKING_DISPLAY` (`summarized` or `omitted`) in
            // the ADAPTER's environment becomes the session's
            // `thinking.display` (no effect with thinking turned off, and a
            // title request carries no `thinking` at all). Claude Code asks
            // for `display: "updates"` by default (measured on 2.1.310 and
            // 2.1.312 for Opus 5.5, Fable 5.1, Sonnet 5.5, Haiku 5.5, Opus 5,
            // Sonnet 5 and a custom model id through a gateway), so a thinking
            // block carries only the notes Claude writes between tool calls.
            // Set to `summarized`, 0.99.0 asks for `summarized`, which adds
            // summaries of the reasoning; display decides what comes back, not
            // what is billed. 0.98.0 ignores the variable. The settings.json
            // `env` reaches only the CLI process, so the Claude Code settings
            // write it into the agent's `env_json` (the thinking-summaries
            // switch under its environment variables), and switching it off
            // removes it. settings.json `showThinkingSummaries: true` is no
            // substitute under the SDK: it drops `display` from the request,
            // and the API's default for these models is `omitted`.
            //
            // (rrrr) **An MCP server that fails to start is reported** (#1464)
            // as a warning notice, `MCP server "<name>" failed to start` with
            // "Its tools are unavailable in this session. Run /mcp for the
            // error.", once per server per session. Only the servers
            // `session/new` passed count (codeg-mcp among them), not the ones
            // in Claude Code's own settings. It arrives within the first
            // prompt's turn, when the CLI reports its MCP state, and codeg
            // shows it as a toast like any notice. `/mcp` works over ACP and
            // names the server and its error. A server that needs OAuth gets
            // an info notice instead, since codeg offers Claude no URL
            // elicitation.
            //
            // (ssss) **ACP error codes** (#1458). An unknown session answers
            // -32002 with `data.sessionId`, where 0.98.0 answered -32603 with
            // "Session not found" in `data.details` (and a `session/load` miss
            // carried `data.uri`). An invalid config option, value or mode
            // answers -32602 "Invalid params: …" instead of -32603. codeg's
            // prompt and load ladders read the code first, so both versions
            // land the same (`claude_session_not_found_reads_the_same_before_and_after_0_99_0`).
            //
            // (tttt) Nothing to change in codeg, each checked:
            //   * #1467 reports EnterPlanMode with the `switch_mode` kind
            //     (`other` before). Its title, `_meta.claudeCode.toolName` and
            //     input are unchanged and it asks no permission, so it still
            //     draws as the plan-mode row.
            //   * #1466 denies a background subagent's permission request
            //     that the client answers `cancelled`, as codeg answers every
            //     pending request on Stop. The subagent now reads a refusal
            //     instead of "Tool permission request failed", which it could
            //     retry.
            //   * #1465 answers an MCP elicitation the client cannot show with
            //     `cancel` rather than `decline`. codeg offers Claude no
            //     elicitation, so that is every one.
            //   * #1463 lists a current model the picker lacks among the model
            //     values. With a custom `ANTHROPIC_MODEL` the CLI already
            //     listed it (both versions, measured); the other cases, a
            //     resume onto a model an allowlist excludes and a refusal
            //     fallback, only add a row.
            //   * SDK 0.3.312 records unanswered AskUserQuestion questions in
            //     `annotations`, on the elicitation path codeg does not take.
            //   * #1459, #1461, #1462 and the `type: "command"` tag on
            //     commands are v2 only; codeg asks for protocol 1.
            //   * CLI 2.1.311 and 2.1.312: a Bash call that outlives its
            //     `timeout` was already moved to the background as a shell
            //     task, and 2.1.312 puts the output so far before the "did not
            //     complete within its Ns timeout" sentence, which codeg finds
            //     anywhere in the result. Model ids drop a `[1m]` suffix that
            //     has no effect, which `heal_retired_context_lane_pick`
            //     already maps. A failed title request is retried once.
            //
            // 0.99.1 changes the adapter only: the Claude Agent SDK stays
            // 0.3.312 (CLI 2.1.312), the ACP SDK 2.1.0 and `engines.node`
            // ">=22", and the published `dist` differs from 0.99.0's in the
            // five changes below and nothing else. The scenario harness, run
            // on the 0.99.1 sources with codeg's exact `clientCapabilities`,
            // is byte-identical to 0.99.0's recording in all 40 scenarios (its
            // mocked query lists no command and no skill). Measured live
            // against the local fake Anthropic API (no model call), 0.99.0 and
            // 0.99.1 side by side:
            //
            // (uuuu) **Every Claude skill is marked as one** (#1473). An AIR
            // command's `_meta.jetbrains.air` carries `kind: "skill"`, with
            // `skillPath`, for a skill. 0.99.0 marked only a skill whose
            // SKILL.md it found under the cwd or the home directory (codeg's
            // own skills, linked into `~/.claude/skills`, among them), which
            // is why (ccc) left the slash menu unmarked. 0.99.1 also reads
            // Claude Code's skill list (`getContextUsage()`) on the session's
            // first `system/init` and on every `commands_changed`, and sends
            // the list again with every skill marked: a plugin or nested skill
            // with its path, one bundled with the CLI (`simplify`, `loop`,
            // `init`, …, 12 in 2.1.312) with the kind alone; built-in commands,
            // MCP prompts and `.claude/commands` files stay unmarked.
            // Measured: the list `session/new` sends marks the user and the
            // project skill only (both versions); about 0.9 s after the first
            // prompt 0.99.1 sends it again with all 15 skills marked, and a
            // skill under `sub/.claude/skills` joins, marked, once a file in
            // `sub/` is read. codeg now reads the mark
            // (`connection::air_command_skill`), the reducer takes a list that
            // changed in its marks only, and the `/` menus draw a skill with
            // the icon a disk skill has. They do so only for a list holding a
            // skill without a path (`skillMarkedCommands`), which only that
            // read produces: the list before the first prompt, and the
            // agent-options probe that never prompts, keep every row as it
            // was, so no menu shows some skills marked and others not.
            //
            //   The read costs requests codeg cannot turn off.
            //   `getContextUsage()` defaults to `detail: "full"`, which counts
            //   each context category with the token-count API. Measured: 26
            //   `count_tokens` requests (about 85 KB) at a session's first
            //   prompt where 0.99.0 sends none, and 1 at a later
            //   `commands_changed`. They are free on the first-party API and
            //   run beside the turn, not before it. A gateway that rejects
            //   `count_tokens` (404 measured) still gets every mark; the CLI
            //   then sends the uncounted ones again at each read (28).
            //
            // (vvvv) **A fork may name another working directory** (#1483).
            // The fork no longer looks the source session up only under the
            // request's `cwd` (the SDK's `dir`). codeg forks with the
            // connection's own cwd, which forked on both versions (measured);
            // with another cwd 0.99.0 answered -32603 and 0.99.1 forks. So a
            // session whose transcript lives under another project directory
            // than the cwd codeg opened it with now forks instead of failing.
            //
            // (wwww) **More sign-in failures are `auth_required`** (#1481).
            // The adapter matched "Please run /login" in a failed result; it
            // now matches "run /login" in any case, and on replay leaves out
            // the usage-limit banners that mention `/login`. In CLI 2.1.312
            // that adds "Login expired · Run /login to sign in again, or
            // re-authenticate your Anthropic profile" (an expired Anthropic
            // profile login) and the organization-disabled-API-key messages
            // ("… run /login to sign in with your claude.ai account"), which
            // 0.99.0 settled as an ordinary failure without the Login action.
            // codeg consumes the kind as it is (see (e)): the access strip with
            // its Login button, and the `authRequired` rejection kept to the
            // turn. The history parser reads the CLI's error record by
            // `isApiErrorMessage`, not by its wording, so history is unchanged.
            // No 2.1.312 usage-limit text says "run /login"; they say
            // "· /login to switch …".
            //
            // (xxxx) Nothing to change in codeg, each checked:
            //   * #1469 gives an approved plan the id `plan-mode:<tool call
            //     id>` for an AIR client, but sends `plan_update` only to a
            //     client with plan operations, and codeg declares no `plan`
            //     (see `build_client_capabilities`): both ExitPlanMode
            //     scenarios are byte-identical.
            //   * #1479 titles a native subagent by its task, in the RFD form
            //     a client gets only when it declares `subagents` and is not
            //     AIR; codeg is AIR and declares none.
            //
            // 0.100.0 moves the Claude Agent SDK to 0.3.316 (Claude Code
            // 2.1.312 → 2.1.316) and the ACP SDK to 2.4.0; `engines.node` stays
            // ">=22", and the CLI's model catalog is unchanged (the same 22
            // ids, the same latest model of each family). The scenario harness,
            // run on the 0.100.0 sources with codeg's exact
            // `clientCapabilities`, is byte-identical to 0.99.1's recording in
            // all 40 scenarios, `initialize` and `session/new` included. Most of
            // the release is for ACP v2 (background work lists, `cancelled` and
            // `paused` tool calls, v2 elicitation values, native Windows paths
            // in v2 patches), and codeg asks for protocol 1. Measured live
            // against the local fake Anthropic API (no model call), 0.99.1 and
            // 0.100.0 side by side:
            //
            // (yyyy) **Claude Code says why it did not start** (#1508). The
            // adapter starts the CLI with `CLAUDE_CODE_STARTUP_FAILURE_RESULTS=1`
            // and answers a request that starts it (session/new, load, resume,
            // fork) and that the CLI refused with the CLI's own sentence as the
            // message and `data.startupFailureReason`: `authRequired` for the
            // three reasons a new sign-in fixes, `invalidParams` for
            // `cwd_unavailable`, `internalError` for the other 16. 0.99.1
            // answered -32603 with "Claude Code process exited with code 1.
            // stderr: …" in `data.details` (both measured with an `HTTPS_PROXY`
            // that is no URL, and with a session a live background job holds).
            // Three readers followed the old shape:
            //   * the load ladder's `SESSION_GONE_MARKERS` read "process exited"
            //     as an unavailable session, which kept the conversation; the
            //     new text names no marker, so a reopen fell through to
            //     `session/new` and bound the conversation to an empty session.
            //     `classify_session_load_error` now reads the reason: a session
            //     a background job holds (`session_held_by_background`, "That
            //     session is running in the background. Run `claude agents` …")
            //     is busy, and one bound to a worktree Claude Code could not
            //     verify or will not enter (`worktree_*`) is unavailable.
            //   * any other reason is the machine's (a proxy setting, managed
            //     settings or an organization policy, the CLI's version, the
            //     temp directory, a required sandbox), and refuses a
            //     `session/new` the same way. A reopen now ends there with the
            //     CLI's sentence (`claude_refused_to_start`), as it does for a pi
            //     too old for pi-acp, instead of announcing a fresh start that
            //     fails.
            //   * error texts leave the reason's JSON out (`agent_error_text`);
            //     `Display` appends it after the CLI's advice.
            //   The sign-in reasons (`gateway_signin_required`,
            //   `org_pin_mismatch`, `org_config_refused`) keep codeg's handling
            //   of `authRequired` on each path.
            //
            // (zzzz) **An MCP prompt is recorded under Claude Code's name**.
            // The `/` menu offers an MCP prompt as `mcp:<server>:<prompt>`; the
            // adapter rewrites `/mcp:…` to `/<server>:<prompt> (MCP)`, and
            // Claude Code records the command as `/mcp__<server>__<prompt>`
            // with its arguments (measured with a probe server on both
            // versions). The transcript watcher's ledger held only the text as
            // sent, so the command record read as a turn codeg did not send,
            // and the overlay drew it again under the live copy. #1495 widens
            // the rewrite to arguments that span lines (0.99.1 left those as
            // typed, measured) and narrows it to the first text block. The
            // ledger now also holds the recorded form
            // (`background_watch::claude_mcp_prompt_transcript_text`), matched
            // only against a command record.
            //
            // (aaaaa) **Clearing the context on plan approval resets the usage**
            // (#1484). After "Yes, clear context (N% used) and …" the adapter
            // sends `usage_update {used: 0}`, with no `_meta`, after the mode
            // and config updates; 0.99.1 sent nothing until the fresh context's
            // first response. codeg keeps its guard against a zero reading (the
            // reducer keeps the last non-zero one, and the composer reads 0 as
            // no reading): a gateway that reports usage only at the end of a
            // response makes the adapter send `used: 0` with the model at the
            // start of every response (measured with `message_start` usage
            // zeroed), which the guard keeps from flashing the ring to 0%. So
            // the ring keeps the old context's reading until the fresh
            // context's first response, as with 0.99.1.
            //
            // (bbbbb) Nothing to change in codeg, each checked:
            //   * #1495 rejects with -32602 a v1 prompt holding `audio` or an
            //     unknown block, a config value whose type does not match the
            //     option, a relative `cwd` or `additionalDirectories` entry, an
            //     unknown `authenticate` method and a relative `session/list`
            //     cwd. codeg sends text, image, resource and resource-link
            //     blocks, encodes a value by the option's advertised kind (and
            //     declares no boolean options, so Fast mode and ultracode stay
            //     "on"/"off" selects), sends absolute paths, sends Claude no
            //     `authenticate` (only TRAE's handshake and Antigravity's login
            //     flow use it) and sends no `session/list`. The command list
            //     drops names holding whitespace and repeated names, and a fork
            //     of an unknown session answers -32002.
            //   * #1494: a prompt sent after `session/cancel` runs after it
            //     instead of being cancelled, and `session/close` withdraws open
            //     permission requests first. codeg sends one prompt at a time (a
            //     steer goes to `_session/steering`, which a cancel still
            //     abandons) and closes a withdrawn request's card.
            //   * #1496 (a subagent's working directory), #1510 and #1511
            //     (background work) and #1493 (v2 elicitation values) are for
            //     the subagents RFD form and v2, neither of which codeg takes.
            //     #1474 restores a session's choices when `providers/*` restarts
            //     its query, and codeg sends no `providers/*`. #1482 retries a
            //     SKILL.md it could not read instead of caching the miss.
            //   * A working directory codeg cannot read still fails as a native
            //     binary "that exists but failed to launch" (both versions).
            //   * CLI 2.1.314 and 2.1.316: idle compaction, on by default, runs
            //     only for interactive sessions and the IDE, desktop and remote
            //     entrypoints, not the SDK's `sdk-ts`. The Bash edit diff, which
            //     codeg does not read, is off by default outside auto and bypass
            //     modes. The measured turns write no `total_tokens_reminder`
            //     attachment, which the history parser never read. A session
            //     opened with a skill or a prompt command now gets a generated
            //     title, which reaches codeg as the `ai-title` record it reads.
            //     New settings reach Claude Code through the agent's environment
            //     or settings.json as they are: `CLAUDE_CODE_SUBAGENT_EFFORT`,
            //     `CLAUDE_CODE_DISABLE_ULTRATHINK` and
            //     `permissions.blockWritesOutsideWorkingDirectories`.
            //
            // 0.101.0 moves the Claude Agent SDK to 0.3.318 (Claude Code
            // 2.1.316 → 2.1.318); the ACP SDK stays 2.4.0, `engines.node` stays
            // ">=22", and the CLI's model catalog is unchanged (the same 22 ids,
            // the same latest model of each family). The scenario harness, run
            // on the 0.101.0 sources with codeg's exact `clientCapabilities`,
            // differs from 0.100.0's recording in one value in all 40 scenarios:
            // the mode `session/new` reports (see (ccccc)). Measured live
            // against the local fake Anthropic API, 0.100.0 and 0.101.0 side by
            // side:
            //
            // (ccccc) **A new session starts in Auto** (#1533). With no
            // `permissions.defaultMode` a session starts in `auto`, where 0.100.0
            // started in `default` (Manual), as interactive Claude Code has since
            // 2.1.283. A model the CLI marks as unable to run Auto starts in
            // Manual. `disableAutoMode: "disable"` (top level or under
            // `permissions`) now takes `auto` off the mode list, and a session
            // resumed in `auto` then starts in `default` (#1520). Measured
            // through a gateway (`ANTHROPIC_BASE_URL`), Auto is the start mode
            // with `opus`, `sonnet`, `haiku` and an id the CLI does not know
            // (`glm-4.6`) alike, and in it:
            //   * a write in the working directory (`touch`, `echo > file`) runs
            //     without a permission request, where Manual asked;
            //   * a command Claude Code reviews goes to its classifier, which asks
            //     the gateway (`claude-sonnet-5`, then `claude-opus-5-5` in the
            //     measured session) and, with no usable answer, refuses the call
            //     itself ("Permission denied: Classifier unavailable",
            //     `nonExecutionKind: "automode-unavailable"`), so it never
            //     reaches codeg's permission card;
            //   * a session shows one warning notice that the gateway is not
            //     eligible for free classifier requests.
            // codeg keeps the upstream start mode, as it kept codex-acp's
            // `auto_review` default: the composer's mode picker shows it, a pick
            // saved there is replayed on every connect
            // (`apply_preferred_session_options`), a saved `auto` that
            // `disableAutoMode` withdrew is skipped (`session_modes_reject_id`),
            // and the selector cache lives in memory only, so no draft shows a
            // mode from the previous pin. A `codeg-cli` run's `--permissions`
            // answers only what the agent asks, which in Auto is less of the run:
            // docs/cli.md says so and points to `--mode default`.
            //
            // (ddddd) **An idle session compacts itself** (#1522). 54 minutes
            // after a main-thread response whose cache write was 1h, a session of
            // at least 200k context tokens with nothing running or waiting gets a
            // `/compact` the adapter sends itself
            // (`CLAUDE_AGENT_ACP_IDLE_COMPACT_DELAY_MS` changes the wait;
            // `idleCompaction: false`, `autoCompactEnabled: false`,
            // `DISABLE_COMPACT` and `DISABLE_AUTO_COMPACT` turn it off). No prompt
            // is open: the client gets the `compaction_update` frames (the last
            // with `trigger: "idle"`), a `usage_update` with the summary's size,
            // and no async task. The transcript records it field by field like a
            // `/compact` codeg sends: the boundary, the summary, the caveat, the
            // command's echo and its output. Measured on a real server before
            // this change: the composer files a tool call that arrives outside a
            // turn away (`outOfTurnToolCalls`) instead of drawing it; the
            // transcript watcher opened its episode at the echo, past the
            // boundary, so the overlay drew nothing either; only the context ring
            // dropped, and reopening the conversation showed the `/compact` and
            // its divider. The watcher now holds a boundary read in foreground
            // mode until the echo says whose it is
            // (`background_watch::WatchState::held_compaction`): an echo the
            // ledger does not hold opens an episode handed the boundary and the
            // summary first, so the overlay draws what history draws. The
            // compaction card translates `idle`, which a prompt sent while the
            // compaction runs can still show live.
            //
            // (eeeee) **A config file that is not JSON stops every start**.
            // Claude Code 2.1.318 refuses a start without a terminal with
            // `startupFailureReason: "config_file_invalid"` and leaves the file
            // as it is, the fix in its message ("Fix the JSON in …, or move the
            // file aside to start with default settings"); 2.1.316 backed the
            // file up and replaced it with defaults (both measured with a cut-off
            // `.claude.json`). codeg reads the reason as a machine's (see
            // (yyyy)): a new session ends with the CLI's sentence, and a reopen
            // does not fall back to `session/new`. The other new reason,
            // `initialize_not_first`, needs a wrapper between the adapter and the
            // CLI, and codeg starts none.
            //
            // (fffff) Nothing to change in codeg, each checked:
            //   * #1524 ships single-file executables on the release page (185 to
            //     217 MB a platform, the CLI next to the adapter). The ACP registry
            //     still lists npx only, and codeg keeps installing the npm
            //     package. `agentCommand`, the command terminal auth runs, serves
            //     those executables; codeg declares no terminal auth.
            //   * #1512 streams a background command's output only to a client
            //     that is not AIR; codeg is AIR.
            //   * The SDK adds `session_writes_lost` (a full disk or quota lost
            //     transcript lines), which the adapter logs to stderr, and
            //     `credential_expires_at` on results, which it does not read.
            //   * Per its changelog, CLI 2.1.317 checks before a web or shell call
            //     sends the account's e-mail address and no longer answers a Read
            //     of an unchanged file with a stub (codeg never read the stub),
            //     and 2.1.318 stops rewriting `~/.claude.json` on every SDK run.
            //     A TaskCreate plan entry now takes the subject and description
            //     Claude Code saved.
            //
            // 0.102.0 (after 0.101.1) moves the Claude Agent SDK to 0.3.321
            // (Claude Code 2.1.318 → 2.1.321) and the ACP SDK to 2.5.0;
            // `engines.node` stays ">=22". Measured live against the local fake
            // Anthropic API with codeg's exact `clientCapabilities`, 0.101.0 and
            // 0.102.0 side by side:
            //
            // (ggggg) **Fable 5.2 is the `fable` model**. The CLI's catalog adds
            // `claude-fable-5-2` and `claude-mythos-5-2` (both native 1M, so
            // `parsers::infer_context_window_max_tokens` already gives them 1M),
            // and `latest_per_family.fable` moves from 5.1 to 5.2; Opus, Sonnet
            // and Haiku stay 5.5. Through a gateway the `fable` row keeps its
            // value and now reads `Fable 5.2 · … · $8/$40 per Mtok`, so a saved
            // `fable` follows it, and no Fable 5.1 row is listed: a saved
            // `claude-fable-5-1` moves on to `fable`, as the CLI moves its own
            // saved Fable 5.1 picks (`heal_superseded_model_pick` in
            // `connection.rs`), where it used to be skipped onto Opus. A resumed or
            // loaded Fable session now lists the row as `fable` too (#1548);
            // 0.101.0 listed `claude-fable-5-1` there and no `fable` row, so a
            // saved `fable` was refused on every reopen of a Fable session. The
            // settings placeholders and the bundled models.dev snapshot name
            // Fable 5.2.
            //
            // (hhhhh) **History parses the summary framing of CLI 2.1.293 and
            // later.** Not an adapter change, found while checking #1536: from
            // 2.1.312 a persisted compaction summary has a `<system-reminder>`
            // block before its `Summary:` line, and from 2.1.293 it ends with a
            // line about the messages kept after it. Both stayed in a reopened
            // divider's summary; `parsers::claude::continuation_summary_text` now
            // takes them off (268 summaries on the measuring machine come out
            // clean). The adapter's `session/load` replay reads the new framing
            // too (#1536).
            //
            // (iiiii) Nothing to change in codeg, each checked:
            //   * #1556, #1552 and #1550 are ACP v2 work; codeg speaks v1.
            //   * #1554 sends the checklist as a plan operation only to a client
            //     that declares `plan`, which codeg does not. A `/clear` still
            //     sends the same empty legacy `plan` it sent on 0.101.0, with or
            //     without a checklist before it.
            //   * #1540 announces a subagent's background Bash as an AIR async
            //     task where Claude Code sends no `tool_use_result`. With the fake
            //     API (which sends one) both pins send the same frames, which
            //     codeg already shows. #1455 only moves the end of an autonomous
            //     turn's async task past owed idles.
            //   * #1534 relays an early rate limit in `_meta["_claude/rateLimit"]`
            //     of the turn's first `usage_update`, which codeg does not read.
            //   * #1376 reports a setup-token login as `Claude subscription ·
            //     OAuth token`; a gateway session with `ANTHROPIC_AUTH_TOKEN`
            //     now reports the same where 0.101.0 said `Not logged in`. codeg
            //     only logs `_auth/status_update` (`handle_auth_status_update`).
            //   * #1362 changes transcript notices for a client without
            //     `session.notices`; codeg declares it.
            //   * Per its changelog, CLI 2.1.321 groups older models under "More
            //     models" in its own `/model` picker; the ACP model rows are the
            //     same four through a gateway.
            //
            // 0.103.0, 0.104.0 and 0.104.1 (after 0.102.0, all on 2026-11-10)
            // move the Claude Agent SDK to 0.3.322 (Claude Code 2.1.321 →
            // 2.1.322); the ACP SDK stays 2.5.0 and `engines.node` stays ">=22".
            // Measured live against the local fake Anthropic API with codeg's
            // exact `clientCapabilities`, 0.102.0 and 0.104.1 side by side: a new
            // session and its model rows, a Fable pick resumed and loaded, an
            // approved Bash, a plan-mode session resumed and loaded, a checklist
            // then `/clear`, a subagent's background Bash, an idle turn, and a
            // config file that is not JSON. Every frame and transcript record
            // codeg reads is the same apart from ids, paths and timing; the
            // `initialize` answer differs only by `auth.status` (see (kkkkk)).
            //
            // (jjjjj) **A v1 client still gets the v1 agent.** 0.103.0's breaking
            // change (#1560) serves ACP v2 from an agent of its own and removes
            // the bridge that ran v2 on top of the v1 agent. The router still
            // hands an `initialize` with `protocolVersion: 1` to the v1 agent
            // (`CLAUDE_AGENT_ACP_PROTOCOL` unset means `auto`), which moved to
            // `src/v1` with its mapping split into shared modules (#1561, #1562);
            // the measurements above are what show that move kept codeg's frames.
            // The other breaking change (#1566) closes deep imports of `dist/`;
            // codeg runs the `claude-agent-acp` bin and imports nothing.
            //
            // (kkkkk) Nothing to change in codeg, each checked:
            //   * #1570 implements the ACP auth status RFD next to
            //     `_auth/status_update`: `initialize` adds
            //     `agentCapabilities.auth.status: {}`, which the schema crate's
            //     `AgentAuthCapabilities` ignores. When the identity changes, an
            //     `auth/status_update` follows the `_auth/status_update` (each push
            //     is deduplicated on its own payload, so a change only the legacy
            //     payload carries sends the legacy one alone):
            //     `{"state": "authenticated", "accounts": [{"label", "active",
            //     "_meta": {"claudeCode": {"kind", "detail"}}}]}`, or
            //     `{"state": "unauthenticated"}` logged out. codeg claims no
            //     handler for it: the runtime drops an unclaimed notification at
            //     debug level, the legacy push it already logs
            //     (`handle_auth_status_update`) carries the same identity, and
            //     codeg sends no `auth/status` request.
            //   * #1573 puts the detail into that RFD account's label (`Claude
            //     subscription (OAuth token)`), and #1574 labels a `max_20x` plan
            //     `Claude Ultra`. The legacy payload keeps `label` and `detail`
            //     apart, and codeg shows neither.
            //   * #1572 also offers `console-login` on a remote host
            //     (`SSH_CONNECTION`, `SSH_CLIENT`, `SSH_TTY`, `NO_BROWSER`,
            //     `CLAUDE_CODE_REMOTE`). Terminal methods go only to a client that
            //     declares terminal auth, and codeg declares `auth.terminal:
            //     false`: logged out with `SSH_CONNECTION` set, both pins list no
            //     auth methods and refuse the prompt with `Authentication
            //     required`, as before.
            //   * #1558 gives a subagent's TodoWrite a plan id of its own only for
            //     a v1 client that declares `plan` without native subagent
            //     sessions. codeg declares neither `plan` nor `subagents` nor AIR
            //     `nativeSubagentSessions`, so it holds one plan and a subagent's
            //     checklist still replaces it, as before.
            //   * Per its changelog, CLI 2.1.322 only adds fast mode on Vertex;
            //     codeg shows the adapter's `fast` option as the adapter offers it.
            //
            // 0.105.0 and 0.106.0 (after 0.104.1, both on 2026-11-10) keep the
            // Claude Agent SDK at 0.3.322 (Claude Code 2.1.322) and move the ACP
            // SDK to 2.6.0 (schema 1.31.0); `engines.node` stays ">=22". Measured
            // live as for 0.104.1, 0.104.1 and 0.106.0 side by side, plus
            // codeg's `modelPicker` rows in `--settings` (alone, with an
            // `availableModels` list in the user's settings, and with
            // `availableModels` and `modelOverrides` inline) and a session
            // compacted twice, then loaded and resumed in a new process. Every
            // frame and transcript record codeg reads is the same apart from ids,
            // paths and timing, except as (lllll), (mmmmm) and (nnnnn) say.
            //
            // (lllll) **Three new session methods, none of them used.** The
            // `initialize` answer adds `sessionCapabilities.title`, `status` and
            // `options`, which the schema crate's `SessionCapabilities` ignores:
            //   * #1585 serves `session/set_title`. It renames any stored
            //     session, loaded or not, by writing the `custom-title` and
            //     `agent-name` records the CLI's `/rename` writes, which
            //     `parsers::claude` and the background watch already read as the
            //     user's name. A rename in codeg stays in codeg's database
            //     (`title_locked`); sending it to Claude Code would be a new
            //     write into the user's Claude transcripts, a product call that
            //     this bump does not make.
            //   * #1584 serves `session/status` (`open`, `saved` or `-32002`).
            //     codeg's resume → load → new chain already tells the cases
            //     apart by trying them.
            //   * #1592 serves `session/options`, and takes `configOptions` on
            //     `session/new`, `session/load` and `session/resume`, set in list
            //     order as `session/set_config_option` sets them. The schema crate
            //     at this pin has no field for either. codeg keeps applying its
            //     saved picks after the session starts, and keeps probing options
            //     with a throwaway `session/new` (`probe_agent_options`), which
            //     costs the same CLI start a `session/options` call would.
            //
            // (mmmmm) **A load's replayed compactions stay in the drain.** #1430
            // makes `session/load` replay the messages before every compaction,
            // where it began at the last summary. Measured: a session compacted
            // twice loads with all three prompts and both `compaction_update`s,
            // where 0.104.1 sent the last prompt and one. codeg resumes Claude
            // sessions (no replay, the same on both pins) and loads only when a
            // resume fails. That load drains the replay but used to forward its
            // compactions, into the live message between turns, where a snapshot
            // taken before the next prompt hands them to a client as stray cards
            // after the history that already holds them: one on 0.104.1, one per
            // compaction now. The drain now drops them unless it is hydrating a
            // custom agent's transcript (`replayed_compaction` in
            // `connection.rs`).
            //
            // (nnnnn) Nothing to change in codeg, each checked:
            //   * #1591 moves the account detail from the label of the RFD
            //     `auth/status_update` to a new `description` (`label: "Claude
            //     subscription"`, `description: "OAuth token"`). The legacy
            //     `_auth/status_update` that codeg logs is unchanged.
            //   * #1488 adds the `availableModels` and `modelOverrides` of the
            //     `--settings` tier to the model picker. codeg sends only
            //     `modelPicker` there, and the model rows are the same on both
            //     pins in the three settings cases above.
            //   * #1555 has idle compaction read `idleCompaction`,
            //     `autoCompactEnabled` and `env` from the `--settings` tier too.
            //     codeg sets none of them there.
            //   * #1586 and #1582 change only the v2 agent; codeg speaks v1.
            //     #1576 moves code and changes nothing.
            //   * #1589 stops the Bun release executable from loading the
            //     project's `.env` and `bunfig.toml`. codeg runs the npm package
            //     under Node, which never loaded them.
            //
            // 0.107.0 (2026-11-13) moves the Claude Agent SDK to 0.3.323 (Claude
            // Code 2.1.322 → 2.1.323); the ACP SDK stays 2.6.0 and
            // `engines.node` stays ">=22". Measured live as for 0.106.0,
            // 0.106.0 and 0.107.0 side by side, plus Fast mode turned on
            // through the gateway, and the window a session on an unknown
            // model id reports. The frames and transcript records codeg reads
            // match apart from ids, paths, token counts and timing (a gateway
            // retry, or an `_auth/status_update` sent later in one run than in
            // the other), except as (ooooo) says.
            //
            // (ooooo) **Two changes codeg shows as they come.**
            //   * #1602 explains every reason Claude Code gives for turning Fast
            //     mode off. Through a gateway that authenticates with
            //     `ANTHROPIC_AUTH_TOKEN`, Claude Code turns it off at the first
            //     turn with the reason `preference`, which 0.106.0 left
            //     unexplained. So the toggle went back to off without a word. Now
            //     a warning notice follows: `Fast mode turned off`, `Not enabled
            //     for your organization or API gateway.`, which codeg shows as a
            //     notification. The option's description carries the same reason
            //     while it is off. codeg replays a saved `fast` = `on` on every
            //     connect (`apply_preferred_session_options`), so a gateway user
            //     who once turned it on gets that notice once per session until
            //     they pick off again. Whether a refused pick should stop being
            //     replayed is a product call that this bump does not make. Some
            //     reasons do not last (`network_error`, and `model_not_allowed`
            //     until the model changes), and the notice carries no reason code.
            //   * Since 2.1.323, Claude Code takes the window of a model id it
            //     does not know as 1M instead of 200K, and #1613 makes the
            //     adapter's placeholder 1M too. Measured with `ANTHROPIC_MODEL`
            //     set to `my-gateway-model`: `usage_update.size` is 1000000
            //     where 0.106.0 reported 200000. `claude-sonnet-4-5` stays at
            //     200000 on both pins. The live gauge reads `size` as it is.
            //     `parsers::claude` still gives no window for a non-`claude`
            //     id: the transcript keeps no trace of a gateway's served window
            //     or `CLAUDE_CODE_DISABLE_1M_CONTEXT`.
            //
            // (ppppp) Nothing to change in codeg, each checked:
            //   * #1610 adds `rateLimit` (`status`, `rateLimitType`,
            //     `resetsAt`) to the `data` of a prompt that fails with
            //     `errorKind: "rate_limit"`. codeg reads neither field. It shows
            //     the error's message, which already names the reset time.
            //   * #1616 ends a tool call whose response Claude Code took back
            //     (a refusal fallback) as `failed`, with its own text, where
            //     0.106.0 left it open and then failed the prompt with
            //     `incomplete_tool_call`. codeg shows a failed call as it
            //     comes. Upstream could not trigger the case on demand, and
            //     neither can the fake API.
            //   * #1594 gives the AIR `api_retry` warning a `details` line (the
            //     cause and the wait). The failure strip already shows
            //     `details`, and each revision replaces the whole record, so the
            //     terminal revision, which has none, clears it.
            //   * #1612 drops the 30-second `tool_progress` beats of a slow
            //     hook, which 0.106.0 put on the tool call they name. It also
            //     follows the SDK's new title rule (only a `custom-title` /
            //     `ai-title` record names a session). `parsers::claude` already
            //     reads titles by record type.
            //   * #1608 changes only the RFD form of subagent reporting, and
            //     codeg does not declare `subagents`. AIR output is unchanged.
            //   * #1615 and #1614 touch only a managed `deniedModels` list
            //     together with an `availableModels` allowlist, and a log line.
            //     codeg sends only `modelPicker` in `--settings`.
            //   * #1599 and #1598 change only the v2 agent. #1601 and #1581
            //     move code and change nothing.
            //   * Per its changelog, CLI 2.1.323 also stops offering "don't ask
            //     again" for Bash writes into `.git` or `.claude`. codeg lists
            //     the permission options the adapter sends.
            //
            // 0.107.3 (over 0.107.1 and 0.107.2, all 2026-11-16) moves the
            // Claude Agent SDK to 0.3.325 (Claude Code 2.1.323 → 2.1.325) and
            // the ACP SDK 2.6.0 → 2.7.0; `engines.node` stays ">=22". Measured
            // live with the same harness, 0.107.0 and 0.107.3 side by side.
            // The twelve earlier scenarios match apart from timing (a gateway
            // retry in one run, request order) and the reworded description
            // of a bundled skill. Four new ones, a `ScheduleWakeup` fire, a
            // cron fire in a resumed session, Fast mode across a model switch
            // and mid-turn, and model ids the selector does not list, show
            // what (qqqqq) and (rrrrr) say. CLI 2.1.325 adds no `type` literal
            // that looks like a transcript record type; the new ones belong
            // to its internal view-state machine.
            //
            // (qqqqq) **Three fixes codeg gets with the bump, with no change.**
            //   * #1622 ends the autonomous-turn async task of a cycle that no
            //     turn claims. A `ScheduleWakeup` or cron fire with no prompt
            //     open gets its `async_task_spawned` ("Claude is working", "A
            //     scheduled wakeup fired (set for …)."), but its result has no
            //     `origin`, so 0.107.0 left the task open. Measured: the row
            //     stayed `running` after the cycle's reply until the next
            //     prompt closed it; 0.107.3 completes it with the cycle's
            //     result. Until then codeg's async-task strip kept the row, and
            //     `has_live_async_task` exempted the connection from the idle
            //     sweeps and kept a work task's or automation's turn-end hold
            //     (`turn_end_hold`) waiting, both up to the background
            //     keep-alive window.
            //   * #1623 and #1636 read Claude Code's stream from a session's
            //     setup response and from a query restart on, not from the
            //     next prompt. Measured with a durable every-minute cron
            //     (`CronCreate`): the resumed CLI ran the fire before any
            //     prompt, and 0.107.0 sent nothing for it. The first prompt
            //     then took the cron cycle's reply as its own, ended with the
            //     cron cycle's result, and left its own cycle as a "Claude is
            //     working" task that never completed. 0.107.3 reports the fire
            //     as it comes (an autonomous-turn task, "A scheduled task
            //     fired.", then `completed`), and the prompt gets only its own
            //     answer. codeg draws such a cycle from the transcript, which
            //     `background_watch` reads from before the session is
            //     established, so the early cycle shows like any other one
            //     outside a turn.
            //   * #1637 keeps Fast mode on when it is turned on after a model
            //     switch or during a turn. Measured with
            //     `CLAUDE_CODE_SKIP_FAST_MODE_ORG_CHECK=1`: after a switch from
            //     `opus` to `fable`, turning Fast mode back on was undone at
            //     the next prompt on 0.107.0 and holds on 0.107.3. Turned on
            //     mid-turn, it went back off at the turn's end on 0.107.0 (and
            //     on again a turn later); it stays on on 0.107.3. The switch to
            //     Fable still drops it at the next prompt without a notice, as
            //     Claude Code does. codeg replays a saved model before the
            //     other saved options at connect
            //     (`order_preferred_config_values`), so a saved Fable and Fast
            //     mode pair lands on both pins.
            //
            // (rrrrr) **#1630 passes a model id that the selector does not list
            // to Claude Code**, which checks it with a one-token API request
            // and runs it if the account or gateway serves it. Measured
            // through the gateway: `claude-opus-4-6` and `claude-fable-5-1`,
            // which 0.107.0 refused with -32602, are taken and listed; an id
            // the API answers with 404 is refused with -32602 and Claude
            // Code's reason ("Model 'gpt-4' not found"). codeg does not send
            // such ids. Its pickers list only the selector's rows. At connect,
            // `heal_retired_model_pick` moves a saved pick that the selector
            // no longer lists to the row that replaced it when codeg
            // recognizes the rename, and `config_option_rejects_value` still
            // screens out any other: replaying a stale pick would cost that
            // API request on every connect. #1633 resolves a preference
            // without a version (`opus[1m]`) to the newest listed row; the row
            // values codeg sends resolve exactly, as before.
            //
            // (sssss) Nothing to change in codeg, each checked:
            //   * #1641 (Claude Enterprise plans) and #1609 (the SDK's
            //     `tokenSource: "none"`) change only the `--hide-claude-auth`
            //     guard, and codeg does not pass the flag.
            //   * #1618, #1632 and #1607 change only the v2 agent; codeg speaks
            //     v1. ACP SDK 2.7.0 (#1629) brings v2's `replay_complete` and
            //     the unstable schema 1.32.0 additions, which the v1 agent
            //     does not send to codeg.
            //   * Per its changelog, CLI 2.1.325 runs sandboxed Bash through
            //     the normal permission flow by default, offers a bare "Always
            //     allow" rule in SDK hosts only when saving it would allow that
            //     command again, and asks before a scheduled task or `/loop`
            //     runs a skill that declares `allowed-tools` or hooks. codeg
            //     shows the permission requests and options the adapter sends.
            //
            // 0.108.0 (2026-11-17) moves the Claude Agent SDK to 0.3.326
            // (Claude Code 2.1.325 → 2.1.326); the ACP SDK stays 2.7.0 and
            // `engines.node` ">=22". Measured live with the same harness,
            // 0.107.3 and 0.108.0 side by side: the seventeen earlier
            // scenarios match apart from timing (a gateway connection reset in
            // one run, request order) and two reworded slash-command
            // descriptions. `initialize` adds only `mcpCapabilities.acp:
            // true`, a field the schema crate reads only under its
            // `unstable_mcp_over_acp` feature, which codeg does not enable.
            // Three new scenarios (MCP servers through new, resume and load, a
            // 6 s foreground command, and plan approval with and without the
            // setting) show what (ttttt) and (uuuuu) say. CLI 2.1.326's new
            // `type` literals are a Claude Code Remote worker's late-allow
            // record and stream message, and internal states; none is a record
            // of a local session's transcript.
            //
            // (ttttt) **Two changes codeg gets with the bump, with no change.**
            //   * #1647 sends a session's MCP servers to the CLI in the SDK's
            //     initialize request (`--await-initialize`), not in
            //     `--mcp-config` on its command line. Measured with a stdio
            //     server shaped like codeg-mcp (a secret in its args, one in
            //     its env): on 0.107.3 the CLI's command line held both, on
            //     0.108.0 neither, and the server connected and answered a tool
            //     call after `session/new`, `session/resume` and `session/load`
            //     alike. So codeg-mcp's `--token` and the env of the servers
            //     codeg passes no longer show in the Claude CLI's `ps` line.
            //     codeg-mcp's own command line still carries `--token`, as
            //     with every agent. A CLI named by `CLAUDE_CODE_EXECUTABLE`
            //     keeps `--mcp-config`; codeg does not set it.
            //   * #1627 offers "Yes, clear context and …" on plan approval only
            //     when Claude Code's `showClearContextOnPlanAccept` setting is
            //     on. Measured: 0.108.0 offers `exit-plan-default`,
            //     `exit-plan-auto`, `exit-plan-bypass` and `reject` by default,
            //     and `exit-plan-clear-auto` again with the setting. codeg
            //     renders the options the adapter sends, and keeps the default:
            //     the clear-context row is the one that truncates a later
            //     `session/load` at the plan ((dd), still open upstream).
            //
            // (uuuuu) **#1587 streams a foreground Bash command's output, but
            // not to codeg.** The adapter reads the CLI's `local_bash` task
            // output while the command runs, only for a client that declared
            // `_meta.terminal_output_delta` and is not AIR. codeg declares no
            // terminal extension to Claude (`build_client_capabilities`) and is
            // an AIR client, so declaring it would not help. Measured: the
            // command's tool call gets its whole output with the result, at
            // the same frames on 0.107.3 and 0.108.0.
            //
            // (vvvvv) Nothing to change in codeg, each checked:
            //   * #1645 serves MCP servers that a client declares with
            //     `"type": "acp"` over the ACP connection (`mcp/message`).
            //     codeg declares no server of that type: codeg-mcp is a stdio
            //     server, which Claude already supports.
            //   * #1644 settles a `confirmWithUser` question's tool call, which
            //     only a client with form elicitation got. codeg does not
            //     declare form elicitation to Claude.
            //   * #1638 keeps a workflow agent's permission-request tool call
            //     out of the main turn's unfinished tools, which failed that
            //     turn with `incomplete_tool_call` when workflows (codeg's
            //     ultracode option) run in a permission mode that asks. #1451
            //     keeps an autonomous result that names the original prompt
            //     from settling a steered turn early; codeg steers Claude
            //     natively (`steering_prompt_required_min_version`). #1419
            //     keeps a malformed Read or Edit path from failing the prompt.
            //     Each is a fix on paths codeg already takes, checked by the
            //     adapter's tests; not reproduced live.
            //
            // 0.108.1 (2026-11-18) and 0.109.0 (2026-11-19) move the ACP SDK to
            // 2.8.0 (schema 1.33.0) and the Claude Agent SDK to 0.3.328
            // (Claude Code 2.1.326 → 2.1.328); `engines.node` stays ">=22".
            // Measured live with the same harness, 0.108.0 and 0.109.0 side by
            // side: the twenty earlier scenarios match apart from what
            // (wwwww) says, timing (a gateway reconnect in one run, request
            // order), the CLI asking the fake gateway, which refuses titles,
            // for a session title twice more, one more `last-prompt` record in
            // an idle session's transcript, and `/code-review`'s reworded
            // description. A new scenario ran a session with codeg's session
            // meta (a `modelPicker` row in `options.settings`), with and
            // without `promptSuggestions: false`, through `session/new`, three
            // prompts on the picker's row and `session/resume`.
            //
            // (wwwww) **Four changes codeg gets with the bump, with no
            // change.**
            //   * #1669 sends a session's settings to Claude Code in the SDK's
            //     initialize request, as #1647 did for MCP servers: Claude Code
            //     starts with `--await-initialize --initialize-fields=settings`
            //     and no `--settings`. The settings land in the same tier
            //     (`flagSettings`). Measured: on 0.109.0 codeg's picker id is no
            //     longer on the CLI's command line after `session/new` or
            //     `session/resume`, the row is listed after both, and after
            //     `session/new` it takes `set_config_option` and reaches the
            //     gateway as the model. A CLI named by `CLAUDE_CODE_EXECUTABLE`
            //     keeps `--settings`; codeg does not set it.
            //   * #1666 sends the config options as model, effort, fast,
            //     ultracode, mode (mode came first). codeg sets the order
            //     itself where it matters: the composer ranks model, effort,
            //     mode, then the rest (`rankOf` in `session-settings.ts`), and
            //     a connect replays a saved model before the other saved
            //     options (`order_preferred_config_values`). Only the agent
            //     options editor, which keeps the agent's order after the
            //     model, now shows Mode below Fast and Ultracode.
            //   * #1659 files the Fast option under the `speed` category (it
            //     was `model_config`, which `map_session_config_category`
            //     reported as "unknown") and lists Off before On. codeg reads
            //     only the `model`, `thought_level` and `mode` categories, and
            //     `onOffValues` reads the on/off pair in either order.
            //   * #1660 sends the predicted next prompt as ACP's unstable
            //     `prompt_suggestions_update` to a client that declares
            //     `session.promptSuggestions`, and asks Claude Code for a
            //     prediction only for that client or AIR. codeg is an AIR
            //     client, so it keeps getting `_meta.promptSuggestions`.
            //     Measured: the same suggestion frames on 0.108.0 and 0.109.0,
            //     and with `promptSuggestions: false` no prediction request on
            //     either. codeg declares no capability for the standard update.
            //     The schema crate (1.12.0) has no variant for it, and it gives
            //     what the AIR form gives.
            //
            // (xxxxx) Nothing to change in codeg, each checked:
            //   * #1506 checks a `providers/set` gateway's models, and codeg
            //     never sends `providers/set`.
            //   * #1603 ends a v1 turn at its result for a client in the
            //     subagents RFD form, and #1656 answers -32602 to a request that
            //     names a subagent's child session. codeg declares no
            //     `subagents`, so it gets neither the RFD form nor child
            //     session ids.
            //   * #1604 closes a server tool call (the advisor's) whose reply
            //     Claude Code gave up on at its stream idle timeout, as
            //     `failed`, once the next reply starts. The v1 turn no longer
            //     fails with `incomplete_tool_call` for it. codeg shows the
            //     card's `failed` status as it shows any other.
            //   * #1653 concerns MCP-over-ACP (`"type": "acp"`) servers, and
            //     codeg declares none.
            //   * ACP SDK 2.8.0 makes `session/fork` refuse a `cursorId`.
            //     codeg's fork request names none (`fork::build_fork_request`).
            //     The rest of 2.8.0 is v2.
            //   * SDK 0.3.327 refuses session options that it cannot send to
            //     Claude Code (a hook matcher without hooks). codeg sends no
            //     `hooks` option.
            //   * CLI 2.1.328 adds an `api-request-resumed` transcript record
            //     to the `api-request` family. The parser skips it like the
            //     others (pinned in `parsers::claude`). Its other changes that
            //     reach an SDK host are fixes on paths codeg already takes.
            //
            // 0.109.1 (2026-11-21) and 0.110.0 (2026-11-23) move the ACP SDK to
            // 2.9.1 (its v1 schema changes only in comments) and the Claude
            // Agent SDK to 0.3.330 (Claude Code 2.1.328 → 2.1.330);
            // `engines.node` stays ">=22". Measured live with the same harness,
            // 0.109.0 and 0.110.0 side by side: the twenty-two earlier scenarios
            // match apart from what (yyyyy) says, timing (a gateway reconnect in
            // one run, request order), the CLI's `count_tokens` and title
            // requests to the fake gateway, `last-prompt` and `atis-latch`
            // records in an idle session's transcript, and `/design-sync`'s
            // reworded description. A new scenario calls, in the `default`
            // mode, a tool of a third-party MCP server and four of a server
            // named `codeg-mcp` (task_progress, ask_user_question,
            // delegate_to_agent, get_delegation_status), each through its
            // permission request.
            //
            // (yyyyy) **Two changes codeg gets with the bump.**
            //   * #1674 titles an MCP tool call `<server>: <tool>` where it sent
            //     the raw `mcp__<server>__<tool>`: the tool call, its permission
            //     request's tool call and the request's `_meta.permission.title`
            //     all change, while `_meta.claudeCode.toolName` keeps the raw
            //     name. Measured on the new frames, a live Claude tool is named
            //     by that meta name (`inferLiveToolName`), so every codeg-mcp
            //     tool keeps its card and a third-party one its `mcp · <server>`
            //     row; delegation detection finds `delegate_to_agent` anywhere in
            //     the title (`lifecycle::is_delegation_invocation`); and history
            //     reads the transcript's raw name, so a reload draws the same
            //     rows. Two readers had to learn the new spelling: the live title
            //     rules now read the raw meta name in the title's place for a
            //     Claude MCP call (a `{query}` tool titled `web-search: search`
            //     read as the built-in web search), and the ask and submit
            //     auto-allows (`delegation::is_codeg_mcp_tool`) take a leading
            //     `mcp` for a namespace only when its separator matches the
            //     boundary after it, since a third-party server named `mcp` is
            //     now titled `mcp: <tool>`. The permission card and the tool
            //     header now read `github: create_issue`.
            //   * #1692 names each model's effort levels, and the one the adapter
            //     recommends, on the model's entry of the `model` option, at
            //     `_meta.jetbrains.air.reasoningEfforts = {values, recommended}`
            //     (every AIR client, no capability; levels in Claude Code's
            //     order, `recommended` is "medium" when offered). codeg reads it
            //     into `SessionConfigSelectOptionInfo::reasoning_efforts`
            //     (`connection::air_model_reasoning_efforts`), and the model
            //     list sets each model's range on its row when the models do
            //     not all show the same one (`src/lib/model-effort-range.ts`).
            //     Live, every Claude 5.5 model (and a `modelPicker` row) lists
            //     low–max, so Claude's list shows none. The effort option
            //     itself already follows a model switch, and the option editors
            //     still probe each picked model
            //     (`AcpManager::probe_agent_options`), since Fast mode moves
            //     with the model too.
            //
            // (zzzzz) Nothing to change in codeg, each checked:
            //   * #1678 reports an unusable Claude subscription as
            //     unauthenticated only under `--hide-claude-auth`, which codeg
            //     does not pass (see (g)); the refusal itself stays
            //     `auth_required`, which codeg reads by its code.
            //   * #1679 answers `session/options` and #1691 applies a
            //     `providers/set` route; codeg sends neither.
            //   * #1677, #1685, #1686 and #1688 change subagent sessions, which a
            //     client gets only by declaring `subagents` or the AIR
            //     `nativeSubagentSessions`; codeg declares neither, so its
            //     Agent/Task cards and their replay are unchanged.
            //   * #1672 keeps the built-in `web-fetch` and `claude-code-guide`
            //     agents out of the `agent` option.
            //   * CLI 2.1.330 adds no transcript record type (its binary's type
            //     literals against 2.1.328's). It warns on the first turn
            //     (`settings_not_in_effect`) when a session's settings fail to
            //     validate; codeg's `modelPicker` settings raise no warning live.
            //
            // 0.110.1 (2026-11-23) keeps every dependency of 0.110.0 (ACP SDK
            // 2.9.1, Claude Agent SDK 0.3.330, so Claude Code 2.1.330) and
            // `engines.node` ">=22". Its two fixes (#1542, #1697) are in the ACP
            // v2 code; codeg speaks v1. On the v1 path it changes three things,
            // none of which codeg gets. AskUserQuestion forms gain a request
            // `_meta.jetbrains.air.customAnswerFields`, but codeg does not
            // advertise form elicitation to Claude. A subagent's hand-back report
            // now also reaches AIR clients, live and on replay, but only when the
            // client declares `subagents` or `nativeSubagentSessions`. The
            // steering priority moved to its own module with the same rule.
            // Measured live with fresh installs of both versions: `initialize`,
            // the model list and effort switches, MCP titles, MCP over stdin,
            // foreground bash, tools and plan options match after
            // normalization. Fresh installs of both now pull
            // `@anthropic-ai/sdk` 1.13.0 instead of 1.12.0, and both still work.
            //
            // 0.111.0 (2026-11-24) moves to Claude Agent SDK 0.3.331 (Claude
            // Code 2.1.331) and ACP SDK 2.11.0; `engines.node` stays ">=22".
            // Measured live with fresh installs of 0.110.1 and 0.111.0, the
            // twenty-three harness scenarios (`initialize`, model and effort
            // switches, MCP titles, MCP over stdin, foreground and background
            // bash, tools, plan options, idle compaction, resume, cron, the
            // picker and the slash menu) match after normalization; the CLI
            // only retries its title request more often. CLI 2.1.331 adds an
            // internal `progress_reminder_sent` attachment, which
            // `parsers::claude` skips like every attachment it does not list,
            // and no transcript record type.
            //   * #1708 is the one change codeg sees. A managed
            //     `disableSideloadFlags` policy makes Claude Code refuse
            //     `--mcp-config`, which carries codeg-mcp. Before, every
            //     `session/new`, `session/resume` and `session/load` failed
            //     with -32603 "Claude Code process exited with code 1" and no
            //     `startupFailureReason` (a new chat failed to connect, a
            //     reopened one showed the `session_unavailable` banner). Now
            //     the adapter starts the session again without its MCP
            //     servers, and the first turn sends a warning `notice` ("MCP
            //     server \"codeg-mcp\" failed to start", or "N MCP servers…"
            //     with the names in the description), which codeg shows as a
            //     toast (`session_notice`). The model simply has no codeg-mcp
            //     tools; a call to one fails with "No such tool available" and
            //     the turn ends normally. codeg's delegation, result-tool and
            //     question flags still assume codeg-mcp in such a session, as
            //     they already do whenever codeg-mcp fails to start.
            //   * #1705 attributes MCP requests sent over ACP; codeg declares
            //     only stdio/http/sse servers, so no `acp` server and none of
            //     its hooks. The `toolUseOwner` refactor computes the same
            //     `parentToolUseId` and tool-call session as before.
            //   * #1709 drops backticks from thirteen -32602 messages, none of
            //     which codeg matches or provokes.
            //   * ACP SDK 2.11.0's stricter v1 schema (a stdio MCP server's
            //     `type` must be absent or "stdio", a boolean config option
            //     needs a boolean value) accepts what codeg sends: codeg's
            //     stdio entry has no `type` key, and it sends booleans typed.
            //
            // 0.112.0 (2026-11-24) keeps Claude Agent SDK 0.3.331 (Claude Code
            // 2.1.331) and `engines.node` ">=22", and moves to ACP SDK 2.12.0.
            // Measured live with fresh installs of 0.111.0 and 0.112.0, the
            // twenty-three harness scenarios match after normalization, and so
            // does a `session/fork` at a mid-thread `_meta.jetbrains.air.fork`
            // point.
            //   * #1704 **rewinds the session on an edited message**, and codeg
            //     takes it: the user message's "edit and resend". The client
            //     lists AIR capability `sessionRewind`; `_session/rewind
            //     {sessionId, cursorId}` then closes the query and resumes the
            //     SAME Claude session at the entry before the message
            //     (`resumeSessionAt`), model, effort, Fast mode and mode kept.
            //     The cursor is `before:<uuid of the prompt's JSONL record>`,
            //     resolved against the stored history, so codeg builds it from
            //     the transcript (`crate::acp::rewind`) and leaves
            //     `session.cursors` (live `cursor_update`) undeclared — measured:
            //     a built cursor rewinds the last and a middle turn, also in a
            //     process that resumed the session. The first message and a
            //     slash command have no cursor (-32602, codeg's
            //     `unavailable`); a running turn answers `{rewound:false,
            //     reason:"busy"}`. Claude Code deletes nothing: the dropped
            //     prompt stays in the JSONL as an abandoned branch beside the
            //     new prompt, and `<session dir>/rewind.json` names it until a
            //     later resume shows the cut in the CLI's own history.
            //     `parsers::claude_rewind` hides both shapes — the same shape a
            //     double-Esc edit in the terminal leaves, which codeg showed
            //     as two branches back to back until now.
            //   * Undeclared, nothing else differs: history reads also cut at a
            //     `rewind.json` (absent unless a rewind ran), and
            //     `_session/rewind` answers -32601.
            //   * #1711 ends a sub-agent MCP request's wait when Claude Code
            //     gives up on it; only `acp`-transport MCP servers go through
            //     that bridge, and codeg declares none.
            //
            // 0.113.0 (2026-11-26) keeps every dependency of 0.112.0 (ACP SDK
            // 2.12.0, Claude Agent SDK 0.3.331, so Claude Code 2.1.331) and
            // `engines.node` ">=22".
            //   * #1523 **starts Remote Control with the session** when
            //     Claude Code's `initialize` reports
            //     `remote_control_auto_enable` (`remoteControlAtStartup` in the
            //     settings, else the policy default, else a rollout the user
            //     may never have chosen): right after the setup response of a
            //     new, loaded, resumed or forked session, and after a restart
            //     of its query, holding prompts back until it answers. The
            //     answer is a `notice`, not the `/remote-control` reply chunk
            //     codeg reads: info "Remote Control connected" (the session
            //     URL in the description) or warning "Could not start Remote
            //     Control". Taken as-is, codeg only toasted it: no strip, no
            //     link or QR code, no off button, and the sweeps took the CLI
            //     with the remote session in it once the tab closed.
            //     `connection::remote_control_notice` now reads both into
            //     `AcpEvent::RemoteControl` — the strip appears and the
            //     "connected" toast is dropped; the failure keeps its toast —
            //     at all three notice seams, the `session/load` drain
            //     included, since the notice comes after the load's response
            //     while that drain can still read. Marked `at_startup`: nobody
            //     handed the session over, so unlike the user's own
            //     `/remote-control` it does not keep the connection from the
            //     idle sweeps or a move (`manager::teardown_blocker`,
            //     `isConnectionBusy`) — with the setting on, every Claude
            //     session, delegations and assistants' too, would otherwise
            //     never be reaped. A `/remote-control` the user sends hands it
            //     over (its reply clears the mark), and a restarted query that
            //     connects again keeps a handed-over session handed over.
            //     While the start runs a `/remote-control` is refused ("Try
            //     again in a moment"), as during another one. Read from the
            //     adapter's source: Remote Control needs a claude.ai account.
            //   * #1716 serves `/plugin` (aliases `/plugins`, `/marketplace`)
            //     itself: it runs `claude plugin …` / `claude plugin
            //     marketplace …` without a shell, then `reloadPlugins`, and
            //     answers in one reply chunk without a model turn, like
            //     `/mcp`. It reaches codeg's `/` menu through
            //     `available_commands_update` with nothing to change. A
            //     plugin a codeg Harness install put in place and `/plugin`
            //     then removes or disables is what the listing's host checks
            //     already report, as for the same command typed in a terminal.
            //   * #1639 (a Monitor or Workflow call whose task joins the live
            //     background set after its result) is in the ACP v2 core;
            //     codeg speaks v1.
            //
            // 0.114.0 (2026-12-01) moves the Claude Agent SDK to 0.3.333
            // (Claude Code 2.1.333) and keeps ACP SDK 2.12.0 and
            // `engines.node` ">=22". Measured over stdio with codeg's client
            // capabilities against a local fake Anthropic API, 0.113.0 and
            // 0.114.0 side by side:
            //   * #1719 **refuses to start a session whose settings file
            //     Claude Code skipped** — one that is not JSON, or fails the
            //     CLI's validation (`permissions.deny` a string, `model: null`,
            //     `alwaysThinkingEnabled: "yes"`). 0.113.0 started such a
            //     session without that file's permission rules, sandbox and
            //     hooks, and said nothing. 0.114.0 answers `session/new`,
            //     `session/load` and `session/resume` alike with -32603, the
            //     message naming each file and its fault, and
            //     `data.settingsErrors` — no `startupFailureReason`. So codeg's
            //     reopen took it for an ordinary load failure: it toasted
            //     "Failed to load session, starting new", and the
            //     `session/new` fallback failed the same way.
            //     `connection::claude_skipped_settings` now makes it a refusal
            //     of the machine (`claude_refused_to_start`): the open ends
            //     with the CLI's sentence and no fallback, and the error text
            //     leaves out the list that only repeats it
            //     (`agent_error_text`). The `--settings` tier codeg passes
            //     (`claude_model_picker`) is not checked: an invalid object
            //     there still starts. What codeg writes into `settings.json`
            //     (`env` strings, `enabledPlugins`) passes, and its merge
            //     drops the null sentinels (`merge_json_values`); `env` values
            //     that are null or numbers pass as well.
            //   * #1727 stops an autonomous turn (the "Claude is working" async
            //     task) while a prompt waits behind it. 0.113.0 answered
            //     `{stopped: false}`, so codeg toasted "stopDeclined";
            //     0.114.0 answers `{stopped: true}` with the "Task stopped by
            //     user" notice, the interrupted turn ends with its own
            //     `aborted_streaming` result, and the waiting prompt then runs
            //     and answers `end_turn` as before. Nothing to change.
            //   * #1737 and #1740 keep the session's mode at the one Claude Code
            //     reports (the answer of `setPermissionMode`, and
            //     `permissionMode` on the `system` `status` and `init` frames,
            //     the latter at the start of each turn) and announce a change
            //     as `current_mode_update`, which codeg already follows. The
            //     case they fix — settings that disable Auto on a machine whose
            //     default is Auto — needs Auto, which a gateway session is not
            //     offered; with the mode unchanged nothing is sent (measured).
            //   * #1741 hands MCP servers and settings over stdin to a CLI that
            //     `CLAUDE_CODE_EXECUTABLE` names too: one before 2.1.326 fails
            //     a session with MCP servers, one before 2.1.328 a session with
            //     settings, with a sentence naming the variable (and the CLI's
            //     own failure in `data.details`); a session with neither still
            //     starts. codeg does not set the variable, but passes one from
            //     the agent's env through, and every codeg Claude session has
            //     MCP servers. That failure's details read "Claude Code process
            //     exited …", which made a reopen the Reload banner (a dead
            //     session) and dropped the advice;
            //     `connection::claude_executable_too_old` makes it a refusal of
            //     the machine too.
            //   * #1729 adds `_session/read`, a replay cursor over a stored
            //     session (`_meta.sessionRead.supported` in the initialize
            //     answer). Not adopted: codeg reads Claude transcripts itself
            //     (`parsers::claude`, with the history watcher).
            //   * #1728 signs in to an MCP server from Claude Code's settings
            //     or `.mcp.json` on `/mcp reconnect`, through URL elicitation.
            //     codeg advertises none (`build_client_capabilities`), so such
            //     a server is still signed in from a terminal `claude`.
            //   * #1717 shows the model, effort and mode options that remote
            //     managed settings allow; codeg lists what the adapter sends.
            //   * Claude Code 2.1.332 lists skills of MCP servers (beta) as
            //     `server:skill`, which reach the `/` menu by name. It no longer
            //     streams the result a foreground fork inherits for its own
            //     launch, which codeg's guard for it (see (kkkk)) never sees.
            //
            // 0.115.0 (2026-12-04) keeps the Claude Agent SDK 0.3.333, ACP SDK
            // 2.12.0 and `engines.node` ">=22"; only the adapter changed.
            // Measured over stdio with codeg's client capabilities against a
            // local fake Anthropic API, 0.114.0 and 0.115.0 side by side:
            // `session/new`, two prompts, `session/load` in a fresh process
            // and a prompt after it answer alike, and the #1719 refusals of a
            // skipped settings file (on new and on load) are unchanged.
            //   * #1760 links a `compact_boundary` whose `logicalParentUuid`
            //     Claude Code listed but never wrote to
            //     `compactMetadata.preservedSegment.tailUuid` when that comes
            //     earlier in the file (`recordParentUuid`), for `session/load`,
            //     `_session/read` and rewind alike. 0.114.0 started the loaded
            //     history at such a boundary, and its rewind followed the
            //     missing link as well. codeg reads the whole file itself, so
            //     only its rewind pass walks that edge:
            //     `parsers::claude_rewind` now follows the same link, so a
            //     rewound branch takes such a compaction with it there too.
            //   * #1746 answers `_providers/models` (`{candidateModels}` →
            //     `{knownModels, knownCandidates}`) by starting Claude Code for
            //     its model rows. It is advertised to AIR clients only
            //     (`knownModels`), yet answers codeg's client too (measured);
            //     codeg lists the models the adapter sends with the session
            //     and does not call it.
            //   * #1754, #1747, #1736 and #1761–#1764 are `_session/read`
            //     (lazy subagent reads, the order of parallel tool calls,
            //     quiet re-reads) and the native subagent load replay, which
            //     needs `subagents` or AIR `nativeSubagentSessions`. codeg
            //     declares neither and reads transcripts itself, so none of
            //     them reaches it.
            //
            // 0.115.1 (2026-12-07) moves to the Claude Agent SDK 0.3.337
            // (Claude Code 2.1.337) and ACP SDK 2.12.1; `engines.node` stays
            // ">=22". Measured over stdio with codeg's client capabilities
            // against a local fake Anthropic API, 0.115.0 and 0.115.1 side by
            // side: `session/new`, two prompts, `session/load` in a fresh
            // process, a prompt after it and `_providers/models` answer alike.
            //   * Claude Code 2.1.337 flags the `success` result of a turn in
            //     which auto mode refused a call it could not check
            //     (`permission_denials[].auto_mode_unchecked`; measured through
            //     a gateway: `no_check_in_session`) with `is_error`, though the
            //     work ran to its end. 0.115.1 still ends such a turn
            //     `end_turn` (`isFailedResult`); the refused call fails with
            //     the reason, and the CLI's `informational` warning says auto
            //     mode cannot check this session, as before. codeg reads the
            //     stop reason, never the result's `is_error`, so no change.
            //   * #1786 leaves Claude Code's own (`builtin`) commands that do
            //     nothing over ACP out of `available_commands_update`. Measured
            //     on a new session, the `/` menu loses `agents`, `fast`,
            //     `heapdump`, `auto-mode-setup`, `design-consent`,
            //     `design-revoke`, `__remote-workflow` and
            //     `workflow-launch-exec` (45 → 37 rows once the first turn's
            //     list settles); a user's, project's or plugin's command of
            //     such a name stays. codeg lists what the adapter sends, and
            //     the folder's remembered list (`advertised-commands-store`)
            //     is replaced by the next list a connection there advertises.
            //   * #1785 stamps `origin: {kind: "human"}` on the client's
            //     prompts only. The adapter's own (the approved plan it sends
            //     into a cleared context, its idle `/compact`) carry none.
            //     Measured, the cleared context's "Implement the following
            //     plan:" `user` record has no `origin` and `turnOrigin: "sdk"`
            //     (0.115.0: `human`). codeg reads `origin` only on a
            //     `queued_command` attachment (`queued_human_prompt`), so the
            //     plan stays the fresh session's first user message.
            //   * Transcripts of 2.1.337 gain an `api-request-route` record
            //     (the provider and credential kind of the requests) and a
            //     `turnPromptId` on `user` records; a parser test pins that
            //     neither is conversation.
            //   * #1758 makes a quiet `_session/read` poll cheap; codeg does
            //     not use `_session/read` (see 0.114.0).
            //
            // 0.116.0 (2026-12-08) keeps the Claude Agent SDK 0.3.337 and moves
            // to ACP SDK 2.13.2; 0.117.0 (2026-12-10) moves to the Claude Agent
            // SDK 0.3.341 (Claude Code 2.1.341) and ACP SDK 2.14.0.
            // `engines.node` stays ">=22". Measured over stdio with codeg's
            // client capabilities against a local fake Anthropic API, 0.115.1
            // and 0.117.0 side by side: `session/new`, two prompts,
            // `session/load` in a fresh process, a prompt after it and
            // `_providers/models` answer alike.
            //   * #1814 asks instead of refusing when auto mode cannot check an
            //     action (a gateway that does not pass the check through).
            //     Measured: 0.115.1 failed the Bash call ("Permission denied:
            //     Classifier unavailable"); 0.117.0 sends a
            //     `session/request_permission` with "No" (`reject_once`) first,
            //     then "Yes" (`allow_once`), no always-allow, and
            //     `_meta.jetbrains.air.permission` = {description: "Reason: Auto
            //     mode can't check actions in this session, so this one needs
            //     your approval", defaultToNo: true}. codeg's card already reads
            //     both (see (m) and `hoist_request_permission_meta`): the reason
            //     is shown and the decline is the primary button. The CLI's
            //     notice now ends "Actions that need the check now ask for your
            //     approval." The adapter lets a client that answers by itself
            //     turn this off (`options.askWhenAutoModeCannotCheck: false`);
            //     codeg's own answerers (a chat channel's auto-approve,
            //     `codeg-cli --permissions allow`, an extension allowed to
            //     answer) only answer where the user switched that on, so the
            //     option stays the adapter's default.
            //   * #1809 steers at priority `next` (see
            //     `steering_prompt_required_min_version`). Measured: a steer
            //     2.5 s into `sleep 8` no longer moves the command to the
            //     background — it ends with its own output and the model reads
            //     the steer after that result, one prompt settling once; a
            //     steer into a streamed reply no longer cuts it, and is answered
            //     after it. Claude Code records such a steer as a `queued_command`
            //     attachment (origin human, `delivery_id`) with a
            //     `queue-operation` `remove` / `absorbed_mid_turn`, which
            //     `parsers::claude::queued_human_prompt` shows as the user's
            //     message (a test pins the 2.1.341 records). A steer during
            //     codeg's own `ask_user_question` would wait for the answer; the
            //     Steer arm of `run_conversation_loop` still declines the
            //     question first.
            //   * #1802 adds the draft ACP quota extension: `quota: {}` in the
            //     agent capabilities, `quota/status`, and a `quota/status_update`
            //     pushed to every client whenever the account's snapshot
            //     changes. codeg now folds the push into the usage page
            //     (`connection::QuotaStatusUpdateNotification`,
            //     `usage_limits::observe_claude_quota`). Through the gateway
            //     `quota/status` answers `{pools: []}` and nothing is pushed. A
            //     turn rejected by a used-up window fails with `-32003` only for
            //     a client without AIR session failures; codeg's turn ends
            //     `end_turn` with the `sessionFailure`, as before, and the
            //     `_claude/rateLimit` meta it reads is kept.
            //   * #1800 reports a refused API key or auth token while Claude
            //     Code retries it. Measured with every request answered 401 and
            //     `CLAUDE_CODE_MAX_RETRIES=3`: 0.115.1 said nothing until the
            //     prompt failed `authRequired`; 0.117.0 upserts one
            //     `sessionFailure` warning (category `access`, "Retrying Claude,
            //     attempt 2 of 3.", "HTTP 401 (authentication failed). Next
            //     attempt in 1s.") per retry on one id, then fails the prompt
            //     `authRequired` as before. codeg shows it as any retry incident
            //     and keeps it after that failure, which is not a recovery.
            //   * #1804 publishes a `/rename` as it happens and, on
            //     `session/resume` and `session/load` of a named session, the
            //     name at once (measured; 0.115.1 sent it only at turn end).
            //     codeg holds Claude's wire title for the transcript watcher,
            //     which reads the same `custom-title` record.
            //   * Transcripts of 2.1.341 add `holdsPersonsWords` and
            //     `toolCallEnded` to `user` records (a refused call's
            //     `tool_result` carries both) and `commandUuid` / `deliveryId`
            //     / `reason` to `queue-operation`; a parser test pins that the
            //     refused call stays a tool result.
            //   * #1767 takes `ANTHROPIC_MODEL` from `settings.env`, which is
            //     where codeg writes a bound provider's main model for Claude
            //     (`CLAUDE_MODEL_KEY_MAP`; the launch env never carries it).
            //     Measured with `{"env": {"ANTHROPIC_MODEL": "gw-main-model"}}`:
            //     both versions send every request to `gw-main-model`, but
            //     0.115.1's picker showed `opus` (or the settings' `model`,
            //     `sonnet`) as current; 0.117.0 shows `gw-main-model`, the
            //     model that actually answers. A pick the user saved is still
            //     replayed on connect (`apply_preferred_session_options`).
            //   * Inert for codeg: #1759's writer guard needs the
            //     `sessionWriterGuard` client capability and its subagent ends
            //     ride the load replay codeg discards; #1792's `after:` end
            //     cursors are announced for `session/fork`, while codeg builds
            //     its own `before:` rewind cursors; #1715 serves AIR's session
            //     index (`sessionIndex` / `sessionTranscriptText`, not
            //     declared) and #1750 a `providers/set` gateway's `x_air` model
            //     listing (codeg sends no `providers/set`); #1795 is native
            //     subagent sessions; #1801 fences Bash output for clients without a
            //     terminal (codeg withholds it only under
            //     `HostToolsPolicy::Agent`, where the fix is a straight win);
            //     #1807 and #1788 settle the auth status codeg only logs; the
            //     `v1` fixes (#1773–#1776) are the adapter's own command and
            //     tool bookkeeping.
            //
            // 0.117.1 (2026-12-11) keeps the Claude Agent SDK 0.3.341 (Claude
            // Code 2.1.341), ACP SDK 2.14.0 and `engines.node` ">=22"; only the
            // adapter's own code moves. Measured over stdio with codeg's client
            // capabilities against a local fake Anthropic API, 0.117.0 and
            // 0.117.1 side by side:
            //   * #1824 refuses a typed `/clear` (and its aliases `/reset` and
            //     `/new`) with `-32600` ("/clear would start a new conversation
            //     that this session can't follow. Start a new session to clear
            //     the context."), as the prompt's answer, with nothing sent to
            //     Claude Code: Claude Code starts the new conversation in a new
            //     transcript that a `session/load` of the ACP id never finds.
            //     Only the message's last block counts, case-sensitive, no
            //     leading space; a user's own `clear`/`new` command still runs.
            //     Measured: 0.117.0 started a new transcript for each of
            //     `/clear`, `/reset`, `/new later` and `[hi, /clear]` (five
            //     files); 0.117.1 refuses all four and keeps one. codeg ends
            //     such a turn as any rejected prompt, with the adapter's words.
            //     The transcript watcher armed its `/clear` rollover hunt when
            //     the prompt went out; it now arms once the agent has taken
            //     the prompt (`PromptLedger::record_prompt`,
            //     `arm_clear_request`), so a refused `/clear` leaves no hunt
            //     open for its window to adopt another conversation's `/clear`
            //     in the same folder as this session's.
            //   * #1825 drops the plan approval's clear-context rows
            //     (`exit-plan-clear-*`) even with `showClearContextOnPlanAccept`
            //     on, for the same reason (the (dd) truncation). Measured with
            //     the setting on: 0.117.0 offers `exit-plan-default`,
            //     `exit-plan-clear-auto`, `exit-plan-auto`, `exit-plan-bypass`,
            //     `reject`; 0.117.1 the same without `exit-plan-clear-auto`.
            //     The `_session/rewind` refusal `clearedContext` goes with it.
            //     codeg keeps `connection::clear_context_plan_option` and the
            //     Remote Control handling behind it for an older adapter on
            //     PATH; with 0.117.1 it never fires.
            //   * #1818 reads a 403 as a refused request, not a sign-out.
            //     Measured with every request answered by a Cloudflare 403
            //     page: 0.117.0 rejected the prompt `authRequired` (codeg's
            //     "sign in again" turn and its sign-in action), and the next
            //     prompt the same; 0.117.1 ends the turn `end_turn` with a
            //     `sessionFailure` {category `service`, severity `error`,
            //     reason `forbidden`, actions [`retry`], title "Failed to
            //     authenticate. API Error: 403 Attention Required! |
            //     Cloudflare"} on the prompt's response, which codeg's failure
            //     table, banner and retry action already read. A revoked
            //     OAuth token's 403 stays a sign-out. A delegation child whose
            //     turn ends like this (as a used-up window or an overloaded API
            //     already did) used to resolve as an empty success; it now
            //     fails with the record's title (`SessionState::last_turn_error`
            //     → `lifecycle::child_turn_outcome`), where 0.117.0's 403 gave
            //     `child_auth_required`.
            //   * #1821 names, in a `-32003`, the full window of the rejected
            //     pool that resets last. codeg declares AIR session failures,
            //     so its turn ends `end_turn` with the `sessionFailure` instead
            //     and the `-32003` never reaches it. What does: the usage read
            //     a rejected `rate_limit_event` starts is now awaited before the
            //     turn's result, so the `quota/status_update` it brings arrives
            //     before the turn ends (it raced the end before);
            //     `usage_limits::observe_claude_quota` takes it either way.
            //   * #1816 shows the effort level Claude Code applies
            //     (`get_settings` `applied.effort`) where the settings files
            //     name one it ignores (a user-settings top-level
            //     `effortLevel`). Through the gateway with `{"effortLevel":
            //     "high"}` both versions show `high`; codeg lists the value the
            //     adapter sends and replays a saved pick, so nothing changes.
            //   * #1755 starts a fork of a live session in the source's current
            //     mode instead of the transcript's (the last prompt's). codeg
            //     already restores the parent's mode on the fork
            //     (`ForkExitInfo::inherited_mode_id`), now a no-op where it
            //     matches.
            //
            // 0.118.0 (2026-12-15) moves the Claude Agent SDK 0.3.341 →
            // 0.3.347 (Claude Code 2.1.341 → 2.1.347) and the ACP SDK 2.14.0 →
            // 2.15.0; `engines.node` stays ">=22". Measured side by side with
            // 0.117.1 over stdio, codeg's client capabilities (`sessionRewind`
            // included) and a local fake Anthropic API: a session with two
            // prompts and a fresh-process `session/load`, and the same
            // transcript record types, fields and attachment kinds on disk.
            // Nothing codeg reads changes shape:
            //   * #1848 adds the standard `session/rewind`, offered only to a
            //     client that declares `session.rewind` with `session.cursors`
            //     (codeg declares neither: the schema crate has no cursors). The
            //     AIR `_session/rewind` codeg sends is unchanged: measured, a cut
            //     before the second of three prompts answers `rewound: true`, the
            //     next prompt runs on the cut history, and a fresh process's
            //     load replays only the kept prompts, as on 0.117.1; a cursor
            //     before the first prompt is still `-32602`. `rewind.json` keeps
            //     its shape, so `parsers::claude_rewind` reads it as before.
            //     #1853 is the standard method's.
            //   * #1828 adds `resetsAt` (RFC 3339) to the `sessionFailure`
            //     record of a turn a used-up window refused. Additive and not
            //     read: the record's title already names the reset.
            //   * #1831, #1839 and #1850 refine `quota/status_update` (a fresh
            //     warning wins over an older usage read; every window a
            //     `rate_limit_event` measured; the plan pool's `url`).
            //     `usage_limits::observe_claude_quota` reads the windows as
            //     before and ignores the url.
            //   * #1840 forks a session that never got a prompt into a new
            //     session (measured: 0.117.1 answered `-32002`); codeg forks at a
            //     message, so always from a prompted one. #1826 titles a fork
            //     from its own prompts; a fork row codeg titled keeps its title.
            //   * #1836 (discovery probes), #1841 (child-session plans), #1752
            //     (`CLAUDE_CODE_EXECUTABLE` naming npm's `claude.cmd` on
            //     Windows) touch nothing codeg sends or reads; the too-old
            //     `CLAUDE_CODE_EXECUTABLE` floor drops to 2.1.327
            //     (`connection::claude_executable_too_old` matches either).
            //   * Claude Code 2.1.342–2.1.347 asks before a read-only Bash
            //     command with shell syntax in `default` and `acceptEdits`
            //     (more permission cards), and ends the calls a reply makes
            //     after `AskUserQuestion` as failed ones
            //     (`nonExecutionKind: "cancelled"`), which codeg shows as any
            //     failed call.
            //
            // 0.118.1 (2026-12-16) keeps the SDK at 0.3.347 and `engines.node`
            // at ">=22". Measured against 0.118.0 the same way (smoke, rewind,
            // fork_new unchanged):
            //   * #1829 fences a failed tool's text with a run one longer than
            //     any fence inside it (```` around Bash output that prints
            //     ```), where 0.118.0 used ``` and let the inner fence close
            //     it. `fenced-text.ts` already lifts a whole fence of any
            //     length; the command card's own fence strip (`activity/
            //     command.ts`) now does too, so such a failure keeps its
            //     `Exit code N` and shows no stray backticks.
            //   * #1857/#1859 put the old text of a Write over an existing
            //     file in its approval for a client without `diffPatch` (codeg,
            //     for Claude): the permission card's diff now shows the lines
            //     the Write removes. No code reads it differently.
            //   * #1860 queues a session's load/resume/close/delete and stops a
            //     legacy `_meta.claudeCode.options.resume` from starting a
            //     second Claude Code process; codeg opens each session once.
            //     #1832 shows the model the CLI runs on a fresh session started
            //     with an SDK `model` option, which codeg never passes.
            //
            // 0.119.0 (2026-12-21) moves the SDK 0.3.347 → 0.3.353 (Claude Code
            // 2.1.353); `engines.node` stays ">=22". Measured against 0.118.1
            // over stdio with a fake Anthropic API (narrate):
            //   * #1885 sends narration (a `thinking` block whose signature
            //     names it, field 2.1.8 = "narration": the server's summary of
            //     the prose between tool calls, the only thinking with text on
            //     claude-opus-5-5) as `agent_message_chunk`, live and in a
            //     `session/load` replay, where 0.118.1 sent
            //     `agent_thought_chunk`. Claude Code still writes it to the
            //     transcript as that `thinking` block, so
            //     `parsers::claude::is_narration` reads it back as reply text
            //     (and as a sub-agent timeline's `text`); a reopened conversation
            //     shows what the live turn showed. A thinking block now goes out
            //     whole at its end, not delta by delta.
            //   * #1884 declares `minimumClaudeCodeVersion` (2.1.327) in
            //     `package.json`; the too-old `CLAUDE_CODE_EXECUTABLE` refusal
            //     keeps its wording (`connection::claude_executable_too_old`).
            //   * #1879/#1822 (`session/list` cwds) and #1883 (helper commands
            //     off in `session/options`) touch methods codeg never calls.
            //   * Claude Code 2.1.348–2.1.353 writes the same transcript record
            //     shapes in the narrate run. A `find` with `-prune` and `-delete`
            //     is now refused, which shows as any failed call.
            //
            // 0.119.1 (2026-12-22) moves the SDK 0.3.353 → 0.3.355 (Claude Code
            // 2.1.355); `engines.node` stays ">=22". Measured against 0.119.0
            // over stdio with a fake Anthropic API (models, narrate, smoke,
            // rewind, fork_new, and a 0.119.0 session reopened on 0.119.1):
            //   * Claude Code 2.1.354 adds Opus 5.6 and Sonnet 5.6
            //     (`claude-opus-5-6`, `claude-sonnet-5-6`, both 1M by default)
            //     and makes them the `opus` and `sonnet` models. A gateway's
            //     selector keeps its four rows and lists no 5.5 one, so a saved
            //     `claude-opus-5-5` moves on to `opus`
            //     (`connection::heal_superseded_model_pick`), as Claude Code
            //     moves its own saved 5.5 picks. A session that ran 5.5 lists
            //     `claude-opus-5-5` as a fifth row when it is resumed and runs
            //     it until a pick is applied; a saved `opus` moves it to 5.6.
            //   * Opus 5.6 has no `fast` option there, where Opus 5.5 had one.
            //     A saved `fast: on` is answered with -32602 "Unknown config
            //     option", which the replay logs and passes over, as for any
            //     model without Fast mode.
            //   * claude-opus-5-6 signs its narration as claude-opus-5-5 does
            //     (read from real transcripts), so `is_narration` covers it.
            //     The transcript record shapes are the same.
            //   * #1897 names the version in the `default` row's description
            //     ("Opus 5.6"); codeg's `recommendedValue` capability replaces
            //     that row wherever another row runs the same model.
            //   * #1876 (path-like session ids), #1874 (`__proto__` as one) and
            //     #1878 (ACP v2 resumes) change nothing codeg sends.
            distribution: AgentDistribution::Npx {
                version: "0.119.1",
                package: "@agentclientprotocol/claude-agent-acp@0.119.1",
                cmd: "claude-agent-acp",
                args: &[],
                env: &[],
                node_required: Some("22.0.0"),
            },
        },
        AgentType::Codex => AcpAgentMeta {
            agent_type,
            supports_mcp: true,
            name: "Codex CLI",
            description: "ACP adapter for OpenAI's coding assistant",
            // codex-acp moved from zed-industries (Rust binary) to the
            // agentclientprotocol org (TypeScript rewrite, npx-distributed).
            // 1.1.8 depends on `@openai/codex` ^0.145.0 and drives `codex
            // app-server`; since 1.0.1 it also resolves the resumed
            // `model_provider` from `~/.codex/config.toml` (#224), so codeg no
            // longer injects `MODEL_PROVIDER` to keep resumed sessions on the
            // custom provider. 1.1.0 (#263) reports `/goal` transitions as a
            // structured `session_info_update` (`_meta.codex.goal`) rather than
            // live agent text — see `crate::acp::codex_goal`. 1.1.3+ adds three
            // new live signals codeg handles in `connection::emit_conversation_update`:
            // `subAgentActivity` tool calls (#304, suppressed via
            // `is_codex_subagent_activity` — redundant with the collab capsule),
            // retryable turn errors (#289, `_meta.codex.error` → a transient
            // retry banner via `codex_retry_indicator`), and the
            // context-compaction lifecycle (#288, `_meta.contextCompaction` tool
            // call → a dedicated frontend card). 1.1.x also adds Plan mode: the
            // `collaboration_mode` config option (rendered by the generic
            // config-option path) and native `request_user_input`, delivered as
            // an ACP `elicitation/create` request — codeg advertises
            // `elicitation.form` for Codex and bridges the WHOLE form surface
            // (Plan-mode questions, MCP-server forms, MCP tool-call approvals)
            // in `handle_elicitation_request` / `question::classify_elicitation`.
            // 1.1.5 (#322) also widened codex-acp's MCP config filtering to
            // project `.codex` layers, which is why codeg forces
            // `DISABLE_MCP_CONFIG_FILTERING` (see `apply_codex_env_policy`) so
            // the injected `codeg-mcp` server always survives. 1.1.6 adds
            // steering (#309): `_session/steering` injects a user prompt into
            // the LIVE turn (initialize advertises `_meta.steering.supported`)
            // — codeg keeps codex on the MCP pull channel because 1.1.9 still
            // lacks the `promptRequired` idle opt-in
            // (`steering_prompt_required_min_version` → None; flipping it on
            // is a one-liner once a release implements the opt-in AND its
            // active `injected` path provably keeps the owning prompt pending
            // — claude's 0.64.0 didn't, see #934 in the fn comment). 1.1.7
            // (#326) emits Plan-mode plan
            // contents as a plain `agent_message_chunk`
            // (`_meta.codex.phase = "final_answer"`, no `<proposed_plan>` tags),
            // which the adapter's tag-splitter simply no-ops on — tagged output
            // from older codex still renders as the proposed-plan card. 1.1.8
            // (#351) gates Plan mode behind a review confirmation: when a plan
            // item completes while `collaboration_mode` is `plan`, codex-acp
            // sends a `session/request_permission` marked
            // `_meta.codex = {kind:"plan_review", planItemId}` whose `toolCall`
            // (`plan-review:<itemId>`, kind `switch_mode`, `rawInput.plan`) was
            // NEVER announced as a `tool_call` — codeg seeds it from the request
            // (see `is_codex_plan_review` / `handle_permission_request`) so the
            // follow-up `tool_call_update` has a card to merge into. On approval
            // codex flips the mode back to default (a mid-turn
            // `config_option_update`) and runs the implementation turn inside
            // the SAME `session/prompt`. 1.1.8 (#342) also hangs a structured
            // `_meta.permission = {version, changes[]}` on each permission
            // option, whose `changes[].description` codeg surfaces in the
            // permission card — the contract claude-agent-acp joined in 0.64.1
            // (#930), so that rendering is no longer codex-only. The
            // `clientCapabilities.plan` path (structured
            // `plan_update`s) does NOT apply: codeg does not advertise that
            // capability (see `build_client_capabilities`), so plans keep
            // arriving as `agent_message_chunk`s. That also makes 1.1.9 (#354,
            // which coalesces streamed plan snapshots to one `plan_update`
            // every 150ms and flushes them at item/turn/permission boundaries)
            // inert here — it only runs behind that capability, and its
            // dependency set is byte-identical to 1.1.8's. 1.1.9 still declares
            // no `engines.node`, so the 20.0.0 floor is retained.
            // 1.2.0 rewires two surfaces UNANNOUNCED in its release notes (the
            // #929/#930 pattern again; both tarball-verified): (a) `/goal`
            // transitions move to the provider-neutral
            // `session_info_update._meta.goal` snapshot the claude adapter
            // speaks since 0.66.0 — the legacy `_meta.codex.goal` key is GONE,
            // so codeg's initialize-pinned channel selection (SessionInfoUpdate
            // arm, connection.rs) is what keeps GoalCard alive from this
            // release on. The neutral snapshot collapses usageLimited/
            // budgetLimited into status "limited", adds paused/blocked,
            // carries createdAt/updatedAt in Unix ms and embeds controlMethod
            // "_session/goal" (actions [set, pause, resume, clear]; the old
            // "_codex/session/goal_control" name is kept as an accepted
            // alias). (b) It joins the JetBrains AIR extension (#383; aligned
            // to the final record shape in 1.3.0/#393, same wire as
            // claude-agent-acp 0.67.0 — see that entry): typed session
            // failures gated STRICTLY on the client advertising
            // `clientCapabilities._meta.jetbrains.air`, which codeg does
            // (`build_client_capabilities`). Advertising REPLACES the legacy
            // surfaces on the wire: `_meta.codex.error` (both willRetry
            // branches), warning/config-warning text chunks and dropped
            // deprecation notices all become AIR records (willRetry ⇒
            // severity "warning", terminal ⇒ "error" that deliberately stays
            // active; recovery is implied by turn progress, never published).
            // `codex_retry_indicator` therefore no longer fires on these
            // connections; severity-"warning" records take over the
            // retry-banner role (see the SessionFailure consumer in
            // connection.rs). #377 also normalizes cwd
            // filters for Windows session listing. 1.3.0 (#396) upgrades the
            // compaction lifecycle to the claude-aligned synthetic tool call
            // (kind "think", title "Compact conversation") whose meta is now
            // the versioned object `{contextCompaction: {version: 1}}` — the
            // `contextCompaction: true` boolean marker from 1.1.3 is gone
            // (the schema reserves trigger/preTokens/postTokens/durationMs/
            // error, but 1.3.0 emits none of them). The frontend predicate
            // (`src/lib/context-compaction.ts`) accepts both shapes: the Grok
            // bridge still synthesizes the boolean. #400 restores native
            // provider state after overrides (matters for BYO-provider model
            // switching). New in the bundle and fine on generic cards:
            // synthetic "Guardian Review" tool calls (kind "think") and
            // fuzzyFileSearch ids. Structured plan_update stays inert — its
            // gate is the TOP-LEVEL `clientCapabilities.plan`, which codeg does
            // not advertise. 1.3.0 still ships NO steering `promptRequired`
            // opt-in (tarball grep: zero hits ⇒ the arm below stays None) and
            // still declares no `engines.node`, so the 20.0.0 floor is
            // retained.
            // 1.4.0 is the codex half of the same AIR `agentFileChangeReport`
            // release as claude-agent-acp 0.69.0 and carries nothing else
            // (tarball-diffed: the only new string literals are that feature's
            // plus the `thread/fork` app-server method it is built on;
            // `@openai/codex` stays ^0.147.0, so the CLI and its native
            // team-of-agents surface are unchanged). codex implements the
            // audit by forking the thread (`approvalPolicy: "never"`,
            // `sandbox: "read-only"`, `ephemeral: true`) and running an extra
            // turn on the fork; claude uses a Stop hook plus a hidden
            // continuation. Either way it is an extra model round-trip per
            // prompt, and it is gated on a client advertisement codeg does not
            // make — see `build_client_capabilities` in connection.rs.
            // 1.6.0/1.6.2 (no 1.5.0 or 1.6.1 was published) add NO new modules
            // and nothing wire-visible: `@openai/codex` moves to ^0.148.0,
            // `thread/reverted` + `thread/queue/changed` join the adapter's
            // IGNORED-notification list (so they never reach a client), and
            // `misalignmentPolicyViolation` becomes a second codex error name
            // mapping onto the EXISTING `policy_denied` bucket —
            // `SESSION_FAILURE_POLICY` (the codex→AIR category/actions table)
            // is byte-identical to 1.3.0's, so the six-category vocabulary in
            // `AcpEvent::SessionFailure` is unchanged. The rest is logging.
            // 1.7.0 rebuilds the permission layer (`src/permissions/*`) and
            // redefines the three approval presets. Both are wire-visible:
            //
            // (a) Option-level `_meta.permission.changes[]` is GONE. Codex's
            // reason moves from `toolCall.title` (1.4.0's
            // `params.reason ?? "Permissions Request"`) to REQUEST-level
            // `_meta.permission = {version: 1, title, description?}`, with
            // `{version: 1, description}` on individual options (MCP
            // elicitation approvals only). Titles are now four fixed strings
            // ("Run command?" / "Allow network access?" / "Make edits?" /
            // "Grant permissions?") and the action itself is described through
            // standard ACP fields `parse_permission_tool_call` already reads
            // (`rawInput.command/cwd/url/additionalPermissions`, `locations`,
            // `content`). `handle_permission_request` hoists the request meta
            // onto the card so the reason survives; claude-agent-acp 0.69.0
            // still emits `changes[]`, so that parser stays. Codex's option
            // IDs were also renamed (`allow_for_session`,
            // `accept_execpolicy_amendment`, `apply_network_policy_amendment:N`
            // …) — inert here, codeg only echoes back the selected id — and
            // network deny amendments introduce codex's first `reject_always`
            // option kind, which `handle_permission_request` already maps.
            // `_meta.codex = {kind: "plan_review", planItemId}` is unchanged,
            // so `is_codex_plan_review` still fires.
            //
            // (b) `AgentMode`: the `read-only` preset's sandbox became
            // `workspaceWrite` (it was `readOnly`) and the presets are now
            // separated by a new `approvalsReviewer` axis — `read-only` =
            // "Ask for approval" (reviewer `user`), `agent` = "Approve for me"
            // (reviewer `auto_review`, i.e. a model decides which escalations
            // to show), `agent-full-access` unchanged. Each preset also gains
            // `_meta.kind` (`standard` / `auto_review` / `full_access`) on both
            // `SessionMode` and the `mode` config option. There is NO read-only
            // sandbox preset any more, which is why
            // `codex_initial_agent_mode` (commands/acp.rs) can no longer
            // promise to preserve one — see its doc comment.
            //
            // NOT adopted: native ACP subagent sessions (the draft subagent
            // RFD). The gate is bilateral — `clientCapabilities.subagents: {}`
            // or AIR `nativeSubagentSessions` — and codeg advertises neither,
            // so the lifecycle stays the legacy `subAgentActivity` tool call
            // whose shape (`_meta.codex.subagent = {threadId, path, activity}`)
            // is byte-identical to 1.4.0's. This entry used to call opting in
            // undeliverable because the schema crate could neither advertise
            // the capability nor deserialize `subagent_spawned` /
            // `subagent_state_update`. The v1 schema still carries neither (as
            // of 1.9), but that was never the blocker — a raw pre-dispatch
            // reader gets past it, as the AIR task frames show. What keeps it
            // out is that advertising DELETES the tool call codeg anchors the
            // sub-agent capsule on; `build_client_capabilities` records the
            // whole trade.
            // Likewise still not adopted: `agentFileChangeReport` (unchanged
            // since 1.4.0). `compaction_update` / `compaction_summary_chunk`
            // appear in the bundle but come from the vendored
            // `@agentclientprotocol/sdk` 1.4.0 SCHEMA only — codex-acp keeps
            // emitting the `contextCompaction` synthetic tool call, so the
            // compaction card is untouched. Steering still ships no
            // `promptRequired` opt-in (tarball grep: zero hits ⇒ the arm below
            // stays None), and there is still no `engines.node`, so the 20.0.0
            // floor is retained.
            //
            // 1.8.0 adds two modules (`src/SessionFork.ts`,
            // `src/TitleGenerator.ts`) and REMOVES no string literal, so every
            // surface above still holds. Its `initialize` response differs from
            // 1.7.0's by exactly one field — `sessionCapabilities.fork: {}` —
            // which is what `supports_fork` is derived from, so codex sessions
            // gain the fork entry point on this bump alone.
            //
            // (a) `session/fork` forwards to the app-server `thread/fork`, and
            // honours an AIR fork point in the request `_meta`:
            // `jetbrains.air.fork = {version: 1, messageId,
            // messageFingerprint?: "sha256:<64 hex>", messageOccurrence?: >=1}`.
            // It resolves the id against `thread.turns[].items[].id` (stripping
            // a `:segment:\d+$` suffix first), then falls back to hashing each
            // `agentMessage` text and taking the Nth match. Absent the block it
            // forks at the tail — codeg's current behaviour. claude-agent-acp
            // 0.73.0 reads the same block (messageId only), so ONE client-side
            // implementation covers both.
            //
            // (b) `TitleGenerator` runs an ephemeral thread on `gpt-5.6-luna`
            // with a JSON output schema for a 3–7 word title, then
            // `thread/name/set`; the resulting `thread/name/updated` surfaces as
            // `session_info_update.title`, which `acp::session_title` already
            // consumes. It tracks a three-state `sessionTitleSource`
            // (explicit / fallback / unset) and never overwrites a `/rename`.
            // 1.8.0 also publishes a fallback title (first user message, else
            // the thread preview) on load.
            //
            // (c) Chunks now carry the top-level ACP `messageId`
            // (`createAgentMessageChunk` / `createUserMessageChunk` /
            // `createAgentThoughtChunk`) — the id (a) wants back.
            //
            // (d) `@openai/codex` moves ^0.148 → ^0.152, four minors of core.
            // New app-server literals in the bundle include `writeStdin`,
            // `mcpServer/oauth/login`, `mcpServer/event/stream/notification`,
            // `modelProvider/authRecovery{Started,Completed}`,
            // `reauthenticationRequired`, `project/changed` +
            // `thread/project/updated`, `thread/realtime/item/*` and
            // `autoApprovalReview/strictReviewRequired`. None of them is
            // reachable over ACP today, but the jump is large enough that the
            // 1.7.0 approval-preset table above (sandbox/reviewer per preset)
            // must be re-audited against codex core before anything is derived
            // from it again.
            //
            // Still NOT adopted, unchanged from 1.7.0: native subagent
            // sessions and `agentFileChangeReport` (the AIR array is the same
            // three names). Steering still ships no `promptRequired` opt-in
            // (tarball grep: zero hits), and there is still no `engines.node`,
            // so the 20.0.0 floor is retained.
            //
            // 1.9.0 + 1.10.0 add exactly five wire methods between them (diff of
            // the two bundles' method literals: nothing was REMOVED), of which
            // three are internal app-server calls and two face the client:
            //
            // (a) 1.10.0 — AIR **`asyncTasks`**, and this is the bump's reason.
            // codex's background terminals (a shell the model leaves running,
            // e.g. via the `unified_exec` tool) now publish the same lifecycle
            // claude-agent-acp 0.73.0 does, so `build_client_capabilities` now
            // advertises the capability to Codex as well. It is purely
            // additive: `CodexBackgroundTerminalTasks` is constructed with
            // `enabled = clientSupportsAirCapability(…, "asyncTasks")` and every
            // method short-circuits on `isActive()`, so NOT advertising is
            // byte-identical to 1.8.0. Verified against a live 1.10.0 over
            // stdio, WITH and WITHOUT the advertisement — see the wire trace in
            // `build_client_capabilities`. The control run is the argument for
            // opting in: without it the launching `execute` tool call sits at
            // `in_progress` for the rest of the connection and codeg learns
            // nothing at all about the process behind it.
            //
            // (b) 1.9.0 — **`_auth/status_update`**, a connection-level (NO
            // `sessionId`) notification pushed unconditionally: once just after
            // the `initialize` response, then on each authenticate / logout /
            // session create, and on the app-server's `account/updated`. It is
            // NOT capability-gated in either direction; the agent only
            // ANNOUNCES it via `agentCapabilities._meta.authStatus = {}`. codeg
            // claims and drops it in `handle_auth_status_update` — see there for
            // why a silent drop is not an option.
            //
            // (c) 1.9.0 — `account/rateLimits/read` (internal): `/status` now
            // refreshes the rate limits before printing instead of showing
            // whatever the last turn happened to report, prints an extra
            // "individual spend limit" line, and flips the context line from
            // "N% left" to "N% used". All three are agent TEXT that codeg
            // renders as markdown — the whole repo has no `/status` parser
            // (`lib/codex-command-action.ts`, codeg's only codex-text reader,
            // handles tool-call titles and command-result envelopes, never a
            // slash-command's reply), so this is display-only.
            //
            // (d) 1.9.0 — `sessionState.lastTokenUsage` is reset when a turn
            // actually STARTS rather than when a prompt is received, so a prompt
            // that dies before its turn opens no longer blanks the last usage.
            // codeg reads `usage_update` frames and is unaffected.
            //
            // `thread/backgroundTerminals/{list,terminate}` are the app-server
            // half of (a) and never reach ACP. Steering STILL ships no
            // `promptRequired` opt-in (tarball grep: zero hits ⇒ the arm below
            // stays None), `agentFileChangeReport` / native subagent sessions
            // are still not adopted, and there is still no `engines.node`, so
            // the 20.0.0 floor is retained. `@openai/codex` moves ^0.152 →
            // ^0.153.3 (one minor plus patches).
            //
            // 1.11.0 is a SMALL bump — the whole bundle diff is +148/-63 lines,
            // and the literal-set delta is six strings in (`recommendedValue`,
            // `thread/turns/list`, `paginated`, `legacy`, `desc`, the version)
            // against three out (`GPT`, `Mini`, the version). Four changes reach
            // codeg:
            //
            // (a) AIR **`recommendedValue`** — the reason for the bump, and the
            // only new client-facing surface. `createSessionConfigOptions` now
            // attaches `_meta.jetbrains.air = {version: 1, recommendedValue}` to
            // the `model` option (the model codex marks `isDefault`) and to
            // `reasoning_effort` (the CURRENT model's `defaultReasoningEffort`).
            // The effort one therefore re-derives on a model switch, and it
            // arrives on the `session/set_config_option` RESPONSE rather than as
            // a separate `config_option_update` — measured live: switching
            // `gpt-6-astra` → `gpt-5.6-luna` moved the effort recommendation
            // `low` → `medium` while the model one stayed `gpt-6-astra`.
            // Both paths land in `map_session_config_option`. Bilaterally gated:
            // nothing is attached unless the client lists the string, which
            // `build_client_capabilities` does for BOTH AIR speakers —
            // claude-agent-acp implements the same capability from 0.76.0 (see
            // the claude entry (k), where it also retires the `default` row).
            // See `build_client_capabilities` for the live three-run trace and
            // why it is safe.
            //
            // (b) Model display names are REFORMATTED, and codeg shows them
            // verbatim. `MODEL_NAME_TOKEN_OVERRIDES` (gpt→GPT, mini→Mini,
            // codex→Codex, dashes kept) is replaced by `formatModelDisplayName`,
            // which STRIPS a leading `gpt-`, splits on `[-/]+` and title-cases
            // the rest. Measured on the same account: `GPT-6-Astra` /
            // `GPT-5.6-Sol` / `GPT-5.5` became `6 Astra` / `5.6 Sol` / `5.5`.
            // Non-`gpt-` names are untouched. This is display-only: the option
            // VALUES (`gpt-6-astra`, …) are unchanged, and the model picker
            // groups by value prefix (`lib/model-config-groups.ts`), so nothing
            // regroups — but the composer chip now reads `5.5` rather than
            // `GPT-5.5`, which is a deliberate upstream change, not a codeg bug.
            //
            // (c) `session/load` history now pages through `thread/turns/list`
            // (50/page, `sortDirection: "desc"`, `itemsView: "full"`, with a
            // repeated-cursor guard) whenever the thread reports
            // `historyMode: "paginated"`, instead of one `thread/read
            // {includeTurns: true}`. `session/resume`, `session/fork` and the
            // audit fork additionally pass `excludeTurns: true`, so the turns no
            // longer ride the resume response at all. codeg's codex sessions
            // take the resume path and do not drain a replay (see the "No drain"
            // note in connection.rs), so this is invisible to the timeline and
            // strictly cheaper on long threads.
            //
            // (d) A standalone MCP-elicitation tool call is now FINALIZED. When
            // codex falls back to `session/request_permission` for an
            // elicitation — a message-only form, or a `url` elicitation, both of
            // which codeg hits because it advertises `elicitation.form` but
            // deliberately not `elicitation.url` — 1.10.0 posted a `pending`
            // tool call and never updated it, leaving it pending for the life of
            // the connection. 1.11.0 answers with a `tool_call_update`
            // (`completed`, `rawOutput: {action}`) and the request now carries a
            // `title` ("MCP tool call approval" / "Question from MCP server" /
            // "MCP server requests to open a URL") plus `rawInput.description`.
            // Pure gain for codeg's permission card and tool-call row; no client
            // change needed.
            //
            // Everything else holds: no literal was removed except the two
            // model-name tokens, steering still ships no `promptRequired`
            // (tarball grep: zero hits), `agentFileChangeReport` and native
            // subagent sessions are still not adopted, there is still no
            // `engines.node` (so the 20.0.0 floor stays), and `@openai/codex`
            // moves ^0.153.3 → ^0.153.4 (a patch).
            //
            // 1.12.0 is a MUCH bigger bump than 1.11.0 — +624/-599 bundle lines
            // — and unlike that one it carries a REGRESSION for codeg as well as
            // gains. Five deltas, in descending order of what they cost us:
            //
            // (a) **`request_user_input` was reshaped**, and reading it the old
            // way is not cosmetic. `buildUserInputRequest` swapped its two
            // strings — `title` was the short tab header and `description` the
            // question; now `title` IS the question and `description` the
            // header (emitted only when the model supplied one). codeg reads
            // `description`-first, so the card would have shown a codex ask
            // BACKWARDS: on a single-question ask there is no tab strip, so the
            // only thing on screen would be the header ("Approach") and the
            // question itself would never be displayed. The companion field
            // moved too: `<id>__other` / `_meta.codex.isOtherAnswer` (titled
            // "Other") became `<id>_note` / `_meta.codex.role = "user_note"`
            // (titled "Additional answer or note"), so codeg's companion skip
            // missed it and rendered it as a duplicate question; and an
            // `isOther` question's `oneOf` now ends with an injected "None of
            // the above" pointing at that hidden note field. `question.rs`
            // handles all three.
            //
            // Which reading applies is decided from the RUNNING adapter's
            // `agentInfo.version`, not from the pin: launch prefers a
            // PATH-resolved install, and a custom pinned version is supported
            // (`supports_custom_version`), so an older codex-acp keeps the old
            // reading for every form — not just the ones carrying a companion
            // marker. See `codex_user_input_shape` in connection.rs (pinned once
            // at initialize, exactly like the native-steering version gate) and
            // `CodexUserInputShape` in question.rs for the fallback ladder when
            // an adapter reports no version.
            //
            // WHETHER any of it applies at all is a separate gate, and a
            // stricter one: `ElicitationPeer`, taken from the connection's agent
            // type. codeg advertises `elicitation.form` to DeepSeek too, and
            // either adapter can relay an arbitrary MCP server's form down the
            // same handler, so the parser may not decide "this is codex" from
            // `_meta.codex.*` in the payload — `_meta` is an open namespace and
            // the ACP spec says as much. Off a codex peer, the orientation flip,
            // the companion skip and the injected-option filter are all dead
            // regardless of what the form carries.
            //
            // Two more deltas of the same rework need no client change: every
            // question is now in `required` (codeg's card requires an answer or
            // a decline either way), and the request `message` is the constant
            // "Codex needs your input to continue." instead of the single
            // question's text — which codeg drops on the Questions path and
            // never displayed.
            //
            // (b) The AIR **`agentFileChangeReport`** is no longer a model
            // round-trip. 1.4.0–1.11.0 answered it by forking an ephemeral
            // read-only thread and asking a model to list the changed paths
            // (`AgentFileChangeReportBudget`, a 30s budget, interrupt/unsubscribe
            // plumbing); 1.12.0 deletes all of that and parses the
            // `turn/diff/updated` unified diff instead, buffered per turn behind
            // the same capability gate (`collectTurnDiffs`), 8MiB cap. codeg
            // still does not advertise it, and the cost half of that decision is
            // now moot — but the coverage half got STRONGER, not weaker: the
            // report hard-codes `uncertainty` to "Codex turn diffs may omit
            // same-content renames and changes made outside apply_patch,
            // including shell commands, version-control commands, generators,
            // and child processes", i.e. it is now explicitly narrower than the
            // model audit it replaced, and far narrower than the recursive
            // `notify` watcher codeg already runs. See `build_client_capabilities`.
            //
            // (c) **`diffStats`** — a new AIR key, and the only one here that is
            // NOT capability-gated: `withAirMeta(…, AIR_DIFF_STATS_KEY, …)` is
            // called unconditionally on every add/update/delete file-change
            // `_meta` (`{version: 1, added, removed}`, derived from the real
            // patch hunks; `null` and therefore omitted when the patch does not
            // parse). So it already arrives, and codeg already ignores it —
            // deliberately. The edit card's collapsed "+N −M" and its expanded
            // diff body are held to a hard per-input parity contract
            // (`exceedsLineDiffBudget`, one shared budget across
            // `estimateChangedLineStats` and `generateUnifiedDiff`), and codex
            // ships FULL old/new file text in the ACP `Diff` block, which codeg
            // re-diffs itself. Taking the agent's hunk counts for the header
            // while the body stays codeg's own re-diff is exactly the drift that
            // contract exists to prevent. claude-agent-acp 0.78.0 shipped the
            // same key from the other direction (claude entry (r)) — per
            // structuredPatch hunk rather than per file — and is declined for
            // the same reason.
            //
            // (d) ACP **`tool_call.name`** is now populated: `exec_command` /
            // `write_stdin` for unified-exec command executions (an `agent` or
            // `userShell` source stays unnamed), `view_image`,
            // `request_permissions`, and `<namespace><tool>` for dynamic tool
            // calls — on the live stream, the completion updates, the permission
            // request and the `session/load` function-call replay alike. When
            // this was written the schema crate codeg pinned (0.11.x) dropped
            // the field; schema 1.9 types it as a stable `ToolCall::name`, so
            // reading it no longer takes a raw reader — but it is still not
            // read, because it adds nothing: every surface it names is one
            // codeg already classifies from `kind` + `title` — command
            // executions are `kind: "execute"` with the command as the title,
            // `view_image` is `kind: "read"` with a resource_link, and a dynamic
            // tool call's title already IS the tool name (`name` only adds the
            // namespace prefix, which codeg does not render). MCP tool calls,
            // the one place an exact name would help, get NO `name` at all —
            // they keep `mcp.<server>.<tool>` plus `_meta.is_mcp_tool_call`.
            //
            // (e) `@openai/codex` ^0.153.4 → **^0.154.0**, one minor. The model
            // set is unchanged (the same 11 slugs), but every `ModelInfo` gains
            // `supports_experimental_context`, a STRICT bool — so it joins
            // `BOOL_FIELDS` in `codex_model_catalog.rs`, because a stored
            // override holding a string there would take the whole generated
            // catalog down and make every model vanish. All seven enum variant
            // sets re-probed against the 0.154.0 binary: unchanged. The bundled
            // offline snapshot is regenerated from it (0.153.4's is still
            // ACCEPTED by 0.154.0 — the new field defaults — so this is
            // freshness, not a gate).
            //
            // Everything else holds: steering still ships no `promptRequired`
            // (tarball grep: zero hits), native subagent sessions are still not
            // adopted, `recommendedValue` is untouched, and there is still no
            // `engines.node`, so the 20.0.0 floor stays. One config delta needs
            // no action: `forceGitRootTurnDiffPaths` now pins
            // `features.cwd_relative_turn_diffs = false` in the merged config so
            // turn-diff paths are git-root relative — codeg writes no such key
            // (repo grep: zero hits) and reads no turn diff.
            //
            // 1.13.0 is six upstream changes (#515, #523, #525, #528, #531,
            // #532) and ships the SAME two capabilities claude-agent-acp 0.81.0
            // did, in the same week and behind the same two typed client
            // capabilities — `@agentclientprotocol/sdk` moves 1.4.0 → 1.5.0 on
            // both. `engines` is still absent, so the 20.0.0 floor stays.
            //
            // (f) Session Notices (#532) and ACP session compaction (#515) are
            // both TAKEN, the way the claude entry's (aa) and (p) describe —
            // advertised through `clientCapabilities.session.notices` /
            // `.compaction` (typed `ClientSessionCapabilities` members since
            // schema 1.9; grafted onto an untyped `initialize` before that) and
            // read back before the typed pipeline. Probed live over stdio
            // against 1.13.0 alongside claude: handshake accepted, `initialize`
            // response byte-identical to the withheld run.
            //
            // What codex adds to the claude-side note is the LIST of what
            // moves: with notices on, config warnings, deprecation notices,
            // plain warnings, model rerouting and the legacy `thread/compacted`
            // advisory all leave the channels codeg reads today for `notice`
            // updates. Two of those are a straight UPGRADE rather than a
            // trade, because their current channel is not a surface at all:
            // `modelRerouted` is a THOUGHT chunk today (it pollutes reasoning
            // with "Model rerouted from X to Y"), and a deprecation notice
            // reaches a client only through AIR. The rest become toasts, same
            // as claude's — except codex's post-compaction "multiple
            // compactions" warning, which the frontend drops because the
            // compaction card already covers it.
            //
            // Compaction is where codex gains most. Its legacy call carries
            // none of the reserved fields (the card's full label was only ever
            // reachable on claude), it cannot express a failed or interrupted
            // compaction at all, and `thread/compacted` "cannot distinguish
            // multiple compactions within one turn" (upstream's own words).
            // `compaction_update` fixes all three and adds history-position
            // replay — and `session_compaction_event` translates it back into
            // the legacy `_meta.contextCompaction` shape, so none of that costs
            // the card a line.
            //
            // (g) **codeg now reads codex's terminal output channel** (#528 is
            // what made this legible, but the channel itself is older). codex
            // has always had pi's #519 shape and codeg never noticed, because
            // codex ALSO repeats the output as `rawOutput` at the end:
            // `createTerminalCommandEvent` names a terminal by the item's own id
            // (codeg never created it — every poll misses and ages out at
            // `TERMINAL_POLL_MISSING_LIMIT`), and the real output streams as
            // `_meta.terminal_output_delta` deltas that codeg dropped on the
            // floor. So a codex shell card sat on the `[Terminal: …]`
            // placeholder for the whole command and then filled in at once.
            // `hosted_terminal_*` in `connection.rs` now covers codex alongside
            // pi: the placeholder block is stripped, the call is kept out of the
            // terminal poller, the deltas bridge onto `raw_output`, and the
            // duplicate cumulative `rawOutput` is dropped for those calls.
            //
            // The client capability #528 adds IS advertised (codex only; see
            // `build_client_capabilities`). `resolveTerminalOutputMode` already
            // returns `terminal_output_delta` by DEFAULT, so the streaming above
            // needed nothing on the wire; what the flag buys is that
            // `completeCommandExecutionEvent` stops repeating the whole
            // aggregated output as `rawOutput`, which codeg used to parse only to
            // discard. It was first held back for the `search`/`listFiles`
            // cards, on the premise that they render from the
            // `{formatted_output, exit_code}` envelope — but that premise was
            // already half gone: codex forwards `outputDelta` for EVERY command,
            // so any command action that prints something reaches its card
            // through the same bridge, as plain text, and the envelope only ever
            // spoke for a command that printed nothing. With the flag, that one
            // completes as a bare status with no exit code anywhere
            // (`terminal_exit` is for shell commands only), and the single
            // reader that needed one — grep's "No matches", rg's exit 1 — now
            // reads the live `failed`-with-no-output shape instead
            // (`isGrepNoMatchResult`).
            //
            // (h) `@openai/codex` ^0.154.0 → **^0.155.1** (caret on a 0.x minor
            // pins it inside 0.155.x, so this does not drift to 0.156.0). Two
            // models are RETIRED — `gpt-5.2` and `gpt-5.4-mini` — taking the
            // catalog from 11 slugs to 9; the bundled offline snapshot is
            // regenerated from the 0.155.1 binary. This is the removal case
            // `types.ts` calls a *ghost* (a stored per-conversation override
            // naming a slug the catalog no longer lists), which is handled
            // there and needs nothing here. No new fields on `ModelInfo`; the
            // re-probe against the 0.155.1 binary did turn up two strict
            // booleans `BOOL_FIELDS` had never covered
            // (`node_repl_auto_review_required` / `node_repl_disabled`, both
            // already in 0.154), which it now does.
            //
            // (i) Three fixes that arrive free. A root turn that fails or is
            // interrupted now closes ALL child sessions rather than only the one
            // whose thread id matched (`closingChildSessions`), and `wait()`
            // returns `"timed_out"` so the caller finalizes pending child
            // updates before closing them — both of which used to leave codeg's
            // collab capsules hanging. `/compact` now reports a real turn
            // (`onTurnStarted` + a returned `turn/completed`) instead of
            // resolving with nothing. `thread/attachment/updated` and the
            // `ThreadAttachment*` app-server v2 types are new upstream surface
            // the adapter itself maps to nothing (`return null`), and
            // `FeedbackUploadResponse.promptHash` belongs to a feedback upload
            // codeg does not drive.
            //
            // 1.13.1 is one upstream change (#541): `@openai/codex` ^0.155.1 →
            // **^0.156.1** (a caret on a 0.x minor, so it stays inside
            // 0.156.x). The adapter's own code moves by a single function (see
            // (l)), and the `initialize` response to codeg's handshake matches
            // 1.13.0's field for field apart from the version (both probed
            // live over stdio). `engines` is still absent, so the 20.0.0 floor
            // stays.
            //
            // (j) **GPT-6 Sol and GPT-6 Luna** (the 0.156.1 hotfix) take the
            // catalog from 9 slugs to 11, and every GPT-5.x entry now points an
            // `upgrade` block at one of them (5.6 Luna → gpt-6-luna, the rest →
            // gpt-6-sol; 5.4's retirement stub aimed at 5.6 Terra before),
            // which codex's TUI raises as a migration prompt. Live on a
            // throwaway `CODEX_HOME`, the `model` option reads
            // 6 Astra / 6 Sol / 6 Luna / 5.6 Sol / 5.6 Terra / 5.6 Luna / 5.5,
            // and switching to gpt-6-sol re-derives the effort recommendation
            // to `medium`. The offline snapshot is regenerated from the 0.156.1
            // binary; a custom cloned from a GPT-5.x base still gets `upgrade:
            // null`, which `expand_to_catalog` has always forced and which is
            // now load-bearing (a test pins it). The model-provider placeholder
            // moves to the new pair.
            //
            // Two catalog keys are new to the snapshot.
            // `supports_reasoning_effort_updates` is a strict boolean on every
            // entry, so it joins `BOOL_FIELDS` — a string or a `null` there
            // takes the whole generated catalog down (probed on the binary,
            // which also re-confirmed every enum set). `default_service_tier:
            // "priority"` on the two GPT-6 models is the TUI's client-side
            // default (`effective_service_tier` uses it only when the user
            // configured no tier). codex-acp never reads `defaultServiceTier` —
            // its Fast option follows the thread's `serviceTier` — and live,
            // after switching to gpt-6-sol, `fast-mode` stays `off`. A custom
            // cloned from either GPT-6 model inherits the key along with
            // `service_tiers`; only the TUI would act on it.
            //
            // (k) Inert: codex 0.156 retires the `friendly` / `pragmatic`
            // personality styles and removes the deprecated `thread/rollback`
            // API (a legacy `thread_rolled_back` rollout record still parses).
            // codeg exposes no personality, never calls the API, and
            // `parsers::codex` has never read the record. `ThreadResumeResponse`
            // gains `collaborationMode`, which 1.13.1 does not read: its
            // `collaboration_mode` option still comes from the
            // `thread/settings/updated` cache.
            //
            // (l) Rollout and replay shapes. A user image can now be a FILE
            // reference — `input_image` with `file_id` instead of `image_url`,
            // and `user_message` gains `file_ids` / `image_order` — which only
            // a client uploading to the Files API produces; codeg sends inline
            // and local images. `parsers::codex` skips an image with no inline
            // data (an image-only turn still renders as "Attached resources").
            // The adapter's one code change renders such an input as
            // `image:<fileId>` text in `session/load` replay (and audio /
            // mention inputs as nothing), which never reaches codeg: codex
            // sessions are resumed without draining a replay. The other new
            // fields (`root_turn_id`, MCP `turn_id` / `mcp_app_ui`,
            // `disabledPluginIds`, `availableAccessPrograms`, MCP
            // `serverCapabilities`) are additive, and the parser reads rollouts
            // as untyped JSON.
            //
            // 2.0.0 is the codex half of the AIR contract claude-agent-acp
            // 0.82.0 shipped the same day (#530, the reason for the major),
            // plus #480, #517, #536, #550 and three `@openai/codex` bumps
            // (^0.156.1 → **^0.158.0**). `engines` is still absent, so the
            // 20.0.0 floor stays. Measured like the claude side: both versions'
            // own scenario harness (33 scenarios, a mocked app-server) re-run
            // with codeg's exact `clientCapabilities` and diffed.
            //
            // (m) The AIR tool-call contract (#530), codex side
            // (`crate::acp::air_contract` unless named otherwise):
            //   * `_meta` merge: codex leaves an unchanged TOP-LEVEL `_meta` key
            //     off an update (`ToolCallReports`); same ledger as claude, with
            //     codex's whole-key rule.
            //   * `_meta.codex.subagent` and `_meta.codex.collaboration` go to NO
            //     client. A `subAgentActivity` is recognised by its `rawInput`
            //     (`{agentThreadId, agentPath, activityKind}`, on every version)
            //     and its bare-status follow-up by id (`codex_activity_calls`).
            //     The collab card never read the meta — it keys on the input's
            //     three thread keys, still there — and `rawInput.status` is gone,
            //     but the capsule's state comes from the ACP status.
            //   * plan review: `_meta.codex.{kind, planItemId}` gone. Recognised
            //     by its `plan-review:` id (`codex_plan_review_meta`), which also
            //     writes the legacy marker onto the seeded card the frontend
            //     names by it.
            //   * `_meta.permission` (request and option level) → `_meta.
            //     jetbrains.air.permission`; `_meta.commandAction` →
            //     `jetbrains.air.commandAction` (`is_config_option_state_command`);
            //     the goal → `jetbrains.air.goal`; `_meta.codex.phase` →
            //     `jetbrains.air.phase` (codeg reads no chunk `_meta` live).
            //   * fileChange: ONE diff block PER HUNK — context and changed lines,
            //     no line numbers — for EVERY client; 1.13.x read the file and
            //     sent its whole old and new text in one block. Keyed by path,
            //     `synthesize_edit_input_from_diffs` kept only the last hunk; it
            //     joins them now. And codex TAKES `diffPatch`
            //     (`build_client_capabilities`): one exact Git patch per file,
            //     headers rewritten to absolute paths (`diff_block_payload`), so
            //     the edit card gets its real hunk positions back.
            //   * a read/search/list command action has no terminal: search and
            //     list output arrives as a `rawOutput` STRING at completion, and
            //     a read-file action's not at all (a viewed file). codex has no
            //     raw stream to recover it from; the live card shows the path,
            //     the reloaded rollout the text.
            //   * stdin is `_meta.terminal_input` instead of a `\n<stdin>\n`
            //     output delta — bridged as that delta
            //     (`hosted_terminal_output_delta`).
            //   * a web search's `rawInput` is `{query, action}`, no `type:
            //     "webSearch"` — `is_codex_web_search_input` reads both shapes,
            //     or the context ring would read a search's usage as occupancy.
            //   * a dynamic tool's result now lands in `content`, image
            //     generation drops its `rawOutput`, a Guardian review regroups
            //     its content — generic cards absorb all three.
            //   `rawInputRendering` stays OUT: it removes the question text a
            //   message-only MCP elicitation's permission card shows.
            //
            // (n) #480 restores the read-only sandbox under `read-only` and adds
            // a `workspace-write` preset ("Workspace access": writable, every
            // escalation to the user); `agent` is now "Auto review". See
            // `codex_initial_agent_mode`, which maps a workspace-write config to
            // the new preset (an older adapter falls back to `agent`, the old
            // answer), and the Codex panel copy. A composer preference saved as
            // `read-only` under 1.7–1.13 now means a real read-only sandbox —
            // stricter, never looser, so it is left alone.
            //
            // (o) #550: an auth failure is ONLY `authRequired` now — no session
            // failure, no chat text — handled as claude's (jj).
            //
            // (p) #517 `_meta.mcpStartupAwaitTimeoutMs` (opt-in wait on new /
            // resume / fork for the REQUESTED MCP servers to settle) is not
            // sent. It would close codex's first-turn race against a slow
            // server, but it waits for every forwarded server, the user's slow
            // npx ones included, on the session-creation path — worth taking
            // only with evidence that the race bites.
            //
            // (q) #536 (acp-tck conformance), all free: resume / load / delete
            // of a never-prompted session no longer fail with "no rollout
            // found", `session/load` waits out a running title generation, and a
            // cancel that lands before the turn is interruptible now cancels.
            //
            // (r) `@openai/codex` 0.158.0 deletes the hidden `gpt-5.4` stub (11 →
            // 10 slugs) and adds no `ModelInfo` field; the offline snapshot is
            // regenerated and the strictness re-probed (`codex_model_catalog.rs`).
            //
            // 2.0.1 is two upstream changes (#562, #565), both `@openai/codex`
            // bumps: ^0.158.0 → **^0.159.1**, which a fresh install resolves to
            // 0.159.2 (a Windows console fix; its bundled catalog is
            // byte-identical to 0.159.1's). `engines` is still absent, so the
            // 20.0.0 floor stays. The adapter's own code moves by one table row
            // (see (v)): its scenario harness (33 scenarios, a mocked app-server)
            // replays byte-identically under codeg's exact `clientCapabilities`
            // on both tags, and the live `initialize` response matches 2.0.0's
            // field for field apart from the version.
            //
            // (s) **GPT-6.1 Sol** (0.159.1) is codex's new DEFAULT: priority 1,
            // ahead of GPT-6 Astra, taking the catalog from 10 slugs to 11. Live
            // on a throwaway `CODEX_HOME` in codeg's bound-provider shape, a
            // fresh `session/new` opens on `gpt-6.1-sol` (2.0.0: `gpt-6-astra`),
            // the AIR `recommendedValue` follows, and the `model` option reads
            // 6.1 Sol / 6 Astra / 6 Sol / 6 Luna / 5.6 Sol / 5.6 Terra /
            // 5.6 Luna / 5.5. A session with neither a root `model` nor a saved
            // composer pick to replay moves with it — so a gateway that does not
            // serve the new slug refuses such sessions until a model is picked.
            // Its recommended effort is `low` (6 Sol's is `medium`). No
            // `ModelInfo` field was added; the offline snapshot is regenerated
            // from the 0.159.2 binary and the strictness re-probed
            // (`codex_model_catalog.rs`).
            //
            // (t) The catalog's FILE order stopped being priority order: GPT-6.1
            // Sol sits second in `models.json`, and in `debug models --bundled`,
            // behind GPT-6 Astra's priority 2. codex sorts by priority, but
            // codeg's generated `model_catalog_json` renumbered the officials by
            // position — a user with custom models or removed officials would
            // have got 6 Astra ahead of 6.1 Sol, and as the default. Both catalog
            // loaders now sort (`codex_model_catalog::sort_by_priority`), and so
            // do the expansion and the root-`model` fallback.
            //
            // (u) That generated catalog is a whole-table replace which codeg
            // only rewrote on a settings save, so those same users would not
            // have seen GPT-6.1 Sol at all after upgrading. Installing or
            // upgrading codex-acp now refreshes the official catalog from the
            // codex it drives and re-expands codeg's catalog from its stored
            // intent (`resync_codex_generated_catalog` in commands/acp.rs).
            //
            // (v) Inert or not adopted. A live stdio diff shows one more change:
            // the `$plugin-creator` skill command is gone (0.159.0 removed the
            // bundled skill; codeg never referenced it). `tooManyDenials` joins
            // the error table as `provider_error` — the typed cause 0.159 gives
            // its Guardian circuit breaker behind the opt-in
            // `auto_review.circuit_break_action = "strict"`, which codeg does
            // not write. Strict mode puts it on an INTERRUPTED turn's `error`
            // and sends no `error` notification, while `handleFailedTurn`
            // reports FAILED turns only, so codeg sees no typed failure from it
            // either way; the rollout's `turn_aborted` gains the same optional
            // `error`, and `parsers::codex` does not read `turn_aborted`.
            // `features.instant_interrupt` (new input preempting a streaming
            // response) is `Stage::UnderDevelopment` — "not ready for external
            // use" — so it stays off. Item anchors for `thread/items/list` and
            // the single-server `serverName` filter on `mcpServerStatus/list` are
            // new app-server parameters the adapter does not send (it pages with
            // opaque string cursors and lists every server). `.aws` directories
            // under a writable root are now protected by the sandbox: stricter,
            // never looser.
            //
            // 2.1.0 is two fixes, #570 and #564. Its changelog also lists #552
            // "ACP v2 support" — the reason for the minor — but #573 reverted
            // it before the release, so the tag's source differs from 2.0.1's
            // by the two fixes alone; when #552 lands again it needs its own
            // measurement. Dependencies are unchanged (`@openai/codex`
            // ^0.159.1, which a fresh install now resolves to 0.159.3: a
            // TUI-only backport whose `debug models --bundled` output is
            // byte-identical to the snapshot), and `engines` is still absent.
            // Live over stdio with codeg's exact `clientCapabilities`, the
            // `initialize` and `session/new` responses and every frame after
            // them match 2.0.1's apart from the version.
            //
            // (w) #570, `request_user_input` for AIR clients, which codeg is.
            // An `isOther` question no longer gets the synthetic "None of the
            // above" choice, its note field gains
            // `_meta.jetbrains.air.customAnswer: true`, and a choice-field
            // string that matches no option is the user's own answer, handed
            // to codex as `["None of the above", "user_note: <text>"]` —
            // codex's own encoding, the one its TUI writes for "Other". codeg
            // already sent the card's "Other" text that way (main field,
            // verbatim), so the round trip needs nothing. What changed is the
            // reloaded rollout: 2.0.1 handed codex `["<text>"]`, and the pair
            // would have read back as two picks, so the frontend's
            // `parseCodexAnswers` decodes it to the text. The same decode reads
            // answers given in codex's TUI, which writes notes the same way.
            // The marker is a bare `true` here and `{questionId,
            // isCustomAnswer: true}` on claude; `question::
            // is_custom_answer_property` reads both. Recorded off the adapter's
            // own handler driven with codeg's capabilities, on both tags.
            //
            // (x) #564: a `session/load` / `session/resume` of a thread another
            // app-server holds — the Codex app, the CLI, an IDE extension, or
            // codeg's own forking connection — fails with -32600 and
            // `data.reason: "thread_active_writer"` instead of a -32603
            // carrying codex's raw text. `classify_session_load_error` keys the
            // `session_busy` banner on the reason; the text match stays for
            // older adapters, and the banner copy now names both kinds of
            // holder (it named only the fork). Reproduced live on both tags
            // with two adapter processes on one `CODEX_HOME`; once the holder
            // exits, the same load succeeds, so the banner's Reload recovers.
            // codeg's own forking connection no longer holds on until it
            // exits: it closes the parent right after the step that resumes
            // the child (`connection::close_forked_parent`), and codex then
            // unloads the thread after `thread_unload_delay_secs` (60 by
            // default). Live on 2.1.0, the sibling's load succeeded 61 s after
            // the close, at once with the delay set to 0, and never without
            // the close.
            //
            // 2.1.1 is three fixes, #572, #577 and #571. Dependencies are
            // unchanged (a fresh install still resolves `@openai/codex`
            // 0.159.3) and `engines` is still absent; the published bundle
            // differs from 2.1.0's by the three fixes and the version. Measured
            // live over stdio with codeg's exact `clientCapabilities` against a
            // scripted Responses server: a plain turn's frames match 2.1.0's
            // apart from the version, and each fix shows up as below.
            //
            // (y) #572: when codex's turn error is a service error envelope —
            // `{"type":"error","status":4xx|5xx,"error":{"type":…,"message":…}}`
            // with one of nine known error types, the body codex passes on
            // verbatim for an HTTP 400 — the `sessionFailure` title (and the
            // legacy text chunk codeg does not get) carry `error.message`
            // instead of the JSON. codeg shows the title as sent, so the
            // banner reads the sentence with no change here. Live, a 400 with
            // that body ends the prompt `end_turn` with the failure on its
            // `_meta`, titled with the JSON on 2.1.0 and with the message on
            // 2.1.1. The adapter leaves one place undecoded: a failed
            // compaction's `error` (`compaction_update`), which the compaction
            // card shows. Live, a compaction whose request got that 400 put the
            // JSON on the card beside the readable banner, so codeg reads the
            // card's error down itself (`acp::service_error`, the adapter's
            // rule ported, with JavaScript's idea of a blank message; only a
            // body escaping a lone surrogate, which serde_json refuses, stays
            // as written).
            //
            // (z) #577: the `request_user_input` note field also carries the
            // root `_meta._askUserQuestionCustomAnswer: true`, because released
            // AIR builds read only that key. `question::
            // is_custom_answer_property` now reads a bare `true` under either
            // key. Recorded live (plan mode, a model that calls the tool), the
            // form differs from 2.1.0's by that key alone, and codex is handed
            // the same answers on both: `["Run tests"]` for a pick,
            // `["None of the above", "user_note: <text>"]` for typed text.
            //
            // (aa) #571: `session/load` replays the attachment envelope the
            // Codex desktop app writes into a user message (`# Files mentioned
            // by the user:` … `## My request:`) as one `resource_link` per file
            // plus the request text, and a native local image, audio file or
            // file mention as a `resource_link`. codeg never renders that
            // replay (the transcript comes from the rollout), so
            // `parsers::codex` decodes the same envelope itself
            // (`parsers::codex_desktop_attachments`): each file becomes the
            // link codeg renders any attachment as, a badge plus a chip, with
            // the request after it. It also reads the early desktop marker
            // `## My request for Codex:`, which 2.1.1 replays as text. Live on
            // both tags: 2.1.0 replays either envelope as one text block, 2.1.1
            // splits the current one and leaves the early one whole. Across a
            // local corpus of 4,137 rollouts, the one message that decodes is
            // the one desktop envelope in it.
            //
            // 2.2.1 follows 2.2.0, which was tagged but never published to
            // npm. `@openai/codex` moves ^0.159.1 → **^0.160.1** (a fresh
            // install resolves 0.160.1), whose `debug models --bundled` output
            // is byte-identical to 0.159.3's, so the offline snapshot stands;
            // `engines` is still absent. Under codeg's exact
            // `clientCapabilities` the adapter's 33-scenario harness differs
            // between the tags only by two AIR capabilities in `initialize`
            // ("customInstructions", "codexHooks") and the `/mcp` entry of (ee).
            // A live plain turn and shell turn add to those only the `$skill`
            // paths of (ee) and the prompt response's `usage` of (ff).
            //
            // (bb) **Node 20.3.0 floor.** 2.2.1 calls `AbortSignal.any` on every
            // `session/prompt`, and Node has it from 20.3.0: live on Node
            // 20.2.0 every prompt fails with -32603 "AbortSignal.any is not a
            // function", while 2.1.1 runs there. `node_required` is 20.3.0, and
            // the diagnostics page now compares the whole version, as the
            // launch preflight always did.
            //
            // (cc) **The app-server is supervised for every client** (#590,
            // #604). Up to 2.1.1 a dead `codex app-server` left the adapter up
            // but useless: a turn in flight never answered (a cancel did not
            // help), an open permission card was never withdrawn, every later
            // prompt ended in an internal-error failure and every open failed
            // with "Connection is disposed." until codeg respawned the adapter.
            // Now a turn in flight settles at once, `end_turn` with a
            // `connection` `sessionFailure`, its open tool calls failed and its
            // permission requests withdrawn by `$/cancel_request` (all of which
            // codeg already renders), and the next request restarts the
            // app-server and reopens the session. A request that meets the loss
            // fails with code 1001 and `data.restartable`
            // (`connection::codex_app_server_lost`). A restartable loss costs
            // that request only. An unrestartable one (a session that never
            // reached disk, #604; the crash-loop guard after 5 crashes in 5
            // min; a thread whose open crashed the app-server twice) ends the
            // connection, since every later prompt would fail the same way. On
            // an open, either kind now raises the `session_unavailable` banner
            // instead of the `session/new` fallback, which 2.2 lets succeed on
            // the restarted app-server and which would orphan the history. All
            // measured live by SIGKILLing the app-server, bar the refused
            // thread, which is read from the source.
            //
            // (dd) A fork stays subscribed (#590), so it takes a prompt at once.
            // codeg's resume after the fork is redundant on 2.2 but harmless
            // (measured: fork → resume → close the parent → prompt works on
            // both tags) and stays for older adapters. The fork still never
            // releases the parent, so `close_forked_parent` stays as well.
            //
            // (ee) `/mcp` (#579) reports each server's live status in markdown
            // and takes `reconnect`, which its entry now names as the input
            // hint `[reconnect]`. Every status read briefly starts one more copy
            // of each session MCP server, codeg-mcp included, which is harmless:
            // codeg-mcp opens its socket on `tools/call` only. `$skill` commands
            // carry their SKILL.md path in `_meta.jetbrains.air.skillPath`,
            // which codeg does not show.
            //
            // (ff) Inert for codeg. #587 reports the servers config.toml
            // replaces only when `DISABLE_MCP_CONFIG_FILTERING` is not "true",
            // and `apply_codex_env_policy` sets it. That has to stay: codeg
            // forwards config.toml's servers under their own names, and each
            // would otherwise come back as a failed `mcp__<name>__startup` card.
            // #588's hook trust needs `CODEX_CONFIG.hooks` (and cross-spawn a
            // Windows `CODEX_PATH`), neither of which codeg sets. #546's custom
            // instructions are read from `session/new`'s `_meta` only (they
            // become the thread's developer instructions and persist in the
            // rollout), which codeg does not send. #594 changes `authenticate`,
            // which codeg never calls for codex. The session index (#590) needs
            // the `sessionIndex` capability, as on claude (lll). The prompt
            // response's `usage` now sums the whole prompt and reports
            // `cachedWriteTokens`; codeg reads neither, and the context ring
            // follows `usage_update`, which is unchanged.
            //
            // (gg) codex 0.160 itself. The rollout gains one record, a
            // developer-role `<content_filter_guidance>` message after a
            // response a content filter blocked, which `parsers::codex` skips
            // like every developer message; the app-server protocol and the
            // persisted formats are otherwise unchanged. The catalog's new
            // `model_messages.content_filter_guidance` is strict
            // (`codex_model_catalog::model_messages_override_is_safe`). A
            // provider's `model_catalog_url` is now authoritative; codeg never
            // writes one. Hooks behave as on 0.159: an untrusted hook in the
            // user's config.toml is skipped silently.
            //
            // (hh) Found on the way, and older than this pin: codex counts a
            // prompt-cache WRITE inside `input_tokens`
            // (`cache_write_input_tokens`, which codeg's bound provider
            // reports), and `parsers::codex` split out only the read, so every
            // write read as fresh input. 2.2.0 corrected its own counter the
            // same way (`TokenCount`); the parser now splits both
            // (`codex_usage_counters`, token-usage `FACT_SCHEMA_VERSION` 4).
            //
            // 2.2.2 changes one thing (#606), and nothing codeg reads: a
            // `session/list` row, and a pushed `_session/list/changes` row, is
            // titled by the first non-blank of the thread's `name`, `title`,
            // `summary` and `preview`, collapsed to one line and no longer cut
            // to 256. codeg sends no `session/list` and subscribes to no list.
            // The published bundle differs from 2.2.1's by that change and the
            // version only. Fresh installs of the two pins lock the same
            // package versions bar the adapter's own and the same codex 0.160.1
            // binary, and `initialize` (bar the version) is identical. The
            // `session_info_update` titles codeg does read are unchanged, still
            // collapsed and cut at 256 — measured live on both tags: the
            // first-prompt fallback, the generated title, a `/rename` echo and
            // the title `session/load` republishes (`session/resume` publishes
            // none).
            //
            // (ii) Found through #606, and older than this pin: codex stores a
            // thread name only trimmed, so `/rename   Fix  the\nflaky\ttest`
            // leaves `"Fix  the\nflaky\ttest"` in `session_index.jsonl` while
            // the live title reads "Fix the flaky test", and `parsers::codex`
            // read the raw name — the live path and every list or detail load
            // kept rewriting the row with each other's spelling. A thread name
            // now goes through the adapter's own title function
            // (`codex_acp_session_title`, cut included) and then the live
            // path's (`codex_thread_title`).
            //
            // 2.3.0 moves `@openai/codex` ^0.160.1 → **^0.164.0** (a fresh
            // install resolves 0.164.0) and `@agentclientprotocol/sdk`
            // ^1.5.0 → ~2.0.2, the SDK claude-agent-acp 0.97.0 already runs.
            // `engines` is still absent, and the published bundle is a build of
            // the tag. The 20.3.0 floor stands: the new Node APIs (`URL.canParse`,
            // `AbortSignal.timeout`, `structuredClone`, `fetch`, `Object.hasOwn`)
            // are all in 20.3, and live on 20.3.0 a session opens, runs a plain
            // and a shell turn and compacts, while on 20.2.0 every prompt still
            // fails on `AbortSignal.any`. ACP v2 is back (#620, with #650–#652
            // and #622), but a v1 `initialize` is still answered with
            // `protocolVersion: 1` and the v1 handlers are the same thirty.
            // Under codeg's exact `clientCapabilities` the adapter's
            // 33-scenario harness differs between the tags only by
            // `sessionCapabilities.systemPrompt: {}` in `initialize`
            // (`connection::tests::codex_230_initialize_response_parses_past_
            // its_new_capabilities`). Live runs against a scripted Responses
            // server show the rest, below.
            //
            // (jj) **#667 turns Codex's Visualize skill off for every client.**
            // The adapter appends `{name: "visualize:visualize", enabled:
            // false}` last to `skills.config` in the config of every thread it
            // starts, resumes or forks, and drops the skill from `skills/list`.
            // Nothing gates it, and config.toml cannot turn it back on: codex
            // applies the rules layer by layer, and that thread config is the
            // last layer (measured, by name and by path). codeg renders the
            // skill's `visualize{…}` references inline
            // (`codex-visualize-card.tsx`), so codex replies in codeg no longer
            // carry them. History still renders them, and an HTML file a reply
            // names still gets its on-demand preview. A user skill of another
            // name survives (measured with a plain `visualize`), so a skill
            // that teaches the same reference would bring them back; that is a
            // product decision, not taken here.
            //
            // (kk) #668: an `invalid_encrypted_content` error — codex resends
            // earlier turns' encrypted reasoning, which only the provider or
            // account that encrypted it can read, so a thread whose provider
            // changed fails every turn — gets a sentence for its
            // `sessionFailure` title instead of the provider's JSON, in all
            // three shapes (bare, in codex's envelope, inside a gateway's
            // `metadata`). Only the title: a failed compaction's `error` and
            // the rollout keep the JSON, so `acp::service_error` ports the
            // rule, and the reloaded failure line and the compaction card read
            // the sentence the banner does.
            //
            // (ll) What #620 changed for a v1 client on the way, unannounced,
            // all measured live:
            //   * Every `session/resume` and `session/load` (and the reopen
            //     after an app-server crash) is followed by a
            //     `session_info_update` carrying `_meta.codex.threadStatus`
            //     and a `usage_update` with the restored context use, so the
            //     ring is right before the first turn. `threadStatus` also
            //     marks each turn's start and end (`active` is re-sent
            //     mid-turn whenever its `activeFlags` change); codeg's idle
            //     loop opens a turn of its own on the idle→active edge of a
            //     thread no prompt is running on (`codex_thread_activity`).
            //   * A goal still active when its session is reopened is resumed
            //     by codex on both tags; 2.2.2 forwarded none of that turn,
            //     2.3.0 streams it with no prompt in flight, which codeg's idle
            //     loop shows like any `/goal` continuation.
            //   * `/compact` (#654) answers its prompt after
            //     `compaction_update` completes and the thread goes idle;
            //     2.2.2 answered first and let both land in the next prompt.
            //   * `session/cancel` withdraws the open permission requests
            //     (`$/cancel_request`), even one already answered, which the
            //     card's watcher then finds settled.
            //   * A plan review stopped with `cancelled` ends the prompt
            //     `cancelled` (was `end_turn`); that first turn then gets no
            //     generated title.
            //   * A second prompt during a turn is queued (2.2.2 never
            //     answered the first); codeg sends one at a time.
            //   * `/review-branch` outside a git repository fails at once with
            //     a `sessionFailure` instead of hanging the prompt.
            //   * A config-load error carries `data: {details}` (was a
            //     string); codeg shows the error as sent.
            //   * New skill files republish `available_commands_update`
            //     within half a second while idle (#643).
            //
            // (mm) codex 0.161–0.164 (#666), as codeg meets it:
            //   * A thread stays loaded **30 minutes** after its last subscriber
            //     leaves (`thread_unload_delay_secs`, 60 s up to 0.163), so a
            //     forked parent's row met `session_busy` for half an hour after
            //     `close_forked_parent`. codeg asks for 60 s through
            //     `CODEX_CONFIG` (`connection::apply_codex_env_policy`), which
            //     codex reads per thread from 0.164. Measured: the parent
            //     still locked 65 s after the close without it, open with it.
            //   * The rollout swaps an MCP result over 64 KiB for one text
            //     block holding the result's JSON, cut in the middle, so a
            //     reloaded code-mode script showed 65,000 characters of JSON
            //     (escaped base64 for an image). `parsers::codex` reads the
            //     stand-in back (`codex_truncated_mcp_result_preview`):
            //     measured on a 0.164.0 rollout, the text result reads as its
            //     text up to the cut, the image one is capped at 4,000
            //     characters as on 0.160.1.
            //   * The bundled catalog is 0.160.1's minus
            //     `model_messages.instructions_variables`, which 0.164 no
            //     longer reads; the offline snapshot is regenerated
            //     (`codex_model_catalog.rs` has the re-probe), and
            //     `CODEX_NESTED_VERSION_FALLBACK` moves with it.
            //   * The "Heads up: Long threads and multiple compactions…"
            //     warning is gone, and with it the notice codeg filtered
            //     (`isCompactionEchoNotice` keeps the filter for older pins).
            //   * `features.instant_interrupt` is on by default, which (v)
            //     said stays off: pending input — a sub-agent's mailbox
            //     message — now preempts a streaming response. codeg sends
            //     codex no input mid-turn.
            //   * Since 0.162 a Responses request for a model without
            //     Responses-Lite (codeg's OpenAI-compatible preset among them)
            //     carries the base instructions as its first `developer`
            //     message instead of `instructions`, which a gateway that maps
            //     `developer` to a user turn will notice.
            //   * A thread named before its first turn (the Codex TUI or app;
            //     codex-acp names after the first prompt) leaves a header-only
            //     rollout, which codeg lists with its name and no messages.
            //   * `approval_policy = "untrusted"` is refused outright ("no
            //     longer supported; remove this setting") — on 0.160.1 as
            //     well — so no Codex session starts with it, in codeg or the
            //     CLI. The Codex panel offered it: it no longer does, and it
            //     flags one config.toml already has
            //     (`commands::acp::CODEX_RETIRED_APPROVAL_POLICY`).
            //   * Not read by codeg: an incomplete response is no longer
            //     retried, and its error drops the "stream disconnected before
            //     completion:" prefix; usage now counts it.
            //
            // (nn) Inert or not adopted. #653 accepts a
            // `systemPrompt: {mode: "append", content: [text…]}` on v1
            // `session/new`, `load`, `resume` and `fork` (-32602 for
            // `override` or a non-text block), persisted as the thread's first
            // developer message and lost after a compaction unless resent on
            // every open; codeg sends none (it would also need the schema
            // crate's `unstable_session_system_prompt`). #627 narrows models to
            // what a `providers/set` gateway lists; codeg binds its provider
            // through config.toml and never sends `providers/set`. #678, #634
            // and #632 need `subagents`, AIR `nativeSubagentSessions` or
            // `agentFileChangeReport`, none of which codeg advertises. #631,
            // #639, #642 and the session index (#622) shape `session/list`,
            // which codeg does not send. #589 is the `_auth/status_update`
            // codeg drops, for a `wire` provider codeg does not have. #626
            // explains a config that cannot load because the working directory
            // was deleted, which codex 0.164 now tolerates. The SDK 2.0 move
            // (#649) converts errors as before, and every request shape codeg
            // sends parses identically under both SDKs' v1 schemas; 2.0 is
            // stricter only about a null or missing `mcpServers` and a bad
            // `additionalDirectories`, which codeg never sends.
            //
            // 2.4.0 moves `@openai/codex` ^0.164.0 → **^0.165.0** (a fresh
            // install resolves 0.165.0); `@agentclientprotocol/sdk` stays
            // ~2.0.2 and `engines` is still absent. The 20.3.0 floor stands:
            // the new code reaches for no Node API past 20.3, and live on
            // 20.3.0 a session runs a plain, a shell, a steered and a citing
            // turn. Under codeg's exact `clientCapabilities` the adapter's
            // 33-scenario harness replays byte for byte as on 2.3.0, and so do
            // `initialize` (bar the version) and a live plain and shell turn,
            // bar the model list of (pp). Live runs show the rest, below.
            //
            // (oo) **#593 honors the steering `promptRequired` opt-in**, so
            // codex steers natively from this release
            // (`steering_prompt_required_min_version`, measured there). A
            // note sent while an approval card is open goes to the queue
            // instead (`steering_waits_out_open_permission`).
            //
            // (pp) codex 0.165 adds **GPT-6.1 Terra** (`gpt-6.1-terra`,
            // priority 7: listed after 5.6 Sol, ahead of 5.6 Terra; 500K
            // context window). It is not the default, which stays GPT-6.1
            // Sol. The offline snapshot is regenerated (12 slugs, no
            // `ModelInfo` field added; `codex_model_catalog.rs` has the
            // re-probe), and `CODEX_NESTED_VERSION_FALLBACK` moves with it.
            //
            // (qq) #698 rewrites the model's file citations,
            // `:codex-file-citation{path="…" purpose="…"}`, as Markdown links
            // for every client, live and on replay: a relative path resolves
            // against the session cwd, and citations in code or escaped with
            // `\` stay as written. No setting turns the directive off. Live
            // text is held back while a directive or a backtick run may still
            // continue, and flushed when the message completes. The rollout
            // keeps the directive, so `parsers::codex` applies the same
            // rewrite (`parsers::codex_file_citations`).
            //
            // (rr) #697: a turn whose ChatGPT login cannot reach chatgpt.com
            // to look up its workspace ("workspace routing discovery failed" /
            // "… timed out") gets an explanation for its `sessionFailure`
            // title, and the record's category moves from `service` to
            // `connection` (actions retry and new session). codeg shows the
            // record as sent, and `acp::service_error` ports the title rule
            // for the reloaded failure line and the compaction card.
            //
            // (ss) codex 0.165 itself, as codeg meets it:
            //   * `gcp` (Google Cloud Vertex AI) is a new built-in provider id.
            //     A `[model_providers.gcp]` table may now set only `base_url`,
            //     `auth` and `http_headers`; any other field fails the whole
            //     config. codeg's provider binding treats it like the other
            //     built-ins (`codex_catalog_commit::BUILT_IN_PROVIDERS`), and
            //     so does the panel's WebSocket switch.
            //   * `reasoning_effort_override` is on by default: a mid-thread
            //     effort change reaches a Responses-Lite model as a
            //     `configuration_update` input item, which the rollout
            //     records as a `response_item`. It applies to the built-in
            //     OpenAI provider only (`is_openai()`), so a bound provider
            //     gets none, and `parsers::codex` renders nothing for it.
            //   * A model-not-found provider error ends the turn at once
            //     (`codexErrorInfo: "modelNotFound"`) instead of retrying.
            //     The adapter's error table has no entry for the new value,
            //     so the record is a `service` failure offering Retry.
            //   * Not read by codeg: attached forks (`session_meta
            //     .attached_thread`, behind an experimental `thread/fork`
            //     flag the adapter does not send), the Guardian review timeout
            //     (`[auto_review] timeout_ms`), memory v2 defaults, and the
            //     new nested catalog members (`model_messages
            //     .permissions.writable_root(s)`, `tools.history` / `notes` /
            //     `context_management`).
            //
            // (tt) Inert or not adopted. #682, #684–#688 bring standard ACP
            // subagent sessions (a child session id per sub-agent, its
            // history replayed under it, permissions routed through it, a
            // cancel capability). The adapter serves them only to a client
            // that is not AIR (v1 opts in with `clientCapabilities.subagents`,
            // v2 gets them unasked); an AIR client keeps the
            // `nativeSubagentSessions` contract, which codeg does not declare
            // (see `build_client_capabilities` in connection.rs), so codeg
            // gets the same tool-call fallback as on 2.3.0. #669 (batch
            // session lookup) and #689 (a faster session list) shape
            // `session/list`, which codeg does not send.
            //
            // 2.5.0 keeps `@openai/codex` at ^0.165.0 (a fresh install
            // resolves the same 0.165.0 binary, so the offline catalog
            // snapshot stands) and moves `@agentclientprotocol/sdk`, which
            // the bundle carries inline, ~2.0.2 → ~2.1.0. `engines` is still
            // absent, and the 20.3.0 floor stands: the new code reaches for
            // no Node API newer than 16.9, and live on 20.3.0 a session runs
            // a plain, a shell, a steered and a predicted turn. Under codeg's
            // exact `clientCapabilities` the 33-scenario harness replays byte
            // for byte as on 2.4.0, and so does `initialize` (bar the
            // version). Live against a scripted Responses server, 2.5.0
            // matches 2.4.0 frame for frame (plain, shell and citing turns;
            // steers while a turn streams, while idle, before the turn starts,
            // under an approval and under a plan review; a replayed load),
            // bar the frames of (uu).
            //
            // (uu) **#703 predicts the user's next prompt** after a turn that
            // ends normally, for an AIR client, as `session_info_update
            // ._meta.promptSuggestions = {suggestions: [{text}]}`. That is
            // claude-agent-acp's key and shape, so `prompt_suggestion_update`
            // already reads it and the composer offers it. Codex predicts
            // nothing itself: the adapter makes one more model call per turn,
            // an ephemeral thread on the title model `gpt-5.6-luna` with a
            // JSON output schema, fed the turn's prompt text and its last
            // final answer (each cut at 4000 UTF-16 units). Measured: the
            // offer lands one model call after the prompt response, and the
            // next prompt sends `suggestions: []` before its turn starts. A
            // prediction still in flight when the next prompt starts is
            // dropped, never sent late. A cancelled turn predicts nothing, an
            // empty prediction sends nothing, and `session/load` replays
            // none. The ephemeral thread leaves no rollout and no `threads`
            // row. On a provider without the title model the call fails once
            // (no retry, even with default retry settings) and nothing
            // reaches the session; the title generator has made the same
            // failing call once per session since 1.8.0, and this one makes
            // it once per turn. `CODEX_ACP_PROMPT_SUGGESTIONS=false` turns it
            // off, with no request at all. codeg sets it for the connections
            // nobody types into
            // (`connection::apply_prompt_suggestion_env_policy`), which is
            // also why a Claude session of theirs asks for none.
            //
            // (vv) #704 aligns errors with the protocol text of SDK 2.1. A
            // request naming a session the adapter does not hold
            // (`session/prompt`, `set_config_option`, `set_mode`,
            // `_session/steering`) answers -32002 with `data.sessionId`,
            // where 2.4.0 answered -32603 "Session <id> not found" (and a
            // steer `{outcome: "failed"}`). codeg reads -32002 on a prompt as
            // the end of the connection's session
            // (`prompt_rejection_is_terminal`), which is what it means, and
            // codeg only ever prompts the session it opened. `session/load`
            // and `session/resume` of an unknown thread still answer -32603
            // "no rollout found", so `classify_session_load_failure` sees no
            // change. The rest reaches nothing codeg sends: an `audio` block
            // is refused -32602 before any of the prompt is inserted (codex
            // advertises no audio, and codeg sends none), an SSE or ACP MCP
            // server -32602 instead of -32600 (codex advertises HTTP only,
            // and codeg filters on that), and an unknown authentication
            // method -32602 instead of -32600 (codeg never authenticates
            // codex). The SDK's v1 schema changes reach nothing codeg sends
            // either: a `null` list now reads as empty, and an integer field
            // (a request id, a token count, a resource link's `size`) takes
            // any 64-bit integer but no longer a fraction. codeg's request ids
            // are integers, and its resource links carry no `size`. The v2
            // command discriminator and initialize rules do not apply to
            // codeg's v1 connection.
            //
            // 2.6.0 moves `@openai/codex` ^0.165.0 → **^0.166.0** (a fresh
            // install resolves 0.166.0) and the inline
            // `@agentclientprotocol/sdk` ~2.1.0 → ~2.4.0. `engines` is still
            // absent, and the 20.3.0 floor stands: live on 20.3.0 a session
            // runs a plain, a shell and an async-question turn. Under codeg's
            // exact `clientCapabilities` the 33-scenario harness replays byte
            // for byte as on 2.5.0, bar `initialize`, which adds
            // `sessionCapabilities.title` (and the version). codex 0.166.0's
            // bundled catalog is byte for byte 0.165.0's, so the offline
            // snapshot stands; `CODEX_NESTED_VERSION_FALLBACK` moves.
            //
            // (ww) **#707 asks codex's async questions as forms.** codex
            // 0.166 gives a model whose catalog entry lists
            // `send_user_message_async` (every GPT-6 model, the default GPT-6.1
            // Sol among them) a `request_user_input_async` tool, on unless
            // `[tools].experimental_request_user_input` is off, in every mode:
            // it asks and the turn goes on. Measured live, the adapter streams
            // the questions as an `agent_message_chunk` whose `messageId` is
            // the call id, then sends a session-scoped `elicitation/create`
            // naming no `toolCallId`, with `_meta.codex.delivery: "async"` and
            // a `message` saying codex keeps working. It does not wait for the
            // answer. An accepted one is steered into the asking turn as a
            // `<send_user_message_question_reply>` envelope and not echoed;
            // a decline sends nothing; the turn's end sends `$/cancel_request`
            // for the form (codeg closes the card); an answer after that is
            // dropped with a "Answer not sent" warning notice. (From 2.11.0 the
            // form stays open past the turn and codeg declines it at its own
            // `TurnComplete`; see (kkk).) codeg asks it on
            // the usual question card, which gives way to the next question on
            // the connection (`register_yielding_question`), so a blocking ask
            // the model makes meanwhile is not refused unseen, and shows the
            // answered card once answered, as for Plan mode's
            // `request_user_input`. The rollout records the call, an
            // `item_completed` AgentMessage with `delivery: "async"`, the
            // output `{"accepted":true}` and the envelope as a user message;
            // `parsers::codex_async_questions` folds them into the same card.
            //
            // (xx) **codex 0.166 binds a thread to its model provider**
            // (openai/codex#57840): resume and input are refused until the
            // configured provider is the thread's own again. codeg's Codex
            // settings move root `model_provider` between `openai` (the ChatGPT
            // login) and `codeg` (a custom endpoint), so every conversation
            // started on the other side meets it. Measured live, `session/load`
            // and `session/resume` both answer -32603 with codex's sentence in
            // `data.details` ("This chat uses fake, but your current provider
            // is fake2. Switch to fake to continue."), which went down the
            // `session/new` fallback and rebound the row to an empty session.
            // It is the `provider_mismatch` banner now
            // (`codex_thread_provider_refused`). #733 starts the app-server
            // with `-c model_provider=…` from a `providers/set` gateway,
            // `MODEL_PROVIDER` or `CODEX_CONFIG.model_provider`; codeg sets
            // none of them, so config.toml still decides.
            //
            // (yy) #395 offers the allowed user-defined permission profiles
            // (`[permissions.<id>]`) as extra modes, `permission-profile:<id>`,
            // and the `mode` option then groups its values ("Sandbox Modes" /
            // "Permission Profiles"), which codeg reads like any grouped
            // select. The active custom profile (`default_permissions`) is the
            // mode a session opens in, measured live; turns then send it as
            // `turn/start.permissions` instead of a legacy sandbox policy. codeg
            // already sets no `INITIAL_AGENT_MODE` when `default_permissions`
            // is set (`codex_initial_agent_mode`), so that profile now governs
            // codeg's sessions where the `agent` preset used to. A built-in
            // active profile (`:read-only`, …) still opens in `agent`.
            //
            // (zz) Inert or not adopted. #727 adds the standard
            // `session/set_title`, which codeg does not send (a rename stays
            // codeg's own); its `stopWaitingOnCancel` stops waiting on a
            // cancelled permission request, whose card codeg already retires
            // on `$/cancel_request`. #740 predicts the next prompt with
            // `thread/sample` on the session's own thread (the session's model,
            // effort `high`), none in plan mode or after a turn that did not
            // complete; `CODEX_ACP_PROMPT_SUGGESTIONS=false` still turns it off
            // (`apply_prompt_suggestion_env_policy`). #735 titles a command
            // approval with the command, which codeg already got for an
            // approval after the command started (measured the same on 2.5.0);
            // its card heading is `_meta.jetbrains.air.permission.title` ("Run
            // command?"), unchanged. #715 sends a complete
            // `config_option_update` before each setter response, which codeg
            // applies like any other. #711 stops a session's background
            // processes on `session/close`. #713, #716–#718 and #722 shape ACP
            // v2 or non-AIR clients; #714, #720 and #723 fix startup, login and
            // interrupt races; #728, #731 and #733's restarts follow
            // `providers/set`, which codeg never sends. codex 0.166 itself:
            // `[model_providers.openai]` may set `model_catalog_url` to a
            // ChatGPT host only (any other host fails the whole config); codeg
            // only reads that key, on its own provider's table
            // (`active_provider_has_catalog_url`). `gcp` gains `project_id`,
            // `location` and `credential_file`. The new
            // `policyCapacityUnavailable` error code falls to the adapter's
            // `provider_error`, so codeg shows a `service` failure offering
            // Retry.
            //
            // 2.7.0 keeps `@openai/codex` at ^0.166.0 (a fresh install resolves
            // the same 0.166.0 binary, so the offline catalog snapshot and
            // `CODEX_NESTED_VERSION_FALLBACK` stand) and moves the inline
            // `@agentclientprotocol/sdk` ~2.4.0 → ~2.6.0 (schema 1.31.0).
            // `engines` is still absent, and the 20.3.0 floor stands: live on
            // 20.3.0 a session runs a plain and a shell turn, and turns a hook
            // blocks. Under codeg's exact `clientCapabilities` the 33-scenario
            // harness replays byte for byte as on 2.6.0, `initialize` included
            // (bar the version), and so does a live plain and shell turn.
            //
            // (aaa) **#767 reports a hook that blocks or stops Codex.** codex's
            // `hook/completed` with status `blocked` or `stopped` becomes a
            // `warning` notice for a client with `session.notices`, as codeg
            // is: "<Event> hook blocked the prompt" (`the tool call`, `the tool
            // result`, …) or "<Event> hook stopped the turn", described by the
            // hook's feedback, stop and error entries (not its `context`
            // ones). Other hook results stay silent, as all of them did before.
            // Measured live with trusted command hooks that exit 2: a blocked
            // `UserPromptSubmit` ends the turn `end_turn` with no output and
            // only the notice, and codex records neither the prompt nor a
            // reply (just `task_started` / `task_complete`), so the exchange is
            // gone on reload. A blocked `PreToolUse` shows no tool call live,
            // only the notice, while the rollout keeps the call with "Command
            // blocked by PreToolUse hook: …" as its output; the model then
            // answers. `hook/completed` is transient, so neither is replayed.
            // Up to 2.6.0 a blocked prompt was a silent empty turn, which codeg
            // called "sent only status updates and no reply". Now an empty turn
            // that raised such a notice is put down to the hook
            // (`EmptyTurnCause::HookStopped`, `turn_failed_empty_hook`, matched
            // on these titles only by `hook_stop_notice_text`): the failure
            // line, the work-task failure and the chat-channel reply carry the
            // notice's words, and the verdict's notification takes over the
            // notice's instead of telling it twice.
            //
            // (bbb) #327 maps a `priority` service tier to Fast mode. codex
            // normalizes a configured `service_tier = "fast"` to `priority`,
            // which 2.6.0 read as Fast off, and then every turn sent no tier,
            // overriding the config. Measured live: with `fast` or `priority`
            // in config.toml, `fast-mode` now opens `on` and turns send
            // `priority`; with no tier it opens `off`, even on GPT-6 Sol, whose
            // catalog `default_service_tier` is `priority` (the adapter reads
            // the thread's tier, not the catalog's). codeg writes no tier, and a
            // Fast pick the user makes is replayed as before.
            //
            // (ccc) Inert or not adopted. #752 sends the structured plan as an
            // `items` `plan_update` only to a client with the `plan` capability,
            // which codeg does not advertise (`build_client_capabilities`), so
            // codeg still gets `plan`. #755 adds the retry's cause (codex's
            // `additionalDetails`, e.g. "idle timeout waiting for websocket")
            // as the AIR retry record's `details`, which the composer's
            // incident strip already shows. #760 reports delegated tasks as
            // messages between standard subagent sessions, which codeg does not
            // use (see (tt)); its replay now draws a collab call through the
            // session's router, which for codeg is the same tool call as
            // before, and `sessionCapabilities.subagents` is now advertised
            // only to AIR clients, which codeg is. Failure and notice ids now
            // count across prompts: on 2.6.0 the first session-scoped record (one
            // naming no turn) of every prompt reused one id at revision 1, so
            // codeg's monotonic merge (`SessionState::apply_event`) dropped
            // every one after the first.
            // v2's initial `configOptions` are ignored; codeg speaks v1.
            //
            // 2.8.0 moves `@openai/codex` ^0.166.0 → **^0.170.0** (a fresh
            // install resolves 0.170.0, now `CODEX_NESTED_VERSION_FALLBACK`)
            // and the inline `@agentclientprotocol/sdk` ~2.6.0 → ~2.8.0.
            // `engines` is still absent, and the 20.3.0 floor stands: live on
            // 20.3.0 a session runs a plain and a shell turn, and turns a hook
            // blocks. Under codeg's exact `clientCapabilities` the 33-scenario
            // harness replays as on 2.7.0 bar the order of `configOptions`
            // (see (fff)), and live plain, shell, hook, async-question,
            // permission-profile, steering and suggestion runs match 2.7.0's
            // apart from the model list and `mcpCapabilities.acp`.
            //
            // (ddd) **codex 0.170's catalog: GPT-6.2 Sol and GPT-6.2 Astra.**
            // GPT-6.2 Sol is the new default (priority 1, a 500K window), so
            // a fresh `session/new` now opens on `gpt-6.2-sol` and the AIR
            // `recommendedValue` follows; GPT-6.2 Astra (272K) is second, and
            // GPT-6.1 Sol's window rises from 272K to 500K (its
            // `model_context_window` reads 475000 live, as GPT-6.1 Terra's
            // does). The offline snapshot is regenerated from the 0.170.0
            // binary, the context-window fallback
            // (`parsers::infer_context_window_max_tokens`) puts both Sols on
            // 475K, and the catalog strictness is re-probed: one new strict
            // enum, `web_search_provider` (`codex_model_catalog.rs`). The model
            // placeholders in the settings follow.
            //
            // (eee) **codex 0.170 refuses a provider change in its own words.**
            // Reopening a thread after the configured `model_provider` moved
            // still answers `session/load` and `session/resume` with a bare
            // -32603, but `data.details` is no longer the 0.166 sentence
            // ("This chat uses fake, but your current provider is fake2. …"):
            // it is the config-load error "failed to load configuration:
            // Cannot change this thread's model provider from `fake` to
            // `fake2` on resume.\n\nCheck … any CODEX_CONFIG override." (live).
            // Unrecognized, that fell to the `session/new` fallback and rebound
            // the row to an empty session on the new provider; now
            // `codex_thread_provider_refused` reads it as `provider_mismatch`,
            // and the banner quotes only the sentence naming both providers.
            //
            // (fff) Inert or not adopted. #778 lists session `configOptions`
            // model, reasoning effort, mode, collaboration mode (2.7.0: mode,
            // collaboration mode, model, effort); codeg ranks them itself
            // (`src/lib/session-settings.ts`). #771 serves MCP over the ACP
            // connection (`initialize` now says `mcpCapabilities.acp: true`
            // once codex's `mcp_2026_07_28` feature checks out); codeg keeps
            // codeg-mcp on stdio, which every agent shares, and the bridge
            // takes only MCP 2026-07-28 servers. #777's background list and
            // `terminal/cancel`, the replay boundaries and keyed prompt ids are
            // ACP v2 only; so is the new `plan_removed` after an emptied
            // checklist, which a v1 client still gets as a `plan` with no
            // entries (codeg's plan card then draws nothing). #742 (deeply nested JSON) and per-thread
            // `CODEX_CONFIG` MCP tables (now kept beside the session's servers)
            // need nothing from codeg. In codex 0.170 itself the rollout gains
            // only metadata (`history_sequence`, `account_scoped`, …) and a
            // developer-message part, all ignored by the parser, and every
            // `config.toml` key codeg writes keeps its shape.
            //
            // 2.9.0 (2026-11-21) moves `@openai/codex` ^0.170.0 → **^0.171.0**
            // (a fresh install resolves 0.171.0, now
            // `CODEX_NESTED_VERSION_FALLBACK`) and the inline
            // `@agentclientprotocol/sdk` ~2.8.0 → ~2.9.1, whose v1 schema
            // changes only in comments; 2.10.0 (2026-11-23) adds #789.
            // `engines` is still absent, and the 20.3.0 floor stands: live on
            // 20.3.0 a session runs a plain and a shell turn, turns a hook
            // blocks, and an async question. Under codeg's exact
            // `clientCapabilities` the harness's twenty-one live scenarios
            // replay as on 2.8.0 bar what (ggg)–(iii) say, timings and the
            // rollout's metadata.
            //
            // (ggg) **codex 0.171 ships 0.170's catalog byte for byte** (`codex
            // debug models --bundled` equals the snapshot), so the models, their
            // windows, the default and the placeholders stay. Its one new
            // `ModelInfo` field, `multi_agent_tools_in_code_mode`, is a strict
            // optional boolean: a string or a number in it rejects the whole
            // catalog on 0.171.0, where 0.170.0 ignores the key, so a stored
            // override has to be a boolean or `null` (`codex_model_catalog.rs`).
            //
            // (hhh) #789 names each model's reasoning efforts, and its default
            // one when the list has it, on the model's entry of the `model`
            // option, at `_meta.jetbrains.air.reasoningEfforts = {values,
            // recommended?}` — claude's #1692 key, for every AIR client, no
            // capability. Unlike Claude's, codex's models differ (live): GPT-5.5
            // stops at xhigh, the two Lunas at max, the rest at ultra; GPT-6.2
            // Sol and Astra, GPT-6.1 Terra and Sol, GPT-6 Astra and GPT-5.6 Sol
            // recommend low, the rest medium. codeg reads it as it reads
            // claude's (see that entry's (yyyyy)), so codex's model list shows
            // Low–Ultra, Low–Max and Low–Xhigh beside its models. Measured too,
            // on 2.10.0 as on 2.8.0: a switch to a model that lacks the
            // current effort lands on that model's default and keeps it on the
            // way back (ultra on GPT-6.2 Sol, then GPT-5.5, then GPT-6.2 Sol:
            // medium) — the range on the row says so before the switch.
            //
            // (iii) Inert or not adopted. #782 announces `auth.status` in
            // `initialize` and sends a session-less `auth/status_update`
            // before `session/new`; codeg asks for neither, and the frame is
            // dropped like claude's (see the claude entry). #787 and #788 are
            // ACP v2 work (`-32800` for a cancelled prompt, joined-prompt
            // cancels, MCP declaration checks, soft-deleted sessions, replay
            // holds for child sessions, `plan_removed`) bar one: the MCP
            // form-elicitation schema is rewritten on v1 too, so a multi-select
            // with `enumNames` now arrives as `items.anyOf`
            // (`MultiSelectItems::Titled` in `question.rs`), and a schema with
            // no `properties` is declined by the adapter instead of reaching
            // codeg as an empty form. A plan's item id loses its `-plan` suffix
            // (`plan-review:<uuid>`); codeg reads the id whole. 0.171 adds a
            // `$create-statusline` system skill (in the slash menu), the
            // `bioPolicy` error (the adapter files it as a service failure) and
            // rollout metadata (`model_search_state`, `environment_id`) that
            // the parser ignores; every `config.toml` key codeg writes keeps
            // its shape, and every codex sentence codeg matches is unchanged.
            //
            // 2.11.0 (2026-11-23) keeps `@openai/codex` ^0.171.0 (a fresh
            // install still resolves 0.171.0, the same binary byte for byte;
            // npm's 0.172.0 is outside the caret) and the inline ACP SDK
            // ~2.9.1. The twenty-one live scenarios replay as on 2.10.0 bar
            // `initialize`, which adds `sessionCapabilities.options`, and what
            // (jjj)–(lll) say.
            //
            // (jjj) **Steering a `/compact` or `/review` turn.** 2.10.0 answered
            // the steer with `{"outcome":"failed"}`, which codeg read as a
            // protocol error (a "steer failed" toast); 2.11.0 answers
            // `promptRequired`/`noRunningTurn`, which codeg reads as no active
            // turn, so the composer queues the message and sends it as a
            // prompt once the command's turn ends. Measured on both.
            //
            // (kkk) **Async questions outlive the turn** (see (ww)). 2.11.0 no
            // longer sends `$/cancel_request` for an async form when the asking
            // turn ends; an answer that arrives later starts a new turn that no
            // `session/prompt` owns. codeg closes the card itself: its
            // `TurnComplete` declines every question still parked on the
            // connection (`cancel_questions_by_parent`), and a decline sends
            // the model nothing (measured on both). Only an answer submitted
            // in the moment between the adapter's turn end and codeg's could
            // still start such a turn; its output then shows after a reload.
            //
            // (lll) Inert or not adopted. #797 serves `session/options` and
            // takes initial `configOptions` on `session/new`, `session/load`
            // and `session/resume` (applied in order, unknown ids skipped
            // silently, a duplicate refused with -32602). It does not change
            // what a v1 resume or load restores: plan mode and fast come back
            // and effort and mode do not, exactly as on 2.10.0, so
            // `apply_preferred_session_options` still sends what differs. It
            // is not adopted, for claude's #1592 reasons (the schema crate has
            // neither field, and a skipped initial value would bypass codeg's
            // rejection feedback). A v1 `session/load` replay now leaves out
            // the "Implement the approved plan." prompt (tagged `client_id:
            // codex-acp:plan-implementation:<uuid>`); codeg reads Codex history
            // from the rollout, where `parsers::codex` still finds it. #744's
            // v2 work, #795's CRLF terminal output, `customAnswerFields` and
            // the renamed background-task module do not reach a v1 client.
            //
            // 2.12.0 (2026-11-24) keeps `@openai/codex` ^0.171.0 (still
            // 0.171.0) and ACP SDK ~2.9.1. The thirty live scenarios replay as
            // on 2.11.0 (timing, ordering and hash noise only), and so does a
            // `session/fork` at a tail or mid-thread `_meta.jetbrains.air.fork`
            // point.
            //
            // (mmm) **In-place rewind** (#801), adopted with claude's #1704 for
            // the user message's "edit and resend" (`crate::acp::rewind`).
            // AIR capability `sessionRewind` registers `_session/rewind
            // {sessionId, cursorId}` (v1 only), which cuts the SAME thread with
            // app-server `thread/revert {beforeTurnId}`; codex persists the
            // cut as a new `rollout-…-<thread>_<rollout>.jsonl` whose
            // `history_base` keeps the turns before it — the layout
            // `parsers::codex` already reads for Codex Desktop's edit. The
            // cursor is `before:<turnId>` (the turn's `task_started.turn_id`),
            // resolved statelessly through `thread/turns/list`, so codeg builds
            // it from the rollout and leaves `session.cursors` undeclared
            // (measured: rewinds the last turn, refuses the first with
            // -32602, answers `busy` during a running turn). codex reloads the
            // thread on every revert — it restarts the MCP servers, codeg-mcp
            // included — and the adapter refuses beforehand (`busy`,
            // `backgroundWork`) wherever that would kill work.
            //
            // (nnn) Inert otherwise. Cursors and `cursor_update` go only to a
            // client declaring `session.cursors` (and to every v2 client), a
            // `session/fork` `cursorId` is new and optional, and the
            // `thread/status/changed` suppression only covers a running rewind.
            //
            // 2.12.1 (2026-11-26) is #800 alone: `@openai/codex` ^0.171.0 →
            // **^0.172.0** (a fresh install resolves 0.172.0) and the app-server
            // bindings regenerated from it. The bundled `dist/index.js` is 2.12.0's
            // byte for byte bar the version and that range; ACP SDK stays ~2.9.1
            // and `engines` is still absent. codex 0.172.0's bundled catalog is
            // 0.171.0's (same 14 models, same JSON), so the offline snapshot
            // stands; `CODEX_NESTED_VERSION_FALLBACK` moves. Under codeg's exact
            // `clientCapabilities` (`sessionRewind` included) the forty live
            // scenarios replay as on 2.12.0 — timing, request order, the model
            // prompt's hashes and the version only.
            //
            // (ooo) **Spend limits by scope** (codex #62329). A provider's
            // `api_key_spend_limit_exceeded` / `project_spend_limit_exceeded` /
            // `organization_spend_limit_exceeded` (HTTP 429 or a streamed
            // `response.failed`) now ends the turn as
            // `apiKeySpendLimitExceeded` / `projectSpendLimitExceeded` /
            // `organizationSpendLimitExceeded`, titled "Your API key|project|
            // organization has reached its spend limit.", never retried. 0.171
            // gave the project and organization ones `usageLimitExceeded`
            // ("Quota exceeded. …"), which the adapter files as
            // `quota_exhausted` — a `limit` with no actions. Its error table has
            // no entry for the new values, so measured live they arrive as
            // `provider_error`: category `service` with a Retry that can only
            // fail again. `connection::reclassify_codex_spend_limit` puts the
            // three titles back among the limits without Retry; the rollout's
            // `task_complete.error` carries the new title and snake-case code,
            // and a reload draws the title as before.
            //
            // (ppp) **Lazy stdio MCP startup** (#62366, now on by default). When
            // a thread republishes its MCP servers with a tool catalog the
            // process has already cached, an optional stdio server is no longer
            // started until its first tool call. Measured with a stdio stand-in
            // passed as `codeg-mcp` on `session/new`: a new session still starts
            // it eagerly; after a rewind's thread reload 2.12.0 spawned a fresh
            // process at once, while 2.12.1 spawns none until the next call to
            // one of its tools. codeg-mcp holds no state between calls, so
            // nothing depends on when it starts.
            //
            // (qqq) Inert otherwise. #62348 persists a child agent's queued final
            // reply as the addressed `response_item.agent_message` when the
            // parent turn is interrupted, the shape `parsers::codex` already
            // folds into the child's capsule. `ModelInfo.available_access_programs`
            // gains an optional `daybreak_availability` (no bundled model sets
            // it, and codeg's own fields and overrides never do — only a native
            // provider catalog can carry one through, as codex itself would
            // read it); `[permissions.<profile>.credentials]`,
            // per-tool app `approvals_reviewer`, Bedrock Runtime login and the
            // realtime items are keys and methods codeg does not write or call.
            //
            // 2.13.0 (2026-12-02) keeps `@openai/codex` ^0.172.0 (the same
            // 0.172.0 binary byte for byte, so the catalog, the snapshot and
            // `CODEX_NESTED_VERSION_FALLBACK` stand) and moves the inline ACP
            // SDK ~2.9.1 → ~2.12.0, whose stricter v1 schema accepts what codeg
            // sends (see the claude entry). `engines` is still absent, and the
            // 20.3.0 floor stands: live on 20.3.0 a session runs a plain turn,
            // an MCP call, a declined async question and a `/review`. Under
            // codeg's exact `clientCapabilities` the forty-two live scenarios
            // replay as on 2.12.1 bar `initialize`, which adds
            // `_meta.sessionRead`, and what (rrr)–(vvv) say.
            //
            // (rrr) **MCP tool calls are titled `<server>: <tool>`** (#825),
            // claude's #1674 spelling, where every earlier 2.x sent
            // `mcp.<server>.<tool>`; `rawInput` stays `{server, tool,
            // arguments}` and the first report keeps `_meta.is_mcp_tool_call`.
            // The live tool name was read off the title, which the MCP rules
            // cannot parse in the new spelling (a third-party call fell to the
            // generic row) and which named server `mcp` in the old one, while
            // history names the call `mcp__<server>__<tool>` from the rollout.
            // `inferLiveToolName` now takes that name from the input envelope
            // (`isCodexMcpInput`) when the title names the same server and
            // tool in either spelling — the title is what tells codex's
            // envelope from another agent's tool taking those keys as its own
            // arguments — so live and reload draw the same row, and the MCP row
            // previews the call's `arguments` rather than the server name. codeg-mcp's own tools resolve as
            // before; the auto-allows already read `<server>: <tool>`
            // (`delegation::is_codeg_mcp_tool`).
            //
            // (sss) **Dismissing an async question reaches the running turn**
            // (#806). A declined or cancelled form is steered in as the answer
            // text — "The user declined to answer this question." / "The user
            // cancelled the question form without answering." — inside the
            // usual reply envelope, so the model stops waiting; with no running
            // turn it is sent nowhere (`promptRequired`), so the questions
            // codeg's `TurnComplete` closes (see (kkk)) still start nothing
            // (measured). Two readers follow: `parsers::codex_async_questions`
            // folds a dismissal into the declined card codeg draws live instead
            // of showing the sentence as the user's answer, and an async
            // question codeg drops itself (closed at the turn's end, or given
            // way to a newer one mid-turn) is now cancelled rather than
            // declined, since nobody declined it
            // (`question::dropped_question_response`), while one codeg never
            // shows (ask turned off, no access) is answered with nothing,
            // which the adapter sends nowhere, as it did every decline before.
            //
            // (ttt) **Titles come during the first turn** (#811): naming starts
            // once codex records the first prompt, and the generated title is
            // sent as soon as it is saved — mid-turn on a long first turn, and
            // now also for a first turn that fails. The prompt-text title 2.12
            // sent before every first response is gone; it is only the fallback
            // when generation or saving fails. `session_title::wire_title`
            // applies it whenever it lands.
            //
            // (uuu) **A `/review` answers once** (#818): the live stream no
            // longer repeats the findings from `exitedReviewMode` after the
            // agent message carrying the same text (measured: one "Review
            // finished: …" chunk where 2.12.1 sent two). History is read from
            // the rollout and never doubled.
            //
            // (vvv) Inert or not adopted. `_session/read` (read-only history
            // replay without opening the session, announced at
            // `initialize._meta.sessionRead`) serves what codeg already reads
            // offline from the rollout. #824's `session_message` deliveries and
            // the rest of #825's subagent work go to `subagents` / native
            // sessions only, which an AIR client without
            // `nativeSubagentSessions` does not get (`subagentProtocol` is
            // `hidden`; measured: no new update type). #758 adds
            // `_meta.jetbrains.air.permission` ("Run MCP tool?" / "Respond to MCP
            // server?" / "Open MCP server URL?") to the `request_permission`
            // fallback of an MCP elicitation, which reaches codeg only for URL
            // mode and is hoisted onto the card like every other permission
            // title. #802 names the session and tool call of an `acp`-transport
            // MCP request; codeg declares none. The spend-limit codes still have
            // no entry in the adapter's table, so
            // `connection::reclassify_codex_spend_limit` stays (see (ooo)).
            //
            // 2.14.1 (2026-12-12; 2.14.0 the day before) moves `@openai/codex`
            // ^0.172.0 → ^0.177.3 (0.177.4 installs; the fallback above names
            // the floor) and the ACP SDK ~2.12.0 → ~2.14.0. Under codeg's exact
            // `clientCapabilities` the forty-two live scenarios replay as on
            // 2.13.0 bar `initialize` (`agentCapabilities.quota`, AIR
            // `modelList` / `knownModels`), the model list, and what
            // (www)–(bbbb) say.
            //
            // (www) **Node 22.15.0 is the floor** (was 20.3.0). The bundle
            // imports `createZstdDecompress` from `node:zlib` (the transcript
            // search reads compressed rollouts), which Node gained in 22.15.0
            // (and 23.8.0): on 20.3.0, 20.19.0 and 22.14.0 the ES module fails
            // to link with "does not provide an export named
            // 'createZstdDecompress'" and the adapter never answers
            // `initialize`; on 22.15.0 a session runs a plain turn, an MCP call,
            // a declined async question, a `/review`, the spend-limit failures
            // and the provider refusal as on 24 (measured). `engines` is still
            // absent. A 23.0–23.7 passes the comparison without the export, an
            // odd line nobody should still run.
            //
            // (xxx) **GPT-6.3 Astra is codex's new default** (0.177, priority
            // 1, 272K, the first model with the `persistent` effort and `audio`
            // input). The snapshot is regenerated (15 slugs), the model
            // placeholders move to it, and `codex_model_catalog` checks the
            // text of the new `model_messages.persistent_turn_budget`. A model's
            // `persistent` effort reaches the composer like any other level,
            // named by the adapter's option.
            //
            // (yyy) **A usage or spend limit rejects the prompt** (#865):
            // `-32003` with the message, the AIR terminal record moved from the
            // response `_meta` (under a disguised `end_turn`) to
            // `error.data._meta`, and the spend limits now filed `limit` with no
            // Retry by the adapter itself. `connection` reads the record off the
            // rejection as it did off the response, so the failure line and its
            // category stay, and keeps `reclassify_codex_spend_limit` for an
            // older adapter found on PATH (a no-op on 2.14).
            //
            // (zzz) **A provider refusal is typed** (#859): `session/load` and
            // `session/resume` answer `-32600` with `data.reason`
            // (`model_provider_mismatch` / `model_provider_not_configured` /
            // `model_provider_policy_conflict`), a message naming the chat's
            // provider, and codex's own text, now without the config.toml hint,
            // in `data.details`. `classify_session_load_error` reads the reason
            // first and the text stays the fallback for older adapters.
            //
            // (aaaa) **The account's quota is pushed** (#865):
            // `quota/status_update` on the connection whenever codex reports
            // new rate limits (after a turn, for a ChatGPT login; a provider
            // that has none pushes one empty `codex` pool), the shape
            // claude-agent-acp 0.117.0 sends. Codex's pool and spend cap are
            // folded into the usage page's figures for the login the session
            // runs on (`usage_limits::observe_codex_quota`). codeg never asks
            // `quota/status`: its own read already answers that.
            //
            // (bbbb) Inert or not adopted. The heartbeat block a Codex App
            // automation ends its answer with (#858) is dropped live; the
            // history parser drops it the same way (`parsers::codex`). The new
            // `after:` cursors (#856) go only to a client that declares
            // `session.cursors`, which codeg does not (it rewinds by
            // `before:<turnId>`, unchanged). `_providers/models` (#828), Ultrafast
            // (#861, offered only where a catalog lists the tier, which the
            // bundled one does not), a pending login replaced by a new one
            // (#869), saved project trust (#870), AuthRequired on a failed
            // account read (#753), the question text as an async form's
            // `message` (#873: codeg reads the questions from the fields), v2
            // background work (#872), session deletion and fork errors
            // (#868, #871), and `_auth/status_update` reporting `not_required`
            // for a custom provider (no consumer) change nothing codeg reads.
            // codex 0.177 moves the goal tools and `request_user_input` out of
            // the default tool list (deferred namespaces / Plan mode) and stops
            // writing `collaboration_mode` into a turn context whose mode was
            // never set; a set mode is still written, so the plan-approval
            // filter in `parsers::codex` keeps its signal (measured on
            // gpt-5.5, gpt-6.1-sol and gpt-6.3-astra).
            //
            // 2.15.0 (2026-12-14) moves `@openai/codex` ^0.177.3 → ^0.177.4
            // (the fallback above follows; the bundled catalog is the one the
            // snapshot already holds). The forty-two live scenarios replay as
            // on 2.14.1 bar what (cccc)–(eeee) say.
            //
            // (cccc) **Node 20.3.0 is the floor again** (#884; (www) is
            // undone). The bundle reads `zlib.createZstdDecompress` off the
            // namespace when a compressed rollout is opened, instead of
            // importing it by name, so 20.3.0 and 22.14.0 answer `initialize`
            // again and on 20.3.0 the forty-two scenarios replay as on 24
            // (measured). Without the export a `.jsonl.zst` rollout is
            // unreadable to the adapter (read from the source): the stored
            // settings `session/options` reports and a stored subagent's
            // messages fall back as for a rollout that is not local (load and
            // resume take theirs from the app-server), and Air's
            // `transcriptTextSnapshot` (which codeg never asks for) fails
            // `-32603` on compressed legacy history. codex writes `.zst` only behind
            // `local_thread_store_compression`, still "under development" and
            // off in 0.177.4, and `parsers::codex` skips such rollouts anyway.
            //
            // (dddd) **The title thread runs bare** (#661, #629): the
            // ephemeral `gpt-5.6-luna` thread that names a new session starts
            // read-only, with hooks off and every `mcp_servers` entry of the
            // effective config.toml disabled, and is unsubscribed once its
            // turn ends. Until now each titled session started the user's
            // config.toml MCP servers once more for that thread and kept them
            // until codex-acp exited; that includes the servers codeg's MCP
            // settings write there. Nothing to adapt: codeg-mcp and the other
            // servers codeg forwards arrive on `session/new`, which the title
            // thread never had, and a `UserPromptSubmit` hook already never saw
            // the title prompt on 2.14.1 (measured); hooks off also keeps a
            // `SessionStart` hook from running for it.
            //
            // (eeee) Inert. A quota meter carries the `/status` `label` ("5h
            // limit", "Weekly limit", #885); `usage_limits::sources::codex`
            // names a window by its length (`window`, unchanged) and localises
            // it, so the label is not read. `/status` itself names a seven-day
            // window "Weekly limit" and any other whole-day one "<n>d limit".
            //
            // 2.16.0 (2026-12-15) keeps `@openai/codex` ^0.177.4 (same bundled
            // catalog) and the Node 20.3.0 floor; the ACP SDK moves to ~2.15.0.
            // The forty-two live scenarios, plus codeg's fork flow (fork naming
            // the servers, `session/resume` of the fork naming them again, the
            // parent closed, a prompt and an MCP call on the fork), replay as
            // on 2.15.0 bar what (ffff)–(hhhh) say.
            //
            // (ffff) **Speed is one select** (#902): `fast-mode` keeps its id
            // but is named "Speed" with values `off` (Standard), `fast` and,
            // where the catalog lists the tier, `ultrafast`; the separate
            // `ultrafast-mode` switch is gone. `on` is `-32602` (measured, as
            // is an initial `configOptions` entry of `on`, which is dropped
            // silently), so a saved Fast pick replays as `fast` and a saved
            // `ultrafast-mode` is dropped (`connection::heal_codex_speed_pick`).
            // A three-value select is no longer read as a switch, and its
            // Standard value stays out of the composer's summary
            // (`session-settings.ts`).
            //
            // (gggg) **A reopened thread keeps its settings** (#890, #898):
            // `session/load` and `session/resume` answer with the thread's own
            // model, effort and permission mode (measured: read-only / high
            // after a session set them, where 2.15.0 reported agent / medium),
            // and prompts on it send no sandbox until a mode is picked. codeg's
            // replay of a conversation's stored selection is then mostly a
            // no-op, and `INITIAL_AGENT_MODE` (the sandbox mode in Codex's
            // settings) still wins over the stored permissions. A thread whose
            // stored permissions no offered mode represents is refused `-32600`
            // ("The saved session permissions do not match an available
            // mode."), which codeg shows as its own banner instead of falling
            // back to `session/new` (`permissions_mismatch`).
            //
            // (hhhh) Inert. #900 reloads a loaded thread whose reopen names MCP
            // servers; codeg's post-fork resume names the fork's own servers
            // and was measured to restart none (one codeg-mcp process before
            // and after, 91 ms) — the fork's prompts and MCP calls run as on
            // 2.15.0. #899 adds the standard `session/rewind` (needs the
            // undeclared `session.cursors`); the AIR `_session/rewind` codeg
            // sends replays as before (rewind, rewind_mid, rewind_load and the
            // refusals). #874 rejects a terminal provider failure only for a
            // client without `sessionFailure`; codeg declares it, so the turn
            // still ends `end_turn` with the record. #896 scopes the skills of
            // `additionalDirectories`, which codeg never sends.
            //
            // 2.16.1 (2026-12-16) moves `@openai/codex` to ^0.178.0 and keeps
            // the Node 20.3.0 floor and the ACP SDK. The same scenarios against
            // 2.16.0 differ only in timing, the fake model's call counts and
            // what (iiii)–(jjjj) say.
            //
            // (iiii) **Commands carry their shell wrapper** (#821): a command's
            // `rawInput.command`, live, replayed and in its approval, is the
            // command Codex runs (`/bin/zsh -lc 'touch …'`, measured), where
            // 2.16.0 sent the bare script for one parsed `unknown` action and
            // in every approval. Titles keep dropping it. The approval card
            // lifts a wrapper whose script is exactly one quoted word
            // (`permission-request.ts`, `liftShellWrapper`), and the tool rows
            // read a double-quoted script as the shell does.
            //
            // (jjjj) **A new session keeps the workspace's sandbox** (#903):
            // `session/new` reports the permissions Codex resolves from the
            // config (measured: a project `sandbox_mode = "read-only"` now
            // opens `read-only` where 2.16.0 opened `agent` and wrote), and
            // `[sandbox_workspace_write]` is honoured when a workspace mode is
            // picked. `INITIAL_AGENT_MODE` still wins. The (gggg) refusal can
            // now come from a new session too and drops "saved" ("The session
            // permissions do not match an available mode."), which
            // `connection::codex_restored_permissions_unavailable` matches in
            // both wordings. Inert: #907 replays a pasted image as an ACP
            // `image` block (codeg renders history from the rollout, not the
            // replayed user chunks), #886 loads a parent whose subagent record
            // omits the effort.
            distribution: AgentDistribution::Npx {
                version: "2.16.1",
                package: "@agentclientprotocol/codex-acp@2.16.1",
                cmd: "codex-acp",
                args: &[],
                env: &[],
                node_required: Some("20.3.0"),
            },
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
            // same day. This pin is 2.6.6 (2026-12-20), which the registry
            // entry names too, with the same sha256s; GitHub's "latest" marks
            // it as well (it still marked 1.19.6 when 2.4.3 was pinned). The
            // archives keep the 1.x names and layout, a single `opencode` /
            // `opencode.exe` at the root, and the darwin binaries carry the
            // Developer ID signature 1.18.34 introduced: 2.6.6's darwin-arm64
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
            distribution: AgentDistribution::Binary {
                version: "2.6.6",
                cmd: "opencode",
                args: &["acp"],
                env: &[],
                platforms: &[
                    PlatformBinary {
                        platform: "darwin-aarch64",
                        url: "https://github.com/anomalyco/opencode/releases/download/v2.6.6/opencode-darwin-arm64.zip",
                        sha256: None,
                    },
                    PlatformBinary {
                        platform: "darwin-x86_64",
                        url: "https://github.com/anomalyco/opencode/releases/download/v2.6.6/opencode-darwin-x64.zip",
                        sha256: None,
                    },
                    PlatformBinary {
                        platform: "linux-aarch64",
                        url: "https://github.com/anomalyco/opencode/releases/download/v2.6.6/opencode-linux-arm64.tar.gz",
                        sha256: None,
                    },
                    PlatformBinary {
                        platform: "linux-x86_64",
                        url: "https://github.com/anomalyco/opencode/releases/download/v2.6.6/opencode-linux-x64.tar.gz",
                        sha256: None,
                    },
                    PlatformBinary {
                        platform: "windows-aarch64",
                        url: "https://github.com/anomalyco/opencode/releases/download/v2.6.6/opencode-windows-arm64.zip",
                        sha256: None,
                    },
                    PlatformBinary {
                        platform: "windows-x86_64",
                        url: "https://github.com/anomalyco/opencode/releases/download/v2.6.6/opencode-windows-x64.zip",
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
            // postinstall clones the OFFICIAL repo at tag v1.0.8 verifying the
            // full commit SHA (a6a70598…), bootstraps an isolated, uv-managed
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
            // Known regression on 1.0.8, measured and as on 0.23.1. From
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
            // viewer (both setups measured on macOS on 0.23.4; on 1.0.3, 1.0.4
            // and 1.0.8 the child setup was re-measured, and the code that
            // spawns the daemon, `hermes_cli/gateway_runtime_start.py`, only
            // moved its choice of Python into `_daemon_python` in 1.0.3
            // (measured: the npm venv's) and now reaps the child from a thread,
            // and 1.0.4 and 1.0.8 leave it byte for byte: still detached into
            // its own session as the viewer's child on POSIX, and through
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
            // the attach again 1.0.3 to 1.0.4 and 1.0.4 to 1.0.8): a viewer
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
            // unless given `-y`). Nothing here is new in 1.0.8 (viewers have
            // attached this way since 0.22.3), and codeg does nothing about it.
            //
            // Otherwise 1.0.8 answers as 1.0.4, 1.0.3, 0.23.6 and 0.23.1 did
            // (except `sessionCapabilities.close`, above), as far as checked:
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
            // (34 on 0.23.6, unchanged through 1.0.8) with every column
            // `parsers::hermes` reads; 0.23.2 added
            // `sessions.prompt_cache_clock` and a `resumable_subagents` table,
            // and 0.23.3 moved Hermes' own store access behind a persistence
            // interface without moving the file. A session 0.23.6 wrote loads,
            // resumes and continues on 1.0.3 after its daemon died, the open
            // migrating the file to 35, and one 1.0.3 wrote does the same on
            // 1.0.4, and one 1.0.4 wrote on 1.0.8. Sessions are
            // `local-<64 hex>` with `source = 'local'`.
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
            // `hermes --version` prints `Hermes Agent v1.0.8 (2026.9.24) ·
            // stable · local a6a705983d77` first, which is the line codeg
            // parses; the update check it runs next took 4 s with a route to
            // GitHub and 11.4 s with the proxy black-holed (8 s and 11.8 s on
            // 1.0.4, measured alongside). From 1.0.0 the official
            // installers and `hermes setup` offer to start Hermes at login, on
            // by default; neither the npm postinstall nor `hermes acp --setup`
            // (still `hermes model` plus a browser-tools prompt) does, and no
            // LaunchAgent was written.
            //
            // Launch preference: `resolve_npx_command("hermes")` checks PATH,
            // then `~/.local/bin` (the official installer's target), then the
            // npm global prefix. Whatever is on the app's PATH wins first; past
            // that, an official-installer `hermes` (which self-updates)
            // outranks the npm-managed copy even when the app's PATH lacks
            // `~/.local/bin`. The npm global install is the managed/one-click
            // channel codeg's Install button drives.
            distribution: AgentDistribution::Npx {
                version: "1.0.8",
                package: "hermes-agent@1.0.8",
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
            // 2.190.0, 2.191.1 and 2.191.3, need codeg's help.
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
            distribution: AgentDistribution::Npx {
                version: "2.191.3",
                package: "@tencent-ai/codebuddy-code@2.191.3",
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
            // call settles (`KimiToolTitles` in `acp::connection`); by Kimi's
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
            // wording, live (`kimi_plan_review_misreported_failure` in
            // `acp::connection`) and in history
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
            //   the retry banner (`connection::kimi_retry_event`); Kimi sends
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
            distribution: AgentDistribution::Npx {
                version: "2.10.2",
                package: "@moonshot-ai/kimi-code@2.10.2",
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
            // pi-acp accepts ACP-wire `mcpServers` but drops them (does not
            // forward to pi), and pi has no native MCP. supports_mcp stays
            // `true` only to satisfy the `only_openclaw_opts_out_of_mcp`
            // invariant — actual wire forwarding is short-circuited in
            // `connection.rs` (see the skip-list), so neither user servers nor
            // the codeg-mcp companion are futilely forwarded.
            supports_mcp: true,
            name: "Pi",
            description: "Self-extensible coding agent (ACP via pi-acp)",
            // pi-acp spawns `pi --mode rpc` as a child, so `pi` (npm
            // `@earendil-works/pi-coding-agent`, at least
            // `PI_MIN_RUNTIME_VERSION`) must be resolvable on PATH — or
            // pointed at a custom build via the `PI_ACP_PI_COMMAND` env (see
            // BYO-pi). Args are empty: the ACP server is the default mode
            // (`npx -y pi-acp`, no subcommand). `node_required` follows pi's
            // 22+ requirement (pi-acp's own engines say >=20). The embedded
            // context env lets pi-acp advertise `promptCapabilities.embeddedContext`.
            //
            // 0.0.35 (`git diff v0.0.34 v0.0.35 -- src`) changes only session
            // names, and `initialize` is unchanged:
            // - a session from `session/new` is named when its first turn
            //   starts, unless pi already has a name for it: the prompt's text
            //   blocks, collapsed and cut to 80 code points, stored through
            //   pi's `set_session_name` (a `session_info` entry) and published
            //   as `session_info_update.title`. codeg does not take that name
            //   for the session's title, live or in the history parser
            //   (`session_title::PiPromptTitle`,
            //   `parsers::pi::is_pi_acp_prompt_name`): it is a worse spelling
            //   of the title the first prompt already gives the row, with the
            //   file links codeg writes left unfolded and often cut in half;
            // - pi's `session_info_changed` event and `/name` are published as
            //   `session_info_update.title` (`null` once a name is cleared,
            //   which codeg ignores, as it does every cleared title);
            // - `session/load` publishes the session's name, or its first
            //   prompt cut the same way, before it answers. codeg binds a row
            //   to the connection only at its first prompt, so that title is
            //   dropped (`session_title::publish_native_title`), and the parser
            //   reads the same file anyway;
            // - an empty `session_info` name now clears the name in pi-acp's
            //   own session list as it does in pi, which codeg's parser has
            //   always followed (`session_name`).
            //
            // 0.0.36 (`git diff v0.0.35 v0.0.36 -- src`, measured live against
            // pi 1.10.0 and 0.87.1 with a fake chat-completions provider) keeps
            // session naming, `session_info` and pi's session files as they
            // were: the same record types and keys, the same name after the
            // first prompt, and either version loads a session the other wrote.
            // What changes for codeg:
            // - `auto_retry_start` appends pi's `errorMessage`:
            //   `Retrying (attempt 1/2, waiting 1s)... 429: {…}`; the
            //   suffix is accepted and dropped (`pi_parse_retry_announcement`),
            //   and `Retry finished, resuming.` is no longer sent once the
            //   retries run out;
            // - a failed prompt is a JSON-RPC error, no longer a silent
            //   `end_turn`: -32603 with the provider's reason ("…(after 2
            //   retries)"), or -32000 with `authMethods` for an auth failure;
            //   a `length` finish is `max_tokens`. Both go through the generic
            //   prompt-rejection path and leave the session usable;
            // - `initialize` adds top-level `_meta.steering.supported` and
            //   `sessionCapabilities.close`. pi-acp honors `promptRequired`,
            //   and codeg steers Pi natively from this release, given pi
            //   0.84.4+ (see `steering_prompt_required_min_version`);
            // - pi's extension commands, prompt templates and skills are listed
            //   from `get_commands` (each with an `input` hint) and expanded or
            //   run by pi. On pi 0.99.0+ a command that starts no model run ends
            //   its turn (on older pi it never does, as with 0.0.35); its
            //   `extension_error` arrives as a `notify`-marked chunk, and
            //   `display: true` custom messages as unmarked prose. codeg shows
            //   every `notify`-marked chunk as a session notice (a toast at its
            //   level, as pi itself does) and counts it as the turn's output,
            //   so `/ping` answering only "pong" is not an empty turn;
            // - `ctx.ui.select` options that decline ("No", "Cancel") are
            //   `reject_once`; ids are still `choice-N`;
            // - one pi process is kept per session until `session/close` or
            //   disconnect (0.0.35 killed the others); codeg opens one session
            //   per connection;
            // - a model whose name equals its id is shown as `id (provider)`;
            //   `usage_update` may carry `cost` (ignored).
            // MCP servers are still only stored, never forwarded (the model was
            // offered only read/bash/edit/write), and the
            // `get_available_thinking_levels` failure on pi 0.80.10 reads
            // exactly as before.
            distribution: AgentDistribution::Npx {
                version: "0.0.36",
                package: "pi-acp@0.0.36",
                cmd: "pi-acp",
                args: &[],
                env: &[("PI_ACP_ENABLE_EMBEDDED_CONTEXT", "true")],
                node_required: Some("22.0.0"),
            },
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
            // `synthesize_grok_config_options` now reads instead of falling back
            // to the first row. One whose model a fetched xAI model list no
            // longer offers is still switched to the default with that notice
            // and a `selected` row (1.0.89, 1.0.92, 1.0.97, 1.0.98, 1.0.104,
            // 1.0.106, 1.0.112 and 1.0.116 alike).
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
            //     notice staying as its reply (`zcode_stop_reason`), so an
            //     automation run or a delegation that hits one fails as it did
            //     on 0.94.0. The same goes for the "[Request failed: …]" text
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
            // notices `zcode_stop_reason` matches included: `src/i18n.ts`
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
            // failure notices `zcode_stop_reason` matches included: the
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
            //     chunk for `zcode_stop_reason`.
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
            // `turnMs`, and `zcode_stop_reason` only whether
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
            // so `zcode_stop_reason` and the notice list still match. The
            // rest runs only in the hub, the V2 face, a relay engine or the
            // desktop-app launcher. Not measured: whether the official CLI
            // starts a forwarded stdio MCP server.
            distribution: AgentDistribution::Npx {
                version: "0.118.3",
                package: "zcode-acp-server@0.118.3",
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
            // entry used to say (see the claude entry's (p) for the correction:
            // `build_client_capabilities` advertises the capability and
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
            // 0.14.0 从 claude-agent-acp / codex-acp 移植了一批按客户端声明门控的特性，
            // `dsh-*` 仍是 0.2.2-rc.5（三个被镜像的布局不变），`engines.node` 不变，
            // `@agentclientprotocol/sdk` 1.4.0 → 2.12.1（线上仍是 ACP v1）。codeg 的落点：
            //
            // * **AIR**：`connection::air_capabilities_for` 给 DeepSeek 声明
            //   `sessionFailure` + `recommendedValue` + `sessionRewind`（上游
            //   `AIR_CAPABILITIES` 正好这三项，握手应答回声交集）。`loadReplayEnd` 同 claude
            //   (dddd) 不声明。效果：模型请求重试不再以 `（模型请求失败：…）` 拼进实时回答，
            //   改发 `session_info_update._meta.jetbrains.air.sessionFailure`（重试横条）；
            //   失败的一轮以 `end_turn` + 同一条记录应答（`response_session_failure`），
            //   不再是 `-32603`；拒答变成记录。模型 / 推理档位下拉带推荐值，模型条目带
            //   `reasoningEfforts`，提问表单多一个 `<id>_custom`「其他」字段（
            //   `is_custom_answer_property` 照旧跳过，卡片自己的「其他」答在主字段上，
            //   上游仍按自定义答案解码）。这些读取端都按形状、不按 agent，代码不用动。
            //   DeepSeek 的工具调用 `_meta` 不随 AIR 变化，所以**不进**
            //   `air_contract::speaks_air_contract`。
            // * **预测下一条输入**：AIR 块本身就会打开它（每个正常结束的回合多一次模型
            //   请求）。`prompt_suggestion_update` 改按「声明了 AIR」读；没人输入的连接
            //   （自动化、个人助理、codeg-cli、一次性生成、聊天渠道）由
            //   `connection::apply_prompt_suggestion_env_policy` 强制
            //   `DEEPSEEK_ACP_PROMPT_SUGGESTIONS=false`，同 codex。
            // * **编辑重发**（`_session/rewind`，游标 `before:<user/message 的 data.id>`）：
            //   `supports_rewind` 加上 DeepSeek，握手回声就是版本门。`parsers::deepseek`
            //   给开启日志回合的那条用户消息记 `agent_message_id`（中途引导进去的消息上游
            //   拒绝回退，不给 id），并按回退落下的 tombstone（下一轮第一步写的空
            //   `system/message` + 顶层 `surfaceOp.replace`，遮住的源里有非 system 事件）
            //   隐藏被撤回的回合，费用照计。tombstone 没落盘（下一次 prompt 前进程退出、
            //   或那条消息先被压缩）时两支都保留，与上游一致。`session.cursors` /
            //   `cursor_update` 与 fork 的 `cursorId` 同 claude/codex 不接。
            // * **回合中途引导**（`_session/steering`）：见
            //   `steering_prompt_required_min_version` 的 DeepSeek 分支（下限 0.14.0）。
            //   引导进去的消息在日志里落在同一回合的两步之间，`parsers::deepseek` 在那里
            //   把回答拆成两段，否则它会排在整段回答之后。
            // * 不接的：`session.notices`（DeepSeek 只拿它发实时重试提示，而 AIR 失败记录
            //   优先，声明了也无效）；`PromptResponse.usage` / `_meta.quota`（内置 agent
            //   的用量以日志为准，再读会重复计）；`session/set_title`（codeg 对谁都不发，
            //   改名留在 codeg 的库里；上游改名写的仍是 `session/title`，解析器已按
            //   last-wins 读）。
            // * MCP：起不来的 server 不再让 `session/new` 失败，而是一张
            //   `mcp__<name>__startup` 的失败工具卡（id 前缀 `mcp_startup.`，与 codex 同形，
            //   前端按前缀通用处理）并在后台重连；`/mcp` 只在挂了 MCP 的会话里出现、不进
            //   日志。SSE 实测仍整条 `-32602`，两道过滤保留。
            //
            // Keep `version` and `package` moving together: `version` is what
            // the agents list shows as the upgrade target beside the installed
            // version, so a drift leaves the Upgrade button installing one
            // version while the row keeps calling it stale.
            distribution: AgentDistribution::Npx {
                version: "0.14.0",
                package: "deepseek-acp@0.14.0",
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
            // conversation is reopened. Only Claude Code's out-of-turn activity
            // is followed through its transcript (`acp::background_watch`);
            // re-check this on the next bump. 1.1.81 also waits only 5 seconds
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
            // 1.2.1 (1.1.0, 1.1.30, 1.1.50, 1.1.64, 1.1.75, 1.1.81, 1.1.83,
            // 1.1.84, 1.1.86, 1.1.87, 1.1.88, 1.1.89, 1.1.91, 1.1.98, 1.1.100,
            // 1.1.103, 1.1.104, 1.1.105, 1.1.106, 1.1.107, 1.1.112, 1.2.1)
            // takes the flag, and 1.1.30 and 1.1.64 open sessions with it as
            // without it.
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
            // codeg follows only Claude Code's out-of-turn activity
            // (`acp::background_watch`) and the frontend drops every other
            // agent's out-of-turn deltas, so that reply would show only after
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
            // `no` / `vVt` in 1.1.112 and `No` / `aZt` in 1.2.1 (the minified
            // names change every build), so grepping the bundle for the full
            // literal returns nothing — grep the bare suffix instead, the same
            // trap `parsers::qoder` documents for the config-dir vars.
            //
            // Registry env is only the base: `merge_agent_env` lets a per-agent
            // `runtime_env` override it, so a user who wants the redaction back
            // sets `QODER_EXPOSE_TOKEN_USAGE=0` in the agent's env settings.
            distribution: AgentDistribution::Npx {
                version: "1.2.1",
                package: "@qoder-ai/qodercli@1.2.1",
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
            // Verified handshake against 1.6.2 (the pin below): `agentInfo =
            // {name: "Antigravity ACP Server", version: "1.6.2"}`,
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
            // selectors are therefore built per agent in `acp::connection`
            // (see `synthesize_kiro_model_option`).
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
            distribution: AgentDistribution::Npx {
                version: "1.100.1",
                package: "command-code@1.100.1",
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
        assert_eq!(ANTIGRAVITY_CLI_VERSION, "1.6.2");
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
        // release tag (`.../download/1.6.2/agy_cli_windows_x64.zip`).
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

    #[test]
    fn steering_prompt_required_min_version_gates_claude_codex_deepseek_and_pi() {
        // The native-steering policy bit: only an adapter that honors the
        // `promptRequired` opt-in AND keeps the owning prompt in flight across
        // a steered turn gets a minimum version. The floor is the release that
        // fixed the latter (claude-agent-acp 0.65.0 / #958), NOT the one that
        // introduced the opt-in — every 0.64.x settles the prompt early (#934).
        // codex-acp's active path always kept the prompt in flight, and 2.4.0
        // (#593) is the first release with the opt-in. Everyone else stays
        // None and rides the MCP pull channel. Flipping an agent on here
        // without the runtime `agent_info.version` proof is not enough by
        // design.
        assert_eq!(
            steering_prompt_required_min_version(AgentType::ClaudeCode),
            Some("0.65.0")
        );
        assert_eq!(
            steering_prompt_required_min_version(AgentType::Codex),
            Some("2.4.0")
        );
        // deepseek-acp shipped `_session/steering` and the opt-in together.
        assert_eq!(
            steering_prompt_required_min_version(AgentType::DeepSeek),
            Some("0.14.0")
        );
        // pi-acp shipped steering and the opt-in together in 0.0.36.
        assert_eq!(
            steering_prompt_required_min_version(AgentType::Pi),
            Some("0.0.36")
        );
        for agent in [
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
    fn only_codex_steering_waits_out_an_open_permission_card() {
        // codex drops a note injected during an approval when the answer is
        // `cancel`, so its notes queue while a card is open. Claude keeps
        // steering through one, as it always has.
        assert!(steering_waits_out_open_permission(AgentType::Codex));
        for agent in [
            AgentType::ClaudeCode,
            AgentType::DeepSeek,
            AgentType::Pi,
            AgentType::Gemini,
            AgentType::Grok,
            AgentType::Custom("acme"),
        ] {
            assert!(!steering_waits_out_open_permission(agent), "{agent:?}");
        }
    }

    #[test]
    fn claude_agent_acp_package_is_the_package_claude_code_pins() {
        // A custom agent gets the Claude Code steering policy when its adapter
        // reports exactly this name, so the name must stay the package the
        // built-in entry actually runs.
        let AgentDistribution::Npx {
            package, version, ..
        } = get_agent_meta(AgentType::ClaudeCode).distribution
        else {
            panic!("Claude Code is an npx agent");
        };
        assert_eq!(package, format!("{CLAUDE_AGENT_ACP_PACKAGE}@{version}"));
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
    fn goal_control_is_out_of_band_gates_codex_only() {
        // codex changes the goal through an app-server RPC, so codeg may follow
        // a pause/clear with the interrupt that actually stops the work. claude
        // delivers the same request as the prompt text "/goal clear" — killing
        // that turn would kill the clear — and every unverified adapter fails
        // closed onto the same "don't touch the turn".
        assert!(goal_control_is_out_of_band(AgentType::Codex));
        assert!(!goal_control_is_out_of_band(AgentType::ClaudeCode));
        for agent in [
            AgentType::Gemini,
            AgentType::OpenClaw,
            AgentType::Grok,
            AgentType::Antigravity,
            AgentType::Custom("acme"),
        ] {
            assert!(!goal_control_is_out_of_band(agent));
        }
    }

    #[test]
    fn registry_pins_current_acp_agent_versions() {
        assert_npx_version(
            AgentType::ClaudeCode,
            "0.119.1",
            "@agentclientprotocol/claude-agent-acp@0.119.1",
            Some("22.0.0"),
        );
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
            "2.191.3",
            "@tencent-ai/codebuddy-code@2.191.3",
            Some("22.0.0"),
        );
        // Kimi Code must never land on 0.37.0–0.38.0: every session in that
        // range dies on the codeg-mcp stdio entry (see the registry entry).
        assert_npx_version(
            AgentType::KimiCode,
            "2.10.2",
            "@moonshot-ai/kimi-code@2.10.2",
            Some("24.15.0"),
        );
        assert_npx_version(
            AgentType::Codex,
            "2.16.1",
            "@agentclientprotocol/codex-acp@2.16.1",
            Some("20.3.0"),
        );
        assert_npx_version(AgentType::Pi, "0.0.36", "pi-acp@0.0.36", Some("22.0.0"));
        assert_npx_version(
            AgentType::Grok,
            "1.0.116",
            "@xai-official/grok@1.0.116",
            Some("20.0.0"),
        );
        assert_npx_version(
            AgentType::DeepSeek,
            "0.14.0",
            "deepseek-acp@0.14.0",
            Some("22.19.0"),
        );
        assert_npx_version(
            AgentType::Qoder,
            "1.2.1",
            "@qoder-ai/qodercli@1.2.1",
            Some("20.9.0"),
        );
        assert_npx_version(
            AgentType::CommandCode,
            "1.100.1",
            "command-code@1.100.1",
            Some("22.0.0"),
        );
        assert_binary_version(AgentType::OpenCode, "2.6.6", "/releases/download/v2.6.6/");
        // Hermes rides the community npm bridge (upstream retired its PyPI
        // channel at 0.19.0; see the registry entry). The npm package version
        // tracks the upstream version 1:1, and the pin must stay EXACT — the
        // audited wrapper code is only what the pinned version ships.
        assert_npx_version(
            AgentType::Hermes,
            "1.0.8",
            "hermes-agent@1.0.8",
            Some("20.0.0"),
        );
    }

    /// The settings panel's "this pi is too old" warning and the backend's
    /// upgrade message must name the same floor.
    #[test]
    fn pi_min_runtime_version_matches_the_settings_panel() {
        let panel = include_str!("../../../../../src/lib/pi-config.ts");
        let declaration = format!("PI_MIN_RUNTIME_VERSION = \"{PI_MIN_RUNTIME_VERSION}\"");
        assert!(
            panel.contains(&declaration),
            "src/lib/pi-config.ts must declare {declaration}"
        );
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

    // Only Claude Code and Codex ship as a third-party ACP adapter wrapping a
    // vendor CLI of a different name. Every other agent's registry `cmd` IS the
    // vendor CLI, so claiming an adapter relation for one would make preflight
    // explain a split that doesn't exist.
    #[test]
    fn acp_adapter_relation_covers_only_wrapper_agents() {
        for agent_type in all_acp_agents() {
            let relation = acp_adapter_relation(agent_type);
            let expected = matches!(
                agent_type,
                AgentType::ClaudeCode | AgentType::Codex | AgentType::ZCode
            );
            assert_eq!(
                relation.is_some(),
                expected,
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
