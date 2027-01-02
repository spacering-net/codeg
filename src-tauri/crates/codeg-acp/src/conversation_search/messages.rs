//! What a transcript says, message by message: what the search keeps of a
//! conversation, and what a kept message is found among in the transcript
//! that is shown.
//!
//! The user's message is one. An agent's reply is one too: the text after the
//! last step of its turn, or before the user's next message, which is what
//! stays in sight once a finished turn folds (`isTurnAnswerPart` in
//! `ai-elements-adapter.ts`). `visible-answer.json` holds both sides to that.
//! What agents say to one another is nobody's message, and a step of the reply
//! it came in unless it set the agent to work; the user's answer that came to an
//! agent as one is the user's.
//! A turn the agent began itself, as when a command it left running ended, has
//! a reply of its own: the one before it is mostly what was asked for. Steps,
//! thoughts, plans, notices, failures and what a sub-agent said are nobody's
//! message.

use chrono::{DateTime, Utc};
use codeg_history::acp::agent_messages::PartKind;
use codeg_protocol::agent::{
    Item, ItemBody, ItemStatus, ToolCall, ToolCanonical, UserBlock, UserMessageSource,
};
use serde_json::Value;

use crate::db::service::conversation_search_service::NewMessage;
use crate::moves::delivered;
use crate::sources::stops::own_text;

/// The messages of `items`, a transcript's in its order. A message goes by its
/// first item.
///
/// Its `turn_at` is that item's time as well. The index before this one kept a
/// message per parsed turn, at the turn's time, and both come from the same
/// messages: most parsers begin a turn with every message of the agent's, so
/// the reply's text has the time of its own, not of the first step; the others
/// give all of a turn's items the turn's.
pub(super) fn messages<'t>(items: impl IntoIterator<Item = &'t Item>) -> Vec<NewMessage> {
    let items: Vec<&Item> = items.into_iter().collect();
    // An item with no time was said when the one before it was.
    let mut at = items.iter().find_map(|item| item.at).unwrap_or_default();
    let mut out = Vec::new();
    let mut reply: Option<NewMessage> = None;
    let mut turn = None;
    for item in items {
        at = item.at.unwrap_or(at);
        if item.parent_id.is_some() {
            continue;
        }
        if item.turn_id.is_some() && item.turn_id != turn {
            turn.clone_from(&item.turn_id);
            out.extend(reply.take());
        }
        match &item.body {
            ItemBody::UserMessage {
                source, content, ..
            } => {
                if *source == UserMessageSource::Collab && joins_reply(content) {
                    // A step, so what came before it was said on the way.
                    reply = None;
                }
                out.extend(reply.take());
                let own = match source {
                    UserMessageSource::Agent => String::new(),
                    UserMessageSource::Collab => answers(content),
                    _ => own_words(content),
                };
                if !own.is_empty() {
                    out.push(message(item, true, own, at));
                }
            }
            ItemBody::AssistantText { text } => {
                let text = text.trim();
                if text.is_empty() {
                    continue;
                }
                match &mut reply {
                    Some(reply) => {
                        reply.body.push_str("\n\n");
                        reply.body.push_str(text);
                    }
                    None => reply = Some(message(item, false, text.to_owned(), at)),
                }
            }
            _ if is_step(item) => reply = None,
            _ => {}
        }
    }
    out.extend(reply);
    out
}

fn message(item: &Item, from_user: bool, body: String, at: DateTime<Utc>) -> NewMessage {
    NewMessage {
        item_id: item.id.as_str().to_owned(),
        from_user,
        body,
        at,
        turn_at: at,
    }
}

/// What the user wrote of a message, without what Codeg put in it.
fn own_words(content: &[UserBlock]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            UserBlock::Text { text } => own_text(text).map(str::trim),
            UserBlock::Image { .. } => None,
        })
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether the transcript draws what came from other agents as a step of the
/// reply it came in (`joinsReply` in `agent-messages.ts`): all but what sets
/// this agent to work.
fn joins_reply(content: &[UserBlock]) -> bool {
    let parts = delivered(content);
    !parts.is_empty()
        && parts
            .iter()
            .all(|part| part.kind != PartKind::Task && !part.from_parent)
}

