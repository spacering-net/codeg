//! claude driver: `transport` (task D6).
//!
//! One `claude` process per session, spoken to in stream-json (DESIGN §3.3):
//! JSONL both ways over its stdio ([`crate::driver::framing`], lines of up to
//! [`MAX_LINE_BYTES`], LF only), started and ended through
//! [`crate::driver::process`].
//!
//! - [`ClaudeSpawner`] starts the process for a [`ClaudeLaunch`] and hands
//!   back its pipes ([`ClaudeIo`]); [`ProcessSpawner`] is the real one,
//!   `memory::MemorySpawner` (tests) an in-memory duplex.
//! - [`Transport`] owns the pipes: one writer task fed by an [`Outbox`] (so a
//!   caller that gives up half-way never tears a line), one reader task that
//!   classifies every stdout line into a [`StdoutFrame`] and hands it to the
//!   session's [`FrameRouter`] in order, and the shutdown:
//!   [`CLAUDE_SHUTDOWN`] (close stdin → 2 s → `SIGTERM` → 5 s → `SIGKILL`).
//! - When the process is gone the reader reports it once
//!   ([`FrameRouter::on_exit`]); the router fails what still waits on it.
//!
//! The frame types are hand-written serde over the fields the 2.1.352 bundle
//! (Agent SDK 0.3.353 `sdk.d.ts`) and the P6a recordings use, typed only as
//! far as the turn, request and option layers need. Every message keeps its
//! raw JSON ([`StreamMessage::raw`]) for the record accumulator, and anything
//! unknown passes through as [`MessageKind::Unknown`] /
//! [`SystemMessage::Other`] rather than failing the stream.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::acp::stderr_tail::StderrTail;
use crate::driver::framing::{FrameError, JsonlReader, JsonlWriter};
use crate::driver::process::{self, ShutdownPolicy};

use super::launch::ClaudeLaunch;
use super::lock;

/// The longest line read from the CLI. A tool result's line carries what the
/// tool read twice, in base64 (once for the model, once as the tool's own
/// result), and the CLI reads PDFs of up to 20 MB: about 54 MB of line.
const MAX_LINE_BYTES: usize = 64 * 1024 * 1024;

/// How a Claude process is ended (§3.3): close stdin, give it 2 s, `SIGTERM`
/// the group, 5 s more, then kill it.
pub const CLAUDE_SHUTDOWN: ShutdownPolicy =
    ShutdownPolicy::close_stdin_then_terminate(Duration::from_secs(2), Duration::from_secs(5));

/// How long the writer may take to hand over what is queued once the
/// transport closes, before stdin is closed under it.
const STDIN_FLUSH_GRACE: Duration = Duration::from_secs(1);

/// How long the reader goes on reading stdout once the process has exited,
/// for what it wrote last: stdout may stay open after the exit (a process it
/// started still holds it), so the end is reported after this at the
/// latest.
pub const EXIT_DRAIN: Duration = Duration::from_millis(500);

pub type BoxedRead = Box<dyn AsyncRead + Send + Unpin>;
pub type BoxedWrite = Box<dyn AsyncWrite + Send + Unpin>;

// ---------------------------------------------------------------------------
// Spawning.
// ---------------------------------------------------------------------------

/// The running process, as the transport sees it.
pub trait ClaudeChild: Send {
    /// A future for its exit code (`None`: killed by a signal, or the exit
    /// couldn't be observed). Cheap; can be taken any number of times.
    fn exited(&self) -> BoxFuture<'static, Option<i32>>;

    /// Run [`CLAUDE_SHUTDOWN`] and wait for the exit. The transport has
    /// dropped stdin already, which is the first step.
    fn shutdown(self: Box<Self>) -> BoxFuture<'static, Option<i32>>;
}

/// A started process's pipes.
pub struct ClaudeIo {
    pub stdin: BoxedWrite,
    pub stdout: BoxedRead,
    /// Its stderr, redacted as it is written.
    pub stderr: Arc<StderrTail>,
    pub child: Box<dyn ClaudeChild>,
}

/// Starts Claude for a launch.
pub trait ClaudeSpawner: Send + Sync {
    /// Start `launch` (its files are on disk already).
    fn spawn(&self, launch: &ClaudeLaunch) -> std::io::Result<ClaudeIo>;
}

/// The real spawner: [`process::spawn`] with [`CLAUDE_SHUTDOWN`], stderr
/// pumped into a [`StderrTail`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessSpawner;

impl ClaudeSpawner for ProcessSpawner {
    fn spawn(&self, launch: &ClaudeLaunch) -> std::io::Result<ClaudeIo> {
        let mut child = process::spawn(&launch.spec, CLAUDE_SHUTDOWN)?;
        let missing = |pipe: &str| {
            std::io::Error::other(format!(
                "{}: no {pipe} pipe",
                launch.spec.program.display()
            ))
        };
        let stdin = child.stdin.take().ok_or_else(|| missing("stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| missing("stdout"))?;
        let tail = Arc::new(StderrTail::new());
        if let Some(stderr) = child.stderr.take() {
            let sink = Arc::clone(&tail);
            // What `pump_stderr` keeps for an exit report goes unused: the
            // redacted tail is what a failure message quotes.
            drop(process::pump_stderr(
                stderr,
                Some(Arc::new(move |line: &str| sink.push(line))),
            ));
        }
        Ok(ClaudeIo {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            stderr: tail,
            child: Box::new(SpawnedChild(child)),
        })
    }
}

struct SpawnedChild(process::ChildProcess);

impl ClaudeChild for SpawnedChild {
    fn exited(&self) -> BoxFuture<'static, Option<i32>> {
        let exit = self.0.exit_status();
        Box::pin(async move { exit.await.and_then(|status| status.code()) })
    }

    fn shutdown(self: Box<Self>) -> BoxFuture<'static, Option<i32>> {
        let child = self.0;
        Box::pin(async move { child.shutdown().await.and_then(|status| status.code()) })
    }
}

// ---------------------------------------------------------------------------
// Frames.
// ---------------------------------------------------------------------------

/// One stdout line, classified.
#[derive(Debug, Clone, PartialEq)]
pub enum StdoutFrame {
    /// A control request the CLI sends Codeg (`can_use_tool`,
    /// `hook_callback`, `elicitation`, …).
    ControlRequest(IncomingControlRequest),
    /// The answer to one of Codeg's control requests (or the CLI's echo of
    /// an answer Codeg sent).
    ControlResponse(ControlResponse),
    /// The CLI no longer needs the answer to a request it sent.
    ControlCancel { request_id: String },
    /// A heartbeat; ignored.
    KeepAlive,
    /// Everything else: conversation, stream and session messages.
    Message(StreamMessage),
}

/// A control request from the CLI. `request` is the inner object as sent,
/// `subtype` included.
#[derive(Debug, Clone, PartialEq)]
pub struct IncomingControlRequest {
    pub request_id: String,
    pub subtype: String,
    pub request: Value,
}

/// A control response.
#[derive(Debug, Clone, PartialEq)]
pub struct ControlResponse {
    pub request_id: String,
    pub outcome: ControlOutcome,
    /// The inner `response` object as sent: besides the payload, an
    /// `initialize` answer carries `pending_permission_requests` and its
    /// siblings here.
    pub envelope: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ControlOutcome {
    /// `subtype: success`; the payload (`{}` when the request is merely
    /// acknowledged).
    Success(Value),
    /// `subtype: error`.
    Error {
        error: String,
        /// Why it was refused, when the CLI says (`not_first_party`, …).
        refusal_cause: Option<String>,
    },
}

/// A message that isn't part of the control protocol. `raw` is the line as
/// the CLI wrote it; `kind` the typed view of it.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamMessage {
    pub kind: MessageKind,
    pub raw: Value,
}

