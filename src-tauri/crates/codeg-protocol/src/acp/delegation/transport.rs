//! Wire format for `codeg-mcp` companion ↔ main process round-trip over UDS
//! (Unix) or named pipe (Windows).
//!
//! The frame is dead simple: a little-endian `u32` byte length followed by
//! that many bytes of UTF-8 JSON. One request, one response — the companion
//! reopens the socket per `tools/call`. This trades a few extra connects for
//! a wire that's trivial to test and that doesn't need multiplexing
//! (a parent makes at most one delegation call at a time from the LLM's
//! perspective — the broker handles concurrency at a higher level).
//!
//! Why length-prefix instead of newline-delimited JSON? The LLM-issued
//! `task` arguments can contain newlines, and we'd rather avoid escaping
//! them into a single line. JSON-RPC over stdio uses newlines because
//! Content-Length headers add complexity; for an internal UDS we can do
//! better.
//!
//! ### Message shapes
//!
//! Inbound traffic is a tagged [`BrokerMessage`] enum, one variant per MCP
//! tool plus the MCP cancel notification:
//!   * `call` — [`BrokerRequest`] for `delegate_to_agent`; returns a
//!     [`BrokerResponse`] wrapping a `DelegationTaskReport` (a `Running` ack, or
//!     a terminal report).
//!   * `status` — [`BrokerStatusRequest`] for `get_delegation_status`. Carries a
//!     `task_ids` list (one or many) and an optional `wait_ms` long-poll —
//!     omitted is an immediate snapshot, an explicit `0` blocks until a task is
//!     terminal, a positive value is a bounded wait. Returns a `{ "tasks": [..] }`
//!     envelope with one task report per requested id (in request order); a
//!     batch wait wakes as soon as ANY requested task reaches a terminal state.
//!   * `cancel_task` — [`BrokerCancelTaskRequest`] for `cancel_delegation`;
//!     returns a task report.
//!   * `resume_task` — [`BrokerResumeTaskRequest`] for `resume_delegation`;
//!     returns a task report (a `Running` ack under the unchanged task id, or
//!     a refusal).
//!   * `steer_task` — [`BrokerSteerTaskRequest`] for `steer_delegation`;
//!     returns a task report saying how the message reached the running
//!     child (or why it did not).
//!   * `cancel` — fire-and-forget [`BrokerCancelRequest`] from MCP
//!     `notifications/cancelled`, targeting an in-flight `delegate_to_agent`
//!     or `resume_delegation` call by `external_handle`; gets a `Value::Null`
//!     ack.
//!
//! All arms are authenticated by the same per-launch `token`.
//!
//! ### Version coupling
//!
//! The companion (`codeg-mcp`) and the listener (inside the codeg main
//! process) ship in the SAME release artifact — the Tauri bundle, the
//! server Docker image, and the standalone binary tree all install both
//! binaries at the same path. The MCP config pointing the agent CLI at
//! `codeg-mcp` uses an absolute path that is replaced atomically by the
//! upgrade, so an old-version companion talking to a new-version listener
//! is not a supported configuration. As a consequence this protocol does
//! NOT carry a version field and the tagged-enum cutover from the older
//! plain-`BrokerRequest` frame is deliberately non-backward-compatible —
//! a stale companion would fail to decode and surface as a JSON-RPC
//! error to the LLM, which is preferable to silent misbehavior.

use std::io;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::acp::chat_authoring::{NewAutomationSpec, NewWorkTaskSpec};
use crate::acp::question::QuestionSpec;

/// One delegation call's worth of input forwarded from the companion to the
/// main process. The main process re-validates `token` and maps
/// `parent_connection_id` to the live ACP connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerRequest {
    /// Shared secret minted by the main process when it spawned the agent CLI;
    /// the agent passes it through to the companion via `--token`. Rejects
    /// anything else.
    pub token: String,
    /// codeg-internal ACP connection UUID for the parent session.
    pub parent_connection_id: String,
    /// The MCP `tool_use_id` for the LLM-issued `delegate_to_agent` call.
    /// Used to bind the eventual child outcome back to the parent's
    /// tool_use_id in the UI / DB.
    pub parent_tool_use_id: String,
    /// Opaque companion-minted token (one per `tools/call`). The broker
    /// keys its `cancel_by_external_handle` lookup off this value so an
    /// MCP-side `notifications/cancelled` can target this specific call.
    /// Older companions / tests can omit it; missing handles disable the
    /// cancel path for that call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_handle: Option<String>,
    /// Raw `arguments` JSON from the MCP `tools/call` request, schema-shaped
    /// per [`super::tool_schema_json`]. The main process re-parses into
    /// [`super::types::DelegationRequest`].
    pub input: Value,
}

/// Cancel an in-flight delegation by its companion-minted
/// `external_handle`. Sent fire-and-forget — the listener acknowledges by
/// writing an empty [`BrokerResponse`] so the companion can detect a
/// broken socket, but the response body carries no information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerCancelRequest {
    pub token: String,
    pub external_handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Query the status (and, optionally, block briefly for the result) of one or
/// more previously-issued delegation tasks by their broker `task_id`s. Backs the
/// `get_delegation_status` MCP tool. Authenticated by the same per-launch
/// `token`; the listener scopes each lookup to the token's parent connection
/// so one parent can't read another's tasks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerStatusRequest {
    pub token: String,
    /// One or many task ids to resolve. The companion forwards the MCP
    /// `task_ids` array into this list (trimmed, de-duplicated, order-preserving).
    /// The listener returns one report per id, in this order.
    pub task_ids: Vec<String>,
    /// How long the listener may block waiting for a task to reach a terminal
    /// state before returning the current (possibly still-running) snapshot.
    /// `None` (omitted) returns an immediate snapshot; an explicit `0` blocks
    /// with no timeout until a task finishes (long-running children); any
    /// positive value is a long-poll the listener clamps to a hard ceiling so a
    /// single bounded call can't hang unbounded. For a batch the wait resolves as
    /// soon as ANY requested task reaches a terminal state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,
}

/// Cancel a previously-issued delegation task by its broker `task_id`. Backs
/// the `cancel_delegation` MCP tool. Distinct from [`BrokerCancelRequest`],
/// which targets an in-flight `tools/call` by its companion-minted
/// `external_handle` for MCP `notifications/cancelled`; this targets a running
/// task the LLM is explicitly stopping by id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerCancelTaskRequest {
    pub token: String,
    pub task_id: String,
}

/// Resume a previously-canceled / interrupted delegation task by its broker
/// `task_id`. Backs the `resume_delegation` MCP tool. Carries NO task text —
/// the tool continues the ORIGINAL task in the child's resumed session; the
/// optional `reason` is bounded interruption context, never new instructions.
/// `external_handle` mirrors [`BrokerRequest::external_handle`]: a
/// `notifications/cancelled` during resume setup must tear the re-spawned
/// child back down.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerResumeTaskRequest {
    pub token: String,
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_handle: Option<String>,
}

/// Send a message into a running delegated task. Backs the `steer_delegation`
/// MCP tool: the delegating agent's counterpart of the live feedback a person
/// types into a running session. It rides the child's own live-feedback
/// channel — pushed into the running turn where the child's agent takes that,
/// otherwise left for the child's next `check_user_feedback` — and is refused
/// for a task that is not running. Scoped like `cancel_delegation`: only the
/// task's own parent can reach it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerSteerTaskRequest {
    pub token: String,
    pub task_id: String,
    /// What the delegating agent wants the child to know, as it wrote it.
    pub message: String,
}

/// Pull the pending live-feedback notes for the parent session. Backs the
/// `check_user_feedback` MCP tool. Authenticated by the same per-launch
/// `token`; the listener resolves the parent connection from it and scopes the
/// drain to that connection so one parent can't read another's feedback.
/// Always returns an immediate snapshot — no blocking wait.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerFeedbackRequest {
    pub token: String,
}

/// Confirm delivery of feedback notes, marking them `Delivered`. Sent by the
/// companion AFTER its `check_user_feedback` round-trip wins (i.e. it is
/// returning the result to the agent), NOT by the listener at UDS-write time —
/// so a per-request cancel that suppresses the agent-facing response (the agent
/// staying alive) leaves the notes pending for the next check (at-least-once).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerCommitFeedbackRequest {
    pub token: String,
    pub ids: Vec<String>,
}

