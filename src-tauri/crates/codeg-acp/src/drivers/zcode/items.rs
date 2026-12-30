//! zcode driver: `items`. A conversation's rows and state as its items, its
//! requests and its background work.
//!
//! [`Projector`] makes the items of a row anew whenever it changes, with the
//! functions history makes them with (`codeg_history::parsers::zcode::rows`): a
//! row's `entity_id` and `tool_call_id` are the ids ZCode's database has, so a
//! live item has the id and the body the same row gives in history. What is new
//! in them is told, and nothing when a row changed in something else.
//!
//! Every item comes from here: also a goal's card, the list of things to do,
//! compactions, background work, a failed turn's error, and that rows are gone
//! (`thread.truncate`). What the projector makes nothing of, the driver reads
//! for itself: the title, the options, context usage, retries
//! ([`State`](super::types::State)), and where turns start and end.
//!
//! # How the driver uses it
//!
//! What [`Rows`] says is new is first [explained](Projector::explained). For each
//! [`News`] of that, in order, the driver:
//!
//! 1. for [`News::TurnBegan`] of its own conversation, finds out which of
//!    Codeg's turns that is ([`turn`](super::turn)), and says so
//!    ([`Projector::set_turn`]). The message that began it was
//!    [claimed](Projector::claim) before it was sent;
//! 2. calls [`Projector::apply`];
//! 3. delivers every [`Out`], in order;
//! 4. for [`News::TurnEnded`], only then ends the turn.
//!
//! [`News::CutOutOfSight`] is the driver's own: it ends the connection as when
//! the process is gone, and [settles](Projector::settle) what is open.
//!
//! None of it waits for anything, but for the file that may have the reason of a
//! failure, so it runs under the session's lock; the `Out`s are delivered after
//! that is released.
//!
//! The news of sub-agents' conversations, however deep, go through the same
//! projector, with their own [`Rows`]. It knows each by the
//! [row](super::types::Subagent) of the conversation above, which comes before
//! the [`News::Subagent`] the driver follows it for; what it doesn't know, it
//! makes nothing of. Nobody is told which of Codeg's turns theirs are: they go
//! with the item above them. What they ask is in the main conversation's state.
//!
//! After a break there is nothing else to do: [`Rows`] finds out what is new.
//!
//! # What isn't as simple as a row
//!
//! - **Sub-agents.** The call that started one and its [row](super::types::Subagent)
//!   are one item and the link to the conversation, under which all that the
//!   sub-agent does is nested. When the row says that it is over, whatever is
//!   still open below it ends too: nobody may follow its conversation any more.
//! - **The output limit.** A text that goes on in another message is that one's
//!   from then on, and its item goes along (`item.rebind`).
//! - **Goals.** Their cards come from all the rows there are, as they do in
//!   history. The one that closes a goal is told when its last turn has ended,
//!   behind what the turn says of its end.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::mem;
use std::path::PathBuf;

use codeg_history::item_ids::zcode::{item_id, ItemRef};
use codeg_history::parsers::zcode::rows::{
    change_of, items_of, with_goal_cards, Begins, CallRow, Check, ChildRow, CompactionRow,
    Outcome, PictureRow, Row as ShownRow, Shows, UserRow,
};
use codeg_protocol::agent::{
    AgentEvent, CancelCause, CredentialBinding, Item, ItemBody, ItemId, ItemStatus, Request,
    RequestAnswer, RequestId, TextChannel, TurnId, UserBlock, UserMessageSource,
};

use super::background::Background;
use super::limits::{classify, stored_error, unexplained};
use super::requests::{NotTaken, Reply, RequestCx, Requests};
use super::rows::{News, Rows, Turn};
use super::types::{
    CompactOrigin, CompactStatus, GoalOutcome, GoalStatus, InputOrigin, InteractionPayload, Marker,
    MarkerRow, PendingInteraction, Row, RowBody, RowId, SessionError, State, Subagent,
    SubagentStatus, ToolCall, ToolStatus, TurnOrigin, TurnState, UserInput,
};
use crate::driver::McpServer;
use crate::drivers::CODEG_MCP_SERVER;

/// [`UserInput::input_kind`](super::types::UserInput::input_kind) of a goal.
const GOAL_INPUT: &str = "sendGoalCommand";

/// What the driver has to do for news.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    /// Publish it.
    Event(AgentEvent),
    /// Open it at the broker, whose answer comes back through
    /// [`Projector::answer`].
    Open(Request),
    /// Withdraw it at the broker.
    Withdraw {
        request_id: RequestId,
        cause: CancelCause,
    },
    /// Send it to ZCode ([`Reply::send`]). One that [`Projector::answer`] made is
    /// `respond`'s to wait for. Any other is Codeg's own answer to what it can't ask
    /// the user or has no need to, and nobody waits for it. A request of either that
    /// stays [answered](Projector::is_answered) is
    /// [asked again](Projector::undelivered).
    Reply(Reply),
    /// Codeg couldn't ask the user what ZCode calls `name`, and the
    /// [`Self::Reply`] next to this declines it: say so in the conversation.
    Declined { name: String },
}

/// What a [`Projector`] is for.
#[derive(Debug, Clone)]
pub struct ProjectorCx {
    /// The transcript segment its items are keyed under.
    pub segment: String,
    /// The conversation's own session.
    pub session: String,
    /// The folder it works in.
    pub directory: PathBuf,
    /// What a usage limit in it is a limit of.
    pub binding: CredentialBinding,
    /// ZCode's database. A test has one only where that is what it is about.
    pub database: Option<PathBuf>,
}

/// A user message the driver sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub op_id: String,
    /// [`UserMessageSource::Prompt`] or [`UserMessageSource::Steer`]: what it was
    /// sent as. ZCode may have made a turn of a steer, and history knows only
    /// that, so what it became is shown.
    pub source: UserMessageSource,
}

/// The call that started a sub-agent.
#[derive(Debug, Clone)]
struct Launch {
    /// The conversation it is in.
    session: String,
    item_id: ItemId,
    turn_id: Option<TurnId>,
    /// No turn waits for the sub-agent, or for the one that started it.
    in_background: bool,
}

/// Where the items of a conversation go.
#[derive(Clone, Copy)]
pub struct Place<'a> {
    pub segment: &'a str,
    pub session: &'a str,
    turns: &'a HashMap<String, TurnId>,
    /// `None` for the main conversation.
    launch: Option<&'a Launch>,
}

impl<'a> Place<'a> {
    fn of(
        cx: &'a ProjectorCx,
        turns: &'a HashMap<String, TurnId>,
        launches: &'a HashMap<String, Launch>,
        session: &'a str,
    ) -> Self {
        Self {
            segment: &cx.segment,
            session,
            turns,
            launch: launches.get(session),
        }
    }

    /// Codeg's turn for what is in ZCode's turn `zcode_turn`. One from before
    /// this connection is history's, where it has ZCode's name.
    pub fn turn(&self, zcode_turn: &str) -> Option<TurnId> {
        match self.launch {
            Some(launch) => launch.turn_id.clone(),
            None => {
                let known = self.turns.get(zcode_turn).cloned();
                Some(known.unwrap_or_else(|| TurnId::new(zcode_turn)))
            }
        }
    }

    /// What all that belongs to no other item is nested under.
    pub fn parent(&self) -> Option<&'a ItemId> {
        self.launch.map(|launch| &launch.item_id)
    }

    pub fn item_id(&self, item: ItemRef<'_>) -> ItemId {
        item_id(self.segment, self.session, item)
    }

    /// The items of `row`, as history has them.
    fn items_of(&self, row: &ShownRow) -> Vec<Item> {
        let turn_id = self.turn(&row.turn);
        let mut items = items_of(self.segment, self.session, row);
        for item in &mut items {
            item.turn_id.clone_from(&turn_id);
            if item.parent_id.is_none() {
                item.parent_id = self.parent().cloned();
            }
        }
        items
    }
}

/// Turns the news of one connection's session into items (module docs).
pub struct Projector {
    cx: ProjectorCx,
    /// Codeg's turn of each of ZCode's.
    turns: HashMap<String, TurnId>,
    /// By command id.
    claims: HashMap<String, Claim>,
    /// What was sent along with a message, by command id: a row has its name only.
    pictures: HashMap<String, Vec<PictureRow>>,
    /// The call that started each sub-agent, by its conversation.
    launches: HashMap<String, Launch>,
    shown: Shown,
    /// The cards of the goals, those from before this connection too.
    cards: BTreeMap<ItemId, Item>,
    /// The message whose goal the state had last.
    goal_seen: Option<RowId>,
    /// The main conversation's state was told.
    is_open: bool,
    /// The turn of the main conversation whose end wasn't told.
    runs: Option<String>,
    /// The rows of the main conversation were told up to this one. [`Rows`] has
    /// those of all the news already.
    seen: RowId,
    requests: Requests,
    background: Background,
}

impl Projector {
    /// For a session that opens or is resumed. A fork is another session: it
    /// gets a projector of its own, once the old one was [settled](Self::settle).
    pub fn new(cx: ProjectorCx) -> Self {
        Self {
            cx,
            turns: HashMap::new(),
            claims: HashMap::new(),
            pictures: HashMap::new(),
            launches: HashMap::new(),
            shown: Shown::default(),
            cards: BTreeMap::new(),
            goal_seen: None,
            is_open: false,
            runs: None,
            seen: 0,
            requests: Requests::default(),
            background: Background::default(),
        }
    }

