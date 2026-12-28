//! claude driver: `control` (task D6).
//!
//! The stream-json control protocol, both ways (DESIGN §3.3, §16.2):
//!
//! - Codeg's requests ([`ControlChannel::request`] and the typed helpers:
//!   `initialize`, `interrupt`, `set_model`, `set_permission_mode`,
//!   `apply_flag_settings`, `stop_task`, `rewind_files`, `reload_plugins`,
//!   `mcp_*`) carry a `codeg-<n>` request id; the answer is matched by it. A
//!   request that isn't answered in time is given up with a
//!   `control_cancel_request`, and an answer that comes later is dropped (as
//!   is the CLI's echo of an answer Codeg sent).
//! - The CLI's requests (`can_use_tool`, `hook_callback`, `mcp_message`,
//!   `elicitation`, …) go to a [`ControlHandler`], each on a task of its
//!   own. Its [`ControlAnswer`] is written back; a `Deferred` one is
//!   answered later through [`ControlChannel::answer`]. The default handler
//!   answers every request with an error, so the CLI is never left waiting.
//!   The CLI's `control_cancel_request` aborts the task and tells the
//!   handler ([`ControlHandler::withdrawn`]). The requests a CLI still has
//!   open when Codeg joins (the `initialize` answer's
//!   `pending_permission_requests`, `pending_user_dialog_requests` and
//!   `pending_elicitation_requests`) go to the same handler. A request is
//!   handled once by its id: a copy that arrives again (live, or replayed)
//!   while it is open or after it was answered or withdrawn is dropped.
//! - When the process is gone ([`ControlChannel::on_exit`]) everything still
//!   waiting fails with [`ControlError::Exited`], once; later requests fail
//!   at once.
//!
//! Version floor: 2.1.280 (the catalog's `floor_version`), checked on the
//! `initialize` answer ([`check_version`]). What a newer CLI adds is read
//! from that answer's `capabilities` ([`InitializeResponse::has_capability`]),
//! never from the version number.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use codeg_protocol::agent::{Failure, FailureClass};
use codeg_protocol::models::agent::AgentType;
use serde_json::{json, Map, Value};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::lock;
use super::transport::{
    ControlOutcome, ControlResponse, IncomingControlRequest, Outbox, ProcessExit, StdoutFrame,
    StreamMessage, TransportError,
};

/// How long the CLI may take to answer `initialize` (it loads settings,
/// plugins and MCP servers first).
pub const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(60);
/// How long it may take to answer any other request.
pub const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long it may take to answer `interrupt`.
pub const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(10);

/// The capability of a CLI that refuses to load its plugins again while the
/// session is at work.
pub const REFUSES_IF_BUSY: &str = "reload_plugins_refuse_if_busy_v1";

/// Where an `initialize` answer lists the CLI's requests still open.
pub const PENDING_REQUEST_LISTS: &[&str] = &[
    "pending_permission_requests",
    "pending_user_dialog_requests",
    "pending_elicitation_requests",
];

/// The `native_code` of a failure for a CLI older than the floor.
pub const VERSION_BELOW_FLOOR: &str = "version_below_floor";

const REQUEST_ID_PREFIX: &str = "codeg-";

/// A success answer: its payload (`response.response`, `{}` when the
/// request was only acknowledged) and the whole `response` object.
#[derive(Debug, Clone, PartialEq)]
pub struct ControlReply {
    pub payload: Value,
    pub envelope: Value,
}

#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    #[error("Claude Code exited{}", exit_note(.code))]
    Exited { code: Option<i32> },
    #[error("Claude Code did not answer `{subtype}` within {} s", .after.as_secs())]
    Timeout { subtype: String, after: Duration },
    #[error("Claude Code refused `{subtype}`: {message}")]
    Refused {
        subtype: String,
        /// The CLI's own words.
        message: String,
        /// Why, when it says (`not_first_party`, …).
        refusal_cause: Option<String>,
    },
    #[error(transparent)]
    Transport(#[from] TransportError),
}

fn exit_note(code: &Option<i32>) -> String {
    match code {
        Some(code) => format!(" with code {code}"),
        None => String::new(),
    }
}

impl ControlError {
    /// The failure a caller reports: a refusal is the request's
    /// (`Request`, its cause as the native code); anything else is the
    /// connection's (`Transport`; a timeout may succeed when sent again).
    pub fn into_failure(self) -> Failure {
        let message = self.to_string();
        match self {
            Self::Refused { refusal_cause, .. } => {
                let mut failure = Failure::new(FailureClass::Request, message);
                failure.native_code = refusal_cause;
                failure
            }
            Self::Timeout { .. } => {
                let mut failure = Failure::new(FailureClass::Transport, message);
                failure.retryable = true;
                failure
            }
            Self::Exited { .. } | Self::Transport(_) => {
                Failure::new(FailureClass::Transport, message)
            }
        }
    }
}

/// What Codeg answers a request from the CLI.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlAnswer {
    /// `subtype: success` with this payload.
    Success(Value),
    /// `subtype: error` with this message.
    Error(String),
    /// Nothing yet: the handler answers through [`ControlChannel::answer`]
    /// (a permission card waiting for the user).
    Deferred,
}

