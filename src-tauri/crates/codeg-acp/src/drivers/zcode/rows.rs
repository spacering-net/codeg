//! zcode driver: `rows`. A followed conversation as ZCode has it, and what is
//! new in it.
//!
//! ZCode sends a conversation as a [`Snapshot`] with its last 60 rows, then as
//! [`Delta`]s. [`Rows`] keeps it, one for the conversation itself and one for
//! that of each sub-agent, and tells of each frame what is new since the last
//! one, as [`News`]. That is learned by comparing, so it makes no difference
//! whether a change came as a delta or was missed and stands in the next
//! snapshot: a turn that began and ended meanwhile begins and ends all the same.
//!
//! What the driver does with what [`Rows::apply`] answers:
//!
//! - [`Applied::News`]: go through it, in order.
//! - [`Applied::Gap`]: a frame is missing, or [couldn't be read](Rows::miss).
//!   Follow the conversation on from [`Rows::goes_on_from`]; ZCode sends what is
//!   missing, or a snapshot. Until then nothing is new.
//! - [`Applied::Hole`]: rows before the ones it has are needed to say what is
//!   new. Read a page of them and [fill](Rows::fill) it in, until the answer is
//!   another one. The news wait for that.
//!
//! A page that couldn't be read is read again, which changes nothing at ZCode.
//! There is no going on without it: what is missing may be the end of the turn
//! that runs, and no other turn is told of before that. When ZCode doesn't give
//! the page at all, the conversation is over for the driver as when the process
//! is gone; a sub-agent's is followed no more, and its items end with the row
//! above them.
//!
//! [`News::CutOutOfSight`] ends it in the same way: what is shown doesn't fit any
//! more, and only the history that is read when it opens again does.
//!
//! What a conversation had before it was opened again is history's. The rows of
//! that which come to light, in a later snapshot or in a page, are kept and are
//! no news.
//!
//! A process that goes away ends its conversations; there is no break then, but
//! a new driver whose `Rows` open afresh.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::mem;

use super::types::{
    Base, Delta, Frame, FramePayload, Position, Row, RowBody, RowId, RowsPage, SessionError,
    Snapshot, State, TextPath, ToolCall, TurnHeader, TurnState, WorkStatus,
};

/// How many rows a page has: as many as ZCode gives.
pub const PAGE_ROWS: u32 = 200;

/// What a frame, or a page, led to.
#[derive(Debug, Clone, PartialEq)]
pub enum Applied {
    /// What is new; empty when nothing is, or when it has to wait.
    News(Vec<News>),
    /// Something was missed (module docs). Said once: what comes until that is
    /// mended is dropped.
    Gap,
    /// The rows before this one are needed (module docs).
    Hole { before: RowId },
}

/// Something new in a conversation.
///
/// They come in this order: what is gone, after the end of the turn that went
/// with it; then for each turn, the oldest first, its begin, the messages it took
/// up, its rows, and its end; the state, but before the end that comes last; the
/// sub-agents. By then [`Rows`] has all of it already: its rows and its state are
/// those after the last of them.
#[derive(Debug, Clone, PartialEq)]
pub enum News {
    /// A turn began. It may have ended, too: that comes later in the list. The
    /// one before it has.
    TurnBegan(Turn),
    /// The agent has the message, or the goal, that was sent as the command
    /// `command_id`, in this turn: the one it began with, or one that joined it.
    Taken { command_id: String, turn_id: String },
    /// These rows are new, or changed in more than their
    /// [actions](super::types::RowActions), in order, the turn's header too. All
    /// are of one turn, which may have ended long ago.
    Rows(Vec<Changed>),
    /// These rows are gone, as they were, and there were none after them: the
    /// last message was sent anew, or the conversation rewound, here or
    /// elsewhere. The first of them is where the cut is, right before the header
    /// of a turn.
    Removed(Vec<Row>),
    /// The conversation was rewound to before all the rows it has here, and none
    /// of them says where the cut is: what is shown can't be mended. The last of
    /// the news: the driver ends the connection (module docs). Only a rewind of
    /// somebody else's goes back that far, as the driver looks for the row of its
    /// own first ([`Rows::fill`]), and a sub-agent's conversation is here from its
    /// first row on.
    CutOutOfSight,
    /// The [`State`] changed in more than its revision. This is what it was
    /// before; when the conversation opens, the empty one, so that what it is
    /// asked and what goes on in it is new.
    State(Box<State>),
    /// A turn ended.
    TurnEnded {
        turn: Turn,
        /// Why it failed, when it did and ZCode still says so: a snapshot has the
        /// last error only, and that of a turn before it isn't known.
        error: Option<Box<SessionError>>,
    },
    /// A sub-agent began, or began again: its conversation is to be followed.
    Subagent { session: String },
}

/// A turn, as its [`TurnHeader`] is now.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub id: String,
    pub header: TurnHeader,
}

/// A row that is new, or changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    pub row_id: RowId,
    /// Set when nothing changed but that this text became longer.
    pub grew: Option<Grew>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grew {
    pub path: TextPath,
    /// How long it was before, in bytes.
    pub from: usize,
}

/// A followed conversation (module docs).
#[derive(Debug)]
pub struct Rows {
    session: String,
    /// All that were ever sent and aren't gone.
    rows: BTreeMap<RowId, Row>,
    state: State,
    /// `None` until the first snapshot.
    position: Option<Position>,
    /// Whether what it has when it opens is told of nowhere but in history.
    has_past: bool,
    /// The turn that ran when it opened, until it is told of.
    opening_turn: Option<String>,
    /// The rows before this one are its past, and none of them is here. 0 when
    /// there are none.
    first_row: RowId,
    /// A gap was told, and nothing came since that follows on.
    is_lost: bool,
    /// How many frames couldn't be read since then.
    misses: usize,
    hole: Option<Hole>,
    untold: Untold,
}

/// Rows that are missing.
#[derive(Debug)]
struct Hole {
    before: RowId,
    /// How far back.
    until: RowId,
    was_asked_for: bool,
    /// How far along the conversation was when this was found. An older page is
    /// of what was there before.
    since: u64,
    /// The deltas since then: a page may have been read before some of them.
    held: Vec<Held>,
    /// A page that was read ahead of the frames.
    page: Option<RowsPage>,
}

/// The deltas of a frame.
#[derive(Debug)]
struct Held {
    from: u64,
    to: u64,
    deltas: Vec<Delta>,
}

/// What changed since the last news.
#[derive(Debug, Default)]
struct Untold {
    touched: BTreeMap<RowId, Touch>,
    removed: BTreeMap<RowId, Row>,
    /// Rows are gone that were never here, or may be.
    is_out_of_sight: bool,
    /// Turns that ran, and whose header is gone.
    cut_off: Vec<Turn>,
    /// The state before it changed.
    state: Option<Box<State>>,
    /// Every error there was, also those that are gone already.
    errors: Vec<SessionError>,
}

#[derive(Debug, Clone, Copy)]
struct Touch {
    /// Whether it was there before.
    was_known: bool,
    /// Whether it was the header of a turn that ran.
    ran: bool,
    grew: Option<Grew>,
}

impl Rows {
    /// Of the driver's own conversation, new or opened again. What it has by then
    /// is history's to show, but for a turn that still runs.
    pub fn of_conversation(session: impl Into<String>) -> Self {
        Self::new(session.into(), true)
    }

    /// Of a sub-agent's conversation: all it has is new, from its first row on.
    pub fn of_subagent(session: impl Into<String>) -> Self {
        Self::new(session.into(), false)
    }

    fn new(session: String, has_past: bool) -> Self {
        Self {
            session,
            rows: BTreeMap::new(),
            state: State::default(),
            position: None,
            has_past,
            opening_turn: None,
            first_row: if has_past { RowId::MAX } else { 0 },
            is_lost: false,
            misses: 0,
            hole: None,
            untold: Untold::default(),
        }
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn get(&self, id: RowId) -> Option<&Row> {
        self.rows.get(&id)
    }

    /// The rows, the oldest first. Of a conversation that was opened again these
    /// are only its last ones.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Row> {
        self.rows.values()
    }

    /// The header of the turn that runs.
    pub fn running_turn(&self) -> Option<&Row> {
        self.rows.values().rev().find(|row| is_running(row))
    }

    /// How far it was read: `None` before the first snapshot.
    pub fn position(&self) -> Option<&Position> {
        self.position.as_ref()
    }

