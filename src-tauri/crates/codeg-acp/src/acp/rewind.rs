//! `_session/rewind`: cut the live session back to just before one of the
//! user's messages, so an edited version of it can be sent in its place.
//!
//! The request is `{sessionId, cursorId}` → `{rewound, reason?}`. The agent
//! cuts the SAME session and persists the cut, so model, mode and everything
//! before the point carry over. deepseek-acp is the ACP agent that serves it
//! (`crate::acp::dialect::deepseek`); one with another way to do it answers
//! `AcpDialect::rewind`, and the natively driven agents rewind through their
//! drivers. All share this module's types.
//!
//! **The cursor is built here, not taken from the wire**: `before:<id>`, with
//! the id the transcript already holds for the user turn
//! ([`MessageTurn::agent_message_id`]).
//!
//! **Which turn the user means** is an item of the connection's transcript,
//! whose ids are Codeg's. The fresh parse is searched for the message with its
//! text, counted from the end among the ones that say the same
//! ([`MessagePlace`]). One stopped before the agent wrote it down is not in
//! the parse, where an earlier message may say the same: the last message, as
//! long as nothing answered it, is told apart from that one ([`Unanswered`]).

pub use codeg_history::acp::rewind::*;

use agent_client_protocol::schema::v1::{ErrorCode, SessionId};
use agent_client_protocol::{Agent, ConnectionTo, UntypedMessage};

use crate::acp::error::AcpError;
use crate::models::message::{MessageTurn, TurnRole};

const REWIND_METHOD: &str = "_session/rewind";

/// What a cursor starts with; the message's id follows.
const CURSOR_BEFORE: &str = "before:";

/// A codeg-side `reason`: the agent refused the cursor itself (`-32602`) —
/// the first message, a slash command, a turn opened by a hidden message, a
/// point before the session's newest compaction on Codex. Nothing changed.
pub const REASON_UNAVAILABLE: &str = "unavailable";

/// The edited message to cut the session back for, riding on its own prompt
/// (`acp_prompt`'s `rewind`): the session is cut and the prompt admitted in one
/// step, under the prompt lock, so no other prompt and no fork can take the
/// cut session's first turn.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RewindTarget {
    /// The message as the client shows it: its item id.
    #[serde(alias = "agentMessageId")]
    pub item_id: String,
    /// The message's text as the user saw it, checked against the transcript.
    pub text: String,
    /// The user asked for the files as they were before the message, too.
    /// Only a session that rewinds files takes it (`RewindSupport::Files`).
    #[serde(default)]
    pub restore_files: bool,
}

/// A safety net only: the hold is released by the edited prompt itself a
/// moment after it is set. A caller that disappears in between frees the
/// connection when this runs out.
pub const REWIND_HOLD: std::time::Duration = std::time::Duration::from_secs(20);

/// Between the rewind and the admission of the edited prompt that follows it
/// in the same call, the prompt lock keeps out every prompt that takes it — but
/// the chat channel's `send_prompt` does not, and goes by `turn_in_flight`
/// alone. The hold covers that gap: set before the rewind is sent, it turns
/// away every prompt but the one carrying its token, which releases it.
#[derive(Debug, Clone)]
pub struct RewindHold {
    pub client_message_id: String,
    pub until: std::time::Instant,
}

impl RewindHold {
    pub fn new(client_message_id: String) -> Self {
        Self {
            client_message_id,
            until: std::time::Instant::now() + REWIND_HOLD,
        }
    }
}

/// Whether `hold` turns away a prompt carrying `message_id`: it is still
/// running and the prompt is not the edited message it waits for.
pub fn hold_blocks(hold: Option<&RewindHold>, message_id: Option<&str>) -> bool {
    hold.is_some_and(|h| {
        std::time::Instant::now() < h.until && message_id != Some(h.client_message_id.as_str())
    })
}

/// What `_session/rewind` answered. `rewound: false` always means the
/// conversation is exactly as it was; `reason` is the adapter's word for why
/// (`busy`, `backgroundWork`, `beforeCompaction`, `clearedContext`,
/// `persistFailed`, `providerRefused`) or [`REASON_UNAVAILABLE`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RewindOutcome {
    pub rewound: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl RewindOutcome {
    pub(crate) fn done() -> Self {
        Self {
            rewound: true,
            reason: None,
        }
    }

    pub(crate) fn refused(reason: impl Into<String>) -> Self {
        Self {
            rewound: false,
            reason: Some(reason.into()),
        }
    }
}

