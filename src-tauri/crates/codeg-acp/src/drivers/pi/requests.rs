//! pi driver: `requests` (task D5). Pi's extension dialogs as Codeg
//! requests (DESIGN §3.2, §16.4).
//!
//! An extension's `ctx.ui.*` reaches RPC as `extension_ui_request{id,
//! method, …}` and waits for `extension_ui_response{id, …}`:
//!
//! - `select{title, options, timeout?}` → a question card (a form with one
//!   choice when it offers more than a card holds); answered `{value}`, the
//!   option's text exactly.
//! - `confirm{title, message, timeout?}` → a permission card, Yes / No;
//!   answered `{confirmed}`. A confirm that comes while exactly one tool
//!   runs, not already awaiting one (an extension's `tool_call` hook,
//!   `permission`), is that tool's approval: the tool shows as awaiting it
//!   (`pending`), not running. With tools running in parallel, or none,
//!   Pi's frame doesn't say which tool it is about: the card stands alone.
//! - `input{title, placeholder?, timeout?}` → a free-text question;
//!   `editor{title, prefill?}` → a one-field form (the text prefilled);
//!   both answered `{value}`.
//! - `notify{message, notifyType?}` → a notice item; nothing is answered.
//! - `setStatus`, `setWidget`, `setTitle`, `set_editor_text` are the TUI's:
//!   ignored. Any other method is answered `{cancelled: true}` at once, so
//!   nothing waits on a dialog Codeg can't show.
//!
//! A decline, or an answer that doesn't fit, is `{cancelled: true}`; each
//! dialog takes one answer. A dialog belongs to the turn it opened in (one
//! opened between turns outlives turns): the broker withdraws it when that
//! turn ends or the session does, and the driver forgets it then too (and
//! tells Pi `cancelled`, should it still wait), so a late answer is
//! `UnknownRequest`. Pi resolves a dialog whose `timeout` passed on its own,
//! saying nothing: the driver withdraws it then (`timed_out`). A stop takes the
//! turn's dialogs at once ([`Dialogs::stop`]), and answers one that comes after
//! it `cancelled`: Pi ends a turn only once its dialogs are answered.
//!
//! Request ids are Pi's dialog ids; the shell publishes them per generation
//! (`g<fence>:<id>`, `shell::request_id_for`).

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use chrono::Utc;
use codeg_protocol::acp::question::{QuestionOption, QuestionSpec, MAX_OPTIONS};
use codeg_protocol::agent::{
    AgentEvent, ApprovalOption, ApprovalSubject, FormChoice, FormField, FormFieldKind,
    IntentAction, IntentScope, ItemBody, ItemId, ItemStatus, NoticeSeverity, OptionIntent,
    Request, RequestAnswer, RequestId, RequestPayload, ResponseRoute, ToolApproval, TurnId,
};
use serde_json::{json, Value};

use super::turn::Effect;
use crate::driver::shell::request_id_for;
use crate::driver::Fence;

/// The one question of a select or input card, and the one field of a form.
pub const ANSWER_KEY: &str = "value";
/// A confirm's options.
pub const CONFIRM_YES: &str = "yes";
pub const CONFIRM_NO: &str = "no";
/// The header chip of a question card (at most 12 characters).
const HEADER: &str = "Pi";

/// The dialog methods Codeg shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Method {
    Select,
    Confirm,
    Input,
    Editor,
}

impl Method {
    fn of(method: &str) -> Option<Self> {
        match method {
            "select" => Some(Self::Select),
            "confirm" => Some(Self::Confirm),
            "input" => Some(Self::Input),
            "editor" => Some(Self::Editor),
            _ => None,
        }
    }
}

/// Methods that wait for nothing and show nothing in Codeg.
const IGNORED: [&str; 4] = ["setStatus", "setWidget", "setTitle", "set_editor_text"];

/// One open dialog.
#[derive(Debug, Clone)]
struct Dialog {
    method: Method,
    turn_id: Option<TurnId>,
    /// A confirm's tool call.
    tool: Option<ItemId>,
    /// A select's options, as Pi sent them.
    options: Vec<String>,
}

/// What a dialog request asks of the session.
#[derive(Debug)]
pub enum Incoming {
    /// Open `request`; Pi gives up on it after `timeout`. `tool` is the
    /// tool call it is the approval of, now awaiting it.
    Open {
        request: Request,
        timeout: Option<Duration>,
        tool: Option<ItemId>,
    },
    /// A notice item.
    Notice {
        severity: NoticeSeverity,
        text: String,
    },
    /// Answer `frame` at once (an unknown method).
    Refuse { frame: Value },
    /// Nothing to do.
    Ignore,
}

