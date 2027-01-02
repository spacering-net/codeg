//! claude driver: `launch` (task D6).
//!
//! How Codeg starts `claude` for a session (DESIGN §3.3, §16.2, §16.8): the
//! stream-json argv, the session flags, the environment on top of the
//! instance's [`ResolvedLaunch`], and the two private files the launch points
//! at (`--settings`, `--mcp-config`).
//!
//! Everything here is plain data. [`ClaudeLaunch::session`] and
//! [`ClaudeLaunch::probe`] only compute; [`LaunchFiles::write`] puts the files
//! on disk, and dropping (or [`LaunchFiles::remove`]) takes them away again.
//!
//! What this module never does: read `agent_setting`, the database, the
//! keyring or the environment for credentials. The instance's credential and
//! routing variables arrive in `ResolvedLaunch::env_set` / `env_remove` (B2's
//! resolver, §5 / §16.2) and are applied as they are, to the environment and,
//! for a source of the user's, to the `--settings` file ([`source_settings`]).

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use codeg_history::parsers::claude::ForkPoint;
use codeg_protocol::agent::{CredentialBinding, ResolvedLaunch};
use codeg_protocol::models::agent::AgentType;
use serde_json::{json, Map, Value};

use super::options::{mode_name, MODES};
use crate::acp::claude_model_picker;
use crate::acp::scratch_dir::{probe_pid, PidState};
use crate::agents::resolver::{is_credential_var, CLAUDE_ROUTED_VARS};
use crate::driver::process::LaunchSpec;
use crate::driver::McpServer;
use crate::drivers::{CODEG_MCP_AUTO_ALLOWED, CODEG_MCP_CALL_LIMIT, CODEG_MCP_SERVER};
use crate::usage_limits::model::UsageSource;
use crate::usage_limits::ownership::{self, DiskFacts, EffectiveEnv, Ownership};
use crate::usage_limits::sources::{self, claude::ClaudeLocation};

/// The stream-json flags every launch carries (§3.3). `--permission-prompt-tool
/// stdio` sends every approval to Codeg as a `can_use_tool` control request.
pub const STREAM_JSON_ARGS: &[&str] = &[
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--permission-prompt-tool",
    "stdio",
    "--include-partial-messages",
    "--replay-user-messages",
];

/// Lets the session switch to `bypassPermissions` later (it enables nothing
/// by itself), as the terminal's mode cycle does. Only where [`may_bypass`].
const ALLOW_BYPASS_ARG: &str = "--allow-dangerously-skip-permissions";

/// What a one-shot session adds ([`crate::driver::OneShot`]), as the Agent SDK
/// passes `tools: []`, `strictMcpConfig` and `persistSession: false` (0.3.353's
/// `sdk.mjs`; the flags are in `claude --help`): no built-in tool, no MCP
/// server but Codeg's (it gives none), and no transcript.
pub const ONE_SHOT_ARGS: &[&str] = &[
    "--tools=",
    "--strict-mcp-config",
    "--no-session-persistence",
];

/// The setting sources of a session: the user's, the project's and the
/// project's local settings, as the interactive CLI reads them.
pub const SESSION_SETTING_SOURCES: &str = "user,project,local";

/// The setting sources of the pre-session catalog probe: the user's only, so
/// no folder's own settings take part.
pub const PROBE_SETTING_SOURCES: &str = "user";

/// The variable Claude Code reads to tell who started it (§16.8).
pub const ENTRYPOINT_VAR: &str = "CLAUDE_CODE_ENTRYPOINT";

/// What Codeg puts in [`ENTRYPOINT_VAR`] unless the user set a value of their
/// own. Any value that isn't one of Claude Code's own entrypoints is a
/// non-SDK one; with it the CLI would enable its Artifact tools, which
/// [`PROTOCOL_ENV`]'s `CLAUDE_CODE_ARTIFACT=0` turns off again.
pub const CODEG_ENTRYPOINT: &str = "codeg";

/// Variables every launch sets, after the instance's own (§3.3, §16.2, §16.8,
/// live check L4): the protocol needs them, so a user value never wins.
pub const PROTOCOL_ENV: &[(&str, &str)] = &[
    ("CLAUDE_CODE_ARTIFACT", "0"),
    ("CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS", "1"),
    ("CLAUDE_CODE_SDK_READS_SESSION_STATE", "1"),
    ("CLAUDE_CODE_STARTUP_FAILURE_RESULTS", "1"),
    // Needed for file rewind (`rewind_files`).
    ("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "true"),
    // The task tools (plan panel) only exist with it, on every model.
    ("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1"),
    ("DISABLE_AUTOUPDATER", "1"),
];

/// What the user picked for how much of the model's thinking is shown
/// (`summarized`, `omitted`). A variable of claude-agent-acp's that the CLI
/// doesn't read: it takes [`thinking_args`] instead.
pub const THINKING_DISPLAY_VAR: &str = "CLAUDE_CODE_THINKING_DISPLAY";

/// The thinking budget, a variable the CLI reads itself.
const THINKING_TOKENS_VAR: &str = "MAX_THINKING_TOKENS";

/// Variables every launch removes from the inherited environment (§3.3), and
/// the ones Codeg acts on itself, which mean nothing to the CLI.
/// An instance that sets one of them in `env_set` doesn't get it either.
pub const REMOVED_ENV: &[&str] = &[
    "NODE_OPTIONS",
    THINKING_DISPLAY_VAR,
    claude_model_picker::LAUNCH_KEY,
];

/// The home variable whose effective directory holds the transcripts
/// (`<dir>/projects/<bucket>/<session id>.jsonl`).
pub const CONFIG_DIR_VAR: &str = "CLAUDE_CONFIG_DIR";

/// The file names inside a session's launch directory.
const SETTINGS_FILE: &str = "settings.json";
const MCP_CONFIG_FILE: &str = "mcp.json";

/// `launch` with its config directory where the CLI is told it is: an
/// extension may have set another `CLAUDE_CONFIG_DIR` after the launch was
/// resolved, and the sessions' transcripts are there then.
pub fn with_started_home(mut launch: ResolvedLaunch) -> ResolvedLaunch {
    let config_dir = launch.env_set.get(CONFIG_DIR_VAR).map(PathBuf::from);
    if let Some(dir) = config_dir.filter(|dir| dir.is_absolute()) {
        launch.home.insert(CONFIG_DIR_VAR.to_string(), dir);
    }
    launch
}

/// Bind `launch` to the login its process runs on, when an extension changed
/// the environment: `resolved` is what the launch was resolved with, `started`
/// what the process gets (an empty value removes the variable). What the
/// session says of its limits belongs to that login. An environment that is
/// the same keeps the binding.
///
/// One API key set in place of another looks the same from here, and keeps the
/// binding too.
pub fn rebind(
    launch: &mut ResolvedLaunch,
    resolved: BTreeMap<String, String>,
    started: &BTreeMap<String, String>,
) {
    if resolved != *started {
        let resolved = EffectiveEnv::new(resolved);
        rebind_in(launch, &resolved, &EffectiveEnv::new(started.clone()));
    }
}

fn rebind_in(launch: &mut ResolvedLaunch, resolved: &EffectiveEnv, started: &EffectiveEnv) {
    let kind = AgentType::ClaudeCode;
    // `decide` lets some variables pass that may carry another credential or
    // route (custom headers, a token handed over): the resolver's list has
    // them all. One the user set themselves is part of the login as resolved.
    let added = started.overrides().keys().any(|name| {
        is_credential_var(kind, name, cfg!(windows))
            && started.non_blank(name)
            && started.get(name) != resolved.get(name)
    });
    let owner = ownership::decide(kind, started, None, &DiskFacts::default());
    if !added && owner == Ownership::Subscription(UsageSource::Claude) {
        if let Some(location) = ClaudeLocation::from_env(started) {
            launch.credential_binding = CredentialBinding::new(location.report_id());
            launch.provider_binding = None;
        }
    } else if launch.credential_binding.as_str().starts_with("claude:") {
        // Off the subscription it was resolved with: an id of its own.
        let own = format!("instance\0{}", launch.instance);
        let id = sources::report_id(&launch.instance.kind().as_wire(), &own);
        launch.credential_binding = CredentialBinding::new(id);
    }
}

/// Which native session a launch opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStart {
    /// A new session under an id Codeg chose.
    New { session_id: String },
    /// An existing session, cut back to just after the message `at` when
    /// given (`--resume-session-at`).
    Resume {
        session_id: String,
        at: Option<String>,
    },
    /// A fork of `parent_id` under the new id `session_id`, at the message
    /// `at` when given, else at the tip.
    Fork {
        parent_id: String,
        session_id: String,
        at: Option<String>,
    },
}

impl SessionStart {
    /// The id the opened session has.
    pub fn session_id(&self) -> &str {
        match self {
            Self::New { session_id }
            | Self::Resume { session_id, .. }
            | Self::Fork { session_id, .. } => session_id,
        }
    }

