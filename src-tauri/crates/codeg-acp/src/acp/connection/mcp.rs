//! MCP delivery: wire MCP servers and the codeg-mcp companion injection.

use super::*;
use crate::acp::dialect::CallLimit;
use crate::drivers::CODEG_MCP_SERVER;

/// Whether MCP servers forwarded over the ACP wire (`session/new.mcpServers`)
/// actually reach the agent's model. Almost all agents deliver them, and the
/// natively driven ones (Claude Code, Codex, Pi) take them through their
/// drivers.
///
/// Cline accepts the field and drops it (its dialect says so,
/// [`crate::acp::dialect::cline`]), and a codeg-mcp injected there would
/// falsely mark delegation, feedback and ask as available, so injection is
/// gated on this. Its ACP agent (`apps/cli/src/acp/acpAgent.ts`)
/// keeps the `mcpServers` of `session/new` and `session/load` in its session
/// state and never reads them back: the config it starts each session with
/// carries no MCP servers, and the SDK connects only the servers in cline's own
/// `cline_mcp_settings.json` and its plugins. Checked in the source of every
/// release from 3.0.55 through 3.0.77, and live on 3.0.71 through 3.0.77: a
/// stdio server sent on `session/new` is never started, while one in the settings
/// file is, and its tools reach the model. User servers still reach Cline,
/// through that file (see [`agent_reads_own_mcp_config`]); the codeg-mcp
/// companion, which only travels over the wire, cannot.
pub fn agent_delivers_wire_mcp(agent_type: AgentType) -> bool {
    !crate::acp::dialect::dialect_for(agent_type).handshake_flag(
        crate::acp::dialect::HandshakeFlag::NoWireMcp,
        agent_type,
        None,
    )
}

/// Whether the built-in `codeg-mcp` companion can reach `agent_type`'s
/// sessions at all: the agent takes MCP servers on `session/new`
/// (`supports_mcp`) and hands them to its model
/// ([`agent_delivers_wire_mcp`]). Whether it is injected into a given launch
/// still depends on the tool groups switched on in Settings. The MCP
/// inventory shows the companion as a read-only row for these agents.
pub fn agent_takes_codeg_mcp(agent_type: AgentType) -> bool {
    registry::get_agent_meta(agent_type).supports_mcp && agent_delivers_wire_mcp(agent_type)
}

/// Agents that load the MCP servers codeg's MCP page manages from their OWN
/// config file, so [`load_mcp_servers_for_agent`] forwards none of them over
/// the wire; see the notes there for each one.
///
/// The MCP engine tells the page the same thing per agent
/// (`commands::mcp_engine::agents::spec`'s `delivery`); a test there keeps the
/// two lists in step.
pub fn agent_reads_own_mcp_config(agent_type: AgentType) -> bool {
    crate::acp::dialect::dialect_for(agent_type).handshake_flag(
        crate::acp::dialect::HandshakeFlag::ReadsOwnMcpConfig,
        agent_type,
        None,
    )
}

