//! zcode driver: `requests`. What ZCode asks the user.
//!
//! Everything it asks is in the main conversation's state
//! ([`State::pending`](super::types::State::pending)), a sub-agent's requests at
//! any depth too, and is answered there. An entry goes when it has its answer,
//! whoever gave it, or needs none any more; that, and not ZCode's answer to the
//! reply, says that a request is over: ZCode accepts a reply also when it does
//! nothing with it.
//!
//! - A permission is an approval of the tool call it names. ZCode's options go
//!   along as they are, `full_access_option` too. A refusal with the user's words
//!   lets the agent go on.
//! - A user input is a question, or the agent's plan (`ExitPlanMode`): that is an
//!   approval, whose refusal with words asks for another plan and whose refusal
//!   without ends the turn.
//! - A permission for one of codeg-mcp's tools that need no approval is given by
//!   itself. It is asked when that changed nothing.
//! - What waits for nobody (`workspaceHookReview`) isn't shown. Anything else
//!   Codeg doesn't know is declined, so that the turn goes on.
//!
//! A request's id is ZCode's: the same whenever the state is told again, so what
//! waits already is known. One that is asked again, since the answer to it
//! didn't fit, didn't arrive or changed nothing, has an id of its own: the broker
//! has an answer to the first, or is delivering it.

use codeg_history::parsers::zcode::rows::PLAN_TOOL;
use codeg_protocol::acp::question::{QuestionOption, QuestionSpec, MAX_HEADER_CHARS};
use codeg_protocol::agent::{
    ApprovalOption, ApprovalSubject, CancelCause, Failure, FailureClass, IntentAction,
    IntentScope, ItemId, OptionIntent, Request, RequestAnswer, RequestId, RequestPayload,
    ResponseRoute, TurnId,
};
use serde_json::{Map, Value};

use super::items::Out;
use super::transport::{ApiResult, ZCodeApi};
use super::types::{
    new_command_id, AskedQuestion, Command, InteractionAction, InteractionAnswer,
    InteractionPayload, PendingInteraction, PermissionAsk, PermissionOption, PermissionOptionKind,
    UserInputAsk,
};
use crate::acp::question::synthesize_header;
use crate::driver::DriverError;
use crate::drivers::{CODEG_MCP_AUTO_ALLOWED, CODEG_MCP_SERVER};

/// Options by ZCode's names for them.
const ALLOW_ONCE: &str = "allowOnce";
const ALLOW_SESSION: &str = "allowSession";
const DENY: &str = "deny";
/// Codeg's names for what becomes of a plan. ZCode's for an approved one is that of
/// a permission, and it has no option for a refused one.
const START_CODING: &str = "startCoding";
const KEEP_PLANNING: &str = "keepPlanning";
/// The tool whose name an MCP server's question comes under.
const MCP_ELICITATION: &str = "McpElicitation";
/// The one option of a question that has none: whatever is typed answers it.
const FREE_TEXT_OPTION: &str = "__zcode_free_text__";
/// Something to look at, on a page Codeg doesn't have.
const HOOK_REVIEW: &str = "workspaceHookReview";

/// An answer on its way to ZCode.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    /// Its command's id: sent again, it is still the same answer.
    pub command_id: String,
    pub interaction_id: String,
    pub answer: InteractionAnswer,
}

impl Reply {
    pub fn new(interaction_id: &str, answer: InteractionAnswer) -> Self {
        Self {
            command_id: new_command_id(),
            interaction_id: interaction_id.to_owned(),
            answer,
        }
    }

    /// Send it to `session`, the conversation's own.
    pub async fn send(&self, api: &dyn ZCodeApi, session: &str) -> ApiResult<()> {
        let resolve = Command::ResolveInteraction {
            interaction_id: self.interaction_id.clone(),
            answer: self.answer.clone(),
        };
        api.command(Some(session), &self.command_id, &resolve, None)
            .await?;
        Ok(())
    }
}

/// An answer that isn't taken. The broker has to hear of the `error`: it takes
/// any other for delivered, and publishes and keeps what it said.
#[derive(Debug)]
pub struct NotTaken {
    pub error: DriverError,
    /// The same is asked again, under another id: nothing when the request
    /// doesn't wait for an answer.
    pub again: Vec<Out>,
}

/// Where in the conversation a request belongs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestCx {
    pub turn_id: Option<TurnId>,
    /// The tool call that asks, in whatever conversation.
    pub item_id: Option<ItemId>,
    /// The end of the turn doesn't withdraw it: background work asks.
    pub outlives_turn: bool,
}

/// The requests that wait for an answer.
#[derive(Debug, Default)]
pub struct Requests {
    waiting: Vec<Waiting>,
    /// Those that were declined, by ZCode's ids, for as long as it asks them.
    declined: Vec<String>,
    /// How many ids of their own were given out.
    own_ids: u64,
    /// codeg-mcp is one of the conversation's MCP servers. When it isn't, a server
    /// of that name is somebody else's.
    pub has_codeg_mcp: bool,
}

/// A request ZCode waits for.
#[derive(Debug)]
struct Waiting {
    /// What the broker knows it by, now.
    id: RequestId,
    cx: RequestCx,
    answer: Answer,
    asked: PendingInteraction,
    payload: RequestPayload,
}