/// Ask the user one or more multiple-choice questions and BLOCK until they
/// answer. Backs the `ask_user_question` MCP tool. Authenticated by the same
/// per-launch `token`; the listener resolves the parent connection from it,
/// registers the questions (broadcasting the card to every attached client),
/// and parks the response until the user answers (or the tool call is canceled,
/// detected via peer-close on this connection). The companion has already
/// validated the schema, so `questions` is well-formed and carries stable ids.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerAskRequest {
    pub token: String,
    pub questions: Vec<QuestionSpec>,
    /// A personal assistant's brain names the input of its turn the
    /// question is for (`for`), so it shows where that input came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_input: Option<String>,
}

/// Resolve a session the user referenced (`codeg://session/<id>`) into its
/// metadata + stats, optionally with its recent messages. Backs the
/// `get_session_info` MCP tool. Authenticated by the same per-launch `token`; the
/// lookup is by codeg's internal conversation id (the number in the reference),
/// so — unlike the delegation arms — it is NOT scoped to the parent connection
/// (any non-deleted session the user references can be read).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerSessionRequest {
    pub token: String,
    /// codeg's internal conversation PK (the number in `codeg://session/<id>`).
    pub session_id: i32,
    /// How many of the most recent turns to include as compacted text. `None` /
    /// `0` → metadata only (no transcript parse); a positive value is clamped to
    /// [`crate::acp::session_info::MAX_SESSION_MESSAGES`] by the resolver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_messages: Option<u32>,
    #[serde(default)]
    pub refresh: bool,
}

/// Rename the calling conversation or one of its direct delegation children.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerRenameSessionRequest {
    pub token: String,
    pub session_id: Option<i32>,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerStopSessionRequest {
    pub token: String,
    pub session_id: Option<i32>,
}

/// Read transcript history with the same token and readable-session scope as
/// BrokerSessionRequest. Options are re-bounded by the production resolver.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerSessionHistoryRequest {
    pub token: String,
    pub session_id: i32,
    pub options: crate::acp::session_info::SessionHistoryOptions,
}

/// Report a progress milestone for the work task driving the parent session.
/// Backs the `task_progress` MCP tool. Authenticated by the per-launch `token`;
/// the listener resolves the parent connection from it and the task engine maps
/// that to the owning task + execution generation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerTaskProgressRequest {
    pub token: String,
    pub message: String,
}

/// Report the final verdict (+ optional summary) for the work task driving the
/// parent session. Backs the `task_complete` MCP tool; the verdict decides how
/// the task settles when the turn ends.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerTaskCompleteRequest {
    pub token: String,
    pub verdict: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The comment drafted for each forge thread the task came from — only
    /// when the task context asked for it. Stored as a draft the user reviews
    /// before it is posted (see `forge::thread_reply`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thread_replies: Vec<ThreadReply>,
}

/// One entry of `task_complete`'s `thread_replies`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadReply {
    pub number: i64,
    pub body: String,
}

/// The JSON Schema `submit_result` takes, for the companion's `tools/list`.
/// Answered `{"schema": <schema>}` — `null` when the caller's connection was
/// asked for no result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerResultSchemaRequest {
    pub token: String,
}

/// A result handed in with `submit_result`. Answered with a serialized
/// [`crate::cli_run::output_schema::SubmitOutcome`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerSubmitResultRequest {
    pub token: String,
    /// The tool call's arguments, as the agent gave them.
    #[serde(default)]
    pub result: Value,
}

/// Create an automation (scheduled or manual) from the chat the caller is in.
/// Backs the `create_automation` MCP tool. Authenticated by the per-launch
/// `token`; the listener resolves the caller's conversation + working directory
/// from it so the target folder can default to the caller's own project.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerCreateAutomationRequest {
    pub token: String,
    pub spec: NewAutomationSpec,
}

/// Queue a task on the work-task board from the chat the caller is in. Backs the
/// `create_work_task` MCP tool; same token scoping as the automation arm.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerCreateWorkTaskRequest {
    pub token: String,
    pub spec: NewWorkTaskSpec,
}

/// One call of a personal-agent tool (`assistant_list`, `project_list`,
/// `dispatch`, `dispatch_followup`, `item_list`, `item_read`, `item_update`,
/// `timeline_read`). One message for the whole group: the companion only checks
/// the call's shape, and the app — which alone knows whether the caller is the
/// personal agent's current connection — validates and answers it. Answered
/// with a `personal_agent::tools::ToolOutcome`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerPersonalAgentRequest {
    pub token: String,
    pub tool: String,
    #[serde(default)]
    pub arguments: serde_json::Value,
}

/// List the built-in browser's tabs as an agent may see them. Backs the
/// `browser_list_tabs` MCP tool. Authenticated by the per-launch `token`, and
/// — like [`BrokerSessionRequest`] and for the same single-tenant reason — not
/// scoped to the caller's parent connection: a browser tab belongs to the user,
/// not to a conversation, and the backend is not told which folder one was
/// opened in. What any given agent may *read* of a tab is the per-tab grant,
/// which is a decision the person makes tab by tab.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerBrowserTabsRequest {
    pub token: String,
}

/// Read one shared page. Backs the `browser_snapshot` MCP tool; the grant check
/// and the audit line both happen behind it, in `agent_snapshot_core`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerBrowserSnapshotRequest {
    pub token: String,
    pub tab_id: String,
    /// Cap on the rendered tree, in characters. `None` →
    /// [`crate::acp::browser_tools::DEFAULT_SNAPSHOT_MAX_CHARS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chars: Option<usize>,
}

/// Act on one shared page. Backs the five action tools (`browser_click`,
/// `browser_hover`, `browser_type`, `browser_press_key`,
/// `browser_select_option`), which differ only in the action they carry; the
/// `control` check, the ref check and the audit line all happen behind it, in
/// `agent_act_core`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerBrowserActRequest {
    pub token: String,
    pub tab_id: String,
    pub request: crate::browser::agent::ActionRequest,
}

/// What one shared page printed to its console. Backs the
/// `browser_console_messages` MCP tool; the grant check and the audit line
/// happen behind it, in `agent_console_core`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerBrowserConsoleRequest {
    pub token: String,
    pub tab_id: String,
    #[serde(default)]
    pub query: crate::browser::console::ConsoleQuery,
}

/// A screenshot of one shared page. Backs the `browser_screenshot` MCP tool;
/// the grant check, the ref check for a crop and the audit line happen
/// behind it, in `agent_capture_core`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerBrowserCaptureRequest {
    pub token: String,
    pub tab_id: String,
    #[serde(default)]
    pub request: crate::browser::capture::CaptureRequest,
}

/// Run the caller's own code on one shared page. Backs the `browser_eval` MCP
/// tool; its own switch, the `control` check, the per-snippet confirmation and
/// the audit line all happen behind it, in `agent_eval_core`.
///
/// The only browser round trip that waits on a person, so it can be in flight
/// for as long as someone takes to read a screen of code — up to
/// `browser::confirm::EVAL_CONFIRM_TIMEOUT`, which is what stops it waiting
/// for one who never comes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerBrowserEvalRequest {
    pub token: String,
    pub tab_id: String,
    pub request: crate::browser::eval::EvalRequest,
}

/// Open a tab, point one somewhere else, or close one. Backs
/// `browser_open_tab` / `browser_navigate` / `browser_close_tab` — one
/// variant for the three the way one `BrowserAct` backs the five action
/// tools, because they share a gate, an answer shape and a renderer.
///
/// Waits for the page to settle, so this round trip is as long as a page
/// load (`browser::open_request::SETTLE_TIMEOUT`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerBrowserTabOpRequest {
    pub token: String,
    #[serde(flatten)]
    pub op: crate::acp::browser_tools::BrowserTabOp,
}

/// List the running applications. Backs `computer_list_apps`. Token-scoped
/// only, like the browser listing: the desktop belongs to the user, not to a
/// conversation, and what any agent may *read* of it is the per-window grant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerComputerAppsRequest {
    pub token: String,
}

/// Start an installed application. Backs `computer_launch_app`. Token-scoped
/// like the listing; whether it may be done at all is the person's switch,
/// read on the codeg side.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerComputerLaunchRequest {
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// Read back, or write, the clipboard. Backs `computer_clipboard_read` and
/// `computer_clipboard_write`; the person's switch for them and whose the
/// clipboard's content is are judged on the codeg side.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerComputerClipboardRequest {
    pub token: String,
    pub op: crate::acp::computer_tools::ClipboardOp,
}

/// List the normal windows, or one process's. Backs `computer_list_windows`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerComputerWindowsRequest {
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

