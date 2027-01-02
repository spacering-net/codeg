//! The message navigator's outline: every turn before a cursor, its items cut
//! down to what the navigator reads.
//!
//! The navigator lists one row per user message — its label, when it was
//! sent, the files its round changed (line counts and diffs) and the
//! sub-agents it delegated to — for the whole conversation, while a client
//! only loads a window of it. The outline is the rest: a page of all the
//! turns above the window, with the same ids an [`older_page`] gives them,
//! keeping
//!
//! - each message the transcript shows as the user's, with the first text of
//!   it that isn't empty (what Codeg put in a prompt itself left out, as the
//!   transcript does, and the messages between agents with it);
//! - each call that changes files: its structured changes, each in the one
//!   form its diff is read from, or, where it has none, its arguments and an
//!   output that is itself a diff;
//! - each call that started an agent, with its arguments and what came of it;
//!   of older history the call that delegated, and the `delegation` item under
//!   it.
//!
//! Prose, thinking, pictures, every other call and everything a native
//! sub-agent did (which the navigator doesn't list for loaded messages
//! either) is left out: nearly all of a transcript's weight. Reading more of
//! an item in the navigator means keeping more of it here;
//! `outline_vector.json` holds both sides to that (`tests.rs`, and
//! `src/lib/adapters/timeline-turns.test.ts`).
//!
//! [`older_page`]: Transcript::older_page

use std::collections::HashSet;

use codeg_history::canonical::is_own_agent_tool;
use codeg_protocol::agent::{
    FileChange, Item, ItemBody, ItemId, ItemStatus, OlderCursor, ToolCall, ToolCanonical,
    TranscriptPage, UserBlock, UserMessageSource,
};

use super::{StaleCursor, Transcript};
use crate::sources::stops::own_text;

impl Transcript {
    /// The turns before `cursor`, all of them, with their items cut down to
    /// what the message navigator reads. Every item names the turn it counts
    /// with.
    pub fn outline(&self, cursor: &OlderCursor) -> Result<TranscriptPage, StaleCursor> {
        let before = self.turns_before(cursor)?;
        let delegating = delegating_calls(self.items());
        let items = self
            .items
            .iter()
            .filter_map(|entry| {
                let turn = self.membership(entry);
                if turn >= before {
                    return None;
                }
                let item = &entry.item;
                let body = match &item.body {
                    // Under a call that is itself drawn in the transcript.
                    ItemBody::Delegation { .. } => {
                        let call = self.item(item.parent_id.as_ref()?)?;
                        let shown = matches!(call.body, ItemBody::ToolCall(_))
                            && !self.is_nested(call);
                        shown.then(|| item.body.clone())?
                    }
                    _ if self.is_nested(item) => return None,
                    ItemBody::UserMessage {
                        source, content, ..
                    } => ItemBody::UserMessage {
                        source: *source,
                        content: outline_message(*source, content)?,
                        op_id: None,
                    },
                    ItemBody::ToolCall(call) => {
                        let delegates = delegating.contains(&item.id);
                        ItemBody::ToolCall(Box::new(outline_call(call, item.status, delegates)?))
                    }
                    _ => return None,
                };
                Some(Item {
                    id: item.id.clone(),
                    turn_id: Some(self.turns[turn].summary.turn_id.clone()),
                    parent_id: item.parent_id.clone(),
                    status: item.status,
                    at: item.at,
                    body,
                })
            })
            .collect();
        Ok(TranscriptPage {
            seq: self.seq,
            turns: self.turn_summaries(0, before),
            items,
            trimmed: Vec::new(),
            older: None,
        })
    }

    /// How many messages the transcript shows as the user's in the turns
    /// before `index`: the ones their outline has.
    pub(super) fn user_messages_before(&self, index: usize) -> u32 {
        let count = self
            .items
            .iter()
            .filter(|entry| match &entry.item.body {
                ItemBody::UserMessage {
                    source, content, ..
                } => {
                    self.membership(entry) < index
                        && !self.is_nested(&entry.item)
                        && is_users(*source, content)
                }
                _ => false,
            })
            .count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    /// `item` is drawn inside another one.
    fn is_nested(&self, item: &Item) -> bool {
        item.parent_id
            .as_ref()
            .is_some_and(|parent| self.index.contains_key(parent))
    }
}

/// The calls among `items` that delegated to a Codeg sub-agent.
pub(super) fn delegating_calls<'a>(items: impl Iterator<Item = &'a Item>) -> HashSet<&'a ItemId> {
    items
        .filter(|item| matches!(item.body, ItemBody::Delegation { .. }))
        .filter_map(|item| item.parent_id.as_ref())
        .collect()
}

