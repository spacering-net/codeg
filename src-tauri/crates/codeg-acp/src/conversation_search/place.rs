//! Where a kept message stands in the transcript that is shown.

use codeg_protocol::agent::{ItemBody, ItemId};

use super::messages::messages;
use crate::acp::session_state::Transcript;
use crate::db::service::conversation_search_service::NewMessage;
use crate::models::conversation_search::ConversationPlace;

/// The place of `kept`, which was read from the history, in `transcript`.
///
/// Its words find it, said by the same side. Where there are several it is the
/// one of its id, which the history has, and a connection whose items go by
/// the agent's own ids; else the one nearest in time. Its id alone finds one
/// that goes on otherwise by now: some agents' ids are numbers, which another
/// message has after a rewind. The turn is counted in `transcript`: a message
/// sent into a running turn stands in that turn on the connection, and opens
/// one in the history.
pub(super) fn place_of(transcript: &Transcript, kept: &NewMessage) -> Option<ConversationPlace> {
    let id = ItemId::from(kept.item_id.as_str());
    let said = words(&kept.body);
    let nearest = messages(transcript.items())
        .into_iter()
        .filter(|message| message.from_user == kept.from_user && words(&message.body) == said)
        .min_by_key(|message| {
            let is_another = message.item_id != kept.item_id;
            (is_another, (message.at - kept.at).abs())
        })
        .map(|message| ItemId::from(message.item_id));
    let item_id = nearest.or_else(|| {
        let is_theirs = match transcript.item(&id)?.body {
            ItemBody::UserMessage { .. } => kept.from_user,
            ItemBody::AssistantText { .. } => !kept.from_user,
            _ => false,
        };
        is_theirs.then_some(id)
    })?;
    Some(ConversationPlace {
        turn_index: transcript.turn_index_of(&item_id)?,
        item_id,
    })
}

