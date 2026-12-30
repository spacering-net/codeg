//! claude driver: `turn` (task D7).
//!
//! Prompts, steers, cancels and the turn state the transport feeds every
//! stream message in stdout order (DESIGN §3.3 "Turn handling", §16.2,
//! §16.9).
//!
//! # Delivery
//!
//! A prompt is a stream-json `user` frame whose `uuid` carries the
//! dispatch: the op id itself when it is a UUID, else a UUID derived from it
//! ([`prompt_uuid`]); the turn state keeps the uuid → op id map. A flushed
//! write is `Admitted`; the `--replay-user-messages` echo of that uuid or a
//! `command_lifecycle` for it is `Accepted`. `prompt` waits [`ACCEPT_WAIT`]
//! for that evidence and reports `Admitted` without it; evidence that comes
//! later is a `dispatch_update`.
//!
//! # Verdicts
//!
//! Only a correlated root `result` settles a turn, by the uuids it lists
//! (`user_message_uuids`, else `user_message_uuid`); a subagent's `result`
//! (`parent_tool_use_id`) settles nothing. A turn waits for the steers
//! injected into it: a result that doesn't list a pending steer is held,
//! and a later result replaces it (a `now` steer gives an `aborted_tools`
//! result for the prompt, then one for the steer; a `next` steer one
//! result listing both). A held result is settled by an explicit Stop or an
//! idle with no continuation. Only when a result lists no uuid field at all
//! (an older CLI) does the fallback key the hold on an `aborted_*` reason.
//!
//! `session_state_changed{idle}` settles a running turn whose final result
//! never came, unless steers are pending, background work runs or the turn
//! is parked on a usage limit.
//!
//! A `system/init` listing no uuid while no turn runs is a turn the CLI
//! started itself (a `<task-notification>` or wake turn): it opens an agent
//! turn, settled by the `result` with null uuids (matched by
//! `origin.runId` when several are open). Prompts the CLI queued behind a
//! running turn wait their turn in the same queue.
//!
//! A background subagent's parent `result` can come before the child is
//! done: the turn settles, and the subagent and its `background_task` item
//! stay open (outliving the turn) until the task ends, so the shell's
//! background-work hold sees them.
//!
//! # Steering, cancel, exit
//!
//! A steer is a `user` frame with `priority: "next"` (`now` only while the
//! CLI compacts), injected into the running turn the dispatch names;
//! `PromptRequired` once that turn settled. `cancel` sends the control
//! `interrupt` and returns; if the turn hasn't settled [`STOP_GRACE`] after
//! the answer, it is settled `cancelled` here. A process that exits on its
//! own settles every open turn as a transport failure, once; a close leaves
//! that to the shell.
//!
//! # Compaction while idle
//!
//! A long conversation left alone is compacted before its prompt cache runs
//! out ([`super::idle_compaction`]). The CLI runs the `/compact` for it as it
//! runs any, but no turn is opened: until its result the session has no turn,
//! and what the CLI says beside the compaction is shown to nobody.
//!
//! # Commands and notices
//!
//! What a slash command prints comes as `local_command_output`, as a
//! `<synthetic>` message or only as the turn's `result` text; whichever it
//! is becomes reply text, once. `/clear` is refused (a new native session
//! would leave the conversation's history behind); `/mcp`, `/plugin` and
//! `/status` run here ([`super::mcp_command`], [`super::plugin_command`],
//! [`super::status_command`]). Hook messages, refusals and servers or plugins
//! that did not load are notices ([`super::notices`]).
//!
//! # Context usage
//!
//! The context holds what the last request of the root agent read and wrote;
//! a result's `usage` adds up every request of its turn.
//!
//! Every handle call is collected under the state lock and delivered after
//! it is released, in order.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use codeg_history::acp::types::{project_user_prompt_block, PromptInputBlock, UserTurnBlock};
use codeg_history::parsers::claude::{is_interrupt_marker, ClaudeParser};
use codeg_history::parsers::{AgentEnv, AgentParser, ParseError};
use codeg_protocol::agent::{
    AgentEvent, ContextUsage, DispatchOutcome, Failure, FailureClass, ItemBody, ItemStatus,
    SessionPatch, SteerOutcome, StopReason, TurnId, UserBlock, UserMessageSource,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::futures::Notified;
use tokio::sync::{oneshot, watch, Notify};
use tokio::time::Instant;

use super::auth;
use super::control::{ControlChannel, ControlError, CONTROL_TIMEOUT};
use super::idle_compaction::{self, Around, Cache, Facts, Switches, Verdict};
use super::items::{self, Items};
use super::launch::CONFIG_DIR_VAR;
use super::limits::{self, LimitContext, RateLimitInfo, RateLimitStatus, Rejection, ResultContext};
use super::mcp_command::{self, MCP_COMMAND};
use super::notices::{self, Announcement};
use super::options::{Options, MCP_PROMPT_PREFIX, MCP_PROMPT_SUFFIX};
use super::plugin_command;
use super::remote_control::{self, RemoteControlCommand};
use super::status_command::{self, Spent, STATUS_COMMAND};
use super::transport::{
    CommandLifecycle, LifecycleState, MessageKind, Outbox, ProcessExit, ResultMessage, StreamEvent,
    StreamMessage, SystemInit, SystemMessage, TransportError, UserMessage,
};
use super::{lock, ClaudeSession};
use crate::driver::{
    Dispatch, DispatchUpdate, DriverContext, DriverError, Fence, StopVerdict, TurnEnd, TurnHold,
    TurnRef,
};

/// How long `prompt` waits for the echo before it reports `Admitted`.
pub const ACCEPT_WAIT: Duration = Duration::from_secs(2);

/// How long after the `interrupt` answer a turn may take to end before Stop
/// settles it here.
pub const STOP_GRACE: Duration = Duration::from_secs(5);

/// The uuid a dispatch's `user` frame carries: `op_id` itself when it is a
/// UUID in the CLI's form (lowercase, hyphenated), else a UUID derived from
/// it, the same one every time.
pub fn prompt_uuid(op_id: &str) -> String {
    if let Ok(parsed) = uuid::Uuid::parse_str(op_id) {
        let canonical = parsed.hyphenated().to_string();
        if canonical == op_id {
            return canonical;
        }
    }
    let digest = Sha256::digest(format!("codeg-op:{op_id}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_random_bytes(bytes)
        .into_uuid()
        .hyphenated()
        .to_string()
}

/// What a session's turn state starts from.
#[derive(Debug, Clone)]
pub struct TurnSetup {
    /// The session the process runs (what its frames carry).
    pub session_id: String,
    /// The transcript segment live item ids are keyed under
    /// (`OpenSession::segment`).
    pub segment: String,
    /// Who usage limits are booked against.
    pub limits: LimitContext,
    /// The instance's config dir (`CLAUDE_CONFIG_DIR`), where `load_session`
    /// reads the transcript; `None`: nothing to read.
    pub config_dir: Option<PathBuf>,
    /// The MCP servers Codeg gave the session, by name.
    pub mcp_servers: HashSet<String>,
}

/// What a fork or a rewind has to wait for ([`TurnState::running_work`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunningWork {
    /// A turn, running or queued.
    Turn,
    /// A task the CLI runs in the background.
    Background,
}

/// A handle call, collected under the lock and delivered after.
enum Call {
    Emit(AgentEvent),
    Update(DispatchUpdate),
    SteerConsumed(String),
    Hold(TurnRef, Option<TurnHold>),
    Ended(TurnEnd),
    /// A turn on this model succeeded (usage-limit evidence).
    ClearLimits(Option<String>),
    /// See [`EventSink::waits_until`](crate::driver::EventSink::waits_until).
    WaitsUntil(Option<DateTime<Utc>>),
}

/// What one pass under the lock produced: the calls to deliver, and the
/// open root turn it left (with its place in the lock order, so a late
/// publisher never overwrites a newer value).
struct Batch {
    calls: Vec<Call>,
    seq: u64,
    current: Option<TurnId>,
}

fn emit(out: &mut Vec<Call>, events: Vec<AgentEvent>) {
    out.extend(events.into_iter().map(Call::Emit));
}

fn patch(out: &mut Vec<Call>, patch: SessionPatch) {
    out.push(Call::Emit(AgentEvent::SessionPatch {
        patch: Box::new(patch),
    }));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpKind {
    Prompt,
    Steer,
}

/// A dispatch written to the CLI, by the uuid its frame carries.
struct Op {
    op_id: String,
    turn: TurnRef,
    kind: OpKind,
    /// Evidence that it reached the CLI came.
    accepted: bool,
    /// `prompt` returned `Admitted`: later evidence is an update.
    admitted: bool,
    /// The `prompt` waiting for the evidence.
    waiter: Option<oneshot::Sender<()>>,
}

/// A result kept while a steer is pending.
struct Held {
    result: ResultMessage,
    raw: Value,
}

/// A turn the shell knows of, open until it settles.
struct Turn {
    turn: TurnRef,
    /// The prompt's uuid; `None` for a turn the CLI started itself.
    prompt: Option<String>,
    /// The background run a turn the CLI started answers.
    run_id: Option<String>,
    /// The CLI is running it (not only queued).
    started: bool,
    /// Steers injected into it that no result has listed yet.
    steers: Vec<String>,
    /// Steers reported consumed.
    consumed: HashSet<String>,
    held: Option<Held>,
    cancel_requested: bool,
    /// Parked on a usage limit (held open by `TurnHold::UsageLimit`).
    parked: bool,
    /// It has something to show for an answer.
    answered: bool,
    /// What its notices and its compaction said ([`comparable`]): its result
    /// may only repeat it.
    told: Vec<String>,
    /// Why the model declined, when it did.
    refusal: Option<String>,
}

impl Turn {
    fn prompted(turn: TurnRef, uuid: String) -> Self {
        Self {
            turn,
            prompt: Some(uuid),
            run_id: None,
            started: false,
            steers: Vec::new(),
            consumed: HashSet::new(),
            held: None,
            cancel_requested: false,
            parked: false,
            answered: false,
            told: Vec::new(),
            refusal: None,
        }
    }

    fn agent(turn: TurnRef, run_id: Option<String>) -> Self {
        Self {
            prompt: None,
            run_id,
            started: true,
            ..Self::prompted(turn, String::new())
        }
    }

    fn names(&self, uuid: &str) -> bool {
        self.prompt.as_deref() == Some(uuid)
            || self.steers.iter().any(|steer| steer == uuid)
            || self.consumed.contains(uuid)
    }

    /// Whether `text` only says again what was told.
    fn repeats(&self, text: &str) -> bool {
        self.told.contains(&comparable(text))
    }

    /// The text of `result` when nothing else showed it: a command the CLI
    /// answered without asking the model.
    fn unshown_answer<'a>(&self, result: &'a ResultMessage, raw: &Value) -> Option<&'a str> {
        let no_model = raw.pointer("/usage/output_tokens").and_then(Value::as_u64) == Some(0);
        if self.prompt.is_none() || self.answered || !no_model {
            return None;
        }
        result
            .result
            .as_deref()
            .filter(|text| !text.trim().is_empty() && !self.repeats(text))
    }
}

/// `text` as [`Turn::told`] keeps it: the CLI may repeat one with other
/// spacing, or named an error.
fn comparable(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.strip_prefix("Error: ") {
        Some(error) => error.to_string(),
        None => text,
    }
}

/// The uuids a `result` lists.
enum Listed {
    Uuids(Vec<String>),
    /// The field is there and null: a turn the CLI started itself.
    Null,
    /// No uuid field at all (an older CLI).
    Absent,
}

fn listed(raw: &Value) -> Listed {
    let single = |missing: Listed| match raw.get("user_message_uuid") {
        Some(Value::String(uuid)) if !uuid.is_empty() => Listed::Uuids(vec![uuid.clone()]),
        Some(_) => Listed::Null,
        None => missing,
    };
    match raw.get("user_message_uuids") {
        Some(Value::Array(uuids)) => Listed::Uuids(
            uuids
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
        ),
        Some(_) => single(Listed::Null),
        None => single(Listed::Absent),
    }
}

fn is_peer(origin: Option<&Value>) -> bool {
    origin
        .and_then(|origin| origin.get("kind"))
        .and_then(Value::as_str)
        .is_some_and(|kind| kind.contains("peer"))
}

/// Whether a message is part of an answer, or says how one is coming along.
fn speaks(kind: &MessageKind) -> bool {
    match kind {
        MessageKind::StreamEvent(_) | MessageKind::Assistant(_) => true,
        MessageKind::System(system) => matches!(
            system.as_ref(),
            SystemMessage::ApiRetry(_)
                | SystemMessage::Informational(_)
                | SystemMessage::LocalCommandOutput(_)
        ),
        _ => false,
    }
}

/// A compaction nobody asked for, from its command to its result.
struct Unasked {
    uuid: String,
    given_up: bool,
    /// Dropped with it, once it is over.
    over: watch::Sender<()>,
}

/// A compaction that was given up, for whoever waits for its end.
pub(super) struct GivenUp {
    /// Nobody gave it up before: the CLI is yet to be told.
    pub first: bool,
    /// Closes once it is over.
    pub over: watch::Receiver<()>,
}

/// Someone uses the session: no compaction nobody asked for begins while this
/// lives.
pub(super) struct Attended(Arc<TurnState>);

impl Drop for Attended {
    fn drop(&mut self) {
        lock(&self.0.inner).attended -= 1;
    }
}

struct Inner {
    session_id: String,
    /// An `init` confirmed `session_id`; a later one naming another session
    /// is a `/clear`.
    session_confirmed: bool,
    limits: LimitContext,
    items: Items,
    /// Open turns, oldest first; the first started one is running.
    turns: Vec<Turn>,
    ops: HashMap<String, Op>,
    /// Uuids of settled turns: a late result naming them settles nothing.
    settled: HashSet<String>,
    /// Turn ends reported.
    ended: HashSet<(TurnId, u32)>,
    compacting: bool,
    /// A retry status is shown.
    retrying: bool,
    /// The CLI reports `command_lifecycle`.
    lifecycle_seen: bool,
    model: Option<String>,
    /// The model's context window, as last reported.
    context_window: Option<u64>,
    /// The tokens of the root agent's last request ([`items::usage_tokens`]);
    /// `None` until one is seen, and after a compaction.
    last_request: Option<[u64; 4]>,
    /// What the session used, as its last result adds it up.
    spent: Option<Spent>,
    /// The MCP servers Codeg gave the session, and those it was told did not
    /// start.
    mcp_servers: HashSet<String>,
    mcp_told: HashSet<String>,
    /// The plugins last told not to have loaded.
    plugins_told: Option<Announcement>,
    /// The tool calls a hook's message was shown for: each hook of one call
    /// may send its own.
    calls_told: HashSet<String>,
    rejection: Option<Rejection>,
    /// How the plan stands, as last reported.
    plan: Option<RateLimitStatus>,
    cache: Cache,
    unasked: Option<Unasked>,
    /// How many [`Attended`] there are.
    attended: usize,
    /// The turn last interrupted, and whether the CLI answered.
    interrupt: Option<(TurnRef, bool)>,
    /// The run the last `task_notification` named.
    last_run_id: Option<String>,
    /// The CLI said that it starts a turn of its own, and nothing of that yet.
    own_turn_waits: bool,
    closed: bool,
    /// Passes under the lock, counted for [`Batch::seq`].
    passes: u64,
}

impl Inner {
    /// End a pass under the lock with `calls`.
    fn batch(&mut self, calls: Vec<Call>) -> Batch {
        self.passes += 1;
        Batch {
            calls,
            seq: self.passes,
            current: self.current_turn_id(),
        }
    }

    fn running(&self) -> Option<usize> {
        self.turns.iter().position(|turn| turn.started)
    }

    /// The turn new items belong to: the running one, else the first queued.
    fn current(&self) -> Option<usize> {
        self.running().or_else(|| (!self.turns.is_empty()).then_some(0))
    }

    fn current_turn_id(&self) -> Option<TurnId> {
        self.current().map(|at| self.turns[at].turn.turn_id.clone())
    }

    fn turn_of(&self, uuid: &str) -> Option<usize> {
        self.turns.iter().position(|turn| turn.names(uuid))
    }

    // -----------------------------------------------------------------------
    // Evidence.
    // -----------------------------------------------------------------------

    /// Evidence that the frame `uuid` reached the CLI.
    fn evidence(&mut self, uuid: &str, out: &mut Vec<Call>) {
        let Some(op) = self.ops.get_mut(uuid) else {
            return;
        };
        if op.accepted {
            return;
        }
        op.accepted = true;
        if let Some(waiter) = op.waiter.take() {
            let _ = waiter.send(());
        }
        if op.admitted && op.kind == OpKind::Prompt {
            out.push(Call::Update(DispatchUpdate {
                op_id: op.op_id.clone(),
                turn: op.turn.clone(),
                outcome: DispatchOutcome::Accepted,
            }));
        }
    }

    /// The turn at `at` took in the steer `uuid`.
    fn consume_steer(&mut self, at: usize, uuid: &str, out: &mut Vec<Call>) {
        self.evidence(uuid, out);
        let turn = &mut self.turns[at];
        if turn.prompt.as_deref() == Some(uuid) || !turn.consumed.insert(uuid.to_string()) {
            return;
        }
        if let Some(op) = self.ops.get(uuid) {
            out.push(Call::SteerConsumed(op.op_id.clone()));
        }
    }

    /// The CLI runs these uuids now (`init`, `status`, lifecycle `started`).
    fn mark_started(&mut self, uuids: &[String], out: &mut Vec<Call>) {
        for uuid in uuids {
            let Some(at) = self.turn_of(uuid) else {
                continue;
            };
            if self.turns[at].prompt.as_deref() == Some(uuid.as_str()) {
                self.turns[at].started = true;
                self.evidence(uuid, out);
                self.own_turn_over(out);
            } else {
                self.consume_steer(at, uuid, out);
            }
        }
    }

    /// A prompt runs, so a turn the CLI began itself is over. It has no result
    /// of its own when the prompt reached the CLI in the middle of it: the CLI
    /// takes it in there, and the result is the prompt's.
    fn own_turn_over(&mut self, out: &mut Vec<Call>) {
        while let Some(at) = self.agent_turn(None) {
            let turn = self.turns.remove(at);
            self.finish(turn, StopReason::Superseded, None, None, out);
        }
    }

    // -----------------------------------------------------------------------
    // Messages.
    // -----------------------------------------------------------------------

    /// Whether the turn the CLI said it starts by itself begins with `kind`: it
    /// asks the model, says something, or fails. One that ends without any of
    /// that is none: with a session it opens again the CLI takes down what ended
    /// with the process before, and the model hears of it with the next message.
    fn begins_own_turn(&mut self, kind: &MessageKind) -> bool {
        let begins = match kind {
            MessageKind::System(system) => match system.as_ref() {
                SystemMessage::Status(status) => status.status.is_some(),
                _ => speaks(kind),
            },
            MessageKind::Result(result) => result.is_error,
            _ => speaks(kind),
        };
        begins
            && std::mem::take(&mut self.own_turn_waits)
            && self.running().is_none()
            && self.unasked.is_none()
    }

    /// Handle one message.
    fn on_message(&mut self, message: &StreamMessage, out: &mut Vec<Call>) {
        if self.unasked.is_some() && speaks(&message.kind) {
            return;
        }
        let raw = &message.raw;
        let mut events = Vec::new();
        match &message.kind {
            MessageKind::System(system) => match system.as_ref() {
                SystemMessage::Init(init) => {
                    self.on_init(init, out);
                    self.startup_notices(raw, out);
                }
                SystemMessage::Status(status) => {
                    self.compacting = status.status.as_deref() == Some("compacting");
                    if let Some(uuids) = &status.user_message_uuids {
                        self.mark_started(uuids, out);
                    }
                    let turn_id = self.current_turn_id();
                    let cancelled = match &self.unasked {
                        Some(compaction) => compaction.given_up,
                        None => self
                            .current()
                            .is_some_and(|at| self.turns[at].cancel_requested),
                    };
                    self.items
                        .compaction_status(raw, turn_id.as_ref(), cancelled, &mut events);
                    if let Some(why) = raw.get("compact_error").and_then(Value::as_str) {
                        self.told(why);
                    }
                }
                SystemMessage::CompactBoundary(_) => {
                    let turn_id = self.current_turn_id();
                    self.items.compact_boundary(raw, turn_id.as_ref(), &mut events);
                    self.context_compacted(raw, out);
                }
                SystemMessage::SessionStateChanged(state) => {
                    if state.state == "idle" {
                        self.own_turn_waits = false;
                        self.unasked_over(out);
                        self.on_idle(out);
                    }
                }
                SystemMessage::ApiRetry(_) => self.on_retry(raw, out),
                SystemMessage::TaskStarted(_) => {
                    let turn_id = self.current_turn_id();
                    self.items.task_started(raw, turn_id.as_ref(), &mut events);
                }
                SystemMessage::TaskNotification(event) => {
                    if let Some(run_id) = &event.run_id {
                        self.last_run_id = Some(run_id.clone());
                    }
                    self.items.task_notification(raw, &mut events);
                }
                SystemMessage::BackgroundTasksChanged(changed) => {
                    self.items.background_changed(&changed.tasks, &mut events);
                }
                SystemMessage::TaskUpdated(_) => self.items.task_updated(raw, &mut events),
                SystemMessage::TaskProgress(_) => self.items.task_progress(raw, &mut events),
                SystemMessage::MemoryRecall(_) => {
                    let turn_id = self.current_turn_id();
                    self.items.memory_recall(raw, turn_id.as_ref(), &mut events);
                }
                SystemMessage::LocalCommandOutput(note) => {
                    let text = raw.get("content").and_then(Value::as_str).unwrap_or("");
                    let repeated = self
                        .current()
                        .is_some_and(|at| self.turns[at].repeats(text));
                    if !text.trim().is_empty() && !repeated {
                        self.reply(note.uuid.as_deref(), text, &mut events);
                    }
                }
                SystemMessage::Informational(_) => self.informational(raw, &mut events),
                SystemMessage::UiLog(_) => {
                    if let Some(notice) = notices::plugin_line(raw) {
                        self.notice(notice, &mut events);
                    }
                }
                SystemMessage::ModelRefusalFallback(_) => {
                    if let Some(notice) = notices::model_fallback(raw) {
                        self.notice(notice, &mut events);
                    }
                }
                SystemMessage::ModelRefusalNoFallback(_) => {
                    // Explicitly null: a turn of the CLI's own was refused.
                    let prompted = raw.get("refused_user_message_uuid") != Some(&Value::Null);
                    let why = raw
                        .get("api_refusal_explanation")
                        .and_then(Value::as_str)
                        .or_else(|| raw.get("content").and_then(Value::as_str));
                    if let (true, Some(at)) = (prompted, self.current()) {
                        let refusal = &mut self.turns[at].refusal;
                        if refusal.is_none() {
                            *refusal = why.map(str::to_string);
                        }
                    }
                }
                _ => {}
            },
            MessageKind::StreamEvent(event) => {
                if matches!(event.event, StreamEvent::MessageStart {}) {
                    self.resume_activity(out);
                    if let (None, Some(message)) =
                        (&event.parent_tool_use_id, raw.pointer("/event/message"))
                    {
                        self.cache.answered_with(message);
                    }
                }
                if matches!(event.event, StreamEvent::MessageDelta { .. })
                    && event.parent_tool_use_id.is_none()
                {
                    self.request_ended(raw, out);
                }
                let turn_id = self.current_turn_id();
                self.items.on_stream(event, raw, turn_id.as_ref(), &mut events);
            }
            MessageKind::Assistant(assistant) => {
                self.resume_activity(out);
                if assistant.parent_tool_use_id.is_none() {
                    if let Some(model) = raw
                        .pointer("/message/model")
                        .and_then(Value::as_str)
                        .filter(|model| !model.is_empty() && *model != "<synthetic>")
                    {
                        self.model = Some(model.to_string());
                        let usage = raw.pointer("/message/usage").unwrap_or(&Value::Null);
                        let tokens = items::usage_tokens(usage);
                        if tokens.iter().any(|count| *count > 0) {
                            self.last_request = Some(tokens);
                        }
                        self.cache.answered_with(&raw["message"]);
                    }
                    let message = raw.get("message").unwrap_or(&Value::Null);
                    let refused =
                        message.get("stop_reason").and_then(Value::as_str) == Some("refusal");
                    let why = message
                        .pointer("/stop_details/explanation")
                        .and_then(Value::as_str);
                    if let (true, Some(why), Some(at)) = (refused, why, self.current()) {
                        self.turns[at].refusal = Some(why.to_string());
                    }
                }
                let turn_id = self.current_turn_id();
                self.items.on_assistant(assistant, raw, turn_id.as_ref(), &mut events);
            }
            MessageKind::User(user) => {
                let waited = self.items.waits_until();
                self.on_user(user, raw, out);
                let waits = self.items.waits_until();
                if waits != waited {
                    out.push(Call::WaitsUntil(waits));
                }
            }
            MessageKind::Result(result) => self.on_result((**result).clone(), raw.clone(), out),
            MessageKind::CommandLifecycle(lifecycle) => self.on_lifecycle(lifecycle, out),
            MessageKind::ConversationReset => {
                // The next `init` names the new session; no second reset.
                self.session_confirmed = false;
                self.last_request = None;
                self.cache.forget();
                out.push(Call::Emit(AgentEvent::ThreadReset));
            }
            _ => {}
        }
        self.note_answer(&events);
        emit(out, events);
    }

    /// Whether the current turn has something to show for an answer now: root
    /// reply text, an error, a compaction.
    fn note_answer(&mut self, events: &[AgentEvent]) {
        let answers = events.iter().any(|event| match event {
            AgentEvent::ItemUpsert { item } => {
                item.parent_id.is_none()
                    && matches!(
                        item.body,
                        ItemBody::AssistantText { .. }
                            | ItemBody::Error { .. }
                            | ItemBody::Unmodelled { .. }
                    )
            }
            _ => false,
        });
        if let (true, Some(at)) = (answers, self.current()) {
            self.turns[at].answered = true;
        }
    }

    // -----------------------------------------------------------------------
    // Notices, and answers that are no message of the model's.
    // -----------------------------------------------------------------------

    fn notice(&self, notice: Announcement, events: &mut Vec<AgentEvent>) {
        let turn_id = self.current_turn_id();
        self.items.notice(notice, turn_id.as_ref(), events);
    }

    /// `text` as a reply in the current turn, from the message `uuid`.
    fn reply(&self, uuid: Option<&str>, text: &str, events: &mut Vec<AgentEvent>) {
        let turn_id = self.current_turn_id();
        let made = uuid::Uuid::new_v4().to_string();
        let uuid = uuid.filter(|uuid| !uuid.is_empty()).unwrap_or(&made);
        self.items.reply(uuid, text, turn_id.as_ref(), events);
    }

    /// The current turn told the user `text`.
    fn told(&mut self, text: &str) {
        if let Some(at) = self.current() {
            self.turns[at].told.push(comparable(text));
        }
    }

    /// `system/informational`: a hook's words (why it blocked the prompt), a
    /// warning.
    fn informational(&mut self, raw: &Value, events: &mut Vec<AgentEvent>) {
        let Some(notice) = notices::informational(raw) else {
            return;
        };
        if let Some(call) = raw.get("tool_use_id").and_then(Value::as_str) {
            if !self.calls_told.insert(call.to_string()) {
                return;
            }
        }
        self.told(raw.get("content").and_then(Value::as_str).unwrap_or(""));
        self.notice(notice, events);
    }

    /// The servers and plugins `system/init` says did not load.
    fn startup_notices(&mut self, init: &Value, out: &mut Vec<Call>) {
        let mut events = Vec::new();
        for notice in notices::servers_not_started(init, &self.mcp_servers, &mut self.mcp_told) {
            self.notice(notice, &mut events);
        }
        let plugins = notices::plugins_not_loaded(init);
        if self.plugins_told != plugins {
            self.plugins_told = plugins.clone();
            if let Some(notice) = plugins {
                self.notice(notice, &mut events);
            }
        }
        emit(out, events);
    }

    // -----------------------------------------------------------------------
    // Compaction while idle.
    // -----------------------------------------------------------------------

    /// The compaction nobody asked for, if one ran, is over, however it went.
    fn unasked_over(&mut self, out: &mut Vec<Call>) {
        if self.unasked.take().is_none() {
            return;
        }
        self.compacting = false;
        self.rejection = None;
        let mut events = Vec::new();
        self.items.settle_compaction(&mut events);
        emit(out, events);
    }

    // -----------------------------------------------------------------------
    // Context usage.
    // -----------------------------------------------------------------------

    fn context_usage(&self) -> Option<ContextUsage> {
        Some(ContextUsage {
            used: self.last_request?.iter().sum(),
            size: self.context_window?,
        })
    }

    /// A root `message_delta`: the request's final numbers (a field it leaves
    /// out, or at 0, stands as the message's start had it).
    fn request_ended(&mut self, raw: &Value, out: &mut Vec<Call>) {
        let usage = raw.pointer("/event/usage").unwrap_or(&Value::Null);
        let last = items::usage_tokens(usage);
        if last.iter().all(|count| *count == 0) {
            return;
        }
        let mut tokens = self.last_request.unwrap_or_default();
        for (count, last) in tokens.iter_mut().zip(last) {
            if last > 0 {
                *count = last;
            }
        }
        self.last_request = Some(tokens);
        self.publish_context(self.context_usage(), out);
    }

    /// What the context holds after a compaction, which no request says until
    /// the model is asked again.
    fn context_compacted(&mut self, boundary: &Value, out: &mut Vec<Call>) {
        self.last_request = None;
        let used = boundary
            .pointer("/compact_metadata/post_tokens")
            .and_then(Value::as_u64);
        let usage = used
            .zip(self.context_window)
            .map(|(used, size)| ContextUsage { used, size });
        self.publish_context(usage, out);
    }

    fn publish_context(&self, usage: Option<ContextUsage>, out: &mut Vec<Call>) {
        if usage.is_some() {
            patch(
                out,
                SessionPatch {
                    context_usage: usage,
                    ..SessionPatch::default()
                },
            );
        }
    }

    fn on_init(&mut self, init: &SystemInit, out: &mut Vec<Call>) {
        if let Some(session_id) = init
            .session_id
            .as_deref()
            .filter(|session_id| !session_id.is_empty())
        {
            if session_id != self.session_id {
                if self.session_confirmed {
                    // `/clear`: a new native session in the same
                    // conversation.
                    out.push(Call::Emit(AgentEvent::ThreadReset));
                }
                self.session_id = session_id.to_string();
                self.items.set_session(session_id);
                patch(
                    out,
                    SessionPatch {
                        session_id: Some(session_id.to_string()),
                        ..SessionPatch::default()
                    },
                );
            }
            self.session_confirmed = true;
        }
        if let Some(model) = init.model.as_deref().filter(|model| !model.is_empty()) {
            self.model = Some(model.to_string());
        }
        self.own_turn_waits = match init.user_message_uuids.as_deref() {
            Some(uuids) if !uuids.is_empty() => {
                self.mark_started(uuids, out);
                false
            }
            _ => self.wants_agent_turn(out),
        };
    }

    /// An `init` listing no uuid: a turn the CLI started, unless a turn runs
    /// already or a compaction nobody asked for, or (a CLI without lifecycle
    /// frames) a queued prompt is the one starting.
    fn wants_agent_turn(&mut self, out: &mut Vec<Call>) -> bool {
        if self.running().is_some() || self.unasked.is_some() {
            return false;
        }
        if !self.lifecycle_seen {
            if let Some(uuid) = self.turns.first().and_then(|turn| turn.prompt.clone()) {
                self.turns[0].started = true;
                self.evidence(&uuid, out);
                return false;
            }
        }
        true
    }

    fn on_user(&mut self, user: &UserMessage, raw: &Value, out: &mut Vec<Call>) {
        let uuid = user.uuid.as_deref().filter(|uuid| !uuid.is_empty());
        let mut events = Vec::new();
        if user.is_replay {
            let Some(uuid) = uuid else {
                return;
            };
            if let Some(kind) = self.ops.get(uuid).map(|op| op.kind) {
                self.evidence(uuid, out);
                if kind == OpKind::Steer {
                    if let Some(at) = self.turn_of(uuid) {
                        self.consume_steer(at, uuid, out);
                    }
                }
                return;
            }
            if self.settled.contains(uuid) {
                return;
            }
            // A message the CLI took in that Codeg didn't send.
            let source = if is_peer(user.origin.as_ref()) {
                UserMessageSource::Peer
            } else {
                UserMessageSource::Unknown
            };
            let turn_id = self.current_turn_id();
            self.items.user_message_from_frame(uuid, raw, source, turn_id.as_ref(), &mut events);
        } else if !self.items.on_tool_results(raw, &mut events)
            && !self.items.compaction_summary(raw, &mut events)
            && user.parent_tool_use_id.is_none()
            && is_peer(user.origin.as_ref())
            && !is_interrupt_marker(raw)
        {
            if let Some(uuid) = uuid {
                let turn_id = self.current_turn_id();
                self.items.user_message_from_frame(
                    uuid,
                    raw,
                    UserMessageSource::Peer,
                    turn_id.as_ref(),
                    &mut events,
                );
            }
        }
        emit(out, events);
    }

    fn on_lifecycle(&mut self, lifecycle: &CommandLifecycle, out: &mut Vec<Call>) {
        self.lifecycle_seen = true;
        let uuid = lifecycle.command_uuid.as_str();
        match lifecycle.state {
            LifecycleState::Queued => self.evidence(uuid, out),
            LifecycleState::Started => self.mark_started(&[uuid.to_string()], out),
            LifecycleState::Cancelled => self.on_withdrawn(uuid, out),
            LifecycleState::Completed | LifecycleState::Other => {}
        }
    }

    /// The CLI dropped the queued message `uuid` (lifecycle `cancelled`).
    fn on_withdrawn(&mut self, uuid: &str, out: &mut Vec<Call>) {
        if self.unasked.as_ref().is_some_and(|open| open.uuid == uuid) {
            self.unasked_over(out);
            return;
        }
        let Some(at) = self.turn_of(uuid) else {
            return;
        };
        let turn = &mut self.turns[at];
        if turn.prompt.as_deref() == Some(uuid) {
            // A prompt cancelled before it ran; a running one ends by its
            // result.
            if !turn.started {
                let turn = self.turns.remove(at);
                self.finish(turn, StopReason::Cancelled, None, None, out);
            }
            return;
        }
        let Some(pending) = turn.steers.iter().position(|steer| steer == uuid) else {
            return;
        };
        turn.steers.remove(pending);
        if turn.steers.is_empty() {
            if let Some(held) = turn.held.take() {
                self.settle(at, held, out);
            }
        }
    }

    fn on_idle(&mut self, out: &mut Vec<Call>) {
        let Some(at) = self.running() else {
            return;
        };
        if self.turns[at].parked {
            return;
        }
        if let Some(held) = self.turns[at].held.take() {
            // No continuation came.
            self.settle(at, held, out);
            return;
        }
        if !self.turns[at].steers.is_empty() || self.items.background_running() {
            return;
        }
        // The final result is missing.
        let turn = self.turns.remove(at);
        let stop = if turn.cancel_requested {
            StopReason::Cancelled
        } else {
            StopReason::EndTurn
        };
        self.finish(turn, stop, None, None, out);
    }

    fn on_retry(&mut self, raw: &Value, out: &mut Vec<Call>) {
        let model = self.model.clone().unwrap_or_default();
        let retry = match limits::parked(raw, &self.limits, &model) {
            Some(parked) => {
                if let Some(at) = self.current() {
                    let turn = &mut self.turns[at];
                    if !turn.parked {
                        turn.parked = true;
                        out.push(Call::Hold(
                            turn.turn.clone(),
                            Some(TurnHold::UsageLimit {
                                failure: parked.failure,
                            }),
                        ));
                    }
                }
                parked.retry
            }
            None => limits::retry_status(raw, Utc::now()),
        };
        self.retrying = true;
        patch(
            out,
            SessionPatch {
                retry: Some(Some(retry)),
                ..SessionPatch::default()
            },
        );
    }

    /// The model answers again: a retry or a parked limit is over.
    fn resume_activity(&mut self, out: &mut Vec<Call>) {
        if self.retrying {
            self.retrying = false;
            patch(
                out,
                SessionPatch {
                    retry: Some(None),
                    ..SessionPatch::default()
                },
            );
        }
        if let Some(at) = self.current() {
            let turn = &mut self.turns[at];
            if turn.parked {
                turn.parked = false;
                out.push(Call::Hold(turn.turn.clone(), None));
            }
        }
    }

    fn on_result(&mut self, result: ResultMessage, raw: Value, out: &mut Vec<Call>) {
        // A subagent's result, or the startup failure the open path reports.
        if result.parent_tool_use_id.is_some() || result.startup_failure_reason.is_some() {
            return;
        }
        self.own_turn_waits = false;
        self.spent = Spent::read(&raw).or(self.spent);
        if self.unasked.is_some() {
            // No turn is open beside it.
            self.unasked_over(out);
            return;
        }
        let held = Held { result, raw };
        match listed(&held.raw) {
            Listed::Uuids(uuids) if !uuids.is_empty() => {
                let Some(at) = uuids.iter().find_map(|uuid| self.turn_of(uuid)) else {
                    if uuids.iter().all(|uuid| self.settled.contains(uuid)) {
                        // A late or repeated copy.
                        return;
                    }
                    // The CLI ran a message Codeg didn't send.
                    if let Some(at) = self.agent_turn(None) {
                        self.settle(at, held, out);
                    }
                    return;
                };
                self.turns[at].started = true;
                for uuid in &uuids {
                    let turn = &mut self.turns[at];
                    if turn.prompt.as_deref() == Some(uuid.as_str()) {
                        continue;
                    }
                    turn.steers.retain(|steer| steer != uuid);
                    self.consume_steer(at, uuid, out);
                }
                if self.turns[at].steers.is_empty() {
                    self.settle(at, held, out);
                } else {
                    // A steer is still to run: a later result replaces this.
                    self.turns[at].held = Some(held);
                }
            }
            Listed::Uuids(_) | Listed::Null => {
                let run_id = held
                    .raw
                    .pointer("/origin/runId")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(at) = self.agent_turn(run_id.as_deref()) {
                    self.settle(at, held, out);
                }
            }
            Listed::Absent => {
                let Some(at) = self.running() else {
                    return;
                };
                let aborted = held
                    .result
                    .terminal_reason
                    .as_deref()
                    .is_some_and(|reason| reason.starts_with("aborted"));
                if aborted && !self.turns[at].steers.is_empty() {
                    self.turns[at].held = Some(held);
                } else {
                    self.settle(at, held, out);
                }
            }
        }
    }

    /// The open turn the CLI started itself: the one answering `run_id`,
    /// else the first.
    fn agent_turn(&self, run_id: Option<&str>) -> Option<usize> {
        let agent = |turn: &Turn| turn.prompt.is_none();
        run_id
            .and_then(|run_id| {
                self.turns
                    .iter()
                    .position(|turn| agent(turn) && turn.run_id.as_deref() == Some(run_id))
            })
            .or_else(|| self.turns.iter().position(agent))
    }

    /// Settle the turn at `at` with `held`'s verdict, and show what only its
    /// result says: why the model declined, or a command's answer.
    fn settle(&mut self, at: usize, held: Held, out: &mut Vec<Call>) {
        let turn = self.turns.remove(at);
        let (stop, failure) = {
            let cx = ResultContext {
                limits: &self.limits,
                model: self.model.as_deref(),
                rejection: self.rejection.as_ref(),
            };
            limits::classify(&held.result, &cx)
        };
        let text = match stop {
            StopReason::Refusal => turn.refusal.as_deref(),
            StopReason::EndTurn if failure.is_none() => {
                turn.unshown_answer(&held.result, &held.raw)
            }
            _ => None,
        };
        if let Some(text) = text {
            let made = uuid::Uuid::new_v4().to_string();
            let uuid = held.result.uuid.as_deref().unwrap_or(&made);
            let mut events = Vec::new();
            self.items.reply(uuid, text, Some(&turn.turn.turn_id), &mut events);
            emit(out, events);
        }
        self.finish(turn, stop, failure, Some(&held.raw), out);
    }

    /// The turn ended: its items settle first, then its end is reported
    /// (once per turn and attempt).
    fn finish(
        &mut self,
        turn: Turn,
        stop: StopReason,
        failure: Option<Failure>,
        raw: Option<&Value>,
        out: &mut Vec<Call>,
    ) {
        for uuid in turn.prompt.iter().chain(turn.steers.iter()).chain(turn.consumed.iter()) {
            self.settled.insert(uuid.clone());
            if let Some(op) = self.ops.get_mut(uuid) {
                op.waiter = None;
            }
        }
        if turn.parked {
            out.push(Call::Hold(turn.turn.clone(), None));
        }
        let mut patched = SessionPatch::default();
        if self.retrying {
            self.retrying = false;
            patched.retry = Some(None);
        }
        if let Some(raw) = raw {
            let window = items::context_window(raw, self.model.as_deref());
            self.context_window = window.or(self.context_window);
            patched.context_usage = self.context_usage();
        }
        if patched != SessionPatch::default() {
            patch(out, patched);
        }
        let mut events = Vec::new();
        self.items.settle_turn(&turn.turn.turn_id, stop, &mut events);
        emit(out, events);
        if stop == StopReason::EndTurn && failure.is_none() {
            out.push(Call::ClearLimits(self.model.clone()));
        }
        if failure.is_some() {
            // The conversation waits for the user, or goes on elsewhere.
            self.cache.forget();
        }
        self.rejection = None;
        if self.ended.insert((turn.turn.turn_id.clone(), turn.turn.attempt)) {
            out.push(Call::Ended(TurnEnd {
                turn: turn.turn,
                stop_reason: stop,
                failure,
            }));
        }
    }
}

/// The session's turn state, fed every stream message in stdout order.
pub struct TurnState {
    fence: Fence,
    ctx: DriverContext,
    limits: LimitContext,
    segment: String,
    config_dir: Option<PathBuf>,
    inner: Mutex<Inner>,
    /// The open root turn, as last published.
    turn_tx: watch::Sender<Option<TurnId>>,
    /// The [`Batch::seq`] last published.
    published: Mutex<u64>,
    /// Why the process is gone, once it exited by itself and its turns and
    /// items are settled; `None` until then, and for good after a close.
    exit_tx: watch::Sender<Option<Failure>>,
    /// Woken by a Stop, for what is no turn of the CLI's yet: a prompt that
    /// waits, a command Codeg runs itself.
    stop: Notify,
}

impl std::fmt::Debug for TurnState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = lock(&self.inner);
        f.debug_struct("TurnState")
            .field("session_id", &inner.session_id)
            .field("open_turns", &inner.turns.len())
            .field("closed", &inner.closed)
            .finish()
    }
}

