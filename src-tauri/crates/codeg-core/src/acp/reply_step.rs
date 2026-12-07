//! The steps and text runs a personal agent's reply is drawn from: the data
//! half of `acp::reply_turn`, split out of it for the crate layering (the
//! models in `codeg-core` name them; the state machine that builds them stays
//! with the ACP runtime).

use serde::{Deserialize, Serialize};

/// A step as the page draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ReplyStep {
    /// A run of main-thread text, quote markers removed.
    Text { n: u32, text: String },
    /// Anything else, drawn as one line.
    Step {
        n: u32,
        /// The tool call, for a step that is one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// ACP's tool kind (`read`, `edit`, `execute`, `search`, `fetch`, …),
        /// or `think`, `plan`, `compact`, `question` for the steps that are no
        /// ordinary tool call.
        kind: String,
        /// As the agent reported it; the page cleans it for display.
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        /// Waiting on the owner: a permission, a question, a plan approval.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        awaiting: bool,
    },
}

impl ReplyStep {
    /// The step's ordinal in its turn — the page keys the slot on it.
    pub fn n(&self) -> u32 {
        match self {
            ReplyStep::Text { n, .. } | ReplyStep::Step { n, .. } => *n,
        }
    }
}

/// The last text run of a turn: the reply's body once the turn ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyText {
    pub n: u32,
    pub text: String,
    /// The ids of the quote markers this run wrote, in order — what the
    /// reply's body names, apart from the runs before it (progress notes,
    /// text a later run replaced).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quotes: Vec<i64>,
}