/// The typed view of a [`StreamMessage`], by its `type`.
#[derive(Debug, Clone, PartialEq)]
pub enum MessageKind {
    System(Box<SystemMessage>),
    StreamEvent(StreamEventMessage),
    Assistant(AssistantMessage),
    User(UserMessage),
    Result(Box<ResultMessage>),
    CommandLifecycle(CommandLifecycle),
    /// `rate_limit_event` (D9 reads `raw.rate_limit_info`).
    RateLimit,
    /// `prompt_suggestion` (D8 reads `raw.suggestion`).
    PromptSuggestion,
    ToolProgress,
    ToolUseSummary,
    AuthStatus,
    ConversationReset,
    ActiveGoal,
    /// A type this driver doesn't know, or a known one that didn't decode.
    Unknown,
}

/// `type: system`, by `subtype`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum SystemMessage {
    Init(SystemInit),
    Status(SystemStatus),
    SessionStateChanged(SessionStateChanged),
    ApiRetry(ApiRetry),
    TaskStarted(TaskEvent),
    TaskUpdated(TaskEvent),
    TaskProgress(TaskEvent),
    TaskNotification(TaskEvent),
    BackgroundTasksChanged(BackgroundTasksChanged),
    CompactBoundary(SystemNote),
    ThinkingTokens(SystemNote),
    BridgeState(SystemNote),
    ModelRefusalFallback(SystemNote),
    ModelRefusalNoFallback(SystemNote),
    LocalCommandOutput(SystemNote),
    HookStarted(SystemNote),
    HookProgress(SystemNote),
    HookResponse(SystemNote),
    CommandsChanged(SystemNote),
    Notification(SystemNote),
    Informational(SystemNote),
    PermissionDenied(SystemNote),
    ElicitationComplete(SystemNote),
    FilesPersisted(SystemNote),
    MemoryRecall(SystemNote),
    MirrorError(SystemNote),
    PluginInstall(SystemNote),
    ControlRequestProgress(SystemNote),
    WorkerShuttingDown(SystemNote),
    SessionWritesLost(SystemNote),
    UiLog(SystemNote),
    /// A subtype this driver doesn't know (`raw.subtype` names it).
    #[serde(other)]
    Other,
}

/// A system message read only through `raw`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SystemNote {
    pub uuid: Option<String>,
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SystemInit {
    pub uuid: Option<String>,
    pub session_id: Option<String>,
    pub cwd: Option<String>,
    pub model: Option<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(rename = "permissionMode")]
    pub permission_mode: Option<String>,
    pub claude_code_version: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub slash_commands: Vec<String>,
    /// The prompts this turn consumes (`null` for a turn the CLI started).
    pub user_message_uuids: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SystemStatus {
    pub uuid: Option<String>,
    pub session_id: Option<String>,
    /// `requesting`, `compacting`, … (`null` when it ends).
    pub status: Option<String>,
    pub user_message_uuids: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SessionStateChanged {
    pub uuid: Option<String>,
    pub session_id: Option<String>,
    /// `idle`, `running`, `requires_action`.
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ApiRetry {
    pub uuid: Option<String>,
    pub session_id: Option<String>,
    pub attempt: Option<u32>,
    pub max_retries: Option<u32>,
    pub retry_delay_ms: Option<u64>,
    pub error_status: Option<u16>,
    pub error: Option<Value>,
    /// A parked usage limit (≥2.1.348: `resets_at`, `rate_limit_type`).
    pub usage_limit: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TaskEvent {
    pub uuid: Option<String>,
    pub session_id: Option<String>,
    pub task_id: Option<String>,
    pub tool_use_id: Option<String>,
    pub run_id: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct BackgroundTasksChanged {
    pub uuid: Option<String>,
    pub session_id: Option<String>,
    #[serde(default)]
    pub tasks: Vec<Value>,
}

/// `type: stream_event`: one Messages API stream event.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StreamEventMessage {
    pub uuid: Option<String>,
    pub session_id: Option<String>,
    pub event: StreamEvent,
    pub parent_tool_use_id: Option<String>,
    pub api_message_id: Option<String>,
    /// Blocks of this message the CLI dropped (a retry, an interrupt); they
    /// never get an `assistant` frame and are retracted (§16.1, L3).
    pub abandoned_blocks: Option<AbandonedBlocks>,
    pub user_message_uuid: Option<String>,
    pub user_message_uuids: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AbandonedBlocks {
    pub api_message_id: Option<String>,
    pub from_block_index: u32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    MessageStart {},
    ContentBlockStart { index: u32, content_block: Value },
    ContentBlockDelta { index: u32, delta: Value },
    ContentBlockStop { index: u32 },
    MessageDelta { delta: Value },
    MessageStop {},
    #[serde(other)]
    Other,
}

/// `type: assistant`; the message itself is `raw.message`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AssistantMessage {
    pub uuid: Option<String>,
    pub session_id: Option<String>,
    pub parent_tool_use_id: Option<String>,
    pub user_message_uuid: Option<String>,
    #[serde(default)]
    pub is_api_error_message: bool,
    pub error: Option<Value>,
}

/// `type: user`; the message itself is `raw.message`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct UserMessage {
    pub uuid: Option<String>,
    pub session_id: Option<String>,
    pub parent_tool_use_id: Option<String>,
    /// The echo of a message Codeg sent (`--replay-user-messages`).
    #[serde(default, rename = "isReplay")]
    pub is_replay: bool,
    #[serde(default, rename = "isSynthetic")]
    pub is_synthetic: bool,
    pub priority: Option<String>,
    pub origin: Option<Value>,
}

/// `type: result`: a turn's verdict.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ResultMessage {
    pub uuid: Option<String>,
    pub session_id: Option<String>,
    /// `success`, `error_during_execution`, `error_max_turns`, …
    pub subtype: String,
    #[serde(default)]
    pub is_error: bool,
    pub terminal_reason: Option<String>,
    pub stop_reason: Option<String>,
    pub result: Option<String>,
    #[serde(default)]
    pub errors: Vec<String>,
    pub num_turns: Option<u64>,
    /// The prompt (or steer) this root result settles; `null` for a turn the
    /// CLI started itself.
    pub user_message_uuid: Option<String>,
    pub user_message_uuids: Option<Vec<String>>,
    /// Set on the result a run writes before it exits on a known startup
    /// failure (`resume_target_not_found`, …), ahead of any `initialize`
    /// answer (§16.9).
    pub startup_failure_reason: Option<String>,
    pub resume_failed: Option<bool>,
    pub origin: Option<Value>,
    pub parent_tool_use_id: Option<String>,
    pub api_error_status: Option<Value>,
    pub permission_denials: Option<Vec<Value>>,
    pub credential_expires_at: Option<Value>,
}

/// `type: command_lifecycle`: what became of a uuid-stamped prompt.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CommandLifecycle {
    pub uuid: Option<String>,
    pub session_id: Option<String>,
    pub command_uuid: String,
    pub state: LifecycleState,
    #[serde(default)]
    pub idle: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    Queued,
    Started,
    Completed,
    Cancelled,
    #[serde(other)]
    Other,
}