impl TurnState {
    pub fn new(fence: Fence, ctx: DriverContext, setup: TurnSetup) -> Self {
        let TurnSetup {
            session_id,
            segment,
            limits,
            config_dir,
            mcp_servers,
        } = setup;
        Self {
            fence,
            ctx,
            limits: limits.clone(),
            segment: segment.clone(),
            config_dir,
            inner: Mutex::new(Inner {
                items: Items::new(&segment, &session_id),
                session_id,
                session_confirmed: false,
                limits,
                turns: Vec::new(),
                ops: HashMap::new(),
                settled: HashSet::new(),
                ended: HashSet::new(),
                compacting: false,
                retrying: false,
                lifecycle_seen: false,
                model: None,
                context_window: None,
                last_request: None,
                spent: None,
                mcp_servers,
                mcp_told: HashSet::new(),
                plugins_told: None,
                calls_told: HashSet::new(),
                rejection: None,
                plan: None,
                cache: Cache::default(),
                unasked: None,
                attended: 0,
                interrupt: None,
                last_run_id: None,
                own_turn_waits: false,
                closed: false,
                passes: 0,
            }),
            turn_tx: watch::channel(None).0,
            published: Mutex::new(0),
            exit_tx: watch::channel(None).0,
            stop: Notify::new(),
        }
    }