    pub fn cx(&self) -> &ProjectorCx {
        &self.cx
    }

    /// The turn ZCode calls `zcode_turn` is `turn_id`: what belongs to it, now or
    /// long after its end, belongs there. Several may be one of Codeg's.
    pub fn set_turn(&mut self, zcode_turn: &str, turn_id: TurnId) {
        self.turns.insert(zcode_turn.to_owned(), turn_id);
    }

    /// The message sent as the command `command_id` is the driver's own. To be
    /// said before it is sent. A user message nobody claimed is shown as another
    /// client's.
    pub fn claim(&mut self, command_id: &str, claim: Claim) {
        self.claims.insert(command_id.to_owned(), claim);
    }

    /// The message sent as the command `command_id` has these pictures. To be said
    /// next to [`Self::claim`], for one that has any.
    pub fn attach(&mut self, command_id: &str, pictures: Vec<PictureRow>) {
        self.pictures.insert(command_id.to_owned(), pictures);
    }

    /// The message sent as the command `command_id` never comes: it was refused, or
    /// taken out of the queue.
    pub fn unclaim(&mut self, command_id: &str) {
        self.claims.remove(command_id);
        self.pictures.remove(command_id);
    }

    /// The conversation was opened with the MCP servers `given`. To be said before
    /// the first news: when codeg-mcp is among them, those of its tools that need no
    /// approval don't ask for one.
    pub fn set_mcp_servers(&mut self, given: &[McpServer]) {
        self.requests.has_codeg_mcp = given.iter().any(|server| match server {
            McpServer::Stdio { name, .. } | McpServer::Http { name, .. } => {
                name == CODEG_MCP_SERVER
            }
        });
    }

    /// `news` of the conversation `session`, with why a turn failed also where
    /// ZCode doesn't say so any more: after a break it tells of the last error only.
    pub fn explained(&self, session: &str, mut news: Vec<News>) -> Vec<News> {
        let Some(database) = &self.cx.database else {
            return news;
        };
        for news in &mut news {
            let News::TurnEnded { turn, error } = news else {
                continue;
            };
            if turn.header.state == TurnState::Failed && error.is_none() {
                *error = stored_error(database, session, &turn.id);
            }
        }
        news
    }

    /// What to do for `news`, told by `rows`, whose [session](Rows::session) is
    /// the conversation's own or a sub-agent's.
    ///
    /// [`News::Removed`] of its own is a `thread.truncate` at the first item of
    /// the turn whose header is the first of those rows, which is in the segment
    /// its items are keyed under. Nothing comes of [`News::CutOutOfSight`], and
    /// there is never a `thread.reset`: that would take away what the conversation
    /// had with other agents, too.
    pub fn apply(&mut self, news: &News, rows: &Rows) -> Vec<Out> {
        let is_own = rows.session() == self.cx.session;
        let mut outs = Vec::new();
        if !is_own && !self.launches.contains_key(rows.session()) {
            return outs;
        }
        match news {
            News::TurnBegan(turn) if is_own => self.runs = Some(turn.id.clone()),
            News::Rows(changed) => {
                let changed = changed.iter().filter_map(|row| rows.get(row.row_id));
                self.rows(changed.collect(), rows, &mut outs);
            }
            News::Removed(gone) => self.removed(gone, rows, &mut outs),
            News::State(before) => self.state(before, rows, &mut outs),
            News::TurnEnded { turn, error } => {
                self.turn_ended(turn, error.as_deref(), rows, &mut outs);
            }
            News::Subagent { session } => self.follows(session, rows),
            News::TurnBegan(_) | News::Taken { .. } | News::CutOutOfSight => {}
        }
        outs
    }

    /// The broker's answer to the request `id`: an [`Out::Reply`], and what
    /// changed in the items.
    pub fn answer(&mut self, id: &RequestId, answer: &RequestAnswer) -> Result<Vec<Out>, NotTaken> {
        self.requests.answer(id, answer)
    }

    /// The answer to the request `id` didn't arrive, or ZCode did nothing with it. A
    /// request that still waits is opened again under another id: the broker
    /// withdraws the first.
    pub fn undelivered(&mut self, id: &RequestId) -> Vec<Out> {
        self.requests.undelivered(id)
    }

    /// Whether the request `id` has its answer, and ZCode asks it still.
    pub fn is_answered(&self, id: &RequestId) -> bool {
        self.requests.is_answered(id)
    }

    /// The session says nothing more, closed or gone: whatever is still open
    /// ends as `status`, background work too, and every request is withdrawn.
    pub fn settle(&mut self, status: ItemStatus) -> Vec<Out> {
        let mut outs = self.requests.withdraw_all(CancelCause::SessionEnded);
        self.shown.close(status, |_| true, &mut outs);
        self.background = Background::default();
        outs
    }

    fn place<'a>(&'a self, session: &'a str) -> Place<'a> {
        Place::of(&self.cx, &self.turns, &self.launches, session)
    }

    /// The rows `changed` of one turn, in order, are new or changed.
    fn rows(&mut self, changed: Vec<&Row>, rows: &Rows, outs: &mut Vec<Out>) {
        let session = rows.session();
        let mut to_show = BTreeSet::new();
        let mut may_be_a_goals = false;
        for row in &changed {
            if session == self.cx.session {
                self.seen = self.seen.max(row.id);
            }
            let id = match &row.body {
                RowBody::Subagent(agent) => {
                    self.sub_agent(row, agent, rows, outs);
                    // It is shown with its call.
                    let call = agent.parent_tool_call_id.as_deref();
                    call.and_then(|call| call_row(rows, call)).map(|row| row.id)
                }
                _ => Some(row.id),
            };
            to_show.extend(id);
            may_be_a_goals |= matches!(
                row.body,
                RowBody::TurnHeader(_) | RowBody::UserInput(_) | RowBody::Marker(_)
            );
        }
        let cards = if may_be_a_goals {
            self.changed_cards(rows, outs)
        } else {
            Vec::new()
        };
        let mut cards = cards.into_iter().peekable();
        for row in to_show.into_iter().filter_map(|id| rows.get(id)) {
            while let Some((_, card)) = cards.next_if(|(behind, _)| *behind < row.id) {
                self.shown.tell(session, card, outs);
            }
            let items = self.items(row, rows);
            self.shown.tell_row(session, row.id, items, outs);
            if let RowBody::UserInput(input) = &row.body {
                // Its item has it all from now on.
                self.unclaim(input.source_command_id.as_deref().unwrap_or_default());
            }
        }
        let place = Place::of(&self.cx, &self.turns, &self.launches, session);
        let linked = self.background.linked(&place, &changed);
        for item in cards.map(|(_, card)| card).chain(linked) {
            self.shown.tell(session, item, outs);
        }
    }

    /// The items of `row` as they are now.
    fn items(&self, row: &Row, rows: &Rows) -> Vec<Item> {
        let place = self.place(rows.session());
        let earlier = rows.iter().rev().skip_while(|other| other.id >= row.id);
        let Some(mut shown) = shown_row(row, earlier) else {
            return Vec::new();
        };
        let mut own_op = None;
        match (&mut shown.shows, &row.body) {
            // What a sub-agent is told is in its call.
            (Shows::User(_), _) if place.launch.is_some() => return Vec::new(),
            (Shows::User(user), RowBody::UserInput(input)) => {
                (own_op, user.images) = self.known_of(rows.session(), row.id, input);
            }
            (Shows::Call(call), _) => call.agent = started_by(&call.id, rows),
            _ => {}
        }
        let mut items = place.items_of(&shown);
        let Some(item) = items.first_mut() else {
            return items;
        };
        match (&mut item.body, &row.body) {
            (ItemBody::UserMessage { op_id, .. }, _) => *op_id = own_op,
            (ItemBody::AssistantText { .. } | ItemBody::Reasoning { .. }, _) if row.is_open() => {
                item.status = ItemStatus::InProgress;
            }
            (ItemBody::ToolCall(shown), RowBody::ToolCall(call))
                if call.status == ToolStatus::InputStreaming =>
            {
                shown.input_streaming = Some(call.input_text.clone());
            }
            _ => {}
        }
        items
    }

    /// What the row `row` doesn't say of its message `input`: the operation that sent
    /// it, if Codeg did, and its pictures.
    fn known_of(
        &self,
        session: &str,
        row: RowId,
        input: &UserInput,
    ) -> (Option<String>, Vec<PictureRow>) {
        let told = self.shown.of_row(session, row);
        if let Some(ItemBody::UserMessage { op_id, content, .. }) = told.map(|item| &item.body) {
            let picture = |block: &UserBlock| match block {
                UserBlock::Image { data, mime_type, .. } => Some(PictureRow {
                    mime_type: mime_type.clone(),
                    data: data.clone(),
                }),
                UserBlock::Text { .. } => None,
            };
            return (op_id.clone(), content.iter().filter_map(picture).collect());
        }
        let command = input.source_command_id.as_deref().unwrap_or_default();
        let op_id = self.claims.get(command).map(|claim| claim.op_id.clone());
        let pictures = self.pictures.get(command).cloned();
        (op_id, pictures.unwrap_or_default())
    }