/// A screenshot of one shared window. Backs `computer_screenshot`; the grant
/// check, the second check after the capture and the activity line all happen
/// behind it, in `commands::computer`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerComputerCaptureRequest {
    pub token: String,
    pub target_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_dimension: Option<u32>,
}

/// The accessibility tree of one shared window. Backs `computer_snapshot`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerComputerSnapshotRequest {
    pub token: String,
    pub target_id: String,
    #[serde(default)]
    pub request: crate::acp::computer_tools::SnapshotRequest,
}

/// Predicates checked against one shared window. Backs `computer_verify`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerComputerVerifyRequest {
    pub token: String,
    pub target_id: String,
    pub request: crate::computer::types::VerifyRequest,
}

/// One action on a window shared for control. Backs `computer_click`,
/// `computer_drag`, `computer_scroll`, `computer_type`, `computer_press_key`,
/// `computer_hold_key`, `computer_set_value`, `computer_restore` and
/// `computer_invoke_menu`; every
/// check happens behind it, in `commands::computer`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerComputerActRequest {
    pub token: String,
    pub target_id: String,
    pub request: crate::computer::types::ComputerActRequest,
    /// How the call asked for the action to reach the window; the person's
    /// default when it did not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<crate::computer::types::ActDelivery>,
}

// ── Custom (release/custom) broker payload types ────────────────────────────
// Kept in the protocol crate so the MCP companion and the broker agree on the
// wire types without either depending on the app packages.

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BriefEdit {
    pub old_text: String,
    pub new_text: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum BriefOperation {
    Read,
    Write { text: String },
    Edit { edits: Vec<BriefEdit> },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DigestQuestion {
    pub id: String,
    pub question: String,
    pub options: Vec<String>,
    pub recommended: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DigestSuggestion {
    pub id: String,
    pub title: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DigestInput {
    pub now: Vec<String>,
    pub news: Vec<String>,
    pub needs_you: Vec<DigestQuestion>,
    pub suggestions: Vec<DigestSuggestion>,
}

fn digest_line(value: &str) -> bool {
    !value.trim().is_empty() && value.chars().count() <= 300 && !value.contains(['\n', '\r'])
}

/// Shape checks for a `session_digest` payload, shared by the companion (which
/// refuses bad input before the round-trip) and the broker side. Error strings
/// are user-facing; the app wraps them in its own error type.
pub fn validate_digest_input(input: &DigestInput) -> Result<(), String> {
    if input.now.len() > 8
        || input.news.len() > 5
        || input.needs_you.len() > 3
        || input.suggestions.len() > 3
    {
        return Err(
            "digest section limit exceeded (now 8, news 5, needsYou 3, suggestions 3)".to_string(),
        );
    }
    if input.now.iter().chain(&input.news).any(|s| !digest_line(s)) {
        return Err(
            "Every digest line must contain 1 to 300 characters without line breaks".to_string(),
        );
    }
    let mut ids = std::collections::HashSet::new();
    for q in &input.needs_you {
        if !digest_line(&q.id)
            || !ids.insert(&q.id)
            || !digest_line(&q.question)
            || q.options.is_empty()
            || q.options.len() > 4
            || q.options.iter().any(|s| !digest_line(s))
            || q.options.iter().collect::<std::collections::HashSet<_>>().len() != q.options.len()
        {
            return Err("Questions need unique IDs, a question and 1 to 4 distinct options; each line is limited to 300 characters".to_string());
        }
        if q.recommended.as_ref().is_some_and(|r| !q.options.contains(r)) {
            return Err("recommended must be the exact text of an option".to_string());
        }
    }
    let mut ids = std::collections::HashSet::new();
    let mut titles = std::collections::HashSet::new();
    for sg in &input.suggestions {
        if !digest_line(&sg.id)
            || !ids.insert(&sg.id)
            || !digest_line(&sg.title)
            || !titles.insert(&sg.title)
            || sg.detail.as_ref().is_some_and(|s| !digest_line(s))
        {
            return Err(
                "Suggestions need distinct IDs and titles; each line is limited to 300 characters"
                    .to_string(),
            );
        }
    }
    Ok(())
}

/// Tagged top-level message dispatched by the listener. Adding new variants
/// is the wire-stable way to grow the broker protocol without touching the
/// frame layer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrokerMessage {
    Call(BrokerRequest),
    Cancel(BrokerCancelRequest),
    Status(BrokerStatusRequest),
    CancelTask(BrokerCancelTaskRequest),
    ResumeTask(BrokerResumeTaskRequest),
    SessionMessage(BrokerSessionMessageRequest),
    SessionBrief {
        token: String,
        args: BriefOperation,
    },
    SessionDigest {
        token: String,
        args: DigestInput,
    },
    CreateSession(BrokerCreateSessionRequest),
    GetCurrentSession {
        token: String,
    },
    ListSessions {
        token: String,
        args: ListSessionsArgs,
    },
    SteerTask(BrokerSteerTaskRequest),
    Feedback(BrokerFeedbackRequest),
    CommitFeedback(BrokerCommitFeedbackRequest),
    Ask(BrokerAskRequest),
    SessionInfo(BrokerSessionRequest),
    RenameSession(BrokerRenameSessionRequest),
    StopSession(BrokerStopSessionRequest),
    SessionHistory(BrokerSessionHistoryRequest),
    TaskProgress(BrokerTaskProgressRequest),
    TaskComplete(BrokerTaskCompleteRequest),
    ResultSchema(BrokerResultSchemaRequest),
    SubmitResult(BrokerSubmitResultRequest),
    CreateAutomation(BrokerCreateAutomationRequest),
    CreateWorkTask(BrokerCreateWorkTaskRequest),
    PersonalAgent(BrokerPersonalAgentRequest),
    BrowserTabs(BrokerBrowserTabsRequest),
    BrowserSnapshot(BrokerBrowserSnapshotRequest),
    BrowserAct(BrokerBrowserActRequest),
    BrowserConsole(BrokerBrowserConsoleRequest),
    BrowserCapture(BrokerBrowserCaptureRequest),
    BrowserEval(BrokerBrowserEvalRequest),
    BrowserTabOp(BrokerBrowserTabOpRequest),
    ComputerApps(BrokerComputerAppsRequest),
    ComputerWindows(BrokerComputerWindowsRequest),
    ComputerCapture(BrokerComputerCaptureRequest),
    ComputerSnapshot(BrokerComputerSnapshotRequest),
    ComputerVerify(BrokerComputerVerifyRequest),
    ComputerAct(BrokerComputerActRequest),
    ComputerLaunch(BrokerComputerLaunchRequest),
    ComputerClipboard(BrokerComputerClipboardRequest),
    /// Who may be delegated to as an assistant right now, for the
    /// companion's `tools/list` schema roster. Answered
    /// `{"assistants": [AssistantRosterEntry, ...]}` — always answered, an
    /// empty list when the lookup fails, so a companion never mistakes a
    /// refusal for an old listener (see `Ping`).
    ListAssistants(BrokerListAssistantsRequest),
    ListAgentOptions(BrokerListAgentOptionsRequest),
    /// Liveness and capability probe, carrying no `token`: the answer reveals
    /// nothing beyond "the socket is being served" and what this listener
    /// understands. Sent by codeg's own service-status check
    /// (`acp::delegation::service`), and by the companion to learn whether
    /// its parent understands assistant delegation. Answering it end to end
    /// (accept → decode → dispatch → encode → write) distinguishes a live
    /// accept loop from a stale socket file left behind by a dead one, which a
    /// bare `connect()` cannot.
    ///
    /// The answer is `{"ok": true, "assistants": true}`. A listener that
    /// predates assistants answers a bare `{"ok": true}` — and would read an
    /// `assistant_id` call as a plain `agent_type` delegation, silently
    /// dropping the assistant's options and instructions. That is why the
    /// companion asks before it forwards one (`AssistantSupport`).
    Ping,
    /// The extension tools bound to this launch's token (§7.7 of the
    /// extensions plan), for the companion's `tools/list`. Answered with an
    /// [`ExtensionToolList`]: an empty list for an unknown token, a launch
    /// that was bound no tools, or a caller whose agent hosts its own tools —
    /// never an error, like [`Self::ListAssistants`].
    ListExtensionTools(BrokerListExtensionToolsRequest),
    /// One call of an extension tool by its model-facing name. Answered with
    /// an [`ExtensionToolCallOutcome`]. The host may take up to its own call
    /// timeout (30 s) to answer; closing the connection before that cancels
    /// the call, exactly like [`Self::CancelExtensionTool`].
    CallExtensionTool(BrokerCallExtensionToolRequest),
    /// Cancel an in-flight [`Self::CallExtensionTool`] by the
    /// `external_handle` it was sent with. Fire-and-forget: acknowledged with
    /// `Value::Null` whether or not the call was still running.
    CancelExtensionTool(BrokerCancelExtensionToolRequest),
}

/// What every extension tool name starts with (`ext_<name>__<tool_id>`). No
/// built-in companion tool does, so the companion routes the whole namespace
/// to the host.
pub const EXTENSION_TOOL_NAME_PREFIX: &str = "ext_";

/// The `--features` word that tells the companion its launch has extension
/// tools: it then lists them ([`BrokerMessage::ListExtensionTools`]) and routes
/// calls of their names to the host. The host adds it only for a launch it
/// bound tools to; a companion that does not know the word ignores it.
pub const EXTENSION_TOOLS_FEATURE: &str = "extension_tools";

/// See [`BrokerMessage::ListExtensionTools`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerListExtensionToolsRequest {
    pub token: String,
}

/// See [`BrokerMessage::CallExtensionTool`]. Like
/// [`BrokerPersonalAgentRequest`], one message serves every extension tool:
/// the companion only checks the call's shape, and the host resolves `tool`
/// against the mapping it bound to `token` when it injected the companion, so a
/// name is never looked up in whatever happens to be active now.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerCallExtensionToolRequest {
    pub token: String,
    /// The model-facing name exactly as [`ExtensionToolDescriptor::name`]
    /// listed it (`ext_<name>__<tool_id>`, normalized).
    pub tool: String,
    /// Raw `arguments` from the MCP `tools/call`. The host validates them
    /// against the tool's declared input schema before the extension sees
    /// them.
    #[serde(default)]
    pub arguments: Value,
    /// Companion-minted id of this call (one per `tools/call`), the key a
    /// [`BrokerCancelExtensionToolRequest`] names it by.
    pub external_handle: String,
}

/// See [`BrokerMessage::CancelExtensionTool`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerCancelExtensionToolRequest {
    pub token: String,
    pub external_handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One extension tool as the companion lists it to the model. The fields map
/// one to one onto an MCP `tools/list` entry (`name`, `description`,
/// `inputSchema`, `outputSchema`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionToolDescriptor {
    /// `ext_<name>__<tool_id>` after the MCP name rules, with a hash suffix
    /// when two extensions would otherwise collide. Unique within a launch.
    pub name: String,
    /// The manifest's description, resolved to one language.
    pub description: String,
    /// The declared input JSON Schema (an object schema).
    pub input_schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

/// The answer to [`BrokerMessage::ListExtensionTools`], carried in
/// [`BrokerResponse::outcome`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExtensionToolList {
    #[serde(default)]
    pub tools: Vec<ExtensionToolDescriptor>,
}