/// How far the answer to a request is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Awaited,
    /// Given: on its way, or accepted, and ZCode hasn't dropped the request yet.
    Given,
}

impl Waiting {
    fn is_at(&self, id: &RequestId, answer: Answer) -> bool {
        self.id == *id && self.answer == answer
    }

    /// It as it is asked now.
    fn open(&self) -> Out {
        Out::Open(Request {
            request_id: self.id.clone(),
            turn_id: self.cx.turn_id.clone(),
            item_id: self.cx.item_id.clone(),
            response_route: ResponseRoute::Live,
            outlives_turn: self.cx.outlives_turn,
            payload: self.payload.clone(),
        })
    }

    /// The same, under the `count`th id of its own (module docs).
    fn open_again(&mut self, count: u64) -> Out {
        let native_id = &self.asked.interaction_id;
        self.id = RequestId::new(format!("{native_id}:{count}"));
        self.answer = Answer::Awaited;
        self.open()
    }
}

impl Requests {
    /// `pending` is what ZCode asks now, all of it: those that are new are opened,
    /// each with its `cx`, and those that are gone withdrawn, unless Codeg's answer
    /// is why.
    pub fn told(
        &mut self,
        pending: &[PendingInteraction],
        cx: impl Fn(&PendingInteraction) -> RequestCx,
    ) -> Vec<Out> {
        let is_asked = |id: &str| pending.iter().any(|asked| asked.interaction_id == id);
        self.declined.retain(|id| is_asked(id));
        let mut outs = self.withdraw(CancelCause::AgentWithdrew, |waiting| {
            !is_asked(&waiting.asked.interaction_id)
        });
        for asked in pending {
            let is_it = |id: &str| id == asked.interaction_id;
            let mut waiting = self.waiting.iter();
            if waiting.any(|known| is_it(&known.asked.interaction_id))
                || self.declined.iter().any(|id| is_it(id))
            {
                continue;
            }
            match payload_of(asked) {
                Ok(payload) => {
                    let mut waiting = Waiting {
                        id: RequestId::new(asked.interaction_id.clone()),
                        cx: cx(asked),
                        answer: Answer::Awaited,
                        asked: asked.clone(),
                        payload,
                    };
                    let allowed = if self.has_codeg_mcp {
                        allowance(asked)
                    } else {
                        None
                    };
                    match allowed {
                        Some(reply) => {
                            waiting.answer = Answer::Given;
                            outs.push(Out::Reply(reply));
                        }
                        None => outs.push(waiting.open()),
                    }
                    self.waiting.push(waiting);
                }
                Err(NotAskable::ForNobody) => {}
                Err(NotAskable::Declined { name }) => {
                    self.declined.push(asked.interaction_id.clone());
                    let answer = InteractionAnswer {
                        option_id: Some(DENY.to_owned()),
                        action: Some(InteractionAction::Decline),
                        ..InteractionAnswer::default()
                    };
                    outs.push(Out::Reply(Reply::new(&asked.interaction_id, answer)));
                    outs.push(Out::Declined { name });
                }
            }
        }
        outs
    }

    /// The user's answer: the reply to send. One that doesn't fit is asked for
    /// again.
    pub fn answer(&mut self, id: &RequestId, answer: &RequestAnswer) -> Result<Vec<Out>, NotTaken> {
        let mut waiting = self.waiting.iter_mut();
        let Some(waiting) = waiting.find(|waiting| waiting.is_at(id, Answer::Awaited)) else {
            return Err(NotTaken {
                error: DriverError::UnknownRequest(id.clone()),
                again: Vec::new(),
            });
        };
        match answer_of(&waiting.asked.payload, answer) {
            Ok(answer) => {
                waiting.answer = Answer::Given;
                let reply = Reply::new(&waiting.asked.interaction_id, answer);
                Ok(vec![Out::Reply(reply)])
            }
            Err(error) => {
                self.own_ids += 1;
                Err(NotTaken {
                    error,
                    again: vec![waiting.open_again(self.own_ids)],
                })
            }
        }
    }

    /// Whether `id` has its answer, and ZCode asks it still.
    pub fn is_answered(&self, id: &RequestId) -> bool {
        self.waiting.iter().any(|waiting| waiting.is_at(id, Answer::Given))
    }

    /// The answer to `id` didn't arrive, or ZCode did nothing with it: asked again
    /// when it still waits.
    pub fn undelivered(&mut self, id: &RequestId) -> Vec<Out> {
        let mut waiting = self.waiting.iter_mut();
        let Some(waiting) = waiting.find(|waiting| waiting.is_at(id, Answer::Given)) else {
            return Vec::new();
        };
        self.own_ids += 1;
        vec![waiting.open_again(self.own_ids)]
    }

    /// None of them can be answered any more.
    pub fn withdraw_all(&mut self, cause: CancelCause) -> Vec<Out> {
        self.declined.clear();
        self.withdraw(cause, |_| true)
    }