    /// The open root turn the shell knows: the running one, else the first
    /// queued (the seam D8's turn-scoped requests name).
    pub fn current_turn(&self) -> Option<TurnId> {
        lock(&self.inner).current_turn_id()
    }

    /// [`Self::current_turn`] as it changes: updated (outside the state lock)
    /// whenever the open root turn opens, settles or is replaced.
    pub fn watch_turn(&self) -> watch::Receiver<Option<TurnId>> {
        self.turn_tx.subscribe()
    }

    /// The failure of a process that exited by itself, once
    /// [`Self::on_exit`] has delivered what it settled (never for a close).
    pub fn watch_exit(&self) -> watch::Receiver<Option<Failure>> {
        self.exit_tx.subscribe()
    }

    /// The next Stop from now on, whatever it is that runs.
    pub(super) fn stop_asked(&self) -> Notified<'_> {
        self.stop.notified()
    }

    /// The config directory the session runs on.
    pub(super) fn config_dir(&self) -> Option<&Path> {
        self.config_dir.as_deref()
    }

    /// What the session used, as its last result adds it up.
    pub(super) fn spent(&self) -> Option<Spent> {
        lock(&self.inner).spent
    }

    /// What the context holds, if a request said so.
    pub(super) fn context_now(&self) -> Option<ContextUsage> {
        lock(&self.inner).context_usage()
    }

    /// The native session live item ids are keyed by (it changes on
    /// `/clear`).
    pub fn session_id(&self) -> String {
        lock(&self.inner).session_id.clone()
    }

    /// What runs now that a fork or a rewind would cut off.
    pub fn running_work(&self) -> Option<RunningWork> {
        let inner = lock(&self.inner);
        if !inner.turns.is_empty() || inner.own_turn_waits || inner.unasked.is_some() {
            Some(RunningWork::Turn)
        } else if inner.items.background_running() {
            Some(RunningWork::Background)
        } else {
            None
        }
    }

    /// Whether the agent `agent_id` works on when the open turn ends (an
    /// agent's task id is its agent id).
    pub fn runs_in_background(&self, agent_id: &str) -> bool {
        lock(&self.inner).items.runs_in_background(agent_id)
    }

    /// Whether anything runs in the background now.
    pub fn background_running(&self) -> bool {
        lock(&self.inner).items.background_running()
    }

    /// Whether the message `uuid` is a steer this process was sent.
    pub fn is_steer(&self, uuid: &str) -> bool {
        lock(&self.inner)
            .ops
            .get(uuid)
            .is_some_and(|op| op.kind == OpKind::Steer)
    }

    /// The context a resumed session starts with, unless a prompt was sent
    /// meanwhile (its result has the newer number).
    fn resumed_with(&self, usage: ContextUsage) {
        let batch = {
            let mut inner = lock(&self.inner);
            if inner.closed || !inner.ops.is_empty() || !inner.turns.is_empty() {
                return;
            }
            inner.context_window = Some(usage.size);
            let mut out = Vec::new();
            patch(
                &mut out,
                SessionPatch {
                    context_usage: Some(usage),
                    ..SessionPatch::default()
                },
            );
            inner.batch(out)
        };
        self.deliver(batch);
    }

    /// A message that isn't part of the control protocol.
    pub fn on_message(&self, message: StreamMessage) {
        if matches!(message.kind, MessageKind::RateLimit) {
            self.on_rate_limit(&message.raw);
            return;
        }
        if let MessageKind::Result(result) = &message.kind {
            // Root results say when the login they ran on expires.
            if result.parent_tool_use_id.is_none() {
                auth::note_expiry(&self.limits.binding, result.credential_expires_at.as_ref());
            }
        }
        // Asked of the controller while no lock is held.
        let begins = lock(&self.inner).begins_own_turn(&message.kind);
        if begins {
            self.start_agent_turn();
        }
        let batch = {
            let mut inner = lock(&self.inner);
            if inner.closed {
                return;
            }
            let mut out = Vec::new();
            inner.on_message(&message, &mut out);
            inner.batch(out)
        };
        self.deliver(batch);
    }

    /// Tell the user `notice`.
    pub(super) fn announce(&self, notice: Announcement) {
        let batch = {
            let mut inner = lock(&self.inner);
            if inner.closed {
                return;
            }
            let mut events = Vec::new();
            inner.notice(notice, &mut events);
            let mut out = Vec::new();
            emit(&mut out, events);
            inner.batch(out)
        };
        self.deliver(batch);
    }

    /// The prompt `dispatch` was answered here, with `answer`: both show in
    /// the transcript, and the CLI never hears of it.
    fn answered_here(&self, dispatch: &Dispatch, answer: &str) {
        let (_, shown) = user_content(&dispatch.input);
        let turn_id = Some(&dispatch.turn.turn_id);
        let batch = {
            let mut inner = lock(&self.inner);
            let mut events = Vec::new();
            inner.items.user_message(
                &prompt_uuid(&dispatch.op_id),
                UserMessageSource::Prompt,
                shown,
                Some(dispatch.op_id.as_str()),
                turn_id,
                &mut events,
            );
            let uuid = uuid::Uuid::new_v4().to_string();
            inner.items.reply(&uuid, answer, turn_id, &mut events);
            let mut out = Vec::new();
            emit(&mut out, events);
            inner.batch(out)
        };
        self.deliver(batch);
    }

    /// When the conversation is to be compacted, if it is left alone.
    pub(super) fn compaction_due(&self) -> Option<Instant> {
        lock(&self.inner).cache.due()
    }

    /// The session goes on with another model.
    pub(super) fn model_changed(&self) {
        lock(&self.inner).cache.model_changed();
    }

    /// Compact the conversation if it is time to ([`idle_compaction::verdict`]).
    /// Its command shows as a prompt's does, in no turn.
    pub(super) fn compact_unasked(
        &self,
        outbox: &Outbox,
        switches: Option<Switches>,
        around: Around,
    ) {
        let model = lock(&self.inner).model.clone();
        let LimitContext { binding, provider } = &self.limits;
        let usage = crate::usage_limits::is_exhausted(binding, provider, model.as_deref());
        let batch = {
            let mut inner = lock(&self.inner);
            let Some((waited, passed)) = inner.cache.age() else {
                return;
            };
            let plan_serves = matches!(inner.plan, None | Some(RateLimitStatus::Allowed));
            let facts = Facts {
                waited,
                passed,
                lasts_an_hour: inner.cache.lasts_an_hour,
                tokens: inner.last_request.iter().flatten().sum(),
                busy: around.busy
                    || inner.attended > 0
                    || !inner.turns.is_empty()
                    || inner.own_turn_waits
                    || inner.unasked.is_some()
                    || inner.items.background_running(),
                served: around.served && plan_serves && !usage.is_exhausted(),
                switches,
            };
            let verdict = idle_compaction::verdict(&facts);
            if verdict == Verdict::Wait {
                return;
            }
            inner.cache.forget();
            if verdict == Verdict::Leave {
                return;
            }
            let uuid = uuid::Uuid::new_v4().to_string();
            let command = idle_compaction::COMMAND.to_string();
            let content = vec![json!({"type": "text", "text": command.clone()})];
            if outbox.send(&user_frame(&uuid, content, None)).is_err() {
                return;
            }
            let mut events = Vec::new();
            inner.items.user_message(
                &uuid,
                UserMessageSource::Prompt,
                vec![UserBlock::Text { text: command }],
                None,
                None,
                &mut events,
            );
            // Its echo is shown already, and its result settles no turn.
            inner.settled.insert(uuid.clone());
            inner.unasked = Some(Unasked {
                uuid,
                given_up: false,
                over: watch::channel(()).0,
            });
            let mut out = Vec::new();
            emit(&mut out, events);
            inner.batch(out)
        };
        self.deliver(batch);
    }

    /// Someone uses the session from now on: it is no longer left alone, and
    /// what the cache is worth depends on what they do. A compaction nobody
    /// asked for that runs is given up; what they do waits for its end.
    pub(super) fn attend(state: &Arc<Self>) -> (Attended, Option<GivenUp>) {
        let mut inner = lock(&state.inner);
        inner.attended += 1;
        inner.cache.forget();
        let given_up = inner.unasked.as_mut().map(|compaction| GivenUp {
            first: !std::mem::replace(&mut compaction.given_up, true),
            over: compaction.over.subscribe(),
        });
        drop(inner);
        (Attended(Arc::clone(state)), given_up)
    }

    /// Someone goes on without waiting any longer for the CLI to say that the
    /// compaction that was given up is over: it is over here.
    fn unasked_compaction_over(&self) {
        let batch = {
            let mut inner = lock(&self.inner);
            let mut out = Vec::new();
            inner.unasked_over(&mut out);
            inner.batch(out)
        };
        self.deliver(batch);
    }

    /// A Stop came before the prompt of `turn` went out: it ends as any other
    /// stopped turn.
    fn stopped_unsent(&self, turn: TurnRef) -> DispatchOutcome {
        let end = TurnEnd {
            turn,
            stop_reason: StopReason::Cancelled,
            failure: None,
        };
        self.ctx.turns.turn_ended(self.fence, end);
        rejected(
            FailureClass::Request,
            "The message was not sent: its turn was stopped first",
        )
    }

    /// `rate_limit_event`: evidence for `usage_limits`, and a rejection the
    /// turn's end reports.
    fn on_rate_limit(&self, raw: &Value) {
        let Some(info) = RateLimitInfo::from_frame(raw) else {
            return;
        };
        info.record(&self.limits);
        let mut inner = lock(&self.inner);
        if let Some(rejection) = info.rejection() {
            inner.rejection = Some(rejection);
        }
        inner.plan = Some(info.status);
    }

    /// Ask the controller for the turn the CLI started, and queue it before
    /// any prompt still waiting.
    fn start_agent_turn(&self) {
        let Some(turn) = self.ctx.turns.agent_turn_started(self.fence) else {
            return;
        };
        let batch = {
            let mut inner = lock(&self.inner);
            // A prompt that started meanwhile superseded it.
            if inner.closed || inner.running().is_some() {
                return;
            }
            let at = inner
                .turns
                .iter()
                .position(|turn| !turn.started)
                .unwrap_or(inner.turns.len());
            let run_id = inner.last_run_id.take();
            inner.turns.insert(at, Turn::agent(turn, run_id));
            inner.batch(Vec::new())
        };
        self.deliver(batch);
    }

    /// The process is gone (after its last message). One that exited by
    /// itself fails its open turns, settles its items, and then publishes
    /// its failure ([`Self::watch_exit`]).
    pub fn on_exit(&self, exit: &ProcessExit) {
        let (batch, failure) = {
            let mut inner = lock(&self.inner);
            if inner.closed {
                return;
            }
            inner.closed = true;
            inner.cache.forget();
            inner.unasked = None;
            for op in inner.ops.values_mut() {
                op.waiter = None;
            }
            // A close: the shell settles what is open.
            if exit.by_close {
                return;
            }
            let message = match exit.code {
                Some(code) => format!("Claude Code exited with code {code}"),
                None => "Claude Code exited".to_string(),
            };
            let mut failure = Failure::new(FailureClass::Transport, message);
            failure.native_code = Some(Failure::PROCESS_EXITED.to_owned());
            let mut out = Vec::new();
            for turn in std::mem::take(&mut inner.turns) {
                inner.finish(turn, StopReason::Error, Some(failure.clone()), None, &mut out);
            }
            let mut events = Vec::new();
            inner.items.settle_all(&mut events);
            emit(&mut out, events);
            (inner.batch(out), failure)
        };
        self.deliver(batch);
        self.exit_tx.send_replace(Some(failure));
    }

    /// Note a prompt about to be written: its op, its turn, its user
    /// message. The receiver hears of the echo. `None` once the process is
    /// gone.
    fn register_prompt(
        &self,
        dispatch: &Dispatch,
        uuid: &str,
        content: Vec<UserBlock>,
    ) -> Option<oneshot::Receiver<()>> {
        let (waiter, accepted) = oneshot::channel();
        let batch = {
            let mut inner = lock(&self.inner);
            if inner.closed {
                return None;
            }
            inner.ops.insert(
                uuid.to_string(),
                Op {
                    op_id: dispatch.op_id.clone(),
                    turn: dispatch.turn.clone(),
                    kind: OpKind::Prompt,
                    accepted: false,
                    admitted: false,
                    waiter: Some(waiter),
                },
            );
            inner.settled.remove(uuid);
            inner
                .turns
                .push(Turn::prompted(dispatch.turn.clone(), uuid.to_string()));
            let mut events = Vec::new();
            inner.items.user_message(
                uuid,
                UserMessageSource::Prompt,
                content,
                Some(dispatch.op_id.as_str()),
                Some(&dispatch.turn.turn_id),
                &mut events,
            );
            let mut out = Vec::new();
            emit(&mut out, events);
            inner.batch(out)
        };
        self.deliver(batch);
        Some(accepted)
    }

    /// Note a steer about to be written into the turn `dispatch` names; the
    /// priority to send it with. `None` when that turn isn't open.
    fn register_steer(
        &self,
        dispatch: &Dispatch,
        uuid: &str,
        content: Vec<UserBlock>,
    ) -> Option<&'static str> {
        let (batch, priority) = {
            let mut inner = lock(&self.inner);
            if inner.closed {
                return None;
            }
            let at = inner
                .turns
                .iter()
                .position(|turn| turn.turn == dispatch.turn)?;
            let priority = if inner.compacting { "now" } else { "next" };
            inner.ops.insert(
                uuid.to_string(),
                Op {
                    op_id: dispatch.op_id.clone(),
                    turn: dispatch.turn.clone(),
                    kind: OpKind::Steer,
                    accepted: false,
                    admitted: false,
                    waiter: None,
                },
            );
            inner.turns[at].steers.push(uuid.to_string());
            let mut events = Vec::new();
            inner.items.user_message(
                uuid,
                UserMessageSource::Steer,
                content,
                Some(dispatch.op_id.as_str()),
                Some(&dispatch.turn.turn_id),
                &mut events,
            );
            let mut out = Vec::new();
            emit(&mut out, events);
            (inner.batch(out), priority)
        };
        self.deliver(batch);
        Some(priority)
    }

    /// A frame that was never written: forget it and retract its message.
    fn withdraw(&self, uuid: &str) {
        let batch = {
            let mut inner = lock(&self.inner);
            inner.ops.remove(uuid);
            let mut out = Vec::new();
            if let Some(at) = inner.turns.iter().position(|turn| {
                turn.prompt.as_deref() == Some(uuid) || turn.steers.iter().any(|s| s == uuid)
            }) {
                if inner.turns[at].prompt.as_deref() == Some(uuid) {
                    inner.turns.remove(at);
                } else {
                    inner.turns[at].steers.retain(|steer| steer != uuid);
                    if inner.turns[at].steers.is_empty() {
                        if let Some(held) = inner.turns[at].held.take() {
                            inner.settle(at, held, &mut out);
                        }
                    }
                }
            }
            let item_id = inner.items.prompt_id(uuid);
            out.push(Call::Emit(AgentEvent::ItemClose {
                item_id,
                status: ItemStatus::Retracted,
            }));
            inner.batch(out)
        };
        self.deliver(batch);
    }

    /// The written prompt `uuid`'s grade: `Accepted` with evidence, else
    /// `Admitted` (later evidence upgrades it).
    fn grade(&self, uuid: &str) -> DispatchOutcome {
        let mut inner = lock(&self.inner);
        match inner.ops.get_mut(uuid) {
            Some(op) if op.accepted => DispatchOutcome::Accepted,
            Some(op) => {
                op.admitted = true;
                op.waiter = None;
                DispatchOutcome::Admitted
            }
            None => DispatchOutcome::Admitted,
        }
    }

    /// Stop: the turn to interrupt, marked cancelled. A held result settles
    /// now (the steer it waited for won't run).
    fn begin_cancel(&self) -> Option<TurnRef> {
        let (batch, target) = {
            let mut inner = lock(&self.inner);
            if inner.closed {
                return None;
            }
            let Some(at) = inner.current() else {
                inner.interrupt = None;
                return None;
            };
            inner.turns[at].cancel_requested = true;
            let target = inner.turns[at].turn.clone();
            // A second Stop of the same turn takes nothing back.
            if !matches!(&inner.interrupt, Some((turn, _)) if *turn == target) {
                inner.interrupt = Some((target.clone(), false));
            }
            let mut out = Vec::new();
            if let Some(held) = inner.turns[at].held.take() {
                let turn = inner.turns.remove(at);
                inner.finish(turn, StopReason::Cancelled, None, Some(&held.raw), &mut out);
            }
            (inner.batch(out), target)
        };
        self.deliver(batch);
        Some(target)
    }

    /// The CLI answered the interrupt of `turn`.
    fn interrupt_answered(&self, turn: &TurnRef) {
        if let Some((of, answered)) = &mut lock(&self.inner).interrupt {
            *answered |= *of == *turn;
        }
    }

    /// `AgentDriver::stop_verdict`: a CLI that answers the interrupt is sound,
    /// whatever its turn does. One that was sent none has nothing to answer.
    pub fn stop_verdict(&self) -> StopVerdict {
        match lock(&self.inner).interrupt {
            Some((_, false)) => StopVerdict::Restart,
            _ => StopVerdict::Settle,
        }
    }

    /// Stop's bounded wait is over: `turn`, if still open, ends cancelled.
    fn stopped(&self, turn: &TurnRef) {
        let batch = {
            let mut inner = lock(&self.inner);
            if inner.closed {
                return;
            }
            let Some(at) = inner.turns.iter().position(|open| open.turn == *turn) else {
                return;
            };
            let turn = inner.turns.remove(at);
            let mut out = Vec::new();
            inner.finish(turn, StopReason::Cancelled, None, None, &mut out);
            inner.batch(out)
        };
        self.deliver(batch);
    }

    /// Make `batch`'s calls, in order, then publish its open root turn.
    fn deliver(&self, batch: Batch) {
        let fence = self.fence;
        for call in batch.calls {
            match call {
                Call::Emit(event) => {
                    self.ctx.events.emit(fence, event);
                }
                Call::Update(update) => self.ctx.turns.dispatch_update(fence, update),
                Call::SteerConsumed(op_id) => self.ctx.turns.steer_consumed(fence, &op_id),
                Call::Hold(turn, hold) => self.ctx.turns.set_hold(fence, &turn, hold),
                Call::Ended(end) => self.ctx.turns.turn_ended(fence, end),
                Call::ClearLimits(model) => self.limits.clear_on_success(model.as_deref()),
                Call::WaitsUntil(until) => self.ctx.events.waits_until(fence, until),
            }
        }
        let mut published = lock(&self.published);
        if batch.seq <= *published {
            // A newer pass published already.
            return;
        }
        *published = batch.seq;
        let current = batch.current;
        self.turn_tx.send_if_modified(|now| {
            if *now == current {
                false
            } else {
                *now = current;
                true
            }
        });
    }

    /// `load_session`: the transcript's items, as history reads them (the
    /// same ids live frames get). A session without a transcript has none.
    async fn replay(&self) -> Result<(), DriverError> {
        let Some(config_dir) = self
            .config_dir
            .as_ref()
            .and_then(|dir| dir.to_str())
            .filter(|dir| !dir.is_empty())
            .map(str::to_string)
        else {
            return Ok(());
        };
        let session_id = self.session_id();
        let segment = self.segment.clone();
        let read = tokio::task::spawn_blocking(move || {
            let env = AgentEnv::from_overrides(BTreeMap::from([(
                CONFIG_DIR_VAR.to_string(),
                config_dir,
            )]));
            ClaudeParser::for_env(&env).read_events(&session_id, &segment)
        })
        .await;
        let events = match read {
            Ok(Ok(events)) => events,
            Ok(Err(ParseError::ConversationNotFound(_))) => return Ok(()),
            Ok(Err(error)) => {
                tracing::warn!(
                    target: "codeg_lib::drivers::claude::turn",
                    "[claude] could not read the session's transcript: {error}"
                );
                return Ok(());
            }
            Err(error) => {
                tracing::warn!(
                    target: "codeg_lib::drivers::claude::turn",
                    "[claude] reading the session's transcript stopped: {error}"
                );
                return Ok(());
            }
        };
        if lock(&self.inner).closed {
            return Ok(());
        }
        for event in events {
            // Turn boundaries are the controller's.
            if matches!(event, AgentEvent::ItemUpsert { .. } | AgentEvent::SessionPatch { .. }) {
                self.ctx.events.emit(self.fence, event);
            }
        }
        Ok(())
    }

    /// The open turn a test steers into.
    #[cfg(test)]
    fn open_turn(&self) -> Option<TurnRef> {
        let inner = lock(&self.inner);
        inner.current().map(|at| inner.turns[at].turn.clone())
    }
}

