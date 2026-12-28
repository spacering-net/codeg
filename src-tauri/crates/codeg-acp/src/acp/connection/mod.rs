//! The ACP connection: spawn, `run_connection`, `run_conversation_loop` and the
//! types they share; each area lives in a child module.

pub use codeg_history::acp::connection::*;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

mod mid_turn_prompts;

use agent_client_protocol::schema::v1::{
    AuthenticateRequest, CancelNotification,
    ClientCapabilities, ClientSessionCapabilities,
    CloseSessionRequest, CompactionCapabilities, ContentBlock, ContentChunk,
    CreateTerminalRequest, CreateTerminalResponse, ElicitationCapabilities,
    ElicitationFormCapabilities,
    FileSystemCapabilities, Implementation, InitializeRequest,
    KillTerminalRequest,
    KillTerminalResponse, LoadSessionRequest, NewSessionRequest,
    NewSessionResponse, NoticeCapabilities, PermissionOptionKind, Plan, PlanEntryPriority, PlanEntryStatus,
    PromptRequest, ReadTextFileRequest, ReadTextFileResponse,
    ReleaseTerminalRequest, ReleaseTerminalResponse, RequestPermissionOutcome,
    RequestPermissionRequest, RequestPermissionResponse, ResumeSessionRequest,
    ResumeSessionResponse, SelectedPermissionOutcome, SessionConfigKind, SessionConfigOption,
    SessionConfigOptionCategory, SessionConfigOptionValue, SessionConfigSelectGroup,
    SessionConfigSelectOption, SessionConfigSelectOptions, SessionId, SessionModeState,
    SessionNotification, SessionUpdate, SetSessionConfigOptionRequest,
    SetSessionModeRequest, StopReason, TerminalExitStatus,
    TerminalOutputRequest, TerminalOutputResponse,
    ToolCallContent, ToolKind, WaitForTerminalExitRequest,
    WaitForTerminalExitResponse, WriteTextFileRequest, WriteTextFileResponse,
};
use agent_client_protocol::schema::v1::{
    HttpHeader, LoadSessionResponse, McpServer, McpServerHttp, McpServerSse, McpServerStdio,
    AGENT_METHOD_NAMES,
};
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::util::MatchDispatch;
use agent_client_protocol::{
    on_receive_notification, on_receive_request, Agent, Client, ConnectTo, ConnectionTo, Dispatch,
    HandleDispatchFrom, Handled, JsonRpcRequest, RequestCancellation, Responder, Role,
    UntypedMessage,
};
use crate::acp::agent_process::AcpAgent;
use crate::acp::agent_session::AgentSession;
use tokio::sync::{mpsc, oneshot, RwLock};
use tokio_util::sync::CancellationToken;

use crate::acp::agent_mentions::{append_agent_routes, append_assistant_routes};
use crate::acp::cursor_ext::{CursorAskQuestionRequest, CursorCreatePlanRequest};
use crate::acp::error::AcpError;
use crate::acp::feedback::NativeSteering;
use crate::acp::file_system_runtime::{
    FileSystemRuntime, FileSystemRuntimeError, FsAccessPolicy, FS_POLICY_ENV,
};
use crate::acp::host_tools_policy::{HostToolsPolicy, HOST_TOOLS_ENV};
use crate::acp::items::MODE_OPTION_ID;
use crate::acp::registry::{self, AgentDistribution};
use crate::acp::session_state::SessionState;
use crate::acp::stderr_tail::{summarize_parser_error, StderrTail, TailScope};
use crate::acp::terminal_runtime::{
    TerminalRuntime, TerminalRuntimeError, TerminalShellRuntimeConfig,
};
use crate::acp::types::TurnCompletionOrigin;
use crate::acp::types::{
    AcpEvent, AsyncTaskDelta, AsyncTaskUsage, AvailableCommandInfo, ConnectionStatus,
    ModelReasoningEffortsInfo, PermissionAnswerOrigin, PermissionOptionInfo, PlanEntryInfo,
    PromptCapabilitiesInfo, PromptInputBlock, SessionConfigBooleanInfo, SessionConfigKindInfo,
    SessionConfigOptionInfo, SessionConfigSelectGroupInfo, SessionConfigSelectInfo,
    SessionConfigSelectOptionInfo, SessionFailureRecord, SessionModeInfo, SessionModeStateInfo,
    SessionNotice, ToolApprovalInfo, UserMessageBlock,
};
use crate::logging::throttle::LeadingEdgeThrottle;
use crate::models::agent::AgentType;
use crate::network::proxy;
use crate::parsers::COMPACTION_SUMMARY_META_KEY;
use crate::acp::emit::{emit_with_state, emit_with_state_built};
use crate::acp::mirror::Mirror;
use crate::driver::shell::{
    AcpOrder, ConnectionCleanupGuard, ConnectionEnd, ConnectionShell, HistoryAt, LaneCommand,
    NativeFileCheck, SessionSwap, SessionTarget, Take, TrustPolicy,
};
use crate::sources::open::OpenSession;
use crate::web::event_bridge::EventEmitter;

mod dispatch;
mod errors;
mod ext;
mod fork_rewind;
mod handshake;
mod held_turn;
pub(crate) mod hosted;
mod launch;
mod mcp;
mod permissions;
mod process;
mod prompt;
mod raw_request;
mod selectors;
pub(crate) mod session_host;
mod session_open;
mod standard;
mod steering;
mod tools;
mod transcript;
mod updates;
mod usage;

use self::errors::*;
use self::ext::*;
use self::fork_rewind::*;
use self::handshake::*;
use self::held_turn::{Failed, HeldTurn};
use self::launch::*;
use self::mcp::*;
use self::permissions::*;
use self::process::{session_opened, AgentThread, Opens, Recipe};
use self::prompt::*;
use self::raw_request::*;
use self::selectors::*;
use self::session_host::{Registration, Session, SessionHost};
use self::session_open::*;
use self::standard::*;
use self::steering::*;
use self::tools::*;
use self::transcript::*;
use self::updates::*;
use self::usage::*;

pub use self::errors::agent_error_text;
pub(crate) use self::errors::GOAL_CONTROL_FAILED_ERROR_CODE;
pub(crate) use self::fork_rewind::compaction_failure_error;
pub(crate) use self::handshake::version_at_least;
pub use self::launch::{
    cursor_force_enabled, force_command_color_enabled, is_launch_only_key,
    kiro_trust_all_tools_enabled, set_force_command_color,
    CURSOR_GROK_API_KEY_ENV, KIRO_TRUST_ALL_TOOLS_ENV,
};
pub(crate) use self::launch::{agent_debug_callback, merge_agent_env};
// The launch-recipe readers the dialects' launch hooks share.
pub(crate) use self::launch::{args_carry_flag, recipe_flag_value};
// Antigravity's launch helpers live in its dialect; the paths the rest of
// codeg names them by stay here.
pub use crate::acp::dialect::antigravity::launch::{
    antigravity_gemini_dir_arg, antigravity_knob_args, antigravity_launch_env,
    antigravity_skip_permissions_enabled, is_antigravity_auth_method, AntigravityCachedAuth,
    ANTIGRAVITY_DISABLE_TELEMETRY_ENV, ANTIGRAVITY_SANDBOX_ENV, ANTIGRAVITY_SKIP_PERMISSIONS_ENV,
};
pub(crate) use crate::acp::dialect::antigravity::launch::{
    read_antigravity_cached_auth_state, resolve_antigravity_launch_gemini_home,
};
// Shared readers the dialects (`crate::acp::dialect`) build their frames with.
pub(crate) use self::ext::air_task_str;
pub(crate) use self::fork_rewind::{compaction_summary_text, CONTEXT_COMPACTION_TITLE};
// What the OpenCode dialect builds its helper env and update `_meta` with.
pub(crate) use self::launch::prepend_agent_install_dirs_path;
pub(crate) use self::updates::PARENT_TOOL_CALL_META_KEY;
// What a hosted connection's turn end is told with (`crate::driver::shell`).
pub(crate) use self::prompt::turn_failure_error_event;
pub use self::mcp::{
    agent_delivers_wire_mcp, agent_reads_own_mcp_config, agent_takes_codeg_mcp,
    locate_codeg_mcp_binary, AgentAvailabilityLookup, DbAgentAvailabilityLookup,
    DelegationInjection,
};
pub use self::selectors::{
    config_option_never_replayed, current_config_option_values, SetterOutcome, SetterReply,
};
// What the dialects build their own selectors from.
pub(crate) use self::selectors::{map_session_config_options, visible_config_options};
pub use self::session_open::{build_resume_session_request, send_capturing_models};
pub(crate) use self::standard::service_of;
pub use self::standard::StandardSession;
pub(crate) use self::standard::{rejection_record_class, PROBE_OWNER};

/// What the goal card's buttons ask for. Which of them a session offers is its
/// `goal_actions`: codex's bespoke `_codex/session/goal_control` request
/// (codex-acp #293, v1.1.4) accepts pause and clear only. Starting a goal or
/// giving it another objective goes through the `/goal` prompt (a real slash
/// command; only `/plan`, a config-option state toggle, is suppressed).
/// Serializes to the lowercase wire value the adapters expect and deserializes
/// from the same string coming off the tauri command / HTTP endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GoalControlAction {
    Pause,
    Resume,
    Clear,
}

/// How the adapter disposed of a `_session/steering` message — the wire
/// `outcome` string, parsed by [`parse_steer_outcome`]. The distinction that
/// matters to callers is CONSUMPTION: `Injected` and `StartedNewTurn` mean the
/// adapter took the content (record it delivered, never resend);
/// `PromptRequired` means it did not (safe to resubmit as a normal prompt).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteerOutcome {
    /// Sent as a foreground prompt. Its RPC will confirm delivery or report a rejection.
    Submitted,
    /// Pushed into the RUNNING turn's input — consumed.
    Injected,
    /// The turn settled first and the adapter honored the
    /// `idleBehavior = "promptRequired"` opt-in — NOT consumed, still
    /// host-owned. The caller reroutes it through `session/prompt`.
    PromptRequired,
    /// The adapter ignored the opt-in (pre-0.64 claude adapter, codex-acp
    /// before 2.4.0) and spun up a detached turn no host request owns —
    /// consumed. The
    /// manager records it delivered, warns, and downgrades
    /// `native_steering_available` for the rest of the session.
    StartedNewTurn,
}

/// Commands sent from Tauri command handlers to the ACP connection loop.
pub enum ConnectionCommand {
    Prompt {
        blocks: Vec<PromptInputBlock>,
        /// Pre-projected cross-client user-message broadcast (`message_id` +
        /// user blocks), computed by the manager under the prompt lock. The
        /// loop emits it as `AcpEvent::UserMessage` right before issuing the
        /// agent request, so its seq strictly precedes the turn's assistant /
        /// status events (viewers apply in seq order) and it only fires for a
        /// prompt actually being processed. `None` for delegation children,
        /// empty prompts, unbound conversations, and non-linked senders.
        user_message: Option<(String, Vec<UserMessageBlock>)>,
        /// Codeg-authored blocks appended after `blocks` at the final agent
        /// boundary, and only there: the assistant brief a delegated child
        /// receives with its first prompt and with each resume prompt. Carried
        /// ON this command, never staged in `SessionState`, so it can only ride
        /// the prompt it was meant for — a resume can reuse a child connection
        /// already open in a tab, and a staged brief would go out with whatever
        /// prompt that tab sent first. Ingress scrubbing, every broadcast and
        /// the title seed only ever read `blocks`. Empty for
        /// every other prompt.
        internal_suffix: Vec<PromptInputBlock>,
        /// The personal agent engine's tag for this prompt: when it starts,
        /// the connection builds the reply of its turn under this token
        /// (`SessionState::reply_turns`). Carried on the command for the same
        /// reason as `internal_suffix`: it can only ride the prompt it was
        /// meant for. `None` for every other prompt.
        reply_token: Option<String>,
        /// The sender needs proof this prompt reached the agent (the personal
        /// agent's follow-ups into a dispatched conversation): the loop asks
        /// the receipt before writing the request — and writes nothing when
        /// it refuses — and tells it when the agent answered this very
        /// request (see [`crate::acp::prompt_receipt`]). Rides the command for
        /// the same reason as `internal_suffix`. `None` for every other prompt.
        receipt: Option<crate::acp::prompt_receipt::PromptReceipt>,
        /// The frames the prompt's admission produced (plan §7.3: extension
        /// context, send reference), placed at the final agent boundary only —
        /// after the route frames, ahead of `internal_suffix` (deltas D12) — by
        /// [`crate::acp::prompt_admission::agent_bound_suffix`]; same rules as
        /// `internal_suffix` otherwise. Empty when no extension added
        /// anything, which leaves the wire payload byte-identical.
        extension_frames: Vec<PromptInputBlock>,
        /// Who sent the prompt, as its `UserMessage` echo names it: set only
        /// for an extension's prompt (plan §6.2), `None` for every other.
        origin: Option<crate::acp::prompt_admission::Origin>,
    },
    SetMode {
        mode_id: String,
        /// Attached only by a caller that waits for the agent's answer to THIS
        /// request (`ConnectionManager::set_mode_and_wait`). `None` =
        /// fire-and-forget, as the composer sends it.
        reply: Option<SetterReply>,
    },
    SetConfigOption {
        config_id: String,
        value_id: String,
        /// As [`Self::SetMode`]'s `reply`
        /// (`ConnectionManager::set_config_option_and_wait`).
        reply: Option<SetterReply>,
    },
    GoalControl {
        action: GoalControlAction,
        /// Whether the agent did it, for a caller that waits for that
        /// (`ConnectionManager::goal_control`). `None`: nobody does.
        reply: Option<tokio::sync::oneshot::Sender<bool>>,
    },
    Cancel,
    /// [`Self::Cancel`] for an explicit stop of the work this connection does
    /// (`ConnectionManager::cancel_with_delegated_children`): the turn is
    /// cancelled the same way, and when the loop handles it the turn's
    /// delegated children are cancelled too instead of being left running.
    /// Carried on the command itself so each queued stop cascades at the
    /// moment its own handler runs — also reaching a child the stopped turn
    /// started while the stop waited in the queue.
    StopWork,
    /// [`Self::Cancel`] aimed at one turn: taken only while a prompt turn runs
    /// whose `SessionState.turns_completed` is `expect_turns_completed`, and
    /// dropped for any other turn, or none. Taken, it records
    /// `SessionState.cancel_applied_for_turn` before that turn's end goes out
    /// — so a guidance that stops a dispatched session's turn
    /// (`personal_agent::guide`) can never stop the next one, say the
    /// owner's, and knows its stop is what ended the turn.
    CancelTurn { expect_turns_completed: u64 },
    RespondPermission {
        request_id: String,
        option_id: String,
        /// Who is answering; reported on `PermissionResolved` when this answer
        /// is the one that takes effect.
        origin: PermissionAnswerOrigin,
        /// How the answer settled (`ConnectionManager::respond_permission_from`
        /// waits on it). Both loops answer it; never dropped unanswered.
        reply: tokio::sync::oneshot::Sender<crate::acp::ext_permission::PermissionSettlement>,
    },
    /// Answer `request_id` with the option of that request `decision` picks
    /// (an extension's `permissions/respond`; CCR M1-1). The request is found
    /// anywhere in the permission queue — on screen, waiting behind the card,
    /// or still being decided by an extension chain — and the option is
    /// picked under the queue lock with the hooks' rule
    /// (`ext_permission::decision_option`); then it settles through the one
    /// settle path, with every check an extension's answer gets. `reason`
    /// (a rejection's, for people) is told in the session. Both loops answer
    /// `reply` — the settlement, and the option picked when there was one;
    /// never dropped unanswered.
    RespondPermissionDecision {
        request_id: String,
        decision: codeg_extension::hooks::PermissionDecision,
        reason: Option<String>,
        origin: PermissionAnswerOrigin,
        reply: tokio::sync::oneshot::Sender<crate::acp::ext_permission::DecisionSettlement>,
    },
    Fork {
        /// Fork at a chosen message instead of the tail. `None` keeps the
        /// tail-fork the fork-send composer has always done; see
        /// [`crate::acp::fork::ForkPoint`] for how each agent resolves it.
        fork_point: Option<crate::acp::fork::ForkPoint>,
        /// The fork's own `session.open.before` result (`ext_launch`), run by
        /// the manager before queueing; neutral while extensions are off.
        extensions: crate::acp::ext_launch::LaunchExtensions,
        reply:
            tokio::sync::oneshot::Sender<Result<crate::acp::types::ForkProtocolResult, AcpError>>,
    },
    /// Inject a live-feedback message using the negotiated native channel
    /// (`_session/steering` or a concurrent `session/prompt`; see
    /// `manager::submit_feedback`). Carries the same `PromptInputBlock`s a
    /// normal prompt does (text plus image attachments), mapped onto the wire
    /// with the same conversion, so a steered draft keeps its attachments.
    /// The loop does the protocol round-trip only and replies the parsed
    /// outcome; recording the note + the `FeedbackSubmitted` broadcast happen
    /// in the manager's cancellation-shielded task, mirroring Fork's
    /// protocol/persistence split. The idle arm replies `Err(NoActiveTurn)`
    /// so the oneshot can never hang.
    ///
    /// `expect_turns_completed`, when set, names the turn the steer is for
    /// (`SessionState.turns_completed` while it runs): a turn that ended and
    /// gave way to the next while the command sat in the queue is answered
    /// `Err(NoActiveTurn)` like an idle loop, so the steer never lands in a
    /// turn its sender did not aim at.
    Steer {
        /// The id the note goes by, in its record and its message.
        note_id: String,
        admitted_turns_completed: u64,
        blocks: Vec<PromptInputBlock>,
        expect_turns_completed: Option<u64>,
        /// The frames the steer's admission produced (plan §7.3), appended
        /// after `blocks` on the `_session/steering` wire only, the way a
        /// prompt's ride after its `internal_suffix` (see
        /// [`crate::acp::prompt_admission::steer_wire_blocks`]). Empty when no
        /// extension added anything: the payload is then byte-identical.
        extension_frames: Vec<PromptInputBlock>,
        reply: tokio::sync::oneshot::Sender<Result<SteerOutcome, AcpError>>,
        /// Released after the manager publishes the receipt to attached clients.
        recorded: oneshot::Receiver<String>,
    },
    /// Stop one AIR async task (`_session/async_task/stop`; claude-agent-acp
    /// 0.73+, codex-acp 1.10+ — identical params and response on both).
    /// Handled in BOTH loops on purpose: background work is normally launched
    /// by — and outlives — a turn, so the user is as likely to reach for the
    /// stop button mid-turn as between turns.
    ///
    /// The reply is the adapter's own `stopped` flag, not "did the request
    /// succeed": it answers `false` for a task it will not stop (unknown,
    /// already terminal, or a stop already in flight). The visible result
    /// arrives on the normal channel either way — a successful stop is followed
    /// by an `async_task_state_update` (and, on codex, by the launching tool
    /// call finally settling `failed` with exit code -1) — so this is only what
    /// the caller needs to avoid claiming it stopped something it didn't.
    StopAsyncTask {
        task_id: String,
        reply: tokio::sync::oneshot::Sender<Result<bool, AcpError>>,
    },
    /// Cut the session back to just before a user message
    /// (`_session/rewind`, see `crate::acp::rewind`). Between turns only: the
    /// manager checks `turn_in_flight` first, and the mid-turn arm answers
    /// `TurnInProgress` rather than dropping the reply.
    Rewind {
        cursor_id: String,
        /// Put the files back, too: a native driver's alone (the manager
        /// refuses it where the session doesn't rewind files).
        restore_files: bool,
        reply: tokio::sync::oneshot::Sender<Result<crate::acp::rewind::RewindOutcome, AcpError>>,
    },
    Disconnect,
}

/// Represents a single active ACP agent connection.
pub struct AgentConnection {
    pub id: String,
    pub agent_type: AgentType,
    /// The account (`AgentInstanceId`, DESIGN §5) the agent process runs
    /// under; its kind is `agent_type`. Read through [`Self::instance`].
    pub(crate) instance: codeg_protocol::agent::AgentInstanceId,
    pub owner_window_label: String,
    pub cmd_tx: mpsc::Sender<ConnectionCommand>,
    /// Cancelled by every manager path that ends this connection, before it
    /// sends `Disconnect` on `cmd_tx`. Only the conversation loop reads that
    /// channel, and the loop starts once the session is established — so a
    /// connection let go during its handshake (Initialize, which may wait 60 s,
    /// then opening or restoring the session) would otherwise finish the
    /// handshake first, its agent process running for nobody all the while, as
    /// with the agent a draft switches away from mid-connect. The handshake
    /// cannot read `cmd_tx` itself: prompts sent before the session is up wait
    /// there for the loop.
    pub handshake: CancellationToken,
    /// 后端权威的会话状态。所有 `emit_with_state` 写入此状态并自增 seq。
    /// 使用 `Arc<RwLock<_>>` 让 spawn 出的连接 task 与外部 snapshot 读取共享。
    pub state: Arc<RwLock<SessionState>>,
    /// 出口侧的事件发射器；管理器层（如 `send_prompt_linked`）需要直接发射
    /// `ConversationLinked` 等带 SessionState 写入的事件。
    pub emitter: EventEmitter,
    /// Serializes prompt sends per connection. Held across the
    /// link-check + DB write + emit + cmd_tx.send sequence so two
    /// concurrent prompts (multiple browser tabs of the same conversation,
    /// chat-channel + UI overlap) can't interleave and produce duplicate
    /// conversation rows or a confused agent that received two prompts
    /// in the same turn.
    pub prompt_lock: Arc<tokio::sync::Mutex<()>>,

    /// Canonical fingerprint of the agent's effective config (env vars + model
    /// provider creds + native config file content) captured at spawn. The
    /// running process is locked to THIS config; comparing it against a freshly
    /// recomputed fingerprint after a settings save tells us whether the session
    /// has drifted onto stale config. Immutable for the connection's lifetime.
    pub config_fingerprint: String,
    /// The most recent fingerprint seen by `refresh_connection_staleness`.
    /// Tracks "did anything change since we last looked" so a second settings
    /// save re-emits `SessionConfigStale` (re-showing a dismissed banner) while a
    /// no-op save (identical values) stays silent. Starts equal to
    /// `config_fingerprint`.
    pub last_observed_fingerprint: String,
    /// OS process id of the spawned agent subprocess, published by the
    /// `acp::agent_process` `on_spawn` callback. `0` until the process has
    /// launched (or if the pid was never observed). Used only as a shutdown
    /// backstop: `disconnect_all` kills this pid's whole process tree
    /// synchronously after the graceful-disconnect grace window, so agents
    /// (and their own child processes, e.g. MCP servers) never leak as orphans
    /// when the host process exits before `ChildGuard::drop` can run on the
    /// connection driver thread.
    ///
    /// Reset to `0` by the paired `on_exit` callback the moment the process is
    /// *reaped* — the only moment its pid stops naming our child and becomes
    /// reassignable. That reset is what keeps the backstop from ever aiming at
    /// a pid the OS has since handed to an unrelated process. Notably it does
    /// NOT fire merely because the connection ended: `ChildGuard::drop` signals
    /// the tree without waiting, so the agent may still be alive and still
    /// needs the backstop.
    pub child_pid: Arc<std::sync::atomic::AtomicU32>,
}

impl AgentConnection {
    /// The connection's shell (`driver::shell`): its generation, why it
    /// closed, its command lanes and their parking. `None` once the
    /// connection's thread has ended.
    pub fn shell(&self) -> Option<Arc<ConnectionShell>> {
        crate::driver::shell::shell_of(&self.id)
    }

    /// The account the connection's agent runs under.
    pub fn instance(&self) -> &codeg_protocol::agent::AgentInstanceId {
        &self.instance
    }
}

