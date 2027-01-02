//! [`Transcript`]: the single reducer of a session's normalized event stream
//! (DESIGN §2.3, §2.4, §16.1, §16.8). Drivers, the TurnController and the
//! RequestBroker publish `codeg_protocol::agent::AgentEvent`s; this turns them
//! into the items, turns, open requests and session view every consumer reads,
//! and cuts the tail-windowed snapshot clients load. Nothing here knows a
//! provider: items of several segments, instances and kinds coexist, and a
//! `segment_boundary` is an ordinary item.
//!
//! # Rules per event
//!
//! - `item.upsert` is idempotent by id: the first sighting appends in arrival
//!   order (a completion with no earlier start is a first sighting, §16.1), a
//!   later one replaces the item where it stands. An upsert carrying
//!   `retracted` retracts.
//! - `item.append_text` appends only when the channel's stored length in
//!   UTF-8 bytes equals `from`. Otherwise the delta is dropped and the item is
//!   flagged for a resync ([`Transcript::needs_resync`]); while flagged, every
//!   later delta of the item is dropped too, even one whose `from` matches,
//!   and only its next upsert clears the flag: text is never corrupted. `text`
//!   is the `text` of assistant text, reasoning and plans; `input` a tool
//!   call's `input_streaming`. A delta for an item never upserted is dropped
//!   (there is nothing to append to).
//! - `item.append_output` appends to or replaces a tool call's output.
//! - `item.close` sets the status. `retracted` removes the item and, in the
//!   same step, everything that depends on it: items nested under it
//!   (`parent_id`, recursively), the subagent a removed tool call started
//!   (`subagent_ref`) and background tasks a removed tool call started
//!   (`tool_call`). The dependents go even when the item itself was never
//!   seen.
//! - `item.rebind{from, to}` moves the id and every reference to it
//!   (`parent_id`, `subagent_ref`, a background task's `tool_call`, an open
//!   request's `item_id`) in one step. An unknown `from` is a no-op. When `to`
//!   is already present the two merge: the content changed last wins, at the
//!   earlier of the two places, so replaying a stream that rebinds is stable.
//! - `turn.started` adds the turn, or reopens it for a new attempt.
//!   `turn.completed` records how it ended (its `failure` included) and closes
//!   the turn's items still `pending` / `in_progress`: `cancelled` after a
//!   cancel or a superseded turn, else `completed`. Work that outlives its turn
//!   (background tasks, delegations, subagents) keeps its status; its producer
//!   closes it.
//! - `session.patch` applies onto the [`SessionView`]: an absent field leaves
//!   the value, `null` clears a clearable one.
//! - `thread.reset` drops every item and turn. `thread.truncate` drops the
//!   item and every item that arrived after it, then reconciles the turns
//!   with what survives: a turn keeps its summary while any of its items is
//!   left, a turn whose items all went is dropped, and a turn that never had
//!   items stays only if it isn't after the cut item's turn.
//! - `request.open` adds the request (or replaces one with the same id) in
//!   opening order; `request.resolved` / `request.withdrawn` remove it and
//!   record how it ended in a bounded log ([`Transcript::resolution`]). Either
//!   for an id that isn't open is a no-op. Withdrawing a destroyed or replaced
//!   session's requests is the broker's job; the reducer only applies it.
//! - `unknown` (and any event type this build doesn't know) is ignored.
//!
//! [`Transcript::seed`] is the one change that is no event: the
//! conversation's saved history replaces the items and turns, but for what
//! changed since it was read, and takes a `seq` of its own that is never sent
//! (`driver::shell::history`).
//!
//! # Tool approvals
//!
//! A tool approval (`approval` with subject `tool`) naming a tool call is
//! projected onto the call's `approval` (§16.1): opening it sets the call's
//! approval to that request, open; resolving it records the option chosen
//! (its id, label and intent), who answered and when; a decline records who
//! and when with no option; a withdrawal records only when. One call can be
//! asked several times in a row: the latest request owns `approval`, and an
//! answer to an older one never overwrites it. An upsert of the call that
//! carries no approval keeps the projected one; one that carries an approval
//! replaces it, the producer's word being the item's whole state. A call
//! first seen while a tool approval naming it is open picks that approval up.
//! Approval changes are not content changes: they never decide which side of
//! a rebind merge wins. The merged call keeps the content changed last and
//! the approval of the newest request naming either id, and the request, now
//! naming the merged id, still owns it, so its answer lands.
//!
//! # Turns and the window
//!
//! An item counts with the turn its `turn_id` names, or else with the turn
//! that was the latest when it first arrived. When the first turn appears,
//! every item before it that names no turn is counted with it (an item that
//! names a turn not known yet waits for that turn). A snapshot carries the
//! most recent turns and the items counting with them, in arrival order: at
//! most [`TRANSCRIPT_TAIL_TURNS`], and fewer once they hold [`WINDOW_ITEMS`]
//! steps or [`WINDOW_BYTES`], pictures included, but always all of the last
//! one. [`Transcript::previous_page`] walks back the same way from an
//! [`OlderCursor`], [`Transcript::older_page`] by as many turns as it is asked
//! for. The cursor's fingerprint covers the earlier turns'
//! ids, their never-reused numbers and how often a truncation took items out
//! of each, so a cursor taken before a reset (even one rebuilt with the same
//! turn ids) or before a truncation reaching into those turns reads as
//! [`StaleCursor`], while turns added after the window leave it valid. The
//! same offset-plus-fingerprint rule as the conversation detail window
//! (`commands::turn_window`), counted in logical turns.
//!
//! A client that lost touch with the events has most of its window already:
//! [`Transcript::snapshot_since`] gives it the items and turns whose `seq`
//! moved since and the ids that went, and the whole window after anything
//! those don't tell (a seed, a reset, a truncation).
//!
//! # Wire budget
//!
//! The reducer keeps every item whole. Cutting a snapshot or a page spends
//! a tool-payload budget (`MAX_SNAPSHOT_TOOL_PAYLOAD_BYTES`, #380): newest
//! calls first, the conversation's own before the ones nested in a card (a
//! sub-agent's steps never cost the turn around it its payload), and once it
//! is spent the finished calls further back lose their bulky payload (input,
//! streamed input, output, file changes, locations, `extra`), but for what the
//! outline keeps of a call. In-flight calls and every call's images are counted
//! but never trimmed. The trimmed calls are listed in the snapshot's or page's
//! `trimmed`, and [`Transcript::whole_items`] gives them back, by the same
//! budget.
//!
//! # Outline
//!
//! [`Transcript::outline`] is every turn before a cursor, its items cut down
//! to what the message navigator lists (see `outline`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{
    AgentEvent, AnswerOrigin, ApprovalSubject, CancelCause, EventEnvelope, FileChange, Image,
    Item, ItemBody, ItemId, ItemStatus, OlderCursor, Request, RequestAnswer, RequestId,
    RequestPayload, SessionPatch, SessionView, SnapshotChanges, SnapshotSince, StopReason,
    TextChannel, ToolApproval, ToolCall, TranscriptItems, TranscriptPage, TranscriptSnapshot,
    TurnId, TurnSummary, UserBlock, TRANSCRIPT_TAIL_TURNS,
};

use crate::acp::event_stream::{json_str_len, opt_json_size, opt_str_size};

use super::{background_keepalive_max_age, MAX_SNAPSHOT_TOOL_PAYLOAD_BYTES};

mod outline;

/// How many settled requests [`Transcript::resolution`] remembers.
const MAX_RESOLUTIONS: usize = 64;