    /// How to ask the CLI for it, given which transcripts exist (§16.2):
    ///
    /// - A session that has no transcript yet (it was opened but never
    ///   prompted, so the CLI wrote nothing) is started again under its id
    ///   with `--session-id`: `--resume` would fail with
    ///   `resume_target_not_found`. (The driver doesn't take that for a
    ///   session it was told to expect: `AgentDriver::expect_saved`.) A fork
    ///   among those ([`TranscriptLookup::fork_point`]) is forked again at its
    ///   point; if its parent is gone, the CLI says so.
    /// - A fork whose own transcript exists is a session of its own now and
    ///   resumes as one. Without its transcript it forks from the parent
    ///   again; with neither, it starts fresh under its id.
    ///
    /// When the lookup can't tell (`None`), the transcript is taken to exist:
    /// the CLI then reports a missing one itself, which is better than
    /// silently opening an empty session in its place.
    pub fn resolve(&self, transcripts: &dyn TranscriptLookup) -> StartArgs {
        let exists = |id: &str| transcripts.exists(id).unwrap_or(true);
        match self {
            Self::New { session_id } => StartArgs::SessionId(session_id.clone()),
            Self::Resume { session_id, at } => {
                if exists(session_id) {
                    StartArgs::Resume {
                        session_id: session_id.clone(),
                        at: at.clone(),
                    }
                } else if let Some(point) = transcripts.fork_point(session_id) {
                    StartArgs::ForkFrom {
                        parent_id: point.parent_session_id,
                        session_id: session_id.clone(),
                        at: at.clone().or(Some(point.resume_session_at)),
                    }
                } else {
                    StartArgs::SessionId(session_id.clone())
                }
            }
            Self::Fork {
                parent_id,
                session_id,
                at,
            } => {
                if transcripts.exists(session_id) == Some(true) {
                    StartArgs::Resume {
                        session_id: session_id.clone(),
                        at: None,
                    }
                } else if exists(parent_id) {
                    StartArgs::ForkFrom {
                        parent_id: parent_id.clone(),
                        session_id: session_id.clone(),
                        at: at.clone(),
                    }
                } else {
                    StartArgs::SessionId(session_id.clone())
                }
            }
        }
    }
}

/// The session flags a launch passes, once the transcripts were looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartArgs {
    /// `--session-id <id>`.
    SessionId(String),
    /// `--resume <id>` [`--resume-session-at <uuid>`].
    Resume {
        session_id: String,
        at: Option<String>,
    },
    /// `--resume <parent> --fork-session --session-id <id>`
    /// [`--resume-session-at <uuid>`].
    ForkFrom {
        parent_id: String,
        session_id: String,
        at: Option<String>,
    },
}

impl StartArgs {
    /// The id the opened session has.
    pub fn session_id(&self) -> &str {
        match self {
            Self::SessionId(session_id)
            | Self::Resume { session_id, .. }
            | Self::ForkFrom { session_id, .. } => session_id,
        }
    }

    fn push_to(&self, args: &mut Vec<String>) {
        match self {
            Self::SessionId(session_id) => {
                args.extend(["--session-id".to_string(), session_id.clone()]);
            }
            Self::Resume { session_id, at } => {
                args.extend(["--resume".to_string(), session_id.clone()]);
                if let Some(at) = at {
                    args.extend(["--resume-session-at".to_string(), at.clone()]);
                }
            }
            Self::ForkFrom {
                parent_id,
                session_id,
                at,
            } => {
                args.extend([
                    "--resume".to_string(),
                    parent_id.clone(),
                    "--fork-session".to_string(),
                    "--session-id".to_string(),
                    session_id.clone(),
                ]);
                if let Some(at) = at {
                    args.extend(["--resume-session-at".to_string(), at.clone()]);
                }
            }
        }
    }
}

/// Whether a session's transcript exists. `None`: can't tell.
pub trait TranscriptLookup: Send + Sync {
    fn exists(&self, session_id: &str) -> Option<bool>;

    /// Where a session without a transcript was forked, when it is a fork
    /// ([`ForkPoint`]).
    fn fork_point(&self, _session_id: &str) -> Option<ForkPoint> {
        None
    }
}

/// The transcripts under an instance's config directory, found the way the
/// Claude parser finds them (`parsers::claude::find_session_file_in`: any
/// project bucket holding `<id>.jsonl`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigDirTranscripts {
    /// `<config dir>/projects`, or `None` when the launch doesn't say where
    /// its config directory is.
    projects: Option<PathBuf>,
}

impl ConfigDirTranscripts {
    /// The instance's config directory is `launch.home[CLAUDE_CONFIG_DIR]`,
    /// set by the resolver whether or not the variable itself is set.
    pub fn for_launch(launch: &ResolvedLaunch) -> Self {
        Self {
            projects: launch
                .home
                .get(CONFIG_DIR_VAR)
                .map(|dir| dir.join("projects")),
        }
    }
}

impl TranscriptLookup for ConfigDirTranscripts {
    fn exists(&self, session_id: &str) -> Option<bool> {
        let projects = self.projects.as_deref()?;
        Some(
            codeg_history::parsers::claude::find_session_file_in(projects, session_id).is_some(),
        )
    }

    fn fork_point(&self, session_id: &str) -> Option<ForkPoint> {
        ForkPoint::find_in(self.projects.as_deref()?, session_id)
    }
}

/// What a session launch is made of, besides the instance's
/// [`ResolvedLaunch`]. `Debug` redacts the MCP servers' secrets (see
/// [`redacted_args`]).
#[derive(Clone, PartialEq)]
pub struct ClaudeSessionPlan {
    pub cwd: PathBuf,
    pub start: SessionStart,
    /// The initial permission mode (`default`, `acceptEdits`, `plan`, …),
    /// passed as `--permission-mode` so it holds from the first request
    /// (§16.2: never set after spawn). A fork passes the live session's mode.
    pub permission_mode: Option<String>,
    /// Permission deny rules (`Bash(rm:*)`, …), written to the `--settings`
    /// file's `permissions.deny`.
    pub deny_rules: Vec<String>,
    /// Codeg's text for the system prompt, appended to Claude Code's own
    /// (`--append-system-prompt`). Codeg replaces the system prompt only of a
    /// one-shot session, in `initialize`.
    pub append_system_prompt: Option<String>,
    /// Codeg's MCP servers (codeg-mcp and the ones Codeg runs for the user),
    /// written to the `--mcp-config` file: their env and headers stay off
    /// the command line.
    pub mcp_servers: Vec<McpServer>,
    /// Tools allowed without asking (`--allowedTools`), e.g.
    /// [`codeg_mcp_allowed_tools`].
    pub allowed_tools: Vec<String>,
    /// The folder's `.mcp.json` servers the user hasn't answered yet, written
    /// to the `--settings` file's `disabledMcpjsonServers`: in headless mode
    /// the CLI would otherwise start them without asking (R2).
    pub unanswered_mcpjson_servers: Vec<String>,
    /// The session writes one text and ends ([`ONE_SHOT_ARGS`]).
    pub one_shot: bool,
}

impl fmt::Debug for ClaudeSessionPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeSessionPlan")
            .field("cwd", &self.cwd)
            .field("start", &self.start)
            .field("permission_mode", &self.permission_mode)
            .field("deny_rules", &self.deny_rules)
            .field("append_system_prompt", &self.append_system_prompt)
            .field(
                "mcp_servers",
                &self.mcp_servers.iter().map(RedactedServer).collect::<Vec<_>>(),
            )
            .field("allowed_tools", &self.allowed_tools)
            .field("unanswered_mcpjson_servers", &self.unanswered_mcpjson_servers)
            .field("one_shot", &self.one_shot)
            .finish()
    }
}

/// What `Debug` shows in place of a secret.
pub const REDACTED: &str = "<redacted>";

/// Words that make a `--flag` a secret's (`--token`, `--api-key`, …).
const SECRET_FLAG_WORDS: &[&str] = &[
    "token", "secret", "password", "passwd", "apikey", "api-key", "api_key", "auth", "credential",
    "bearer", "cookie", "session-key",
];

fn is_secret_flag(arg: &str) -> bool {
    if !arg.starts_with('-') {
        return false;
    }
    let name = arg.trim_start_matches('-').to_ascii_lowercase();
    SECRET_FLAG_WORDS.iter().any(|word| name.contains(word))
}

/// `args` as `Debug` shows them: the value after a secret's flag
/// (`--token <value>`) or in it (`--token=<value>`) becomes [`REDACTED`],
/// and every other argument goes through the diagnostic redactor (bare
/// `sk-…` keys and the like). Paths stay.
pub fn redacted_args(args: &[String]) -> Vec<String> {
    let mut shown = Vec::with_capacity(args.len());
    let mut value_is_secret = false;
    for arg in args {
        if std::mem::take(&mut value_is_secret) {
            shown.push(REDACTED.to_string());
            continue;
        }
        match arg.split_once('=') {
            Some((flag, _)) if is_secret_flag(flag) => shown.push(format!("{flag}={REDACTED}")),
            _ => {
                value_is_secret = is_secret_flag(arg);
                shown.push(crate::acp::stderr_tail::sanitize_diagnostic(arg));
            }
        }
    }
    shown
}

/// An environment as `Debug` shows it: names, every value [`REDACTED`] (a
/// removal, the empty value, shown as such).
pub fn redacted_env(env: &[(String, String)]) -> Vec<String> {
    env.iter()
        .map(|(name, value)| {
            if value.is_empty() {
                format!("{name} (removed)")
            } else {
                format!("{name}={REDACTED}")
            }
        })
        .collect()
}

/// A URL as `Debug` shows it: its query (where keys ride) redacted.
fn redacted_url(url: &str) -> String {
    match url.split_once('?') {
        Some((base, _)) => format!("{base}?{REDACTED}"),
        None => url.to_string(),
    }
}

/// An MCP server as `Debug` shows it: args redacted, env and header names
/// only.
struct RedactedServer<'a>(&'a McpServer);

impl fmt::Debug for RedactedServer<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            McpServer::Stdio {
                name,
                command,
                args,
                env,
            } => f
                .debug_struct("Stdio")
                .field("name", name)
                .field("command", command)
                .field("args", &redacted_args(args))
                .field("env", &env.keys().collect::<Vec<_>>())
                .finish(),
            McpServer::Http { name, url, headers } => f
                .debug_struct("Http")
                .field("name", name)
                .field("url", &redacted_url(url))
                .field("headers", &headers.keys().collect::<Vec<_>>())
                .finish(),
        }
    }
}

