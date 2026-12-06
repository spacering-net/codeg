//! How a user turn's text reads when an edited message is matched against the
//! parse — shared by `codeg_lib`'s `acp::rewind` (which re-exports it at its
//! old path) and the history parsers' tests.

use crate::models::message::{ContentBlock, MessageTurn};

/// The text of a user turn as both sides compare it: its text blocks joined,
/// whitespace runs collapsed. The frontend sends the same join of the turn it
/// renders (`handleEditUserTurn`).
pub fn user_turn_text(turn: &MessageTurn) -> String {
    let joined: String = turn
        .blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    joined.split_whitespace().collect::<Vec<_>>().join(" ")
}