/// Classify one stdout line.
pub fn classify(value: Value) -> StdoutFrame {
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "control_request" => match IncomingControlRequest::from_frame(&value) {
            Some(request) => StdoutFrame::ControlRequest(request),
            None => StdoutFrame::Message(unknown(value)),
        },
        "control_response" => match control_response(&value) {
            Some(response) => StdoutFrame::ControlResponse(response),
            None => StdoutFrame::Message(unknown(value)),
        },
        "control_cancel_request" => match value.get("request_id").and_then(Value::as_str) {
            Some(request_id) => StdoutFrame::ControlCancel {
                request_id: request_id.to_string(),
            },
            None => StdoutFrame::Message(unknown(value)),
        },
        "keep_alive" => StdoutFrame::KeepAlive,
        _ => StdoutFrame::Message(StreamMessage::parse(value)),
    }
}

fn unknown(raw: Value) -> StreamMessage {
    StreamMessage {
        kind: MessageKind::Unknown,
        raw,
    }
}

impl IncomingControlRequest {
    /// A `control_request` frame (`{type, request_id, request}`), as on
    /// stdout or in an `initialize` answer's `pending_*_requests`.
    pub fn from_frame(value: &Value) -> Option<Self> {
        let request_id = value.get("request_id")?.as_str()?.to_string();
        let request = value.get("request")?;
        let subtype = request.get("subtype")?.as_str()?.to_string();
        Some(Self {
            request_id,
            subtype,
            request: request.clone(),
        })
    }
}

fn control_response(value: &Value) -> Option<ControlResponse> {
    let envelope = value.get("response")?;
    let request_id = envelope.get("request_id")?.as_str()?.to_string();
    let outcome = match envelope.get("subtype")?.as_str()? {
        "success" => ControlOutcome::Success(
            envelope
                .get("response")
                .cloned()
                .unwrap_or_else(|| Value::Object(Default::default())),
        ),
        "error" => ControlOutcome::Error {
            error: envelope
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            refusal_cause: envelope
                .get("refusal_cause")
                .and_then(Value::as_str)
                .map(str::to_string),
        },
        _ => return None,
    };
    Some(ControlResponse {
        request_id,
        outcome,
        envelope: envelope.clone(),
    })
}

/// Subtypes of `system` the CLI (2.1.353) can write that the SDK doesn't
/// name: for claude.ai and the CLI's own screen, with nothing to show here.
const INTERNAL_SUBTYPES: &[&str] = &[
    "cloud_session_delta",
    "peer_message_hold",
    "per_turn_effort_changed",
    "permission_check_status",
    "post_turn_summary",
    "quick_reply",
    "session_metadata",
    "session_title_changed",
    "shell_cwd",
    "slack_tag_title",
    "task_summary",
    "turn_preempted",
    "vcs_state_changed",
];

/// Events of a Messages API stream that say nothing about the answer.
const IDLE_STREAM_EVENTS: &[&str] = &["error", "ping"];

impl StreamMessage {
    /// The name of what this version of Codeg doesn't know about the message,
    /// or can't read any more (`drivers::unknown`).
    pub fn news(&self) -> Option<String> {
        let text = |at: &str| self.raw.pointer(at).and_then(Value::as_str);
        let kind = text("/type").unwrap_or("a message without a type");
        let subtype = text("/subtype").unwrap_or("without a subtype");
        match &self.kind {
            MessageKind::Unknown if kind == "system" => Some(format!("system {subtype}")),
            MessageKind::Unknown => Some(kind.to_string()),
            MessageKind::System(system) if **system == SystemMessage::Other => {
                (!INTERNAL_SUBTYPES.contains(&subtype)).then(|| format!("system {subtype}"))
            }
            MessageKind::StreamEvent(message) if message.event == StreamEvent::Other => {
                let event = text("/event/type").unwrap_or("without a type");
                (!IDLE_STREAM_EVENTS.contains(&event)).then(|| format!("stream event {event}"))
            }
            _ => None,
        }
    }

    /// The typed view of `raw`; [`MessageKind::Unknown`] when its type is
    /// unknown or it doesn't decode as that type.
    pub fn parse(raw: Value) -> Self {
        fn typed<'a, T: Deserialize<'a>>(
            raw: &'a Value,
            wrap: fn(T) -> MessageKind,
        ) -> MessageKind {
            match T::deserialize(raw) {
                Ok(message) => wrap(message),
                Err(_) => {
                    // serde's message can quote a value from the line, so
                    // only the type is logged.
                    let kind = raw.get("type").and_then(Value::as_str).unwrap_or("");
                    tracing::debug!(
                        target: "codeg_lib::drivers::claude::transport",
                        "[claude] a {kind:?} message didn't decode; passed through as unknown"
                    );
                    MessageKind::Unknown
                }
            }
        }
        let kind = match raw.get("type").and_then(Value::as_str).unwrap_or("") {
            "system" => typed(&raw, |m: SystemMessage| MessageKind::System(Box::new(m))),
            "stream_event" => typed(&raw, MessageKind::StreamEvent),
            "assistant" => typed(&raw, MessageKind::Assistant),
            "user" => typed(&raw, MessageKind::User),
            "result" => typed(&raw, |m: ResultMessage| MessageKind::Result(Box::new(m))),
            "command_lifecycle" => typed(&raw, MessageKind::CommandLifecycle),
            "rate_limit_event" => MessageKind::RateLimit,
            "prompt_suggestion" => MessageKind::PromptSuggestion,
            "tool_progress" => MessageKind::ToolProgress,
            "tool_use_summary" => MessageKind::ToolUseSummary,
            "auth_status" => MessageKind::AuthStatus,
            "conversation_reset" => MessageKind::ConversationReset,
            "active_goal" => MessageKind::ActiveGoal,
            _ => MessageKind::Unknown,
        };
        Self { kind, raw }
    }
}

// ---------------------------------------------------------------------------
// Writing.
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("Claude Code's input is closed")]
    Closed,
    #[error("could not encode a frame for Claude Code: {0}")]
    Encode(#[source] serde_json::Error),
    #[error("writing to Claude Code failed: {0}")]
    Write(#[source] std::io::Error),
}

struct Outgoing {
    line: String,
    flushed: Option<oneshot::Sender<std::io::Result<()>>>,
}

/// Where frames for the CLI go: a queue the transport's writer task empties
/// into stdin, one whole line at a time. Cheap to clone.
#[derive(Clone)]
pub struct Outbox {
    tx: Arc<Mutex<Option<mpsc::UnboundedSender<Outgoing>>>>,
}

/// The other end of an [`Outbox`], handed to [`Transport::start`].
pub struct OutboxPipe {
    outbox: Outbox,
    rx: mpsc::UnboundedReceiver<Outgoing>,
}

impl std::fmt::Debug for Outbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Outbox")
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl Outbox {
    /// An outbox and the pipe its frames come out of.
    pub fn new() -> (Self, OutboxPipe) {
        let (tx, rx) = mpsc::unbounded_channel();
        let outbox = Self {
            tx: Arc::new(Mutex::new(Some(tx))),
        };
        let pipe = OutboxPipe {
            outbox: outbox.clone(),
            rx,
        };
        (outbox, pipe)
    }

    /// Queue `frame`. `Closed` once the transport closed or stdin broke.
    pub fn send<T: Serialize + ?Sized>(&self, frame: &T) -> Result<(), TransportError> {
        self.enqueue(frame, None)
    }

    /// Queue `frame` and wait until it was written and flushed: the evidence
    /// that it reached the CLI's stdin (an `Admitted` dispatch).
    /// Cancel-safe: the line is written whole either way.
    pub async fn send_flushed<T: Serialize + ?Sized>(
        &self,
        frame: &T,
    ) -> Result<(), TransportError> {
        let (tx, rx) = oneshot::channel();
        self.enqueue(frame, Some(tx))?;
        match rx.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(TransportError::Write(error)),
            Err(_) => Err(TransportError::Closed),
        }
    }

    pub fn is_closed(&self) -> bool {
        lock(&self.tx).as_ref().is_none_or(mpsc::UnboundedSender::is_closed)
    }

    /// No more frames; the writer finishes what is queued and closes stdin.
    pub fn close(&self) {
        lock(&self.tx).take();
    }

    fn enqueue<T: Serialize + ?Sized>(
        &self,
        frame: &T,
        flushed: Option<oneshot::Sender<std::io::Result<()>>>,
    ) -> Result<(), TransportError> {
        // Compact JSON never holds a raw LF.
        let line = serde_json::to_string(frame).map_err(TransportError::Encode)?;
        let tx = lock(&self.tx).clone().ok_or(TransportError::Closed)?;
        tx.send(Outgoing { line, flushed })
            .map_err(|_| TransportError::Closed)
    }
}

