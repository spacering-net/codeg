//! Agents that start other agents and talk to them.
//!
//! An agent another one starts is a conversation of its own, that lasts. Three
//! rules, and no others:
//!
//! - The id of its conversation is its address. Its title tells it apart, and
//!   two may have the same.
//! - Its last reply goes back to the one that started it, and to nobody else,
//!   as a report: once it is through, with all it set going.
//! - Everything else is a message, one at a time, and goes on where the one it
//!   is to left off. An answer is another one. One that was written before its
//!   sender had read the other's last says so.
//!
//! What is kept is in the database (`collab_service`): who is whose, what each
//! works on (a *run*, from the message that asks for it to its report) and
//! every message between them. This module is what moves:
//!
//! - `pump`: one worker for each conversation with something waiting for it,
//!   which hands it over as the conversation can take it: into the turn that
//!   runs, as the next one, or after opening it again. There is no other way a
//!   message gets to an agent.
//! - `turns`: the end of a turn, and what that means for the run it was of.
//! - `stop`: stopping, and what a stop leaves behind.
//! - `restart`: the trees a runtime takes over, at its start or later.
//! - `stand_in`: what an agent asks the user, when nobody is there to answer.
//! - `tools`: `start_agent`, `tell_agent`, `list_agents`, `stop_agent`.
//! - `view`: what the interface shows.
//! - `live`: all of it on real connections (`sessions::Sessions`).
//!
//! What must hold whatever happens:
//!
//! - A message is claimed before it goes out, so it goes one way only, and is
//!   given back only when it certainly didn't. When nobody can tell, what asks
//!   for work isn't sent again and its sender hears so; what only tells is, and
//!   says it may be the second time.
//! - A run ends and its report is written in one step. It isn't through while
//!   agents it started are at work, or one beside it that a message of this run
//!   set going: a report of work that isn't done sends the one above astray.
//!   Who waits for whom is by run, the later for the earlier never, so no two
//!   wait for each other.
//! - A stop is written before anything is stopped, and moves the conversation's
//!   epoch: what was claimed under the one before is called off.
//! - One runtime runs a tree (`codeg_core::runtimes`). Another one only writes
//!   to the database, which the one that runs it reads every [`Timing::look`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{AgentInstanceId, OutReason};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use tokio::sync::Notify;

use crate::acp::delegation::types::DelegationAgentDefaults;
use crate::acp::types::{AcpEvent, AgentAtWork};
use crate::db::entities::collab_message::{Channel, MessageState};
use crate::db::entities::conversation;
use crate::db::entities::conversation_stop::{self, StopState};
use crate::db::service::collab_service::{self as svc, Claimed, MessageRow, TreeClaim};
use crate::db::service::{conversation_stop_service, folder_service, pending_question_service};
use crate::models::agent::AgentType;

mod agents;
pub mod live;
mod options;
mod pump;
pub mod render;
mod restart;
pub mod sessions;
pub(crate) mod stand_in;
mod stop;
#[cfg(any(test, feature = "test-utils"))]
pub mod testing;
#[cfg(test)]
mod tests;
pub mod tools;
mod turns;
pub mod view;
mod worktree;

pub use agents::LiveStarts;
pub use sessions::Sessions;
pub use stand_in::{StandIn, ANSWER_WITHIN};
pub use tools::{Launch, Starts};
pub use turns::EndedTurn;
pub(crate) use turns::GOES_ON;
pub use worktree::remove_if_untouched;

/// How many agents of a conversation may run at once, when nobody set it.
pub const DEFAULT_PARALLEL: usize = 20;
pub const MAX_PARALLEL: usize = 64;

/// A wait for a usage limit that whoever started the agent hears of.
const LONG_WAIT: chrono::Duration = chrono::Duration::minutes(10);

#[derive(Debug, Clone, PartialEq)]
pub struct CollabConfig {
    /// Whether agents may start and write to others. Those at work go on
    /// without it.
    pub enabled: bool,
    /// How deep a tree may be; 1: the agents a conversation starts start none.
    pub depth_limit: u32,
    /// How many of a tree may run at once.
    pub parallel_limit: usize,
    /// What an agent of a kind is started with, and the source fixed for it.
    pub agent_defaults: BTreeMap<AgentType, DelegationAgentDefaults>,
}