/// Where the CLI's control requests go.
#[async_trait]
pub trait ControlHandler: Send + Sync {
    /// Answer `request`. The default refuses it, so a request nobody
    /// handles is answered rather than left hanging.
    async fn handle(&self, request: IncomingControlRequest) -> ControlAnswer {
        ControlAnswer::Error(format!(
            "Codeg does not handle `{}` requests",
            request.subtype
        ))
    }

    /// The CLI no longer needs the answer to `request_id` (its
    /// `control_cancel_request`); a `handle` still running for it has been
    /// aborted.
    fn withdrawn(&self, _request_id: &str) {}
}

/// A [`ControlHandler`] that refuses everything.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHandler;

impl ControlHandler for NoHandler {}

struct Pending {
    subtype: String,
    reply: oneshot::Sender<Result<ControlReply, ControlError>>,
}

#[derive(Default)]
struct ChannelState {
    /// Codeg's requests waiting for an answer, by request id.
    pending: HashMap<String, Pending>,
    /// The CLI's requests not answered or withdrawn yet, by request id:
    /// the handler's task while it runs, `None` once it deferred.
    inbound: HashMap<String, Option<JoinHandle<()>>>,
    /// The CLI's requests answered or withdrawn; a copy of one that arrives
    /// later isn't handled again.
    settled: HashSet<String>,
    /// Set once the process is gone.
    ended: Option<ProcessExit>,
}

/// The control protocol over one process's stdio.
pub struct ControlChannel {
    outbox: Outbox,
    handler: Arc<dyn ControlHandler>,
    state: Arc<Mutex<ChannelState>>,
    next_id: AtomicU64,
}

impl std::fmt::Debug for ControlChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = lock(&self.state);
        f.debug_struct("ControlChannel")
            .field("pending", &state.pending.len())
            .field("inbound", &state.inbound.len())
            .field("ended", &state.ended)
            .finish()
    }
}

impl ControlChannel {
    pub fn new(outbox: Outbox, handler: Arc<dyn ControlHandler>) -> Self {
        Self {
            outbox,
            handler,
            state: Arc::default(),
            next_id: AtomicU64::new(0),
        }
    }

    /// How the process ended, once it has.
    pub fn ended(&self) -> Option<ProcessExit> {
        lock(&self.state).ended
    }

    /// Send the request `subtype` with `fields` and wait up to `timeout` for
    /// its answer. Dropping the future gives the request up as a timeout
    /// does (`control_cancel_request`).
    pub async fn request(
        &self,
        subtype: &str,
        fields: Map<String, Value>,
        timeout: Duration,
    ) -> Result<ControlReply, ControlError> {
        let request_id = format!(
            "{REQUEST_ID_PREFIX}{}",
            self.next_id.fetch_add(1, Ordering::Relaxed) + 1
        );
        let mut request = fields;
        request.insert("subtype".to_string(), Value::from(subtype));
        let (reply, answer) = oneshot::channel();
        {
            let mut state = lock(&self.state);
            if let Some(exit) = state.ended {
                return Err(ControlError::Exited { code: exit.code });
            }
            state.pending.insert(
                request_id.clone(),
                Pending {
                    subtype: subtype.to_string(),
                    reply,
                },
            );
        }
        let waiting = Waiting {
            channel: self,
            request_id: &request_id,
        };
        self.outbox.send(&json!({
            "type": "control_request",
            "request_id": request_id,
            "request": request,
        }))?;
        let outcome = match tokio::time::timeout(timeout, answer).await {
            Ok(Ok(result)) => result,
            // Only `on_exit` drops a waiter unanswered.
            Ok(Err(_)) => Err(ControlError::Exited {
                code: self.ended().and_then(|exit| exit.code),
            }),
            Err(_) => Err(ControlError::Timeout {
                subtype: subtype.to_string(),
                after: timeout,
            }),
        };
        drop(waiting);
        outcome
    }

    /// `initialize`: the first request of every process.
    pub async fn initialize(
        &self,
        request: &InitializeRequest,
    ) -> Result<InitializeResponse, ControlError> {
        let reply = self
            .request("initialize", request.fields(), INITIALIZE_TIMEOUT)
            .await?;
        Ok(InitializeResponse::from_reply(reply))
    }

    /// `interrupt`: stop the running turn, and drop the messages the CLI
    /// still holds queued for it (each closes with a `cancelled` lifecycle).
    /// Without `cancel_queued` it would go on with them right after the stop;
    /// a CLI too old to know the field ignores it.
    pub async fn interrupt(&self) -> Result<(), ControlError> {
        let fields = object([("cancel_queued", Value::Bool(true))]);
        self.request("interrupt", fields, INTERRUPT_TIMEOUT)
            .await
            .map(|_| ())
    }

    /// `set_model`; `None` goes back to the default model.
    pub async fn set_model(&self, model: Option<&str>) -> Result<ControlReply, ControlError> {
        let mut fields = Map::new();
        if let Some(model) = model {
            fields.insert("model".to_string(), Value::from(model));
        }
        self.request("set_model", fields, CONTROL_TIMEOUT).await
    }

    pub async fn set_permission_mode(&self, mode: &str) -> Result<ControlReply, ControlError> {
        let fields = object([("mode", Value::from(mode))]);
        self.request("set_permission_mode", fields, CONTROL_TIMEOUT)
            .await
    }

    /// `apply_flag_settings`: settings layered over the session's, as
    /// `--settings` would (effort, fast mode, …).
    pub async fn apply_flag_settings(&self, settings: Value) -> Result<ControlReply, ControlError> {
        let fields = object([("settings", settings)]);
        self.request("apply_flag_settings", fields, CONTROL_TIMEOUT)
            .await
    }