/// What the user answered, of a message that brought it to an agent.
fn answers(content: &[UserBlock]) -> String {
    delivered(content)
        .into_iter()
        .filter(|part| part.kind == PartKind::Answer && !part.text.is_empty())
        .map(|part| part.text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether the transcript draws `item` as a step of the work: text before it
/// was said on the way.
fn is_step(item: &Item) -> bool {
    match &item.body {
        // An empty thought isn't drawn.
        ItemBody::Reasoning { text } => !text.trim().is_empty(),
        ItemBody::ToolCall(call) => {
            !shows_pictures(item.status, call) && !is_hidden_check(item.status, call)
        }
        ItemBody::Todo { .. }
        | ItemBody::Subagent { .. }
        | ItemBody::Unmodelled { .. }
        | ItemBody::Unknown => true,
        _ => false,
    }
}

/// A finished call that brought pictures shows them, as part of the reply.
fn shows_pictures(status: ItemStatus, call: &ToolCall) -> bool {
    let filled = |text: &Option<String>| text.as_deref().is_some_and(|text| !text.is_empty());
    !matches!(status, ItemStatus::Pending | ItemStatus::InProgress)
        && call
            .images
            .iter()
            .any(|image| !image.mime_type.is_empty() && (filled(&image.data) || filled(&image.uri)))
}

/// A look for the user's notes that found none isn't drawn
/// (`dropHiddenFeedbackChecks`): an agent makes one before it is done.
fn is_hidden_check(status: ItemStatus, call: &ToolCall) -> bool {
    call.canonical == ToolCanonical::Codeg
        && call.name.to_lowercase().ends_with("check_user_feedback")
        && !matches!(status, ItemStatus::Failed | ItemStatus::Cancelled)
        && !call.output.as_deref().is_some_and(has_notes)
}

/// Whether a check's output holds notes (`parseFeedbackCheckOutcome` in
/// `feedback-check.ts`): its JSON, bare or in what the agent wrapped it in, or
/// the words that come with it.
fn has_notes(output: &str) -> bool {
    let json = output
        .find('{')
        .zip(output.rfind('}'))
        .and_then(|(start, end)| output.get(start..=end))
        .and_then(|json| serde_json::from_str::<Value>(json).ok());
    if let Some(json) = json {
        let result = [&json, &json["structuredContent"]]
            .into_iter()
            .find(|value| value["feedback"].is_array() || value["count"].is_number());
        if let Some(result) = result {
            return result["feedback"].as_array().is_some_and(|notes| {
                notes.iter().any(|note| {
                    note["text"]
                        .as_str()
                        .is_some_and(|text| !text.trim().is_empty())
                })
            });
        }
    }
    let words = output.to_lowercase();
    !words.contains("no new feedback")
        && (words.contains("the user sent ")
            || words.contains("message(s) arrived while you were working"))
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{Image, ItemId, TurnId};
    use serde_json::json;

    use super::*;
    use crate::sources::stops::{after_restart, CONTINUATION_MESSAGE, RESET_MESSAGE};

    fn at(second: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_798_452_000 + second, 0).expect("a time")
    }

    fn item(id: &str, second: i64, body: ItemBody) -> Item {
        Item {
            id: ItemId::from(id),
            turn_id: Some(TurnId::from("t1")),
            parent_id: None,
            status: ItemStatus::Completed,
            at: Some(at(second)),
            body,
        }
    }

    fn user(id: &str, second: i64, texts: &[&str]) -> Item {
        said_by(id, second, UserMessageSource::Prompt, texts)
    }

    fn said_by(id: &str, second: i64, source: UserMessageSource, texts: &[&str]) -> Item {
        let content = texts
            .iter()
            .map(|text| UserBlock::Text {
                text: (*text).to_owned(),
            })
            .collect();
        item(
            id,
            second,
            ItemBody::UserMessage {
                source,
                content,
                op_id: None,
            },
        )
    }

    fn text(id: &str, second: i64, text: &str) -> Item {
        item(
            id,
            second,
            ItemBody::AssistantText {
                text: text.to_owned(),
            },
        )
    }

    fn thought(id: &str, second: i64, text: &str) -> Item {
        item(
            id,
            second,
            ItemBody::Reasoning {
                text: text.to_owned(),
            },
        )
    }

    fn call(id: &str, second: i64, call: Value) -> Item {
        let call: ToolCall = serde_json::from_value(call).expect("a tool call");
        item(id, second, ItemBody::ToolCall(Box::new(call)))
    }

    fn shell(id: &str, second: i64) -> Item {
        call(id, second, json!({"name": "shell", "canonical": "shell"}))
    }

    fn check(id: &str, second: i64, output: &str) -> Item {
        call(
            id,
            second,
            json!({"name": "mcp__codeg-mcp__check_user_feedback", "canonical": "codeg",
                   "output": output}),
        )
    }

    /// Whose, under which id, and what.
    fn kept(items: &[Item]) -> Vec<(bool, String, String)> {
        messages(items)
            .into_iter()
            .map(|message| (message.from_user, message.item_id, message.body))
            .collect()
    }

    /// The id and text of every reply.
    fn replies(items: &[Item]) -> Vec<(String, String)> {
        kept(items)
            .into_iter()
            .filter(|(from_user, ..)| !from_user)
            .map(|(_, id, body)| (id, body))
            .collect()
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected
            .iter()
            .map(|(id, body)| ((*id).to_owned(), (*body).to_owned()))
            .collect()
    }

    /// The samples the clients fold a finished turn by.
    #[test]
    fn what_is_kept_is_what_stays_in_sight() {
        let cases: Vec<Value> = serde_json::from_str(include_str!(
            "../../../codeg-protocol/tests/fixtures/conversation-search/visible-answer.json"
        ))
        .expect("the samples");
        assert!(!cases.is_empty());
        for mut case in cases {
            let name = case["name"].as_str().expect("a name").to_owned();
            let items: Vec<Item> = serde_json::from_value(case["items"].take()).expect("items");
            let kept: Vec<Value> = messages(&items)
                .into_iter()
                .map(|message| {
                    json!({"item_id": message.item_id, "from_user": message.from_user,
                           "body": message.body})
                })
                .collect();
            assert_eq!(json!(kept), case["kept"], "{name}");
        }
    }

    #[test]
    fn a_reply_begins_again_after_each_step() {
        for step in [
            shell("step", 3),
            thought("step", 3, "let me see"),
            item(
                "step",
                3,
                ItemBody::Todo {
                    entries: Vec::new(),
                },
            ),
            item("step", 3, ItemBody::Unknown),
        ] {
            let items = [
                user("u", 1, &["go"]),
                text("a1", 2, "On it."),
                step.clone(),
                text("a2", 4, "Done."),
            ];
            assert_eq!(replies(&items), pairs(&[("a2", "Done.")]), "{step:?}");
            // It ended on the step.
            assert!(replies(&items[..3]).is_empty(), "{step:?}");
        }
    }

    #[test]
    fn each_turn_has_a_reply_of_its_own() {
        let of = |turn: &str, mut item: Item| {
            item.turn_id = Some(TurnId::from(turn));
            item
        };
        let mut aside = text("a2", 3, "The build runs on.");
        aside.turn_id = None;
        let mut items = vec![
            user("u", 1, &["fix it"]),
            text("a1", 2, "Fixed."),
            aside,
            of("t2", text("a3", 4, "The build passed.")),
        ];
        let first = ("a1", "Fixed.\n\nThe build runs on.");
        assert_eq!(replies(&items), pairs(&[first, ("a3", "The build passed.")]));
        items.insert(3, of("t2", shell("c", 4)));
        assert_eq!(replies(&items), pairs(&[first, ("a3", "The build passed.")]));
    }

    #[test]
    fn what_the_transcript_leaves_out_does_not_end_a_reply() {
        let found_none = "Wall time: 0.01 seconds\nOutput:\n{\"count\":0,\"feedback\":[]}";
        for aside in [
            thought("aside", 3, " "),
            text("aside", 3, " \n"),
            item(
                "aside",
                3,
                ItemBody::Plan {
                    text: "1. look".to_owned(),
                },
            ),
            check("aside", 3, found_none),
            check("aside", 3, "No new feedback from the user."),
        ] {
            let items = [
                user("u", 1, &["go"]),
                text("a1", 2, "Fixed it."),
                aside.clone(),
                text("a2", 4, "All tests pass."),
            ];
            assert_eq!(
                replies(&items),
                pairs(&[("a1", "Fixed it.\n\nAll tests pass.")]),
                "{aside:?}"
            );
        }
    }

    #[test]
    fn a_check_that_brought_notes_is_a_step() {
        let note = r#"{"feedback":[{"text":"and the docs"}],"count":1}"#;
        let wrapped = format!(r#"{{"content":[],"structuredContent":{note}}}"#);
        let words = "1 message(s) arrived while you were working:\n1. and the docs\n";
        for output in [note, &wrapped, words] {
            let items = [
                text("a1", 1, "Almost."),
                check("check", 2, output),
                text("a2", 3, "Docs too."),
            ];
            assert_eq!(replies(&items), pairs(&[("a2", "Docs too.")]), "{output}");
        }
        // One that failed is drawn as well.
        let mut failed = check("check", 2, "timed out");
        failed.status = ItemStatus::Failed;
        let items = [text("a1", 1, "Almost."), failed];
        assert!(replies(&items).is_empty());
    }

    #[test]
    fn pictures_a_call_brought_are_part_of_the_reply() {
        let mut call: ToolCall =
            serde_json::from_value(json!({"name": "draw", "canonical": "mcp"})).expect("a call");
        call.images = vec![Image {
            mime_type: "image/png".to_owned(),
            data: None,
            uri: Some("file:///tmp/a.png".to_owned()),
        }];
        let mut drawn = item("c", 2, ItemBody::ToolCall(Box::new(call)));
        let items = |drawn: &Item| {
            [
                text("a1", 1, "Here it is."),
                drawn.clone(),
                text("a2", 3, "Anything else?"),
            ]
        };
        assert_eq!(
            replies(&items(&drawn)),
            pairs(&[("a1", "Here it is.\n\nAnything else?")])
        );
        // Until it is done it is a call like any other.
        drawn.status = ItemStatus::InProgress;
        assert_eq!(replies(&items(&drawn)), pairs(&[("a2", "Anything else?")]));
    }

    /// Codeg sends messages of its own when a conversation goes on elsewhere.
    #[test]
    fn what_codeg_put_in_a_message_is_not_the_users() {
        let handoff = format!(
            "This conversation continues from an earlier session (another account). The \
             conversation so far, for context:\n\nUser: fix it\n\n{}\n\n",
            crate::moves::HANDOFF_FOOTER
        );
        let items = [
            user("u1", 1, &["fix it"]),
            text("a1", 2, "Half of it is done."),
            user("u2", 3, &[CONTINUATION_MESSAGE]),
            text("a2", 4, "Now all of it is."),
            user("u3", 5, &[RESET_MESSAGE]),
            user("u3b", 5, &[&after_restart(true, &[])]),
            said_by("u4", 6, UserMessageSource::Agent, &["a task finished"]),
            user("u5", 7, &[&format!("{handoff}and this"), " ", "and that"]),
            user("u6", 8, &[""]),
        ];
        assert_eq!(
            kept(&items),
            [
                (true, "u1", "fix it"),
                (false, "a1", "Half of it is done."),
                (false, "a2", "Now all of it is."),
                (true, "u5", "and this\nand that"),
            ]
            .map(|(from_user, id, body)| (from_user, id.to_owned(), body.to_owned()))
        );
    }

    #[test]
    fn what_agents_say_to_one_another_is_not_the_users() {
        let report = "<codeg-report session_id=\"7\" title=\"UI\" status=\"completed\">\n\
                      Built it.\n</codeg-report>";
        let answer = "<user-answer>\nWhich one? The first.\n</user-answer>";
        let both = format!("{report}\n\n{answer}");
        let parents = "<codeg-message session_id=\"3\" title=\"Site\" relation=\"parent\">\n\
                       Go on.\n</codeg-message>";
        let other = "<codeg-message session_id=\"8\" title=\"API\">\nWhich port?\n\
                     </codeg-message>\n\
                     (From another session, not from the user. It is not sent what you write \
                     here: to answer it, use tell_agent.)";
        let collab = |id: &str, second: i64, text: &str| {
            said_by(id, second, UserMessageSource::Collab, &[text])
        };
        let items = [
            user("u1", 1, &["build it"]),
            text("a1", 2, "The agent is on it."),
            collab("c1", 3, report),
            text("a2", 4, "It is built."),
            collab("c2", 5, &both),
            text("a3", 6, "The first it is."),
            collab("c3", 7, parents),
            text("a4", 8, "I went on."),
            collab("c4", 9, other),
            text("a5", 10, "I told it."),
            // Only a message of an agent's is read by its tags.
            user("u2", 11, &[report]),
        ];
        assert_eq!(
            kept(&items),
            [
                (true, "u1", "build it"),
                (true, "c2", "Which one? The first."),
                (false, "a3", "The first it is."),
                (false, "a5", "I told it."),
                (true, "u2", report),
            ]
            .map(|(from_user, id, body)| (from_user, id.to_owned(), body.to_owned()))
        );
    }

    #[test]
    fn what_a_sub_agent_said_is_nobodys_message() {
        let mut nested = text("n1", 3, "nested");
        nested.parent_id = Some(ItemId::from("c1"));
        let mut asked = user("n2", 3, &["look into it"]);
        asked.parent_id = Some(ItemId::from("c1"));
        let items = [
            user("u", 1, &["ask it"]),
            shell("c1", 2),
            text("a", 4, "It says yes."),
            nested,
            asked,
        ];
        assert_eq!(kept(&items).len(), 2);
        assert_eq!(replies(&items), pairs(&[("a", "It says yes.")]));
    }

    #[test]
    fn a_message_has_the_time_of_its_first_item() {
        let mut untimed = text("a3", 0, "also");
        untimed.at = None;
        let items = [
            user("u", 1, &["go"]),
            thought("r", 2, "hm"),
            text("a1", 5, "Done."),
            text("a2", 9, "All of it."),
            user("u2", 11, &["and?"]),
            untimed,
        ];
        let times: Vec<_> = messages(&items)
            .into_iter()
            .map(|message| (message.item_id, message.at, message.turn_at))
            .collect();
        let expected = [("u", 1), ("a1", 5), ("u2", 11), ("a3", 11)]
            .map(|(id, second)| (id.to_owned(), at(second), at(second)));
        assert_eq!(times, expected);
    }
}
