//! opencode driver: `requests`. What OpenCode asks the user.
//!
//! - `permission.asked` is an approval of the tool call its `source` names.
//!   "Always" is offered only when there is something it would save, with the
//!   patterns as its description. A rejection with the user's note is for the
//!   agent to read, and it goes on; one without ends the execution.
//! - `form.created` with `metadata.kind = "question"` is a question. Any other
//!   form is a form, or a link to open (`external`). One of an MCP server
//!   belongs to no session ([`GLOBAL_SESSION`]), and to this connection: the
//!   server is its alone. It waits until it is answered or withdrawn, whichever
//!   turn ends meanwhile: a sub-agent's call may be what it is for.
//! - A field whose `when` doesn't hold is neither shown nor answered. The
//!   contract has no such condition, so a form with them may take several
//!   requests in a row: the answer to one opens the next.
//! - A request that is answered elsewhere, or whose call is stopped, is
//!   withdrawn. No event says that a stopped call's permission is: the end of
//!   its session's execution does.
//! - What a session asks that isn't shown here is declined, with a note
//!   ([`unattended_permission`], [`unattended_form`]).
//!
//! A request's id is OpenCode's, `per_…` or `frm_…`: the same after a
//! reconnect, so the broker knows one it holds. The next part of a form, and a
//! request that is asked again because the answer didn't fit it or didn't
//! arrive, have ids of their own: the broker still holds the request whose
//! answer is being delivered, and lets go of it then, however that went.
//!
//! [`GLOBAL_SESSION`]: super::types::GLOBAL_SESSION

use std::collections::BTreeMap;

use codeg_protocol::acp::question::{QuestionOption, QuestionSpec, MAX_HEADER_CHARS};
use codeg_protocol::agent::{
    ApprovalOption, ApprovalSubject, CancelCause, Failure, FailureClass, FormChoice,
    FormField as ShownField, FormFieldKind as ShownKind, IntentAction, IntentScope, ItemId,
    OptionIntent, QuestionReply, Request, RequestAnswer, RequestId, RequestPayload, ResponseRoute,
    TurnId,
};
use serde_json::{Number, Value};

use super::client::{ApiError, ApiResult, ErrorTag, OpenCodeApi};
use super::items::Out;
use super::types::{
    FormAnswer, FormField, FormFieldKind, FormInfo, FormOp, FormOption, LocationRef,
    PermissionReply, PermissionRequest,
};
use crate::acp::question::synthesize_header;
use crate::driver::DriverError;

/// An answer on its way to OpenCode.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Permission {
        /// The session that asked, which may be a sub-agent's.
        session: String,
        request: String,
        reply: PermissionReply,
        message: Option<String>,
    },
    Form {
        at: LocationRef,
        session: String,
        form: String,
        answer: FormAnswer,
    },
    CancelForm {
        at: LocationRef,
        session: String,
        form: String,
        message: Option<String>,
    },
}

impl Reply {
    pub async fn send(&self, api: &dyn OpenCodeApi) -> ApiResult<()> {
        match self {
            Self::Permission {
                session,
                request,
                reply,
                message,
            } => {
                api.reply_permission(session, request, *reply, message.as_deref())
                    .await
            }
            Self::Form {
                at,
                session,
                form,
                answer,
            } => api.reply_form(at, session, form, answer).await,
            Self::CancelForm {
                at,
                session,
                form,
                message,
            } => api.cancel_form(at, session, form, message.as_deref()).await,
        }
    }
}

/// The options of a permission, by the replies' own names.
const ONCE: &str = "once";
const ALWAYS: &str = "always";
const REJECT: &str = "reject";

/// What the agent is told of a request nobody can be asked.
const UNATTENDED: &str = "Nobody is there to answer this. Go on without it, or say what you need.";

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
    /// The tool call that asks.
    pub item_id: Option<ItemId>,
    /// The end of the turn doesn't withdraw it: a sub-agent asks, or an MCP
    /// server.
    pub outlives_turn: bool,
}

/// The requests that wait for an answer.
#[derive(Debug, Default)]
pub struct Requests {
    waiting: Vec<Waiting>,
    /// How many ids of their own were given out.
    own_ids: u64,
}

/// A request OpenCode waits for.
#[derive(Debug)]
struct Waiting {
    /// What the broker knows it by, now.
    id: RequestId,
    cx: RequestCx,
    /// The answer is on its way: the broker holds the request until it arrived.
    answered: bool,
    asked: Asked,
}

#[derive(Debug)]
enum Asked {
    Permission(Box<PermissionRequest>),
    Form(Box<FormState>),
}

impl Waiting {
    /// OpenCode's id for it.
    fn native_id(&self) -> &str {
        match &self.asked {
            Asked::Permission(asked) => &asked.id,
            Asked::Form(state) => &state.form.id,
        }
    }

    /// It as it is asked now.
    fn request(&self) -> Request {
        Request {
            request_id: self.id.clone(),
            turn_id: self.cx.turn_id.clone(),
            item_id: self.cx.item_id.clone(),
            response_route: ResponseRoute::Live,
            outlives_turn: self.cx.outlives_turn,
            payload: match &self.asked {
                Asked::Permission(asked) => approval(asked),
                Asked::Form(state) => state.payload(),
            },
        }
    }
}

impl Requests {
    /// OpenCode asks for a permission: nothing for one that waits already.
    pub fn permission(&mut self, asked: &PermissionRequest, cx: &RequestCx) -> Vec<Out> {
        if self.waits(&asked.id) {
            return Vec::new();
        }
        self.open(Waiting {
            id: RequestId::new(asked.id.clone()),
            cx: cx.clone(),
            answered: false,
            asked: Asked::Permission(Box::new(asked.clone())),
        })
    }

    /// OpenCode asks a question, or for a form, in the folder `at`. A form with
    /// a field Codeg has no input for is declined, one without a field to ask
    /// for is answered.
    pub fn form(&mut self, at: &LocationRef, form: &FormInfo, cx: &RequestCx) -> Vec<Out> {
        if self.waits(&form.id) {
            return Vec::new();
        }
        let mut state = FormState {
            at: at.clone(),
            form: form.clone(),
            answer: FormAnswer::default(),
            part: Part::Done,
            refused: None,
        };
        match state.advance(0) {
            Ok(Part::Done) => vec![Out::Reply(state.reply())],
            Ok(_) => self.open(Waiting {
                id: RequestId::new(form.id.clone()),
                cx: cx.clone(),
                answered: false,
                asked: Asked::Form(Box::new(state)),
            }),
            Err(NotAskable) => state.declined(),
        }
    }