    pub async fn stop_task(&self, task_id: &str) -> Result<ControlReply, ControlError> {
        let fields = object([("task_id", Value::from(task_id))]);
        self.request("stop_task", fields, CONTROL_TIMEOUT).await
    }

    /// `rewind_files` to just before the user message `user_message_id`;
    /// with `dry_run`, only what it would change.
    pub async fn rewind_files(
        &self,
        user_message_id: &str,
        dry_run: bool,
    ) -> Result<ControlReply, ControlError> {
        let fields = object([
            ("user_message_id", Value::from(user_message_id)),
            ("dry_run", Value::from(dry_run)),
        ]);
        self.request("rewind_files", fields, CONTROL_TIMEOUT).await
    }

    /// `reload_plugins`: load the plugins from disk again, unless the session
    /// is at work. Only a CLI with [`REFUSES_IF_BUSY`] looks whether it is.
    pub async fn reload_plugins(&self, limit: Duration) -> Result<ControlReply, ControlError> {
        let fields = object([("refuse_if_busy", Value::Bool(true))]);
        self.request("reload_plugins", fields, limit).await
    }

    pub async fn mcp_status(&self) -> Result<ControlReply, ControlError> {
        self.request("mcp_status", Map::new(), CONTROL_TIMEOUT)
            .await
    }

    pub async fn mcp_toggle(
        &self,
        server_name: &str,
        enabled: bool,
    ) -> Result<ControlReply, ControlError> {
        let fields = object([
            ("serverName", Value::from(server_name)),
            ("enabled", Value::from(enabled)),
        ]);
        self.request("mcp_toggle", fields, CONTROL_TIMEOUT).await
    }

    pub async fn mcp_reconnect(&self, server_name: &str) -> Result<ControlReply, ControlError> {
        let fields = object([("serverName", Value::from(server_name))]);
        self.request("mcp_reconnect", fields, CONTROL_TIMEOUT)
            .await
    }

    /// `mcp_set_servers`: `servers` in `--mcp-config`'s `mcpServers` shape.
    pub async fn mcp_set_servers(&self, servers: Value) -> Result<ControlReply, ControlError> {
        let fields = object([("servers", servers)]);
        self.request("mcp_set_servers", fields, CONTROL_TIMEOUT)
            .await
    }

    /// Take the control protocol's frames; hand back everything else.
    pub fn route(&self, frame: StdoutFrame) -> Option<StreamMessage> {
        match frame {
            StdoutFrame::ControlRequest(request) => self.on_request(request),
            StdoutFrame::ControlResponse(response) => self.on_response(response),
            StdoutFrame::ControlCancel { request_id } => self.on_cancel(&request_id),
            StdoutFrame::KeepAlive => {}
            StdoutFrame::Message(message) => return Some(message),
        }
        None
    }

    /// An answer from the CLI. The `initialize` answer's pending CLI
    /// requests go to the handler, before the answer is handed on.
    pub fn on_response(&self, response: ControlResponse) {
        let pending = lock(&self.state).pending.remove(&response.request_id);
        let Some(pending) = pending else {
            // Given up already, or the CLI's echo of an answer Codeg sent.
            tracing::trace!(
                target: "codeg_lib::drivers::claude::control",
                "[claude] dropped a control answer for {}, which nothing waits for",
                response.request_id
            );
            return;
        };
        let result = match response.outcome {
            ControlOutcome::Success(payload) => {
                if pending.subtype == "initialize" {
                    for request in pending_requests(&response.envelope) {
                        self.on_request(request);
                    }
                }
                Ok(ControlReply {
                    payload,
                    envelope: response.envelope,
                })
            }
            ControlOutcome::Error {
                error,
                refusal_cause,
            } => Err(ControlError::Refused {
                subtype: pending.subtype,
                message: error,
                refusal_cause,
            }),
        };
        let _ = pending.reply.send(result);
    }

    /// A request from the CLI: handled on a task of its own, once per
    /// request id.
    pub fn on_request(&self, request: IncomingControlRequest) {
        let request_id = request.request_id.clone();
        let handler = Arc::clone(&self.handler);
        let outbox = self.outbox.clone();
        let state = Arc::clone(&self.state);
        // Held while the task is registered, so a task that finishes at
        // once still finds itself in `inbound`.
        let mut registry = lock(&self.state);
        if registry.ended.is_some() {
            return;
        }
        if registry.inbound.contains_key(&request_id) || registry.settled.contains(&request_id) {
            tracing::debug!(
                target: "codeg_lib::drivers::claude::control",
                "[claude] dropped a second copy of the CLI's request {request_id}"
            );
            return;
        }
        let id = request_id.clone();
        let task = tokio::spawn(async move {
            let answer = handler.handle(request).await;
            let frame = answer_frame(&id, &answer);
            {
                let mut state = lock(&state);
                // Gone: withdrawn, answered through `answer` meanwhile, or
                // the process ended. Nothing is written.
                let Some(slot) = state.inbound.get_mut(&id) else {
                    return;
                };
                if frame.is_none() {
                    // Deferred: open until `answer` or a withdrawal.
                    *slot = None;
                    return;
                }
                state.inbound.remove(&id);
                state.settled.insert(id);
            }
            if let Some(frame) = frame {
                let _ = outbox.send(&frame);
            }
        });
        registry.inbound.insert(request_id, Some(task));
    }

