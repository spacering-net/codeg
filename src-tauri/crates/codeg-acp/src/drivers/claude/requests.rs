//! claude driver: `requests` (task D8).
//!
//! The CLI's control requests as contract [`Request`]s (DESIGN §2.4, §3.3,
//! §7, §16.1), and the broker's winning answer back as the exact control
//! response:
//!
//! - `can_use_tool` is an approval of the tool call (`t:<tool_use_id>`) with
//!   the CLI's own choices: allow once, allow with the
//!   `permission_suggestions` it offers (sent back verbatim as
//!   `updatedPermissions`), deny, and deny-and-stop (`interrupt`).
//!   `non_blocking` opens it with `outlives_turn`. What the CLI still asks in
//!   `bypassPermissions` because a command may delete too much, or can't be
//!   read, is allowed unasked where the user has Codeg do that
//!   ([`Requests::skip_safety_checks`]).
//! - `can_use_tool` for `ExitPlanMode` is a plan approval: one option per
//!   mode to continue in (sent as a `setMode` update with the allow), and
//!   "keep planning" (a deny carrying the user's note).
//! - `can_use_tool` for `AskUserQuestion` is a question set; the answers go
//!   back in `updatedInput.answers` keyed by question text, the way the tool
//!   reads them.
//! - `elicitation` is a form (`requested_schema`) or a URL to open.
//! - Everything else (`hook_callback`, `mcp_message`, `request_user_dialog`,
//!   …) keeps the [`ControlHandler`] default, an error: Codeg registers no
//!   SDK hooks, no SDK MCP servers (codeg-mcp goes through `--mcp-config`)
//!   and no dialog kinds in `initialize`.
//!
//! Requests are keyed by the CLI's control request id (the shell qualifies
//! it by generation). The CLI's `control_cancel_request` withdraws one
//! (`agent_withdrew`). A turn-scoped request whose turn ends unanswered, or
//! whose session closes, is withdrawn (`turn_ended`) and answered with a
//! deny, so the CLI never waits on a card nobody can answer any more. The
//! turn comes from [`CurrentTurn::watch_turn`]; nothing polls.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use async_trait::async_trait;
use codeg_history::item_ids::claude::{live_id, LiveRef};
use codeg_protocol::acp::question::{QuestionOption, QuestionSpec};
use codeg_protocol::agent::{
    ApprovalOption, ApprovalSubject, CancelCause, Failure, FailureClass, FormChoice, FormField,
    FormFieldKind, IntentAction, IntentScope, ItemId, OptionIntent, QuestionReply, Request,
    RequestAnswer, RequestId, RequestPayload, ResponseRoute, TurnId,
};
use serde_json::{json, Map, Number, Value};
use tokio::sync::watch;

use super::control::{ControlAnswer, ControlChannel, ControlHandler};
use super::lock;
use super::options::{Options, SETTINGS_TIMEOUT};
use super::transport::IncomingControlRequest;
use super::turn::TurnState;
use super::ClaudeSession;
use crate::driver::{DriverContext, DriverError, Fence};
use crate::drivers::unknown::Unknowns;

/// Option ids of a tool approval. Allowing it with the CLI's suggestions has
/// two: all of them for this session only, or some kept beyond it.
pub const ALLOW: &str = "allow";
pub const ALLOW_FOR_SESSION: &str = "allow-for-session";
pub const ALLOW_ALWAYS: &str = "allow-always";
pub const DENY: &str = "deny";
pub const DENY_AND_STOP: &str = "deny-and-stop";

/// Option ids of a plan approval: `plan-<mode>` for each mode to continue
/// in, and keep planning.
pub const PLAN_OPTION_PREFIX: &str = "plan-";
pub const KEEP_PLANNING: &str = "keep-planning";

/// The tools the CLI asks about as something other than a tool call.
pub const EXIT_PLAN_MODE: &str = "ExitPlanMode";
pub const ASK_USER_QUESTION: &str = "AskUserQuestion";

/// The `tool_use_id` prefix of a question the CLI asks on its own (its
/// `confirmWithUser`): no tool call carries that id.
const CONFIRM_PREFIX: &str = "confirm_";

/// `decision_reason_type` of a request the CLI's own check of a command makes.
const SAFETY_CHECK: &str = "safetyCheck";
/// The tools that run commands and are asked about for that reason
/// (PowerShell's removals are refused, not asked about).
const COMMAND_TOOLS: [&str; 2] = ["Bash", "Monitor"];
/// The tools whose permission rules the CLI holds a command against.
const COMMAND_RULES: [&str; 5] = ["Bash", "Edit", "Read", "Write", "*"];

/// The message of a deny the user gave no words for.
const DENIED: &str = "The user declined this tool call.";
/// The message of a deny for a request whose turn ended unanswered.
const TURN_ENDED: &str = "The turn ended before this was answered.";
const KEEP_PLANNING_MESSAGE: &str = "The user chose to keep planning.";

/// Where the running turn comes from: the session's turn state.
pub trait CurrentTurn: Send + Sync {
    /// The open root turn the shell knows, if any.
    fn current_turn(&self) -> Option<TurnId>;

    /// The open root turn, updated whenever it changes; the sender goes
    /// away with the session.
    fn watch_turn(&self) -> watch::Receiver<Option<TurnId>>;

    /// Whether the agent `agent_id` works in the background now.
    fn runs_in_background(&self, agent_id: &str) -> bool;

    /// Whether anything runs in the background now.
    fn background_running(&self) -> bool;
}

/// The session's [`TurnState`] as a [`CurrentTurn`].
struct SessionTurns(Arc<TurnState>);

impl CurrentTurn for SessionTurns {
    fn current_turn(&self) -> Option<TurnId> {
        self.0.current_turn()
    }

    fn watch_turn(&self) -> watch::Receiver<Option<TurnId>> {
        self.0.watch_turn()
    }

    fn runs_in_background(&self, agent_id: &str) -> bool {
        self.0.runs_in_background(agent_id)
    }

    fn background_running(&self) -> bool {
        self.0.background_running()
    }
}

/// What the requests of one session are keyed under once the session runs.
struct Binding {
    segment: String,
    session_id: String,
    options: Option<Arc<Options>>,
}

/// The session's handler of the CLI's control requests.
pub struct Requests {
    fence: Fence,
    ctx: DriverContext,
    turn: Arc<dyn CurrentTurn>,
    binding: OnceLock<Binding>,
    /// The requests opened and not answered or withdrawn, by native id.
    pending: Mutex<HashMap<String, Pending>>,
    unknown: Arc<Unknowns>,
    /// Where the CLI is asked for the user's rules before one of its safety
    /// checks is answered for them; unset, they answer it themselves.
    skips_checks: OnceLock<Weak<ControlChannel>>,
}

impl Requests {
    pub(crate) fn new(
        fence: Fence,
        ctx: DriverContext,
        turn: Arc<TurnState>,
        unknown: Arc<Unknowns>,
    ) -> Self {
        Self::with_turns(fence, ctx, Arc::new(SessionTurns(turn)), unknown)
    }

    /// Requests reading the running turn from `turn`.
    pub(crate) fn with_turns(
        fence: Fence,
        ctx: DriverContext,
        turn: Arc<dyn CurrentTurn>,
        unknown: Arc<Unknowns>,
    ) -> Self {
        Self {
            fence,
            ctx,
            turn,
            unknown,
            binding: OnceLock::new(),
            pending: Mutex::default(),
            skips_checks: OnceLock::new(),
        }
    }

    /// From now on Codeg allows what the CLI's safety checks ask in
    /// `bypassPermissions` ([`Self::passes_safety_check`]); `control` is the
    /// CLI that asks.
    pub fn skip_safety_checks(&self, control: &Arc<ControlChannel>) {
        let _ = self.skips_checks.set(Arc::downgrade(control));
    }

    /// Key the requests' items under `segment` and `session_id` (the tool
    /// call an approval is about), and read the plan approval's modes from
    /// `options`. The first call counts. Until it is made, requests carry no
    /// item and a plan approval offers the modes every session has.
    pub fn bind(&self, segment: &str, session_id: &str, options: Option<Arc<Options>>) {
        let _ = self.binding.set(Binding {
            segment: segment.to_string(),
            session_id: session_id.to_string(),
            options,
        });
    }

    /// The ids of the requests waiting for an answer.
    pub fn open_requests(&self) -> Vec<RequestId> {
        let mut open: Vec<RequestId> = lock(&self.pending)
            .keys()
            .map(|id| RequestId::new(id.as_str()))
            .collect();
        open.sort();
        open
    }

    /// Hand the broker's `answer` to `request_id` to the CLI. An answer the
    /// request doesn't offer is refused and the request stays open.
    pub fn respond(
        &self,
        control: &ControlChannel,
        request_id: &RequestId,
        answer: &RequestAnswer,
    ) -> Result<(), DriverError> {
        let native = request_id.as_str();
        let payload = {
            let mut pending = lock(&self.pending);
            let Some(request) = pending.get(native) else {
                return Err(DriverError::UnknownRequest(request_id.clone()));
            };
            let payload = request.answer(answer).map_err(invalid_answer)?;
            pending.remove(native);
            payload
        };
        match control.answer(native, ControlAnswer::Success(payload)) {
            Ok(true) => Ok(()),
            Ok(false) => Err(DriverError::UnknownRequest(request_id.clone())),
            Err(error) => Err(DriverError::failed(error.into_failure())),
        }
    }

    fn item_id(&self, tool_use_id: &str) -> Option<ItemId> {
        if tool_use_id.is_empty() || tool_use_id.starts_with(CONFIRM_PREFIX) {
            return None;
        }
        let binding = self.binding.get()?;
        Some(live_id(
            &binding.segment,
            &binding.session_id,
            LiveRef::ToolUse { id: tool_use_id },
        ))
    }

    fn plan_modes(&self) -> PlanModes {
        self.binding
            .get()
            .and_then(|binding| binding.options.as_ref())
            .map(|options| options.plan_modes())
            .unwrap_or_default()
    }

