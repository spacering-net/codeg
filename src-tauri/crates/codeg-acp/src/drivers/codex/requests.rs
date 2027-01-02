//! codex driver: `requests` (task D3).
//!
//! The app-server's server requests as contract [`Request`]s, and the answers
//! back as the exact response the request expects (DESIGN §2.4, §7, §16.1,
//! §16.9):
//!
//! - `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`
//!   and `item/permissions/requestApproval` are approvals whose options are
//!   Codex's own decisions, under the TUI's wording. "Approve for session" is
//!   kept whenever Codex offers it; nothing is added and nothing is mapped to a
//!   cross-agent permission level (§7).
//! - `mcpServer/elicitation/request` is a form (`mode: form`), a link
//!   (`mode: url`), or, for Codex's MCP tool-call approval envelope (a form
//!   with no fields), an approval.
//! - `item/tool/requestUserInput` and an `async` agent message's `questions`
//!   (which D2 hands over) are questions.
//! - A finished plan is an approval too, as in Codex's own client ("Implement
//!   this plan?", [`open_plan_review`]): no server request, its answer is the
//!   user's next message.
//!
//! **Identity.** A request is its JSON-RPC id plus `approvalId` where Codex
//! sends one (one command can ask twice: the second ask is the sandbox retry,
//! §16.9), prefixed with the app-server generation so two processes' ids
//! never meet ([`request_id`]). Never the tool item it concerns.
//!
//! **Answers.** [`answer`] builds the result the request expects from the
//! broker's winning answer; an answer the request didn't offer (an option,
//! a choice not listed, a form value of the wrong type) is refused
//! ([`invalid_input`]) and nothing is sent. [`refusal`] is what goes back when
//! the request is dropped unanswered (its session closes, its turn ends): the
//! request's own negative decision, or a JSON-RPC error when it offers none
//! ([`Refusal`]). The driver writes a result with
//! `CodexTransport::respond(pending.rpc_id(), &value)`, which frames it as
//! `{"id", "result"}`.
//!
//! **Permissions** are shown entry by entry (`fileSystem.entries` with their
//! access mode, the legacy read/write lists, network). A grant whose entries
//! can't all be shown faithfully is never offered: the request is declined.
//!
//! **Full Access** sends the granular policy (`options::full_access_policy`),
//! so MCP elicitations, and with them codeg-mcp's questions, still reach the
//! client: under `never` Codex declines them itself (live check #1,
//! `notes/live/codex.md`). Under it Codex also asks before every MCP tool
//! call, which Full Access has nobody asked about: the driver says yes itself
//! ([`tool_call_allowance`]). Before a command it finds dangerous, a
//! forced `rm` above all, it asks too, where `never` would refuse it: that is
//! the user's to answer, unless they have Codeg do it
//! ([`command_allowance`], [`safety_checks`](crate::drivers::safety_checks)).

use std::collections::{BTreeMap, BTreeSet};

use codeg_history::item_ids::codex::{history_id, HistoryRef};
use codeg_protocol::acp::question::{QuestionOption, QuestionSpec, MAX_HEADER_CHARS};
use codeg_protocol::agent::{
    ApprovalOption, ApprovalSubject, Failure, FailureClass, FormChoice, FormField, FormFieldKind,
    IntentAction, IntentScope, ItemId, OptionIntent, QuestionReply, Request, RequestAnswer,
    RequestId, RequestPayload, ResponseRoute, TurnId,
};
use serde::Serialize;
use serde_json::{json, Map, Number, Value};

use super::types::{
    AgentMessageDelivery, AgentMessageItem, AsyncUserInputQuestion, CommandAction,
    CommandExecutionApprovalDecision, CommandExecutionRequestApprovalParams,
    CommandExecutionRequestApprovalResponse, FileChangeApprovalDecision,
    FileChangeRequestApprovalParams, FileChangeRequestApprovalResponse, McpElicitation,
    McpServerElicitationAction, McpServerElicitationRequestParams,
    McpServerElicitationRequestResponse, PermissionGrantScope, PermissionsRequestApprovalParams,
    PermissionsRequestApprovalResponse, RequestId as RpcId, RpcError, ServerRequest,
    ToolRequestUserInputAnswer, ToolRequestUserInputParams, ToolRequestUserInputResponse,
};
use crate::acp::question::synthesize_header;
use crate::driver::DriverError;

/// The four server requests and the elicitation, by method.
pub const COMMAND_APPROVAL: &str = "item/commandExecution/requestApproval";
pub const FILE_CHANGE_APPROVAL: &str = "item/fileChange/requestApproval";
pub const PERMISSIONS_APPROVAL: &str = "item/permissions/requestApproval";
pub const MCP_ELICITATION: &str = "mcpServer/elicitation/request";
pub const USER_INPUT: &str = "item/tool/requestUserInput";

/// The tool Codex's asynchronous questions come from, and the tag its own
/// client wraps the answers in (Codex 0.179.0 `AsyncQuestionReply`).
const ASYNC_QUESTION_TOOL: &str = "request_user_input_async";
const ASYNC_REPLY_TAG: &str = "send_user_message_question_reply";

/// The options of a plan review, and the message that approves the plan
/// (codex-acp's words, which history knows).
const IMPLEMENT_PLAN: &str = "implement_plan";
const REVISE_PLAN: &str = "revise_plan";
const PLAN_APPROVED: &str = "Implement the approved plan.";

/// `_meta` keys of Codex's MCP tool-call approval envelope.
const APPROVAL_KIND_KEY: &str = "codex_approval_kind";
const APPROVAL_KIND_MCP_TOOL_CALL: &str = "mcp_tool_call";
const PERSIST_KEY: &str = "persist";
const TOOL_NAME_KEY: &str = "tool_name";
const TOOL_TITLE_KEY: &str = "tool_title";
/// The option that lets the call or the command run this once.
const ALLOW_ONCE: &str = "accept";

/// An answer the request can't take, or anything else the caller asked that
/// can't be done as asked: nothing was sent.
pub fn invalid_input(message: impl Into<String>) -> DriverError {
    DriverError::failed(Failure::new(FailureClass::Request, message))
}

/// What the driver knows about a request as it arrives.
#[derive(Debug, Clone)]
pub struct RequestCx<'a> {
    /// The server request's JSON-RPC id; `None` for an asynchronous question
    /// (an agent message, not a request).
    pub rpc_id: Option<&'a RpcId>,
    /// The app-server generation the request came from (`Generation::id`):
    /// server request ids restart at 0 in every process.
    pub generation: u64,
    /// The transcript segment live item ids are keyed under.
    pub segment: &'a str,
    /// The thread that asked: the conversation's, or a child thread's own id
    /// for a sub-agent's request (its items are keyed under it too,
    /// `item_ids::codex`).
    pub thread_id: &'a str,
    /// The contract turn the request belongs to, when one is running.
    pub turn_id: Option<TurnId>,
}

/// An opened request: the card to hand the broker, and what the driver keeps
/// to answer it.
#[derive(Debug, Clone, PartialEq)]
pub struct Opened {
    pub request: Request,
    pub pending: Pending,
}

/// What a request needs to be answered.
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    id: RequestId,
    rpc_id: Option<RpcId>,
    kind: PendingKind,
}

#[derive(Debug, Clone, PartialEq)]
enum PendingKind {
    Command {
        /// Each offered option and the exact decision behind it.
        options: Vec<(String, CommandExecutionApprovalDecision)>,
        /// What a decline sends: `decline`, else `cancel`; `None` when the
        /// request offers neither.
        decline: Option<CommandExecutionApprovalDecision>,
    },
    FileChange,
    Permissions {
        /// What a grant gives: the requested permissions, nulls left out.
        granted: Value,
    },
    /// An elicitation with nothing to fill in: each option and its whole
    /// response.
    McpToolApproval {
        options: Vec<(String, Value)>,
        /// Codex asks whether a tool may run, not a server something of its
        /// own.
        tool_call: bool,
    },
    Form { fields: Vec<FormField> },
    Url,
    UserInput { questions: Vec<Asked> },
    /// An asynchronous question: answered by a message.
    AsyncQuestions {
        item_id: String,
        questions: Vec<Asked>,
    },
    /// A plan review: answered by a message.
    PlanReview,
}

/// A question as asked, to check the replies against.
#[derive(Debug, Clone, PartialEq)]
struct Asked {
    id: String,
    text: String,
    /// Its position on the wire (an asynchronous question's
    /// `questionItemId`).
    index: usize,
    options: Vec<String>,
    allow_other: bool,
    multi_select: bool,
}

impl Asked {
    fn from_spec(spec: &QuestionSpec, index: usize) -> Self {
        Self {
            id: spec.id.clone(),
            text: spec.question.clone(),
            index,
            options: spec.options.iter().map(|o| o.label.clone()).collect(),
            allow_other: spec.allow_other || spec.options.is_empty(),
            multi_select: spec.multi_select,
        }
    }
}

/// What goes back for a request nobody answered.
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    /// Respond with this result: the request's own negative decision.
    Respond(Value),
    /// The request offers no negative decision: answer with this JSON-RPC
    /// error (`CodexTransport::respond_error`).
    Error(RpcError),
    /// Nothing to send (an asynchronous question, a plan review).
    Nothing,
}

impl Pending {
    /// The contract id the request was opened under.
    pub fn request_id(&self) -> &RequestId {
        &self.id
    }

    /// The JSON-RPC id to answer; `None` for an asynchronous question and a
    /// plan review, whose answer is a user message ([`Self::is_message`]).
    pub fn rpc_id(&self) -> Option<&RpcId> {
        self.rpc_id.as_ref()
    }

    /// The answer is a user message, not a JSON-RPC response: [`answer`]
    /// gives its text as a JSON string (`Null`: nothing to send).
    pub fn is_message(&self) -> bool {
        matches!(
            self.kind,
            PendingKind::AsyncQuestions { .. } | PendingKind::PlanReview
        )
    }

    pub fn is_plan_review(&self) -> bool {
        self.kind == PendingKind::PlanReview
    }

    /// Whether `answer` has Codex carry out the plan: it stops planning.
    pub fn implements_plan(&self, answer: &RequestAnswer) -> bool {
        self.is_plan_review()
            && matches!(
                answer,
                RequestAnswer::Option { option_id, .. } if option_id == IMPLEMENT_PLAN
            )
    }
}

/// A server request's contract id: `codex:<generation>:<JSON-RPC id>`, then
/// `:<approvalId>` when Codex sent one.
pub fn request_id(generation: u64, rpc_id: &RpcId, approval_id: Option<&str>) -> RequestId {
    match approval_id {
        Some(approval) => RequestId::new(format!("codex:{generation}:{rpc_id}:{approval}")),
        None => RequestId::new(format!("codex:{generation}:{rpc_id}")),
    }
}