/// The `--allowedTools` entries for codeg-mcp's tools that need no card
/// ([`CODEG_MCP_AUTO_ALLOWED`]), when `servers` include codeg-mcp.
pub fn codeg_mcp_allowed_tools(servers: &[McpServer]) -> Vec<String> {
    let has_codeg_mcp = servers.iter().any(|server| match server {
        McpServer::Stdio { name, .. } | McpServer::Http { name, .. } => name == CODEG_MCP_SERVER,
    });
    if !has_codeg_mcp {
        return Vec::new();
    }
    CODEG_MCP_AUTO_ALLOWED
        .iter()
        .map(|tool| format!("mcp__{CODEG_MCP_SERVER}__{tool}"))
        .collect()
}

/// Claude Code's own list of the sessions on this computer.
const OWN_SESSION_LIST: &str = "ListAgents";

/// The deny rules for tools of Claude Code's that codeg-mcp's stand in for,
/// when `servers` give it those. Its own list has the same sessions under other
/// names, and those of whatever else runs Claude Code here, another Codeg
/// included. `SendMessage` stays: with it the agent goes on with sub-agents of
/// its own.
pub fn replaced_tools(servers: &[McpServer]) -> Vec<String> {
    let lists = servers.iter().any(|server| match server {
        McpServer::Stdio { name, args, .. } if name == CODEG_MCP_SERVER => args
            .windows(2)
            .filter(|pair| pair[0] == "--features")
            .flat_map(|pair| pair[1].split(','))
            .any(|feature| matches!(feature, "delegation" | "agents")),
        _ => false,
    });
    lists.then(|| OWN_SESSION_LIST.to_owned()).into_iter().collect()
}

/// One file a launch needs on disk. `Debug` leaves the contents out: the
/// settings carry a provider's key, the MCP config the servers' env and
/// headers.
#[derive(Clone, PartialEq, Eq)]
pub struct LaunchFile {
    pub path: PathBuf,
    pub contents: String,
}

impl fmt::Debug for LaunchFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchFile")
            .field("path", &self.path)
            .field("bytes", &self.contents.len())
            .finish()
    }
}

/// A computed launch: the command, and the files it points at. `Debug`
/// shows env names only and redacts secret arguments ([`redacted_args`]).
#[derive(Clone, PartialEq, Eq)]
pub struct ClaudeLaunch {
    pub spec: LaunchSpec,
    /// The session id the launch opens; `None` for the catalog probe (the
    /// CLI picks one, and nothing is ever sent to it).
    pub session_id: Option<String>,
    /// The directory holding [`Self::files`]; removed with them.
    pub files_dir: Option<PathBuf>,
    pub files: Vec<LaunchFile>,
}

impl fmt::Debug for ClaudeLaunch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeLaunch")
            .field("program", &self.spec.program)
            .field("args", &redacted_args(&self.spec.args))
            .field("env", &redacted_env(&self.spec.env))
            .field("current_dir", &self.spec.current_dir)
            .field("session_id", &self.session_id)
            .field("files_dir", &self.files_dir)
            .field("files", &self.files)
            .finish()
    }
}

impl ClaudeLaunch {
    /// The launch of a session.
    ///
    /// `files_dir` is this launch's own directory under the session's Codeg
    /// data dir (nothing else lives in it: it is removed on close).
    /// `inherited_entrypoint` is the `CLAUDE_CODE_ENTRYPOINT` Codeg itself
    /// runs with, if any.
    pub fn session(
        launch: &ResolvedLaunch,
        plan: &ClaudeSessionPlan,
        start: &StartArgs,
        files_dir: &Path,
        inherited_entrypoint: Option<&str>,
    ) -> Self {
        let bypass = may_bypass(running_as_root(), |name| launch_var(launch, name));
        let mut args = launch.args.clone();
        args.extend(stream_args(bypass));
        args.extend([
            "--setting-sources".to_string(),
            SESSION_SETTING_SOURCES.to_string(),
        ]);
        start.push_to(&mut args);
        if let Some(mode) = plan.permission_mode.as_deref().filter(|m| !m.is_empty()) {
            let mode = launch_mode(mode, bypass);
            args.extend(["--permission-mode".to_string(), mode.to_string()]);
        }
        args.extend(thinking_args(|name| launch_var(launch, name)));
        if let Some(text) = plan
            .append_system_prompt
            .as_deref()
            .filter(|text| !text.trim().is_empty())
        {
            args.extend(["--append-system-prompt".to_string(), text.to_string()]);
        }

        let mut files = Vec::new();
        add_settings(session_settings(launch, plan), files_dir, &mut args, &mut files);
        if !plan.mcp_servers.is_empty() {
            let path = files_dir.join(MCP_CONFIG_FILE);
            args.extend(["--mcp-config".to_string(), path_arg(&path)]);
            files.push(LaunchFile {
                path,
                contents: mcp_config_file(&plan.mcp_servers),
            });
        }
        if !plan.allowed_tools.is_empty() {
            args.extend(["--allowedTools".to_string(), plan.allowed_tools.join(",")]);
        }
        if plan.one_shot {
            args.extend(ONE_SHOT_ARGS.iter().map(|arg| (*arg).to_string()));
        }

        Self {
            spec: LaunchSpec {
                program: launch.program.clone(),
                args,
                env: launch_env(launch, inherited_entrypoint),
                current_dir: Some(plan.cwd.clone()),
            },
            session_id: Some(start.session_id().to_string()),
            files_dir: (!files.is_empty()).then(|| files_dir.to_path_buf()),
            files,
        }
    }

    /// The pre-session catalog probe (§3.3): `initialize` only, run in
    /// `neutral_dir` (an empty directory of Codeg's) with the user's settings
    /// only, so no folder's settings, MCP servers or instructions take part. No
    /// session flags; a `--settings` file, in `neutral_dir`, only for what
    /// every session of the launch is given too ([`launch_settings`]).
    pub fn probe(
        launch: &ResolvedLaunch,
        neutral_dir: &Path,
        inherited_entrypoint: Option<&str>,
    ) -> Self {
        let bypass = may_bypass(running_as_root(), |name| launch_var(launch, name));
        let mut args = launch.args.clone();
        args.extend(stream_args(bypass));
        args.extend([
            "--setting-sources".to_string(),
            PROBE_SETTING_SOURCES.to_string(),
        ]);
        Self::outside_a_session(launch, args, &[], neutral_dir, inherited_entrypoint)
    }

    /// `claude <subcommand>`, run in `neutral_dir` with what the launch's
    /// sessions run on.
    pub fn subcommand(
        launch: &ResolvedLaunch,
        subcommand: &[&str],
        neutral_dir: &Path,
        inherited_entrypoint: Option<&str>,
    ) -> Self {
        let args = launch.args.clone();
        Self::outside_a_session(launch, args, subcommand, neutral_dir, inherited_entrypoint)
    }

    /// `claude <subcommand>` beside the session this launch started: in its
    /// folder, and on the same source, which takes that source's arguments
    /// and the session's settings file ([`source_settings`]).
    pub(super) fn beside(&self, source_args: &[String], subcommand: Vec<String>) -> Self {
        let mut args = source_args.to_vec();
        let settings = self
            .files
            .iter()
            .find(|file| file.path.ends_with(SETTINGS_FILE));
        if let Some(file) = settings {
            args.extend(["--settings".to_string(), path_arg(&file.path)]);
        }
        args.extend(subcommand);
        Self {
            spec: LaunchSpec {
                args,
                ..self.spec.clone()
            },
            session_id: None,
            files_dir: None,
            files: Vec::new(),
        }
    }

    /// `args`, the launch's settings, then `subcommand`.
    fn outside_a_session(
        launch: &ResolvedLaunch,
        mut args: Vec<String>,
        subcommand: &[&str],
        neutral_dir: &Path,
        inherited_entrypoint: Option<&str>,
    ) -> Self {
        let mut files = Vec::new();
        add_settings(launch_settings(launch), neutral_dir, &mut args, &mut files);
        args.extend(subcommand.iter().map(|arg| (*arg).to_string()));
        Self {
            spec: LaunchSpec {
                program: launch.program.clone(),
                args,
                env: launch_env(launch, inherited_entrypoint),
                current_dir: Some(neutral_dir.to_path_buf()),
            },
            session_id: None,
            files_dir: (!files.is_empty()).then(|| neutral_dir.to_path_buf()),
            files,
        }
    }
}

/// What `name` is in the CLI's environment, before [`REMOVED_ENV`] goes.
fn launch_var(launch: &ResolvedLaunch, name: &str) -> Option<String> {
    match launch.env_set.get(name) {
        Some(value) => Some(value.clone()),
        None if launch.env_remove.iter().any(|removed| removed == name) => None,
        None => std::env::var(name).ok(),
    }
}

/// [`STREAM_JSON_ARGS`], and [`ALLOW_BYPASS_ARG`] where the CLI takes it.
fn stream_args(may_bypass: bool) -> Vec<String> {
    STREAM_JSON_ARGS
        .iter()
        .copied()
        .chain(may_bypass.then_some(ALLOW_BYPASS_ARG))
        .map(str::to_string)
        .collect()
}

/// Whether the CLI starts with `bypassPermissions` allowed. As root it exits
/// at once when it is asked to ("cannot be used with root/sudo privileges"),
/// unless one of these variables says it runs in a sandbox. The test is the
/// CLI's own (2.1.185's source).
fn may_bypass(is_root: bool, var: impl Fn(&str) -> Option<String>) -> bool {
    !is_root
        || var("IS_SANDBOX").as_deref() == Some("1")
        || var("CLAUDE_CODE_BUBBLEWRAP").is_some_and(|value| {
            let value = value.trim().to_ascii_lowercase();
            matches!(value.as_str(), "1" | "true" | "yes" | "on")
        })
}