    /// The CLI's `control_cancel_request` for one of its requests.
    pub fn on_cancel(&self, request_id: &str) {
        let open = {
            let mut state = lock(&self.state);
            state.settled.insert(request_id.to_string());
            state.inbound.remove(request_id)
        };
        let Some(task) = open else {
            return;
        };
        if let Some(task) = task {
            task.abort();
        }
        self.handler.withdrawn(request_id);
    }

    /// Answer a request the handler [deferred](ControlAnswer::Deferred)
    /// (or one it is still handling: that handler is stopped). `Ok(false)`
    /// when the request isn't open: never received, answered already, or
    /// withdrawn.
    pub fn answer(&self, request_id: &str, answer: ControlAnswer) -> Result<bool, ControlError> {
        let Some(frame) = answer_frame(request_id, &answer) else {
            // Nothing to write: still open, if it was.
            return Ok(lock(&self.state).inbound.contains_key(request_id));
        };
        let running = {
            let mut state = lock(&self.state);
            if let Some(exit) = state.ended {
                return Err(ControlError::Exited { code: exit.code });
            }
            let Some(running) = state.inbound.remove(request_id) else {
                return Ok(false);
            };
            state.settled.insert(request_id.to_string());
            running
        };
        // Answered here: its handler's own answer would be a second one.
        if let Some(task) = running {
            task.abort();
        }
        self.outbox.send(&frame)?;
        Ok(true)
    }

    /// The ids of the CLI's requests still open.
    pub fn open_requests(&self) -> Vec<String> {
        let mut open: Vec<String> = lock(&self.state).inbound.keys().cloned().collect();
        open.sort();
        open
    }

    /// The process is gone: fail every request still waiting and stop every
    /// handler still running. Only the first call does anything.
    pub fn on_exit(&self, exit: &ProcessExit) {
        let (pending, inbound) = {
            let mut state = lock(&self.state);
            if state.ended.is_some() {
                return;
            }
            state.ended = Some(*exit);
            (
                std::mem::take(&mut state.pending),
                std::mem::take(&mut state.inbound),
            )
        };
        for task in inbound.into_values().flatten() {
            task.abort();
        }
        for pending in pending.into_values() {
            let _ = pending
                .reply
                .send(Err(ControlError::Exited { code: exit.code }));
        }
    }
}

/// One of Codeg's requests while it waits; gives it up when dropped
/// unanswered.
struct Waiting<'a> {
    channel: &'a ControlChannel,
    request_id: &'a str,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let abandoned = lock(&self.channel.state)
            .pending
            .remove(self.request_id)
            .is_some();
        if abandoned {
            let _ = self.channel.outbox.send(&json!({
                "type": "control_cancel_request",
                "request_id": self.request_id,
            }));
        }
    }
}

/// The CLI's requests an `initialize` answer lists as still open, from
/// every list in [`PENDING_REQUEST_LISTS`].
pub fn pending_requests(envelope: &Value) -> Vec<IncomingControlRequest> {
    PENDING_REQUEST_LISTS
        .iter()
        .filter_map(|list| envelope.get(*list).and_then(Value::as_array))
        .flatten()
        .filter_map(IncomingControlRequest::from_frame)
        .collect()
}

fn answer_frame(request_id: &str, answer: &ControlAnswer) -> Option<Value> {
    let response = match answer {
        ControlAnswer::Success(payload) => json!({
            "subtype": "success",
            "request_id": request_id,
            "response": payload,
        }),
        ControlAnswer::Error(error) => json!({
            "subtype": "error",
            "request_id": request_id,
            "error": error,
        }),
        ControlAnswer::Deferred => return None,
    };
    Some(json!({ "type": "control_response", "response": response }))
}

fn object<const N: usize>(fields: [(&str, Value); N]) -> Map<String, Value> {
    fields
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
}

// ---------------------------------------------------------------------------
// initialize.
// ---------------------------------------------------------------------------

/// What Codeg asks for in `initialize`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InitializeRequest {
    /// SDK hook callbacks (`{event: [{matcher, hookCallbackIds}]}`).
    pub hooks: Option<Value>,
    /// `prompt_suggestion` messages after each turn, each a request to the
    /// model.
    pub prompt_suggestions: bool,
    /// Subagents' text as `stream_event`s with their `parent_tool_use_id`.
    pub forward_subagent_text: bool,
    /// The user can stop each background task by itself (`stop_task`). A CLI
    /// not told so ends them all with every `interrupt`.
    pub per_task_stop: bool,
    /// Anything else, as sent.
    pub extra: Map<String, Value>,
}

impl InitializeRequest {
    fn fields(&self) -> Map<String, Value> {
        let mut fields = self.extra.clone();
        if let Some(hooks) = &self.hooks {
            fields.insert("hooks".to_string(), hooks.clone());
        }
        fields.insert(
            "promptSuggestions".to_string(),
            Value::Bool(self.prompt_suggestions),
        );
        if self.forward_subagent_text {
            fields.insert("forwardSubagentText".to_string(), Value::Bool(true));
        }
        if self.per_task_stop {
            fields.insert("perTaskStopAffordance".to_string(), Value::Bool(true));
        }
        fields
    }
}

