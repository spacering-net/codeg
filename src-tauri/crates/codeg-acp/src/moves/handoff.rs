//! The handoff a `FreshWithHandoff` sends ahead of the first message (§5B
//! "Plans"): the conversation so far as visible text and finished tool
//! results, newest kept first within a token budget. Reasoning never goes.

use codeg_protocol::agent::{Item, ItemBody, ItemStatus, UserBlock};

/// The most of one tool result that goes into a handoff, in characters.
pub(super) const TOOL_OUTPUT_CHARS: usize = 2_000;

const HEADER: &str = "This conversation continues from an earlier session (another \
account). The conversation so far, for context:";
pub(super) const OMITTED: &str = "[earlier messages omitted]";
/// Ends a handoff: what the message says itself comes after it.
pub(crate) const FOOTER: &str = "[end of the earlier conversation]";

/// `text` without the handoff it starts with (`withoutHandoff` in
/// `relay-messages.ts`). An earlier handoff can be part of a later one, so
/// the last end counts.
pub(crate) fn without_handoff(text: &str) -> &str {
    match text.rfind(FOOTER) {
        Some(end) if text.trim_start().starts_with(HEADER) => {
            text[end + FOOTER.len()..].trim_start()
        }
        _ => text,
    }
}

/// A rough token count: four bytes a token, which is about right for English
/// and code, and for scripts that take three bytes a character. The
/// repository has no tokenizer-backed estimator to reuse.
pub fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

pub(super) fn truncated(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        format!("{head}… [truncated]")
    } else {
        head
    }
}

/// One item as a handoff entry; `None` for what doesn't go (reasoning,
/// nested items, unfinished or retracted ones, anything without text).
fn entry(item: &Item) -> Option<String> {
    if item.parent_id.is_some() || item.status == ItemStatus::Retracted {
        return None;
    }
    let text = match &item.body {
        ItemBody::UserMessage { content, .. } => {
            let parts: Vec<String> = content
                .iter()
                .map(|block| match block {
                    // Not the handoff it was sent behind itself: those
                    // messages are in the transcript.
                    UserBlock::Text { text } => without_handoff(text).trim().to_owned(),
                    UserBlock::Image { .. } => "[image]".to_owned(),
                })
                .filter(|part| !part.is_empty())
                .collect();
            if parts.is_empty() {
                return None;
            }
            format!("User: {}", parts.join("\n"))
        }
        ItemBody::AssistantText { text } => {
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            format!("Assistant: {text}")
        }
        ItemBody::Plan { text } => {
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            format!("Plan:\n{text}")
        }
        ItemBody::ToolCall(call) => {
            let outcome = match item.status {
                ItemStatus::Completed => "completed",
                ItemStatus::Failed => "failed",
                _ => return None,
            };
            let name = call.title.as_deref().unwrap_or(&call.name);
            match call.output.as_deref().map(str::trim) {
                Some(output) if !output.is_empty() => format!(
                    "Tool {name} ({outcome}):\n{}",
                    truncated(output, TOOL_OUTPUT_CHARS)
                ),
                _ => format!("Tool {name} ({outcome})"),
            }
        }
        _ => return None,
    };
    Some(text)
}