    /// The rows `gone` are no more, nor any behind them.
    fn removed(&mut self, gone: &[Row], rows: &Rows, outs: &mut Vec<Out>) {
        let session = rows.session();
        let place = self.place(session);
        let calls: HashSet<ItemId> = gone
            .iter()
            .filter_map(|row| match &row.body {
                RowBody::ToolCall(call) => Some(place.item_id(ItemRef::Call {
                    call_id: &call.tool_call_id,
                })),
                _ => None,
            })
            .collect();
        let sub_agents = self.started_by_any(&calls);
        // What is told in a sub-agent's conversation came in between others'.
        let first = match place.launch {
            Some(_) => None,
            None => self.first_item(gone, place),
        };

        let mut dropped = match first {
            // It takes along whatever came after it, of any conversation.
            Some(first) => {
                let dropped = self.shown.cut(&first);
                outs.push(Out::Event(AgentEvent::ThreadTruncate { item_id: first }));
                dropped
            }
            None => Vec::new(),
        };
        for row in gone {
            self.shown.tell_row(session, row.id, Vec::new(), outs);
        }
        // An item that is gone has taken along what depends on it.
        dropped.extend(self.shown.take(|told| {
            let of_a_call = matches!(
                &told.item.body,
                ItemBody::BackgroundTask { tool_call: Some(call), .. } if calls.contains(call)
            );
            of_a_call || sub_agents.contains(&told.session)
        }));
        self.shown.rows.retain(|session, _| !sub_agents.contains(session));
        self.launches.retain(|child, _| !sub_agents.contains(child));
        self.background.unlink(&calls, &sub_agents);
        self.cards
            .retain(|id, _| !dropped.iter().any(|told| told.item.id == *id));

        // What goes on all the same is told again.
        for told in dropped {
            if told.session != session && !sub_agents.contains(&told.session) {
                self.shown.tell(&told.session, told.item, outs);
            }
        }
        let place = Place::of(&self.cx, &self.turns, &self.launches, session);
        for item in self.background.running(&place) {
            self.shown.tell(session, item, outs);
        }
        for (_, card) in self.changed_cards(rows, outs) {
            self.shown.tell(session, card, outs);
        }
    }

    /// The first item of the rows `gone`, which begin with a turn's header.
    fn first_item(&self, gone: &[Row], place: Place<'_>) -> Option<ItemId> {
        gone.iter().enumerate().find_map(|(at, row)| {
            if let Some(header) = row.header() {
                // The message that sets a goal comes before the goal's card.
                let card = place.item_id(ItemRef::Goal { card: &row.turn_id });
                let is_shown = header.origin == TurnOrigin::GoalContinuation
                    && self.cards.contains_key(&card);
                return is_shown.then_some(card);
            }
            let shown = shown_row(row, gone[..at].iter().rev())?;
            let items = place.items_of(&shown).into_iter();
            items.map(|item| item.id).next()
        })
    }

    /// The state was `before` and is another one.
    fn state(&mut self, before: &State, rows: &Rows, outs: &mut Vec<Out>) {
        let session = rows.session();
        let state = rows.state();
        let is_own = session == self.cx.session;
        let opens = is_own && !mem::replace(&mut self.is_open, true);
        let place = Place::of(&self.cx, &self.turns, &self.launches, session);
        for item in self.background.told(&place, rows, opens) {
            self.shown.tell(session, item, outs);
        }
        if !is_own {
            return;
        }
        if let Some(last) = rows.iter().next_back() {
            self.seen = last.id;
        }
        let last = last_of_a_goal(rows).filter(|row| !sets_another_goal(row, state));
        if let Some(row) = last {
            self.goal_seen = Some(row.id);
        }
        if opens || state.goal != before.goal {
            for (_, card) in self.changed_cards(rows, outs) {
                self.shown.tell(session, card, outs);
            }
        }
        let mut requests = mem::take(&mut self.requests);
        outs.extend(requests.told(&state.pending, |asked| self.request_cx(asked, rows)));
        self.requests = requests;
    }

    fn turn_ended(
        &mut self,
        turn: &Turn,
        error: Option<&SessionError>,
        rows: &Rows,
        outs: &mut Vec<Out>,
    ) {
        let session = rows.session();
        if turn.header.state == TurnState::Failed {
            let failure = match error {
                Some(error) => classify(error, &self.cx.binding),
                None => unexplained(),
            };
            let row = ShownRow {
                turn: turn.id.clone(),
                message_id: turn.id.clone(),
                at: turn.header.ended_at.and_then(|at| at.at()).unwrap_or_default(),
                shows: Shows::Error(failure),
            };
            for item in self.place(session).items_of(&row) {
                self.shown.tell(session, item, outs);
            }
        }
        if session == self.cx.session {
            if self.runs.as_ref() == Some(&turn.id) {
                self.runs = None;
            }
            for (_, card) in self.changed_cards(rows, outs) {
                self.shown.tell(session, card, outs);
            }
        }
    }

    /// The cards of the goals of the main conversation that are new or say
    /// something else, each with the row it comes behind, in order. Those that are
    /// no more are withdrawn.
    ///
    /// Those from before this connection are history's, until they change.
    fn changed_cards(&mut self, rows: &Rows, outs: &mut Vec<Out>) -> Vec<(RowId, Item)> {
        if rows.session() != self.cx.session {
            return Vec::new();
        }
        let cards = self.goal_cards(rows);
        let is_there = |id: &ItemId| cards.iter().any(|(_, _, card)| card.id == *id);
        let gone = self.cards.keys().filter(|id| !is_there(id)).cloned();
        for id in gone.collect::<Vec<_>>() {
            self.cards.remove(&id);
            self.shown.retract(id, outs);
        }
        let mut changed = Vec::new();
        for (behind, turn, card) in cards {
            let known = self.cards.insert(card.id.clone(), card.clone());
            let is_news = match known {
                Some(known) => known != card,
                None => self.turns.contains_key(&turn),
            };
            if is_news {
                changed.push((behind, card));
            }
        }
        changed
    }

    /// All the cards of the goals, as they are now: the row each comes behind, and
    /// its turn.
    fn goal_cards(&self, rows: &Rows) -> Vec<(RowId, String, Item)> {
        let place = self.place(rows.session());
        let told = rows.iter().take_while(|row| row.id <= self.seen);
        let outline = told.filter_map(|row| {
            let shown = match &row.body {
                RowBody::TurnHeader(_) | RowBody::UserInput(_) | RowBody::Marker(_) => {
                    shows(row, || 0)?
                }
                RowBody::Subagent(_) | RowBody::Unknown { .. } => return None,
                // That there is one is all that matters.
                _ => Shows::Begins(Begins::Agent),
            };
            Some((row.id, at_row(row, shown)))
        });
        let (ids, outline): (Vec<RowId>, Vec<ShownRow>) = outline.unzip();
        // Until its last round has ended, the goal has not.
        let is_over = last_of_a_goal(rows).is_some_and(|row| {
            row.id <= self.seen
                && self.runs.as_deref() != Some(row.turn_id.as_str())
                && (self.goal_seen == Some(row.id) || !sets_another_goal(row, rows.state()))
        });
        let over = if is_over { closed_as(rows.state()) } else { None };
        let mut ids = ids.into_iter();
        let mut behind = 0;
        let mut cards = Vec::new();
        for row in with_goal_cards(outline, over) {
            if !matches!(row.shows, Shows::Goal(_)) {
                behind = ids.next().unwrap_or(behind);
                continue;
            }
            let items = place.items_of(&row).into_iter();
            cards.extend(items.map(|card| (behind, row.turn.clone(), card)));
        }
        cards
    }

    /// The row of a sub-agent of the conversation of `rows` is new, or changed.
    fn sub_agent(&mut self, row: &Row, agent: &Subagent, rows: &Rows, outs: &mut Vec<Out>) {
        let Some(child) = &agent.child_session_id else {
            return;
        };
        if let Some(call) = &agent.parent_tool_call_id {
            let turn = Some(row.turn_id.as_str());
            self.learn(child, rows.session(), call, turn, agent.backgrounded);
        }
        let status = match agent.status {
            SubagentStatus::Running => return,
            SubagentStatus::Success | SubagentStatus::Unknown => ItemStatus::Completed,
            SubagentStatus::Failed | SubagentStatus::Cancelled => ItemStatus::Cancelled,
        };
        let mut over = self.below(HashSet::from([child.clone()]));
        over.insert(child.clone());
        self.shown
            .close(status, |told| over.contains(&told.session), outs);
    }

    /// The conversation `child` will be followed: which call started it.
    fn follows(&mut self, child: &str, rows: &Rows) {
        if self.launches.contains_key(child) {
            return;
        }
        let is_it = |session: &Option<String>| session.as_deref() == Some(child);
        let by_row = rows.iter().find_map(|row| match &row.body {
            RowBody::Subagent(agent) if is_it(&agent.child_session_id) => {
                let call = agent.parent_tool_call_id.as_deref()?;
                Some((call, Some(row.turn_id.as_str()), agent.backgrounded))
            }
            _ => None,
        });
        // Its row may be from before the rows there are.
        let by_state = || {
            let state = rows.state();
            let mut running = state.subagents.running.iter();
            let agent = running.find(|agent| agent.child_session_id == child)?;
            let call = agent.tool_call_id.as_deref()?;
            let turn = call_row(rows, call).map(|row| row.turn_id.as_str());
            let mut works = state.background.iter();
            Some((call, turn, works.any(|work| is_it(&work.child_session_id))))
        };
        if let Some((call, turn, in_background)) = by_row.or_else(by_state) {
            self.learn(child, rows.session(), call, turn, in_background);
        }
    }