/// The answer to [`BrokerMessage::CallExtensionTool`], carried in
/// [`BrokerResponse::outcome`]. Every arm is something the model reads and can
/// act on, so none of them is a broker error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ExtensionToolCallOutcome {
    /// The extension answered. A string result is `text` as is; an object
    /// result is its JSON text in `text` and the object in `structured`.
    Completed {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        structured: Option<Value>,
    },
    /// The call reached the extension and failed there: it returned an
    /// error, timed out, or answered with output its schema refuses.
    Failed { message: String },
    /// The call never reached the extension: unknown token or tool, input
    /// that fails the declared schema, a caller whose agent hosts its own
    /// tools, or an activation that is no longer the one the tool was bound
    /// to ("the extension was disabled; start a new session").
    Refused { reason: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerListAgentOptionsRequest {
    pub token: String,
    pub agent_type: String,
}

/// See [`BrokerMessage::ListAssistants`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerListAssistantsRequest {
    pub token: String,
    /// The companion names assistants by uid (`bot`). One from before them
    /// leaves it out, and is sent only the assistants it can name by
    /// `assistant_id`.
    #[serde(default)]
    pub bots: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListSessionsArgs {
    #[serde(default)]
    pub current_folder: bool,
    pub folder_id: Option<i32>,
    pub agent_type: Option<crate::models::agent::AgentType>,
    pub search: Option<String>,
    pub limit: Option<u32>,
    #[serde(default)]
    pub offset: u32,
}

pub async fn client_current_session_round_trip(
    socket_path: &str,
    token: String,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::GetCurrentSession { token }).await
}

pub async fn client_list_sessions_round_trip(
    socket_path: &str,
    token: String,
    args: ListSessionsArgs,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::ListSessions { token, args }).await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerCreateSessionRequest {
    pub token: String,
    pub agent_type: Option<crate::models::agent::AgentType>,
    pub title: String,
    pub message: String,
    pub folder_path: Option<String>,
    pub mode_id: Option<String>,
    #[serde(default)]
    pub config_values: std::collections::BTreeMap<String, String>,
}

impl BrokerCreateSessionRequest {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.title.trim().is_empty() || self.message.trim().is_empty() {
            return Err("title and message must not be empty");
        }
        if !self
            .mode_id
            .as_deref()
            .is_some_and(|mode| !mode.trim().is_empty())
        {
            return Err("create_session requires mode_id");
        }
        if self.config_values.len() != 2 {
            return Err("create_session requires one model and one reasoning option in config_values");
        }
        if self.config_values.values().any(|value| value.trim().is_empty()) {
            return Err("config_values must not contain empty values");
        }
        Ok(())
    }
}

pub async fn client_create_session_round_trip(
    socket_path: &str,
    req: BrokerCreateSessionRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::CreateSession(req)).await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerSessionMessageRequest {
    pub token: String,
    pub conversation_id: i32,
    pub message: String,
    pub mode: String,
    pub reply: bool,
}

pub async fn client_session_message_round_trip(
    socket_path: &str,
    req: BrokerSessionMessageRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::SessionMessage(req)).await
}

/// The wrapped outcome the main process returns over the same socket.
/// `outcome` is a serialized [`super::types::DelegationTaskReport`] for `Call`
/// / `CancelTask` messages, a `{ "tasks": [report, ...] }` envelope (one report
/// per requested id, in request order) for `Status`, and `Value::Null` for
/// `Cancel` acknowledgements.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerResponse {
    pub outcome: Value,
}

/// Maximum allowed frame size, 16 MiB. Guards against a misbehaving peer
/// allocating gigabytes when reading the length prefix.
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Write one length-prefixed JSON frame.
pub async fn write_frame<W, T>(stream: &mut W, value: &T) -> io::Result<()>
where
    W: AsyncWriteExt + Unpin,
    T: Serialize,
{
    let bytes = serde_json::to_vec(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("encode: {e}")))?;
    let len: u32 = bytes
        .len()
        .try_into()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "frame > u32::MAX"))?;
    stream.write_all(&len.to_le_bytes()).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await?;
    Ok(())
}

/// Read one length-prefixed JSON frame. Rejects frames larger than
/// [`MAX_FRAME_BYTES`].
pub async fn read_frame<R, T>(stream: &mut R) -> io::Result<T>
where
    R: AsyncReadExt + Unpin,
    T: for<'de> Deserialize<'de>,
{
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame {len} bytes exceeds cap {MAX_FRAME_BYTES}"),
        ));
    }
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await?;
    serde_json::from_slice(&body)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("decode: {e}")))
}

/// When the listener is checked on during a round trip that has not answered
/// yet, and how long each check may take. See [`message_round_trip`].
#[derive(Debug, Clone, Copy)]
struct LivenessChecks {
    /// Wait between checks; the first comes this long into the round trip.
    every: Duration,
    /// How long one `Ping` may take to come back.
    budget: Duration,
    /// Failed checks in a row that end the round trip.
    misses: u32,
}

/// A dead codeg is given up on in about 40 s; a codeg merely slow to answer
/// one `Ping` (a loaded machine) is not.
const LIVENESS_CHECKS: LivenessChecks = LivenessChecks {
    every: Duration::from_secs(10),
    budget: Duration::from_secs(10),
    misses: 2,
};