/// Load MCP servers configured for `agent_type` and convert them into the
/// ACP wire format. Errors and unsupported entries are logged and skipped so
/// a single malformed entry never blocks a session from starting.
///
/// `env` is the environment the agent is launched with: a `CODEX_HOME` or
/// `CLAUDE_CONFIG_DIR` set in the agent's own settings moves the file its
/// servers are read from, the same way it moves the file the MCP page shows
/// and edits. An entry the agent's own flag turns off (Codex's
/// `enabled = false`) is not sent.
pub(super) fn load_mcp_servers_for_agent_with_env(
    agent_type: AgentType,
    env: &crate::parsers::AgentEnv,
) -> Vec<McpServer> {
    // Hermes, Kimi Code, Grok, and Cursor each read their own native MCP
    // config at launch — Hermes from `~/.hermes/config.yaml` (`mcp_servers`,
    // registered as `mcp-<name>` toolsets), Kimi Code from
    // `~/.kimi-code/mcp.json` (`mcpServers`, through its dialect,
    // `acp::dialect::kimi_code`), Grok from `~/.grok/config.toml`
    // (`[mcp_servers.<name>]`), Cursor from `~/.cursor/mcp.json`
    // (`mcpServers`, shared with the IDE). codeg manages those files directly
    // via the MCP settings UI, so forwarding the same servers over the ACP
    // wire here would double-register them — skip it. (The built-in
    // `codeg-mcp` companion is injected separately by `inject_codeg_mcp`, so
    // it still reaches them.)
    //
    // DeepSeek is deliberately NOT in this set: deepseek-acp reads no MCP file
    // at all, so `$DSH_HOME/mcp.json` (codeg's own store) reaches it ONLY
    // through the wire — skipping it would silently drop every user server.
    //
    // Qoder joins the skip set (`dialect::qoder`).
    //
    // Antigravity joins it too: `agy acp` reads
    // `<GEMINI_HOME>/config/mcp_config.json` (which codeg's MCP settings UI
    // manages) on its own. A wire server sharing a name with one there was
    // hidden behind the file's through 1.5.25; from 1.5.26 both load, the
    // wire one renamed `<name>_<8 hex>` (a hash of its spec), so forwarding
    // the file's servers would mount every one of them twice. The `codeg-mcp`
    // companion is injected separately regardless.
    //
    // Kiro joins it: `kiro-cli acp` loads `<KIRO_HOME>/settings/mcp.json`
    // (default `~/.kiro/settings/mcp.json`) for its default agent — verified
    // against 2.24.1, a stdio server declared only there is initialized and
    // listed (`_kiro.dev/mcp/server_initialized`) on a `session/new` that
    // carries `mcpServers: []`. codeg's MCP settings UI manages that file.
    //
    // Cline joins it as well: it connects the servers in
    // `~/.cline/data/settings/cline_mcp_settings.json`, which codeg's MCP
    // settings UI manages, and ignores the wire list altogether (see
    // `agent_delivers_wire_mcp`), so forwarding that file's servers again only
    // sends entries nobody reads.
    //
    // TRAE CLI joins it through its dialect (`acp::dialect::trae`): it loads
    // its own `traecli.toml` and starts what `session/new` carries as well.
    //
    // Command Code joins it through its dialect (`acp::dialect::command_code`)
    // for the same reason: `command-code acp` loads
    // `~/.commandcode/mcp.json` and starts what `session/new` carries as well
    // (verified against 1.84.0, 1.86.3, 1.88.0, 1.88.1, 1.88.2 and 1.88.4, a
    // server from each source in one session's tool list), and a name on both
    // sides keeps the file's copy, as its docs say and 1.88.0, 1.88.1, 1.88.2
    // and 1.88.4 showed live. codeg's MCP settings UI manages that file.
    //
    // OpenCode joins it through its dialect (`HandshakeFlag::ReadsOwnMcpConfig`,
    // `dialect::opencode`): 2.x loads `mcp.servers` from its own config and
    // lets a wire server of the same name replace that entry.
    if agent_reads_own_mcp_config(agent_type) {
        return Vec::new();
    }
    let entries = match crate::commands::mcp_engine::session::servers_for_session(agent_type, env)
    {
        Ok(map) => map,
        Err(err) => {
            tracing::error!(target: "codeg_lib::acp::connection", 
                "[ACP][{}] failed to read MCP servers from local config: {err}",
                agent_type
            );
            return Vec::new();
        }
    };

    let mut out = Vec::with_capacity(entries.len());
    for (name, spec) in entries {
        match canonical_spec_to_mcp_server(&name, &spec) {
            Ok(server) => out.push(server),
            Err(err) => {
                tracing::warn!(target: "codeg_lib::acp::connection", 
                    "[ACP][{}] skip MCP server '{name}' (cannot map to ACP schema): {err}",
                    agent_type
                );
            }
        }
    }
    out
}

/// Context the connection layer needs to inject the built-in `codeg-mcp`
/// MCP entry. Built once per `run_connection` from the live AppState pieces
/// (broker config, token registry, UDS path) and passed through.
///
/// Optional because some test paths spin up `run_connection` without a
/// full delegation stack — those just skip injection.
/// Injection-time lookup of which agents the user has disabled in settings, or
/// that have no source to run on.
///
/// `start_agent`'s advertised targets must track the live toggle: a
/// disabled agent cannot spawn anyway (`build_session_runtime_env` rejects
/// it), so listing it would only invite doomed
/// calls. Read fresh on every injection — sessions launched before a toggle
/// flip keep their launch-time list, and the spawn-time check stays the hard
/// gate for those.
#[async_trait::async_trait]
pub trait AgentAvailabilityLookup: Send + Sync {
    /// Wire slugs (`AgentType::as_wire`) of the agents disabled in settings,
    /// or without a source that is turned on.
    async fn disabled_agent_wire_slugs(&self) -> Vec<String>;
}

/// [`AgentAvailabilityLookup`] over the live `AppDatabase`: `agent_setting`
/// rows with `enabled = false`, or whose agent has no source turned on. An
/// absent row means enabled (the settings default). A read error fails OPEN —
/// the enum then lists everything rather than taking the whole companion
/// injection down, and the spawn-time disabled check still enforces.
pub struct DbAgentAvailabilityLookup {
    pub db: Arc<crate::db::AppDatabase>,
}

#[async_trait::async_trait]
impl AgentAvailabilityLookup for DbAgentAvailabilityLookup {
    async fn disabled_agent_wire_slugs(&self) -> Vec<String> {
        let conn = &self.db.conn;
        let sources = crate::db::service::agent_instance_service::list_rows(conn, None, false)
            .await
            .inspect_err(|e| {
                tracing::warn!(target: "codeg_lib::acp::connection",
                    "[delegation] reading the agents' sources failed ({e}); \
                     agents without one are offered this launch"
                )
            })
            .ok();
        let can_run = |agent_type: &str| {
            sources.as_ref().is_none_or(|rows| {
                rows.iter()
                    .any(|row| row.enabled && row.agent_type == agent_type)
            })
        };
        match crate::db::service::agent_setting_service::list(conn).await {
            Ok(rows) => rows
                .into_iter()
                .filter_map(|row| {
                    let agent_type = serde_json::from_str::<AgentType>(&row.agent_type).ok()?;
                    let wire = agent_type.as_wire().into_owned();
                    (!row.enabled || !can_run(&wire)).then_some(wire)
                })
                .collect(),
            Err(e) => {
                tracing::warn!(target: "codeg_lib::acp::connection", 
                    "[delegation] reading agent settings failed ({e}); \
                     delegate targets will not be filtered this launch"
                );
                Vec::new()
            }
        }
    }
}