impl Default for CollabConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            depth_limit: 1,
            parallel_limit: DEFAULT_PARALLEL,
            agent_defaults: BTreeMap::new(),
        }
    }
}

/// This runtime among those that share the database.
pub struct Me {
    pub id: String,
    pub is_alive: Box<dyn Fn(&str) -> bool + Send + Sync>,
}

impl Me {
    /// The process's own (`runtimes::start`); alone when it never asked for
    /// one. One that was refused takes nothing from anyone.
    pub fn current() -> Self {
        match codeg_core::runtimes::current() {
            Some(runtime) => Self {
                id: runtime.id().to_owned(),
                is_alive: Box::new(move |id| runtime.is_alive(id)),
            },
            None if !codeg_core::runtimes::was_refused() => Self::alone(),
            None => Self {
                is_alive: Box::new(|_| true),
                ..Self::alone()
            },
        }
    }

    pub fn alone() -> Self {
        Self {
            id: uuid::Uuid::new_v4().simple().to_string(),
            is_alive: Box::new(|_| false),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Messages that come this close together go out together, and the user's
    /// own, waiting in a client, goes first.
    pub gather: Duration,
    /// How often what may have changed without a word is looked at.
    pub look: Duration,
    /// How long `tell_agent` waits to say that the message arrived.
    pub tell: Duration,
    /// How long the call that asked the user has to say it passed the answer
    /// on.
    pub answer: Duration,
    /// How long a run may have nothing that works on it before it counts as
    /// cut off.
    pub adrift: Duration,
    /// No agent reads a message and has written its answer sooner: for those
    /// that don't say when they get to what was put into their turn.
    pub reply: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            gather: Duration::from_millis(1500),
            look: Duration::from_secs(2),
            tell: Duration::from_secs(3),
            answer: Duration::from_secs(10),
            adrift: Duration::from_secs(60),
            reply: Duration::from_millis(1500),
        }
    }
}

/// See the module. A handle: clones are the same engine.
#[derive(Clone)]
pub struct Collab {
    inner: Arc<Inner>,
}

struct Inner {
    db: DatabaseConnection,
    sessions: Arc<dyn Sessions>,
    starts: Arc<dyn Starts>,
    me: Me,
    timing: Timing,
    config: Mutex<CollabConfig>,
    state: Mutex<State>,
    /// Something moved: whoever waits for a message to arrive looks again.
    moved: Notify,
    /// Codeg quits.
    leaving: AtomicBool,
}

#[derive(Default)]
struct State {
    /// The conversations a worker looks after, and how to wake it.
    workers: HashMap<i32, Arc<Notify>>,
    /// What went out and wasn't confirmed, by the conversation it is to.
    flights: HashMap<i32, Flight>,
    /// What waits for the agent to pick it up, by conversation.
    offers: HashMap<i32, Offer>,
    /// The delivery the running turn of a conversation was begun with.
    begun: HashMap<i32, Begun>,
    /// Runs whose turn ended with something left running behind it.
    /// What it said since, as it went on by itself.
    held: HashMap<String, Option<String>>,
    /// Those that are just starting an agent.
    starting: HashMap<i32, usize>,
    /// The trees this runtime runs that have work left.
    trees: HashSet<i32>,
    /// The trees it ran that may still have agents open here.
    mine: HashSet<i32>,
    /// Of each of those trees, what the interface was last told that nothing
    /// writes down.
    standing: HashMap<i32, Vec<Standing>>,
    /// How often a conversation was opened since a message last got as far as
    /// its agent.
    opens: HashMap<i32, u32>,
    /// Held while this runtime takes a tree: whoever comes meanwhile finds it
    /// settled.
    claims: HashMap<i32, Arc<tokio::sync::Mutex<()>>>,
    /// Held while the turns of a conversation that ended are looked at.
    orders: HashMap<i32, Arc<tokio::sync::Mutex<()>>>,
    /// The conversations that are at something nobody works on, and since when.
    adrift: HashMap<i32, tokio::time::Instant>,
}

