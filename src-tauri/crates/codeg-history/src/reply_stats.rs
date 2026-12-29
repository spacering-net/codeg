//! What each reply of a transcript cost, and which models gave it.
//!
//! A transcript's items carry no token counts and no model name; the parsers
//! read both per message ([`MessageTurn::usage`], [`MessageTurn::model`]).
//! [`reply_stats`] puts the two together: what a reply cost is named by an item
//! of the reply.
//!
//! A reply is what the agent did between two messages of the user, in the
//! items ([`shown_replies`]) and in the parsed turns ([`counted_replies`])
//! alike. An ACP connection's items have ids of their own, equal to no
//! history's, so a reply is recognized by what both sides hold of it:
//!
//! 1. the agent's own id of a tool call it made;
//! 2. else its last words and the message it answers, or its last words
//!    alone. Where the same words were said more than once, only when both
//!    sides hold them equally often, and then in order.
//!
//! A reply not found either way has no numbers: none is better than another
//! reply's.

use std::collections::HashMap;

use codeg_protocol::agent::{Item, ItemBody, ItemId, TurnId, UserBlock};
use serde::Serialize;

use crate::history_events::native_call_id;
use crate::models::message::{ContentBlock, MessageTurn, TurnRole, TurnUsage};

/// One reply's token counts and models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplyStats {
    /// The reply's last item with something to show.
    pub item_id: ItemId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<TurnUsage>,
    /// In the order they came in.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
}

/// What a reply is recognized by (texts as [`words`]).
#[derive(Debug, Default)]
struct Traits {
    prompt: String,
    last_words: String,
    calls: Vec<String>,
}

/// A reply as the transcript has it.
#[derive(Debug)]
pub struct ShownReply {
    traits: Traits,
    item_id: ItemId,
}

/// A reply as the parser read it.
#[derive(Debug, Default)]
pub struct CountedReply {
    traits: Traits,
    usage: Option<TurnUsage>,
    models: Vec<String>,
}

/// A text without its whitespace, which the two sides may keep differently.
fn words(text: &str) -> String {
    text.split_whitespace().collect()
}

/// The replies of `items` (a transcript's, in order), without those of the
/// `running` turn.
pub fn shown_replies<'a>(
    items: impl Iterator<Item = &'a Item>,
    running: Option<&TurnId>,
) -> Vec<ShownReply> {
    let mut replies = Vec::new();
    let mut traits = Traits::default();
    let mut last_item: Option<ItemId> = None;
    for item in items {
        // A sub-agent's work is part of the call it hangs under.
        if item.parent_id.is_some() || (running.is_some() && item.turn_id.as_ref() == running) {
            continue;
        }
        match &item.body {
            ItemBody::UserMessage { content, .. } => {
                let prompt = content.iter().filter_map(|block| match block {
                    UserBlock::Text { text } => Some(words(text)),
                    UserBlock::Image { .. } => None,
                });
                let next = Traits {
                    prompt: prompt.collect(),
                    ..Traits::default()
                };
                let traits = std::mem::replace(&mut traits, next);
                if let Some(item_id) = last_item.take() {
                    replies.push(ShownReply { traits, item_id });
                }
                continue;
            }
            ItemBody::AssistantText { text } => {
                let said = words(text);
                if said.is_empty() {
                    continue;
                }
                traits.last_words = said;
            }
            ItemBody::ToolCall(call) => {
                traits.calls.extend(native_call_id(call).map(str::to_owned));
            }
            ItemBody::Reasoning { text } if text.trim().is_empty() => continue,
            ItemBody::Reasoning { .. }
            | ItemBody::Plan { .. }
            | ItemBody::ImageGeneration { .. } => {}
            _ => continue,
        }
        last_item = Some(item.id.clone());
    }
    if let Some(item_id) = last_item {
        replies.push(ShownReply { traits, item_id });
    }
    replies
}

/// The replies of a conversation's parsed `turns`, in order.
pub fn counted_replies(turns: &[MessageTurn]) -> Vec<CountedReply> {
    let mut replies = Vec::new();
    let mut prompt = String::new();
    let mut open: Option<CountedReply> = None;
    for turn in turns {
        match turn.role {
            TurnRole::User if turn.blocks.iter().any(is_prompt) => {
                replies.extend(open.take());
                prompt = turn.blocks.iter().filter_map(text_of).map(words).collect();
            }
            // Tool results on their own, a notice.
            TurnRole::User | TurnRole::System => {}
            TurnRole::Assistant => {
                let reply = open.get_or_insert_with(|| CountedReply {
                    traits: Traits {
                        prompt: prompt.clone(),
                        ..Traits::default()
                    },
                    ..CountedReply::default()
                });
                count(reply, turn);
            }
        }
    }
    replies.extend(open);
    replies
}

fn text_of(block: &ContentBlock) -> Option<&str> {
    match block {
        ContentBlock::Text { text } => Some(text),
        _ => None,
    }
}