#[derive(Clone)]
pub struct DelegationInjection {
    /// The agents that agents start, for which tools of theirs a launch gets.
    pub collab: crate::acp::collab::Collab,
    pub tokens: Arc<crate::acp::delegation::listener::TokenRegistry>,
    pub socket_path: PathBuf,
    /// Which agents are currently disabled in settings, read at injection
    /// time so `start_agent` only advertises launchable targets.
    pub agent_availability: Arc<dyn AgentAvailabilityLookup>,
    /// Hot-swappable "is live-feedback enabled?" flag. Read at injection time
    /// alongside the broker's delegation flag so `codeg-mcp` is injected when
    /// EITHER feature is on, and the companion is told which tool groups to
    /// expose. Shares the same `tokens` registry and UDS socket as delegation.
    pub feedback: crate::acp::feedback::FeedbackRuntimeConfig,
    /// Hot-swappable "is ask-user-question enabled?" flag. Read at injection
    /// time alongside delegation + feedback so `codeg-mcp` is injected when ANY
    /// of the three is on, and the companion's `--features` lists `ask` to expose
    /// the `ask_user_question` tool.
    pub ask: crate::acp::question::QuestionRuntimeConfig,
    /// Hot-swappable "is get-session-info enabled?" flag. Read at injection time
    /// alongside the other three so `codeg-mcp` is injected when ANY of the four
    /// is on, and the companion's `--features` lists `sessions` to expose the
    /// `get_session_info` tool. No teardown handle (the lookup is stateless).
    pub sessions: crate::acp::session_info::SessionInfoRuntimeConfig,
    /// Hot-swappable chat-authoring flags (`create_automation` /
    /// `create_work_task`). Read at injection time like the others so the
    /// companion's `--features` lists `automations` / `taskboard`. Unlike the
    /// read-only groups these are ALSO re-read at call time by the authoring
    /// access impl — see [`crate::acp::chat_authoring::ChatAuthoringRuntimeConfig`].
    pub authoring: crate::acp::chat_authoring::ChatAuthoringRuntimeConfig,
    /// Hot-swappable "may agents see the built-in browser?" flag. Read here to
    /// decide whether to advertise the `browser` group, and re-read at call
    /// time by the access impl so switching it off stops the agent that is
    /// already running — see
    /// [`crate::acp::browser_tools::BrowserToolsRuntimeConfig`].
    pub browser: crate::acp::browser_tools::BrowserToolsRuntimeConfig,
    /// Hot-swappable computer-use settings. Read here to decide whether to
    /// advertise the `computer` group, and re-read at call time by the access
    /// impl, like the browser's — see
    /// [`crate::acp::computer_tools::ComputerToolsRuntimeConfig`].
    pub computer: crate::acp::computer_tools::ComputerToolsRuntimeConfig,
    /// Question registry handle for the teardown cascade. The `run_connection`
    /// cleanup guard calls `cancel_questions_by_parent` through this so a pending
    /// `ask_user_question` is reclaimed synchronously on disconnect, mirroring
    /// the token's. Shares the same backing
    /// `ConnectionManager` as the listener's question lookup.
    pub questions: Arc<dyn crate::acp::question::SessionQuestionAccess>,
    /// Plan-approval registry handle for Grok's `exit_plan_mode` ext bridge.
    /// Unlike delegation / ask / feedback this is NOT a codeg-mcp feature — it is
    /// Grok's native plan mode — so it has no runtime on/off flag and is always
    /// wired. Shares the same backing `ConnectionManager` as the question lookup.
    /// The `run_connection` handler registers approvals + parks on the reply
    /// through this, and the cleanup guard calls `cancel_plan_approvals_by_parent`
    /// on disconnect (mirroring the question teardown cascade).
    pub plan_approvals: Arc<dyn crate::acp::plan_approval::SessionPlanApprovalAccess>,
}