/// Open the server request `method` / `params`. `None` when it isn't one
/// Codeg shows (an unknown method, an MCP form with a field Codeg can't
/// render, a link that isn't a web page, a permission grant Codeg can't show
/// faithfully, a command approval that offers nothing Codeg can show): the
/// driver answers it with [`refusal_for`].
pub fn open(cx: &RequestCx<'_>, method: &str, params: &Value) -> Option<Opened> {
    let rpc_id = cx.rpc_id?;
    match ServerRequest::from_parts(method, params.clone()) {
        ServerRequest::CommandExecutionApproval(params) => command(cx, rpc_id, &params),
        ServerRequest::FileChangeApproval(params) => Some(file_change(cx, rpc_id, &params)),
        ServerRequest::PermissionsApproval(params) => permissions(cx, rpc_id, &params),
        ServerRequest::McpServerElicitation(params) => elicitation(cx, rpc_id, &params),
        ServerRequest::ToolRequestUserInput(params) => user_input(cx, rpc_id, &params),
        ServerRequest::Unknown { .. } => None,
    }
}

/// Open an `async` agent message's questions (0.177+): a question card that
/// outlives the turn, answered by a user message in the form Codex's own
/// client sends. `item_id` is the message's contract id (D2 numbers
/// messages). `None` for a message that asks nothing.
pub fn open_async_questions(
    cx: &RequestCx<'_>,
    item_id: ItemId,
    item: &AgentMessageItem,
) -> Option<Opened> {
    if item.delivery != Some(AgentMessageDelivery::Async) {
        return None;
    }
    let asked: Vec<&AsyncUserInputQuestion> = item
        .questions
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|question| !question.title.trim().is_empty())
        .collect();
    if asked.is_empty() {
        return None;
    }
    let questions: Vec<QuestionSpec> = asked
        .iter()
        .enumerate()
        .map(|(index, question)| QuestionSpec {
            id: format!("q{index}"),
            question: question.title.clone(),
            header: synthesize_header(&question.title),
            multi_select: false,
            options: question
                .options
                .as_deref()
                .unwrap_or_default()
                .iter()
                .map(|label| QuestionOption {
                    label: label.clone(),
                    description: String::new(),
                })
                .collect(),
            is_secret: false,
            allow_other: true,
        })
        .collect();
    let pending_questions = questions
        .iter()
        .enumerate()
        .map(|(index, spec)| Asked::from_spec(spec, index))
        .collect();
    // The card's id too: Codex may use the call's again in another turn, for a
    // question an answer to this one must not reach.
    let id = RequestId::new(format!("codex:async:{item_id}:{}", item.id));
    Some(Opened {
        request: Request {
            request_id: id.clone(),
            turn_id: cx.turn_id.clone(),
            item_id: Some(item_id),
            response_route: ResponseRoute::Message,
            outlives_turn: true,
            payload: RequestPayload::Question { questions },
        },
        pending: Pending {
            id,
            rpc_id: None,
            kind: PendingKind::AsyncQuestions {
                item_id: item.id.clone(),
                questions: pending_questions,
            },
        },
    })
}

/// Ask whether to carry out the finished plan `plan`, the item `item_id`
/// (its native id `native_id`). It outlives the plan's turn.
pub fn open_plan_review(
    cx: &RequestCx<'_>,
    item_id: ItemId,
    native_id: &str,
    plan: &str,
) -> Opened {
    let option = |id: &str, label: &str, action| ApprovalOption {
        option_id: id.to_owned(),
        label: label.to_owned(),
        description: None,
        intent: Some(OptionIntent {
            action,
            scope: IntentScope::Once,
        }),
        target_mode: None,
        subject: None,
    };
    let id = RequestId::new(format!("codex:plan:{}:{native_id}", cx.thread_id));
    Opened {
        request: Request {
            request_id: id.clone(),
            turn_id: cx.turn_id.clone(),
            item_id: Some(item_id),
            response_route: ResponseRoute::Live,
            outlives_turn: true,
            payload: RequestPayload::Approval {
                subject: ApprovalSubject::Plan,
                title: "Implement this plan?".to_owned(),
                detail: Some(plan.to_owned()),
                path: None,
                entries: Vec::new(),
                options: vec![
                    option(
                        IMPLEMENT_PLAN,
                        "Yes, implement this plan",
                        IntentAction::Allow,
                    ),
                    option(
                        REVISE_PLAN,
                        "No, and tell Codex what to do differently",
                        IntentAction::Reject,
                    ),
                ],
            },
        },
        pending: Pending {
            id,
            rpc_id: None,
            kind: PendingKind::PlanReview,
        },
    }
}

/// The user's note on a plan, sent as their next message; `Null` without one.
fn plan_note(feedback: Option<&String>) -> Value {
    feedback
        .map(|note| note.trim())
        .filter(|note| !note.is_empty())
        .map_or(Value::Null, |note| Value::String(note.to_owned()))
}

/// The result `answer` sends. For an asynchronous question or a plan review
/// ([`Pending::is_message`]) it is the user message's text as a JSON string,
/// or `Null` when nothing was answered. An answer the request didn't offer is
/// [`invalid_input`]; so is a decline of a request that offers no negative
/// decision (the driver answers that one with [`refusal`]'s error when it
/// drops the request).
pub fn answer(pending: &Pending, answer: &RequestAnswer) -> Result<Value, DriverError> {
    match (&pending.kind, answer) {
        (PendingKind::PlanReview, RequestAnswer::Decline { feedback }) => {
            Ok(plan_note(feedback.as_ref()))
        }
        (
            PendingKind::PlanReview,
            RequestAnswer::Option {
                option_id,
                feedback,
            },
        ) => match option_id.as_str() {
            IMPLEMENT_PLAN => Ok(Value::String(PLAN_APPROVED.to_owned())),
            REVISE_PLAN => Ok(plan_note(feedback.as_ref())),
            other => Err(not_offered(other)),
        },
        (_, RequestAnswer::Decline { .. }) => match refusal(pending) {
            Refusal::Respond(value) => Ok(value),
            Refusal::Nothing => Ok(Value::Null),
            Refusal::Error(_) => Err(not_offered("decline")),
        },
        (PendingKind::Command { options, .. }, RequestAnswer::Option { option_id, .. }) => {
            let decision = chosen(options, option_id)?;
            to_value(&CommandExecutionRequestApprovalResponse {
                decision: decision.clone(),
            })
        }
        (PendingKind::FileChange, RequestAnswer::Option { option_id, .. }) => {
            let decision = match option_id.as_str() {
                "accept" => FileChangeApprovalDecision::Accept,
                "acceptForSession" => FileChangeApprovalDecision::AcceptForSession,
                "cancel" => FileChangeApprovalDecision::Cancel,
                other => return Err(not_offered(other)),
            };
            to_value(&FileChangeRequestApprovalResponse { decision })
        }
        (PendingKind::Permissions { granted }, RequestAnswer::Option { option_id, .. }) => {
            let (permissions, scope, strict) = match option_id.as_str() {
                "turn" => (granted.clone(), PermissionGrantScope::Turn, None),
                "turnStrictAutoReview" => (granted.clone(), PermissionGrantScope::Turn, Some(true)),
                "session" => (granted.clone(), PermissionGrantScope::Session, None),
                "decline" => return to_value(&declined_permissions()),
                other => return Err(not_offered(other)),
            };
            to_value(&PermissionsRequestApprovalResponse {
                permissions,
                scope,
                strict_auto_review: strict,
            })
        }
        (
            PendingKind::McpToolApproval { options, .. },
            RequestAnswer::Option { option_id, .. },
        ) => chosen(options, option_id).cloned(),
        (PendingKind::Form { fields }, RequestAnswer::Form { values }) => {
            check_form(fields, values)?;
            let content = values
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<Map<String, Value>>();
            elicitation_response(McpServerElicitationAction::Accept, Some(Value::Object(content)))
        }
        (PendingKind::Url, RequestAnswer::Accept) => {
            elicitation_response(McpServerElicitationAction::Accept, None)
        }
        (PendingKind::UserInput { questions }, RequestAnswer::Answers { answers }) => {
            let mut given = BTreeMap::new();
            for reply in answers {
                question_for(questions, reply)?;
                if !reply.labels.is_empty() {
                    given.insert(
                        reply.question_id.clone(),
                        ToolRequestUserInputAnswer {
                            answers: reply.labels.clone(),
                        },
                    );
                }
            }
            to_value(&ToolRequestUserInputResponse { answers: given })
        }
        (
            PendingKind::AsyncQuestions { item_id, questions },
            RequestAnswer::Answers { answers },
        ) => async_reply(item_id, questions, answers),
        (_, other) => Err(invalid_input(format!(
            "this request can't be answered with {}",
            answer_kind(other)
        ))),
    }
}

/// The answer that lets the MCP tool call `pending` asks about run, this once;
/// `None` for any other request.
pub fn tool_call_allowance(pending: &Pending) -> Option<&Value> {
    match &pending.kind {
        PendingKind::McpToolApproval {
            options,
            tool_call: true,
        } => chosen(options, ALLOW_ONCE).ok(),
        _ => None,
    }
}

/// The answer that lets the command `pending` asks about run, this once;
/// `None` for any other request.
pub fn command_allowance(pending: &Pending) -> Option<Value> {
    if !matches!(pending.kind, PendingKind::Command { .. }) {
        return None;
    }
    let once = RequestAnswer::Option {
        option_id: ALLOW_ONCE.to_owned(),
        feedback: None,
    };
    answer(pending, &once).ok()
}

/// What goes back for a request dropped unanswered (its session closed, its
/// turn ended, it was declined): the request's own negative decision, a
/// JSON-RPC error when it offers none, nothing for an asynchronous question.
pub fn refusal(pending: &Pending) -> Refusal {
    let value = match &pending.kind {
        PendingKind::Command { decline, .. } => match decline {
            Some(decision) => to_value(&CommandExecutionRequestApprovalResponse {
                decision: decision.clone(),
            }),
            None => return Refusal::Error(no_negative_decision()),
        },
        PendingKind::FileChange => to_value(&FileChangeRequestApprovalResponse {
            decision: FileChangeApprovalDecision::Decline,
        }),
        PendingKind::Permissions { .. } => to_value(&declined_permissions()),
        PendingKind::McpToolApproval { .. } | PendingKind::Form { .. } | PendingKind::Url => {
            elicitation_response(McpServerElicitationAction::Decline, None)
        }
        PendingKind::UserInput { .. } => to_value(&ToolRequestUserInputResponse {
            answers: BTreeMap::new(),
        }),
        PendingKind::AsyncQuestions { .. } | PendingKind::PlanReview => return Refusal::Nothing,
    };
    match value {
        Ok(value) => Refusal::Respond(value),
        Err(error) => Refusal::Error(RpcError::new(RpcError::INTERNAL_ERROR, error.to_string())),
    }
}

/// What refuses the request this once and lets the turn go on. A command's
/// `decline` works though the request may not list it (0.180.0), and the
/// `cancel` it lists instead ends the turn.
pub fn refusal_once(pending: &Pending) -> Refusal {
    match pending.kind {
        PendingKind::Command { .. } => Refusal::Respond(json!({ "decision": "decline" })),
        _ => refusal(pending),
    }
}