/// One client round trip — connect, write one [`BrokerMessage`], read the
/// response, drop the connection — that gives up once the listener stops
/// answering, instead of waiting for a reply that cannot come.
///
/// Some round trips are long by design (`get_delegation_status` with
/// `wait_ms: 0`, `ask_user_question`, `browser_eval`), so no deadline fits
/// them all; what tells a long answer from a dead listener is whether the
/// listener still answers a `Ping`, sent on a connection of its own while the
/// call waits. A codeg that stopped serving — paused by macOS when memory ran
/// out, say — leaves the connection queued in the socket's backlog: `connect`
/// succeeds, and without this every tool call hung until the agent's own MCP
/// timeout (30 minutes for Claude Code).
async fn message_round_trip(
    socket_path: &str,
    msg: &BrokerMessage,
) -> io::Result<BrokerResponse> {
    round_trip_checking_liveness(socket_path, msg, LIVENESS_CHECKS).await
}

async fn round_trip_checking_liveness(
    socket_path: &str,
    msg: &BrokerMessage,
    checks: LivenessChecks,
) -> io::Result<BrokerResponse> {
    let exchange = raw_round_trip(socket_path, msg);
    tokio::pin!(exchange);
    let mut missed = 0;
    loop {
        // The exchange keeps going while a check is out: an answer that lands
        // mid-check is taken as soon as it does.
        let check = async {
            tokio::time::sleep(checks.every).await;
            listener_answers(socket_path, checks.budget).await
        };
        tokio::select! {
            result = &mut exchange => return result,
            alive = check => {
                missed = if alive { 0 } else { missed + 1 };
                if missed >= checks.misses {
                    return Err(listener_not_answering(checks));
                }
            }
        }
    }
}

/// Whether the listener answers a `Ping` within `budget`.
async fn listener_answers(socket_path: &str, budget: Duration) -> bool {
    matches!(
        tokio::time::timeout(budget, raw_round_trip(socket_path, &BrokerMessage::Ping)).await,
        Ok(Ok(resp)) if resp.outcome.get("ok").and_then(Value::as_bool) == Some(true)
    )
}

fn listener_not_answering(checks: LivenessChecks) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!(
            "codeg stopped answering ({} liveness checks in a row got no reply within {}s), \
             so this call was abandoned. Check that the codeg app is running and responsive \
             (macOS can pause an app when the system runs out of memory), then try again.",
            checks.misses,
            checks.budget.as_secs()
        ),
    )
}

/// One round trip with no liveness check: connect, write, read, drop.
#[cfg(unix)]
async fn raw_round_trip(socket_path: &str, msg: &BrokerMessage) -> io::Result<BrokerResponse> {
    use tokio::net::UnixStream;
    let mut stream = UnixStream::connect(socket_path).await?;
    write_frame(&mut stream, msg).await?;
    read_frame(&mut stream).await
}

/// Windows path uses named pipes; the address format is `\\.\pipe\<name>`.
#[cfg(windows)]
async fn raw_round_trip(socket_path: &str, msg: &BrokerMessage) -> io::Result<BrokerResponse> {
    let mut stream = open_named_pipe_with_retry(socket_path)
        .await
        .map_err(|e| io::Error::other(format!("open pipe: {e}")))?;
    write_frame(&mut stream, msg).await?;
    read_frame(&mut stream).await
}

/// Dispatch a `delegate_to_agent` call and read back the broker's
/// [`super::types::DelegationTaskReport`] (a `Running` ack, or a terminal
/// report when the child finished during setup / setup failed).
pub async fn client_round_trip(
    socket_path: &str,
    req: &BrokerRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::Call(req.clone())).await
}

/// Dispatch a `get_delegation_status` query and read back the
/// `{ "tasks": [report, ...] }` envelope (one report per requested id, in
/// request order).
pub async fn client_status_round_trip(
    socket_path: &str,
    req: &BrokerStatusRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::Status(req.clone())).await
}

/// Dispatch a `cancel_delegation` request and read back the task report.
pub async fn client_cancel_task_round_trip(
    socket_path: &str,
    req: &BrokerCancelTaskRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::CancelTask(req.clone())).await
}

/// Dispatch a `resume_delegation` request and read back the task report (a
/// `Running` ack when the resume took, or a refusal / setup-failure report).
pub async fn client_resume_task_round_trip(
    socket_path: &str,
    req: &BrokerResumeTaskRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::ResumeTask(req.clone())).await
}

/// Dispatch a `steer_delegation` request and read back the task report.
pub async fn client_steer_task_round_trip(
    socket_path: &str,
    req: &BrokerSteerTaskRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::SteerTask(req.clone())).await
}

/// Dispatch a `check_user_feedback` query and read back the
/// `{ "feedback": [..], "count": N }` envelope (the pending notes drained for
/// the parent session, possibly empty).
pub async fn client_feedback_round_trip(
    socket_path: &str,
    req: &BrokerFeedbackRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::Feedback(req.clone())).await
}

/// Confirm delivery of feedback notes (fire-and-forget). Reads the empty ack so
/// the listener can flush before the socket drops; the body carries nothing.
pub async fn client_commit_feedback(
    socket_path: &str,
    req: &BrokerCommitFeedbackRequest,
) -> io::Result<()> {
    let _ = message_round_trip(socket_path, &BrokerMessage::CommitFeedback(req.clone())).await?;
    Ok(())
}

/// Dispatch an `ask_user_question` request and BLOCK reading the response until
/// the user answers (or the question is canceled). The listener holds this
/// connection open for the whole wait — there is no `wait_ms`, the block is
/// inherent (waiting on a human). If the tool call is canceled, the companion
/// drops this future, closing the socket; the listener observes the peer-close
/// and tears the pending question down. Returns a `{ answers, declined }`
/// envelope.
pub async fn client_ask_round_trip(
    socket_path: &str,
    req: &BrokerAskRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::Ask(req.clone())).await
}

/// Dispatch an authenticated rename request.
pub async fn client_stop_session_round_trip(
    socket_path: &str,
    req: BrokerStopSessionRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::StopSession(req)).await
}

pub async fn client_rename_session_round_trip(
    socket_path: &str,
    req: BrokerRenameSessionRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::RenameSession(req)).await
}

pub async fn client_session_history_round_trip(
    socket_path: &str,
    req: &BrokerSessionHistoryRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::SessionHistory(req.clone())).await
}

/// Dispatch a `get_session_info` request and read back the serialized
/// `acp::session_info::SessionInfo` envelope (metadata + stats, and the
/// recent messages when `max_messages > 0`).
pub async fn client_session_round_trip(
    socket_path: &str,
    req: &BrokerSessionRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::SessionInfo(req.clone())).await
}

/// Dispatch a `task_progress` report and read back the `{ recorded }` ack.
pub async fn client_task_progress_round_trip(
    socket_path: &str,
    req: &BrokerTaskProgressRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::TaskProgress(req.clone())).await
}

/// Dispatch a `task_complete` report and read back the `{ recorded }` ack.
pub async fn client_task_complete_round_trip(
    socket_path: &str,
    req: &BrokerTaskCompleteRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::TaskComplete(req.clone())).await
}

/// Ask for the schema `submit_result` takes on the caller's connection.
pub async fn client_result_schema_round_trip(
    socket_path: &str,
    req: &BrokerResultSchemaRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::ResultSchema(req.clone())).await
}

/// Hand in a `submit_result` result and read back its
/// [`crate::cli_run::output_schema::SubmitOutcome`].
pub async fn client_submit_result_round_trip(
    socket_path: &str,
    req: &BrokerSubmitResultRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::SubmitResult(req.clone())).await
}

/// Dispatch a `create_automation` request and read back the serialized
/// [`crate::acp::chat_authoring::AuthoringOutcome`].
pub async fn client_create_automation_round_trip(
    socket_path: &str,
    req: &BrokerCreateAutomationRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::CreateAutomation(req.clone())).await
}

/// Dispatch a `create_work_task` request and read back the serialized
/// [`crate::acp::chat_authoring::AuthoringOutcome`].
pub async fn client_create_work_task_round_trip(
    socket_path: &str,
    req: &BrokerCreateWorkTaskRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::CreateWorkTask(req.clone())).await
}

/// Dispatch one personal-agent tool call and read back the serialized
/// `personal_agent::tools::ToolOutcome`.
pub async fn client_personal_agent_round_trip(
    socket_path: &str,
    req: &BrokerPersonalAgentRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::PersonalAgent(req.clone())).await
}

/// Dispatch a `browser_list_tabs` request and read back the serialized
/// [`crate::acp::browser_tools::BrowserTabsOutcome`].
pub async fn client_browser_tabs_round_trip(
    socket_path: &str,
    req: &BrokerBrowserTabsRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::BrowserTabs(req.clone())).await
}