/// The most turns one older page carries, whatever a client asks for.
const MAX_PAGE_TURNS: usize = 500;

/// How many items of the conversation's own (a sub-agent's steps aside) a
/// window holds before it starts at a later turn than
/// [`TRANSCRIPT_TAIL_TURNS`] says: a turn is a prompt and everything done for
/// it, which can be hundreds of steps.
const WINDOW_ITEMS: usize = 400;

/// How many bytes of text, tool payload and pictures it holds before it does.
const WINDOW_BYTES: usize = 4 * 1024 * 1024;

/// FNV-1a 64-bit offset basis / prime (public-domain constants), as in
/// `commands::turn_window`.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// How a request that is no longer open ended.
#[derive(Debug, Clone, PartialEq)]
pub enum RequestResolution {
    /// Its answer took effect.
    Resolved {
        answer: RequestAnswer,
        origin: Option<AnswerOrigin>,
    },
    /// It went away unanswered.
    Withdrawn { cause: CancelCause },
}

/// An [`OlderCursor`] whose turns changed since it was handed out (a reset, a
/// truncation): the client reloads the snapshot.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the transcript changed before turn {before}; reload the snapshot")]
pub struct StaleCursor {
    pub before: u32,
}

/// One item and what the reducer keeps about it.
#[derive(Debug, Clone)]
struct Entry {
    item: Item,
    /// The turn it counts with ([`TurnEntry::no`]); `None` before the first
    /// turn.
    turn: Option<u64>,
    /// A delta didn't line up with the stored text; cleared by the next
    /// upsert.
    needs_resync: bool,
    /// When it last changed (the background-work keep-alive).
    touched_at: DateTime<Utc>,
    /// The `seq` it last changed at in any way, approvals and references
    /// included: what a history read before it misses ([`Transcript::seed`]),
    /// and a client that heard nothing since ([`Transcript::snapshot_since`]).
    seq: u64,
    /// The reducer's change counter at its last content change (approvals
    /// aside): the later side wins a rebind merge.
    rev: u64,
    /// The counter when the request owning the tool call's approval opened,
    /// or when an upsert carrying an approval arrived: the newer approval
    /// survives a rebind merge.
    approval_rev: u64,
}

#[derive(Debug, Clone)]
struct TurnEntry {
    /// Increases with every turn added, never reused (a reset included).
    no: u64,
    /// How many truncations took items out of the turn and kept it.
    rewrites: u64,
    /// The `seq` it last started or completed at.
    seq: u64,
    summary: TurnSummary,
}

/// The reduced state of one session's event stream. See the module docs.
#[derive(Debug, Clone, Default)]
pub struct Transcript {
    seq: u64,
    items: Vec<Entry>,
    /// Item id → its place in `items`.
    index: HashMap<ItemId, usize>,
    /// The items a turn's end may have to close: those still `pending` or
    /// `in_progress` that don't outlive it. With `early`, what keeps a turn's
    /// start and end from walking all the items; both may hold ids of items
    /// removed since.
    open: HashSet<ItemId>,
    /// The items that name a turn which isn't here yet.
    early: HashSet<ItemId>,
    /// The items removed and not back since the last seed, and the `seq`
    /// they went at: a history read before it still has them.
    gone: HashMap<ItemId, u64>,
    /// The `seq` of the last seed, reset or truncation: a client that has the
    /// transcript from before it can't be told what changed.
    rebuilt_at: u64,
    /// Oldest first, so in increasing [`TurnEntry::no`].
    turns: Vec<TurnEntry>,
    next_turn_no: u64,
    rev: u64,
    session: SessionView,
    open_requests: Vec<Request>,
    /// The counter when each open request opened.
    request_revs: HashMap<RequestId, u64>,
    resolutions: VecDeque<(RequestId, RequestResolution)>,
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply one published event, stamped with the current time.
    pub fn apply(&mut self, envelope: &EventEnvelope) {
        self.apply_event(envelope.seq, &envelope.event, Utc::now());
    }

    /// Apply `event`, published at `seq`; `now` stamps what it changes.
    pub fn apply_event(&mut self, seq: u64, event: &AgentEvent, now: DateTime<Utc>) {
        self.seq = seq;
        match event {
            AgentEvent::ItemUpsert { item } => self.upsert(item, now),
            AgentEvent::ItemAppendText {
                item_id,
                channel,
                from,
                text,
            } => self.append_text(item_id, *channel, *from, text, now),
            AgentEvent::ItemAppendOutput {
                item_id,
                text,
                replace,
            } => self.append_output(item_id, text, *replace, now),
            AgentEvent::ItemClose { item_id, status } => self.close(item_id, *status, now),
            AgentEvent::ItemRebind { from, to } => self.rebind(from, to),
            AgentEvent::TurnStarted {
                turn_id,
                attempt,
                origin,
            } => self.turn_started(TurnSummary {
                turn_id: turn_id.clone(),
                attempt: *attempt,
                origin: *origin,
                stop_reason: None,
                failure: None,
            }),
            AgentEvent::TurnCompleted {
                turn_id,
                attempt,
                origin,
                stop_reason,
                failure,
            } => self.turn_completed(
                TurnSummary {
                    turn_id: turn_id.clone(),
                    attempt: *attempt,
                    origin: *origin,
                    stop_reason: Some(*stop_reason),
                    failure: failure.clone(),
                },
                now,
            ),
            AgentEvent::SessionPatch { patch } => apply_session_patch(&mut self.session, patch),
            AgentEvent::ThreadReset => self.reset(),
            AgentEvent::ThreadTruncate { item_id } => self.truncate(item_id),
            AgentEvent::RequestOpen { request } => self.open_request(request),
            AgentEvent::RequestResolved {
                request_id,
                answer,
                origin,
            } => self.settle_request(
                request_id,
                RequestResolution::Resolved {
                    answer: answer.clone(),
                    origin: origin.clone(),
                },
                now,
            ),
            AgentEvent::RequestWithdrawn { request_id, cause } => self.settle_request(
                request_id,
                RequestResolution::Withdrawn { cause: *cause },
                now,
            ),
            // `AgentEvent::Unknown`, and any event type this build doesn't know.
            _ => {}
        }
    }

    /// Put `history` (a transcript of its own, replayed from the saved
    /// conversation) in place of the items and turns. Open requests, settled
    /// ones and the session view stay, and an open tool approval shows on its
    /// call again. This takes one `seq`: a client that applied everything
    /// before it finds the next event past a gap and loads the snapshot.
    ///
    /// `since` is the [`seq`](Self::seq) from before the history was read,
    /// which may miss what was published after it:
    ///
    /// - an item changed since wins over the history's, in its place and its
    ///   turn; one the history lacks goes to the end, counted with the
    ///   history's version of its turn;
    /// - a turn changed since wins over the history's (the one of the same
    ///   id, or holding the same items: a live turn's id is not the one
    ///   history gives it), or is added;
    /// - what was removed since stays out, with the turns that empties.
    ///
    /// Everything up to `since` goes. The turns get numbers no earlier turn
    /// here had, so cursors handed out before are stale. Work the history
    /// left `in_progress` counts as last touched when it was saved, not now.
    pub fn seed(&mut self, history: Transcript, since: u64) {
        self.seq += 1;
        self.rebuilt_at = self.seq;
        let offset = self.next_turn_no;
        self.next_turn_no += history.next_turn_no;
        // Both sides counted their changes from the start, and the later one
        // wins a rebind merge: what is kept comes after all of the history's,
        // in its own order, and what follows after that.
        let ahead = history.rev;
        self.rev += ahead;
        for rev in self.request_revs.values_mut() {
            *rev += ahead;
        }
        let live_turns = std::mem::replace(&mut self.turns, history.turns);
        for turn in &mut self.turns {
            turn.no += offset;
            turn.seq = self.seq;
        }
        let mut live_items = std::mem::replace(&mut self.items, history.items);
        for entry in &mut live_items {
            entry.rev += ahead;
            // 0: it never had an approval.
            if entry.approval_rev > 0 {
                entry.approval_rev += ahead;
            }
        }
        for entry in &mut self.items {
            entry.turn = entry.turn.map(|no| no + offset);
            entry.touched_at = entry.item.at.unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
            entry.seq = self.seq;
        }
        self.leave_out_gone(since);
        self.reindex();
        self.keep_changed(live_items, live_turns, since);
        self.retrack();
        let asked: Vec<usize> = self
            .open_requests
            .iter()
            .filter_map(|request| self.approval_target(request))
            .collect();
        for pos in asked {
            self.project_open_approval(pos);
        }
    }

