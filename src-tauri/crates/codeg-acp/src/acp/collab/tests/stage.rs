//! Agents a test has in hand: each does only what the test says, when it says
//! so, and what they were given and told is written down.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use codeg_protocol::agent::{AgentInstanceId, PickReason};
use serde_json::{json, Value};
use tokio::sync::{oneshot, Semaphore};

use crate::acp::collab::sessions::{
    LastStep, LeftRunning, Look, Outgoing, Running, SendError, Sessions, Settled, Takes,
};
use crate::acp::collab::tools::{Answer, Caller, Launch, Starts, LIST, START, STOP, TELL};
use crate::acp::collab::{Collab, CollabConfig, EndedTurn, Me, Timing};
use crate::acp::types::AcpEvent;
use crate::db::entities::collab_message::{MessageKind, MessageState};
use crate::db::entities::collab_run::RunState;
use crate::db::entities::collab_session as session;
use crate::db::service::collab_service as svc;
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use crate::db::AppDatabase;
use crate::models::agent::AgentType;

/// Quick, so that what is only polled for comes soon; nothing goes adrift by
/// itself. Not on paused time: the database answers from a thread of its own,
/// and a paused clock runs ahead while a test waits for it.
pub const TIMING: Timing = Timing {
    gather: Duration::ZERO,
    look: Duration::from_millis(10),
    tell: Duration::from_millis(200),
    answer: Duration::from_secs(3600),
    adrift: Duration::from_secs(3600),
    reply: Duration::ZERO,
};

struct Turn {
    delivery_id: Option<String>,
    own: bool,
}

struct Agent {
    open: bool,
    /// How often it was opened: what its connection is called by.
    opened: u32,
    turns: u64,
    turn: Option<Turn>,
    /// The turns that ended, till the engine takes them.
    ended: Vec<EndedTurn>,
    /// When the last one did.
    ended_at: Option<chrono::DateTime<Utc>>,
    held: bool,
    takes: Takes,
    waits_for_user: Option<String>,
}

impl Default for Agent {
    fn default() -> Self {
        Self {
            open: false,
            opened: 0,
            turns: 0,
            turn: None,
            ended: Vec::new(),
            ended_at: None,
            held: false,
            takes: Takes::Nothing,
            waits_for_user: None,
        }
    }
}