/// An answer to an open dialog: the frame for Pi, and the tool call whose
/// approval it settled.
#[derive(Debug)]
pub struct Answered {
    pub frame: Value,
    pub tool: Option<ItemId>,
}

/// A dialog that lapsed: its tool call, which no longer awaits it.
#[derive(Debug)]
pub struct Lapsed {
    pub tool: Option<ItemId>,
}

/// The session's open dialogs and the tool calls they concern.
#[derive(Debug)]
pub struct Dialogs {
    fence: Fence,
    open: HashMap<String, Dialog>,
    /// Tool calls in progress, the latest started last.
    running: Vec<ItemId>,
    /// Tool call → the confirm it awaits.
    awaiting: HashMap<ItemId, String>,
    /// Tool call → its latest approval.
    approvals: HashMap<ItemId, ToolApproval>,
    /// Dialogs whose turn ended, still to be answered `cancelled`.
    cancels: Vec<String>,
}

/// `{cancelled: true}` for dialog `id`.
pub fn cancelled(id: &str) -> Value {
    json!({"type": "extension_ui_response", "id": id, "cancelled": true})
}

fn str_of<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

fn intent(action: IntentAction, scope: IntentScope) -> Option<OptionIntent> {
    Some(OptionIntent { action, scope })
}

/// A confirm's two options.
fn confirm_options() -> Vec<ApprovalOption> {
    vec![
        ApprovalOption {
            option_id: CONFIRM_YES.to_owned(),
            label: "Yes".to_owned(),
            description: None,
            intent: intent(IntentAction::Allow, IntentScope::Once),
            target_mode: None,
            subject: None,
        },
        ApprovalOption {
            option_id: CONFIRM_NO.to_owned(),
            label: "No".to_owned(),
            description: None,
            intent: intent(IntentAction::Reject, IntentScope::Once),
            target_mode: None,
            subject: None,
        },
    ]
}

fn is_tool(body: &ItemBody) -> bool {
    matches!(body, ItemBody::ToolCall(_))
}

impl Dialogs {
    pub fn new(fence: Fence) -> Self {
        Self {
            fence,
            open: HashMap::new(),
            running: Vec::new(),
            awaiting: HashMap::new(),
            approvals: HashMap::new(),
            cancels: Vec::new(),
        }
    }

    /// Whether dialog `id` is open.
    pub fn is_open(&self, id: &str) -> bool {
        self.open.contains_key(id)
    }