/// The handoff for `items` (the transcript, oldest first): at most `budget`
/// estimated tokens less `reserve` (what the first message needs). The
/// newest entries are kept; an entry that doesn't fit ends the selection,
/// and a note says earlier ones were left out. Empty when nothing goes.
pub fn build_handoff(items: &[Item], budget: usize, reserve: usize) -> String {
    let available = budget.saturating_sub(reserve);
    let frame = estimate_tokens(HEADER) + estimate_tokens(FOOTER) + estimate_tokens(OMITTED) + 3;
    if available <= frame {
        return String::new();
    }
    let mut left = available - frame;
    let entries: Vec<String> = items.iter().filter_map(entry).collect();
    let mut kept: Vec<&str> = Vec::new();
    for text in entries.iter().rev() {
        let cost = estimate_tokens(text) + 1;
        if cost > left {
            break;
        }
        left -= cost;
        kept.push(text);
    }
    if kept.is_empty() {
        return String::new();
    }
    kept.reverse();
    let mut out = String::from(HEADER);
    out.push_str("\n\n");
    if kept.len() < entries.len() {
        out.push_str(OMITTED);
        out.push_str("\n\n");
    }
    out.push_str(&kept.join("\n\n"));
    out.push_str("\n\n");
    out.push_str(FOOTER);
    out
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{ItemId, ToolCall, UserMessageSource};

    use super::*;

    const BUDGET: usize = 16_000;

    fn item(id: &str, status: ItemStatus, body: ItemBody) -> Item {
        Item {
            id: ItemId::new(id),
            turn_id: None,
            parent_id: None,
            status,
            at: None,
            body,
        }
    }

    fn user(id: &str, text: &str) -> Item {
        item(
            id,
            ItemStatus::Completed,
            ItemBody::UserMessage {
                source: UserMessageSource::Prompt,
                content: vec![UserBlock::Text {
                    text: text.to_owned(),
                }],
                op_id: None,
            },
        )
    }

    fn assistant(id: &str, text: &str) -> Item {
        item(
            id,
            ItemStatus::Completed,
            ItemBody::AssistantText {
                text: text.to_owned(),
            },
        )
    }

    fn tool(id: &str, status: ItemStatus, output: &str) -> Item {
        let call: ToolCall = serde_json::from_value(serde_json::json!({
            "name": "Bash",
            "canonical": "shell",
            "output": output,
        }))
        .unwrap();
        item(id, status, ItemBody::ToolCall(Box::new(call)))
    }

    #[test]
    fn visible_text_and_finished_tools_go_reasoning_never() {
        let mut nested = assistant("n", "inside a subagent");
        nested.parent_id = Some(ItemId::new("t1"));
        let items = vec![
            user("u1", "Fix the build"),
            item(
                "r1",
                ItemStatus::Completed,
                ItemBody::Reasoning {
                    text: "secret thoughts".to_owned(),
                },
            ),
            tool("t1", ItemStatus::Completed, "error: missing semicolon"),
            nested,
            tool("t2", ItemStatus::InProgress, "still going"),
            assistant("a1", "Fixed it."),
        ];
        let handoff = build_handoff(&items, BUDGET, 0);
        assert!(handoff.starts_with(HEADER));
        assert!(handoff.contains("User: Fix the build"));
        assert!(handoff.contains("Tool Bash (completed):\nerror: missing semicolon"));
        assert!(handoff.contains("Assistant: Fixed it."));
        assert!(!handoff.contains("secret thoughts"));
        assert!(!handoff.contains("inside a subagent"));
        assert!(!handoff.contains("still going"));
        assert!(!handoff.contains(OMITTED));
        assert!(handoff.ends_with(FOOTER));
    }

    #[test]
    fn the_newest_entries_fit_the_budget() {
        let items: Vec<Item> = (0..200)
            .map(|n| user(&format!("u{n}"), &format!("message {n} {}", "x".repeat(400))))
            .collect();
        let handoff = build_handoff(&items, 2_000, 500);
        assert!(estimate_tokens(&handoff) <= 1_500);
        assert!(handoff.contains("message 199 "));
        assert!(!handoff.contains("message 0 "));
        assert!(handoff.contains(OMITTED));
    }

    #[test]
    fn a_long_tool_result_is_truncated() {
        let items = vec![tool("t", ItemStatus::Failed, &"y".repeat(10_000))];
        let handoff = build_handoff(&items, BUDGET, 0);
        assert!(handoff.contains("Tool Bash (failed):"));
        assert!(handoff.contains("… [truncated]"));
        assert!(handoff.len() < 3_000);
    }

    /// The transcript leaves a handoff out by how it starts and ends
    /// (`relay-messages.ts`, whose tests read the same fixture).
    #[test]
    fn a_handoff_is_framed_as_the_transcript_knows_it() {
        let item: Item = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../codeg-protocol/tests/fixtures/agent-contract/",
            "item.user_message_continuation.json"
        )))
        .unwrap();
        let ItemBody::UserMessage { content, .. } = item.body else {
            panic!("not a user message");
        };
        let items = [user("u", "Fix the build"), assistant("a", "On it.")];
        let known = UserBlock::Text {
            text: build_handoff(&items, BUDGET, 0),
        };
        assert_eq!(content.first(), Some(&known));

        let UserBlock::Text { text: handoff } = known else {
            panic!("not text");
        };
        assert_eq!(without_handoff(&handoff), "");
        assert_eq!(without_handoff(&format!("{handoff}\n\nGo on")), "Go on");
        assert_eq!(without_handoff("Go on"), "Go on");
    }

    #[test]
    fn nothing_to_hand_off_is_empty() {
        assert_eq!(build_handoff(&[], BUDGET, 0), "");
        assert_eq!(
            build_handoff(&[user("u", "hi")], BUDGET, BUDGET),
            ""
        );
    }

    #[test]
    fn tokens_are_estimated_at_four_bytes() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
        assert_eq!(estimate_tokens("四个汉字"), 3);
    }

    #[test]
    fn an_earlier_handoff_isnt_handed_on_again() {
        let earlier = build_handoff(&[user("u1", "Fix the build")], BUDGET, 0);
        let mut sent = user("u2", "Go on");
        if let ItemBody::UserMessage { content, .. } = &mut sent.body {
            content.insert(0, UserBlock::Text { text: earlier });
        }
        let handoff = build_handoff(&[user("u1", "Fix the build"), sent], BUDGET, 0);
        assert_eq!(handoff.matches("User: Fix the build").count(), 1);
        assert!(handoff.contains("User: Go on"));
        assert_eq!(handoff.matches(FOOTER).count(), 1);
    }
}