fn is_prompt(block: &ContentBlock) -> bool {
    match block {
        ContentBlock::Text { text } => !text.trim().is_empty(),
        ContentBlock::Image { .. } => true,
        _ => false,
    }
}

/// Add an assistant turn to the reply it is part of.
fn count(reply: &mut CountedReply, turn: &MessageTurn) {
    for block in &turn.blocks {
        match block {
            ContentBlock::Text { text } if !text.trim().is_empty() => {
                reply.traits.last_words = words(text);
            }
            ContentBlock::ToolUse {
                tool_use_id: Some(id),
                ..
            } => reply.traits.calls.push(id.clone()),
            _ => {}
        }
    }
    if let Some(usage) = &turn.usage {
        let sum = reply.usage.get_or_insert_with(TurnUsage::default);
        sum.input_tokens += usage.input_tokens;
        sum.output_tokens += usage.output_tokens;
        sum.cache_creation_input_tokens += usage.cache_creation_input_tokens;
        sum.cache_read_input_tokens += usage.cache_read_input_tokens;
    }
    if let Some(model) = turn.model.as_ref().filter(|model| !model.trim().is_empty()) {
        if !reply.models.contains(model) {
            reply.models.push(model.clone());
        }
    }
}

/// What each reply cost, oldest first (module docs).
pub fn reply_stats(shown: &[ShownReply], counted: Vec<CountedReply>) -> Vec<ReplyStats> {
    // The shown reply of each counted one.
    let mut found: Vec<Option<usize>> = vec![None; counted.len()];
    let mut taken = vec![false; shown.len()];

    // `None`: an id more than one reply has.
    let mut by_call: HashMap<&str, Option<usize>> = HashMap::new();
    for (at, reply) in shown.iter().enumerate() {
        for call in &reply.traits.calls {
            by_call
                .entry(call)
                .and_modify(|owner| {
                    if *owner != Some(at) {
                        *owner = None;
                    }
                })
                .or_insert(Some(at));
        }
    }
    for (reply, found) in counted.iter().zip(&mut found) {
        let owner = reply
            .traits
            .calls
            .iter()
            .find_map(|call| by_call.get(call.as_str()).copied().flatten());
        if let Some(at) = owner.filter(|at| !taken[*at]) {
            taken[at] = true;
            *found = Some(at);
        }
    }

    for with_prompt in [true, false] {
        // By what was said: where it is in `shown` and in `counted`.
        let mut alike: HashMap<_, (Vec<usize>, Vec<usize>)> = HashMap::new();
        for (at, reply) in shown.iter().enumerate() {
            if !taken[at] && !reply.traits.last_words.is_empty() {
                alike
                    .entry(said(&reply.traits, with_prompt))
                    .or_default()
                    .0
                    .push(at);
            }
        }
        for (at, reply) in counted.iter().enumerate() {
            if found[at].is_none() && !reply.traits.last_words.is_empty() {
                alike
                    .entry(said(&reply.traits, with_prompt))
                    .or_default()
                    .1
                    .push(at);
            }
        }
        for (shown_at, counted_at) in alike.into_values() {
            if shown_at.len() != counted_at.len() {
                continue;
            }
            for (shown_at, counted_at) in shown_at.into_iter().zip(counted_at) {
                taken[shown_at] = true;
                found[counted_at] = Some(shown_at);
            }
        }
    }

    counted
        .into_iter()
        .zip(found)
        .filter(|(reply, _)| reply.usage.is_some() || !reply.models.is_empty())
        .filter_map(|(reply, found)| {
            Some(ReplyStats {
                item_id: shown[found?].item_id.clone(),
                usage: reply.usage,
                models: reply.models,
            })
        })
        .collect()
}