    /// Forgets those that are `over`. One whose answer is on its way isn't
    /// withdrawn: how that went is known when it arrives.
    fn withdraw(&mut self, cause: CancelCause, over: impl Fn(&Waiting) -> bool) -> Vec<Out> {
        let mut outs = Vec::new();
        self.waiting.retain(|waiting| {
            let over = over(waiting);
            if over && waiting.answer == Answer::Awaited {
                outs.push(Out::Withdraw {
                    request_id: waiting.id.clone(),
                    cause,
                });
            }
            !over
        });
        outs
    }
}

/// Why something ZCode asks isn't shown.
enum NotAskable {
    ForNobody,
    /// Codeg has no card for it.
    Declined {
        name: String,
    },
}

fn payload_of(asked: &PendingInteraction) -> Result<RequestPayload, NotAskable> {
    match &asked.payload {
        InteractionPayload::Permission(ask) => Ok(approval(ask)),
        InteractionPayload::UserInput(ask) if is_plan(ask) => Ok(plan_approval(ask)),
        InteractionPayload::UserInput(ask) if ask.questions.is_empty() => {
            let name = ask.tool_name.clone().and_then(some_text);
            Err(NotAskable::Declined {
                name: name.unwrap_or_else(|| "userInput".to_owned()),
            })
        }
        InteractionPayload::UserInput(ask) => Ok(RequestPayload::Question {
            questions: ask
                .questions
                .iter()
                .enumerate()
                .map(|(at, question)| shown_question(ask, at, question))
                .collect(),
        }),
        InteractionPayload::Unknown { kind } if kind == HOOK_REVIEW => Err(NotAskable::ForNobody),
        InteractionPayload::Unknown { kind } => Err(NotAskable::Declined { name: kind.clone() }),
    }
}

/// What ZCode is told for the user's `answer` to `asked`.
fn answer_of(
    asked: &InteractionPayload,
    answer: &RequestAnswer,
) -> Result<InteractionAnswer, DriverError> {
    match asked {
        InteractionPayload::Permission(ask) => permission_answer(ask, answer),
        InteractionPayload::UserInput(ask) if is_plan(ask) => plan_answer(answer),
        InteractionPayload::UserInput(ask) => question_answer(ask, answer),
        // Never asked.
        InteractionPayload::Unknown { .. } => Err(invalid("this can't be answered")),
    }
}

/// An answer the request can't take: nothing is sent, and it is asked again.
fn invalid(message: impl Into<String>) -> DriverError {
    DriverError::failed(Failure::new(FailureClass::Request, message))
}

fn some_text(text: String) -> Option<String> {
    (!text.trim().is_empty()).then_some(text)
}

// ---------------------------------------------------------------------------
// Permissions
// ---------------------------------------------------------------------------

/// All the options of a permission, a refusal last.
fn options_of(ask: &PermissionAsk) -> Vec<&PermissionOption> {
    let (denials, others): (Vec<_>, Vec<_>) = ask
        .options
        .iter()
        .partition(|option| option.kind == PermissionOptionKind::Deny);
    others
        .into_iter()
        .chain(&ask.full_access_option)
        .chain(denials)
        .collect()
}

fn approval(ask: &PermissionAsk) -> RequestPayload {
    let named = ["command", "file_path", "path", "url", "pattern"];
    let mut named = named.iter().filter_map(|key| ask.detail[*key].as_str());
    let title = match named.find(|value| !value.trim().is_empty()) {
        Some(value) => format!("{}: {value}", ask.tool_name),
        None => ask.tool_name.clone(),
    };
    let option = |option: &PermissionOption| {
        let rules = rules_of(option);
        ApprovalOption {
            option_id: option.option_id.clone(),
            label: option.label.clone(),
            description: rules.clone(),
            intent: intent_of(ask, option),
            target_mode: None,
            subject: rules,
        }
    };
    RequestPayload::Approval {
        subject: ApprovalSubject::Tool,
        title,
        detail: some_text(ask.summary.clone()),
        path: None,
        entries: Vec::new(),
        options: options_of(ask).into_iter().map(option).collect(),
    }
}

fn intent_of(ask: &PermissionAsk, option: &PermissionOption) -> Option<OptionIntent> {
    let (action, scope) = match option.kind {
        // It denies for a client that doesn't know it.
        _ if ask.full_access_option.as_ref() == Some(option) => {
            (IntentAction::Allow, IntentScope::Session)
        }
        PermissionOptionKind::AllowOnce => (IntentAction::Allow, IntentScope::Once),
        PermissionOptionKind::AllowAlways if option.option_id == ALLOW_SESSION => {
            (IntentAction::Allow, IntentScope::Session)
        }
        PermissionOptionKind::AllowAlways => (IntentAction::Allow, IntentScope::Always),
        PermissionOptionKind::Deny => (IntentAction::Reject, IntentScope::Once),
        PermissionOptionKind::Custom | PermissionOptionKind::Unknown => {
            match option.response.as_ref()?["decision"].as_str()? {
                "allow" => (IntentAction::Allow, IntentScope::Once),
                "deny" => (IntentAction::Reject, IntentScope::Once),
                _ => return None,
            }
        }
    };
    Some(OptionIntent { action, scope })
}