/// A message that got to an agent.
#[derive(Debug, Clone)]
pub struct Got {
    pub to: i32,
    pub delivery_id: String,
    pub text: String,
    pub asks: bool,
    /// Into the turn that ran.
    pub steered: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Did {
    Opened(i32),
    /// Whether what its turns left running went too.
    Cancelled(i32, bool),
    Closed(i32),
    Discarded(i32),
}

pub struct Inner {
    agents: HashMap<i32, Agent>,
    pub got: Vec<Got>,
    pub did: Vec<Did>,
    /// Each step waits for a permit, where there is a gate.
    pub opening: Option<Arc<Semaphore>>,
    pub writing: Option<Arc<Semaphore>>,
    pub steering: Option<Arc<Semaphore>>,
    /// Why no agent can be opened.
    pub cannot_open: Option<String>,
    /// Why what asks for work is refused.
    pub refuses: Option<String>,
    /// The agent ends as soon as it is open.
    pub ends_at_once: bool,
    /// The agent says that it has a message, as it gets it.
    pub acknowledges: bool,
    /// What the agents wrote down themselves: the deliveries they name.
    pub records: HashSet<String>,
    /// The agents say when they get to what was put into their turn: these
    /// deliveries they did. `None`: they say nothing.
    pub read: Option<HashSet<String>>,
    /// What an agent said last, and after which delivery.
    pub last_replies: HashMap<i32, (String, String)>,
    /// What runs on behind the next turn that ends.
    behind: HashMap<i32, oneshot::Receiver<String>>,
    /// Its process is gone: nothing in it goes on.
    pub dead: bool,
}

/// The connections of one runtime.
pub struct Stage {
    me: Weak<Stage>,
    engine: OnceLock<Collab>,
    inner: Mutex<Inner>,
}

impl Stage {
    fn new() -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            engine: OnceLock::new(),
            inner: Mutex::new(Inner {
                agents: HashMap::new(),
                got: Vec::new(),
                did: Vec::new(),
                opening: None,
                writing: None,
                steering: None,
                cannot_open: None,
                refuses: None,
                ends_at_once: false,
                acknowledges: true,
                records: HashSet::new(),
                read: None,
                last_replies: HashMap::new(),
                behind: HashMap::new(),
                dead: false,
            }),
        })
    }

    pub fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }

    fn engine(&self) -> Collab {
        self.engine.get().expect("the engine").clone()
    }

    /// The turns of `id` that the engine wasn't told of.
    fn take_ended(&self, id: i32) -> Vec<EndedTurn> {
        let mut inner = self.inner();
        inner.agents.get_mut(&id).map(|agent| std::mem::take(&mut agent.ended)).unwrap_or_default()
    }

    /// The turn of `id` is over, and the engine isn't told.
    pub fn end_untold(&self, id: i32, stop_reason: &str, reply: Option<&str>) {
        let mut inner = self.inner();
        let agent = inner.agents.get_mut(&id).expect("an agent");
        let Some(turn) = agent.turn.take() else {
            return;
        };
        agent.turns += 1;
        agent.ended_at = Some(Utc::now());
        agent.ended.push(EndedTurn {
            delivery_id: turn.delivery_id,
            prompted: !turn.own,
            stop_reason: stop_reason.to_owned(),
            error: None,
            reply: reply.map(str::to_owned),
            steps: 2,
            at: Utc::now(),
        });
    }

    pub async fn end_as(&self, id: i32, stop_reason: &str, reply: Option<&str>) {
        self.end_untold(id, stop_reason, reply);
        self.engine().turns_ended(id, async { self.take_ended(id) }).await;
    }

    /// The agent `id` is through with its turn.
    pub async fn ends(&self, id: i32, reply: &str) {
        self.end_as(id, "end_turn", Some(reply)).await;
    }

    fn begin(&self, id: i32, turn: Turn) {
        let mut inner = self.inner();
        let agent = inner.agents.get_mut(&id).expect("an agent");
        assert!(agent.open && agent.turn.is_none(), "{id} can't begin a turn");
        agent.turn = Some(turn);
    }

    /// The user begins a turn with `id`.
    pub async fn user_begins(&self, id: i32) {
        let stops = self.engine().stops_of(id).await;
        self.begin(id, Turn { delivery_id: None, own: false });
        self.engine().user_wrote(id, stops).await;
    }

    /// The agent `id` begins one by itself.
    pub fn begins_itself(&self, id: i32) {
        self.begin(id, Turn { delivery_id: None, own: true });
    }

    /// The turn that stopped at a limit goes on.
    pub fn goes_on(&self, id: i32) {
        let delivery_id = Some(crate::acp::collab::GOES_ON.to_owned());
        self.begin(id, Turn { delivery_id, own: false });
    }

    /// The process of `id` is gone, and so is the turn it was at.
    pub async fn dies(&self, id: i32) {
        self.go(id);
        self.engine().connection_ended(id, Some("it crashed.")).await;
    }

    /// [`Self::dies`], and nobody says so.
    pub fn go(&self, id: i32) {
        let mut inner = self.inner();
        let agent = inner.agents.entry(id).or_default();
        (agent.open, agent.turn) = (false, None);
        agent.ended.clear();
    }

    pub fn is_open(&self, id: i32) -> bool {
        self.inner().agents.get(&id).is_some_and(|agent| agent.open)
    }

    pub fn takes(&self, id: i32, takes: Takes) {
        self.inner().agents.entry(id).or_default().takes = takes;
    }

    pub fn holds(&self, id: i32, held: bool) {
        self.inner().agents.entry(id).or_default().held = held;
    }

    pub fn waits_for_user(&self, id: i32, card: Option<&str>) {
        let card = card.map(str::to_owned);
        self.inner().agents.entry(id).or_default().waits_for_user = card;
    }

    /// What the agent leaves running as its turn ends; its last words are said
    /// with what comes back.
    pub fn leaves_running(&self, id: i32) -> oneshot::Sender<String> {
        let (through, waits) = oneshot::channel();
        self.inner().behind.insert(id, waits);
        through
    }

    pub fn did(&self, what: Did) -> usize {
        self.inner().did.iter().filter(|did| **did == what).count()
    }

    pub fn opens(&self, id: i32) {
        let mut inner = self.inner();
        inner.did.push(Did::Opened(id));
        let ends_at_once = inner.ends_at_once;
        let agent = inner.agents.entry(id).or_default();
        agent.open = !ends_at_once;
        agent.opened += 1;
    }

    async fn pass(gate: Option<Arc<Semaphore>>) {
        if let Some(gate) = gate {
            gate.acquire().await.expect("a gate stays").forget();
        }
    }

    /// What the connection does with a message it let in.
    async fn write(self: Arc<Self>, message: Outgoing) {
        let gate = self.inner().writing.clone();
        Self::pass(gate).await;
        if self.inner().dead {
            return;
        }
        let (id, delivery_id) = (message.conversation_id, message.delivery_id.clone());
        if self.engine().attempted(id, &delivery_id).await.is_err() {
            self.end_as(id, "rejected", None).await;
            return;
        }
        let acknowledges = {
            let mut inner = self.inner();
            let turn = inner.agents.get(&id).and_then(|agent| agent.turn.as_ref());
            // Called off meanwhile.
            if turn.is_none_or(|turn| turn.delivery_id.as_ref() != Some(&delivery_id)) {
                return;
            }
            inner.got.push(got(&message, false));
            inner.acknowledges
        };
        if acknowledges {
            self.engine().received(&delivery_id).await;
        }
    }
}