/// Dispatch a `browser_snapshot` request and read back the serialized
/// [`crate::acp::browser_tools::BrowserSnapshotOutcome`].
pub async fn client_browser_snapshot_round_trip(
    socket_path: &str,
    req: &BrokerBrowserSnapshotRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::BrowserSnapshot(req.clone())).await
}

/// Dispatch an action request and read back the serialized
/// [`crate::acp::browser_tools::BrowserActOutcome`].
pub async fn client_browser_act_round_trip(
    socket_path: &str,
    req: &BrokerBrowserActRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::BrowserAct(req.clone())).await
}

/// Dispatch a `browser_console_messages` request and read back the serialized
/// [`crate::acp::browser_tools::BrowserConsoleOutcome`].
pub async fn client_browser_console_round_trip(
    socket_path: &str,
    req: &BrokerBrowserConsoleRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::BrowserConsole(req.clone())).await
}

/// Dispatch a `browser_screenshot` request and read back the serialized
/// [`crate::acp::browser_tools::BrowserCaptureOutcome`].
pub async fn client_browser_capture_round_trip(
    socket_path: &str,
    req: &BrokerBrowserCaptureRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::BrowserCapture(req.clone())).await
}

/// Dispatch a `browser_eval` request and read back the serialized
/// [`crate::acp::browser_tools::BrowserEvalOutcome`].
pub async fn client_browser_eval_round_trip(
    socket_path: &str,
    req: &BrokerBrowserEvalRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::BrowserEval(req.clone())).await
}

/// Dispatch one of the three tab-lifecycle requests and read back the
/// serialized [`crate::acp::browser_tools::BrowserTabOutcome`].
pub async fn client_browser_tab_op_round_trip(
    socket_path: &str,
    req: &BrokerBrowserTabOpRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::BrowserTabOp(req.clone())).await
}

/// Dispatch a `computer_list_apps` request and read back the serialized
/// [`crate::acp::computer_tools::ComputerAppsOutcome`].
pub async fn client_computer_apps_round_trip(
    socket_path: &str,
    req: &BrokerComputerAppsRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::ComputerApps(req.clone())).await
}

/// Dispatch a `computer_launch_app` request and read back the serialized
/// [`crate::acp::computer_tools::ComputerLaunchOutcome`].
pub async fn client_computer_launch_round_trip(
    socket_path: &str,
    req: &BrokerComputerLaunchRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::ComputerLaunch(req.clone())).await
}

/// Dispatch a clipboard request and read back the serialized
/// [`crate::acp::computer_tools::ComputerClipboardOutcome`].
pub async fn client_computer_clipboard_round_trip(
    socket_path: &str,
    req: &BrokerComputerClipboardRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::ComputerClipboard(req.clone())).await
}

/// Dispatch a `computer_list_windows` request and read back the serialized
/// [`crate::acp::computer_tools::ComputerWindowsOutcome`].
pub async fn client_computer_windows_round_trip(
    socket_path: &str,
    req: &BrokerComputerWindowsRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::ComputerWindows(req.clone())).await
}

/// Dispatch a `computer_screenshot` request and read back the serialized
/// [`crate::acp::computer_tools::ComputerCaptureOutcome`].
pub async fn client_computer_capture_round_trip(
    socket_path: &str,
    req: &BrokerComputerCaptureRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::ComputerCapture(req.clone())).await
}

/// Dispatch a `computer_snapshot` request and read back the serialized
/// [`crate::acp::computer_tools::ComputerSnapshotOutcome`].
pub async fn client_computer_snapshot_round_trip(
    socket_path: &str,
    req: &BrokerComputerSnapshotRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::ComputerSnapshot(req.clone())).await
}

/// Dispatch a `computer_verify` request and read back the serialized
/// [`crate::acp::computer_tools::ComputerVerifyOutcome`].
pub async fn client_computer_verify_round_trip(
    socket_path: &str,
    req: &BrokerComputerVerifyRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::ComputerVerify(req.clone())).await
}

/// Dispatch one computer action and read back the serialized
/// [`crate::acp::computer_tools::ComputerActOutcome`].
pub async fn client_computer_act_round_trip(
    socket_path: &str,
    req: &BrokerComputerActRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::ComputerAct(req.clone())).await
}

/// Probe the listener: write a [`BrokerMessage::Ping`] and read the
/// `{"ok": true, ..}` answer back. Used by the codeg-mcp service-status
/// indicator to tell "listening" from "socket file exists but nobody is
/// accepting", and by the companion's assistant-support probe.
/// Callers should wrap this in their own timeout — a socket whose peer accepts
/// but never answers would otherwise park here. Itself the liveness check, so
/// it is not checked on.
pub async fn client_ping(socket_path: &str) -> io::Result<BrokerResponse> {
    raw_round_trip(socket_path, &BrokerMessage::Ping).await
}

pub async fn client_list_agent_options_round_trip(
    socket_path: &str,
    req: &BrokerListAgentOptionsRequest,
) -> std::io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::ListAgentOptions(req.clone())).await
}

/// Fetch the assistant roster (see [`BrokerMessage::ListAssistants`]).
pub async fn client_list_assistants_round_trip(
    socket_path: &str,
    req: &BrokerListAssistantsRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::ListAssistants(req.clone())).await
}

/// Fetch this launch's extension tools and read back the serialized
/// [`ExtensionToolList`] (see [`BrokerMessage::ListExtensionTools`]).
pub async fn client_list_extension_tools_round_trip(
    socket_path: &str,
    req: &BrokerListExtensionToolsRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::ListExtensionTools(req.clone())).await
}

/// Dispatch one extension tool call and read back the serialized
/// [`ExtensionToolCallOutcome`]. Dropping the future closes the connection,
/// which the host takes as a cancel of the call.
pub async fn client_call_extension_tool_round_trip(
    socket_path: &str,
    req: &BrokerCallExtensionToolRequest,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::CallExtensionTool(req.clone())).await
}

/// Fire-and-forget cancel of an extension tool call (see
/// [`BrokerMessage::CancelExtensionTool`]): one round trip with no liveness
/// check, like [`client_cancel`]. The (always-null) answer is read so the
/// listener can flush before the socket drops; best effort for the caller.
pub async fn client_cancel_extension_tool(
    socket_path: &str,
    req: &BrokerCancelExtensionToolRequest,
) -> io::Result<()> {
    raw_round_trip(
        socket_path,
        &BrokerMessage::CancelExtensionTool(req.clone()),
    )
    .await
    .map(drop)
}

/// Total budget for `open()` retries on Windows named pipes. Has to be
/// short enough that it nests comfortably inside the companion's
/// `BROKER_CANCEL_BUDGET` (500 ms) — leaving ≥ 300 ms for the actual
/// write/read after the open lands.
#[cfg(windows)]
const PIPE_OPEN_RETRY_BUDGET: std::time::Duration = std::time::Duration::from_millis(200);

#[cfg(windows)]
const PIPE_OPEN_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(10);

/// Windows-only: `ClientOptions::open()` can fail with
/// `ERROR_PIPE_BUSY` (231) or `NotFound` during the brief window between
/// the listener accepting one connection and binding the next instance
/// (see `DelegationListener::run` on Windows). The companion has already
/// removed the inflight entry by the time it dispatches a cancel, so
/// dropping the cancel on a transient open failure would silently lose
/// it. Retry with small backoff inside a tight budget. Non-busy errors
/// (e.g. listener not running at all) propagate immediately.
#[cfg(windows)]
async fn open_named_pipe_with_retry(
    socket_path: &str,
) -> io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    use tokio::net::windows::named_pipe::ClientOptions;
    let attempt = async {
        loop {
            match ClientOptions::new().open(socket_path) {
                Ok(client) => return Ok::<_, io::Error>(client),
                Err(e) => {
                    let busy = e.raw_os_error() == Some(231);
                    let not_found = e.kind() == io::ErrorKind::NotFound;
                    if !(busy || not_found) {
                        return Err(e);
                    }
                    tokio::time::sleep(PIPE_OPEN_RETRY_DELAY).await;
                }
            }
        }
    };
    match tokio::time::timeout(PIPE_OPEN_RETRY_BUDGET, attempt).await {
        Ok(inner) => inner,
        Err(_) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "named pipe open: retry budget exhausted",
        )),
    }
}

