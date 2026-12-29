//! The messages of the transcript that is shown that have the words of a
//! query, for the search in one conversation.

use std::cmp::Reverse;

use codeg_protocol::agent::ItemId;

use super::messages::messages;
use crate::acp::session_state::Transcript;
use crate::db::service::conversation_search_service::NewMessage;
use crate::models::conversation_search::{ConversationFindMatch, ConversationPlace, SearchRole};

/// A transcript's messages, each with its place. A connection waits while its
/// transcript is read, so what they say is looked through afterwards.
pub(super) fn placed(transcript: &Transcript) -> Vec<(ConversationPlace, NewMessage)> {
    messages(transcript.items())
        .into_iter()
        .filter_map(|message| {
            let item_id = ItemId::from(message.item_id.as_str());
            let turn_index = transcript.turn_index_of(&item_id)?;
            let place = ConversationPlace {
                turn_index,
                item_id,
            };
            Some((place, message))
        })
        .collect()
}

/// Those of `messages` with every one of `terms`
/// (`conversation_search_service::terms`), oldest first.
pub(super) fn matches_in(
    messages: Vec<(ConversationPlace, NewMessage)>,
    terms: &[String],
) -> Vec<ConversationFindMatch> {
    let terms: Vec<String> = terms.iter().map(|term| term.to_ascii_lowercase()).collect();
    messages
        .into_iter()
        .filter_map(|(place, message)| {
            let count = places(&message.body.to_ascii_lowercase(), &terms)?;
            Some(ConversationFindMatch {
                place,
                role: if message.from_user {
                    SearchRole::Owner
                } else {
                    SearchRole::Agent
                },
                count,
            })
        })
        .collect()
}