/// A prompt's frame content and the user message it shows as (one
/// projection, as everywhere a prompt is shown back).
fn user_content(input: &[PromptInputBlock]) -> (Vec<Value>, Vec<UserBlock>) {
    let mut frame = Vec::new();
    let mut shown = Vec::new();
    for block in input {
        match project_user_prompt_block(block) {
            UserTurnBlock::Text { text } => {
                frame.push(json!({"type": "text", "text": text.clone()}));
                if !text.trim().is_empty() {
                    shown.push(UserBlock::Text { text });
                }
            }
            UserTurnBlock::Image {
                data,
                mime_type,
                uri,
            } => {
                frame.push(json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": mime_type.clone(),
                        "data": data.clone(),
                    },
                }));
                shown.push(UserBlock::Image {
                    data,
                    mime_type,
                    uri,
                });
            }
        }
    }
    (frame, shown)
}

/// The command that would start a new native session, if `input` is one: its
/// last text, where the CLI too looks for a command (`cli_offers`: the CLI
/// lists a command of that name, the user's own).
fn clearing_command(
    input: &[PromptInputBlock],
    cli_offers: impl Fn(&str) -> bool,
) -> Option<&'static str> {
    let text = input.iter().rev().find_map(|block| match block {
        PromptInputBlock::Text { text } => Some(text.as_str()),
        _ => None,
    })?;
    let word = text.split_whitespace().next()?;
    ["clear", "reset", "new"]
        .into_iter()
        .find(|name| word.strip_prefix('/') == Some(*name) && !cli_offers(name))
}