/// Fire-and-forget cancel: open a fresh socket, write a
/// `BrokerMessage::Cancel`, read the (always-empty) ack so the listener gets
/// a chance to flush its side before we drop, then close. Errors are
/// returned but generally treated as "best effort" by callers — a cancel
/// race that loses to a completed response is fine, the companion will
/// suppress the response per MCP spec either way.
#[cfg(unix)]
pub async fn client_cancel(socket_path: &str, req: &BrokerCancelRequest) -> io::Result<()> {
    use tokio::net::UnixStream;
    let mut stream = UnixStream::connect(socket_path).await?;
    let msg = BrokerMessage::Cancel(req.clone());
    write_frame(&mut stream, &msg).await?;
    // The listener writes an empty BrokerResponse so we can detect a broken
    // pipe; we don't care what's inside.
    let _: io::Result<BrokerResponse> = read_frame(&mut stream).await;
    Ok(())
}

#[cfg(windows)]
pub async fn client_cancel(socket_path: &str, req: &BrokerCancelRequest) -> io::Result<()> {
    let mut stream = open_named_pipe_with_retry(socket_path)
        .await
        .map_err(|e| io::Error::other(format!("open pipe: {e}")))?;
    let msg = BrokerMessage::Cancel(req.clone());
    write_frame(&mut stream, &msg).await?;
    let _: io::Result<BrokerResponse> = read_frame(&mut stream).await;
    Ok(())
}

pub async fn client_session_brief_round_trip(
    socket_path: &str,
    token: String,
    args: BriefOperation,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::SessionBrief { token, args }).await
}

