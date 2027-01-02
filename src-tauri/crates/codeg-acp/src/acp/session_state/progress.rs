//! What a running turn shows from outside: the latest thing it did, and the
//! prompt it is blocked on (read by `acp::collab`).

use crate::acp::delegation::types::{BlockedKind, BlockedOn};
use crate::db::service::pending_question_service;

use super::{LiveContentBlock, SessionState, ToolCallStatus};

impl SessionState {
    /// The title of the tool call the turn in flight made last, finished or
    /// not, as one line of at most `max_chars`. `None` while it has made none.
    pub fn latest_step(&self, max_chars: usize) -> Option<String> {
        let live = self.live_message.as_ref()?;
        let call = live.content.iter().rev().find_map(|block| match block {
            LiveContentBlock::ToolCallRef { tool_call_id } => {
                self.active_tool_calls.get(tool_call_id)
            }
            _ => None,
        })?;
        last_nonempty_line(&call.label).map(|label| truncate_one_line(label, max_chars))
    }

    /// How many tool calls the turn in flight has finished: what the step bar
    /// counts.
    pub(crate) fn finished_steps(&self) -> usize {
        let calls = self.active_tool_calls.values();
        let over = |status: &ToolCallStatus| {
            matches!(status, ToolCallStatus::Completed | ToolCallStatus::Failed)
        };
        calls.filter(|call| over(&call.status)).count()
    }

    /// Whether the agent waits for the user on something it asked by itself. A
    /// question Codeg keeps (`acp::kept_questions`) is waited for by the call
    /// that asked it, if at all.
    pub(crate) fn waits_on_answer(&self) -> bool {
        self.pending_permission.is_some()
            || self.pending_plan_approval.is_some()
            || self
                .pending_question
                .as_ref()
                .is_some_and(|asked| !pending_question_service::is_kept(&asked.question_id))
    }

    /// The prompt this session is parked on, if any — a permission, an
    /// `ask_user_question`, or a plan approval. `None` means nothing is waiting
    /// on the user.
    ///
    /// For an agent another one started, "blocked on the user" and "working"
    /// are indistinguishable from the outside, and only the former needs
    /// somebody to act (#447). Precedence
    /// matches the frontend's: at most one of these surfaces at a time in
    /// practice, and permission is the one agents raise most.
    ///
    /// `title` is a one-line label for whatever needs deciding, capped at
    /// `max_chars`; it can be `None` when the prompt carries no usable text.
    pub fn blocking_prompt(&self, max_chars: usize) -> Option<BlockedOn> {
        if let Some(p) = self.pending_permission.as_ref() {
            // Every producer serializes the ACP `ToolCall` (or mirrors its
            // shape), so `title` is the one field reliably present. Absent /
            // blank degrades to `None` rather than inventing a label.
            let title = p
                .tool_call
                .get("title")
                .and_then(|v| v.as_str())
                .and_then(last_nonempty_line)
                .map(|l| truncate_one_line(l, max_chars));
            return Some(BlockedOn {
                kind: BlockedKind::Permission,
                request_id: p.request_id.clone(),
                title,
            });
        }
        if let Some(q) = self.pending_question.as_ref() {
            let title = q
                .questions
                .first()
                .map(|first| first.question.as_str())
                .and_then(last_nonempty_line)
                .map(|l| truncate_one_line(l, max_chars));
            return Some(BlockedOn {
                kind: BlockedKind::Question,
                request_id: q.question_id.clone(),
                title,
            });
        }
        if let Some(a) = self.pending_plan_approval.as_ref() {
            // The plan's FIRST line is its heading; the last line would be
            // whatever the plan trails off with, which reads as nonsense here.
            let title = a
                .plan_markdown
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(|l| truncate_one_line(l, max_chars));
            return Some(BlockedOn {
                kind: BlockedKind::PlanApproval,
                request_id: a.approval_id.clone(),
                title,
            });
        }
        None
    }
}

/// Last non-empty line of `s`, trimmed. `None` if every line is blank.
fn last_nonempty_line(s: &str) -> Option<&str> {
    s.lines().map(str::trim).rev().find(|l| !l.is_empty())
}

/// Cap `line` at `max_chars` characters, appending `…` when truncated. Operates
/// on `char`s so multi-byte text never splits mid-codepoint. Expects an
/// already single, trimmed line (see [`last_nonempty_line`]). Single-pass: takes
/// at most `max_chars + 1` chars total, so a huge (e.g. MB) input line never
/// triggers a second full scan to decide whether to mark truncation.
fn truncate_one_line(line: &str, max_chars: usize) -> String {
    let mut chars = line.chars();
    let mut out: String = (&mut chars).take(max_chars).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}
