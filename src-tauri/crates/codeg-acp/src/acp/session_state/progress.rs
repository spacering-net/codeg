//! What a running turn shows from outside: its live reply, its tool-call
//! progress, and the prompt it is blocked on (read by the delegation broker).

use crate::acp::delegation::types::{
    BlockedKind, BlockedOn, DelegationProgress, StepMark, LAST_STEP_CAP, MAX_STEP_MARKS,
};

use super::{LiveContentBlock, SessionState, ToolCallState, ToolCallStatus};

impl SessionState {
    /// A single-line "what the sub-agent is doing right now" hint, used by the
    /// delegation broker so `get_delegation_status` can prove a running child is
    /// genuinely making progress instead of returning a bare "Running.".
    ///
    /// Reads the still-streaming `live_message` — unlike `last_assistant_text`,
    /// which is only snapshotted at `TurnComplete` and so is empty/stale while a
    /// turn is in flight. Preference order, each reduced to one trimmed line
    /// capped at `max_chars` chars (char-based → never splits a UTF-8 codepoint;
    /// an `…` marks truncation):
    ///
    /// 1. the answer-in-progress — `Text` after the last `ToolCallRef`, mirroring
    ///    the `TurnComplete` answer extraction;
    /// 2. else the latest `Thinking` block (`thinking: …`);
    /// 3. else the most recent tool call's label (`running tool: …`).
    ///
    /// `None` when the turn hasn't produced anything renderable yet.
    pub fn latest_live_reply(&self, max_chars: usize) -> Option<String> {
        let live = self.live_message.as_ref()?;

        // (1) Answer-in-progress: the `Text` after the last tool call.
        //
        // Consecutive text deltas merge into a single block (see
        // `append_text_delta`), so this is almost always ONE block — borrow it
        // and take its last non-empty line without copying a potentially large
        // streaming answer on every poll (this runs under the `SessionState`
        // read lock on the `get_delegation_status` path). Only when the answer
        // is split across multiple `Text` blocks (a `Thinking` block interleaved
        // mid-answer) do we stitch them, which is rare.
        let after_last_tool_call = live
            .content
            .iter()
            .rposition(|b| matches!(b, LiveContentBlock::ToolCallRef { .. }))
            .map(|i| i + 1)
            .unwrap_or(0);
        // Main-thread blocks only (`parent_tool_use_id: None`): a Claude
        // subagent's parented transcript chunks describe the CHILD's work and
        // must not surface as the parent's live reply.
        let mut texts = live.content[after_last_tool_call..]
            .iter()
            .filter_map(|b| match b {
                LiveContentBlock::Text {
                    text,
                    parent_tool_use_id: None,
                } => Some(text.as_str()),
                _ => None,
            });
        match (texts.next(), texts.next()) {
            (None, _) => {}
            (Some(only), None) => {
                if let Some(line) = last_nonempty_line(only) {
                    return Some(truncate_one_line(line, max_chars));
                }
            }
            (Some(first), Some(second)) => {
                let mut joined = String::with_capacity(first.len() + second.len());
                joined.push_str(first);
                joined.push_str(second);
                for rest in texts {
                    joined.push_str(rest);
                }
                if let Some(line) = last_nonempty_line(&joined) {
                    return Some(truncate_one_line(line, max_chars));
                }
            }
        }

        // (2) Latest main-thread thinking block — the agent is reasoning, not
        // silent. Parented (subagent) thinking is excluded for the same
        // reason as (1).
        if let Some(line) = live
            .content
            .iter()
            .rev()
            .find_map(|b| match b {
                LiveContentBlock::Thinking {
                    text,
                    parent_tool_use_id: None,
                } => Some(text.as_str()),
                _ => None,
            })
            .and_then(last_nonempty_line)
        {
            return Some(format!("thinking: {}", truncate_one_line(line, max_chars)));
        }

        // (3) Most recent tool call's label — work is happening in a tool.
        if let Some(label) = live
            .content
            .iter()
            .rev()
            .find_map(|b| match b {
                LiveContentBlock::ToolCallRef { tool_call_id } => Some(tool_call_id.as_str()),
                _ => None,
            })
            .and_then(|id| self.active_tool_calls.get(id))
            .map(|tc| tc.label.trim())
            .filter(|l| !l.is_empty())
        {
            return Some(format!(
                "running tool: {}",
                truncate_one_line(label, max_chars)
            ));
        }

        None
    }

    /// How far the turn in flight has got, as its tool calls show: how many
    /// finished, how the latest [`MAX_STEP_MARKS`] of them ended (in the order
    /// the agent started them), and the latest call's title. `None` while the
    /// turn has called no tool. Read by the delegation broker for a running
    /// child's status report.
    pub fn turn_progress(&self) -> Option<DelegationProgress> {
        let live = self.live_message.as_ref()?;
        let mut steps: u32 = 0;
        let mut marks = std::collections::VecDeque::with_capacity(MAX_STEP_MARKS);
        let mut latest: Option<&ToolCallState> = None;
        for block in &live.content {
            let LiveContentBlock::ToolCallRef { tool_call_id } = block else {
                continue;
            };
            let Some(call) = self.active_tool_calls.get(tool_call_id) else {
                continue;
            };
            latest = Some(call);
            let mark = match call.status {
                ToolCallStatus::Completed => StepMark::Ok,
                ToolCallStatus::Failed => StepMark::Failed,
                ToolCallStatus::Pending | ToolCallStatus::InProgress => continue,
            };
            steps = steps.saturating_add(1);
            if marks.len() == MAX_STEP_MARKS {
                marks.pop_front();
            }
            marks.push_back(mark);
        }
        let latest = latest?;
        let label = latest.label.trim();
        Some(DelegationProgress {
            steps,
            marks: marks.into(),
            last_step: (!label.is_empty()).then(|| truncate_one_line(label, LAST_STEP_CAP)),
        })
    }

    /// [`Self::turn_progress`] while a turn runs, else what the last turn
    /// ended with — a delegation child's progress whichever side of its
    /// `TurnComplete` the broker asks from.
    pub fn delegation_progress(&self) -> Option<DelegationProgress> {
        if self.live_message.is_some() {
            self.turn_progress()
        } else {
            self.last_turn_progress.clone()
        }
    }

    /// The prompt this session is parked on, if any — a permission, an
    /// `ask_user_question`, or a plan approval. `None` means nothing is waiting
    /// on the user.
    ///
    /// Sibling of [`Self::latest_live_reply`] and read on the same
    /// `get_delegation_status` path: for a delegation child, "blocked on the
    /// user" and "working" are indistinguishable from the outside, and only the
    /// former means the parent's poll should stop waiting (#447). Precedence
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