/// Why `/clear` (as `typed`) is not run: the CLI would go on in another
/// session, and what was said before would not be this conversation's any
/// more once it is opened again.
fn refuse_clearing(typed: &str) -> Failure {
    Failure::new(
        FailureClass::Request,
        format!(
            "`/{typed}` would start a new conversation that this session can't follow. Start a \
             new session to clear the context."
        ),
    )
}

/// `content` with an MCP server's prompt named as the CLI does:
/// `/mcp:db:query rows` → `/db:query (MCP) rows`.
fn with_native_command(mut content: Vec<Value>, options: &Options) -> Vec<Value> {
    let Some(Value::String(text)) = content.first_mut().and_then(|block| block.get_mut("text"))
    else {
        return content;
    };
    let named = text.strip_prefix('/').map(|command| {
        let end = command.find(char::is_whitespace).unwrap_or(command.len());
        command.split_at(end)
    });
    let native = named.and_then(|(name, rest)| {
        let prompt = name.strip_prefix(MCP_PROMPT_PREFIX)?;
        let theirs = prompt.is_empty() || options.cli_offers_command(name);
        (!theirs).then(|| format!("/{prompt}{MCP_PROMPT_SUFFIX}{rest}"))
    });
    if let Some(native) = native {
        *text = native;
    }
    content
}

/// The stream-json `user` frame for `uuid`, from the user (the CLI follows
/// the `ultracode` keyword only then).
fn user_frame(uuid: &str, content: Vec<Value>, priority: Option<&str>) -> Value {
    let mut frame = json!({
        "type": "user",
        "session_id": "",
        "message": {"role": "user", "content": content},
        "parent_tool_use_id": null,
        "uuid": uuid,
        "origin": {"kind": "human"},
    });
    if let Some(priority) = priority {
        frame["priority"] = Value::from(priority);
    }
    frame
}

fn rejected(class: FailureClass, message: impl Into<String>) -> DispatchOutcome {
    DispatchOutcome::Rejected {
        failure: Failure::new(class, message),
    }
}

/// The text of a prompt made of text only.
fn prompt_text(input: &[PromptInputBlock]) -> Option<String> {
    let mut text = String::new();
    for block in input {
        let PromptInputBlock::Text { text: part } = block else {
            return None;
        };
        text.push_str(part);
    }
    Some(text)
}

/// A `/remote-control` prompt, run here instead of being sent: `Handled`.
async fn run_remote_control(
    session: &ClaudeSession,
    command: RemoteControlCommand,
    dispatch: &Dispatch,
) -> DispatchOutcome {
    let turn_id = Some(dispatch.turn.turn_id.clone());
    match remote_control::set_remote_control(session, command, turn_id).await {
        Ok(_) => DispatchOutcome::Handled,
        // Nothing reached the model.
        Err(DriverError::Failed(failure)) => DispatchOutcome::Rejected { failure: *failure },
        Err(error) => rejected(FailureClass::Request, error.to_string()),
    }
}

/// The answer of a prompt that is a command Codeg runs itself; `None` when it
/// is none, or the CLI offers a command of that name.
async fn own_command(
    session: &ClaudeSession,
    input: &[PromptInputBlock],
) -> Option<Result<String, Failure>> {
    let text = prompt_text(input)?;
    let cli_offers = |name: &str| session.options.cli_offers_command(name);
    if let Some(command) = mcp_command::parse_command(&text) {
        if !cli_offers(MCP_COMMAND) {
            return Some(mcp_command::run(&session.control, &command).await);
        }
    }
    if let Some((name, command)) = plugin_command::parse_command(&text) {
        if !cli_offers(&name) {
            return Some(plugin_command::run(session, &command).await);
        }
    }
    if status_command::is_command(&text) && !cli_offers(STATUS_COMMAND) {
        return Some(Ok(status_command::run(session).await));
    }
    None
}

/// `AgentDriver::prompt`: a `user` frame stamped with the dispatch's uuid.
pub async fn prompt(session: &ClaudeSession, dispatch: Dispatch) -> DispatchOutcome {
    let outbox = session.transport.outbox();
    if outbox.is_closed() {
        return rejected(FailureClass::Transport, "Claude Code's input is closed.");
    }
    let given_way = tokio::select! {
        biased;
        () = session.turn.stop_asked() => None,
        attended = idle_compaction::make_way(session) => Some(attended),
    };
    let Some(_attended) = given_way else {
        return session.turn.stopped_unsent(dispatch.turn);
    };
    if let Some(command) = prompt_text(&dispatch.input)
        .and_then(|text| remote_control::command_for(session, &text))
    {
        return run_remote_control(session, command, &dispatch).await;
    }
    let cli_offers = |name: &str| session.options.cli_offers_command(name);
    if let Some(typed) = clearing_command(&dispatch.input, cli_offers) {
        return DispatchOutcome::Rejected {
            failure: refuse_clearing(typed),
        };
    }
    match own_command(session, &dispatch.input).await {
        Some(Ok(answer)) => {
            session.turn.answered_here(&dispatch, &answer);
            return DispatchOutcome::Handled;
        }
        // Nothing was changed.
        Some(Err(failure)) => return DispatchOutcome::Rejected { failure },
        None => {}
    }
    let uuid = prompt_uuid(&dispatch.op_id);
    let (content, shown) = user_content(&dispatch.input);
    let content = with_native_command(content, &session.options);
    // Whether the CLI said so or not: it takes the prompt once it is done. Not
    // for what is answered here, which it never hears of.
    session.turn.unasked_compaction_over();
    let Some(accepted) = session.turn.register_prompt(&dispatch, &uuid, shown) else {
        return rejected(FailureClass::Transport, "Claude Code has exited.");
    };
    match outbox.send_flushed(&user_frame(&uuid, content, None)).await {
        Ok(()) => session.options.prompt_started(),
        // Nothing was queued.
        Err(TransportError::Encode(error)) => {
            session.turn.withdraw(&uuid);
            return rejected(FailureClass::Request, error.to_string());
        }
        // Queued, and the pipe broke: it may have been read.
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::drivers::claude::turn",
                "[claude] a prompt's delivery is unknown: {error}"
            );
            return DispatchOutcome::Unknown;
        }
    }
    let _ = tokio::time::timeout(ACCEPT_WAIT, accepted).await;
    session.turn.grade(&uuid)
}

/// `Steering::steer`: inject into the running turn `dispatch.turn` names.
pub async fn steer(
    session: &ClaudeSession,
    dispatch: Dispatch,
) -> Result<SteerOutcome, DriverError> {
    let outbox = session.transport.outbox();
    if outbox.is_closed() {
        return Ok(SteerOutcome::PromptRequired);
    }
    let cli_offers = |name: &str| session.options.cli_offers_command(name);
    if let Some(typed) = clearing_command(&dispatch.input, cli_offers) {
        return Err(DriverError::failed(refuse_clearing(typed)));
    }
    let uuid = prompt_uuid(&dispatch.op_id);
    let (content, shown) = user_content(&dispatch.input);
    let content = with_native_command(content, &session.options);
    let Some(priority) = session.turn.register_steer(&dispatch, &uuid, shown) else {
        return Ok(SteerOutcome::PromptRequired);
    };
    match outbox.send_flushed(&user_frame(&uuid, content, Some(priority))).await {
        Ok(()) => Ok(SteerOutcome::Injected),
        Err(error) => {
            session.turn.withdraw(&uuid);
            Err(DriverError::failed(Failure::new(FailureClass::Transport, error.to_string())))
        }
    }
}

/// Stop: the control `interrupt`, answered on a task of its own; the turn
/// settles by its result, or here [`STOP_GRACE`] after the answer.
pub async fn cancel(session: &ClaudeSession) -> Result<(), DriverError> {
    session.turn.stop.notify_waiters();
    let Some(turn) = session.turn.begin_cancel() else {
        return Ok(());
    };
    let state = Arc::clone(&session.turn);
    let control = Arc::clone(&session.control);
    session.runtime.spawn(async move {
        let answer = control.interrupt().await;
        if let Err(error) = &answer {
            tracing::debug!(
                target: "codeg_lib::drivers::claude::turn",
                "[claude] interrupt: {error}"
            );
        }
        if matches!(answer, Ok(()) | Err(ControlError::Refused { .. })) {
            state.interrupt_answered(&turn);
        }
        tokio::time::sleep(STOP_GRACE).await;
        state.stopped(&turn);
    });
    Ok(())
}

/// Ask for a resumed session's context usage on a task of its own: no result
/// has reported it yet. A CLI that refuses leaves it to the first result.
pub(super) fn follow_resumed_context(session: &Arc<ClaudeSession>) {
    let state = Arc::clone(&session.turn);
    let control = Arc::clone(&session.control);
    session.runtime.spawn(async move {
        match ask_context(&control, CONTROL_TIMEOUT).await {
            Ok(Some(usage)) => state.resumed_with(usage),
            Ok(None) => {}
            Err(error) => tracing::debug!(
                target: "codeg_lib::drivers::claude::turn",
                "[claude] get_context_usage: {error}"
            ),
        }
    });
}

/// What the CLI counts in its context: `detail: "summary"` answers from the
/// transcript and local estimates, with no model request.
pub(super) async fn ask_context(
    control: &ControlChannel,
    limit: Duration,
) -> Result<Option<ContextUsage>, ControlError> {
    let fields = Map::from_iter([("detail".to_string(), Value::from("summary"))]);
    let reply = control.request("get_context_usage", fields, limit).await?;
    Ok(summary_usage(&reply.payload))
}

/// The numbers of a `get_context_usage` answer.
fn summary_usage(payload: &Value) -> Option<ContextUsage> {
    let number = |key: &str| payload.get(key).and_then(Value::as_u64);
    let used = number("totalTokens")?;
    let size = number("rawMaxTokens").or_else(|| number("maxTokens"))?;
    (used > 0 && size > 0).then_some(ContextUsage { used, size })
}

/// `TaskControl::stop_task`: `false` when the CLI says no such task runs.
pub async fn stop_task(session: &ClaudeSession, task_id: &str) -> Result<bool, DriverError> {
    match session.control.stop_task(task_id).await {
        Ok(_) => Ok(true),
        Err(super::control::ControlError::Refused { .. }) => Ok(false),
        Err(error) => Err(DriverError::failed(error.into_failure())),
    }
}

