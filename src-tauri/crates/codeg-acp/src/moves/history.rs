//! What a new native session is given of the conversation it goes on with:
//! which items go along, and how they are made to fit its model.
//!
//! The items are the transcript's, so what the user took back is gone, what a
//! compaction replaced is there, and a fork has its ancestors. A tool call and
//! its result are one item: they go together or not at all.

use std::collections::{HashMap, HashSet};

use codeg_protocol::agent::{
    AgentInstanceId, Image, Item, ItemBody, ItemId, ItemStatus, UserBlock, UserMessageSource,
};

use super::handoff::{estimate_tokens, omitted, truncated, without_handoff, TOOL_OUTPUT_CHARS};
use super::runtime::{MoveRuntime, OnModel};

/// The context window of a model that doesn't say its own, in tokens.
const DEFAULT_WINDOW: u64 = 128_000;

/// How much of the window a whole history may take, in percent: the rest is
/// for the system prompt, the tools and what comes next.
const WHOLE_PERCENT: u64 = 70;

/// The most the latest of a conversation takes, in tokens, however large the
/// window is.
pub(super) const RECENT_MAX_TOKENS: usize = 60_000;

/// The same for another agent, which reads all of it anew: most can look up the
/// rest ([`omitted`]).
pub(super) const OTHER_AGENT_MAX_TOKENS: usize = 20_000;

/// What an image costs, in tokens: about what the providers charge for one of
/// the size they scale to.
const IMAGE_TOKENS: usize = 1_500;

/// How much a new session on a model can be given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Room {
    /// For the conversation as items.
    pub whole: usize,
    /// For its latest as text.
    recent: usize,
}

impl Room {
    /// On a model with a context window of `window` tokens, if that is known.
    pub fn of(window: Option<u64>) -> Self {
        let window = window.filter(|window| *window > 0).unwrap_or(DEFAULT_WINDOW);
        let tokens = |tokens: u64| usize::try_from(tokens).unwrap_or(usize::MAX);
        Self {
            whole: tokens(window.saturating_mul(WHOLE_PERCENT) / 100),
            recent: tokens(window / 4),
        }
    }

    /// For its latest as text ahead of the message `first`: `most` tokens at the
    /// highest. A long message takes nothing from it while both fit.
    pub fn ahead_of(self, first: &str, most: usize) -> usize {
        let beside = self.whole.saturating_sub(estimate_tokens(first));
        self.recent.min(most).min(beside)
    }

    pub async fn under(
        runtime: &dyn MoveRuntime,
        conversation_id: i32,
        target: &AgentInstanceId,
        model: &OnModel,
    ) -> Self {
        let window = runtime.context_window(conversation_id, target, model).await;
        Self::of(window)
    }
}

/// Whether the agent is done with `item`, so that what came of it can be told.
fn is_over(item: &Item) -> bool {
    matches!(
        item.status,
        ItemStatus::Completed | ItemStatus::Failed | ItemStatus::Cancelled
    )
}

/// What of the transcript `items` a new session is given: messages, plans,
/// lists, and tool calls that are over with what they returned. Never
/// reasoning (only the account it was written for can read it), nor what is
/// Codeg's own in the transcript.
///
/// `next`: the message the session is sent first. The one the user is still
/// waiting on an answer to is left out when it is that one.
pub(super) fn carried(items: &[Item], next: Option<&str>) -> Vec<Item> {
    let mut reports = subagent_reports(items);
    // Cards that repeat what their call says.
    let of_calls: HashSet<&ItemId> = items
        .iter()
        .filter_map(|item| match &item.body {
            ItemBody::ToolCall(call) => call.subagent_ref.as_ref(),
            _ => None,
        })
        .collect();
    let mut out: Vec<Item> = Vec::new();
    for item in items {
        if item.parent_id.is_some() || item.status == ItemStatus::Retracted {
            continue;
        }
        let body = match &item.body {
            ItemBody::UserMessage {
                source,
                content,
                op_id,
            } => {
                let content = said(content);
                if content.is_empty() {
                    continue;
                }
                ItemBody::UserMessage {
                    source: *source,
                    content,
                    op_id: op_id.clone(),
                }
            }
            ItemBody::AssistantText { text } | ItemBody::Plan { text }
                if text.trim().is_empty() =>
            {
                continue
            }
            ItemBody::ToolCall(call) if is_over(item) => {
                let mut call = call.clone();
                call.extra = None;
                ItemBody::ToolCall(call)
            }
            ItemBody::Subagent { title, agent, .. } if !of_calls.contains(&item.id) => {
                let Some(report) = reports.remove(&item.id) else {
                    continue;
                };
                let name = title.as_deref().or(agent.as_deref()).unwrap_or("Sub-agent");
                ItemBody::AssistantText {
                    text: format!("[{name} reported]\n{report}"),
                }
            }
            ItemBody::AssistantText { .. }
            | ItemBody::Plan { .. }
            | ItemBody::Todo { .. }
            | ItemBody::ImageGeneration { .. } => item.body.clone(),
            _ => continue,
        };
        out.push(Item {
            id: item.id.clone(),
            turn_id: item.turn_id.clone(),
            parent_id: None,
            status: item.status,
            at: item.at,
            body,
        });
    }
    if let (Some(next), Some(last)) = (next, out.last()) {
        let waits = matches!(last.body, ItemBody::UserMessage { .. });
        if waits && message_text(last).trim() == next.trim() {
            out.pop();
        }
    }
    out
}