/// Locate the `codeg-mcp` companion binary across the supported deployment
/// shapes:
///
/// 1. `CODEG_MCP_BIN` env override — explicit absolute path. Lets dev shells,
///    custom installs, and integration tests point at a freshly compiled
///    binary without touching the install layout.
/// 2. Sibling of the running executable — the production layout for every
///    shipping target. Tauri sidecar (`Contents/MacOS/codeg-mcp` on macOS,
///    next to `codeg.exe` on Windows, next to the unix binary on Linux
///    deb/rpm), `install.sh`/`install.ps1` (drops `codeg-mcp` next to
///    `codeg-server`), Docker image (`/usr/local/bin/codeg-mcp` next to
///    `codeg-server`), and `cargo build` dev output
///    (`target/<profile>/codeg-mcp`).
/// 3. `PATH` lookup — last-resort for atypical layouts where ops moved the
///    two binaries apart but kept both reachable on `PATH`.
///
/// Returns `None` when no candidate is an executable file. Callers MUST
/// treat `None` as "delegation is unavailable at this site" and skip
/// injection — never paper over with a phantom path, because that fails
/// inside the agent's MCP spawn loop and may take the entire ACP session
/// down on stricter agents.
pub fn locate_codeg_mcp_binary() -> Option<PathBuf> {
    let filename = if cfg!(windows) {
        "codeg-mcp.exe"
    } else {
        "codeg-mcp"
    };

    if let Some(raw) = std::env::var_os("CODEG_MCP_BIN") {
        let candidate = PathBuf::from(raw);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }

    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        let candidate = dir.join(filename);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }

    which::which(filename)
        .ok()
        .filter(|p| is_executable_file(p))
}

pub(super) fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// Append the built-in `codeg-mcp` MCP entry if delegation is enabled
/// AND the companion binary is present on disk. Returns the per-launch token
/// that was registered, or `None` when injection was skipped (disabled by
/// config, or binary missing).
///
/// When the binary is missing we log a single-line warning and skip
/// injection rather than register the token + emit a phantom McpServerStdio
/// pointing at a non-existent path. Phantom injection would have made every
/// new ACP session ship a guaranteed-to-fail MCP server entry: stricter
/// agents (Claude Code) refuse the whole session; lax agents lose the
/// delegate tool silently. Skipping leaves the agent fully functional minus
/// `start_agent`, which is the right degradation when codeg-mcp didn't
/// make it into the install.
/// Which tool groups a companion launch should expose. A struct rather than a
/// positional bool list: the groups keep growing and seven adjacent `bool`s at a
/// call site is a silent argument-swap waiting to happen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CompanionFeatureFlags {
    /// `start_agent`, `tell_agent`, `list_agents` and `stop_agent`.
    pub(super) delegation: bool,
    /// `tell_agent` and `list_agents` alone: an agent another one started,
    /// that may start none itself.
    pub(super) agents: bool,
    pub(super) feedback: bool,
    pub(super) ask: bool,
    pub(super) sessions: bool,
    /// Per-spawn (task-engine launches only), not a settings toggle — on its own
    /// it still injects the companion so a task session always has its reporting
    /// tools.
    pub(super) tasks: bool,
    /// `submit_result`: per-spawn too, for the root of a `codeg-cli` run given
    /// `--output-schema`.
    pub(super) result: bool,
    /// `create_automation`, gated by the chat-authoring setting.
    pub(super) automations: bool,
    /// `create_work_task`, gated by the chat-authoring setting.
    pub(super) taskboard: bool,
    /// The personal agent's tools: per-spawn, for its own connection only.
    pub(super) personal_agent: bool,
    /// `browser_list_tabs` / `browser_snapshot`, gated by the browser-tools
    /// setting AND by there being a built-in browser at all — the tabs are
    /// native webviews this process owns, which server mode has none of.
    pub(super) browser: bool,
    /// `browser_eval`, gated by a second setting on top of `browser`. Its own
    /// flag so that turning it on or off does not disturb the rest of the
    /// group, and so that the group being on never implies it.
    pub(super) browser_eval: bool,
    /// The read-only `computer_*` tools, gated by the computer-use setting AND
    /// by there being a desktop at all — the windows are the user's screen,
    /// which server mode does not have.
    pub(super) computer: bool,
    /// `computer_launch_app` / `computer_set_window_frame`, on the person's
    /// own switch on top of `computer`.
    pub(super) computer_launch: bool,
    /// `computer_clipboard_read` / `computer_clipboard_write`, the same.
    pub(super) computer_clipboard: bool,
}

impl CompanionFeatureFlags {
    /// Whether `tool` is among them, of those that need no approval card
    /// (`CODEG_UNASKED_TOOLS`, `ask_user_question` and `submit_result`), as the
    /// companion's own `allows_tool` says it.
    pub(super) fn gives(&self, tool: &str) -> bool {
        match tool {
            "ask_user_question" => self.ask,
            "submit_result" => self.result,
            "get_session_info" => self.sessions,
            "tell_agent" | "list_agents" => self.delegation || self.agents,
            "stop_agent" => self.delegation,
            _ => self.personal_agent,
        }
    }
}