/// The reply that allows, this once, one of codeg-mcp's tools that need no
/// approval ([`CODEG_MCP_AUTO_ALLOWED`]); `None` when `asked` is about another.
fn allowance(asked: &PendingInteraction) -> Option<Reply> {
    let InteractionPayload::Permission(ask) = &asked.payload else {
        return None;
    };
    let tool = ask.tool_name.strip_prefix("mcp__")?;
    let tool = tool.strip_prefix(CODEG_MCP_SERVER)?.strip_prefix("__")?;
    if !CODEG_MCP_AUTO_ALLOWED.contains(&tool) {
        return None;
    }
    let mut options = ask.options.iter();
    let once = options.find(|option| option.kind == PermissionOptionKind::AllowOnce)?;
    let answer = InteractionAnswer {
        option_id: Some(once.option_id.clone()),
        ..InteractionAnswer::default()
    };
    Some(Reply::new(&asked.interaction_id, answer))
}

/// What an "always" allows from then on, like `Bash(npm test)`.
fn rules_of(option: &PermissionOption) -> Option<String> {
    let updates = option.response.as_ref()?["permissionUpdates"].as_array()?;
    let rules: Vec<String> = updates
        .iter()
        .filter_map(|update| update["rules"].as_array())
        .flatten()
        .filter_map(|rule| {
            let tool = rule["toolName"].as_str()?;
            Some(match rule["ruleContent"].as_str() {
                Some(content) => format!("{tool}({content})"),
                None => tool.to_owned(),
            })
        })
        .collect();
    some_text(rules.join(", "))
}

fn permission_answer(
    ask: &PermissionAsk,
    answer: &RequestAnswer,
) -> Result<InteractionAnswer, DriverError> {
    let options = options_of(ask);
    let (option_id, words) = match answer {
        RequestAnswer::Decline { feedback } => {
            let mut denials = options.iter();
            let denial = denials.find(|option| option.kind == PermissionOptionKind::Deny);
            let id = denial.map_or(DENY, |option| option.option_id.as_str());
            (id.to_owned(), feedback)
        }
        RequestAnswer::Option {
            option_id,
            feedback,
        } if options.iter().any(|option| option.option_id == *option_id) => {
            (option_id.clone(), feedback)
        }
        RequestAnswer::Option { option_id, .. } => {
            return Err(invalid(format!("this request has no option {option_id}")));
        }
        _ => return Err(invalid("a permission is answered with one of its options")),
    };
    Ok(InteractionAnswer {
        option_id: Some(option_id),
        free_text: words.clone().and_then(some_text),
        ..InteractionAnswer::default()
    })
}

// ---------------------------------------------------------------------------
// Plans
// ---------------------------------------------------------------------------

fn is_plan(ask: &UserInputAsk) -> bool {
    ask.tool_name.as_deref() == Some(PLAN_TOOL)
}

fn plan_approval(ask: &UserInputAsk) -> RequestPayload {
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
    let plan = ask.input.as_ref().and_then(|input| input["plan"].as_str());
    RequestPayload::Approval {
        subject: ApprovalSubject::Plan,
        title: "Ready to code?".to_owned(),
        detail: plan.map(str::to_owned).and_then(some_text),
        path: None,
        entries: Vec::new(),
        options: vec![
            option(START_CODING, "Yes, start coding", IntentAction::Allow),
            option(KEEP_PLANNING, "No, keep planning", IntentAction::Reject),
        ],
    }
}

fn plan_answer(answer: &RequestAnswer) -> Result<InteractionAnswer, DriverError> {
    let words = match answer {
        RequestAnswer::Option { option_id, .. } if option_id == START_CODING => {
            return Ok(InteractionAnswer {
                option_id: Some(ALLOW_ONCE.to_owned()),
                ..InteractionAnswer::default()
            });
        }
        RequestAnswer::Option {
            option_id,
            feedback,
        } if option_id == KEEP_PLANNING => feedback,
        RequestAnswer::Decline { feedback } => feedback,
        RequestAnswer::Option { option_id, .. } => {
            return Err(invalid(format!("this request has no option {option_id}")));
        }
        _ => return Err(invalid("a plan is approved or not")),
    };
    Ok(match words.clone().and_then(some_text) {
        Some(words) => InteractionAnswer {
            free_text: Some(words),
            ..InteractionAnswer::default()
        },
        None => decline(),
    })
}

fn decline() -> InteractionAnswer {
    InteractionAnswer {
        action: Some(InteractionAction::Decline),
        ..InteractionAnswer::default()
    }
}

// ---------------------------------------------------------------------------
// Questions
// ---------------------------------------------------------------------------

/// What the question at `at` is answered under. Its text, which ZCode knows it
/// by, may be a long one.
fn question_id(at: usize) -> String {
    format!("q{at}")
}