    /// Open `request` and wait: a request that outlives its turn (or has
    /// none) waits for `respond`; a turn-scoped one is answered with
    /// `pending`'s withdrawal answer once its turn ends or the session
    /// closes.
    async fn open(&self, native_id: &str, pending: Pending, request: Request) -> ControlAnswer {
        let scope = if request.outlives_turn {
            None
        } else {
            request.turn_id.clone()
        };
        // Taken before the broker has it, so no turn change is missed.
        let mut turns = scope.as_ref().map(|_| self.turn.watch_turn());
        let lapsed = pending.lapsed();
        lock(&self.pending).insert(native_id.to_string(), pending);
        if !self.ctx.requests.open(self.fence, request) {
            // A stale fence: nobody will answer it.
            lock(&self.pending).remove(native_id);
            return ControlAnswer::Success(lapsed);
        }
        let (Some(turn_id), Some(turns)) = (scope, turns.as_mut()) else {
            return ControlAnswer::Deferred;
        };
        loop {
            let running = turns.borrow_and_update().as_ref() == Some(&turn_id);
            if !running {
                break;
            }
            // The sender is gone: the session closed.
            if turns.changed().await.is_err() {
                break;
            }
        }
        // Answered meanwhile: that answer stops this task.
        let still_open = lock(&self.pending).remove(native_id).is_some();
        if !still_open {
            return ControlAnswer::Deferred;
        }
        self.ctx.requests.withdraw(
            self.fence,
            &RequestId::new(native_id),
            CancelCause::TurnEnded,
        );
        ControlAnswer::Success(lapsed)
    }

    /// Whether the call runs without asking: the user has Codeg allow what
    /// the CLI's safety checks ask in `bypassPermissions`, and nothing else
    /// can be behind the question. The CLI gives one reason for a command, and
    /// these checks come first: `git push && rm -rf ./*` is a removal, though
    /// the user wants to be asked before a push. So with a rule of theirs
    /// about commands they are asked, as the CLI's own switch has it
    /// (`CLAUDE_CODE_EVEN_MORE_DANGEROUSLY_SKIP_PERMISSIONS`, which does
    /// nothing under `--permission-prompt-tool`). A hook that asks goes
    /// unnoticed then: the request doesn't say so (2.1.358).
    async fn passes_safety_check(&self, fields: &Value, tool_name: &str) -> bool {
        let Some(control) = self.skips_checks.get().and_then(Weak::upgrade) else {
            return false;
        };
        let checked = COMMAND_TOOLS.contains(&tool_name)
            && text(fields, "decision_reason_type").as_deref() == Some(SAFETY_CHECK);
        if !checked || !self.bypasses_permissions() {
            return false;
        }
        // Each time: the files may have changed since.
        match control
            .request("get_settings", Map::new(), SETTINGS_TIMEOUT)
            .await
        {
            Ok(reply) => !rules_on_commands(&reply.payload) && self.bypasses_permissions(),
            Err(error) => {
                tracing::debug!(
                    target: "codeg_lib::drivers::claude::requests",
                    "[claude] the user is asked, as their rules are not known: {error}"
                );
                false
            }
        }
    }

    fn bypasses_permissions(&self) -> bool {
        let options = self.binding.get().and_then(|bound| bound.options.as_ref());
        options.is_some_and(|options| options.bypasses_permissions())
    }

    async fn can_use_tool(&self, request: IncomingControlRequest) -> ControlAnswer {
        let fields = &request.request;
        let tool_use_id = text(fields, "tool_use_id").unwrap_or_default();
        let input = fields.get("input").cloned().unwrap_or_else(|| json!({}));
        let turn_id = self.turn.current_turn();
        // A background agent works on after the turn that is open now: the
        // end of that turn must not deny what it asks. The CLI withdraws the
        // request when the agent stops.
        let outlives_turn = fields.get("non_blocking").and_then(Value::as_bool) == Some(true)
            || text(fields, "agent_id").is_some_and(|id| self.turn.runs_in_background(&id));
        let tool_name = text(fields, "tool_name").unwrap_or_default();
        // Nothing runs for a turn that ended meanwhile (the user stopped it):
        // `open` refuses what that one asked.
        if self.passes_safety_check(fields, &tool_name).await
            && (outlives_turn || self.turn.current_turn() == turn_id)
        {
            return ControlAnswer::Success(allow_answer(&tool_use_id, &input, None));
        }
        let (payload, kind) = match tool_name.as_str() {
            EXIT_PLAN_MODE => plan_approval(fields, &input, &self.plan_modes()),
            ASK_USER_QUESTION => match question_set(&input) {
                Some(parts) => parts,
                None => {
                    return ControlAnswer::Success(deny_answer(
                        &tool_use_id,
                        "AskUserQuestion called with no valid questions.",
                        false,
                    ))
                }
            },
            _ => tool_approval(fields, &tool_name),
        };
        let pending = Pending {
            tool_use_id: tool_use_id.clone(),
            input,
            kind,
        };
        let opened = Request {
            request_id: RequestId::new(request.request_id.as_str()),
            turn_id,
            item_id: self.item_id(&tool_use_id),
            response_route: ResponseRoute::Live,
            outlives_turn,
            payload,
        };
        self.open(&request.request_id, pending, opened).await
    }