/// The `--features` value for a companion launch, or `None` when no group is
/// enabled (the companion isn't injected at all). Pulled out as a pure function
/// so the inject/skip decision is unit-testable without a real binary on disk or
/// a live broker. The order here is the order the companion's
/// `CompanionFeatures::parse` recognizes.
pub(super) fn companion_features_arg(flags: CompanionFeatureFlags) -> Option<String> {
    let mut features: Vec<&str> = Vec::new();
    if flags.delegation {
        features.push("delegation");
    }
    if flags.agents && !flags.delegation {
        features.push("agents");
    }
    if flags.feedback {
        features.push("feedback");
    }
    if flags.ask {
        features.push("ask");
    }
    if flags.sessions {
        features.push("sessions");
    }
    if flags.tasks {
        features.push("tasks");
    }
    if flags.result {
        features.push("result");
    }
    if flags.automations {
        features.push("automations");
    }
    if flags.taskboard {
        features.push("taskboard");
    }
    if flags.personal_agent {
        features.push("personal_agent");
    }
    if flags.browser {
        features.push("browser");
    }
    // Only ever alongside `browser`: the companion requires both, and a
    // `--features browser_eval` on its own would be a line in an agent's MCP
    // config that reads as if it granted something.
    if flags.browser && flags.browser_eval {
        features.push("browser_eval");
    }
    if flags.computer {
        features.push("computer");
    }
    // Only ever alongside `computer`, as `browser_eval` with `browser`.
    if flags.computer && flags.computer_launch {
        features.push("computer_launch");
    }
    if flags.computer && flags.computer_clipboard {
        features.push("computer_clipboard");
    }
    if features.is_empty() {
        return None;
    }
    Some(features.join(","))
}

/// Outcome of injecting the `codeg-mcp` companion: the per-launch token to
/// stash for revocation, plus whether the `check_user_feedback` tool was exposed
/// to this agent (so the session can gate submit + UI on its real capability).
pub(super) struct CompanionInjection {
    pub(super) token: String,
    pub(super) feedback_available: bool,
    /// Whether `start_agent` was exposed this launch.
    pub(super) delegation_enabled: bool,
    /// Whether `tell_agent` and `list_agents` were.
    pub(super) agent_tools: bool,
    /// Whether `submit_result` was.
    pub(super) result_enabled: bool,
    /// All that was.
    pub(super) tools: CompanionFeatureFlags,
}

/// The tool groups a launch carries whatever the settings say, for who
/// launched it. Named fields, as in [`CompanionFeatureFlags`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct LaunchGroups {
    /// `task_progress` / `task_complete`: a task-engine launch.
    pub(super) tasks: bool,
    /// `submit_result`: the root of a `codeg-cli` run given `--output-schema`.
    pub(super) result: bool,
    /// The personal agent's tools — and, by the same token, none of the
    /// delegation or board-authoring ones: it hands work out only through its
    /// own dispatch tool, which the runtime (not this connection) owns.
    pub(super) personal_agent: bool,
    /// The conversation it is opened for, when that is known: an agent another
    /// one started has it, and is told apart by it.
    pub(super) conversation_id: Option<i32>,
    /// It asks the user with a tool of its own, and Codeg shows what it asks: a
    /// second one would only be the one that runs out of time.
    pub(super) own_question_tool: bool,
    /// How long a call may keep the agent waiting ([`TokenEntry::max_wait`]).
    ///
    /// [`TokenEntry::max_wait`]: crate::acp::delegation::listener::TokenEntry::max_wait
    pub(super) max_wait: Option<std::time::Duration>,
    /// The agent, when extension tools may be offered: a session launch
    /// (extensions plan §7.7). Whether there are any is `ext_tools`'s answer.
    pub(super) extension_tools: Option<AgentType>,
}

/// Keep every tool of the codeg-mcp entry handed to Antigravity EAGER.
///
/// From 1.5.26 `agy acp` loads a client's MCP servers lazily by default: the
/// model is given one `call_mcp_tool` and a `Lazy:` list of names, and reads
/// `<appDataDir>/mcp/<server>/<tool>.json` before calling. That call reaches
/// codeg named `call_mcp_tool`, titled `MCP Tool <tool>`, with
/// `{ServerName, ToolName, Arguments}` as input — no `mcp_codeg-mcp_<tool>`
/// name for the cards or [`codeg_unasked_tool`] to key on, and none
/// of codeg-mcp's tool descriptions in the prompt. `forceAllToolsEager` in
/// the entry's `_meta.antigravity` restores the 1.5.25 shape (measured: the
/// same declarations, frames and trajectory). agy reads it from the entry on
/// each request that carries it — `session/new`, `session/load`,
/// `session/resume` — so it is set where the entry is built; 1.5.25 ignores
/// it.
pub(super) fn keep_antigravity_codeg_mcp_eager(servers: &mut [McpServer]) {
    for server in servers {
        let McpServer::Stdio(server) = server else {
            continue;
        };
        if server.name != "codeg-mcp" {
            continue;
        }
        let mut meta = server.meta.take().unwrap_or_default();
        meta.insert(
            "antigravity".to_string(),
            serde_json::json!({ "forceAllToolsEager": true }),
        );
        server.meta = Some(meta);
    }
}