    /// From where to follow it on; `None` for all of it anew. A frame that couldn't
    /// be read may have been another conversation's, and then nothing is missing:
    /// for the position it is at itself ZCode sends nothing at all, and a snapshot
    /// is what says so.
    pub fn goes_on_from(&self) -> Option<&Position> {
        self.position.as_ref().filter(|_| self.misses == 0)
    }

    /// Whether all that ZCode said was told: it has opened, and nothing is
    /// missing.
    pub fn is_caught_up(&self) -> bool {
        self.position.is_some() && !self.is_lost && self.hole.is_none()
    }

    /// The row before which there are older ones it doesn't have, to be read and
    /// [filled in](Self::fill). `None` also for as long as a hole comes first.
    pub fn older_before(&self) -> Option<RowId> {
        let has_older = self.is_caught_up() && self.first_row > 0;
        has_older.then_some(self.first_row)
    }

    /// What a command is checked against that depends on what is there now.
    pub fn base(&self) -> Option<Base> {
        let position = self.position.as_ref()?;
        Some(Base {
            revision: self.state.revision,
            log_epoch: position.log_epoch.clone(),
        })
    }

    /// Take in the next frame. One of another conversation, or a snapshot from
    /// before what it has already, changes nothing.
    pub fn apply(&mut self, frame: Frame) -> Applied {
        if frame.session != self.session {
            return Applied::News(Vec::new());
        }
        match frame.payload {
            FramePayload::Snapshot { snapshot } => {
                let is_newer = |position: &Position| {
                    position.log_epoch == snapshot.log_epoch && position.seq > snapshot.seq
                };
                if self.position.as_ref().is_some_and(is_newer) {
                    return Applied::News(Vec::new());
                }
                self.snapshot(*snapshot);
            }
            FramePayload::Deltas { deltas } => {
                let Some(position) = &mut self.position else {
                    return Applied::News(Vec::new());
                };
                if frame.to <= position.seq {
                    return Applied::News(Vec::new());
                }
                if frame.from != position.seq {
                    if mem::replace(&mut self.is_lost, true) {
                        return Applied::News(Vec::new());
                    }
                    return Applied::Gap;
                }
                position.seq = frame.to;
                self.is_lost = false;
                self.misses = 0;
                if let Some(hole) = &mut self.hole {
                    hole.held.push(Held {
                        from: frame.from,
                        to: frame.to,
                        deltas: deltas.clone(),
                    });
                }
                for delta in deltas {
                    self.delta(delta);
                }
                self.mend();
            }
        }
        self.tell()
    }

    /// The next frame can't be read: what it says is missing.
    pub fn miss(&mut self) -> Applied {
        self.is_lost = true;
        self.misses += 1;
        Applied::Gap
    }

    /// How many frames in a row couldn't be read.
    pub fn misses(&self) -> usize {
        self.misses
    }

    /// Take in the page of rows that [`Applied::Hole`] with this `before` asked
    /// for.
    ///
    /// Or one that the driver read to find an older message, for a fork or a
    /// rewind: the rows before [`Self::older_before`]. They are kept, and are no
    /// news. It is asked for again when it is ahead of the frames.
    pub fn fill(&mut self, before: RowId, page: RowsPage) -> Applied {
        let Some(position) = &self.position else {
            return Applied::News(Vec::new());
        };
        let is_of_this_count = position.log_epoch == page.at_log_epoch;
        let is_ahead = page.at_seq > position.seq;
        if let Some(hole) = &mut self.hole {
            hole.was_asked_for = false;
            // Another snapshot may have come since it was asked for.
            if is_of_this_count && hole.before == before && hole.since <= page.at_seq {
                hole.page = Some(page);
                self.mend();
            }
        } else if self.first_row == before {
            if !is_of_this_count || is_ahead {
                return Applied::Hole { before };
            }
            let from = first_of(&page);
            self.take_in(page.rows, from);
        }
        self.tell()
    }

    fn snapshot(&mut self, snapshot: Snapshot) {
        let Snapshot {
            log_epoch,
            seq,
            rows,
            state,
            ..
        } = snapshot;
        let is_first = self.position.is_none();
        if self.untold.state.is_none() {
            let mut before = self.state.clone();
            if is_first && self.has_past {
                before.subagents.child_session_ids = state.subagents.child_session_ids.clone();
            }
            self.untold.state = Some(Box::new(before));
        }
        let known = mem::replace(&mut self.state, state);
        self.note_error();
        self.position = Some(Position { log_epoch, seq });
        self.is_lost = false;
        self.misses = 0;

        let last_known = self.rows.keys().next_back().copied();
        let first = rows.first_row_id.unwrap_or(0);
        // Where the window begins; 0 when it is all there is.
        let from = match rows.window.first() {
            Some(row) if first < row.id => row.id,
            _ => 0,
        };
        if !is_first {
            self.keep_only(&rows.window, from, None);
        } else if self.has_past {
            self.opening_turn = self.running_in(&rows.window);
        }
        self.take_in(rows.window, from);

        let until = if is_first && self.has_past {
            let is_cut = self.opening_turn.is_some() && !self.has_opening_turn();
            is_cut.then_some(0)
        } else {
            // Rows go only from one on, so one that is left has all before it.
            let missing = match last_known {
                Some(last) if last >= from => None,
                Some(last) => Some(last),
                None => Some(first.max(self.first_row)),
            };
            // What wasn't finished may be by now.
            let mut before = self.rows.range(..from);
            let open = before.find(|(_, row)| row.is_open() || tells_of_its_end(row, &known));
            let open = open.map(|(id, _)| *id);
            let earlier = self.hole.as_ref().map(|hole| hole.until);
            [missing, open, earlier].into_iter().flatten().min()
        };
        match until {
            Some(until) if until < from => self.look_back(from, until),
            _ => self.hole = None,
        }
    }

    /// The turn that runs, by the last rows of the conversation. Its header may be
    /// before them.
    fn running_in(&self, window: &[Row]) -> Option<String> {
        let running = window.iter().rfind(|row| is_running(row));
        let last = window.last().filter(|last| {
            let has_header = |row: &Row| row.turn_id == last.turn_id && row.header().is_some();
            self.state.control.runs_turn() && !window.iter().any(has_header)
        });
        running.or(last).map(|row| row.turn_id.clone())
    }

    /// Whether the turn that ran when it opened is here from its header on.
    fn has_opening_turn(&self) -> bool {
        self.opening_turn.as_ref().is_some_and(|turn| {
            let mut rows = self.rows.values();
            rows.any(|row| row.turn_id == *turn && row.header().is_some())
        })
    }

    /// The rows from `until` on, up to `before`, are missing.
    fn look_back(&mut self, before: RowId, until: RowId) {
        let was_asked_for = self.hole.as_ref().is_some_and(|hole| hole.was_asked_for);
        self.hole = Some(Hole {
            before,
            until,
            was_asked_for,
            since: self.position.as_ref().map_or(0, |position| position.seq),
            held: Vec::new(),
            page: None,
        });
    }

    /// Put in the page that was read, once the frames are as far as it is.
    fn mend(&mut self) {
        let (Some(hole), Some(position)) = (&mut self.hole, &self.position) else {
            return;
        };
        let is_reached = |page: &mut RowsPage| page.at_seq <= position.seq;
        let Some(page) = hole.page.take_if(is_reached) else {
            return;
        };
        let (before, until) = (hole.before, hole.until);
        let from = first_of(&page);
        let Some(rows) = hole.up_to_now(page, from) else {
            return;
        };
        self.keep_only(&rows, from, Some(before));
        self.take_in(rows, from);
        // Of the past, the turn that ran is enough.
        if from <= until || self.has_opening_turn() {
            self.hole = None;
        } else if let Some(hole) = &mut self.hole {
            hole.before = from;
        }
    }

    fn delta(&mut self, delta: Delta) {
        match delta {
            Delta::Appended(row) => self.put(row),
            Delta::Upserted(row) => {
                // One that isn't here is the page's to bring, or history's.
                let hole = self.hole.as_ref().map_or(0, |hole| hole.before);
                if row.id >= hole.max(self.first_row) || self.rows.contains_key(&row.id) {
                    self.put(row);
                }
            }
            Delta::Removed(from) => {
                if from < self.first_row {
                    self.untold.is_out_of_sight = true;
                }
                for (_, row) in self.rows.split_off(&from) {
                    self.remove(row);
                }
            }
            Delta::Grew {
                row_id,
                path,
                append,
            } => {
                let row = self.rows.get_mut(&row_id);
                let Some(text) = row.and_then(|row| row.text_mut(path)) else {
                    return;
                };
                let from = text.len();
                text.push_str(&append);
                self.touch(row_id, Some(Grew { path, from }));
            }
            Delta::State(patch) => {
                let state = &self.state;
                let before = &mut self.untold.state;
                before.get_or_insert_with(|| Box::new(state.clone()));
                self.state.patch(patch);
                self.note_error();
            }
            Delta::Unknown => {}
        }
    }