/// The last thing each sub-agent wrote, by its card.
fn subagent_reports(items: &[Item]) -> HashMap<ItemId, String> {
    let mut reports = HashMap::new();
    for item in items {
        if let (Some(parent), ItemBody::AssistantText { text }) = (&item.parent_id, &item.body) {
            if !text.trim().is_empty() {
                reports.insert(parent.clone(), text.trim().to_owned());
            }
        }
    }
    reports
}

/// The message `earlier` ended on without an answer, when `later`, a new
/// session's part of the conversation, starts with it again: it shows once,
/// where it was answered.
pub(crate) fn said_again<'a>(
    earlier: impl DoubleEndedIterator<Item = &'a Item>,
    later: impl Iterator<Item = &'a Item>,
) -> Option<ItemId> {
    let (waits, first) = (message_at(earlier.rev())?, message_at(later)?);
    let text = |item: &'a Item| without_handoff(message_text(item)).trim();
    (!text(waits).is_empty() && text(waits) == text(first)).then(|| waits.id.clone())
}

/// The user message `items` begin with. What Codeg or the agent tells the user
/// doesn't count.
fn message_at<'a>(items: impl Iterator<Item = &'a Item>) -> Option<&'a Item> {
    let mut items = items.skip_while(|item| {
        matches!(
            item.body,
            ItemBody::Notice { .. } | ItemBody::Error { .. } | ItemBody::SegmentBoundary { .. }
        )
    });
    let first = items.next()?;
    let said = matches!(first.body, ItemBody::UserMessage { .. });
    (said && first.parent_id.is_none()).then_some(first)
}

/// What a user message says: without the earlier handoff it was sent behind,
/// whose messages the transcript has itself.
fn said(content: &[UserBlock]) -> Vec<UserBlock> {
    content
        .iter()
        .filter_map(|block| match block {
            UserBlock::Text { text } => {
                let text = without_handoff(text);
                (!text.trim().is_empty()).then(|| UserBlock::Text {
                    text: text.to_owned(),
                })
            }
            image => Some(image.clone()),
        })
        .collect()
}