/// Tell `agent_type` how long a call of codeg-mcp may take, where it takes that
/// in the server's entry ([`CallLimit::Server`]).
pub(super) fn raise_codeg_mcp_call_limit(agent_type: AgentType, servers: &mut [McpServer]) {
    let dialect = crate::acp::dialect::dialect_for(agent_type);
    let Some(CallLimit::Server(limit)) = dialect.codeg_mcp_call_limit() else {
        return;
    };
    for server in servers {
        if let McpServer::Stdio(server) = server {
            if server.name == CODEG_MCP_SERVER {
                server.meta.get_or_insert_with(Default::default).extend(limit.clone());
            }
        }
    }
}

/// The `_meta` of a request that opens a session with `servers`: how long a call
/// of codeg-mcp may take, where `agent_type` takes that there
/// ([`CallLimit::Request`]).
pub(super) fn session_open_meta(
    agent_type: AgentType,
    servers: &[McpServer],
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let codegs =
        |server: &McpServer| matches!(server, McpServer::Stdio(s) if s.name == CODEG_MCP_SERVER);
    if !servers.iter().any(codegs) {
        return None;
    }
    match crate::acp::dialect::dialect_for(agent_type).codeg_mcp_call_limit() {
        Some(CallLimit::Request(limit)) => Some(limit),
        _ => None,
    }
}

pub(super) async fn inject_codeg_mcp(
    servers: &mut Vec<McpServer>,
    injection: &DelegationInjection,
    parent_connection_id: &str,
    working_dir: &Path,
    groups: LaunchGroups,
    host_tools: HostToolsPolicy,
) -> Option<CompanionInjection> {
    inject_codeg_mcp_with_binary_locator(
        servers,
        injection,
        parent_connection_id,
        working_dir,
        groups,
        host_tools,
        locate_codeg_mcp_binary,
    )
    .await
}