    /// The call `call` in the turn `turn` of the conversation `session` started the
    /// sub-agent whose conversation is `child`. A message to it later has it go on
    /// where it is.
    fn learn(
        &mut self,
        child: &str,
        session: &str,
        call: &str,
        turn: Option<&str>,
        in_background: bool,
    ) {
        let place = self.place(session);
        let launch = Launch {
            session: session.to_owned(),
            item_id: place.item_id(ItemRef::Call { call_id: call }),
            turn_id: match turn {
                Some(turn) => place.turn(turn),
                None => place.launch.and_then(|launch| launch.turn_id.clone()),
            },
            in_background: in_background || place.launch.is_some_and(|above| above.in_background),
        };
        let in_background = launch.in_background;
        let launch = self.launches.entry(child.to_owned()).or_insert(launch);
        launch.in_background = in_background;
    }

    /// The conversations of the sub-agents that the items `calls` started, and of
    /// theirs, however deep.
    fn started_by_any(&self, calls: &HashSet<ItemId>) -> HashSet<String> {
        let launches = self.launches.iter();
        let started = launches.filter(|(_, launch)| calls.contains(&launch.item_id));
        let started: HashSet<String> = started.map(|(child, _)| child.clone()).collect();
        let below = self.below(started.clone());
        started.into_iter().chain(below).collect()
    }

    /// The conversations of the sub-agents that those of `sessions` started,
    /// however deep.
    fn below(&self, sessions: HashSet<String>) -> HashSet<String> {
        let mut above = sessions;
        let mut all = HashSet::new();
        while !above.is_empty() {
            let launches = self.launches.iter();
            let next = launches.filter(|(_, launch)| above.contains(&launch.session));
            let next: HashSet<String> = next
                .map(|(child, _)| child.clone())
                .filter(|child| !all.contains(child))
                .collect();
            all.extend(next.iter().cloned());
            above = next;
        }
        all
    }

    /// Where `asked` belongs, which stands in the state of `rows`.
    fn request_cx(&self, asked: &PendingInteraction, rows: &Rows) -> RequestCx {
        let call_id = match &asked.payload {
            InteractionPayload::Permission(ask) => Some(ask.tool_call_id.as_str()),
            InteractionPayload::UserInput(ask) => ask.tool_call_id.as_deref(),
            InteractionPayload::Unknown { .. } => None,
        };
        if let Some(origin) = asked.origin() {
            let child = origin.child_session_id.as_str();
            let launch = self.launches.get(child);
            let call = call_id.map(|call_id| ItemRef::Call { call_id });
            return RequestCx {
                turn_id: launch.and_then(|launch| launch.turn_id.clone()),
                item_id: call.map(|call| self.place(child).item_id(call)),
                outlives_turn: launch.is_none_or(|launch| launch.in_background),
            };
        }
        let place = self.place(rows.session());
        // An MCP server may ask outside of any call.
        let call = call_id.and_then(|call| call_row(rows, call));
        let turn_id = call
            .or_else(|| rows.running_turn())
            .and_then(|row| place.turn(&row.turn_id));
        RequestCx {
            // An MCP server's question needn't have to do with the turn that runs.
            // ZCode says when it is over.
            outlives_turn: call_id.is_none() || turn_id.is_none(),
            turn_id,
            item_id: call
                .and(call_id)
                .map(|call_id| place.item_id(ItemRef::Call { call_id })),
        }
    }
}

/// The items that were told.
#[derive(Default)]
struct Shown {
    items: HashMap<ItemId, Told>,
    /// How many there were.
    count: u64,
    /// Those of each row, by its conversation.
    rows: HashMap<String, HashMap<RowId, Vec<ItemId>>>,
}

/// An item as it was told last.
struct Told {
    /// Its place among all.
    nth: u64,
    /// The conversation it is of.
    session: String,
    item: Item,
}

impl Shown {
    /// The items of the row `row` are `items` now.
    fn tell_row(&mut self, session: &str, row: RowId, items: Vec<Item>, outs: &mut Vec<Out>) {
        let ids: Vec<ItemId> = items.iter().map(|item| item.id.clone()).collect();
        let rows = self.rows.entry(session.to_owned()).or_default();
        let before = if ids.is_empty() {
            rows.remove(&row)
        } else {
            rows.insert(row, ids.clone())
        };
        for (at, had) in before.unwrap_or_default().into_iter().enumerate() {
            if ids.contains(&had) || !self.items.contains_key(&had) {
                continue;
            }
            match ids.first() {
                Some(id) if at == 0 && !self.items.contains_key(id) => {
                    self.rebind(had, id.clone(), outs);
                }
                _ => self.retract(had, outs),
            }
        }
        for item in items {
            self.tell(session, item, outs);
        }
    }

    /// The item of the row `row`, the first when there are more.
    fn of_row(&self, session: &str, row: RowId) -> Option<&Item> {
        let id = self.rows.get(session)?.get(&row)?.first()?;
        self.items.get(id).map(|told| &told.item)
    }

    /// `item` is new, or as it is now.
    fn tell(&mut self, session: &str, item: Item, outs: &mut Vec<Out>) {
        let Some(told) = self.items.get_mut(&item.id) else {
            self.count += 1;
            let told = Told {
                nth: self.count,
                session: session.to_owned(),
                item: item.clone(),
            };
            self.items.insert(item.id.clone(), told);
            outs.push(Out::Event(AgentEvent::ItemUpsert { item }));
            return;
        };
        if told.item == item {
            return;
        }
        match steps(&told.item, &item) {
            Some(steps) => outs.extend(steps.into_iter().map(Out::Event)),
            None => outs.push(Out::Event(AgentEvent::ItemUpsert { item: item.clone() })),
        }
        told.item = item;
    }

    /// The item `from` is `to` from now on.
    fn rebind(&mut self, from: ItemId, to: ItemId, outs: &mut Vec<Out>) {
        if let Some(mut told) = self.items.remove(&from) {
            told.item.id = to.clone();
            self.items.insert(to.clone(), told);
            outs.push(Out::Event(AgentEvent::ItemRebind { from, to }));
        }
    }

    fn retract(&mut self, item_id: ItemId, outs: &mut Vec<Out>) {
        self.items.remove(&item_id);
        outs.push(Out::Event(AgentEvent::ItemClose {
            item_id,
            status: ItemStatus::Retracted,
        }));
    }

    /// Those that are open and that `which` names end as `status`.
    fn close(&mut self, status: ItemStatus, which: impl Fn(&Told) -> bool, outs: &mut Vec<Out>) {
        let open = |told: &&mut Told| is_open(told.item.status) && which(told);
        let mut open: Vec<&mut Told> = self.items.values_mut().filter(open).collect();
        open.sort_unstable_by_key(|told| told.nth);
        for told in open {
            told.item.status = status;
            outs.push(Out::Event(AgentEvent::ItemClose {
                item_id: told.item.id.clone(),
                status,
            }));
        }
    }

    /// Takes out `first` and all that were told after it, which is every one when
    /// it is history's.
    fn cut(&mut self, first: &ItemId) -> Vec<Told> {
        let from = self.items.get(first).map_or(0, |told| told.nth);
        self.take(|told| told.nth >= from)
    }

    /// Takes out those that `which` names, in their order.
    fn take(&mut self, which: impl Fn(&Told) -> bool) -> Vec<Told> {
        let ids = self.items.iter().filter(|(_, told)| which(told));
        let ids: Vec<ItemId> = ids.map(|(id, _)| id.clone()).collect();
        let mut taken: Vec<Told> = ids.iter().filter_map(|id| self.items.remove(id)).collect();
        taken.sort_unstable_by_key(|told| told.nth);
        taken
    }
}

fn is_open(status: ItemStatus) -> bool {
    matches!(status, ItemStatus::Pending | ItemStatus::InProgress)
}

/// What makes `now` of `before` when a text became longer, an output changed or it
/// ended, and nothing else did.
fn steps(before: &Item, now: &Item) -> Option<Vec<AgentEvent>> {
    let ends = before.status != now.status;
    if ends && is_open(now.status) {
        return None;
    }
    let mut steps = Vec::new();
    let mut grow = |channel, had: &mut String, text: &str| {
        let more = text.strip_prefix(had.as_str())?;
        if !more.is_empty() {
            steps.push(AgentEvent::ItemAppendText {
                item_id: now.id.clone(),
                channel,
                from: had.len() as u64,
                text: more.to_owned(),
            });
            had.push_str(more);
        }
        Some(())
    };
    let mut same = before.clone();
    same.status = now.status;
    match (&mut same.body, &now.body) {
        (ItemBody::AssistantText { text: had }, ItemBody::AssistantText { text })
        | (ItemBody::Reasoning { text: had }, ItemBody::Reasoning { text }) => {
            grow(TextChannel::Text, had, text)?;
        }
        (ItemBody::ToolCall(had), ItemBody::ToolCall(call)) if !ends => {
            if let (Some(had), Some(text)) = (&mut had.input_streaming, &call.input_streaming) {
                grow(TextChannel::Input, had, text)?;
            }
            if had.output != call.output {
                let output = call.output.as_deref()?;
                let more = had.output.as_deref().and_then(|had| output.strip_prefix(had));
                steps.push(AgentEvent::ItemAppendOutput {
                    item_id: now.id.clone(),
                    text: more.unwrap_or(output).to_owned(),
                    replace: more.is_none(),
                });
                had.output.clone_from(&call.output);
            }
        }
        _ => {}
    }
    if same != *now {
        return None;
    }
    if ends {
        steps.push(AgentEvent::ItemClose {
            item_id: now.id.clone(),
            status: now.status,
        });
    }
    Some(steps)
}