/// A message of the transcript, as a parse of the same conversation has it:
/// the one with this text (whitespace collapsed) that `repeats` later ones
/// repeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessagePlace {
    pub text: String,
    pub repeats: usize,
    /// Set for the transcript's last message while it has no answer: the one
    /// the agent may never have written down.
    pub unanswered: Option<Unanswered>,
}

/// What came before an unanswered message on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unanswered {
    /// The user's message before it, whitespace collapsed.
    pub previous: Option<String>,
    /// How many earlier messages say the same as it.
    pub copies: usize,
}

impl MessagePlace {
    /// Its index in `turns`.
    fn find(&self, turns: &[MessageTurn]) -> Option<usize> {
        turns
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, turn)| {
                matches!(turn.role, TurnRole::User) && user_turn_text(turn) == self.text
            })
            .nth(self.repeats)
            .map(|(index, _)| index)
    }

    /// Whether `turns` certainly lack it: they end with the message before it.
    fn unrecorded(&self, turns: &[MessageTurn]) -> bool {
        let newest = user_texts(turns).next_back();
        self.unanswered.as_ref().is_some_and(|last| {
            newest == last.previous && last.previous.as_ref() != Some(&self.text)
        })
    }

    /// Whether what [`Self::find`] finds may be an earlier message that says
    /// the same.
    fn in_doubt(&self, turns: &[MessageTurn]) -> bool {
        self.unanswered.as_ref().is_some_and(|last| {
            let same = user_texts(turns).filter(|text| *text == self.text).count();
            let newest = user_texts(turns).next_back();
            newest.as_ref() != Some(&self.text)
                || (last.previous.as_ref() == Some(&self.text) && same <= last.copies)
        })
    }
}

fn user_texts(turns: &[MessageTurn]) -> impl DoubleEndedIterator<Item = String> + '_ {
    turns
        .iter()
        .filter(|turn| matches!(turn.role, TurnRole::User))
        .map(user_turn_text)
}

/// The id, in `turns`, of the last reply before the user's message `next`
/// (`None`: of the last reply). `None` when there is no such message or no
/// reply before it.
pub fn reply_before<'a>(turns: &'a [MessageTurn], next: Option<&MessagePlace>) -> Option<&'a str> {
    let end = match next {
        Some(next) => next.find(turns)?,
        None => turns.len(),
    };
    turns[..end]
        .iter()
        .rfind(|turn| matches!(turn.role, TurnRole::Assistant) && !turn.blocks.is_empty())
        .map(|turn| turn.id.as_str())
}

/// Resolve the cursor of the edited message, which stands at `place`. `None`
/// when the agent never wrote it down: there is nothing to cut.
pub fn resolve_rewind_cursor(
    turns: &[MessageTurn],
    place: &MessagePlace,
) -> Result<Option<String>, AcpError> {
    if place.unrecorded(turns) {
        return Ok(None);
    }
    let turn = place
        .find(turns)
        .filter(|_| !place.in_doubt(turns))
        .map(|index| &turns[index])
        .ok_or_else(|| {
            AcpError::protocol(
                "The message to edit is not in the agent's history; reopen the \
                 conversation and try again"
                    .to_string(),
            )
        })?;
    let id = turn
        .agent_message_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| AcpError::protocol("This message cannot be edited in place".to_string()))?;
    Ok(Some(format!("{CURSOR_BEFORE}{id}")))
}

/// The id of the message `cursor_id` cuts before.
pub(crate) fn cursor_message(cursor_id: &str) -> &str {
    cursor_id.strip_prefix(CURSOR_BEFORE).unwrap_or(cursor_id)
}

/// Send `_session/rewind`, answered raw; [`parse_rewind_outcome`] reads it.
pub(crate) async fn send_rewind_request(
    cx: &ConnectionTo<Agent>,
    session_id: &SessionId,
    cursor_id: &str,
) -> Result<serde_json::Value, agent_client_protocol::Error> {
    let params = serde_json::json!({
        "sessionId": session_id.0.as_ref(),
        "cursorId": cursor_id,
    });
    let request = UntypedMessage::new(REWIND_METHOD, params)?;
    cx.send_request_to(Agent, request).block_task().await
}