pub(super) async fn inject_codeg_mcp_with_binary_locator<F>(
    servers: &mut Vec<McpServer>,
    injection: &DelegationInjection,
    parent_connection_id: &str,
    working_dir: &Path,
    groups: LaunchGroups,
    host_tools: HostToolsPolicy,
    locate_binary: F,
) -> Option<CompanionInjection>
where
    F: FnOnce() -> Option<PathBuf>,
{
    // codeg-mcp carries BOTH the delegation tools and the live-feedback tool.
    // Inject it when EITHER feature is enabled; the `--features` arg tells the
    // companion which tool groups to expose so a disabled feature's tools never
    // surface to the LLM. (Historically this was gated on delegation alone.)
    // `groups` are per-spawn: the reporting tools of a task-engine launch and
    // the `submit_result` of a `codeg-cli` run's root, each given regardless of
    // the settings toggles.
    let feedback_enabled = injection.feedback.is_enabled().await;
    let authoring = injection.authoring.snapshot().await;
    // Delegation is a THIRD door into the same room as `fs/*` and `terminal/*`:
    // `start_agent` has codeg spawn a second agent — in codeg's process
    // tree, under ITS own (by default `Default`) policy — and hand its output
    // back. A sandboxed agent that cannot read `.env` itself would just ask a
    // sibling to read it. That defeats the boundary this switch advertises, for
    // the same reason withholding only one of fs/terminal would, so `agent`
    // withholds this group too. The other groups stay: they surface codeg's own
    // state (feedback, ask, session info, task reporting), not arbitrary file
    // or command execution on the user's machine.
    let delegation_configured = injection.collab.config().enabled;
    // One another agent started. It keeps its tools though the setting is off
    // by now: what it answers to goes on.
    let agent = match groups.conversation_id {
        Some(id) => injection.collab.identity(id).await,
        None => None,
    };
    let delegation_enabled = delegation_configured && host_tools.hosts_channels();
    if delegation_configured && !delegation_enabled {
        // The one combination that looks like a bug from the settings UI: the
        // multi-agent switch reads "on" and the tools are still absent. Say so
        // once per launch, naming the knob, so the log answers the question the
        // user actually asks ("why did start_agent disappear?").
        tracing::info!(target: "codeg_lib::acp::connection", 
            "[delegation] multi-agent delegation is enabled in settings but withheld from \
             connection {parent_connection_id}: {HOST_TOOLS_ENV}=agent hands fs/terminal back \
             to this agent, and start_agent would route the same work through codeg \
             anyway. Turn that per-agent switch off to restore the delegation tools."
        );
    }
    // Which agents the user switched off, so the companion's advertised enum
    // tracks the live toggle. One indexed query, skipped outright when
    // delegation is off, and it fails open: the spawn-time disabled check is
    // the hard gate either way.
    // The personal agent never delegates and never writes to the board
    // directly: its work goes out through `dispatch`, owned by the runtime, so
    // a switch of its session cannot cancel what it handed out.
    let delegation_enabled = delegation_enabled
        && !groups.personal_agent
        && agent.as_ref().is_none_or(|agent| agent.may_start);
    let agents = delegation_enabled || (agent.is_some() && host_tools.hosts_channels());
    let disabled = if delegation_enabled {
        injection.agent_availability.disabled_agent_wire_slugs().await
    } else {
        Vec::new()
    };
    let flags = CompanionFeatureFlags {
        delegation: delegation_enabled,
        agents,
        // The personal agent takes the owner's words only as queued messages
        // its engine delivers; a live-feedback note has no way in, and the
        // tool would only leave empty checks in its replies.
        feedback: feedback_enabled && !groups.personal_agent,
        // An agent asks the one that started it, not the user. The personal
        // agent's says which of its inputs it asks about, which no agent's own
        // tool does.
        ask: injection.ask.is_enabled().await
            && agent.is_none()
            && (groups.personal_agent || !groups.own_question_tool),
        sessions: injection.sessions.is_enabled().await,
        tasks: groups.tasks,
        result: groups.result,
        automations: authoring.automations_enabled && !groups.personal_agent,
        taskboard: authoring.work_tasks_enabled && !groups.personal_agent,
        personal_agent: groups.personal_agent,
        // `cfg!` rather than a runtime probe: a browser tab is a native
        // webview owned by this process, and the server binary has no such
        // thing — what a web user sees in a "browser tab" is an iframe their
        // own browser renders, which nothing here can read. Advertising the
        // tools there would promise a capability that cannot exist, and the
        // agent would find out by being told "no tabs" forever.
        browser: cfg!(feature = "tauri-runtime") && injection.browser.is_enabled().await,
        browser_eval: cfg!(feature = "tauri-runtime") && injection.browser.is_eval_enabled().await,
        // Only where this process serves computer use: the desktop app, and
        // codeg-server where the person who runs it has let it share the
        // screen it runs on (`CODEG_COMPUTER_USE`). Elsewhere there are no
        // windows to offer.
        computer: injection.computer.is_served() && injection.computer.is_enabled().await,
        computer_launch: injection.computer.is_served()
            && injection.computer.is_launch_enabled().await,
        computer_clipboard: injection.computer.is_served()
            && injection.computer.is_clipboard_enabled().await,
    };
    // Extension seam (§7.7, D18): this launch's extension tools — none unless
    // `groups.extension_tools`, none where the agent hosts its own tools. With
    // some, codeg-mcp is injected for them even when no other group is on.
    let extension_tools =
        crate::acp::ext_tools::launch_tools(groups.extension_tools, host_tools);
    // `None` (no feature enabled) short-circuits BEFORE the binary lookup, the
    // token registration and the server append: there is no companion to launch,
    // and looking for a binary we would never use would also emit the "binary
    // not found" warning below for a connection that asked for nothing.
    let features_arg = crate::acp::ext_tools::companion_features(
        companion_features_arg(flags),
        &extension_tools,
    )?;
    let Some(binary_path) = locate_binary() else {
        tracing::warn!(target: "codeg_lib::acp::connection", 
            "[delegation][WARN] codeg-mcp companion binary not found (checked CODEG_MCP_BIN, \
             exe sibling, and PATH); skipping start_agent / check_user_feedback / \
             ask_user_question / get_session_info tool injection for connection \
             {parent_connection_id}. Reinstall codeg or set CODEG_MCP_BIN to fix."
        );
        return None;
    };
    // Registered-and-enabled custom agents become extra `start_agent`
    // targets; disabled BUILT-INS are subtracted companion-side
    // (`--disabled-agents`) so the embedded schema stays the single source of
    // truth for the builtin list and its order. Either flag is omitted when
    // empty, which also keeps an older codeg-mcp binary — one that rejects
    // unknown flags at startup — working for installations needing neither.
    let (custom_slugs, disabled_builtins) = delegate_target_args(&disabled);
    let token = uuid::Uuid::new_v4().to_string();
    injection
        .tokens
        .register(
            token.clone(),
            crate::acp::delegation::listener::TokenEntry {
                parent_connection_id: parent_connection_id.to_string(),
                working_dir: working_dir.to_path_buf(),
                agent_hosts_tools: !host_tools.hosts_channels(),
                given: crate::acp::delegation::listener::GivenTools {
                    agents: flags.agents,
                    delegation: flags.delegation,
                    ask: flags.ask,
                },
                max_wait: groups.max_wait,
            },
        )
        .await;
    // Extension seam (§7.7): the broker resolves this launch's extension tool
    // calls by its token, against the snapshot taken above.
    crate::acp::ext_tools::bind_launch_tools(&token, extension_tools);
    let mut server = McpServerStdio::new("codeg-mcp", binary_path.clone());
    let mut args = vec![
        "--parent-connection-id".to_string(),
        parent_connection_id.to_string(),
        "--socket-path".to_string(),
        injection.socket_path.to_string_lossy().to_string(),
        "--token".to_string(),
        token.clone(),
        // Self-cleanup watchdog: codeg-mcp exits when this PID is gone so
        // orphaned companions can't keep the binary file locked across an
        // installer upgrade (Windows) or hold a stale broker connection
        // (any platform).
        "--parent-pid".to_string(),
        std::process::id().to_string(),
        // Tool groups to expose this launch (see `CompanionFeatureFlags`).
        "--features".to_string(),
        features_arg,
    ];
    if !custom_slugs.is_empty() {
        args.push("--custom-agents".to_string());
        args.push(custom_slugs.join(","));
    }
    if !disabled_builtins.is_empty() {
        args.push("--disabled-agents".to_string());
        args.push(disabled_builtins.join(","));
    }
    // The added instances (`kind@slug`) an agent may name of the kinds offered
    // above, read now; omitted when there are none, like the two flags above.
    let agent_instances = if flags.delegation {
        injection.collab.named_sources(&disabled).await
    } else {
        Vec::new()
    };
    if !agent_instances.is_empty() {
        args.push("--agent-instances".to_string());
        args.push(agent_instances.join(","));
    }
    server = server.args(args);
    servers.push(McpServer::Stdio(server));
    Some(CompanionInjection {
        token,
        // What was actually exposed, not the setting: the personal agent never
        // gets the tool, so it must not accept notes it has no way to read.
        feedback_available: flags.feedback,
        delegation_enabled: flags.delegation,
        agent_tools: flags.agents,
        result_enabled: flags.result,
        tools: flags,
    })
}

