//! What a new native session is told of the conversation it goes on with: which
//! items go along, and how much of them.
//!
//! The items are the transcript's, so what the user took back is gone, what a
//! compaction replaced is there, and a fork has its ancestors. A tool call and
//! its result are one item: they go together or not at all.

use std::collections::{HashMap, HashSet};

use codeg_protocol::agent::{Item, ItemBody, ItemId, ItemStatus, UserBlock};

use super::handoff::{estimate_tokens, without_handoff};

/// The context window of a model that doesn't say its own, in tokens.
const DEFAULT_WINDOW: u64 = 128_000;

/// How much of the window the first message and what goes ahead of it may take,
/// in percent: the rest is for the system prompt, the tools and what comes next.
const FIRST_PERCENT: u64 = 70;

/// The most a new session is told of the conversation, in tokens, however large
/// the window is: it reads all of it anew, and most agents can look up the rest
/// ([`super::handoff`]).
pub(super) const TOLD_MAX_TOKENS: usize = 20_000;

/// How many tokens of the conversation go ahead of the message `first`, on a
/// model with a context window of `window` tokens, if that is known. A long
/// message takes nothing from it while both fit.
pub(super) fn room_ahead_of(first: &str, window: Option<u64>) -> usize {
    let window = window.filter(|window| *window > 0).unwrap_or(DEFAULT_WINDOW);
    let tokens = |tokens: u64| usize::try_from(tokens).unwrap_or(usize::MAX);
    let both = tokens(window.saturating_mul(FIRST_PERCENT) / 100);
    let beside = both.saturating_sub(estimate_tokens(first));
    tokens(window / 4).min(TOLD_MAX_TOKENS).min(beside)
}

/// Whether the agent is done with `item`, so that what came of it can be told.
fn is_over(item: &Item) -> bool {
    matches!(
        item.status,
        ItemStatus::Completed | ItemStatus::Failed | ItemStatus::Cancelled
    )
}

/// What of the transcript `items` a new session is told: messages, plans,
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

#[cfg(test)]
pub(super) mod tests {
    use codeg_protocol::agent::{
        Failure, FailureClass, TodoEntry, TodoStatus, ToolCall, UserMessageSource,
    };

    use super::*;
    use crate::moves::handoff::build_handoff;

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
            let handoff = build_handoff(&given, None, 16_000);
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
        let handoff = build_handoff(&[user("u0", "Fix the build")], None, 1_000);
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
        let ItemBody::UserMessage { content, .. } = &carried[1].body else {
            panic!("a message stays one");
        };
        assert_eq!(content.len(), 1, "nothing is left of the handoff");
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
    fn a_new_session_is_told_a_quarter_of_its_window_and_no_more_than_the_most() {
        let room = |window| room_ahead_of("go on", window);
        assert_eq!(room(Some(1_000_000)), TOLD_MAX_TOKENS);
        assert_eq!(room(Some(64_000)), 16_000);
        assert_eq!(room(None), room(Some(128_000)));
        assert_eq!(room(Some(0)), room(None));
    }

    #[test]
    fn a_long_message_takes_from_it_only_what_doesnt_fit_beside() {
        let room = |message: &str| room_ahead_of(message, Some(64_000));
        // Of 25,000 and of 40,000 tokens; 44,800 are for both.
        let log = "x".repeat(100_000);
        assert_eq!(room(&log), 16_000);
        let longer = "x".repeat(160_000);
        assert_eq!(room(&longer), 4_800);
        assert_eq!(room(&longer.repeat(2)), 0);
    }
}