/// The refusal for a request that was never opened (a method Codeg doesn't
/// show, a grant it can't show faithfully, one for a released thread),
/// judged from the request's own `params`: its negative decision, else a
/// JSON-RPC error.
pub fn refusal_for(method: &str, params: &Value) -> Refusal {
    match method {
        COMMAND_APPROVAL => {
            let Ok(params) =
                serde_json::from_value::<CommandExecutionRequestApprovalParams>(params.clone())
            else {
                return Refusal::Error(RpcError::new(
                    RpcError::INVALID_REQUEST,
                    "Codeg could not read this command approval",
                ));
            };
            match command_refusal(&command_decisions(&params)) {
                Some(decision) => Refusal::Respond(json!({ "decision": decision })),
                None => Refusal::Error(no_negative_decision()),
            }
        }
        FILE_CHANGE_APPROVAL => Refusal::Respond(json!({"decision": "decline"})),
        PERMISSIONS_APPROVAL => Refusal::Respond(json!({"permissions": {}, "scope": "turn"})),
        USER_INPUT => Refusal::Respond(json!({"answers": {}})),
        MCP_ELICITATION => {
            Refusal::Respond(json!({"action": "decline", "content": null, "_meta": null}))
        }
        _ => Refusal::Error(RpcError::new(
            RpcError::METHOD_NOT_FOUND,
            format!("Codeg does not handle {method}"),
        )),
    }
}

fn no_negative_decision() -> RpcError {
    RpcError::new(
        RpcError::INVALID_REQUEST,
        "the request was not answered and offers no decision to decline it",
    )
}

/// A permission grant declined: nothing granted, for this turn.
fn declined_permissions() -> PermissionsRequestApprovalResponse {
    PermissionsRequestApprovalResponse {
        permissions: Value::Object(Map::new()),
        scope: PermissionGrantScope::Turn,
        strict_auto_review: None,
    }
}

// ---------------------------------------------------------------------------
// Approvals.
// ---------------------------------------------------------------------------

/// `None` when the request offers no decision Codeg can show, or asks for
/// additional permissions Codeg can't show faithfully (accepting would grant
/// them blind): the driver answers it with [`refusal_for`].
fn command(
    cx: &RequestCx<'_>,
    rpc_id: &RpcId,
    params: &CommandExecutionRequestApprovalParams,
) -> Option<Opened> {
    let network = params
        .network_approval_context
        .as_ref()
        .filter(|context| context.is_object());
    let host = network
        .and_then(|context| context.get("host"))
        .and_then(Value::as_str);
    let entries = match &params.additional_permissions {
        Some(permissions) => permission_lines(permissions)?,
        None => Vec::new(),
    };
    let decisions = command_decisions(params);
    let mut options = Vec::new();
    let mut table = Vec::new();
    for (index, decision) in decisions.iter().enumerate() {
        let Some((option_id, option)) = command_option(decision, index, host.is_some()) else {
            continue;
        };
        options.push(option);
        table.push((option_id, decision.clone()));
    }
    if options.is_empty() {
        return None;
    }
    let decline = command_refusal(&decisions);
    let title = match host {
        Some(host) => format!("Allow network access to {host}?"),
        None => command_title(params),
    };
    let id = request_id(cx.generation, rpc_id, params.approval_id.as_deref());
    Some(Opened {
        request: Request {
            request_id: id.clone(),
            turn_id: cx.turn_id.clone(),
            item_id: Some(tool_item_id(cx, &params.turn_id, &params.item_id)),
            response_route: ResponseRoute::Live,
            outlives_turn: false,
            payload: RequestPayload::Approval {
                subject: ApprovalSubject::Tool,
                title,
                detail: params.reason.clone(),
                path: params.cwd.clone(),
                entries,
                options,
            },
        },
        pending: Pending {
            id,
            rpc_id: Some(rpc_id.clone()),
            kind: PendingKind::Command {
                options: table,
                decline,
            },
        },
    })
}

/// The negative decision a refusal sends: `decline` when offered, else
/// `cancel`; `None` when the request offers neither.
fn command_refusal(
    decisions: &[CommandExecutionApprovalDecision],
) -> Option<CommandExecutionApprovalDecision> {
    [
        CommandExecutionApprovalDecision::Decline,
        CommandExecutionApprovalDecision::Cancel,
    ]
    .into_iter()
    .find(|wanted| decisions.contains(wanted))
}

/// The decisions the request offers. An omitted list (servers before the
/// field) means the ones Codex's own clients offered then; an empty list
/// offers nothing.
fn command_decisions(
    params: &CommandExecutionRequestApprovalParams,
) -> Vec<CommandExecutionApprovalDecision> {
    if let Some(listed) = &params.available_decisions {
        return listed.clone();
    }
    if params.additional_permissions.is_some() {
        return vec![
            CommandExecutionApprovalDecision::Accept,
            CommandExecutionApprovalDecision::Cancel,
        ];
    }
    let mut decisions = vec![
        CommandExecutionApprovalDecision::Accept,
        CommandExecutionApprovalDecision::AcceptForSession,
    ];
    if let Some(amendment) = params
        .proposed_execpolicy_amendment
        .as_ref()
        .filter(|amendment| amendment.as_array().is_some_and(|words| !words.is_empty()))
    {
        decisions.push(
            CommandExecutionApprovalDecision::AcceptWithExecpolicyAmendment {
                execpolicy_amendment: amendment.clone(),
            },
        );
    }
    for amendment in params
        .proposed_network_policy_amendments
        .as_deref()
        .unwrap_or_default()
    {
        decisions.push(
            CommandExecutionApprovalDecision::ApplyNetworkPolicyAmendment {
                network_policy_amendment: amendment.clone(),
            },
        );
    }
    decisions.push(CommandExecutionApprovalDecision::Decline);
    decisions.push(CommandExecutionApprovalDecision::Cancel);
    decisions
}

/// One decision as an option: its id (the wire tag; `tag:<index>` for an
/// amendment, of which a request can offer several) and Codex's TUI wording.
/// `None` for a decision this build doesn't know.
fn command_option(
    decision: &CommandExecutionApprovalDecision,
    index: usize,
    network: bool,
) -> Option<(String, ApprovalOption)> {
    use CommandExecutionApprovalDecision as D;
    let (option_id, label, action, scope) = match decision {
        D::Accept => (
            "accept".to_owned(),
            if network {
                "Yes, just this once"
            } else {
                "Yes, proceed"
            }
            .to_owned(),
            IntentAction::Allow,
            IntentScope::Once,
        ),
        D::AcceptForSession if network => (
            "acceptForSession".to_owned(),
            "Yes, and allow this host for this conversation".to_owned(),
            IntentAction::Allow,
            IntentScope::Session,
        ),
        D::AcceptForSession => (
            "acceptForSession".to_owned(),
            "Yes, and don't ask again for this command in this session".to_owned(),
            IntentAction::Allow,
            IntentScope::Session,
        ),
        D::AcceptWithExecpolicyAmendment {
            execpolicy_amendment,
        } => (
            format!("acceptWithExecpolicyAmendment:{index}"),
            format!(
                "Yes, and don't ask again for commands that start with `{}`",
                words(execpolicy_amendment)
            ),
            IntentAction::Allow,
            IntentScope::Always,
        ),
        D::ApplyNetworkPolicyAmendment {
            network_policy_amendment,
        } => {
            let allow = network_policy_amendment
                .get("action")
                .and_then(Value::as_str)
                != Some("deny");
            let label = if allow {
                "Yes, and allow this host in the future"
            } else {
                "No, and block this host in the future"
            };
            let action = if allow {
                IntentAction::Allow
            } else {
                IntentAction::Reject
            };
            (
                format!("applyNetworkPolicyAmendment:{index}"),
                label.to_owned(),
                action,
                IntentScope::Always,
            )
        }
        D::Decline => (
            "decline".to_owned(),
            "No, continue without running it".to_owned(),
            IntentAction::Reject,
            IntentScope::Once,
        ),
        D::Cancel => (
            "cancel".to_owned(),
            "No, and tell Codex what to do differently".to_owned(),
            IntentAction::Reject,
            IntentScope::Turn,
        ),
        D::Unknown(_) => return None,
    };
    let subject = match decision {
        D::AcceptWithExecpolicyAmendment {
            execpolicy_amendment,
        } => Some(words(execpolicy_amendment)),
        D::ApplyNetworkPolicyAmendment {
            network_policy_amendment,
        } => text(network_policy_amendment, "host"),
        _ => None,
    };
    let option = ApprovalOption {
        option_id: option_id.clone(),
        label,
        description: None,
        intent: Some(OptionIntent { action, scope }),
        target_mode: None,
        subject,
    };
    Some((option_id, option))
}

/// An execpolicy prefix as the TUI prints it: the words, space-separated.
fn words(amendment: &Value) -> String {
    match amendment.as_array() {
        Some(words) => words
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        None => amendment.as_str().unwrap_or_default().to_owned(),
    }
}

/// The command as the card shows it: what Codex parsed, else the command
/// line.
fn command_title(params: &CommandExecutionRequestApprovalParams) -> String {
    let parsed: Vec<&str> = params
        .command_actions
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter_map(|action| match action {
            CommandAction::Read(read) => Some(read.command.as_str()),
            CommandAction::ListFiles(list) => Some(list.command.as_str()),
            CommandAction::Search(search) => Some(search.command.as_str()),
            CommandAction::Generic(generic) => Some(generic.command.as_str()),
            CommandAction::Unknown(_) => None,
        })
        .filter(|command| !command.trim().is_empty())
        .collect();
    if !parsed.is_empty() {
        return parsed.join(" && ");
    }
    params
        .command
        .clone()
        .filter(|command| !command.trim().is_empty())
        .unwrap_or_else(|| "Run command".to_owned())
}

fn file_change(
    cx: &RequestCx<'_>,
    rpc_id: &RpcId,
    params: &FileChangeRequestApprovalParams,
) -> Opened {
    let option = |id: &str, label: &str, action, scope| ApprovalOption {
        option_id: id.to_owned(),
        label: label.to_owned(),
        description: None,
        intent: Some(OptionIntent { action, scope }),
        target_mode: None,
        subject: None,
    };
    let options = vec![
        option(
            "accept",
            "Yes, proceed",
            IntentAction::Allow,
            IntentScope::Once,
        ),
        option(
            "acceptForSession",
            "Yes, and don't ask again for these files",
            IntentAction::Allow,
            IntentScope::Session,
        ),
        option(
            "cancel",
            "No, and tell Codex what to do differently",
            IntentAction::Reject,
            IntentScope::Turn,
        ),
    ];
    let id = request_id(cx.generation, rpc_id, None);
    Opened {
        request: Request {
            request_id: id.clone(),
            turn_id: cx.turn_id.clone(),
            item_id: Some(tool_item_id(cx, &params.turn_id, &params.item_id)),
            response_route: ResponseRoute::Live,
            outlives_turn: false,
            payload: RequestPayload::Approval {
                subject: ApprovalSubject::Tool,
                title: "Apply proposed file edits".to_owned(),
                detail: params.reason.clone(),
                path: params.grant_root.clone(),
                entries: Vec::new(),
                options,
            },
        },
        pending: Pending {
            id,
            rpc_id: Some(rpc_id.clone()),
            kind: PendingKind::FileChange,
        },
    }
}