/// Split the delegate-target adjustments into the two companion flags:
/// custom agents to APPEND to `start_agent`'s enum (the registered set
/// minus the disabled ones), and disabled built-ins for the companion to
/// SUBTRACT from its embedded list. Disabled customs need no subtraction
/// entry — they are simply never appended. The subtraction list is sorted so
/// the arg string is deterministic regardless of settings-row order.
pub(super) fn delegate_target_args(disabled_wire_slugs: &[String]) -> (Vec<String>, Vec<String>) {
    let disabled: HashSet<&str> = disabled_wire_slugs.iter().map(String::as_str).collect();
    let custom_slugs: Vec<String> = crate::acp::custom_registry::all()
        .iter()
        .map(|a| a.as_wire().into_owned())
        .filter(|slug| !disabled.contains(slug.as_str()))
        .collect();
    let mut disabled_builtins: Vec<String> = disabled_wire_slugs
        .iter()
        .filter(|slug| !slug.starts_with(crate::models::agent::CUSTOM_AGENT_WIRE_PREFIX))
        .cloned()
        .collect();
    disabled_builtins.sort();
    disabled_builtins.dedup();
    (custom_slugs, disabled_builtins)
}

/// Resolve an MCP server `command` to an absolute path.
///
/// The ACP spec requires `McpServerStdio.command` to be an absolute path.
/// Users typically configure bare names like `npx` / `node` / `bunx`; if we
/// forwarded those verbatim, agents would fail to spawn the server. We try
/// `which` first, fall back to the platform-normalized form (which adds
/// `.exe`/`.cmd` on Windows), and finally to the raw input as last resort.
pub(super) fn resolve_mcp_command(command: &str) -> PathBuf {
    let path = Path::new(command);
    if path.is_absolute() {
        return path.to_path_buf();
    }
    if let Ok(found) = which::which(command) {
        return found;
    }
    PathBuf::from(crate::process::normalized_program(command))
}

pub(super) fn canonical_spec_to_mcp_server(name: &str, spec: &serde_json::Value) -> Result<McpServer, String> {
    let obj = spec
        .as_object()
        .ok_or_else(|| "spec must be a JSON object".to_string())?;
    let typ = obj
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("stdio");

    match typ {
        "stdio" => {
            let command = obj
                .get("command")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "stdio MCP entry missing 'command'".to_string())?;
            // ACP spec requires an absolute path. If users wrote a bare
            // command (e.g. "npx"), resolve it via PATH so the agent can
            // actually spawn the server. Fall back to the raw value when
            // resolution fails — the agent will surface a clearer error.
            let command_path = resolve_mcp_command(command);
            let mut server = McpServerStdio::new(name, command_path);
            if let Some(args) = obj.get("args").and_then(serde_json::Value::as_array) {
                let args: Vec<String> = args
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_string)
                    .collect();
                if !args.is_empty() {
                    server = server.args(args);
                }
            }
            if let Some(env_obj) = obj.get("env").and_then(serde_json::Value::as_object) {
                let env_vars: Vec<agent_client_protocol::schema::v1::EnvVariable> = env_obj
                    .iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| agent_client_protocol::schema::v1::EnvVariable::new(k, s)))
                    .collect();
                if !env_vars.is_empty() {
                    server = server.env(env_vars);
                }
            }
            Ok(McpServer::Stdio(server))
        }
        "http" | "sse" => {
            let url = obj
                .get("url")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "remote MCP entry missing 'url'".to_string())?;
            let headers: Vec<HttpHeader> = obj
                .get("headers")
                .and_then(serde_json::Value::as_object)
                .map(|map| {
                    map.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| HttpHeader::new(k, s)))
                        .collect()
                })
                .unwrap_or_default();
            if typ == "http" {
                let mut server = McpServerHttp::new(name, url);
                if !headers.is_empty() {
                    server = server.headers(headers);
                }
                Ok(McpServer::Http(server))
            } else {
                let mut server = McpServerSse::new(name, url);
                if !headers.is_empty() {
                    server = server.headers(headers);
                }
                Ok(McpServer::Sse(server))
            }
        }
        other => Err(format!("unsupported MCP transport type '{other}'")),
    }
}