/// The `initialize` answer, as far as the driver reads it; the rest is in
/// `raw` (models, commands, account, …).
#[derive(Debug, Clone, PartialEq)]
pub struct InitializeResponse {
    pub claude_code_version: Option<String>,
    /// What this CLI supports beyond the floor (`ui_surface_v1`, …).
    pub capabilities: Vec<String>,
    pub current_permission_mode: Option<String>,
    pub pid: Option<u32>,
    /// The CLI's requests still open when Codeg joined (permissions,
    /// dialogs, elicitations); already handed to the [`ControlHandler`].
    pub pending_requests: Vec<IncomingControlRequest>,
    pub raw: Value,
}

impl InitializeResponse {
    pub fn from_reply(reply: ControlReply) -> Self {
        let payload = reply.payload;
        let text = |key: &str| payload.get(key).and_then(Value::as_str).map(str::to_string);
        Self {
            claude_code_version: text("claude_code_version"),
            capabilities: payload
                .get("capabilities")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            current_permission_mode: text("current_permission_mode"),
            pid: payload
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|pid| u32::try_from(pid).ok()),
            pending_requests: pending_requests(&reply.envelope),
            raw: payload,
        }
    }

    /// Whether the CLI says it supports `capability`.
    pub fn has_capability(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|name| name == capability)
    }
}