fn got(message: &Outgoing, steered: bool) -> Got {
    Got {
        to: message.conversation_id,
        delivery_id: message.delivery_id.clone(),
        text: message.text.clone(),
        asks: message.asks,
        steered,
    }
}

fn connection(id: i32, opened: u32) -> String {
    format!("c{id}.{opened}")
}

struct Behind(Option<oneshot::Receiver<String>>);

#[async_trait]
impl LeftRunning for Behind {
    async fn settled(&mut self) -> Option<Settled> {
        let added = self.0.take()?.await.ok()?;
        Some(Settled { said: Some(added), ..Settled::default() })
    }
}

#[async_trait]
impl Sessions for Stage {
    async fn look(&self, id: i32) -> Look {
        let inner = self.inner();
        if inner.dead {
            return Look::Held;
        }
        let Some(agent) = inner.agents.get(&id).filter(|agent| agent.open || agent.held) else {
            return Look::Closed;
        };
        let connection_id = connection(id, agent.opened);
        match &agent.turn {
            _ if agent.held => Look::Held,
            None => Look::Idle { connection_id },
            Some(turn) => Look::Running(Running {
                connection_id,
                turn: agent.turns,
                delivery_id: turn.delivery_id.clone(),
                own: turn.own,
                takes: agent.takes,
            }),
        }
    }

    async fn open(&self, row: &session::Model) -> Result<(), String> {
        let (gate, refused) = {
            let inner = self.inner();
            (inner.opening.clone(), inner.cannot_open.clone())
        };
        Self::pass(gate).await;
        match refused {
            Some(why) => Err(why),
            None => {
                self.opens(row.conversation_id);
                Ok(())
            }
        }
    }

    async fn send(&self, connection_id: &str, message: &Outgoing) -> Result<(), SendError> {
        let id = message.conversation_id;
        {
            let mut inner = self.inner();
            if let Some(why) = inner.refuses.clone().filter(|_| message.asks) {
                return Err(SendError::Refused(why));
            }
            let agent = inner.agents.entry(id).or_default();
            let there = agent.open && connection(id, agent.opened) == connection_id;
            if !there || agent.turn.is_some() {
                return Err(SendError::NotNow);
            }
            agent.turn = Some(Turn {
                delivery_id: Some(message.delivery_id.clone()),
                own: false,
            });
        }
        let this = self.me.upgrade().expect("the stage");
        tokio::spawn(this.write(message.clone()));
        Ok(())
    }