/// Whether the transcript shows a message as the user's: not one Codeg sent
/// all of.
fn is_users(source: UserMessageSource, content: &[UserBlock]) -> bool {
    if source == UserMessageSource::Collab {
        return false;
    }
    content.is_empty()
        || content.iter().any(|block| match block {
            UserBlock::Text { text } => own_text(text).is_some(),
            UserBlock::Image { .. } => true,
        })
}

/// A user message cut to the text its label is read from.
fn outline_message(source: UserMessageSource, content: &[UserBlock]) -> Option<Vec<UserBlock>> {
    if !is_users(source, content) {
        return None;
    }
    let label = content.iter().find_map(|block| match block {
        UserBlock::Text { text } => own_text(text).filter(|own| !own.is_empty()),
        UserBlock::Image { .. } => None,
    });
    Some(
        label
            .map(|text| UserBlock::Text {
                text: text.to_owned(),
            })
            .into_iter()
            .collect(),
    )
}

/// Whether the call is `start_agent`: which agent it started is in its answer.
/// An agent that names no server has only the bare name, which its family
/// vouches for.
fn starts_agent(call: &ToolCall) -> bool {
    const TOOL: &str = "start_agent";
    call.canonical == ToolCanonical::Codeg
        && (call.name == TOOL || is_own_agent_tool(&call.name, TOOL))
}

/// A call that changes files or delegates, cut to what says so. A window's
/// calls past the wire budget keep that much too (`without_payload`).
pub(super) fn outline_call(
    call: &ToolCall,
    status: ItemStatus,
    delegates: bool,
) -> Option<ToolCall> {
    let edits = !call.changes.is_empty()
        || matches!(call.canonical, ToolCanonical::Edit | ToolCanonical::Write);
    let starts = starts_agent(call);
    let delegates = delegates || starts;
    if !edits && !delegates {
        return None;
    }
    // With no structured changes, the arguments are what the edit is read
    // from, or the diff the agent printed.
    let from_payload = edits && call.changes.is_empty();
    let keep_input = from_payload || delegates;
    let output = call
        .output
        .as_ref()
        .filter(|output| {
            starts
                || from_payload
                    && status == ItemStatus::Completed
                    && has_hunk_header_line(output)
        })
        .cloned();
    Some(ToolCall {
        name: call.name.clone(),
        canonical: call.canonical,
        title: None,
        kind: None,
        input: call.input.as_ref().filter(|_| keep_input).cloned(),
        input_streaming: call
            .input_streaming
            .as_ref()
            .filter(|_| keep_input)
            .cloned(),
        output,
        images: Vec::new(),
        exit_code: None,
        changes: call.changes.iter().map(outline_change).collect(),
        terminal_ref: None,
        locations: Vec::new(),
        approval: None,
        subagent_ref: None,
        extra: None,
    })
}

/// A change in the form its diff is read from (`fileChangeDiff` in
/// `src/lib/activity/edit.ts`): the agent's own diff, else its hunks, else
/// the text before and after.
fn outline_change(change: &FileChange) -> FileChange {
    let unified = change
        .unified
        .clone()
        .filter(|diff| !diff.trim().is_empty());
    let hunks = if unified.is_none() {
        change.hunks.clone()
    } else {
        Vec::new()
    };
    let whole = unified.is_none() && hunks.is_empty();
    FileChange {
        op: change.op,
        path: change.path.clone(),
        from_path: change.from_path.clone(),
        old: change.old.as_ref().filter(|_| whole).cloned(),
        new: change.new.as_ref().filter(|_| whole).cloned(),
        hunks,
        unified,
    }
}

/// `/^@@ /m.test(text)`: `^` in a multiline JS regex matches at the start of
/// the text and right after each of its four line terminators.
fn has_hunk_header_line(text: &str) -> bool {
    text.split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .any(|line| line.starts_with("@@ "))
}