    /// [`Self::seed`]: drop the seeded items removed after `since`, and the
    /// turns that empties.
    fn leave_out_gone(&mut self, since: u64) {
        let mut gone = std::mem::take(&mut self.gone);
        gone.retain(|_, at| *at > since);
        if gone.is_empty() {
            return;
        }
        let had = self.items_per_turn();
        self.items.retain(|entry| !gone.contains_key(&entry.item.id));
        let has = self.items_per_turn();
        self.turns
            .retain(|turn| has.contains_key(&turn.no) || !had.contains_key(&turn.no));
    }

    /// [`Self::seed`]: put what changed after `since` among the replaced
    /// `items` and `turns` back on top of the seeded ones.
    fn keep_changed(&mut self, items: Vec<Entry>, turns: Vec<TurnEntry>, since: u64) {
        let live_ids: HashSet<TurnId> = turns
            .iter()
            .map(|turn| turn.summary.turn_id.clone())
            .collect();
        // The number of a replaced turn → the turn it is now.
        let mut now: HashMap<u64, u64> = turns
            .iter()
            .filter_map(|turn| {
                let index = self.turn_index(&turn.summary.turn_id)?;
                Some((turn.no, self.turns[index].no))
            })
            .collect();
        for entry in &items {
            let seeded = self
                .index
                .get(&entry.item.id)
                .and_then(|&pos| self.items[pos].turn);
            if let (Some(live), Some(seeded)) = (entry.turn, seeded) {
                now.entry(live).or_insert(seeded);
            }
        }
        for turn in turns {
            if turn.seq <= since {
                continue;
            }
            let counterpart = now
                .get(&turn.no)
                .and_then(|no| self.turns.iter().position(|seeded| seeded.no == *no));
            let Some(index) = counterpart else {
                let no = self.next_turn_no;
                self.next_turn_no += 1;
                now.insert(turn.no, no);
                self.turns.push(TurnEntry { no, ..turn });
                continue;
            };
            let turn_id = turn.summary.turn_id.clone();
            let seeded = std::mem::replace(&mut self.turns[index].summary, turn.summary);
            for entry in &mut self.items {
                if entry.item.turn_id.as_ref() == Some(&seeded.turn_id) {
                    entry.item.turn_id = Some(turn_id.clone());
                }
            }
        }
        let last = self.turns.last().map(|turn| turn.no);
        for mut entry in items {
            if entry.seq <= since {
                continue;
            }
            if let Some(pos) = self.index.get(&entry.item.id).copied() {
                let seeded = &mut self.items[pos];
                entry.turn = seeded.turn;
                entry.item.turn_id = seeded.item.turn_id.clone();
                // As for an upsert: no approval of its own keeps the known one.
                let known = tool_approval_slot(&mut seeded.item).and_then(Option::take);
                let slot = tool_approval_slot(&mut entry.item);
                if let Some(slot) = slot.filter(|slot| slot.is_none()) {
                    *slot = known;
                    entry.approval_rev = seeded.approval_rev;
                }
                *seeded = entry;
                continue;
            }
            let turn = entry.turn.and_then(|no| now.get(&no).copied());
            let named = entry.item.turn_id.as_ref();
            if named.is_some_and(|turn_id| live_ids.contains(turn_id)) {
                entry.item.turn_id = self
                    .turns
                    .iter()
                    .find(|seeded| Some(seeded.no) == turn)
                    .map(|seeded| seeded.summary.turn_id.clone());
            }
            entry.turn = turn.or(last);
            self.index.insert(entry.item.id.clone(), self.items.len());
            self.items.push(entry);
        }
    }