    /// OpenCode has its answer to `id`: withdrawn, when it isn't Codeg's.
    pub fn settled(&mut self, id: &str) -> Vec<Out> {
        self.withdraw(CancelCause::AgentWithdrew, |waiting| {
            waiting.native_id() == id
        })
    }

    /// After a break, those that still wait are `ids`.
    pub fn still_waiting(&mut self, ids: &[&str]) -> Vec<Out> {
        self.withdraw(CancelCause::AgentWithdrew, |waiting| {
            !ids.contains(&waiting.native_id())
        })
    }

    /// The execution of `session` is over, and with it its turn: its calls ask
    /// for nothing any more.
    pub fn stopped(&mut self, session: &str) -> Vec<Out> {
        let asks = |waiting: &Waiting| {
            matches!(&waiting.asked, Asked::Permission(asked) if asked.session_id == session)
        };
        let mut outs = self.withdraw(CancelCause::TurnEnded, |waiting| {
            asks(waiting) && !waiting.cx.outlives_turn
        });
        outs.extend(self.withdraw(CancelCause::AgentWithdrew, asks));
        outs
    }

    /// The user's answer: the reply to send, or the next part of a form.
    pub fn answer(&mut self, id: &RequestId, answer: &RequestAnswer) -> Result<Vec<Out>, NotTaken> {
        let mut waiting = self.waiting.iter_mut();
        let Some(waiting) = waiting.find(|waiting| waiting.id == *id && !waiting.answered) else {
            return Err(NotTaken {
                error: DriverError::UnknownRequest(id.clone()),
                again: Vec::new(),
            });
        };
        let taken = match &mut waiting.asked {
            Asked::Permission(asked) => {
                permission_reply(asked, answer).map(|reply| vec![Out::Reply(reply)])
            }
            Asked::Form(state) => {
                let taken = state.answered(answer);
                state.refused = taken.as_ref().err().map(ToString::to_string);
                taken
            }
        };
        let error = match taken {
            Ok(outs) if !outs.is_empty() => {
                waiting.answered = true;
                return Ok(outs);
            }
            taken => taken.err(),
        };
        self.own_ids += 1;
        waiting.id = own_id(waiting.native_id(), self.own_ids);
        let next = vec![Out::Open(waiting.request())];
        match error {
            Some(error) => Err(NotTaken { error, again: next }),
            None => Ok(next),
        }
    }

    /// The reply to `id` failed with `error`: asked again when it still waits, a
    /// form from its first part on.
    pub fn undelivered(&mut self, id: &RequestId, error: &ApiError) -> Vec<Out> {
        let Some(at) = self
            .waiting
            .iter()
            .position(|waiting| waiting.id == *id && waiting.answered)
        else {
            return Vec::new();
        };
        let gone = matches!(
            error.tag(),
            Some(
                ErrorTag::PermissionNotFound
                    | ErrorTag::FormNotFound
                    | ErrorTag::FormAlreadySettled
                    | ErrorTag::SessionNotFound
            )
        );
        if gone {
            self.waiting.remove(at);
            return Vec::new();
        }
        self.own_ids += 1;
        let waiting = &mut self.waiting[at];
        waiting.answered = false;
        waiting.id = own_id(waiting.native_id(), self.own_ids);
        if let Asked::Form(state) = &mut waiting.asked {
            state.restart();
        }
        vec![Out::Open(waiting.request())]
    }

    /// None of them can be answered any more.
    pub fn withdraw_all(&mut self, cause: CancelCause) -> Vec<Out> {
        self.withdraw(cause, |_| true)
    }

    fn waits(&self, native_id: &str) -> bool {
        self.waiting
            .iter()
            .any(|waiting| waiting.native_id() == native_id)
    }

    fn open(&mut self, waiting: Waiting) -> Vec<Out> {
        let request = waiting.request();
        self.waiting.push(waiting);
        vec![Out::Open(request)]
    }