/// The failure for a Claude Code older than the catalog's floor; `None`
/// when it may be used. A version that is missing or doesn't parse passes:
/// the CLI is not refused on a guess.
pub fn check_version(version: Option<&str>) -> Option<Failure> {
    let record = crate::agents::catalog::record(AgentType::ClaudeCode)?;
    let version = version?;
    if record.meets_floor(version) != Some(false) {
        return None;
    }
    let floor = record.floor_version.as_deref().unwrap_or_default();
    let mut failure = Failure::new(
        FailureClass::Request,
        format!(
            "Claude Code {version} is older than {floor}, the oldest version Codeg works with. \
             Update Claude Code and try again."
        ),
    );
    failure.native_code = Some(VERSION_BELOW_FLOOR.to_string());
    Some(failure)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::super::transport::memory::{
        answering_initialize, control_error, control_success, silent, MemoryPeer, MemorySpawner,
        Responder,
    };
    use super::super::transport::{FrameRouter, Transport};
    use super::*;

    struct Route(Arc<ControlChannel>);

    impl FrameRouter for Route {
        fn on_frame(&self, frame: StdoutFrame) {
            self.0.route(frame);
        }
        fn on_exit(&self, exit: &ProcessExit) {
            self.0.on_exit(exit);
        }
    }

    struct Fixture {
        channel: Arc<ControlChannel>,
        transport: Transport,
        peer: Arc<MemoryPeer>,
    }

    fn fixture(spawner: &MemorySpawner, handler: Arc<dyn ControlHandler>) -> Fixture {
        let (outbox, pipe) = Outbox::new();
        let channel = Arc::new(ControlChannel::new(outbox, handler));
        let transport = Transport::start(
            spawner.open(),
            pipe,
            Arc::new(Route(Arc::clone(&channel))),
        );
        let peer = spawner.peers().pop().unwrap();
        Fixture {
            channel,
            transport,
            peer,
        }
    }

    fn request_id(frame: &Value) -> String {
        frame["request_id"].as_str().unwrap().to_string()
    }

    async fn settle() {
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn answers_are_matched_to_their_requests_by_id() {
        let spawner = MemorySpawner::new(silent());
        let f = fixture(&spawner, Arc::new(NoHandler));
        let channel = Arc::clone(&f.channel);
        let first = tokio::spawn({
            let channel = Arc::clone(&channel);
            async move { channel.set_permission_mode("plan").await }
        });
        let second = tokio::spawn({
            let channel = Arc::clone(&channel);
            async move { channel.stop_task("task-7").await }
        });
        assert!(f.peer.until_received(2).await);
        let sent = f.peer.received();
        let ids: Vec<String> = sent.iter().map(request_id).collect();
        assert_ne!(ids[0], ids[1]);
        assert!(ids.iter().all(|id| id.starts_with("codeg-")));

        // Answered the other way round.
        for (frame, id) in sent.iter().zip(&ids).rev() {
            let subtype = frame["request"]["subtype"].as_str().unwrap();
            f.peer
                .send(control_success(id, json!({ "answered": subtype })));
        }
        let first = first.await.unwrap().unwrap();
        let second = second.await.unwrap().unwrap();
        assert_eq!(first.payload, json!({ "answered": "set_permission_mode" }));
        assert_eq!(second.payload, json!({ "answered": "stop_task" }));

        let mode = sent
            .iter()
            .find(|frame| frame["request"]["subtype"] == "set_permission_mode")
            .unwrap();
        assert_eq!(
            *mode,
            json!({
                "type": "control_request",
                "request_id": mode["request_id"],
                "request": { "subtype": "set_permission_mode", "mode": "plan" },
            })
        );
        f.transport.close().await;
    }

    #[tokio::test]
    async fn a_refusal_carries_the_clis_words_and_cause() {
        let responder: Responder = Arc::new(|frame: &Value| {
            let mut error = control_error(&request_id(frame), "Remote Control is unavailable.");
            error["response"]["refusal_cause"] = json!("not_first_party");
            vec![error]
        });
        let spawner = MemorySpawner::new(responder);
        let f = fixture(&spawner, Arc::new(NoHandler));
        let error = f.channel.mcp_status().await.unwrap_err();
        assert!(matches!(
            &error,
            ControlError::Refused { subtype, refusal_cause, .. }
                if subtype == "mcp_status" && refusal_cause.as_deref() == Some("not_first_party")
        ));
        let failure = error.into_failure();
        assert_eq!(failure.class, FailureClass::Request);
        assert_eq!(failure.native_code.as_deref(), Some("not_first_party"));
        assert_eq!(
            failure.message,
            "Claude Code refused `mcp_status`: Remote Control is unavailable."
        );
        f.transport.close().await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_unanswered_request_times_out_and_is_cancelled() {
        let spawner = MemorySpawner::new(silent());
        let f = fixture(&spawner, Arc::new(NoHandler));
        let error = f
            .channel
            .request("mcp_reconnect", Map::new(), Duration::from_secs(3))
            .await
            .unwrap_err();
        assert!(matches!(
            &error,
            ControlError::Timeout { subtype, after }
                if subtype == "mcp_reconnect" && *after == Duration::from_secs(3)
        ));
        assert!(error.into_failure().retryable);

        assert!(f.peer.until_received(2).await);
        let sent = f.peer.received();
        let id = request_id(&sent[0]);
        assert_eq!(
            sent[1],
            json!({ "type": "control_cancel_request", "request_id": id })
        );

        // A late answer is dropped; the channel carries on.
        f.peer.send(control_success(&id, json!({})));
        settle().await;
        let next = tokio::spawn({
            let channel = Arc::clone(&f.channel);
            async move { channel.interrupt().await }
        });
        assert!(f.peer.until_received(3).await);
        let interrupt = &f.peer.received()[2];
        assert_eq!(
            interrupt["request"],
            json!({ "subtype": "interrupt", "cancel_queued": true })
        );
        let next_id = request_id(interrupt);
        assert_ne!(next_id, id);
        f.peer.send(control_success(&next_id, json!({})));
        next.await.unwrap().unwrap();
        f.transport.close().await;
    }

    #[tokio::test]
    async fn a_request_nobody_handles_is_answered_with_an_error() {
        let spawner = MemorySpawner::new(silent());
        let f = fixture(&spawner, Arc::new(NoHandler));
        f.peer.send(json!({
            "type": "control_request",
            "request_id": "cli-1",
            "request": { "subtype": "can_use_tool", "tool_name": "Bash", "input": {} },
        }));
        assert!(f.peer.until_received(1).await);
        assert_eq!(
            f.peer.received()[0],
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "error",
                    "request_id": "cli-1",
                    "error": "Codeg does not handle `can_use_tool` requests",
                },
            })
        );
        f.transport.close().await;
    }

    /// Answers hooks at once, defers permissions, and never finishes an
    /// elicitation (noting when that handler is stopped); notes withdrawals.
    #[derive(Default)]
    struct Scripted {
        handled: Mutex<Vec<String>>,
        deferred: Mutex<Vec<String>>,
        withdrawn: Mutex<Vec<String>>,
        stopped: Mutex<Vec<String>>,
    }

    /// Notes `id` in `stopped` when dropped (its handler's task stopped).
    struct NoteStop<'a>(&'a Mutex<Vec<String>>, String);

    impl Drop for NoteStop<'_> {
        fn drop(&mut self) {
            lock(self.0).push(std::mem::take(&mut self.1));
        }
    }

    #[async_trait]
    impl ControlHandler for Scripted {
        async fn handle(&self, request: IncomingControlRequest) -> ControlAnswer {
            lock(&self.handled).push(request.request_id.clone());
            match request.subtype.as_str() {
                "hook_callback" => ControlAnswer::Success(json!({ "continue": true })),
                "can_use_tool" => {
                    lock(&self.deferred).push(request.request_id);
                    ControlAnswer::Deferred
                }
                _ => {
                    let _stopped = NoteStop(&self.stopped, request.request_id);
                    std::future::pending().await
                }
            }
        }

        fn withdrawn(&self, request_id: &str) {
            lock(&self.withdrawn).push(request_id.to_string());
        }
    }

    #[tokio::test]
    async fn the_handler_answers_now_later_or_not_at_all() {
        let spawner = MemorySpawner::new(silent());
        let handler = Arc::new(Scripted::default());
        let f = fixture(&spawner, handler.clone());

        f.peer.send(json!({
            "type": "control_request",
            "request_id": "cli-hook",
            "request": { "subtype": "hook_callback", "callback_id": "h1", "input": {} },
        }));
        assert!(f.peer.until_received(1).await);
        assert_eq!(
            f.peer.received()[0],
            control_success("cli-hook", json!({ "continue": true }))
        );

        f.peer.send(json!({
            "type": "control_request",
            "request_id": "cli-tool",
            "request": { "subtype": "can_use_tool", "tool_name": "Write", "input": {} },
        }));
        settle().await;
        assert_eq!(*lock(&handler.deferred), ["cli-tool"]);
        assert_eq!(f.peer.received().len(), 1, "a deferred answer waits");
        let allow = json!({ "behavior": "allow", "updatedInput": {}, "toolUseID": "toolu_1" });
        assert!(f
            .channel
            .answer("cli-tool", ControlAnswer::Success(allow.clone()))
            .unwrap());
        assert!(f.peer.until_received(2).await);
        assert_eq!(f.peer.received()[1], control_success("cli-tool", allow));
        // Answered: a second answer writes nothing.
        assert!(!f
            .channel
            .answer("cli-tool", ControlAnswer::Error("again".to_string()))
            .unwrap());

        f.peer.send(json!({
            "type": "control_request",
            "request_id": "cli-ask",
            "request": { "subtype": "elicitation", "mcp_server_name": "s", "message": "?" },
        }));
        settle().await;
        f.peer.send(json!({ "type": "control_cancel_request", "request_id": "cli-ask" }));
        settle().await;
        assert_eq!(*lock(&handler.withdrawn), ["cli-ask"]);
        assert_eq!(f.peer.received().len(), 2, "a withdrawn request isn't answered");
        f.transport.close().await;
    }

    #[tokio::test]
    async fn answering_a_request_still_being_handled_stops_its_handler() {
        let spawner = MemorySpawner::new(silent());
        let handler = Arc::new(Scripted::default());
        let f = fixture(&spawner, handler.clone());
        f.peer.send(json!({
            "type": "control_request",
            "request_id": "cli-ask",
            "request": { "subtype": "elicitation", "mcp_server_name": "s", "message": "?" },
        }));
        settle().await;
        assert_eq!(*lock(&handler.handled), ["cli-ask"]);
        assert!(lock(&handler.stopped).is_empty(), "its handler still runs");
        assert_eq!(f.channel.open_requests(), ["cli-ask"]);

        let decline = json!({ "action": "decline" });
        assert!(f
            .channel
            .answer("cli-ask", ControlAnswer::Success(decline.clone()))
            .unwrap());
        assert!(f.peer.until_received(1).await);
        settle().await;
        assert_eq!(*lock(&handler.stopped), ["cli-ask"], "the answer stops it");
        assert_eq!(
            answers_to(&f.peer, "cli-ask"),
            [control_success("cli-ask", decline)]
        );
        assert!(f.channel.open_requests().is_empty());
        // Answered: a withdrawal after it has nothing to withdraw.
        f.peer.send(json!({ "type": "control_cancel_request", "request_id": "cli-ask" }));
        settle().await;
        assert!(lock(&handler.withdrawn).is_empty());
        f.transport.close().await;
    }

    fn cli_request(request_id: &str, subtype: &str) -> Value {
        json!({
            "type": "control_request",
            "request_id": request_id,
            "request": { "subtype": subtype, "input": {} },
        })
    }

    /// Answers `initialize` with these `pending_*_requests` lists.
    fn initialize_listing(pending: Value) -> Responder {
        Arc::new(move |frame: &Value| {
            if frame["request"]["subtype"] != "initialize" {
                return Vec::new();
            }
            let payload = json!({ "claude_code_version": "2.1.352" });
            let mut answer = control_success(&request_id(frame), payload);
            for (list, requests) in pending.as_object().unwrap() {
                answer["response"][list.as_str()] = requests.clone();
            }
            vec![answer]
        })
    }

    /// Every answer written for `request_id`.
    fn answers_to(peer: &MemoryPeer, request_id: &str) -> Vec<Value> {
        peer.received()
            .into_iter()
            .filter(|frame| {
                frame["type"] == "control_response"
                    && frame["response"]["request_id"] == request_id
            })
            .collect()
    }

    #[tokio::test]
    async fn requests_pending_at_initialize_are_handled_once() {
        let spawner = MemorySpawner::new(initialize_listing(json!({
            "pending_permission_requests": [cli_request("cli-p", "can_use_tool")],
        })));
        let f = fixture(&spawner, Arc::new(NoHandler));
        let response = f
            .channel
            .initialize(&InitializeRequest::default())
            .await
            .unwrap();
        assert_eq!(response.pending_requests.len(), 1);
        assert_eq!(response.pending_requests[0].request_id, "cli-p");
        // The same request again, live.
        f.peer.send(cli_request("cli-p", "can_use_tool"));
        settle().await;
        let answers = answers_to(&f.peer, "cli-p");
        assert_eq!(answers.len(), 1, "{answers:?}");
        assert_eq!(answers[0]["response"]["subtype"], "error");
        f.transport.close().await;
    }

    #[tokio::test]
    async fn a_deferred_pending_request_stays_open_until_answered() {
        let spawner = MemorySpawner::new(initialize_listing(json!({
            "pending_permission_requests": [cli_request("cli-p", "can_use_tool")],
            "pending_user_dialog_requests": [cli_request("cli-d", "request_user_dialog")],
            "pending_elicitation_requests": [cli_request("cli-e", "elicitation")],
        })));
        let handler = Arc::new(Scripted::default());
        let f = fixture(&spawner, handler.clone());
        f.channel
            .initialize(&InitializeRequest::default())
            .await
            .unwrap();
        // A live copy of the deferred one, before and after it is answered.
        f.peer.send(cli_request("cli-p", "can_use_tool"));
        settle().await;
        let mut handled = lock(&handler.handled).clone();
        handled.sort();
        assert_eq!(handled, ["cli-d", "cli-e", "cli-p"]);
        assert_eq!(*lock(&handler.deferred), ["cli-p"]);
        assert_eq!(f.channel.open_requests(), ["cli-d", "cli-e", "cli-p"]);
        assert!(answers_to(&f.peer, "cli-p").is_empty());

        let allow = json!({ "behavior": "allow", "updatedInput": {} });
        assert!(f
            .channel
            .answer("cli-p", ControlAnswer::Success(allow))
            .unwrap());
        f.peer.send(cli_request("cli-p", "can_use_tool"));
        settle().await;
        assert_eq!(answers_to(&f.peer, "cli-p").len(), 1);
        assert_eq!(lock(&handler.handled).len(), 3);
        assert_eq!(f.channel.open_requests(), ["cli-d", "cli-e"]);

        // A withdrawal closes one too; a copy after it isn't handled.
        f.peer.send(json!({ "type": "control_cancel_request", "request_id": "cli-e" }));
        f.peer.send(cli_request("cli-e", "elicitation"));
        settle().await;
        assert_eq!(*lock(&handler.withdrawn), ["cli-e"]);
        assert_eq!(lock(&handler.handled).len(), 3);
        assert_eq!(f.channel.open_requests(), ["cli-d"]);
        f.transport.close().await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_exit_with_stdout_still_open_fails_what_waits() {
        let spawner = MemorySpawner::new(silent());
        let f = fixture(&spawner, Arc::new(NoHandler));
        let waiting = tokio::spawn({
            let channel = Arc::clone(&f.channel);
            async move { channel.set_model(None).await }
        });
        assert!(f.peer.until_received(1).await);
        f.peer.exit_keeping_stdout(Some(1));
        let error = waiting.await.unwrap().unwrap_err();
        assert!(matches!(error, ControlError::Exited { code: Some(1) }));
    }

    #[tokio::test]
    async fn the_process_ending_fails_what_waits_once() {
        let spawner = MemorySpawner::new(silent());
        let f = fixture(&spawner, Arc::new(NoHandler));
        let waiting = tokio::spawn({
            let channel = Arc::clone(&f.channel);
            async move { channel.set_model(Some("opus")).await }
        });
        assert!(f.peer.until_received(1).await);
        f.peer.exit(Some(1));
        let error = waiting.await.unwrap().unwrap_err();
        assert!(matches!(error, ControlError::Exited { code: Some(1) }));
        assert_eq!(error.to_string(), "Claude Code exited with code 1");
        assert_eq!(error.into_failure().class, FailureClass::Transport);

        // Later requests fail at once, and a second exit changes nothing.
        let later = f.channel.interrupt().await.unwrap_err();
        assert!(matches!(later, ControlError::Exited { code: Some(1) }));
        f.channel.on_exit(&ProcessExit {
            code: Some(9),
            by_close: true,
        });
        assert_eq!(f.channel.ended().unwrap().code, Some(1));
        assert!(matches!(
            f.channel.answer("cli-1", ControlAnswer::Error("x".to_string())),
            Err(ControlError::Exited { .. })
        ));
    }

    #[tokio::test]
    async fn initialize_asks_for_what_the_driver_reads() {
        let recorded = recorded_initialize_answer();
        let spawner = MemorySpawner::new(answering_initialize(recorded["response"].clone()));
        let f = fixture(&spawner, Arc::new(NoHandler));
        let request = InitializeRequest {
            hooks: Some(json!({ "PreToolUse": [] })),
            prompt_suggestions: true,
            forward_subagent_text: true,
            per_task_stop: true,
            extra: Map::new(),
        };
        let response = f.channel.initialize(&request).await.unwrap();
        let received = f.peer.received();
        assert_eq!(
            received[0]["request"],
            json!({
                "subtype": "initialize",
                "hooks": { "PreToolUse": [] },
                "promptSuggestions": true,
                "forwardSubagentText": true,
                "perTaskStopAffordance": true,
            })
        );
        assert_eq!(response.claude_code_version.as_deref(), Some("2.1.352"));
        assert_eq!(response.current_permission_mode.as_deref(), Some("default"));
        assert_eq!(response.pid, Some(52243));
        assert!(response.has_capability("ui_surface_v1"));
        assert!(!response.has_capability("no_such_capability"));
        assert_eq!(check_version(response.claude_code_version.as_deref()), None);
        f.transport.close().await;
    }

    #[test]
    fn the_initialize_answer_is_read_from_the_recording() {
        let envelope = recorded_initialize_answer();
        let response = InitializeResponse::from_reply(ControlReply {
            payload: envelope["response"].clone(),
            envelope: envelope.clone(),
        });
        assert_eq!(response.claude_code_version.as_deref(), Some("2.1.352"));
        assert!(response.pending_requests.is_empty());
        assert!(response.raw["models"].is_array());
    }

    #[test]
    fn the_version_floor_is_the_catalogs() {
        let failure = check_version(Some("2.1.279")).unwrap();
        assert_eq!(failure.class, FailureClass::Request);
        assert_eq!(failure.native_code.as_deref(), Some(VERSION_BELOW_FLOOR));
        assert!(failure.message.contains("2.1.279"));
        assert!(failure.message.contains("2.1.280"));
        assert_eq!(check_version(Some("2.1.280")), None);
        assert_eq!(check_version(Some("2.2.0")), None);
        // Not refused on a guess.
        assert_eq!(check_version(None), None);
        assert_eq!(check_version(Some("not a version")), None);
    }

    /// The `response` object of the recorded `initialize` answer.
    fn recorded_initialize_answer() -> Value {
        let wire = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/recordings/claude/2.1.352/permission/wire.ndjson");
        let text = std::fs::read_to_string(wire).unwrap();
        text.lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|record| record["seq"] == 2)
            .map(|record| record["line"]["response"].clone())
            .unwrap()
    }
}