#[cfg(unix)]
fn running_as_root() -> bool {
    // SAFETY: `getuid` takes nothing and cannot fail.
    unsafe { libc::getuid() == 0 }
}

/// The CLI has no such test on Windows.
#[cfg(not(unix))]
fn running_as_root() -> bool {
    false
}

/// The mode to start in for the saved one: the CLI exits on a
/// `--permission-mode` it doesn't know, and on `bypassPermissions` where it
/// is not allowed. Those start in `default`, which asks before anything; the
/// session's options then say so.
fn launch_mode(saved: &str, may_bypass: bool) -> &'static str {
    let known = MODES
        .iter()
        .map(|(mode, _, _)| *mode)
        .find(|mode| *mode == mode_name(saved))
        .filter(|mode| may_bypass || *mode != "bypassPermissions");
    known.unwrap_or_else(|| {
        tracing::warn!(
            target: "codeg_lib::drivers::claude::launch",
            "[claude] the permission mode '{saved}' is not available here; starting in 'default'"
        );
        "default"
    })
}

/// The flags for how thinking is shown, as claude-agent-acp and the Agent SDK
/// made them of [`THINKING_DISPLAY_VAR`] (`resolveThinkingConfig`, then
/// `sdk.mjs`): thinking is on, adaptively, once a display is chosen, unless
/// [`THINKING_TOKENS_VAR`] sets a budget (0: none), which the CLI applies.
fn thinking_args(var: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let Some(shown) = var(THINKING_DISPLAY_VAR).filter(|shown| !shown.is_empty()) else {
        return Vec::new();
    };
    if !matches!(shown.as_str(), "summarized" | "omitted") {
        tracing::warn!(
            target: "codeg_lib::drivers::claude::launch",
            "[claude] ignoring {THINKING_DISPLAY_VAR}: expected 'summarized' or 'omitted', got \
             '{shown}'"
        );
        return Vec::new();
    }
    let budget = var(THINKING_TOKENS_VAR)
        .and_then(|tokens| tokens.trim().parse::<i64>().ok())
        .filter(|tokens| *tokens >= 0);
    let shown = format!("--thinking-display={shown}");
    match budget {
        Some(0) => Vec::new(),
        Some(_) => vec![shown],
        None => vec!["--thinking=adaptive".to_string(), shown],
    }
}

/// A path as one argv entry (lossy only for a non-Unicode path, which Codeg's
/// own data dir never is).
fn path_arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Point the launch at `settings`, in a file in `dir`, when there are any.
fn add_settings(
    settings: Map<String, Value>,
    dir: &Path,
    args: &mut Vec<String>,
    files: &mut Vec<LaunchFile>,
) {
    if settings.is_empty() {
        return;
    }
    let path = dir.join(SETTINGS_FILE);
    args.extend(["--settings".to_string(), path_arg(&path)]);
    files.push(LaunchFile {
        path,
        contents: Value::Object(settings).to_string(),
    });
}

/// The settings every process of `launch` is given: the models Codeg adds to
/// the picker ([`claude_model_picker::launch_settings`]), and what a source of
/// the user's runs on. The agent's own settings run on what is in them.
fn launch_settings(launch: &ResolvedLaunch) -> Map<String, Value> {
    let config_dir = launch.home.get(CONFIG_DIR_VAR).map(PathBuf::as_path);
    let mut settings = match claude_model_picker::launch_settings(&launch.env_set, config_dir) {
        Some(Value::Object(picker)) => picker,
        _ => Map::new(),
    };
    if !launch.instance.is_default() {
        settings.extend(source_settings(&launch.env_set));
    }
    settings
}

/// What keeps a source on its own login or provider. The user's settings files
/// may name another address, key or model, and their `env` outranks the
/// process environment: every variable that decides that is said here, the
/// source's own value or empty, which Claude Code reads as not set. Never
/// `null`: it skips the whole file when a helper is one.
fn source_settings(env_set: &BTreeMap<String, String>) -> Map<String, Value> {
    let own = |name: &str| env_set.get(name).map_or("", String::as_str);
    let env: Map<String, Value> = CLAUDE_ROUTED_VARS
        .iter()
        .map(|name| ((*name).to_string(), Value::from(own(name))))
        .collect();
    let mut settings = Map::new();
    settings.insert("env".to_string(), Value::Object(env));
    for helper in ["apiKeyHelper", "customHeadersHelper"] {
        settings.insert(helper.to_string(), Value::from(""));
    }
    let model = own("ANTHROPIC_MODEL").trim();
    if !model.is_empty() {
        settings.insert("model".to_string(), Value::from(model));
    }
    settings
}

/// The settings of a session: its launch's, and what its plan adds.
fn session_settings(launch: &ResolvedLaunch, plan: &ClaudeSessionPlan) -> Map<String, Value> {
    let mut settings = launch_settings(launch);
    if !plan.unanswered_mcpjson_servers.is_empty() {
        settings.insert(
            "disabledMcpjsonServers".to_string(),
            json!(plan.unanswered_mcpjson_servers),
        );
    }
    if !plan.deny_rules.is_empty() {
        settings.insert(
            "permissions".to_string(),
            json!({ "deny": plan.deny_rules }),
        );
    }
    settings
}

/// The `--mcp-config` file: `{"mcpServers": {<name>: <config>}}`. A name
/// given twice keeps the last.
fn mcp_config_file(servers: &[McpServer]) -> String {
    let mut by_name = BTreeMap::new();
    for server in servers {
        match server {
            McpServer::Stdio {
                name,
                command,
                args,
                env,
            } => {
                let mut config = json!({
                    "type": "stdio",
                    "command": path_arg(command),
                    "args": args,
                });
                if !env.is_empty() {
                    config["env"] = json!(env);
                }
                if name == CODEG_MCP_SERVER {
                    config["timeout"] = json!(CODEG_MCP_CALL_LIMIT.as_millis() as u64);
                }
                by_name.insert(name.clone(), config);
            }
            McpServer::Http { name, url, headers } => {
                let mut config = json!({ "type": "http", "url": url });
                if !headers.is_empty() {
                    config["headers"] = json!(headers);
                }
                by_name.insert(name.clone(), config);
            }
        }
    }
    json!({ "mcpServers": by_name }).to_string()
}

/// Whether `value` is one of Claude Code's own entrypoints (the catalog's
/// list, §16.8 / live check B2).
fn is_own_entrypoint(value: &str) -> bool {
    crate::agents::catalog::record(AgentType::ClaudeCode)
        .is_some_and(|record| record.is_own_entrypoint(value))
}

/// The launch environment, in the order `process::build_command` applies it
/// (an empty value removes the variable):
///
/// 1. the instance's `env_remove` (credential and routing variables of the
///    other sign-in methods, §5 / §16.2), then [`REMOVED_ENV`];
/// 2. the instance's `env_set`, except [`REMOVED_ENV`], the entrypoint and
///    [`PROTOCOL_ENV`]'s names;
/// 3. the entrypoint: a value the user set (in `env_set`, or inherited and
///    not removed) is kept unless it is one of Claude Code's own; otherwise
///    [`CODEG_ENTRYPOINT`];
/// 4. [`PROTOCOL_ENV`].
pub fn launch_env(
    launch: &ResolvedLaunch,
    inherited_entrypoint: Option<&str>,
) -> Vec<(String, String)> {
    let protocol = |name: &str| PROTOCOL_ENV.iter().any(|(var, _)| *var == name);
    let removed = |name: &str| REMOVED_ENV.contains(&name);

    let mut env: Vec<(String, String)> = Vec::new();
    for name in &launch.env_remove {
        env.push((name.clone(), String::new()));
    }
    for name in REMOVED_ENV {
        if !launch.env_remove.iter().any(|listed| listed == name) {
            env.push(((*name).to_string(), String::new()));
        }
    }
    for (name, value) in &launch.env_set {
        if removed(name) || protocol(name) || name == ENTRYPOINT_VAR {
            continue;
        }
        env.push((name.clone(), value.clone()));
    }

    let entrypoint_removed = launch.env_remove.iter().any(|name| name == ENTRYPOINT_VAR);
    let user_entrypoint = match launch.env_set.get(ENTRYPOINT_VAR) {
        Some(value) => Some((value.as_str(), true)),
        None if !entrypoint_removed => inherited_entrypoint.map(|value| (value, false)),
        None => None,
    };
    match user_entrypoint {
        Some((value, from_env_set)) if !value.is_empty() && !is_own_entrypoint(value) => {
            // The user's own value: an inherited one stays as it is.
            if from_env_set {
                env.push((ENTRYPOINT_VAR.to_string(), value.to_string()));
            }
        }
        _ => env.push((ENTRYPOINT_VAR.to_string(), CODEG_ENTRYPOINT.to_string())),
    }

    for (name, value) in PROTOCOL_ENV {
        env.push(((*name).to_string(), (*value).to_string()));
    }
    env
}

// ---------------------------------------------------------------------------
// The files on disk.
// ---------------------------------------------------------------------------

/// How this process names its launch folders: its number, by which a later
/// start tells whether it is gone, and a mark of this run, since the next one
/// may well have the same number (a server in a container does).
fn own_prefix() -> &'static str {
    static OWN: OnceLock<String> = OnceLock::new();
    OWN.get_or_init(|| {
        let run = uuid::Uuid::new_v4().simple().to_string();
        format!("{}-{}-", std::process::id(), &run[..8])
    })
}

/// A folder under `root` for the files of one launch. It isn't made yet.
pub(super) fn new_files_dir(root: &Path) -> PathBuf {
    root.join(format!("{}{}", own_prefix(), uuid::Uuid::new_v4()))
}

