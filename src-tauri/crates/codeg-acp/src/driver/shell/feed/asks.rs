//! The contract's questions, forms and links as Codeg's question cards show
//! them, and the answers both ways: a card's answer to the agent, and an
//! answer that took effect to the card's record.

use std::str::FromStr;

use codeg_extension::InstanceId;
use codeg_protocol::acp::question::{QuestionOption, QuestionSpec};
use codeg_protocol::agent::{
    AnswerOrigin as ContractOrigin, FormField, FormFieldKind, QuestionReply, RequestAnswer,
    RequestPayload,
};
use serde_json::{Number, Value};

use crate::acp::question::{synthesize_header, QuestionAnswer, QuestionAnswerItem};
use crate::acp::types::{AnswerOrigin, PermissionAnswerOrigin};

/// The one question of a link, and of a form that asks for nothing.
const CONFIRM_ID: &str = "confirm";
const CONTINUE: &str = "Continue";
const DECLINE: &str = "Decline";
const YES: &str = "Yes";
const NO: &str = "No";

/// The questions a card shows for `payload`; `None` for one that isn't
/// answered with a question card.
pub(crate) fn question_specs(payload: &RequestPayload) -> Option<Vec<QuestionSpec>> {
    match payload {
        RequestPayload::Question { questions } => Some(questions.clone()),
        RequestPayload::Form {
            message, fields, ..
        } if fields.is_empty() => Some(vec![confirmation(message.clone())]),
        RequestPayload::Form {
            message, fields, ..
        } => Some(
            fields
                .iter()
                .enumerate()
                .map(|(index, field)| field_question(message, field, index == 0))
                .collect(),
        ),
        RequestPayload::Url { message, url, .. } => {
            Some(vec![confirmation(join_lines(&[message.as_str(), url.as_str()]))])
        }
        _ => None,
    }
}

fn confirmation(question: String) -> QuestionSpec {
    QuestionSpec {
        id: CONFIRM_ID.to_owned(),
        header: synthesize_header("Confirm"),
        question,
        multi_select: false,
        options: vec![option(CONTINUE), option(DECLINE)],
        is_secret: false,
        allow_other: false,
    }
}

/// `first`: the form's own message goes above its first question.
fn field_question(message: &str, field: &FormField, first: bool) -> QuestionSpec {
    let name = field.title.as_deref().unwrap_or(&field.key);
    let intro = if first { message } else { "" };
    let description = field.description.as_deref().unwrap_or_default();
    let (multi_select, options) = match &field.kind {
        FormFieldKind::Text { .. } | FormFieldKind::Number { .. } => (false, Vec::new()),
        FormFieldKind::Boolean { .. } => (false, vec![option(YES), option(NO)]),
        FormFieldKind::Choice { choices, .. } => (
            false,
            choices
                .iter()
                .map(|choice| option(choice.title.as_deref().unwrap_or(&choice.value)))
                .collect(),
        ),
        FormFieldKind::Choices { choices, .. } => (
            true,
            choices
                .iter()
                .map(|choice| option(choice.title.as_deref().unwrap_or(&choice.value)))
                .collect(),
        ),
    };
    let is_secret = matches!(
        &field.kind,
        FormFieldKind::Text { format: Some(format), .. } if format == "password"
    );
    QuestionSpec {
        id: field.key.clone(),
        question: join_lines(&[intro, name, description]),
        header: synthesize_header(name),
        multi_select,
        allow_other: options.is_empty(),
        options,
        is_secret,
    }
}

fn option(label: &str) -> QuestionOption {
    QuestionOption {
        label: label.to_owned(),
        description: String::new(),
    }
}