/// What a turn was begun with.
struct Begun {
    delivery_id: String,
    /// `None` for the root.
    run_id: Option<String>,
    /// The conversation's then: stopped since, the turn is called off.
    epoch: i32,
}

/// Where an agent is open and what holds it up, as `view` shows it.
#[derive(PartialEq, Eq)]
struct Standing {
    conversation_id: i32,
    connection_id: Option<String>,
    waits_for_user: bool,
    waits_for_limit: bool,
}

/// A delivery that began a turn, until the agent has it.
struct Flight {
    claimed: Claimed,
    /// The request was about to be written: from here on nobody can say it
    /// wasn't.
    attempted: bool,
}

/// A delivery in the hands of `check_user_feedback`.
struct Offer {
    connection_id: String,
    claimed: Claimed,
    text: String,
    /// It was handed out; the call hasn't said yet that it passed it on.
    handed_out: bool,
}

/// The copy of a repository an agent has for its own.
struct OwnCopy {
    /// The directory it was made from, while Codeg still knows that.
    of: Option<String>,
    directory: String,
    branch: String,
}

/// Collaboration couldn't read or write what it had to.
pub(crate) fn log(what: &str, conversation_id: i32, error: &impl std::fmt::Display) {
    tracing::warn!(target: "codeg_lib::acp::collab", conversation_id, %error, "[collab] {what}");
}