/// Remove the folders under `root` whose process is gone. Their files hold
/// keys, and after a crash nothing else takes them away. One whose process
/// may still run stays, as does a name that says no process.
pub(super) fn remove_left_behind(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let pid = name
            .split_once('-')
            .and_then(|(pid, _)| pid.parse::<u32>().ok());
        let gone = pid.is_some_and(|pid| {
            // This process's own number, but another run's mark.
            pid == std::process::id() || probe_pid(pid) == PidState::Dead
        });
        if gone && !name.starts_with(own_prefix()) {
            LaunchFiles {
                dir: Some(entry.path()),
            }
            .remove();
        }
    }
}

/// A launch's files on disk, readable by the user only (0600 in a 0700
/// directory on Unix). The directory is removed when this is dropped, or by
/// [`Self::remove`].
#[derive(Debug)]
pub struct LaunchFiles {
    dir: Option<PathBuf>,
}

impl LaunchFiles {
    /// Write `launch.files` into `launch.files_dir`. Nothing to write is not
    /// an error (and nothing to remove later). A failure removes whatever was
    /// written.
    pub fn write(launch: &ClaudeLaunch) -> std::io::Result<Self> {
        let Some(dir) = launch.files_dir.clone() else {
            return Ok(Self { dir: None });
        };
        let files = Self { dir: Some(dir) };
        if let Some(dir) = files.dir.as_deref() {
            create_private_dir(dir)?;
            write_files(launch)?;
        }
        Ok(files)
    }

    /// The directory, while it exists.
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// Remove the files now.
    pub fn remove(mut self) {
        self.remove_now();
    }

    fn remove_now(&mut self) {
        if let Some(dir) = self.dir.take() {
            if let Err(error) = std::fs::remove_dir_all(&dir) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(
                        target: "codeg_lib::drivers::claude::launch",
                        "[claude] removing launch files {}: {error}",
                        dir.display()
                    );
                }
            }
        }
    }
}

impl Drop for LaunchFiles {
    fn drop(&mut self) {
        self.remove_now();
    }
}

/// Write `launch.files` into their directory, which is there.
pub(super) fn write_files(launch: &ClaudeLaunch) -> std::io::Result<()> {
    launch
        .files
        .iter()
        .try_for_each(|file| write_private_file(&file.path, &file.contents))
}

pub(super) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