fn shown_question(ask: &UserInputAsk, at: usize, asked: &AskedQuestion) -> QuestionSpec {
    let options: Vec<QuestionOption> = asked
        .options
        .iter()
        .filter(|option| option.value != FREE_TEXT_OPTION)
        .map(|option| QuestionOption {
            label: option.label.clone(),
            description: option.description.clone().unwrap_or_default(),
        })
        .collect();
    let header = asked.header.trim();
    let header = if header.is_empty() {
        synthesize_header(&asked.question)
    } else if header.chars().count() > MAX_HEADER_CHARS {
        synthesize_header(header)
    } else {
        header.to_owned()
    };
    QuestionSpec {
        id: question_id(at),
        question: asked.question.clone(),
        header,
        multi_select: asked.multi_select,
        allow_other: options.is_empty() || takes_words(ask),
        options,
        is_secret: ask.sensitive,
    }
}

/// Whether the user may write something else than an option says. An MCP server
/// has a type for each of its fields.
fn takes_words(ask: &UserInputAsk) -> bool {
    ask.free_text && ask.tool_name.as_deref() != Some(MCP_ELICITATION)
}

/// One without a label is left out: ZCode takes that for no answer.
fn question_answer(
    ask: &UserInputAsk,
    answer: &RequestAnswer,
) -> Result<InteractionAnswer, DriverError> {
    let replies = match answer {
        RequestAnswer::Answers { answers } => answers,
        RequestAnswer::Decline { .. } => return Ok(decline()),
        _ => return Err(invalid("a question is answered with an answer")),
    };
    let mut answers = Map::new();
    for reply in replies {
        let id = &reply.question_id;
        let mut questions = ask.questions.iter().enumerate();
        let Some((at, asked)) = questions.find(|(at, _)| question_id(*at) == *id) else {
            return Err(invalid(format!("there is no question {id}")));
        };
        let shown = shown_question(ask, at, asked);
        let mut values = Vec::new();
        for label in reply.labels.iter().filter(|label| !label.trim().is_empty()) {
            let mut options = asked.options.iter();
            match options.find(|option| option.label == *label) {
                Some(option) if option.value != FREE_TEXT_OPTION => {
                    values.push(Value::String(option.value.clone()));
                }
                _ if shown.allow_other => values.push(Value::String(label.clone())),
                _ => return Err(invalid(format!("{label} is none of the options"))),
            }
        }
        let value = match values.len() {
            0 => continue,
            1 if !asked.multi_select => values.remove(0),
            _ if !asked.multi_select => {
                return Err(invalid(format!("{} takes one answer", shown.header)));
            }
            _ => Value::Array(values),
        };
        answers.insert(asked.question.clone(), value);
    }
    let content = Map::from_iter([("answers".to_owned(), Value::Object(answers))]);
    Ok(InteractionAnswer {
        action: Some(InteractionAction::Accept),
        content: Some(content),
        ..InteractionAnswer::default()
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use codeg_protocol::agent::QuestionReply;
    use serde_json::json;

    use super::*;
    use crate::drivers::zcode::scripted::ScriptedServer;
    use crate::drivers::zcode::transport::ApiError;

    fn pending(id: &str, payload: Value) -> PendingInteraction {
        let asked = json!({ "interactionId": id, "createdAt": 1, "payload": payload });
        serde_json::from_value(asked).unwrap()
    }

    fn permission(id: &str) -> PendingInteraction {
        let rules = json!([{ "toolName": "Bash", "ruleContent": "touch a.txt" }]);
        let updates = json!([{ "type": "addRules", "behavior": "allow", "rules": rules }]);
        pending(
            id,
            json!({
                "kind": "permission",
                "toolCallId": "toolu_1",
                "toolName": "Bash",
                "summary": "High risk tools require explicit approval",
                "detail": { "command": "touch a.txt" },
                "freeText": true,
                "fullAccessOption": {
                    "optionId": "fullAccess", "label": "Full access", "kind": "custom",
                    "response": { "decision": "deny" },
                },
                "options": [
                    { "optionId": "allowOnce", "label": "Allow once", "kind": "allowOnce" },
                    {
                        "optionId": "allowAlways",
                        "label": "Always allow in this project",
                        "kind": "allowAlways",
                        "response": { "decision": "allow", "permissionUpdates": updates },
                    },
                    { "optionId": "deny", "label": "Deny", "kind": "deny" },
                ],
            }),
        )
    }

    fn question(id: &str) -> PendingInteraction {
        let option = |value: &str| json!({ "value": value, "label": value.to_uppercase() });
        pending(
            id,
            json!({
                "kind": "userInput",
                "toolName": "AskUserQuestion",
                "toolCallId": "toolu_2",
                "freeText": true,
                "questions": [
                    { "question": "Which one?", "options": [option("a"), option("b")] },
                    {
                        "question": "Which colours?",
                        "header": "The colours of it",
                        "multiSelect": true,
                        "options": [option("red"), option("blue")],
                    },
                ],
            }),
        )
    }

    fn plan(id: &str) -> PendingInteraction {
        pending(
            id,
            json!({
                "kind": "userInput",
                "prompt": "Tool ExitPlanMode requires user interaction",
                "toolName": "ExitPlanMode",
                "toolCallId": "toolu_3",
                "input": { "plan": "# Plan" },
                "questions": [{ "question": "Tool ExitPlanMode requires user interaction" }],
            }),
        )
    }

    fn told(requests: &mut Requests, pending: &[PendingInteraction]) -> Vec<Out> {
        requests.told(pending, |_| RequestCx::default())
    }

    /// The only one of `outs`, a request that is opened.
    fn opened(outs: Vec<Out>) -> Request {
        match <[Out; 1]>::try_from(outs) {
            Ok([Out::Open(request)]) => request,
            other => panic!("{other:?} isn't a request"),
        }
    }

    /// What ZCode is told for `answer` to `asked`.
    fn sent(asked: PendingInteraction, answer: &RequestAnswer) -> Value {
        let mut requests = Requests::default();
        let request = opened(told(&mut requests, &[asked]));
        let outs = requests.answer(&request.request_id, answer).unwrap();
        let [Out::Reply(reply)] = outs.as_slice() else {
            panic!("{outs:?} isn't a reply");
        };
        serde_json::to_value(&reply.answer).unwrap()
    }

    fn option(id: &str, words: Option<&str>) -> RequestAnswer {
        RequestAnswer::Option {
            option_id: id.to_owned(),
            feedback: words.map(str::to_owned),
        }
    }

    fn answers(replies: &[(&str, &[&str])]) -> RequestAnswer {
        let reply = |(id, labels): &(&str, &[&str])| QuestionReply {
            question_id: (*id).to_owned(),
            labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        };
        RequestAnswer::Answers {
            answers: replies.iter().map(reply).collect(),
        }
    }

    #[test]
    fn a_permission_has_zcodes_options_and_says_what_always_allows() {
        let mut requests = Requests::default();
        let cx = RequestCx {
            turn_id: Some(TurnId::new("t1")),
            item_id: Some(ItemId::new("call")),
            outlives_turn: true,
        };
        let request = opened(requests.told(&[permission("perm_1")], |_| cx.clone()));
        assert_eq!(request.request_id, RequestId::new("perm_1"));
        assert_eq!(request.turn_id, cx.turn_id);
        assert_eq!(request.item_id, cx.item_id);
        assert!(request.outlives_turn);
        let RequestPayload::Approval {
            subject,
            title,
            detail,
            options,
            ..
        } = request.payload
        else {
            panic!("it is an approval");
        };
        assert_eq!(subject, ApprovalSubject::Tool);
        assert_eq!(title, "Bash: touch a.txt");
        let why = "High risk tools require explicit approval";
        assert_eq!(detail.as_deref(), Some(why));
        let shown: Vec<_> = options
            .iter()
            .map(|option| {
                let intent = option.intent.unwrap();
                let id = option.option_id.as_str();
                (id, intent.action, intent.scope, option.subject.as_deref())
            })
            .collect();
        let (allow, reject) = (IntentAction::Allow, IntentAction::Reject);
        assert_eq!(
            shown,
            [
                ("allowOnce", allow, IntentScope::Once, None),
                (
                    "allowAlways",
                    allow,
                    IntentScope::Always,
                    Some("Bash(touch a.txt)")
                ),
                ("fullAccess", allow, IntentScope::Session, None),
                ("deny", reject, IntentScope::Once, None),
            ]
        );
    }

    #[test]
    fn a_permission_is_answered_with_an_option_and_a_refusals_words() {
        let of = |answer: RequestAnswer| sent(permission("perm_1"), &answer);
        assert_eq!(
            of(option("fullAccess", None)),
            json!({ "optionId": "fullAccess" })
        );
        let refused = json!({ "optionId": "deny", "freeText": "Use rg" });
        assert_eq!(of(option("deny", Some("Use rg"))), refused);
        let feedback = Some("Use rg".to_owned());
        assert_eq!(of(RequestAnswer::Decline { feedback }), refused);
        let plain = RequestAnswer::Decline { feedback: None };
        assert_eq!(of(plain), json!({ "optionId": "deny" }));
    }

    #[test]
    fn a_questions_answers_are_told_by_its_text_and_the_options_values() {
        let mut requests = Requests::default();
        let request = opened(told(&mut requests, &[question("perm_1")]));
        let RequestPayload::Question { questions } = request.payload else {
            panic!("it is a question");
        };
        let shown: Vec<_> = questions
            .iter()
            .map(|asked| (asked.id.as_str(), asked.header.as_str(), asked.multi_select))
            .collect();
        assert_eq!(shown, [("q0", "Which one?", false), ("q1", "The colours", true)]);

        let answer = answers(&[("q0", &["my own"]), ("q1", &["RED", "BLUE"])]);
        assert_eq!(
            sent(question("perm_1"), &answer),
            json!({
                "action": "accept",
                "content": { "answers": {
                    "Which one?": "my own",
                    "Which colours?": ["red", "blue"],
                }},
            })
        );
        let decline = RequestAnswer::Decline { feedback: None };
        assert_eq!(
            sent(question("perm_1"), &decline),
            json!({ "action": "decline" })
        );
    }

    #[test]
    fn an_mcp_servers_question_takes_what_its_options_say_and_words_when_it_has_none() {
        let asked = |options: Value| {
            let question = json!({ "question": "Sure?", "header": "Sure", "options": options });
            pending(
                "mcp-elicit-1",
                json!({
                    "kind": "userInput", "toolName": "McpElicitation", "freeText": true,
                    "questions": [question],
                }),
            )
        };
        let choices = json!([{ "value": "true", "label": "Yes" }]);
        let words = json!([{ "value": "__zcode_free_text__", "label": "Type your answer" }]);

        let answer = answers(&[("q0", &["Yes"])]);
        let content = |value: &str| {
            json!({ "action": "accept", "content": { "answers": { "Sure?": value } } })
        };
        assert_eq!(sent(asked(choices.clone()), &answer), content("true"));
        let answer = answers(&[("q0", &["Type your answer"])]);
        assert_eq!(sent(asked(words), &answer), content("Type your answer"));

        let mut requests = Requests::default();
        let request = opened(told(&mut requests, &[asked(choices)]));
        let maybe = answers(&[("q0", &["Maybe"])]);
        assert!(requests.answer(&request.request_id, &maybe).is_err());
    }

    #[test]
    fn a_plan_is_approved_sent_back_with_words_or_declined() {
        let mut requests = Requests::default();
        let request = opened(told(&mut requests, &[plan("perm_1")]));
        let RequestPayload::Approval {
            subject,
            detail,
            options,
            ..
        } = request.payload
        else {
            panic!("it is an approval");
        };
        assert_eq!(subject, ApprovalSubject::Plan);
        assert_eq!(detail.as_deref(), Some("# Plan"));
        let ids: Vec<&str> = options.iter().map(|it| it.option_id.as_str()).collect();
        assert_eq!(ids, ["startCoding", "keepPlanning"]);

        let of = |answer: RequestAnswer| sent(plan("perm_1"), &answer);
        assert_eq!(
            of(option("startCoding", None)),
            json!({ "optionId": "allowOnce" })
        );
        let words = json!({ "freeText": "Tests first" });
        assert_eq!(of(option("keepPlanning", Some("Tests first"))), words);
        let feedback = Some("Tests first".to_owned());
        assert_eq!(of(RequestAnswer::Decline { feedback }), words);
        assert_eq!(
            of(option("keepPlanning", None)),
            json!({ "action": "decline" })
        );
    }

    /// The page says these in the user's language (`agent-label-vocabulary`,
    /// whose test reads the same file).
    #[test]
    fn the_options_are_ones_the_page_has_words_for() {
        let options = |asked: PendingInteraction| {
            let payload = opened(told(&mut Requests::default(), &[asked])).payload;
            let RequestPayload::Approval { options, .. } = payload else {
                panic!("it is an approval");
            };
            options
        };
        let mut for_a_session = permission("perm_2");
        let InteractionPayload::Permission(ask) = &mut for_a_session.payload else {
            unreachable!()
        };
        ask.options.retain(|option| option.kind == PermissionOptionKind::AllowAlways);
        ask.options[0].option_id = ALLOW_SESSION.to_owned();
        ask.options[0].label = "Allow for this session".to_owned();
        ask.full_access_option = None;
        let shown: Vec<Value> = [permission("perm_1"), for_a_session, plan("perm_3")]
            .into_iter()
            .flat_map(options)
            .map(|option| {
                json!({
                    "option_id": option.option_id, "label": option.label, "intent": option.intent,
                })
            })
            .collect();
        let worded: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../codeg-protocol/tests/fixtures/approval-options.json"
        )))
        .unwrap();
        assert_eq!(json!(shown), worded["zcode"]["options"]);
    }

    #[test]
    fn an_answer_that_doesnt_fit_puts_the_question_up_again() {
        let mut requests = Requests::default();
        let asked = [question("perm_1")];
        let first = opened(told(&mut requests, &asked));
        for wrong in [
            answers(&[("q7", &["A"])]),
            answers(&[("q0", &["A", "B"])]),
            RequestAnswer::Accept,
        ] {
            let waiting = requests.waiting[0].id.clone();
            let NotTaken { again, .. } = requests.answer(&waiting, &wrong).unwrap_err();
            let again = opened(again);
            assert_ne!(again.request_id, waiting);
            assert_eq!(again.payload, first.payload);
            // The one before it is over.
            let NotTaken { again, .. } = requests.answer(&waiting, &wrong).unwrap_err();
            assert!(again.is_empty());
        }
        assert!(told(&mut requests, &asked).is_empty(), "it is known");
        let waiting = requests.waiting[0].id.clone();
        let right = answers(&[("q0", &["A"])]);
        let outs = requests.answer(&waiting, &right).unwrap();
        assert!(matches!(outs.as_slice(), [Out::Reply(reply)] if reply.interaction_id == "perm_1"));
    }

    #[test]
    fn a_request_goes_with_its_entry_and_not_with_the_reply() {
        let mut requests = Requests::default();
        let asked = [permission("perm_1"), permission("perm_2")];
        assert_eq!(told(&mut requests, &asked).len(), 2);
        assert!(told(&mut requests, &asked).is_empty(), "they are known");

        // One is answered here, and the entries of both go.
        let first = RequestId::new("perm_1");
        requests.answer(&first, &option("allowOnce", None)).unwrap();
        let withdrawn = Out::Withdraw {
            request_id: RequestId::new("perm_2"),
            cause: CancelCause::AgentWithdrew,
        };
        assert_eq!(told(&mut requests, &[]), [withdrawn]);
        assert!(requests.undelivered(&first).is_empty(), "it got it");
    }

    #[test]
    fn an_answer_that_didnt_arrive_is_asked_for_again() {
        let mut requests = Requests::default();
        let asked = [permission("perm_1")];
        let first = opened(told(&mut requests, &asked)).request_id;
        assert!(requests.undelivered(&first).is_empty(), "there is none yet");
        requests.answer(&first, &option("allowOnce", None)).unwrap();
        let again = opened(requests.undelivered(&first)).request_id;
        assert_ne!(again, first);
        assert!(told(&mut requests, &asked).is_empty(), "it is known");
        let gone = Out::Withdraw {
            request_id: again,
            cause: CancelCause::SessionEnded,
        };
        assert_eq!(requests.withdraw_all(CancelCause::SessionEnded), [gone]);
    }

    #[test]
    fn an_answered_request_is_not_asked_again_while_zcode_drops_it() {
        let mut requests = Requests::default();
        let asked = [permission("perm_1"), permission("perm_2")];
        told(&mut requests, &asked);
        let first = RequestId::new("perm_1");
        requests.answer(&first, &option("allowOnce", None)).unwrap();
        assert!(told(&mut requests, &asked).is_empty(), "ZCode may not have it yet");
        assert!(requests.is_answered(&first));
        let again = opened(requests.undelivered(&first)).request_id;
        assert_ne!(again, first);
        assert!(told(&mut requests, &asked).is_empty(), "it waits for the user");
        assert!(!requests.is_answered(&again));

        // This time the answer counts.
        requests.answer(&again, &option("allowOnce", None)).unwrap();
        assert!(told(&mut requests, &asked[1..]).is_empty());
        assert!(!requests.is_answered(&again));
    }

    #[test]
    fn codegs_own_tools_that_need_no_approval_are_allowed_without_asking() {
        let asks = |tool: &str| {
            let mut asked = permission("perm_1");
            let InteractionPayload::Permission(ask) = &mut asked.payload else {
                panic!("it is a permission");
            };
            ask.tool_name = tool.to_owned();
            [asked]
        };
        let with_codeg_mcp = || Requests {
            has_codeg_mcp: true,
            ..Requests::default()
        };
        let overview = asks("mcp__codeg-mcp__overview");
        for other in [
            "overview",
            "stop_agent",
            "mcp__codeg-mcp__start_agent",
            "mcp__codeg-mcp-2__overview",
        ] {
            opened(told(&mut with_codeg_mcp(), &asks(other)));
        }
        opened(told(&mut Requests::default(), &overview));

        let mut requests = with_codeg_mcp();
        let outs = told(&mut requests, &overview);
        let [Out::Reply(reply)] = outs.as_slice() else {
            panic!("{outs:?} isn't a reply");
        };
        assert_eq!(reply.interaction_id, "perm_1");
        assert_eq!(reply.answer.option_id.as_deref(), Some("allowOnce"));
        assert!(told(&mut requests, &overview).is_empty());

        // ZCode did nothing with it.
        opened(requests.undelivered(&RequestId::new("perm_1")));
    }

    #[test]
    fn what_codeg_has_no_card_for_is_declined_once() {
        let mut requests = Requests::default();
        let unreadable = json!({ "kind": "userInput", "toolName": "AskUserQuestion" });
        let asked = [
            pending("hook", json!({ "kind": "workspaceHookReview" })),
            pending("plugin", json!({ "kind": "pluginInstall" })),
            pending("empty", unreadable),
        ];
        let said = |out: &Out| match out {
            Out::Reply(reply) => {
                assert_eq!(reply.answer.action, Some(InteractionAction::Decline));
                reply.interaction_id.clone()
            }
            Out::Declined { name } => name.clone(),
            other => panic!("{other:?} is neither"),
        };
        let outs = told(&mut requests, &asked);
        let said: Vec<String> = outs.iter().map(said).collect();
        assert_eq!(said, ["plugin", "pluginInstall", "empty", "AskUserQuestion"]);
        assert!(told(&mut requests, &asked).is_empty());
    }

    #[tokio::test]
    async fn a_reply_that_is_sent_again_is_the_same_command() {
        let server = Arc::new(ScriptedServer::new());
        let lease = server.lease();
        let api = lease.api.as_ref();
        let refusal = InteractionAnswer {
            option_id: Some("deny".to_owned()),
            free_text: Some("Use rg".to_owned()),
            ..InteractionAnswer::default()
        };
        let reply = Reply::new("perm_1", refusal);
        server.fail(
            "resolveInteraction",
            ApiError::Unclear("timed out".to_owned()),
        );
        assert!(reply.send(api, "sess_a").await.is_err());
        reply.send(api, "sess_a").await.unwrap();

        let sent = json!({
            "session": "sess_a",
            "id": reply.command_id,
            "payload": {
                "interactionId": "perm_1",
                "answer": { "optionId": "deny", "freeText": "Use rg" },
            },
        });
        assert_eq!(server.calls_of("resolveInteraction"), [sent.clone(), sent]);
    }
}