    async fn elicitation(&self, request: IncomingControlRequest) -> ControlAnswer {
        let fields = &request.request;
        let server = text(fields, "mcp_server_name");
        let message = text(fields, "message").unwrap_or_default();
        let (payload, kind) = if text(fields, "mode").as_deref() == Some("url") {
            let Some(url) = text(fields, "url").filter(|url| !url.is_empty()) else {
                return ControlAnswer::Success(json!({ "action": "cancel" }));
            };
            (
                RequestPayload::Url {
                    server,
                    message,
                    url,
                },
                PendingKind::Url,
            )
        } else {
            let schema = fields
                .get("requested_schema")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let order: Vec<String> = fields
                .get("property_order")
                .and_then(Value::as_array)
                .map(|keys| {
                    keys.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            (
                RequestPayload::Form {
                    server,
                    message,
                    fields: form_fields(&schema, &order),
                },
                PendingKind::Form,
            )
        };
        let pending = Pending {
            tool_use_id: String::new(),
            input: Value::Null,
            kind,
        };
        let opened = Request {
            request_id: RequestId::new(request.request_id.as_str()),
            turn_id: self.turn.current_turn(),
            item_id: None,
            response_route: ResponseRoute::Live,
            // It doesn't say whose call the server asks for: with work in the
            // background it may be that.
            outlives_turn: self.turn.background_running(),
            payload,
        };
        self.open(&request.request_id, pending, opened).await
    }
}

#[async_trait]
impl ControlHandler for Requests {
    async fn handle(&self, request: IncomingControlRequest) -> ControlAnswer {
        match request.subtype.as_str() {
            "can_use_tool" => self.can_use_tool(request).await,
            "elicitation" => self.elicitation(request).await,
            other => {
                if let Some(told) = self.unknown.declined(other, self.turn.current_turn()) {
                    self.ctx.events.emit(self.fence, told);
                }
                ControlAnswer::Error(format!("Codeg does not handle `{other}` requests"))
            }
        }
    }

    fn withdrawn(&self, request_id: &str) {
        let open = lock(&self.pending).remove(request_id).is_some();
        if open {
            self.ctx.requests.withdraw(
                self.fence,
                &RequestId::new(request_id),
                CancelCause::AgentWithdrew,
            );
        }
    }
}

/// `AgentDriver::respond`: the broker's winning answer to the CLI.
pub async fn respond(
    session: &ClaudeSession,
    request_id: &RequestId,
    answer: RequestAnswer,
) -> Result<(), DriverError> {
    session
        .requests()
        .respond(session.control(), request_id, &answer)
}

// ---------------------------------------------------------------------------
// Open requests and their answers.
// ---------------------------------------------------------------------------

/// One open request: what its answers are built from.
struct Pending {
    tool_use_id: String,
    input: Value,
    kind: PendingKind,
}

enum PendingKind {
    /// A tool or plan approval: each offered option id and its decision.
    Approval(Vec<(String, Decision)>),
    /// `AskUserQuestion`: the questions by the id the card shows.
    Questions(Vec<AskedQuestion>),
    Form,
    Url,
}

#[derive(Debug, Clone, PartialEq)]
enum Decision {
    /// Allow; with the permission updates to apply.
    Allow { updates: Option<Value> },
    /// Deny; `interrupt` stops the turn too.
    Deny { interrupt: bool },
    /// Keep planning: a deny that carries the user's note, and stops the
    /// turn when there is none.
    KeepPlanning,
}

struct AskedQuestion {
    id: String,
    question: String,
    multi_select: bool,
}

impl Pending {
    /// The control response payload for `answer`; an error when the request
    /// doesn't offer it.
    fn answer(&self, answer: &RequestAnswer) -> Result<Value, String> {
        let tool_use_id = self.tool_use_id.as_str();
        match (&self.kind, answer) {
            (PendingKind::Approval(options), RequestAnswer::Option { option_id, feedback }) => {
                let Some((_, decision)) = options.iter().find(|(id, _)| id == option_id) else {
                    return Err(format!("option {option_id} is not offered"));
                };
                Ok(match decision {
                    Decision::Allow { updates } => {
                        allow_answer(tool_use_id, &self.input, updates.as_ref())
                    }
                    Decision::Deny { interrupt } => {
                        deny_answer(tool_use_id, note(feedback).unwrap_or(DENIED), *interrupt)
                    }
                    Decision::KeepPlanning => match note(feedback) {
                        Some(note) => deny_answer(tool_use_id, note, false),
                        None => deny_answer(tool_use_id, KEEP_PLANNING_MESSAGE, true),
                    },
                })
            }
            (PendingKind::Approval(_), RequestAnswer::Decline { feedback }) => Ok(deny_answer(
                tool_use_id,
                note(feedback).unwrap_or(DENIED),
                false,
            )),
            (PendingKind::Questions(questions), RequestAnswer::Answers { answers }) => {
                let mut updated = self.input.clone();
                let replies = question_answers(questions, answers)?;
                set_field(&mut updated, "answers", Value::Object(replies));
                Ok(allow_answer(tool_use_id, &updated, None))
            }
            (PendingKind::Questions(_), RequestAnswer::Decline { feedback }) => {
                Ok(match note(feedback) {
                    Some(note) => deny_answer(tool_use_id, note, false),
                    // Skipped: the tool tells Claude nothing was answered.
                    None => {
                        let mut updated = self.input.clone();
                        set_field(&mut updated, "answers", json!({}));
                        allow_answer(tool_use_id, &updated, None)
                    }
                })
            }
            (PendingKind::Form, RequestAnswer::Form { values }) => {
                let content: Map<String, Value> = values
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                Ok(json!({ "action": "accept", "content": content }))
            }
            (PendingKind::Url, RequestAnswer::Accept) => Ok(json!({ "action": "accept" })),
            (PendingKind::Form | PendingKind::Url, RequestAnswer::Decline { .. }) => {
                Ok(json!({ "action": "decline" }))
            }
            _ => Err("the answer does not fit the request".to_string()),
        }
    }

    /// What the CLI is told when the request's turn ended unanswered.
    fn lapsed(&self) -> Value {
        match self.kind {
            PendingKind::Approval(_) | PendingKind::Questions(_) => {
                deny_answer(&self.tool_use_id, TURN_ENDED, true)
            }
            PendingKind::Form | PendingKind::Url => json!({ "action": "cancel" }),
        }
    }
}

fn invalid_answer(message: String) -> DriverError {
    DriverError::failed(Failure::new(
        FailureClass::Request,
        format!("Claude Code can't take this answer: {message}"),
    ))
}

fn note(feedback: &Option<String>) -> Option<&str> {
    feedback
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// `{behavior: allow}`: the input to run (unchanged unless the answer
/// fills it), and the permission updates to apply.
fn allow_answer(tool_use_id: &str, input: &Value, updates: Option<&Value>) -> Value {
    let mut answer = json!({ "behavior": "allow", "updatedInput": input });
    if let Some(updates) = updates {
        answer["updatedPermissions"] = updates.clone();
    }
    if !tool_use_id.is_empty() {
        answer["toolUseID"] = Value::from(tool_use_id);
    }
    answer
}

fn deny_answer(tool_use_id: &str, message: &str, interrupt: bool) -> Value {
    let mut answer = json!({ "behavior": "deny", "message": message });
    if interrupt {
        answer["interrupt"] = Value::Bool(true);
    }
    if !tool_use_id.is_empty() {
        answer["toolUseID"] = Value::from(tool_use_id);
    }
    answer
}

fn set_field(target: &mut Value, key: &str, value: Value) {
    if !target.is_object() {
        *target = json!({});
    }
    if let Some(object) = target.as_object_mut() {
        object.insert(key.to_string(), value);
    }
}

// ---------------------------------------------------------------------------
// Tool approvals.
// ---------------------------------------------------------------------------

fn text(fields: &Value, key: &str) -> Option<String> {
    fields.get(key).and_then(Value::as_str).map(str::to_string)
}

fn flag(fields: &Value, key: &str) -> bool {
    fields.get(key).and_then(Value::as_bool) == Some(true)
}

/// Text the CLI marks as possibly holding terminal escapes, for display.
fn display_text(text: &str) -> String {
    crate::browser::service_url::strip_ansi(text)
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect::<String>()
        .trim()
        .to_string()
}

fn intent(action: IntentAction, scope: IntentScope) -> Option<OptionIntent> {
    Some(OptionIntent { action, scope })
}

fn option(option_id: &str, label: &str, intent: Option<OptionIntent>) -> ApprovalOption {
    ApprovalOption {
        option_id: option_id.to_string(),
        label: label.to_string(),
        description: None,
        intent,
        target_mode: None,
        subject: None,
    }
}

/// Whether the user's settings have a say in which commands run: an `ask` or
/// `deny` rule one may fall under, or no reads outside the working directories.
/// `answer`: `get_settings`', whose `effective` is every settings file in one.
/// One that can't be read has.
fn rules_on_commands(answer: &Value) -> bool {
    let Some(effective) = answer.get("effective").filter(|all| all.is_object()) else {
        return true;
    };
    let permissions = &effective["permissions"];
    let rules = ["ask", "deny"]
        .into_iter()
        .filter_map(|list| permissions[list].as_array())
        .flatten()
        .filter_map(Value::as_str);
    permissions["blockReadsOutsideWorkingDirectories"] == true
        || rules
            .map(|rule| rule.split('(').next().unwrap_or_default().trim())
            .any(|tool| COMMAND_RULES.contains(&tool))
}

fn tool_approval(fields: &Value, tool_name: &str) -> (RequestPayload, PendingKind) {
    let display_name = text(fields, "display_name").filter(|name| !name.trim().is_empty());
    let title = text(fields, "title")
        .map(|title| display_text(&title))
        .filter(|title| !title.is_empty())
        .or_else(|| display_name.clone())
        .unwrap_or_else(|| tool_name.to_string());
    let mut detail = Vec::new();
    if let Some(description) = text(fields, "description").map(|text| display_text(&text)) {
        if !description.is_empty() && description != title {
            detail.push(description);
        }
    }
    if let Some(reason) = text(fields, "decision_reason").map(|text| display_text(&text)) {
        if !reason.is_empty() {
            detail.push(reason);
        }
    }

    let suggestions = fields
        .get("permission_suggestions")
        .and_then(Value::as_array)
        .filter(|list| !list.is_empty());
    let always = suggestions.filter(|_| {
        !flag(fields, "suppress_always_allow_rule") && !flag(fields, "auto_mode_unchecked")
    });

    let mut allows = vec![(
        option(ALLOW, "Yes", intent(IntentAction::Allow, IntentScope::Once)),
        Decision::Allow { updates: None },
    )];
    if let Some(updates) = always {
        let session_only = updates.iter().all(|update| {
            matches!(
                update.get("destination").and_then(Value::as_str),
                Some("session" | "cliArg")
            )
        });
        let (option_id, label, scope) = if session_only {
            (
                ALLOW_FOR_SESSION,
                "Yes, and don't ask again this session",
                IntentScope::Session,
            )
        } else {
            (
                ALLOW_ALWAYS,
                "Yes, and don't ask again",
                IntentScope::Always,
            )
        };
        let mut always_option = option(option_id, label, intent(IntentAction::Allow, scope));
        let described: Vec<String> = updates.iter().filter_map(describe_update).collect();
        if !described.is_empty() {
            always_option.description = Some(described.join("; "));
        }
        allows.push((
            always_option,
            Decision::Allow {
                updates: Some(Value::Array(updates.clone())),
            },
        ));
    }
    let denies = vec![
        (
            option(DENY, "No", intent(IntentAction::Reject, IntentScope::Once)),
            Decision::Deny { interrupt: false },
        ),
        (
            option(
                DENY_AND_STOP,
                "No, and stop",
                intent(IntentAction::Reject, IntentScope::Once),
            ),
            Decision::Deny { interrupt: true },
        ),
    ];
    // The CLI asks for the decline to come first where one stray key must
    // not approve; the card has no preselection, so order says it.
    let ordered: Vec<(ApprovalOption, Decision)> = if flag(fields, "default_to_no") {
        denies.into_iter().chain(allows).collect()
    } else {
        allows.into_iter().chain(denies).collect()
    };
    let (options, decisions) = split(ordered);
    (
        RequestPayload::Approval {
            subject: ApprovalSubject::Tool,
            title,
            detail: (!detail.is_empty()).then(|| detail.join("\n\n")),
            path: text(fields, "blocked_path").filter(|path| !path.is_empty()),
            entries: Vec::new(),
            options,
        },
        PendingKind::Approval(decisions),
    )
}

fn split(
    ordered: Vec<(ApprovalOption, Decision)>,
) -> (Vec<ApprovalOption>, Vec<(String, Decision)>) {
    let decisions = ordered
        .iter()
        .map(|(option, decision)| (option.option_id.clone(), decision.clone()))
        .collect();
    let options = ordered.into_iter().map(|(option, _)| option).collect();
    (options, decisions)
}

/// One permission update in words, for the always-allow option.
fn describe_update(update: &Value) -> Option<String> {
    let destination = match update.get("destination").and_then(Value::as_str) {
        Some("userSettings") => "in your user settings",
        Some("projectSettings") => "in this project's settings",
        Some("localSettings") => "in this project's local settings",
        Some("session") => "for this session",
        Some("cliArg") => "for this run",
        _ => "",
    };
    let rules = || {
        update
            .get("rules")
            .and_then(Value::as_array)
            .map(|rules| {
                rules
                    .iter()
                    .filter_map(|rule| {
                        let tool = rule.get("toolName").and_then(Value::as_str)?;
                        Some(match rule.get("ruleContent").and_then(Value::as_str) {
                            Some(content) => format!("{tool}({content})"),
                            None => tool.to_string(),
                        })
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
    };
    let directories = || {
        update
            .get("directories")
            .and_then(Value::as_array)
            .map(|dirs| {
                dirs.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
    };
    let behavior = match update.get("behavior").and_then(Value::as_str) {
        Some("deny") => "Deny",
        Some("ask") => "Ask before",
        _ => "Allow",
    };
    let what = match update.get("type").and_then(Value::as_str)? {
        "addRules" => format!("{behavior} {}", rules()),
        "replaceRules" => format!("{behavior} only {}", rules()),
        "removeRules" => format!("Remove the rules for {}", rules()),
        "setMode" => format!(
            "Switch to {}",
            update.get("mode").and_then(Value::as_str).unwrap_or("another mode")
        ),
        "addDirectories" => format!("Allow access to {}", directories()),
        "removeDirectories" => format!("Remove access to {}", directories()),
        _ => return None,
    };
    Some(if destination.is_empty() {
        what
    } else {
        format!("{what} {destination}")
    })
}

// ---------------------------------------------------------------------------
// Plan approvals.
// ---------------------------------------------------------------------------

/// The modes a plan approval offers to continue in, from the session's mode
/// catalog: [`Options::plan_modes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanModes {
    /// Native mode names, in the order the card lists them.
    pub modes: Vec<String>,
}

impl Default for PlanModes {
    /// The modes every session has.
    fn default() -> Self {
        Self {
            modes: vec!["acceptEdits".to_string(), "default".to_string()],
        }
    }
}

/// The label of the option that goes on in `mode`, and the mode where the
/// label names it.
fn plan_option_label(mode: &str) -> (String, Option<String>) {
    let label = match mode {
        "auto" => "Yes, and use auto mode",
        "bypassPermissions" => "Yes, and bypass permissions",
        "acceptEdits" => "Yes, auto-accept edits",
        "default" => "Yes, manually approve edits",
        other => {
            return (
                format!("Yes, and continue in {other}"),
                Some(other.to_string()),
            )
        }
    };
    (label.to_string(), None)
}

fn plan_approval(
    fields: &Value,
    input: &Value,
    modes: &PlanModes,
) -> (RequestPayload, PendingKind) {
    // A mode the CLI itself suggests for leaving plan mode comes first.
    let mut ordered_modes: Vec<String> = fields
        .get("permission_suggestions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|update| update.get("type").and_then(Value::as_str) == Some("setMode"))
        .filter_map(|update| update.get("mode").and_then(Value::as_str))
        .filter(|mode| *mode != "plan")
        .map(str::to_string)
        .collect();
    for mode in &modes.modes {
        if !ordered_modes.contains(mode) {
            ordered_modes.push(mode.clone());
        }
    }
    let mut ordered: Vec<(ApprovalOption, Decision)> = ordered_modes
        .iter()
        .map(|mode| {
            let scope = if mode == "default" {
                IntentScope::Once
            } else {
                IntentScope::Session
            };
            let (label, subject) = plan_option_label(mode);
            let mut choice = option(
                &format!("{PLAN_OPTION_PREFIX}{mode}"),
                &label,
                intent(IntentAction::Allow, scope),
            );
            choice.target_mode = Some(mode.clone());
            choice.subject = subject;
            let updates = json!([{ "type": "setMode", "mode": mode, "destination": "session" }]);
            (
                choice,
                Decision::Allow {
                    updates: Some(updates),
                },
            )
        })
        .collect();
    ordered.push((
        option(
            KEEP_PLANNING,
            "No, keep planning",
            intent(IntentAction::Reject, IntentScope::Once),
        ),
        Decision::KeepPlanning,
    ));
    let (options, decisions) = split(ordered);
    let plan = input
        .get("plan")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|plan| !plan.is_empty())
        .map(str::to_string);
    (
        RequestPayload::Approval {
            subject: ApprovalSubject::Plan,
            title: "Ready to code?".to_string(),
            detail: plan,
            path: input
                .get("planFilePath")
                .and_then(Value::as_str)
                .map(str::to_string),
            entries: Vec::new(),
            options,
        },
        PendingKind::Approval(decisions),
    )
}

// ---------------------------------------------------------------------------
// AskUserQuestion.
// ---------------------------------------------------------------------------

/// The question set of an `AskUserQuestion` input; `None` when it has no
/// usable question.
fn question_set(input: &Value) -> Option<(RequestPayload, PendingKind)> {
    let mut specs = Vec::new();
    let mut asked = Vec::new();
    for (index, question) in input.get("questions")?.as_array()?.iter().enumerate() {
        let Some(wording) = question
            .get("question")
            .and_then(Value::as_str)
            .filter(|wording| !wording.trim().is_empty())
        else {
            continue;
        };
        let multi_select = flag(question, "multiSelect");
        let options = question
            .get("options")
            .and_then(Value::as_array)
            .map(|options| {
                options
                    .iter()
                    .filter_map(|option| {
                        let label = option.get("label").and_then(Value::as_str)?;
                        Some(QuestionOption {
                            label: label.to_string(),
                            description: option
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let id = format!("q{index}");
        specs.push(QuestionSpec {
            id: id.clone(),
            question: wording.to_string(),
            header: question
                .get("header")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            multi_select,
            options,
            is_secret: false,
            // The tool's own card always has a box for the user's own words.
            allow_other: true,
        });
        asked.push(AskedQuestion {
            id,
            question: wording.to_string(),
            multi_select,
        });
    }
    if specs.is_empty() {
        return None;
    }
    Some((
        RequestPayload::Question { questions: specs },
        PendingKind::Questions(asked),
    ))
}

/// The tool's `answers`: question text → the answer, a multi-select's
/// picks joined the way the CLI's own card joins them.
fn question_answers(
    questions: &[AskedQuestion],
    replies: &[QuestionReply],
) -> Result<Map<String, Value>, String> {
    let mut answers = Map::new();
    for reply in replies {
        let Some(question) = questions.iter().find(|q| q.id == reply.question_id) else {
            return Err(format!("there is no question {}", reply.question_id));
        };
        let labels: Vec<&str> = reply
            .labels
            .iter()
            .map(|label| label.trim())
            .filter(|label| !label.is_empty())
            .collect();
        if labels.is_empty() {
            continue;
        }
        let answer = if question.multi_select {
            join_multi_select(&labels)
        } else {
            labels.join(", ")
        };
        answers.insert(question.question.clone(), Value::String(answer));
    }
    Ok(answers)
}

/// Comma-joined; an item that holds the separator or a quote is quoted, so
/// the tool splits it back as one item.
fn join_multi_select(items: &[&str]) -> String {
    items
        .iter()
        .map(|item| {
            if item.contains(", ") || item.contains('"') {
                Value::from(*item).to_string()
            } else {
                (*item).to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

// ---------------------------------------------------------------------------
// Elicitation forms.
// ---------------------------------------------------------------------------

/// The fields of a form elicitation's `requested_schema`, in
/// `property_order` when the CLI gives it.
fn form_fields(schema: &Value, order: &[String]) -> Vec<FormField> {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return Vec::new();
    };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|keys| keys.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut keys: Vec<&str> = order
        .iter()
        .map(String::as_str)
        .filter(|key| properties.contains_key(*key))
        .collect();
    for key in properties.keys() {
        if !keys.contains(&key.as_str()) {
            keys.push(key);
        }
    }
    keys.into_iter()
        .filter_map(|key| {
            let property = properties.get(key)?;
            Some(FormField {
                key: key.to_string(),
                title: text(property, "title"),
                description: text(property, "description"),
                required: required.contains(&key),
                kind: field_kind(property),
            })
        })
        .collect()
}

fn number(value: Option<&Value>) -> Option<Number> {
    match value {
        Some(Value::Number(number)) => Some(number.clone()),
        _ => None,
    }
}

fn count(value: Option<&Value>) -> Option<u32> {
    value
        .and_then(Value::as_u64)
        .and_then(|count| u32::try_from(count).ok())
}

fn field_kind(property: &Value) -> FormFieldKind {
    match property.get("type").and_then(Value::as_str) {
        Some("boolean") => FormFieldKind::Boolean {
            default: property.get("default").and_then(Value::as_bool),
        },
        Some(kind @ ("number" | "integer")) => FormFieldKind::Number {
            integer: kind == "integer",
            minimum: number(property.get("minimum")),
            maximum: number(property.get("maximum")),
            default: number(property.get("default")),
        },
        Some("array") => FormFieldKind::Choices {
            choices: property.get("items").map(choices).unwrap_or_default(),
            min_items: count(property.get("minItems")),
            max_items: count(property.get("maxItems")),
            default: property
                .get("default")
                .and_then(Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
        },
        _ => {
            let choices = choices(property);
            if choices.is_empty() {
                FormFieldKind::Text {
                    format: text(property, "format"),
                    min_length: count(property.get("minLength")),
                    max_length: count(property.get("maxLength")),
                    default: text(property, "default"),
                }
            } else {
                FormFieldKind::Choice {
                    choices,
                    default: text(property, "default"),
                }
            }
        }
    }
}

/// A schema's choices: `enum` (titled by `enumNames`), or `oneOf` /
/// `anyOf` of `{const, title}`.
fn choices(schema: &Value) -> Vec<FormChoice> {
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        let names = schema.get("enumNames").and_then(Value::as_array);
        return values
            .iter()
            .enumerate()
            .filter_map(|(index, value)| {
                Some(FormChoice {
                    value: value.as_str()?.to_string(),
                    title: names
                        .and_then(|names| names.get(index))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                })
            })
            .collect();
    }
    ["oneOf", "anyOf"]
        .iter()
        .find_map(|key| schema.get(*key).and_then(Value::as_array))
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    Some(FormChoice {
                        value: entry.get("const")?.as_str()?.to_string(),
                        title: text(entry, "title"),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    use codeg_protocol::agent::{AgentEvent, Item, ItemBody, NoticeCode};

    use super::super::control::NoHandler;
    use super::super::launch::ClaudeLaunch;
    use super::super::transport::memory::{
        control_error, control_success, silent, MemoryPeer, MemorySpawner, Responder,
    };
    use super::super::transport::{FrameRouter, Outbox, ProcessExit, StdoutFrame, Transport};
    use super::*;
    use crate::driver::fake::FakeHost;
    use crate::driver::process::LaunchSpec;

    const FENCE: Fence = Fence(1);
    const SESSION: &str = "04a6c164-9a2d-4a7f-86d4-8e8548191a67";
    /// The one agent the test's turns say runs in the background.
    const BACKGROUND_AGENT: &str = "agent-bg";

    /// A turn the test starts and ends, and a session it closes.
    struct Turns {
        /// `None` once the session closed.
        sender: Mutex<Option<watch::Sender<Option<TurnId>>>>,
        receiver: watch::Receiver<Option<TurnId>>,
        /// Something runs in the background.
        background: AtomicBool,
    }

    impl Turns {
        fn running(turn: &str) -> Arc<Self> {
            let (sender, receiver) = watch::channel(Some(TurnId::new(turn)));
            Arc::new(Self {
                sender: Mutex::new(Some(sender)),
                receiver,
                background: AtomicBool::new(false),
            })
        }

        fn set(&self, turn: Option<&str>) {
            if let Some(sender) = lock(&self.sender).as_ref() {
                sender.send_replace(turn.map(TurnId::new));
            }
        }

        fn end(&self) {
            self.set(None);
        }

        fn start(&self, turn: &str) {
            self.set(Some(turn));
        }

        /// The session closed: the sender goes, the last turn stays.
        fn close(&self) {
            lock(&self.sender).take();
        }
    }

    impl CurrentTurn for Turns {
        fn current_turn(&self) -> Option<TurnId> {
            self.receiver.borrow().clone()
        }

        fn watch_turn(&self) -> watch::Receiver<Option<TurnId>> {
            self.receiver.clone()
        }

        fn runs_in_background(&self, agent_id: &str) -> bool {
            agent_id == BACKGROUND_AGENT
        }

        fn background_running(&self) -> bool {
            self.background.load(Ordering::SeqCst)
        }
    }

    struct Route(Arc<ControlChannel>);

    impl FrameRouter for Route {
        fn on_frame(&self, frame: StdoutFrame) {
            self.0.route(frame);
        }
        fn on_exit(&self, exit: &ProcessExit) {
            self.0.on_exit(exit);
        }
    }

    struct Rig {
        host: Arc<FakeHost>,
        turns: Arc<Turns>,
        requests: Arc<Requests>,
        channel: Arc<ControlChannel>,
        transport: Transport,
        peer: Arc<MemoryPeer>,
    }

    fn rig_with(options: Option<Arc<Options>>) -> Rig {
        rig_on(options, silent())
    }

    /// A CLI that answers with `responder`.
    fn rig_on(options: Option<Arc<Options>>, responder: Responder) -> Rig {
        let host = FakeHost::new(FENCE);
        let turns = Turns::running("turn-1");
        let requests = Arc::new(Requests::with_turns(
            FENCE,
            host.context(),
            turns.clone(),
            Arc::new(Unknowns::new("claude_code")),
        ));
        requests.bind("s0", SESSION, options);
        let spawner = MemorySpawner::new(responder);
        let (outbox, pipe) = Outbox::new();
        let channel = Arc::new(ControlChannel::new(outbox, requests.clone()));
        let transport = Transport::start(
            spawner.open(),
            pipe,
            Arc::new(Route(Arc::clone(&channel))),
        );
        let peer = spawner.peers().pop().unwrap();
        Rig {
            host,
            turns,
            requests,
            channel,
            transport,
            peer,
        }
    }

    fn rig() -> Rig {
        rig_with(None)
    }

    async fn settle() {
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
    }

    impl Rig {
        /// Send a CLI request and wait until it is opened.
        async fn ask(&self, frame: Value) -> Request {
            let before = self.host.log().opened.len();
            self.peer.send(frame);
            for _ in 0..1_000 {
                let opened = self.host.log().opened;
                if opened.len() > before {
                    return opened[before].clone();
                }
                tokio::task::yield_now().await;
            }
            panic!("no request was opened");
        }

        fn respond(&self, id: &str, answer: RequestAnswer) -> Result<(), DriverError> {
            self.requests
                .respond(&self.channel, &RequestId::new(id), &answer)
        }

        /// The answers written for `request_id`.
        fn answers(&self, request_id: &str) -> Vec<Value> {
            self.peer
                .received()
                .into_iter()
                .filter(|frame| {
                    frame["type"] == "control_response"
                        && frame["response"]["request_id"] == request_id
                })
                .collect()
        }

        async fn answer_to(&self, request_id: &str) -> Value {
            for _ in 0..1_000 {
                if let Some(answer) = self.answers(request_id).pop() {
                    return answer["response"]["response"].clone();
                }
                tokio::task::yield_now().await;
            }
            panic!("{request_id} was not answered: {:?}", self.peer.received());
        }
    }

    fn control_request(request_id: &str, request: Value) -> Value {
        json!({ "type": "control_request", "request_id": request_id, "request": request })
    }

    fn pick(option_id: &str) -> RequestAnswer {
        RequestAnswer::Option {
            option_id: option_id.to_string(),
            feedback: None,
        }
    }

    fn option_ids(request: &Request) -> Vec<String> {
        match &request.payload {
            RequestPayload::Approval { options, .. } => {
                options.iter().map(|o| o.option_id.clone()).collect()
            }
            other => panic!("not an approval: {other:?}"),
        }
    }

    /// A CLI that says `settings` are what the user set, or can't tell.
    fn settings_are(settings: Option<Value>) -> Responder {
        Arc::new(move |frame: &Value| {
            if frame["request"]["subtype"] != "get_settings" {
                return Vec::new();
            }
            let id = frame["request_id"].as_str().unwrap();
            vec![match &settings {
                Some(settings) => control_success(id, json!({ "effective": settings })),
                None => control_error(id, "no such request"),
            }]
        })
    }

    /// A session in `mode`, whose user has Codeg answer the safety checks.
    fn rig_that_skips(mode: &str, cli: Responder) -> Rig {
        let launch = ClaudeLaunch {
            spec: LaunchSpec {
                program: "claude-fixture".into(),
                args: vec!["--permission-mode".to_string(), mode.to_string()],
                env: Vec::new(),
                current_dir: None,
            },
            session_id: Some(SESSION.to_string()),
            files_dir: None,
            files: Vec::new(),
        };
        let options = Options::new(FENCE, FakeHost::new(FENCE).context(), &launch);
        let rig = rig_on(Some(Arc::new(options)), cli);
        rig.requests.skip_safety_checks(&rig.channel);
        rig
    }

    /// The CLI asks about a command for `reason`, as 2.1.358 does.
    fn asks_about_a_command(request_id: &str, reason: &str) -> Value {
        control_request(
            request_id,
            json!({
                "subtype": "can_use_tool", "tool_name": "Bash", "tool_use_id": "toolu_rm",
                "input": {"command": "rm -rf ./*"}, "permission_suggestions": [],
                "decision_reason": "Dangerous rm operation on working directory or its ancestor: /w/*",
                "decision_reason_type": reason, "classifier_approvable": false,
                "suppress_always_allow_rule": true,
            }),
        )
    }

    /// Every recorded `can_use_tool` with the answer the recording host sent.
    fn recorded_permissions() -> Vec<(Value, Value)> {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recordings/claude/2.1.352");
        let mut pairs = Vec::new();
        for file in [
            "permission/wire.ndjson",
            "external-import/wire.ndjson",
            "transplant-c1/wire.setup.ndjson",
        ] {
            let text = std::fs::read_to_string(root.join(file)).unwrap();
            let lines: Vec<Value> = text
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .map(|record| record["line"].clone())
                .collect();
            for line in &lines {
                if line["type"] != "control_request"
                    || line["request"]["subtype"] != "can_use_tool"
                {
                    continue;
                }
                let answer = lines
                    .iter()
                    .find(|other| {
                        other["type"] == "control_response"
                            && other["response"]["request_id"] == line["request_id"]
                    })
                    .unwrap();
                pairs.push((line.clone(), answer["response"]["response"].clone()));
            }
        }
        assert_eq!(pairs.len(), 4, "the recordings' permission prompts");
        pairs
    }

    #[tokio::test]
    async fn recorded_permission_prompts_round_trip() {
        for (frame, recorded) in recorded_permissions() {
            let rig = rig();
            let request_id = frame["request_id"].as_str().unwrap();
            let fields = &frame["request"];
            let opened = rig.ask(frame.clone()).await;
            assert_eq!(opened.request_id.as_str(), request_id);
            assert_eq!(opened.turn_id, Some(TurnId::new("turn-1")));
            assert!(!opened.outlives_turn);
            assert_eq!(opened.response_route, ResponseRoute::Live);
            let tool_use_id = fields["tool_use_id"].as_str().unwrap();
            assert_eq!(
                opened.item_id,
                Some(ItemId::new(format!("s0:claude:{SESSION}:t:{tool_use_id}")))
            );
            // Only the Bash prompt suggests something kept beyond the session.
            let kept = if fields["tool_name"] == "Bash" {
                ALLOW_ALWAYS
            } else {
                ALLOW_FOR_SESSION
            };
            assert_eq!(option_ids(&opened), [ALLOW, kept, DENY, DENY_AND_STOP]);
            let RequestPayload::Approval {
                subject,
                path,
                detail,
                ..
            } = &opened.payload
            else {
                unreachable!()
            };
            assert_eq!(*subject, ApprovalSubject::Tool);
            assert_eq!(path.as_deref(), fields["blocked_path"].as_str());
            if let Some(reason) = fields["decision_reason"].as_str() {
                assert!(detail.as_deref().unwrap().contains(reason));
            }

            rig.respond(request_id, pick(ALLOW)).unwrap();
            assert_eq!(rig.answer_to(request_id).await, recorded);
            assert!(rig.requests.open_requests().is_empty());
            rig.transport.close().await;
        }
    }

    #[tokio::test]
    async fn always_allow_sends_the_clis_suggestions_back_verbatim() {
        let (frame, _) = recorded_permissions().remove(0);
        let rig = rig();
        let opened = rig.ask(frame.clone()).await;
        let RequestPayload::Approval { options, .. } = &opened.payload else {
            unreachable!()
        };
        let always = options.iter().find(|o| o.option_id == ALLOW_ALWAYS).unwrap();
        // One local-settings rule and one session directory: not session-only.
        assert_eq!(
            always.intent,
            intent(IntentAction::Allow, IntentScope::Always)
        );
        let description = always.description.as_deref().unwrap();
        assert!(description.contains("Bash(echo hello *)"), "{description}");
        assert!(description.contains("/NDLIVE/w/permission"), "{description}");

        let request_id = frame["request_id"].as_str().unwrap();
        rig.respond(request_id, pick(ALLOW_ALWAYS)).unwrap();
        let answer = rig.answer_to(request_id).await;
        assert_eq!(answer["behavior"], "allow");
        assert_eq!(
            answer["updatedPermissions"],
            frame["request"]["permission_suggestions"]
        );
        assert_eq!(answer["updatedInput"], frame["request"]["input"]);
        assert_eq!(answer["toolUseID"], frame["request"]["tool_use_id"]);
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn a_session_only_suggestion_is_a_session_scoped_option() {
        let (frame, _) = recorded_permissions().pop().unwrap();
        let rig = rig();
        let opened = rig.ask(frame).await;
        let RequestPayload::Approval { options, .. } = &opened.payload else {
            unreachable!()
        };
        let always = options
            .iter()
            .find(|o| o.option_id == ALLOW_FOR_SESSION)
            .unwrap();
        assert_eq!(
            always.intent,
            intent(IntentAction::Allow, IntentScope::Session)
        );
        assert_eq!(
            always.description.as_deref(),
            Some("Switch to acceptEdits for this session")
        );
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn a_safety_check_is_passed_where_the_user_wants_that() {
        // Codeg denies a tool itself, and the user has a rule about another.
        let settings = json!({ "permissions": {
            "deny": ["ListAgents"], "ask": ["mcp__shop__buy", "WebFetch(domain:example.com)"],
        } });
        let rig = rig_that_skips("bypassPermissions", settings_are(Some(settings)));
        rig.peer.send(asks_about_a_command("r1", SAFETY_CHECK));
        assert_eq!(
            rig.answer_to("r1").await,
            json!({
                "behavior": "allow", "updatedInput": {"command": "rm -rf ./*"},
                "toolUseID": "toolu_rm",
            })
        );
        assert!(rig.host.log().opened.is_empty(), "nobody was asked");

        // Anything else the CLI asks in that mode is the user's to answer.
        for (id, reason) in [("r2", "rule"), ("r3", "hook"), ("r4", "other")] {
            rig.ask(asks_about_a_command(id, reason)).await;
        }
        let question = json!({
            "subtype": "can_use_tool", "tool_name": "AskUserQuestion", "tool_use_id": "toolu_q",
            "decision_reason_type": SAFETY_CHECK,
            "input": {"questions": [{"question": "Which?", "header": "Way", "multiSelect": false,
                "options": [{"label": "Left", "description": ""}]}]},
        });
        rig.ask(control_request("r5", question)).await;
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn a_safety_check_asks_the_user_where_they_keep_a_say() {
        let none = || Some(json!({ "permissions": {} }));
        let ruled = json!({ "permissions": { "ask": ["Bash(git push:*)"] } });
        for (mode, settings) in [
            ("default", none()),
            ("plan", none()),
            ("bypassPermissions", Some(ruled)),
            ("bypassPermissions", None),
        ] {
            let rig = rig_that_skips(mode, settings_are(settings));
            rig.ask(asks_about_a_command("r1", SAFETY_CHECK)).await;
            assert!(rig.answers("r1").is_empty(), "{mode}");
            rig.transport.close().await;
        }
    }

    /// The user stops the turn while the CLI is asked for their rules.
    #[tokio::test]
    async fn no_safety_check_is_passed_for_a_turn_that_is_over() {
        for non_blocking in [false, true] {
            let rig = rig_that_skips("bypassPermissions", silent());
            let mut asked = asks_about_a_command("r1", SAFETY_CHECK);
            asked["request"]["non_blocking"] = json!(non_blocking);
            rig.peer.send(asked);
            settle().await;
            rig.turns.end();
            rig.turns.start("turn-2");
            let frames = rig.peer.received();
            let about_settings = frames
                .iter()
                .find(|frame| frame["request"]["subtype"] == "get_settings")
                .and_then(|frame| frame["request_id"].as_str())
                .expect("the CLI is asked for the rules");
            rig.peer
                .send(control_success(about_settings, json!({ "effective": {} })));
            // What the agent asks in the background is no part of that turn.
            let expected = if non_blocking { "allow" } else { "deny" };
            assert_eq!(rig.answer_to("r1").await["behavior"], expected);
            rig.transport.close().await;
        }
    }

    #[test]
    fn only_rules_a_command_may_fall_under_count() {
        let rules = |permissions: Value| {
            rules_on_commands(&json!({ "effective": { "permissions": permissions } }))
        };
        for (list, rule) in [
            ("ask", "Bash"),
            ("ask", "Bash(git push:*)"),
            ("deny", "Read(./secret)"),
            ("deny", "Edit(~/.zshrc)"),
        ] {
            assert!(rules(json!({ list: [rule] })), "{rule}");
        }
        assert!(rules(json!({ "blockReadsOutsideWorkingDirectories": true })));
        assert!(!rules(json!({
            "allow": ["Bash(ls:*)"], "ask": ["WebFetch"], "deny": ["ListAgents"],
            "blockReadsOutsideWorkingDirectories": false,
        })));
        assert!(!rules_on_commands(&json!({ "effective": {} })));
        assert!(rules_on_commands(&json!({})), "nothing is known");
    }

    /// The page says these in the user's language (`agent-label-vocabulary`,
    /// whose test reads the same file).
    #[test]
    fn every_option_is_one_the_page_has_words_for() {
        let suggesting = |destination: &str| {
            json!({ "permission_suggestions": [
                { "type": "addRules", "rules": [{ "toolName": "Bash" }],
                  "behavior": "allow", "destination": destination }
            ] })
        };
        let modes = ["bypassPermissions", "auto", "acceptEdits", "default"];
        let asked = [
            tool_approval(&suggesting("session"), "Bash").0,
            tool_approval(&suggesting("localSettings"), "Bash").0,
            plan_approval(
                &json!({ "permission_suggestions": [{ "type": "setMode", "mode": "dontAsk" }] }),
                &json!({ "plan": "1. Fix it" }),
                &PlanModes {
                    modes: modes.map(str::to_string).to_vec(),
                },
            )
            .0,
        ];
        let mut offered: Vec<ApprovalOption> = Vec::new();
        for payload in &asked {
            let RequestPayload::Approval { options, .. } = payload else {
                panic!("not an approval: {payload:?}")
            };
            for option in options {
                if !offered.contains(option) {
                    offered.push(option.clone());
                }
            }
        }
        let worded: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../codeg-protocol/tests/fixtures/approval-options.json"
        )))
        .unwrap();
        assert_eq!(json!(offered), worded["claude_code"]["options"]);
    }

    #[tokio::test]
    async fn deny_carries_the_users_words_and_deny_and_stop_interrupts() {
        let rig = rig();
        let ask = |id: &str| {
            control_request(
                id,
                json!({
                    "subtype": "can_use_tool",
                    "tool_name": "Bash",
                    "input": { "command": "rm -rf build" },
                    "tool_use_id": format!("toolu_{id}"),
                }),
            )
        };
        rig.ask(ask("r1")).await;
        rig.respond(
            "r1",
            RequestAnswer::Option {
                option_id: DENY.to_string(),
                feedback: Some("Use cargo clean instead.".to_string()),
            },
        )
        .unwrap();
        assert_eq!(
            rig.answer_to("r1").await,
            json!({
                "behavior": "deny",
                "message": "Use cargo clean instead.",
                "toolUseID": "toolu_r1",
            })
        );

        rig.ask(ask("r2")).await;
        rig.respond("r2", pick(DENY_AND_STOP)).unwrap();
        assert_eq!(
            rig.answer_to("r2").await,
            json!({
                "behavior": "deny",
                "message": DENIED,
                "interrupt": true,
                "toolUseID": "toolu_r2",
            })
        );

        // A decline is a deny that lets Claude go on.
        rig.ask(ask("r3")).await;
        rig.respond("r3", RequestAnswer::Decline { feedback: None })
            .unwrap();
        assert_eq!(rig.answer_to("r3").await["interrupt"], Value::Null);
        rig.transport.close().await;
    }

    /// What `AgentDriver::refuse_once` sends when nobody answered in time.
    #[tokio::test]
    async fn a_refusal_with_a_note_never_stops_the_turn() {
        let rig = rig();
        let run = json!({
            "subtype": "can_use_tool",
            "tool_name": "Bash",
            "input": { "command": "rm -rf build" },
            "tool_use_id": "toolu_r1",
        });
        for (id, tool_use_id, asked) in [
            ("r1", "toolu_r1", control_request("r1", run)),
            ("r2", "toolu_r2", exit_plan("r2", json!([]))),
            ("r3", "toolu_r3", ask_user("r3", "toolu_r3")),
        ] {
            rig.ask(asked).await;
            let feedback = Some("Nobody was there.".to_string());
            rig.respond(id, RequestAnswer::Decline { feedback }).unwrap();
            assert_eq!(
                rig.answer_to(id).await,
                json!({
                    "behavior": "deny",
                    "message": "Nobody was there.",
                    "toolUseID": tool_use_id,
                })
            );
        }
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn an_option_not_offered_is_refused_and_the_request_stays_open() {
        let rig = rig();
        rig.ask(control_request(
            "r1",
            json!({
                "subtype": "can_use_tool",
                "tool_name": "Write",
                "input": { "file_path": "/w/a.txt", "content": "x" },
                "tool_use_id": "toolu_1",
            }),
        ))
        .await;
        // No suggestions: no always-allow.
        let error = rig.respond("r1", pick(ALLOW_ALWAYS)).unwrap_err();
        assert!(matches!(error, DriverError::Failed(_)), "{error:?}");
        let error = rig
            .respond(
                "r1",
                RequestAnswer::Form {
                    values: Default::default(),
                },
            )
            .unwrap_err();
        assert!(matches!(error, DriverError::Failed(_)), "{error:?}");
        settle().await;
        assert!(rig.answers("r1").is_empty(), "nothing was written");
        assert_eq!(rig.requests.open_requests(), [RequestId::new("r1")]);

        rig.respond("r1", pick(ALLOW)).unwrap();
        assert_eq!(rig.answer_to("r1").await["behavior"], "allow");
        // Answered: a second answer finds nothing.
        assert!(matches!(
            rig.respond("r1", pick(ALLOW)),
            Err(DriverError::UnknownRequest(_))
        ));
        assert!(matches!(
            rig.respond("nope", pick(ALLOW)),
            Err(DriverError::UnknownRequest(_))
        ));
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn suppressed_always_allow_and_decline_first() {
        let rig = rig();
        let opened = rig
            .ask(control_request(
                "r1",
                json!({
                    "subtype": "can_use_tool",
                    "tool_name": "Bash",
                    "title": "Claude wants to run \u{1b}[1mrm\u{1b}[0m",
                    "input": { "command": "rm x" },
                    "permission_suggestions": [
                        { "type": "addRules", "rules": [{ "toolName": "Bash" }],
                          "behavior": "allow", "destination": "localSettings" }
                    ],
                    "suppress_always_allow_rule": true,
                    "default_to_no": true,
                    "tool_use_id": "toolu_1",
                }),
            ))
            .await;
        assert_eq!(option_ids(&opened), [DENY, DENY_AND_STOP, ALLOW]);
        let RequestPayload::Approval { title, .. } = &opened.payload else {
            unreachable!()
        };
        assert_eq!(title, "Claude wants to run rm");
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn a_non_blocking_prompt_outlives_its_turn() {
        let rig = rig();
        let opened = rig
            .ask(control_request(
                "r1",
                json!({
                    "subtype": "can_use_tool",
                    "tool_name": "Bash",
                    "input": { "command": "make" },
                    "non_blocking": true,
                    "tool_use_id": "toolu_1",
                }),
            ))
            .await;
        assert!(opened.outlives_turn);
        assert_eq!(opened.turn_id, Some(TurnId::new("turn-1")));
        rig.turns.end();
        settle().await;
        assert!(rig.answers("r1").is_empty(), "the CLI isn't waiting on it");
        assert!(rig.host.log().withdrawn.is_empty());
        rig.respond("r1", pick(ALLOW)).unwrap();
        assert_eq!(rig.answer_to("r1").await["behavior"], "allow");
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn a_background_agent_s_prompt_outlives_the_open_turn() {
        for (agent, outlives) in [(BACKGROUND_AGENT, true), ("agent-fg", false)] {
            let rig = rig();
            let opened = rig
                .ask(control_request(
                    "r1",
                    json!({
                        "subtype": "can_use_tool",
                        "tool_name": "Bash",
                        "input": { "command": "make" },
                        "agent_id": agent,
                        "tool_use_id": "toolu_1",
                    }),
                ))
                .await;
            assert_eq!(opened.outlives_turn, outlives);
            rig.turns.end();
            settle().await;
            // The foreground agent's went with its turn, denied.
            assert_eq!(rig.answers("r1").is_empty(), outlives);
            rig.transport.close().await;
        }
    }

    /// A form names nobody: one asked for while something runs in the
    /// background may be its, and stays.
    #[tokio::test]
    async fn a_form_stays_after_the_turn_while_something_runs_in_the_background() {
        for background in [true, false] {
            let rig = rig();
            rig.turns.background.store(background, Ordering::SeqCst);
            let opened = rig
                .ask(control_request(
                    "r1",
                    json!({
                        "subtype": "elicitation",
                        "mcp_server_name": "db",
                        "message": "Which database?",
                        "requested_schema": {
                            "type": "object",
                            "properties": { "name": { "type": "string" } },
                        },
                    }),
                ))
                .await;
            assert_eq!(opened.outlives_turn, background);
            rig.turns.end();
            settle().await;
            assert_eq!(rig.answers("r1").is_empty(), background);
            rig.transport.close().await;
        }
    }

    #[tokio::test]
    async fn a_request_whose_turn_ends_unanswered_is_denied() {
        let rig = rig();
        rig.ask(control_request(
            "r1",
            json!({
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "input": { "command": "make" },
                "tool_use_id": "toolu_1",
            }),
        ))
        .await;
        // The same turn again is no change.
        rig.turns.start("turn-1");
        settle().await;
        assert!(rig.answers("r1").is_empty(), "the turn still runs");

        rig.turns.start("turn-2");
        assert_eq!(
            rig.answer_to("r1").await,
            json!({
                "behavior": "deny",
                "message": TURN_ENDED,
                "interrupt": true,
                "toolUseID": "toolu_1",
            })
        );
        assert_eq!(
            rig.host.log().withdrawn,
            [(RequestId::new("r1"), CancelCause::TurnEnded)]
        );
        assert!(matches!(
            rig.respond("r1", pick(ALLOW)),
            Err(DriverError::UnknownRequest(_))
        ));
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn the_clis_cancel_withdraws_the_request() {
        let rig = rig();
        rig.ask(control_request(
            "r1",
            json!({
                "subtype": "can_use_tool",
                "tool_name": "Read",
                "input": { "file_path": "/etc/hosts" },
                "tool_use_id": "toolu_1",
            }),
        ))
        .await;
        rig.peer
            .send(json!({ "type": "control_cancel_request", "request_id": "r1" }));
        settle().await;
        assert_eq!(
            rig.host.log().withdrawn,
            [(RequestId::new("r1"), CancelCause::AgentWithdrew)]
        );
        assert!(matches!(
            rig.respond("r1", pick(ALLOW)),
            Err(DriverError::UnknownRequest(_))
        ));
        assert!(rig.answers("r1").is_empty());
        rig.transport.close().await;
    }

    fn exit_plan(id: &str, suggestions: Value) -> Value {
        control_request(
            id,
            json!({
                "subtype": "can_use_tool",
                "tool_name": "ExitPlanMode",
                "input": { "plan": "1. Add the flag\n2. Test it", "planFilePath": "/c/plans/p.md" },
                "permission_suggestions": suggestions,
                "tool_use_id": format!("toolu_{id}"),
            }),
        )
    }

    #[tokio::test]
    async fn a_plan_approval_continues_in_the_chosen_mode() {
        let rig = rig();
        let opened = rig.ask(exit_plan("r1", json!([]))).await;
        let RequestPayload::Approval {
            subject,
            detail,
            options,
            ..
        } = &opened.payload
        else {
            unreachable!()
        };
        assert_eq!(*subject, ApprovalSubject::Plan);
        assert_eq!(detail.as_deref(), Some("1. Add the flag\n2. Test it"));
        let ids: Vec<&str> = options.iter().map(|o| o.option_id.as_str()).collect();
        assert_eq!(ids, ["plan-acceptEdits", "plan-default", KEEP_PLANNING]);
        let modes: Vec<Option<&str>> = options.iter().map(|o| o.target_mode.as_deref()).collect();
        assert_eq!(modes, [Some("acceptEdits"), Some("default"), None]);

        rig.respond("r1", pick("plan-acceptEdits")).unwrap();
        assert_eq!(
            rig.answer_to("r1").await,
            json!({
                "behavior": "allow",
                "updatedInput": {
                    "plan": "1. Add the flag\n2. Test it",
                    "planFilePath": "/c/plans/p.md",
                },
                "updatedPermissions": [
                    { "type": "setMode", "mode": "acceptEdits", "destination": "session" }
                ],
                "toolUseID": "toolu_r1",
            })
        );

        // Keep planning with a note: Claude revises the plan.
        rig.ask(exit_plan("r2", json!([]))).await;
        rig.respond(
            "r2",
            RequestAnswer::Option {
                option_id: KEEP_PLANNING.to_string(),
                feedback: Some("Also update the docs.".to_string()),
            },
        )
        .unwrap();
        assert_eq!(
            rig.answer_to("r2").await,
            json!({
                "behavior": "deny",
                "message": "Also update the docs.",
                "toolUseID": "toolu_r2",
            })
        );
        // Without one, the turn stops for the user.
        rig.ask(exit_plan("r3", json!([]))).await;
        rig.respond("r3", pick(KEEP_PLANNING)).unwrap();
        assert_eq!(rig.answer_to("r3").await["interrupt"], true);
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn a_plan_approval_offers_the_clis_suggested_mode_first() {
        let rig = rig();
        let opened = rig
            .ask(exit_plan(
                "r1",
                json!([{ "type": "setMode", "mode": "auto", "destination": "session" }]),
            ))
            .await;
        assert_eq!(
            option_ids(&opened),
            ["plan-auto", "plan-acceptEdits", "plan-default", KEEP_PLANNING]
        );
        rig.transport.close().await;
    }

    fn ask_user(id: &str, tool_use_id: &str) -> Value {
        control_request(
            id,
            json!({
                "subtype": "can_use_tool",
                "tool_name": "AskUserQuestion",
                "input": { "questions": [
                    { "question": "Which cache?", "header": "Cache", "multiSelect": false,
                      "options": [
                          { "label": "Redis", "description": "In memory" },
                          { "label": "None" },
                      ] },
                    { "question": "Which targets?", "header": "Targets", "multiSelect": true,
                      "options": [{ "label": "macOS" }, { "label": "Linux" }] },
                ]},
                "tool_use_id": tool_use_id,
            }),
        )
    }

    #[tokio::test]
    async fn ask_user_question_is_a_question_set_answered_in_the_input() {
        let rig = rig();
        let opened = rig.ask(ask_user("r1", "toolu_q")).await;
        let RequestPayload::Question { questions } = &opened.payload else {
            panic!("{:?}", opened.payload)
        };
        assert_eq!(questions.len(), 2);
        assert_eq!(questions[0].id, "q0");
        assert_eq!(questions[0].header, "Cache");
        assert!(!questions[0].multi_select && questions[1].multi_select);
        assert_eq!(questions[0].options[0].description, "In memory");
        assert!(questions[0].allow_other);
        assert_eq!(
            opened.item_id,
            Some(ItemId::new(format!("s0:claude:{SESSION}:t:toolu_q")))
        );

        rig.respond(
            "r1",
            RequestAnswer::Answers {
                answers: vec![
                    QuestionReply {
                        question_id: "q0".to_string(),
                        labels: vec!["Redis".to_string()],
                    },
                    QuestionReply {
                        question_id: "q1".to_string(),
                        labels: vec!["macOS".to_string(), "Linux, if cheap".to_string()],
                    },
                ],
            },
        )
        .unwrap();
        let answer = rig.answer_to("r1").await;
        assert_eq!(answer["behavior"], "allow");
        assert_eq!(
            answer["updatedInput"]["answers"],
            json!({
                "Which cache?": "Redis",
                "Which targets?": "macOS, \"Linux, if cheap\"",
            })
        );
        assert_eq!(
            answer["updatedInput"]["questions"][0]["question"],
            "Which cache?"
        );

        // Skipped: answered with no answers.
        rig.ask(ask_user("r2", "toolu_q2")).await;
        rig.respond("r2", RequestAnswer::Decline { feedback: None })
            .unwrap();
        let skipped = rig.answer_to("r2").await;
        assert_eq!(skipped["behavior"], "allow");
        assert_eq!(skipped["updatedInput"]["answers"], json!({}));
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn the_clis_own_question_concerns_no_tool_call() {
        let rig = rig();
        let opened = rig.ask(ask_user("r1", "confirm_0b6d")).await;
        assert_eq!(opened.item_id, None);
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn an_ask_without_questions_is_refused_at_once() {
        let rig = rig();
        rig.peer.send(control_request(
            "r1",
            json!({
                "subtype": "can_use_tool",
                "tool_name": "AskUserQuestion",
                "input": { "questions": [] },
                "tool_use_id": "toolu_1",
            }),
        ));
        assert_eq!(rig.answer_to("r1").await["behavior"], "deny");
        assert!(rig.host.log().opened.is_empty());
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn a_form_elicitation_is_a_form() {
        let rig = rig();
        let opened = rig
            .ask(control_request(
                "e1",
                json!({
                    "subtype": "elicitation",
                    "mcp_server_name": "deploy",
                    "message": "Where to?",
                    "mode": "form",
                    "requested_schema": {
                        "type": "object",
                        "properties": {
                            "region": { "type": "string", "title": "Region",
                                        "enum": ["eu", "us"], "enumNames": ["Europe", "US"] },
                            "replicas": {
                                "type": "integer", "minimum": 1, "maximum": 9, "default": 2,
                            },
                            "confirm": { "type": "boolean" },
                            "note": { "type": "string", "maxLength": 80 },
                            "zones": { "type": "array", "items": { "anyOf": [
                                { "const": "a", "title": "Zone A" }, { "const": "b" } ] } },
                        },
                        "required": ["region"],
                    },
                    "property_order": ["replicas", "region"],
                }),
            ))
            .await;
        let RequestPayload::Form {
            server,
            message,
            fields,
        } = &opened.payload
        else {
            panic!("{:?}", opened.payload)
        };
        assert_eq!(server.as_deref(), Some("deploy"));
        assert_eq!(message, "Where to?");
        let keys: Vec<&str> = fields.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(keys, ["replicas", "region", "confirm", "note", "zones"]);
        assert!(fields[1].required && !fields[0].required);
        assert_eq!(
            fields[1].kind,
            FormFieldKind::Choice {
                choices: vec![
                    FormChoice {
                        value: "eu".to_string(),
                        title: Some("Europe".to_string())
                    },
                    FormChoice {
                        value: "us".to_string(),
                        title: Some("US".to_string())
                    },
                ],
                default: None,
            }
        );
        assert!(matches!(
            &fields[0].kind,
            FormFieldKind::Number { integer: true, default: Some(n), .. } if n.as_u64() == Some(2)
        ));
        assert!(matches!(fields[2].kind, FormFieldKind::Boolean { default: None }));
        assert!(matches!(
            fields[3].kind,
            FormFieldKind::Text {
                max_length: Some(80),
                ..
            }
        ));
        assert!(
            matches!(&fields[4].kind, FormFieldKind::Choices { choices, .. } if choices.len() == 2)
        );

        let values = [("region".to_string(), json!("eu")), ("replicas".to_string(), json!(3))]
            .into_iter()
            .collect();
        rig.respond("e1", RequestAnswer::Form { values }).unwrap();
        assert_eq!(
            rig.answer_to("e1").await,
            json!({ "action": "accept", "content": { "region": "eu", "replicas": 3 } })
        );
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn a_url_elicitation_is_a_link_and_can_be_declined() {
        let rig = rig();
        let ask = |id: &str| {
            control_request(
                id,
                json!({
                    "subtype": "elicitation",
                    "mcp_server_name": "github",
                    "message": "Sign in to GitHub",
                    "mode": "url",
                    "url": "https://example.invalid/login",
                    "elicitation_id": "el-1",
                }),
            )
        };
        let opened = rig.ask(ask("e1")).await;
        assert_eq!(
            opened.payload,
            RequestPayload::Url {
                server: Some("github".to_string()),
                message: "Sign in to GitHub".to_string(),
                url: "https://example.invalid/login".to_string(),
            }
        );
        rig.respond("e1", RequestAnswer::Accept).unwrap();
        assert_eq!(rig.answer_to("e1").await, json!({ "action": "accept" }));

        rig.ask(ask("e2")).await;
        rig.respond("e2", RequestAnswer::Decline { feedback: None })
            .unwrap();
        assert_eq!(rig.answer_to("e2").await, json!({ "action": "decline" }));
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn an_elicitation_whose_turn_ends_is_cancelled() {
        let rig = rig();
        rig.ask(control_request(
            "e1",
            json!({ "subtype": "elicitation", "mcp_server_name": "s", "message": "?" }),
        ))
        .await;
        rig.turns.end();
        assert_eq!(rig.answer_to("e1").await, json!({ "action": "cancel" }));
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn a_closed_session_ends_its_requests_too() {
        let rig = rig();
        rig.ask(control_request(
            "r1",
            json!({
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "input": { "command": "make" },
                "tool_use_id": "toolu_1",
            }),
        ))
        .await;
        settle().await;
        assert!(rig.answers("r1").is_empty(), "the turn still runs");

        // The turn is still the request's; only the sender is gone.
        rig.turns.close();
        assert_eq!(rig.turns.current_turn(), Some(TurnId::new("turn-1")));
        assert_eq!(
            rig.answer_to("r1").await,
            json!({
                "behavior": "deny",
                "message": TURN_ENDED,
                "interrupt": true,
                "toolUseID": "toolu_1",
            })
        );
        assert_eq!(
            rig.host.log().withdrawn,
            [(RequestId::new("r1"), CancelCause::TurnEnded)]
        );
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn hooks_and_sdk_mcp_messages_keep_the_error_default() {
        let rig = rig();
        for (id, subtype) in [("h1", "hook_callback"), ("m1", "mcp_message")] {
            rig.peer
                .send(control_request(id, json!({ "subtype": subtype })));
            let frame = loop {
                if let Some(frame) = rig.answers(id).pop() {
                    break frame;
                }
                tokio::task::yield_now().await;
            };
            assert_eq!(frame["response"]["subtype"], "error");
            assert_eq!(
                frame["response"]["error"],
                format!("Codeg does not handle `{subtype}` requests")
            );
        }
        assert!(rig.host.log().opened.is_empty());
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn a_declined_request_leaves_a_notice() {
        let rig = rig();
        for id in ["n1", "n2"] {
            rig.peer
                .send(control_request(id, json!({ "subtype": "draw_hologram" })));
            while rig.answers(id).is_empty() {
                tokio::task::yield_now().await;
            }
        }
        let told: Vec<Item> = rig
            .host
            .log()
            .events
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => Some(item),
                _ => None,
            })
            .collect();
        assert_eq!(told.len(), 1, "{told:#?}");
        assert_eq!(told[0].turn_id, Some(TurnId::new("turn-1")));
        assert!(
            matches!(&told[0].body, ItemBody::Notice { code, params, .. }
                if *code == Some(NoticeCode::RequestDeclined) && params["name"] == "draw_hologram"),
            "{:?}",
            told[0].body
        );
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn a_stale_open_is_denied_at_once() {
        let rig = rig();
        rig.host.set_fence(Fence(2));
        rig.peer.send(control_request(
            "r1",
            json!({
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "input": {},
                "tool_use_id": "toolu_1",
            }),
        ));
        assert_eq!(rig.answer_to("r1").await["behavior"], "deny");
        assert!(rig.requests.open_requests().is_empty());
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn unbound_requests_carry_no_item() {
        let host = FakeHost::new(FENCE);
        let unknown = Arc::new(Unknowns::new("claude_code"));
        let requests = Requests::with_turns(FENCE, host.context(), Turns::running("t"), unknown);
        assert_eq!(requests.item_id("toolu_1"), None);
        requests.bind("s1", "sess", None);
        assert_eq!(
            requests.item_id("toolu_1"),
            Some(ItemId::new("s1:claude:sess:t:toolu_1"))
        );
        assert_eq!(requests.plan_modes(), PlanModes::default());
        // A request answered on a channel that no longer runs is reported.
        let (outbox, _pipe) = Outbox::new();
        let channel = ControlChannel::new(outbox, Arc::new(NoHandler));
        channel.on_exit(&ProcessExit {
            code: Some(1),
            by_close: false,
        });
        lock(&requests.pending).insert(
            "r1".to_string(),
            Pending {
                tool_use_id: "toolu_1".to_string(),
                input: json!({}),
                kind: PendingKind::Url,
            },
        );
        assert!(matches!(
            requests.respond(&channel, &RequestId::new("r1"), &RequestAnswer::Accept),
            Err(DriverError::Failed(_))
        ));
    }
}