/// What a connection is marked with from the moment it exists — before its
/// agent starts, so the codeg-mcp companion it is given already knows.
#[derive(Default)]
pub struct SpawnSeed {
    /// The root of a `codeg-cli` run.
    pub cli_root: Option<crate::cli_run::RootSeed>,
    /// The personal agent's own connection.
    pub personal_agent: bool,
    /// The extensions' part of this launch (`ext_launch`): why it is started,
    /// and what `session.open.before` decided. `Default`: none.
    pub launch: crate::acp::ext_launch::LaunchExtensions,
    /// The saved conversation this connection is opened for, and its folder,
    /// when the caller knows them (opening a conversation from history):
    /// `session.open.before` and the extensions' session events are told.
    /// Not a link: the row is still bound by the first prompt.
    pub conversation_id: Option<i32>,
    /// See `conversation_id`.
    pub folder_id: Option<i32>,
    /// Nobody watches this session (a delegated child, an options probe): it
    /// asks no trust question. Natively hosted connections only.
    pub unattended: bool,
    /// Opened for a conversation nobody has open to move into: there is no one
    /// yet to answer a trust question.
    pub moved_here: bool,
    /// Where the source leads now (`Session::route`). The manager's to set.
    pub route: Option<codeg_protocol::agent::LastRoute>,
    /// See `SessionState::from_elsewhere`. The manager's to set.
    pub from_elsewhere: bool,
    /// The driver that hosts the connection, whatever its kind; `None` asks
    /// the driver registry. Tests hand one in.
    pub driver: Option<Arc<dyn crate::driver::DriverFactory>>,
    /// The account the connection runs under; `None` is the default
    /// instance of the launch's kind. The manager sets it to the instance it
    /// was asked to spawn, which its launch was resolved for.
    pub instance: Option<codeg_protocol::agent::AgentInstanceId>,
    /// Where the connection says why it ended before its session opened. The
    /// manager keeps the other end.
    pub start_failure: crate::acp::session_state::StartFailure,
    /// Stands in for each process of an ACP agent.
    #[cfg(test)]
    pub(crate) scripted: Option<process::ScriptedAgent>,
}

/// Spawn an ACP agent process and run the connection loop in a background task.
///
/// On success, the newly created `AgentConnection` is inserted into
/// `connections` before this function returns. The background task
/// automatically removes the entry from `connections` once `run_connection`
/// exits (timeout, error, or clean disconnect), so the manager never
/// leaks stale entries after a connection tears down.
///
/// `resolved` is the instance's launch (`commands::acp::resolve_for_spawn`):
/// its kind is the agent launched, and the process gets its env
/// ([`acp_spawn_env`]).
#[allow(clippy::too_many_arguments)]
pub async fn spawn_agent_connection(
    connection_id: String,
    working_dir: Option<String>,
    session_id: Option<String>,
    resolved: codeg_protocol::agent::ResolvedLaunch,
    owner_window_label: String,
    emitter: EventEmitter,
    connections: Arc<tokio::sync::Mutex<HashMap<String, AgentConnection>>>,
    preferred_mode_id: Option<String>,
    preferred_config_values: BTreeMap<String, String>,
    delegation_injection: Option<DelegationInjection>,
    terminal_shell_config: TerminalShellRuntimeConfig,
    mut seed: SpawnSeed,
    selection: Option<Arc<crate::acp::selection::SelectionPersister>>,
    // The segment of its conversation the session is in
    // (`hosted::current_segment`), and where the conversation's history is
    // read from; `None` publishes only what is said from now on.
    segment: String,
    history: Option<Arc<dyn crate::driver::shell::HistorySource>>,
) -> Result<tokio::sync::oneshot::Receiver<()>, AcpError> {
    let agent_type = resolved.instance.kind();
    // The account the connection is marked with: the one its launch was
    // resolved for, which is the one the manager was asked to spawn.
    let instance = seed
        .instance
        .take()
        .unwrap_or_else(|| resolved.instance.clone());
    if instance != resolved.instance {
        return Err(AcpError::protocol(format!(
            "the launch was resolved for {}, not for {instance}",
            resolved.instance
        )));
    }
    let runtime_env = acp_spawn_env(&resolved);
    // Use the same cwd for launch settings, the subprocess and session/new.
    let launch_cwd = resolve_working_dir(working_dir.as_deref());
    // Create the authoritative session state up front. Subsequent emit_with_state
    // calls write through this state and increment its seq counter so the first
    // event the frontend sees has seq=1, not the placeholder 0 from Phase 0.
    // The receiver is returned to `spawn_agent`, which holds the per-session
    // dedup lock until this rx fires (or times out / aborts).
    let (mut initial_state, session_started_rx) = crate::driver::shell::seed_state(
        &connection_id,
        agent_type,
        working_dir.as_deref(),
        &owner_window_label,
        &mut seed,
    );
    initial_state.start_failure = std::mem::take(&mut seed.start_failure);
    // Shared cell that receives the agent process's OS pid the instant it
    // spawns, and 0 once it is gone. Stored on the `AgentConnection` so the
    // shutdown path can `kill_tree` the process tree synchronously. 0 = not
    // spawned yet / unknown.
    let child_pid = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let one_shot = crate::acp::one_shot::is_one_shot_owner(&owner_window_label);
    let unattended = hosted::trust_policy(&owner_window_label, &seed) == TrustPolicy::Unattended;
    let mut extensions = seed.launch;
    // Extension seam (§7.2): the relay credentials of the launch's MCP
    // servers live as long as the connection (released when dropped, also
    // when the thread fails to spawn): the agent may start those servers
    // again at any time.
    let launch_credentials = std::mem::take(&mut extensions.mcp_credentials);
    let extension_env = extensions.opened.env.clone();
    let recipe = Recipe {
        agent_type,
        cwd: launch_cwd,
        extensions,
        wants_prompt_suggestions: initial_state.wants_prompt_suggestions,
        child_pid: Arc::clone(&child_pid),
        stderr_tail: Arc::new(StderrTail::new()),
        #[cfg(test)]
        scripted: seed.scripted.take(),
    };
    // Recorded before the state is shared: the emit path and the preference
    // replay both read it, and both run after this point.
    recipe.note_launch(&resolved, session_id.as_deref(), &mut initial_state);

    let (cmd_tx, cmd_rx) = mpsc::channel::<ConnectionCommand>(32);
    // The connection's shell takes the other end: the loops take their
    // commands from it, and `AgentConnection::shell` reaches it for as long as
    // the connection's thread runs. The transcript is published through it
    // (`acp::mirror`), from the first event on.
    let shell = Arc::new(ConnectionShell::new(connection_id.clone(), cmd_rx));
    let history_at = HistoryAt {
        conversation_id: initial_state.known_conversation_id(),
        session: None,
    };
    let mirror = Mirror::new(
        shell.publisher(&emitter),
        resolved.clone(),
        segment.clone(),
        history,
    );
    initial_state.mirror = Some(Arc::clone(&mirror));

    let session_state = Arc::new(RwLock::new(initial_state));

    emit_with_state(
        &session_state,
        &emitter,
        AcpEvent::StatusChanged {
            status: ConnectionStatus::Connecting,
        },
    )
    .await;

    let process = recipe
        .start(&resolved, session_id.as_deref(), &session_state, &emitter)
        .await?;

    shell.register();
    // The diagnostics report shows it, also while the agent hangs.
    crate::drivers::error_output::share(&shell.event_sink(&emitter), &recipe.stderr_tail);
    // A conversation that was opened before: its transcript starts with what
    // is saved of it (`run_conversation_loop` waits for it).
    if session_id.is_some() || history_at.conversation_id.is_some() {
        let session = session_id.clone().map(|id| mirror.live_session(id));
        mirror.read_history(HistoryAt {
            session,
            ..history_at
        });
    }
    let handshake = CancellationToken::new();
    let conn_id = connection_id.clone();
    let cleanup_connections = connections.clone();
    let cleanup_connection_id = connection_id.clone();

    // Canonical config fingerprint of what this process is launching with.
    // Derived from the same `runtime_env` we hand the agent (minus per-launch
    // volatile keys) plus the agent's native config file content, so a later
    // settings save can be compared against it to detect a stale running session.
    let config_fingerprint = crate::commands::acp::fingerprint_config(agent_type, &runtime_env);

    let prompt_lock = Arc::new(tokio::sync::Mutex::new(()));
    let host = Arc::new(SessionHost {
        shell: Arc::clone(&shell),
        native: false,
        session: std::sync::Mutex::new(Session {
            launch: resolved.clone(),
            route: seed.route.take(),
            segment: segment.clone(),
            fingerprint: config_fingerprint.clone(),
            running: None,
        }),
        open: std::sync::Mutex::new(Arc::new(OpenSession::on(&instance))),
        extension_env,
        unattended,
        moving: Default::default(),
        state: Arc::clone(&session_state),
        emitter: emitter.clone(),
        prompt_lock: Arc::clone(&prompt_lock),
        ended: CancellationToken::new(),
    });
    let registration = Registration::acp(Arc::clone(&host));
    host.tell_source();
    let opens = Opens {
        session_id,
        mode_id: preferred_mode_id,
        config_values: preferred_config_values,
    };
    // A one-shot generation is over with its answer.
    if !one_shot {
        shell.serve_swaps(SessionSwap {
            launch: resolved,
            session: match &opens.session_id {
                Some(session_id) => SessionTarget::Resume {
                    session_id: session_id.clone(),
                    store: None,
                },
                None => SessionTarget::New,
            },
            segment,
            history: Vec::new(),
            initial_options: opens.options(),
            boundary: None,
        });
        crate::sources::stops::attach(&connection_id, shell.turns());
    }

    // Insert the entry BEFORE spawning the background task so that a
    // fast-failing `run_connection` can never remove it before it was
    // inserted (would otherwise leak the entry).
    connections.lock().await.insert(
        connection_id.clone(),
        AgentConnection {
            id: connection_id,
            agent_type,
            instance,
            owner_window_label,
            cmd_tx,
            handshake: handshake.clone(),
            state: session_state,
            emitter,
            prompt_lock,
            last_observed_fingerprint: config_fingerprint.clone(),
            config_fingerprint,
            child_pid,
        },
    );

    // Drive `run_connection` on a dedicated, large-stack thread
    // (`driver::shell::spawn_connection_thread`) rather than a Tokio worker
    // task: its debug poll frame is too big for a default ~2 MiB worker stack
    // and was aborting the process under `tauri dev`.
    let connection_rt = tokio::runtime::Handle::current();
    let mut thread = AgentThread {
        recipe,
        working_dir,
        host,
        mirror,
        handshake,
        terminal_shell_config,
        delegation: delegation_injection,
    };
    // RAII guard built OUTSIDE the thread body and moved in: on a normal exit
    // or panic unwind its Drop removes the manager map entry, AND if the thread
    // fails to spawn the dropped closure runs the same Drop — so the entry is
    // never leaked.
    let cleanup_guard = ConnectionCleanupGuard {
        connections: cleanup_connections,
        connection_id: cleanup_connection_id,
        runtime: connection_rt.clone(),
    };
    let connection_thread = crate::driver::shell::spawn_connection_thread(
        format!("acp-conn-{conn_id}"),
        connection_rt,
        cleanup_guard,
        move || async move {
            // After the teardown below, which still reads it.
            let _registration = registration;
            let result = thread.run(process, opens).await;
            thread.settle().await;
            shell
                .finish(
                    ConnectionEnd {
                        agent_type,
                        state: Arc::clone(&thread.host.state),
                        emitter: thread.host.emitter.clone(),
                        selection,
                        delegation: thread.delegation.take(),
                        launch_credentials,
                    },
                    result,
                )
                .await;
            // Before what waits for the conversation: a move may hold it until
            // the session it asked for is open, or is known never to be.
            shell.stop_serving();
            thread.host.connection_ended().await;
            // Connection loop ended; `block_on` returns and the cleanup guard
            // drops next, removing the manager map entry — same as on a
            // panic unwind.
        },
    );
    if let Err(e) = connection_thread {
        // Thread creation only fails on OS resource exhaustion. Dropping the
        // un-spawned closure already ran `cleanup_guard`'s Drop (removing the
        // map entry), so just surface the failure and let the caller abort.
        tracing::error!(target: "codeg_lib::acp::connection", "[ACP] failed to spawn connection driver thread: {e}");
        return Err(AcpError::SpawnFailed(format!(
            "connection driver thread: {e}"
        )));
    }

    Ok(session_started_rx)
}