/// `None` when the requested profile can't be shown faithfully: the driver
/// declines it with [`refusal_for`].
fn permissions(
    cx: &RequestCx<'_>,
    rpc_id: &RpcId,
    params: &PermissionsRequestApprovalParams,
) -> Option<Opened> {
    let entries = permission_lines(&params.permissions)?;
    let option = |id: &str, label: &str, action, scope| ApprovalOption {
        option_id: id.to_owned(),
        label: label.to_owned(),
        description: None,
        intent: Some(OptionIntent { action, scope }),
        target_mode: None,
        subject: None,
    };
    let options = vec![
        option(
            "turn",
            "Yes, grant these permissions for this turn",
            IntentAction::Allow,
            IntentScope::Turn,
        ),
        option(
            "turnStrictAutoReview",
            "Yes, grant for this turn with strict auto review",
            IntentAction::Allow,
            IntentScope::Turn,
        ),
        option(
            "session",
            "Yes, grant these permissions for this session",
            IntentAction::Allow,
            IntentScope::Session,
        ),
        option(
            "decline",
            "No, continue without permissions",
            IntentAction::Reject,
            IntentScope::Once,
        ),
    ];
    let id = request_id(cx.generation, rpc_id, None);
    Some(Opened {
        request: Request {
            request_id: id.clone(),
            turn_id: cx.turn_id.clone(),
            item_id: Some(tool_item_id(cx, &params.turn_id, &params.item_id)),
            response_route: ResponseRoute::Live,
            outlives_turn: false,
            payload: RequestPayload::Approval {
                subject: ApprovalSubject::Tool,
                title: "Grant additional permissions?".to_owned(),
                detail: params.reason.clone(),
                path: params.cwd.clone(),
                entries,
                options,
            },
        },
        pending: Pending {
            id,
            rpc_id: Some(rpc_id.clone()),
            kind: PendingKind::Permissions {
                granted: without_nulls(&params.permissions),
            },
        },
    })
}

/// A requested permission profile (`{network: {enabled}, fileSystem: {read,
/// write, globScanMaxDepth, entries}}`) as card lines, one per grant with its
/// access mode. `None` when any part of it can't be shown faithfully (a field,
/// path kind or access mode this build doesn't know): granting it would grant
/// something the user never saw.
fn permission_lines(permissions: &Value) -> Option<Vec<String>> {
    let profile = permissions.as_object()?;
    let mut lines = Vec::new();
    for (key, value) in profile {
        match (key.as_str(), value) {
            (_, Value::Null) => {}
            ("network", Value::Object(network)) => network_lines(network, &mut lines)?,
            ("fileSystem", Value::Object(fs)) => file_system_lines(fs, &mut lines)?,
            _ => return None,
        }
    }
    let mut seen = BTreeSet::new();
    lines.retain(|line| seen.insert(line.clone()));
    Some(lines)
}

fn network_lines(network: &Map<String, Value>, lines: &mut Vec<String>) -> Option<()> {
    for (key, value) in network {
        match (key.as_str(), value) {
            (_, Value::Null) => {}
            ("enabled", Value::Bool(true)) => lines.push("Network access".to_owned()),
            ("enabled", Value::Bool(false)) => lines.push("No network access".to_owned()),
            _ => return None,
        }
    }
    Some(())
}

fn file_system_lines(fs: &Map<String, Value>, lines: &mut Vec<String>) -> Option<()> {
    for (key, value) in fs {
        match (key.as_str(), value) {
            (_, Value::Null) => {}
            (mode @ ("read" | "write"), Value::Array(paths)) => {
                let verb = if mode == "read" { "Read" } else { "Write" };
                for path in paths {
                    lines.push(format!("{verb} {}", path.as_str()?));
                }
            }
            ("globScanMaxDepth", Value::Number(depth)) => {
                lines.push(format!("Scan glob patterns up to {depth} levels deep"));
            }
            ("entries", Value::Array(entries)) => {
                for entry in entries {
                    lines.push(sandbox_entry_line(entry)?);
                }
            }
            _ => return None,
        }
    }
    Some(())
}

/// One `FileSystemSandboxEntry` (`{path, access}`) as a card line.
fn sandbox_entry_line(entry: &Value) -> Option<String> {
    let entry = entry.as_object()?;
    if entry.keys().any(|key| key != "path" && key != "access") {
        return None;
    }
    let verb = match entry.get("access")?.as_str()? {
        "read" => "Read",
        "write" => "Write",
        "deny" => "Deny",
        _ => return None,
    };
    Some(format!("{verb} {}", sandbox_path(entry.get("path")?)?))
}

/// A `FileSystemPath`: a path, a glob pattern, or one of the special paths
/// Codex knows (`unknown` ones and unknown kinds can't be shown).
fn sandbox_path(path: &Value) -> Option<String> {
    let only = |object: &Map<String, Value>, allowed: &[&str]| {
        object
            .keys()
            .all(|key| allowed.contains(&key.as_str()))
    };
    let path = path.as_object()?;
    match path.get("type")?.as_str()? {
        "path" if only(path, &["type", "path"]) => Some(path.get("path")?.as_str()?.to_owned()),
        "glob_pattern" if only(path, &["type", "pattern"]) => Some(format!(
            "files matching {}",
            path.get("pattern")?.as_str()?
        )),
        "special" if only(path, &["type", "value"]) => {
            let special = path.get("value")?.as_object()?;
            let subpath = match special.get("subpath") {
                None | Some(Value::Null) => None,
                Some(value) => Some(value.as_str()?),
            };
            match (special.get("kind")?.as_str()?, subpath) {
                ("root", None) if only(special, &["kind"]) => {
                    Some("the whole file system (/)".to_owned())
                }
                ("minimal", None) if only(special, &["kind"]) => {
                    Some("the minimal system paths".to_owned())
                }
                ("project_roots", None) if only(special, &["kind", "subpath"]) => {
                    Some("the project roots".to_owned())
                }
                ("project_roots", Some(subpath)) if only(special, &["kind", "subpath"]) => {
                    Some(format!("{subpath} in each project root"))
                }
                ("tmpdir", None) if only(special, &["kind"]) => {
                    Some("the temporary directory ($TMPDIR)".to_owned())
                }
                ("slash_tmp", None) if only(special, &["kind"]) => Some("/tmp".to_owned()),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The object with its null members left out (a grant echoes what was
/// requested, and `GrantedPermissionProfile` has no nulls).
fn without_nulls(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
        _ => Value::Object(Map::new()),
    }
}

// ---------------------------------------------------------------------------
// MCP elicitations.
// ---------------------------------------------------------------------------

fn elicitation(
    cx: &RequestCx<'_>,
    rpc_id: &RpcId,
    params: &McpServerElicitationRequestParams,
) -> Option<Opened> {
    let id = request_id(cx.generation, rpc_id, None);
    let server = Some(params.server_name.clone());
    let (payload, kind) = match &params.request {
        McpElicitation::Url(url) => {
            if !is_web_url(&url.url) {
                return None;
            }
            (
                RequestPayload::Url {
                    server,
                    message: url.message.clone(),
                    url: url.url.clone(),
                },
                PendingKind::Url,
            )
        }
        McpElicitation::Form(form) if has_fields(&form.requested_schema) => {
            let fields = form_fields(&form.requested_schema)?;
            (
                RequestPayload::Form {
                    server,
                    message: form.message.clone(),
                    fields: fields.clone(),
                },
                PendingKind::Form { fields },
            )
        }
        McpElicitation::Form(form) => {
            let tool_call = asks_for_a_tool_call(form.meta.as_ref());
            let (title, options, table) =
                tool_call_approval(&params.server_name, tool_call, form.meta.as_ref());
            (
                RequestPayload::Approval {
                    subject: ApprovalSubject::Tool,
                    title,
                    detail: Some(form.message.clone()).filter(|message| !message.is_empty()),
                    path: None,
                    entries: Vec::new(),
                    options,
                },
                PendingKind::McpToolApproval {
                    options: table,
                    tool_call,
                },
            )
        }
        McpElicitation::Unknown(_) => return None,
    };
    Some(Opened {
        request: Request {
            request_id: id.clone(),
            turn_id: cx.turn_id.clone(),
            item_id: None,
            response_route: ResponseRoute::Live,
            outlives_turn: false,
            payload,
        },
        pending: Pending {
            id,
            rpc_id: Some(rpc_id.clone()),
            kind,
        },
    })
}

/// Whether an elicitation's `_meta` says Codex sent it to ask for a tool call.
fn asks_for_a_tool_call(meta: Option<&Value>) -> bool {
    meta.and_then(|meta| meta.get(APPROVAL_KIND_KEY))
        .and_then(Value::as_str)
        == Some(APPROVAL_KIND_MCP_TOOL_CALL)
}

/// Codex's MCP tool-call approval (a form with no fields, `_meta` naming the
/// tool and the persistence it allows): the TUI's options, each with its
/// whole response. `tool_call`: [`asks_for_a_tool_call`].
fn tool_call_approval(
    server: &str,
    tool_call: bool,
    meta: Option<&Value>,
) -> (String, Vec<ApprovalOption>, Vec<(String, Value)>) {
    let meta = meta.and_then(Value::as_object);
    let tool = meta
        .and_then(|meta| {
            [TOOL_NAME_KEY, TOOL_TITLE_KEY]
                .iter()
                .find_map(|key| meta.get(*key).and_then(Value::as_str))
        })
        .map(str::trim)
        .filter(|tool| !tool.is_empty());
    let persists = |mode: &str| {
        meta.and_then(|meta| meta.get(PERSIST_KEY))
            .is_some_and(|persist| match persist {
                Value::String(one) => one == mode,
                Value::Array(modes) => modes.iter().any(|value| value.as_str() == Some(mode)),
                _ => false,
            })
    };
    let title = match tool {
        Some(tool) if tool_call => format!("Allow {server} to run tool \"{tool}\"?"),
        _ => format!("{server} needs your approval"),
    };
    let accept = |meta: Value| json!({"action": "accept", "content": {}, "_meta": meta});
    let mut choices = vec![(
        ALLOW_ONCE,
        "Allow",
        IntentScope::Once,
        IntentAction::Allow,
        accept(Value::Null),
    )];
    if persists("session") {
        choices.push((
            "acceptForSession",
            "Allow for this session",
            IntentScope::Session,
            IntentAction::Allow,
            accept(json!({PERSIST_KEY: "session"})),
        ));
    }
    if persists("always") {
        choices.push((
            "acceptAlways",
            "Always allow",
            IntentScope::Always,
            IntentAction::Allow,
            accept(json!({PERSIST_KEY: "always"})),
        ));
    }
    choices.push((
        "cancel",
        "Cancel",
        IntentScope::Once,
        IntentAction::Reject,
        json!({"action": "cancel", "content": null, "_meta": null}),
    ));
    let options = choices
        .iter()
        .map(|(id, label, scope, action, _)| ApprovalOption {
            option_id: (*id).to_owned(),
            label: (*label).to_owned(),
            description: None,
            intent: Some(OptionIntent {
                action: *action,
                scope: *scope,
            }),
            target_mode: None,
            subject: None,
        })
        .collect();
    let table = choices
        .into_iter()
        .map(|(id, _, _, _, response)| (id.to_owned(), response))
        .collect();
    (title, options, table)
}

fn is_web_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

fn has_fields(schema: &Value) -> bool {
    schema
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(|properties| !properties.is_empty())
}

/// A form's JSON Schema (MCP's flat object of primitives) as contract fields;
/// `None` when a field is of a kind the card can't render.
fn form_fields(schema: &Value) -> Option<Vec<FormField>> {
    let properties = schema.get("properties")?.as_object()?;
    let required: BTreeSet<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|keys| keys.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    properties
        .iter()
        .map(|(key, property)| {
            Some(FormField {
                key: key.clone(),
                title: text(property, "title"),
                description: text(property, "description"),
                required: required.contains(key.as_str()),
                kind: field_kind(property)?,
            })
        })
        .collect()
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|text| !text.is_empty())
}

fn count(value: &Value, key: &str) -> Option<u32> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|count| u32::try_from(count).ok())
}

fn number(value: &Value, key: &str) -> Option<Number> {
    match value.get(key) {
        Some(Value::Number(number)) => Some(number.clone()),
        _ => None,
    }
}

fn field_kind(property: &Value) -> Option<FormFieldKind> {
    match property.get("type").and_then(Value::as_str) {
        Some("string") => match choices(property) {
            Some(choices) => Some(FormFieldKind::Choice {
                choices,
                default: text(property, "default"),
            }),
            None => Some(FormFieldKind::Text {
                format: text(property, "format"),
                min_length: count(property, "minLength"),
                max_length: count(property, "maxLength"),
                default: text(property, "default"),
            }),
        },
        Some(kind @ ("number" | "integer")) => Some(FormFieldKind::Number {
            integer: kind == "integer",
            minimum: number(property, "minimum"),
            maximum: number(property, "maximum"),
            default: number(property, "default"),
        }),
        Some("boolean") => Some(FormFieldKind::Boolean {
            default: property.get("default").and_then(Value::as_bool),
        }),
        Some("array") => {
            let items = property.get("items")?;
            Some(FormFieldKind::Choices {
                choices: choices(items)?,
                min_items: count(property, "minItems"),
                max_items: count(property, "maxItems"),
                default: property
                    .get("default")
                    .and_then(Value::as_array)
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
            })
        }
        _ => None,
    }
}

/// An enum's choices: `enum` (+ `enumNames`), or `oneOf` / `anyOf` of
/// `{const, title}`.
fn choices(schema: &Value) -> Option<Vec<FormChoice>> {
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        let names = schema.get("enumNames").and_then(Value::as_array);
        return values
            .iter()
            .enumerate()
            .map(|(index, value)| {
                Some(FormChoice {
                    value: value.as_str()?.to_owned(),
                    title: names
                        .and_then(|names| names.get(index))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                })
            })
            .collect();
    }
    let titled = schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))?
        .as_array()?;
    titled
        .iter()
        .map(|choice| {
            Some(FormChoice {
                value: choice.get("const")?.as_str()?.to_owned(),
                title: text(choice, "title"),
            })
        })
        .collect()
}