    /// An `extension_ui_request` that came during `turn_id` (`None`:
    /// between turns).
    pub fn on_request(&mut self, frame: &Value, turn_id: Option<TurnId>) -> Incoming {
        let id = str_of(frame, "id").unwrap_or_default();
        let name = str_of(frame, "method").unwrap_or_default();
        if name == "notify" {
            let severity = match str_of(frame, "notifyType") {
                Some("warning") => NoticeSeverity::Warning,
                Some("error") => NoticeSeverity::Error,
                _ => NoticeSeverity::Info,
            };
            let text = str_of(frame, "message").unwrap_or_default().to_owned();
            return Incoming::Notice { severity, text };
        }
        if IGNORED.contains(&name) {
            tracing::debug!(
                target: "codeg_lib::drivers::pi::requests",
                method = name,
                "ignored a pi extension ui call codeg has no place for"
            );
            return Incoming::Ignore;
        }
        let Some(method) = Method::of(name).filter(|_| !id.is_empty()) else {
            tracing::debug!(
                target: "codeg_lib::drivers::pi::requests",
                method = name,
                "answered an unknown pi extension dialog cancelled"
            );
            return if id.is_empty() {
                Incoming::Ignore
            } else {
                Incoming::Refuse {
                    frame: cancelled(id),
                }
            };
        };
        if self.open.contains_key(id) {
            return Incoming::Ignore;
        }
        let title = str_of(frame, "title").unwrap_or_default().to_owned();
        let options: Vec<String> = frame
            .get("options")
            .and_then(Value::as_array)
            .map(|options| {
                options
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        // Only the one tool running can be the confirm's; never a guess.
        let tool = match (method, self.running.as_slice()) {
            (Method::Confirm, [only]) if !self.awaiting.contains_key(only) => Some(only.clone()),
            _ => None,
        };
        let payload = match method {
            Method::Select if options.len() <= MAX_OPTIONS => RequestPayload::Question {
                questions: vec![QuestionSpec {
                    id: ANSWER_KEY.to_owned(),
                    question: title,
                    header: HEADER.to_owned(),
                    multi_select: false,
                    options: options
                        .iter()
                        .map(|label| QuestionOption {
                            label: label.clone(),
                            description: String::new(),
                        })
                        .collect(),
                    is_secret: false,
                    allow_other: false,
                }],
            },
            // More options than a question card holds: one choice field.
            Method::Select => RequestPayload::Form {
                server: None,
                message: title,
                fields: vec![FormField {
                    key: ANSWER_KEY.to_owned(),
                    title: None,
                    description: None,
                    required: true,
                    kind: FormFieldKind::Choice {
                        choices: options
                            .iter()
                            .map(|value| FormChoice {
                                value: value.clone(),
                                title: None,
                            })
                            .collect(),
                        default: None,
                    },
                }],
            },
            Method::Confirm => RequestPayload::Approval {
                subject: if tool.is_some() {
                    ApprovalSubject::Tool
                } else {
                    ApprovalSubject::Unknown
                },
                title,
                detail: str_of(frame, "message")
                    .filter(|message| !message.is_empty())
                    .map(str::to_owned),
                path: None,
                entries: Vec::new(),
                options: confirm_options(),
            },
            // Open: the card shows its free-text input alone.
            Method::Input => RequestPayload::Question {
                questions: vec![QuestionSpec {
                    id: ANSWER_KEY.to_owned(),
                    question: title,
                    header: HEADER.to_owned(),
                    multi_select: false,
                    options: Vec::new(),
                    is_secret: false,
                    allow_other: true,
                }],
            },
            Method::Editor => RequestPayload::Form {
                server: None,
                message: title,
                fields: vec![FormField {
                    key: ANSWER_KEY.to_owned(),
                    title: None,
                    description: None,
                    required: false,
                    kind: FormFieldKind::Text {
                        format: None,
                        min_length: None,
                        max_length: None,
                        default: str_of(frame, "prefill").map(str::to_owned),
                    },
                }],
            },
        };
        let timeout = match method {
            Method::Editor => None,
            _ => frame
                .get("timeout")
                .and_then(Value::as_u64)
                .filter(|ms| *ms > 0)
                .map(Duration::from_millis),
        };
        let request = Request {
            request_id: RequestId::new(id),
            turn_id: turn_id.clone(),
            item_id: tool.clone(),
            response_route: ResponseRoute::Live,
            // One opened between turns isn't any turn's.
            outlives_turn: turn_id.is_none(),
            payload,
        };
        if let Some(tool) = &tool {
            self.awaiting.insert(tool.clone(), id.to_owned());
            self.approvals.insert(
                tool.clone(),
                ToolApproval {
                    request_id: request_id_for(self.fence, &request.request_id),
                    option_id: None,
                    label: None,
                    intent: None,
                    origin: None,
                    at: None,
                },
            );
        }
        self.open.insert(
            id.to_owned(),
            Dialog {
                method,
                turn_id,
                tool: tool.clone(),
                options,
            },
        );
        Incoming::Open {
            request,
            timeout,
            tool,
        }
    }

    /// The answer to dialog `id`, which it no longer waits for; `None` when
    /// it isn't open (answered, withdrawn, lapsed, another process's).
    pub fn answer(&mut self, id: &str, answer: &RequestAnswer) -> Option<Answered> {
        let dialog = self.open.remove(id)?;
        let value = match dialog.method {
            Method::Confirm => None,
            Method::Select => text_of(answer).filter(|value| dialog.options.contains(value)),
            Method::Input | Method::Editor => text_of(answer),
        };
        let frame = match (dialog.method, answer) {
            (Method::Confirm, RequestAnswer::Option { option_id, .. })
                if option_id == CONFIRM_YES || option_id == CONFIRM_NO =>
            {
                json!({
                    "type": "extension_ui_response",
                    "id": id,
                    "confirmed": option_id == CONFIRM_YES,
                })
            }
            (Method::Confirm, _) => cancelled(id),
            (_, RequestAnswer::Decline { .. }) => cancelled(id),
            (_, _) => match value {
                Some(value) => json!({"type": "extension_ui_response", "id": id, "value": value}),
                None => cancelled(id),
            },
        };
        if let Some(tool) = &dialog.tool {
            self.awaiting.remove(tool);
            let chosen = match answer {
                RequestAnswer::Option { option_id, .. } => confirm_options()
                    .into_iter()
                    .find(|option| option.option_id == *option_id),
                _ => None,
            };
            let approval = self.approvals.entry(tool.clone()).or_insert(ToolApproval {
                request_id: request_id_for(self.fence, &RequestId::new(id)),
                option_id: None,
                label: None,
                intent: None,
                origin: None,
                at: None,
            });
            // A decline is a "No".
            let chosen = chosen.or_else(|| {
                confirm_options()
                    .into_iter()
                    .find(|option| option.option_id == CONFIRM_NO)
            });
            if let Some(option) = chosen {
                approval.option_id = Some(option.option_id);
                approval.label = Some(option.label);
                approval.intent = option.intent;
            }
            approval.at = Some(Utc::now());
        }
        Some(Answered {
            frame,
            tool: dialog.tool,
        })
    }

    /// Dialog `id`'s timeout passed: Pi resolved it on its own. `None` when
    /// it was answered or withdrawn first.
    pub fn expire(&mut self, id: &str) -> Option<Lapsed> {
        let dialog = self.open.remove(id)?;
        if let Some(tool) = &dialog.tool {
            self.awaiting.remove(tool);
        }
        Some(Lapsed { tool: dialog.tool })
    }

    /// `cancel` stopped the turn: its dialogs, forgotten, to be withdrawn and
    /// answered `cancelled`. `preparing`: Pi hasn't answered a prompt yet, and
    /// one opened outside any turn may be what holds it.
    pub fn stop(&mut self, preparing: bool) -> Vec<String> {
        let mut ids: Vec<String> = self
            .open
            .iter()
            .filter(|(_, dialog)| preparing || dialog.turn_id.is_some())
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        for id in &ids {
            self.expire(id);
        }
        ids
    }

    /// Every open dialog, forgotten: the ids, for a process that is gone
    /// (its requests are withdrawn by whoever replaces it).
    pub fn drain(&mut self) -> Vec<String> {
        self.awaiting.clear();
        let mut ids: Vec<String> = self.open.drain().map(|(id, _)| id).collect();
        ids.sort();
        ids
    }

    /// The dialogs whose turn ended, to answer `cancelled`.
    pub fn take_cancels(&mut self) -> Vec<String> {
        std::mem::take(&mut self.cancels)
    }

    /// Follow `effects` about to be delivered: tool calls starting and
    /// ending, items rebound, turns ending (their dialogs go). A tool call
    /// awaiting a confirm shows `pending`, and every upsert of a tool call
    /// carries its latest approval.
    pub fn decorate(&mut self, effects: &mut [Effect]) {
        for effect in effects.iter_mut() {
            match effect {
                Effect::Event(AgentEvent::ItemUpsert { item }) if is_tool(&item.body) => {
                    let open = matches!(item.status, ItemStatus::Pending | ItemStatus::InProgress);
                    if open {
                        if !self.running.contains(&item.id) {
                            self.running.push(item.id.clone());
                        }
                        if self.awaiting.contains_key(&item.id) {
                            item.status = ItemStatus::Pending;
                        }
                    } else {
                        self.running.retain(|tool| *tool != item.id);
                    }
                    if let (Some(approval), ItemBody::ToolCall(call)) =
                        (self.approvals.get(&item.id), &mut item.body)
                    {
                        call.approval = Some(approval.clone());
                    }
                }
                Effect::Event(AgentEvent::ItemClose { item_id, .. }) => {
                    self.running.retain(|tool| tool != item_id);
                }
                Effect::Event(AgentEvent::ItemRebind { from, to }) => self.rebind(from, to),
                Effect::TurnEnded(end) => {
                    let ended: Vec<String> = self
                        .open
                        .iter()
                        .filter(|(_, dialog)| dialog.turn_id.as_ref() == Some(&end.turn.turn_id))
                        .map(|(id, _)| id.clone())
                        .collect();
                    for id in ended {
                        if let Some(dialog) = self.open.remove(&id) {
                            if let Some(tool) = &dialog.tool {
                                self.awaiting.remove(tool);
                            }
                        }
                        self.cancels.push(id);
                    }
                    self.cancels.sort();
                }
                _ => {}
            }
        }
    }

    fn rebind(&mut self, from: &ItemId, to: &ItemId) {
        for tool in &mut self.running {
            if tool == from {
                *tool = to.clone();
            }
        }
        if let Some(id) = self.awaiting.remove(from) {
            self.awaiting.insert(to.clone(), id);
        }
        if let Some(approval) = self.approvals.remove(from) {
            self.approvals.insert(to.clone(), approval);
        }
        for dialog in self.open.values_mut() {
            if dialog.tool.as_ref() == Some(from) {
                dialog.tool = Some(to.clone());
            }
        }
    }
}

/// The text an answer gives: a question's first label, a form's value.
fn text_of(answer: &RequestAnswer) -> Option<String> {
    match answer {
        RequestAnswer::Answers { answers } => answers
            .iter()
            .find(|reply| reply.question_id == ANSWER_KEY)
            .or_else(|| answers.first())
            .and_then(|reply| reply.labels.first())
            .cloned(),
        RequestAnswer::Form { values } => form_text(values),
        _ => None,
    }
}

fn form_text(values: &BTreeMap<String, Value>) -> Option<String> {
    match values.get(ANSWER_KEY)? {
        Value::String(text) => Some(text.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{Item, QuestionReply, StopReason, ToolCall, ToolCanonical};

    use super::*;
    use crate::driver::{TurnEnd, TurnRef};

    const FENCE: Fence = Fence(3);

    fn tool_item(id: &str, status: ItemStatus) -> Item {
        Item {
            id: ItemId::new(id),
            turn_id: Some(TurnId::new("t1")),
            parent_id: None,
            status,
            at: None,
            body: ItemBody::ToolCall(Box::new(ToolCall {
                name: "bash".to_owned(),
                canonical: ToolCanonical::Shell,
                title: None,
                kind: None,
                input: None,
                input_streaming: None,
                output: None,
                images: Vec::new(),
                exit_code: None,
                changes: Vec::new(),
                terminal_ref: None,
                locations: Vec::new(),
                approval: None,
                subagent_ref: None,
                extra: None,
            })),
        }
    }

    fn upsert(item: Item) -> Effect {
        Effect::Event(AgentEvent::ItemUpsert { item })
    }

    fn upserted(effects: &[Effect]) -> &Item {
        match &effects[0] {
            Effect::Event(AgentEvent::ItemUpsert { item }) => item,
            other => panic!("expected an upsert, got {other:?}"),
        }
    }

    fn turn_one() -> Option<TurnId> {
        Some(TurnId::new("t1"))
    }

    fn open(dialogs: &mut Dialogs, frame: Value) -> (Request, Option<Duration>, Option<ItemId>) {
        match dialogs.on_request(&frame, turn_one()) {
            Incoming::Open {
                request,
                timeout,
                tool,
            } => (request, timeout, tool),
            other => panic!("expected a request, got {other:?}"),
        }
    }

    fn reply(label: &str) -> RequestAnswer {
        RequestAnswer::Answers {
            answers: vec![QuestionReply {
                question_id: ANSWER_KEY.to_owned(),
                labels: vec![label.to_owned()],
            }],
        }
    }

    #[test]
    fn a_select_is_a_question_answered_with_the_option_s_text() {
        let mut dialogs = Dialogs::new(FENCE);
        let frame = json!({
            "type": "extension_ui_request",
            "id": "d1",
            "method": "select",
            "title": "Pick one",
            "options": ["alpha", "beta"],
            "timeout": 5000,
        });
        let (request, timeout, tool) = open(&mut dialogs, frame);
        assert_eq!(request.request_id.as_str(), "d1");
        assert_eq!(request.turn_id, turn_one());
        assert!(!request.outlives_turn);
        assert_eq!(timeout, Some(Duration::from_secs(5)));
        assert_eq!(tool, None);
        let RequestPayload::Question { questions } = &request.payload else {
            panic!("expected a question, got {:?}", request.payload);
        };
        assert_eq!(questions[0].question, "Pick one");
        assert!(!questions[0].allow_other);
        assert_eq!(questions[0].options.len(), 2);

        let answered = dialogs.answer("d1", &reply("beta")).expect("open");
        assert_eq!(
            answered.frame,
            json!({"type": "extension_ui_response", "id": "d1", "value": "beta"})
        );
        // One answer per dialog.
        assert!(dialogs.answer("d1", &reply("alpha")).is_none());
    }

    #[test]
    fn a_select_answer_pi_didn_t_offer_or_a_decline_is_cancelled() {
        let mut dialogs = Dialogs::new(FENCE);
        for id in ["d1", "d2"] {
            open(
                &mut dialogs,
                json!({"id": id, "method": "select", "title": "Pick", "options": ["a", "b"]}),
            );
        }
        let other = dialogs.answer("d1", &reply("c")).unwrap();
        assert_eq!(other.frame, cancelled("d1"));
        let declined = dialogs
            .answer("d2", &RequestAnswer::Decline { feedback: None })
            .unwrap();
        assert_eq!(declined.frame, cancelled("d2"));
    }

    #[test]
    fn a_long_select_is_one_choice_field() {
        let mut dialogs = Dialogs::new(FENCE);
        let options = ["1", "2", "3", "4", "5"];
        let frame = json!({"id": "d1", "method": "select", "title": "Pick", "options": options});
        let (request, _, _) = open(&mut dialogs, frame);
        let RequestPayload::Form { fields, .. } = &request.payload else {
            panic!("expected a form, got {:?}", request.payload);
        };
        assert!(matches!(
            &fields[0].kind,
            FormFieldKind::Choice { choices, .. } if choices.len() == 5
        ));
        let answered = dialogs
            .answer(
                "d1",
                &RequestAnswer::Form {
                    values: BTreeMap::from([(ANSWER_KEY.to_owned(), json!("5"))]),
                },
            )
            .unwrap();
        assert_eq!(answered.frame["value"], "5");
    }

    #[test]
    fn input_and_editor_are_answered_with_the_text() {
        let mut dialogs = Dialogs::new(FENCE);
        let (input, _, _) = open(
            &mut dialogs,
            json!({"id": "i1", "method": "input", "title": "Name?", "placeholder": "name"}),
        );
        let RequestPayload::Question { questions } = &input.payload else {
            panic!("expected a question, got {:?}", input.payload);
        };
        assert!(questions[0].options.is_empty());
        let (editor, timeout, _) = open(
            &mut dialogs,
            json!({"id": "e1", "method": "editor", "title": "Edit", "prefill": "draft"}),
        );
        assert_eq!(timeout, None);
        let RequestPayload::Form { fields, message, .. } = &editor.payload else {
            panic!("expected a form, got {:?}", editor.payload);
        };
        assert_eq!(message, "Edit");
        assert!(matches!(
            &fields[0].kind,
            FormFieldKind::Text { default: Some(text), .. } if text == "draft"
        ));

        let named = dialogs.answer("i1", &reply("codeg")).unwrap();
        assert_eq!(named.frame["value"], "codeg");
        let edited = dialogs
            .answer(
                "e1",
                &RequestAnswer::Form {
                    values: BTreeMap::from([(ANSWER_KEY.to_owned(), json!("line one\nline two"))]),
                },
            )
            .unwrap();
        assert_eq!(edited.frame["value"], "line one\nline two");
    }

    #[test]
    fn a_confirm_during_a_tool_is_its_approval_and_holds_it_pending() {
        let mut dialogs = Dialogs::new(FENCE);
        let mut started = [upsert(tool_item("tool-1", ItemStatus::InProgress))];
        dialogs.decorate(&mut started);
        assert_eq!(upserted(&started).status, ItemStatus::InProgress);

        let (request, _, tool) = open(
            &mut dialogs,
            json!({"id": "c1", "method": "confirm", "title": "Run it?", "message": "bash"}),
        );
        assert_eq!(tool, Some(ItemId::new("tool-1")));
        assert_eq!(request.item_id, tool);
        let RequestPayload::Approval {
            subject,
            detail,
            options,
            ..
        } = &request.payload
        else {
            panic!("expected an approval, got {:?}", request.payload);
        };
        assert_eq!(*subject, ApprovalSubject::Tool);
        assert_eq!(detail.as_deref(), Some("bash"));
        assert_eq!(options.len(), 2);

        // While it waits, the tool shows as awaiting approval.
        let mut held = [upsert(tool_item("tool-1", ItemStatus::InProgress))];
        dialogs.decorate(&mut held);
        let item = upserted(&held);
        assert_eq!(item.status, ItemStatus::Pending);
        let ItemBody::ToolCall(call) = &item.body else {
            unreachable!()
        };
        let approval = call.approval.as_ref().expect("the open approval");
        assert_eq!(approval.request_id.as_str(), "g3:c1");
        assert_eq!(approval.option_id, None);

        let answer = RequestAnswer::Option {
            option_id: CONFIRM_YES.to_owned(),
            feedback: None,
        };
        let answered = dialogs.answer("c1", &answer).unwrap();
        assert_eq!(
            answered.frame,
            json!({"type": "extension_ui_response", "id": "c1", "confirmed": true})
        );
        assert_eq!(answered.tool, Some(ItemId::new("tool-1")));
        let mut running = [upsert(tool_item("tool-1", ItemStatus::InProgress))];
        dialogs.decorate(&mut running);
        let item = upserted(&running);
        assert_eq!(item.status, ItemStatus::InProgress);
        let ItemBody::ToolCall(call) = &item.body else {
            unreachable!()
        };
        let approval = call.approval.as_ref().unwrap();
        assert_eq!(approval.option_id.as_deref(), Some(CONFIRM_YES));
        assert_eq!(approval.label.as_deref(), Some("Yes"));
        assert!(approval.at.is_some());
    }

    /// The page says these in the user's language (`agent-label-vocabulary`,
    /// whose test reads the same file).
    #[test]
    fn a_confirm_s_options_are_ones_the_page_has_words_for() {
        let worded: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../codeg-protocol/tests/fixtures/approval-options.json"
        )))
        .unwrap();
        assert_eq!(json!(confirm_options()), worded["pi"]["options"]);
    }

    #[test]
    fn a_confirm_during_parallel_tools_or_a_held_one_stands_alone() {
        let mut dialogs = Dialogs::new(FENCE);
        dialogs.decorate(&mut [
            upsert(tool_item("tool-1", ItemStatus::InProgress)),
            upsert(tool_item("tool-2", ItemStatus::InProgress)),
        ]);
        let (request, _, tool) = open(
            &mut dialogs,
            json!({"id": "c1", "method": "confirm", "title": "Run it?"}),
        );
        assert_eq!(tool, None);
        assert_eq!(request.item_id, None);
        assert!(matches!(
            &request.payload,
            RequestPayload::Approval { subject: ApprovalSubject::Unknown, .. }
        ));
        // Neither tool shows as awaiting it, nor carries it.
        let mut both = [
            upsert(tool_item("tool-1", ItemStatus::InProgress)),
            upsert(tool_item("tool-2", ItemStatus::InProgress)),
        ];
        dialogs.decorate(&mut both);
        for effect in &both {
            let Effect::Event(AgentEvent::ItemUpsert { item }) = effect else {
                unreachable!()
            };
            assert_eq!(item.status, ItemStatus::InProgress, "{}", item.id);
            let ItemBody::ToolCall(call) = &item.body else {
                unreachable!()
            };
            assert!(call.approval.is_none(), "{}", item.id);
        }
        let answer = RequestAnswer::Option {
            option_id: CONFIRM_YES.to_owned(),
            feedback: None,
        };
        let answered = dialogs.answer("c1", &answer).unwrap();
        assert_eq!(answered.tool, None);
        assert_eq!(answered.frame["confirmed"], true);

        // One tool left, then a second confirm while the first is held:
        // the second stands alone too.
        dialogs.decorate(&mut [Effect::Event(AgentEvent::ItemClose {
            item_id: ItemId::new("tool-2"),
            status: ItemStatus::Completed,
        })]);
        let (_, _, first) = open(
            &mut dialogs,
            json!({"id": "c2", "method": "confirm", "title": "Run it?"}),
        );
        assert_eq!(first, Some(ItemId::new("tool-1")));
        let (second, _, tool) = open(
            &mut dialogs,
            json!({"id": "c3", "method": "confirm", "title": "Really?"}),
        );
        assert_eq!(tool, None);
        assert_eq!(second.item_id, None);
    }

    #[test]
    fn a_confirm_answered_no_or_declined() {
        let mut dialogs = Dialogs::new(FENCE);
        open(&mut dialogs, json!({"id": "c1", "method": "confirm", "title": "Sure?"}));
        open(&mut dialogs, json!({"id": "c2", "method": "confirm", "title": "Sure?"}));
        let no = RequestAnswer::Option {
            option_id: CONFIRM_NO.to_owned(),
            feedback: None,
        };
        assert_eq!(dialogs.answer("c1", &no).unwrap().frame["confirmed"], false);
        let declined = dialogs
            .answer("c2", &RequestAnswer::Decline { feedback: None })
            .unwrap();
        assert_eq!(declined.frame, cancelled("c2"));
    }

    #[test]
    fn a_rebound_tool_keeps_its_approval() {
        let mut dialogs = Dialogs::new(FENCE);
        dialogs.decorate(&mut [upsert(tool_item("live", ItemStatus::InProgress))]);
        open(&mut dialogs, json!({"id": "c1", "method": "confirm", "title": "Run?"}));
        dialogs.decorate(&mut [Effect::Event(AgentEvent::ItemRebind {
            from: ItemId::new("live"),
            to: ItemId::new("durable"),
        })]);
        let mut held = [upsert(tool_item("durable", ItemStatus::InProgress))];
        dialogs.decorate(&mut held);
        assert_eq!(upserted(&held).status, ItemStatus::Pending);
        let answered = dialogs
            .answer(
                "c1",
                &RequestAnswer::Option {
                    option_id: CONFIRM_YES.to_owned(),
                    feedback: None,
                },
            )
            .unwrap();
        assert_eq!(answered.tool, Some(ItemId::new("durable")));
    }

    #[test]
    fn notify_is_a_notice_and_tui_calls_are_ignored() {
        let mut dialogs = Dialogs::new(FENCE);
        let frame = json!({
            "id": "n1",
            "method": "notify",
            "message": "careful",
            "notifyType": "warning",
        });
        match dialogs.on_request(&frame, None) {
            Incoming::Notice { severity, text } => {
                assert_eq!(severity, NoticeSeverity::Warning);
                assert_eq!(text, "careful");
            }
            other => panic!("expected a notice, got {other:?}"),
        }
        for method in IGNORED {
            let frame = json!({"id": "x", "method": method});
            assert!(matches!(dialogs.on_request(&frame, None), Incoming::Ignore));
        }
        assert!(!dialogs.is_open("n1"));
    }

    #[test]
    fn an_unknown_method_is_answered_cancelled_at_once() {
        let mut dialogs = Dialogs::new(FENCE);
        let frame = json!({"id": "u1", "method": "pickColor", "title": "Colour?"});
        match dialogs.on_request(&frame, turn_one()) {
            Incoming::Refuse { frame } => assert_eq!(frame, cancelled("u1")),
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert!(!dialogs.is_open("u1"));
    }

    #[test]
    fn a_dialog_between_turns_outlives_turns() {
        let mut dialogs = Dialogs::new(FENCE);
        let frame = json!({"id": "a1", "method": "input", "title": "Token name?"});
        let Incoming::Open { request, .. } = dialogs.on_request(&frame, None) else {
            panic!("expected a request");
        };
        assert_eq!(request.turn_id, None);
        assert!(request.outlives_turn);
    }

    #[test]
    fn a_turn_s_end_forgets_its_dialogs_and_cancels_them_at_pi() {
        let mut dialogs = Dialogs::new(FENCE);
        dialogs.decorate(&mut [upsert(tool_item("tool-1", ItemStatus::InProgress))]);
        open(&mut dialogs, json!({"id": "c1", "method": "confirm", "title": "Run?"}));
        let aside = json!({"id": "a1", "method": "input", "title": "Name?"});
        assert!(matches!(dialogs.on_request(&aside, None), Incoming::Open { .. }));
        dialogs.decorate(&mut [Effect::TurnEnded(TurnEnd {
            turn: TurnRef {
                turn_id: TurnId::new("t1"),
                attempt: 1,
            },
            stop_reason: StopReason::Cancelled,
            failure: None,
        })]);
        assert!(!dialogs.is_open("c1"));
        assert!(dialogs.is_open("a1"), "a dialog of no turn outlives it");
        assert_eq!(dialogs.take_cancels(), ["c1"]);
        assert!(dialogs.take_cancels().is_empty());
        let late = RequestAnswer::Option {
            option_id: CONFIRM_YES.to_owned(),
            feedback: None,
        };
        assert!(dialogs.answer("c1", &late).is_none());
        // The tool no longer awaits it.
        let mut after = [upsert(tool_item("tool-1", ItemStatus::InProgress))];
        dialogs.decorate(&mut after);
        assert_eq!(upserted(&after).status, ItemStatus::InProgress);
    }

    #[test]
    fn a_lapsed_dialog_is_gone() {
        let mut dialogs = Dialogs::new(FENCE);
        let frame = json!({
            "id": "s1",
            "method": "select",
            "title": "Pick",
            "options": ["a"],
            "timeout": 10,
        });
        open(&mut dialogs, frame);
        assert!(dialogs.expire("s1").is_some());
        assert!(dialogs.expire("s1").is_none());
        assert!(dialogs.answer("s1", &reply("a")).is_none());
    }

    #[test]
    fn a_process_exit_drains_every_dialog() {
        let mut dialogs = Dialogs::new(FENCE);
        open(&mut dialogs, json!({"id": "b", "method": "input", "title": "?"}));
        open(&mut dialogs, json!({"id": "a", "method": "input", "title": "?"}));
        assert_eq!(dialogs.drain(), ["a", "b"]);
        assert!(!dialogs.is_open("a"));
    }
}