/// In how many places `body` has one of `terms`; `None` when it lacks any of
/// them. Those that overlap are one place.
fn places(body: &str, terms: &[String]) -> Option<u32> {
    let mut found = Vec::new();
    for term in terms {
        let before = found.len();
        found.extend(
            body.match_indices(term.as_str())
                .map(|(from, _)| (from, Reverse(from + term.len()))),
        );
        if found.len() == before {
            return None;
        }
    }
    found.sort_unstable();
    let mut count = 0;
    let mut end = 0;
    for (from, Reverse(to)) in found {
        if from >= end {
            count += 1;
            end = to;
        }
    }
    Some(count)
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use codeg_protocol::agent::{
        AgentEvent, Item, ItemBody, ItemStatus, ToolCall, TurnId, TurnOrigin, UserBlock,
        UserMessageSource,
    };
    use serde_json::json;

    use super::*;
    use crate::db::service::conversation_search_service::terms;

    fn at(second: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_798_452_000 + second, 0).expect("a time")
    }

    /// A transcript of `turns`, each with its items' ids and what they are.
    fn transcript(turns: Vec<Vec<(&str, ItemBody)>>) -> Transcript {
        let mut events = Vec::new();
        for (n, items) in turns.into_iter().enumerate() {
            let turn_id = TurnId::from(format!("t{n}").as_str());
            events.push(AgentEvent::TurnStarted {
                turn_id: turn_id.clone(),
                attempt: 1,
                origin: TurnOrigin::Prompt,
            });
            for (id, body) in items {
                events.push(AgentEvent::ItemUpsert {
                    item: Item {
                        id: ItemId::from(id),
                        turn_id: Some(turn_id.clone()),
                        parent_id: None,
                        status: ItemStatus::Completed,
                        at: Some(at(events.len() as i64)),
                        body,
                    },
                });
            }
        }
        let mut transcript = Transcript::new();
        for (seq, event) in (1..).zip(&events) {
            transcript.apply_event(seq, event, at(0));
        }
        transcript
    }

    fn user(text: &str) -> ItemBody {
        ItemBody::UserMessage {
            source: UserMessageSource::Prompt,
            content: vec![UserBlock::Text {
                text: text.to_owned(),
            }],
            op_id: None,
        }
    }

    fn reply(text: &str) -> ItemBody {
        ItemBody::AssistantText {
            text: text.to_owned(),
        }
    }

    fn shell(output: &str) -> ItemBody {
        let call: ToolCall = serde_json::from_value(
            json!({"name": "shell", "canonical": "shell", "output": output}),
        )
        .expect("a tool call");
        ItemBody::ToolCall(Box::new(call))
    }

    /// The items that `query` finds in one turn of `texts`, `m0`, `m1`, ….
    fn found(texts: &[&str], query: &str) -> Vec<String> {
        let ids: Vec<String> = (0..texts.len()).map(|n| format!("m{n}")).collect();
        let items = ids
            .iter()
            .zip(texts)
            .map(|(id, text)| (id.as_str(), user(text)))
            .collect();
        matches_in(placed(&transcript(vec![items])), &terms(query))
            .into_iter()
            .map(|found| found.place.item_id.as_str().to_owned())
            .collect()
    }

    /// How often `body` has what `query` asks for.
    fn count(body: &str, query: &str) -> Option<u32> {
        let transcript = transcript(vec![vec![("m", user(body))]]);
        let found = matches_in(placed(&transcript), &terms(query));
        assert!(found.len() <= 1);
        found.first().map(|found| found.count)
    }

    #[test]
    fn a_message_has_every_word_of_the_query() {
        let texts = [
            "the loader fails",
            "the loader works",
            "it fails in the LOADER",
        ];
        assert_eq!(found(&texts, "loader fails"), ["m0", "m2"]);
        assert_eq!(found(&texts, "  Fails   loader "), ["m0", "m2"]);
        // Not one word here and the other there.
        assert!(found(&texts, "works fails").is_empty());
    }

    #[test]
    fn a_phrase_is_found_whole() {
        let texts = ["file not found", "found, not lost"];
        assert_eq!(found(&texts, "not found"), ["m0", "m1"]);
        assert_eq!(found(&texts, "\"not found\""), ["m0"]);
        // Its end is still being typed.
        assert_eq!(found(&texts, "\"not fou"), ["m0"]);
    }

    /// As the search over all conversations has it.
    #[test]
    fn only_english_letters_are_the_same_in_either_case() {
        let texts = ["Straße ÉLAN", "élan ABC"];
        assert_eq!(found(&texts, "abc"), ["m1"]);
        assert_eq!(found(&texts, "STRA"), ["m0"]);
        assert_eq!(found(&texts, "élan"), ["m1"]);
        assert_eq!(found(&texts, "Élan"), ["m0"]);
    }

    #[test]
    fn chinese_is_found_by_any_part_of_it() {
        let texts = ["会话搜索的结果不对", "搜一下会话"];
        assert_eq!(found(&texts, "搜索"), ["m0"]);
        assert_eq!(found(&texts, "搜 会话"), ["m0", "m1"]);
        assert_eq!(found(&texts, "话"), ["m0", "m1"]);
        assert_eq!(count("搜索，再搜索一次", "搜索"), Some(2));
    }

    #[test]
    fn what_like_and_the_index_read_as_signs_is_text() {
        let texts = ["100% done", "100 done", "a_b", "axb"];
        assert_eq!(found(&texts, "0%"), ["m0"]);
        assert_eq!(found(&texts, "a_b"), ["m2"]);
    }

    #[test]
    fn the_places_of_all_words_are_counted() {
        assert_eq!(
            count("a loader, the Loader, it fails", "loader fails"),
            Some(3)
        );
        // Each place once: what a word shares with itself, or with another.
        assert_eq!(count("aaaa", "aa"), Some(2));
        assert_eq!(count("aaa", "aa"), Some(1));
        assert_eq!(count("loaders", "loader loaders"), Some(1));
        assert_eq!(count("abcd", "abc bcd"), Some(1));
        assert_eq!(count("abc bcd", "abc bcd"), Some(2));
        // One word asked for twice is one word.
        assert_eq!(count("loader", "loader LOADER"), Some(1));
        assert_eq!(count("loader", "loader fails"), None);
    }

    #[test]
    fn the_messages_come_as_they_stand_with_their_places() {
        let transcript = transcript(vec![
            vec![
                ("u0", user("fix the loader")),
                ("a0", reply("Loader fixed.")),
            ],
            vec![("u1", user("thanks"))],
            vec![
                ("u2", user("again")),
                ("a2", reply("The loader")),
                ("b2", reply("is a loader.")),
            ],
        ]);
        let found = matches_in(placed(&transcript), &terms("loader"));
        let place = |turn_index: u32, item_id: &str| ConversationPlace {
            turn_index,
            item_id: ItemId::from(item_id),
        };
        let expected = [
            (place(0, "u0"), SearchRole::Owner, 1),
            (place(0, "a0"), SearchRole::Agent, 1),
            // Two texts, one reply.
            (place(2, "a2"), SearchRole::Agent, 2),
        ]
        .map(|(place, role, count)| ConversationFindMatch { place, role, count });
        assert_eq!(found, expected);
    }

    #[test]
    fn steps_and_what_was_said_on_the_way_are_not_looked_through() {
        let thought = ItemBody::Reasoning {
            text: "needle in a thought".to_owned(),
        };
        let transcript = transcript(vec![vec![
            ("u", user("look for it")),
            ("a", reply("Looking for the needle.")),
            ("r", thought),
            ("c", shell("needle in the output")),
            ("b", reply("Found it.")),
        ]]);
        assert!(matches_in(placed(&transcript), &terms("needle")).is_empty());
        assert_eq!(matches_in(placed(&transcript), &terms("found")).len(), 1);
    }
}