/// A submission has every required field, only the form's fields, and each
/// value of its field's declared type (a choice among its listed values).
fn check_form(fields: &[FormField], values: &BTreeMap<String, Value>) -> Result<(), DriverError> {
    if let Some(unknown) = values
        .keys()
        .find(|key| !fields.iter().any(|field| &field.key == *key))
    {
        return Err(invalid_input(format!("the form has no field {unknown}")));
    }
    for field in fields {
        match values.get(&field.key) {
            None | Some(Value::Null) if field.required => {
                return Err(invalid_input(format!(
                    "the form's field {} is required",
                    field.key
                )));
            }
            None | Some(Value::Null) => {}
            Some(value) if field_accepts(&field.kind, value) => {}
            Some(_) => {
                return Err(invalid_input(format!(
                    "the form's field {} doesn't take this value",
                    field.key
                )));
            }
        }
    }
    Ok(())
}

/// The value is of the field's kind and within its declared bounds.
fn field_accepts(kind: &FormFieldKind, value: &Value) -> bool {
    let listed = |choices: &[FormChoice], value: &Value| {
        value
            .as_str()
            .is_some_and(|value| choices.iter().any(|choice| choice.value == value))
    };
    let within = |count: usize, min: Option<u32>, max: Option<u32>| {
        min.is_none_or(|min| count >= min as usize) && max.is_none_or(|max| count <= max as usize)
    };
    match kind {
        FormFieldKind::Text {
            min_length,
            max_length,
            ..
        } => value
            .as_str()
            .is_some_and(|text| within(text.chars().count(), *min_length, *max_length)),
        FormFieldKind::Number {
            integer,
            minimum,
            maximum,
            ..
        } => {
            let Some(number) = value.as_f64() else {
                return false;
            };
            let whole = value.is_i64() || value.is_u64() || number.fract() == 0.0;
            let bound = |limit: &Option<Number>| limit.as_ref().and_then(Number::as_f64);
            (!integer || whole)
                && bound(minimum).is_none_or(|min| number >= min)
                && bound(maximum).is_none_or(|max| number <= max)
        }
        FormFieldKind::Boolean { .. } => value.is_boolean(),
        FormFieldKind::Choice { choices, .. } => listed(choices, value),
        FormFieldKind::Choices {
            choices,
            min_items,
            max_items,
            ..
        } => value.as_array().is_some_and(|picked| {
            picked.iter().all(|value| listed(choices, value))
                && within(picked.len(), *min_items, *max_items)
        }),
    }
}

fn elicitation_response(
    action: McpServerElicitationAction,
    content: Option<Value>,
) -> Result<Value, DriverError> {
    to_value(&McpServerElicitationRequestResponse {
        action,
        content,
        meta: None,
    })
}

// ---------------------------------------------------------------------------
// Questions.
// ---------------------------------------------------------------------------

fn user_input(
    cx: &RequestCx<'_>,
    rpc_id: &RpcId,
    params: &ToolRequestUserInputParams,
) -> Option<Opened> {
    if params.questions.is_empty() {
        return None;
    }
    let questions: Vec<QuestionSpec> = params
        .questions
        .iter()
        .map(|question| {
            let text = if question.question.trim().is_empty() {
                question.header.clone()
            } else {
                question.question.clone()
            };
            let header = question.header.trim();
            let header = if header.is_empty() || header.chars().count() > MAX_HEADER_CHARS {
                synthesize_header(&text)
            } else {
                header.to_owned()
            };
            let options: Vec<QuestionOption> = question
                .options
                .as_deref()
                .unwrap_or_default()
                .iter()
                .map(|option| QuestionOption {
                    label: option.label.clone(),
                    description: option.description.clone(),
                })
                .collect();
            QuestionSpec {
                id: question.id.clone(),
                question: text,
                header,
                multi_select: false,
                allow_other: question.is_other || options.is_empty(),
                options,
                is_secret: question.is_secret,
            }
        })
        .collect();
    let asked = questions
        .iter()
        .enumerate()
        .map(|(index, spec)| Asked::from_spec(spec, index))
        .collect();
    let id = request_id(cx.generation, rpc_id, None);
    Some(Opened {
        request: Request {
            request_id: id.clone(),
            turn_id: cx.turn_id.clone(),
            item_id: Some(tool_item_id(cx, &params.turn_id, &params.item_id)),
            response_route: ResponseRoute::Live,
            outlives_turn: !params.is_blocking,
            payload: RequestPayload::Question { questions },
        },
        pending: Pending {
            id,
            rpc_id: Some(rpc_id.clone()),
            kind: PendingKind::UserInput { questions: asked },
        },
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AsyncQuestionReply<'a> {
    question_item_id: String,
    question: &'a str,
    answer: String,
}

/// The message answering an asynchronous question set, as Codex's own client
/// writes it: `<tag>\n[{questionItemId, question, answer}, …]\n</tag>`, where
/// `questionItemId` is `["request_user_input_async", <item id>, <index>]`.
/// `Null` when nothing was answered.
fn async_reply(
    item_id: &str,
    questions: &[Asked],
    answers: &[QuestionReply],
) -> Result<Value, DriverError> {
    let mut body = Vec::new();
    for reply in answers {
        let question = question_for(questions, reply)?;
        if reply.labels.is_empty() {
            continue;
        }
        body.push(AsyncQuestionReply {
            question_item_id: json!([ASYNC_QUESTION_TOOL, item_id, question.index]).to_string(),
            question: &question.text,
            answer: reply.labels.join(", "),
        });
    }
    if body.is_empty() {
        return Ok(Value::Null);
    }
    let body = serde_json::to_string(&body)
        .map_err(|error| invalid_input(format!("could not encode the answers: {error}")))?;
    Ok(Value::String(format!(
        "<{ASYNC_REPLY_TAG}>\n{body}\n</{ASYNC_REPLY_TAG}>"
    )))
}

/// The question a reply answers, once the reply fits it: a single-choice
/// question takes one label, a question without "Other" only its listed
/// options. No labels: left unanswered.
fn question_for<'a>(
    questions: &'a [Asked],
    reply: &QuestionReply,
) -> Result<&'a Asked, DriverError> {
    let question = questions
        .iter()
        .find(|question| question.id == reply.question_id)
        .ok_or_else(|| {
            invalid_input(format!("no question {} in this request", reply.question_id))
        })?;
    if !question.multi_select && reply.labels.len() > 1 {
        return Err(invalid_input(format!(
            "the question {} takes a single answer",
            question.id
        )));
    }
    let unlisted = reply
        .labels
        .iter()
        .find(|label| !question.allow_other && !question.options.contains(label));
    if let Some(label) = unlisted {
        return Err(invalid_input(format!(
            "the question {} has no option {label}",
            question.id
        )));
    }
    Ok(question)
}

// ---------------------------------------------------------------------------
// Shared.
// ---------------------------------------------------------------------------

/// A tool item's contract id: the same as its history id
/// (`item_ids::codex`, non-message items are keyed by native id).
fn tool_item_id(cx: &RequestCx<'_>, turn_id: &str, item_id: &str) -> ItemId {
    history_id(
        cx.segment,
        cx.thread_id,
        turn_id,
        HistoryRef::Other { native_id: item_id },
    )
}

fn chosen<'a, T>(options: &'a [(String, T)], option_id: &str) -> Result<&'a T, DriverError> {
    options
        .iter()
        .find(|(id, _)| id == option_id)
        .map(|(_, value)| value)
        .ok_or_else(|| not_offered(option_id))
}

fn not_offered(option_id: &str) -> DriverError {
    invalid_input(format!("the request didn't offer the option {option_id}"))
}