    fn note_error(&mut self) {
        if let Some(error) = &self.state.control.last_error {
            if !self.untold.errors.contains(error) {
                self.untold.errors.push(error.clone());
            }
        }
    }

    /// `rows` are all there are from `from` on, up to those that are here. What is
    /// of the past is no news, but for the turn that ran.
    fn take_in(&mut self, rows: Vec<Row>, from: RowId) {
        for row in rows {
            if row.id >= self.first_row || self.opening_turn.as_ref() == Some(&row.turn_id) {
                self.put(row);
            } else {
                self.rows.insert(row.id, row);
            }
        }
        self.first_row = self.first_row.min(from);
    }

    fn put(&mut self, row: Row) {
        if let Some(known) = self.rows.get_mut(&row.id) {
            // What a row can be named for changes with every message after it,
            // and is no news of what it says.
            known.actions = row.actions;
            if *known == row {
                return;
            }
        }
        self.touch(row.id, None);
        self.rows.insert(row.id, row);
    }

    /// The row `id`, which is as it was before, changes, or its text `grew`.
    fn touch(&mut self, id: RowId, grew: Option<Grew>) {
        match self.untold.touched.entry(id) {
            Entry::Vacant(entry) => {
                let row = self.rows.get(&id);
                entry.insert(Touch {
                    was_known: row.is_some(),
                    ran: row.is_some_and(is_running),
                    grew,
                });
            }
            Entry::Occupied(mut entry) => {
                let touch = entry.get_mut();
                touch.grew = match (touch.grew, grew) {
                    (Some(first), Some(more)) if first.path == more.path => Some(first),
                    _ => None,
                };
            }
        }
    }

    /// The rows from `from` up to `before` are `rows` and no others.
    fn keep_only(&mut self, rows: &[Row], from: RowId, before: Option<RowId>) {
        let there: BTreeSet<RowId> = rows.iter().map(|row| row.id).collect();
        let is_gone = |id: &RowId| before.is_none_or(|before| *id < before) && !there.contains(id);
        let known = self.rows.range(from..).map(|(id, _)| *id);
        let gone: Vec<RowId> = known.filter(is_gone).collect();
        let none_stays = !gone.is_empty() && self.rows.keys().next() == gone.first();
        if none_stays && self.first_row > 0 {
            // Some before them may be gone, too.
            self.untold.is_out_of_sight = true;
        }
        for id in gone {
            if let Some(row) = self.rows.remove(&id) {
                self.remove(row);
            }
        }
    }

    /// `row` was taken out.
    fn remove(&mut self, row: Row) {
        let touch = self.untold.touched.remove(&row.id);
        if touch.is_some_and(|touch| !touch.was_known) {
            // Nobody heard of it.
            return;
        }
        let ran = touch.map_or_else(|| is_running(&row), |touch| touch.ran);
        if let (true, Some(header)) = (ran, row.header()) {
            let mut header = header.clone();
            header.state = TurnState::CompletedInterrupted;
            self.untold.cut_off.push(Turn {
                id: row.turn_id.clone(),
                header,
            });
        }
        self.untold.removed.insert(row.id, row);
    }

    fn tell(&mut self) -> Applied {
        if self.untold.is_out_of_sight {
            self.hole = None;
        }
        let Some(hole) = &mut self.hole else {
            return Applied::News(self.news());
        };
        if hole.page.is_some() || mem::replace(&mut hole.was_asked_for, true) {
            return Applied::News(Vec::new());
        }
        Applied::Hole {
            before: hole.before,
        }
    }

    fn news(&mut self) -> Vec<News> {
        self.opening_turn = None;
        // It may have been told of before the turn that failed with it.
        self.note_error();
        let untold = mem::take(&mut self.untold);
        let ended = |turn: Turn| News::TurnEnded { turn, error: None };
        let mut news: Vec<News> = untold.cut_off.into_iter().map(ended).collect();
        if untold.is_out_of_sight {
            news.push(News::CutOutOfSight);
            return news;
        }
        if !untold.removed.is_empty() {
            news.push(News::Removed(untold.removed.into_values().collect()));
        }

        // By turn, each where its first row is.
        let mut turns: Vec<Vec<(&Row, Touch)>> = Vec::new();
        for (id, touch) in untold.touched {
            let Some(row) = self.rows.get(&id) else {
                continue;
            };
            match turns
                .iter_mut()
                .find(|rows| rows[0].0.turn_id == row.turn_id)
            {
                Some(rows) => rows.push((row, touch)),
                None => turns.push(vec![(row, touch)]),
            }
        }
        for rows in turns {
            let (mut began, mut ended) = (None, None);
            for (row, touch) in &rows {
                let Some(header) = row.header() else {
                    continue;
                };
                let turn = Turn {
                    id: row.turn_id.clone(),
                    header: header.clone(),
                };
                let runs = is_running(row);
                if !runs && (touch.ran || !touch.was_known) {
                    ended = Some(News::TurnEnded {
                        turn: turn.clone(),
                        error: error_of(header, &untold.errors),
                    });
                }
                if !touch.ran && (runs || !touch.was_known) {
                    began = Some(News::TurnBegan(turn));
                }
            }
            news.extend(began);
            news.extend(rows.iter().filter_map(|(row, touch)| taken(row, touch)));
            let changed = |(row, touch): &(&Row, Touch)| Changed {
                row_id: row.id,
                grew: touch.grew,
            };
            news.push(News::Rows(rows.iter().map(changed).collect()));
            news.extend(ended);
        }

        if let Some(mut before) = untold.state {
            before.revision = self.state.revision;
            if *before != self.state {
                let subagents = self.new_subagents(&before);
                let is_end = matches!(news.last(), Some(News::TurnEnded { .. }));
                news.insert(news.len() - usize::from(is_end), News::State(before));
                news.extend(subagents);
            }
        }
        news
    }

    /// Those that run and didn't, and those that came and went.
    fn new_subagents(&self, before: &State) -> Vec<News> {
        let (now, before) = (&self.state.subagents, &before.subagents);
        let ran = |session: &str| {
            let mut running = before.running.iter();
            running.any(|child| child.child_session_id == session)
        };
        let runs = now.running.iter().map(|child| &child.child_session_id);
        let mut new: Vec<&String> = runs.filter(|session| !ran(session.as_str())).collect();
        for session in &now.child_session_ids {
            if !before.child_session_ids.contains(session) && !new.contains(&session) {
                new.push(session);
            }
        }
        new.into_iter()
            .map(|session| News::Subagent {
                session: session.clone(),
            })
            .collect()
    }
}

impl Hole {
    /// The rows of `page`, which are all from `from` on up to the hole's end, as
    /// they are by now. `None` when that can't be told: the page was read in the
    /// middle of a frame with more of one of its texts, and may have it already.
    fn up_to_now(&self, page: RowsPage, from: RowId) -> Option<Vec<Row>> {
        let rows = page.rows.into_iter().map(|row| (row.id, row));
        let mut rows: BTreeMap<RowId, Row> = rows.collect();
        for held in self.held.iter().filter(|held| held.to > page.at_seq) {
            for delta in &held.deltas {
                match delta {
                    Delta::Upserted(row) if (from..self.before).contains(&row.id) => {
                        rows.insert(row.id, row.clone());
                    }
                    Delta::Removed(first) => rows.retain(|id, _| id < first),
                    Delta::Grew {
                        row_id,
                        path,
                        append,
                    } => {
                        let row = rows.get_mut(row_id);
                        let Some(text) = row.and_then(|row| row.text_mut(*path)) else {
                            continue;
                        };
                        if held.from < page.at_seq {
                            return None;
                        }
                        text.push_str(append);
                    }
                    Delta::Appended(_) | Delta::Upserted(_) | Delta::State(_) | Delta::Unknown => {}
                }
            }
        }
        Some(rows.into_values().collect())
    }
}

/// `page` has all rows from this one on: 0 when there are none before.
fn first_of(page: &RowsPage) -> RowId {
    match page.rows.first() {
        Some(row) if page.has_more => row.id,
        _ => 0,
    }
}