/// The message that `row` is of, by its id.
fn message_of(row: &Row) -> &str {
    let response = match &row.body {
        RowBody::AssistantText(text) => text.assistant_response_id.as_deref(),
        RowBody::Reasoning(text) => text.assistant_response_id.as_deref(),
        RowBody::ToolCall(call) => call.assistant_response_id.as_deref(),
        _ => None,
    };
    let entity = row.entity_id.as_deref();
    response.or(entity).unwrap_or(&row.turn_id)
}

/// How many texts, or reasonings, of its message come before `row`. `earlier` are
/// the rows before it, the last one first.
fn nth_of<'a>(row: &Row, earlier: impl Iterator<Item = &'a Row>) -> usize {
    earlier
        .take_while(|other| other.turn_id == row.turn_id)
        .filter(|other| message_of(other) == message_of(row))
        .filter(|other| match (&row.body, &other.body) {
            (RowBody::AssistantText(_), RowBody::AssistantText(text)) => !text.text.is_empty(),
            (RowBody::Reasoning(_), RowBody::Reasoning(text)) => !text.text.is_empty(),
            _ => false,
        })
        .count()
}

/// `row` as history has it, but for the sub-agent it started and the pictures that
/// came with it. `earlier` are the rows before it, the last one first.
fn shown_row<'a>(row: &Row, earlier: impl Iterator<Item = &'a Row>) -> Option<ShownRow> {
    let shows = shows(row, || nth_of(row, earlier))?;
    Some(at_row(row, shows))
}

fn at_row(row: &Row, shows: Shows) -> ShownRow {
    ShownRow {
        turn: row.turn_id.clone(),
        message_id: message_of(row).to_owned(),
        at: row.created_at.at().unwrap_or_default(),
        shows,
    }
}

/// What `row` shows; `None` when nobody sees it.
fn shows(row: &Row, nth: impl FnOnce() -> usize) -> Option<Shows> {
    Some(match &row.body {
        RowBody::TurnHeader(header) => match header.origin {
            TurnOrigin::GoalContinuation => Shows::Begins(Begins::Goal),
            TurnOrigin::BackgroundResult | TurnOrigin::Unknown => Shows::Begins(Begins::Agent),
            TurnOrigin::UserInput | TurnOrigin::EditRerun | TurnOrigin::WorkflowLaunch => {
                return None;
            }
        },
        // The program says the others to the agent.
        RowBody::UserInput(input) => match input.origin {
            InputOrigin::RealUser | InputOrigin::WorkflowLaunch => Shows::User(UserRow {
                text: input.text.clone(),
                images: Vec::new(),
                guided: input.guided,
                goal: input.input_kind.as_deref() == Some(GOAL_INPUT),
            }),
            _ => return None,
        },
        RowBody::AssistantText(text) => Shows::Text {
            nth: nth(),
            text: text.text.clone(),
        },
        RowBody::Reasoning(text) => Shows::Reasoning {
            nth: nth(),
            text: text.text.clone(),
        },
        RowBody::ToolCall(call) => Shows::Call(Box::new(shown_call(call))),
        RowBody::Marker(marker) => shown_marker(marker, row.entity_id.as_ref()?)?,
        RowBody::Subagent(_) | RowBody::Unknown { .. } => return None,
    })
}

fn shown_call(call: &ToolCall) -> CallRow {
    let said = call.output.as_ref().map(|output| output.text.clone());
    let preview = || {
        let preview = call.output_preview.as_ref()?;
        let all = [&preview.full_text, &preview.text];
        all.into_iter().find(|text| !text.is_empty()).cloned()
    };
    let (status, output) = match call.status {
        ToolStatus::InputStreaming | ToolStatus::PendingApproval => (ItemStatus::Pending, None),
        ToolStatus::Running => (ItemStatus::InProgress, said.clone().or_else(preview)),
        ToolStatus::Success | ToolStatus::Unknown => {
            (ItemStatus::Completed, Some(said.clone().unwrap_or_default()))
        }
        ToolStatus::Cancelled => (ItemStatus::Cancelled, said.clone()),
        ToolStatus::Error => (ItemStatus::Failed, None),
    };
    let mut shown = CallRow {
        id: call.tool_call_id.clone(),
        name: call.tool_name.clone(),
        input: match call.status {
            // As much of it as there is.
            ToolStatus::InputStreaming => None,
            _ => call.input.clone(),
        },
        status,
        output,
        change: call
            .output
            .as_ref()
            .and_then(|output| change_of(output.display.as_ref()?)),
        agent: None,
    };
    if call.status == ToolStatus::Error {
        let error = call.error.as_ref().map(|error| error.message.clone());
        shown.failed(&said.or(error).unwrap_or_default(), None);
    }
    shown
}

/// What a line between the turns' own rows shows, whose id is `id`.
fn shown_marker(row: &MarkerRow, id: &str) -> Option<Shows> {
    Some(match &row.marker {
        Marker::Compact {
            origin,
            status,
            tokens_before,
            tokens_after,
        } => Shows::Compaction(CompactionRow {
            operation_id: id.to_owned(),
            manual: *origin == CompactOrigin::Manual,
            status: match status {
                CompactStatus::Running => ItemStatus::InProgress,
                CompactStatus::Success | CompactStatus::Unknown => ItemStatus::Completed,
                CompactStatus::Failed => ItemStatus::Failed,
                CompactStatus::Cancelled => ItemStatus::Cancelled,
                CompactStatus::Noop => return None,
            },
            tokens_before: *tokens_before,
            tokens_after: *tokens_after,
        }),
        Marker::GoalVerify {
            iteration,
            outcome,
            detail,
        } => Shows::Check(Check {
            key: id.to_owned(),
            iteration: *iteration,
            outcome: match outcome {
                GoalOutcome::Running | GoalOutcome::Unknown => Outcome::Open,
                GoalOutcome::Pass => Outcome::Reached,
                GoalOutcome::NotSatisfied => Outcome::NotYet,
                GoalOutcome::Failed if detail.as_deref() == Some("cancelled") => Outcome::Stopped,
                GoalOutcome::Failed => Outcome::Failed,
            },
            reason: detail.clone(),
        }),
        _ => return None,
    })
}

/// Whether the message that set the goal is among `rows`: what comes of the goal
/// later doesn't say which it is.
pub fn has_its_goal(rows: &Rows) -> bool {
    rows.iter().any(|row| match &row.body {
        RowBody::UserInput(input) => input.input_kind.as_deref() == Some(GOAL_INPUT),
        _ => false,
    })
}

/// The last row that sets a goal, begins another round of it, or checks it.
fn last_of_a_goal(rows: &Rows) -> Option<&Row> {
    rows.iter().rfind(|row| match &row.body {
        RowBody::UserInput(input) => input.input_kind.as_deref() == Some(GOAL_INPUT),
        RowBody::TurnHeader(header) => header.origin == TurnOrigin::GoalContinuation,
        RowBody::Marker(marker) => matches!(marker.marker, Marker::GoalVerify { .. }),
        _ => false,
    })
}

/// Whether `row` sets a goal that `state` doesn't have yet: it comes behind.
fn sets_another_goal(row: &Row, state: &State) -> bool {
    let RowBody::UserInput(input) = &row.body else {
        return false;
    };
    let goal = state.goal.as_ref();
    !goal.is_some_and(|goal| input.text.contains(&goal.objective))
}

/// The status the card of the goal closes with, for [`with_goal_cards`].
fn closed_as(state: &State) -> Option<&'static str> {
    match state.goal.as_ref().map(|goal| goal.status) {
        Some(GoalStatus::Active | GoalStatus::Verifying | GoalStatus::NotSatisfied) => None,
        Some(GoalStatus::Verified) | None => Some("complete"),
        Some(GoalStatus::Paused | GoalStatus::Failed | GoalStatus::Unknown) => Some("paused"),
    }
}

/// The row of the call `call_id`.
fn call_row<'a>(rows: &'a Rows, call_id: &str) -> Option<&'a Row> {
    rows.iter().rfind(|row| match &row.body {
        RowBody::ToolCall(call) => call.tool_call_id == call_id,
        _ => false,
    })
}

/// The sub-agent that the call `call_id` started.
fn started_by(call_id: &str, rows: &Rows) -> Option<ChildRow> {
    let agent = rows.iter().rev().find_map(|row| match &row.body {
        RowBody::Subagent(agent) if agent.parent_tool_call_id.as_deref() == Some(call_id) => {
            Some(agent)
        }
        _ => None,
    })?;
    Some(ChildRow {
        session: Some(agent.child_session_id.clone()?),
        status: match agent.status {
            SubagentStatus::Running => ItemStatus::InProgress,
            SubagentStatus::Success | SubagentStatus::Unknown => ItemStatus::Completed,
            SubagentStatus::Failed => ItemStatus::Failed,
            SubagentStatus::Cancelled => ItemStatus::Cancelled,
        },
    })
}