fn join_lines(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// What the card's `answer` to `payload` is to the agent.
pub(crate) fn request_answer(payload: &RequestPayload, answer: &QuestionAnswer) -> RequestAnswer {
    let labels_of = |id: &str| {
        answer
            .answers
            .iter()
            .find(|item| item.question_id == id)
            .map(|item| item.labels.as_slice())
            .unwrap_or_default()
    };
    let declined = answer.declined || labels_of(CONFIRM_ID).iter().any(|label| label == DECLINE);
    match payload {
        RequestPayload::Question { .. } if !answer.declined => RequestAnswer::Answers {
            answers: answer
                .answers
                .iter()
                .map(|item| QuestionReply {
                    question_id: item.question_id.clone(),
                    labels: item.labels.clone(),
                })
                .collect(),
        },
        RequestPayload::Form { fields, .. }
            if !answer.declined && !(fields.is_empty() && declined) =>
        {
            RequestAnswer::Form {
                values: fields
                    .iter()
                    .filter_map(|field| {
                        let value = field_value(&field.kind, labels_of(&field.key))?;
                        Some((field.key.clone(), value))
                    })
                    .collect(),
            }
        }
        RequestPayload::Url { .. } if !declined => RequestAnswer::Accept,
        _ => RequestAnswer::Decline { feedback: None },
    }
}

/// A field's value; `None` leaves it out.
fn field_value(kind: &FormFieldKind, labels: &[String]) -> Option<Value> {
    let label = labels.first()?;
    let picked = |choices: &[codeg_protocol::agent::FormChoice], label: &String| {
        choices
            .iter()
            .find(|choice| choice.title.as_ref() == Some(label) || choice.value == *label)
            .map_or_else(|| label.clone(), |choice| choice.value.clone())
    };
    Some(match kind {
        FormFieldKind::Text { .. } => Value::String(label.clone()),
        FormFieldKind::Number { integer, .. } => {
            let typed = label.trim();
            let number = if *integer {
                typed.parse::<i64>().ok().map(Number::from)
            } else {
                typed.parse::<f64>().ok().and_then(Number::from_f64)
            };
            // Not a number: the agent says what is wrong with it.
            number.map_or_else(|| Value::String(label.clone()), Value::Number)
        }
        FormFieldKind::Boolean { .. } => Value::Bool(label == YES),
        FormFieldKind::Choice { choices, .. } => Value::String(picked(choices, label)),
        FormFieldKind::Choices { choices, .. } => labels
            .iter()
            .map(|label| Value::String(picked(choices, label)))
            .collect(),
    })
}

/// [`request_answer`] the other way: the answer that took effect, as the
/// card's record keeps it.
pub(crate) fn question_answer(payload: &RequestPayload, answer: &RequestAnswer) -> QuestionAnswer {
    let answers = match (payload, answer) {
        (_, RequestAnswer::Decline { .. }) => {
            return QuestionAnswer {
                answers: Vec::new(),
                declined: true,
            };
        }
        (_, RequestAnswer::Answers { answers }) => answers
            .iter()
            .map(|reply| QuestionAnswerItem {
                question_id: reply.question_id.clone(),
                labels: reply.labels.clone(),
            })
            .collect(),
        (RequestPayload::Form { fields, .. }, RequestAnswer::Form { values })
            if !fields.is_empty() =>
        {
            fields
                .iter()
                .filter_map(|field| {
                    Some(QuestionAnswerItem {
                        question_id: field.key.clone(),
                        labels: value_labels(&field.kind, values.get(&field.key)?),
                    })
                })
                .collect()
        }
        _ => vec![QuestionAnswerItem {
            question_id: CONFIRM_ID.to_owned(),
            labels: vec![CONTINUE.to_owned()],
        }],
    };
    QuestionAnswer {
        answers,
        declined: false,
    }
}

fn value_labels(kind: &FormFieldKind, value: &Value) -> Vec<String> {
    let choices = match kind {
        FormFieldKind::Choice { choices, .. } | FormFieldKind::Choices { choices, .. } => {
            choices.as_slice()
        }
        _ => &[],
    };
    let label = |value: &Value| match value {
        Value::Bool(true) => YES.to_owned(),
        Value::Bool(false) => NO.to_owned(),
        Value::String(text) => choices
            .iter()
            .find(|choice| choice.value == *text)
            .and_then(|choice| choice.title.clone())
            .unwrap_or_else(|| text.clone()),
        other => other.to_string(),
    };
    match value {
        Value::Array(values) => values.iter().map(label).collect(),
        value => vec![label(value)],
    }
}

/// Whose answer it was, on a question card; `None`: nobody it can name.
pub(crate) fn question_origin(origin: Option<&ContractOrigin>) -> Option<AnswerOrigin> {
    Some(match origin? {
        ContractOrigin::User => AnswerOrigin::User,
        ContractOrigin::ChatChannel => AnswerOrigin::ChatChannel,
        ContractOrigin::CliPolicy { .. } => AnswerOrigin::CliPolicy,
        ContractOrigin::Assistant { bot_id } => AnswerOrigin::Assistant { bot_id: *bot_id },
        ContractOrigin::AssistantPage => AnswerOrigin::AssistantPage,
        ContractOrigin::Unattended => AnswerOrigin::Unattended,
        _ => return None,
    })
}

/// Whose answer it was, on a permission request.
pub(super) fn permission_origin(origin: Option<&ContractOrigin>) -> Option<PermissionAnswerOrigin> {
    Some(match origin? {
        ContractOrigin::User => PermissionAnswerOrigin::User,
        ContractOrigin::ChatChannel => PermissionAnswerOrigin::ChatChannel,
        ContractOrigin::CliPolicy { run_id } => PermissionAnswerOrigin::CliPolicy {
            run_id: run_id.clone(),
        },
        ContractOrigin::Assistant { bot_id } => {
            PermissionAnswerOrigin::Assistant { bot_id: *bot_id }
        }
        ContractOrigin::AssistantPage => PermissionAnswerOrigin::AssistantPage,
        ContractOrigin::Extension { instance } => PermissionAnswerOrigin::Extension {
            instance: InstanceId::from_str(instance).ok()?,
        },
        ContractOrigin::Unattended => PermissionAnswerOrigin::Unattended,
        ContractOrigin::Parent => PermissionAnswerOrigin::Parent,
        _ => return None,
    })
}

/// [`permission_origin`] the other way.
pub(crate) fn contract_permission_origin(origin: &PermissionAnswerOrigin) -> ContractOrigin {
    match origin {
        PermissionAnswerOrigin::User => ContractOrigin::User,
        PermissionAnswerOrigin::ChatChannel => ContractOrigin::ChatChannel,
        PermissionAnswerOrigin::CliPolicy { run_id } => ContractOrigin::CliPolicy {
            run_id: run_id.clone(),
        },
        PermissionAnswerOrigin::Assistant { bot_id } => {
            ContractOrigin::Assistant { bot_id: *bot_id }
        }
        PermissionAnswerOrigin::AssistantPage => ContractOrigin::AssistantPage,
        PermissionAnswerOrigin::Extension { instance } => ContractOrigin::Extension {
            instance: instance.to_string(),
        },
        PermissionAnswerOrigin::Unattended => ContractOrigin::Unattended,
        PermissionAnswerOrigin::Parent => ContractOrigin::Parent,
    }
}

/// [`question_origin`] the other way, for an answer on its way to the agent.
pub(crate) fn contract_origin(origin: &AnswerOrigin) -> ContractOrigin {
    match origin {
        AnswerOrigin::User => ContractOrigin::User,
        AnswerOrigin::AssistantPage => ContractOrigin::AssistantPage,
        AnswerOrigin::Assistant { bot_id } => ContractOrigin::Assistant { bot_id: *bot_id },
        AnswerOrigin::ChatChannel => ContractOrigin::ChatChannel,
        // The run isn't named on a question's answer.
        AnswerOrigin::CliPolicy => ContractOrigin::CliPolicy {
            run_id: String::new(),
        },
        AnswerOrigin::Unattended => ContractOrigin::Unattended,
    }
}