fn answer_kind(answer: &RequestAnswer) -> &'static str {
    match answer {
        RequestAnswer::Option { .. } => "an option",
        RequestAnswer::Answers { .. } => "answers",
        RequestAnswer::Form { .. } => "a form",
        RequestAnswer::Accept => "an acceptance",
        RequestAnswer::Decline { .. } => "a decline",
    }
}

fn to_value<T: Serialize>(value: &T) -> Result<Value, DriverError> {
    serde_json::to_value(value)
        .map_err(|error| invalid_input(format!("could not encode the answer: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn recording(case: &str) -> Vec<Value> {
        let path: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/recordings/codex/0.179.0")
            .join(case);
        std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<Value>(line).expect("a recorded frame"))
            .collect()
    }

    /// The agent's requests of a recording, each with the client's answer.
    fn exchanges(case: &str) -> Vec<(Value, Value)> {
        let frames = recording(case);
        let mut out = Vec::new();
        for (index, frame) in frames.iter().enumerate() {
            let line = &frame["line"];
            if frame["dir"] != "a2c" || line.get("method").is_none() || line.get("id").is_none() {
                continue;
            }
            let reply = frames[index + 1..]
                .iter()
                .find(|later| {
                    later["dir"] == "c2a"
                        && later["line"]["id"] == line["id"]
                        && later["line"].get("method").is_none()
                })
                .map(|later| later["line"].clone())
                .expect("the client answered");
            out.push((line.clone(), reply));
        }
        out
    }

    fn cx(rpc_id: &RpcId) -> RequestCx<'_> {
        RequestCx {
            rpc_id: Some(rpc_id),
            generation: 7,
            segment: "s0",
            thread_id: "thread-fixture",
            turn_id: Some(TurnId::new("turn-1")),
        }
    }

    fn rpc_id(line: &Value) -> RpcId {
        serde_json::from_value(line["id"].clone()).expect("an id")
    }

    fn open_line(line: &Value) -> Opened {
        let id = rpc_id(line);
        open(&cx(&id), line["method"].as_str().unwrap(), &line["params"]).expect("opened")
    }

    fn option(id: &str) -> RequestAnswer {
        RequestAnswer::Option {
            option_id: id.to_owned(),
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

    fn frame(pending: &Pending, result: Value) -> Value {
        super::super::types::response_frame(pending.rpc_id().expect("an rpc id"), result)
    }

    #[test]
    fn recorded_command_approvals_round_trip() {
        for case in ["permission/wire.ndjson", "permission/wire-convB.ndjson"] {
            let exchanges = exchanges(case);
            assert!(!exchanges.is_empty(), "{case}");
            for (asked, answered) in exchanges {
                assert_eq!(asked["method"], COMMAND_APPROVAL);
                let opened = open_line(&asked);
                assert_eq!(
                    option_ids(&opened.request),
                    ["accept", "acceptWithExecpolicyAmendment:1", "cancel"]
                );
                assert_eq!(opened.request.response_route, ResponseRoute::Live);
                assert_eq!(
                    opened.request.item_id,
                    Some(ItemId::new(format!(
                        "s0:codex:thread-fixture:{}:i:{}",
                        asked["params"]["turnId"].as_str().unwrap(),
                        asked["params"]["itemId"].as_str().unwrap()
                    )))
                );
                let result = answer(&opened.pending, &option("accept")).unwrap();
                assert_eq!(frame(&opened.pending, result), answered, "{case}");
            }
        }
    }

    #[test]
    fn two_approvals_on_one_command_have_their_own_identity() {
        let exchanges = exchanges("two-approvals/wire.ndjson");
        assert_eq!(exchanges.len(), 2);
        let first = open_line(&exchanges[0].0);
        let second = open_line(&exchanges[1].0);
        assert_eq!(first.request.request_id, RequestId::new("codex:7:0"));
        assert_eq!(
            second.request.request_id,
            RequestId::new("codex:7:1:sandbox-retry:a6c2790c-6bd9-4261-80e8-eed23400d197")
        );
        // The same tool item asks both times.
        assert_eq!(first.request.item_id, second.request.item_id);
        for (opened, (_, answered)) in [first, second].iter().zip(&exchanges) {
            let result = answer(&opened.pending, &option("accept")).unwrap();
            assert_eq!(&frame(&opened.pending, result), answered);
        }
    }

    #[test]
    fn an_option_the_request_did_not_offer_is_refused() {
        let (asked, _) = exchanges("permission/wire.ndjson").remove(0);
        let opened = open_line(&asked);
        // `acceptForSession` and `decline` are Codex decisions, but this ask
        // didn't list them.
        for missing in ["acceptForSession", "decline", "allow_once"] {
            let error = answer(&opened.pending, &option(missing)).unwrap_err();
            assert!(
                matches!(&error, DriverError::Failed(failure) if failure.class == FailureClass::Request),
                "{missing}: {error:?}"
            );
        }
        // An answer of the wrong kind too.
        assert!(answer(&opened.pending, &RequestAnswer::Accept).is_err());
    }

    #[test]
    fn the_amendment_option_sends_the_exact_amendment() {
        let (asked, _) = exchanges("two-approvals/wire.ndjson").remove(0);
        let opened = open_line(&asked);
        let result = answer(&opened.pending, &option("acceptWithExecpolicyAmendment:1")).unwrap();
        assert_eq!(
            result,
            json!({"decision": {"acceptWithExecpolicyAmendment": {
                "execpolicy_amendment": ["touch", ".git/codeg-probe.txt", "--"]
            }}})
        );
        let RequestPayload::Approval { options, .. } = &opened.request.payload else {
            unreachable!()
        };
        assert_eq!(
            options[1].label,
            "Yes, and don't ask again for commands that start with `touch .git/codeg-probe.txt --`"
        );
        assert_eq!(
            options[1].intent,
            Some(OptionIntent {
                action: IntentAction::Allow,
                scope: IntentScope::Always
            })
        );
        assert_eq!(
            options[1].subject.as_deref(),
            Some("touch .git/codeg-probe.txt --")
        );
    }

    /// The page says these in the user's language (`agent-label-vocabulary`,
    /// whose test reads the same file): every option offered here, and every
    /// title that is the same for each request of its kind.
    #[test]
    fn every_option_and_fixed_title_is_one_the_page_has_words_for() {
        let id = RpcId::Integer(1);
        let ask = |method: &str, params: Value| {
            let mut whole = json!({
                "threadId": "t", "turnId": "u", "itemId": "call_1", "startedAtMs": 1,
                "environmentId": null
            });
            for (key, value) in params.as_object().unwrap() {
                whole[key] = value.clone();
            }
            open(&cx(&id), method, &whole).unwrap().request
        };
        let host = |action: &str| {
            json!({"applyNetworkPolicyAmendment": {
                "network_policy_amendment": {"host": "example.com", "action": action}
            }})
        };
        let fixed_titles = [
            ask(
                COMMAND_APPROVAL,
                json!({"proposedExecpolicyAmendment": ["cargo", "test"]}),
            ),
            ask(FILE_CHANGE_APPROVAL, json!({})),
            ask(PERMISSIONS_APPROVAL, json!({"permissions": {}})),
        ];
        let others = [
            ask(
                COMMAND_APPROVAL,
                json!({
                    "networkApprovalContext": {"host": "example.com", "protocol": "https"},
                    "availableDecisions": [
                        "accept", "acceptForSession", host("allow"), host("deny"),
                        "decline", "cancel"
                    ]
                }),
            ),
            ask(
                MCP_ELICITATION,
                json!({
                    "serverName": "docs", "mode": "form", "message": "Run search?",
                    "requestedSchema": {"type": "object", "properties": {}},
                    "_meta": {
                        "codex_approval_kind": "mcp_tool_call", "tool_name": "search",
                        "persist": ["session", "always"]
                    }
                }),
            ),
            open_plan_review(&cx(&id), ItemId::new("plan"), "plan", "1. Fix it").request,
        ];

        let mut titles = Vec::new();
        let mut offered: Vec<ApprovalOption> = Vec::new();
        for (index, request) in fixed_titles.iter().chain(&others).enumerate() {
            let RequestPayload::Approval { title, options, .. } = &request.payload else {
                panic!("not an approval: {request:?}")
            };
            if index < fixed_titles.len() {
                titles.push(title.clone());
            }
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
        assert_eq!(json!(titles), worded["codex"]["titles"]);
        assert_eq!(json!(offered), worded["codex"]["options"]);
    }

    #[test]
    fn command_refusal_declines_or_cancels_as_offered() {
        let (asked, _) = exchanges("permission/wire.ndjson").remove(0);
        let opened = open_line(&asked);
        // This ask offers `cancel` but no `decline`.
        assert_eq!(refusal(&opened.pending), Refusal::Respond(json!({"decision": "cancel"})));
        // Which would end the turn.
        let once = Refusal::Respond(json!({"decision": "decline"}));
        assert_eq!(refusal_once(&opened.pending), once);
        assert_eq!(
            answer(&opened.pending, &RequestAnswer::Decline { feedback: None }).unwrap(),
            json!({"decision": "cancel"})
        );

        let id = RpcId::Integer(4);
        let params = json!({
            "threadId": "t", "turnId": "u", "itemId": "call_1", "startedAtMs": 1,
            "environmentId": null, "command": "rm -rf build"
        });
        let opened = open(&cx(&id), COMMAND_APPROVAL, &params).unwrap();
        // No `availableDecisions`: Codex's own default set, session kept.
        assert_eq!(
            option_ids(&opened.request),
            ["accept", "acceptForSession", "decline", "cancel"]
        );
        assert_eq!(refusal(&opened.pending), Refusal::Respond(json!({"decision": "decline"})));
        assert_eq!(
            answer(&opened.pending, &option("acceptForSession")).unwrap(),
            json!({"decision": "acceptForSession"})
        );
    }

    #[test]
    fn network_approvals_use_the_host_wording_and_amendments() {
        let id = RpcId::Integer(9);
        let params = json!({
            "threadId": "t", "turnId": "u", "itemId": "call_net", "startedAtMs": 1,
            "environmentId": "local", "command": "curl example.com",
            "networkApprovalContext": {"host": "example.com", "protocol": "https"},
            "availableDecisions": [
                "accept", "acceptForSession",
                {"applyNetworkPolicyAmendment": {"network_policy_amendment": {"host": "example.com", "action": "allow"}}},
                {"applyNetworkPolicyAmendment": {"network_policy_amendment": {"host": "example.com", "action": "deny"}}},
                "cancel"
            ]
        });
        let opened = open(&cx(&id), COMMAND_APPROVAL, &params).unwrap();
        let RequestPayload::Approval { title, options, .. } = &opened.request.payload else {
            unreachable!()
        };
        assert_eq!(title, "Allow network access to example.com?");
        let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Yes, just this once",
                "Yes, and allow this host for this conversation",
                "Yes, and allow this host in the future",
                "No, and block this host in the future",
                "No, and tell Codex what to do differently",
            ]
        );
        let subjects: Vec<Option<&str>> = options.iter().map(|o| o.subject.as_deref()).collect();
        assert_eq!(
            subjects,
            [None, None, Some("example.com"), Some("example.com"), None]
        );
        assert_eq!(
            answer(&opened.pending, &option("applyNetworkPolicyAmendment:3")).unwrap(),
            json!({"decision": {"applyNetworkPolicyAmendment": {
                "network_policy_amendment": {"host": "example.com", "action": "deny"}
            }}})
        );
    }

    #[test]
    fn file_change_and_permissions_requests() {
        let id = RpcId::Integer(2);
        let params = json!({
            "threadId": "t", "turnId": "u", "itemId": "call_patch", "startedAtMs": 1,
            "reason": "needs to write outside the workspace"
        });
        let opened = open(&cx(&id), FILE_CHANGE_APPROVAL, &params).unwrap();
        assert_eq!(
            option_ids(&opened.request),
            ["accept", "acceptForSession", "cancel"]
        );
        assert_eq!(
            answer(&opened.pending, &option("acceptForSession")).unwrap(),
            json!({"decision": "acceptForSession"})
        );
        assert_eq!(refusal(&opened.pending), Refusal::Respond(json!({"decision": "decline"})));
        assert_eq!(refusal_once(&opened.pending), refusal(&opened.pending));
        assert!(answer(&opened.pending, &option("decline")).is_err());

        let id = RpcId::Integer(3);
        let params = json!({
            "threadId": "t", "turnId": "u", "itemId": "call_perm", "environmentId": null,
            "startedAtMs": 1, "cwd": "/fixture/ws", "reason": "fetch deps",
            "permissions": {"network": {"enabled": true}, "fileSystem": null}
        });
        let opened = open(&cx(&id), PERMISSIONS_APPROVAL, &params).unwrap();
        let RequestPayload::Approval { entries, .. } = &opened.request.payload else {
            unreachable!()
        };
        assert_eq!(entries, &["Network access".to_owned()]);
        assert_eq!(
            answer(&opened.pending, &option("session")).unwrap(),
            json!({"permissions": {"network": {"enabled": true}}, "scope": "session"})
        );
        assert_eq!(
            answer(&opened.pending, &option("turnStrictAutoReview")).unwrap(),
            json!({"permissions": {"network": {"enabled": true}}, "scope": "turn", "strictAutoReview": true})
        );
        assert_eq!(
            refusal(&opened.pending),
            Refusal::Respond(json!({"permissions": {}, "scope": "turn"}))
        );
        assert_eq!(refusal_once(&opened.pending), refusal(&opened.pending));
        assert_eq!(
            answer(&opened.pending, &option("decline")).unwrap(),
            json!({"permissions": {}, "scope": "turn"})
        );
    }

    #[test]
    fn permission_entries_are_shown_with_their_access() {
        let id = RpcId::Integer(3);
        // 0.179.0 sends the grant as `entries`, without the legacy lists.
        let params = json!({
            "threadId": "t", "turnId": "u", "itemId": "call_perm", "environmentId": null,
            "startedAtMs": 1, "cwd": "/fixture/ws", "reason": "build",
            "permissions": {"network": null, "fileSystem": {
                "read": null, "write": null, "globScanMaxDepth": 3,
                "entries": [
                    {"path": {"type": "path", "path": "/fixture/cache"}, "access": "write"},
                    {"path": {"type": "glob_pattern", "pattern": "**/*.env"}, "access": "deny"},
                    {"path": {"type": "special", "value": {"kind": "project_roots", "subpath": "target"}},
                     "access": "write"},
                    {"path": {"type": "special", "value": {"kind": "tmpdir"}}, "access": "read"},
                    {"path": {"type": "special", "value": {"kind": "root"}}, "access": "read"}
                ]
            }}
        });
        let opened = open(&cx(&id), PERMISSIONS_APPROVAL, &params).unwrap();
        let RequestPayload::Approval { entries, .. } = &opened.request.payload else {
            unreachable!()
        };
        assert_eq!(
            entries,
            &[
                "Scan glob patterns up to 3 levels deep",
                "Write /fixture/cache",
                "Deny files matching **/*.env",
                "Write target in each project root",
                "Read the temporary directory ($TMPDIR)",
                "Read the whole file system (/)",
            ]
        );
        // The grant is exactly what was shown.
        assert_eq!(
            answer(&opened.pending, &option("turn")).unwrap(),
            json!({"permissions": {"fileSystem": params["permissions"]["fileSystem"]}, "scope": "turn"})
        );

        // Legacy lists still show.
        let mut legacy = params.clone();
        legacy["permissions"]["fileSystem"] = json!({"read": ["/a"], "write": ["/b"]});
        let opened = open(&cx(&id), PERMISSIONS_APPROVAL, &legacy).unwrap();
        let RequestPayload::Approval { entries, .. } = &opened.request.payload else {
            unreachable!()
        };
        assert_eq!(entries, &["Read /a", "Write /b"]);

        // An entry kind, access mode or field Codeg can't show: not opened,
        // so the driver declines it.
        for unshown in [
            json!({"path": {"type": "special", "value": {"kind": "unknown", "path": ":x", "subpath": null}},
                   "access": "write"}),
            json!({"path": {"type": "path", "path": "/x"}, "access": "execute"}),
            json!({"path": {"type": "volume", "id": "v"}, "access": "read"}),
            json!({"path": {"type": "path", "path": "/x"}, "access": "read", "recursive": false}),
        ] {
            let mut request = params.clone();
            request["permissions"]["fileSystem"]["entries"] = json!([unshown]);
            assert!(
                open(&cx(&id), PERMISSIONS_APPROVAL, &request).is_none(),
                "{unshown}"
            );
            assert_eq!(
                refusal_for(PERMISSIONS_APPROVAL, &request),
                Refusal::Respond(json!({"permissions": {}, "scope": "turn"}))
            );
        }
        let mut new_field = params.clone();
        new_field["permissions"]["macos"] = json!({"accessibility": true});
        assert!(open(&cx(&id), PERMISSIONS_APPROVAL, &new_field).is_none());
    }

    #[test]
    fn command_approvals_show_their_additional_permissions() {
        let id = RpcId::Integer(8);
        let mut params = json!({
            "threadId": "t", "turnId": "u", "itemId": "call_x", "startedAtMs": 1,
            "environmentId": null, "command": "cargo build",
            "additionalPermissions": {"network": {"enabled": true}, "fileSystem": {
                "entries": [{"path": {"type": "path", "path": "/fixture/out"}, "access": "write"}]
            }}
        });
        let opened = open(&cx(&id), COMMAND_APPROVAL, &params).unwrap();
        let RequestPayload::Approval { entries, .. } = &opened.request.payload else {
            unreachable!()
        };
        assert_eq!(entries, &["Network access", "Write /fixture/out"]);
        // Omitted decisions with extra permissions: accept or cancel.
        assert_eq!(option_ids(&opened.request), ["accept", "cancel"]);

        params["additionalPermissions"]["fileSystem"]["entries"] = json!([
            {"path": {"type": "special", "value": {"kind": "unknown", "path": ":y", "subpath": null}},
             "access": "write"}
        ]);
        assert!(open(&cx(&id), COMMAND_APPROVAL, &params).is_none());
        assert_eq!(
            refusal_for(COMMAND_APPROVAL, &params),
            Refusal::Respond(json!({"decision": "cancel"}))
        );
    }

    #[test]
    fn refusals_follow_the_offered_decisions() {
        let id = RpcId::Integer(4);
        let base = json!({
            "threadId": "t", "turnId": "u", "itemId": "call_1", "startedAtMs": 1,
            "environmentId": null, "command": "make"
        });
        let with = |decisions: Value| {
            let mut params = base.clone();
            params["availableDecisions"] = decisions;
            params
        };

        // Only `cancel` offered: cancel, never decline.
        let cancel_only = with(json!(["accept", "cancel"]));
        assert_eq!(
            refusal_for(COMMAND_APPROVAL, &cancel_only),
            Refusal::Respond(json!({"decision": "cancel"}))
        );
        // Omitted: the default set, which has `decline`.
        assert_eq!(
            refusal_for(COMMAND_APPROVAL, &base),
            Refusal::Respond(json!({"decision": "decline"}))
        );

        // No negative decision offered: a JSON-RPC error, and the card can't
        // be declined.
        let accept_only = with(json!(["accept"]));
        assert!(matches!(
            refusal_for(COMMAND_APPROVAL, &accept_only),
            Refusal::Error(_)
        ));
        let opened = open(&cx(&id), COMMAND_APPROVAL, &accept_only).unwrap();
        assert_eq!(option_ids(&opened.request), ["accept"]);
        assert!(matches!(refusal(&opened.pending), Refusal::Error(_)));
        assert!(answer(&opened.pending, &RequestAnswer::Decline { feedback: None }).is_err());

        // An empty list offers nothing: not opened, answered with an error.
        let empty = with(json!([]));
        assert!(open(&cx(&id), COMMAND_APPROVAL, &empty).is_none());
        assert!(matches!(
            refusal_for(COMMAND_APPROVAL, &empty),
            Refusal::Error(_)
        ));
    }

    #[test]
    fn recorded_elicitation_form_round_trips() {
        let exchanges = exchanges("elicitation/wire.ndjson");
        let (asked, answered) = exchanges
            .iter()
            .find(|(asked, _)| asked["method"] == MCP_ELICITATION)
            .expect("the form");
        let opened = open_line(asked);
        let RequestPayload::Form {
            server,
            message,
            fields,
        } = &opened.request.payload
        else {
            panic!("not a form: {:?}", opened.request.payload)
        };
        assert_eq!(server.as_deref(), Some("probe"));
        assert_eq!(message, "Pick a colour");
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].key, "answer");
        assert!(fields[0].required);
        assert_eq!(opened.request.item_id, None);

        let values = BTreeMap::from([("answer".to_owned(), json!("blue"))]);
        let result = answer(&opened.pending, &RequestAnswer::Form { values }).unwrap();
        assert_eq!(&frame(&opened.pending, result), answered);

        // A required field left out, and a field the form doesn't have.
        assert!(answer(
            &opened.pending,
            &RequestAnswer::Form {
                values: BTreeMap::new()
            }
        )
        .is_err());
        let extra = BTreeMap::from([
            ("answer".to_owned(), json!("red")),
            ("other".to_owned(), json!(1)),
        ]);
        assert!(answer(&opened.pending, &RequestAnswer::Form { values: extra }).is_err());
        assert_eq!(
            refusal(&opened.pending),
            Refusal::Respond(json!({"action": "decline", "content": null, "_meta": null}))
        );
    }

    fn form_pending(schema: Value) -> Pending {
        let id = RpcId::Integer(11);
        let params = json!({
            "threadId": "t", "turnId": "u", "serverName": "probe", "environmentId": null,
            "mode": "form", "_meta": null, "message": "Fill in", "requestedSchema": schema
        });
        open(&cx(&id), MCP_ELICITATION, &params).unwrap().pending
    }

    fn submit(pending: &Pending, values: Value) -> Result<Value, DriverError> {
        let values = serde_json::from_value(values).unwrap();
        answer(pending, &RequestAnswer::Form { values })
    }

    #[test]
    fn form_values_must_match_their_declared_type() {
        let pending = form_pending(json!({"type": "object", "properties": {
            "name": {"type": "string", "minLength": 2, "maxLength": 4},
            "count": {"type": "integer", "minimum": 1, "maximum": 3},
            "ratio": {"type": "number"},
            "ok": {"type": "boolean"},
            "colour": {"type": "string", "enum": ["red", "blue"]},
            "tags": {"type": "array", "items": {"enum": ["a", "b"]}, "maxItems": 1}
        }}));
        assert!(submit(
            &pending,
            json!({"name": "abc", "count": 2, "ratio": 0.5, "ok": true, "colour": "red", "tags": ["a"]})
        )
        .is_ok());
        // Optional fields may be left out or null.
        assert!(submit(&pending, json!({"name": null})).is_ok());
        for wrong in [
            json!({"name": 3}),
            json!({"name": "a"}),
            json!({"name": "abcde"}),
            json!({"count": "2"}),
            json!({"count": 2.5}),
            json!({"count": 4}),
            json!({"ratio": true}),
            json!({"ok": "yes"}),
            json!({"colour": "green"}),
            json!({"tags": ["c"]}),
            json!({"tags": ["a", "b"]}),
            json!({"tags": "a"}),
        ] {
            let error = submit(&pending, wrong.clone()).unwrap_err();
            assert!(
                matches!(&error, DriverError::Failed(failure) if failure.class == FailureClass::Request),
                "{wrong}: {error:?}"
            );
        }
    }

    #[test]
    fn url_elicitations_and_tool_call_approvals() {
        let id = RpcId::Integer(5);
        let url = json!({
            "threadId": "t", "turnId": null, "serverName": "auth", "environmentId": null,
            "mode": "url", "_meta": null, "message": "Sign in", "url": "https://example.com/login",
            "elicitationId": "e1"
        });
        let opened = open(&cx(&id), MCP_ELICITATION, &url).unwrap();
        assert!(matches!(opened.request.payload, RequestPayload::Url { .. }));
        assert_eq!(
            answer(&opened.pending, &RequestAnswer::Accept).unwrap(),
            json!({"action": "accept", "content": null, "_meta": null})
        );
        assert!(answer(&opened.pending, &option("accept")).is_err());

        let mut not_web = url.clone();
        not_web["url"] = json!("file:///etc/passwd");
        assert!(open(&cx(&id), MCP_ELICITATION, &not_web).is_none());

        let tool = json!({
            "threadId": "t", "turnId": "u", "serverName": "codeg", "environmentId": null,
            "mode": "form", "message": "Run ask_user?",
            "requestedSchema": {"type": "object", "properties": {}},
            "_meta": {"codex_approval_kind": "mcp_tool_call", "tool_name": "ask_user", "persist": ["session"]}
        });
        let opened = open(&cx(&id), MCP_ELICITATION, &tool).unwrap();
        let RequestPayload::Approval { title, .. } = &opened.request.payload else {
            panic!("not an approval")
        };
        assert_eq!(title, "Allow codeg to run tool \"ask_user\"?");
        assert_eq!(
            option_ids(&opened.request),
            ["accept", "acceptForSession", "cancel"]
        );
        assert_eq!(
            answer(&opened.pending, &option("acceptForSession")).unwrap(),
            json!({"action": "accept", "content": {}, "_meta": {"persist": "session"}})
        );
        assert!(answer(&opened.pending, &option("acceptAlways")).is_err());
        assert_eq!(
            tool_call_allowance(&opened.pending),
            Some(&json!({"action": "accept", "content": {}, "_meta": null}))
        );

        // A server's own yes-or-no question is the user's to answer.
        let mut own = tool.clone();
        own["_meta"] = Value::Null;
        let opened = open(&cx(&id), MCP_ELICITATION, &own).unwrap();
        assert_eq!(tool_call_allowance(&opened.pending), None);
    }

    #[test]
    fn user_input_questions() {
        let id = RpcId::Integer(6);
        let params = json!({
            "threadId": "t", "turnId": "u", "itemId": "call_ask", "isBlocking": true,
            "autoResolutionMs": null,
            "questions": [
                {"id": "color", "header": "Colour", "question": "Which colour?", "isOther": true,
                 "isSecret": false, "options": [{"label": "Red", "description": "warm"}]},
                {"id": "key", "header": "", "question": "Your API key?", "isOther": false,
                 "isSecret": true, "options": null}
            ]
        });
        let opened = open(&cx(&id), USER_INPUT, &params).unwrap();
        assert!(!opened.request.outlives_turn);
        let RequestPayload::Question { questions } = &opened.request.payload else {
            panic!("not a question")
        };
        assert_eq!(questions.len(), 2);
        assert!(questions[0].allow_other);
        assert!(questions[1].is_secret);
        assert!(questions[1].allow_other, "a question without choices takes text");

        let answers = RequestAnswer::Answers {
            answers: vec![QuestionReply {
                question_id: "color".to_owned(),
                labels: vec!["Red".to_owned()],
            }],
        };
        assert_eq!(
            answer(&opened.pending, &answers).unwrap(),
            json!({"answers": {"color": {"answers": ["Red"]}}})
        );
        let unknown = RequestAnswer::Answers {
            answers: vec![QuestionReply {
                question_id: "nope".to_owned(),
                labels: vec!["x".to_owned()],
            }],
        };
        assert!(answer(&opened.pending, &unknown).is_err());
        assert_eq!(refusal(&opened.pending), Refusal::Respond(json!({"answers": {}})));

        // "Other" allowed: free text, but still a single answer.
        let reply = |id: &str, labels: &[&str]| RequestAnswer::Answers {
            answers: vec![QuestionReply {
                question_id: id.to_owned(),
                labels: labels.iter().map(|label| (*label).to_owned()).collect(),
            }],
        };
        assert!(answer(&opened.pending, &reply("color", &["Teal"])).is_ok());
        assert!(answer(&opened.pending, &reply("color", &["Red", "Teal"])).is_err());

        // No "Other": exactly one listed option.
        let mut closed = params.clone();
        closed["questions"][0]["isOther"] = json!(false);
        let opened = open(&cx(&id), USER_INPUT, &closed).unwrap();
        assert!(answer(&opened.pending, &reply("color", &["Red"])).is_ok());
        assert!(answer(&opened.pending, &reply("color", &["Teal"])).is_err());
        assert!(answer(&opened.pending, &reply("color", &["Red", "Red"])).is_err());

        let mut background = params.clone();
        background["isBlocking"] = json!(false);
        assert!(
            open(&cx(&id), USER_INPUT, &background)
                .unwrap()
                .request
                .outlives_turn
        );
    }

    #[test]
    fn async_questions_are_answered_by_a_message() {
        let item: AgentMessageItem = serde_json::from_value(json!({
            "id": "msg_1", "text": "", "phase": null, "delivery": "async",
            "questions": [{"title": "Deploy now?", "options": ["Yes", "No"]}]
        }))
        .unwrap();
        let cx = RequestCx {
            rpc_id: None,
            generation: 1,
            segment: "s0",
            thread_id: "thread-fixture",
            turn_id: None,
        };
        let opened = open_async_questions(&cx, ItemId::new("s0:codex:t:u:m:1"), &item).unwrap();
        assert!(opened.pending.is_message());
        assert!(opened.request.outlives_turn);
        assert_eq!(opened.request.response_route, ResponseRoute::Message);
        let reply = answer(
            &opened.pending,
            &RequestAnswer::Answers {
                answers: vec![QuestionReply {
                    question_id: "q0".to_owned(),
                    labels: vec!["Yes".to_owned()],
                }],
            },
        )
        .unwrap();
        assert_eq!(
            reply,
            Value::String(
                "<send_user_message_question_reply>\n\
                 [{\"questionItemId\":\"[\\\"request_user_input_async\\\",\\\"msg_1\\\",0]\",\
                 \"question\":\"Deploy now?\",\"answer\":\"Yes\"}]\n\
                 </send_user_message_question_reply>"
                    .to_owned()
            )
        );
        assert_eq!(refusal(&opened.pending), Refusal::Nothing);
        // The same call id in another turn is another form.
        let again = open_async_questions(&cx, ItemId::new("s0:codex:t:u2:m:0"), &item).unwrap();
        assert_ne!(again.request.request_id, opened.request.request_id);
        // A single answer per question.
        assert!(answer(
            &opened.pending,
            &RequestAnswer::Answers {
                answers: vec![QuestionReply {
                    question_id: "q0".to_owned(),
                    labels: vec!["Yes".to_owned(), "No".to_owned()],
                }],
            },
        )
        .is_err());

        let plain: AgentMessageItem =
            serde_json::from_value(json!({"id": "msg_2", "text": "hi", "phase": null})).unwrap();
        assert!(open_async_questions(&cx, ItemId::new("x"), &plain).is_none());
    }

    #[test]
    fn a_plan_review_is_answered_by_a_message() {
        let cx = RequestCx {
            rpc_id: None,
            generation: 1,
            segment: "s0",
            thread_id: "thread-1",
            turn_id: Some(TurnId::new("t1")),
        };
        let Opened { request, pending } =
            open_plan_review(&cx, ItemId::new("plan-item"), "plan-1", "# Plan");
        assert!(request.outlives_turn);
        assert_eq!(option_ids(&request), [IMPLEMENT_PLAN, REVISE_PLAN]);
        assert!(pending.is_message() && pending.is_plan_review());
        assert_eq!(refusal(&pending), Refusal::Nothing);

        let approve = option(IMPLEMENT_PLAN);
        assert!(pending.implements_plan(&approve));
        assert_eq!(answer(&pending, &approve).unwrap(), json!(PLAN_APPROVED));
        let revise = RequestAnswer::Option {
            option_id: REVISE_PLAN.to_owned(),
            feedback: Some(" Smaller steps ".to_owned()),
        };
        assert!(!pending.implements_plan(&revise));
        assert_eq!(answer(&pending, &revise).unwrap(), json!("Smaller steps"));
        let decline = RequestAnswer::Decline { feedback: None };
        assert_eq!(answer(&pending, &decline).unwrap(), Value::Null);
        assert!(answer(&pending, &option("yolo")).is_err());
    }

    #[test]
    fn unknown_requests_are_not_opened_and_have_refusals() {
        let id = RpcId::Integer(1);
        assert!(open(&cx(&id), "item/tool/call", &json!({})).is_none());
        assert!(matches!(
            refusal_for("item/tool/call", &json!({})),
            Refusal::Error(error) if error.code == RpcError::METHOD_NOT_FOUND
        ));
        let command = json!({
            "threadId": "t", "turnId": "u", "itemId": "c", "startedAtMs": 1,
            "environmentId": null
        });
        for (method, params) in [
            (COMMAND_APPROVAL, command),
            (FILE_CHANGE_APPROVAL, json!({})),
            (PERMISSIONS_APPROVAL, json!({})),
            (USER_INPUT, json!({})),
            (MCP_ELICITATION, json!({})),
        ] {
            assert!(
                matches!(refusal_for(method, &params), Refusal::Respond(_)),
                "{method}"
            );
        }
    }
}