pub(super) fn write_private_file(path: &Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_protocol::agent::AgentInstanceId;
    use std::collections::HashMap;

    const SESSION: &str = "4b0e8d2c-6c55-4d52-9a39-2f4f8b9b7a10";
    const PARENT: &str = "e09271ac-12aa-4d93-b609-00a2894c2670";
    const AT: &str = "58a29a76-6481-407c-ad23-ee34176dc3a1";

    fn resolved(env_set: &[(&str, &str)], env_remove: &[&str]) -> ResolvedLaunch {
        ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::ClaudeCode),
            program: PathBuf::from("/opt/claude/claude"),
            args: Vec::new(),
            env_set: env_set
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
            env_remove: env_remove.iter().map(|name| (*name).to_string()).collect(),
            home: BTreeMap::from([(
                CONFIG_DIR_VAR.to_string(),
                PathBuf::from("/fixture/claude-config"),
            )]),
            credential_binding: CredentialBinding::new("claude_code:fixture"),
            provider_binding: None,
        }
    }

    fn plan(start: SessionStart) -> ClaudeSessionPlan {
        ClaudeSessionPlan {
            cwd: PathBuf::from("/work/repo"),
            start,
            permission_mode: None,
            deny_rules: Vec::new(),
            append_system_prompt: None,
            mcp_servers: Vec::new(),
            allowed_tools: Vec::new(),
            unanswered_mcpjson_servers: Vec::new(),
            one_shot: false,
        }
    }

    /// The transcripts that exist, by id.
    struct Known(&'static [&'static str]);
    impl TranscriptLookup for Known {
        fn exists(&self, session_id: &str) -> Option<bool> {
            Some(self.0.contains(&session_id))
        }
    }

    struct Unknown;
    impl TranscriptLookup for Unknown {
        fn exists(&self, _session_id: &str) -> Option<bool> {
            None
        }
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    fn base_args() -> Vec<String> {
        let mut args = strings(&[
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-prompt-tool",
            "stdio",
            "--include-partial-messages",
            "--replay-user-messages",
        ]);
        // Not where the tests themselves run as root.
        if may_bypass(running_as_root(), |name| std::env::var(name).ok()) {
            args.push("--allow-dangerously-skip-permissions".to_string());
        }
        with(args, &["--setting-sources", "user,project,local"])
    }

    fn with(mut args: Vec<String>, more: &[&str]) -> Vec<String> {
        args.extend(strings(more));
        args
    }

    /// The env every launch without instance variables gets.
    fn plain_env() -> Vec<(String, String)> {
        [
            ("NODE_OPTIONS", ""),
            ("CLAUDE_CODE_THINKING_DISPLAY", ""),
            ("CODEG_LAUNCH_CLAUDE_MODEL_PICKER", ""),
            ("CLAUDE_CODE_ENTRYPOINT", "codeg"),
            ("CLAUDE_CODE_ARTIFACT", "0"),
            ("CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS", "1"),
            ("CLAUDE_CODE_SDK_READS_SESSION_STATE", "1"),
            ("CLAUDE_CODE_STARTUP_FAILURE_RESULTS", "1"),
            ("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "true"),
            ("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1"),
            ("DISABLE_AUTOUPDATER", "1"),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
    }

    fn files_dir() -> PathBuf {
        PathBuf::from("/data/claude-launch/l1")
    }

    #[test]
    fn a_new_session_launches_with_its_id_and_the_protocol_env() {
        let start = SessionStart::New {
            session_id: SESSION.to_string(),
        };
        let resolved_start = start.resolve(&Known(&[]));
        let launch = ClaudeLaunch::session(
            &resolved(&[], &[]),
            &plan(start),
            &resolved_start,
            &files_dir(),
            None,
        );
        assert_eq!(launch.spec.program, PathBuf::from("/opt/claude/claude"));
        assert_eq!(launch.spec.args, with(base_args(), &["--session-id", SESSION]));
        assert_eq!(launch.spec.env, plain_env());
        assert_eq!(launch.spec.current_dir, Some(PathBuf::from("/work/repo")));
        assert_eq!(launch.session_id.as_deref(), Some(SESSION));
        assert!(launch.files.is_empty());
        assert_eq!(launch.files_dir, None);
    }

    #[test]
    fn a_resume_uses_resume_only_when_the_transcript_exists() {
        let start = SessionStart::Resume {
            session_id: SESSION.to_string(),
            at: None,
        };
        let found = start.resolve(&Known(&[SESSION]));
        let launch = ClaudeLaunch::session(
            &resolved(&[], &[]),
            &plan(start.clone()),
            &found,
            &files_dir(),
            None,
        );
        assert_eq!(launch.spec.args, with(base_args(), &["--resume", SESSION]));

        // Opened and never prompted: the CLI wrote nothing, so `--resume`
        // would fail; the id is started again.
        assert_eq!(
            start.resolve(&Known(&[])),
            StartArgs::SessionId(SESSION.to_string())
        );
        // Can't tell: resume, and let the CLI say.
        assert_eq!(
            start.resolve(&Unknown),
            StartArgs::Resume {
                session_id: SESSION.to_string(),
                at: None
            }
        );
    }

    #[test]
    fn a_resume_of_a_fork_without_a_transcript_forks_again() {
        /// Every session is a fork of `PARENT`; these have transcripts.
        struct Forks(&'static [&'static str]);
        impl TranscriptLookup for Forks {
            fn exists(&self, session_id: &str) -> Option<bool> {
                Some(self.0.contains(&session_id))
            }
            fn fork_point(&self, _session_id: &str) -> Option<ForkPoint> {
                Some(ForkPoint {
                    parent_session_id: PARENT.to_string(),
                    resume_session_at: AT.to_string(),
                })
            }
        }
        let start = SessionStart::Resume {
            session_id: SESSION.to_string(),
            at: None,
        };
        let forked = StartArgs::ForkFrom {
            parent_id: PARENT.to_string(),
            session_id: SESSION.to_string(),
            at: Some(AT.to_string()),
        };
        assert_eq!(start.resolve(&Forks(&[PARENT])), forked);
        // Without the parent too: the CLI says that it is gone, rather than
        // an empty session opening in its place.
        assert_eq!(start.resolve(&Forks(&[])), forked);
        // Its own transcript is what counts once it is there.
        assert_eq!(
            start.resolve(&Forks(&[PARENT, SESSION])),
            StartArgs::Resume {
                session_id: SESSION.to_string(),
                at: None
            }
        );
    }

    #[test]
    fn a_resume_at_a_message_cuts_the_session_back() {
        let start = SessionStart::Resume {
            session_id: SESSION.to_string(),
            at: Some(AT.to_string()),
        };
        let found = start.resolve(&Known(&[SESSION]));
        let launch = ClaudeLaunch::session(
            &resolved(&[], &[]),
            &plan(start),
            &found,
            &files_dir(),
            None,
        );
        assert_eq!(
            launch.spec.args,
            with(
                base_args(),
                &["--resume", SESSION, "--resume-session-at", AT]
            )
        );
    }

    #[test]
    fn a_fork_forks_from_the_parent_until_it_has_a_transcript_of_its_own() {
        let start = SessionStart::Fork {
            parent_id: PARENT.to_string(),
            session_id: SESSION.to_string(),
            at: Some(AT.to_string()),
        };
        let fresh = start.resolve(&Known(&[PARENT]));
        let launch = ClaudeLaunch::session(
            &resolved(&[], &[]),
            &plan(start.clone()),
            &fresh,
            &files_dir(),
            None,
        );
        assert_eq!(
            launch.spec.args,
            with(
                base_args(),
                &[
                    "--resume",
                    PARENT,
                    "--fork-session",
                    "--session-id",
                    SESSION,
                    "--resume-session-at",
                    AT
                ]
            )
        );
        assert_eq!(launch.session_id.as_deref(), Some(SESSION));

        // Prompted once: the fork is a session of its own now.
        assert_eq!(
            start.resolve(&Known(&[PARENT, SESSION])),
            StartArgs::Resume {
                session_id: SESSION.to_string(),
                at: None
            }
        );
        // The lookup can't tell: fork again rather than guess the fork exists.
        assert!(matches!(
            start.resolve(&Unknown),
            StartArgs::ForkFrom { .. }
        ));
        // Neither exists: start fresh under the fork's id.
        assert_eq!(
            start.resolve(&Known(&[])),
            StartArgs::SessionId(SESSION.to_string())
        );
    }

    #[test]
    fn root_may_bypass_permissions_only_in_a_sandbox() {
        let with = |name: &'static str, value: &'static str| {
            move |asked: &str| (asked == name).then(|| value.to_string())
        };
        assert!(may_bypass(false, |_| None));
        assert!(!may_bypass(true, |_| None));
        assert!(may_bypass(true, with("IS_SANDBOX", "1")));
        // The CLI takes no other value of this one.
        assert!(!may_bypass(true, with("IS_SANDBOX", "true")));
        assert!(may_bypass(true, with("CLAUDE_CODE_BUBBLEWRAP", "true")));
        assert!(!may_bypass(true, with("CLAUDE_CODE_BUBBLEWRAP", "0")));

        let flag = "--allow-dangerously-skip-permissions".to_string();
        assert!(stream_args(true).contains(&flag));
        assert_eq!(stream_args(false), strings(STREAM_JSON_ARGS));
        assert!(!stream_args(false).contains(&flag));
    }

    #[test]
    fn only_a_mode_the_cli_knows_goes_on_argv() {
        for mode in [
            "default",
            "acceptEdits",
            "plan",
            "auto",
            "dontAsk",
            "bypassPermissions",
        ] {
            assert_eq!(launch_mode(mode, true), mode);
        }
        assert_eq!(launch_mode("manual", true), "default");
        assert_eq!(launch_mode("bypassPermissions", false), "default");
        assert_eq!(launch_mode("plan", false), "plan");
        for unknown in ["yolo", "Plan", "read-only"] {
            assert_eq!(launch_mode(unknown, true), "default", "{unknown}");
        }
    }

    #[test]
    fn mode_prompt_files_and_allowed_tools_go_on_argv() {
        let mut plan = plan(SessionStart::New {
            session_id: SESSION.to_string(),
        });
        plan.permission_mode = Some("acceptEdits".to_string());
        plan.append_system_prompt = Some("Codeg's instructions.".to_string());
        plan.deny_rules = strings(&["Bash(rm:*)"]);
        plan.unanswered_mcpjson_servers = strings(&["team-db"]);
        plan.mcp_servers = vec![McpServer::Stdio {
            name: CODEG_MCP_SERVER.to_string(),
            command: PathBuf::from("/opt/codeg/codeg-mcp"),
            args: strings(&["--stdio"]),
            env: BTreeMap::from([("CODEG_TOKEN".to_string(), "secret".to_string())]),
        }];
        plan.allowed_tools = codeg_mcp_allowed_tools(&plan.mcp_servers);
        let start = plan.start.resolve(&Known(&[]));
        let launch = ClaudeLaunch::session(&resolved(&[], &[]), &plan, &start, &files_dir(), None);

        let settings = files_dir().join("settings.json");
        let mcp = files_dir().join("mcp.json");
        let allowed = CODEG_MCP_AUTO_ALLOWED
            .iter()
            .map(|tool| format!("mcp__codeg-mcp__{tool}"))
            .collect::<Vec<_>>()
            .join(",");
        let mut expected = with(
            base_args(),
            &[
                "--session-id",
                SESSION,
                "--permission-mode",
                "acceptEdits",
                "--append-system-prompt",
                "Codeg's instructions.",
                "--settings",
            ],
        );
        expected.push(path_arg(&settings));
        expected.push("--mcp-config".to_string());
        expected.push(path_arg(&mcp));
        expected.push("--allowedTools".to_string());
        expected.push(allowed);
        assert_eq!(launch.spec.args, expected);

        assert_eq!(launch.files_dir, Some(files_dir()));
        assert_eq!(launch.files.len(), 2);
        let settings_json: Value = serde_json::from_str(&launch.files[0].contents).unwrap();
        assert_eq!(launch.files[0].path, settings);
        assert_eq!(
            settings_json,
            json!({
                "disabledMcpjsonServers": ["team-db"],
                "permissions": { "deny": ["Bash(rm:*)"] },
            })
        );
        let mcp_json: Value = serde_json::from_str(&launch.files[1].contents).unwrap();
        assert_eq!(launch.files[1].path, mcp);
        assert_eq!(
            mcp_json,
            json!({
                "mcpServers": {
                    "codeg-mcp": {
                        "type": "stdio",
                        "command": "/opt/codeg/codeg-mcp",
                        "args": ["--stdio"],
                        "env": { "CODEG_TOKEN": "secret" },
                        "timeout": 86_400_000,
                    }
                }
            })
        );
        // The token never reaches argv, nor the file's Debug.
        assert!(!launch.spec.args.iter().any(|arg| arg.contains("secret")));
        assert!(!format!("{:?}", launch.files).contains("secret"));
    }

    #[test]
    fn an_http_server_keeps_its_headers_in_the_file() {
        let config: Value = serde_json::from_str(&mcp_config_file(&[McpServer::Http {
            name: "docs".to_string(),
            url: "https://example.invalid/mcp".to_string(),
            headers: BTreeMap::from([("Authorization".to_string(), "Bearer t".to_string())]),
        }]))
        .unwrap();
        assert_eq!(
            config,
            json!({
                "mcpServers": {
                    "docs": {
                        "type": "http",
                        "url": "https://example.invalid/mcp",
                        "headers": { "Authorization": "Bearer t" },
                    }
                }
            })
        );
    }

    /// Every credential a launch can carry, each holding `SENTINEL`, stays
    /// out of the `Debug` of the plan and of the launch; names and local
    /// paths stay in.
    #[test]
    fn debug_redacts_every_credential() {
        let mut instance = resolved(
            &[
                ("ANTHROPIC_AUTH_TOKEN", "sk-ant-SENTINEL-env-token-0123456789"),
                ("ANTHROPIC_BASE_URL", "https://gateway.invalid/SENTINEL"),
            ],
            &["ANTHROPIC_API_KEY"],
        );
        instance.args = strings(&[
            "--api-key",
            "SENTINEL-instance-arg",
            "--auth-token=SENTINEL-instance-inline",
        ]);
        let mut plan = plan(SessionStart::New {
            session_id: SESSION.to_string(),
        });
        plan.mcp_servers = vec![
            McpServer::Stdio {
                name: CODEG_MCP_SERVER.to_string(),
                command: PathBuf::from("/opt/codeg/codeg-mcp"),
                args: strings(&[
                    "--socket-path",
                    "/run/codeg/mcp.sock",
                    "--token",
                    "SENTINEL-companion-token",
                    "--features",
                    "ask,tasks",
                ]),
                env: BTreeMap::from([(
                    "CODEG_TOKEN".to_string(),
                    "SENTINEL-server-env".to_string(),
                )]),
            },
            McpServer::Http {
                name: "docs".to_string(),
                url: "https://docs.invalid/mcp?key=SENTINEL-query".to_string(),
                headers: BTreeMap::from([(
                    "Authorization".to_string(),
                    "Bearer SENTINEL-header".to_string(),
                )]),
            },
        ];
        let start = plan.start.resolve(&Known(&[]));
        let launch = ClaudeLaunch::session(&instance, &plan, &start, &files_dir(), None);

        for shown in [
            format!("{plan:?}"),
            format!("{plan:#?}"),
            format!("{launch:?}"),
            format!("{launch:#?}"),
        ] {
            assert!(!shown.contains("SENTINEL"), "{shown}");
            assert!(shown.contains(REDACTED) || shown.contains("(removed)"), "{shown}");
        }
        let plan_shown = format!("{plan:?}");
        assert!(plan_shown.contains("/run/codeg/mcp.sock"), "{plan_shown}");
        assert!(plan_shown.contains("/opt/codeg/codeg-mcp"));
        assert!(plan_shown.contains("CODEG_TOKEN"));
        assert!(plan_shown.contains("Authorization"));
        assert!(plan_shown.contains("ask,tasks"));
        let launch_shown = format!("{launch:?}");
        assert!(launch_shown.contains("/opt/claude/claude"), "{launch_shown}");
        assert!(launch_shown.contains("ANTHROPIC_AUTH_TOKEN"));
        assert!(launch_shown.contains("ANTHROPIC_API_KEY (removed)"));
        // As Debug shows it (Windows escapes the joined path's backslash).
        assert!(launch_shown.contains(&format!("{:?}", files_dir().join("mcp.json"))));
        // The data itself is untouched: the file keeps what the CLI needs.
        assert!(launch.files[0].contents.contains("SENTINEL-companion-token"));
    }

    #[test]
    fn secret_arguments_are_recognised_by_their_flag() {
        assert_eq!(
            redacted_args(&strings(&[
                "--token",
                "abc",
                "--password=hunter2",
                "--mcp-config",
                "/data/mcp.json",
                "--model",
                "opus",
            ])),
            strings(&[
                "--token",
                REDACTED,
                "--password=<redacted>",
                "--mcp-config",
                "/data/mcp.json",
                "--model",
                "opus",
            ])
        );
        assert_eq!(
            redacted_env(&[
                ("A".to_string(), "x".to_string()),
                ("B".to_string(), String::new()),
            ]),
            strings(&["A=<redacted>", "B (removed)"])
        );
    }

    #[test]
    fn its_own_session_list_goes_only_where_codegs_is_given() {
        let server = |name: &str, args: &[&str]| McpServer::Stdio {
            name: name.to_string(),
            command: PathBuf::from("codeg-mcp"),
            args: strings(args),
            env: BTreeMap::new(),
        };
        for given in ["delegation,feedback,ask", "feedback,agents"] {
            let servers = [server(CODEG_MCP_SERVER, &["--token", "t", "--features", given])];
            assert_eq!(replaced_tools(&servers), ["ListAgents"], "{given}");
        }
        for servers in [
            vec![],
            vec![server(CODEG_MCP_SERVER, &["--features", "feedback,ask"])],
            vec![server("other", &["--features", "delegation"])],
        ] {
            assert!(replaced_tools(&servers).is_empty());
        }
    }

    #[test]
    fn codeg_mcp_tools_are_allowed_only_with_codeg_mcp() {
        let other = McpServer::Http {
            name: "other-codeg-mcp".to_string(),
            url: "https://example.invalid".to_string(),
            headers: BTreeMap::new(),
        };
        assert!(codeg_mcp_allowed_tools(&[other]).is_empty());
        let codeg = McpServer::Stdio {
            name: CODEG_MCP_SERVER.to_string(),
            command: PathBuf::from("codeg-mcp"),
            args: Vec::new(),
            env: BTreeMap::new(),
        };
        let allowed = codeg_mcp_allowed_tools(&[codeg]);
        assert!(allowed.contains(&"mcp__codeg-mcp__ask_user_question".to_string()));
        assert_eq!(allowed.len(), CODEG_MCP_AUTO_ALLOWED.len());
    }

    #[test]
    fn the_probe_runs_in_the_neutral_folder_without_project_settings() {
        let launch = ClaudeLaunch::probe(
            &resolved(&[], &[]),
            Path::new("/data/text-generation"),
            None,
        );
        let mut expected = base_args();
        let last = expected.len() - 1;
        expected[last] = "user".to_string();
        assert_eq!(launch.spec.args, expected);
        assert_eq!(launch.spec.env, plain_env());
        assert_eq!(
            launch.spec.current_dir,
            Some(PathBuf::from("/data/text-generation"))
        );
        assert_eq!(launch.session_id, None);
        assert!(launch.files.is_empty());
    }

    #[test]
    fn the_instance_env_goes_first_and_the_protocol_env_last() {
        let launch = resolved(
            &[
                ("ANTHROPIC_BASE_URL", "https://gateway.invalid"),
                ("NODE_OPTIONS", "--inspect"),
                ("CLAUDE_CODE_THINKING_DISPLAY", "summarized"),
                ("CODEG_LAUNCH_CLAUDE_MODEL_PICKER", "[\"glm-5.2\"]"),
                ("CLAUDE_CODE_ARTIFACT", "1"),
                ("CLAUDE_CONFIG_DIR", "/fixture/claude-config"),
            ],
            &["ANTHROPIC_API_KEY", "CLAUDE_CODE_USE_BEDROCK"],
        );
        let env = launch_env(&launch, None);
        let mut expected: Vec<(String, String)> = [
            ("ANTHROPIC_API_KEY", ""),
            ("CLAUDE_CODE_USE_BEDROCK", ""),
            ("NODE_OPTIONS", ""),
            ("CLAUDE_CODE_THINKING_DISPLAY", ""),
            ("CODEG_LAUNCH_CLAUDE_MODEL_PICKER", ""),
            ("ANTHROPIC_BASE_URL", "https://gateway.invalid"),
            ("CLAUDE_CONFIG_DIR", "/fixture/claude-config"),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
        expected.extend(plain_env().into_iter().skip(REMOVED_ENV.len()));
        assert_eq!(env, expected);
        // Applied in order, the last word on each name is what the CLI sees.
        let effective: HashMap<String, String> = env.into_iter().collect();
        assert_eq!(effective["NODE_OPTIONS"], "");
        assert_eq!(effective["CLAUDE_CODE_ARTIFACT"], "0");
    }

    #[test]
    fn a_chosen_thinking_display_goes_on_argv() {
        let args = |vars: &[(&str, &str)]| {
            thinking_args(|name| {
                vars.iter()
                    .find(|(var, _)| *var == name)
                    .map(|(_, value)| (*value).to_string())
            })
        };
        let summarized = (THINKING_DISPLAY_VAR, "summarized");
        let adaptive = strings(&["--thinking=adaptive", "--thinking-display=summarized"]);
        assert_eq!(args(&[summarized]), adaptive);
        assert_eq!(
            args(&[(THINKING_DISPLAY_VAR, "omitted")]),
            strings(&["--thinking=adaptive", "--thinking-display=omitted"])
        );
        // The CLI reads the budget itself; 0 turns thinking off.
        assert_eq!(
            args(&[summarized, (THINKING_TOKENS_VAR, "8000")]),
            strings(&["--thinking-display=summarized"])
        );
        assert!(args(&[summarized, (THINKING_TOKENS_VAR, "0")]).is_empty());
        assert_eq!(args(&[summarized, (THINKING_TOKENS_VAR, "lots")]), adaptive);
        // Nothing chosen, or nothing the CLI knows.
        assert!(args(&[(THINKING_TOKENS_VAR, "8000")]).is_empty());
        assert!(args(&[(THINKING_DISPLAY_VAR, "loud")]).is_empty());

        // On a session's command line, one that writes a single text too.
        let instance = resolved(&[summarized], &[THINKING_TOKENS_VAR]);
        let mut plan = plan(SessionStart::New {
            session_id: SESSION.to_string(),
        });
        let start = plan.start.resolve(&Known(&[]));
        for one_shot in [false, true] {
            plan.one_shot = one_shot;
            let launch = ClaudeLaunch::session(&instance, &plan, &start, &files_dir(), None);
            let args = &launch.spec.args;
            assert!(args.windows(2).any(|pair| pair == adaptive), "{args:?}");
        }
    }

    #[test]
    fn the_added_models_go_in_the_settings_file() {
        let picker = json!({ "modelPicker": { "options": [{ "model": "glm-5.2" }] } });
        let instance = resolved(&[(claude_model_picker::LAUNCH_KEY, "[\"glm-5.2\"]")], &[]);
        let mut plan = plan(SessionStart::New {
            session_id: SESSION.to_string(),
        });
        plan.deny_rules = strings(&["Bash(rm:*)"]);
        let start = plan.start.resolve(&Known(&[]));
        let launch = ClaudeLaunch::session(&instance, &plan, &start, &files_dir(), None);
        let settings: Value = serde_json::from_str(&launch.files[0].contents).unwrap();
        assert_eq!(settings["modelPicker"], picker["modelPicker"]);
        assert_eq!(settings["permissions"]["deny"], json!(["Bash(rm:*)"]));

        let dir = Path::new("/data/probe");
        let bare = ClaudeLaunch::probe(&resolved(&[], &[]), dir, None).spec.args;
        let probe = ClaudeLaunch::probe(&instance, dir, None);
        let path = dir.join("settings.json");
        assert_eq!(
            probe.spec.args,
            with(bare, &["--settings", path_arg(&path).as_str()])
        );
        assert_eq!(
            probe.files,
            [LaunchFile {
                path,
                contents: picker.to_string(),
            }]
        );
        assert_eq!(probe.files_dir.as_deref(), Some(dir));
    }

    #[test]
    fn a_source_says_in_its_settings_what_it_runs_on() {
        let source = |env_set: &[(&str, &str)]| ResolvedLaunch {
            instance: "claude_code@work".parse().unwrap(),
            ..resolved(env_set, &[])
        };
        let settings_of = |launch: &ClaudeLaunch| -> Value {
            serde_json::from_str(&launch.files[0].contents).unwrap()
        };
        let plan = plan(SessionStart::New {
            session_id: SESSION.to_string(),
        });
        let start = plan.start.resolve(&Known(&[]));
        let dir = Path::new("/data/probe");
        let path = path_arg(&dir.join("settings.json"));

        // A login: nothing of the settings files' own, a helper included.
        let login = source(&[("CLAUDE_CONFIG_DIR", "/homes/work")]);
        let session = ClaudeLaunch::session(&login, &plan, &start, &files_dir(), None);
        let settings = settings_of(&session);
        let env = settings["env"].as_object().unwrap();
        assert_eq!(env.len(), CLAUDE_ROUTED_VARS.len());
        assert!(env.values().all(|value| value == ""), "{env:?}");
        assert!(CLAUDE_ROUTED_VARS.iter().all(|name| env.contains_key(*name)));
        assert_eq!(settings["apiKeyHelper"], "");
        assert_eq!(settings["customHeadersHelper"], "");
        assert!(settings.get("model").is_none());

        // The sign-in and the status read run on the same.
        let status = ClaudeLaunch::subcommand(&login, &["auth", "status"], dir, None);
        assert_eq!(status.spec.args, ["--settings", path.as_str(), "auth", "status"]);
        assert_eq!(settings_of(&status), settings);
        assert_eq!(settings_of(&ClaudeLaunch::probe(&login, dir, None)), settings);

        // So does a command beside the session, by the session's own file.
        let beside = session.beside(&strings(&["cli.js"]), strings(&["plugin", "list"]));
        let path = path_arg(&files_dir().join("settings.json"));
        assert_eq!(
            beside.spec.args,
            ["cli.js", "--settings", path.as_str(), "plugin", "list"]
        );
        assert_eq!(beside.spec.env, session.spec.env);
        assert!(beside.files.is_empty() && beside.files_dir.is_none());

        // A provider: its address, key and models, and nothing else.
        let provided = [
            ("ANTHROPIC_BASE_URL", "https://gateway.invalid"),
            ("ANTHROPIC_AUTH_TOKEN", "sk-provider"),
            ("ANTHROPIC_MODEL", "glm-5.2"),
        ];
        let provider = source(&provided);
        let session = ClaudeLaunch::session(&provider, &plan, &start, &files_dir(), None);
        let settings = settings_of(&session);
        for (name, value) in settings["env"].as_object().unwrap() {
            let given = provided.iter().find(|(var, _)| var == name);
            assert_eq!(value, given.map_or("", |(_, value)| *value), "{name}");
        }
        assert_eq!(settings["model"], "glm-5.2");
        assert!(!session.spec.args.iter().any(|arg| arg.contains("sk-provider")));
        assert!(!format!("{session:?}").contains("sk-provider"));
    }

    #[test]
    fn the_agents_own_settings_are_left_to_themselves() {
        let own = resolved(&[("ANTHROPIC_BASE_URL", "https://gateway.invalid")], &[]);
        let status = ClaudeLaunch::subcommand(&own, &["auth", "status"], &files_dir(), None);
        assert_eq!(status.spec.args, ["auth", "status"]);
        assert!(status.files.is_empty() && status.files_dir.is_none());
    }

    #[test]
    fn a_user_entrypoint_is_kept_unless_it_is_claude_codes_own() {
        let entrypoint = |env: &[(String, String)]| {
            env.iter()
                .filter(|(name, _)| name == ENTRYPOINT_VAR)
                .map(|(_, value)| value.clone())
                .collect::<Vec<_>>()
        };

        // The instance sets one of its own: kept.
        let mine = launch_env(&resolved(&[(ENTRYPOINT_VAR, "acme-ide")], &[]), None);
        assert_eq!(entrypoint(&mine), ["acme-ide"]);

        // Inherited and not Claude Code's: left as inherited (not touched).
        let inherited = launch_env(&resolved(&[], &[]), Some("acme-ide"));
        assert!(entrypoint(&inherited).is_empty());

        // Claude Code's own values (codeg started from inside a Claude Code
        // session, an SDK, a remote runner): overridden.
        for own in ["cli", "sdk-ts", "bench", "remote_mobile", "ssh-remote", "local_agent"] {
            let from_set = launch_env(&resolved(&[(ENTRYPOINT_VAR, own)], &[]), None);
            assert_eq!(entrypoint(&from_set), ["codeg"], "{own}");
            let from_inherited = launch_env(&resolved(&[], &[]), Some(own));
            assert_eq!(entrypoint(&from_inherited), ["codeg"], "{own}");
        }

        // An inherited value the instance removes doesn't count.
        let removed = launch_env(&resolved(&[], &[ENTRYPOINT_VAR]), Some("acme-ide"));
        assert_eq!(entrypoint(&removed), ["", "codeg"]);
    }

    #[test]
    fn launch_files_are_private_and_go_away() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("l1");
        let mut plan = plan(SessionStart::New {
            session_id: SESSION.to_string(),
        });
        plan.deny_rules = strings(&["Bash(rm:*)"]);
        plan.mcp_servers = vec![McpServer::Http {
            name: "docs".to_string(),
            url: "https://example.invalid/mcp".to_string(),
            headers: BTreeMap::new(),
        }];
        let start = plan.start.resolve(&Known(&[]));
        let launch = ClaudeLaunch::session(&resolved(&[], &[]), &plan, &start, &dir, None);

        let files = LaunchFiles::write(&launch).unwrap();
        assert_eq!(files.dir(), Some(dir.as_path()));
        for file in &launch.files {
            assert_eq!(std::fs::read_to_string(&file.path).unwrap(), file.contents);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&file.path).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600, "{}", file.path.display());
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        files.remove();
        assert!(!dir.exists());

        // Dropped without `remove`: gone as well.
        let again = LaunchFiles::write(&launch).unwrap();
        assert!(dir.exists());
        drop(again);
        assert!(!dir.exists());
    }

    #[test]
    fn a_start_removes_the_files_of_processes_that_are_gone() {
        let root = tempfile::tempdir().unwrap();
        let folder = |name: String| {
            let dir = root.path().join(name);
            create_private_dir(&dir).unwrap();
            write_private_file(&dir.join(SETTINGS_FILE), "{}").unwrap();
            dir
        };
        // No system hands out this number.
        let gone = folder(format!("{}-0a1b2c3d-l1", i32::MAX));
        let earlier_run = folder(format!("{}-0a1b2c3d-l1", std::process::id()));
        // Whoever started the tests is still running.
        #[cfg(unix)]
        let other = folder(format!("{}-0a1b2c3d-l1", std::os::unix::process::parent_id()));
        let unnamed = folder("notes".to_string());
        let own = new_files_dir(root.path());
        create_private_dir(&own).unwrap();

        remove_left_behind(root.path());

        assert!(!gone.exists() && !earlier_run.exists());
        assert!(own.is_dir() && unnamed.is_dir());
        #[cfg(unix)]
        assert!(other.is_dir());
        // Nothing was ever started from here.
        remove_left_behind(&root.path().join("missing"));
    }

    #[test]
    fn limits_are_booked_to_the_login_the_process_runs_on() {
        let root = tempfile::tempdir().unwrap();
        let dir = |name: &str| root.path().join(name).to_string_lossy().into_owned();
        let (own, moved) = (dir("own"), dir("moved"));
        // In Codeg's own environment: a user, and no Claude variables.
        let env = |vars: &[(&str, &str)]| {
            EffectiveEnv::with_parent(
                vars.iter()
                    .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
                    .collect(),
                HashMap::from([("USER".to_string(), "fixture".to_string())]),
            )
        };
        let bound = |binding: &str, resolved_env: &[(&str, &str)], started: &[(&str, &str)]| {
            let mut launch = resolved(resolved_env, &[]);
            launch.credential_binding = CredentialBinding::new(binding);
            rebind_in(&mut launch, &env(resolved_env), &env(started));
            launch.credential_binding.as_str().to_string()
        };
        let home = (CONFIG_DIR_VAR, own.as_str());
        let login = bound("claude:resolved", &[home], &[home, ("SOME_FLAG", "1")]);
        assert!(login.starts_with("claude:"));
        // The same login, however often it is asked.
        assert_eq!(bound(&login, &[home], &[home, ("SOME_FLAG", "1")]), login);

        // Another config directory: another login.
        let other = bound(&login, &[home], &[(CONFIG_DIR_VAR, moved.as_str())]);
        assert!(other.starts_with("claude:"));
        assert_ne!(other, login);

        // A credential or route an extension adds: not the login's limits,
        // whether the ownership rules know the variable or only the
        // resolver's list does.
        for added in [
            ("ANTHROPIC_AUTH_TOKEN", "sk-fixture"),
            ("ANTHROPIC_CUSTOM_HEADERS", "Authorization: Bearer fixture"),
            ("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR", "7"),
            ("CLAUDE_CODE_SESSION_ACCESS_TOKEN", "fixture"),
            ("ANTHROPIC_PROFILE", "work"),
        ] {
            let id = bound(&login, &[home], &[home, added]);
            assert!(id.starts_with("claude_code:"), "{added:?}: {id}");
        }
        // The model is no credential, and neither is a variable taken away.
        assert_eq!(bound(&login, &[home], &[home, ("ANTHROPIC_MODEL", "opus")]), login);
        assert_eq!(
            bound(&login, &[home], &[home, ("ANTHROPIC_CUSTOM_HEADERS", "")]),
            login
        );

        // Headers of the user's own were there when the launch was resolved.
        let headers = ("ANTHROPIC_CUSTOM_HEADERS", "X-Team: fixture");
        let with_headers = [home, headers];
        assert_eq!(
            bound(&login, &with_headers, &[home, headers, ("SOME_FLAG", "1")]),
            login
        );
        let replaced = ("ANTHROPIC_CUSTOM_HEADERS", "Authorization: Bearer fixture");
        assert_ne!(bound(&login, &with_headers, &[home, replaced]), login);

        // A provider's own id stays.
        let key = ("ANTHROPIC_AUTH_TOKEN", "sk-fixture");
        assert_eq!(
            bound("deepseek:fixture", &[key], &[key, headers]),
            "deepseek:fixture"
        );
    }

    #[test]
    fn a_config_dir_set_for_the_process_is_its_home() {
        let root = tempfile::tempdir().unwrap();
        let moved = root.path().join("moved");
        let launch = resolved(&[(CONFIG_DIR_VAR, moved.to_str().unwrap())], &[]);
        assert_eq!(with_started_home(launch).home[CONFIG_DIR_VAR], moved);
        let launch = resolved(&[], &[]);
        assert_eq!(with_started_home(launch.clone()), launch);
    }

    #[test]
    fn transcripts_are_looked_up_under_the_instance_config_dir() {
        let config = tempfile::tempdir().unwrap();
        let bucket = config.path().join("projects").join("-work-repo");
        std::fs::create_dir_all(&bucket).unwrap();
        std::fs::write(bucket.join(format!("{SESSION}.jsonl")), "{}\n").unwrap();

        let mut launch = resolved(&[], &[]);
        launch
            .home
            .insert(CONFIG_DIR_VAR.to_string(), config.path().to_path_buf());
        let lookup = ConfigDirTranscripts::for_launch(&launch);
        assert_eq!(lookup.exists(SESSION), Some(true));
        assert_eq!(lookup.exists(PARENT), Some(false));

        launch.home.clear();
        assert_eq!(ConfigDirTranscripts::for_launch(&launch).exists(SESSION), None);
    }
}