    /// Forgets those that are `over`. One whose answer is on its way isn't
    /// withdrawn: how that went is known when it arrives.
    fn withdraw(&mut self, cause: CancelCause, over: impl Fn(&Waiting) -> bool) -> Vec<Out> {
        let mut outs = Vec::new();
        self.waiting.retain(|waiting| {
            let over = over(waiting);
            if over && !waiting.answered {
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

/// An id for what isn't asked the first time (module docs).
fn own_id(native_id: &str, count: u64) -> RequestId {
    RequestId::new(format!("{native_id}:{count}"))
}

/// An answer the request can't take: nothing is sent, and it is asked again.
fn invalid(message: impl Into<String>) -> DriverError {
    DriverError::failed(Failure::new(FailureClass::Request, message))
}

// ---------------------------------------------------------------------------
// Permissions
// ---------------------------------------------------------------------------

fn approval(asked: &PermissionRequest) -> RequestPayload {
    let option = |id: &str, label: &str, action, scope| ApprovalOption {
        option_id: id.to_owned(),
        label: label.to_owned(),
        description: None,
        intent: Some(OptionIntent { action, scope }),
        target_mode: None,
        subject: None,
    };
    let mut options = vec![option(
        ONCE,
        "Allow once",
        IntentAction::Allow,
        IntentScope::Once,
    )];
    if !asked.save.is_empty() {
        let mut always = option(
            ALWAYS,
            "Always allow",
            IntentAction::Allow,
            IntentScope::Always,
        );
        always.description = Some(asked.save.join(", "));
        options.push(always);
    }
    options.push(option(
        REJECT,
        "Reject",
        IntentAction::Reject,
        IntentScope::Once,
    ));
    let entries = match asked.resources.as_slice() {
        [_] => Vec::new(),
        several => several.to_vec(),
    };
    RequestPayload::Approval {
        subject: ApprovalSubject::Tool,
        title: title_of(asked),
        detail: asked.message.clone().and_then(some_text),
        path: None,
        entries,
        options,
    }
}

/// What `asked` is for, in short.
pub fn title_of(asked: &PermissionRequest) -> String {
    match asked.resources.as_slice() {
        [one] => format!("{}: {one}", asked.action),
        _ => asked.action.clone(),
    }
}

/// The reply to `asked` when there is nobody to ask. The agent goes on, as with
/// any note.
pub fn unattended_permission(asked: &PermissionRequest) -> Reply {
    Reply::Permission {
        session: asked.session_id.clone(),
        request: asked.id.clone(),
        reply: PermissionReply::Reject,
        message: Some(UNATTENDED.to_owned()),
    }
}

/// The same for `form`, which waits in the folder `at`.
pub fn unattended_form(at: &LocationRef, form: &FormInfo) -> Reply {
    Reply::CancelForm {
        at: at.clone(),
        session: form.session_id.clone(),
        form: form.id.clone(),
        message: Some(UNATTENDED.to_owned()),
    }
}

fn permission_reply(
    asked: &PermissionRequest,
    answer: &RequestAnswer,
) -> Result<Reply, DriverError> {
    let (reply, note) = match answer {
        RequestAnswer::Decline { feedback } => (PermissionReply::Reject, feedback.clone()),
        RequestAnswer::Option {
            option_id,
            feedback,
        } => match option_id.as_str() {
            ONCE => (PermissionReply::Once, None),
            ALWAYS if !asked.save.is_empty() => (PermissionReply::Always, None),
            REJECT => (PermissionReply::Reject, feedback.clone()),
            other => return Err(invalid(format!("this request has no option {other}"))),
        },
        _ => return Err(invalid("a permission is answered with one of its options")),
    };
    Ok(Reply::Permission {
        session: asked.session_id.clone(),
        request: asked.id.clone(),
        reply,
        message: note.and_then(some_text),
    })
}

fn some_text(text: String) -> Option<String> {
    (!text.trim().is_empty()).then_some(text)
}

// ---------------------------------------------------------------------------
// Forms
// ---------------------------------------------------------------------------

/// A form that is being asked for.
#[derive(Debug)]
struct FormState {
    at: LocationRef,
    form: FormInfo,
    /// What the user gave so far, and the defaults of hidden fields.
    answer: FormAnswer,
    part: Part,
    /// Why the last answer to `part` didn't fit.
    refused: Option<String>,
}

/// What of a form one request asks for: fields by their place.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Fields(Vec<usize>),
    /// A page to open.
    Link(usize),
    /// Nothing is left to ask.
    Done,
}

/// A field that waits for an answer is of a kind Codeg has no input for.
#[derive(Debug)]
struct NotAskable;

impl FormState {
    /// Goes on to the next part, from the field `from` on: as many fields as
    /// can be asked together, since whether a field counts may hang on the
    /// answer to one before it.
    fn advance(&mut self, from: usize) -> Result<Part, NotAskable> {
        let mut fields: Vec<usize> = Vec::new();
        for (at, field) in self.form.fields.iter().enumerate().skip(from) {
            let asked_here = |key: &str| fields.iter().any(|at| self.form.fields[*at].key == key);
            let link = matches!(field.kind, FormFieldKind::External { .. });
            let undecided = !link && field.when.iter().any(|when| asked_here(&when.key));
            if !fields.is_empty() && (link || undecided) {
                break;
            }
            if link {
                self.part = Part::Link(at);
                return Ok(self.part.clone());
            }
            if !counts(field, &self.answer) {
                continue;
            }
            if field.hidden {
                let default = default_of(&field.kind);
                if default.is_some() || !field.required {
                    let default = default.map(|default| (field.key.clone(), default));
                    self.answer.0.extend(default);
                    continue;
                }
            }
            if !is_askable(&field.kind) {
                return Err(NotAskable);
            }
            fields.push(at);
        }
        self.part = if fields.is_empty() {
            Part::Done
        } else {
            Part::Fields(fields)
        };
        Ok(self.part.clone())
    }

    /// Asks for all of it again. It could be asked for before, so it can be now.
    fn restart(&mut self) {
        self.answer = FormAnswer::default();
        let _ = self.advance(0);
    }

    /// The user's answer to the part that is asked: the reply, or nothing when
    /// there is another part. A form with a part Codeg has no input for is
    /// declined.
    fn answered(&mut self, answer: &RequestAnswer) -> Result<Vec<Out>, DriverError> {
        let (given, last) = match (&self.part, answer) {
            (_, RequestAnswer::Decline { feedback }) => {
                let note = feedback.clone().and_then(some_text);
                return Ok(vec![Out::Reply(self.cancel(note))]);
            }
            (Part::Link(at), RequestAnswer::Accept) => {
                let key = self.form.fields[*at].key.clone();
                (BTreeMap::from([(key, Value::Bool(true))]), *at)
            }
            (Part::Fields(fields), answer) => {
                let asked: Vec<&FormField> =
                    fields.iter().map(|at| &self.form.fields[*at]).collect();
                let given = match answer {
                    RequestAnswer::Answers { answers } if self.form.is_question() => {
                        picked(&asked, answers)?
                    }
                    RequestAnswer::Form { values } if !self.form.is_question() => {
                        filled(&asked, values)?
                    }
                    _ => return Err(invalid("the answer doesn't fit what is asked")),
                };
                (given, fields.last().copied().unwrap_or_default())
            }
            _ => return Err(invalid("the answer doesn't fit what is asked")),
        };
        self.answer.0.extend(given);
        Ok(match self.advance(last + 1) {
            Ok(Part::Done) => vec![Out::Reply(self.reply())],
            Ok(_) => Vec::new(),
            Err(NotAskable) => self.declined(),
        })
    }

    fn payload(&self) -> RequestPayload {
        let text = |key: &str| {
            let value = self.form.metadata.get(key).and_then(Value::as_str);
            value.map(str::to_owned).and_then(some_text)
        };
        let server = text("server");
        let message = text("message").unwrap_or_else(|| self.form.title.clone());
        match &self.part {
            Part::Link(at) => {
                let field = &self.form.fields[*at];
                let url = match &field.kind {
                    FormFieldKind::External { url } => url.clone(),
                    _ => String::new(),
                };
                let own = field.description.clone().or_else(|| field.title.clone());
                RequestPayload::Url {
                    server,
                    message: own.and_then(some_text).unwrap_or(message),
                    url,
                }
            }
            Part::Fields(fields) if self.form.is_question() => RequestPayload::Question {
                questions: fields
                    .iter()
                    .map(|at| question(&self.form.fields[*at]))
                    .collect(),
            },
            Part::Fields(fields) => RequestPayload::Form {
                server,
                message: match &self.refused {
                    Some(why) => format!("{why}\n\n{message}"),
                    None => message,
                },
                fields: fields
                    .iter()
                    .filter_map(|at| shown_field(&self.form.fields[*at]))
                    .collect(),
            },
            Part::Done => RequestPayload::Form {
                server,
                message,
                fields: Vec::new(),
            },
        }
    }

    fn reply(&self) -> Reply {
        Reply::Form {
            at: self.at.clone(),
            session: self.form.session_id.clone(),
            form: self.form.id.clone(),
            answer: self.answer.clone(),
        }
    }

    fn cancel(&self, message: Option<String>) -> Reply {
        Reply::CancelForm {
            at: self.at.clone(),
            session: self.form.session_id.clone(),
            form: self.form.id.clone(),
            message,
        }
    }

    /// Codeg can't ask for it.
    fn declined(&self) -> Vec<Out> {
        let name = some_text(self.form.title.clone()).unwrap_or_else(|| "form".to_owned());
        vec![Out::Reply(self.cancel(None)), Out::Declined { name }]
    }
}

/// Whether the field counts, with the answers so far. OpenCode takes a
/// condition on a field without an answer for one that doesn't hold
/// (`core/src/form.ts`, `matches`).
fn counts(field: &FormField, answer: &FormAnswer) -> bool {
    field.when.iter().all(|when| {
        let Some(value) = answer.0.get(&when.key) else {
            return false;
        };
        let hit = match value {
            Value::Array(values) => values.iter().any(|value| same(value, &when.value)),
            value => same(value, &when.value),
        };
        match when.op {
            FormOp::Eq => hit,
            FormOp::Neq => !hit,
            FormOp::Unknown => false,
        }
    })
}

/// Numbers are the same whether or not they are written with a fraction.
fn same(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(a), Some(b)) => a == b,
        _ => a == b,
    }
}

fn default_of(kind: &FormFieldKind) -> Option<Value> {
    match kind {
        FormFieldKind::String { default, .. } => default.clone().map(Value::String),
        FormFieldKind::Number { default, .. } | FormFieldKind::Integer { default, .. } => {
            default.clone().map(Value::Number)
        }
        FormFieldKind::Boolean { default } => default.map(Value::Bool),
        FormFieldKind::Multiselect { default, .. } => (!default.is_empty())
            .then(|| Value::Array(default.iter().cloned().map(Value::String).collect())),
        FormFieldKind::External { .. } | FormFieldKind::Unknown => None,
    }
}

fn is_askable(kind: &FormFieldKind) -> bool {
    match kind {
        FormFieldKind::Multiselect { options, .. } => !options.is_empty(),
        FormFieldKind::Unknown => false,
        _ => true,
    }
}

/// A field of the question tool, as the question it is.
fn question(field: &FormField) -> QuestionSpec {
    let (options, custom, multi_select) = match &field.kind {
        FormFieldKind::String {
            options, custom, ..
        } => (options.as_slice(), *custom, false),
        FormFieldKind::Multiselect {
            options, custom, ..
        } => (options.as_slice(), *custom, true),
        _ => (&[] as &[FormOption], true, false),
    };
    let title = field.title.as_deref().unwrap_or_default().trim();
    let text = match field.description.clone().and_then(some_text) {
        Some(description) => description,
        None if !title.is_empty() => title.to_owned(),
        None => field.key.clone(),
    };
    let header = if title.is_empty() {
        synthesize_header(&text)
    } else if title.chars().count() > MAX_HEADER_CHARS {
        synthesize_header(title)
    } else {
        title.to_owned()
    };
    QuestionSpec {
        id: field.key.clone(),
        question: text,
        header,
        multi_select,
        options: options
            .iter()
            .map(|option| QuestionOption {
                label: option.label.clone(),
                description: option.description.clone().unwrap_or_default(),
            })
            .collect(),
        is_secret: false,
        allow_other: custom || options.is_empty(),
    }
}

/// The answers to the questions `fields` are. One without a label is left
/// unanswered.
fn picked(
    fields: &[&FormField],
    answers: &[QuestionReply],
) -> Result<BTreeMap<String, Value>, DriverError> {
    let mut given = BTreeMap::new();
    for reply in answers {
        let field = field_of(fields, &reply.question_id)?;
        let options = match &field.kind {
            FormFieldKind::String { options, .. } | FormFieldKind::Multiselect { options, .. } => {
                options.as_slice()
            }
            _ => &[],
        };
        let mut values = reply.labels.iter().map(|label| {
            let option = options.iter().find(|option| option.label == *label);
            Value::String(option.map_or(label, |option| &option.value).clone())
        });
        let value = if matches!(field.kind, FormFieldKind::Multiselect { .. }) {
            Value::Array(values.collect())
        } else if reply.labels.len() > 1 {
            return Err(invalid(format!("{} takes one answer", field.key)));
        } else {
            values.next().unwrap_or(Value::Null)
        };
        if reply.labels.is_empty() {
            continue;
        }
        check(field, &value)?;
        given.insert(field.key.clone(), value);
    }
    Ok(given)
}

/// The values given for `fields`. An empty text is no answer.
fn filled(
    fields: &[&FormField],
    values: &BTreeMap<String, Value>,
) -> Result<BTreeMap<String, Value>, DriverError> {
    let mut given = BTreeMap::new();
    for (key, value) in values {
        let field = field_of(fields, key)?;
        let nothing = match value {
            Value::Null => true,
            Value::String(text) => text.is_empty(),
            Value::Array(items) => items.is_empty(),
            _ => false,
        };
        if nothing {
            continue;
        }
        check(field, value)?;
        given.insert(key.clone(), value.clone());
    }
    match fields
        .iter()
        .find(|field| field.required && !given.contains_key(&field.key))
    {
        Some(field) => Err(invalid(format!("{} is required", field.key))),
        None => Ok(given),
    }
}

fn field_of<'a>(fields: &[&'a FormField], key: &str) -> Result<&'a FormField, DriverError> {
    fields
        .iter()
        .find(|field| field.key == key)
        .copied()
        .ok_or_else(|| invalid(format!("{key} isn't asked for")))
}