fn said(traits: &Traits, with_prompt: bool) -> (&str, &str) {
    let prompt = if with_prompt {
        traits.prompt.as_str()
    } else {
        ""
    };
    (prompt, &traits.last_words)
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use codeg_protocol::agent::ItemStatus;
    use serde_json::json;

    use super::*;
    use crate::history_events::NATIVE_CALL_ID_KEY;

    /// An item from its body's JSON, in turn `turn`.
    fn item(id: &str, turn: &str, body: serde_json::Value) -> Item {
        Item {
            id: ItemId::from(id),
            turn_id: Some(TurnId::from(turn)),
            parent_id: None,
            status: ItemStatus::Completed,
            at: None,
            body: serde_json::from_value(body).expect("an item body"),
        }
    }

    fn asked(id: &str, turn: &str, text: &str) -> Item {
        let content = json!([{ "type": "text", "text": text }]);
        item(
            id,
            turn,
            json!({ "type": "user_message", "source": "prompt", "content": content }),
        )
    }

    fn told(id: &str, turn: &str, text: &str) -> Item {
        item(id, turn, json!({ "type": "assistant_text", "text": text }))
    }

    fn called(id: &str, turn: &str, native: &str) -> Item {
        item(
            id,
            turn,
            json!({
                "type": "tool_call",
                "name": "Bash",
                "canonical": "shell",
                "extra": { (NATIVE_CALL_ID_KEY): native },
            }),
        )
    }

    fn turn(role: TurnRole, blocks: Vec<ContentBlock>, usage: Option<(u64, &str)>) -> MessageTurn {
        MessageTurn {
            id: "turn-0".into(),
            role,
            blocks,
            timestamp: Utc.with_ymd_and_hms(2026, 12, 25, 9, 0, 0).unwrap(),
            usage: usage.map(|(output_tokens, _)| TurnUsage {
                output_tokens,
                ..TurnUsage::default()
            }),
            duration_ms: None,
            model: usage.map(|(_, model)| model.to_owned()),
            completed_at: None,
            agent_message_id: None,
            send_id: None,
            extension_appended: Vec::new(),
        }
    }

    fn text(text: &str) -> ContentBlock {
        ContentBlock::Text { text: text.into() }
    }

    fn user(prompt: &str) -> MessageTurn {
        turn(TurnRole::User, vec![text(prompt)], None)
    }

    fn reply(words: &str, output: u64) -> MessageTurn {
        turn(TurnRole::Assistant, vec![text(words)], Some((output, "m-1")))
    }

    fn call(native: &str, output: u64, model: &str) -> MessageTurn {
        let block = ContentBlock::ToolUse {
            tool_use_id: Some(native.into()),
            tool_name: "Bash".into(),
            input_preview: None,
            status: None,
            meta: None,
        };
        turn(TurnRole::Assistant, vec![block], Some((output, model)))
    }

    /// `(item, output tokens)` of each reply found.
    fn joined(items: &[Item], running: Option<&str>, turns: &[MessageTurn]) -> Vec<(String, u64)> {
        let running = running.map(TurnId::from);
        let shown = shown_replies(items.iter(), running.as_ref());
        reply_stats(&shown, counted_replies(turns))
            .into_iter()
            .map(|stats| {
                let output = stats.usage.map_or(0, |usage| usage.output_tokens);
                (stats.item_id.to_string(), output)
            })
            .collect()
    }

    #[test]
    fn a_reply_is_found_by_its_calls_and_counts_every_message_of_it() {
        let items = [
            asked("live:1", "t", "run it"),
            called("live:tool:c1", "t", "c1"),
            told("live:2", "t", "Ran. All good."),
        ];
        // The words differ: the call says which reply it is.
        let turns = [
            user("run it"),
            call("c1", 10, "m-1"),
            reply("Ran.", 5),
            call("c2", 1, "m-2"),
        ];
        let shown = shown_replies(items.iter(), None);
        let stats = reply_stats(&shown, counted_replies(&turns));
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].item_id, ItemId::from("live:2"));
        let usage = stats[0].usage.as_ref().expect("its usage");
        assert_eq!(usage.output_tokens, 16);
        assert_eq!(stats[0].models, ["m-1", "m-2"]);
    }

    #[test]
    fn a_reply_without_calls_is_found_by_its_words() {
        let items = [
            asked("u1", "a", "one"),
            told("r1", "a", "First\nanswer"),
            asked("u2", "b", "two"),
            told("r2", "b", "Second answer"),
        ];
        // The agent kept the first prompt with something of its own added.
        let turns = [
            user("<context/> one"),
            reply("First answer", 1),
            user("two"),
            reply("Second answer", 2),
        ];
        assert_eq!(
            joined(&items, None, &turns),
            [("r1".to_owned(), 1), ("r2".to_owned(), 2)]
        );
    }

    #[test]
    fn the_same_words_go_by_their_prompt_and_never_to_another_reply() {
        let items = [
            asked("u1", "a", "one"),
            told("r1", "a", "Done."),
            asked("u2", "b", "two"),
            told("r2", "b", "Done."),
        ];
        let turns = [
            user("one"),
            reply("Done.", 1),
            user("two"),
            reply("Done.", 2),
        ];
        assert_eq!(
            joined(&items, None, &turns),
            [("r1".to_owned(), 1), ("r2".to_owned(), 2)]
        );
        // The second is not written down yet: it is not given the first's.
        assert_eq!(joined(&items, None, &turns[..2]), [("r1".to_owned(), 1)]);

        // Asked and answered alike twice, one written down: which is unknown.
        let again = [
            asked("u1", "a", "one"),
            told("r1", "a", "Done."),
            asked("u2", "b", "one"),
            told("r2", "b", "Done."),
        ];
        assert!(joined(&again, None, &turns[..2]).is_empty());
    }

    #[test]
    fn a_running_reply_and_a_sub_agents_work_are_left_out() {
        let mut nested = called("child", "a", "c2");
        nested.parent_id = Some(ItemId::from("spawn"));
        let items = [
            asked("u1", "a", "one"),
            called("spawn", "a", "c1"),
            nested,
            asked("u2", "b", "two"),
            called("now", "b", "c3"),
        ];
        let turns = [
            user("one"),
            call("c1", 1, "m-1"),
            user("two"),
            call("c3", 2, "m-1"),
        ];
        assert_eq!(joined(&items, Some("b"), &turns), [("spawn".to_owned(), 1)]);
    }
}