    async fn steer(
        &self,
        connection_id: &str,
        turn: u64,
        message: &Outgoing,
    ) -> Result<(), SendError> {
        let id = message.conversation_id;
        let gate = self.inner().steering.clone();
        Self::pass(gate).await;
        let mut inner = self.inner();
        if let Some(why) = inner.refuses.clone().filter(|_| message.asks) {
            return Err(SendError::Refused(why));
        }
        let agent = inner.agents.entry(id).or_default();
        let there = agent.open && connection(id, agent.opened) == connection_id;
        if !there || agent.turn.is_none() || agent.turns != turn {
            return Err(SendError::NotNow);
        }
        inner.got.push(got(message, true));
        Ok(())
    }

    async fn has_read(&self, _: i32, delivery_id: &str) -> Option<bool> {
        Some(self.inner().read.as_ref()?.contains(delivery_id))
    }

    async fn own_record_names(&self, _: i32, delivery_id: &str) -> bool {
        self.inner().records.contains(delivery_id)
    }

    async fn in_users_turn(&self, id: i32) -> bool {
        let inner = self.inner();
        let turn = inner.agents.get(&id).and_then(|agent| agent.turn.as_ref());
        turn.is_some_and(|turn| turn.delivery_id.is_none() && !turn.own)
    }

    async fn last_reply(&self, id: i32, deliveries: &[String]) -> Option<String> {
        let (after, reply) = self.inner().last_replies.get(&id).cloned()?;
        deliveries.contains(&after).then_some(reply)
    }

    async fn ended_turns(&self, id: i32) -> Vec<EndedTurn> {
        self.take_ended(id)
    }

    async fn takes(&self, id: i32) -> Takes {
        let inner = self.inner();
        inner.agents.get(&id).map_or(Takes::Nothing, |agent| agent.takes)
    }

    async fn reaches_others(&self, _: i32) -> bool {
        true
    }

    async fn left_running(&self, id: i32) -> Option<Box<dyn LeftRunning>> {
        let waits = self.inner().behind.remove(&id)?;
        Some(Box::new(Behind(Some(waits))))
    }

    async fn screened(&self, _: &str, message: &Outgoing) -> Result<String, SendError> {
        match self.inner().refuses.clone() {
            Some(why) if message.asks => Err(SendError::Refused(why)),
            _ => Ok(message.text.clone()),
        }
    }

    fn screens(&self) -> bool {
        self.inner().refuses.is_some()
    }

    async fn cancel(&self, id: i32, work: bool) {
        self.inner().did.push(Did::Cancelled(id, work));
        let this = self.me.upgrade().expect("the stage");
        if self.inner().agents.get(&id).is_some_and(|agent| agent.turn.is_some()) {
            // It hears of it like of any end, later.
            this.end_untold(id, "cancelled", None);
            tokio::spawn(async move {
                let ended = async { this.take_ended(id) };
                this.engine().turns_ended(id, ended).await;
            });
        }
    }

    async fn close(&self, id: i32) {
        if !self.is_open(id) {
            return;
        }
        self.inner().did.push(Did::Closed(id));
        self.go(id);
        let this = self.me.upgrade().expect("the stage");
        tokio::spawn(async move {
            // Not of one that goes on at another connection.
            if !this.is_open(id) {
                this.engine().connection_ended(id, None).await;
            }
        });
    }

    async fn discard(&self, id: i32) {
        self.inner().did.push(Did::Discarded(id));
        self.close(id).await;
    }

    async fn connection_of(&self, id: i32) -> Option<String> {
        let inner = self.inner();
        let agent = inner.agents.get(&id).filter(|agent| agent.open)?;
        Some(connection(id, agent.opened))
    }

    async fn in_a_turn(&self) -> Vec<(i32, Option<chrono::DateTime<Utc>>)> {
        let inner = self.inner();
        let agents = inner.agents.iter().filter(|(_, agent)| agent.turn.is_some());
        agents.map(|(id, _)| (*id, None)).collect()
    }

    async fn still_at(&self, id: i32, since: chrono::DateTime<Utc>) -> bool {
        let inner = self.inner();
        let agent = inner.agents.get(&id).filter(|agent| agent.turn.is_some());
        agent.is_some_and(|agent| agent.ended_at.is_none_or(|ended| ended <= since))
    }