fn is_running(row: &Row) -> bool {
    row.header()
        .is_some_and(|header| header.state == TurnState::Running)
}

/// Whether `call` started the command that goes on in the background as the work
/// `work_id`: the agent was told so in words.
pub fn has_started(call: &ToolCall, work_id: &str) -> bool {
    let said = call.output.as_ref().map_or("", |output| output.text.as_str());
    call.work_id.as_deref() == Some(work_id) || said.contains(&format!("ID: {work_id}"))
}

/// Whether `row` is the call of a command or a sub-agent that went on in the
/// background in the state `known`. Once that has ended, the row says how.
fn tells_of_its_end(row: &Row, known: &State) -> bool {
    let RowBody::ToolCall(call) = &row.body else {
        return false;
    };
    let mut works = known.background.iter();
    let mut agents = known.subagents.running.iter();
    works.any(|work| work.status == WorkStatus::Running && has_started(call, &work.work_id))
        || agents.any(|agent| agent.tool_call_id.as_deref() == Some(call.tool_call_id.as_str()))
}

/// What the turn with this `header` failed with: the last error there was while
/// it ran.
fn error_of(header: &TurnHeader, errors: &[SessionError]) -> Option<Box<SessionError>> {
    if header.state != TurnState::Failed {
        return None;
    }
    let its_time = header.started_at..=header.ended_at?;
    let error = errors.iter().rfind(|error| its_time.contains(&error.at))?;
    Some(Box::new(error.clone()))
}