pub async fn client_session_digest_round_trip(
    socket_path: &str,
    token: String,
    args: DigestInput,
) -> io::Result<BrokerResponse> {
    message_round_trip(socket_path, &BrokerMessage::SessionDigest { token, args }).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::duplex;

    #[tokio::test]
    async fn frame_round_trip_in_memory() {
        let (mut a, mut b) = duplex(8 * 1024);
        let msg = BrokerMessage::Call(BrokerRequest {
            token: "tok".into(),
            parent_connection_id: "p1".into(),
            parent_tool_use_id: "pt1".into(),
            external_handle: Some("h1".into()),
            input: json!({"agent_type": "codex", "task": "hi"}),
        });
        write_frame(&mut a, &msg).await.unwrap();
        let got: BrokerMessage = read_frame(&mut b).await.unwrap();
        match got {
            BrokerMessage::Call(req) => {
                assert_eq!(req.token, "tok");
                assert_eq!(req.input["agent_type"], "codex");
                assert_eq!(req.external_handle.as_deref(), Some("h1"));
            }
            other => panic!("expected Call variant, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn session_message_round_trip_in_memory() {
        let (mut a, mut b) = duplex(8 * 1024);
        let msg = BrokerMessage::SessionInfo(BrokerSessionRequest {
            token: "tok".into(),
            session_id: 42,
            max_messages: Some(20),
            refresh: false,
        });
        write_frame(&mut a, &msg).await.unwrap();
        let got: BrokerMessage = read_frame(&mut b).await.unwrap();
        match got {
            BrokerMessage::SessionInfo(req) => {
                assert_eq!(req.token, "tok");
                assert_eq!(req.session_id, 42);
                assert_eq!(req.max_messages, Some(20));
            }
            other => panic!("expected SessionInfo variant, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn create_session_message_round_trip_in_memory() {
        let (mut a, mut b) = duplex(8 * 1024);
        write_frame(&mut a, &BrokerMessage::CreateSession(BrokerCreateSessionRequest {
            token: "tok".into(),
            agent_type: Some(crate::models::agent::AgentType::ClaudeCode),
            title: "Conversation C".into(),
            message: "Continue the story.".into(),
            folder_path: Some("/projects/story".into()),
            mode_id: Some("read-only".into()),
            config_values: [("model".into(), "gpt-6-luna".into())].into(),
        })).await.unwrap();
        let got: BrokerMessage = read_frame(&mut b).await.unwrap();
        match got {
            BrokerMessage::CreateSession(request) => {
                assert_eq!(request.title, "Conversation C");
                assert_eq!(request.agent_type, Some(crate::models::agent::AgentType::ClaudeCode));
                assert_eq!(request.message, "Continue the story.");
                assert_eq!(request.folder_path.as_deref(), Some("/projects/story"));
                assert_eq!(request.mode_id.as_deref(), Some("read-only"));
                assert_eq!(request.config_values.get("model").map(String::as_str), Some("gpt-6-luna"));
            }
            other => panic!("expected CreateSession, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn resume_task_message_round_trip_in_memory() {
        let (mut a, mut b) = duplex(8 * 1024);
        let msg = BrokerMessage::ResumeTask(BrokerResumeTaskRequest {
            token: "tok".into(),
            task_id: "task-1".into(),
            reason: Some("app crashed".into()),
            external_handle: Some("h1".into()),
        });
        write_frame(&mut a, &msg).await.unwrap();
        let got: BrokerMessage = read_frame(&mut b).await.unwrap();
        match got {
            BrokerMessage::ResumeTask(req) => {
                assert_eq!(req.token, "tok");
                assert_eq!(req.task_id, "task-1");
                assert_eq!(req.reason.as_deref(), Some("app crashed"));
                assert_eq!(req.external_handle.as_deref(), Some("h1"));
            }
            other => panic!("expected ResumeTask variant, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn steer_task_message_round_trip_in_memory() {
        let (mut a, mut b) = duplex(8 * 1024);
        let msg = BrokerMessage::SteerTask(BrokerSteerTaskRequest {
            token: "tok".into(),
            task_id: "task-1".into(),
            message: "use the v2 endpoint\nnot v1".into(),
        });
        write_frame(&mut a, &msg).await.unwrap();
        let got: BrokerMessage = read_frame(&mut b).await.unwrap();
        match got {
            BrokerMessage::SteerTask(req) => {
                assert_eq!(req.token, "tok");
                assert_eq!(req.task_id, "task-1");
                assert_eq!(req.message, "use the v2 endpoint\nnot v1");
            }
            other => panic!("expected SteerTask variant, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn cancel_message_round_trip_in_memory() {
        let (mut a, mut b) = duplex(8 * 1024);
        let msg = BrokerMessage::Cancel(BrokerCancelRequest {
            token: "tok".into(),
            external_handle: "h1".into(),
            reason: Some("user requested".into()),
        });
        write_frame(&mut a, &msg).await.unwrap();
        let got: BrokerMessage = read_frame(&mut b).await.unwrap();
        match got {
            BrokerMessage::Cancel(req) => {
                assert_eq!(req.token, "tok");
                assert_eq!(req.external_handle, "h1");
                assert_eq!(req.reason.as_deref(), Some("user requested"));
            }
            other => panic!("expected Cancel variant, got {other:?}"),
        }
    }

    /// The three extension-tool messages are appended variants: their tags are
    /// new, and every existing variant keeps its wire form.
    #[test]
    fn extension_tool_messages_have_their_own_tags() {
        let list = BrokerMessage::ListExtensionTools(BrokerListExtensionToolsRequest {
            token: "tok".into(),
        });
        assert_eq!(
            serde_json::to_value(&list).unwrap(),
            json!({ "kind": "list_extension_tools", "token": "tok" })
        );
        let call = BrokerMessage::CallExtensionTool(BrokerCallExtensionToolRequest {
            token: "tok".into(),
            tool: "ext_board__search".into(),
            arguments: json!({ "q": "bug" }),
            external_handle: "h1".into(),
        });
        assert_eq!(
            serde_json::to_value(&call).unwrap(),
            json!({
                "kind": "call_extension_tool",
                "token": "tok",
                "tool": "ext_board__search",
                "arguments": { "q": "bug" },
                "external_handle": "h1"
            })
        );
        let cancel = BrokerMessage::CancelExtensionTool(BrokerCancelExtensionToolRequest {
            token: "tok".into(),
            external_handle: "h1".into(),
            reason: None,
        });
        assert_eq!(
            serde_json::to_value(&cancel).unwrap(),
            json!({ "kind": "cancel_extension_tool", "token": "tok", "external_handle": "h1" })
        );
        // An older tag still decodes to the variant it always did.
        let ping: BrokerMessage = serde_json::from_value(json!({ "kind": "ping" })).unwrap();
        assert!(matches!(ping, BrokerMessage::Ping));
    }

    #[tokio::test]
    async fn extension_tool_call_round_trip_in_memory() {
        let (mut a, mut b) = duplex(8 * 1024);
        let msg = BrokerMessage::CallExtensionTool(BrokerCallExtensionToolRequest {
            token: "tok".into(),
            tool: "ext_board__search".into(),
            arguments: json!({ "q": "bug" }),
            external_handle: "h1".into(),
        });
        write_frame(&mut a, &msg).await.unwrap();
        let got: BrokerMessage = read_frame(&mut b).await.unwrap();
        match got {
            BrokerMessage::CallExtensionTool(req) => {
                assert_eq!(req.token, "tok");
                assert_eq!(req.tool, "ext_board__search");
                assert_eq!(req.arguments["q"], "bug");
                assert_eq!(req.external_handle, "h1");
            }
            other => panic!("expected CallExtensionTool variant, got {other:?}"),
        }
        // `arguments` is optional on the wire, like the personal-agent call's.
        let bare: BrokerMessage = serde_json::from_value(json!({
            "kind": "call_extension_tool",
            "token": "tok",
            "tool": "ext_board__search",
            "external_handle": "h2"
        }))
        .unwrap();
        match bare {
            BrokerMessage::CallExtensionTool(req) => assert!(req.arguments.is_null()),
            other => panic!("expected CallExtensionTool variant, got {other:?}"),
        }
    }

    #[test]
    fn extension_tool_answers_have_stable_shapes() {
        let list = ExtensionToolList {
            tools: vec![ExtensionToolDescriptor {
                name: "ext_board__search".into(),
                description: "Search issues".into(),
                input_schema: json!({ "type": "object" }),
                output_schema: None,
            }],
        };
        assert_eq!(
            serde_json::to_value(&list).unwrap(),
            json!({ "tools": [{
                "name": "ext_board__search",
                "description": "Search issues",
                "input_schema": { "type": "object" }
            }] })
        );
        // A missing list reads as no tools.
        assert_eq!(
            serde_json::from_value::<ExtensionToolList>(json!({})).unwrap(),
            ExtensionToolList::default()
        );
        for (outcome, wire) in [
            (
                ExtensionToolCallOutcome::Completed {
                    text: "3 issues".into(),
                    structured: None,
                },
                json!({ "status": "completed", "text": "3 issues" }),
            ),
            (
                ExtensionToolCallOutcome::Completed {
                    text: "{\"n\":3}".into(),
                    structured: Some(json!({ "n": 3 })),
                },
                json!({ "status": "completed", "text": "{\"n\":3}", "structured": { "n": 3 } }),
            ),
            (
                ExtensionToolCallOutcome::Failed {
                    message: "timed out".into(),
                },
                json!({ "status": "failed", "message": "timed out" }),
            ),
            (
                ExtensionToolCallOutcome::Refused {
                    reason: "extension disabled".into(),
                },
                json!({ "status": "refused", "reason": "extension disabled" }),
            ),
        ] {
            assert_eq!(serde_json::to_value(&outcome).unwrap(), wire);
            assert_eq!(
                serde_json::from_value::<ExtensionToolCallOutcome>(wire).unwrap(),
                outcome
            );
        }
    }

    #[tokio::test]
    async fn rejects_oversized_frame() {
        let (mut a, mut b) = duplex(8);
        // Write a length prefix larger than the cap, no body.
        let bad_len: u32 = (MAX_FRAME_BYTES as u32) + 1;
        a.write_all(&bad_len.to_le_bytes()).await.unwrap();
        a.flush().await.unwrap();
        let result: io::Result<BrokerMessage> = read_frame(&mut b).await;
        let err = result.expect_err("expected oversized frame to be rejected");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn named_pipe_round_trip() {
        use tokio::net::windows::named_pipe::ServerOptions;

        // PID + nanosecond suffix keeps the pipe name unique across parallel
        // tests and avoids collisions with a live listener on the same box.
        let pipe_name = format!(
            r"\\.\pipe\codeg-mcp-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        );
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&pipe_name)
            .unwrap();

        let server_pipe = pipe_name.clone();
        let server_task = tokio::spawn(async move {
            let mut conn = server;
            conn.connect().await.unwrap();
            let msg: BrokerMessage = read_frame(&mut conn).await.unwrap();
            match msg {
                BrokerMessage::Call(req) => assert_eq!(req.token, "tok"),
                other => panic!("expected Call, got {other:?}"),
            }
            let resp = BrokerResponse {
                outcome: json!({"kind": "ok", "text": "hello"}),
            };
            write_frame(&mut conn, &resp).await.unwrap();
            // Silence "unused" — server name is captured for clarity.
            let _ = server_pipe;
        });

        let req = BrokerRequest {
            token: "tok".into(),
            parent_connection_id: "p1".into(),
            parent_tool_use_id: "pt1".into(),
            external_handle: None,
            input: json!({"agent_type": "codex", "task": "do x"}),
        };
        let resp = client_round_trip(&pipe_name, &req).await.unwrap();
        assert_eq!(resp.outcome["kind"], "ok");
        assert_eq!(resp.outcome["text"], "hello");
        server_task.await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn uds_round_trip() {
        use tokio::net::UnixListener;

        // `/tmp`, not `$TMPDIR`: a socket path has ~104 bytes of `sun_path` to
        // live in, and `$TMPDIR` is whatever the environment hands us. Under
        // the ~72-byte per-session `TMPDIR` codeg exported before #754 this
        // landed at 99 bytes — green, but one directory level from an
        // unexplainable red — and a hand-set one can be longer still.
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let path = dir.path().join("codeg-mcp.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server_path = path.to_string_lossy().to_string();

        let server = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            let msg: BrokerMessage = read_frame(&mut conn).await.unwrap();
            match msg {
                BrokerMessage::Call(req) => assert_eq!(req.token, "tok"),
                other => panic!("expected Call, got {other:?}"),
            }
            let resp = BrokerResponse {
                outcome: json!({"kind": "ok", "text": "hello"}),
            };
            write_frame(&mut conn, &resp).await.unwrap();
        });

        let req = BrokerRequest {
            token: "tok".into(),
            parent_connection_id: "p1".into(),
            parent_tool_use_id: "pt1".into(),
            external_handle: None,
            input: json!({"agent_type": "codex", "task": "do x"}),
        };
        let resp = client_round_trip(&server_path, &req).await.unwrap();
        assert_eq!(resp.outcome["kind"], "ok");
        assert_eq!(resp.outcome["text"], "hello");
        server.await.unwrap();
    }

    #[cfg(unix)]
    const QUICK_CHECKS: LivenessChecks = LivenessChecks {
        every: Duration::from_millis(50),
        budget: Duration::from_millis(50),
        misses: 2,
    };

    #[cfg(unix)]
    fn progress() -> BrokerMessage {
        BrokerMessage::TaskProgress(BrokerTaskProgressRequest {
            token: "tok".into(),
            message: "half way".into(),
        })
    }

    /// A codeg that stopped serving — the process paused, its accept loop
    /// gone — still has its socket listening: `connect` lands in the backlog
    /// and nothing ever answers. The round trip gives up instead of waiting
    /// for the agent's own timeout.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_listener_that_stopped_accepting_is_given_up_on() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let path = dir.path().join("codeg-mcp.sock");
        let _never_accepted = tokio::net::UnixListener::bind(&path).unwrap();
        let path = path.to_string_lossy().to_string();

        let result = tokio::time::timeout(
            Duration::from_secs(5),
            round_trip_checking_liveness(&path, &progress(), QUICK_CHECKS),
        )
        .await
        .expect("gave up rather than hanging");
        let err = result.expect_err("no answer can come");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(err.to_string().contains("codeg stopped answering"), "{err}");
    }

    /// A long answer from a listener that is still serving is waited for:
    /// only an unanswered `Ping` ends a round trip.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_slow_answer_from_a_live_listener_is_waited_for() {
        use tokio::net::UnixListener;

        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let path = dir.path().join("codeg-mcp.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(async move {
            loop {
                let (mut conn, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let msg: BrokerMessage = read_frame(&mut conn).await.unwrap();
                    if !matches!(msg, BrokerMessage::Ping) {
                        // Ten checks' worth of waiting.
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                    let outcome = match msg {
                        BrokerMessage::Ping => json!({ "ok": true }),
                        _ => json!({ "recorded": true }),
                    };
                    write_frame(&mut conn, &BrokerResponse { outcome })
                        .await
                        .unwrap();
                });
            }
        });

        let resp = round_trip_checking_liveness(&path.to_string_lossy(), &progress(), QUICK_CHECKS)
            .await
            .expect("a live listener's answer");
        assert_eq!(resp.outcome["recorded"], true);
        server.abort();
    }
}