/// The last text of a user message (what `sources::stops` tells one by).
fn message_text(item: &Item) -> &str {
    let ItemBody::UserMessage { content, .. } = &item.body else {
        return "";
    };
    content
        .iter()
        .rev()
        .find_map(|block| match block {
            UserBlock::Text { text } if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or("")
}

fn image_tokens(images: &[Image]) -> usize {
    images.iter().filter(|image| image.data.is_some()).count() * IMAGE_TOKENS
}

/// A rough count of what `item` costs a model.
fn item_tokens(item: &Item) -> usize {
    // The frame every message or call has around it.
    const FRAME: usize = 8;
    let body = match &item.body {
        ItemBody::UserMessage { content, .. } => content
            .iter()
            .map(|block| match block {
                UserBlock::Text { text } => estimate_tokens(text),
                UserBlock::Image { data, .. } if data.is_empty() => 1,
                UserBlock::Image { .. } => IMAGE_TOKENS,
            })
            .sum(),
        ItemBody::AssistantText { text } | ItemBody::Plan { text } => estimate_tokens(text),
        ItemBody::ToolCall(call) => {
            let input = call.input.as_ref().map(ToString::to_string);
            estimate_tokens(&call.name)
                + estimate_tokens(input.as_deref().unwrap_or_default())
                + estimate_tokens(call.output.as_deref().unwrap_or_default())
                + image_tokens(&call.images)
        }
        ItemBody::Todo { entries } => entries
            .iter()
            .map(|entry| estimate_tokens(&entry.content) + FRAME)
            .sum(),
        ItemBody::ImageGeneration { prompt, .. } => {
            estimate_tokens(prompt.as_deref().unwrap_or_default())
        }
        _ => 0,
    };
    body + FRAME
}

/// A rough count of what `items` cost a model together.
pub(super) fn tokens_of(items: &[Item]) -> usize {
    items.iter().map(item_tokens).sum()
}

/// `items` made to fit `room` tokens, and whether anything had to go: first
/// the oldest tool results are shortened, then the oldest items left out, with a
/// note in their place ([`omitted`], which `look_up` is for).
pub(super) fn fitted(mut items: Vec<Item>, room: usize, look_up: Option<i32>) -> (Vec<Item>, bool) {
    let mut total = tokens_of(&items);
    if total <= room {
        return (items, false);
    }
    for item in &mut items {
        if total <= room {
            break;
        }
        let before = item_tokens(item);
        let ItemBody::ToolCall(call) = &mut item.body else {
            continue;
        };
        if let Some(output) = &mut call.output {
            *output = truncated(output, TOOL_OUTPUT_CHARS);
        }
        call.images.clear();
        total = total - before + item_tokens(item);
    }
    let note = Item {
        id: ItemId::new("omitted"),
        turn_id: None,
        parent_id: None,
        status: ItemStatus::Completed,
        at: None,
        body: ItemBody::UserMessage {
            source: UserMessageSource::Unknown,
            content: vec![UserBlock::Text {
                text: omitted(look_up),
            }],
            op_id: None,
        },
    };
    let mut left_out = 0;
    if total > room {
        total += item_tokens(&note);
    }
    for item in &items {
        if total <= room {
            break;
        }
        total -= item_tokens(item);
        left_out += 1;
    }
    if left_out > 0 {
        items.splice(..left_out, [note]);
    }
    (items, true)
}

#[cfg(test)]
pub(super) mod tests {
    use codeg_protocol::agent::{Failure, FailureClass, TodoEntry, TodoStatus, ToolCall};

    use super::*;

    fn item(id: &str, body: ItemBody) -> Item {
        Item {
            id: ItemId::new(id),
            turn_id: None,
            parent_id: None,
            status: ItemStatus::Completed,
            at: None,
            body,
        }
    }

    pub(in crate::moves) fn user(id: &str, text: &str) -> Item {
        item(
            id,
            ItemBody::UserMessage {
                source: UserMessageSource::Prompt,
                content: vec![UserBlock::Text {
                    text: text.to_owned(),
                }],
                op_id: None,
            },
        )
    }

    pub(in crate::moves) fn assistant(id: &str, text: &str) -> Item {
        item(
            id,
            ItemBody::AssistantText {
                text: text.to_owned(),
            },
        )
    }

    #[test]
    fn a_message_said_again_in_a_new_session_shows_where_it_was_answered() {
        let behind = |text: &str| {
            let given = [user("u0", "earlier"), assistant("a0", "answered")];
            let handoff = crate::moves::build_handoff(&given, None, 16_000);
            user("s1:u1", &format!("{handoff}\n\n{text}"))
        };
        let notice = item(
            "n1",
            ItemBody::Error {
                failure: Failure::new(FailureClass::UsageLimit, "you hit your limit"),
            },
        );
        let asked = [user("u0", "earlier"), assistant("a0", "answered"), user("u1", "fix it")];
        let waits = [asked.as_slice(), std::slice::from_ref(&notice)].concat();
        let answer = assistant("s1:a1", "done");
        for first in [user("s1:u1", "fix it"), behind("fix it")] {
            let later = [first, answer.clone()];
            assert_eq!(said_again(waits.iter(), later.iter()), Some(ItemId::new("u1")));
        }
        // Another message, or the same one later on, or one that was answered.
        let other = [user("s1:u1", "and now?")];
        assert_eq!(said_again(waits.iter(), other.iter()), None);
        let later = [answer, user("s1:u1", "fix it")];
        assert_eq!(said_again(waits.iter(), later.iter()), None);
        let again = [user("s1:u1", "earlier")];
        assert_eq!(said_again(asked[..2].iter(), again.iter()), None);
        assert_eq!(said_again(waits.iter(), [].iter()), None);
    }

    pub(in crate::moves) fn tool(id: &str, output: &str) -> Item {
        let call: ToolCall = serde_json::from_value(serde_json::json!({
            "name": "exec_command",
            "canonical": "shell",
            "input": {"command": "make"},
            "output": output,
        }))
        .unwrap();
        item(id, ItemBody::ToolCall(Box::new(call)))
    }

    fn ids(items: &[Item]) -> Vec<&str> {
        items.iter().map(|item| item.id.as_str()).collect()
    }

    fn output(item: &Item) -> &str {
        match &item.body {
            ItemBody::ToolCall(call) => call.output.as_deref().unwrap_or_default(),
            _ => panic!("not a tool call"),
        }
    }

    #[test]
    fn messages_and_finished_calls_go_along_reasoning_and_notices_dont() {
        let mut running = tool("running", "so far");
        running.status = ItemStatus::InProgress;
        let mut stopped = tool("stopped", "half");
        stopped.status = ItemStatus::Cancelled;
        let mut taken_back = user("back", "never mind");
        taken_back.status = ItemStatus::Retracted;
        let mut nested = assistant("nested", "inside a sub-agent");
        nested.parent_id = Some(ItemId::new("t1"));
        let items = vec![
            user("u1", "Fix the build"),
            taken_back,
            item(
                "r1",
                ItemBody::Reasoning {
                    text: "hm".to_owned(),
                },
            ),
            tool("t1", "error"),
            nested,
            running,
            stopped,
            item(
                "todo",
                ItemBody::Todo {
                    entries: vec![TodoEntry {
                        content: "fix".to_owned(),
                        status: TodoStatus::Pending,
                    }],
                },
            ),
            item(
                "n1",
                ItemBody::Unmodelled {
                    frame: "context_compaction".to_owned(),
                    payload: None,
                    truncated: false,
                },
            ),
            assistant("blank", "  \n"),
            assistant("a1", "Fixed it."),
        ];
        assert_eq!(
            ids(&carried(&items, None)),
            ["u1", "t1", "stopped", "todo", "a1"]
        );
    }

    #[test]
    fn an_earlier_handoff_isnt_carried_twice() {
        let handoff = super::super::build_handoff(&[user("u0", "Fix the build")], None, 1_000);
        let sent = item(
            "u1",
            ItemBody::UserMessage {
                source: UserMessageSource::Prompt,
                content: vec![
                    UserBlock::Text { text: handoff },
                    UserBlock::Text {
                        text: "Go on".to_owned(),
                    },
                ],
                op_id: None,
            },
        );
        let carried = carried(&[user("u0", "Fix the build"), sent], None);
        let texts: Vec<&str> = carried.iter().map(message_text).collect();
        assert_eq!(texts, ["Fix the build", "Go on"]);
        assert_eq!(tokens_of(&carried), tokens_of(&[
            user("u0", "Fix the build"),
            user("u1", "Go on"),
        ]));
    }

    #[test]
    fn the_message_to_send_is_said_once() {
        let items = [
            user("u1", "Fix it"),
            assistant("a1", "Done."),
            user("u2", "And the docs"),
        ];
        assert_eq!(ids(&carried(&items, Some("And the docs"))), ["u1", "a1"]);
        // A message that tells the agent to go on comes after it.
        assert_eq!(
            ids(&carried(&items, Some("Go on"))),
            ["u1", "a1", "u2"]
        );
        // Answered, it is part of the history, and the same words are new.
        assert_eq!(ids(&carried(&items[..2], Some("Fix it"))), ["u1", "a1"]);
    }

    #[test]
    fn a_sub_agents_report_goes_along_unless_its_call_has_it() {
        let card = |id: &str| {
            item(
                id,
                ItemBody::Subagent {
                    child_session_id: None,
                    title: Some("/root/reviewer".to_owned()),
                    agent: None,
                    duration_ms: None,
                    progress: None,
                },
            )
        };
        let nested = |id: &str, parent: &str, text: &str| Item {
            parent_id: Some(ItemId::new(parent)),
            ..assistant(id, text)
        };
        let mut launch = tool("t1", "the report");
        if let ItemBody::ToolCall(call) = &mut launch.body {
            call.subagent_ref = Some(ItemId::new("t1:subagent"));
        }
        let items = [
            card("s1"),
            nested("n1", "s1", "Looking."),
            nested("n2", "s1", "Two bugs."),
            card("s2"),
            launch,
            card("t1:subagent"),
            nested("n3", "t1:subagent", "the report"),
        ];
        let carried = carried(&items, None);
        assert_eq!(ids(&carried), ["s1", "t1"]);
        assert_eq!(
            carried[0].body,
            ItemBody::AssistantText {
                text: "[/root/reviewer reported]\nTwo bugs.".to_owned()
            }
        );
    }

    #[test]
    fn a_window_gives_room_for_most_of_it_or_a_quarter() {
        assert_eq!(
            Room::of(Some(200_000)),
            Room {
                whole: 140_000,
                recent: 50_000
            }
        );
        assert_eq!(Room::of(None), Room::of(Some(128_000)));
        assert_eq!(Room::of(Some(0)), Room::of(None));
    }

    #[test]
    fn the_latest_takes_no_more_than_it_may_however_large_the_window_is() {
        let large = Room::of(Some(1_000_000));
        assert_eq!(large.ahead_of("go on", RECENT_MAX_TOKENS), 60_000);
        assert_eq!(large.ahead_of("go on", OTHER_AGENT_MAX_TOKENS), 20_000);
        let small = Room::of(Some(64_000));
        assert_eq!(small.ahead_of("go on", OTHER_AGENT_MAX_TOKENS), 16_000);
        // Of 25,000 and of 40,000 tokens; 44,800 are for both.
        let log = "x".repeat(100_000);
        assert_eq!(small.ahead_of(&log, OTHER_AGENT_MAX_TOKENS), 16_000);
        let longer = "x".repeat(160_000);
        assert_eq!(small.ahead_of(&longer, OTHER_AGENT_MAX_TOKENS), 4_800);
        assert_eq!(small.ahead_of(&longer.repeat(2), OTHER_AGENT_MAX_TOKENS), 0);
    }

    #[test]
    fn what_fits_stays_whole() {
        let items = vec![user("u1", "hi"), tool("t1", &"x".repeat(9_000))];
        let total = tokens_of(&items);
        assert_eq!(fitted(items.clone(), total, None), (items, false));
    }

    #[test]
    fn the_oldest_results_are_shortened_first() {
        let long = "x".repeat(8_000);
        let items = vec![
            user("u1", "hi"),
            tool("t1", &long),
            tool("t2", &long),
            assistant("a1", "ok"),
        ];
        let room = tokens_of(&items) - 1_000;
        let (fitted, cut) = fitted(items, room, None);
        assert!(cut);
        assert_eq!(ids(&fitted), ["u1", "t1", "t2", "a1"]);
        assert!(output(&fitted[1]).ends_with("[truncated]"));
        assert_eq!(output(&fitted[2]), long);
        assert!(tokens_of(&fitted) <= room);
    }

    #[test]
    fn then_the_oldest_messages_go_and_a_note_says_so() {
        let items: Vec<Item> = (0..100)
            .flat_map(|n| {
                [
                    user(&format!("u{n}"), &"words ".repeat(100)),
                    tool(&format!("t{n}"), &"x".repeat(8_000)),
                ]
            })
            .collect();
        let (fitted, cut) = fitted(items, 20_000, Some(12));
        assert!(cut);
        assert!(tokens_of(&fitted) <= 20_000);
        assert!(tokens_of(&fitted) > 18_000, "no more goes than has to");
        assert_eq!(message_text(&fitted[0]), omitted(Some(12)));
        assert_eq!(fitted.last().unwrap().id.as_str(), "t99");
        // Every call that is left has its result.
        for item in &fitted[1..] {
            if matches!(item.body, ItemBody::ToolCall(_)) {
                assert!(output(item).starts_with("xxx"));
            }
        }
    }
}