    async fn last_step(&self, id: i32) -> Option<LastStep> {
        let inner = self.inner();
        let agent = inner.agents.get(&id).filter(|agent| agent.open)?;
        Some(LastStep {
            what: Some("Running `ls`".to_owned()),
            at: Utc::now(),
            waits_for_user: agent.waits_for_user.clone(),
        })
    }

    async fn tell_lists(&self, _: &[i32]) {}

    async fn tell_left(&self, _: i32, _: AcpEvent) {}

    async fn note_moved(&self, _: i32, _: chrono::DateTime<Utc>) {}

    fn tell_tree(&self, _: i32) {}
}

/// Every agent asked for is a Codex in the caller's folder.
struct Casting {
    folder_id: i32,
}

#[async_trait]
impl Starts for Casting {
    async fn prepare(&self, _: &Caller, _: &Value, _: &CollabConfig) -> Result<Launch, String> {
        Ok(Launch {
            agent_type: AgentType::Codex,
            instance: AgentInstanceId::default_for(AgentType::Codex),
            reason: PickReason::Only,
            assistant: None,
            folder_id: self.folder_id,
        })
    }

    async fn made(&self, _: i32, _: &Launch) {}
}

/// `look`ed at until it is there.
pub async fn until<T, F>(what: &str, mut look: impl FnMut() -> F) -> T
where
    F: Future<Output = Option<T>>,
{
    for _ in 0..1000 {
        if let Some(found) = look().await {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("never came: {what}");
}

/// One runtime on a database: its engine, and the agents that are open in it.
/// The root is open in the first.
pub struct Rig {
    pub db: AppDatabase,
    pub folder: i32,
    pub root: i32,
    pub stage: Arc<Stage>,
    pub collab: Collab,
    /// The runtimes that run, on this database.
    alive: Arc<Mutex<HashSet<&'static str>>>,
    name: &'static str,
}

impl Rig {
    pub async fn new() -> Self {
        Self::timed(TIMING).await
    }

    pub async fn timed(timing: Timing) -> Self {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/collab").await;
        let root = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let rig = Self::on(db, folder, root, Arc::default(), "one", timing);
        rig.stage.opens(root);
        rig
    }

    fn on(
        db: AppDatabase,
        folder: i32,
        root: i32,
        alive: Arc<Mutex<HashSet<&'static str>>>,
        name: &'static str,
        timing: Timing,
    ) -> Self {
        alive.lock().unwrap().insert(name);
        let there = Arc::clone(&alive);
        let me = Me {
            id: name.to_owned(),
            is_alive: Box::new(move |id| there.lock().unwrap().contains(id)),
        };
        let stage = Stage::new();
        let sessions = Arc::clone(&stage) as Arc<dyn Sessions>;
        let starts = Arc::new(Casting { folder_id: folder });
        let collab = Collab::new(db.conn.clone(), sessions, starts, me, timing);
        collab.set_config(CollabConfig {
            enabled: true,
            depth_limit: 4,
            ..CollabConfig::default()
        });
        assert!(stage.engine.set(collab.clone()).is_ok());
        Self {
            db,
            folder,
            root,
            stage,
            collab,
            alive,
            name,
        }
    }

    /// Another runtime on the same database, with nothing open.
    pub fn another(&self) -> Self {
        let db = AppDatabase {
            conn: self.db.conn.clone(),
        };
        Self::on(db, self.folder, self.root, Arc::clone(&self.alive), "two", TIMING)
    }

    /// The process is killed.
    pub fn dies(&self) {
        self.stage.inner().dead = true;
        self.alive.lock().unwrap().remove(self.name);
    }

    pub async fn call(&self, from: i32, tool: &str, args: Value) -> Answer {
        let caller = Caller {
            connection_id: "c".to_owned(),
            conversation_id: from,
            working_dir: "/work/collab".into(),
        };
        self.collab.call(&caller, tool, &args).await
    }

    /// [`Self::call`], which does it.
    pub async fn done(&self, from: i32, tool: &str, args: Value) -> Value {
        let answer = self.call(from, tool, args).await;
        assert!(!answer.is_error, "{tool}: {}", answer.text);
        serde_json::from_str(&answer.text).expect("JSON")
    }

    /// Have `from` start an agent called `name`: its conversation.
    pub async fn starts(&self, from: i32, name: &str) -> i32 {
        let args = json!({ "title": name, "agent_type": "codex", "task": format!("do {name}") });
        let said = self.done(from, START, args).await;
        i32::try_from(said["session_id"].as_i64().unwrap()).unwrap()
    }

    /// The list, as `from` gets it.
    pub async fn lists(&self, from: i32, args: Value) -> String {
        let answer = self.call(from, LIST, args).await;
        assert!(!answer.is_error, "{}", answer.text);
        answer.text
    }

    /// [`Self::starts`], once it has its task.
    pub async fn start(&self, from: i32, name: &str) -> i32 {
        let id = self.starts(from, name).await;
        self.got(id, 1).await;
        id
    }

    /// One that did its task, which the root knows, and rests.
    pub async fn rested(&self, name: &str) -> i32 {
        let before = self.count(self.root);
        let id = self.start(self.root, name).await;
        self.stage.ends(id, "ready").await;
        self.got(self.root, before + 1).await;
        self.stage.ends(self.root, "").await;
        id
    }

    /// What the one that did is told, besides the ids.
    pub async fn tells(&self, from: i32, to: i32, message: &str) -> String {
        let said = self.done(from, TELL, json!({ "session_id": to, "message": message })).await;
        assert_eq!(said["session_id"], to);
        said["message"].as_str().unwrap().to_owned()
    }

    pub async fn stops(&self, from: i32, id: i32) -> String {
        let said = self.done(from, STOP, json!({ "session_id": id })).await;
        said["message"].as_str().unwrap().to_owned()
    }

    /// How many messages got to `to`.
    pub fn count(&self, to: i32) -> usize {
        self.stage.inner().got.iter().filter(|got| got.to == to).count()
    }

    /// The `n`th message that gets to `to`, once it has, and that there is no
    /// other.
    pub async fn got(&self, to: i32, n: usize) -> Got {
        let what = format!("message {n} to {to}");
        let all = until(&what, || async {
            let inner = self.stage.inner();
            let all: Vec<Got> = inner.got.iter().filter(|got| got.to == to).cloned().collect();
            (all.len() >= n).then_some(all)
        })
        .await;
        assert_eq!(all.len(), n, "{all:#?}");
        all.last().expect("one").clone()
    }

    /// Long enough for whatever would happen.
    pub async fn calm(&self) {
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    pub async fn run_of(&self, id: i32) -> svc::RunRow {
        svc::last_run_of(&self.db.conn, id).await.unwrap().expect("a run")
    }

    pub async fn run_is(&self, id: i32, state: RunState) -> svc::RunRow {
        until(&format!("{id} {state:?}"), || async {
            Some(self.run_of(id).await).filter(|run| run.state == state)
        })
        .await
    }

    /// The messages of `kind` in the tree, with where they stand.
    pub async fn sent(&self, kind: MessageKind) -> Vec<svc::MessageRow> {
        let rows = svc::messages_in(&self.db.conn, self.root).await.unwrap();
        rows.into_iter().filter(|row| row.kind == kind).collect()
    }

    pub async fn message_is(&self, id: i32, state: MessageState) -> svc::MessageRow {
        until(&format!("message {id} {state:?}"), || async {
            let row = svc::message(&self.db.conn, id).await.unwrap().expect("a message");
            Some(row).filter(|row| row.state == state)
        })
        .await
    }

    pub async fn is_there(&self, id: i32) -> bool {
        self.collab.is_there(id).await.unwrap()
    }

    /// The root reads whatever comes, and says nothing to it, until nothing is
    /// left.
    pub async fn root_reads_all(&self) {
        until("the end of it all", || async {
            self.stage.end_as(self.root, "end_turn", Some("")).await;
            tokio::time::sleep(Duration::from_millis(10)).await;
            self.collab.is_through(self.root).await.then_some(())
        })
        .await;
    }

    /// Nothing is left to do, once that is so.
    pub async fn through(&self) {
        until("the end of it all", || async {
            self.collab.is_through(self.root).await.then_some(())
        })
        .await;
    }
}

/// A gate nobody passes until it is opened.
pub fn gate() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(0))
}

/// Everybody passes from here on.
pub fn open(gate: &Semaphore) {
    gate.add_permits(1000);
}