impl Collab {
    pub fn new(
        db: DatabaseConnection,
        sessions: Arc<dyn Sessions>,
        starts: Arc<dyn Starts>,
        me: Me,
        timing: Timing,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                db,
                sessions,
                starts,
                me,
                timing,
                config: Mutex::default(),
                state: Mutex::default(),
                moved: Notify::new(),
                leaving: AtomicBool::new(false),
            }),
        }
    }

    /// Codeg quits, and all connections close: nothing begins any more, and
    /// what they are at is left as it is, for the next start.
    pub(crate) fn leave(&self) {
        self.inner.leaving.store(true, Ordering::Release);
    }

    fn is_leaving(&self) -> bool {
        self.inner.leaving.load(Ordering::Acquire)
    }

    fn db(&self) -> &DatabaseConnection {
        &self.inner.db
    }

    fn sessions(&self) -> &dyn Sessions {
        self.inner.sessions.as_ref()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn order_of(&self, conversation_id: i32) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(self.state().orders.entry(conversation_id).or_default())
    }

    pub fn config(&self) -> CollabConfig {
        self.inner
            .config
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set_config(&self, config: CollabConfig) {
        *self
            .inner
            .config
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = config;
    }

    /// The source `id` was removed: no kind is fixed to it any more.
    pub(crate) fn source_removed(&self, id: &AgentInstanceId) {
        let mut config = self
            .inner
            .config
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(defaults) = config.agent_defaults.get_mut(&id.kind()) {
            defaults.agent_instance.take_if(|fixed| fixed == id);
        }
    }

    /// Whether the tree of `root_id` is this runtime's to run, taking it when
    /// nobody else does. One taken from a runtime that is gone is settled
    /// first (`restart`).
    async fn runs(&self, root_id: i32) -> bool {
        self.runs_or_takes(root_id, false).await
    }

    /// [`Self::runs`]. `left_behind`: work in a tree nobody ever ran is from a
    /// runtime that is gone, and settled like that of one that had it.
    async fn runs_or_takes(&self, root_id: i32, left_behind: bool) -> bool {
        let claim = Arc::clone(self.state().claims.entry(root_id).or_default());
        let _held = claim.lock().await;
        let nobodys =
            left_behind && matches!(svc::owner_of(self.db(), root_id).await, Ok(None));
        let me = &self.inner.me;
        let claimed = svc::claim_tree(self.db(), root_id, &me.id, |id| (me.is_alive)(id)).await;
        match claimed {
            Ok(claimed @ (TreeClaim::Ours | TreeClaim::Taken { .. })) => {
                self.state().mine.insert(root_id);
                if nobodys || claimed == (TreeClaim::Taken { after_other: true }) {
                    Box::pin(self.take_over(root_id)).await;
                }
                true
            }
            Ok(TreeClaim::Theirs) => {
                self.state().trees.remove(&root_id);
                false
            }
            Err(error) => {
                log("who runs the tree is not known", root_id, &error);
                false
            }
        }
    }

    /// Something in the tree of `root_id` was written: say what is left in it,
    /// to the connections and to the clients.
    async fn changed(&self, root_id: i32) {
        self.refresh(root_id).await;
        self.sessions().note_moved(root_id, Utc::now()).await;
        self.sessions().tell_tree(root_id);
        self.inner.moved.notify_waiters();
    }

    /// Have each conversation of the tree know which of the agents under it
    /// have work left, or a word for it on its way: until then its own work
    /// isn't over, and its connection stays.
    async fn refresh(&self, root_id: i32) {
        let read = async {
            let left = svc::left(self.db(), root_id).await?;
            let members = svc::members(self.db(), root_id).await?;
            let messages = svc::open_messages_in(self.db(), root_id).await?;
            let titles = self.titles_in(&members).await?;
            Ok::<_, crate::db::error::DbError>((left, members, messages, titles))
        };
        let (left, members, messages, titles) = match read.await {
            Ok(read) => read,
            Err(error) => return log("what is left in the tree is not known", root_id, &error),
        };
        let by_id: HashMap<i32, &svc::SessionRow> =
            members.iter().map(|row| (row.conversation_id, row)).collect();
        let mut below: HashMap<i32, BTreeSet<i32>> = HashMap::new();
        for id in left.all().iter().filter(|id| **id != root_id) {
            let mut at = by_id.get(id).and_then(|row| row.parent_id);
            while let Some(parent) = at {
                if !below.entry(parent).or_default().insert(*id) {
                    break;
                }
                at = by_id.get(&parent).and_then(|row| row.parent_id);
            }
        }
        for row in messages.iter().filter(|row| left.mail.contains(&row.to_id)) {
            if let Some(from) = row.from_id.filter(|from| by_id.contains_key(from)) {
                below.entry(row.to_id).or_default().insert(from);
            }
        }
        for row in &members {
            let id = row.conversation_id;
            let agents = below.remove(&id).unwrap_or_default();
            let agents = agents
                .into_iter()
                .filter(|agent| *agent != id)
                .filter(|agent| by_id.get(agent).is_some_and(|own| own.parent_id.is_some()))
                .map(|agent| AgentAtWork {
                    conversation_id: agent,
                    title: titles.get(&agent).cloned().unwrap_or_default(),
                })
                .collect();
            let left = AcpEvent::AgentsAtWork {
                agents,
                mail: left.mail.contains(&id),
                asks: left.asking.contains(&id),
            };
            self.sessions().tell_left(id, left).await;
        }
        if members.is_empty() {
            let left = AcpEvent::AgentsAtWork {
                agents: Vec::new(),
                mail: false,
                asks: !left.asking.is_empty(),
            };
            self.sessions().tell_left(root_id, left).await;
        }
        let mut state = self.state();
        if left.is_empty() {
            state.trees.remove(&root_id);
            state.standing.remove(&root_id);
        } else {
            state.trees.insert(root_id);
        }
    }

    /// What the conversations of `members` are called; those nobody named are
    /// left out.
    async fn titles_in(
        &self,
        members: &[svc::SessionRow],
    ) -> Result<HashMap<i32, String>, crate::db::error::DbError> {
        let rows = conversation::Entity::find()
            .filter(conversation::Column::Id.is_in(members.iter().map(|row| row.conversation_id)))
            .all(self.db())
            .await?;
        Ok(rows.into_iter().filter_map(|row| Some((row.id, row.title?))).collect())
    }

    /// The copy of the repository `own` works in; `None` when it has none of its
    /// own, or that isn't made yet.
    async fn copy_of(
        &self,
        own: &svc::SessionRow,
    ) -> Result<Option<OwnCopy>, crate::db::error::DbError> {
        let made = own.worktree_base.as_ref().is_some_and(|base| !base.is_empty());
        let Some(branch) = own.worktree_branch.clone().filter(|_| made) else {
            return Ok(None);
        };
        let there = conversation::Entity::find_by_id(own.conversation_id).one(self.db()).await?;
        let Some(there) = there else {
            return Ok(None);
        };
        let Some(folder) = folder_service::get_folder_by_id(self.db(), there.folder_id).await?
        else {
            return Ok(None);
        };
        let of = match folder.parent_id {
            Some(id) => folder_service::get_folder_by_id(self.db(), id).await?,
            None => None,
        };
        Ok(Some(OwnCopy {
            of: of.map(|folder| folder.path),
            directory: folder.path,
            branch,
        }))
    }

    /// What can't be told by a word: another runtime wrote to the database, a
    /// broadcast got lost, a call never said it passed an answer on. For the
    /// life of the process.
    pub async fn keep_looking(self) {
        loop {
            tokio::time::sleep(self.inner.timing.look).await;
            self.look_around().await;
        }
    }

    async fn look_around(&self) {
        let (trees, quiet): (Vec<i32>, Vec<i32>) = {
            let state = self.state();
            (
                state.trees.iter().copied().collect(),
                state.mine.difference(&state.trees).copied().collect(),
            )
        };
        for root_id in trees {
            self.look_at(root_id).await;
        }
        for root_id in quiet {
            self.look_at_quiet(root_id).await;
        }
    }

    /// Nothing is left in the tree: another runtime may have taken it for
    /// something new, and then no agent of it stays open here.
    async fn look_at_quiet(&self, root_id: i32) {
        let me = &self.inner.me.id;
        match svc::owner_of(self.db(), root_id).await {
            Ok(owner) if owner.as_ref() == Some(me) => {}
            Ok(_) => self.let_go_of(root_id).await,
            Err(error) => return log("who runs the tree is not known", root_id, &error),
        }
        let Ok(members) = svc::members(self.db(), root_id).await else {
            return;
        };
        let mut open = false;
        for row in members.iter().filter(|row| row.parent_id.is_some()) {
            let id = row.conversation_id;
            if self.sessions().connection_of(id).await.is_none() {
                continue;
            }
            // Deleted by another runtime.
            match self.is_there(id).await {
                Ok(false) => self.sessions().close(id).await,
                _ => open = true,
            }
        }
        if !open {
            self.state().mine.remove(&root_id);
        }
    }

    async fn look_at(&self, root_id: i32) {
        if !self.runs(root_id).await {
            self.let_go_of(root_id).await;
            return;
        }
        let members = match svc::members(self.db(), root_id).await {
            Ok(members) => members,
            Err(error) => return log("the tree was not read", root_id, &error),
        };
        let mut standing = Vec::new();
        for row in &members {
            let id = row.conversation_id;
            // Stopped by another runtime, or as its turn was being begun.
            let begun = self.state().begun.get(&id).map(|begun| begun.epoch);
            if begun.is_some_and(|epoch| epoch < row.stop_epoch) {
                self.state().begun.remove(&id);
                self.sessions().cancel(id, row.parent_id.is_some()).await;
            }
            self.stop_left_running(id).await;
            let step = self.sessions().last_step(id).await;
            if let Some(step) = &step {
                self.sessions().note_moved(root_id, step.at).await;
            }
            // It shows nothing until its limit resets, which can take hours.
            let stop = self.rests_on(id).await;
            if let Some(stop) = &stop {
                self.sessions().note_moved(root_id, Utc::now()).await;
                self.tell_of_long_wait(stop).await;
            }
            standing.push(Standing {
                conversation_id: id,
                connection_id: self.sessions().connection_of(id).await,
                waits_for_user: step.is_some_and(|step| step.waits_for_user.is_some()),
                waits_for_limit: stop.is_some(),
            });
            self.drain(id).await;
            self.settle_if_through(id).await;
            self.end_if_adrift(id).await;
        }
        let known = self.state().standing.get(&root_id) == Some(&standing);
        if !known {
            self.state().standing.insert(root_id, standing);
            self.sessions().tell_tree(root_id);
        }
        self.reclaim_answers(root_id).await;
        self.wake_all(root_id).await;
        self.refresh(root_id).await;
    }

    /// The run of `id` was stopped by another runtime while it waited for what
    /// its turn had left running: that stops too.
    async fn stop_left_running(&self, id: i32) {
        if self.state().held.is_empty() {
            return;
        }
        let Ok(Some(run)) = svc::last_run_of(self.db(), id).await else {
            return;
        };
        if !run.state.is_open() && self.state().held.remove(&run.id).is_some() {
            self.sessions().cancel(id, true).await;
        }
    }

    async fn waits_for_limit(&self, conversation_id: i32) -> bool {
        self.rests_on(conversation_id).await.is_some()
    }

    /// What keeps `conversation_id` from going on, while nobody acts on it.
    async fn rests_on(&self, conversation_id: i32) -> Option<conversation_stop::Model> {
        let stop = conversation_stop_service::get(self.db(), conversation_id).await;
        stop.ok().flatten().filter(|stop| stop.state != StopState::Taken)
    }

    /// Whoever started the agent of `stop` may rather give the work to another
    /// than wait this long.
    async fn tell_of_long_wait(&self, stop: &conversation_stop::Model) {
        let (id, now) = (stop.conversation_id, Utc::now());
        let limit = conversation_stop_service::reason_of(stop) == OutReason::UsageLimit;
        let until = stop.until.filter(|until| limit && *until - now > LONG_WAIT);
        let Some(until) = until.filter(|_| stop.state == StopState::Waiting) else {
            return;
        };
        match svc::tell_it_waits(self.db(), id, &how_long(now, until)).await {
            Ok(Some(parent)) => self.wake(parent),
            Ok(None) => {}
            Err(error) => log("nobody was told that the agent waits", id, &error),
        }
    }

    /// Wake whoever has something waiting in the tree of `root_id`.
    async fn wake_all(&self, root_id: i32) {
        match svc::open_messages_in(self.db(), root_id).await {
            Ok(rows) => {
                let to: HashSet<i32> = rows
                    .iter()
                    .filter(|row| row.state == MessageState::Pending)
                    .map(|row| row.to_id)
                    .collect();
                for id in to {
                    self.wake(id);
                }
            }
            Err(error) => log("the messages were not read", root_id, &error),
        }
    }

    /// Another runtime runs the tree now: its agents aren't kept open here.
    async fn let_go_of(&self, root_id: i32) {
        let Ok(members) = svc::members(self.db(), root_id).await else {
            return;
        };
        for row in members.iter().filter(|row| row.parent_id.is_some()) {
            let id = row.conversation_id;
            if matches!(self.sessions().look(id).await, sessions::Look::Idle { .. }) {
                self.sessions().close(id).await;
            }
        }
    }

    /// An answer that went out with the result of a call: the call says so, or
    /// it goes out as a message.
    async fn reclaim_answers(&self, root_id: i32) {
        let Ok(rows) = svc::open_messages_in(self.db(), root_id).await else {
            return;
        };
        let late = Utc::now()
            - chrono::Duration::from_std(self.inner.timing.answer)
                .unwrap_or_else(|_| chrono::Duration::seconds(10));
        let late = |row: &&MessageRow| {
            row.state == MessageState::Sending
                && row.channel == Some(Channel::ToolResult)
                && row.created_at < late
        };
        for row in rows.iter().filter(late) {
            if let Some(delivery_id) = &row.delivery_id {
                self.answer_lost(delivery_id).await;
            }
        }
    }

    // -----------------------------------------------------------------------
    // The user
    // -----------------------------------------------------------------------

    /// How often `conversation_id` was stopped till now, for
    /// [`Self::user_wrote`].
    pub async fn stops_of(&self, conversation_id: i32) -> i32 {
        let read = svc::stop_epoch(self.db(), conversation_id).await;
        read.unwrap_or_else(|error| {
            log("whether it was stopped is not known", conversation_id, &error);
            0
        })
    }

    /// The user (or whoever drives a root in their place) wrote to
    /// `conversation_id`, and it went out: it goes on, if they had stopped it,
    /// and its run says that they had a word in it. `stops`: as they wrote
    /// ([`Self::stops_of`]). Stopped once more since, it stays so.
    pub async fn user_wrote(&self, conversation_id: i32, stops: i32) {
        let written = async {
            let Some(own) = svc::session(self.db(), conversation_id).await? else {
                return Ok(false);
            };
            // First: what waits for them counts as left once they go on, and
            // then it is only for whoever has the tree.
            self.runs(own.root_id).await;
            let resumed = svc::resume(self.db(), conversation_id, Some(stops)).await?;
            svc::note_user_spoke(self.db(), conversation_id).await?;
            Ok::<_, crate::db::error::DbError>(resumed)
        };
        match written.await {
            Ok(true) => {
                if let Ok(root_id) = svc::root_of(self.db(), conversation_id).await {
                    self.changed(root_id).await;
                }
                self.wake(conversation_id);
            }
            Ok(false) => {}
            Err(error) => log("the user's message was not noted", conversation_id, &error),
        }
    }

    /// The user answered `question_id`. `None` when somebody was first. What
    /// comes back is the message that takes the answer to the agent: the
    /// result of the call that asked, or on its way by itself.
    pub async fn answered(
        &self,
        question_id: &str,
        answer: String,
        body: String,
    ) -> Result<Option<MessageRow>, crate::db::error::DbError> {
        let Some(asked) = pending_question_service::get(self.db(), question_id).await? else {
            return Ok(None);
        };
        // First: a call of a runtime that is gone doesn't wait any more.
        let root_id = svc::ensure_root(self.db(), asked.conversation_id).await?;
        self.runs(root_id).await;
        let kept = pending_question_service::answer(self.db(), question_id, answer, body).await?;
        let Some((question, message)) = kept else {
            return Ok(None);
        };
        self.changed(root_id).await;
        self.wake(question.conversation_id);
        Ok(Some(message))
    }

    /// The call that asked passed the answer on.
    pub async fn answer_passed_on(&self, delivery_id: &str) {
        self.received(delivery_id).await;
    }

    /// The call that asked was gone when the answer came.
    pub async fn answer_lost(&self, delivery_id: &str) {
        match svc::lose(self.db(), delivery_id, false).await {
            Ok(to) => {
                for id in to {
                    self.wake(id);
                }
            }
            Err(error) => log("an answer was not kept for later", 0, &error),
        }
    }

    /// A question was asked, detached or closed in `conversation_id`.
    pub async fn questions_changed(&self, conversation_id: i32) {
        let told = async {
            let asks = pending_question_service::open_in(self.db(), conversation_id).await?;
            let root_id = if asks.is_empty() {
                svc::root_of(self.db(), conversation_id).await?
            } else {
                // Its call waits here: another runtime that starts meanwhile
                // leaves it alone.
                let root_id = svc::ensure_root(self.db(), conversation_id).await?;
                self.runs(root_id).await;
                root_id
            };
            self.changed(root_id).await;
            Ok::<_, crate::db::error::DbError>(())
        };
        if let Err(error) = told.await {
            log("a question was not told", conversation_id, &error);
        }
    }

    /// Whether the conversation is still there: not deleted.
    async fn is_there(&self, conversation_id: i32) -> Result<bool, crate::db::error::DbError> {
        svc::is_there(self.db(), conversation_id).await
    }

    /// Who stands in for the user on a connection of `conversation_id`; `None`:
    /// no agent started it.
    pub async fn stand_in(&self, conversation_id: i32) -> Option<Arc<StandIn>> {
        match svc::session(self.db(), conversation_id).await {
            Ok(row) => {
                row?.parent_id?;
            }
            Err(error) => {
                log("who started it was not read", conversation_id, &error);
                return None;
            }
        }
        let this = self.clone();
        Some(Arc::new(StandIn::new(move |what| {
            let this = this.clone();
            async move { this.denied(conversation_id, &what).await }
        })))
    }

    /// Nobody answered `what` in time, in `conversation_id`.
    pub async fn denied(&self, conversation_id: i32, what: &str) {
        if let Err(error) = svc::note_denied(self.db(), conversation_id, what).await {
            log("a refusal was not noted", conversation_id, &error);
        }
    }

    /// Whether anything is left to do in the tree `conversation_id` is in.
    pub async fn is_through(&self, conversation_id: i32) -> bool {
        let read = async {
            let root_id = svc::root_of(self.db(), conversation_id).await?;
            Ok::<_, crate::db::error::DbError>(svc::left(self.db(), root_id).await?.is_empty())
        };
        read.await.unwrap_or_else(|error| {
            log("what is left in the tree is not known", conversation_id, &error);
            false
        })
    }

    /// Whether the work of `conversation_id` isn't over yet, for whoever settles
    /// it (a task, an automation): something is left in its tree, or it may still
    /// hear back from a session outside. Never so for an agent another one
    /// started, whose run waits for its own only.
    #[codeg_macros::boxed_async]
    pub async fn holds_open(&self, conversation_id: i32) -> bool {
        match svc::session(self.db(), conversation_id).await {
            Ok(Some(own)) if own.parent_id.is_some() => false,
            _ => {
                !self.is_through(conversation_id).await
                    || self.may_hear_back(conversation_id).await
            }
        }
    }

    /// Whether a session outside the tree of `conversation_id`, its root, still
    /// has to do with what one of it wrote there: that was told that an answer
    /// wakes it, and ended its turn on that. Not for ever: the turn that took the
    /// message in can be somebody else's, and last hours.
    async fn may_hear_back(&self, conversation_id: i32) -> bool {
        let within = chrono::Duration::from_std(ANSWER_WITHIN).unwrap_or(LONG_WAIT);
        let since = Utc::now() - within;
        let asked = match svc::unanswered(self.db(), conversation_id, since).await {
            Ok(asked) => asked,
            Err(error) => {
                log("whether an answer may come is not known", conversation_id, &error);
                return false;
            }
        };
        if asked.is_empty() {
            return false;
        }
        let turns: HashMap<i32, _> = self.sessions().in_a_turn().await.into_iter().collect();
        asked.iter().any(|row| {
            let Some(there) = row.settled_at else {
                return true;
            };
            let Some(began) = turns.get(&row.to_id) else {
                return false;
            };
            if row.channel == Some(Channel::Turn) {
                let state = self.state();
                let begun = state.begun.get(&row.to_id);
                return begun.is_some_and(|begun| Some(&begun.delivery_id) == row.delivery_id.as_ref());
            }
            began.is_none_or(|began| began <= there)
        })
    }

    /// Whether the user stopped `conversation_id` and hasn't written to it since.
    pub async fn is_paused(&self, conversation_id: i32) -> bool {
        match svc::session(self.db(), conversation_id).await {
            Ok(own) => own.is_some_and(|own| own.paused_at.is_some()),
            Err(error) => {
                log("whether it was stopped is not known", conversation_id, &error);
                false
            }
        }
    }

    /// Whether `conversation_id` is this runtime's to go on with: its tree is,
    /// or was nobody's and now is.
    pub async fn takes_on(&self, conversation_id: i32) -> bool {
        match svc::root_of(self.db(), conversation_id).await {
            Ok(root_id) => self.runs(root_id).await,
            Err(error) => {
                log("whose tree it is in is not known", conversation_id, &error);
                false
            }
        }
    }

    /// What `conversation_id` may do among agents; `None`: no agent started it.
    pub async fn identity(&self, conversation_id: i32) -> Option<Identity> {
        let row = svc::session(self.db(), conversation_id).await.ok()??;
        row.parent_id?;
        Some(Identity {
            may_start: i64::from(row.depth) < i64::from(self.config().depth_limit),
        })
    }
}

/// See [`Collab::identity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// It may start others.
    pub may_start: bool,
}

/// `text` on one line of at most `most` characters, with nothing in it that
/// passes for the line's end or for what divides a line of the list.
pub(crate) fn one_line(text: &str, most: usize) -> String {
    let words = text.split_whitespace().map(|word| match word {
        "·" => "-",
        word => word,
    });
    let mut line = words.collect::<Vec<_>>().join(" ");
    line.retain(|c| !c.is_control());
    match line.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

/// "4m", "2h 10m": for how long something has been so.
pub(crate) fn how_long(since: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = (now - since).num_seconds().max(0);
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m", seconds / 60),
        3600..=86_399 => match (seconds % 3600) / 60 {
            0 => format!("{}h", seconds / 3600),
            minutes => format!("{}h {minutes}m", seconds / 3600),
        },
        _ => format!("{}d", seconds / 86_400),
    }
}