/// What a rewind the agent answered with an error comes to. An `-32602` (it
/// does not accept this message as a place to cut) is an ordinary refusal, not
/// a failure: the conversation is untouched and the user only needs to hear
/// why.
pub(crate) fn failed_rewind(
    error: &agent_client_protocol::Error,
) -> Result<RewindOutcome, AcpError> {
    if error.code == ErrorCode::InvalidParams {
        tracing::info!(target: "codeg_lib::acp::rewind",
            "[ACP] rewind refused by the agent: {error}"
        );
        return Ok(RewindOutcome::refused(REASON_UNAVAILABLE));
    }
    Err(AcpError::protocol(format!(
        "Rewind request failed: {}",
        crate::acp::connection::agent_error_text(error)
    )))
}

/// Strict on the one field that matters: an answer that does not say whether
/// the cut happened must not be read as either.
pub(crate) fn parse_rewind_outcome(raw: &serde_json::Value) -> Result<RewindOutcome, AcpError> {
    let rewound = raw
        .get("rewound")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(|| AcpError::protocol(format!("unexpected _session/rewind answer: {raw}")))?;
    let reason = (!rewound).then(|| {
        raw.get("reason")
            .and_then(serde_json::Value::as_str)
            .filter(|r| !r.is_empty())
            .unwrap_or(REASON_UNAVAILABLE)
            .to_string()
    });
    Ok(RewindOutcome { rewound, reason })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::message::ContentBlock;
    use chrono::Utc;
    use serde_json::json;

    fn turn(id: &str, role: TurnRole, text: &str, agent_message_id: Option<&str>) -> MessageTurn {
        MessageTurn {
            send_id: None,
            extension_appended: Vec::new(),
            id: id.to_string(),
            role,
            blocks: vec![ContentBlock::Text {
                text: text.to_string(),
            }],
            timestamp: Utc::now(),
            usage: None,
            duration_ms: None,
            model: None,
            completed_at: None,
            agent_message_id: agent_message_id.map(str::to_string),
        }
    }

    fn convo() -> Vec<MessageTurn> {
        vec![
            turn("turn-0", TurnRole::User, "first", Some("u1")),
            turn("turn-1", TurnRole::Assistant, "ok", Some("msg_1")),
            turn("turn-2", TurnRole::User, "second  question", Some("u2")),
            turn("turn-3", TurnRole::Assistant, "ok", Some("msg_2")),
            turn("turn-4", TurnRole::User, "third", Some("u3")),
            turn("turn-5", TurnRole::Assistant, "ok", None),
        ]
    }

    fn place(text: &str, repeats: usize) -> MessagePlace {
        MessagePlace {
            text: text.to_string(),
            repeats,
            unanswered: None,
        }
    }

    /// The transcript's last message, stopped before a reply, after the
    /// messages `earlier`.
    fn unanswered(text: &str, earlier: &[&str]) -> MessagePlace {
        MessagePlace {
            unanswered: Some(Unanswered {
                previous: earlier.last().map(|text| text.to_string()),
                copies: earlier.iter().filter(|other| **other == text).count(),
            }),
            ..place(text, 0)
        }
    }

    fn cursor(turns: &[MessageTurn], place: &MessagePlace) -> Option<String> {
        resolve_rewind_cursor(turns, place).unwrap()
    }

    #[test]
    fn a_message_is_found_by_its_text() {
        let turns = convo();
        assert_eq!(
            cursor(&turns, &place("third", 0)).as_deref(),
            Some("before:u3")
        );
        // The parse's whitespace is collapsed too.
        assert_eq!(
            cursor(&turns, &place("second question", 0)).as_deref(),
            Some("before:u2")
        );
    }

    #[test]
    fn a_repeated_message_is_counted_from_the_end() {
        let mut turns = convo();
        turns.push(turn(
            "turn-6",
            TurnRole::User,
            "second question",
            Some("u4"),
        ));
        turns.push(turn("turn-7", TurnRole::Assistant, "ok", None));
        assert_eq!(
            cursor(&turns, &place("second question", 1)).as_deref(),
            Some("before:u2")
        );
        assert_eq!(
            cursor(&turns, &place("second question", 0)).as_deref(),
            Some("before:u4")
        );
        assert_eq!(
            reply_before(&turns, Some(&place("second question", 0))),
            Some("turn-5")
        );
        assert_eq!(
            reply_before(&turns, Some(&place("second question", 1))),
            Some("turn-1")
        );
        assert_eq!(reply_before(&turns, None), Some("turn-7"));
    }

    #[test]
    fn a_message_the_history_lacks_refuses() {
        let turns = convo();
        assert!(resolve_rewind_cursor(&turns, &place("gone", 0)).is_err());
        assert!(resolve_rewind_cursor(&turns, &place("third", 1)).is_err());
        // A reply is no rewind point.
        assert!(resolve_rewind_cursor(&turns, &place("ok", 0)).is_err());
        assert_eq!(reply_before(&turns, Some(&place("gone", 0))), None);
        assert_eq!(reply_before(&turns, Some(&place("first", 0))), None);
    }

    /// #1576: stopped before a reply, but the agent wrote it down.
    #[test]
    fn an_unanswered_message_the_history_ends_with_is_found() {
        let mut turns = convo();
        turns.push(turn("turn-6", TurnRole::User, "fourth", Some("u4")));
        let earlier = ["first", "second question", "third"];
        assert_eq!(
            cursor(&turns, &unanswered("fourth", &earlier)).as_deref(),
            Some("before:u4")
        );
        // It says the same as the one before it, and both are there.
        turns.push(turn("turn-7", TurnRole::User, "fourth", Some("u5")));
        let earlier = ["first", "second question", "third", "fourth"];
        assert_eq!(
            cursor(&turns, &unanswered("fourth", &earlier)).as_deref(),
            Some("before:u5")
        );
    }

    #[test]
    fn a_message_the_agent_never_wrote_down_has_nothing_to_cut() {
        let turns = convo();
        let earlier = ["first", "second question", "third"];
        assert_eq!(cursor(&turns, &unanswered("fourth", &earlier)), None);
        // An earlier message that says the same is another message.
        assert_eq!(cursor(&turns, &unanswered("first", &earlier)), None);
        assert_eq!(cursor(&[], &unanswered("first", &[])), None);
    }

    #[test]
    fn an_unanswered_message_in_doubt_refuses() {
        let turns = convo();
        // One copy in the history, two on screen: whose is it?
        let earlier = ["first", "second question", "third"];
        assert!(resolve_rewind_cursor(&turns, &unanswered("third", &earlier)).is_err());
        // The history ends with a message the screen doesn't have.
        let place = unanswered("first", &["first", "second question"]);
        assert!(resolve_rewind_cursor(&turns, &place).is_err());
    }

    #[test]
    fn a_hold_lets_only_its_own_message_through_until_it_runs_out() {
        let hold = RewindHold::new("optimistic-1".to_string());
        assert!(hold_blocks(Some(&hold), None));
        assert!(hold_blocks(Some(&hold), Some("optimistic-2")));
        assert!(!hold_blocks(Some(&hold), Some("optimistic-1")));
        assert!(!hold_blocks(None, None));
        let expired = RewindHold {
            client_message_id: "optimistic-1".to_string(),
            until: std::time::Instant::now() - std::time::Duration::from_secs(1),
        };
        assert!(!hold_blocks(Some(&expired), None));
    }

    #[test]
    fn the_answer_is_read_strictly() {
        assert_eq!(
            parse_rewind_outcome(&json!({"rewound": true})).unwrap(),
            RewindOutcome {
                rewound: true,
                reason: None
            }
        );
        assert_eq!(
            parse_rewind_outcome(&json!({"rewound": false, "reason": "busy"})).unwrap(),
            RewindOutcome::refused("busy")
        );
        assert_eq!(
            parse_rewind_outcome(&json!({"rewound": false})).unwrap(),
            RewindOutcome::refused(REASON_UNAVAILABLE)
        );
        assert!(parse_rewind_outcome(&json!({})).is_err());
    }
}