/// The main ACP connection loop.
#[allow(clippy::too_many_arguments)]
#[tracing::instrument(target = "codeg_lib::acp::connection", 
    name = "connection",
    skip_all,
    fields(
        connection_id = %connection_id,
        agent_type = ?agent_type,
        working_dir = ?working_dir,
        session_id = ?session_id,
    )
)]
async fn run_connection(
    // The launched agent process; any transport to an agent in tests.
    agent: impl ConnectTo<Client>,
    connection_id: String,
    agent_type: AgentType,
    working_dir: Option<String>,
    session_id: Option<String>,
    // The connection's shell: its command lanes, generation and close cause.
    shell: &ConnectionShell,
    // `AgentConnection::handshake`: once cancelled, every wait on the agent
    // that establishes the session gives up.
    handshake: CancellationToken,
    emitter: EventEmitter,
    state: Arc<RwLock<SessionState>>,
    terminal_base_env: BTreeMap<String, String>,
    terminal_shell_config: TerminalShellRuntimeConfig,
    preferred_mode_id: Option<String>,
    preferred_config_values: BTreeMap<String, String>,
    delegation_injection: Option<DelegationInjection>,
    fs_policy: FsAccessPolicy,
    host_tools: HostToolsPolicy,
    // The environment the agent was launched with, for finding the config
    // file its MCP servers are read from (`load_mcp_servers_for_agent_with_env`).
    mcp_env: crate::parsers::AgentEnv,
    // Connection-scoped agent stderr buffer, shared with the `with_debug`
    // callback installed by `build_agent`. Read only when a turn ends without
    // agent output, to attach evidence to the synthesized error.
    stderr_tail: Arc<StderrTail>,
    // The extensions' part of this launch (`ext_launch`); neutral when they
    // had none.
    launch: &crate::acp::ext_launch::LaunchExtensions,
) -> Result<(), AcpError> {
    // The agent's ACP dialect (`acp::dialect`): its hooks run at the sites
    // below next to the agent branches they replace.
    let dialect = crate::acp::dialect::dialect_for(agent_type);
    let pending_perms: PendingPermissions =
        Arc::new(tokio::sync::Mutex::new(PermissionQueue::default()));
    // `terminal_base_env` already filtered to just the credential helper
    // keys upstream — see `spawn_agent_connection` for the rationale and
    // why we don't forward the full agent runtime_env here.
    let cwd = resolve_working_dir(working_dir.as_deref());
    // Default terminals to the session working directory so an agent that calls
    // `terminal/create` without a `cwd` (e.g. CodeBuddy) runs in the folder the
    // conversation runs in rather than codeg's own process cwd.
    // An agent that runs `pnpm dev` through `terminal/create` has started a
    // local server the same way a person in the terminal panel has, and that
    // output is the only place its address appears. A connection with no real
    // window behind it (`work_task`, the delegation probe) still watches; the
    // event it emits names that window and no workspace answers to it.
    //
    // Extension seam (§7.5, D68): the same read takes this connection's
    // host-tool queue (kept in the session state, where the conversation
    // loop's cancel paths reach it) — no lock of its own.
    let (owner_window_label, host_tool_queue) = {
        let s = state.read().await;
        (s.owner_window_label.clone(), s.ext_host_tools.clone())
    };
    let terminal_runtime = Arc::new(
        TerminalRuntime::with_base_env(terminal_base_env)
            .with_default_cwd(Some(cwd.clone()))
            .with_default_shell_config(terminal_shell_config)
            .with_service_watch(Some(crate::browser::services::ServiceWatch::new(
                emitter.clone(),
                owner_window_label,
                codeg_protocol::browser::types::ServiceSource::Agent,
            ))),
    );
    let cwd_string = cwd.to_string_lossy().to_string();
    // The connection's security posture in one place, so what a live session
    // actually enforces is readable from the log rather than inferred.
    tracing::info!(target: "codeg_lib::acp::connection", 
        "[ACP] fs policy {} | host tools {}",
        fs_policy.describe(),
        host_tools.describe()
    );
    // `strict` reads as a containment boundary and is not one while codeg also
    // advertises `terminal`: an agent refused a read just `cat`s the file
    // through the shell codeg runs for it (empirically what grok does). Say so
    // rather than letting the knob's name do the promising.
    if fs_policy.confines_reads() && host_tools.hosts_channels() {
        tracing::warn!(target: "codeg_lib::acp::connection", 
            "[ACP] {FS_POLICY_ENV} confines the fs channel but codeg still advertises \
             `terminal`, so an agent reaches the same paths through a shell — this is \
             not a containment boundary. Set {HOST_TOOLS_ENV}=agent to hand file access \
             and commands back to the agent, where its own sandbox applies."
        );
    }
    let file_system_runtime = Arc::new(FileSystemRuntime::with_policy(fs_policy));
    let conn_id = connection_id.clone();
    let emitter_clone = emitter.clone();
    let perms = pending_perms.clone();
    let state_outer = Arc::clone(&state);

    // Shared question access + feature toggle (both live on the delegation
    // injection) for the agents that ask NATIVELY, over a blocking request of
    // their own rather than the codeg-mcp tool: grok's `_x.ai/ask_user_question`
    // ext request (verified against 0.2.101) and pi's extension-UI `select`,
    // which pi-acp folds into `session/request_permission`. Both handlers
    // register the questions through the SAME interactive-card pipeline and
    // answer the blocked request once the user submits. `None` when the
    // companion isn't injected — the handlers then leave the agent on its
    // pre-bridge rendering.
    let native_ask_access = delegation_injection
        .as_ref()
        .map(|inj| (Arc::clone(&inj.questions), inj.ask.clone()));
    let grok_ask_conn_id = connection_id.clone();
    // Grok `exit_plan_mode` bridge access — always wired in production (native
    // plan mode, no feature flag). `None` only on the test paths that spin up
    // `run_connection` without a delegation stack; the handler then replies
    // disconnect and grok keeps plan mode active.
    let grok_plan_access = delegation_injection
        .as_ref()
        .map(|inj| Arc::clone(&inj.plan_approvals));
    let grok_plan_conn_id = connection_id.clone();
    // The ext handler emits the answered in-stream card (`AskQuestionResultCard`)
    // itself once the user submits — grok never emits a completed tool result into
    // the ACP stream — so it needs this connection's session state + emitter.
    let grok_ask_state = Arc::clone(&state);
    let grok_ask_emitter = emitter.clone();

    // For after the connection ends; the closure below takes the originals.
    let terminals = Arc::clone(&terminal_runtime);
    let handshake_token = handshake.clone();
    let ended = Client
        .builder()
        .name("codeg")
        // First in the chain on purpose: it has to claim a null-`sessionId`
        // message before the runtime can park it for retry. See the type docs.
        .with_handler(ClaimNullSessionIds)
        // The dialect's connection-level frames and self-answered requests,
        // ahead of the agent-specific handlers below. See the type docs.
        .with_handler(DialectConnectionFrames {
            dialect,
            state: Arc::clone(&state),
            emitter: emitter.clone(),
        })
        .on_receive_request(
            {
                let emitter_inner = emitter_clone.clone();
                let perms = perms.clone();
                let perm_cwd = cwd_string.clone();
                let state_inner = Arc::clone(&state);
                // pi routes its `ctx.ui.select` questions through this channel;
                // diverting them needs the shared question access (and the ask
                // feature toggle).
                let perm_ask_access = native_ask_access.clone();
                let perm_conn_id = connection_id.clone();
                async move |req: RequestPermissionRequest,
                            responder: Responder<RequestPermissionResponse>,
                            cx: ConnectionTo<Agent>| {
                    // An approval gating codeg's OWN ask tool is a dialog asking
                    // permission to show a dialog; allow it so the user sees only
                    // the interactive question card (see
                    // `codeg_ask_auto_allow_option`).
                    let responder =
                        match try_auto_allow_codeg_ask(&perm_ask_access, &req, responder).await {
                            Ok(()) => return Ok(()),
                            Err(responder) => responder,
                        };
                    // Handing a CLI run its result needs no one's permission
                    // (see `try_auto_allow_codeg_submit`).
                    let responder =
                        match try_auto_allow_codeg_submit(&state_inner, &req, responder).await {
                            Ok(()) => return Ok(()),
                            Err(responder) => responder,
                        };
                    // Reading codeg's own records changes nothing (see
                    // `CODEG_READ_ONLY_TOOLS`).
                    let responder =
                        match try_auto_allow_codeg_read(&state_inner, agent_type, &req, responder)
                            .await
                        {
                            Ok(()) => return Ok(()),
                            Err(responder) => responder,
                        };
                    // pi asks the user a question THROUGH this channel (see
                    // `try_bridge_pi_select_ask`); route it to the interactive
                    // question card instead of an approval card. Every reject
                    // path hands the responder back, so the request continues
                    // down the normal permission path untouched.
                    let responder = match try_bridge_pi_select_ask(
                        &perm_ask_access,
                        &perm_conn_id,
                        &state_inner,
                        &emitter_inner,
                        &perms,
                        &req,
                        responder,
                    )
                    .await
                    {
                        Ok(()) => return Ok(()),
                        Err(responder) => responder,
                    };
                    // Antigravity / Gemini asks the user a question through native
                    // `ask_question` / `default_api:ask_question` (#1024). Route it
                    // to the interactive question card instead of an approval card.
                    let responder = match try_bridge_antigravity_ask(
                        &perm_ask_access,
                        &perm_conn_id,
                        &state_inner,
                        &emitter_inner,
                        &perms,
                        &req,
                        responder,
                    )
                    .await
                    {
                        Ok(()) => return Ok(()),
                        Err(responder) => responder,
                    };
                    handle_permission_request(
                        &cx,
                        &state_inner,
                        &emitter_inner,
                        &perms,
                        &perm_cwd,
                        agent_type,
                        req,
                        responder,
                    )
                    .await;
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let runtime = file_system_runtime.clone();
                async move |req: ReadTextFileRequest,
                            responder: Responder<ReadTextFileResponse>,
                            _cx: ConnectionTo<Agent>| {
                    if !host_tools.hosts_channels() {
                        return refuse_unadvertised_channel(responder, "fs/read_text_file");
                    }
                    respond_file_system_request(responder, runtime.read_text_file(req).await)?;
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let runtime = file_system_runtime.clone();
                let host_tool_state = Arc::clone(&state);
                let host_tool_queue = host_tool_queue.clone();
                let host_tool_emitter = emitter_clone.clone();
                async move |req: WriteTextFileRequest,
                            responder: Responder<WriteTextFileResponse>,
                            cx: ConnectionTo<Agent>| {
                    if !host_tools.hosts_channels() {
                        return refuse_unadvertised_channel(responder, "fs/write_text_file");
                    }
                    // Extension seam (§7.5): with a `hostTool.before` hook
                    // active, the write is answered from a connection task,
                    // after the chain; never awaited on this dispatch loop.
                    if crate::acp::ext_host_tool::dispatches_host_tool(&host_tool_queue) {
                        return crate::acp::ext_host_tool::dispatch_write(
                            &cx,
                            &host_tool_queue,
                            &host_tool_state,
                            &host_tool_emitter,
                            agent_type,
                            runtime.clone(),
                            req,
                            responder,
                        );
                    }
                    respond_file_system_request(
                        responder,
                        runtime.write_text_file(req, None).await,
                    )?;
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let runtime = terminal_runtime.clone();
                let host_tool_state = Arc::clone(&state);
                let host_tool_queue = host_tool_queue.clone();
                let host_tool_emitter = emitter_clone.clone();
                async move |req: CreateTerminalRequest,
                            responder: Responder<CreateTerminalResponse>,
                            cx: ConnectionTo<Agent>| {
                    if !host_tools.hosts_channels() {
                        return refuse_unadvertised_channel(responder, "terminal/create");
                    }
                    // Extension seam (§7.5): as for `fs/write_text_file`.
                    if crate::acp::ext_host_tool::dispatches_host_tool(&host_tool_queue) {
                        return crate::acp::ext_host_tool::dispatch_terminal(
                            &cx,
                            &host_tool_queue,
                            &host_tool_state,
                            &host_tool_emitter,
                            agent_type,
                            runtime.clone(),
                            req,
                            responder,
                        );
                    }
                    respond_terminal_request(responder, runtime.create_terminal(req).await)?;
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let runtime = terminal_runtime.clone();
                async move |req: TerminalOutputRequest,
                            responder: Responder<TerminalOutputResponse>,
                            _cx: ConnectionTo<Agent>| {
                    if !host_tools.hosts_channels() {
                        return refuse_unadvertised_channel(responder, "terminal/output");
                    }
                    respond_terminal_request(responder, runtime.terminal_output(req).await)?;
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let runtime = terminal_runtime.clone();
                async move |req: WaitForTerminalExitRequest,
                            responder: Responder<WaitForTerminalExitResponse>,
                            cx: ConnectionTo<Agent>| {
                    if !host_tools.hosts_channels() {
                        // Refuse INLINE, before the spawn below: there is no
                        // terminal to wait on, so answering immediately is
                        // correct and keeps the refusal off the spawn path.
                        return refuse_unadvertised_channel(responder, "terminal/wait_for_exit");
                    }
                    // `terminal/wait_for_exit` blocks until the command exits,
                    // and the ACP runtime awaits request handlers INSIDE its single
                    // dispatch loop ("the loop awaits the handler to completion
                    // before processing the next message"). Answering inline
                    // therefore freezes the ENTIRE connection for a command
                    // that never exits — an agent that backgrounds a dev server
                    // and then monitors it (grok does exactly this) would stall
                    // the turn forever, with every later session/update stuck
                    // unprocessed in the transport queue.
                    //
                    // Answer from a spawned task instead — the runtime's own sanctioned
                    // escape hatch. `cx.spawn` rather than `tokio::spawn` so the
                    // wait is connection-scoped and torn down with it.
                    let runtime = runtime.clone();
                    cx.spawn(async move {
                        let result = runtime.wait_for_terminal_exit(req).await;
                        if let Err(err) = respond_terminal_request(responder, result) {
                            // Propagating this would tear down the whole
                            // connection, and a failed send only means the peer
                            // is already gone.
                            tracing::warn!(target: "codeg_lib::acp::connection", 
                                "[ACP] failed to answer terminal/wait_for_exit: {err}"
                            );
                        }
                        Ok(())
                    })?;
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let runtime = terminal_runtime.clone();
                async move |req: KillTerminalRequest,
                            responder: Responder<KillTerminalResponse>,
                            _cx: ConnectionTo<Agent>| {
                    if !host_tools.hosts_channels() {
                        return refuse_unadvertised_channel(responder, "terminal/kill");
                    }
                    respond_terminal_request(responder, runtime.kill_terminal(req).await)?;
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let runtime = terminal_runtime.clone();
                async move |req: ReleaseTerminalRequest,
                            responder: Responder<ReleaseTerminalResponse>,
                            _cx: ConnectionTo<Agent>| {
                    if !host_tools.hosts_channels() {
                        return refuse_unadvertised_channel(responder, "terminal/release");
                    }
                    respond_terminal_request(responder, runtime.release_terminal(req).await)?;
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let access = native_ask_access.clone();
                let conn_id = grok_ask_conn_id.clone();
                let card_state = Arc::clone(&grok_ask_state);
                let card_emitter = grok_ask_emitter.clone();
                async move |req: GrokAskUserQuestionRequest,
                            responder: Responder<serde_json::Value>,
                            _cx: ConnectionTo<Agent>| {
                    handle_grok_ask_user_question(
                        &access,
                        &conn_id,
                        &card_state,
                        &card_emitter,
                        req,
                        responder,
                    )
                    .await;
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let access = grok_plan_access.clone();
                let conn_id = grok_plan_conn_id.clone();
                async move |req: GrokExitPlanModeRequest,
                            responder: Responder<serde_json::Value>,
                            _cx: ConnectionTo<Agent>| {
                    handle_grok_exit_plan_mode(&access, &conn_id, req, responder).await;
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                // Codex `elicitation/create`: question-style requests (Plan
                // mode `request_user_input`, generic MCP forms) bridge into
                // the same ask card as the codeg-mcp ask tool (reusing the ask
                // access + kill switch); approval-style requests (MCP
                // tool-call approvals, message-only confirms) route through
                // the permission card via `pending_perms`.
                let access = native_ask_access.clone();
                let conn_id = grok_ask_conn_id.clone();
                let perms = perms.clone();
                let state_inner = Arc::clone(&state);
                let emitter_inner = emitter_clone.clone();
                async move |req: CodexElicitationRequest,
                            responder: Responder<serde_json::Value>,
                            cx: ConnectionTo<Agent>| {
                    handle_elicitation_request(
                        &cx,
                        &access,
                        &perms,
                        &state_inner,
                        &emitter_inner,
                        &conn_id,
                        req,
                        responder,
                    )
                    .await;
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let access = native_ask_access.clone();
                let conn_id = grok_ask_conn_id.clone();
                let card_state = Arc::clone(&grok_ask_state);
                let card_emitter = grok_ask_emitter.clone();
                async move |req: CursorAskQuestionRequest,
                            responder: Responder<serde_json::Value>,
                            _cx: ConnectionTo<Agent>| {
                    handle_cursor_ask_question(
                        &access,
                        &conn_id,
                        &card_state,
                        &card_emitter,
                        req,
                        responder,
                    )
                    .await;
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        .on_receive_request(
            {
                let access = grok_plan_access.clone();
                let conn_id = grok_plan_conn_id.clone();
                async move |req: CursorCreatePlanRequest,
                            responder: Responder<serde_json::Value>,
                            _cx: ConnectionTo<Agent>| {
                    handle_cursor_create_plan(&access, &conn_id, req, responder).await;
                    Ok(())
                }
            },
            on_receive_request!(),
        )
        // Cursor's extension requests that need no user, answered on every
        // connection: they are keyed on the wire method, and an extension
        // agent running `cursor-agent acp` sends them too. See the type docs.
        .with_handler(CursorExtensionRequests)
        .on_receive_notification(
            async move |notif: AuthStatusUpdateNotification, _cx: ConnectionTo<Agent>| {
                handle_auth_status_update(agent_type, notif);
                Ok(())
            },
            on_receive_notification!(),
        )
        .on_receive_notification(
            {
                let state_inner = Arc::clone(&state);
                async move |notif: AuthStatusNotification, _cx: ConnectionTo<Agent>| {
                    handle_standard_auth_update(agent_type, &state_inner, notif).await;
                    Ok(())
                }
            },
            on_receive_notification!(),
        )
        .on_receive_notification(
            {
                // The account's quota snapshot, connection-level like the
                // auth status (no `sessionId`). See `QuotaStatusUpdateNotification`.
                let state_inner = Arc::clone(&state);
                let emitter_inner = emitter_clone.clone();
                async move |notif: QuotaStatusUpdateNotification, _cx: ConnectionTo<Agent>| {
                    handle_quota_status_update(&state_inner, &emitter_inner, notif).await;
                    Ok(())
                }
            },
            on_receive_notification!(),
        )
        .connect_with(agent, async move |cx| -> Result<(), agent_client_protocol::Error> {
            let state = state_outer;
            let agent_name_for_log = registry::get_agent_meta(agent_type).name;

            let init_request = build_initialize_request(agent_type, host_tools);
            // Bound the Initialize handshake so an outdated / incompatible
            // cached binary that never responds can't leave the frontend
            // stuck on "Connecting...". A healthy agent answers in <1s; we
            // give 60s headroom for cold process startup on slow machines.
            //
            // We cannot carry a structured error code through the ACP Error
            // type, so we tag the timeout with `INIT_TIMEOUT_SENTINEL` and
            // convert it back to `AcpError::InitializeTimeout` in the
            // outer `.map_err(...)` below. The outer layer attaches a
            // stable `code` to the frontend event so it can be localized.
            tracing::info!(target: "codeg_lib::acp::connection", 
                "[ACP][{agent_name_for_log}] Sending Initialize (protocol={}, timeout=60s)",
                ProtocolVersion::V1
            );
            let init_started = std::time::Instant::now();
            let composes = state.read().await.wants_prompt_suggestions;
            let (init_resp, standard_capabilities) = match unless_cancelled(
                &handshake,
                tokio::time::timeout(
                    std::time::Duration::from_secs(60),
                    send_initialize(&cx, &init_request, composes),
                ),
            )
            .await?
            {
                Ok(Ok(resp)) => {
                    tracing::info!(target: "codeg_lib::acp::connection", 
                        "[ACP][{agent_name_for_log}] Initialize responded in {:?}",
                        init_started.elapsed()
                    );
                    resp
                }
                Ok(Err(e)) => {
                    tracing::error!(target: "codeg_lib::acp::connection", 
                        "[ACP][{agent_name_for_log}] Initialize failed in {:?}: {e}",
                        init_started.elapsed()
                    );
                    // An agent that dies on launch fails the handshake with the
                    // runtime's bare EOF error; its exit report says why.
                    if lost_the_connection(&e) {
                        return Err(defer_to_connection_report(e).await);
                    }
                    return Err(e);
                }
                Err(_) => {
                    tracing::error!(target: "codeg_lib::acp::connection", 
                        "[ACP][{agent_name_for_log}] Initialize TIMED OUT after {:?} \
                         — the agent never answered the handshake. Check the \
                         [stderr] lines above for agent-side errors. For a full \
                         JSON-RPC trace, re-launch with CODEG_ACP_DEBUG=1.",
                        init_started.elapsed()
                    );
                    return Err(agent_client_protocol::util::internal_error(INIT_TIMEOUT_SENTINEL));
                }
            };
            emit_prompt_capabilities(
                &state,
                &emitter_clone,
                &init_resp.agent_capabilities.prompt_capabilities,
                agent_type,
            )
            .await;
            // What `initialize` said, as the dialect's handshake hooks read it.
            let init_info = crate::acp::dialect::InitInfo {
                agent: agent_type,
                agent_name: init_resp.agent_info.as_ref().map(|info| info.name.as_str()),
                agent_version: init_resp.agent_info.as_ref().map(|info| info.version.as_str()),
                meta: init_resp.meta.as_ref(),
                capabilities_meta: init_resp.agent_capabilities.meta.as_ref(),
            };
            // Selector facts of the dialect, read where a session is
            // established below; each `|| agent_type == …` is the agent's own
            // check until it moves.
            let reads_session_meta = dialect
                .selector_flag(crate::acp::dialect::SelectorFlag::ReadsSessionMeta);
            let announces_gated_mode = dialect
                .selector_flag(crate::acp::dialect::SelectorFlag::AnnouncesGatedMode);
            let on_provider = state.read().await.launch_provider.is_some();

            // The sign-in the agent's dialect runs before any session is opened.
            // The state's read guard is released before the sign-in is awaited.
            let advertised_auth: Vec<&str> = init_resp
                .auth_methods
                .iter()
                .map(|method| &*method.id().0)
                .collect();
            let dialect_auth = dialect.handshake_auth(&*state.read().await, &advertised_auth);
            if let Some(auth) = dialect_auth {
                sign_in_for_dialect(&cx, &handshake, agent_type, auth).await?;
            }
            // After the sign-in, so the status asked for is the one it left.
            state.write().await.standard.capabilities = standard_capabilities;
            request_statuses(&cx, agent_type, &state, &emitter_clone).await;
            serve_titles(&cx, agent_type, &state).await;

            let supports_fork = dialect
                .session_capability(crate::acp::dialect::SessionCapability::Fork, &init_info)
                .unwrap_or_else(|| {
                    init_resp
                        .agent_capabilities
                        .session_capabilities
                        .fork
                        .is_some()
                });
            let supports_resume = init_resp
                .agent_capabilities
                .session_capabilities
                .resume
                .is_some();
            let supports_close = init_resp
                .agent_capabilities
                .session_capabilities
                .close
                .is_some();
            // Whether extension instructions can go as `systemPrompt` on the
            // session requests (extensions plan §7.2, deltas D69); the
            // protocol allows sending it only when advertised.
            let supports_system_prompt = init_resp
                .agent_capabilities
                .session_capabilities
                .system_prompt
                .is_some();
            // Echoed back only to a client that declared it (see
            // `build_client_capabilities`), so it is the version gate too.
            let supports_rewind = dialect
                .session_capability(crate::acp::dialect::SessionCapability::Rewind, &init_info)
                .unwrap_or(false);
            tracing::info!(target: "codeg_lib::acp::connection", 
                "[ACP] Agent capabilities: load_session={}, fork={}, resume={}, close={}, rewind={}",
                init_resp.agent_capabilities.load_session,
                supports_fork,
                supports_resume,
                supports_close,
                supports_rewind
            );

            let steers = dialect
                .session_capability(crate::acp::dialect::SessionCapability::Steer, &init_info)
                .unwrap_or_else(|| {
                    synthesize_native_steering(
                        agent_type,
                        init_resp.meta.as_ref(),
                        init_resp.agent_info.as_ref(),
                    )
                });
            let native_steering = if steers {
                Some(NativeSteering::SessionSteering)
            } else {
                dialect
                    .mid_turn_adapter(&init_info)
                    .or_else(|| {
                        mid_turn_prompts::adapter(
                            init_resp.agent_capabilities.meta.as_ref(),
                            init_resp.agent_info.as_ref(),
                        )
                    })
                    .map(NativeSteering::MidTurnPrompt)
            };
            let antigravity_interactions = dialect.handshake_flag(
                crate::acp::dialect::HandshakeFlag::BridgesInteractionQuestions,
                agent_type,
                Some(&init_info),
            ) || speaks_antigravity_interactions(agent_type, init_resp.agent_info.as_ref());
            let antigravity_skip_cancels_turn = antigravity_interactions
                && (dialect.handshake_flag(
                    crate::acp::dialect::HandshakeFlag::SkipCancelsTurn,
                    agent_type,
                    Some(&init_info),
                ) || antigravity_skip_cancels_turn(init_resp.agent_info.as_ref()));
            tracing::info!(target: "codeg_lib::acp::connection", 
                "[ACP][{}] steering: agent={:?}, agent_version={:?}, native={:?}",
                agent_type,
                init_resp.agent_info.as_ref().map(|i| i.name.as_str()),
                init_resp.agent_info.as_ref().map(|i| i.version.as_str()),
                native_steering
            );

            // Goal channel selection, pinned for the whole connection: an
            // adapter advertising the provider-neutral goal extension
            // (`_meta.goal`, claude-agent-acp 0.66+/codex-acp 1.2+) publishes
            // goal snapshots ONLY there — and codex dropped the legacy
            // `_meta.codex.goal` key in the same release, so honoring the
            // advertisement is what keeps GoalCard alive across the bump (see
            // `session_info_goal_value`).
            let neutral_goal_channel = init_advertises_goal(init_resp.meta.as_ref());
            if neutral_goal_channel {
                tracing::info!(target: "codeg_lib::acp::connection", "[ACP][{}] goal channel: provider-neutral (_meta.goal)", agent_type);
            }
            // Advertised goal-control surface (method + action vocabulary);
            // None keeps the legacy codex method and resolves the vocabulary to
            // the legacy pair — see the SessionState field docs.
            let goal_control = goal_advertised_control(init_resp.meta.as_ref());

            // Whether this agent accepts MCP server entries over the ACP wire
            // (`session/new`'s `mcpServers`). Almost all do; OpenClaw rejects
            // any server entry and fails session creation, so it must receive
            // NONE — neither user-configured servers nor the built-in codeg-mcp
            // companion. A custom agent carries the same flag as a stored
            // declaration the user flips in settings, for the same reason:
            // codeg cannot know whether an arbitrary ACP agent tolerates the
            // field, and one that doesn't fails to connect at all until it is
            // turned off. (The `mcpServers` key itself is always serialized as
            // `[]` by the ACP schema and OpenClaw tolerates the empty list; the
            // gate only guarantees the list stays empty for it.) This is the
            // single chokepoint feeding session/new, session/load, and the
            // load→new fallback, so gating here keeps server entries off the
            // wire on every path. See `AcpAgentMeta::supports_mcp`.
            let agent_supports_mcp = registry::get_agent_meta(agent_type).supports_mcp;
            // A one-shot generation (`acp::one_shot`) is offered no MCP server
            // at all, neither the user's nor codeg-mcp: it is meant to answer
            // without tools, and every server is one more process to start
            // before it can.
            let one_shot =
                crate::acp::one_shot::is_one_shot_owner(&state.read().await.owner_window_label);
            let offer_mcp = agent_supports_mcp && !one_shot;

            // Load MCP servers configured for this agent and filter by the
            // capabilities the agent just declared. Stdio is mandatory per
            // ACP spec; HTTP/SSE are gated on `mcp_capabilities.{http,sse}`.
            let mut mcp_servers: Vec<McpServer> = if offer_mcp {
                let mcp_caps = &init_resp.agent_capabilities.mcp_capabilities;
                // What this agent just declared, kept for the MCP page: it
                // marks the HTTP and SSE servers a session would leave out.
                crate::commands::mcp_engine::session::record_declared_capabilities(
                    agent_type,
                    mcp_caps.http,
                    mcp_caps.sse,
                );
                let mut servers = load_mcp_servers_for_agent_with_env(agent_type, &mcp_env);
                // Extension seam (§7.2): the launch's extension MCP servers join
                // the user's BEFORE the transport filter below, inside the same
                // gates codeg-mcp's injection passes (one-shot and
                // `supports_mcp` above, Cline's wire delivery here).
                if agent_delivers_wire_mcp(agent_type) {
                    crate::acp::ext_launch::merge_mcp_servers(&mut servers, launch);
                }
                servers
                    .into_iter()
                    .filter(|s| match s {
                        McpServer::Stdio(_) => true,
                        McpServer::Http(server) => {
                            if mcp_caps.http {
                                true
                            } else {
                                tracing::warn!(target: "codeg_lib::acp::connection", 
                                    "[ACP][{}] skip HTTP MCP server '{}': agent does not advertise mcpCapabilities.http",
                                    agent_type, server.name
                                );
                                false
                            }
                        }
                        McpServer::Sse(server) => {
                            if mcp_caps.sse {
                                true
                            } else {
                                tracing::warn!(target: "codeg_lib::acp::connection", 
                                    "[ACP][{}] skip SSE MCP server '{}': agent does not advertise mcpCapabilities.sse",
                                    agent_type, server.name
                                );
                                false
                            }
                        }
                        _ => false,
                    })
                    .collect()
            } else {
                if !one_shot {
                    tracing::info!(target: "codeg_lib::acp::connection", 
                        "[ACP][{}] supports_mcp=false: skipping all MCP wire forwarding (user servers + codeg-mcp companion)",
                        agent_type
                    );
                }
                Vec::new()
            };

            // Inject the built-in `codeg-mcp` MCP server. Stdio is
            // unconditionally supported by the ACP wire — no `mcp_caps`
            // filter needed. The returned token is stashed on the session
            // state so connection teardown can revoke it. Skipped entirely
            // for agents that don't accept MCP over the wire (above).
            let delegate_injection = if offer_mcp && agent_delivers_wire_mcp(agent_type) {
                if let Some(inj) = delegation_injection.as_ref() {
                    // Task-engine launches (owner label "work_task") carry the
                    // task_progress / task_complete tool group; the root of a
                    // `codeg-cli` run given `--output-schema`, submit_result.
                    let groups = {
                        let s = state.read().await;
                        LaunchGroups {
                            tasks: s.owner_window_label == "work_task",
                            result: s.cli_output_schema.is_some(),
                            personal_agent: s.personal_agent,
                            extension_tools: launch
                                .offers_extension_tools()
                                .then_some(agent_type),
                        }
                    };
                    inject_codeg_mcp(
                        &mut mcp_servers,
                        inj,
                        &conn_id,
                        &cwd,
                        groups,
                        host_tools,
                    )
                    .await
                } else {
                    None
                }
            } else {
                None
            };
            if dialect.handshake_flag(
                crate::acp::dialect::HandshakeFlag::EagerCodegMcp,
                agent_type,
                Some(&init_info),
            ) {
                keep_antigravity_codeg_mcp_eager(&mut mcp_servers);
            }
            {
                let mut s = state.write().await;
                // Native steering is independent of the MCP companion — set it
                // even when no codeg-mcp is injected (it's exactly the channel
                // that needs no tool; OpenClaw-style `supports_mcp: false`
                // agents could ship it someday).
                s.native_steering = native_steering;
                s.agent_info = init_resp
                    .agent_info
                    .as_ref()
                    .map(|info| (info.name.clone(), info.version.clone()));
                s.antigravity_interactions = antigravity_interactions;
                s.antigravity_skip_cancels_turn = antigravity_skip_cancels_turn;
                if !(dialect.handshake_flag(
                    crate::acp::dialect::HandshakeFlag::KeepsTaskStore,
                    agent_type,
                    Some(&init_info),
                ) || native_antigravity_task_store(init_resp.agent_info.as_ref()))
                {
                    s.antigravity_sessions_dir = None;
                }
                s.neutral_goal_channel = neutral_goal_channel;
                s.ext_system_prompt_supported = supports_system_prompt;
                // The vocabulary is decided HERE for every adapter, advertising
                // or not — this assignment is what flips it from "unknown" to
                // known, and a client reading the snapshot before it lands must
                // see `None` rather than a legacy pair it would latch (a claude
                // session offering a Pause the adapter rejects).
                let (goal_method, goal_actions) = resolve_goal_control(goal_control);
                if let Some(method) = goal_method {
                    s.goal_control_method = method;
                }
                // An agent that reports its goal but takes no control request
                // (OpenCode 2.4.6+, whose pause and clear are its own `/goal
                // pause` / `/goal clear`) offers no controls on its cards
                // rather than the legacy codex pair.
                let no_goal_controls = dialect.handshake_flag(
                    crate::acp::dialect::HandshakeFlag::NoGoalControls,
                    agent_type,
                    Some(&init_info),
                );
                s.goal_actions = Some(if no_goal_controls {
                    Vec::new()
                } else {
                    goal_actions
                });
                if let Some(ref injected) = delegate_injection {
                    s.delegation_token = Some(injected.token.clone());
                    s.delegation_enabled = injected.delegation_enabled;
                    // The agent's actual feedback capability for this session
                    // — the authoritative gate for submit + UI, fixed at
                    // launch.
                    s.feedback_tool_available = injected.feedback_available;
                    s.result_tool_available = injected.result_enabled;
                } else {
                    // Keep a reused/test state fail-closed if companion
                    // injection was skipped; no stale token or delegation
                    // capability may survive.
                    s.delegation_token = None;
                    s.delegation_enabled = false;
                    s.feedback_tool_available = false;
                    s.result_tool_available = false;
                }
            }
            // Extension seam (§7.2, D69): the launch's notices go to the
            // session, and its instructions either ride every session request
            // below as `systemPrompt` (one value, the same in each — a Claude
            // connection's requests must agree) or wait for the first prompt
            // as frames. Nothing awaited while the launch had no extension
            // part.
            let ext_system_prompt = if launch.needs_delivery() {
                crate::acp::ext_launch::deliver_instructions(
                    &state,
                    &emitter_clone,
                    launch,
                    supports_system_prompt,
                )
                .await
            } else {
                None
            };

            // Emit fork support capability
            emit_with_state(
                &state,
                &emitter_clone,
                AcpEvent::ForkSupported {
                    supported: supports_fork,
                },
            )
            .await;
            emit_with_state(
                &state,
                &emitter_clone,
                AcpEvent::RewindSupported {
                    supported: supports_rewind,
                    files: false,
                },
            )
            .await;

            // A session that takes another's place: whoever moves the
            // conversation decides what becomes of it when it doesn't open.
            let swapped_in = shell.opens_swap();
            // Emit connected status early so the frontend can show cached
            // selectors and enable sending while the session initialises.
            // Prompts sent before run_conversation_loop are buffered in
            // the shell's command queue and processed as soon as the loop starts.
            // One swapped in finds the connection as it was, its turn running
            // or not.
            if !swapped_in {
                emit_with_state(
                    &state,
                    &emitter_clone,
                    AcpEvent::StatusChanged {
                        status: ConnectionStatus::Connected,
                    },
                )
                .await;
            }

            // One startup-retry budget for the whole resume → load → new
            // chain below (see `retry_session_establishment`).
            let startup_deadline =
                tokio::time::Instant::now() + HANDSHAKE_STARTUP_RETRY_BUDGET;

            // An option probe asks `session/options` and needs no session.
            if session_id.is_none()
                && show_options_without_a_session(
                    &cx,
                    &handshake,
                    agent_type,
                    &state,
                    &emitter_clone,
                    &cwd,
                    &preferred_config_values,
                )
                .await?
            {
                wait_for_disconnect(shell).await;
                return Ok(());
            }
            // The saved options go out with the request that opens the
            // session, whichever of the three below that turns out to be.
            let initial_options = prepare_initial_options(
                &cx,
                &handshake,
                agent_type,
                &state,
                &cwd,
                &preferred_config_values,
            )
            .await?;

            if let Some(sid) = session_id {
                // Prefer session/resume when the agent advertises the
                // capability: it restores session context WITHOUT replaying
                // history (which session/load does only for us to drain and
                // discard — the transcript the user sees comes from the disk
                // parser, not the ACP wire). On any non-terminal resume failure
                // we fall through to the session/load block below, so the
                // effective chain is resume → load → new.
                if supports_resume {
                    let resume_req = resume_request_with_system_prompt(
                        build_resume_session_request(
                            SessionId::new(sid.clone()),
                            &cwd,
                            mcp_servers.clone(),
                        ),
                        ext_system_prompt.as_ref(),
                    );
                    let resume_result =
                        retry_session_establishment(&handshake, startup_deadline, || {
                            open_with_options::<ResumeSessionResponse>(
                                &cx,
                                &state,
                                AGENT_METHOD_NAMES.session_resume,
                                resume_req.clone(),
                                &initial_options,
                            )
                        })
                        .await?;
                    match resume_result {
                        Ok((resume_resp, models_raw)) => {
                            let initial_config_options = resume_resp.config_options.clone();
                            let new_resp = NewSessionResponse::new(SessionId::new(sid.clone()))
                                .modes(resume_resp.modes)
                                .config_options(resume_resp.config_options)
                                .meta(resume_resp.meta);
                            let session_meta = if reads_session_meta {
                                new_resp.meta.clone()
                            } else {
                                None
                            };
                            let mut session = AgentSession::attach(&cx, new_resp)?;

                            // No drain: session/resume does not replay history,
                            // so there is nothing to discard. Any buffered
                            // notification (e.g. an early AvailableCommandsUpdate)
                            // is consumed and forwarded by run_conversation_loop.

                            record_transcript_header(agent_type, &sid, &cwd.to_string_lossy());
                            emit_with_state(
                                &state,
                                &emitter_clone,
                                AcpEvent::SessionStarted {
                                    session_id: sid.clone(),
                                },
                            )
                            .await;
                            emit_session_modes(&state, &emitter_clone, session.modes()).await;
                            unless_cancelled(
                                &handshake,
                                apply_and_emit_session_config_options(
                                    &cx,
                                    &session,
                                    &state,
                                    &emitter_clone,
                                    agent_type,
                                    session_meta.as_ref(),
                                    models_raw.as_ref(),
                                    preferred_mode_id.as_deref(),
                                    &preferred_config_values,
                                    initial_config_options.unwrap_or_default(),
                                ),
                            )
                            .await??;
                            emit_selectors_ready(&state, &emitter_clone).await;

                            let loop_result = run_conversation_loop(
                                &mut session,
                                &conn_id,
                                &emitter_clone,
                                &state,
                                agent_type,
                                &perms,
                                shell,
                                terminal_runtime.clone(),
                                &cwd_string,
                                supports_fork,
                                &mcp_servers,
                                delegation_injection.as_ref(),
                                &stderr_tail,
                            )
                            .await;
                            terminal_runtime.release_all_for_session(&sid).await;
                            drop(session);
                            // Explicit return: this arm is NOT in tail position
                            // (the session/load block follows it), so without
                            // `return` a successful resume would fall into
                            // session/load.
                            return handle_fork_or_exit(
                                loop_result,
                                &conn_id,
                                &emitter_clone,
                                &state,
                                agent_type,
                                &perms,
                                shell,
                                terminal_runtime.clone(),
                                &cwd,
                                &cwd_string,
                                supports_resume,
                                supports_close,
                                &mcp_servers,
                                delegation_injection.as_ref(),
                                &stderr_tail,
                            )
                            .await;
                        }
                        Err(e) => {
                            // resume is unstable and NOT guaranteed equivalent to
                            // session/load, so a resume-specific failure must
                            // never deny a load that might still succeed. EVERY
                            // resume error — ResourceNotFound, "Authentication
                            // required", "Method not found", or anything else —
                            // falls through to the session/load block below,
                            // which already owns all terminal decisions
                            // (SessionLoadFailed for not-found, silent stop for
                            // auth, fallback to session/new otherwise). No
                            // user-facing event is emitted here: load re-derives
                            // the same outcome a moment later, so emitting now
                            // would double up (not-found) or flash a transient
                            // error that self-heals when load succeeds.
                            tracing::warn!(target: "codeg_lib::acp::connection", 
                                "[ACP] session/resume failed ({e}); falling back to session/load"
                            );
                            // fall through to the session/load block below
                        }
                    }
                }

                // Load existing session via session/load.
                //
                // ACP is explicit that a client MUST NOT send `session/load` to
                // an agent that has not advertised `loadSession` (Zed enforces
                // the same gate). Skipping the RPC lands on exactly the
                // recovery its wire error would have taken — `session/new` plus
                // a `continues_from` link, so a custom agent's conversation
                // still reads as one history — without putting an unsupported
                // method on the wire.
                //
                // Only a declared **false** is trusted. A declared true is not:
                // agents that advertise `loadSession: true` and then answer
                // "Method not found" are real, so the whole error ladder below
                // stays exactly as it was.
                let attempted_load = init_resp.agent_capabilities.load_session;
                // Some agents say things only in the reply's top-level `models`,
                // which the typed response drops (Kiro and Hermes their model
                // catalogs, TRAE CLI the variant its model runs in): their
                // dialects ask for it (`SelectorFlag::CapturesLoadModels`), so
                // their loads go out untyped and keep it. Every other agent
                // keeps the plain typed send.
                let mut load_models_raw: Option<serde_json::Value> = None;
                let load_result = if attempted_load {
                    let load_req = load_request_with_system_prompt(
                        build_load_session_request(
                            SessionId::new(sid.clone()),
                            &cwd,
                            mcp_servers.clone(),
                        ),
                        ext_system_prompt.as_ref(),
                    );
                    let captures_models = dialect
                        .selector_flag(crate::acp::dialect::SelectorFlag::CapturesLoadModels);
                    if captures_models || !initial_options.is_empty() {
                        retry_session_establishment(&handshake, startup_deadline, || {
                            open_with_options::<LoadSessionResponse>(
                                &cx,
                                &state,
                                AGENT_METHOD_NAMES.session_load,
                                load_req.clone(),
                                &initial_options,
                            )
                        })
                        .await?
                        .map(|(resp, models)| {
                            load_models_raw = models.filter(|_| captures_models);
                            resp
                        })
                    } else {
                        retry_session_establishment(&handshake, startup_deadline, || {
                            cx.send_request_to(Agent, load_req.clone()).block_task()
                        })
                        .await?
                    }
                } else {
                    Err(agent_client_protocol::Error::method_not_found()
                        .data("agent does not advertise the loadSession capability"))
                };

                match load_result {
                    Ok(load_resp) => {
                        let initial_config_options = load_resp.config_options.clone();
                        let new_resp = NewSessionResponse::new(SessionId::new(sid.clone()))
                            .modes(load_resp.modes)
                            .config_options(load_resp.config_options)
                            .meta(load_resp.meta);
                        let session_meta = if reads_session_meta {
                            new_resp.meta.clone()
                        } else {
                            None
                        };
                        let mut session = AgentSession::attach(&cx, new_resp)?;

                        // Drain historical replay notifications from session/load,
                        // but forward AvailableCommandsUpdate to the frontend.
                        //
                        // For a custom agent with no transcript yet — a session
                        // created outside codeg, or one whose recording was
                        // lost — this replay is the ONLY source of its history,
                        // so capture it instead of discarding it. When codeg
                        // already recorded the session live, the replay is a
                        // duplicate and stays drained.
                        let hydrate_from_replay = transcript_dir_for(agent_type).is_some_and(|dir| {
                            !crate::acp_transcript::has_recorded_history(dir, &sid)
                        });
                        if hydrate_from_replay {
                            tracing::info!(target: "codeg_lib::acp::connection", 
                                "[ACP] hydrating custom agent transcript for {sid} from session/load replay"
                            );
                        }
                        // The header must land BEFORE any replayed entry:
                        // `record_header` is a no-op once the file is non-empty,
                        // so writing it after the drain would leave a hydrated
                        // transcript permanently headerless (no cwd, no start
                        // time, hence no folder in the conversation list).
                        record_transcript_header(agent_type, &sid, &cwd.to_string_lossy());
                        let mut drained = 0u32;
                        // Cleared if the writer ever stalls: from then on the
                        // drain still runs to completion (the session is not
                        // usable until the replay is consumed) but records
                        // nothing more, so the transcript ends at a line
                        // boundary instead of growing holes.
                        //
                        // Unlike the requests around it, the drain does not give
                        // way to a cancelled handshake: the agent sends the whole
                        // replay before it answers the load, so the drain reads
                        // what has already arrived, and stopping partway would
                        // leave a hydrated transcript cut short for good — once
                        // it has history, the next load never hydrates it again.
                        let mut recording = hydrate_from_replay;
                        while let Ok(Ok(dispatch)) = tokio::time::timeout(
                            std::time::Duration::from_millis(100),
                            session.read_update(),
                        )
                        .await
                        {
                            drained += 1;
                            let h = emitter_clone.clone();
                            let st = Arc::clone(&state);
                            let dispatch = fix_usage_update_nulls(dispatch);
                            // Historical replay: a task announced in a past
                            // session is not running now, and its terminal
                            // edge may never have been recorded. Drop rather
                            // than seed the live strip with zombie rows —
                            // but drop HERE, so it isn't counted as an
                            // update codeg failed to read. Grok persists its
                            // workflow frames too, so they replay the same way.
                            if air_async_task_delta(&dispatch).is_some()
                                || grok_workflow_task_delta(&dispatch, agent_type).is_some()
                            {
                                continue;
                            }
                            // A notice is a live event with no history
                            // position — the RFD says outright that it is
                            // "not part of session history" and that
                            // repeated notices stay independent. Replaying
                            // one would raise a toast for something that
                            // already happened, so drop it on the same
                            // terms as the task deltas above.
                            if session_notice(&dispatch).is_some() {
                                continue;
                            }
                            // Nor are a predicted prompt or the tokens of a
                            // call part of the history; an agent that replays
                            // them all the same is not telling anything new.
                            if prompt_suggestion(&dispatch).is_some()
                                || TokenLedger::default().observe(&dispatch)
                            {
                                continue;
                            }
                            // Compaction IS history, which is why it is
                            // claimed here: see `replayed_compaction`.
                            match replayed_compaction(dialect, &dispatch, hydrate_from_replay) {
                                ReplayedCompaction::NotCompaction => {}
                                ReplayedCompaction::Drop => continue,
                                ReplayedCompaction::Forward(event) => {
                                    emit_with_state(&st, &h, *event).await;
                                    continue;
                                }
                            }
                            let _ = MatchDispatch::new(dispatch)
                                .if_notification(async |notif: SessionNotification| {
                                    if recording {
                                        recording = record_hydrated_update(
                                            agent_type,
                                            &sid,
                                            &notif.update,
                                        )
                                        .await;
                                    }
                                    if matches!(
                                        notif.update,
                                        SessionUpdate::AvailableCommandsUpdate(_)
                                    ) {
                                        // Historical-replay path only
                                        // forwards AvailableCommandsUpdate,
                                        // which never carries tool output or
                                        // tool-call titles — throwaway state
                                        // is fine.
                                        let mut replay_cache =
                                            ToolCallOutputCache::default();
                                        let mut replay_cb_state =
                                            CodeBuddyLiveState::default();
                                        emit_conversation_update(
                                            &st,
                                            &h,
                                            agent_type,
                                            notif.update,
                                            None,
                                            &mut replay_cache,
                                            &mut replay_cb_state,
                                        )
                                        .await;
                                    }
                                    Ok(())
                                })
                                .await
                                .otherwise(async |dispatch| {
                                    // Historical replay: throwaway state,
                                    // mirroring the sibling closure above.
                                    // grok's own ext outcomes are skipped,
                                    // though — a dropped image recorded in a
                                    // past session is not happening now, and
                                    // a compaction card would linger in the
                                    // live state as in-flight content (see
                                    // `grok_ext_notification_skipped_on_replay`).
                                    // The typed closure above draws the same
                                    // line by forwarding only AvailableCommands.
                                    let mut replay_cb_state =
                                        CodeBuddyLiveState::default();
                                    if !grok_ext_notification_skipped_on_replay(&dispatch, agent_type) {
                                        maybe_emit_ext_notification(&st, &h, agent_type, dispatch, &mut replay_cb_state).await;
                                    }
                                    Ok(())
                                })
                                .await;
                        }
                        if drained > 0 {
                            tracing::info!(target: "codeg_lib::acp::connection", "[ACP] Drained {drained} historical replay notifications");
                        }

                        emit_with_state(
                            &state,
                            &emitter_clone,
                            AcpEvent::SessionStarted {
                                session_id: sid.clone(),
                            },
                        )
                        .await;
                        emit_session_modes(&state, &emitter_clone, session.modes()).await;
                        unless_cancelled(
                            &handshake,
                            apply_and_emit_session_config_options(
                                &cx,
                                &session,
                                &state,
                                &emitter_clone,
                                agent_type,
                                session_meta.as_ref(),
                                // `None` on a typed `session/load` (see above).
                                load_models_raw.as_ref(),
                                preferred_mode_id.as_deref(),
                                &preferred_config_values,
                                initial_config_options.unwrap_or_default(),
                            ),
                        )
                        .await??;
                        emit_selectors_ready(&state, &emitter_clone).await;

                        let loop_result = run_conversation_loop(
                            &mut session,
                            &conn_id,
                            &emitter_clone,
                            &state,
                            agent_type,
                            &perms,
                            shell,
                            terminal_runtime.clone(),
                            &cwd_string,
                            supports_fork,
                            &mcp_servers,
                            delegation_injection.as_ref(),
                            &stderr_tail,
                        )
                        .await;
                        terminal_runtime.release_all_for_session(&sid).await;
                        drop(session);
                        handle_fork_or_exit(
                            loop_result,
                            &conn_id,
                            &emitter_clone,
                            &state,
                            agent_type,
                            &perms,
                            shell,
                            terminal_runtime.clone(),
                            &cwd,
                            &cwd_string,
                            supports_resume,
                            supports_close,
                            &mcp_servers,
                            delegation_injection.as_ref(),
                            &stderr_tail,
                        )
                        .await
                    }
                    Err(e) => {
                        // session/load failed. Classify it: an unrecoverable
                        // historical session — the agent has no record of it
                        // (ResourceNotFound, -32002) or the agent process/session
                        // died mid-load (Claude 0.58.1 reports this as a -32603
                        // Internal error, not -32002) — is surfaced to the
                        // frontend as SessionLoadFailed so the user can choose
                        // Reload vs New conversation. It is NOT auto-fallen-back
                        // to session/new, which would silently orphan the
                        // historical context (and, on a dead process, fail anyway
                        // and leak a raw protocol error). Every other failure
                        // keeps the session/new fallback below.
                        //
                        // Custom agents are the exception: their history is
                        // codeg's own transcript, not the agent's store, so
                        // "the agent forgot this session" costs nothing the
                        // user can see. Many custom agents keep sessions in
                        // memory only, which would make the banner appear on
                        // every restart of every conversation. They fall
                        // through to session/new instead, and the new
                        // transcript links back to the old one so the history
                        // reads as one conversation.
                        // Cursor refuses a folder it does not trust
                        // (from 2026.12.14-b001b4d): the session is fine, and
                        // `session/new` in the same folder is refused too.
                        if let Some(tagged) = tag_cursor_workspace_untrusted(&e, agent_type) {
                            return Err(tagged);
                        }
                        // Nor is an agent that offers nothing of this launch's
                        // source going to open a new one.
                        if dialect
                            .source_refusal(&*state.read().await, Err(&e))
                            .is_some()
                        {
                            return Err(e);
                        }
                        // The same holds for a Claude Code that refused to
                        // start on this machine (see `claude_refused_to_start`):
                        // its error carries the CLI's own sentence about what
                        // to fix, which is what the user needs to see.
                        if claude_refused_to_start(&e) {
                            tracing::warn!(target: "codeg_lib::acp::connection", 
                                "[ACP][{agent_type}] session/load refused at startup ({}); \
                                 not falling back to session/new",
                                agent_error_text(&e)
                            );
                            return Err(e);
                        }
                        // An agent still starting once the startup budget is
                        // spent (see `retry_session_establishment`) has the
                        // session — it just could not serve it yet. Falling
                        // back to session/new would bind the conversation to an
                        // empty session the moment the agent finishes starting,
                        // so the handshake fails instead and a reconnect opens
                        // the original session. (A codex session still held by
                        // another process once the budget is spent is not this
                        // case: it is classified `session_busy` below.)
                        if agent_still_starting(&e) {
                            tracing::warn!(target: "codeg_lib::acp::connection", 
                                "[ACP][{agent_type}] session/load: agent still starting after \
                                 the startup budget ({}); not falling back to session/new",
                                agent_error_text(&e)
                            );
                            return Err(e);
                        }
                        let err_str = agent_error_text(&e);
                        let forgotten_session = match dialect.session_open_failure(&e) {
                            Some(crate::acp::dialect::OpenFailure::Classified(code)) => Some(code),
                            _ => classify_session_load_error(&e),
                        };
                        let recovers_locally =
                            recovers_load_failure_locally(agent_type, forgotten_session);
                        // A new session has nothing of the conversation. Only
                        // one the conversation was on already may start over
                        // here, where every reopening of it does.
                        let starts_over = !attempted_load || recovers_locally;
                        if swapped_in && !(shell.goes_back() && starts_over) {
                            return Err(e);
                        }
                        if let Some(code) = forgotten_session.filter(|_| !recovers_locally) {
                            tracing::warn!(target: "codeg_lib::acp::connection", 
                                "[ACP] session/load failed ({err_str}); surfacing as session_load_failed={code}"
                            );
                            // A provider refusal carries codex's own sentence
                            // in `details`, which names both providers; the
                            // banner quotes that rather than the error dump.
                            let message = if code == "provider_mismatch" {
                                error_details_text(&e)
                                    .map(|details| codex_provider_refusal_text(&details).to_string())
                                    .unwrap_or(err_str)
                            } else {
                                err_str
                            };
                            emit_with_state(
                                &state,
                                &emitter_clone,
                                AcpEvent::SessionLoadFailed {
                                    session_id: sid.clone(),
                                    message,
                                    code: code.to_string(),
                                },
                            )
                            .await;
                            emit_with_state(
                                &state,
                                &emitter_clone,
                                AcpEvent::StatusChanged {
                                    status: ConnectionStatus::Error,
                                },
                            )
                            .await;
                            return Ok(());
                        }
                        if attempted_load {
                            tracing::warn!(target: "codeg_lib::acp::connection", 
                                "[ACP] session/load failed ({err_str}), falling back to session/new"
                            );
                        } else {
                            tracing::info!(target: "codeg_lib::acp::connection", 
                                "[ACP] agent declares no loadSession support; opening a new session \
                                 for {sid} and linking its history instead of calling session/load"
                            );
                        }
                        // Only emit a visible error for unexpected failures;
                        // "Method not found" is expected for agents that don't
                        // support session resume (e.g. Cline).
                        // "Authentication required" is expected for agents whose
                        // credentials have expired (e.g. Gemini CLI) — skip
                        // session/new too since it will also fail.
                        if err_str.contains("Authentication required") {
                            return if swapped_in { Err(e) } else { Ok(()) };
                        }
                        // An agent that simply forgot a session codeg recorded
                        // itself is the expected steady state after a restart,
                        // not an incident — an error toast on every reopen
                        // would be pure noise.
                        // A load codeg deliberately never sent is not a failure
                        // to report — the capability gate above is the expected
                        // path for agents that don't implement it.
                        if attempted_load && !err_str.contains("Method not found") && !recovers_locally
                        {
                            emit_with_state(
                                &state,
                                &emitter_clone,
                                AcpEvent::Error {
                                    message: format!("Failed to load session, starting new: {err_str}"),
                                    agent_type: agent_type.to_string(),
                                    code: Some(SESSION_LOAD_FALLBACK_ERROR_CODE.to_string()),
                                    details: None,
                                    // Recoverable: we fall through to `session/new`
                                    // below. Connection stays alive.
                                    terminal: false,
                                },
                            )
                            .await;
                        }
                        let (new_resp, models_raw) = retry_session_establishment(
                            &handshake,
                            startup_deadline,
                            || {
                                open_with_options::<NewSessionResponse>(
                                    &cx,
                                    &state,
                                    AGENT_METHOD_NAMES.session_new,
                                    new_request_with_system_prompt(
                                        build_new_session_request(&cwd, mcp_servers.clone()),
                                        ext_system_prompt.as_ref(),
                                    ),
                                    &initial_options,
                                )
                            },
                        )
                        .await?
                        .map_err(|e| {
                            tag_new_session_failure(e, agent_type, &mcp_servers, on_provider)
                        })?;
                        let fallback_sid = new_resp.session_id.0.to_string();
                        let initial_config_options = new_resp.config_options.clone();
                        let session_meta = if reads_session_meta {
                            new_resp.meta.clone()
                        } else {
                            None
                        };
                        state.write().await.standard.fresh_session = true;
                        let mut session = AgentSession::attach(&cx, new_resp)?;
                        let (initial_config_options, preferred_config_values) = configure_new_session(
                            dialect, &cx, &session, &handshake, preferred_mode_id.as_deref(),
                            &preferred_config_values, initial_config_options,
                        ).await?;
                        let preferred_mode_id =
                            mode_to_replay_after_gate(dialect, preferred_mode_id.clone());
                        // Same conversation, new agent session: link the fresh
                        // transcript to the one the failed load was for, so the
                        // turns codeg already recorded keep rendering.
                        // Awaited: the link must be on disk before
                        // `SessionStarted` goes out, or the session-binding
                        // guard can read an empty chain and split this
                        // conversation into a permanent duplicate.
                        record_transcript_header_continuing(
                            agent_type,
                            &fallback_sid,
                            &cwd.to_string_lossy(),
                            Some(sid.as_str()),
                        )
                        .await;
                        emit_with_state(
                            &state,
                            &emitter_clone,
                            AcpEvent::SessionStarted {
                                session_id: fallback_sid.clone(),
                            },
                        )
                        .await;
                        emit_session_modes(&state, &emitter_clone, session.modes()).await;
                        // A gate that confirmed no mode leaves nothing to announce.
                        if announces_gated_mode {
                            if let Some(mode_id) = preferred_config_values.get("mode") {
                                emit_with_state(&state, &emitter_clone, AcpEvent::ModeChanged {
                                    mode_id: mode_id.clone(),
                                }).await;
                            }
                        }
                        unless_cancelled(
                            &handshake,
                            apply_and_emit_session_config_options(
                                &cx,
                                &session,
                                &state,
                                &emitter_clone,
                                agent_type,
                                session_meta.as_ref(),
                                models_raw.as_ref(),
                                preferred_mode_id.as_deref(),
                                &preferred_config_values,
                                initial_config_options.unwrap_or_default(),
                            ),
                        )
                        .await??;
                        emit_selectors_ready(&state, &emitter_clone).await;

                        let loop_result = run_conversation_loop(
                            &mut session,
                            &conn_id,
                            &emitter_clone,
                            &state,
                            agent_type,
                            &perms,
                            shell,
                            terminal_runtime.clone(),
                            &cwd_string,
                            supports_fork,
                            &mcp_servers,
                            delegation_injection.as_ref(),
                            &stderr_tail,
                        )
                        .await;
                        terminal_runtime
                            .release_all_for_session(&fallback_sid)
                            .await;
                        drop(session);
                        handle_fork_or_exit(
                            loop_result,
                            &conn_id,
                            &emitter_clone,
                            &state,
                            agent_type,
                            &perms,
                            shell,
                            terminal_runtime.clone(),
                            &cwd,
                            &cwd_string,
                            supports_resume,
                            supports_close,
                            &mcp_servers,
                            delegation_injection.as_ref(),
                            &stderr_tail,
                        )
                        .await
                    }
                }
            } else {
                // Create new session
                let (new_resp, models_raw) = retry_session_establishment(
                    &handshake,
                    startup_deadline,
                    || {
                        open_with_options::<NewSessionResponse>(
                            &cx,
                            &state,
                            AGENT_METHOD_NAMES.session_new,
                            new_request_with_system_prompt(
                                build_new_session_request(&cwd, mcp_servers.clone()),
                                ext_system_prompt.as_ref(),
                            ),
                            &initial_options,
                        )
                    },
                )
                .await?
                .map_err(|e| tag_new_session_failure(e, agent_type, &mcp_servers, on_provider))?;
                let sid = new_resp.session_id.0.to_string();
                let initial_config_options = new_resp.config_options.clone();
                let session_meta = if reads_session_meta {
                    new_resp.meta.clone()
                } else {
                    None
                };
                state.write().await.standard.fresh_session = true;
                let mut session = AgentSession::attach(&cx, new_resp)?;
                let (initial_config_options, preferred_config_values) = configure_new_session(
                    dialect, &cx, &session, &handshake, preferred_mode_id.as_deref(),
                    &preferred_config_values, initial_config_options,
                ).await?;
                let preferred_mode_id =
                    mode_to_replay_after_gate(dialect, preferred_mode_id.clone());
                record_transcript_header(agent_type, &sid, &cwd.to_string_lossy());
                emit_with_state(
                    &state,
                    &emitter_clone,
                    AcpEvent::SessionStarted {
                        session_id: sid.clone(),
                    },
                )
                .await;
                emit_session_modes(&state, &emitter_clone, session.modes()).await;
                // A gate that confirmed no mode leaves nothing to announce.
                if announces_gated_mode {
                    if let Some(mode_id) = preferred_config_values.get("mode") {
                        emit_with_state(&state, &emitter_clone, AcpEvent::ModeChanged {
                            mode_id: mode_id.clone(),
                        }).await;
                    }
                }
                unless_cancelled(
                    &handshake,
                    apply_and_emit_session_config_options(
                        &cx,
                        &session,
                        &state,
                        &emitter_clone,
                        agent_type,
                        session_meta.as_ref(),
                        models_raw.as_ref(),
                        preferred_mode_id.as_deref(),
                        &preferred_config_values,
                        initial_config_options.unwrap_or_default(),
                    ),
                )
                .await??;
                emit_selectors_ready(&state, &emitter_clone).await;

                let loop_result = run_conversation_loop(
                    &mut session,
                    &conn_id,
                    &emitter_clone,
                    &state,
                    agent_type,
                    &perms,
                    shell,
                    terminal_runtime.clone(),
                    &cwd_string,
                    supports_fork,
                    &mcp_servers,
                    delegation_injection.as_ref(),
                    &stderr_tail,
                )
                .await;
                terminal_runtime.release_all_for_session(&sid).await;
                drop(session);
                handle_fork_or_exit(
                    loop_result,
                    &conn_id,
                    &emitter_clone,
                    &state,
                    agent_type,
                    &perms,
                    shell,
                    terminal_runtime.clone(),
                    &cwd,
                    &cwd_string,
                    supports_resume,
                    supports_close,
                    &mcp_servers,
                    delegation_injection.as_ref(),
                    &stderr_tail,
                )
                .await
            }
        })
        .await;
    // Extension seam (§7.5): a host-tool call still waiting for its turn
    // never starts its I/O now (closed before the terminals are released, so
    // none starts during that wait).
    if crate::acp::ext_bridge::is_installed() {
        host_tool_queue.close();
    }
    // Nothing the connection started may outlive it. The conversation loop
    // releases its session's terminals on the way out, but a handshake that
    // stopped early — cancelled, or failed — never reaches the loop.
    terminals.release_all().await;
    match ended {
        // Let go before its session was up. Leaving the closure above has
        // already shut the connection down, and dropping its transport stops
        // the agent process. The token has to agree: an error the agent sent
        // could carry the same text.
        Err(err)
            if handshake_token.is_cancelled()
                && err.to_string().contains(HANDSHAKE_CANCELLED_SENTINEL) =>
        {
            tracing::info!(target: "codeg_lib::acp::connection", "[ACP] disconnected during the handshake; stopped it there");
            Ok(())
        }
        Err(err) => {
            let err = tag_source_not_in_effect(err, agent_type, &state).await;
            Err(connection_failure(err))
        }
        Ok(()) => Ok(()),
    }
}

/// Grok's native `ask_user_question` tool issues this ACP ext request
/// (`_x.ai/ask_user_question`) and BLOCKS on the reply — it does NOT go through
/// the codeg-mcp ask tool. Transparent over the raw params object
/// (`{sessionId, toolCallId, questions, mode}`); the fields codeg needs are read
/// by [`crate::acp::question::parse_grok_ext_questions`]. The runtime routes typed
/// handlers on the RAW wire method, so the derive keeps the leading `_`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonRpcRequest)]
#[request(method = "_x.ai/ask_user_question", response = serde_json::Value)]
#[serde(transparent)]
struct GrokAskUserQuestionRequest(serde_json::Value);

/// Store the plan-approval responder and render the approval card. Grok's native
/// `exit_plan_mode` tool issues this ACP ext request (`_x.ai/exit_plan_mode`) and
/// BLOCKS on the reply — the agent won't leave plan mode until the user acts.
/// Transparent over the raw params object (`{sessionId, toolCallId, planContent}`);
/// the fields codeg needs are read by
/// [`crate::acp::plan_approval::parse_grok_exit_plan_request`]. The runtime routes typed
/// handlers on the RAW wire method, so the derive keeps the leading `_`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonRpcRequest)]
#[request(method = "_x.ai/exit_plan_mode", response = serde_json::Value)]
#[serde(transparent)]
struct GrokExitPlanModeRequest(serde_json::Value);

/// Every codex `elicitation/create` request — `request_user_input` (Plan
/// mode), generic MCP-server forms, MCP tool-call approvals, message-only
/// confirms — arrives here once codeg advertises `elicitation.form`. Like the
/// grok bridge, this takes the raw params object and replies with a raw JSON
/// value (the serialized `CreateElicitationResponse`): the form schemas codex
/// sends carry `_meta` markers (`codex.isSecret`, …) that `question.rs` reads
/// straight off the raw JSON. The runtime has no built-in elicitation handling,
/// so this handler claims the method with no dispatch conflict.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonRpcRequest)]
#[request(method = "elicitation/create", response = serde_json::Value)]
#[serde(transparent)]
struct CodexElicitationRequest(serde_json::Value);

/// Returns `Ok(None)` on normal exit (disconnect / command channel closed),
/// `Ok(Some(ForkExitInfo))` when the loop should be restarted on a forked
/// session, and `Err` when the connection itself failed — a rejected prompt the
/// agent cannot recover from, or the session's update router going away.
#[allow(clippy::too_many_arguments)]
async fn run_conversation_loop(
    session: &mut AgentSession,
    conn_id: &str,
    emitter: &EventEmitter,
    state: &Arc<RwLock<SessionState>>,
    agent_type: AgentType,
    perms: &PendingPermissions,
    shell: &ConnectionShell,
    terminal_runtime: Arc<TerminalRuntime>,
    cwd: &str,
    supports_fork: bool,
    // The connection's MCP servers, the list `session/new` / `load` / `resume`
    // name. Read only by a fork, whose resume carries them with the fork's
    // extension servers in place (`ext_launch::fork_mcp_servers`).
    mcp_servers: &[McpServer],
    // Source of the broker reference used to cascade-cancel pending
    // delegations on parent prompt cancel / non-success TurnComplete.
    // `None` for test paths that don't wire delegation.
    delegation_injection: Option<&DelegationInjection>,
    // Connection-scoped: the agent's stderr ring buffer,
    // read at turn end to explain a silent `EndTurn`.
    stderr_tail: &Arc<StderrTail>,
) -> Result<Option<ForkExitInfo>, agent_client_protocol::Error> {
    // The conversation's saved turns come before its next one.
    let mirror = state.read().await.mirror.clone();
    if let Some(mirror) = &mirror {
        mirror.history_read().await;
    }
    let mut late_options =
        session_opened(session, shell, state, emitter, mirror.as_deref()).await;
    let held_turn = HeldTurn {
        shell,
        state,
        emitter,
        agent_type,
        delegation: delegation_injection,
    };
    // The agent's ACP dialect (`acp::dialect`); its memory lives in
    // `cb_state.dialect_state`.
    let dialect = crate::acp::dialect::dialect_for(agent_type);
    // Session-scoped cache for diffing cumulative `raw_output` snapshots
    // into incremental deltas. Shared across the idle loop and the active
    // turn loop so tool calls that span turns stay consistent.
    let mut raw_output_cache = ToolCallOutputCache::default();
    // Session-scoped CodeBuddy live state: authoritative title rewrites
    // (tool_call_id → "agent" / inner `mcp__…` name) so a later status-only
    // update can't downgrade an Agent / delegation card mid-stream, plus the
    // dialect's memory (`dialect_state`; CodeBuddy's open-sub-agent window,
    // say). See `emit_conversation_update`. Shared across the idle and turn
    // loops.
    let mut cb_state = CodeBuddyLiveState::default();
    // 1-based per-connection turn counter for the timing journal's ordinal
    // (see `turn_timings::TurnTiming::ord`) — incremented for EVERY Cursor
    // prompt turn, journaled or not, so consecutive ordinals prove adjacent
    // turns to the reader.
    let mut cursor_turn_ord: u64 = 0;
    // Session-scoped throttle for the two "we dropped an update we couldn't
    // read" lines below (the idle loop's and the turn loop's).
    //
    // Each fires ONCE PER NOTIFICATION, i.e. per streaming chunk, at WARN — so
    // they are live under the DEFAULT level, and one schema-drifted agent turns
    // them into a firehose. That is exactly the shape that wrote 34GB in 8.8h in
    // the 0.23.3 field report (issue #427). The information they carry is
    // "codeg is dropping this agent's output", which is worth one line per
    // window, not one per token: `TurnOutputProbe` keeps the exact counts and the
    // first redacted error, and surfaces them in the empty-turn diagnosis.
    //
    // One throttle across both sites on purpose — they are the same failure
    // (the agent is speaking a protocol we can't read) seen with and without a
    // turn open, so the operator wants one signal, not two interleaved ones.
    let mut drop_log_throttle = LeadingEdgeThrottle::new(DROPPED_UPDATE_LOG_WINDOW);
    // Options an agent push reverted after codeg asserted them at establishment.
    // Queued rather than re-asserted in place because the select below borrows
    // `session` for `read_update`, and the re-assert needs its connection;
    // drained ahead of the next select, still inside the idle loop (the OUTER
    // loop only advances on a command, which may never come).
    let mut config_drift_to_reassert: Vec<(String, String)> = Vec::new();
    // The idle loop can end an agent-initiated turn while `read_update`
    // borrows the session. A fork restarts the loop with the new session ID.
    let agent_turn_session_id = session.session_id().0.to_string();
    // A turn Kimi Code runs on its own is on screen (see `kimi_idle_frame`).
    let mut kimi_agent_turn = false;
    // Kimi is still finishing a turn codeg stopped showing (a Stop, on a
    // prompt's turn or on one of its own): its last frames must not open a
    // turn of their own. Kimi does not stop a turn on `session/cancel` until
    // it gets there, and ends every turn with a `usage_update`, which clears
    // this.
    let mut kimi_turn_tail = false;
    // The same read takes the connection's extension host-tool queue, for
    // the cancel paths below (no lock of its own).
    let (agy_dir, host_tool_queue) = {
        let s = state.read().await;
        (s.antigravity_sessions_dir.clone(), s.ext_host_tools.clone())
    };
    let agy_watch = match agy_dir {
        Some(dir) => {
            crate::parsers::antigravity::background::Watch::start(
                dir,
                agent_turn_session_id.clone(),
            )
            .await
        }
        None => None,
    };
    let mut agy_poll = tokio::time::interval(std::time::Duration::from_secs(1));
    agy_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Whether a prompt has run on this session in this loop — from then on the
    // idle loop records a custom agent's frames as the turn loop does (see the
    // `record_transcript_update` below). Before it, nothing the idle loop reads
    // is conversation: a banner the agent greets a new session with, which no
    // client renders and which would list a session the user never spoke in,
    // or a straggler of a `session/load` replay whose history the hydration
    // drain has already decided to keep or skip. Work the agent does on its
    // own needs a turn to have started it, and background work cannot outlive
    // the agent process this loop's connection owns.
    let mut prompted = false;
    // What each turn of this session spent, as the agent reports it.
    let mut tokens = TokenLedger::new(std::mem::take(
        &mut state.write().await.standard.fresh_session,
    ));
    // The usage of the prompts answered after their turn's end (see
    // `end_of_reply`), and when the agent last began a turn of its own since
    // the last prompt.
    let (late_usage, mut late_usages) = mpsc::unbounded_channel();
    let mut agent_turn_began_at_ms: Option<u64> = None;
    // Both CodeBuddy and the Antigravity CLI may still be cancelling when the
    // composer accepts the next prompt. The idle loop keeps pumping their updates.
    let mut pending_prompt_cancel: Option<PendingPromptCancel> = None;
    let mut after_antigravity_cancel = false;
    let mut held_prompt: Option<HeldPrompt> = None;
    // The dispatch the loop has out (a setter, a goal control, a steer, a
    // rewind or a fork; see `dispatch`). While it is out the loop takes
    // control commands only and reads no updates, as when it was awaited
    // inline; it may outlive the turn it was sent in.
    let mut in_flight: Option<dispatch::Dispatching<'_>> = None;
    // The turn that waited goes on with this: it is the next prompt.
    let mut attempt: Option<crate::driver::Dispatch> = None;
    let client = session.connection();
    loop {
        // Wait for either a user command or a session update (e.g. available_commands_update)
        let cmd = loop {
            if in_flight.is_none() {
                config_drift_to_reassert.extend(late_options.offered(state).await);
            }
            for (config_id, value_id) in std::mem::take(&mut config_drift_to_reassert) {
                tracing::info!(target: "codeg_lib::acp::connection", 
                    "[ACP] re-asserting '{config_id}'='{value_id}' — the agent reverted it \
                     after codeg applied it at session establishment, or offers it only now"
                );
                let cx = session.connection();
                let sid = session.session_id().clone();
                // The agent's own channel, like a pick of the user's: TRAE's
                // setter re-sends the max variant a model or effort change may
                // have dropped.
                let reasserted = set_config_option_for_agent(
                    agent_type,
                    &cx,
                    &sid,
                    state,
                    emitter,
                    config_id.clone(),
                    value_id,
                )
                .await;
                if let Err(e) = reasserted {
                    // Advisory: the agent is running what it pushed and has already
                    // told the frontend so. Failing the connection over a selector
                    // would be far worse than the value not being restored.
                    tracing::warn!(target: "codeg_lib::acp::connection", "[ACP] failed to re-assert '{config_id}' after a revert: {e}");
                }
            }
            // Busy: a dispatch is out, or a prompt is held. What is queued
            // after either waits its turn, control commands aside (§16.8). So
            // does the next prompt while a turn waits to go on, which only its
            // own stop passes.
            let take = if shell.holds_turn() {
                Take::StopFirst
            } else {
                Take::when_busy(in_flight.is_some() || held_prompt.is_some())
            };
            tokio::select! {
                biased;
                () = async {
                    match held_prompt.as_mut() {
                        Some(held) => wait_out_prompt_cancel(held).await,
                        None => std::future::pending().await,
                    }
                }, if held_prompt.is_some() => {
                    break held_prompt.take().map(|held| held.command);
                }
                done = async {
                    match in_flight.as_mut() {
                        Some(dispatching) => dispatching.await,
                        None => std::future::pending().await,
                    }
                }, if in_flight.is_some() => {
                    in_flight = None;
                    if let Some(fork) = done {
                        return Ok(Some(fork));
                    }
                }
                order = shell.next_order(), if in_flight.is_none() && held_prompt.is_none() => {
                    match order {
                        // As on a disconnect; the connection stays.
                        AcpOrder::Release(release) => {
                            shell.begin_release(release);
                            drain_permissions(perms, state, emitter).await;
                            break None;
                        }
                        AcpOrder::Attempt(dispatch) => {
                            let blocks = dispatch.input.clone();
                            attempt = Some(dispatch);
                            break Some(ConnectionCommand::Prompt {
                                blocks,
                                user_message: None,
                                internal_suffix: Vec::new(),
                                reply_token: None,
                                receipt: None,
                                extension_frames: Vec::new(),
                                origin: None,
                            });
                        }
                        AcpOrder::Settled(record, held) => held_turn.settled(*record, held).await,
                        // Only asked for while no session is open.
                        AcpOrder::Open(_) => {}
                    }
                }
                cmd = shell.next_command(take) => {
                    // A Stop while a prompt is held is aimed at that prompt:
                    // it goes out now, and the Stop, put back, is the first
                    // command its turn takes. A `CancelTurn` for another turn
                    // is not, and is dropped below as between turns.
                    if held_prompt.is_some() && cmd.as_ref().is_some_and(|cmd| cmd.stops_turn()) {
                        let aimed_at = match cmd {
                            Some(ConnectionCommand::CancelTurn {
                                expect_turns_completed,
                            }) => Some(expect_turns_completed),
                            _ => None,
                        };
                        let aimed_at_held = match aimed_at {
                            Some(expect) => state.read().await.turns_completed == expect,
                            None => true,
                        };
                        if aimed_at_held {
                            if let Some(stop) = cmd {
                                shell.put_back(stop);
                            }
                            break held_prompt.take().map(|held| held.command);
                        }
                    }
                    match hold_for_prompt_cancel(cmd, &mut pending_prompt_cancel) {
                        Admitted::Run(cmd) => break cmd,
                        Admitted::Held(held) => held_prompt = Some(held),
                    }
                }
                _ = agy_poll.tick(), if agy_watch.is_some() && prompted && in_flight.is_none() => {
                    if let Some(watch) = &agy_watch {
                        watch.refresh(state, emitter, false).await;
                    }
                }
                update = session.read_update(), if in_flight.is_none() => {
                    // An `Err` is the session's router going away, not one bad
                    // message (see `AgentSession::read_update`): the connection
                    // is gone, so the loop goes with it.
                    let dispatch = match update {
                        Ok(dispatch) => fix_usage_update_nulls(dispatch),
                        Err(e) => return Err(defer_to_connection_report(e).await),
                    };
                    let h = emitter.clone();
                    let st = Arc::clone(state);
                    let cwd_opt = Some(cwd);
                    // A turn Kimi Code runs on its own opens on its first
                    // output, BEFORE that output is emitted (out of
                    // `Prompting` the frontend drops it), and ends on the
                    // `usage_update` closing it, AFTER that is emitted.
                    let kimi_frame = kimi_idle_frame(&dispatch, agent_type);
                    if kimi_frame == Some(KimiIdleFrame::Output)
                        && !kimi_agent_turn
                        && !kimi_turn_tail
                        && st.write().await.begin_agent_initiated_turn()
                    {
                        kimi_agent_turn = true;
                        agent_turn_began_at_ms = Some(crate::acp_transcript::now_epoch_ms());
                        dialect.turn_started(&mut cb_state.dialect_state);
                        emit_with_state(
                            &st, &h,
                            AcpEvent::StatusChanged { status: ConnectionStatus::Prompting },
                        ).await;
                    }
                    // Background work outlives the turn that started it, so
                    // these frames arrive on the IDLE loop as often as inside
                    // one.
                    if let Some(delta) = air_async_task_delta(&dispatch)
                        .or_else(|| grok_workflow_task_delta(&dispatch, agent_type))
                    {
                        emit_with_state(&st, &h, AcpEvent::AsyncTask { delta }).await;
                    } else if let Some(notice) = session_notice(&dispatch) {
                        // Advisories land outside a turn as readily as inside
                        // one (a config warning at startup, a model reroute
                        // between prompts).
                        emit_session_notice(&st, &h, agent_type, notice).await;
                    } else if let Some(text) = prompt_suggestion(&dispatch) {
                        emit_with_state(&st, &h, AcpEvent::PromptSuggestion { text }).await;
                    } else if tokens.observe(&dispatch) {
                        // A call between turns: no turn's to record.
                    } else if let Some(event) = raw_frame(&dispatch)
                        .and_then(|frame| dialect.compaction_frame(&frame))
                        .or_else(|| session_compaction_event(&dispatch))
                    {
                        emit_session_compaction(&st, &h, agent_type, &agent_turn_session_id, event)
                            .await;
                    } else if raw_frame(&dispatch).is_some_and(|frame| {
                        dialect.frame_flag(crate::acp::dialect::FrameFlag::Internal, &frame)
                            || crate::acp::dialect::codebuddy::frame_is_compact_internal(&frame)
                    }) {
                        // The compaction's own work, not the conversation's
                        // (CodeBuddy's marker is read for every agent; see
                        // `crate::acp::dialect::codebuddy::compaction_divider`).
                    } else if let Some(completed) = grok_turn_completed(&dispatch, agent_type) {
                        // Grok's own end of a turn. Only the turn opened below
                        // ends here; one codeg started ended on its response.
                        let open = dialect
                            .agent_turns(&mut cb_state.dialect_state)
                            .and_then(|turns| turns.open());
                        if grok_turn_completed_ends(open, &completed) {
                            close_grok_agent_turn(
                                &st,
                                &h,
                                perms,
                                agent_type,
                                &agent_turn_session_id,
                                completed.stop_reason,
                                TurnCompletionOrigin::AgentInitiated,
                                &mut cb_state,
                            )
                            .await;
                        }
                    } else {
                        // A turn Grok runs on its own (a background workflow's
                        // follow-up) gets a turn here, opened before its first
                        // chunk is emitted.
                        if let Some(prompt_id) = grok_agent_turn_opener(&dispatch, agent_type, &mut cb_state) {
                            open_grok_agent_turn(&st, &h, agent_type, prompt_id, &mut cb_state).await;
                        }
                        let drift = &mut config_drift_to_reassert;
                        if let Err(e) = MatchDispatch::new(dispatch)
                            .if_notification(
                                async |notif: SessionNotification| {
                                    // BEFORE the emit: it overwrites the very
                                    // state the comparison reads.
                                    if let SessionUpdate::ConfigOptionUpdate(update) = &notif.update {
                                        drift.extend(
                                            take_asserted_config_drift(&st, &update.config_options).await,
                                        );
                                    }
                                    // A custom agent's history is this
                                    // transcript and nothing else, and what
                                    // arrives here is part of it: a turn the
                                    // agent runs on its own (a background job's
                                    // follow-up, with no `session/prompt` around
                                    // it), the late completion of a call an
                                    // earlier turn started, or the last frames
                                    // of a turn whose response won the turn
                                    // loop's select. No-op for every other agent.
                                    if prompted {
                                        record_transcript_update(agent_type, &notif.session_id.0, &notif.update);
                                    }
                                    emit_conversation_update(&st, &h, agent_type, notif.update, cwd_opt, &mut raw_output_cache, &mut cb_state).await;
                                    Ok(())
                                },
                            )
                            .await
                            .otherwise(async |dispatch| {
                                maybe_emit_ext_notification(&st, &h, agent_type, dispatch, &mut cb_state).await;
                                Ok(())
                            })
                            .await
                        {
                            // Both closures are infallible, so this is an update
                            // whose params did not deserialize — the same drop the
                            // in-turn loop counts, logged under the same throttle.
                            log_dropped_update(&mut drop_log_throttle, "idle", &e);
                        }
                    }
                    if kimi_frame == Some(KimiIdleFrame::TurnEnd) {
                        kimi_turn_tail = false;
                        if std::mem::take(&mut kimi_agent_turn) {
                            emit_agent_initiated_turn_end(
                                &st, &h, perms, agent_type, &agent_turn_session_id, "end_turn",
                                TurnCompletionOrigin::AgentInitiated,
                            ).await;
                        }
                    }
                }
                // What the last prompt spent with all it left running. The
                // history has the turn the agent then ran on its own without
                // an end, so this is written as that; without such a turn it
                // counts with the next one that ends.
                Some(usage) = late_usages.recv(), if in_flight.is_none() => {
                    tokens.observe_process_total(crate::acp::reported_usage::process_total(
                        agent_type,
                        Some(&usage),
                    ));
                    if let Some(began_at_ms) = agent_turn_began_at_ms.take() {
                        if let Some((usage, _)) = tokens.finish_turn() {
                            record_turn_end(
                                agent_type,
                                &agent_turn_session_id,
                                "end_turn",
                                began_at_ms,
                                current_session_model_id(state).await,
                                Some(&usage),
                                None,
                            )
                            .await;
                        }
                    }
                }
                // The agent exited by itself, and everything it said is read.
                // The runtime ends a connection only for an exit that failed,
                // and gets the time to report that one.
                () = client.incoming_closed(), if in_flight.is_none() => {
                    tokio::time::sleep(CONNECTION_LOSS_GRACE).await;
                    return Ok(None);
                }
            }
        };
        match cmd {
            Some(ConnectionCommand::Prompt {
                blocks,
                user_message,
                internal_suffix,
                reply_token,
                receipt,
                extension_frames,
                origin,
            }) => {
                let attempt = attempt.take();
                // Establishment is over the moment the user speaks: from here a
                // config push is attributable to the prompt (`/model` typed in
                // chat is one), so codeg stops arbitrating and the agent owns
                // the selectors. See `SessionState::asserted_config_values`.
                // Extension seam (§7.2, D69): in the same critical section,
                // take the extension instructions waiting for the first
                // prompt that goes out (an agent without `systemPrompt`); put
                // back below if this one is never written. Always empty, and
                // nothing taken, while no bridge is installed.
                let pending_instructions = {
                    let mut s = state.write().await;
                    s.asserted_config_values.clear();
                    crate::acp::ext_launch::take_pending_instructions(&mut s)
                };
                // A dialect whose agent's store does not reliably time its turns
                // (Cursor's; see `crate::turn_timings`) has codeg journal its own
                // observation of the turn span: hash + ordinal here (before
                // the blocks are consumed), the send stamp after the
                // `UserMessage` broadcast below, the append at TurnComplete.
                // The hash of the outgoing text blocks is what the history
                // parser correlates its user turns against; the ordinal is
                // its contiguity anchor (every turn consumes one, journaled
                // or not).
                let turn_timing_prep = dialect
                    .turn_flag(crate::acp::dialect::TurnFlag::JournalsTurnTimings)
                    .then(|| {
                        cursor_turn_ord += 1;
                        let text: String = blocks
                            .iter()
                            .filter_map(|b| match b {
                                PromptInputBlock::Text { text } => Some(text.as_str()),
                                _ => None,
                            })
                            .collect();
                        (crate::turn_timings::prompt_hash(&text), cursor_turn_ord)
                    });
                // Keep the user's blocks pristine through previews and
                // cross-client broadcast. Only the final agent-bound prompt
                // receives the machine routing block derived from agent badges.
                let delegation_enabled = state.read().await.delegation_enabled;
                let typed_rewind = rewinds_by_hand(dialect, &*state.read().await, &blocks);
                // The waiting instructions ride ahead of this prompt's own
                // extension frames (deltas D12).
                let extension_frames = crate::acp::ext_launch::with_pending_instructions(
                    &pending_instructions,
                    extension_frames,
                );
                let suffix = crate::acp::prompt_admission::agent_bound_suffix(
                    internal_suffix,
                    extension_frames,
                );
                // What a relay sends again when nothing came of it.
                let input: Option<Vec<PromptInputBlock>> = shell
                    .serves_swaps()
                    .then(|| blocks.iter().chain(&suffix).cloned().collect());
                let prompt_blocks =
                    prepare_agent_bound_prompt(agent_type, blocks, delegation_enabled, suffix);
                if prompt_blocks.is_empty() {
                    // Defensive: the manager rejects empty prompts before the
                    // concurrency gate is set / the command is enqueued (see
                    // `send_prompt_inner`), and `map_prompt_blocks` is 1:1, so an
                    // empty prompt should never reach here. If one ever did, it
                    // would carry no turn-in-flight gate, so just surface the
                    // error and keep the idle loop alive.
                    emit_with_state(
                        state,
                        emitter,
                        AcpEvent::Error {
                            message: "Prompt must contain at least one content block".into(),
                            agent_type: agent_type.to_string(),
                            code: None,
                            details: None,
                            // Recoverable: idle loop continues, awaiting the
                            // next user command. Connection stays alive.
                            terminal: false,
                        },
                    )
                    .await;
                    if !pending_instructions.is_empty() {
                        crate::acp::ext_launch::restore_pending_instructions(
                            state,
                            pending_instructions,
                        )
                        .await;
                    }
                    continue;
                }
                // A prompt the gate admitted while Grok ran a turn of its own
                // (the frontend queues behind that turn; a chat channel or an
                // automation does not). Grok queues this prompt behind its
                // turn, so end the one on screen first — kept as a turn of its
                // own rather than folded into this one's opening. Its stop
                // reason is `cancelled`, but its origin distinguishes it
                // from a cancellation of the newly admitted prompt. Whatever
                // that turn is still asking the user goes with it — otherwise
                // Grok stays parked on a card no one can see, and this prompt
                // waits behind it for good.
                if close_grok_agent_turn(
                    state,
                    emitter,
                    perms,
                    agent_type,
                    &agent_turn_session_id,
                    "cancelled",
                    TurnCompletionOrigin::AgentInitiatedSuperseded,
                    &mut cb_state,
                )
                .await
                {
                    cancel_agent_initiated_turn_asks(delegation_injection, conn_id).await;
                }

                // Kimi Code refuses this prompt until its own turn is over
                // (`turn.agent_busy`), and this turn sends it again then (see
                // `resend_after_kimi_turn`). Meanwhile the rest of Kimi's turn
                // streams into this one, so end the part on screen here, as
                // for Grok above.
                if std::mem::take(&mut kimi_agent_turn) {
                    emit_agent_initiated_turn_end(
                        state,
                        emitter,
                        perms,
                        agent_type,
                        &agent_turn_session_id,
                        "cancelled",
                        TurnCompletionOrigin::AgentInitiatedSuperseded,
                    )
                    .await;
                    cancel_agent_initiated_turn_asks(delegation_injection, conn_id).await;
                }

                // Another attempt of the turn that waited: for everybody but
                // the transcript, that turn just runs on.
                let mut sent_before = false;
                let mut runs_on = false;
                if let Some(attempt) = attempt {
                    sent_before = shell
                        .last_dispatch()
                        .is_some_and(|last| last.op_id == attempt.op_id);
                    if let Some(mirror) = &mirror {
                        let said = crate::acp::user_blocks_from_prompt(&attempt.input);
                        let said = (attempt.op_id.as_str(), said.as_slice());
                        mirror.next_attempt(&attempt.turn, (!sent_before).then_some(said));
                    }
                    let mut s = state.write().await;
                    runs_on = std::mem::replace(&mut s.turn_in_flight, true)
                        && s.status == ConnectionStatus::Prompting;
                }

                // The personal agent's reply to this prompt starts with this
                // prompt's own turn — not at the command, which Grok's turn
                // closed just above can precede — and in the same critical
                // section, so no event of another turn falls in between.
                if !runs_on {
                    emit_with_state_built(state, emitter, |s| {
                        if let Some(token) = reply_token {
                            if s.personal_agent {
                                s.reply_turns.open(token);
                            }
                        }
                        Some(AcpEvent::StatusChanged {
                            status: ConnectionStatus::Prompting,
                        })
                    })
                    .await;
                }
                if let Some(input) = input {
                    shell.note_input(input);
                }

                // Broadcast the user's prompt to cross-client viewers BEFORE
                // issuing the agent request. Emitting here (rather than at the
                // manager enqueue site) guarantees its seq strictly precedes the
                // turn's assistant/status events — viewers apply events in seq
                // order, so otherwise the reply could render above the message.
                // It also means a prompt that is never processed (rejected /
                // dropped) broadcasts nothing. `apply_event` records it as
                // `pending_user_message` so a client attaching mid-turn still
                // renders the user turn from the snapshot.
                if let Some((message_id, blocks)) = user_message {
                    emit_with_state(
                        state,
                        emitter,
                        AcpEvent::UserMessage {
                            message_id,
                            blocks,
                            origin,
                        },
                    )
                    .await;
                }

                // Stamp the journal's turn start AFTER the `UserMessage`
                // broadcast: `apply_in_flight_message_id`'s recency gate
                // compares parsed user-turn timestamps — which the journal
                // upgrade rewrites to this stamp — against the broadcast's
                // application instant (`pending_user_message_started_at`,
                // stored at millisecond precision for exactly this
                // comparison). `emit_with_state` applies the event before
                // returning, so this stamp is never earlier than the gate's
                // threshold and the in-flight user turn stays stampable in
                // the journal-written-but-turn-still-pending window.
                let mut turn_timing_probe = turn_timing_prep.map(|(prompt_sha, ord)| {
                    (crate::turn_timings::now_epoch_ms(), prompt_sha, ord)
                });

                // Clone connection and session ID before entering the
                // select loop so we can send CancelNotification without
                // conflicting with session.read_update()'s mutable borrow.
                let cx = session.connection();
                let sid = session.session_id().clone();
                // External writers (§16.8): someone else wrote the agent's own
                // session file since this connection last saw it (another
                // CLI, a terminal). Told, not synced. No file is named for an
                // ACP session.
                if let Some(seen @ (NativeFileCheck::Changed | NativeFileCheck::Missing)) =
                    shell.check_native_file()
                {
                    tracing::warn!(target: "codeg_lib::acp::connection",
                        "[ACP][{conn_id}] the agent's session file {:?} is {seen:?} since this connection last saw it",
                        shell.native_file()
                    );
                }
                // Record the prompt BEFORE sending, so the transcript's line
                // order matches the wire order even if the agent replies
                // instantly — and awaited, so the replay gate can never see
                // this conversation as transcript-less (see `record_prompt`).
                // One that is sent again is recorded already.
                if !sent_before {
                    record_prompt(agent_type, &sid.0, &prompt_blocks).await;
                }
                // Drain a native reply that finished between the last poll and
                // this user prompt before handing the foreground to the wire.
                if let Some(watch) = &agy_watch {
                    watch.refresh(state, emitter, false).await;
                }
                prompted = true;
                let turn_started_at_ms = crate::acp_transcript::now_epoch_ms();
                tokens.start_turn();
                agent_turn_began_at_ms = None;
                // A sender that must be able to prove later whether this went
                // out records "about to write it" now; refused, the request is
                // never written and the turn ends here — as a rejected one,
                // so every consumer settles it the way they settle a prompt
                // the agent refused.
                let withheld = match (typed_rewind, receipt.as_ref()) {
                    (Some(why), _) => Some(why),
                    (None, Some(receipt)) => receipt.attempted().await.err(),
                    (None, None) => None,
                };
                if let Some(why) = withheld {
                    tracing::warn!(target: "codeg_lib::acp::connection",
                        "[ACP][{conn_id}] a prompt was not written: {why}"
                    );
                    // Extension seam (§7.2): the instructions it carried
                    // wait for the next prompt instead.
                    if !pending_instructions.is_empty() {
                        crate::acp::ext_launch::restore_pending_instructions(
                            state,
                            pending_instructions,
                        )
                        .await;
                    }
                    emit_with_state(
                        state,
                        emitter,
                        AcpEvent::Error {
                            message: format!("The message was not sent: {why}"),
                            agent_type: agent_type.to_string(),
                            code: None,
                            details: None,
                            terminal: false,
                        },
                    )
                    .await;
                    record_turn_end(
                        agent_type,
                        &sid.0,
                        "rejected",
                        turn_started_at_ms,
                        current_session_model_id(state).await,
                        None,
                        None,
                    )
                    .await;
                    drain_permissions_then_emit(
                        perms,
                        state,
                        emitter,
                        AcpEvent::TurnComplete {
                            origin: Default::default(),
                            agents_at_work: false,
                            failure: None,
                            session_id: sid.0.to_string(),
                            stop_reason: "rejected".into(),
                            agent_type: agent_type.to_string(),
                        },
                    )
                    .await;
                    continue;
                }
                let prompt_request = PromptRequest::new(sid.clone(), prompt_blocks);
                // Snapshot the stderr write position BEFORE the request is
                // dispatched. An agent that fails the moment the prompt lands
                // (bad credentials, unknown model) prints its error almost
                // immediately; marking after dispatch would race those lines
                // out of "this turn" and demote the most relevant evidence to a
                // stale-looking `recent` fallback.
                let stderr_mark = stderr_tail.mark();
                // Kept to send again while Kimi Code refuses it for a turn of
                // its own (see `resend_after_kimi_turn`), with the edge each
                // `usage_update` that ends a Kimi turn fires, and a receiver
                // that has seen every edge up to this send.
                let kimi_resend = dialect
                    .turn_flag(crate::acp::dialect::TurnFlag::ResendsWhenBusy)
                    .then(|| prompt_request.clone());
                let (kimi_turn_ended, mut kimi_since_send) = tokio::sync::watch::channel(());
                // The continues this turn has sent Antigravity after a
                // transient failure (see `AntigravityRetry`).
                let mut agy_retry = AntigravityRetry::new();
                // Use Box::pin (heap) instead of tokio::pin! (stack) so the
                // future can be moved into a background task on cancel.
                let retry_stop = CancellationToken::new();
                // The Antigravity CLI gives no receipt for a prompt it admits,
                // and the first prompt after Stop may be refused and re-sent. A
                // steer that reached the CLI between a refusal and the re-send
                // would run ahead of the prompt it was meant to steer, so steers
                // in this turn take the queue fallback and follow it instead.
                let steer_via_queue = after_antigravity_cancel;
                let mut prompt_response: PromptAnswer =
                    if std::mem::take(&mut after_antigravity_cancel) {
                        Box::pin(mid_turn_prompts::prompt_after_antigravity_cancel(
                            cx.clone(),
                            prompt_request,
                            retry_stop.clone(),
                        ))
                    } else {
                        Box::pin(
                            cx.clone()
                                .send_request_to(Agent, prompt_request)
                                .block_task(),
                        )
                    };
                let mut mid_turn = mid_turn_prompts::MidTurnPrompts::default();
                let mut tracked_terminal_tool_calls: HashMap<String, TrackedTerminalToolCall> =
                    HashMap::new();
                let mut terminal_poll_interval = tokio::time::interval(
                    std::time::Duration::from_millis(TERMINAL_POLL_INTERVAL_MS),
                );
                terminal_poll_interval
                    .set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut disconnect_requested = false;
                // Its end is held back: the turn is still open.
                let mut turn_held = false;
                // The agent said that it is over, and then that it runs one of
                // its own. What comes from there on is that one's, and is read
                // once the answer to this prompt has closed this turn.
                let mut said_over = false;
                let mut next_waits = false;
                // What this turn was observed to produce. When an agent reports
                // `EndTurn` having produced no real output, we synthesize an
                // `"empty"` stop reason so the user gets an error toast instead
                // of a confusing `PendingReview` on a blank conversation — and
                // the probe's other fields say *why* it looked empty.
                let mut probe = TurnOutputProbe::new(stderr_mark);
                // For an agent whose answer to the prompt waits for its
                // background work (`TurnFlag::PromptOutlivesReply`): the reply
                // to this prompt began, and when it was over.
                let mut reply_began = false;
                let mut reply_over_at: Option<tokio::time::Instant> = None;
                // The dialect's own per-turn memory (OpenCode's per-call
                // names and inputs, Grok's spawn bookkeeping, say).
                dialect.turn_started(&mut cb_state.dialect_state);
                // Grok's context ring needs the active model's window paired
                // with the cumulative token count riding each update. The
                // dialect resolves it once here (the model can't change
                // mid-turn) so the per-update peek below never touches the
                // state lock. A switch since the last turn changes the
                // denominator, so the live pair is re-keyed to the new window
                // right away rather than leaving the previous model's ring on
                // screen until this turn's first token count.
                let moved_usage =
                    match dialect.turn_window_usage(state, &mut cb_state.dialect_state) {
                        Some(read) => read.await,
                        None => None,
                    };
                if let Some((used, size)) = moved_usage {
                    emit_with_state(state, emitter, AcpEvent::UsageUpdate { used, size }).await;
                }

                // Read updates until turn completes.
                // We must also listen for commands (e.g. RespondPermission)
                // to avoid deadlocking when the agent awaits a permission response.
                loop {
                    // While a dispatch is out, only control commands are
                    // taken and nothing else moves, as when it was awaited
                    // inline (see `in_flight`).
                    let take = Take::when_busy(in_flight.is_some());
                    tokio::select! {
                        // Updates before the response: an agent that writes
                        // its last update right before the response (as
                        // claude-agent-acp does for the replies it writes
                        // itself, `/remote-control`'s among them) delivers
                        // both at once, and the update is queued by the time
                        // the response is ready. Taken the other way round,
                        // the turn would end `empty` and the update land on
                        // the idle loop, where a Claude chunk is dropped.
                        biased;
                        // Only a fork resolves to `Some`, and a fork is sent
                        // between turns.
                        _ = async {
                            match in_flight.as_mut() {
                                Some(dispatching) => dispatching.await,
                                None => std::future::pending().await,
                            }
                        }, if in_flight.is_some() => {
                            in_flight = None;
                        }
                        order = shell.next_order() => match order {
                            // This turn goes with the session, as on a
                            // disconnect.
                            AcpOrder::Release(release) => {
                                shell.begin_release(release);
                                shell.put_back(ConnectionCommand::Disconnect);
                            }
                            AcpOrder::Settled(record, held) => {
                                held_turn.settled(*record, held).await;
                            }
                            AcpOrder::Attempt(_) | AcpOrder::Open(_) => {
                                tracing::warn!(target: "codeg_lib::acp::connection",
                                    "[ACP][{conn_id}] an order that only waits between prompts \
                                     came while one runs"
                                );
                            }
                        },
                        _ = agy_poll.tick(), if agy_watch.is_some() && in_flight.is_none() => {
                            if let Some(watch) = &agy_watch {
                                watch.refresh(state, emitter, true).await;
                            }
                        }
                        update = session.read_update(), if in_flight.is_none() && !next_waits => {
                            // An `Err` is the session's router going away, not one bad
                            // message (see `AgentSession::read_update`): the connection
                            // is gone, and so is any answer to this prompt.
                            let dispatch = match update {
                                Ok(dispatch) => fix_usage_update_nulls(dispatch),
                                Err(e) => return Err(defer_to_connection_report(e).await),
                            };
                            if let Some(id) = mid_turn.echoed_id(&dispatch, &sid) {
                                mid_turn.acknowledge(id, agent_type, &sid).await;
                                continue;
                            }
                            let h = emitter.clone();
                            let st = Arc::clone(state);
                            let runtime = terminal_runtime.clone();
                            let session_id = sid.clone();
                            let cwd_opt = Some(cwd);
                            // A Kimi turn ended — this prompt's, or one this
                            // prompt is waiting out (see `kimi_resend`).
                            match kimi_idle_frame(&dispatch, agent_type) {
                                Some(KimiIdleFrame::Output) => {
                                    reply_began = true;
                                    reply_over_at = None;
                                }
                                Some(KimiIdleFrame::TurnEnd) => {
                                    kimi_turn_tail = false;
                                    kimi_turn_ended.send_replace(());
                                    if reply_began
                                        && dialect.turn_flag(
                                            crate::acp::dialect::TurnFlag::PromptOutlivesReply,
                                        )
                                    {
                                        reply_over_at = Some(tokio::time::Instant::now());
                                    }
                                }
                                None => {}
                            }
                            // A dialect's own turn bookkeeping (ZCode's
                            // billing per busy window, see `zcode_turn`) is
                            // observed in this prompt's drain only: load
                            // replay and idle notifications cannot seed the
                            // next turn.
                            if raw_frame(&dispatch).is_some_and(|frame| {
                                dialect.observe_turn_frame(
                                    &frame,
                                    &sid.0,
                                    &mut cb_state.dialect_state,
                                )
                            }) {
                                continue;
                            }
                            // grok reports `/compact` results on ext methods
                            // that bypass the typed pipeline below and emit a
                            // compaction card/error from `.otherwise`. Count
                            // that as turn output up front (the dispatch is
                            // about to be consumed) so a compaction-only turn
                            // isn't misclassified as `"empty"` at turn end.
                            if grok_ext_notification_is_turn_output(&dispatch, agent_type) {
                                probe.saw_agent_output = true;
                            }
                            // Grok has no `usage_update` channel; its
                            // cumulative token count rides the outer
                            // `_meta` of ordinary updates. Peek it before
                            // the typed pipeline consumes the dispatch
                            // (which drops that `_meta`) so the composer
                            // ring tracks the turn as it streams.
                            let live_usage = raw_frame(&dispatch).and_then(|frame| {
                                dialect.live_usage(&frame, &mut cb_state.dialect_state)
                            });
                            if let Some((used, size)) = live_usage {
                                emit_with_state(
                                    state,
                                    emitter,
                                    AcpEvent::UsageUpdate { used, size },
                                )
                                .await;
                            }
                            // Which prompt this turn is, so the frames it
                            // leaves for the idle loop can't open a turn
                            // there (see `grok_agent_turn_opener`).
                            // The next one can be announced meanwhile.
                            if let Some(turns) = dialect.agent_turns(&mut cb_state.dialect_state) {
                                use crate::acp::dialect::TurnFrame;
                                let frame = raw_frame(&dispatch);
                                match frame.and_then(|frame| dialect.turn_frame(&frame)) {
                                    Some(TurnFrame::PromptId { prompt_id, .. }) => {
                                        turns.note_ended(&prompt_id);
                                    }
                                    Some(TurnFrame::Completed { .. }) => said_over = true,
                                    Some(TurnFrame::Announced { alone: true, .. }) if said_over => {
                                        session.put_back(dispatch);
                                        next_waits = true;
                                        continue;
                                    }
                                    Some(TurnFrame::Announced {
                                        prompt_id, message, ..
                                    }) => {
                                        turns.announce(&prompt_id, message);
                                    }
                                    _ => {}
                                }
                            }
                            // Consumed before the typed pipeline (see
                            // `air_async_task_delta`). Only a SPAWN
                            // counts as this turn's output: a turn whose
                            // only visible result is "I launched a
                            // background job" is not an empty turn, but
                            // a progress/state tick from a task an
                            // EARLIER turn started is not this turn's
                            // work — background frames arrive inside
                            // later turns as a matter of course, and
                            // letting them set the flag would silence
                            // the empty-turn diagnosis for a prompt the
                            // agent really did answer with nothing.
                            if let Some(delta) = air_async_task_delta(&dispatch) {
                                probe.saw_agent_output |= delta.spawned;
                                emit_with_state(
                                    &st,
                                    &h,
                                    AcpEvent::AsyncTask { delta },
                                )
                                .await;
                            } else if let Some(delta) =
                                grok_workflow_task_delta(&dispatch, agent_type)
                            {
                                // Never this turn's output: every Grok frame
                                // restates the run, so a spawn proves
                                // nothing here — the launch's own chunk or
                                // tool call is what counts.
                                emit_with_state(
                                    &st,
                                    &h,
                                    AcpEvent::AsyncTask { delta },
                                )
                                .await;
                            } else if let Some(notice) = session_notice(&dispatch) {
                                // Deliberately does NOT set
                                // `saw_agent_output`. A notice is an
                                // adapter-composed advisory, not
                                // something the model said — upstream
                                // draws the same line, which is why
                                // claude records `Turn.noticeTexts` so
                                // its own result-text fallback can skip
                                // a result that merely repeats one. A
                                // turn whose only output was "a hook
                                // blocked this" IS an empty turn.
                                emit_session_notice(&st, &h, agent_type, notice)
                                    .await;
                            } else if let Some(text) = prompt_suggestion(&dispatch) {
                                // Neither this nor the token count below is
                                // output of the turn.
                                emit_with_state(&st, &h, AcpEvent::PromptSuggestion { text })
                                    .await;
                            } else if tokens.observe(&dispatch) {
                                // Counted; recorded when the turn ends.
                            } else if let Some(event) = raw_frame(&dispatch)
                                .and_then(|frame| dialect.compaction_frame(&frame))
                                .or_else(|| session_compaction_event(&dispatch))
                            {
                                // Compaction, unlike a notice, IS this
                                // turn's work: an auto-compaction is
                                // the whole visible result of the turn
                                // that tripped the context limit, and a
                                // `/compact` turn produces nothing else
                                // at all.
                                probe.saw_agent_output = true;
                                emit_session_compaction(&st, &h, agent_type, sid.0.as_ref(), event)
                                    .await;
                            } else if raw_frame(&dispatch).is_some_and(|frame| {
                                dialect.frame_flag(crate::acp::dialect::FrameFlag::Internal, &frame)
                                    || crate::acp::dialect::codebuddy::frame_is_compact_internal(
                                        &frame,
                                    )
                            }) {
                                // The compaction's own work, not this
                                // turn's output; its divider above is
                                // (CodeBuddy's marker is read for every
                                // agent; see
                                // `crate::acp::dialect::codebuddy::compaction_divider`).
                            } else if let Err(e) = MatchDispatch::new(dispatch)
                                .if_notification(
                                    async |notif: SessionNotification| {
                                        // The agent echoing this prompt back
                                        // with its operation frame is proof
                                        // it got it.
                                        if let Some(receipt) = receipt.as_ref() {
                                            if echoes_operation(&notif.update, &receipt.op_id) {
                                                receipt
                                                    .received(
                                                        crate::acp::prompt_receipt::ReceiptVia::UserMessageEcho,
                                                    )
                                                    .await;
                                            }
                                        }
                                        // Body lives in a named `-> ()`
                                        // function so this closure is
                                        // infallible by construction —
                                        // see `handle_turn_notification`.
                                        handle_turn_notification(
                                            notif,
                                            agent_type,
                                            &st,
                                            &h,
                                            runtime.as_ref(),
                                            &session_id,
                                            cwd_opt,
                                            &mut tracked_terminal_tool_calls,
                                            &mut raw_output_cache,
                                            &mut cb_state,
                                            &mut probe,
                                        )
                                        .await;
                                        Ok(())
                                    },
                                )
                                .await
                                .otherwise(async |dispatch| {
                                    maybe_emit_ext_notification(&st, &h, agent_type, dispatch, &mut cb_state).await;
                                    Ok(())
                                })
                                .await
                            {
                                // Both handler closures are infallible by
                                // construction, so this `Err` can only be a
                                // typed-deserialization failure — i.e. ACP
                                // schema drift. Recorded: an agent whose
                                // output we couldn't read looks identical to
                                // one that said nothing, and the two need
                                // completely different fixes.
                                probe.note_dropped(&e);
                                log_dropped_update(&mut drop_log_throttle, "turn", &e);
                            }
                        }
                        Some(completion) = mid_turn.next(), if !mid_turn.is_empty() && in_flight.is_none() => {
                            if let Some(event) = mid_turn.settle(completion, agent_type, &sid).await {
                                emit_with_state(state, emitter, event).await;
                            }
                        }
                        // A mid-turn prompt can cross the agent's idle boundary and
                        // own a fresh response. Keep pumping its updates and controls.
                        prompt_result = &mut prompt_response, if mid_turn.is_empty() && in_flight.is_none() => {
                            // A continue that waited out its delay (see
                            // `AntigravityRetry`): its answer is only the
                            // decision. Sent from here, the loop's own branch,
                            // so its cut and its request never hold up a Stop.
                            let agy_moved_on_from = match agy_retry.settle() {
                                Some(AntigravityContinue::Send { cut }) => {
                                    if let Some(event) = cut {
                                        emit_with_state(state, emitter, event).await;
                                    }
                                    // The next failure's echo is the
                                    // continued run's own chunk.
                                    probe.antigravity_chunks.clear();
                                    prompt_response = Box::pin(
                                        cx.clone()
                                            .send_request_to(
                                                Agent,
                                                antigravity_continue_request(sid.clone()),
                                            )
                                            .block_task(),
                                    );
                                    continue;
                                }
                                Some(AntigravityContinue::MovedOn { round, cut }) => {
                                    if mid_turn.answered() {
                                        // A steer sent meanwhile answered:
                                        // its answer is the turn's, read as
                                        // any, and the failure's chunk is no
                                        // part of it.
                                        if let Some(event) = cut {
                                            emit_with_state(state, emitter, event).await;
                                        }
                                        None
                                    } else {
                                        Some(round)
                                    }
                                }
                                None => None,
                            };
                            // Kimi Code running a turn of its own — one it
                            // started before showing anything, or a stopped
                            // turn it has not wound down yet — refuses the
                            // prompt without running it. Keep this turn open
                            // (Kimi's output streams into it) and send the
                            // prompt again once that turn has ended: no
                            // receipt yet, as Kimi has not taken it.
                            if let Some(request) = kimi_resend.as_ref() {
                                if prompt_result
                                    .as_ref()
                                    .is_err_and(|e| dialect.refuses_prompt_while_busy(e))
                                {
                                    tracing::info!(target: "codeg_lib::acp::connection", 
                                        "[ACP][{conn_id}] Kimi Code is running a turn of its own; \
                                         sending the prompt again once it ends"
                                    );
                                    if let Some(receipt) = receipt.as_ref() {
                                        receipt.put_off();
                                    }
                                    let since_send = std::mem::replace(
                                        &mut kimi_since_send,
                                        kimi_turn_ended.subscribe(),
                                    );
                                    prompt_response =
                                        resend_after_kimi_turn(cx.clone(), request.clone(), since_send);
                                    continue;
                                }
                                // Answered: no other Kimi turn is left running.
                                kimi_turn_tail = false;
                            }
                            let prompt_result = mid_turn.turn_result(prompt_result);
                            // A rejected prompt is a TURN failure, not a dead
                            // connection: the agent answered, so it is still
                            // there, and the session it answered about is still
                            // addressable. Propagating the error instead (`?`)
                            // unwinds `run_connection` into a terminal `Error` →
                            // `Disconnected`, which kills the agent process,
                            // greys out the composer until a full respawn
                            // finishes, and has the lifecycle worker flip the
                            // conversation row to Cancelled — for a turn that
                            // merely failed. Only the three families
                            // `prompt_rejection_is_terminal` names (see there)
                            // still take that exit.
                            //
                            // ACP's `authRequired` is the rejection with a
                            // client-side answer, so it keeps its own stop
                            // reason and its own localized message: the client
                            // is expected to run its auth flow and come back on
                            // the SAME session. claude-agent-acp 0.74.0 made it
                            // reachable in the ordinary case (through 0.73.0 a
                            // mid-session sign-out settled an AIR client's turn
                            // with a disguised `end_turn` carrying the failure
                            // record; 0.74.0 publishes that record on the update
                            // channel and rejects the prompt as well).
                            // Agent-agnostic on purpose: every agent that answers
                            // -32000 here is asking for credentials, not
                            // reporting a dead process — which is why
                            // `session/load` already treats "Authentication
                            // required" as an expected outcome rather than an
                            // error to surface.
                            //
                            // Every other turn-scoped rejection reports the
                            // agent's OWN words, because they are the actionable
                            // part ("The command \"/mcp\" is not supported in
                            // this mode.") and codeg has no vocabulary for them.
                            // The agent's own answer to THIS request: proof
                            // it got the prompt, whichever way it answered.
                            if let Some(receipt) = receipt.as_ref() {
                                match &prompt_result {
                                    Ok(_) => {
                                        receipt
                                            .received(
                                                crate::acp::prompt_receipt::ReceiptVia::PromptResponse,
                                            )
                                            .await
                                    }
                                    Err(e) if !lost_the_connection(e) => {
                                        receipt
                                            .received(
                                                crate::acp::prompt_receipt::ReceiptVia::PromptRejected,
                                            )
                                            .await
                                    }
                                    Err(_) => {}
                                }
                            }
                            let response = match prompt_result {
                                Ok(response) => response,
                                Err(e) if !prompt_rejection_is_terminal(&e) => {
                                    let provider = state.read().await.launch_provider.clone();
                                    let auth_required = asks_to_sign_in(&e, provider.as_ref());
                                    // Synthesized like `empty`: no `StopReason`
                                    // ever arrives for a rejected prompt, so the
                                    // turn needs a reason of its own.
                                    let reason_str = if auth_required {
                                        "auth_required"
                                    } else {
                                        "rejected"
                                    };
                                    tracing::warn!(target: "codeg_lib::acp::connection", 
                                        "[ACP] session/prompt rejected ({e}); ending the turn \
                                         as {reason_str} and keeping the session"
                                    );
                                    // A Claude usage limit hit before any
                                    // `usage_update` names its window only here.
                                    if let Some(info) =
                                        crate::usage_limits::prompt_error_rate_limit(e.data.as_ref())
                                    {
                                        let (binding, conversation_id) = {
                                            let st = state.read().await;
                                            (st.usage_limits_binding.clone(), st.conversation_id)
                                        };
                                        if let Some(binding) = binding {
                                            crate::usage_limits::observe_claude(
                                                &binding,
                                                conversation_id,
                                                info,
                                                emitter,
                                            );
                                        }
                                    }
                                    if !tracked_terminal_tool_calls.is_empty() {
                                        poll_tracked_terminal_tool_calls(
                                            terminal_runtime.as_ref(),
                                            &sid,
                                            state,
                                            emitter,
                                            &mut tracked_terminal_tool_calls,
                                        )
                                        .await;
                                    }
                                    // A rejection can carry the turn's terminal
                                    // AIR record, as a response does (see
                                    // `rejection_session_failure`). It is the
                                    // report then, in its own words and
                                    // category, and the generic Error would only
                                    // tell the same failure twice.
                                    //
                                    // An agent that sent none gets the record
                                    // its standard error code stands for.
                                    let launch = state.read().await.standard.launch.clone();
                                    let failure = classify_rejection(dialect, &e, launch.as_ref());
                                    note_rejection(agent_type, state, emitter, &failure).await;
                                    let terminal_failure = rejection_session_failure(&e)
                                        .or_else(|| {
                                            rejection_record(
                                                &e,
                                                &failure,
                                                &sid.0,
                                                turn_started_at_ms,
                                            )
                                        });
                                    let mut told: Vec<AcpEvent> = terminal_failure
                                        .iter()
                                        .map(|record| AcpEvent::SessionFailure {
                                            record: record.clone(),
                                        })
                                        .collect();
                                    let reported_by_record = terminal_failure
                                        .as_ref()
                                        .is_some_and(|record| record.severity == "error");
                                    // AIR-capable agents ALSO publish an `access`
                                    // failure record with a `login` action. The
                                    // frontend tells the two as ONE notification,
                                    // the record's, which carries the Sign in
                                    // button; this Error is the only report for
                                    // agents with no AIR.
                                    let err_event = if auth_required {
                                        turn_failure_error_event(
                                            reason_str,
                                            agent_type,
                                            None,
                                        )
                                    } else if reported_by_record {
                                        None
                                    } else {
                                        Some(AcpEvent::Error {
                                            // Through `AcpError::protocol` for
                                            // its sanitizer: an agent's rejection
                                            // can quote a local path, and this
                                            // string is rendered in the UI and
                                            // pushed over the WebSocket.
                                            message: AcpError::protocol(rejection_text(
                                                &e,
                                                &failure,
                                                agent_type,
                                                provider.as_ref(),
                                            ))
                                            .to_string(),
                                            agent_type: agent_type.to_string(),
                                            // No stable code: the payload IS the
                                            // agent's message, so the frontend's
                                            // fallback arm (show it verbatim) is
                                            // the right renderer.
                                            code: None,
                                            details: None,
                                            // The whole point: the connection
                                            // outlives this turn.
                                            terminal: false,
                                        })
                                    };
                                    told.extend(err_event);
                                    // Nobody hears of a turn's end that a relay
                                    // may carry it past.
                                    let held = held_turn
                                        .hold(
                                            perms,
                                            Failed::of_rejection(
                                                failure,
                                                terminal_failure.as_ref(),
                                                launch.as_ref(),
                                                reason_str,
                                                &sid.0,
                                                turn_started_at_ms,
                                                told,
                                            ),
                                        )
                                        .await;
                                    let Err(told) = held else {
                                        turn_held = true;
                                        break;
                                    };
                                    for event in told {
                                        emit_with_state(state, emitter, event).await;
                                    }
                                    // Not journaled (that is `end_turn` only),
                                    // but still recorded: the transcript's turn
                                    // ended here, and omitting it would leave the
                                    // history parser reading the next prompt as a
                                    // continuation of this one.
                                    // What its calls spent before that is
                                    // spent.
                                    let (usage, model) = tokens.finish_turn().unzip();
                                    let model = match model.flatten() {
                                        Some(model) => Some(model),
                                        None => current_session_model_id(state).await,
                                    };
                                    record_turn_end(
                                        agent_type,
                                        &sid.0,
                                        reason_str,
                                        turn_started_at_ms,
                                        model,
                                        usage.as_ref(),
                                        dialect.turn_metrics(&cb_state.dialect_state),
                                    )
                                    .await;
                                    // Same wedge guard as the normal turn exit
                                    // below — see there for why the drain and the
                                    // event must share one critical section.
                                    drain_permissions_then_emit(
                                        perms,
                                        state,
                                        emitter,
                                        AcpEvent::TurnComplete {
                                            origin: Default::default(),
                                            agents_at_work: false,
                                            failure: None,
                                            session_id: sid.0.to_string(),
                                            stop_reason: reason_str.into(),
                                            agent_type: agent_type.to_string(),
                                        },
                                    )
                                    .await;
                                    // Non-`end_turn`, so detach this turn's
                                    // delegation bookkeeping — but leave its
                                    // running children alone: they are
                                    // background work, and the next turn's
                                    // status polls still collect their results.
                                    if let Some(inj) = delegation_injection {
                                        inj.broker.detach_parent_turn(conn_id).await;
                                    }
                                    break;
                                }
                                Err(e) if lost_the_connection(&e) => {
                                    return Err(defer_to_connection_report(e).await)
                                }
                                Err(e) => return Err(e),
                            };
                            // Grok names the prompt on its response as well:
                            // the id this turn's late frames will carry.
                            if let Some(prompt_id) =
                                dialect.response_prompt_id(response.meta.as_ref())
                            {
                                if let Some(turns) =
                                    dialect.agent_turns(&mut cb_state.dialect_state)
                                {
                                    turns.note_ended(&prompt_id);
                                }
                            }
                            // A turn's terminal AIR failure rides on the
                            // response `_meta` (see `response_session_failure`
                            // — the update channel only carries the retry
                            // warnings). Emit it BEFORE `TurnComplete`: the
                            // same-id higher-revision severity-"error" upsert
                            // must land before `apply_event`'s turn-boundary
                            // settle, or the retry warnings it escalates would
                            // be marked recovered while the failure is live.
                            //
                            // Antigravity disguises a failed turn the same way
                            // but says so only as a reply chunk; its trajectory
                            // holds the typed account (see
                            // `antigravity_turn_failure`).
                            let mut terminal_failure =
                                response_session_failure(response.meta.as_ref());
                            if terminal_failure.is_none()
                                && dialect
                                    .turn_flag(crate::acp::dialect::TurnFlag::ReadsTurnFailure)
                                && matches!(response.stop_reason, StopReason::EndTurn)
                            {
                                let rounds =
                                    AntigravityRounds::of_turn(state, &sid.0, turn_started_at_ms)
                                        .await;
                                // A continue that found the session moved on
                                // sent nothing: the turn ends on the failure
                                // it was to continue past, as it would have
                                // without the retry. Whatever ran since (a
                                // woken run, a round another client
                                // prompted) is not this turn's.
                                let round = match (&rounds, agy_moved_on_from) {
                                    (_, Some(round)) => Some(round),
                                    (Some(rounds), None) => rounds.newest_failure().await,
                                    (None, None) => None,
                                };
                                if let (Some(rounds), Some(round)) = (rounds, round) {
                                    // A flake, and the session lives on: the
                                    // turn stays open and the session is asked
                                    // to continue (see `AntigravityRetry`).
                                    if let Some(delay_ms) = agy_retry.next_delay_ms(&round) {
                                        agy_retry.sent += 1;
                                        let attempt = agy_retry.sent;
                                        let max = ANTIGRAVITY_RETRY_SCHEDULE_MS.len();
                                        tracing::info!(target: "codeg_lib::acp::connection",
                                            "[ACP][{conn_id}] Antigravity turn failed transiently \
                                             ({:?}); asking it to continue in {delay_ms} ms \
                                             ({attempt}/{max})",
                                            round.failure.transient
                                        );
                                        let retrying = |echo: Option<&str>| AcpEvent::TurnRetrying {
                                            message: round.failure.text.clone(),
                                            error_status: round
                                                .failure
                                                .transient
                                                .and_then(|t| t.http_status())
                                                .map(i64::from),
                                            attempt: u32::try_from(attempt).ok(),
                                            max_retries: u32::try_from(max).ok(),
                                            retry_delay_ms: Some(delay_ms),
                                            echoed_in_reply: echo.is_some(),
                                            echoed_text: echo
                                                .filter(|echo| *echo != round.failure.text)
                                                .map(str::to_string),
                                        };
                                        // The chunk that told it is no reply
                                        // once the continue goes out: the
                                        // continued run's reply must not follow
                                        // it. Cut then, not now: a continue
                                        // that finds the session moved on ends
                                        // the turn on a failure whose record
                                        // cuts it (just once).
                                        let cut = probe
                                            .told(&round.failure)
                                            .map(|echo| retrying(Some(echo)));
                                        emit_with_state(state, emitter, retrying(None)).await;
                                        prompt_response = agy_retry.wait(
                                            rounds,
                                            round,
                                            cut,
                                            delay_ms,
                                            retry_stop.clone(),
                                        );
                                        continue;
                                    }
                                    if round.failure.transient.is_some() {
                                        tracing::warn!(target: "codeg_lib::acp::connection",
                                            "[ACP][{conn_id}] Antigravity turn failed transiently \
                                             after {} continue(s), or moved on from it; ending \
                                             the turn on the failure",
                                            agy_retry.sent
                                        );
                                    }
                                    terminal_failure =
                                        Some(antigravity_turn_failure(&sid.0, round, &probe));
                                }
                            }
                            // Unless the turn's end is held back below, with
                            // everything that tells of it.
                            let launch = state.read().await.standard.launch.clone();
                            let relayed = terminal_failure
                                .as_ref()
                                .filter(|record| record.severity == "error")
                                .map(|record| classify_record(record, launch.as_ref()))
                                .filter(|failure| held_turn.would_hold(failure));
                            if let Some(record) =
                                terminal_failure.as_ref().filter(|_| relayed.is_none())
                            {
                                emit_with_state(
                                    state,
                                    emitter,
                                    AcpEvent::SessionFailure { record: record.clone() },
                                )
                                .await;
                            }
                            // An agent may compact without a word on the update
                            // channel (Antigravity's `/compact`); only its own
                            // store says so (`AcpDialect::quiet_turn_card`).
                            // That card IS the turn's output, so the turn is
                            // not "empty".
                            if matches!(response.stop_reason, StopReason::EndTurn)
                                && terminal_failure.is_none()
                                && !probe.saw_agent_output
                            {
                                let card = match dialect.quiet_turn_card(
                                    state,
                                    &sid.0,
                                    turn_started_at_ms,
                                ) {
                                    Some(read) => read.await,
                                    None => None,
                                };
                                if let Some(card) = card {
                                    probe.saw_agent_output = true;
                                    emit_with_state(state, emitter, card).await;
                                }
                            }
                            // The dialect's reading of how the turn really
                            // ended, else the agent's own answer.
                            let dialect_reason = dialect.stop_reason(
                                stop_reason_to_str(response.stop_reason),
                                &crate::acp::dialect::StopContext {
                                    meta: response.meta.as_ref(),
                                    last_reply_chunk: probe.last_reply_chunk.as_deref(),
                                    earlier_reply: probe.earlier_reply,
                                    finished: true,
                                },
                            );
                            let dialect_reason = match dialect_reason {
                                None if matches!(response.stop_reason, StopReason::EndTurn) => {
                                    match dialect.unreported_stop(state, &sid.0, turn_started_at_ms)
                                    {
                                        Some(read) => read.await,
                                        None => None,
                                    }
                                }
                                reason => reason,
                            };
                            if !tracked_terminal_tool_calls.is_empty() {
                                poll_tracked_terminal_tool_calls(
                                    terminal_runtime.as_ref(),
                                    &sid,
                                    state,
                                    emitter,
                                    &mut tracked_terminal_tool_calls,
                                )
                                .await;
                            }
                            let raw_reason_str = dialect_reason
                                .unwrap_or_else(|| stop_reason_to_str(response.stop_reason));
                            if let (Some(failure), Some(record)) = (relayed, &terminal_failure) {
                                if let Some(watch) = &agy_watch {
                                    watch.before_turn_complete(state, emitter).await;
                                }
                                let failure_event = AcpEvent::SessionFailure {
                                    record: record.clone(),
                                };
                                let error =
                                    turn_failure_error_event(raw_reason_str, agent_type, None);
                                let held = held_turn
                                    .hold(
                                        perms,
                                        Failed {
                                            failure,
                                            noted: false,
                                            stop_reason: raw_reason_str,
                                            session_id: &sid.0,
                                            started_at_ms: turn_started_at_ms,
                                            events: std::iter::once(failure_event.clone())
                                                .chain(error)
                                                .collect(),
                                        },
                                    )
                                    .await;
                                if held.is_ok() {
                                    turn_held = true;
                                    break;
                                }
                                emit_with_state(state, emitter, failure_event).await;
                            }
                            // Pure: resolves the reason and (for an empty
                            // turn) its diagnosis; every side effect stays
                            // below, in the order this exit needs it.
                            //
                            // Exception: a response carrying a typed terminal
                            // ERROR is a failed turn wearing the adapters'
                            // disguised `end_turn` — its blank output is
                            // explained by the AIR banner, so synthesizing an
                            // "empty" toast on top would misdiagnose a dead
                            // connection as "the agent produced nothing".
                            let (reason_str, empty_report) = if terminal_failure
                                .as_ref()
                                .is_some_and(|record| record.severity == "error")
                            {
                                (raw_reason_str, None)
                            } else {
                                finish_turn_reason(&probe, raw_reason_str, stderr_tail)
                            };
                            emit_turn_failure(
                                state,
                                emitter,
                                reason_str,
                                agent_type,
                                empty_report.as_ref(),
                            )
                            .await;
                            // Clean completions only — a canceled/empty turn
                            // may be unpersisted (see journal_turn_span).
                            if reason_str == "end_turn" {
                                journal_turn_span(&mut turn_timing_probe, conn_id, &sid.0).await;
                            }
                            // ACP has no turn-end notification — the stop
                            // reason arrives here, in the prompt RESPONSE — so
                            // codeg records it for the history parser. Unlike
                            // streamed chunks this one is bound-awaited: a
                            // conversation reopened right after a turn must not
                            // miss its tail.
                            //
                            // The tokens: what the turn's updates added up to,
                            // else the usage on the response, which names its
                            // model in its own way.
                            tokens.observe_process_total(
                                crate::acp::reported_usage::process_total(
                                    agent_type,
                                    response.usage.as_ref(),
                                ),
                            );
                            let (usage, model) = match tokens.finish_turn() {
                                Some((usage, model)) => (Some(usage), model),
                                None => {
                                    let usage = crate::acp::reported_usage::prompt_response_usage(
                                        agent_type,
                                        response.usage.as_ref(),
                                    );
                                    let model = usage.as_ref().and_then(|_| {
                                        crate::acp::reported_usage::reported_model(
                                            response.meta.as_ref(),
                                        )
                                    });
                                    (usage, model)
                                }
                            };
                            let model = match model {
                                Some(model) => Some(model),
                                None => current_session_model_id(state).await,
                            };
                            if reason_str == "end_turn" {
                                note_turn_succeeded(state).await;
                            }
                            record_turn_end(
                                agent_type,
                                &sid.0,
                                reason_str,
                                turn_started_at_ms,
                                model,
                                usage.as_ref(),
                                dialect.turn_metrics(&cb_state.dialect_state),
                            )
                            .await;
                            // Publish task ownership BEFORE TurnComplete lets
                            // tab cleanup and the unattended engines release us.
                            if let Some(watch) = &agy_watch {
                                watch.before_turn_complete(state, emitter).await;
                            }
                            // The turn is over, so any card still parked here
                            // is moot — `TurnComplete` clears
                            // `pending_permission` from the snapshot
                            // unconditionally. Drain and emit as ONE critical
                            // section so the queue can't keep a `showing` id
                            // that no `RespondPermission` will ever match,
                            // which would wedge the queue and stop every LATER
                            // permission on this connection from displaying. A
                            // no-op on the normal path (an agent blocked on
                            // approval does not end its turn). What background
                            // work asks is not moot, and stays.
                            end_turn_over_permissions(
                                perms,
                                state,
                                emitter,
                                agent_type,
                                AcpEvent::TurnComplete {
                                    origin: Default::default(),
                                    agents_at_work: false,
                                    failure: None,
                                    session_id: sid.0.to_string(),
                                    stop_reason: reason_str.into(),
                                    agent_type: agent_type.to_string(),
                                },
                            )
                            .await;
                            // `TurnComplete` has just taken any
                            // `ask_user_question` card off every client, so
                            // decline a question still parked on this
                            // connection: nothing can answer it now, and while
                            // it holds the one-per-connection slot every later
                            // ask is refused. Usually there is none — an agent
                            // blocked in an ask cannot end its turn. Claude Code
                            // 2.1.286 (claude-agent-acp 0.85.0) is what makes it
                            // reachable: a foreground MCP call can move to the
                            // background and keep running past the end of the
                            // turn — after a steer (the Steer arm below declines
                            // first), or after a timeout when the user's
                            // environment sets `CLAUDE_AUTO_BACKGROUND_TASKS`.
                            // Awaited inline, like the Cancel reclaim, so it is
                            // scoped to the turn that just ended. Plan approvals
                            // are not swept: each is a request the agent itself
                            // blocks on, which no adapter moves to the
                            // background.
                            if let Some(inj) = delegation_injection {
                                inj.questions.cancel_questions_by_parent(conn_id).await;
                            }
                            // Detach the ended turn's delegation bookkeeping
                            // whenever it did not end cleanly. The `end_turn`
                            // path needs nothing (its calls were consumed
                            // normally); every other reason (cancelled /
                            // refusal / max_tokens / …) leaves unclaimed
                            // tool_call ids that must be tombstoned so a late
                            // host re-emit cannot mis-bind the next same-key
                            // delegation, and may leave a delegation mid-setup
                            // whose task_id the turn never got (torn down).
                            // The turn's RUNNING children are deliberately
                            // left alone — background work by the
                            // delegate_to_agent contract, collected by the
                            // next turn's status polls.
                            if reason_str != "end_turn" {
                                if let Some(inj) = delegation_injection {
                                    inj.broker.detach_parent_turn(conn_id).await;
                                }
                            }
                            break;
                        }
                        // The reply is over, and the answer to the prompt is
                        // not there yet: the turn ends without it.
                        () = reply_ended(reply_over_at, state, perms), if reply_over_at.is_some() && mid_turn.is_empty() && in_flight.is_none() => {
                            reply_over_at = None;
                            prompt_response = end_of_reply(prompt_response, late_usage.clone());
                        }
                        _ = terminal_poll_interval.tick(), if !tracked_terminal_tool_calls.is_empty() && in_flight.is_none() => {
                            poll_tracked_terminal_tool_calls(
                                terminal_runtime.as_ref(),
                                &sid,
                                state,
                                emitter,
                                &mut tracked_terminal_tool_calls,
                            )
                            .await;
                        }
                        cmd = shell.next_command(take) => {
                            match cmd {
                                Some(ConnectionCommand::RespondPermission {
                                    request_id,
                                    option_id,
                                    origin,
                                    reply,
                                }) => {
                                    let settlement = resolve_permission(
                                        perms, state, emitter, request_id, option_id, origin,
                                    )
                                    .await;
                                    let _ = reply.send(settlement);
                                }
                                Some(ConnectionCommand::RespondPermissionDecision {
                                    request_id,
                                    decision,
                                    reason,
                                    origin,
                                    reply,
                                }) => {
                                    let settled = resolve_permission_decision(
                                        perms.as_ref(),
                                        state,
                                        emitter,
                                        crate::acp::ext_permission::installed_bridge(),
                                        request_id,
                                        decision,
                                        reason,
                                        origin,
                                    )
                                    .await;
                                    let _ = reply.send(settled);
                                }
                                Some(ConnectionCommand::SetMode { mode_id, reply }) => {
                                    shell.note_picked(MODE_OPTION_ID);
                                    late_options.forget(MODE_OPTION_ID);
                                    in_flight = Some(dispatch::set_mode(
                                        cx.clone(),
                                        sid.clone(),
                                        mode_id,
                                        reply,
                                        state,
                                        emitter,
                                        agent_type,
                                    ));
                                }
                                Some(ConnectionCommand::SetConfigOption {
                                    config_id,
                                    value_id,
                                    reply,
                                }) => {
                                    shell.note_picked(&config_id);
                                    late_options.forget(&config_id);
                                    in_flight = Some(dispatch::set_config_option(
                                        cx.clone(),
                                        sid.clone(),
                                        config_id,
                                        value_id,
                                        reply,
                                        state,
                                        emitter,
                                        agent_type,
                                    ));
                                }
                                Some(ConnectionCommand::GoalControl { action, reply }) => {
                                    in_flight = Some(dispatch::goal_control(
                                        cx.clone(),
                                        sid.clone(),
                                        action,
                                        reply,
                                        state,
                                        emitter,
                                        agent_type,
                                    ));
                                }
                                Some(ConnectionCommand::Steer {
                                    note_id: _,
                                    admitted_turns_completed,
                                    blocks,
                                    expect_turns_completed,
                                    extension_frames,
                                    reply,
                                    recorded,
                                }) => {
                                    // Aimed at a turn that is over: the one
                                    // running now is the next, which the
                                    // sender never meant — the idle arm's
                                    // answer, and the caller reroutes it.
                                    let native_steering = {
                                        let s = state.read().await;
                                        let wrong_turn = s.turns_completed != admitted_turns_completed
                                            || expect_turns_completed
                                                .is_some_and(|expect| s.turns_completed != expect);
                                        let unadmitted_follow_up = steer_via_queue
                                            && matches!(s.native_steering, Some(NativeSteering::MidTurnPrompt(_)));
                                        if wrong_turn || unadmitted_follow_up {
                                            let _ = reply.send(Err(AcpError::NoActiveTurn));
                                            continue;
                                        }
                                        s.native_steering
                                    };
                                    // Sent as the loop's dispatch
                                    // (`dispatch::steer`): protocol round-trip
                                    // only, the manager records the note.
                                    //
                                    // A steer while an `ask_user_question` card
                                    // is up answers it declined first. Through
                                    // Claude Code 2.1.284 the steer interrupted
                                    // the blocked MCP call; the CLI's
                                    // `notifications/cancelled` made codeg-mcp
                                    // abandon the ask and the card closed. From
                                    // 2.1.286 (claude-agent-acp 0.85.0) the CLI
                                    // moves the call to the background instead
                                    // and nothing cancels it, so the card would
                                    // stay up only until this turn ends (see
                                    // the turn exit's reclaim) and every new ask
                                    // until then would be refused, the slot
                                    // still taken. claude-agent-acp 0.117.0
                                    // (#1809) steers at priority `next`: the
                                    // CLI moves nothing and takes the steer at
                                    // the next tool boundary, which a blocked
                                    // ask never reaches until someone answers
                                    // it. Declining it here keeps the old
                                    // meaning on every version — redirecting
                                    // the agent drops its question — and the
                                    // agent reads the decline beside the steer.
                                    if let Some(inj) = delegation_injection {
                                        inj.questions.cancel_questions_by_parent(conn_id).await;
                                    }
                                    if let Some(NativeSteering::MidTurnPrompt(adapter)) = native_steering {
                                        let submission = mid_turn_prompts::Submission { blocks, extension_frames, reply, recorded };
                                        mid_turn.send(adapter, &cx, &sid, submission, agent_type).await;
                                        continue;
                                    }
                                    in_flight = Some(dispatch::steer(
                                        cx.clone(),
                                        sid.clone(),
                                        blocks,
                                        extension_frames,
                                        reply,
                                        recorded,
                                        state,
                                        emitter,
                                        agent_type,
                                    ));
                                }
                                Some(ConnectionCommand::StopAsyncTask {
                                    task_id,
                                    reply,
                                }) => {
                                    // Mid-turn is the COMMON case: a background
                                    // task is usually launched by the turn that
                                    // is still running.
                                    dispatch::stop_async_task(cx.clone(), sid.clone(), task_id, reply);
                                }
                                Some(
                                    command @ (ConnectionCommand::Cancel
                                    | ConnectionCommand::StopWork
                                    | ConnectionCommand::CancelTurn { .. }),
                                ) => {
                                    // Aimed at a turn that is over: the one
                                    // running now is another, and is left be.
                                    // Taken, the mark goes in before the
                                    // turn's end below is applied.
                                    if let ConnectionCommand::CancelTurn {
                                        expect_turns_completed,
                                    } = &command
                                    {
                                        let mut s = state.write().await;
                                        if s.turns_completed != *expect_turns_completed {
                                            continue;
                                        }
                                        s.cancel_applied_for_turn = Some(*expect_turns_completed);
                                    }
                                    retry_stop.cancel();
                                    let stop_work =
                                        matches!(command, ConnectionCommand::StopWork);
                                    // Send CancelNotification to agent to stop the current turn
                                    let _ = cx.send_notification_to(
                                        Agent,
                                        CancelNotification::new(sid.clone()),
                                    );
                                    let cancelled_at = tokio::time::Instant::now();
                                    // What Kimi Code streams until the turn
                                    // is over is not a turn of its own.
                                    kimi_turn_tail = dialect
                                        .turn_flag(crate::acp::dialect::TurnFlag::StopLeavesTail);
                                    // Extension host-tool calls still waiting
                                    // their turn are cancelled first, so none
                                    // starts during the terminal cleanup.
                                    if crate::acp::ext_bridge::is_installed() {
                                        host_tool_queue.cancel_pending();
                                    }
                                    // Also terminate any command runtimes created for this
                                    // session so cancellation does not hang on long-running
                                    // terminal tools.
                                    terminal_runtime
                                        .release_all_for_session(sid.0.as_ref())
                                        .await;
                                    tracked_terminal_tool_calls.clear();
                                    // No turn end is recorded here, for ZCode
                                    // as for every agent whose history is
                                    // codeg's transcript: the agent's last
                                    // frames are still on their way and land
                                    // on the idle loop, and a turn end ahead of
                                    // them would make the history parser read
                                    // them as a reply of their own. This
                                    // prompt's turn bookkeeping is observed in
                                    // its drain only and forgotten at the next
                                    // turn start, so a late report never bills
                                    // the next prompt either.
                                    // Also cancel any pending permission requests
                                    // (queued ones included), clearing the card
                                    // that was on screen, and immediately emit
                                    // TurnComplete so the frontend transitions out
                                    // of "prompting" and the user can send new
                                    // messages. Don't wait for the agent -- it may
                                    // be slow to respond or not respond at all.
                                    // One critical section for the same reason as
                                    // the turn-end exits: a request admitted
                                    // between the two would be published and then
                                    // silently un-displayed by TurnComplete,
                                    // wedging the queue. The calls those
                                    // permission requests gated are closed
                                    // here for an agent that leaves them open
                                    // (see `stopped_call_reports`).
                                    drain_permissions_on_stop_then_emit(
                                        perms,
                                        state,
                                        emitter,
                                        agent_type,
                                        AcpEvent::TurnComplete {
                                            origin: Default::default(),
                                            agents_at_work: false,
                                            failure: None,
                                            session_id: sid.0.to_string(),
                                            stop_reason: "cancelled".into(),
                                            agent_type: agent_type.to_string(),
                                        },
                                    )
                                    .await;
                                    // A user Cancel stops the PARENT's
                                    // generation — not its delegated children.
                                    // Detach the dying turn's tool-call
                                    // bookkeeping (tombstone unclaimed ids; a
                                    // re-emit must not mis-bind the next
                                    // same-key delegation) and leave the
                                    // acked children running: they are
                                    // background work by the delegate_to_agent
                                    // contract, their results land in the
                                    // completed-cache, and the next turn's
                                    // status polls collect them. A delegation
                                    // still in its setup window is torn down
                                    // (its task_id never reached the turn).
                                    // What still kills running ones:
                                    // cancel_delegation per task, an explicit
                                    // stop of this connection's work, the
                                    // connection teardown (cancel_by_parent
                                    // at run_connection exit), and the child's
                                    // own terminal turn. An explicit stop
                                    // (`StopWork`) cancels them all here.
                                    if let Some(inj) = delegation_injection {
                                        if stop_work {
                                            inj.broker
                                                .cancel_children_of_parent(conn_id)
                                                .await;
                                        } else {
                                            inj.broker.detach_parent_turn(conn_id).await;
                                        }
                                        // Reclaim any parked `ask_user_question` /
                                        // Grok `exit_plan_mode` approval owned by this
                                        // connection. Unlike `perms` (drained inline
                                        // above), these registries live on the manager
                                        // and are otherwise only drained on full
                                        // connection teardown -- but a turn-scoped
                                        // Cancel keeps the connection alive. Without
                                        // this the entry lingers, and the
                                        // one-pending-per-connection guard in
                                        // `register_{question,plan_approval}` then
                                        // silently rejects the NEXT one on this
                                        // connection (its card never shows). Idempotent
                                        // with the cleanup-guard drain (empty map ->
                                        // no-op); the dropped sender declines the tool /
                                        // replies disconnect, exactly like the
                                        // permission drain above.
                                        inj.questions.cancel_questions_by_parent(conn_id).await;
                                        inj.plan_approvals
                                            .cancel_plan_approvals_by_parent(conn_id)
                                            .await;
                                    }
                                    // Keep awaiting the prompt response, in the
                                    // background: the agent still owes its
                                    // `cancelled` reply, and dropping the pending
                                    // request instead would make the runtime send
                                    // `$/cancel_request` on top of the
                                    // `session/cancel` above — a second
                                    // cancellation of the same turn. For a
                                    // dialect that holds a Stop (CodeBuddy's)
                                    // or refuses a prompt until then
                                    // (OpenCode's) the answer also times the
                                    // hold on the next prompt (see
                                    // `CODEBUDDY_CANCEL_BARRIER`).
                                    after_antigravity_cancel = state.read().await.native_steering
                                        == Some(NativeSteering::MidTurnPrompt(
                                            crate::acp::feedback::MidTurnAdapter::AntigravityCli,
                                        ));
                                    let after_answer = if after_antigravity_cancel
                                        || dialect.turn_flag(
                                            crate::acp::dialect::TurnFlag::RefusesWhileStopping,
                                        )
                                    {
                                        Some(std::time::Duration::ZERO)
                                    } else {
                                        dialect
                                            .turn_flag(crate::acp::dialect::TurnFlag::HoldsCancel)
                                            .then_some(CODEBUDDY_CANCEL_BARRIER)
                                    };
                                    let answered = after_answer.map(|after_answer| {
                                        let (answered, answer) = oneshot::channel();
                                        pending_prompt_cancel = Some(PendingPromptCancel {
                                            after_answer,
                                            cancelled_at,
                                            answered: answer,
                                        });
                                        answered
                                    });
                                    let receipt = receipt.clone();
                                    let drain = mid_turn.drain_cancelled(
                                        Arc::clone(state),
                                        emitter.clone(),
                                        agent_type,
                                        sid.clone(),
                                    );
                                    tokio::spawn(async move {
                                        let (answer, ()) = tokio::join!(prompt_response, drain);
                                        if let Some(answered) = answered {
                                            let _ = answered.send(tokio::time::Instant::now());
                                        }
                                        // The cancelled turn's answer is still
                                        // the agent's answer to this request.
                                        if let (Ok(_), Some(receipt)) = (answer, receipt) {
                                            receipt
                                                .received(
                                                    crate::acp::prompt_receipt::ReceiptVia::PromptResponse,
                                                )
                                                .await;
                                        }
                                    });
                                    break;
                                }
                                Some(ConnectionCommand::Disconnect) | None => {
                                    retry_stop.cancel();
                                    tracing::info!(target: "codeg_lib::acp::connection", 
                                        "[ACP] disconnect requested during prompting; connection_id={conn_id}"
                                    );
                                    let _ = cx.send_notification_to(
                                        Agent,
                                        CancelNotification::new(sid.clone()),
                                    );
                                    // Extension host-tool calls still waiting
                                    // their turn are cancelled first, so none
                                    // starts during the terminal cleanup.
                                    if crate::acp::ext_bridge::is_installed() {
                                        host_tool_queue.cancel_pending();
                                    }
                                    terminal_runtime
                                        .release_all_for_session(sid.0.as_ref())
                                        .await;
                                    tracked_terminal_tool_calls.clear();
                                    drain_permissions(perms, state, emitter).await;
                                    disconnect_requested = true;
                                    break;
                                }
                                Some(ConnectionCommand::Rewind { reply, .. }) => {
                                    // A rewind needs the turn to have ended
                                    // (the adapters refuse with `busy` too).
                                    // Reply — never drop — so the manager's
                                    // await cannot hang on the oneshot.
                                    let _ = reply.send(Err(AcpError::TurnInProgress));
                                }
                                Some(ConnectionCommand::Prompt { .. }) => {
                                    // Tripwire, not a user-facing case. The
                                    // `turn_in_flight` gate in `send_prompt_inner`
                                    // rejects a second prompt BEFORE it is ever
                                    // enqueued, so a `Prompt` reaching this mid-turn
                                    // command handler means an ungated sender slipped
                                    // past the gate (a broken invariant) — surface it
                                    // at `warn` instead of letting the `_ => {}` below
                                    // swallow it silently.
                                    tracing::warn!(target: "codeg_lib::acp::connection", 
                                        connection_id = %conn_id,
                                        "[ACP] in-turn Prompt DROPPED — the turn_in_flight gate should have rejected this"
                                    );
                                }
                                _ => {}
                            }
                        }
                    }
                }
                // What the turn wrote to the agent's own session file is the
                // connection's own writing, not another writer's.
                shell.refresh_native_file();

                if disconnect_requested {
                    tracing::info!(target: "codeg_lib::acp::connection", 
                        "[ACP] closing connection loop after disconnect; connection_id={conn_id}"
                    );
                    break;
                }

                if !turn_held {
                    emit_with_state(
                        state,
                        emitter,
                        AcpEvent::StatusChanged {
                            status: ConnectionStatus::Connected,
                        },
                    )
                    .await;
                }
            }
            Some(ConnectionCommand::RespondPermission {
                request_id,
                option_id,
                origin,
                reply,
            }) => {
                let settlement =
                    resolve_permission(perms, state, emitter, request_id, option_id, origin).await;
                let _ = reply.send(settlement);
            }
            Some(ConnectionCommand::RespondPermissionDecision {
                request_id,
                decision,
                reason,
                origin,
                reply,
            }) => {
                let settled = resolve_permission_decision(
                    perms.as_ref(),
                    state,
                    emitter,
                    crate::acp::ext_permission::installed_bridge(),
                    request_id,
                    decision,
                    reason,
                    origin,
                )
                .await;
                let _ = reply.send(settled);
            }
            Some(ConnectionCommand::SetMode { mode_id, reply }) => {
                shell.note_picked(MODE_OPTION_ID);
                late_options.forget(MODE_OPTION_ID);
                in_flight = Some(dispatch::set_mode(
                    session.connection(),
                    session.session_id().clone(),
                    mode_id,
                    reply,
                    state,
                    emitter,
                    agent_type,
                ));
            }
            Some(ConnectionCommand::SetConfigOption {
                config_id,
                value_id,
                reply,
            }) => {
                shell.note_picked(&config_id);
                late_options.forget(&config_id);
                in_flight = Some(dispatch::set_config_option(
                    session.connection(),
                    session.session_id().clone(),
                    config_id,
                    value_id,
                    reply,
                    state,
                    emitter,
                    agent_type,
                ));
            }
            Some(ConnectionCommand::GoalControl { action, reply }) => {
                in_flight = Some(dispatch::goal_control(
                    session.connection(),
                    session.session_id().clone(),
                    action,
                    reply,
                    state,
                    emitter,
                    agent_type,
                ));
            }
            Some(ConnectionCommand::Steer { reply, .. }) => {
                // Steering only means something for a RUNNING turn. Reply —
                // never drop — so the manager's shielded task can't hang on
                // the oneshot; the caller falls back to a normal prompt (the
                // same reroute the frontend already has for a turn-end race).
                let _ = reply.send(Err(AcpError::NoActiveTurn));
            }
            Some(ConnectionCommand::StopAsyncTask { task_id, reply }) => {
                // Unlike Steer, this is NOT turn-scoped: background work
                // outlives the turn that launched it, and stopping it between
                // turns is exactly what the button is for.
                dispatch::stop_async_task(
                    session.connection(),
                    session.session_id().clone(),
                    task_id,
                    reply,
                );
            }
            Some(ConnectionCommand::Rewind {
                cursor_id, reply, ..
            }) => {
                if !state.read().await.rewind_supported {
                    let _ = reply.send(Err(AcpError::protocol(
                        "This agent does not support editing a sent message".to_string(),
                    )));
                    continue;
                }
                let sid = session.session_id().clone();
                tracing::info!(target: "codeg_lib::acp::connection", 
                    "[ACP] Rewinding session_id={} cursor_id={cursor_id}",
                    sid.0
                );
                in_flight = Some(dispatch::rewind(
                    session.connection(),
                    sid,
                    cursor_id,
                    reply,
                    state,
                    emitter,
                    agent_type,
                ));
            }
            // No prompt turn runs: the one it was aimed at is over, or waits to
            // go on.
            Some(command @ ConnectionCommand::CancelTurn { .. }) => {
                if shell.holds_turn() {
                    held_turn.stop(command).await;
                }
            }
            Some(command @ (ConnectionCommand::Cancel | ConnectionCommand::StopWork)) => {
                let stop_work = matches!(command, ConnectionCommand::StopWork);
                if shell.holds_turn() {
                    held_turn.stop(command).await;
                }
                let cx = session.connection();
                let sid = session.session_id().clone();
                let _ = cx.send_notification_to(Agent, CancelNotification::new(sid.clone()));
                // Extension host-tool calls still waiting their turn are
                // cancelled first, so none starts during the terminal cleanup.
                if crate::acp::ext_bridge::is_installed() {
                    host_tool_queue.cancel_pending();
                }
                terminal_runtime
                    .release_all_for_session(sid.0.as_ref())
                    .await;
                // The Stop button on a turn Grok is running on its own ends it
                // now, like the mid-turn Cancel does — without waiting on the
                // agent's own `turn_completed`, which the closed turn then
                // ignores. That is the one idle turn with a `TurnComplete`.
                let closed_agent_turn = close_grok_agent_turn(
                    state,
                    emitter,
                    perms,
                    agent_type,
                    &agent_turn_session_id,
                    "cancelled",
                    TurnCompletionOrigin::AgentInitiated,
                    &mut cb_state,
                )
                .await;
                // Kimi Code ignores `session/cancel` for a turn of its own and
                // runs it to the end, so the Stop ends only what is on screen;
                // the rest of that turn opens no new one.
                let closed_kimi_turn = std::mem::take(&mut kimi_agent_turn);
                if closed_kimi_turn {
                    kimi_turn_tail = true;
                    emit_agent_initiated_turn_end(
                        state,
                        emitter,
                        perms,
                        agent_type,
                        &agent_turn_session_id,
                        "cancelled",
                        TurnCompletionOrigin::AgentInitiated,
                    )
                    .await;
                }
                // Otherwise, unlike the mid-turn Cancel branch, this one does NOT
                // emit `TurnComplete` (there is no turn), so nothing else would ever
                // clear the on-screen permission card — before the compensating
                // `PermissionResolved` inside `drain_permissions`, an idle Cancel
                // left a card up on every client with its responder already
                // cancelled (clicking it did nothing) and pinned a work task at
                // `awaiting_input` forever, because `PermissionResolved` was only
                // emitted from the `RespondPermission` path.
                drain_permissions(perms, state, emitter).await;
                // Cancel between prompts: same turn-scoped detach as the inner
                // Cancel handler — tombstone the dying turn's unclaimed
                // tool_call ids, tear down setups still in flight, leave
                // acked delegated children running. The
                // connection stays alive, so keep the parent's `consumed`
                // memory (a re-emit must not mis-bind the next same-key
                // delegation). An explicit stop (`StopWork`) cancels the
                // children instead.
                if let Some(inj) = delegation_injection {
                    if stop_work {
                        inj.broker.cancel_children_of_parent(conn_id).await;
                    } else {
                        inj.broker.detach_parent_turn(conn_id).await;
                    }
                }
                if closed_agent_turn || closed_kimi_turn {
                    cancel_agent_initiated_turn_asks(delegation_injection, conn_id).await;
                }
            }
            Some(ConnectionCommand::Fork {
                fork_point,
                extensions,
                reply,
            }) => {
                if !supports_fork {
                    let _ = reply.send(Err(AcpError::protocol(
                        "This agent does not support session/fork".to_string(),
                    )));
                    continue;
                }
                // The manager's between-turns check reads `turn_in_flight`,
                // which detached turns never set. Don't leave one open on the
                // session we are forking away from.
                let agent_turn_open = dialect
                    .agent_turns(&mut cb_state.dialect_state)
                    .is_some_and(|turns| turns.open().is_some());
                if agent_turn_open {
                    let _ = reply.send(Err(AcpError::TurnInProgress));
                    continue;
                }
                let cx = session.connection();
                let sid = session.session_id().clone();
                let inherited_mode_id =
                    live_mode_for_fork(&*state.read().await, session.modes().as_ref());
                tracing::info!(target: "codeg_lib::acp::connection", 
                    "[ACP] Sending session/fork for session_id={} cwd={} fork_point={:?}",
                    sid.0,
                    cwd,
                    fork_point.as_ref().map(|p| &p.message_id)
                );
                in_flight = Some(dispatch::fork(
                    cx,
                    sid,
                    fork_point,
                    extensions,
                    reply,
                    inherited_mode_id,
                    agent_type,
                    conn_id,
                    cwd,
                    mcp_servers,
                    state,
                    emitter,
                ));
            }
            Some(ConnectionCommand::Disconnect) | None => {
                // Extension seam (§7.5): the connection is being let go, and
                // the caller releases the session's terminals next — no
                // host-tool call still waiting for its turn starts meanwhile.
                if crate::acp::ext_bridge::is_installed() {
                    host_tool_queue.close();
                }
                break;
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests;