    /// The `seq` of the last event applied.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Neither items nor turns.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.turns.is_empty()
    }

    /// Every item, in transcript order.
    pub fn items(&self) -> impl Iterator<Item = &Item> {
        self.items.iter().map(|entry| &entry.item)
    }

    pub fn item(&self, id: &ItemId) -> Option<&Item> {
        self.index.get(id).map(|&pos| &self.items[pos].item)
    }

    /// A delta for this item didn't line up with its stored text and was
    /// dropped; later deltas are dropped too until its next upsert brings it
    /// back in step.
    pub fn needs_resync(&self, id: &ItemId) -> bool {
        self.index
            .get(id)
            .is_some_and(|&pos| self.items[pos].needs_resync)
    }

    /// Every turn, oldest first.
    pub fn turns(&self) -> impl Iterator<Item = &TurnSummary> {
        self.turns.iter().map(|turn| &turn.summary)
    }

    /// The latest turn while it runs.
    pub fn current_turn(&self) -> Option<&TurnSummary> {
        self.turns
            .last()
            .map(|turn| &turn.summary)
            .filter(|summary| summary.is_running())
    }

    /// Where the turn item `id` counts with stands, counted from the first as
    /// [`OlderCursor::before`] counts: a window shows the item once its
    /// `older` names no more turns than this.
    pub fn turn_index_of(&self, id: &ItemId) -> Option<u32> {
        let pos = *self.index.get(id)?;
        u32::try_from(self.membership(&self.items[pos])).ok()
    }

    pub fn session(&self) -> &SessionView {
        &self.session
    }

    /// The open requests, oldest first.
    pub fn open_requests(&self) -> &[Request] {
        &self.open_requests
    }

    /// How a recently settled request ended, while the bounded log still
    /// holds it (late UI reconciliation).
    pub fn resolution(&self, request_id: &RequestId) -> Option<&RequestResolution> {
        self.resolutions
            .iter()
            .rev()
            .find(|(id, _)| id == request_id)
            .map(|(_, resolution)| resolution)
    }

    /// Whether background work the agent left running is still outstanding:
    /// a `background_task` item `in_progress` that changed, or whose output
    /// file was written, within [`background_keepalive_max_age`] of `now`.
    /// The window means a task whose end never arrives stops pinning the
    /// connection once it goes quiet, as with `SessionState`.
    pub fn has_active_background_work(&self, now: DateTime<Utc>) -> bool {
        let max_age = background_keepalive_max_age();
        self.items.iter().any(|entry| {
            let ItemBody::BackgroundTask { output_path, .. } = &entry.item.body else {
                return false;
            };
            entry.item.status == ItemStatus::InProgress
                && (now.signed_duration_since(entry.touched_at) < max_age
                    || output_path
                        .as_deref()
                        .and_then(output_modified_at)
                        .is_some_and(|at| now.signed_duration_since(at) < max_age))
        })
    }

    /// The latest turn's answer: its main-thread (`parent_id`-less) assistant
    /// text after its last main-thread tool call, joined, capped at
    /// `max_chars` characters (`…` marks a cut). `None` when that is blank,
    /// so a turn that ended on a tool call never hands back an earlier turn's
    /// answer. With no turns yet, the whole transcript is the turn.
    pub fn latest_assistant_text(&self, max_chars: usize) -> Option<String> {
        let last = self.turns.last();
        let main_thread: Vec<&Item> = self
            .items
            .iter()
            .filter(|entry| last.is_none_or(|turn| counts_with(entry, turn)))
            .map(|entry| &entry.item)
            .filter(|item| item.parent_id.is_none())
            .collect();
        let after_last_tool = main_thread
            .iter()
            .rposition(|item| matches!(item.body, ItemBody::ToolCall(_)))
            .map_or(0, |pos| pos + 1);
        let answer: String = main_thread[after_last_tool..]
            .iter()
            .filter_map(|item| match &item.body {
                ItemBody::AssistantText { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        if answer.trim().is_empty() {
            return None;
        }
        Some(truncate_chars(&answer, max_chars))
    }

    /// What a client loads: the most recent turns, as many as a window holds
    /// (module docs).
    pub fn snapshot(&self) -> TranscriptSnapshot {
        self.snapshot_from(self.window_start(self.turns.len()))
    }

    /// A snapshot of the most recent `tail_turns` turns (at least one) and
    /// the items counting with them, within the wire budget.
    pub fn snapshot_with_tail(&self, tail_turns: usize) -> TranscriptSnapshot {
        self.snapshot_from(self.turns.len().saturating_sub(tail_turns.max(1)))
    }

    fn snapshot_from(&self, first: usize) -> TranscriptSnapshot {
        let (items, trimmed) = within_budget(self.items_in(first..usize::MAX));
        TranscriptSnapshot {
            seq: self.seq,
            turns: self.turn_summaries(first, self.turns.len()),
            items,
            trimmed,
            open_requests: self.open_requests.clone(),
            session: self.session.clone(),
            older: self.cursor_before(first),
            changes: None,
        }
    }

    /// What a client that has the transcript as `since` says is missing: the
    /// items and turns of its window that changed after `since.seq`, within
    /// the wire budget, and how they fit in. [`Self::snapshot`] when that
    /// can't be told (the transcript was seeded, reset or cut back since, or
    /// the client's window or `seq` isn't one of this transcript) or is more
    /// than a window.
    pub fn snapshot_since(&self, since: &SnapshotSince) -> TranscriptSnapshot {
        self.changed_since(since).unwrap_or_else(|| self.snapshot())
    }

    fn changed_since(&self, since: &SnapshotSince) -> Option<TranscriptSnapshot> {
        if since.seq < self.rebuilt_at || since.seq > self.seq {
            return None;
        }
        let first = match &since.older {
            Some(cursor) => self.turns_before(cursor).ok()?,
            None => 0,
        };
        let window = &self.turns[first..];
        let turns: Vec<TurnSummary> = window
            .iter()
            .filter(|turn| turn.seq > since.seq)
            .map(|turn| turn.summary.clone())
            .collect();
        if turns.len() > TRANSCRIPT_TAIL_TURNS {
            return None;
        }
        let mut removed: Vec<ItemId> = self
            .gone
            .iter()
            .filter(|(_, at)| **at > since.seq)
            .map(|(id, _)| id.clone())
            .collect();
        let mut at = Vec::new();
        let mut changed = Vec::new();
        let mut count = 0u32;
        for entry in &self.items {
            // The client may have more of one that is out of step than is here.
            let told = entry.seq > since.seq || entry.needs_resync;
            if self.membership(entry) < first {
                // It may have counted with a turn of the window until now.
                if told {
                    removed.push(entry.item.id.clone());
                }
                continue;
            }
            if told {
                at.push(count);
                changed.push(&entry.item);
            }
            count += 1;
        }
        let (items, trimmed) = within_budget(changed);
        Some(TranscriptSnapshot {
            seq: self.seq,
            turns,
            items,
            trimmed,
            open_requests: self.open_requests.clone(),
            session: self.session.clone(),
            older: self.cursor_before(first),
            changes: Some(SnapshotChanges {
                at,
                items: count,
                turns: u32::try_from(window.len()).unwrap_or(u32::MAX),
                removed,
            }),
        })
    }

    /// The turns before `cursor`, as many as a window holds, and their items,
    /// within the wire budget.
    pub fn previous_page(&self, cursor: &OlderCursor) -> Result<TranscriptPage, StaleCursor> {
        let before = self.turns_before(cursor)?;
        Ok(self.page(self.window_start(before), before))
    }

    /// The `limit` turns (1 to 500) before `cursor`, and their items, within
    /// the wire budget.
    pub fn older_page(
        &self,
        cursor: &OlderCursor,
        limit: usize,
    ) -> Result<TranscriptPage, StaleCursor> {
        let before = self.turns_before(cursor)?;
        let first = before.saturating_sub(limit.clamp(1, MAX_PAGE_TURNS));
        Ok(self.page(first, before))
    }

    fn page(&self, first: usize, before: usize) -> TranscriptPage {
        let (items, trimmed) = within_budget(self.items_in(first..before));
        TranscriptPage {
            seq: self.seq,
            turns: self.turn_summaries(first, before),
            items,
            trimmed,
            older: self.cursor_before(first),
        }
    }

    /// The first turn of the window that ends before turn `end`.
    fn window_start(&self, end: usize) -> usize {
        let earliest = end.saturating_sub(TRANSCRIPT_TAIL_TURNS);
        let mut first = earliest;
        // How many items and bytes each turn has, as far as they are counted,
        // and those from `first` on together.
        let mut held = vec![(0usize, 0usize); end - earliest];
        let (mut items, mut bytes) = (0usize, 0usize);
        for entry in self.items.iter().rev() {
            let turn = self.membership(entry);
            if turn < first || turn >= end {
                continue;
            }
            let count = usize::from(entry.item.parent_id.is_none());
            let size = item_bytes(&entry.item);
            let of_turn = &mut held[turn - earliest];
            of_turn.0 += count;
            of_turn.1 = of_turn.1.saturating_add(size);
            items += count;
            bytes = bytes.saturating_add(size);
            while first + 1 < end && (items > WINDOW_ITEMS || bytes > WINDOW_BYTES) {
                let (count, size) = held[first - earliest];
                items -= count;
                bytes = bytes.saturating_sub(size);
                first += 1;
            }
        }
        first
    }

    /// The items `ids` name, whole and in that order, until the wire budget is
    /// spent (always one), and the ids that are left to ask for again. An id
    /// among neither isn't here any more.
    pub fn whole_items(&self, ids: &[ItemId]) -> TranscriptItems {
        let mut answer = TranscriptItems::default();
        let mut spent = 0usize;
        for id in ids {
            let Some(item) = self.item(id) else {
                continue;
            };
            if spent >= MAX_SNAPSHOT_TOOL_PAYLOAD_BYTES {
                answer.rest.push(id.clone());
                continue;
            }
            spent = spent.saturating_add(item_bytes(item));
            answer.items.push(item.clone());
        }
        answer
    }

    /// How many turns `cursor` names, while they are the ones it was handed
    /// out for.
    fn turns_before(&self, cursor: &OlderCursor) -> Result<usize, StaleCursor> {
        let before = cursor.before as usize;
        let fresh = before <= self.turns.len()
            && prefix_fingerprint(&self.turns[..before]) == cursor.prefix_hash;
        if fresh {
            Ok(before)
        } else {
            Err(StaleCursor {
                before: cursor.before,
            })
        }
    }

    fn next_rev(&mut self) -> u64 {
        self.rev += 1;
        self.rev
    }

    fn turn_index(&self, turn_id: &TurnId) -> Option<usize> {
        self.turns
            .iter()
            .rposition(|turn| &turn.summary.turn_id == turn_id)
    }

    fn reindex(&mut self) {
        self.index = self
            .items
            .iter()
            .enumerate()
            .map(|(pos, entry)| (entry.item.id.clone(), pos))
            .collect();
    }

    /// Keep `open` and `early` right about the item at `pos`, whose id, status
    /// or turn may have changed.
    fn track(&mut self, pos: usize) {
        let item = &self.items[pos].item;
        let waits = item
            .turn_id
            .as_ref()
            .is_some_and(|turn_id| self.turn_index(turn_id).is_none());
        if ends_with_turn(item) {
            self.open.insert(item.id.clone());
        } else {
            self.open.remove(&item.id);
        }
        if waits {
            self.early.insert(item.id.clone());
        } else {
            self.early.remove(&item.id);
        }
    }

    /// [`Self::track`] every item, after the items and turns were replaced.
    fn retrack(&mut self) {
        let turns: HashSet<&TurnId> = self
            .turns
            .iter()
            .map(|turn| &turn.summary.turn_id)
            .collect();
        self.open.clear();
        self.early.clear();
        for entry in &self.items {
            let item = &entry.item;
            if ends_with_turn(item) {
                self.open.insert(item.id.clone());
            }
            if item.turn_id.as_ref().is_some_and(|id| !turns.contains(id)) {
                self.early.insert(item.id.clone());
            }
        }
    }

    fn upsert(&mut self, item: &Item, now: DateTime<Utc>) {
        if item.status == ItemStatus::Retracted {
            self.retract(&item.id);
            return;
        }
        let named_turn = item
            .turn_id
            .as_ref()
            .and_then(|id| self.turn_index(id))
            .map(|index| self.turns[index].no);
        let rev = self.next_rev();
        let pos = match self.index.get(&item.id).copied() {
            Some(pos) => {
                let entry = &mut self.items[pos];
                // No approval on the upsert: the projected one stays.
                let projected = tool_approval_slot(&mut entry.item).and_then(Option::take);
                entry.item = item.clone();
                if tool_approval(&entry.item).is_some() {
                    entry.approval_rev = rev;
                }
                let slot = tool_approval_slot(&mut entry.item);
                if let Some(slot) = slot.filter(|slot| slot.is_none()) {
                    *slot = projected;
                }
                if named_turn.is_some() {
                    entry.turn = named_turn;
                }
                entry.needs_resync = false;
                entry.touched_at = now;
                entry.seq = self.seq;
                entry.rev = rev;
                pos
            }
            None => {
                let turn = named_turn.or_else(|| self.turns.last().map(|turn| turn.no));
                let pos = self.items.len();
                let approval_rev = if tool_approval(item).is_some() { rev } else { 0 };
                self.gone.remove(&item.id);
                self.index.insert(item.id.clone(), pos);
                self.items.push(Entry {
                    item: item.clone(),
                    turn,
                    needs_resync: false,
                    touched_at: now,
                    seq: self.seq,
                    rev,
                    approval_rev,
                });
                pos
            }
        };
        self.track(pos);
        self.project_open_approval(pos);
    }

    fn append_text(
        &mut self,
        item_id: &ItemId,
        channel: TextChannel,
        from: u64,
        text: &str,
        now: DateTime<Utc>,
    ) {
        let Some(pos) = self.index.get(item_id).copied() else {
            return;
        };
        // Out of step: only the next upsert brings the item back.
        if self.items[pos].needs_resync {
            return;
        }
        let rev = self.next_rev();
        let entry = &mut self.items[pos];
        let appended = match (channel, &mut entry.item.body) {
            (
                TextChannel::Text,
                ItemBody::AssistantText { text: current }
                | ItemBody::Reasoning { text: current }
                | ItemBody::Plan { text: current },
            ) => append_at(current, from, text),
            (TextChannel::Input, ItemBody::ToolCall(call)) => {
                let len = call.input_streaming.as_ref().map_or(0, String::len);
                if len as u64 == from {
                    call.input_streaming
                        .get_or_insert_with(String::new)
                        .push_str(text);
                    true
                } else {
                    false
                }
            }
            _ => false,
        };
        if appended {
            entry.touched_at = now;
            entry.seq = self.seq;
            entry.rev = rev;
        } else {
            entry.needs_resync = true;
        }
    }

    fn append_output(&mut self, item_id: &ItemId, text: &str, replace: bool, now: DateTime<Utc>) {
        let Some(pos) = self.index.get(item_id).copied() else {
            return;
        };
        let rev = self.next_rev();
        let entry = &mut self.items[pos];
        let ItemBody::ToolCall(call) = &mut entry.item.body else {
            return;
        };
        if replace {
            call.output = Some(text.to_owned());
        } else {
            call.output.get_or_insert_with(String::new).push_str(text);
        }
        entry.touched_at = now;
        entry.seq = self.seq;
        entry.rev = rev;
    }

    fn close(&mut self, item_id: &ItemId, status: ItemStatus, now: DateTime<Utc>) {
        if status == ItemStatus::Retracted {
            self.retract(item_id);
            return;
        }
        let Some(pos) = self.index.get(item_id).copied() else {
            return;
        };
        let rev = self.next_rev();
        let entry = &mut self.items[pos];
        entry.item.status = status;
        entry.touched_at = now;
        entry.seq = self.seq;
        entry.rev = rev;
        self.track(pos);
    }

    /// Remove `item_id` and everything that depends on it (module docs). The
    /// traversal starts from the id whether or not the item itself is here,
    /// so the dependents of an item never seen go too.
    fn retract(&mut self, item_id: &ItemId) {
        let mut gone = HashSet::from([item_id.clone()]);
        loop {
            let known = gone.len();
            for entry in &self.items {
                let item = &entry.item;
                if gone.contains(&item.id) {
                    if let ItemBody::ToolCall(call) = &item.body {
                        if let Some(subagent) = &call.subagent_ref {
                            gone.insert(subagent.clone());
                        }
                    }
                    continue;
                }
                let nested = item
                    .parent_id
                    .as_ref()
                    .is_some_and(|parent| gone.contains(parent));
                let started = matches!(
                    &item.body,
                    ItemBody::BackgroundTask { tool_call: Some(call), .. } if gone.contains(call)
                );
                if nested || started {
                    gone.insert(item.id.clone());
                }
            }
            if gone.len() == known {
                break;
            }
        }
        let count = self.items.len();
        self.items.retain(|entry| !gone.contains(&entry.item.id));
        if self.items.len() != count {
            self.reindex();
        }
        let seq = self.seq;
        self.gone.extend(gone.into_iter().map(|id| (id, seq)));
    }

    fn rebind(&mut self, from: &ItemId, to: &ItemId) {
        if from == to {
            return;
        }
        let Some(from_pos) = self.index.get(from).copied() else {
            return;
        };
        match self.index.get(to).copied() {
            None => {
                self.items[from_pos].item.id = to.clone();
                self.index.remove(from);
                self.index.insert(to.clone(), from_pos);
            }
            Some(to_pos) => {
                let (later, other) = if self.items[from_pos].rev > self.items[to_pos].rev {
                    (from_pos, to_pos)
                } else {
                    (to_pos, from_pos)
                };
                let mut merged = self.items[later].clone();
                merged.item.id = to.clone();
                carry_approval(&mut merged, &self.items[other]);
                self.items[from_pos.min(to_pos)] = merged;
                self.items.remove(from_pos.max(to_pos));
                self.reindex();
            }
        }
        self.gone.insert(from.clone(), self.seq);
        self.gone.remove(to);
        if let Some(pos) = self.index.get(to).copied() {
            self.items[pos].seq = self.seq;
            self.track(pos);
        }
        for entry in &mut self.items {
            let item = &mut entry.item;
            if item.parent_id.as_ref() == Some(from) {
                item.parent_id = Some(to.clone());
                entry.seq = self.seq;
            }
            match &mut item.body {
                ItemBody::ToolCall(call) if call.subagent_ref.as_ref() == Some(from) => {
                    call.subagent_ref = Some(to.clone());
                    entry.seq = self.seq;
                }
                ItemBody::BackgroundTask { tool_call, .. } if tool_call.as_ref() == Some(from) => {
                    *tool_call = Some(to.clone());
                    entry.seq = self.seq;
                }
                _ => {}
            }
        }
        for request in &mut self.open_requests {
            if request.item_id.as_ref() == Some(from) {
                request.item_id = Some(to.clone());
            }
        }
    }

    /// Add a turn and return its number. Items that named it before it was
    /// known now count with it, and the first turn takes every item before it
    /// that names no turn.
    fn add_turn(&mut self, summary: TurnSummary) -> u64 {
        let no = self.next_turn_no;
        self.next_turn_no += 1;
        let items = &mut self.items;
        if self.turns.is_empty() {
            for entry in items.iter_mut() {
                if entry.item.turn_id.is_none() && entry.turn.is_none() {
                    entry.turn = Some(no);
                }
            }
        }
        let index = &self.index;
        self.early.retain(|id| {
            let Some(&pos) = index.get(id) else {
                return false;
            };
            let entry = &mut items[pos];
            let named = entry.item.turn_id.as_ref() == Some(&summary.turn_id);
            if named {
                entry.turn = Some(no);
            }
            !named
        });
        self.turns.push(TurnEntry {
            no,
            rewrites: 0,
            seq: self.seq,
            summary,
        });
        no
    }

    fn turn_started(&mut self, summary: TurnSummary) {
        match self.turn_index(&summary.turn_id) {
            // A new attempt (it went on after a stop) reopens the turn.
            Some(index) => {
                self.turns[index].summary = summary;
                self.turns[index].seq = self.seq;
            }
            None => {
                self.add_turn(summary);
            }
        }
    }

    fn turn_completed(&mut self, summary: TurnSummary, now: DateTime<Utc>) {
        let turn_id = summary.turn_id.clone();
        let closed = match summary.stop_reason {
            Some(StopReason::Cancelled | StopReason::Superseded) => ItemStatus::Cancelled,
            _ => ItemStatus::Completed,
        };
        let no = match self.turn_index(&turn_id) {
            Some(index) => {
                self.turns[index].summary = summary;
                self.turns[index].seq = self.seq;
                self.turns[index].no
            }
            None => self.add_turn(summary),
        };
        let rev = self.next_rev();
        let seq = self.seq;
        let (items, index) = (&mut self.items, &self.index);
        self.open.retain(|id| {
            let Some(&pos) = index.get(id) else {
                return false;
            };
            let entry = &mut items[pos];
            let of_turn = match &entry.item.turn_id {
                Some(id) => *id == turn_id,
                None => entry.turn == Some(no),
            };
            if of_turn {
                entry.item.status = closed;
                entry.touched_at = now;
                entry.seq = seq;
                entry.rev = rev;
            }
            !of_turn
        });
    }

    fn reset(&mut self) {
        let seq = self.seq;
        self.rebuilt_at = seq;
        self.gone
            .extend(self.items.drain(..).map(|entry| (entry.item.id, seq)));
        self.index.clear();
        self.open.clear();
        self.early.clear();
        self.turns.clear();
    }

    fn truncate(&mut self, item_id: &ItemId) {
        let Some(pos) = self.index.get(item_id).copied() else {
            return;
        };
        let cut_turn = self.items[pos].turn;
        let had = self.items_per_turn();
        let seq = self.seq;
        self.rebuilt_at = seq;
        self.gone
            .extend(self.items.drain(pos..).map(|entry| (entry.item.id, seq)));
        self.reindex();
        let has = self.items_per_turn();
        self.turns.retain_mut(|turn| {
            let before = had.get(&turn.no).copied().unwrap_or(0);
            let after = has.get(&turn.no).copied().unwrap_or(0);
            if after > 0 {
                if after < before {
                    turn.rewrites += 1;
                }
                return true;
            }
            // Emptied, or never had items: kept only in the latter case and
            // when it isn't after the cut (a cut before every turn is).
            before == 0 && cut_turn.is_some_and(|cut| turn.no <= cut)
        });
    }

    fn open_request(&mut self, request: &Request) {
        self.resolutions.retain(|(id, _)| *id != request.request_id);
        match self
            .open_requests
            .iter()
            .position(|open| open.request_id == request.request_id)
        {
            Some(pos) => self.open_requests[pos] = request.clone(),
            None => self.open_requests.push(request.clone()),
        }
        let rev = self.next_rev();
        self.request_revs.insert(request.request_id.clone(), rev);
        if let Some(pos) = self.approval_target(request) {
            let entry = &mut self.items[pos];
            if let Some(slot) = tool_approval_slot(&mut entry.item) {
                *slot = Some(open_approval(request.request_id.clone()));
                entry.approval_rev = rev;
                entry.seq = self.seq;
            }
        }
    }

    fn settle_request(
        &mut self,
        request_id: &RequestId,
        resolution: RequestResolution,
        now: DateTime<Utc>,
    ) {
        let Some(pos) = self
            .open_requests
            .iter()
            .position(|open| open.request_id == *request_id)
        else {
            return;
        };
        let request = self.open_requests.remove(pos);
        self.request_revs.remove(request_id);
        if let Some(item_pos) = self.approval_target(&request) {
            // Only the approval this request owns: a late answer to an older
            // request never overwrites a newer one. Not a content change.
            let entry = &mut self.items[item_pos];
            if let Some(approval) = tool_approval_slot(&mut entry.item)
                .and_then(Option::as_mut)
                .filter(|approval| approval.request_id == *request_id)
            {
                settle_approval(approval, &request, &resolution, now);
                entry.seq = self.seq;
            }
        }
        self.resolutions.retain(|(id, _)| id != request_id);
        self.resolutions.push_back((request_id.clone(), resolution));
        while self.resolutions.len() > MAX_RESOLUTIONS {
            self.resolutions.pop_front();
        }
    }

    /// Where the tool call `request` asks to approve stands, when `request`
    /// is a tool approval of a call this transcript holds.
    fn approval_target(&self, request: &Request) -> Option<usize> {
        if !is_tool_approval(request) {
            return None;
        }
        let pos = self.index.get(request.item_id.as_ref()?).copied()?;
        matches!(self.items[pos].item.body, ItemBody::ToolCall(_)).then_some(pos)
    }

    /// Give the tool call at `pos`, when it has no approval, the newest open
    /// tool approval naming it.
    fn project_open_approval(&mut self, pos: usize) {
        let id = &self.items[pos].item.id;
        let Some((request_id, rev)) = self
            .open_requests
            .iter()
            .filter(|request| is_tool_approval(request) && request.item_id.as_ref() == Some(id))
            .map(|request| {
                let rev = self.request_revs.get(&request.request_id).copied();
                (request.request_id.clone(), rev.unwrap_or_default())
            })
            .max_by_key(|(_, rev)| *rev)
        else {
            return;
        };
        let entry = &mut self.items[pos];
        if let Some(slot) = tool_approval_slot(&mut entry.item).filter(|slot| slot.is_none()) {
            *slot = Some(open_approval(request_id));
            entry.approval_rev = rev;
        }
    }

    /// How many items count with each turn, by [`TurnEntry::no`]; items with
    /// no turn count with the first.
    fn items_per_turn(&self) -> HashMap<u64, usize> {
        let first = self.turns.first().map(|turn| turn.no);
        let mut counts: HashMap<u64, usize> = HashMap::new();
        for entry in &self.items {
            if let Some(no) = entry.turn.or(first) {
                *counts.entry(no).or_insert(0) += 1;
            }
        }
        counts
    }

    /// Where in `turns` the turn `entry` counts with stands; the first turn
    /// for an item with none.
    fn membership(&self, entry: &Entry) -> usize {
        match entry.turn {
            Some(no) => self.turns.partition_point(|turn| turn.no < no),
            None => 0,
        }
    }

    fn turn_summaries(&self, start: usize, end: usize) -> Vec<TurnSummary> {
        self.turns[start..end]
            .iter()
            .map(|turn| turn.summary.clone())
            .collect()
    }

    /// The items counting with the turns at `turns` (indices into `turns`),
    /// in arrival order.
    fn items_in(&self, turns: Range<usize>) -> Vec<&Item> {
        self.items
            .iter()
            .filter(|entry| turns.contains(&self.membership(entry)))
            .map(|entry| &entry.item)
            .collect()
    }

    /// The cursor naming the turns before `index`; none at the first turn.
    fn cursor_before(&self, index: usize) -> Option<OlderCursor> {
        (index > 0).then(|| OlderCursor {
            before: u32::try_from(index).unwrap_or(u32::MAX),
            prefix_hash: prefix_fingerprint(&self.turns[..index]),
            user_messages: self.user_messages_before(index),
        })
    }
}

/// Whether `entry` counts with `turn`: it names it, or names no turn and
/// was counted with it.
fn counts_with(entry: &Entry, turn: &TurnEntry) -> bool {
    match &entry.item.turn_id {
        Some(id) => *id == turn.summary.turn_id,
        None => entry.turn == Some(turn.no),
    }
}

/// Whether the end of its turn closes `item`.
fn ends_with_turn(item: &Item) -> bool {
    matches!(item.status, ItemStatus::Pending | ItemStatus::InProgress)
        && !outlives_turn(&item.body)
}

/// Work a turn's end leaves running: its producer closes it.
fn outlives_turn(body: &ItemBody) -> bool {
    matches!(
        body,
        ItemBody::BackgroundTask { .. } | ItemBody::Delegation { .. } | ItemBody::Subagent { .. }
    )
}

/// Append `text` when `current` is `from` bytes long.
fn append_at(current: &mut String, from: u64, text: &str) -> bool {
    if current.len() as u64 != from {
        return false;
    }
    current.push_str(text);
    true
}

fn is_tool_approval(request: &Request) -> bool {
    matches!(
        request.payload,
        RequestPayload::Approval {
            subject: ApprovalSubject::Tool,
            ..
        }
    )
}

/// A tool call's approval; `None` for any other item or a call without one.
fn tool_approval(item: &Item) -> Option<&ToolApproval> {
    match &item.body {
        ItemBody::ToolCall(call) => call.approval.as_ref(),
        _ => None,
    }
}

/// Give `merged` (a rebind merge's content winner) `other`'s approval when
/// `other`'s is the newer one.
fn carry_approval(merged: &mut Entry, other: &Entry) {
    if other.approval_rev <= merged.approval_rev {
        return;
    }
    let Some(approval) = tool_approval(&other.item) else {
        return;
    };
    if let Some(slot) = tool_approval_slot(&mut merged.item) {
        *slot = Some(approval.clone());
        merged.approval_rev = other.approval_rev;
    }
}

/// A tool call's `approval`; `None` for any other item.
fn tool_approval_slot(item: &mut Item) -> Option<&mut Option<ToolApproval>> {
    match &mut item.body {
        ItemBody::ToolCall(call) => Some(&mut call.approval),
        _ => None,
    }
}

/// The approval of a request just opened.
fn open_approval(request_id: RequestId) -> ToolApproval {
    ToolApproval {
        request_id,
        option_id: None,
        label: None,
        intent: None,
        origin: None,
        at: None,
    }
}

/// Record on `approval` how `request` ended (module docs).
fn settle_approval(
    approval: &mut ToolApproval,
    request: &Request,
    resolution: &RequestResolution,
    now: DateTime<Utc>,
) {
    approval.at = Some(now);
    let RequestResolution::Resolved { answer, origin } = resolution else {
        return;
    };
    approval.origin = origin.clone();
    if let RequestAnswer::Option { option_id, .. } = answer {
        let chosen = match &request.payload {
            RequestPayload::Approval { options, .. } => options
                .iter()
                .find(|option| option.option_id == *option_id),
            _ => None,
        };
        approval.option_id = Some(option_id.clone());
        approval.label = chosen.map(|option| option.label.clone());
        approval.intent = chosen.and_then(|option| option.intent);
    }
}

fn apply_session_patch(view: &mut SessionView, patch: &SessionPatch) {
    if let Some(session_id) = &patch.session_id {
        view.session_id = Some(session_id.clone());
    }
    if let Some(title) = &patch.title {
        view.title = Some(title.clone());
    }
    if let Some(options) = &patch.options {
        view.options = Some(options.clone());
    }
    if let Some(commands) = &patch.commands {
        view.commands = Some(commands.clone());
    }
    if let Some(capabilities) = patch.capabilities {
        view.capabilities = Some(capabilities);
    }
    if let Some(context_usage) = patch.context_usage {
        view.context_usage = Some(context_usage);
    }
    if let Some(binding) = &patch.credential_binding {
        view.credential_binding = Some(binding.clone());
    }
    if let Some(instance) = &patch.instance {
        view.instance = Some(instance.clone());
    }
    if let Some(picked) = &patch.picked {
        view.picked = Some(picked.clone());
    }
    if let Some(retry) = &patch.retry {
        view.retry = retry.clone();
    }
    if let Some(suggestion) = &patch.prompt_suggestion {
        view.prompt_suggestion = suggestion.clone();
    }
    if let Some(remote_control) = &patch.remote_control {
        view.remote_control = remote_control.clone();
    }
    if let Some(stale) = patch.config_stale {
        view.config_stale = stale;
    }
}

/// Copies of `items` with the bulky payload of finished tool calls cut once
/// the newest calls have spent `MAX_SNAPSHOT_TOOL_PAYLOAD_BYTES`, and the ids
/// of the calls cut, oldest first. What to cut is decided first: a driver that
/// publishes waits meanwhile, and what is cut is never copied.
fn within_budget(items: Vec<&Item>) -> (Vec<Item>, Vec<ItemId>) {
    let cut = over_budget(&items);
    let trimmed = cut.iter().map(|&index| items[index].id.clone()).collect();
    let delegating = outline::delegating_calls(items.iter().copied());
    let mut cut = cut.into_iter().peekable();
    let items = items
        .into_iter()
        .enumerate()
        .map(|(index, item)| match &item.body {
            ItemBody::ToolCall(call) if cut.next_if_eq(&index).is_some() => {
                let delegates = delegating.contains(&item.id);
                // Of a sub-agent's work the navigator lists nothing.
                let listed = match item.parent_id {
                    None => outline::outline_call(call, item.status, delegates),
                    Some(_) => None,
                };
                Item {
                    id: item.id.clone(),
                    turn_id: item.turn_id.clone(),
                    parent_id: item.parent_id.clone(),
                    status: item.status,
                    at: item.at,
                    body: ItemBody::ToolCall(Box::new(without_payload(call, listed))),
                }
            }
            _ => item.clone(),
        })
        .collect();
    (items, trimmed)
}

/// Where in `items` the tool calls [`within_budget`] cuts are, in order.
/// Nested calls (`parent_id`) get what the others leave. Else the same walk as
/// `SessionState`'s live snapshot: a ceiling on what is droppable, not on the
/// message, since in-flight calls and images are counted but never trimmed.
fn over_budget(items: &[&Item]) -> Vec<usize> {
    let total = items
        .iter()
        .filter_map(|item| match &item.body {
            ItemBody::ToolCall(call) => Some(tool_payload_bytes(call) + images_bytes(&call.images)),
            _ => None,
        })
        .fold(0usize, usize::saturating_add);
    if total <= MAX_SNAPSHOT_TOOL_PAYLOAD_BYTES {
        return Vec::new();
    }
    let (nested, own): (Vec<usize>, Vec<usize>) = (0..items.len())
        .rev()
        .partition(|&index| items[index].parent_id.is_some());
    let mut spent = 0usize;
    let mut cut = Vec::new();
    for index in own.into_iter().chain(nested) {
        let item = items[index];
        let finished = !matches!(item.status, ItemStatus::Pending | ItemStatus::InProgress);
        let ItemBody::ToolCall(call) = &item.body else {
            continue;
        };
        // Counted on every call, trimmed or not: images ship regardless.
        let kept = images_bytes(&call.images);
        if finished && spent >= MAX_SNAPSHOT_TOOL_PAYLOAD_BYTES {
            cut.push(index);
            spent = spent.saturating_add(kept);
            continue;
        }
        spent = spent
            .saturating_add(tool_payload_bytes(call))
            .saturating_add(kept);
    }
    cut.sort_unstable();
    cut
}

/// A copy of a tool call without its bulky payload, but for `listed`, what the
/// message navigator reads of it: it lists the window's messages from these
/// copies, and must find there what the outline has of those above.
/// Destructured so a field added to `ToolCall` later has to be classified here
/// as identity or as payload.
fn without_payload(call: &ToolCall, listed: Option<ToolCall>) -> ToolCall {
    let ToolCall {
        name,
        canonical,
        title,
        kind,
        input: _,
        input_streaming: _,
        output: _,
        images,
        exit_code,
        changes: _,
        terminal_ref,
        locations: _,
        approval,
        subagent_ref,
        extra: _,
    } = call;
    let (input, input_streaming, output, changes) = listed
        .map(|kept| (kept.input, kept.input_streaming, kept.output, kept.changes))
        .unwrap_or_default();
    ToolCall {
        name: name.clone(),
        canonical: *canonical,
        title: title.clone(),
        kind: *kind,
        input,
        input_streaming,
        output,
        images: images.clone(),
        exit_code: *exit_code,
        changes,
        terminal_ref: terminal_ref.clone(),
        locations: Vec::new(),
        approval: approval.clone(),
        subagent_ref: subagent_ref.clone(),
        extra: None,
    }
}

/// The serialized size of what is bulky in `item`: its text, its tool payload
/// and its pictures.
fn item_bytes(item: &Item) -> usize {
    match &item.body {
        ItemBody::ToolCall(call) => {
            tool_payload_bytes(call).saturating_add(images_bytes(&call.images))
        }
        ItemBody::UserMessage { content, .. } => content
            .iter()
            .map(|block| match block {
                UserBlock::Text { text } => json_str_len(text),
                UserBlock::Image { data, .. } => json_str_len(data),
            })
            .fold(0usize, usize::saturating_add),
        ItemBody::AssistantText { text }
        | ItemBody::Reasoning { text }
        | ItemBody::Plan { text } => json_str_len(text),
        ItemBody::ImageGeneration { images, .. } => images_bytes(images),
        ItemBody::Unmodelled { payload, .. } => opt_json_size(payload),
        _ => 0,
    }
}

/// The serialized size of what is bulky in a tool call, all of which
/// [`without_payload`] may drop, sized with the same escape-aware accounting as
/// the per-event cap (`event_stream`).
fn tool_payload_bytes(call: &ToolCall) -> usize {
    let changes = call
        .changes
        .iter()
        .map(change_bytes)
        .fold(0usize, usize::saturating_add);
    let locations = call
        .locations
        .iter()
        .map(|location| json_str_len(&location.path) + 24)
        .fold(0usize, usize::saturating_add);
    opt_json_size(&call.input)
        .saturating_add(opt_str_size(&call.input_streaming))
        .saturating_add(opt_str_size(&call.output))
        .saturating_add(changes)
        .saturating_add(locations)
        .saturating_add(opt_json_size(&call.extra))
}

/// One file change's serialized size; the constants bound its keys and
/// punctuation.
fn change_bytes(change: &FileChange) -> usize {
    let hunks = change
        .hunks
        .iter()
        .map(|hunk| {
            hunk.lines
                .iter()
                .map(|line| json_str_len(line) + 1)
                .fold(96usize, usize::saturating_add)
        })
        .fold(0usize, usize::saturating_add);
    (64 + json_str_len(&change.path))
        .saturating_add(opt_str_size(&change.from_path))
        .saturating_add(opt_str_size(&change.old))
        .saturating_add(opt_str_size(&change.new))
        .saturating_add(opt_str_size(&change.unified))
        .saturating_add(hunks)
}

/// A tool call's images' serialized size (kept by every trim).
fn images_bytes(images: &[Image]) -> usize {
    images
        .iter()
        .map(|image| {
            48 + json_str_len(&image.mime_type)
                + opt_str_size(&image.data)
                + opt_str_size(&image.uri)
        })
        .fold(2usize, usize::saturating_add)
}

/// When the file at `path` was last written, if it can be read.
fn output_modified_at(path: &str) -> Option<DateTime<Utc>> {
    let modified = std::fs::metadata(path).and_then(|meta| meta.modified()).ok()?;
    Some(DateTime::<Utc>::from(modified))
}

/// `text` cut to `max_chars` characters, with `…` when it was longer.
fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let mut out: String = (&mut chars).take(max_chars).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// FNV-1a over each turn's id, a `0xff` separator (never a UTF-8 byte), its
/// number and its truncation count, as a fixed-width hex string.
fn prefix_fingerprint(turns: &[TurnEntry]) -> String {
    let mut hash = FNV_OFFSET;
    let mut mix = |bytes: &[u8]| {
        for &byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
    };
    for turn in turns {
        mix(turn.summary.turn_id.as_str().as_bytes());
        mix(&[0xff]);
        mix(&turn.no.to_le_bytes());
        mix(&turn.rewrites.to_le_bytes());
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests;