/// The command whose message `row` is, when it is new.
fn taken(row: &Row, touch: &Touch) -> Option<News> {
    let RowBody::UserInput(input) = &row.body else {
        return None;
    };
    let command_id = input.source_command_id.clone();
    Some(News::Taken {
        command_id: command_id.filter(|_| !touch.was_known)?,
        turn_id: row.turn_id.clone(),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Map, Value};

    use super::*;
    use crate::drivers::zcode::scripted::Recording;
    use crate::drivers::zcode::types::{topic_of, RowActions};

    fn frame_of(session: &str, from: u64, to: u64, payload: Value) -> Frame {
        let topic = topic_of(session);
        let frame = json!({ "topic": topic, "fromSeq": from, "toSeq": to, "payload": payload });
        serde_json::from_value(frame).unwrap()
    }

    fn frame(from: u64, to: u64, payload: Value) -> Frame {
        frame_of("sess_a", from, to, payload)
    }

    /// A conversation as the JSON of its frames adds up to.
    #[derive(Default)]
    struct Sum {
        rows: BTreeMap<RowId, Value>,
        /// The snapshot, as it is patched.
        state: Map<String, Value>,
        seq: u64,
    }

    impl Sum {
        fn add(&mut self, frame: &Value) {
            self.seq = frame["toSeq"].as_u64().unwrap();
            let payload = &frame["payload"];
            if let Some(snapshot) = payload.get("snapshot") {
                self.state = snapshot.as_object().unwrap().clone();
                self.rows.clear();
                for row in snapshot["rows"]["window"].as_array().unwrap() {
                    self.put(row);
                }
                return;
            }
            for delta in payload["deltas"].as_array().unwrap() {
                match delta["op"].as_str().unwrap() {
                    "row.appended" | "row.upserted" => self.put(&delta["row"]),
                    "row.removed" => {
                        let from = delta["fromRowId"].as_u64().unwrap();
                        self.rows.retain(|id, _| *id < from);
                    }
                    "row.delta" => {
                        let id = delta["rowId"].as_u64().unwrap();
                        let row = self.rows.get_mut(&id).unwrap();
                        let text = &mut row[delta["path"].as_str().unwrap()];
                        let mut longer = text.as_str().unwrap().to_owned();
                        longer.push_str(delta["append"].as_str().unwrap());
                        *text = Value::String(longer);
                    }
                    "state.updated" => {
                        let patch = delta["patch"].as_object().unwrap();
                        self.state.extend(patch.clone());
                    }
                    op => panic!("{op} is new"),
                }
            }
        }

        fn put(&mut self, row: &Value) {
            self.rows.insert(row["rowId"].as_u64().unwrap(), row.clone());
        }

        /// All of it at once, as ZCode sends it to whoever asks now.
        fn snapshot(&self, session: &str) -> Frame {
            let window: Vec<&Value> = self.rows.values().collect();
            let first = self.rows.keys().next();
            let mut snapshot = Value::Object(self.state.clone());
            snapshot["seq"] = json!(self.seq);
            snapshot["rows"] =
                json!({ "window": window, "totalCount": window.len(), "firstRowId": first });
            let payload = json!({ "kind": "snapshot", "snapshot": snapshot });
            frame_of(session, 0, self.seq, payload)
        }

        fn assert_is(&self, rows: &Rows) {
            let read = |row: &Value| -> Row { serde_json::from_value(row.clone()).unwrap() };
            let there: Vec<Row> = self.rows.values().map(read).collect();
            assert!(rows.iter().eq(&there), "{rows:?} isn't {there:?}");
            let mut state = State::default();
            state.patch(self.state.clone());
            assert_eq!(rows.state(), &state);
        }
    }

    /// The frames of each recorded conversation, by its session, as they came and
    /// as they are read.
    fn conversations(recording: &Recording) -> BTreeMap<String, Vec<(Value, Frame)>> {
        let told = recording.told();
        let raw = told.filter(|(method, _)| *method == "v4/conversation/frame");
        let mut conversations: BTreeMap<String, Vec<(Value, Frame)>> = BTreeMap::new();
        for ((_, params), frame) in raw.zip(recording.frames()) {
            let frames = conversations.entry(frame.session.clone()).or_default();
            frames.push((params["frame"].clone(), frame));
        }
        conversations
    }

    /// `row` without its actions, which no news are of.
    fn said(row: &Row) -> Row {
        Row {
            actions: RowActions::default(),
            ..row.clone()
        }
    }

    /// What somebody knows who goes by the news alone.
    #[derive(Default)]
    struct Heard {
        /// As [`said`].
        rows: BTreeMap<RowId, Row>,
        began: Vec<String>,
        ended: Vec<String>,
        /// Each with its turn.
        errors: Vec<(String, String)>,
        taken: Vec<String>,
        grew: usize,
    }

    impl Heard {
        fn hear(&mut self, applied: Applied, rows: &Rows) {
            let news = match applied {
                Applied::News(news) => news,
                missing => panic!("nothing is missing: {missing:?}"),
            };
            for news in news {
                match news {
                    News::TurnBegan(turn) => {
                        assert!(!self.began.contains(&turn.id), "{turn:?} began twice");
                        assert_eq!(self.began.len(), self.ended.len(), "one runs");
                        self.began.push(turn.id);
                    }
                    News::TurnEnded { turn, error } => {
                        assert!(self.began.contains(&turn.id), "{turn:?} never began");
                        assert!(!self.ended.contains(&turn.id), "{turn:?} ended twice");
                        let error = error.map(|error| (turn.id.clone(), error.code));
                        self.errors.extend(error);
                        self.ended.push(turn.id);
                    }
                    News::Taken {
                        command_id,
                        turn_id,
                    } => {
                        assert!(self.began.contains(&turn_id), "{turn_id} never began");
                        assert!(!self.taken.contains(&command_id), "{command_id}");
                        self.taken.push(command_id);
                    }
                    News::Rows(changed) => {
                        for change in changed {
                            self.change(change, rows);
                        }
                    }
                    News::Removed(gone) => {
                        let known = self.rows.split_off(&gone[0].id);
                        let is_known = known.values().cloned().eq(gone.iter().map(said));
                        assert!(is_known, "{gone:?} isn't {known:?}");
                    }
                    News::CutOutOfSight => panic!("all of {rows:?} is known"),
                    News::State(before) => assert_ne!(*before, *rows.state()),
                    News::Subagent { .. } => {}
                }
            }
            let all = self.rows.values().cloned().eq(rows.iter().map(said));
            assert!(all, "not all was told of {rows:?}");
        }

        fn change(&mut self, change: Changed, rows: &Rows) {
            let row = said(rows.get(change.row_id).unwrap());
            if let Some(Grew { path, from }) = change.grew {
                self.grew += 1;
                let mut longer = self.rows[&row.id].clone();
                let text = longer.text_mut(path).unwrap();
                assert_eq!(text.len(), from);
                text.push_str(&row.clone().text_mut(path).unwrap()[from..]);
                assert_eq!(longer, row, "nothing else changed");
            }
            self.rows.insert(row.id, row);
        }

        /// Each turn there is has begun, and all but the one that runs ended.
        fn assert_turns(&self, rows: &Rows) {
            for row in rows.iter().filter(|row| row.header().is_some()) {
                assert!(self.began.contains(&row.turn_id), "{row:?}");
            }
            let running = rows.running_turn().map(|row| &row.turn_id);
            for turn in &self.began {
                assert_eq!(self.ended.contains(turn), running != Some(turn), "{turn}");
            }
        }
    }

    #[test]
    fn it_has_at_any_time_what_the_recorded_frames_add_up_to() {
        let (mut pages_met, mut grew) = (0, 0);
        for recording in Recording::all() {
            let asked = recording.asked();
            let asked = asked.iter().filter(|(method, ..)| method.ends_with("/rowsRange"));
            let read = |page: &Value| -> RowsPage { serde_json::from_value(page.clone()).unwrap() };
            let pages: Vec<RowsPage> = asked.map(|(.., page)| read(page)).collect();
            for (session, frames) in conversations(&recording) {
                let mut sum = Sum::default();
                let mut own = Rows::of_conversation(session.as_str());
                let mut rows = Rows::of_subagent(session.as_str());
                let mut heard = Heard::default();
                for (raw, frame) in frames {
                    sum.add(&raw);
                    assert!(matches!(own.apply(frame.clone()), Applied::News(_)));
                    sum.assert_is(&own);
                    let applied = rows.apply(frame);
                    heard.hear(applied, &rows);
                    sum.assert_is(&rows);

                    // ZCode's own word on what the rows are by now.
                    let position = rows.position().unwrap();
                    for page in &pages {
                        let is_now = page.at_seq == position.seq
                            && page.at_log_epoch == position.log_epoch;
                        if is_now {
                            pages_met += 1;
                            assert!(rows.iter().eq(&page.rows), "{rows:?} isn't {page:?}");
                        }
                    }
                }
                heard.assert_turns(&rows);
                grew += heard.grew;
            }
        }
        // The eighth page was read in the middle of a frame.
        assert_eq!((pages_met, grew), (7, 16));
    }

    #[test]
    fn whatever_is_missed_is_told_from_the_next_snapshot() {
        for recording in Recording::all() {
            for (session, frames) in conversations(&recording) {
                let mut sum = Sum::default();
                for (raw, _) in &frames {
                    sum.add(raw);
                }
                for heard_of in 1..=frames.len() {
                    let mut rows = Rows::of_subagent(session.as_str());
                    let mut heard = Heard::default();
                    for (_, frame) in &frames[..heard_of] {
                        let applied = rows.apply(frame.clone());
                        heard.hear(applied, &rows);
                    }
                    let applied = rows.apply(sum.snapshot(&session));
                    heard.hear(applied, &rows);
                    sum.assert_is(&rows);
                    heard.assert_turns(&rows);
                }
            }
        }
    }

    #[test]
    fn the_turns_of_the_recordings_begin_take_messages_and_fail() {
        for (name, turns, taken, errors) in [
            ("background", 4, vec![2, 3], vec![]),
            ("compact", 4, vec![2, 3, 5], vec![]),
            (
                "failure",
                6,
                vec![2, 3, 4, 6, 7, 9],
                vec![
                    "invalid_model_request",
                    "provider_not_configured",
                    "model_request_failed",
                ],
            ),
            // Those that joined a turn, too.
            ("guide", 3, vec![2, 3, 4, 5, 6], vec![]),
            // One that was edited, by the command that sent it anew.
            ("rewind", 11, vec![2, 3, 4, 5, 6, 8, 10, 11, 12, 13, 14], vec![]),
        ] {
            let frames = Recording::load(&format!("{name}/wire.ndjson")).frames();
            let mut rows = Rows::of_subagent(frames[0].session.as_str());
            let mut heard = Heard::default();
            for frame in frames {
                let applied = rows.apply(frame);
                heard.hear(applied, &rows);
            }
            let taken: Vec<String> = taken.iter().map(|id| format!("cmd-{id}")).collect();
            let codes: Vec<&str> = heard.errors.iter().map(|(_, code)| code.as_str()).collect();
            assert_eq!(heard.ended.len(), turns, "{name}");
            assert_eq!(heard.taken, taken, "{name}");
            assert_eq!(codes, errors, "{name}");
        }
    }

    #[test]
    fn an_error_is_told_of_the_turn_that_failed_with_it() {
        // One turn is refused with a 400, the next one with a 401, and only that
        // error is in the snapshot after both.
        let recording = Recording::load("failure/wire.ndjson");
        let (session, frames) = conversations(&recording).pop_first().unwrap();
        let mut sum = Sum::default();
        for (raw, _) in &frames[..6] {
            sum.add(raw);
        }
        let mut rows = Rows::of_subagent(session.as_str());
        let mut heard = Heard::default();
        for frame in [frames[0].1.clone(), sum.snapshot(&session)] {
            let applied = rows.apply(frame);
            heard.hear(applied, &rows);
        }
        let last = "provider_not_configured".to_owned();
        assert_eq!(heard.ended.len(), 2);
        assert_eq!(heard.errors, [(heard.ended[1].clone(), last)]);
    }

    fn header(id: RowId, turn: &str, state: &str) -> Value {
        json!({
            "rowId": id, "turnId": turn, "kind": "turnHeader", "origin": "userInput",
            "state": state,
        })
    }

    fn input(id: RowId, turn: &str, command: &str) -> Value {
        json!({
            "rowId": id, "turnId": turn, "kind": "userInput", "origin": "realUser",
            "text": "hi", "sourceCommandId": command,
        })
    }

    fn reply(id: RowId, turn: &str, text: &str, state: &str) -> Value {
        json!({
            "rowId": id, "turnId": turn, "kind": "assistantText", "text": text,
            "state": state,
        })
    }

    /// A snapshot with the last rows of a conversation whose first one is 1.
    fn snapshot(seq: u64, window: Vec<Value>, state: Value) -> Frame {
        let mut snapshot = state;
        snapshot["sessionId"] = json!("sess_a");
        if snapshot["logEpoch"].is_null() {
            snapshot["logEpoch"] = json!("epoch");
        }
        snapshot["seq"] = json!(seq);
        snapshot["rows"] = json!({ "window": window, "totalCount": 99, "firstRowId": 1 });
        let payload = json!({ "kind": "snapshot", "snapshot": snapshot });
        frame(0, seq, payload)
    }

    fn deltas(from: u64, to: u64, deltas: Vec<Value>) -> Frame {
        frame(from, to, json!({ "kind": "deltas", "deltas": deltas }))
    }

    fn appended(row: Value) -> Value {
        json!({ "op": "row.appended", "row": row })
    }

    fn upserted(row: Value) -> Value {
        json!({ "op": "row.upserted", "row": row })
    }

    fn grew(id: RowId, append: &str) -> Value {
        json!({ "op": "row.delta", "rowId": id, "path": "text", "append": append })
    }

    fn removed(from: RowId) -> Value {
        json!({ "op": "row.removed", "fromRowId": from })
    }

    fn patched(patch: Value) -> Value {
        json!({ "op": "state.updated", "patch": patch })
    }

    fn page(at_seq: u64, rows: Vec<Value>, has_more: bool) -> RowsPage {
        let page = json!({
            "rows": rows, "atSeq": at_seq, "atLogEpoch": "epoch", "hasMore": has_more,
        });
        serde_json::from_value(page).unwrap()
    }

    /// What was told, in short.
    fn told(applied: Applied) -> Vec<String> {
        let news = match applied {
            Applied::News(news) => news,
            Applied::Gap => return vec!["gap".to_owned()],
            Applied::Hole { before } => return vec![format!("hole before {before}")],
        };
        let short = |news: &News| match news {
            News::TurnBegan(turn) => format!("{} began", turn.id),
            News::Taken {
                command_id,
                turn_id,
            } => format!("{turn_id} took {command_id}"),
            News::Rows(rows) => {
                let ids: Vec<RowId> = rows.iter().map(|row| row.row_id).collect();
                format!("rows {ids:?}")
            }
            News::Removed(rows) => {
                let ids: Vec<RowId> = rows.iter().map(|row| row.id).collect();
                format!("removed {ids:?}")
            }
            News::CutOutOfSight => "cut out of sight".to_owned(),
            News::State(_) => "state".to_owned(),
            News::TurnEnded { turn, error } => match error {
                Some(error) => format!("{} {:?}: {}", turn.id, turn.header.state, error.code),
                None => format!("{} {:?}", turn.id, turn.header.state),
            },
            News::Subagent { session } => format!("sub-agent {session}"),
        };
        news.iter().map(short).collect()
    }

    const NOTHING: [&str; 0] = [];

    /// A new conversation, followed from its start.
    fn new() -> Rows {
        let mut rows = Rows::of_conversation("sess_a");
        assert_eq!(told(rows.apply(snapshot(1, vec![], json!({})))), NOTHING);
        rows
    }

    #[test]
    fn after_a_frame_that_cant_be_read_it_is_followed_anew() {
        let mut rows = new();
        assert_eq!(told(rows.miss()), ["gap"]);
        assert_eq!((rows.goes_on_from(), rows.is_caught_up()), (None, false));
        // It was another conversation's.
        assert_eq!(told(rows.apply(snapshot(1, vec![], json!({})))), NOTHING);
        assert_eq!((rows.goes_on_from(), rows.is_caught_up()), (rows.position(), true));
    }

    #[test]
    fn a_turn_that_passed_in_a_gap_begins_and_ends_all_the_same() {
        let mut rows = new();
        let late = deltas(4, 5, vec![appended(reply(3, "t1", "done", "complete"))]);
        assert_eq!(told(rows.apply(late)), ["gap"]);
        assert_eq!(told(rows.apply(deltas(5, 6, vec![]))), NOTHING, "said once");
        assert_eq!(rows.position().unwrap().seq, 1);

        let window = vec![
            header(1, "t1", "completedSuccess"),
            input(2, "t1", "c_1"),
            reply(3, "t1", "done", "complete"),
        ];
        assert_eq!(
            told(rows.apply(snapshot(9, window, json!({})))),
            [
                "t1 began",
                "t1 took c_1",
                "rows [1, 2, 3]",
                "t1 CompletedSuccess",
            ]
        );
        let old = deltas(8, 9, vec![removed(1)]);
        assert_eq!(told(rows.apply(old)), NOTHING);
    }

    #[test]
    fn a_gap_ends_with_the_deltas_that_were_missing() {
        let mut rows = new();
        assert_eq!(told(rows.apply(deltas(4, 5, vec![]))), ["gap"]);
        let missing = deltas(1, 5, vec![appended(header(1, "t1", "running"))]);
        assert_eq!(told(rows.apply(missing)), ["t1 began", "rows [1]"]);
        let next = rows.apply(deltas(7, 8, vec![]));
        assert_eq!(told(next), ["gap"], "another one");
    }

    #[test]
    fn what_can_be_done_with_a_message_is_kept_and_is_no_news() {
        let editable = |row: Value| {
            let mut row = row;
            row["actions"] = json!({ "canEdit": true });
            row
        };
        // The conversation's last message, until the next one.
        let window = vec![
            header(1, "t1", "completedSuccess"),
            editable(input(2, "t1", "c_1")),
        ];
        let mut rows = Rows::of_conversation("sess_a");
        assert_eq!(told(rows.apply(snapshot(9, window, json!({})))), NOTHING);
        assert!(rows.get(2).unwrap().actions.can_edit);

        let next = vec![
            appended(header(3, "t2", "running")),
            appended(input(4, "t2", "c_2")),
            upserted(input(2, "t1", "c_1")),
        ];
        assert_eq!(
            told(rows.apply(deltas(9, 10, next))),
            ["t2 began", "t2 took c_2", "rows [3, 4]"]
        );
        assert!(!rows.get(2).unwrap().actions.can_edit);
        let last = vec![upserted(editable(input(4, "t2", "c_2")))];
        assert_eq!(told(rows.apply(deltas(10, 11, last))), NOTHING);
        assert!(rows.get(4).unwrap().actions.can_edit);
    }

    /// A turn runs, and by the next snapshot much came after it.
    fn with_a_hole() -> Rows {
        let mut rows = new();
        let begin = vec![
            appended(header(1, "t1", "running")),
            appended(reply(3, "t1", "one", "streaming")),
        ];
        let applied = rows.apply(deltas(1, 2, begin));
        assert_eq!(told(applied), ["t1 began", "rows [1, 3]"]);
        let window = vec![header(30, "t3", "running"), input(31, "t3", "c_3")];
        let applied = rows.apply(snapshot(50, window, json!({})));
        assert_eq!(told(applied), ["hole before 30"]);
        rows
    }

    /// The first turn's rows as they were when it had ended.
    fn first_turn(text: &str) -> Vec<Value> {
        vec![
            header(1, "t1", "completedSuccess"),
            reply(3, "t1", text, "complete"),
        ]
    }

    #[test]
    fn the_call_of_a_command_that_ended_in_the_background_is_read_again() {
        let call = |said: &str| {
            json!({
                "rowId": 3, "turnId": "t1", "kind": "toolCall", "toolCallId": "c1",
                "toolName": "Bash", "status": "success", "output": { "text": said },
            })
        };
        let last = || vec![header(4, "t2", "completedSuccess"), input(5, "t2", "c_2")];
        let mut begin = vec![
            appended(header(1, "t1", "completedSuccess")),
            appended(call("Command running in background with ID: exec_1. Go on.")),
        ];
        begin.extend(last().into_iter().map(appended));
        let work = json!({ "workId": "exec_1", "kind": "bash", "status": "running" });
        begin.push(patched(json!({ "backgroundWorks": [work] })));
        let mut rows = new();
        rows.apply(deltas(1, 2, begin));

        let applied = rows.apply(snapshot(9, last(), json!({ "backgroundWorks": [] })));
        assert_eq!(told(applied), ["hole before 4"]);
        let first = vec![header(1, "t1", "completedSuccess"), call("It has ended.")];
        assert_eq!(told(rows.fill(4, page(9, first, false))), ["rows [3]", "state"]);
        let again = rows.apply(snapshot(10, last(), json!({ "backgroundWorks": [] })));
        assert_eq!(told(again), NOTHING, "nothing goes on any more");
    }

    #[test]
    fn the_call_of_a_sub_agent_that_ended_in_the_background_is_read_again() {
        let call = |status: &str| {
            json!({
                "rowId": 2, "turnId": "t1", "kind": "toolCall", "toolCallId": "c1",
                "toolName": "Agent", "status": status,
            })
        };
        let agent = |status: &str| {
            json!({
                "rowId": 3, "turnId": "t1", "kind": "subagent", "parentToolCallId": "c1",
                "subagentType": "Explore", "childSessionId": "s1", "status": status,
            })
        };
        let running = json!([{ "childSessionId": "s1", "toolCallId": "c1" }]);
        let begin = vec![
            appended(header(1, "t1", "completedSuccess")),
            appended(call("success")),
            appended(agent("running")),
            patched(json!({ "subagents": { "childSessionIds": ["s1"], "running": running } })),
        ];
        let mut rows = new();
        rows.apply(deltas(1, 2, begin));

        // The window begins with the sub-agent's own row.
        let over = json!({ "subagents": { "childSessionIds": ["s1"], "running": [] } });
        let applied = rows.apply(snapshot(9, vec![agent("cancelled")], over));
        assert_eq!(told(applied), ["hole before 3"]);
        let first = vec![header(1, "t1", "completedSuccess"), call("cancelled")];
        let filled = rows.fill(3, page(9, first, false));
        assert_eq!(told(filled), ["rows [2, 3]", "state"]);
    }

    #[test]
    fn a_hole_is_filled_page_by_page_and_the_news_wait_for_it() {
        let mut rows = with_a_hole();
        let more = deltas(50, 51, vec![appended(reply(32, "t3", "new", "streaming"))]);
        assert_eq!(told(rows.apply(more)), NOTHING);
        let newer = vec![header(20, "t2", "completedSuccess"), input(21, "t2", "c_2")];
        let applied = rows.fill(30, page(50, newer, true));
        assert_eq!(told(applied), ["hole before 20"]);
        assert_eq!(
            told(rows.fill(20, page(51, first_turn("one two"), false))),
            [
                "rows [1, 3]",
                "t1 CompletedSuccess",
                "t2 began",
                "t2 took c_2",
                "rows [20, 21]",
                "t2 CompletedSuccess",
                "t3 began",
                "t3 took c_3",
                "rows [30, 31, 32]",
            ]
        );
    }

    #[test]
    fn no_turn_is_told_before_the_end_of_the_one_that_ran() {
        let mut rows = with_a_hole();
        assert!(!rows.is_caught_up());
        // The page couldn't be read. Whatever comes meanwhile has to wait.
        let ended = || header(30, "t3", "completedSuccess");
        let end = deltas(50, 51, vec![upserted(ended())]);
        assert_eq!(told(rows.apply(end)), NOTHING);
        let window = vec![ended(), input(31, "t3", "c_3"), header(40, "t4", "running")];
        let later = snapshot(60, window, json!({}));
        assert_eq!(told(rows.apply(later)), NOTHING, "it was asked for");

        let other = rows.fill(20, page(60, vec![], false));
        assert_eq!(told(other), ["hole before 30"], "it is another page's");
        let old = rows.fill(30, page(55, first_turn("one"), false));
        assert_eq!(told(old), ["hole before 30"], "from before the snapshot");
        assert_eq!(
            told(rows.fill(30, page(60, first_turn("one two"), false))),
            [
                "rows [1, 3]",
                "t1 CompletedSuccess",
                "t3 began",
                "t3 took c_3",
                "rows [30, 31]",
                "t3 CompletedSuccess",
                "t4 began",
                "rows [40]",
            ]
        );
        assert!(rows.is_caught_up());
    }

    /// The text of row 3.
    fn text(rows: &Rows) -> &str {
        match &rows.get(3).unwrap().body {
            RowBody::AssistantText(reply) => &reply.text,
            body => panic!("{body:?}"),
        }
    }

    #[test]
    fn a_page_from_before_the_last_deltas_is_brought_up_to_date() {
        let ids = |rows: &Rows| -> Vec<RowId> { rows.iter().map(|row| row.id).collect() };
        let mut rows = with_a_hole();
        // The conversation goes back to row 20 and on from there.
        let cut = vec![removed(20), appended(header(40, "t4", "running"))];
        assert_eq!(told(rows.apply(deltas(50, 51, cut))), NOTHING);
        let mut read = first_turn("one two");
        read.push(header(20, "t2", "completedSuccess"));
        assert_eq!(
            told(rows.fill(30, page(50, read, false))),
            [
                "rows [1, 3]",
                "t1 CompletedSuccess",
                "t4 began",
                "rows [40]",
            ]
        );
        assert_eq!(ids(&rows), [1, 3, 40]);

        // A text that goes on, and a row that is written anew.
        let mut rows = with_a_hole();
        let more = deltas(50, 60, vec![grew(3, " two")]);
        assert_eq!(told(rows.apply(more)), NOTHING);
        let last = upserted(header(20, "t2", "completedSuccess"));
        let last = deltas(60, 70, vec![grew(3, " three"), last]);
        assert_eq!(told(rows.apply(last)), NOTHING);
        let mut read = first_turn("one two");
        read.push(header(20, "t2", "running"));
        let applied = rows.fill(30, page(60, read, false));
        assert_eq!(told(applied).len(), 8);
        assert_eq!(text(&rows), "one two three");
        assert_eq!(rows.running_turn().unwrap().id, 30);
    }

    #[test]
    fn a_page_that_is_ahead_of_the_frames_waits_for_them() {
        let mut rows = with_a_hole();
        let read = || page(60, first_turn("one two"), false);
        assert_eq!(told(rows.fill(30, read())), NOTHING);
        let known = deltas(50, 60, vec![grew(3, " two")]);
        assert_eq!(told(rows.apply(known)).len(), 5);
        assert_eq!(text(&rows), "one two");
        let new = deltas(60, 80, vec![grew(3, " three")]);
        assert_eq!(told(rows.apply(new)), ["rows [3]"]);
        assert_eq!(text(&rows), "one two three");

        // Whether the text has what a frame says that was only half told by
        // then, nobody knows.
        let mut rows = with_a_hole();
        assert_eq!(told(rows.fill(30, read())), NOTHING);
        let half = deltas(50, 65, vec![grew(3, " two three")]);
        assert_eq!(told(rows.apply(half)), ["hole before 30"]);
        let applied = rows.fill(30, page(65, first_turn("one two three"), false));
        assert_eq!(told(applied).len(), 5);
        assert_eq!(text(&rows), "one two three");
    }

    #[test]
    fn a_conversation_opens_with_the_turn_that_runs_and_a_sub_agents_with_all() {
        let window = vec![
            header(1, "t1", "completedSuccess"),
            input(2, "t1", "c_1"),
            header(3, "t2", "running"),
            input(4, "t2", "c_2"),
        ];
        let opening = snapshot(9, window, json!({ "meta": { "title": "One" } }));
        let mut own = Rows::of_conversation("sess_a");
        assert_eq!(
            told(own.apply(opening.clone())),
            ["t2 began", "t2 took c_2", "rows [3, 4]", "state"]
        );
        let mut child = Rows::of_subagent("sess_a");
        assert_eq!(
            told(child.apply(opening)),
            [
                "t1 began",
                "t1 took c_1",
                "rows [1, 2]",
                "t1 CompletedSuccess",
                "t2 began",
                "t2 took c_2",
                "rows [3, 4]",
                "state",
            ]
        );
    }

    #[test]
    fn a_conversation_reads_back_to_the_header_of_the_turn_that_runs() {
        let control = json!({ "control": { "activeWorks": [{ "kind": "primaryTurn" }] } });
        let window = vec![reply(60, "t2", "x", "streaming")];
        let mut rows = Rows::of_conversation("sess_a");
        let applied = rows.apply(snapshot(9, window, control));
        assert_eq!(told(applied), ["hole before 60"]);
        let older = vec![
            header(40, "t1", "completedSuccess"),
            header(50, "t2", "running"),
            input(51, "t2", "c_2"),
        ];
        assert_eq!(
            told(rows.fill(60, page(9, older, true))),
            ["t2 began", "t2 took c_2", "rows [50, 51, 60]", "state"]
        );

        // What came before the rows it has is history's.
        let old = deltas(9, 10, vec![upserted(reply(5, "t1", "late", "complete"))]);
        assert_eq!(told(rows.apply(old)), NOTHING);
        assert_eq!(rows.get(5), None);
    }

    #[test]
    fn what_goes_on_while_a_conversation_opens_is_told() {
        let control = json!({ "control": { "activeWorks": [{ "kind": "primaryTurn" }] } });
        let window = vec![reply(60, "t2", "x", "complete")];
        let mut rows = Rows::of_conversation("sess_a");
        let applied = rows.apply(snapshot(9, window, control));
        assert_eq!(told(applied), ["hole before 60"]);
        let more = vec![
            upserted(header(50, "t2", "completedSuccess")),
            appended(header(61, "t3", "completedSuccess")),
        ];
        assert_eq!(told(rows.apply(deltas(9, 11, more))), NOTHING);
        let older = vec![
            header(40, "t1", "completedSuccess"),
            header(50, "t2", "completedSuccess"),
        ];
        assert_eq!(
            told(rows.fill(60, page(11, older, true))),
            [
                "t2 began",
                "rows [50, 60]",
                "t2 CompletedSuccess",
                "t3 began",
                "rows [61]",
                "state",
                "t3 CompletedSuccess",
            ]
        );
    }

    /// Opened again with two turns, after others that aren't here.
    fn with_older_rows() -> Rows {
        let window = vec![
            header(41, "t5", "completedSuccess"),
            input(42, "t5", "c_5"),
            header(81, "t6", "completedSuccess"),
        ];
        let mut rows = Rows::of_conversation("sess_a");
        assert_eq!(told(rows.apply(snapshot(9, window, json!({})))), NOTHING);
        assert_eq!(rows.older_before(), Some(41));
        rows
    }

    #[test]
    fn older_rows_that_come_to_light_are_no_news() {
        let mut rows = with_older_rows();
        let cut = deltas(9, 10, vec![removed(81)]);
        assert_eq!(told(rows.apply(cut)), ["removed [81]"]);
        // With fewer rows left, the window begins earlier.
        let window = vec![
            header(21, "t3", "completedSuccess"),
            header(41, "t5", "completedSuccess"),
            input(42, "t5", "c_5"),
        ];
        assert_eq!(told(rows.apply(snapshot(11, window, json!({})))), NOTHING);
        assert_eq!(rows.older_before(), Some(21));

        // The driver looks for the message to rewind to, and so the place of the
        // cut is known.
        let older = vec![header(5, "t2", "completedSuccess"), input(6, "t2", "c_2")];
        assert_eq!(told(rows.fill(21, page(11, older, true))), NOTHING);
        assert_eq!(rows.older_before(), Some(5));
        let cut = deltas(11, 12, vec![removed(5)]);
        assert_eq!(told(rows.apply(cut)), ["removed [5, 6, 21, 41, 42]"]);
    }

    #[test]
    fn what_was_there_before_a_cut_is_no_news() {
        // The cut takes all the rows it has here.
        let mut rows = with_older_rows();
        let cut = deltas(9, 10, vec![removed(41)]);
        assert_eq!(told(rows.apply(cut)), ["removed [41, 42, 81]"]);
        let window = vec![header(1, "t1", "completedSuccess"), input(2, "t1", "c_1")];
        assert_eq!(told(rows.apply(snapshot(11, window, json!({})))), NOTHING);
        assert_eq!(rows.older_before(), None);
        let next = deltas(11, 12, vec![appended(header(101, "t7", "running"))]);
        assert_eq!(told(rows.apply(next)), ["t7 began", "rows [101]"]);
    }

    #[test]
    fn a_cut_before_all_it_has_is_the_last_it_tells() {
        let running = || {
            let mut rows = with_older_rows();
            let begin = deltas(9, 10, vec![appended(header(90, "t7", "running"))]);
            assert_eq!(told(rows.apply(begin)), ["t7 began", "rows [90]"]);
            rows
        };
        let new = || header(101, "t8", "running");
        let last = ["t7 CompletedInterrupted", "cut out of sight"];

        let mut rows = running();
        let cut = deltas(10, 11, vec![removed(5), appended(new())]);
        assert_eq!(told(rows.apply(cut)), last);

        // It was missed, and the snapshot has it.
        let mut rows = running();
        let window = vec![
            header(1, "t1", "completedSuccess"),
            input(2, "t1", "c_1"),
            new(),
        ];
        assert_eq!(told(rows.apply(snapshot(20, window, json!({})))), last);

        // Other rows are missing, which make no difference any more.
        let mut rows = running();
        let window = vec![header(150, "t9", "running")];
        let applied = rows.apply(snapshot(20, window, json!({})));
        assert_eq!(told(applied), ["hole before 150"]);
        let cut = deltas(20, 21, vec![removed(5)]);
        assert_eq!(told(rows.apply(cut)), last);
    }

    #[test]
    fn a_turn_that_is_taken_away_while_it_runs_has_ended() {
        let mut rows = new();
        let begin = vec![
            appended(header(1, "t1", "running")),
            appended(input(2, "t1", "c_1")),
        ];
        rows.apply(deltas(1, 2, begin));
        assert_eq!(
            told(rows.apply(deltas(2, 3, vec![removed(1)]))),
            ["t1 CompletedInterrupted", "removed [1, 2]"]
        );
        let passing = vec![appended(header(3, "t2", "running")), removed(3)];
        assert_eq!(told(rows.apply(deltas(3, 4, passing))), NOTHING);
    }

    #[test]
    fn a_turns_error_is_told_also_when_the_next_turn_has_cleared_it() {
        let timed = |id: RowId, turn: &str, state: &str, started: u64, ended: Option<u64>| {
            let mut header = header(id, turn, state);
            header["startedAt"] = json!(started);
            header["endedAt"] = json!(ended);
            header
        };
        let failed = |code: &str, at: u64| {
            let error = json!({ "code": code, "at": at });
            patched(json!({ "control": { "lastError": error } }))
        };
        let mut rows = new();
        let begin = vec![appended(timed(1, "t1", "running", 10, None))];
        rows.apply(deltas(1, 2, begin));
        let both = vec![
            failed("boom", 20),
            upserted(timed(1, "t1", "failed", 10, Some(20))),
            patched(json!({ "control": {} })),
            appended(timed(2, "t2", "running", 21, None)),
        ];
        assert_eq!(
            told(rows.apply(deltas(2, 3, both))),
            ["rows [1]", "t1 Failed: boom", "t2 began", "rows [2]"]
        );

        // The error comes first, then the end, and then a turn that fails without
        // one.
        let error = deltas(3, 4, vec![failed("bang", 30)]);
        assert_eq!(told(rows.apply(error)), ["state"]);
        let end = vec![
            upserted(timed(2, "t2", "failed", 21, Some(30))),
            appended(timed(3, "t3", "failed", 31, Some(32))),
        ];
        assert_eq!(
            told(rows.apply(deltas(4, 5, end))),
            [
                "rows [2]",
                "t2 Failed: bang",
                "t3 began",
                "rows [3]",
                "t3 Failed",
            ]
        );
    }

    #[test]
    fn a_text_that_grew_says_from_where() {
        let mut rows = new();
        let begin = appended(reply(3, "t1", "a", "streaming"));
        rows.apply(deltas(1, 2, vec![begin]));
        let applied = rows.apply(deltas(2, 3, vec![grew(3, "b"), grew(3, "c")]));
        let grown = Changed {
            row_id: 3,
            grew: Some(Grew {
                path: TextPath::Text,
                from: 1,
            }),
        };
        assert_eq!(applied, Applied::News(vec![News::Rows(vec![grown])]));

        let end = upserted(reply(3, "t1", "abcd", "complete"));
        let applied = rows.apply(deltas(3, 4, vec![grew(3, "d"), end]));
        let changed = Changed {
            row_id: 3,
            grew: None,
        };
        assert_eq!(applied, Applied::News(vec![News::Rows(vec![changed])]));
    }

    #[test]
    fn a_sub_agent_is_told_each_time_it_begins() {
        let subagents = |all: &[&str], running: &[&str]| {
            let running = running.iter().map(|id| json!({ "childSessionId": id }));
            let running: Vec<Value> = running.collect();
            json!({ "subagents": { "childSessionIds": all, "running": running } })
        };
        let mut rows = Rows::of_conversation("sess_a");
        let opening = snapshot(1, vec![], subagents(&["s0", "s1"], &["s1"]));
        assert_eq!(told(rows.apply(opening)), ["state", "sub-agent s1"]);
        let over = patched(subagents(&["s0", "s1"], &[]));
        assert_eq!(told(rows.apply(deltas(1, 2, vec![over]))), ["state"]);
        // One again, and one that came and went.
        let more = patched(subagents(&["s0", "s1", "s2"], &["s1"]));
        assert_eq!(
            told(rows.apply(deltas(2, 3, vec![more]))),
            ["state", "sub-agent s1", "sub-agent s2"]
        );
    }

    #[test]
    fn another_count_of_the_same_conversation_is_no_news() {
        let window = || vec![header(1, "t1", "completedSuccess"), input(2, "t1", "c_1")];
        let mut rows = Rows::of_subagent("sess_a");
        assert_eq!(told(rows.apply(snapshot(9, window(), json!({})))).len(), 4);
        let again = snapshot(1, window(), json!({ "logEpoch": "other" }));
        assert_eq!(told(rows.apply(again)), NOTHING);
        let base = rows.base().unwrap();
        assert_eq!(base.log_epoch, "other");
        let next = deltas(1, 2, vec![appended(header(3, "t2", "running"))]);
        assert_eq!(told(rows.apply(next)), ["t2 began", "rows [3]"]);
        assert_eq!(rows.running_turn().unwrap().id, 3);
    }

    #[test]
    fn another_conversations_frame_and_an_old_snapshot_change_nothing() {
        let mut rows = Rows::of_subagent("sess_a");
        assert!(!rows.is_caught_up());
        let window = || vec![header(1, "t1", "completedSuccess")];
        let foreign = Frame {
            session: "sess_b".to_owned(),
            ..snapshot(9, window(), json!({}))
        };
        assert_eq!(told(rows.apply(foreign)), NOTHING);
        assert_eq!(rows.position(), None);

        assert_eq!(told(rows.apply(snapshot(9, window(), json!({})))).len(), 3);
        assert!(rows.is_caught_up());
        let old = snapshot(8, vec![], json!({ "revision": 7 }));
        assert_eq!(told(rows.apply(old)), NOTHING);
        assert_eq!(rows.position().unwrap().seq, 9);
        assert_eq!(rows.iter().count(), 1);

        assert_eq!(told(rows.apply(deltas(10, 11, vec![]))), ["gap"]);
        assert!(!rows.is_caught_up());
        assert_eq!(told(rows.apply(snapshot(11, window(), json!({})))), NOTHING);
        assert!(rows.is_caught_up());
    }
}