/// What OpenCode would refuse the value for (`core/src/form.ts`,
/// `validateField`), but for formats and patterns, which it checks alone. The
/// value isn't in the error: it may be a secret.
fn check(field: &FormField, value: &Value) -> Result<(), DriverError> {
    let listed = |options: &[FormOption], text: &str| options.iter().any(|o| o.value == text);
    let within = |count: usize, min: Option<u32>, max: Option<u32>| {
        min.is_none_or(|min| count >= min as usize) && max.is_none_or(|max| count <= max as usize)
    };
    let between = |number: f64, min: &Option<Number>, max: &Option<Number>| {
        let bound = |limit: &Option<Number>| limit.as_ref().and_then(Number::as_f64);
        bound(min).is_none_or(|min| number >= min) && bound(max).is_none_or(|max| number <= max)
    };
    let fits = match &field.kind {
        FormFieldKind::String {
            min_length,
            max_length,
            options,
            custom,
            ..
        } => value.as_str().is_some_and(|text| {
            within(text.encode_utf16().count(), *min_length, *max_length)
                && (options.is_empty() || *custom || listed(options, text))
        }),
        FormFieldKind::Number {
            minimum, maximum, ..
        } => value
            .as_f64()
            .is_some_and(|number| between(number, minimum, maximum)),
        FormFieldKind::Integer {
            minimum, maximum, ..
        } => value
            .as_f64()
            .is_some_and(|number| number.fract() == 0.0 && between(number, minimum, maximum)),
        FormFieldKind::Boolean { .. } => value.is_boolean(),
        FormFieldKind::Multiselect {
            options,
            min_items,
            max_items,
            custom,
            ..
        } => value.as_array().is_some_and(|items| {
            within(items.len(), *min_items, *max_items)
                && items.iter().all(|item| {
                    item.as_str()
                        .is_some_and(|text| *custom || listed(options, text))
                })
        }),
        FormFieldKind::External { .. } | FormFieldKind::Unknown => false,
    };
    if fits {
        Ok(())
    } else {
        Err(invalid(format!("{} doesn't take this value", field.key)))
    }
}

