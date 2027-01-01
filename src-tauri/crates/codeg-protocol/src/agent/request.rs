//! Requests that wait for an answer (DESIGN §2.4, §6, §16.1): approvals
//! (tool, plan, workspace trust, hooks, …), questions, forms and URL
//! elicitations. The RequestBroker holds them, resolves them with
//! compare-and-swap, and hands the winning answer to `AgentDriver::respond`.
//! Every card can be declined.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};

use super::ids::{ItemId, RequestId, TurnId};
use crate::acp::question::QuestionSpec;

/// One open request: who it belongs to, how it can be answered, and what it
/// asks (flattened: `{"request_id", …, "type": "approval", …}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub request_id: RequestId,
    /// The turn it belongs to; absent for a request outside any turn (a
    /// workspace-trust card before the session starts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
    /// The item it concerns (the tool call of an approval), when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<ItemId>,
    pub response_route: ResponseRoute,
    /// The request survives its turn's end (a Codex asynchronous question, a
    /// Claude `can_use_tool{non_blocking}`) and doesn't hold turn end. Only
    /// turn end: a destroyed or replaced session withdraws it regardless.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outlives_turn: bool,
    #[serde(flatten)]
    pub payload: RequestPayload,
}

/// How an answer reaches the agent, which says whether it can still be
/// answered after a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseRoute {
    /// Over the live connection only; lost with the session.
    Live,
    /// As a message to the agent, so it can still be answered in a later
    /// session.
    Message,
    /// Can't be answered once the session that asked is gone, and can't be
    /// re-asked.
    NotResumable,
}

/// What a request asks. Open: an unknown `type` reads as
/// [`RequestPayload::Unknown`], which a client can still decline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum RequestPayload {
    /// Choose one of the agent's own options. Plan approvals, workspace trust
    /// and hooks review are approvals too, told apart by `subject`.
    Approval {
        subject: ApprovalSubject,
        title: String,
        /// Markdown body: the plan of a plan approval, what the folder would
        /// run for a trust card, the agent's explanation for a tool.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        /// The folder or file it is about (trust cards, file approvals).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// What the card lists: hooks, MCP servers, imported files.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        entries: Vec<String>,
        options: Vec<ApprovalOption>,
    },
    Question {
        questions: Vec<QuestionSpec>,
    },
    /// An elicitation form.
    Form {
        /// The MCP server asking, when it is one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server: Option<String>,
        message: String,
        fields: Vec<FormField>,
    },
    /// Asks the user to open a URL and finish something there.
    Url {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server: Option<String>,
        message: String,
        url: String,
    },
    #[serde(other)]
    Unknown,
}

/// What an approval is about. Open: unknown reads as
/// [`ApprovalSubject::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ApprovalSubject {
    /// A tool call (`Request.item_id`).
    Tool,
    /// A plan; options carry the mode to continue in.
    Plan,
    /// "Trust this folder?" (§6), opened by ConnectionShell before the driver
    /// starts.
    WorkspaceTrust,
    /// Codex "Hooks need review" (§6).
    Hooks,
    /// Claude's per-server `.mcp.json` question (§6).
    McpServers,
    /// Claude's external `CLAUDE.md` imports question (§16.2).
    ExternalImports,
    #[serde(other)]
    Unknown,
}

/// One option of an approval: the agent's own option, unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalOption {
    /// The native option id; the driver maps it back to the exact native
    /// decision.
    pub option_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// For display and the hidden rank only, never to pick a decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<OptionIntent>,
    /// The mode a plan approval's option continues in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_mode: Option<String>,
    /// The value its label names (a command prefix, a host, a mode), for a
    /// client that says the label in another language.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
}

/// allow/reject × once/turn/session/always.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OptionIntent {
    pub action: IntentAction,
    pub scope: IntentScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentAction {
    Allow,
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentScope {
    Once,
    Turn,
    Session,
    Always,
}

/// One field of a [`RequestPayload::Form`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormField {
    /// The key its value is answered under.
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    #[serde(flatten)]
    pub kind: FormFieldKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FormFieldKind {
    Text {
        /// `email`, `uri`, `date` or `date-time`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_length: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_length: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<String>,
    },
    Number {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        integer: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        minimum: Option<Number>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        maximum: Option<Number>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<Number>,
    },
    Boolean {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<bool>,
    },
    /// Pick one.
    Choice {
        choices: Vec<FormChoice>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<String>,
    },
    /// Pick several.
    Choices {
        choices: Vec<FormChoice>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_items: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_items: Option<u32>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        default: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormChoice {
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// An answer to a request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RequestAnswer {
    /// An approval's option, by its native id.
    Option {
        option_id: String,
        /// Free text sent with it (a plan approval's "keep planning" note).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feedback: Option<String>,
    },
    /// A question set's answers.
    Answers { answers: Vec<QuestionReply> },
    /// A form's values by field key.
    Form { values: BTreeMap<String, Value> },
    /// A URL elicitation was completed.
    Accept,
    /// Declined: every card can be.
    Decline {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feedback: Option<String>,
    },
}

/// One answered question: the chosen labels, or the typed "Other" text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionReply {
    pub question_id: String,
    pub labels: Vec<String>,
}

/// Why a request went away unanswered. Open: unknown reads as
/// [`CancelCause::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CancelCause {
    /// Its turn ended (or was cancelled) and it doesn't outlive turns.
    TurnEnded,
    /// The agent withdrew it (ACP `$/cancel_request`, Codex
    /// `serverRequest/resolved`, a Claude control cancel).
    AgentWithdrew,
    /// It timed out on the agent's side (Pi dialogs).
    TimedOut,
    /// The session that asked was destroyed or replaced (process exit,
    /// reconnect).
    SessionEnded,
    /// The conversation moved to another instance (§5B).
    Moved,
    #[serde(other)]
    Other,
}

/// Who answered. Mirrors the existing `PermissionAnswerOrigin`. Open: unknown
/// reads as [`AnswerOrigin::Other`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AnswerOrigin {
    /// A person, on the card in a Codeg window (desktop, web, phone).
    User,
    /// A chat channel's `/approve` / `/deny` or its auto-approve.
    ChatChannel,
    /// The policy of a headless `codeg-cli` run.
    CliPolicy { run_id: String },
    /// An assistant answering for its owner.
    Assistant { bot_id: i32 },
    /// The owner, on an assistant's page.
    AssistantPage,
    /// An extension (`dev:` prefixed for a linked development folder).
    Extension { instance: String },
    /// Nobody: a request of an agent another agent started, refused this once
    /// after it waited in vain.
    Unattended,
    /// Codeg, for an agent another agent started: the user lets the one that
    /// started it do everything.
    Parent,
    /// The agent's own reviewer, in place of the user (Codex's auto-review).
    AutoReview,
    #[serde(other)]
    Other,
}

/// The compare-and-swap result of answering a request: only the first answer
/// takes effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RespondOutcome {
    /// This answer won and went to the agent.
    Applied,
    /// Another answer won first.
    AlreadyResolved,
    /// No such open request: withdrawn, unknown, or from an older session.
    Gone,
}