/// `load_session`: replay the session's history as items.
pub async fn replay_history(session: &ClaudeSession) -> Result<(), DriverError> {
    session.turn.replay().await
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{CredentialBinding, Item, ItemId};

    use super::*;
    use crate::driver::fake::{FakeHost, FakeHostLog, FakeTurnCall};
    use crate::drivers::claude::transport::{classify, StdoutFrame};

    const FENCE: Fence = Fence(1);

    fn case_dir(case: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/recordings/claude/2.1.352")
            .join(case)
    }

    /// The recorded lines of `case`'s `wire.ndjson`: `(dir, line)`.
    fn wire(case: &str) -> Vec<(String, Value)> {
        let text = std::fs::read_to_string(case_dir(case).join("wire.ndjson")).unwrap();
        text.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .map(|record| {
                (
                    record["dir"].as_str().unwrap_or("").to_string(),
                    record["line"].clone(),
                )
            })
            .collect()
    }

    /// The session the recording ran (from its first frame that names one).
    fn recorded_session(lines: &[(String, Value)]) -> String {
        lines
            .iter()
            .filter(|(dir, _)| dir == "a2c")
            .find_map(|(_, line)| line["session_id"].as_str().filter(|s| !s.is_empty()))
            .unwrap()
            .to_string()
    }

    fn state(session_id: &str, config_dir: Option<PathBuf>) -> (Arc<FakeHost>, Arc<TurnState>) {
        let host = FakeHost::new(FENCE);
        let state = TurnState::new(
            FENCE,
            host.context(),
            TurnSetup {
                session_id: session_id.to_string(),
                segment: "s0".to_string(),
                limits: LimitContext::new(CredentialBinding::new("claude_code:fixture"), None),
                config_dir,
                mcp_servers: HashSet::from(["db".to_string()]),
            },
        );
        (host, Arc::new(state))
    }

    fn turn_ref(uuid: &str) -> TurnRef {
        TurnRef {
            turn_id: TurnId::new(format!("turn-{uuid}")),
            attempt: 1,
        }
    }

    fn dispatch_for(uuid: &str, turn: TurnRef) -> Dispatch {
        Dispatch {
            op_id: uuid.to_string(),
            turn,
            input: vec![PromptInputBlock::Text {
                text: "recorded".to_string(),
            }],
        }
    }

    /// Feed a recording: Codeg's prompts and steers as the driver notes
    /// them, its interrupts as Stop, the CLI's frames as the transport hands
    /// them over. Returns the turn of each prompt, in order.
    fn play(state: &TurnState, lines: &[(String, Value)]) -> Vec<TurnRef> {
        let mut prompts = Vec::new();
        for (dir, line) in lines {
            match dir.as_str() {
                "c2a" if line["type"] == "user" => {
                    let uuid = line["uuid"].as_str().unwrap();
                    assert_eq!(prompt_uuid(uuid), uuid, "recorded uuids are canonical");
                    if line.get("priority").is_some() {
                        let turn = state.open_turn().expect("a steer into an open turn");
                        state
                            .register_steer(&dispatch_for(uuid, turn), uuid, Vec::new())
                            .expect("the turn takes the steer");
                    } else {
                        let turn = turn_ref(uuid);
                        state
                            .register_prompt(&dispatch_for(uuid, turn.clone()), uuid, Vec::new())
                            .unwrap();
                        prompts.push(turn);
                    }
                }
                "c2a" if line.pointer("/request/subtype") == Some(&json!("interrupt")) => {
                    state.begin_cancel();
                }
                "a2c" => {
                    if let StdoutFrame::Message(message) = classify(line.clone()) {
                        state.on_message(message);
                    }
                }
                _ => {}
            }
        }
        prompts
    }

    fn ends(log: &FakeHostLog) -> Vec<TurnEnd> {
        log.turns
            .iter()
            .filter_map(|call| match call {
                FakeTurnCall::TurnEnded(end) => Some(end.clone()),
                _ => None,
            })
            .collect()
    }

    fn consumed(log: &FakeHostLog) -> Vec<String> {
        log.turns
            .iter()
            .filter_map(|call| match call {
                FakeTurnCall::SteerConsumed(op_id) => Some(op_id.clone()),
                _ => None,
            })
            .collect()
    }

    /// Every item id upserted and not retracted, in first-seen order.
    fn live_ids(log: &FakeHostLog) -> Vec<ItemId> {
        let mut ids: Vec<ItemId> = Vec::new();
        let mut retracted = HashSet::new();
        for event in &log.events {
            match event {
                AgentEvent::ItemUpsert { item } if !ids.contains(&item.id) => {
                    ids.push(item.id.clone())
                }
                AgentEvent::ItemRebind { from, to } => {
                    ids.retain(|id| id != from);
                    if !ids.contains(to) {
                        ids.push(to.clone());
                    }
                }
                AgentEvent::ItemClose {
                    item_id,
                    status: ItemStatus::Retracted,
                } => {
                    retracted.insert(item_id.clone());
                }
                _ => {}
            }
        }
        ids.retain(|id| !retracted.contains(id));
        ids
    }

    /// Every item still open at the end of the log.
    fn open_items(log: &FakeHostLog) -> Vec<ItemId> {
        let mut status: Vec<(ItemId, ItemStatus)> = Vec::new();
        for event in &log.events {
            let (id, now) = match event {
                AgentEvent::ItemUpsert { item } => (item.id.clone(), item.status),
                AgentEvent::ItemClose { item_id, status } => (item_id.clone(), *status),
                AgentEvent::ItemRebind { from, to } => {
                    for entry in status.iter_mut().filter(|(id, _)| id == from) {
                        entry.0 = to.clone();
                    }
                    continue;
                }
                _ => continue,
            };
            match status.iter_mut().find(|(known, _)| *known == id) {
                Some(entry) => entry.1 = now,
                None => status.push((id, now)),
            }
        }
        status
            .into_iter()
            .filter(|(_, status)| matches!(status, ItemStatus::Pending | ItemStatus::InProgress))
            .map(|(id, _)| id)
            .collect()
    }

    #[test]
    fn a_resumed_session_shows_its_context_until_a_prompt_is_sent() {
        let answer = json!({
            "categories": [], "totalTokens": 18_240, "maxTokens": 180_000,
            "rawMaxTokens": 200_000, "percentage": 9,
        });
        let usage = summary_usage(&answer).unwrap();
        assert_eq!(
            usage,
            ContextUsage {
                used: 18_240,
                size: 200_000,
            }
        );
        assert_eq!(summary_usage(&json!({})), None);

        let shown = |host: &FakeHost| -> Vec<ContextUsage> {
            host.log()
                .events
                .into_iter()
                .filter_map(|event| match event {
                    AgentEvent::SessionPatch { patch } => patch.context_usage,
                    _ => None,
                })
                .collect()
        };
        let (host, resumed) = state("sess", None);
        resumed.resumed_with(usage);
        assert_eq!(shown(&host), [usage]);
        assert_eq!(resumed.running_work(), None);

        // The answer came after the first prompt: its result is newer.
        let (host, prompted) = state("sess", None);
        let uuid = "7f1f9d8e-3c5b-4c55-9b0a-1d2c3b4a5f60";
        prompted
            .register_prompt(&dispatch_for(uuid, turn_ref(uuid)), uuid, Vec::new())
            .unwrap();
        prompted.resumed_with(usage);
        assert!(shown(&host).is_empty());
        assert_eq!(prompted.running_work(), Some(RunningWork::Turn));
        assert!(!prompted.is_steer(uuid));
    }

    #[test]
    fn a_prompt_settles_by_its_correlated_result() {
        let lines = wire("repeated-prompt");
        let (host, state) = state(&recorded_session(&lines), None);
        let prompts = play(&state, &lines);
        assert_eq!(prompts.len(), 2);
        let log = host.log();
        let ends = ends(&log);
        assert_eq!(
            ends.iter().map(|end| end.turn.clone()).collect::<Vec<_>>(),
            prompts
        );
        assert!(ends
            .iter()
            .all(|end| end.stop_reason == StopReason::EndTurn && end.failure.is_none()));
        assert!(open_items(&log).is_empty(), "{:?}", open_items(&log));
        // The result's usage is the context window.
        assert!(log.events.iter().any(|event| matches!(
            event,
            AgentEvent::SessionPatch { patch } if patch.context_usage.is_some()
        )));
        assert!(state.current_turn().is_none());
    }

    #[test]
    fn a_next_steer_is_consumed_and_one_result_settles_both() {
        let lines = wire("steer");
        let (host, state) = state(&recorded_session(&lines), None);
        let prompts = play(&state, &lines);
        let log = host.log();
        assert_eq!(consumed(&log), ["96509baf-6683-46ff-bb9e-7d87d91972f2"]);
        let ends = ends(&log);
        assert_eq!(ends.len(), 1, "{ends:?}");
        assert_eq!(ends[0].turn, prompts[0]);
        assert_eq!(ends[0].stop_reason, StopReason::EndTurn);
        assert!(open_items(&log).is_empty());
    }

    #[test]
    fn a_now_steer_holds_the_aborted_result_until_the_steers_own() {
        let lines = wire("steer-now");
        let (host, state) = state(&recorded_session(&lines), None);
        // Up to the intermediate `aborted_tools` result: held, not settled.
        let cut = lines
            .iter()
            .position(|(_, line)| line["terminal_reason"] == "aborted_tools")
            .unwrap();
        let prompts = play(&state, &lines[..=cut]);
        assert!(ends(&host.log()).is_empty(), "the held result settled");
        assert_eq!(state.current_turn(), Some(prompts[0].turn_id.clone()));
        play(&state, &lines[cut + 1..]);
        let log = host.log();
        let ends = ends(&log);
        assert_eq!(ends.len(), 1, "{ends:?}");
        assert_eq!(ends[0].turn, prompts[0]);
        // The final result (the steer's) replaced the held one.
        assert_eq!(ends[0].stop_reason, StopReason::EndTurn);
        assert_eq!(consumed(&log), ["cd4caedb-8ade-4f20-9d77-ee5fcae6dcd1"]);
    }

    #[test]
    fn stop_settles_a_held_result() {
        let lines = wire("steer-now");
        let (host, state) = state(&recorded_session(&lines), None);
        let cut = lines
            .iter()
            .position(|(_, line)| line["terminal_reason"] == "aborted_tools")
            .unwrap();
        let prompts = play(&state, &lines[..=cut]);
        assert_eq!(state.begin_cancel(), Some(prompts[0].clone()));
        let ends = ends(&host.log());
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].stop_reason, StopReason::Cancelled);
    }

    #[test]
    fn a_steer_after_the_turn_settled_needs_a_prompt() {
        let lines = wire("repeated-prompt");
        let (_host, state) = state(&recorded_session(&lines), None);
        let prompts = play(&state, &lines);
        let late = dispatch_for("op-late", prompts[0].clone());
        assert!(state
            .register_steer(&late, &prompt_uuid("op-late"), Vec::new())
            .is_none());
    }

    #[test]
    fn an_interrupt_cancels_and_retracts_the_cut_tool_call() {
        let lines = wire("interrupted-stream");
        let (host, state) = state(&recorded_session(&lines), None);
        let prompts = play(&state, &lines);
        let log = host.log();
        let ends = ends(&log);
        assert_eq!(ends.len(), 2, "{ends:?}");
        assert_eq!(ends[0].turn, prompts[0]);
        assert_eq!(ends[0].stop_reason, StopReason::Cancelled);
        assert_eq!(ends[1].turn, prompts[1]);
        assert_eq!(ends[1].stop_reason, StopReason::EndTurn);
        let session = recorded_session(&lines);
        let cut = ItemId::new(format!("s0:claude:{session}:t:toolu_016mU5pY8MXLP36TdwtRjZGo"));
        assert!(log.events.contains(&AgentEvent::ItemClose {
            item_id: cut.clone(),
            status: ItemStatus::Retracted,
        }));
        // Retracted, never failed.
        assert!(!log.events.iter().any(|event| matches!(
            event,
            AgentEvent::ItemClose { item_id, status: ItemStatus::Failed } if *item_id == cut
        )));
        assert!(open_items(&log).is_empty(), "{:?}", open_items(&log));
    }

    #[test]
    fn a_background_subagent_outlives_its_turn_and_its_wake_turn_is_the_agents() {
        let lines = wire("subagent");
        let (host, state) = state(&recorded_session(&lines), None);
        let session = recorded_session(&lines);
        let subagent = ItemId::new(format!(
            "s0:claude:{session}:t:toolu_01Fom5299eYRS9pm8o6DNUrc:subagent"
        ));
        // Up to the parent's result: the turn settles, the child runs on.
        let parent_end = lines
            .iter()
            .position(|(_, line)| {
                line["type"] == "result" && line["user_message_uuid"].is_string()
            })
            .unwrap();
        let prompts = play(&state, &lines[..=parent_end]);
        let log = host.log();
        assert_eq!(ends(&log).len(), 1);
        assert_eq!(ends(&log)[0].turn, prompts[0]);
        assert!(open_items(&log).contains(&subagent), "{:?}", open_items(&log));
        assert!(log.events.iter().any(|event| matches!(
            event,
            AgentEvent::ItemUpsert { item } if matches!(item.body, ItemBody::BackgroundTask { .. })
                && item.status == ItemStatus::InProgress
        )));

        play(&state, &lines[parent_end + 1..]);
        let log = host.log();
        let started: Vec<TurnRef> = log
            .turns
            .iter()
            .filter_map(|call| match call {
                FakeTurnCall::AgentTurnStarted(turn) => Some(turn.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(started.len(), 1, "one wake turn");
        let ends = ends(&log);
        assert_eq!(ends.len(), 2, "{ends:?}");
        assert_eq!(ends[1].turn, started[0]);
        assert_eq!(ends[1].stop_reason, StopReason::EndTurn);
        // The child's work ended with its task.
        assert!(open_items(&log).is_empty(), "{:?}", open_items(&log));
        // The forwarded child reply nests under the call.
        let child_text = ItemId::new(format!(
            "s0:claude:{session}:a:84abb3b7-3242-48dc-814a-80a5bcbeec2c:0"
        ));
        assert!(log.events.iter().any(|event| matches!(
            event,
            AgentEvent::ItemUpsert { item } if item.id == child_text
                && item.parent_id == Some(ItemId::new(format!(
                    "s0:claude:{session}:t:toolu_01Fom5299eYRS9pm8o6DNUrc"
                )))
        )));
    }

    #[test]
    fn a_failed_request_is_a_classified_failure() {
        let lines = wire("failure");
        let (host, state) = state(&recorded_session(&lines), None);
        play(&state, &lines);
        let log = host.log();
        let ends = ends(&log);
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].stop_reason, StopReason::Error);
        let failure = ends[0].failure.clone().unwrap();
        assert_eq!(failure.class, FailureClass::Overloaded);
        assert!(failure.retryable);
        // The retry showed as progress and was cleared.
        let retries: Vec<&Option<_>> = log
            .events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::SessionPatch { patch } => patch.retry.as_ref(),
                _ => None,
            })
            .collect();
        assert!(matches!(retries.first(), Some(Some(status)) if status.attempt == Some(1)));
        assert_eq!(retries.last(), Some(&&None));
    }

    #[test]
    fn an_idle_settles_a_turn_whose_result_is_missing() {
        let lines: Vec<(String, Value)> = wire("repeated-prompt")
            .into_iter()
            .filter(|(_, line)| line["type"] != "result")
            .collect();
        let (host, state) = state(&recorded_session(&lines), None);
        let prompts = play(&state, &lines);
        let ends = ends(&host.log());
        assert_eq!(
            ends.iter().map(|end| end.turn.clone()).collect::<Vec<_>>(),
            prompts
        );
        assert!(ends.iter().all(|end| end.stop_reason == StopReason::EndTurn));
    }

    #[test]
    fn a_repeated_result_ends_nothing_more() {
        let mut lines = wire("repeated-prompt");
        let first = lines
            .iter()
            .position(|(_, line)| line["type"] == "result")
            .unwrap();
        let copy = lines[first].clone();
        lines.push(copy);
        let (host, state) = state(&recorded_session(&lines), None);
        play(&state, &lines);
        assert_eq!(ends(&host.log()).len(), 2);
    }

    #[test]
    fn a_parked_usage_limit_holds_the_turn_open() {
        let (host, state) = state("sess", None);
        let turn = turn_ref("4d4d3b1e-6c8f-4d5e-9b8a-2f3c4d5e6f70");
        let uuid = "4d4d3b1e-6c8f-4d5e-9b8a-2f3c4d5e6f70";
        state
            .register_prompt(&dispatch_for(uuid, turn.clone()), uuid, Vec::new())
            .unwrap();
        let frame = |value: Value| match classify(value) {
            StdoutFrame::Message(message) => message,
            other => panic!("{other:?}"),
        };
        state.on_message(frame(json!({
            "type": "command_lifecycle", "command_uuid": uuid, "state": "started",
            "session_id": "sess", "uuid": "l1",
        })));
        state.on_message(frame(json!({
            "type": "system", "subtype": "api_retry", "session_id": "sess", "uuid": "r1",
            "attempt": 1, "max_retries": 10, "retry_delay_ms": 3_600_000, "error_status": 429,
            "usage_limit": {"rate_limit_type": "five_hour", "resets_at": 1_797_859_800},
        })));
        // Idle while parked: the turn stays open.
        state.on_message(frame(json!({
            "type": "system", "subtype": "session_state_changed", "state": "idle",
            "session_id": "sess", "uuid": "i1",
        })));
        let log = host.log();
        assert!(ends(&log).is_empty());
        let hold = log.turns.iter().find_map(|call| match call {
            FakeTurnCall::Hold(held, Some(TurnHold::UsageLimit { failure })) if *held == turn => {
                Some(failure.clone())
            }
            _ => None,
        });
        let failure = hold.expect("the turn is held on the limit");
        assert_eq!(failure.class, FailureClass::UsageLimit);
        assert!(failure.limit.is_some());
        assert!(log.events.iter().any(|event| matches!(
            event,
            AgentEvent::SessionPatch { patch }
                if matches!(&patch.retry, Some(Some(status)) if status.limit.is_some())
        )));

        // The reset came: the model answers, the turn ends normally.
        state.on_message(frame(json!({
            "type": "stream_event", "session_id": "sess", "uuid": "e1",
            "api_message_id": "msg_1", "event": {"type": "message_start", "message": {"id": "msg_1"}},
        })));
        state.on_message(frame(json!({
            "type": "result", "subtype": "success", "is_error": false, "session_id": "sess",
            "uuid": "res", "terminal_reason": "completed",
            "user_message_uuid": uuid, "user_message_uuids": [uuid],
        })));
        let log = host.log();
        assert!(log
            .turns
            .iter()
            .any(|call| *call == FakeTurnCall::Hold(turn.clone(), None)));
        assert_eq!(ends(&log).len(), 1);
        assert_eq!(ends(&log)[0].stop_reason, StopReason::EndTurn);
    }

    #[test]
    fn a_process_that_exits_on_its_own_fails_the_open_turn_once() {
        let (host, state) = state("sess", None);
        let uuid = "5e5e3b1e-6c8f-4d5e-9b8a-2f3c4d5e6f70";
        state
            .register_prompt(&dispatch_for(uuid, turn_ref(uuid)), uuid, Vec::new())
            .unwrap();
        state.on_exit(&ProcessExit {
            code: Some(3),
            by_close: false,
        });
        state.on_exit(&ProcessExit {
            code: Some(3),
            by_close: false,
        });
        let ends = ends(&host.log());
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].stop_reason, StopReason::Error);
        let failure = ends[0].failure.clone().unwrap();
        assert_eq!(failure.class, FailureClass::Transport);
        assert_eq!(failure.message, "Claude Code exited with code 3");
    }

    #[test]
    fn a_close_leaves_the_open_turn_to_the_shell() {
        let (host, state) = state("sess", None);
        let uuid = "6f6f3b1e-6c8f-4d5e-9b8a-2f3c4d5e6f70";
        state
            .register_prompt(&dispatch_for(uuid, turn_ref(uuid)), uuid, Vec::new())
            .unwrap();
        let before = host.log();
        state.on_exit(&ProcessExit {
            code: Some(0),
            by_close: true,
        });
        assert_eq!(host.log(), before, "nothing after a close");
    }

    #[test]
    fn the_open_root_turn_is_published_as_it_changes() {
        let (_host, state) = state("sess", None);
        let mut watch = state.watch_turn();
        let uuid = "7a7a3b1e-6c8f-4d5e-9b8a-2f3c4d5e6f70";
        let turn = turn_ref(uuid);
        state
            .register_prompt(&dispatch_for(uuid, turn.clone()), uuid, Vec::new())
            .unwrap();
        assert!(watch.has_changed().unwrap());
        assert_eq!(*watch.borrow_and_update(), Some(turn.turn_id.clone()));
        assert_eq!(state.current_turn(), Some(turn.turn_id));
        state.on_exit(&ProcessExit {
            code: Some(1),
            by_close: false,
        });
        assert!(watch.has_changed().unwrap());
        assert_eq!(*watch.borrow_and_update(), None);
    }

    #[test]
    fn a_task_notification_turn_without_uuids_is_the_agents() {
        let (host, state) = state("sess", None);
        let frame = |value: Value| match classify(value) {
            StdoutFrame::Message(message) => message,
            other => panic!("{other:?}"),
        };
        state.on_message(frame(json!({
            "type": "system", "subtype": "task_notification", "session_id": "sess", "uuid": "n1",
            "task_id": "b1", "run_id": "run-1", "status": "completed",
        })));
        state.on_message(frame(json!({
            "type": "system", "subtype": "init", "session_id": "sess", "uuid": "i1",
        })));
        state.on_message(frame(json!({
            "type": "system", "subtype": "status", "status": "requesting", "session_id": "sess",
            "uuid": "s1",
        })));
        let started = host.log().turns.iter().find_map(|call| match call {
            FakeTurnCall::AgentTurnStarted(turn) => Some(turn.clone()),
            _ => None,
        });
        let started = started.expect("the CLI's own turn opened");
        assert_eq!(state.current_turn(), Some(started.turn_id.clone()));
        state.on_message(frame(json!({
            "type": "result", "subtype": "success", "is_error": false, "session_id": "sess",
            "uuid": "res", "terminal_reason": "completed",
            "user_message_uuid": null, "user_message_uuids": null,
            "origin": {"kind": "task-notification", "producer": "session-task", "runId": "run-1"},
        })));
        let ends = ends(&host.log());
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].turn, started);
    }

    /// The CLI began a turn of its own just before a prompt went out, and takes
    /// the prompt into it: what it says from then on is the prompt's answer.
    #[test]
    fn a_prompt_taken_into_a_turn_of_the_clis_has_the_rest_of_it() {
        let (host, state) = state("sess", None);
        // Something else runs on in the background.
        send(
            &state,
            json!({"type": "system", "subtype": "task_started", "session_id": "sess",
                "task_id": "b2", "task_type": "local_bash", "is_backgrounded": true}),
        );
        send(&state, json!({"type": "system", "subtype": "init", "session_id": "sess"}));
        send(
            &state,
            json!({"type": "system", "subtype": "status", "status": "requesting",
                "session_id": "sess"}),
        );
        let own = state.open_turn().expect("the CLI's own turn");
        state
            .register_prompt(&dispatch_for(PROMPT, turn_ref(PROMPT)), PROMPT, Vec::new())
            .unwrap();
        assert_eq!(state.open_turn(), Some(own.clone()), "it is still at its own");

        let lifecycle = |state: &str| {
            json!({"type": "command_lifecycle", "command_uuid": PROMPT, "state": state,
                "session_id": "sess"})
        };
        send(&state, lifecycle("queued"));
        send(&state, lifecycle("started"));
        assert_eq!(state.open_turn(), Some(turn_ref(PROMPT)));
        send(
            &state,
            json!({"type": "assistant", "uuid": "a1", "session_id": "sess",
                "parent_tool_use_id": null, "message": {"id": "m1", "model": "claude-opus-5-5",
                    "content": [{"type": "text", "text": "Hello"}]}}),
        );
        send(&state, result("Hello", None));

        let log = host.log();
        let answer = log.events.iter().find_map(|event| match event {
            AgentEvent::ItemUpsert { item }
                if matches!(item.body, ItemBody::AssistantText { .. }) =>
            {
                item.turn_id.clone()
            }
            _ => None,
        });
        assert_eq!(answer, Some(turn_ref(PROMPT).turn_id));
        let ended: Vec<TurnRef> = ends(&log).into_iter().map(|end| end.turn).collect();
        assert_eq!(ended, [own, turn_ref(PROMPT)]);
        assert_eq!(state.running_work(), Some(RunningWork::Background));
    }

    /// A session opened again, in which a command or an agent was still running
    /// when the process before ended (Claude Code 2.1.358).
    #[test]
    fn what_the_cli_only_takes_down_after_a_resume_is_no_turn() {
        let init = json!({"type": "system", "subtype": "init", "session_id": "sess"});
        let result = |is_error: bool| {
            json!({
                "type": "result", "is_error": is_error, "session_id": "sess", "uuid": "res",
                "subtype": if is_error { "error_during_execution" } else { "success" },
                "user_message_uuid": null, "user_message_uuids": null,
                "origin": {"kind": "task-notification"},
            })
        };
        let notice = json!({
            "type": "system", "subtype": "task_notification", "session_id": "sess",
            "task_id": "b1", "status": "stopped", "reason": "unfinished_at_resume",
        });
        let idle = json!({
            "type": "system", "subtype": "session_state_changed", "state": "idle",
            "session_id": "sess",
        });
        let asks = json!({
            "type": "system", "subtype": "status", "status": "requesting", "session_id": "sess",
        });
        let turns = |lines: &[&Value]| {
            let (host, state) = state("sess", None);
            for line in lines {
                let StdoutFrame::Message(message) = classify((*line).clone()) else {
                    panic!("{line}");
                };
                state.on_message(message);
            }
            let waits = lines.last().is_some_and(|line| **line == init);
            assert_eq!(state.running_work(), waits.then_some(RunningWork::Turn));
            host.log().turns.len()
        };
        assert_eq!(turns(&[&notice, &init, &result(false), &idle]), 0);
        // Nor does what follows make one of it.
        assert_eq!(turns(&[&init, &result(false), &asks]), 0);
        assert_eq!(turns(&[&init, &idle, &asks]), 0);
        // Until it is known what comes of it, nothing is cut off or compacted.
        assert_eq!(turns(&[&notice, &init]), 0);
        // It begins, and ends.
        assert_eq!(turns(&[&notice, &init, &asks, &result(false)]), 2);
        assert_eq!(turns(&[&init, &result(true)]), 2);
    }

    #[test]
    fn prompt_uuids_keep_a_uuid_and_derive_one_otherwise() {
        let uuid = "47945a8e-8e5f-477a-bc20-d37c1f72cb27";
        assert_eq!(prompt_uuid(uuid), uuid);
        let derived = prompt_uuid("op-1");
        assert_eq!(derived, prompt_uuid("op-1"));
        assert_ne!(derived, prompt_uuid("op-2"));
        assert!(uuid::Uuid::parse_str(&derived).is_ok());
        // Not the CLI's form: derived too.
        assert_ne!(prompt_uuid(&uuid.to_uppercase()), uuid.to_uppercase());
    }

    #[test]
    fn prompt_content_is_the_shared_projection() {
        let (frame, shown) = user_content(&[
            PromptInputBlock::Text {
                text: "look".to_string(),
            },
            PromptInputBlock::Image {
                data: "AAAA".to_string(),
                mime_type: "image/png".to_string(),
                uri: None,
            },
        ]);
        assert_eq!(
            frame,
            [
                json!({"type": "text", "text": "look"}),
                json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}),
            ]
        );
        assert_eq!(shown.len(), 2);
        let steer = user_frame("u", frame, Some("next"));
        assert_eq!(steer["priority"], "next");
        assert_eq!(steer["session_id"], "");
        assert_eq!(steer["origin"]["kind"], "human");
    }

    /// A compaction shows while it runs, and ends as the item its transcript
    /// gives; the context is what it left.
    #[tokio::test]
    async fn a_compaction_is_the_item_of_its_transcript() {
        const SESSION: &str = "1f2c0dbd-5405-4ef9-a1e8-32a8efcfe1ee";
        const PROMPT: &str = "47320b77-1019-44b3-a219-9298bf985bf4";
        const BOUNDARY: &str = "39c80b63-2ab8-4fd0-942b-7ee0a5d53eb6";
        const SUMMARY: &str = "38b2fe98-8ab5-44f9-b4d0-4ef4d677d9d9";
        let summary = "This session is being continued from a previous conversation that ran out \
                       of context.\n\n<system-reminder>\nRead\n</system-reminder>\nSummary:\n\
                       The user said hello.\n\nContinue the conversation from where it left off \
                       without asking the user any further questions.";

        let (host, live) = state(SESSION, None);
        live.resumed_with(ContextUsage {
            used: 180_000,
            size: 200_000,
        });
        let turn = turn_ref(PROMPT);
        live.register_prompt(&dispatch_for(PROMPT, turn.clone()), PROMPT, Vec::new())
            .unwrap();
        let send = |frame: Value| match classify(frame) {
            StdoutFrame::Message(message) => live.on_message(message),
            other => panic!("{other:?}"),
        };
        send(json!({"type": "system", "subtype": "status", "status": "compacting",
            "session_id": SESSION, "uuid": "35dc0f7b-ba57-4ef0-8e30-ecc7f58eb3fd"}));
        let started = host.log().events.pop();
        let Some(AgentEvent::ItemUpsert { item: started }) = started else {
            panic!("{started:?}");
        };
        assert_eq!(started.status, ItemStatus::InProgress);
        assert_eq!(started.turn_id.as_ref(), Some(&turn.turn_id));
        send(json!({"type": "system", "subtype": "status", "status": null,
            "compact_result": "success", "session_id": SESSION,
            "uuid": "9c19a473-7174-4780-b175-a2d31dfce67e"}));
        send(json!({"type": "system", "subtype": "compact_boundary", "session_id": SESSION,
            "uuid": BOUNDARY, "compact_metadata": {"trigger": "auto", "pre_tokens": 181_005,
                "post_tokens": 2590, "cumulative_dropped_tokens": 0, "duration_ms": 13}}));
        send(json!({"type": "user", "message": {"role": "user", "content": summary},
            "session_id": SESSION, "parent_tool_use_id": null, "uuid": SUMMARY,
            "isReplay": false, "isSynthetic": true}));
        // What `/compact` prints is no message of the user's.
        send(json!({"type": "user", "message": {"role": "user",
                "content": "<local-command-stdout>Compacted</local-command-stdout>"},
            "session_id": SESSION, "parent_tool_use_id": null,
            "uuid": "45b14ef7-bed2-4179-9da3-e5e1a09525d3", "isReplay": true}));
        send(json!({"type": "result", "subtype": "success", "is_error": false,
            "terminal_reason": "completed", "result": "", "session_id": SESSION,
            "uuid": "2b50cb0a-a955-43a1-b74a-24ea3e2853af", "parent_tool_use_id": null,
            "usage": {"input_tokens": 0, "output_tokens": 0},
            "modelUsage": {"claude-opus-5-5": {"contextWindow": 200_000}},
            "user_message_uuid": PROMPT, "user_message_uuids": [PROMPT]}));

        let log = host.log();
        assert_eq!(ends(&log).len(), 1);
        let used: Vec<u64> = log
            .events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::SessionPatch { patch } => patch.context_usage.map(|usage| usage.used),
                _ => None,
            })
            .collect();
        assert_eq!(used, [180_000, 2590]);
        let compactions = |log: &FakeHostLog| -> Vec<Item> {
            log.events
                .iter()
                .filter_map(|event| match event {
                    AgentEvent::ItemUpsert { item }
                        if matches!(item.body, ItemBody::Unmodelled { .. }) =>
                    {
                        Some(item.clone())
                    }
                    _ => None,
                })
                .collect()
        };
        let shown = compactions(&log);
        assert_eq!(shown.len(), 3, "{shown:?}");
        let done = &shown[2];
        assert!(log.events.contains(&AgentEvent::ItemRebind {
            from: started.id.clone(),
            to: done.id.clone(),
        }));
        assert_eq!(done.turn_id.as_ref(), Some(&turn.turn_id));
        assert!(open_items(&log).is_empty());

        // The transcript the CLI wrote meanwhile.
        let config = tempfile::tempdir().unwrap();
        let bucket = config.path().join("projects").join("-w");
        std::fs::create_dir_all(&bucket).unwrap();
        let records = [
            json!({"type": "user", "uuid": PROMPT, "parentUuid": null, "sessionId": SESSION,
                "timestamp": "2026-11-24T23:45:50.000Z", "cwd": "/w",
                "message": {"role": "user", "content": "recorded"}}),
            json!({"type": "system", "subtype": "compact_boundary", "uuid": BOUNDARY,
                "parentUuid": null, "logicalParentUuid": PROMPT, "sessionId": SESSION,
                "timestamp": "2026-11-24T23:45:52.000Z", "content": "Conversation compacted",
                "compactMetadata": {"trigger": "auto", "preTokens": 181_005,
                    "postTokens": 2590, "durationMs": 13}}),
            json!({"type": "user", "uuid": SUMMARY, "parentUuid": BOUNDARY, "sessionId": SESSION,
                "timestamp": "2026-11-24T23:45:52.172Z", "isCompactSummary": true,
                "isVisibleInTranscriptOnly": true,
                "message": {"role": "user", "content": summary}}),
        ];
        let text: String = records.iter().map(|record| format!("{record}\n")).collect();
        std::fs::write(bucket.join(format!("{SESSION}.jsonl")), text).unwrap();
        let (history_host, history) = state(SESSION, Some(config.path().to_path_buf()));
        history.replay().await.unwrap();
        let read = compactions(&history_host.log());
        assert_eq!(read.len(), 1, "{read:?}");
        assert_eq!(read[0].id, done.id);
        assert_eq!(read[0].status, done.status);
        assert_eq!(read[0].body, done.body);
        let ItemBody::Unmodelled {
            payload: Some(payload),
            ..
        } = &done.body
        else {
            panic!("{done:?}");
        };
        assert_eq!(payload["output"], "The user said hello.");
        assert_eq!(payload["meta"]["contextCompaction"]["trigger"], "automatic");
    }

    const PROMPT: &str = "8b8b3b1e-6c8f-4d5e-9b8a-2f3c4d5e6f70";

    fn send(state: &TurnState, frame: Value) {
        match classify(frame) {
            StdoutFrame::Message(message) => state.on_message(message),
            other => panic!("{other:?}"),
        }
    }

    /// A session with [`PROMPT`] running, whose turn `frames` make.
    fn turn_of(frames: Vec<Value>) -> FakeHostLog {
        let (host, state) = state("sess", None);
        state
            .register_prompt(&dispatch_for(PROMPT, turn_ref(PROMPT)), PROMPT, Vec::new())
            .unwrap();
        for frame in frames {
            send(&state, frame);
        }
        host.log()
    }

    /// The result of [`PROMPT`]'s turn, which asked no model.
    fn result(text: &str, stop_reason: Option<&str>) -> Value {
        json!({"type": "result", "subtype": "success", "is_error": false, "session_id": "sess",
            "uuid": "0e0e3b1e-6c8f-4d5e-9b8a-2f3c4d5e6f70", "terminal_reason": "completed",
            "result": text, "stop_reason": stop_reason, "usage": {"output_tokens": 0},
            "modelUsage": {"claude-opus-5-5": {"contextWindow": 200_000}},
            "user_message_uuid": PROMPT, "user_message_uuids": [PROMPT]})
    }

    /// The replies and the notices (their text) of `log`, in order.
    fn said(log: &FakeHostLog) -> Vec<String> {
        log.events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => match &item.body {
                    ItemBody::AssistantText { text } => Some(text.clone()),
                    ItemBody::Notice { text, .. } => Some(format!("! {text}")),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    /// The call `id` of `tool`, and what the CLI answers it with.
    fn called(id: &str, tool: &str, structured: Value, is_error: bool) -> [Value; 2] {
        let call = json!({"type": "tool_use", "id": id, "name": tool, "input": {}});
        let result = json!({"type": "tool_result", "tool_use_id": id, "content": "Done",
            "is_error": is_error});
        [
            json!({"type": "assistant", "uuid": format!("a-{id}"), "session_id": "sess",
                "parent_tool_use_id": null,
                "message": {"id": format!("m-{id}"), "content": [call]}}),
            json!({"type": "user", "uuid": format!("u-{id}"), "session_id": "sess",
                "parent_tool_use_id": null, "tool_use_result": structured,
                "message": {"role": "user", "content": [result]}}),
        ]
    }

    /// A job Claude scheduled ends with the process, so Codeg hears until when
    /// it waits, and that it does no more once it is deleted.
    #[test]
    fn a_scheduled_job_is_told_until_it_is_deleted() {
        let every_hour = json!({"id": "a", "humanSchedule": "every hour", "recurring": true,
            "maxAgeMs": 0});
        let deleted = json!({"id": "a"});
        let mut frames = Vec::new();
        // One that wasn't made, then the job; a call that has nothing to do
        // with it tells nothing.
        frames.extend(called("t1", "CronCreate", every_hour.clone(), true));
        frames.extend(called("t2", "CronCreate", every_hour, false));
        frames.extend(called("t3", "Bash", json!({"stdout": ""}), false));
        frames.extend(called("t4", "CronDelete", deleted, false));
        let endless = DateTime::<Utc>::MAX_UTC;
        assert_eq!(turn_of(frames).waits_until, [Some(endless), None]);
    }

    #[test]
    fn a_commands_answer_shows_once_whichever_way_it_comes() {
        let answer = "**Tokens:** 20k";
        let only_result = turn_of(vec![result(answer, None)]);
        assert_eq!(said(&only_result), [answer]);
        // It comes before the turn's end, in the turn.
        let Some(AgentEvent::ItemUpsert { item }) = only_result.events.last() else {
            panic!("{:?}", only_result.events);
        };
        assert_eq!(item.turn_id, Some(turn_ref(PROMPT).turn_id));

        let output = json!({"type": "system", "subtype": "local_command_output",
            "content": answer, "session_id": "sess", "uuid": "c1"});
        assert_eq!(said(&turn_of(vec![output, result(answer, None)])), [answer]);
        let synthetic = json!({"type": "assistant", "uuid": "a1", "session_id": "sess",
            "parent_tool_use_id": null, "message": {"id": "m1", "model": "<synthetic>",
                "content": [{"type": "text", "text": answer}]}});
        assert_eq!(
            said(&turn_of(vec![synthetic, result(answer, None)])),
            [answer]
        );
    }

    #[test]
    fn a_blocked_prompt_says_why_once() {
        let why = "Prompt blocked by hook:  no secrets";
        let told = json!({"type": "system", "subtype": "informational", "level": "warning",
            "content": why, "session_id": "sess", "uuid": "n1"});
        let log = turn_of(vec![
            told,
            result("Prompt blocked by hook: no secrets", None),
        ]);
        assert_eq!(said(&log), [format!("! {why}")]);
        assert_eq!(ends(&log).len(), 1);
    }

    #[test]
    fn what_a_plugin_writes_is_a_notice() {
        let line = json!({"type": "system", "subtype": "ui_log", "plugin": "greeter",
            "text": "Hello from a hook", "session_id": "sess", "uuid": "n1"});
        let log = turn_of(vec![line, result("ok", None)]);
        assert_eq!(said(&log)[0], "! greeter: Hello from a hook");
    }

    #[test]
    fn a_refusal_ends_with_its_explanation() {
        let refused = json!({"type": "system", "subtype": "model_refusal_no_fallback",
            "original_model": "claude-opus-5-5", "content": "Declined.",
            "api_refusal_explanation": "It asks for harm.", "session_id": "sess", "uuid": "n1"});
        let log = turn_of(vec![refused, result("", Some("refusal"))]);
        assert_eq!(said(&log), ["It asks for harm."]);
        assert_eq!(ends(&log)[0].stop_reason, StopReason::Refusal);
    }

    #[test]
    fn what_did_not_load_is_told_once() {
        let init = json!({"type": "system", "subtype": "init", "session_id": "sess",
            "uuid": "i1", "user_message_uuids": [PROMPT],
            "mcp_servers": [{"name": "db", "status": "failed"}],
            "plugin_errors": [{"plugin": "fmt@team", "message": "Bad hook"}]});
        assert_eq!(
            said(&turn_of(vec![init.clone(), init])),
            [
                "! MCP server \"db\" failed to start",
                "! Claude Code couldn't load 1 plugin",
            ]
        );
    }

    #[test]
    fn the_context_holds_the_last_request_not_the_turns_sum() {
        let reply = |uuid: &str, read: u64| {
            json!({"type": "assistant", "uuid": uuid, "session_id": "sess",
                "parent_tool_use_id": null, "message": {"id": uuid, "model": "claude-opus-5-5",
                    "content": [{"type": "text", "text": "Hi"}],
                    "usage": {"input_tokens": 10, "cache_read_input_tokens": read,
                        "output_tokens": 1}}})
        };
        let mut child = reply("a3", 900);
        child["parent_tool_use_id"] = json!("toolu_1");
        let mut end = result("Hi", None);
        end["usage"] = json!({"input_tokens": 20, "cache_read_input_tokens": 3000,
            "output_tokens": 50});
        let log = turn_of(vec![
            reply("a1", 1000),
            reply("a2", 2000),
            json!({"type": "stream_event", "session_id": "sess", "uuid": "e1",
                "parent_tool_use_id": null, "api_message_id": "a2",
                "event": {"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                    "usage": {"output_tokens": 40}}}),
            child,
            end,
        ]);
        let shown: Vec<ContextUsage> = log
            .events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::SessionPatch { patch } => patch.context_usage,
                _ => None,
            })
            .collect();
        assert_eq!(
            shown,
            [ContextUsage {
                used: 2050,
                size: 200_000,
            }]
        );
    }

    #[test]
    fn a_command_that_clears_is_found_where_the_cli_looks() {
        let text = |text: &str| PromptInputBlock::Text {
            text: text.to_string(),
        };
        let none = |_: &str| false;
        assert_eq!(clearing_command(&[text(" /clear now")], none), Some("clear"));
        assert_eq!(
            clearing_command(&[text("Context"), text("/new")], none),
            Some("new")
        );
        for other in ["/clearance", "clear", "/compact", "say /clear", ""] {
            assert_eq!(clearing_command(&[text(other)], none), None, "{other}");
        }
        // The user's own command of that name.
        assert_eq!(clearing_command(&[text("/new")], |name| name == "new"), None);
    }

    /// Live item ids equal the ids history gives the same transcript.
    #[tokio::test]
    async fn live_item_ids_are_the_transcripts() {
        for case in [
            "repeated-prompt",
            "steer",
            "steer-now",
            "interrupted-stream",
            "narration",
            "subagent",
        ] {
            let lines = wire(case);
            let session = recorded_session(&lines);
            let (live_host, live) = state(&session, None);
            play(&live, &lines);
            let log = live_host.log();
            // Derived items are Codeg's; a subagent's own items live in its
            // transcript, not the parent's; a `next` steer is written there
            // as a `queued_command` attachment of its own uuid.
            let nested: HashSet<ItemId> = log
                .events
                .iter()
                .filter_map(|event| match event {
                    AgentEvent::ItemUpsert { item }
                        if item.parent_id.is_some()
                            || matches!(
                                item.body,
                                ItemBody::UserMessage {
                                    source: UserMessageSource::Steer,
                                    ..
                                }
                            ) =>
                    {
                        Some(item.id.clone())
                    }
                    _ => None,
                })
                .collect();
            let derived = |id: &ItemId| {
                [":subagent", ":todo", ":plan", ":background"]
                    .iter()
                    .any(|suffix| id.as_str().ends_with(suffix))
                    || id.as_str().contains(":task:")
            };
            let live_ids: Vec<ItemId> = live_ids(&log)
                .into_iter()
                .filter(|id| !derived(id) && !nested.contains(id))
                .collect();

            let (history_host, history) =
                state(&session, Some(case_dir(case).join("transcript")));
            history.replay().await.unwrap();
            let history_ids: HashSet<ItemId> = history_host
                .log()
                .events
                .iter()
                .filter_map(|event| match event {
                    AgentEvent::ItemUpsert { item } => Some(item.id.clone()),
                    _ => None,
                })
                .collect();
            assert!(!history_ids.is_empty(), "{case}: no history read");
            let missing: Vec<&ItemId> = live_ids
                .iter()
                .filter(|id| !history_ids.contains(*id))
                .collect();
            assert!(missing.is_empty(), "{case}: live ids history lacks: {missing:?}");
        }
    }

    // ---- Compaction while idle.

    const HOUR: &str = "ephemeral_1h_input_tokens";
    const FREE: Around = Around {
        busy: false,
        served: true,
    };

    /// An answer of `model`'s to 240 000 tokens, 900 of them written to the
    /// cache as `lifetime` says.
    fn answer(model: &str, lifetime: &str) -> Value {
        let mut answer = json!({"type": "assistant", "session_id": "sess",
            "uuid": format!("a-{model}"), "parent_tool_use_id": null,
            "message": {"id": format!("msg-{model}"), "role": "assistant", "model": model,
                "content": [{"type": "text", "text": "Done"}],
                "usage": {"input_tokens": 10, "cache_read_input_tokens": 239_000,
                    "cache_creation_input_tokens": 900, "output_tokens": 90,
                    "cache_creation": {}}}});
        answer["message"]["usage"]["cache_creation"][lifetime] = json!(900);
        answer
    }

    /// A session whose turn `ended` some time ago: the model was asked once,
    /// and what it was told is kept as `lifetime` says.
    async fn left_alone(lifetime: &str, ended: Value) -> (Arc<FakeHost>, Arc<TurnState>) {
        let (host, state) = state("sess", None);
        state
            .register_prompt(&dispatch_for(PROMPT, turn_ref(PROMPT)), PROMPT, Vec::new())
            .unwrap();
        send(&state, answer("claude-opus-5-5", lifetime));
        send(&state, ended);
        tokio::time::sleep(idle_compaction::DELAY).await;
        (host, state)
    }

    /// Compact it if it is time to; the command's uuid when it was sent one.
    fn compact(state: &TurnState, around: Around) -> Option<String> {
        let switches = Switches {
            on: true,
            min_tokens: 200_000,
        };
        let (outbox, _pipe) = Outbox::new();
        state.compact_unasked(&outbox, Some(switches), around);
        let inner = lock(&state.inner);
        inner.unasked.as_ref().map(|open| open.uuid.clone())
    }

    #[tokio::test(start_paused = true)]
    async fn a_compaction_nobody_asked_for_is_in_the_transcript_and_in_no_turn() {
        let (host, state) = left_alone(HOUR, result("Done", None)).await;
        let before = host.log();
        let uuid = compact(&state, FREE).expect("it is time");
        assert_eq!(state.running_work(), Some(RunningWork::Turn));
        for frame in idle_compaction::recorded::compaction(&uuid, "sess") {
            send(&state, frame);
        }
        let log = host.log();
        assert_eq!(log.turns, before.turns);
        assert!(open_items(&log).is_empty(), "{:?}", open_items(&log));
        assert_eq!(state.current_turn(), None);
        assert_eq!(state.running_work(), None);

        let mut shown: Vec<&Item> = Vec::new();
        let mut context = None;
        for event in &log.events[before.events.len()..] {
            match event {
                AgentEvent::ItemUpsert { item } => shown.push(item),
                AgentEvent::SessionPatch { patch } => {
                    context = patch.context_usage.or(context);
                }
                _ => {}
            }
        }
        assert!(shown.iter().all(|item| item.turn_id.is_none()), "{shown:?}");
        let (command, compaction) = shown.split_first().expect("the command");
        assert_eq!(
            command.body,
            ItemBody::UserMessage {
                source: UserMessageSource::Prompt,
                content: vec![UserBlock::Text {
                    text: "/compact".to_string(),
                }],
                op_id: None,
            }
        );
        assert!(
            compaction
                .iter()
                .all(|item| matches!(&item.body, ItemBody::Unmodelled { frame, .. }
                    if frame == "context_compaction")),
            "{compaction:?}"
        );
        let last = compaction.last().expect("the compaction");
        assert_eq!(last.status, ItemStatus::Completed);
        assert_eq!(context.map(|context| context.used), Some(3200));

        // One each time the conversation is left alone.
        tokio::time::sleep(idle_compaction::DELAY).await;
        assert_eq!(state.compaction_due(), None);
        assert_eq!(compact(&state, FREE), None);
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_compacted_unasked_when_something_is_in_the_way() {
        let done = || result("Done", None);
        let refused = |state: &TurnState, around: Around, why: &str| {
            assert_eq!(compact(state, around), None, "{why}");
            // It had its chance.
            assert_eq!(state.compaction_due(), None, "{why}");
        };

        let (_host, state) = left_alone("ephemeral_5m_input_tokens", done()).await;
        refused(&state, FREE, "the cache is gone after five minutes");

        let (_host, state) = left_alone(HOUR, done()).await;
        state.model_changed();
        send(&state, answer("claude-sonnet-5-5", "not_said"));
        tokio::time::sleep(idle_compaction::DELAY).await;
        refused(&state, FREE, "this model's cache may be gone sooner");

        let (_host, state) = left_alone(HOUR, done()).await;
        let busy = Around { busy: true, ..FREE };
        refused(&state, busy, "a request is open");

        let (_host, state) = left_alone(HOUR, done()).await;
        let out = Around {
            served: false,
            ..FREE
        };
        refused(&state, out, "the source is out");

        let (_host, state) = left_alone(HOUR, done()).await;
        if let Some((_, on_the_wall)) = &mut lock(&state.inner).cache.answered {
            *on_the_wall -= chrono::Duration::hours(2);
        }
        refused(&state, FREE, "the computer slept");

        let (_host, state) = left_alone(HOUR, done()).await;
        let near = json!({"type": "rate_limit_event", "session_id": "sess", "uuid": "r1",
            "rate_limit_info": {"status": "allowed_warning", "rateLimitType": "five_hour"}});
        send(&state, near);
        refused(&state, FREE, "the plan is nearly used up");

        let (_host, state) = left_alone(HOUR, done()).await;
        let task = json!({"type": "system", "subtype": "task_started", "session_id": "sess",
            "uuid": "t1", "task_id": "b1", "task_type": "local_bash", "description": "Build",
            "is_backgrounded": true});
        send(&state, task);
        refused(&state, FREE, "a command runs in the background");

        let mut failed = result("API Error: 529 Overloaded", None);
        failed["is_error"] = json!(true);
        let (host, state) = left_alone(HOUR, failed).await;
        assert!(ends(&host.log())[0].failure.is_some());
        refused(&state, FREE, "the conversation stopped");
    }

    #[tokio::test(start_paused = true)]
    async fn whoever_uses_the_session_comes_before_its_compaction() {
        // Before it: there is none.
        let (_host, state) = left_alone(HOUR, result("Done", None)).await;
        let (attended, running) = TurnState::attend(&state);
        assert!(running.is_none());
        drop(attended);
        assert_eq!(state.compaction_due(), None);

        // During it: it is given up, once, and they wait for its end.
        let (host, state) = left_alone(HOUR, result("Done", None)).await;
        let uuid = compact(&state, FREE).expect("it is time");
        let frames = idle_compaction::recorded::compaction(&uuid, "sess");
        let compacting = frames
            .iter()
            .position(|frame| frame["status"] == "compacting")
            .unwrap();
        for frame in &frames[..=compacting] {
            send(&state, frame.clone());
        }
        let (_first, running) = TurnState::attend(&state);
        let mut running = running.expect("a compaction");
        assert!(running.first);
        let (_second, too) = TurnState::attend(&state);
        assert!(too.is_some_and(|running| !running.first));
        assert_eq!(running.over.has_changed().ok(), Some(false));

        let failed = json!({"type": "system", "subtype": "status", "status": null,
            "session_id": "sess", "uuid": "s2", "compact_result": "failed",
            "compact_error": "Compaction canceled."});
        send(&state, failed);
        send(&state, frames.last().expect("the CLI is idle").clone());
        assert!(running.over.changed().await.is_err(), "it is over");
        let last = host.log().events.into_iter().rev().find_map(|event| match event {
            AgentEvent::ItemUpsert { item } => Some(item.status),
            _ => None,
        });
        assert_eq!(last, Some(ItemStatus::Cancelled));
        assert_eq!(ends(&host.log()).len(), 1, "the first turn's");
    }
}