async fn write_loop(
    mut writer: JsonlWriter<BoxedWrite>,
    mut rx: mpsc::UnboundedReceiver<Outgoing>,
) {
    while let Some(Outgoing { line, flushed }) = rx.recv().await {
        let result = writer.send_line(line).await;
        let failed = result.as_ref().err().map(ToString::to_string);
        if let Some(flushed) = flushed {
            let _ = flushed.send(result);
        }
        if let Some(error) = failed {
            tracing::warn!(
                target: "codeg_lib::drivers::claude::transport",
                "[claude] writing to Claude Code's stdin failed: {error}"
            );
            break;
        }
    }
    // Dropping the writer closes stdin: the CLI's cue to finish.
}

// ---------------------------------------------------------------------------
// Reading.
// ---------------------------------------------------------------------------

/// How the process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessExit {
    /// Its exit code; `None` when killed by a signal or not observable.
    pub code: Option<i32>,
    /// The transport was closing it ([`Transport::close`]), rather than it
    /// ending on its own.
    pub by_close: bool,
}

/// Where the reader task hands every frame, in stdout order, and the
/// process's end, once.
pub trait FrameRouter: Send + Sync {
    fn on_frame(&self, frame: StdoutFrame);
    /// After the last frame: the process is gone.
    fn on_exit(&self, exit: &ProcessExit);
}

fn deliver(router: &dyn FrameRouter, next: Result<Value, FrameError>) {
    match next {
        Ok(value) => router.on_frame(classify(value)),
        // The line's text can hold anything; only its number is logged.
        Err(FrameError::InvalidJson { line, .. }) => tracing::debug!(
            target: "codeg_lib::drivers::claude::transport",
            "[claude] skipped undecodable stdout line {line}"
        ),
        Err(error) => tracing::warn!(
            target: "codeg_lib::drivers::claude::transport",
            "[claude] reading Claude Code's stdout: {error}"
        ),
    }
}

/// Read stdout while watching for the exit: the end is reported once the
/// process is gone, whether or not stdout ended (after [`EXIT_DRAIN`] at
/// the latest), and only once.
async fn read_loop(
    mut reader: JsonlReader<BoxedRead>,
    router: Arc<dyn FrameRouter>,
    mut exited: BoxFuture<'static, Option<i32>>,
    closing: Arc<AtomicBool>,
    exit_tx: watch::Sender<Option<ProcessExit>>,
) {
    let code = loop {
        tokio::select! {
            next = reader.next::<Value>() => match next {
                Some(next) => deliver(router.as_ref(), next),
                // Stdout ended: the exit follows.
                None => break (&mut exited).await,
            },
            code = &mut exited => {
                // What it wrote before exiting is still in the pipe.
                let drain = async {
                    while let Some(next) = reader.next::<Value>().await {
                        deliver(router.as_ref(), next);
                    }
                };
                if tokio::time::timeout(EXIT_DRAIN, drain).await.is_err() {
                    tracing::debug!(
                        target: "codeg_lib::drivers::claude::transport",
                        "[claude] Claude Code exited with its stdout still open"
                    );
                }
                break code;
            }
        }
    };
    let exit = ProcessExit {
        code,
        by_close: closing.load(Ordering::SeqCst),
    };
    router.on_exit(&exit);
    exit_tx.send_replace(Some(exit));
}

// ---------------------------------------------------------------------------
// The transport.
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Tasks {
    writer: Option<JoinHandle<()>>,
    reader: Option<JoinHandle<()>>,
    child: Option<Box<dyn ClaudeChild>>,
}

/// A running Claude process and its two pipe tasks.
pub struct Transport {
    outbox: Outbox,
    stderr: Arc<StderrTail>,
    closing: Arc<AtomicBool>,
    exit: watch::Receiver<Option<ProcessExit>>,
    tasks: Mutex<Tasks>,
}

impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transport")
            .field("exit", &*self.exit.borrow())
            .finish_non_exhaustive()
    }
}

impl Transport {
    /// Start the writer and reader tasks over `io`. Frames queued on `pipe`'s
    /// outbox go to stdin; stdout frames go to `router`.
    ///
    /// # Panics
    ///
    /// Outside a Tokio runtime.
    pub fn start(io: ClaudeIo, pipe: OutboxPipe, router: Arc<dyn FrameRouter>) -> Self {
        let ClaudeIo {
            stdin,
            stdout,
            stderr,
            child,
        } = io;
        let OutboxPipe { outbox, rx } = pipe;
        let writer = tokio::spawn(write_loop(JsonlWriter::new(stdin), rx));
        let closing = Arc::new(AtomicBool::new(false));
        let (exit_tx, exit) = watch::channel(None);
        let reader = tokio::spawn(read_loop(
            JsonlReader::with_max_line(stdout, MAX_LINE_BYTES),
            router,
            child.exited(),
            Arc::clone(&closing),
            exit_tx,
        ));
        Self {
            outbox,
            stderr,
            closing,
            exit,
            tasks: Mutex::new(Tasks {
                writer: Some(writer),
                reader: Some(reader),
                child: Some(child),
            }),
        }
    }

    pub fn outbox(&self) -> &Outbox {
        &self.outbox
    }

    /// The process's stderr, redacted.
    pub fn stderr(&self) -> &Arc<StderrTail> {
        &self.stderr
    }

    /// How the process ended, once it has.
    pub fn exit(&self) -> Option<ProcessExit> {
        *self.exit.borrow()
    }

    /// A future for the process's end, resolved after the router heard of it.
    pub fn exited(&self) -> impl Future<Output = ProcessExit> + Send + 'static {
        let mut exit = self.exit.clone();
        async move {
            let seen = exit
                .wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|seen| *seen);
            seen.unwrap_or(ProcessExit {
                code: None,
                by_close: false,
            })
        }
    }

    /// End the process as [`CLAUDE_SHUTDOWN`] says and wait until the
    /// reader has reported it: stdin is closed first (whatever is queued is
    /// written before), then the policy runs. Returns how it ended. A call
    /// while another is closing waits for the same end.
    pub async fn close(&self) -> Option<ProcessExit> {
        self.closing.store(true, Ordering::SeqCst);
        self.outbox.close();
        let (writer, child, reader) = {
            let mut tasks = lock(&self.tasks);
            (tasks.writer.take(), tasks.child.take(), tasks.reader.take())
        };
        if let Some(mut writer) = writer {
            if tokio::time::timeout(STDIN_FLUSH_GRACE, &mut writer)
                .await
                .is_err()
            {
                // Stuck on a full pipe: closing stdin under it is the point.
                writer.abort();
                let _ = writer.await;
            }
        }
        if let Some(child) = child {
            child.shutdown().await;
        }
        match reader {
            // The reader reports the exit (within `EXIT_DRAIN` of it), so it
            // is never aborted.
            Some(reader) => {
                let _ = reader.await;
                self.exit()
            }
            // Another close took the tasks: wait for the end it waits for.
            None => Some(self.exited().await),
        }
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        // Stdin closes once the writer has written what is queued; the child
        // (if `close` never ran) runs its shutdown policy as it drops.
        self.outbox.close();
    }
}