/// The row of `rows`, some of `session`, that `item` is made of: for a fork, or
/// a rewind. `None` for an item of another session, or of none of them.
pub fn row_of<'a>(
    rows: impl IntoIterator<Item = &'a Row>,
    segment: &str,
    session: &str,
    item: &ItemId,
) -> Option<&'a Row> {
    let rows: Vec<&Row> = rows.into_iter().collect();
    rows.iter().enumerate().find_map(|(at, row)| {
        let shown = shown_row(row, rows[..at].iter().rev().copied())?;
        let is_it = shown.item_id(segment, session).as_ref() == Some(item);
        is_it.then_some(*row)
    })
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use codeg_protocol::agent::RequestPayload;
    use serde_json::{json, Value};

    use super::*;
    use crate::acp::session_state::Transcript;
    use crate::drivers::zcode::rows::Applied;
    use crate::drivers::zcode::types::{topic_of, Frame};

    fn cx() -> ProjectorCx {
        ProjectorCx {
            segment: "s0".to_owned(),
            session: "main".to_owned(),
            directory: PathBuf::from("/project"),
            binding: CredentialBinding::new("zcode:fixture"),
            database: None,
        }
    }

    /// The conversation `main` and those of its sub-agents, as a driver follows
    /// them.
    struct Heard {
        projector: Projector,
        rows: BTreeMap<String, Rows>,
        outs: Vec<Out>,
    }

    impl Heard {
        /// `main` is new.
        fn new() -> Self {
            let mut heard = Self {
                projector: Projector::new(cx()),
                rows: BTreeMap::new(),
                outs: Vec::new(),
            };
            heard.reads("main", vec![], json!({ "meta": { "title": "New session" } }));
            heard
        }

        /// `rows` are all the rows of `session`, and `state` is its state.
        fn reads(&mut self, session: &str, rows: Vec<Value>, state: Value) -> Vec<String> {
            let mut snapshot = state;
            let seq = self.seq(session) + 1;
            let first = rows.first().map_or(json!(1), |row| row["rowId"].clone());
            snapshot["sessionId"] = json!(session);
            snapshot["logEpoch"] = json!("epoch");
            snapshot["seq"] = json!(seq);
            snapshot["rows"] =
                json!({ "totalCount": rows.len(), "firstRowId": first, "window": rows });
            self.hears(session, 0, seq, json!({ "kind": "snapshot", "snapshot": snapshot }))
        }

        fn says(&mut self, session: &str, deltas: Vec<Value>) -> Vec<String> {
            let seq = self.seq(session);
            self.hears(session, seq, seq + 1, json!({ "kind": "deltas", "deltas": deltas }))
        }

        fn seq(&self, session: &str) -> u64 {
            let position = self.rows.get(session).and_then(Rows::position);
            position.map_or(0, |position| position.seq)
        }

        /// What comes of a frame, in short.
        fn hears(&mut self, session: &str, from: u64, to: u64, payload: Value) -> Vec<String> {
            let frame: Frame = serde_json::from_value(json!({
                "topic": topic_of(session), "fromSeq": from, "toSeq": to, "payload": payload,
            }))
            .unwrap();
            let rows = self.rows.entry(session.to_owned()).or_insert_with(|| {
                if session == "main" {
                    Rows::of_conversation(session)
                } else {
                    Rows::of_subagent(session)
                }
            });
            let Applied::News(news) = rows.apply(frame) else {
                panic!("nothing is missing");
            };
            let told = self.outs.len();
            for news in news {
                if let (News::TurnBegan(turn), "main") = (&news, session) {
                    let turn_id = TurnId::new(format!("turn-{}", turn.id));
                    self.projector.set_turn(&turn.id, turn_id);
                }
                self.outs.extend(self.projector.apply(&news, rows));
            }
            self.outs[told..].iter().map(brief).collect()
        }

        /// The items as a client has them.
        fn items(&self) -> Vec<Item> {
            let mut transcript = Transcript::new();
            for (at, out) in self.outs.iter().enumerate() {
                if let Out::Event(event) = out {
                    transcript.apply_event(at as u64 + 1, event, DateTime::<Utc>::UNIX_EPOCH);
                }
            }
            transcript.items().cloned().collect()
        }

        /// Each with what it is under, its turn and its status.
        fn outline(&self) -> Vec<String> {
            let line = |item: &Item| {
                let parent = item.parent_id.as_ref().map_or("-", short);
                let turn = item.turn_id.as_ref().map_or("-", TurnId::as_str);
                format!("{} < {parent} {turn} {:?}", short(&item.id), item.status)
            };
            self.items().iter().map(line).collect()
        }

        fn item(&self, id: &str) -> Item {
            let items = self.items();
            let item = items.iter().find(|item| short(&item.id) == id);
            item.unwrap_or_else(|| panic!("no {id} in {items:?}")).clone()
        }
    }

    fn short(id: &ItemId) -> &str {
        id.as_str().strip_prefix("s0:zcode:").unwrap_or(id.as_str())
    }

    fn brief(out: &Out) -> String {
        match out {
            Out::Event(AgentEvent::ItemUpsert { item }) => {
                format!("{} is {:?}", short(&item.id), item.status)
            }
            Out::Event(AgentEvent::ItemAppendText {
                item_id,
                from,
                text,
                ..
            }) => format!("{} from {from}: {text}", short(item_id)),
            Out::Event(AgentEvent::ItemAppendOutput {
                item_id,
                text,
                replace,
            }) => {
                let how = if *replace { "says" } else { "adds" };
                format!("{} {how} {text}", short(item_id))
            }
            Out::Event(AgentEvent::ItemClose { item_id, status }) => {
                format!("{} ends {status:?}", short(item_id))
            }
            Out::Event(AgentEvent::ItemRebind { from, to }) => {
                format!("{} becomes {}", short(from), short(to))
            }
            Out::Event(AgentEvent::ThreadTruncate { item_id }) => {
                format!("cut at {}", short(item_id))
            }
            Out::Open(request) => format!("asks {}", request.request_id),
            Out::Withdraw { request_id, .. } => format!("withdraws {request_id}"),
            Out::Reply(reply) => format!("answers {}", reply.interaction_id),
            other => panic!("{other:?}"),
        }
    }

    fn row(id: RowId, turn: &str, entity: &str, kind: &str, says: Value) -> Value {
        let mut row = says;
        row["rowId"] = json!(id);
        row["turnId"] = json!(turn);
        row["entityId"] = json!(entity);
        row["kind"] = json!(kind);
        row
    }

    fn header(id: RowId, turn: &str, state: &str) -> Value {
        row(id, turn, turn, "turnHeader", json!({ "origin": "userInput", "state": state }))
    }

    fn input(id: RowId, turn: &str, text: &str) -> Value {
        let says = json!({
            "text": text, "origin": "realUser", "sourceCommandId": format!("cmd-{turn}"),
        });
        row(id, turn, turn, "userInput", says)
    }

    fn text(id: RowId, turn: &str, message: &str, text: &str, state: &str) -> Value {
        let says = json!({ "assistantResponseId": message, "text": text, "state": state });
        row(id, turn, message, "assistantText", says)
    }

    fn call(id: RowId, turn: &str, call: &str, status: &str, more: Value) -> Value {
        let mut says = more;
        says["toolCallId"] = json!(call);
        says["toolName"] = json!("Bash");
        says["status"] = json!(status);
        row(id, turn, call, "toolCall", says)
    }

    /// The sub-agent `child`, that the call `call` started.
    fn agent(id: RowId, turn: &str, call: &str, child: &str, status: &str) -> Value {
        let says = json!({
            "parentToolCallId": call, "childSessionId": child, "subagentType": "Explore",
            "status": status,
        });
        row(id, turn, &format!("agent_{child}"), "subagent", says)
    }

    fn in_background(mut agent: Value) -> Value {
        agent["backgrounded"] = json!(true);
        agent
    }

    fn put(row: Value) -> Value {
        json!({ "op": "row.upserted", "row": row })
    }

    fn grew(id: RowId, path: &str, append: &str) -> Value {
        json!({ "op": "row.delta", "rowId": id, "path": path, "append": append })
    }

    fn patched(patch: Value) -> Value {
        json!({ "op": "state.updated", "patch": patch })
    }

    fn work(id: &str, kind: &str, status: &str, started_ms: i64) -> Value {
        json!({
            "workId": id, "kind": kind, "title": id, "status": status,
            "startedAt": started_ms, "cancellable": status == "running",
        })
    }

    /// May `call` run? A sub-agent's asks with its conversation.
    fn asks(id: &str, call: &str, child: Option<&str>) -> Value {
        let mut payload = json!({
            "kind": "permission", "toolCallId": call, "toolName": "Bash", "summary": "",
            "detail": { "command": "ls" },
            "options": [
                { "optionId": "allowOnce", "label": "Yes", "kind": "allowOnce" },
                { "optionId": "deny", "label": "No", "kind": "deny" },
            ],
        });
        if let Some(child) = child {
            payload["origin"] = json!({ "agentType": "Explore", "childSessionId": child });
        }
        json!({ "interactionId": id, "payload": payload })
    }

    #[test]
    fn the_projector_leaves_a_cut_out_of_sight_to_the_driver() {
        let mut projector = Projector::new(cx());
        let rows = Rows::of_conversation("main");
        let outs = projector.apply(&News::CutOutOfSight, &rows);
        assert!(outs.is_empty(), "{outs:?}");
    }

    #[test]
    fn a_text_is_told_as_it_grows_and_what_it_says_in_the_end_wins() {
        let mut heard = Heard::new();
        let told = heard.says(
            "main",
            vec![
                put(header(1, "u1", "running")),
                put(input(2, "u1", "hi")),
                put(text(3, "u1", "r1", "He", "streaming")),
            ],
        );
        assert_eq!(told, ["main:u1 is Completed", "main:r1:text:0 is InProgress"]);
        let told = heard.says("main", vec![grew(3, "text", "llo")]);
        assert_eq!(told, ["main:r1:text:0 from 2: llo"]);

        // The output limit: the next message goes on with it.
        let longer = text(3, "u1", "r2", "Hello, you", "streaming");
        let told = heard.says("main", vec![put(longer)]);
        let expected = [
            "main:r1:text:0 becomes main:r2:text:0",
            "main:r2:text:0 from 5: , you",
        ];
        assert_eq!(told, expected);

        let told = heard.says("main", vec![put(text(3, "u1", "r2", "Hi", "complete"))]);
        assert_eq!(told, ["main:r2:text:0 is Completed"]);
        let ItemBody::AssistantText { text: said } = heard.item("main:r2:text:0").body else {
            panic!("a text");
        };
        assert_eq!(said, "Hi");
        // Nothing of it is left.
        let told = heard.says("main", vec![put(text(3, "u1", "r2", "", "complete"))]);
        assert_eq!(told, ["main:r2:text:0 ends Retracted"]);
    }

    #[test]
    fn the_same_told_again_is_no_news() {
        let mut heard = Heard::new();
        let rows = |state: &str| {
            vec![
                header(1, "u1", "running"),
                input(2, "u1", "hi"),
                call(3, "u1", "c1", "running", json!({ "input": { "command": "ls" } })),
                text(4, "u1", "r1", "Look", state),
            ]
        };
        heard.reads("main", rows("streaming"), json!({}));
        assert!(heard.reads("main", rows("streaming"), json!({ "revision": 2 })).is_empty());
        let mut ended = rows("complete");
        ended[0]["state"] = json!("completedSuccess");
        let told = heard.reads("main", ended, json!({}));
        assert_eq!(told, ["main:r1:text:0 ends Completed"]);
    }

    #[test]
    fn a_call_is_told_from_the_first_of_its_input_to_its_result() {
        let mut heard = Heard::new();
        let mut says = |status: &str, more: Value| {
            let row = call(2, "u1", "c1", status, more);
            heard.says("main", vec![put(header(1, "u1", "running")), put(row)])
        };
        let input = json!({ "command": "seq 3" });
        let wrote = |all: &str| {
            json!({ "input": input, "outputPreview": { "text": "", "fullText": all } })
        };
        let told = [
            says("inputStreaming", json!({ "inputText": "{\"comm" })),
            says("inputStreaming", json!({ "inputText": "{\"command\"" })),
            says("running", json!({ "input": input })),
            says("running", wrote("1\n")),
            says("running", wrote("1\n2\n")),
            // It has the end only.
            says("running", wrote("2\n3\n")),
            says("success", json!({ "input": input, "output": { "text": "1\n2\n3\n" } })),
        ];
        let expected = [
            "main:tool:c1 is Pending",
            "main:tool:c1 from 6: and\"",
            "main:tool:c1 is InProgress",
            "main:tool:c1 says 1\n",
            "main:tool:c1 adds 2\n",
            "main:tool:c1 says 2\n3\n",
            "main:tool:c1 is Completed",
        ];
        assert_eq!(told.concat(), expected);
        let ItemBody::ToolCall(shown) = heard.item("main:tool:c1").body else {
            panic!("a call");
        };
        assert_eq!(shown.input, Some(input));
        assert_eq!(shown.input_streaming, None);
        assert_eq!(shown.output.as_deref(), Some("1\n2\n3\n"));
    }

    #[test]
    fn an_edit_shows_the_lines_it_changed() {
        let mut heard = Heard::new();
        let patch = json!({
            "oldStart": 7, "oldLines": 1, "newStart": 7, "newLines": 1, "lines": ["-one", "+two"],
        });
        let display = json!({
            "kind": "file_diff", "filePath": "/p/f.txt", "structuredPatch": [patch],
            "truncated": false,
        });
        let edited = json!({ "output": { "text": "updated", "display": display } });
        let told = heard.says("main", vec![put(call(2, "u1", "c1", "success", edited))]);
        assert_eq!(told, ["main:tool:c1 is Completed"]);
        let ItemBody::ToolCall(shown) = heard.item("main:tool:c1").body else {
            panic!("a call");
        };
        assert_eq!(shown.changes, Vec::from_iter(change_of(&display)));
        assert_eq!(shown.changes[0].hunks[0].lines, ["-one", "+two"]);
    }

    #[test]
    fn a_message_of_codegs_own_has_its_operation_and_its_pictures() {
        let mut heard = Heard::new();
        let claim = Claim {
            op_id: "op-1".to_owned(),
            source: UserMessageSource::Prompt,
        };
        heard.projector.claim("cmd-u1", claim.clone());
        let picture = PictureRow {
            mime_type: "image/png".to_owned(),
            data: "AAAA".to_owned(),
        };
        heard.projector.attach("cmd-u1", vec![picture.clone()]);
        let mut guided = input(4, "u1", "faster");
        guided["entityId"] = json!("u2");
        guided["sourceCommandId"] = json!("somebody-elses");
        guided["guided"] = json!(true);
        heard.says(
            "main",
            vec![
                put(header(1, "u1", "running")),
                put(input(2, "u1", "hi")),
                put(text(3, "u1", "r1", "Yes?", "complete")),
                put(guided),
            ],
        );
        let said = |heard: &Heard, id: &str| match heard.item(id).body {
            ItemBody::UserMessage {
                op_id,
                source,
                content,
            } => (op_id, source, content.len()),
            other => panic!("{other:?}"),
        };
        let own = (Some("op-1".to_owned()), UserMessageSource::Prompt, 2);
        assert_eq!(said(&heard, "main:u1"), own);
        assert_eq!(said(&heard, "main:u2"), (None, UserMessageSource::Steer, 1));

        // It stays so, and nothing is kept for one that is told, or never comes.
        heard.projector.claim("cmd-u3", claim);
        heard.projector.attach("cmd-u3", vec![picture]);
        heard.projector.unclaim("cmd-u3");
        assert!(heard.projector.claims.is_empty() && heard.projector.pictures.is_empty());
        heard.says("main", vec![put(input(2, "u1", "hello"))]);
        assert_eq!(said(&heard, "main:u1"), own);
    }

    /// The call `c1` of `main` starts `child`, whose call `c2` starts `deep`, and
    /// both are at work.
    fn two_deep(background: bool) -> Heard {
        let mut heard = Heard::new();
        let first = agent(4, "u1", "c1", "child", "running");
        let first = if background { in_background(first) } else { first };
        heard.says(
            "main",
            vec![
                put(header(1, "u1", "running")),
                put(input(2, "u1", "go")),
                put(call(3, "u1", "c1", "running", json!({}))),
                put(first),
            ],
        );
        let child = vec![
            header(1, "t1", "running"),
            input(2, "t1", "look"),
            call(3, "t1", "c2", "running", json!({})),
            agent(4, "t1", "c2", "deep", "running"),
        ];
        heard.reads("child", child, json!({}));
        let deep = vec![
            header(1, "t2", "running"),
            input(2, "t2", "deeper"),
            call(3, "t2", "c3", "running", json!({})),
            text(4, "t2", "r3", "I see", "streaming"),
        ];
        heard.reads("deep", deep, json!({}));
        heard
    }

    #[test]
    fn what_a_sub_agents_sub_agent_does_is_under_its_call_and_ends_with_the_first() {
        let mut heard = two_deep(false);
        let expected = [
            "main:u1 < - turn-u1 Completed",
            "main:tool:c1 < - turn-u1 InProgress",
            "main:tool:c1:subagent < main:tool:c1 turn-u1 InProgress",
            "child:tool:c2 < main:tool:c1 turn-u1 InProgress",
            "child:tool:c2:subagent < child:tool:c2 turn-u1 InProgress",
            "deep:tool:c3 < child:tool:c2 turn-u1 InProgress",
            "deep:r3:text:0 < child:tool:c2 turn-u1 InProgress",
        ];
        assert_eq!(heard.outline(), expected);

        // It is stopped, and its conversation says nothing of that.
        heard.says("main", vec![put(agent(4, "u1", "c1", "child", "cancelled"))]);
        let open = heard.outline().into_iter().filter(|line| line.ends_with("InProgress"));
        let open: Vec<String> = open.collect();
        assert_eq!(open, ["main:tool:c1 < - turn-u1 InProgress"]);
    }

    #[test]
    fn a_conversation_nobody_started_is_nobodys() {
        let mut heard = two_deep(false);
        let stray = vec![header(1, "t9", "running"), text(2, "t9", "r9", "Hi", "streaming")];
        assert!(heard.reads("stray", stray, json!({})).is_empty());
    }

    #[test]
    fn a_command_in_the_background_ends_as_its_call_says_and_may_run_again() {
        let mut heard = Heard::new();
        let runs = "Command running in background with ID: exec_1. Output is being written to: \
                    /p/tasks/exec_1.output. You will be notified when it completes.";
        let started = call(3, "u1", "c1", "success", json!({ "output": { "text": runs } }));
        let runs = |started_ms| {
            patched(json!({ "backgroundWorks": [work("exec_1", "bash", "running", started_ms)] }))
        };
        let told = heard.says(
            "main",
            vec![put(header(1, "u1", "running")), put(started), runs(7)],
        );
        assert_eq!(told, ["main:tool:c1 is Completed", "main:job:exec_1@7 is InProgress"]);
        let job = heard.item("main:job:exec_1@7");
        assert_eq!(job.parent_id, Some(heard.item("main:tool:c1").id));
        let ItemBody::BackgroundTask {
            output_path,
            can_stop,
            ..
        } = job.body
        else {
            panic!("a job");
        };
        assert_eq!(output_path.as_deref(), Some("/p/tasks/exec_1.output"));
        assert!(can_stop);

        // It outlives the turn. Then it isn't listed any more.
        let told = heard.says("main", vec![put(header(1, "u1", "completedSuccess"))]);
        assert!(told.is_empty(), "{told:?}");
        let stopped = json!({ "output": { "text": "Background command \"x\" was stopped" } });
        let stopped = call(3, "u1", "c1", "cancelled", stopped);
        let none = patched(json!({ "backgroundWorks": [] }));
        let told = heard.says("main", vec![put(stopped), none]);
        assert_eq!(told, ["main:tool:c1 is Cancelled", "main:job:exec_1@7 is Cancelled"]);

        assert_eq!(heard.says("main", vec![runs(9)]), ["main:job:exec_1@9 is InProgress"]);
    }

    #[test]
    fn work_that_was_over_when_the_conversation_opened_is_none() {
        let mut heard = Heard::new();
        heard.rows.clear();
        heard.projector = Projector::new(cx());
        let works = |other: &str| {
            json!({ "backgroundWorks": [
                work("exec_1", "bash", "resultPending", 7), work("exec_2", "bash", other, 8),
            ] })
        };
        let told = heard.reads("main", vec![], works("running"));
        assert_eq!(told, ["main:job:exec_2@8 is InProgress"]);
        let told = heard.says("main", vec![patched(works("resultPending"))]);
        assert_eq!(told, ["main:job:exec_2@8 is Completed"]);
    }

    #[test]
    fn a_cut_takes_the_turns_behind_it_and_leaves_what_goes_on() {
        let mut heard = two_deep(true);
        let works = [work("agent_child", "subagent", "running", 7)];
        heard.says(
            "main",
            vec![
                put(call(3, "u1", "c1", "success", json!({ "output": { "text": "It runs" } }))),
                put(header(1, "u1", "completedSuccess")),
                patched(json!({ "backgroundWorks": works })),
            ],
        );
        heard.says(
            "main",
            vec![
                put(header(5, "u2", "running")),
                put(input(6, "u2", "and now?")),
                put(text(7, "u2", "r2", "Wait", "complete")),
                put(header(5, "u2", "completedSuccess")),
            ],
        );
        heard.says("child", vec![put(text(5, "t1", "r1", "Later", "streaming"))]);

        let cut = json!({ "op": "row.removed", "fromRowId": 5 });
        let told = heard.says("main", vec![cut]);
        assert_eq!(told, ["cut at main:u2", "child:r1:text:0 is InProgress"]);

        // Its launch goes, too: nothing shows it any more but that it runs.
        let cut = json!({ "op": "row.removed", "fromRowId": 1 });
        let told = heard.says("main", vec![cut]);
        assert_eq!(told, ["cut at main:u1", "main:job:agent_child@7 is InProgress"]);
        assert_eq!(heard.outline(), ["main:job:agent_child@7 < - - InProgress"]);
        assert!(heard.says("child", vec![grew(5, "text", ", still")]).is_empty());
    }

    /// ZCode shows the message first, as a turn of its own.
    #[test]
    fn a_goal_that_was_just_set_has_not_ended() {
        let mut heard = Heard::new();
        let mut goal = input(2, "u1", "/goal ship it");
        goal["inputKind"] = json!("sendGoalCommand");
        let set = vec![put(header(1, "u1", "completedSuccess")), put(goal)];
        let told = heard.says("main", set);
        assert_eq!(told, ["main:u1 is Completed", "main:goal:u1 is Completed"]);
        let state = |status: &str| {
            patched(json!({ "goal": { "objective": "ship it", "status": status } }))
        };
        assert!(heard.says("main", vec![state("active")]).is_empty());
        // It is cleared before anything else is said of it.
        let told = heard.says("main", vec![patched(json!({ "goal": null }))]);
        assert_eq!(told, ["main:goal:u1:end is Completed"]);
    }

    #[test]
    fn a_failed_turn_says_so_before_the_goal_it_was_for_is_paused() {
        let mut heard = Heard::new();
        let mut goal = input(2, "u1", "Ship it");
        goal["inputKind"] = json!("sendGoalCommand");
        let state = |status: &str| {
            json!({ "goal": { "objective": "Ship it", "status": status } })
        };
        let told = heard.says(
            "main",
            vec![
                put(header(1, "u1", "running")),
                put(goal),
                patched(state("active")),
            ],
        );
        assert_eq!(told, ["main:u1 is Completed", "main:goal:u1 is Completed"]);
        let told = heard.says(
            "main",
            vec![put(header(1, "u1", "failed")), patched(state("paused"))],
        );
        assert_eq!(told, ["main:u1:error is Completed", "main:goal:u1:end is Completed"]);
        let ItemBody::Error { failure } = heard.item("main:u1:error").body else {
            panic!("an error");
        };
        assert_eq!(failure.message, "The turn failed, and ZCode doesn't say why");
        // It stays paused, whatever else is said.
        let told = heard.says(
            "main",
            vec![put(header(3, "u2", "running")), put(input(4, "u2", "thanks"))],
        );
        assert_eq!(told, ["main:u2 is Completed"]);
    }

    #[test]
    fn a_request_belongs_to_the_call_that_asks_however_deep() {
        for background in [false, true] {
            let mut heard = two_deep(background);
            let pending = json!([asks("ask-1", "c1", None), asks("ask-3", "c3", Some("deep"))]);
            let told = heard.says("main", vec![patched(json!({ "pendingInteractions": pending }))]);
            assert_eq!(told, ["asks ask-1", "asks ask-3"]);
            let asked = heard.outs.iter().filter_map(|out| match out {
                Out::Open(request) => Some(request),
                _ => None,
            });
            let asked: Vec<_> = asked
                .map(|request| {
                    assert!(matches!(request.payload, RequestPayload::Approval { .. }));
                    let item = request.item_id.as_ref().map(short);
                    let turn = request.turn_id.as_ref().map(TurnId::as_str);
                    (item, turn, request.outlives_turn)
                })
                .collect();
            let expected = [
                (Some("main:tool:c1"), Some("turn-u1"), false),
                (Some("deep:tool:c3"), Some("turn-u1"), background),
            ];
            assert_eq!(asked, expected);

            // Somebody else answers one, and the conversation ends.
            let left = json!([asks("ask-3", "c3", Some("deep"))]);
            let told = heard.says("main", vec![patched(json!({ "pendingInteractions": left }))]);
            assert_eq!(told, ["withdraws ask-1"]);
            let outs = heard.projector.settle(ItemStatus::Cancelled);
            assert_eq!(brief(&outs[0]), "withdraws ask-3");
            heard.outs.extend(outs);
            let is_over = |item: &Item| !is_open(item.status);
            assert!(heard.items().iter().all(is_over), "{:?}", heard.outline());
        }
    }

    #[test]
    fn codegs_own_tools_dont_ask_in_a_conversation_that_has_them_from_codeg() {
        for (server, told) in [("codeg-mcp", "answers ask-1"), ("files", "asks ask-1")] {
            let mut heard = Heard::new();
            heard.projector.set_mcp_servers(&[McpServer::Http {
                name: server.to_owned(),
                url: "http://127.0.0.1/mcp".to_owned(),
                headers: BTreeMap::new(),
            }]);
            let mut ask = asks("ask-1", "c1", None);
            ask["payload"]["toolName"] = json!("mcp__codeg-mcp__overview");
            let state = patched(json!({ "pendingInteractions": [ask] }));
            assert_eq!(heard.says("main", vec![state]), [told]);
        }
    }

    /// An MCP server's question, of no call.
    #[test]
    fn a_request_of_no_call_outlives_the_turn_that_runs() {
        let asks = json!([{ "interactionId": "ask-1", "payload": {
            "kind": "userInput", "toolName": "McpElicitation",
            "questions": [{ "question": "Sure?" }],
        } }]);
        for (state, turn) in [("running", Some("turn-u1")), ("completedSuccess", None)] {
            let mut heard = Heard::new();
            heard.says("main", vec![put(header(1, "u1", state)), put(input(2, "u1", "hi"))]);
            heard.says("main", vec![patched(json!({ "pendingInteractions": asks }))]);
            let Some(Out::Open(request)) = heard.outs.last() else {
                panic!("nothing is asked: {:?}", heard.outs);
            };
            assert_eq!(request.turn_id.as_ref().map(TurnId::as_str), turn);
            assert!(request.outlives_turn);
        }
    }

    #[test]
    fn an_item_leads_to_the_row_it_is_made_of() {
        let rows: Vec<Row> = [
            header(1, "u1", "completedSuccess"),
            input(2, "u1", "hi"),
            text(3, "u1", "r1", "One", "complete"),
            call(4, "u1", "c1", "success", json!({})),
            text(5, "u1", "r1", "Two", "complete"),
        ]
        .into_iter()
        .map(|row| serde_json::from_value(row).unwrap())
        .collect();
        for (id, row) in [
            ("s0:zcode:main:u1", Some(2)),
            ("s0:zcode:main:r1:text:0", Some(3)),
            ("s0:zcode:main:tool:c1", Some(4)),
            ("s0:zcode:main:r1:text:1", Some(5)),
            ("s0:zcode:main:r1:text:2", None),
            ("s1:zcode:main:u1", None),
        ] {
            let found = row_of(&rows, "s0", "main", &ItemId::new(id));
            assert_eq!(found.map(|row| row.id), row, "{id}");
        }
    }
}