/// A text without its whitespace, which the two sides may keep differently
/// (as in `codeg_history::reply_stats`).
fn words(text: &str) -> String {
    text.split_whitespace().collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use chrono::{DateTime, Utc};
    use codeg_history::parsers::claude::ClaudeParser;
    use codeg_history::parsers::{AgentEnv, AgentParser};
    use codeg_protocol::agent::{
        AgentEvent, Item, ItemBody, ItemStatus, TurnId, TurnOrigin, UserBlock, UserMessageSource,
    };
    use serde_json::Value;

    use super::*;
    use crate::acp::feedback::FeedbackItem;
    use crate::acp::items::ItemMapper;
    use crate::acp::types::{AcpEvent, ConnectionStatus, UserMessageBlock};
    use crate::drivers::claude::items::Items;
    use crate::drivers::claude::transport::{MessageKind, StreamMessage};
    use crate::models::agent::AgentType;

    fn at(second: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_798_452_000 + second, 0).expect("a time")
    }

    fn replay(events: &[AgentEvent]) -> Transcript {
        let mut transcript = Transcript::new();
        for (seq, event) in (1..).zip(events) {
            transcript.apply_event(seq, event, at(0));
        }
        transcript
    }

    fn started(turn: &str) -> AgentEvent {
        AgentEvent::TurnStarted {
            turn_id: TurnId::from(turn),
            attempt: 1,
            origin: TurnOrigin::Prompt,
        }
    }

    fn item(id: &str, turn: Option<&str>, second: i64, body: ItemBody) -> AgentEvent {
        AgentEvent::ItemUpsert {
            item: Item {
                id: ItemId::from(id),
                turn_id: turn.map(TurnId::from),
                parent_id: None,
                status: ItemStatus::Completed,
                at: Some(at(second)),
                body,
            },
        }
    }

    fn user(id: &str, turn: Option<&str>, second: i64, text: &str) -> AgentEvent {
        let body = ItemBody::UserMessage {
            source: UserMessageSource::Prompt,
            content: vec![UserBlock::Text {
                text: text.to_owned(),
            }],
            op_id: None,
        };
        item(id, turn, second, body)
    }

    fn reply(id: &str, turn: Option<&str>, second: i64, text: &str) -> AgentEvent {
        let body = ItemBody::AssistantText {
            text: text.to_owned(),
        };
        item(id, turn, second, body)
    }

    fn kept(id: &str, from_user: bool, second: i64, body: &str) -> NewMessage {
        NewMessage {
            item_id: id.to_owned(),
            from_user,
            body: body.to_owned(),
            at: at(second),
            turn_at: at(second),
        }
    }

    /// The turn and the item of `message`.
    fn place(transcript: &Transcript, message: &NewMessage) -> Option<(u32, String)> {
        place_of(transcript, message)
            .map(|place| (place.turn_index, place.item_id.as_str().to_owned()))
    }

    #[test]
    fn of_the_same_words_those_under_its_id_are_meant() {
        let transcript = replay(&[
            started("t0"),
            user("u0", Some("t0"), 0, "go on"),
            started("t1"),
            user("u1", Some("t1"), 50, "go on"),
        ]);
        let first = kept("u0", true, 50, "go on");
        assert_eq!(place(&transcript, &first), Some((0, "u0".to_owned())));
    }

    /// An id that is a number is another message's after a rewind.
    #[test]
    fn an_id_alone_finds_no_other_message_that_says_it() {
        let transcript = replay(&[
            started("t0"),
            user("1", Some("t0"), 0, "and the docs"),
            reply("2", Some("t0"), 5, "Both are done."),
            started("t1"),
            user("3", Some("t1"), 50, "go on"),
        ]);
        let found = |id, from_user, body| place(&transcript, &kept(id, from_user, 0, body));
        assert_eq!(found("1", true, "go on"), Some((1, "3".to_owned())));
        // It goes on where it was read.
        assert_eq!(found("2", false, "Both"), Some((0, "2".to_owned())));
        assert_eq!(found("2", true, "gone"), None);
    }

    #[test]
    fn of_the_same_words_the_nearest_in_time_is_meant() {
        let transcript = replay(&[
            started("t0"),
            user("u0", Some("t0"), 0, "go on"),
            started("t1"),
            user("u1", Some("t1"), 100, "go on"),
            // The other side's.
            reply("a1", Some("t1"), 40, "go on"),
            started("t2"),
            user("u2", Some("t2"), 200, "go on"),
        ]);
        let found = |second| place(&transcript, &kept("other", true, second, "go  on\n"));
        assert_eq!(found(10), Some((0, "u0".to_owned())));
        assert_eq!(found(70), Some((1, "u1".to_owned())));
        assert_eq!(found(140), Some((1, "u1".to_owned())));
        assert_eq!(found(900), Some((2, "u2".to_owned())));
        assert_eq!(
            place(&transcript, &kept("other", false, 0, "go on")).map(|(turn, _)| turn),
            Some(1)
        );
        assert_eq!(place(&transcript, &kept("other", true, 0, "go")), None);
    }

    /// `turn_index` is what a client loads older turns through.
    #[test]
    fn a_place_counts_turns_as_the_window_does() {
        let mut events = Vec::new();
        for n in 0..5 {
            let turn = format!("t{n}");
            events.push(started(&turn));
            events.push(user(&format!("u{n}"), Some(&turn), n * 10, "again"));
            // One that names no turn counts with the latest.
            events.push(reply(&format!("a{n}"), None, n * 10 + 1, "done"));
        }
        let transcript = replay(&events);
        let said = messages(transcript.items());
        assert_eq!(said.len(), 10);
        for tail in 1..=5 {
            let window = transcript.snapshot_with_tail(tail);
            let before = window.older.map_or(0, |older| older.before);
            assert_eq!(before as usize, 5 - tail);
            for message in &said {
                let place = place_of(&transcript, message).expect("a place");
                let shown = window.items.iter().any(|item| item.id == place.item_id);
                assert_eq!(shown, before <= place.turn_index, "{tail} {place:?}");
            }
        }
    }

    /// Codeg names the live items of an agent that gives them no ids. A note
    /// sent into the running turn is in that turn.
    #[test]
    fn a_note_over_acp_is_found_on_its_connection() {
        let turn = TurnId::from("t1");
        let mut mapper = ItemMapper::new(AgentType::KimiCode, "s0");
        // What there was before it connected, then what it said.
        let mut events = vec![
            started("t0"),
            user("s0:u0", Some("t0"), 0, "fix the bug"),
            reply("s0:a0", Some("t0"), 5, "Fixed."),
        ];
        let session = AcpEvent::SessionStarted {
            session_id: "ses".to_owned(),
        };
        events.extend(mapper.map(&session, None, at(9)));
        events.push(started("t1"));
        let text = |text: &str| AcpEvent::ContentDelta {
            text: text.to_owned(),
            parent_tool_use_id: None,
            message_id: None,
        };
        let live = [
            AcpEvent::StatusChanged {
                status: ConnectionStatus::Prompting,
            },
            AcpEvent::UserMessage {
                message_id: "send-1".to_owned(),
                blocks: vec![UserMessageBlock::Text {
                    text: "and the tests".to_owned(),
                }],
                origin: None,
            },
            text("On it."),
            AcpEvent::FeedbackSubmitted {
                item: FeedbackItem::new_native(
                    "n1".to_owned(),
                    "also the docs".to_owned(),
                    at(13),
                    None,
                    true,
                ),
            },
            text("Both "),
            text("are done."),
        ];
        for (second, event) in (10..).zip(&live) {
            events.extend(mapper.map(event, Some(&turn), at(second)));
        }
        let transcript = replay(&events);

        // As the history has them, each message of the user's in a turn.
        let found = |message: NewMessage| place_of(&transcript, &message).expect("a place");
        assert_eq!(found(kept("s0:u0", true, 0, "fix the bug")).turn_index, 0);
        let note = found(kept("s0:u2", true, 13, "also the docs"));
        assert_eq!(note.turn_index, 1);
        assert!(matches!(
            transcript.item(&note.item_id).map(|item| &item.body),
            Some(ItemBody::UserMessage {
                source: UserMessageSource::Steer,
                ..
            })
        ));
        let answer = found(kept("s0:a2", false, 14, "Both are\ndone."));
        assert_eq!(answer.turn_index, 1);
        assert!(matches!(
            transcript.item(&answer.item_id).map(|item| &item.body),
            Some(ItemBody::AssistantText { text }) if text == "Both are done."
        ));
    }

    /// A recorded session that was told something while a command ran: the
    /// running turn took it in, and the transcript has it as a turn.
    #[test]
    fn a_message_claude_took_into_its_turn_is_found_on_its_connection() {
        const SESSION: &str = "e437d09b-89fd-4513-aa42-acaf80d89696";
        let case =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recordings/claude/2.1.352/steer");
        let config_dir = case.join("transcript");
        let config_dir = config_dir.to_str().expect("a UTF-8 path");
        let env = AgentEnv::with_overrides(&[("CLAUDE_CONFIG_DIR", config_dir)]);
        let history = ClaudeParser::for_env(&env)
            .read_events(SESSION, "s0")
            .expect("the transcript");
        let history = replay(&history);

        let turn = TurnId::from("live");
        let mut items = Items::new("s0", SESSION);
        let mut events = vec![started("live")];
        let wire = std::fs::read_to_string(case.join("wire.ndjson")).expect("the frames");
        for line in wire.lines().filter(|line| !line.trim().is_empty()) {
            let record: Value = serde_json::from_str(line).expect("a frame");
            let message = StreamMessage::parse(record["line"].clone());
            let raw = &message.raw;
            match (record["dir"].as_str(), &message.kind) {
                (Some("c2a"), MessageKind::User(_)) => items.user_message_from_frame(
                    raw["uuid"].as_str().expect("Codeg names its messages"),
                    raw,
                    UserMessageSource::Prompt,
                    Some(&turn),
                    &mut events,
                ),
                (Some("a2c"), MessageKind::StreamEvent(event)) => {
                    items.on_stream(event, raw, Some(&turn), &mut events);
                }
                (Some("a2c"), MessageKind::Assistant(assistant)) => {
                    items.on_assistant(assistant, raw, Some(&turn), &mut events);
                }
                (Some("a2c"), MessageKind::User(_)) => {
                    items.on_tool_results(raw, &mut events);
                }
                _ => {}
            }
        }
        let live = replay(&events);

        // The prompt, what was added to it, the reply to both.
        let said = messages(history.items());
        assert_eq!(
            said.iter().map(|m| m.from_user).collect::<Vec<_>>(),
            [true, true, false]
        );
        assert_eq!(said[2].body, "first\nSECOND");
        let turns = |transcript: &Transcript| -> Vec<Option<(u32, String)>> {
            said.iter()
                .map(|message| place(transcript, message))
                .collect()
        };
        let at_turns = |indexes: [u32; 3]| -> Vec<Option<(u32, String)>> {
            said.iter()
                .zip(indexes)
                .map(|(message, index)| Some((index, message.item_id.clone())))
                .collect()
        };
        assert_eq!(turns(&history), at_turns([0, 1, 1]));
        assert_eq!(turns(&live), at_turns([0, 0, 0]));
    }
}