// ---------------------------------------------------------------------------
// In-memory peer (tests).
// ---------------------------------------------------------------------------

/// An in-memory `claude`: a [`ClaudeSpawner`] whose processes are tasks on
/// duplex pipes, for tests that must never start the real CLI.
#[cfg(any(test, feature = "test-utils"))]
pub mod memory {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use serde_json::json;
    use tokio::io::DuplexStream;

    use super::*;

    /// What the peer answers to each frame it reads.
    pub type Responder = Arc<dyn Fn(&Value) -> Vec<Value> + Send + Sync>;

    const PIPE_BYTES: usize = 1 << 20;

    /// What happened to a peer, in order.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum PeerEvent {
        /// It read the end of its stdin.
        StdinClosed,
        /// The transport ran the shutdown policy; whether stdin was closed
        /// by then.
        ShutdownStarted { stdin_closed: bool },
        /// The shutdown's stdin grace ran out and the peer was killed.
        Killed,
        Exited(Option<i32>),
    }

    /// A responder that answers `initialize` with `response` and every other
    /// control request with an empty success; it says nothing otherwise.
    pub fn answering_initialize(response: Value) -> Responder {
        Arc::new(move |frame: &Value| {
            if frame.get("type").and_then(Value::as_str) != Some("control_request") {
                return Vec::new();
            }
            let request_id = frame
                .get("request_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let subtype = frame
                .pointer("/request/subtype")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let body = if subtype == "initialize" {
                response.clone()
            } else {
                json!({})
            };
            vec![control_success(request_id, body)]
        })
    }

    /// A responder that never answers.
    pub fn silent() -> Responder {
        Arc::new(|_: &Value| Vec::new())
    }

    /// A `control_response` success frame.
    pub fn control_success(request_id: &str, response: Value) -> Value {
        json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": request_id,
                "response": response,
            },
        })
    }

    /// A `control_response` error frame.
    pub fn control_error(request_id: &str, error: &str) -> Value {
        json!({
            "type": "control_response",
            "response": {
                "subtype": "error",
                "request_id": request_id,
                "error": error,
            },
        })
    }

    /// What a `claude <subcommand>` prints before it exits.
    #[derive(Debug, Clone, Default)]
    pub struct Printed {
        pub stdout: String,
        pub stderr: String,
        /// `None`: it hangs.
        pub code: Option<i32>,
    }

    /// The answer to a `claude <subcommand>`, by its arguments; `None` for a
    /// launch that is a session.
    pub type Subcommands = Arc<dyn Fn(&[String]) -> Option<Printed> + Send + Sync>;

    struct PrintedChild(Option<i32>);

    impl ClaudeChild for PrintedChild {
        fn exited(&self) -> BoxFuture<'static, Option<i32>> {
            let code = self.0;
            Box::pin(async move {
                match code {
                    Some(code) => Some(code),
                    None => std::future::pending().await,
                }
            })
        }

        /// One that hangs is gone once it is told to go.
        fn shutdown(self: Box<Self>) -> BoxFuture<'static, Option<i32>> {
            Box::pin(async move {
                if self.0.is_none() {
                    tokio::time::sleep(CLAUDE_SHUTDOWN.stdin_grace).await;
                }
                self.0
            })
        }
    }

    pub struct MemorySpawner {
        responder: Responder,
        subcommands: Option<Subcommands>,
        exit_on_eof: bool,
        launches: Mutex<Vec<ClaudeLaunch>>,
        peers: Mutex<Vec<Arc<MemoryPeer>>>,
    }

    impl MemorySpawner {
        /// Peers that answer with `responder` and exit 0 when their stdin
        /// closes, as the CLI does.
        pub fn new(responder: Responder) -> Self {
            Self {
                responder,
                subcommands: None,
                exit_on_eof: true,
                launches: Mutex::default(),
                peers: Mutex::default(),
            }
        }

        /// Peers that keep running when their stdin closes (so the shutdown
        /// policy has to end them).
        pub fn ignoring_stdin_close(mut self) -> Self {
            self.exit_on_eof = false;
            self
        }

        /// Launches `subcommands` has an answer for print it instead of
        /// being peers.
        pub fn with_subcommands(mut self, subcommands: Subcommands) -> Self {
            self.subcommands = Some(subcommands);
            self
        }

        /// Every launch spawned so far.
        pub fn launches(&self) -> Vec<ClaudeLaunch> {
            lock(&self.launches).clone()
        }

        /// Every peer spawned so far, in order.
        pub fn peers(&self) -> Vec<Arc<MemoryPeer>> {
            lock(&self.peers).clone()
        }

        /// A peer without a launch (for transport and control tests).
        pub fn open(&self) -> ClaudeIo {
            let (driver_stdin, peer_stdin) = tokio::io::duplex(PIPE_BYTES);
            let (peer_stdout, driver_stdout) = tokio::io::duplex(PIPE_BYTES);
            let (commands, command_rx) = mpsc::unbounded_channel();
            let (exit_tx, exit) = watch::channel(None);
            let stderr = Arc::new(StderrTail::new());
            let peer = Arc::new(MemoryPeer {
                received: Mutex::default(),
                events: Mutex::default(),
                commands,
                exit,
                stderr: Arc::clone(&stderr),
                held_stdout: Mutex::default(),
            });
            tokio::spawn(run_peer(
                Arc::clone(&peer),
                peer_stdin,
                peer_stdout,
                Arc::clone(&self.responder),
                self.exit_on_eof,
                command_rx,
                exit_tx,
            ));
            lock(&self.peers).push(Arc::clone(&peer));
            let stdin_dropped = Arc::new(AtomicBool::new(false));
            ClaudeIo {
                stdin: Box::new(TrackedWrite {
                    inner: driver_stdin,
                    dropped: Arc::clone(&stdin_dropped),
                }),
                stdout: Box::new(driver_stdout),
                stderr,
                child: Box::new(MemoryChild {
                    peer,
                    stdin_dropped,
                }),
            }
        }
    }

    impl ClaudeSpawner for MemorySpawner {
        fn spawn(&self, launch: &ClaudeLaunch) -> std::io::Result<ClaudeIo> {
            lock(&self.launches).push(launch.clone());
            let printed = self
                .subcommands
                .as_ref()
                .and_then(|answer| answer(&launch.spec.args));
            let Some(printed) = printed else {
                return Ok(self.open());
            };
            let stderr = Arc::new(StderrTail::new());
            printed.stderr.lines().for_each(|line| stderr.push(line));
            Ok(ClaudeIo {
                stdin: Box::new(tokio::io::sink()),
                stdout: Box::new(std::io::Cursor::new(printed.stdout.into_bytes())),
                stderr,
                child: Box::new(PrintedChild(printed.code)),
            })
        }
    }

    enum PeerCommand {
        Send(Value),
        Exit { code: Option<i32>, keep_stdout: bool },
    }

    /// The CLI's side of one in-memory process.
    pub struct MemoryPeer {
        received: Mutex<Vec<Value>>,
        events: Mutex<Vec<PeerEvent>>,
        commands: mpsc::UnboundedSender<PeerCommand>,
        exit: watch::Receiver<Option<Option<i32>>>,
        stderr: Arc<StderrTail>,
        /// Stdout after an exit that left it open (as a process the CLI
        /// started would).
        held_stdout: Mutex<Option<JsonlWriter<DuplexStream>>>,
    }

    impl MemoryPeer {
        /// Every frame the driver wrote, in order.
        pub fn received(&self) -> Vec<Value> {
            lock(&self.received).clone()
        }

        pub fn events(&self) -> Vec<PeerEvent> {
            lock(&self.events).clone()
        }

        /// Write `frame` to the driver's stdout.
        pub fn send(&self, frame: Value) {
            let _ = self.commands.send(PeerCommand::Send(frame));
        }

        /// Close stdout and exit with `code`.
        pub fn exit(&self, code: Option<i32>) {
            let _ = self.commands.send(PeerCommand::Exit {
                code,
                keep_stdout: false,
            });
        }

        /// Exit with `code`, stdout left open behind it.
        pub fn exit_keeping_stdout(&self, code: Option<i32>) {
            let _ = self.commands.send(PeerCommand::Exit {
                code,
                keep_stdout: true,
            });
        }

        /// Write a stderr line.
        pub fn stderr_line(&self, line: &str) {
            self.stderr.push(line);
        }

        /// Yield until the driver has written `count` frames; whether it did.
        pub async fn until_received(&self, count: usize) -> bool {
            for _ in 0..1_000 {
                if lock(&self.received).len() >= count {
                    return true;
                }
                tokio::task::yield_now().await;
            }
            lock(&self.received).len() >= count
        }

        fn exited(&self) -> BoxFuture<'static, Option<i32>> {
            let mut exit = self.exit.clone();
            Box::pin(async move {
                exit.wait_for(Option::is_some)
                    .await
                    .ok()
                    .and_then(|code| *code)
                    .flatten()
            })
        }
    }

    async fn run_peer(
        peer: Arc<MemoryPeer>,
        stdin: DuplexStream,
        stdout: DuplexStream,
        responder: Responder,
        exit_on_eof: bool,
        mut commands: mpsc::UnboundedReceiver<PeerCommand>,
        exit_tx: watch::Sender<Option<Option<i32>>>,
    ) {
        let mut reader = JsonlReader::new(stdin);
        let mut writer = JsonlWriter::new(stdout);
        let mut stdin_open = true;
        let mut keep_stdout = false;
        let code = loop {
            tokio::select! {
                line = reader.next::<Value>(), if stdin_open => match line {
                    Some(Ok(frame)) => {
                        let replies = responder(&frame);
                        lock(&peer.received).push(frame);
                        for reply in replies {
                            let _ = writer.send(&reply).await;
                        }
                    }
                    Some(Err(_)) => {}
                    None => {
                        stdin_open = false;
                        lock(&peer.events).push(PeerEvent::StdinClosed);
                        if exit_on_eof {
                            break Some(0);
                        }
                    }
                },
                command = commands.recv() => match command {
                    Some(PeerCommand::Send(frame)) => {
                        let _ = writer.send(&frame).await;
                    }
                    Some(PeerCommand::Exit { code, keep_stdout: keep }) => {
                        keep_stdout = keep;
                        break code;
                    }
                    None => break None,
                },
            }
        };
        // stdout's end first, so the driver's reader sees EOF and then the
        // exit (unless something else holds stdout).
        if keep_stdout {
            *lock(&peer.held_stdout) = Some(writer);
        } else {
            drop(writer);
        }
        drop(reader);
        lock(&peer.events).push(PeerEvent::Exited(code));
        exit_tx.send_replace(Some(code));
    }

    struct MemoryChild {
        peer: Arc<MemoryPeer>,
        stdin_dropped: Arc<AtomicBool>,
    }

    impl ClaudeChild for MemoryChild {
        fn exited(&self) -> BoxFuture<'static, Option<i32>> {
            self.peer.exited()
        }

        fn shutdown(self: Box<Self>) -> BoxFuture<'static, Option<i32>> {
            Box::pin(async move {
                let stdin_closed = self.stdin_dropped.load(Ordering::SeqCst);
                lock(&self.peer.events).push(PeerEvent::ShutdownStarted { stdin_closed });
                match tokio::time::timeout(CLAUDE_SHUTDOWN.stdin_grace, self.peer.exited()).await
                {
                    Ok(code) => code,
                    Err(_) => {
                        lock(&self.peer.events).push(PeerEvent::Killed);
                        self.peer.exit(None);
                        self.peer.exited().await
                    }
                }
            })
        }
    }

    /// The driver's end of stdin; notes when it is dropped (closed).
    struct TrackedWrite {
        inner: DuplexStream,
        dropped: Arc<AtomicBool>,
    }

    impl AsyncWrite for TrackedWrite {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Pin::new(&mut self.inner).poll_write(cx, buf)
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.inner).poll_flush(cx)
        }

        fn poll_shutdown(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.inner).poll_shutdown(cx)
        }
    }

    impl Drop for TrackedWrite {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use serde_json::json;

    use super::memory::{silent, MemorySpawner, PeerEvent};
    use super::*;

    /// The router tests read: every frame and exit, in order.
    #[derive(Default)]
    struct Recorder {
        frames: Mutex<Vec<StdoutFrame>>,
        exits: Mutex<Vec<ProcessExit>>,
    }

    impl FrameRouter for Recorder {
        fn on_frame(&self, frame: StdoutFrame) {
            lock(&self.frames).push(frame);
        }
        fn on_exit(&self, exit: &ProcessExit) {
            lock(&self.exits).push(*exit);
        }
    }

    fn start(spawner: &MemorySpawner) -> (Transport, Arc<Recorder>) {
        let recorder = Arc::new(Recorder::default());
        let (_outbox, pipe) = Outbox::new();
        let transport = Transport::start(spawner.open(), pipe, recorder.clone());
        (transport, recorder)
    }

    async fn settle() {
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
    }

    fn recordings() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recordings/claude/2.1.352")
    }

    /// Every recorded line the CLI wrote, with where it came from.
    fn recorded_agent_lines() -> Vec<(String, Value)> {
        let mut lines = Vec::new();
        let mut cases: Vec<PathBuf> = std::fs::read_dir(recordings())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_dir())
            .collect();
        cases.sort();
        for case in cases {
            let mut wires: Vec<PathBuf> = std::fs::read_dir(&case)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| {
                    let name = path.file_name().unwrap().to_string_lossy();
                    name.starts_with("wire") && name.ends_with(".ndjson")
                })
                .collect();
            wires.sort();
            for wire in wires {
                let text = std::fs::read_to_string(&wire).unwrap();
                for (at, line) in text.lines().enumerate() {
                    if line.trim().is_empty() {
                        continue;
                    }
                    let record: Value = serde_json::from_str(line).unwrap();
                    if record["dir"] == "a2c" {
                        let place = format!("{}:{}", wire.display(), at + 1);
                        lines.push((place, record["line"].clone()));
                    }
                }
            }
        }
        lines
    }

    #[test]
    fn every_recorded_frame_is_typed() {
        // Nothing recorded on 2.1.352 is unknown; a frame listed here would
        // be one this driver reads only through `raw`, on purpose.
        let mut untyped = Vec::new();
        let lines = recorded_agent_lines();
        assert!(lines.len() > 500, "the recordings are missing");
        for (place, line) in lines {
            let news = match classify(line) {
                StdoutFrame::Message(message) => message.news(),
                _ => None,
            };
            if let Some(name) = news {
                untyped.push(format!("{place}: {name}"));
            }
        }
        assert!(untyped.is_empty(), "{}", untyped.join("\n"));
    }

    #[test]
    fn control_frames_are_classified() {
        let request = classify(json!({
            "type": "control_request",
            "request_id": "f6f7",
            "request": { "subtype": "can_use_tool", "tool_name": "Bash", "input": {} },
        }));
        match request {
            StdoutFrame::ControlRequest(request) => {
                assert_eq!(request.request_id, "f6f7");
                assert_eq!(request.subtype, "can_use_tool");
                assert_eq!(request.request["tool_name"], "Bash");
            }
            other => panic!("{other:?}"),
        }

        let refused = classify(json!({
            "type": "control_response",
            "response": {
                "subtype": "error",
                "request_id": "lt3c",
                "error": "Remote Control is only available via api.anthropic.com.",
                "refusal_cause": "not_first_party",
            },
        }));
        match refused {
            StdoutFrame::ControlResponse(ControlResponse {
                request_id,
                outcome: ControlOutcome::Error { refusal_cause, .. },
                ..
            }) => {
                assert_eq!(request_id, "lt3c");
                assert_eq!(refusal_cause.as_deref(), Some("not_first_party"));
            }
            other => panic!("{other:?}"),
        }

        let acknowledged = classify(json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": "a1" },
        }));
        assert!(matches!(
            acknowledged,
            StdoutFrame::ControlResponse(ControlResponse {
                outcome: ControlOutcome::Success(Value::Object(ref body)),
                ..
            }) if body.is_empty()
        ));

        assert_eq!(
            classify(json!({ "type": "control_cancel_request", "request_id": "c1" })),
            StdoutFrame::ControlCancel {
                request_id: "c1".to_string()
            }
        );
        assert_eq!(
            classify(json!({ "type": "keep_alive" })),
            StdoutFrame::KeepAlive
        );
    }

    #[test]
    fn the_startup_failure_result_is_typed() {
        let text = std::fs::read_to_string(recordings().join("resume-failed/wire.ndjson")).unwrap();
        let result = text
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|record| record["dir"] == "a2c")
            .map(|record| classify(record["line"].clone()))
            .find_map(|frame| match frame {
                StdoutFrame::Message(StreamMessage {
                    kind: MessageKind::Result(result),
                    ..
                }) => Some(result),
                _ => None,
            })
            .expect("the recording has the startup result");
        assert_eq!(
            result.startup_failure_reason.as_deref(),
            Some("resume_target_not_found")
        );
        assert!(result.is_error);
        assert_eq!(result.user_message_uuids, None);
        assert_eq!(result.errors.len(), 1);
    }

    #[test]
    fn typed_fields_come_from_the_wire_names() {
        let stop = classify(json!({
            "type": "stream_event",
            "event": { "type": "message_stop" },
            "abandoned_blocks": { "api_message_id": "msg_1", "from_block_index": 0 },
            "parent_tool_use_id": null,
            "session_id": "s",
            "uuid": "u",
        }));
        match stop {
            StdoutFrame::Message(StreamMessage {
                kind: MessageKind::StreamEvent(event),
                ..
            }) => {
                assert_eq!(event.event, StreamEvent::MessageStop {});
                assert_eq!(
                    event.abandoned_blocks,
                    Some(AbandonedBlocks {
                        api_message_id: Some("msg_1".to_string()),
                        from_block_index: 0
                    })
                );
            }
            other => panic!("{other:?}"),
        }

        let lifecycle = StreamMessage::parse(json!({
            "type": "command_lifecycle",
            "command_uuid": "c",
            "state": "cancelled",
            "idle": true,
        }));
        assert_eq!(
            lifecycle.kind,
            MessageKind::CommandLifecycle(CommandLifecycle {
                uuid: None,
                session_id: None,
                command_uuid: "c".to_string(),
                state: LifecycleState::Cancelled,
                idle: true,
            })
        );

        let replay = StreamMessage::parse(json!({
            "type": "user",
            "message": { "role": "user", "content": "hi" },
            "uuid": "u1",
            "isReplay": true,
            "parent_tool_use_id": null,
        }));
        match replay.kind {
            MessageKind::User(user) => {
                assert!(user.is_replay);
                assert_eq!(user.uuid.as_deref(), Some("u1"));
            }
            other => panic!("{other:?}"),
        }
        // The message itself is read from `raw`.
        assert_eq!(replay.raw["message"]["content"], "hi");
    }

    #[test]
    fn unknown_frames_pass_through() {
        let novel = StreamMessage::parse(json!({ "type": "brand_new", "x": 1 }));
        assert_eq!(novel.kind, MessageKind::Unknown);
        assert_eq!(novel.raw["x"], 1);

        let subtype = StreamMessage::parse(json!({ "type": "system", "subtype": "brand_new" }));
        assert_eq!(
            subtype.kind,
            MessageKind::System(Box::new(SystemMessage::Other))
        );

        // A known type that doesn't decode is passed through, not dropped.
        let broken = StreamMessage::parse(json!({ "type": "command_lifecycle", "state": 3 }));
        assert_eq!(broken.kind, MessageKind::Unknown);

        let event = StreamMessage::parse(json!({
            "type": "stream_event",
            "event": { "type": "brand_new_event" },
        }));
        assert!(matches!(
            event.kind,
            MessageKind::StreamEvent(StreamEventMessage {
                event: StreamEvent::Other,
                ..
            })
        ));

        let news = [&novel, &subtype, &broken, &event].map(StreamMessage::news);
        let named = ["brand_new", "system brand_new", "command_lifecycle"];
        assert_eq!(news[..3], named.map(|name| Some(name.to_string())));
        assert_eq!(news[3].as_deref(), Some("stream event brand_new_event"));
    }

    #[test]
    fn what_is_known_and_not_shown_is_no_news() {
        for frame in [
            json!({ "type": "system", "subtype": "vcs_state_changed" }),
            json!({ "type": "system", "subtype": "thinking_tokens" }),
            json!({ "type": "stream_event", "event": { "type": "ping" } }),
            json!({ "type": "tool_use_summary" }),
        ] {
            assert_eq!(StreamMessage::parse(frame).news(), None);
        }
    }

    #[test]
    fn the_shutdown_policy_is_stdin_two_seconds_term_five_seconds_kill() {
        assert_eq!(CLAUDE_SHUTDOWN.stdin_grace, Duration::from_secs(2));
        assert_eq!(CLAUDE_SHUTDOWN.terminate_grace, Some(Duration::from_secs(5)));
    }

    #[tokio::test]
    async fn frames_go_both_ways_in_order() {
        let spawner = MemorySpawner::new(silent());
        let (transport, recorder) = start(&spawner);
        let peer = spawner.peers().pop().unwrap();

        transport.outbox().send(&json!({ "n": 1 })).unwrap();
        transport
            .outbox()
            .send_flushed(&json!({ "n": 2 }))
            .await
            .unwrap();
        assert!(peer.until_received(2).await);
        assert_eq!(peer.received(), [json!({ "n": 1 }), json!({ "n": 2 })]);

        peer.send(json!({ "type": "keep_alive" }));
        peer.send(json!({ "type": "result", "subtype": "success" }));
        settle().await;
        let frames = lock(&recorder.frames).clone();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0], StdoutFrame::KeepAlive);
        assert!(matches!(
            &frames[1],
            StdoutFrame::Message(StreamMessage {
                kind: MessageKind::Result(_),
                ..
            })
        ));
        transport.close().await;
    }

    /// What Claude Code writes for a large picture or PDF it read: the data
    /// twice, on one line.
    #[tokio::test]
    async fn the_result_of_reading_a_large_file_arrives() {
        let spawner = MemorySpawner::new(silent());
        let (transport, recorder) = start(&spawner);
        let peer = spawner.peers().pop().unwrap();
        let data = "A".repeat(crate::driver::framing::MAX_LINE_BYTES / 2);

        peer.send(json!({
            "type": "user",
            "message": { "role": "user", "content": [{
                "type": "tool_result", "tool_use_id": "t1",
                "content": [{ "type": "document", "source": {
                    "type": "base64", "media_type": "application/pdf", "data": data,
                }}],
            }]},
            "tool_use_result": { "type": "pdf", "file": { "base64": data } },
        }));
        for _ in 0..100_000 {
            if !lock(&recorder.frames).is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(matches!(
            lock(&recorder.frames).as_slice(),
            [StdoutFrame::Message(StreamMessage {
                kind: MessageKind::User(_),
                ..
            })]
        ));
        transport.close().await;
    }

    #[tokio::test]
    async fn a_process_that_dies_is_reported_once() {
        let spawner = MemorySpawner::new(silent());
        let (transport, recorder) = start(&spawner);
        let peer = spawner.peers().pop().unwrap();

        peer.exit(Some(1));
        let exit = transport.exited().await;
        assert_eq!(
            exit,
            ProcessExit {
                code: Some(1),
                by_close: false
            }
        );
        assert_eq!(*lock(&recorder.exits), [exit]);

        // Closing a dead process reports nothing more.
        assert_eq!(transport.close().await, Some(exit));
        settle().await;
        assert_eq!(lock(&recorder.exits).len(), 1);
        // And nothing more can be sent.
        transport.outbox().send(&json!({})).unwrap_err();
    }

    #[tokio::test(start_paused = true)]
    async fn close_closes_stdin_before_the_shutdown_policy() {
        let spawner = MemorySpawner::new(silent());
        let (transport, recorder) = start(&spawner);
        let peer = spawner.peers().pop().unwrap();
        transport.outbox().send(&json!({ "last": true })).unwrap();

        let exit = transport.close().await;
        assert_eq!(
            exit,
            Some(ProcessExit {
                code: Some(0),
                by_close: true
            })
        );
        // What was queued went out first.
        assert_eq!(peer.received(), [json!({ "last": true })]);
        // Stdin was closed before the policy ran (the policy may start
        // before or after the peer noticed), and the peer exited once, on
        // its own, after it saw the end of stdin.
        let events = peer.events();
        assert!(
            events.contains(&PeerEvent::ShutdownStarted { stdin_closed: true }),
            "{events:?}"
        );
        assert!(!events.contains(&PeerEvent::Killed), "{events:?}");
        let exits: Vec<usize> = events
            .iter()
            .enumerate()
            .filter(|(_, event)| matches!(event, PeerEvent::Exited(_)))
            .map(|(at, _)| at)
            .collect();
        assert_eq!(exits.len(), 1, "{events:?}");
        assert_eq!(events[exits[0]], PeerEvent::Exited(Some(0)));
        let eof = events
            .iter()
            .position(|event| *event == PeerEvent::StdinClosed)
            .expect("the peer saw the end of stdin");
        assert!(eof < exits[0], "{events:?}");
        assert_eq!(*lock(&recorder.exits), [exit.unwrap()]);
        assert!(matches!(
            transport.outbox().send(&json!({})),
            Err(TransportError::Closed)
        ));
    }

    /// The process exits while something else (a process it started) still
    /// holds its stdout: the exit is reported anyway, once, after what it
    /// wrote before exiting.
    #[tokio::test(start_paused = true)]
    async fn an_exit_is_reported_while_stdout_stays_open() {
        let spawner = MemorySpawner::new(silent());
        let (transport, recorder) = start(&spawner);
        let peer = spawner.peers().pop().unwrap();

        peer.send(json!({ "type": "keep_alive" }));
        peer.exit_keeping_stdout(Some(3));
        let exit = transport.exited().await;
        assert_eq!(
            exit,
            ProcessExit {
                code: Some(3),
                by_close: false
            }
        );
        assert_eq!(*lock(&recorder.frames), [StdoutFrame::KeepAlive]);
        assert_eq!(*lock(&recorder.exits), [exit]);

        // Closing returns (the reader is done), and reports nothing more.
        assert_eq!(transport.close().await, Some(exit));
        settle().await;
        assert_eq!(lock(&recorder.exits).len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_closes_both_wait_for_the_end() {
        let spawner = MemorySpawner::new(silent()).ignoring_stdin_close();
        let (transport, recorder) = start(&spawner);
        let transport = Arc::new(transport);
        let peer = spawner.peers().pop().unwrap();

        let first = tokio::spawn({
            let transport = Arc::clone(&transport);
            async move { transport.close().await }
        });
        while !peer
            .events()
            .iter()
            .any(|event| matches!(event, PeerEvent::ShutdownStarted { .. }))
        {
            tokio::task::yield_now().await;
        }
        // The first close is in the policy's grace; the second waits for the
        // same end instead of returning at once.
        let second = transport.close().await;
        assert!(peer.events().contains(&PeerEvent::Killed));
        let ended = Some(ProcessExit {
            code: None,
            by_close: true,
        });
        assert_eq!(second, ended);
        assert_eq!(first.await.unwrap(), ended);
        assert_eq!(lock(&recorder.exits).len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_process_ignoring_stdin_close_is_ended_by_the_policy() {
        let spawner = MemorySpawner::new(silent()).ignoring_stdin_close();
        let (transport, _recorder) = start(&spawner);
        let peer = spawner.peers().pop().unwrap();

        let exit = transport.close().await;
        assert_eq!(
            exit,
            Some(ProcessExit {
                code: None,
                by_close: true
            })
        );
        // Which of the first two the peer noted first is a race; the kill
        // comes only after both, once the grace ran out.
        let events = peer.events();
        assert_eq!(events.len(), 4, "{events:?}");
        assert!(events[..2].contains(&PeerEvent::StdinClosed));
        assert!(events[..2].contains(&PeerEvent::ShutdownStarted { stdin_closed: true }));
        assert_eq!(events[2..], [PeerEvent::Killed, PeerEvent::Exited(None)]);
    }

    /// The real spawner, on a stand-in that echoes stdin back: lines reach
    /// the child whole, its stdout comes back as frames, and closing stdin
    /// is what ends it.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_process_spawner_runs_and_ends_a_real_child() {
        use crate::driver::process::LaunchSpec;

        let launch = ClaudeLaunch {
            spec: LaunchSpec {
                program: PathBuf::from("/bin/sh"),
                args: vec!["-c".to_string(), "exec cat".to_string()],
                env: Vec::new(),
                current_dir: None,
            },
            session_id: None,
            files_dir: None,
            files: Vec::new(),
        };
        let io = ProcessSpawner.spawn(&launch).unwrap();
        let recorder = Arc::new(Recorder::default());
        let (outbox, pipe) = Outbox::new();
        let transport = Transport::start(io, pipe, recorder.clone());
        outbox
            .send_flushed(&json!({ "type": "keep_alive" }))
            .await
            .unwrap();
        for _ in 0..500 {
            if !lock(&recorder.frames).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(*lock(&recorder.frames), [StdoutFrame::KeepAlive]);

        let exit = transport.close().await;
        assert_eq!(
            exit,
            Some(ProcessExit {
                code: Some(0),
                by_close: true
            })
        );
    }
}