/// A field as the card's input for it; `None` for one it has none for.
fn shown_field(field: &FormField) -> Option<ShownField> {
    let choices = |options: &[FormOption]| -> Vec<FormChoice> {
        options
            .iter()
            .map(|option| FormChoice {
                value: option.value.clone(),
                title: Some(option.label.clone()),
            })
            .collect()
    };
    let mut description = field.description.clone().and_then(some_text);
    let kind = match &field.kind {
        FormFieldKind::String {
            options,
            custom: false,
            default,
            ..
        } if !options.is_empty() => ShownKind::Choice {
            choices: choices(options),
            default: default.clone(),
        },
        FormFieldKind::String {
            format,
            min_length,
            max_length,
            placeholder,
            default,
            options,
            ..
        } => {
            // The card has no input that both lists choices and takes others.
            if !options.is_empty() {
                let known: Vec<&str> = options.iter().map(|option| option.value.as_str()).collect();
                let known = known.join(", ");
                description = Some(match description {
                    Some(description) => format!("{description} ({known}, …)"),
                    None => format!("{known}, …"),
                });
            }
            description = description.or_else(|| placeholder.clone());
            ShownKind::Text {
                format: format.clone(),
                min_length: *min_length,
                max_length: *max_length,
                default: default.clone(),
            }
        }
        FormFieldKind::Number {
            minimum,
            maximum,
            default,
        } => ShownKind::Number {
            integer: false,
            minimum: minimum.clone(),
            maximum: maximum.clone(),
            default: default.clone(),
        },
        FormFieldKind::Integer {
            minimum,
            maximum,
            default,
        } => ShownKind::Number {
            integer: true,
            minimum: minimum.clone(),
            maximum: maximum.clone(),
            default: default.clone(),
        },
        FormFieldKind::Boolean { default } => ShownKind::Boolean { default: *default },
        FormFieldKind::Multiselect {
            options,
            min_items,
            max_items,
            default,
            ..
        } => ShownKind::Choices {
            choices: choices(options),
            min_items: *min_items,
            max_items: *max_items,
            default: default.clone(),
        },
        FormFieldKind::External { .. } | FormFieldKind::Unknown => return None,
    };
    Some(ShownField {
        key: field.key.clone(),
        title: field.title.clone(),
        description,
        required: field.required,
        kind,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;
    use crate::drivers::opencode::scripted::ScriptedApi;

    fn permission(save: &[&str]) -> PermissionRequest {
        serde_json::from_value(json!({
            "id": "per_1", "sessionID": "ses_a", "action": "bash",
            "resources": ["rm -r out"], "save": save,
        }))
        .unwrap()
    }

    fn form(metadata: Value, fields: Value) -> FormInfo {
        serde_json::from_value(json!({
            "id": "frm_1", "sessionID": "ses_a", "title": "Deploy",
            "metadata": metadata, "fields": fields,
        }))
        .unwrap()
    }

    /// `form`, asked for with nothing else waiting.
    fn asked(form: &FormInfo) -> (Requests, Vec<Out>) {
        let mut requests = Requests::default();
        let outs = requests.form(&LocationRef::new("/project"), form, &RequestCx::default());
        (requests, outs)
    }

    fn opened(outs: &[Out]) -> &Request {
        match outs {
            [Out::Open(request)] => request,
            other => panic!("not one request: {other:?}"),
        }
    }

    /// The keys of the fields `request` asks for.
    fn keys(request: &Request) -> Vec<&str> {
        match &request.payload {
            RequestPayload::Form { fields, .. } => {
                fields.iter().map(|field| field.key.as_str()).collect()
            }
            other => panic!("not a form: {other:?}"),
        }
    }

    fn option(id: &str, feedback: Option<&str>) -> RequestAnswer {
        RequestAnswer::Option {
            option_id: id.to_owned(),
            feedback: feedback.map(str::to_owned),
        }
    }

    fn values(values: Value) -> RequestAnswer {
        RequestAnswer::Form {
            values: serde_json::from_value(values).unwrap(),
        }
    }

    fn labels(question: &str, labels: &[&str]) -> QuestionReply {
        QuestionReply {
            question_id: question.to_owned(),
            labels: labels.iter().map(|label| label.to_string()).collect(),
        }
    }

    /// The reply that answers [`form`] with `answer`.
    fn form_reply(answer: Value) -> Out {
        Out::Reply(Reply::Form {
            at: LocationRef::new("/project"),
            session: "ses_a".to_owned(),
            form: "frm_1".to_owned(),
            answer: FormAnswer(serde_json::from_value(answer).unwrap()),
        })
    }

    /// `answer` isn't taken: what is asked instead.
    fn asked_again(requests: &mut Requests, id: &RequestId, answer: &RequestAnswer) -> Vec<Out> {
        match requests.answer(id, answer) {
            Err(NotTaken {
                error: DriverError::Failed(_),
                again,
            }) => again,
            other => panic!("{answer:?} is taken: {other:?}"),
        }
    }

    fn refused(status: u16, tag: ErrorTag) -> ApiError {
        ApiError::Refused {
            status,
            tag,
            message: "no".to_owned(),
        }
    }

    #[test]
    fn a_permission_is_answered_once_always_or_with_a_rejection() {
        let cases = [
            (option("once", None), PermissionReply::Once, None),
            (option("always", None), PermissionReply::Always, None),
            (option("reject", None), PermissionReply::Reject, None),
            (
                option("reject", Some("Move it away")),
                PermissionReply::Reject,
                Some("Move it away"),
            ),
            (option("reject", Some("  ")), PermissionReply::Reject, None),
            (
                RequestAnswer::Decline {
                    feedback: Some("Not now".to_owned()),
                },
                PermissionReply::Reject,
                Some("Not now"),
            ),
        ];
        for (answer, reply, message) in cases {
            let mut requests = Requests::default();
            let asked = permission(&["rm *"]);
            requests.permission(&asked, &RequestCx::default());
            assert_eq!(
                requests.answer(&RequestId::new("per_1"), &answer).unwrap(),
                [Out::Reply(Reply::Permission {
                    session: "ses_a".to_owned(),
                    request: "per_1".to_owned(),
                    reply,
                    message: message.map(str::to_owned),
                })]
            );
        }
    }

    #[test]
    fn always_is_offered_with_what_it_would_allow() {
        let options = |save: &[&str]| -> Vec<(String, Option<String>)> {
            let cx = RequestCx::default();
            let outs = Requests::default().permission(&permission(save), &cx);
            match &opened(&outs).payload {
                RequestPayload::Approval { title, options, .. } => {
                    assert_eq!(title, "bash: rm -r out");
                    options
                        .iter()
                        .map(|option| (option.option_id.clone(), option.description.clone()))
                        .collect()
                }
                other => panic!("not an approval: {other:?}"),
            }
        };
        let once = ("once".to_owned(), None);
        let reject = ("reject".to_owned(), None);
        let always = ("always".to_owned(), Some("rm *, ls *".to_owned()));
        assert_eq!(options(&[]), [once.clone(), reject.clone()]);
        assert_eq!(options(&["rm *", "ls *"]), [once, always, reject]);

        let mut requests = Requests::default();
        requests.permission(&permission(&[]), &RequestCx::default());
        let id = RequestId::new("per_1");
        let outs = asked_again(&mut requests, &id, &option("always", None));
        let again = opened(&outs).request_id.clone();
        assert_eq!(again, RequestId::new("per_1:1"));
        let outs = requests.answer(&again, &option("once", None)).unwrap();
        assert!(matches!(outs.as_slice(), [Out::Reply(_)]), "{outs:?}");
    }

    #[test]
    fn a_request_says_where_it_belongs_and_is_opened_once() {
        let cx = RequestCx {
            turn_id: Some(TurnId::new("t1")),
            item_id: Some(ItemId::new("i1")),
            outlives_turn: true,
        };
        let mut requests = Requests::default();
        let outs = requests.permission(&permission(&[]), &cx);
        let request = opened(&outs);
        assert_eq!(request.request_id, RequestId::new("per_1"));
        assert_eq!(request.turn_id, cx.turn_id);
        assert_eq!(request.item_id, cx.item_id);
        assert!(request.outlives_turn);
        assert_eq!(requests.permission(&permission(&[]), &cx), []);
    }

    #[test]
    fn a_question_is_answered_with_the_values_of_its_labels() {
        let form = form(
            json!({ "kind": "question" }),
            json!([
                {
                    "key": "q0", "type": "string", "title": "Color",
                    "description": "Which color?", "required": true,
                    "options": [
                        { "value": "r", "label": "Red", "description": "Like a rose" },
                        { "value": "b", "label": "Blue" },
                    ],
                },
                {
                    "key": "q1", "type": "multiselect", "title": "Sizes of the shirts",
                    "description": "Which sizes?", "custom": true,
                    "options": [{ "value": "s", "label": "Small" }],
                },
            ]),
        );
        let (mut requests, outs) = asked(&form);
        match &opened(&outs).payload {
            RequestPayload::Question { questions } => {
                assert_eq!(questions.len(), 2);
                assert_eq!(questions[0].id, "q0");
                assert_eq!(questions[0].question, "Which color?");
                assert_eq!(questions[0].header, "Color");
                assert_eq!(questions[0].options[0].label, "Red");
                assert_eq!(questions[0].options[0].description, "Like a rose");
                assert!(!questions[0].multi_select && !questions[0].allow_other);
                assert_eq!(questions[1].header, "Sizes of the");
                assert!(questions[1].multi_select && questions[1].allow_other);
            }
            other => panic!("not a question: {other:?}"),
        }

        let mut id = RequestId::new("frm_1");
        let refused = [
            // Not one of the options, and no other is taken.
            RequestAnswer::Answers {
                answers: vec![labels("q0", &["Green"])],
            },
            RequestAnswer::Answers {
                answers: vec![labels("q0", &["Red", "Blue"])],
            },
            RequestAnswer::Answers {
                answers: vec![labels("q9", &["Red"])],
            },
            values(json!({ "q0": "r" })),
        ];
        for answer in &refused {
            let again = asked_again(&mut requests, &id, answer);
            let again = opened(&again);
            assert_ne!(again.request_id, id, "{answer:?}");
            assert_eq!(again.payload, opened(&outs).payload);
            id = again.request_id.clone();
        }
        let answers = RequestAnswer::Answers {
            answers: vec![labels("q0", &["Blue"]), labels("q1", &["Small", "huge"])],
        };
        assert_eq!(
            requests.answer(&id, &answers).unwrap(),
            [form_reply(json!({ "q0": "b", "q1": ["s", "huge"] }))]
        );
    }

    #[test]
    fn a_question_nobody_answers_goes_back_without_an_answer() {
        let form = form(
            json!({ "kind": "question" }),
            json!([{ "key": "q0", "type": "string", "description": "Which color?" }]),
        );
        let id = RequestId::new("frm_1");

        let (mut requests, _) = asked(&form);
        let answers = RequestAnswer::Answers {
            answers: vec![labels("q0", &[])],
        };
        let outs = requests.answer(&id, &answers).unwrap();
        assert_eq!(outs, [form_reply(json!({}))]);

        let (mut requests, _) = asked(&form);
        let declined = RequestAnswer::Decline {
            feedback: Some("Pick one yourself".to_owned()),
        };
        assert_eq!(
            requests.answer(&id, &declined).unwrap(),
            [Out::Reply(Reply::CancelForm {
                at: LocationRef::new("/project"),
                session: "ses_a".to_owned(),
                form: "frm_1".to_owned(),
                message: Some("Pick one yourself".to_owned()),
            })]
        );
    }

    /// Where to deploy; then what that asks for; then a page to open.
    fn in_parts() -> FormInfo {
        form(
            json!({ "server": "deploy", "message": "Where to?" }),
            json!([
                {
                    "key": "target", "type": "string", "required": true,
                    "options": [
                        { "value": "cloud", "label": "Cloud" },
                        { "value": "host", "label": "Own host" },
                    ],
                },
                {
                    "key": "host", "type": "string", "required": true,
                    "when": [{ "key": "target", "op": "eq", "value": "host" }],
                },
                {
                    "key": "region", "type": "string", "required": true,
                    "when": [{ "key": "target", "op": "neq", "value": "host" }],
                },
                { "key": "login", "type": "external", "url": "https://example.com/login" },
            ]),
        )
    }

    #[test]
    fn a_form_asks_for_what_the_answers_before_make_count() {
        let (mut requests, outs) = asked(&in_parts());
        let first = opened(&outs);
        assert_eq!(first.request_id, RequestId::new("frm_1"));
        assert_eq!(keys(first), ["target"]);

        let answer = values(json!({ "target": "host" }));
        let outs = requests.answer(&first.request_id, &answer).unwrap();
        let second = opened(&outs);
        assert_eq!(second.request_id, RequestId::new("frm_1:1"));
        assert_eq!(keys(second), ["host"]);
        // The first part has its answer.
        let late = requests.answer(&first.request_id, &answer).unwrap_err();
        assert!(matches!(late.error, DriverError::UnknownRequest(_)));
        assert_eq!(late.again, []);

        let answer = values(json!({ "host": "" }));
        let outs = asked_again(&mut requests, &second.request_id, &answer);
        let again = opened(&outs);
        assert_eq!(again.request_id, RequestId::new("frm_1:2"));
        assert_eq!(keys(again), ["host"]);

        let answer = values(json!({ "host": "10.0.0.7" }));
        let outs = requests.answer(&again.request_id, &answer).unwrap();
        let third = opened(&outs);
        assert_eq!(third.request_id, RequestId::new("frm_1:3"));
        assert_eq!(
            third.payload,
            RequestPayload::Url {
                server: Some("deploy".to_owned()),
                message: "Where to?".to_owned(),
                url: "https://example.com/login".to_owned(),
            }
        );

        let outs = requests.answer(&third.request_id, &RequestAnswer::Accept);
        let all = json!({ "target": "host", "host": "10.0.0.7", "login": true });
        assert_eq!(outs.unwrap(), [form_reply(all)]);
    }

    #[test]
    fn a_field_of_a_kind_codeg_does_not_know_declines_the_form() {
        let declined = [
            Out::Reply(Reply::CancelForm {
                at: LocationRef::new("/project"),
                session: "ses_a".to_owned(),
                form: "frm_1".to_owned(),
                message: None,
            }),
            Out::Declined {
                name: "Deploy".to_owned(),
            },
        ];
        let mut sky = json!({ "key": "sky", "type": "hologram" });
        let (mut requests, outs) = asked(&form(json!({}), json!([sky])));
        assert_eq!(outs, declined);
        assert_eq!(requests.withdraw_all(CancelCause::SessionEnded), []);

        // An answer may be what makes it count.
        sky["when"] = json!([{ "key": "dry", "op": "eq", "value": true }]);
        let dry = json!({ "key": "dry", "type": "boolean" });
        let (mut requests, _) = asked(&form(json!({}), json!([dry, sky])));
        let answer = values(json!({ "dry": true }));
        let outs = requests.answer(&RequestId::new("frm_1"), &answer);
        assert_eq!(outs.unwrap(), declined);
    }

    #[test]
    fn a_hidden_field_takes_its_default_unasked() {
        let hidden = json!({
            "key": "retries", "type": "integer", "hidden": true, "required": true, "default": 3,
        });
        let (_, outs) = asked(&form(json!({}), json!([hidden])));
        assert_eq!(outs, [form_reply(json!({ "retries": 3 }))]);

        let shown = json!({ "key": "dry", "type": "boolean" });
        let (mut requests, outs) = asked(&form(json!({}), json!([hidden, shown])));
        assert_eq!(keys(opened(&outs)), ["dry"]);
        let answer = values(json!({ "dry": true }));
        assert_eq!(
            requests.answer(&RequestId::new("frm_1"), &answer).unwrap(),
            [form_reply(json!({ "dry": true, "retries": 3 }))]
        );
    }

    #[test]
    fn a_value_opencode_would_refuse_is_asked_for_again_without_repeating_it() {
        let fields = json!([
            { "key": "token", "type": "string", "maxLength": 4 },
            { "key": "count", "type": "integer", "minimum": 1 },
        ]);
        let (mut requests, _) = asked(&form(json!({}), fields));
        let mut id = RequestId::new("frm_1");
        for (wrong, why) in [
            (json!({ "token": "s3cret" }), "token doesn't take this value"),
            (json!({ "count": 0 }), "count doesn't take this value"),
            (json!({ "count": 1.5 }), "count doesn't take this value"),
            (json!({ "count": "2" }), "count doesn't take this value"),
        ] {
            let outs = asked_again(&mut requests, &id, &values(wrong));
            let again = opened(&outs);
            assert_ne!(again.request_id, id);
            assert_eq!(keys(again), ["token", "count"]);
            let RequestPayload::Form { message, .. } = &again.payload else {
                panic!("not a form: {again:?}");
            };
            assert_eq!(*message, format!("{why}\n\nDeploy"));
            id = again.request_id.clone();
        }
        assert_eq!(
            requests
                .answer(&id, &values(json!({ "token": "abcd", "count": 2.0 })))
                .unwrap(),
            [form_reply(json!({ "token": "abcd", "count": 2.0 }))]
        );
    }

    #[test]
    fn a_request_answered_elsewhere_or_whose_call_stopped_goes() {
        let gone = |id: &str, cause| Out::Withdraw {
            request_id: RequestId::new(id),
            cause,
        };
        let withdrawn = |id: &str| gone(id, CancelCause::AgentWithdrew);
        let waiting = || {
            let (mut requests, _) = asked(&in_parts());
            requests.permission(&permission(&[]), &RequestCx::default());
            requests
        };

        assert_eq!(waiting().settled("per_1"), [withdrawn("per_1")]);
        assert_eq!(waiting().settled("per_2"), []);
        assert_eq!(waiting().still_waiting(&["per_1"]), [withdrawn("frm_1")]);
        assert_eq!(waiting().stopped("ses_b"), []);
        assert_eq!(
            waiting().stopped("ses_a"),
            [gone("per_1", CancelCause::TurnEnded)]
        );

        // A sub-agent's isn't the turn's that is over.
        let mut requests = Requests::default();
        let cx = RequestCx {
            outlives_turn: true,
            ..RequestCx::default()
        };
        requests.permission(&permission(&[]), &cx);
        assert_eq!(requests.stopped("ses_a"), [withdrawn("per_1")]);

        // A form goes under the id its part has.
        let mut requests = waiting();
        let answer = values(json!({ "target": "host" }));
        requests.answer(&RequestId::new("frm_1"), &answer).unwrap();
        assert_eq!(requests.settled("frm_1"), [withdrawn("frm_1:1")]);

        // Codeg's own answer settles it too.
        let mut requests = waiting();
        requests
            .answer(&RequestId::new("per_1"), &option("once", None))
            .unwrap();
        assert_eq!(requests.settled("per_1"), []);
    }

    #[test]
    fn an_answer_that_did_not_arrive_is_asked_for_again_while_it_waits() {
        let id = RequestId::new("frm_1");
        let (mut requests, _) = asked(&in_parts());
        let outs = requests.answer(&id, &values(json!({ "target": "cloud" })));
        let part = opened(&outs.unwrap()).request_id.clone();
        let outs = requests.answer(&part, &values(json!({ "region": "north" })));
        let link = opened(&outs.unwrap()).request_id.clone();
        requests.answer(&link, &RequestAnswer::Accept).unwrap();

        let outs = requests.undelivered(&link, &refused(400, ErrorTag::FormInvalidAnswer));
        let again = opened(&outs);
        assert_eq!(again.request_id, RequestId::new("frm_1:3"));
        assert_eq!(keys(again), ["target"]);
        assert_eq!(requests.settled("frm_1").len(), 1);
    }

    #[test]
    fn an_answer_that_came_too_late_ends_the_request() {
        let id = RequestId::new("per_1");
        let mut requests = Requests::default();
        requests.permission(&permission(&[]), &RequestCx::default());
        requests.answer(&id, &option("once", None)).unwrap();
        let late = refused(404, ErrorTag::PermissionNotFound);
        assert_eq!(requests.undelivered(&id, &late), []);
        assert_eq!(requests.withdraw_all(CancelCause::SessionEnded), []);
    }

    #[tokio::test]
    async fn a_reply_goes_to_the_session_that_asked() {
        let api = ScriptedApi::new();
        let at = LocationRef::new("/project");
        let replies = [
            Reply::Permission {
                session: "ses_child".to_owned(),
                request: "per_1".to_owned(),
                reply: PermissionReply::Reject,
                message: Some("Use rg".to_owned()),
            },
            Reply::Form {
                at: at.clone(),
                session: "global".to_owned(),
                form: "frm_1".to_owned(),
                answer: FormAnswer(BTreeMap::from([("x".to_owned(), json!(true))])),
            },
            Reply::CancelForm {
                at,
                session: "ses_a".to_owned(),
                form: "frm_2".to_owned(),
                message: None,
            },
        ];
        for reply in &replies {
            reply.send(&api).await.unwrap();
        }

        assert_eq!(api.names(), ["reply_permission", "reply_form", "cancel_form"]);
        assert_eq!(
            api.calls_of("reply_permission"),
            [json!({
                "session": "ses_child", "request": "per_1", "reply": "reject",
                "message": "Use rg",
            })]
        );
        assert_eq!(
            api.calls_of("reply_form"),
            [json!({
                "at": { "directory": "/project" }, "session": "global", "form": "frm_1",
                "answer": { "x": true },
            })]
        );
    }
}
