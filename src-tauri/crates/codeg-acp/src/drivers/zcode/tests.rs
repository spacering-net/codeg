//! The driver over a server the test plays ([`scripted`]), in every order of
//! answers and rows that a real one may have. Time is paused, so waiting for a row
//! that never comes takes none.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use codeg_history::acp::types::PromptInputBlock;
use codeg_history::parsers::zcode::recorded::testing::{at_zcode, recorded};
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, CredentialBinding, FailureClass, InitialOption,
    InitialOptionOutcome, Item, ItemBody, SessionPatch, StopReason, TurnId, UserBlock,
};
use serde_json::{json, Map, Value};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout, Instant};

use super::account::limit_env;
use super::account::tests::binding;
use super::client::NO_SESSION;
use super::open::GOAL_ROWS;
use super::pool::{ExitReport, StartError};
use super::scripted::{ScriptedPool, ScriptedServer};
use super::session::lock;
use super::transport::HELD_QUEUE;
use super::types::{topic_of, Lifecycle, LifecycleState, RowId};
use super::*;
use crate::acp::provider_binding::OnlyProvider;
use crate::driver::fake::{FakeHost, FakeTurnCall};
use crate::driver::shell::SessionTarget;
use crate::driver::{create_driver, McpServer, OneShot, TrustDecision, TurnRef};
use crate::drivers::CODEG_MCP_SERVER;
use crate::models::model_provider::ProviderProtocol;

const FENCE: Fence = Fence(3);
/// Longer than anything the driver waits for.
const PATIENCE: Duration = Duration::from_secs(60);

pub(super) fn launch() -> ResolvedLaunch {
    ResolvedLaunch {
        instance: AgentInstanceId::default_for(AgentType::ZCode),
        program: PathBuf::from("zcode.cjs"),
        args: Vec::new(),
        env_set: BTreeMap::new(),
        env_remove: Vec::new(),
        home: BTreeMap::new(),
        credential_binding: CredentialBinding::new("zcode:fixture"),
        provider_binding: None,
    }
}

pub(super) fn opening() -> OpenSession {
    OpenSession {
        cwd: PathBuf::from("/project"),
        segment: "s0".to_owned(),
        mcp_servers: Vec::new(),
        initial_options: Vec::new(),
        instructions: None,
        trust: TrustDecision::NotAsked,
        one_shot: None,
        suggest_prompts: false,
    }
}

pub(super) fn codeg_mcp() -> McpServer {
    McpServer::Stdio {
        name: CODEG_MCP_SERVER.to_owned(),
        command: PathBuf::from("codeg-mcp"),
        args: Vec::new(),
        env: BTreeMap::new(),
    }
}

fn option(id: &str, value: &str) -> InitialOption {
    InitialOption {
        id: id.to_owned(),
        value: OptionValue::String(value.to_owned()),
    }
}

fn turn(turn_id: &str) -> TurnRef {
    TurnRef {
        turn_id: TurnId::new(turn_id),
        attempt: 1,
    }
}

fn dispatch(op_id: &str, turn_id: &str, text: &str) -> Dispatch {
    Dispatch {
        op_id: op_id.to_owned(),
        turn: turn(turn_id),
        input: vec![PromptInputBlock::Text {
            text: text.to_owned(),
        }],
    }
}

/// The same, with a picture.
fn with_picture(op_id: &str, turn_id: &str, text: &str) -> Dispatch {
    let mut dispatch = dispatch(op_id, turn_id, text);
    dispatch.input.push(PromptInputBlock::Image {
        data: "aGk=".to_owned(),
        mime_type: "image/png".to_owned(),
        uri: None,
    });
    dispatch
}

fn unclear() -> ApiError {
    ApiError::Unclear("timed out".to_owned())
}

fn refused(reason: &str) -> ApiError {
    ApiError::Refused {
        reason: reason.to_owned(),
        message: format!("ZCode refused it for {reason}"),
    }
}

// -- what ZCode has

/// The header of the turn `turn`, which began for `origin`, with the command
/// `command`.
fn header(id: RowId, turn: &str, origin: &str, command: Option<&str>, state: &str) -> Value {
    let ended = (state != "running").then_some(2_000);
    json!({
        "rowId": id, "turnId": turn, "entityId": turn, "kind": "turnHeader", "createdAt": 1_000,
        "origin": origin, "sourceCommandId": command, "state": state, "startedAt": 1_000,
        "endedAt": ended, "outputTokens": 5,
    })
}

/// The message `msg_<id>`.
fn said(id: RowId, turn: &str, text: &str, command: Option<&str>) -> Value {
    json!({
        "rowId": id, "turnId": turn, "entityId": format!("msg_{id}"), "kind": "userInput",
        "createdAt": 1_000, "origin": "realUser", "text": text, "sourceCommandId": command,
    })
}

/// An answer, at which a fork can be made.
fn answered(id: RowId, turn: &str, text: &str) -> Value {
    let message = format!("msg_{id}");
    json!({
        "rowId": id, "turnId": turn, "entityId": message, "assistantResponseId": message,
        "kind": "assistantText", "createdAt": 1_500, "text": text, "state": "complete",
        "actions": { "canFork": true },
    })
}

/// The turn `turn`, which is over, from the row `id` on.
fn exchange(id: RowId, turn: &str) -> Vec<Value> {
    vec![
        header(id, turn, "userInput", None, "completedSuccess"),
        said(id + 1, turn, "question", None),
        answered(id + 2, turn, "answer"),
    ]
}

fn two_turns() -> Vec<Value> {
    [exchange(1, "z1"), exchange(4, "z2")].concat()
}

fn works() -> Value {
    json!({ "control": { "activeWorks": [{ "kind": "primaryTurn" }] } })
}

fn at_rest() -> Value {
    json!({ "control": { "activeWorks": [] } })
}

/// At rest, after a turn that failed with `code`, for which it says `message`.
fn failed_with(code: &str, message: &str) -> Value {
    let error = json!({
        "code": code, "message": message, "at": 1_500,
        "attribution": {
            "reason": "rate_limited", "statusCode": 429, "providerErrorCode": "1308",
            "providerId": "custom:codeg", "modelId": "fake-1",
        },
    });
    json!({ "control": { "activeWorks": [], "lastError": error } })
}

/// The messages sent as `commands` wait, and turns begin with them when it
/// `drains`.
fn queued(commands: &[&str], drains: bool) -> Value {
    let item = |command: &&str| {
        json!({
            "queueItemId": format!("queue_{command}"), "sourceCommandId": command,
            "text": "hello", "delivery": { "admitted": "queue" },
        })
    };
    let items: Vec<Value> = commands.iter().map(item).collect();
    json!({ "queue": { "items": items, "autoDrain": drains } })
}

/// The messages that ZCode has taken, and that have no turn yet.
fn accepted(commands: &[&str]) -> Value {
    let one = |id: &&str| json!({ "commandId": id, "type": "sendText", "state": "accepted" });
    json!({ "pendingCommands": commands.iter().map(one).collect::<Vec<Value>>() })
}

fn goal(status: &str) -> Value {
    json!({ "goal": { "objective": "ship it", "status": status } })
}

fn runs_on(model: &str, mode: &str) -> Value {
    json!({ "config": { "provider": "custom:codeg", "model": model, "mode": mode } })
}

/// All of `one` and of `other`, whose own goes first.
fn both(one: Value, other: Value) -> Value {
    let (Value::Object(mut one), Value::Object(other)) = (one, other) else {
        panic!("a state has keys");
    };
    one.extend(other);
    Value::Object(one)
}

/// A conversation as ZCode has it.
#[derive(Default)]
struct Side {
    /// How many frames there were.
    seq: u64,
    rows: BTreeMap<RowId, Value>,
    /// The last row there ever was.
    last: RowId,
    /// The other keys of a snapshot.
    state: Map<String, Value>,
    /// There are rows before those it says it has.
    has_older: bool,
    /// Whoever follows it is told nothing by that.
    is_mute: bool,
}

impl Side {
    fn frame(&self, session: &str, from: u64, payload: Value) -> Inbound {
        let topic = topic_of(session);
        let frame = json!({
            "topic": topic, "fromSeq": from, "toSeq": self.seq, "payload": payload,
        });
        Inbound::Frame(serde_json::from_value(frame).unwrap())
    }

    fn snapshot(&self, session: &str) -> Inbound {
        let first = match self.has_older {
            true => Some(1),
            false => self.rows.keys().next().copied(),
        };
        let window: Vec<&Value> = self.rows.values().collect();
        let mut snapshot = Value::Object(self.state.clone());
        snapshot["sessionId"] = json!(session);
        snapshot["logEpoch"] = json!("epoch");
        snapshot["seq"] = json!(self.seq);
        snapshot["rows"] =
            json!({ "window": window, "totalCount": window.len(), "firstRowId": first });
        self.frame(session, 0, json!({ "kind": "snapshot", "snapshot": snapshot }))
    }

    /// `deltas` happened, and `patch` in the state: the frame that says so.
    fn deltas(&mut self, session: &str, mut deltas: Vec<Value>, patch: Value) -> Inbound {
        deltas.push(json!({ "op": "state.updated", "patch": patch }));
        if let Value::Object(patch) = patch {
            self.state.extend(patch);
        }
        self.seq += 1;
        self.frame(session, self.seq - 1, json!({ "kind": "deltas", "deltas": deltas }))
    }
}

/// A server, and what it has.
struct Zcode {
    pool: Arc<ScriptedPool>,
    server: Arc<ScriptedServer>,
    sides: Mutex<BTreeMap<String, Side>>,
}

impl Zcode {
    /// One that says what is in a conversation whenever that is followed.
    fn new() -> Arc<Self> {
        let pool = Arc::new(ScriptedPool::new());
        let zcode = Arc::new(Self {
            server: pool.server(),
            pool,
            sides: Mutex::default(),
        });
        let telling = Arc::clone(&zcode);
        tokio::spawn(async move {
            let mut nth = 0;
            loop {
                nth += 1;
                let call = telling.server.called("follow", nth).await;
                let session = call["session"].as_str().unwrap();
                let sides = lock(&telling.sides);
                // For the position it is at itself it says nothing.
                let is_told = |side: &&Side| !side.is_mute && call["since"]["seq"] != side.seq;
                if let Some(side) = sides.get(session).filter(is_told) {
                    telling.server.say(side.snapshot(session));
                }
            }
        });
        zcode
    }

    /// There is the conversation `session` with `rows`, at rest.
    fn has(&self, session: &str, rows: Vec<Value>) {
        let mut side = Side::default();
        side.deltas(session, Vec::new(), both(runs_on("fake-1", "build"), at_rest()));
        for row in rows {
            let id = row["rowId"].as_u64().unwrap();
            side.last = side.last.max(id);
            side.rows.insert(id, row);
        }
        lock(&self.sides).insert(session.to_owned(), side);
    }

    /// Look at `session`, or change what is said of it.
    fn side<T>(&self, session: &str, look: impl FnOnce(&mut Side) -> T) -> T {
        look(lock(&self.sides).get_mut(session).unwrap())
    }

    /// `rows` are new in `session`, or changed, and `patch` in its state: the frame
    /// that says so.
    fn changed(&self, session: &str, rows: Vec<Value>, patch: Value) -> Inbound {
        self.side(session, |side| {
            let mut deltas = Vec::new();
            for row in rows {
                let id = row["rowId"].as_u64().unwrap();
                side.last = side.last.max(id);
                let is_new = side.rows.insert(id, row.clone()).is_none();
                let op = if is_new { "row.appended" } else { "row.upserted" };
                deltas.push(json!({ "op": op, "row": row }));
            }
            side.deltas(session, deltas, patch)
        })
    }

    /// The same, and whoever follows it is told.
    fn changes(&self, session: &str, rows: Vec<Value>, patch: Value) {
        self.server.say(self.changed(session, rows, patch));
    }

    /// The rows of `session` from `from` on are gone.
    fn removes(&self, session: &str, from: RowId) {
        let frame = self.side(session, |side| {
            side.rows.retain(|id, _| *id < from);
            let removed = json!({ "op": "row.removed", "fromRowId": from });
            side.deltas(session, vec![removed], at_rest())
        });
        self.server.say(frame);
    }

    /// The rows of the turn `turn` of `session` as it ends in the state `state`.
    fn over(&self, session: &str, turn: &str, state: &str) -> Vec<Value> {
        self.side(session, |side| {
            let is_its = |row: &&Value| row["turnId"] == turn && row["kind"] == "turnHeader";
            let mut header = side.rows.values().find(is_its).unwrap().clone();
            header["state"] = json!(state);
            header["endedAt"] = json!(2_000);
            vec![header, answered(side.last + 1, turn, "answer")]
        })
    }
}

/// A driver, and the server it runs on.
struct Play {
    zcode: Arc<Zcode>,
    host: Arc<FakeHost>,
    driver: Arc<dyn AgentDriver>,
    /// The session it is for.
    session: &'static str,
}

impl Play {
    /// One for `session`, on a server that others may be on.
    async fn on(zcode: &Arc<Zcode>, launch: ResolvedLaunch, session: &'static str) -> Self {
        Self::of(ZCodeFactory::new(zcode.pool.clone()), zcode, launch, session).await
    }

    async fn of(
        factory: ZCodeFactory,
        zcode: &Arc<Zcode>,
        launch: ResolvedLaunch,
        session: &'static str,
    ) -> Self {
        let host = FakeHost::new(FENCE);
        let driver = create_driver(&factory, FENCE, launch, host.context()).await.unwrap();
        Self {
            zcode: Arc::clone(zcode),
            host,
            driver,
            session,
        }
    }

    async fn new(session: &'static str) -> Self {
        Self::on(&Zcode::new(), launch(), session).await
    }

    /// One with a new session open.
    async fn opened() -> Self {
        let play = Self::new("sess_new").await;
        play.zcode.has("sess_new", Vec::new());
        play.open(opening()).await.unwrap();
        play
    }

    /// One with a session open that had `rows` before.
    async fn resumed(rows: Vec<Value>) -> Self {
        let play = Self::new("sess_a").await;
        play.zcode.has("sess_a", rows);
        play.resume(opening()).await.unwrap();
        play
    }

    async fn open(&self, open: OpenSession) -> Result<SessionOpened, DriverError> {
        self.driver.new_session(FENCE, open).await
    }

    async fn resume(&self, open: OpenSession) -> Result<SessionOpened, DriverError> {
        let resume = ResumeSession {
            session_id: self.session.to_owned(),
            store: None,
            open,
        };
        self.driver.resume_session(FENCE, resume).await
    }

    // -- what ZCode was asked

    fn server(&self) -> &Arc<ScriptedServer> {
        &self.zcode.server
    }

    fn calls(&self, name: &str) -> Vec<Value> {
        self.server().calls_of(name)
    }

    /// The `nth` call of `name`, once it was made.
    async fn called(&self, name: &str, nth: usize) -> Value {
        let call = timeout(PATIENCE, self.server().called(name, nth)).await;
        call.unwrap_or_else(|_| panic!("no {nth}. {name} in {:?}", self.server().names()))
    }

    /// The id of the `nth` command `name`, once it was sent.
    async fn id_of(&self, name: &str, nth: usize) -> String {
        self.called(name, nth).await["id"].as_str().unwrap().to_owned()
    }

    // -- what ZCode does

    /// The state has `patch`.
    fn state(&self, patch: Value) {
        self.zcode.changes(self.session, Vec::new(), patch);
    }

    /// The turn `turn` begins with the message sent as `command`, the last that
    /// waited.
    fn begins(&self, turn: &str, command: &str) {
        let id = self.next_row();
        let rows = vec![
            header(id, turn, "userInput", Some(command), "running"),
            said(id + 1, turn, "hello", Some(command)),
        ];
        self.zcode.changes(self.session, rows, both(works(), queued(&[], true)));
    }

    /// The agent begins the turn `turn` by itself, for `origin`.
    fn begins_itself(&self, turn: &str, origin: &str) {
        let header = header(self.next_row(), turn, origin, None, "running");
        self.zcode.changes(self.session, vec![header], works());
    }

    /// The message sent as `command` joins the turn `turn`.
    fn joins(&self, turn: &str, command: &str) {
        let mut row = said(self.next_row(), turn, "hello", Some(command));
        row["guided"] = json!(true);
        self.zcode.changes(self.session, vec![row], queued(&[], true));
    }

    /// The turn `turn` ends as `state`, with `patch` in the conversation's.
    fn ends_as(&self, turn: &str, state: &str, patch: Value) {
        let rows = self.zcode.over(self.session, turn, state);
        self.zcode.changes(self.session, rows, both(at_rest(), patch));
    }

    fn succeeds(&self, turn: &str) {
        self.ends_as(turn, "completedSuccess", json!({}));
    }

    fn is_cut_off(&self, turn: &str) {
        self.ends_as(turn, "completedInterrupted", json!({}));
    }

    fn next_row(&self) -> RowId {
        self.zcode.side(self.session, |side| side.last) + 1
    }

    // -- what the driver is asked

    fn send(&self, dispatch: Dispatch) -> JoinHandle<DispatchOutcome> {
        let driver = Arc::clone(&self.driver);
        tokio::spawn(async move { driver.prompt(FENCE, dispatch).await })
    }

    /// Send `text`: its outcome, and the id it goes out under.
    async fn sent(
        &self,
        op_id: &str,
        turn_id: &str,
        text: &str,
    ) -> (JoinHandle<DispatchOutcome>, String) {
        let before = self.calls("sendText").len();
        let sending = self.send(dispatch(op_id, turn_id, text));
        let id = self.id_of("sendText", before + 1).await;
        (sending, id)
    }

    /// Send a message, which the turn `turn` begins with, and leave that running.
    async fn run(&self, op_id: &str, turn_id: &str, turn: &str) {
        let (sending, id) = self.sent(op_id, turn_id, "hello").await;
        self.begins(turn, &id);
        assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
    }

    async fn steer(&self, op_id: &str, text: &str) -> Result<SteerOutcome, DriverError> {
        let steering = self.driver.steering().unwrap();
        steering.steer(FENCE, dispatch(op_id, "t1", text)).await
    }

    async fn cancel(&self) {
        self.driver.cancel(FENCE).await.unwrap();
    }

    fn set(&self, id: &'static str, value: &str) -> JoinHandle<SetterOutcome> {
        let (driver, value) = (Arc::clone(&self.driver), OptionValue::String(value.to_owned()));
        tokio::spawn(async move { driver.set_option(FENCE, id, value).await.unwrap() })
    }

    async fn fork(&self, at: Option<&str>) -> Result<Forked, DriverError> {
        let at = at.map(|message| self.item(message));
        self.driver.forking().unwrap().fork(FENCE, at).await
    }

    fn rewind(&self, message: &str, files: bool) -> JoinHandle<Result<(), DriverError>> {
        let (driver, before) = (Arc::clone(&self.driver), self.item(message));
        tokio::spawn(async move {
            let rewinding = driver.rewinding().unwrap();
            rewinding.rewind(FENCE, before, files).await
        })
    }

    async fn goal(&self, action: GoalAction) {
        self.driver.goals().unwrap().goal(FENCE, action).await.unwrap();
    }

    async fn close(&self) {
        self.driver.close(FENCE).await.unwrap();
    }

    // -- what the host was told

    /// Let the driver take in what was said.
    async fn read(&self) {
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
    }

    /// Why the connection is over.
    async fn exited(&self) -> Failure {
        let why = timeout(PATIENCE, self.driver.exited(FENCE)).await.unwrap();
        assert_eq!(why.native_code.as_deref(), Some(Failure::PROCESS_EXITED));
        why
    }

    /// The turns that ended, in order.
    fn ends(&self) -> Vec<(String, StopReason)> {
        let ends = self.host.log().turns.into_iter().filter_map(|call| match call {
            FakeTurnCall::TurnEnded(end) => {
                Some((end.turn.turn_id.as_str().to_owned(), end.stop_reason))
            }
            _ => None,
        });
        ends.collect()
    }

    /// The latest failure a turn ended with.
    fn failure(&self) -> Option<Failure> {
        self.host.log().turns.into_iter().rev().find_map(|call| match call {
            FakeTurnCall::TurnEnded(end) => end.failure,
            _ => None,
        })
    }

    /// The messages that were told to be accepted by now.
    fn accepted(&self) -> Vec<String> {
        let updates = self.host.log().turns.into_iter().filter_map(|call| match call {
            FakeTurnCall::DispatchUpdate(update) => {
                assert_eq!(update.outcome, DispatchOutcome::Accepted);
                Some(update.op_id)
            }
            _ => None,
        });
        updates.collect()
    }

    /// The steers that the agent has.
    fn consumed(&self) -> Vec<String> {
        let steers = self.host.log().turns.into_iter().filter_map(|call| match call {
            FakeTurnCall::SteerConsumed(op_id) => Some(op_id),
            _ => None,
        });
        steers.collect()
    }

    /// The last thing told of the session that `told` reads.
    fn last<T>(&self, told: impl Fn(SessionPatch) -> Option<T>) -> Option<T> {
        self.host.log().events.into_iter().rev().find_map(|event| match event {
            AgentEvent::SessionPatch { patch } => told(*patch),
            _ => None,
        })
    }

    /// The items that were shown, each time.
    fn items(&self) -> Vec<Item> {
        let items = self.host.log().events.into_iter().filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } => Some(item),
            _ => None,
        });
        items.collect()
    }

    /// The user's message `message`, as it was shown last: whose it is, and what it
    /// says.
    fn message(&self, message: &str) -> (Option<String>, Vec<UserBlock>) {
        let id = self.item(message);
        let item = self.items().into_iter().rfind(|item| item.id == id);
        match item.map(|item| item.body) {
            Some(ItemBody::UserMessage { op_id, content, .. }) => (op_id, content),
            other => panic!("{message} is {other:?}"),
        }
    }

    /// What the agent said, or Codeg in its place.
    fn answers(&self) -> Vec<String> {
        let texts = self.items().into_iter().filter_map(|item| match item.body {
            ItemBody::AssistantText { text } => Some(text),
            _ => None,
        });
        texts.collect()
    }

    /// The items the conversation was cut at.
    fn cuts(&self) -> Vec<ItemId> {
        let cuts = self.host.log().events.into_iter().filter_map(|event| match event {
            AgentEvent::ThreadTruncate { item_id } => Some(item_id),
            _ => None,
        });
        cuts.collect()
    }

    fn item(&self, message: &str) -> ItemId {
        ItemId::new(format!("s0:zcode:{}:{message}", self.session))
    }
}

fn ended(turn_id: &str, stop_reason: StopReason) -> (String, StopReason) {
    (turn_id.to_owned(), stop_reason)
}

fn failure(error: DriverError) -> Failure {
    match error {
        DriverError::Failed(failure) => *failure,
        error => panic!("another error: {error}"),
    }
}

fn rejected(outcome: DispatchOutcome) -> Failure {
    match outcome {
        DispatchOutcome::Rejected { failure } => failure,
        outcome => panic!("it was sent: {outcome:?}"),
    }
}

// -- opening

#[tokio::test]
async fn a_driver_can_be_made_for_all_the_catalog_promises() {
    let play = Play::new("sess_new").await;
    let made = play.driver.initialize(FENCE).await.unwrap();
    assert_eq!(made.capabilities, declared_caps());
    let stale = play.driver.close(Fence(2)).await;
    assert!(matches!(stale, Err(DriverError::StaleFence { .. })));
    play.close().await;
    let late = play.open(opening()).await;
    assert!(matches!(late, Err(DriverError::Closed)));
}

#[tokio::test(start_paused = true)]
async fn a_new_session_opens_on_what_the_user_chose() {
    let play = Play::new("sess_new").await;
    play.zcode.has("sess_new", Vec::new());
    play.zcode.side("sess_new", |side| {
        side.deltas("sess_new", Vec::new(), runs_on("fake-1", "yolo"))
    });
    let open = OpenSession {
        mcp_servers: vec![codeg_mcp()],
        initial_options: vec![
            option("model", "custom:codeg\\fake-1"),
            option("mode", "yolo"),
            option("effort", "high"),
        ],
        ..opening()
    };
    let opened = play.open(open).await.unwrap();
    assert_eq!(opened.session_id, "sess_new");
    assert_eq!(play.server().names(), ["createSession", "read_session", "follow"]);
    let created = &play.calls("createSession")[0]["payload"];
    let model = json!({ "providerId": "custom:codeg", "modelId": "fake-1" });
    assert_eq!(created["config"], json!({ "modelSelection": model, "mode": "yolo" }));
    assert_eq!(created["mcpServers"][0]["name"], CODEG_MCP_SERVER);
    assert_eq!(created["mcpServers"][0]["timeoutMs"], 86_400_000);

    let ids: Vec<&str> = opened.options.iter().map(|option| option.id.as_str()).collect();
    assert_eq!(ids, ["model", "mode"]);
    let outcomes = opened.initial_options.iter().map(|option| option.outcome);
    let (confirmed, not) = (InitialOptionOutcome::Confirmed, InitialOptionOutcome::NotExecuted);
    assert_eq!(outcomes.collect::<Vec<_>>(), [confirmed, confirmed, not]);
    let menu = play.last(|patch| patch.commands).unwrap();
    let names: Vec<&str> = menu.iter().map(|command| command.name.as_str()).collect();
    assert_eq!(names, ["compact", "goal", "init"]);

    let twice = play.open(opening()).await;
    assert_eq!(failure(twice.unwrap_err()).class, FailureClass::Request);
}

#[tokio::test(start_paused = true)]
async fn a_session_from_before_opens_with_these_servers_and_shows_nothing_again() {
    let play = Play::new("sess_a").await;
    play.zcode.has("sess_a", two_turns());
    let gone = OpenSession {
        initial_options: vec![option("model", "custom:codeg\\gone")],
        mcp_servers: vec![codeg_mcp()],
        ..opening()
    };
    let opened = play.resume(gone).await.unwrap();
    assert_eq!(play.server().names(), ["close_session", "resume_session", "follow"]);
    let resumed = &play.calls("resume_session")[0];
    assert_eq!(resumed["mcp_servers"][0]["name"], CODEG_MCP_SERVER);
    assert_eq!(resumed["mcp_servers"][0]["timeoutMs"], 86_400_000);
    // It goes on with the model it has.
    assert_eq!(opened.initial_options[0].outcome, InitialOptionOutcome::NotExecuted);
    assert!(play.items().is_empty());
    assert!(play.host.log().turns.is_empty());
}

/// From before Codeg ran ZCode itself: what it recorded then, ZCode may not have.
#[tokio::test(start_paused = true)]
async fn a_conversation_only_codeg_has_opens_and_goes_on_in_a_new_session() {
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    for id in ["bridge-1", "sess_a"] {
        recorded(&records, id, "hello", None);
    }
    at_zcode(&dir.path().join(".zcode"), "sess_a", "hello");
    let mut launch = launch();
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    launch.env_set.insert(home.to_owned(), dir.path().display().to_string());
    let on = async |zcode: &Arc<Zcode>, session| {
        let factory = ZCodeFactory {
            records: Some(records.clone()),
            ..ZCodeFactory::new(zcode.pool.clone())
        };
        Play::of(factory, zcode, launch.clone(), session).await
    };

    let zcode = Zcode::new();
    zcode.has("sess_new", Vec::new());
    let play = on(&zcode, "bridge-1").await;
    let opened = play.resume(opening()).await.unwrap();
    assert_eq!(opened.session_id, "bridge-1");
    assert!(!opened.options.is_empty());
    let why = rejected(play.send(dispatch("a", "t1", "go on")).await.unwrap());
    assert!(why.history_incompatible, "{why}");
    failure(play.rewind("msg_1", true).await.unwrap().unwrap_err());
    failure(play.fork(None).await.unwrap_err());
    // ZCode was told nothing, and asked for nothing it doesn't have.
    assert_eq!(play.server().names(), ["createSession", "read_session", "follow"]);

    let zcode = Zcode::new();
    zcode.has("sess_a", two_turns());
    let play = on(&zcode, "sess_a").await;
    play.resume(opening()).await.unwrap();
    assert_eq!(play.calls("resume_session").len(), 1);
    play.run("a", "t1", "z3").await;
}

#[tokio::test(start_paused = true)]
async fn a_session_whose_model_is_gone_gets_the_first_there_is() {
    let play = Play::new("sess_a").await;
    play.zcode.has("sess_a", two_turns());
    play.zcode.changed("sess_a", Vec::new(), runs_on("gone", "build"));
    let switches = async {
        let switch = play.called("switchModelConfig", 1).await;
        assert_eq!(switch["payload"]["model"], "fake-1");
        play.state(runs_on("fake-1", "build"));
    };
    let (opened, ()) = tokio::join!(play.resume(opening()), switches);
    opened.unwrap();
    assert_eq!(play.calls("switchModelConfig").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_source_of_codegs_never_runs_on_another_provider() {
    let gateway = binding(ProviderProtocol::OpenaiChat, "https://gw.example/v1");
    let mut limited = launch();
    limit_env(&mut limited.env_set, OnlyProvider::Model(&gateway), None);
    let play = Play::on(&Zcode::new(), limited, "sess_a").await;
    play.zcode.has("sess_a", two_turns());
    let model = json!({ "providerId": "custom:codeg-0123456789", "modelId": "m1" });
    let offers = json!({ "available": [{ "ref": model, "label": "M1" }], "current": model });
    let info = json!({ "settings": { "model": offers } });
    for _ in 0..2 {
        play.server().answer("resume_session", info.clone());
    }

    // It is asked to, and nothing comes of it.
    let _other = play.server().lease();
    let error = failure(play.resume(opening()).await.unwrap_err());
    assert!(error.message.contains("My gateway"), "{error}");
    let switch = &play.calls("switchModelConfig")[0]["payload"];
    assert_eq!(switch["provider"], "custom:codeg-0123456789");
    assert_eq!(play.server().names().last(), Some(&"close_session"));
    assert_eq!(play.server().leases(), 1, "it let go of its own");

    let switches = async {
        play.called("switchModelConfig", 2).await;
        let provider = "custom:codeg-0123456789";
        let config = json!({ "provider": provider, "model": "m1", "mode": "build" });
        play.state(json!({ "config": config }));
    };
    let (opened, ()) = tokio::join!(play.resume(opening()), switches);
    opened.unwrap();
}

#[tokio::test(start_paused = true)]
async fn an_opening_that_fails_lets_go_of_the_server_and_can_be_tried_again() {
    let play = Play::new("sess_a").await;
    let _other = play.server().lease();
    for (refusal, is_retryable) in [
        (StartError::TimedOut, true),
        (StartError::TooOld { version: "0.17.0".to_owned() }, false),
    ] {
        play.zcode.pool.refuse(refusal);
        let error = failure(play.resume(opening()).await.unwrap_err());
        assert_eq!((error.class, error.retryable), (FailureClass::Transport, is_retryable));
    }

    // It may still be at work there.
    play.server().fail("close_session", unclear());
    play.resume(opening()).await.unwrap_err();
    assert!(play.calls("resume_session").is_empty());
    assert_eq!(play.server().leases(), 1);

    play.server().fail("resume_session", refused(NO_SESSION));
    let error = failure(play.resume(opening()).await.unwrap_err());
    assert_eq!(error.native_code.as_deref(), Some(SessionTarget::NOT_FOUND));
    assert_eq!(play.server().leases(), 1);

    // It says nothing of what is in there.
    let error = failure(play.resume(opening()).await.unwrap_err());
    assert_eq!(error.class, FailureClass::Transport);
    assert_eq!(play.server().names().last(), Some(&"close_session"));
    assert_eq!(play.server().leases(), 1);

    play.zcode.has("sess_a", Vec::new());
    play.resume(opening()).await.unwrap();
    play.run("a", "t1", "z1").await;
}

#[tokio::test(start_paused = true)]
async fn a_turn_that_runs_as_the_session_opens_is_one_of_the_agents() {
    let play = Play::new("sess_a").await;
    play.zcode.has("sess_a", two_turns());
    let rows = vec![header(7, "z3", "backgroundResult", None, "running")];
    play.zcode.changed("sess_a", rows, works());
    play.resume(opening()).await.unwrap();
    let agents = FakeTurnCall::AgentTurnStarted(turn("agent-turn-1"));
    assert_eq!(play.host.log().turns, [agents]);
    play.succeeds("z3");
    play.read().await;
    assert_eq!(play.ends(), [ended("agent-turn-1", StopReason::EndTurn)]);
}

#[tokio::test(start_paused = true)]
async fn a_session_is_open_in_one_conversation_at_a_time() {
    let zcode = Zcode::new();
    zcode.has("sess_a", two_turns());
    let one = Play::on(&zcode, launch(), "sess_a").await;
    let other = Play::on(&zcode, launch(), "sess_a").await;
    one.resume(opening()).await.unwrap();
    let error = failure(other.resume(opening()).await.unwrap_err());
    assert_eq!(error.class, FailureClass::Request);
    assert!(error.message.contains("already open"), "{error}");
    assert_eq!(one.calls("resume_session").len(), 1);
    assert_eq!(one.server().followed(), ["sess_a"]);
    one.run("a", "t1", "z3").await;
    one.succeeds("z3");

    let _third = one.server().lease();
    one.close().await;
    other.resume(opening()).await.unwrap();

    // One that was made there, too.
    let one = Play::opened().await;
    let other = Play::on(&one.zcode, launch(), "sess_new").await;
    failure(other.resume(opening()).await.unwrap_err());
    one.run("a", "t1", "z1").await;
}

#[tokio::test(start_paused = true)]
async fn a_goal_nobody_works_on_any_more_is_paused_as_the_session_opens() {
    let play = Play::new("sess_a").await;
    play.zcode.has("sess_a", two_turns());
    play.zcode.changed("sess_a", Vec::new(), goal("active"));
    let pauses = async {
        play.called("pauseGoal", 1).await;
        play.state(goal("paused"));
    };
    let (opened, ()) = tokio::join!(play.resume(opening()), pauses);
    opened.unwrap();
    assert_eq!(play.host.log().goal_runs.last(), Some(&false));
    assert_eq!(play.calls("pauseGoal").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_goal_that_was_set_long_before_the_session_opens_has_its_cards() {
    let opened = |pages: Vec<(Vec<Value>, bool)>| async move {
        let play = Play::new("sess_a").await;
        play.zcode.has("sess_a", exchange(9_000, "z9"));
        play.zcode.changed("sess_a", Vec::new(), goal("paused"));
        play.zcode.side("sess_a", |side| side.has_older = true);
        for (rows, has_more) in pages {
            let page = json!({
                "rows": rows, "atSeq": 1, "atLogEpoch": "epoch", "hasMore": has_more,
            });
            play.server().answer("rows_page", page);
        }
        play.resume(opening()).await.unwrap();
        play
    };
    let mut sets = said(2, "z1", "/goal ship it", None);
    sets["inputKind"] = json!("sendGoalCommand");
    let set = vec![header(1, "z1", "userInput", None, "completedSuccess"), sets];
    let play = opened(vec![(exchange(8_000, "z8"), true), (set, false)]).await;
    assert_eq!(play.calls("rows_page").len(), 2);
    assert!(play.items().is_empty(), "history has those");
    play.begins_itself("z10", "goalContinuation");
    play.ends_as("z10", "completedSuccess", goal("verified"));
    play.read().await;
    let card = play.item("goal:z10:end");
    assert!(play.items().iter().any(|item| item.id == card));

    // It isn't looked for without end.
    let many = (100..).take(GOAL_ROWS).map(|id| said(id, "z8", "hello", None));
    let play = opened(vec![(many.collect(), true)]).await;
    assert_eq!(play.calls("rows_page").len(), 1);
}

// -- messages

#[tokio::test(start_paused = true)]
async fn a_message_is_accepted_once_a_row_has_it_answered_or_not() {
    for is_answered in [true, false] {
        let play = Play::opened().await;
        let _held = (!is_answered).then(|| play.server().hold("sendText"));
        let (sending, id) = play.sent("a", "t1", "hello").await;
        play.begins("z1", &id);
        assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
        play.succeeds("z1");
        play.read().await;
        assert!(play.accepted().is_empty(), "the call has said it");
        assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);
        assert_eq!(play.message("msg_2").0.as_deref(), Some("a"));
        assert_eq!(play.answers(), ["answer"]);
        let sent = &play.calls("sendText")[0]["payload"];
        assert_eq!(*sent, json!({ "text": "hello", "requestedDelivery": "queue" }));
    }
}

#[tokio::test(start_paused = true)]
async fn a_message_that_waits_is_accepted_when_the_agent_has_it() {
    let play = Play::opened().await;
    play.begins_itself("z0", "backgroundResult");
    play.read().await;
    let (sending, id) = play.sent("a", "t1", "hello").await;
    play.state(queued(&[&id], true));
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);
    play.succeeds("z0");
    play.read().await;
    let agents = ended("agent-turn-1", StopReason::EndTurn);
    assert_eq!(play.ends(), std::slice::from_ref(&agents));
    assert!(play.accepted().is_empty());

    play.begins("z1", &id);
    play.succeeds("z1");
    play.read().await;
    assert_eq!(play.accepted(), ["a"]);
    assert_eq!(play.ends(), [agents, ended("t1", StopReason::EndTurn)]);
}

#[tokio::test(start_paused = true)]
async fn a_message_nobody_knows_of_is_sent_once_more_and_then_left_alone() {
    let play = Play::opened().await;
    let server = play.server();
    server.fail("sendText", unclear());
    server.fail("sendText", unclear());
    // ZCode never had the first one, and doesn't say about the second.
    server.answer("command_record", json!({}));
    for _ in 0..200 {
        server.fail("command_record", unclear());
    }
    let (sending, id) = play.sent("a", "t1", "hello").await;
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Unknown);
    sleep(PATIENCE).await;
    let sent: Vec<Value> = play.calls("sendText").iter().map(|call| call["id"].clone()).collect();
    assert_eq!(sent, [json!(id), json!(id)]);
    assert!(play.ends().is_empty(), "nobody knows");

    // It was there all along.
    play.begins("z1", &id);
    play.succeeds("z1");
    play.read().await;
    assert!(play.accepted().is_empty(), "only what was admitted is told so");
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);
}

#[tokio::test(start_paused = true)]
async fn a_message_that_got_there_without_an_answer_is_not_sent_again() {
    for is_queued in [true, false] {
        let play = Play::opened().await;
        play.server().fail("sendText", unclear());
        let (sending, id) = play.sent("a", "t1", "hello").await;
        if is_queued {
            play.state(queued(&[&id], true));
        } else {
            let record = json!({ "result": { "status": "accepted" } });
            play.server().answer("command_record", record);
        }
        assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);
        play.begins("z1", &id);
        play.read().await;
        assert_eq!(play.accepted(), ["a"]);
        sleep(PATIENCE).await;
        assert_eq!(play.calls("sendText").len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_message_that_is_lost_ends_its_turn_with_the_reason() {
    let play = Play::opened().await;
    let (sending, _) = play.sent("a", "t1", "hello").await;
    // It is in no queue and no row, and ZCode's record of it says why.
    let why = json!({ "status": "failed", "reasonCode": "modelUnavailable" });
    play.server().answer("command_record", json!({ "result": why }));
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);
    sleep(PATIENCE).await;
    assert_eq!(play.ends(), [ended("t1", StopReason::Error)]);
    assert_eq!(play.failure().unwrap().native_code.as_deref(), Some("modelUnavailable"));
    play.run("b", "t2", "z1").await;
}

#[tokio::test(start_paused = true)]
async fn a_message_only_zcodes_record_tells_of_was_delivered_all_the_same() {
    let done = json!({
        "result": { "status": "accepted" },
        "turn": { "turnId": "z1", "state": "completedSuccess" },
    });
    let play = Play::opened().await;
    let (sending, _) = play.sent("a", "t1", "hello").await;
    play.server().answer("command_record", done.clone());
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);
    sleep(PATIENCE).await;
    assert_eq!(play.accepted(), ["a"]);
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);

    // One that joined a turn has none of its own.
    play.run("b", "t2", "z2").await;
    play.steer("s", "and this").await.unwrap();
    play.server().answer("command_record", done.clone());
    play.succeeds("z2");
    sleep(PATIENCE).await;
    assert_eq!(play.consumed(), ["s"]);
    assert_eq!(play.ends().len(), 2);

    // Asked for since no answer came, it says so once: ZCode may be gone after it.
    play.server().fail("sendText", unclear());
    play.server().answer("command_record", done);
    let asked = play.calls("command_record").len() + 1;
    let (sending, _) = play.sent("c", "t3", "hello").await;
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
    assert_eq!(play.calls("command_record").len(), asked);
    assert_eq!(play.ends().pop(), Some(ended("t3", StopReason::EndTurn)));
}

#[tokio::test(start_paused = true)]
async fn a_message_waits_for_its_turn_as_long_as_zcode_needs_to_begin_it() {
    for is_stopped in [false, true] {
        let play = Play::opened().await;
        // All that the record says until there is a turn.
        play.server().answer("command_record", json!({ "result": { "status": "accepted" } }));
        let (sending, id) = play.sent("a", "t1", "hello").await;
        play.state(accepted(&[&id]));
        assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);
        sleep(PATIENCE).await;
        assert!(play.ends().is_empty(), "a hook of the user's runs first");
        let ends = match is_stopped {
            true => {
                play.cancel().await;
                sleep(PATIENCE).await;
                StopReason::Cancelled
            }
            false => {
                play.state(accepted(&[]));
                play.begins("z1", &id);
                play.succeeds("z1");
                play.read().await;
                assert_eq!(play.accepted(), ["a"]);
                StopReason::EndTurn
            }
        };
        assert_eq!(play.ends(), [ended("t1", ends)]);
    }
}

#[tokio::test(start_paused = true)]
async fn what_the_record_says_of_a_message_is_old_once_that_waits_again() {
    let play = Play::opened().await;
    let held = play.server().hold("command_record");
    // It would be dropped.
    play.server().answer("command_record", json!({ "result": { "status": "accepted" } }));
    let (sending, id) = play.sent("a", "t1", "hello").await;
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);
    play.called("command_record", 1).await;
    play.state(queued(&[&id], true));
    play.read().await;
    drop(held);
    play.read().await;
    assert!(play.ends().is_empty(), "it waits there");
    play.begins("z1", &id);
    play.succeeds("z1");
    play.read().await;
    assert_eq!(play.accepted(), ["a"]);
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);
}

#[tokio::test(start_paused = true)]
async fn a_refused_message_is_rejected_with_the_reason_and_the_next_one_goes() {
    let play = Play::opened().await;
    play.server().fail("sendText", refused("modelUnavailable"));
    let outcome = play.send(dispatch("a", "t1", "hello")).await.unwrap();
    let why = rejected(outcome);
    assert_eq!(why.class, FailureClass::Request);
    assert_eq!(why.native_code.as_deref(), Some("modelUnavailable"));
    play.run("b", "t2", "z1").await;
    assert!(play.ends().is_empty(), "whoever sent it knows");
}

#[tokio::test(start_paused = true)]
async fn what_somebody_else_left_in_the_queue_stays_there() {
    let play = Play::opened().await;
    let is_kept = |call: &Value| {
        let sent = &call["payload"];
        assert_eq!(sent["heldQueueDisposition"], "keepQueueAndSend");
        assert_eq!(sent["expectedHeldQueueItemIds"], json!(["queue_other"]));
    };
    play.state(queued(&["other"], false));
    play.read().await;
    play.run("a", "t1", "z1").await;
    is_kept(&play.calls("sendText")[0]);
    play.succeeds("z1");
    play.read().await;

    // The next one is on its way as something is left there again.
    play.server().fail("sendText", refused(HELD_QUEUE));
    let (sending, id) = play.sent("b", "t2", "hello").await;
    play.state(queued(&["other"], false));
    let again = play.called("sendText", 3).await;
    is_kept(&again);
    assert_ne!(again["id"], json!(id));
    play.begins("z2", again["id"].as_str().unwrap());
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
}

#[tokio::test(start_paused = true)]
async fn instructions_go_along_with_the_first_message_the_model_reads() {
    let play = Play::new("sess_new").await;
    play.zcode.has("sess_new", Vec::new());
    let instructed = OpenSession {
        instructions: Some("Reply in French.".to_owned()),
        ..opening()
    };
    play.open(instructed).await.unwrap();
    for (turn, text, has_them) in
        [("z1", "/init", false), ("z2", "hello", true), ("z3", "again", false)]
    {
        let (sending, id) = play.sent(turn, turn, text).await;
        play.begins(turn, &id);
        assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
        play.succeeds(turn);
        play.read().await;
        let sent = play.calls("sendText").pop().unwrap();
        let sent = sent["payload"]["text"].as_str().unwrap().to_owned();
        assert!(sent.starts_with(text), "{sent}");
        assert_eq!(sent.contains("Reply in French."), has_them, "{sent}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_picture_is_shown_with_its_message_also_when_that_is_sent_anew() {
    let play = Play::opened().await;
    play.server().fail("sendText", refused(HELD_QUEUE));
    let sending = play.send(with_picture("a", "t1", "look"));
    play.called("sendText", 1).await;
    play.state(queued(&["other"], false));
    let again = play.called("sendText", 2).await;
    assert_eq!(play.calls("upload").len(), 1);
    assert_eq!(again["payload"]["attachments"].as_array().unwrap().len(), 1);
    play.begins("z1", again["id"].as_str().unwrap());
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
    let (op_id, content) = play.message("msg_2");
    assert_eq!(op_id.as_deref(), Some("a"));
    let is_picture = |block: &UserBlock| match block {
        UserBlock::Image { data, .. } => data == "aGk=",
        UserBlock::Text { .. } => false,
    };
    assert!(content.iter().any(is_picture), "{content:?}");
}

#[tokio::test(start_paused = true)]
async fn what_zcodes_own_input_field_does_is_done_for_a_message() {
    let play = Play::opened().await;
    let sending = play.send(dispatch("a", "t1", "/compact"));
    let id = play.id_of("compact", 1).await;
    play.begins("z1", &id);
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
    play.succeeds("z1");
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);

    let outcome = play.send(dispatch("b", "t2", "/goal")).await.unwrap();
    assert_eq!(outcome, DispatchOutcome::Handled);
    assert!(play.answers().pop().unwrap().contains("There is no goal"));
    let outcome = play.send(with_picture("c", "t3", "/goal ship it")).await.unwrap();
    assert!(rejected(outcome).message.contains("without files"));
    for name in ["sendText", "sendGoalCommand", "upload"] {
        assert!(play.calls(name).is_empty(), "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_turn_says_that_the_model_is_asked_again_and_why_it_failed() {
    let play = Play::opened().await;
    play.run("a", "t1", "z1").await;
    let retry = json!({ "attempt": 2, "maxAttempts": 11, "nextRetryAt": 5_000, "reasonCode": "" });
    let works = json!([{ "kind": "primaryTurn" }]);
    play.state(json!({ "control": { "activeWorks": works, "apiRetry": retry } }));
    play.read().await;
    let retry = play.last(|patch| patch.retry).flatten().unwrap();
    assert_eq!((retry.attempt, retry.max_attempts), (Some(2), Some(11)));

    let said = "Limit reached for Authorization: Bearer sk-0123456789abcdef";
    play.ends_as("z1", "failed", failed_with("model_rate_limited", said));
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::Error)]);
    let why = play.failure().unwrap();
    assert_eq!(why.class, FailureClass::UsageLimit);
    assert!(why.message.contains("Limit reached"), "{why}");
    assert_eq!(play.last(|patch| patch.retry), Some(None));
    let log = format!("{:?}", play.host.log());
    assert!(!log.contains("0123456789"), "{log}");
}

#[tokio::test(start_paused = true)]
async fn calls_of_an_older_connection_do_nothing() {
    let play = Play::opened().await;
    let old = Fence(2);
    rejected(play.driver.prompt(old, dispatch("a", "t1", "hello")).await);
    let stopped = play.driver.cancel(old).await;
    assert!(matches!(stopped, Err(DriverError::StaleFence { .. })));
    assert_eq!(play.driver.stop_verdict(old), StopVerdict::Settle);
    assert!(timeout(PATIENCE, play.driver.exited(old)).await.is_err());
    assert_eq!(play.server().names().last(), Some(&"follow"));
}

// -- steers

#[tokio::test(start_paused = true)]
async fn a_steer_joins_the_turn_that_runs() {
    let play = Play::opened().await;
    let outcome = play.steer("s", "too early").await.unwrap();
    assert_eq!(outcome, SteerOutcome::PromptRequired);
    assert!(play.calls("sendText").is_empty());

    play.run("a", "t1", "z1").await;
    // These begin turns of their own.
    for command in ["/compact", "/init", "/goal ship it"] {
        let outcome = play.steer("s", command).await.unwrap();
        assert_eq!(outcome, SteerOutcome::PromptRequired, "{command}");
    }
    assert_eq!(play.steer("s", "and this").await.unwrap(), SteerOutcome::Injected);
    let sent = play.called("sendText", 2).await;
    assert_eq!(sent["payload"]["requestedDelivery"], "guide");
    assert!(play.consumed().is_empty(), "the agent hasn't got it");
    play.joins("z1", sent["id"].as_str().unwrap());
    play.read().await;
    assert_eq!(play.consumed(), ["s"]);
    assert_eq!(play.message("msg_3").0.as_deref(), Some("s"));
    play.succeeds("z1");
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);
}

#[tokio::test(start_paused = true)]
async fn a_steer_that_comes_too_late_has_a_turn_of_the_agents() {
    let play = Play::opened().await;
    play.run("a", "t1", "z1").await;
    play.steer("s", "and this").await.unwrap();
    let id = play.id_of("sendText", 2).await;
    play.state(queued(&[&id], true));
    play.succeeds("z1");
    play.begins("z2", &id);
    play.succeeds("z2");
    play.read().await;
    assert_eq!(play.consumed(), ["s"]);
    let end = |turn: &str| ended(turn, StopReason::EndTurn);
    assert_eq!(play.ends(), [end("t1"), end("agent-turn-1")]);
}

#[tokio::test(start_paused = true)]
async fn a_steer_that_a_failed_turn_leaves_behind_is_taken_out_and_sent_anew() {
    let play = Play::opened().await;
    play.run("a", "t1", "z1").await;
    play.steer("s", "and this").await.unwrap();
    let id = play.id_of("sendText", 2).await;
    let left = both(failed_with("fault", "it broke"), queued(&[&id], false));
    play.ends_as("z1", "failed", left);
    let deleted = play.called("deleteQueueItem", 1).await;
    assert_eq!(deleted["payload"]["queueItemId"], format!("queue_{id}"));
    play.read().await;
    assert_eq!(play.calls("sendText").len(), 2, "it is still there");

    play.state(queued(&[], false));
    let again = play.called("sendText", 3).await;
    assert_eq!(again["payload"]["text"], "and this");
    assert_ne!(again["id"], json!(id));
    play.begins("z2", again["id"].as_str().unwrap());
    play.read().await;
    assert_eq!(play.consumed(), ["s"]);
}

#[tokio::test(start_paused = true)]
async fn a_message_zcode_didnt_take_out_for_codeg_is_never_sent_anew() {
    let play = Play::opened().await;
    play.run("a", "t1", "z1").await;
    play.steer("s", "and this").await.unwrap();
    let id = play.id_of("sendText", 2).await;
    play.server().fail("deleteQueueItem", refused("queueItemNotFound"));
    let left = both(failed_with("fault", "it broke"), queued(&[&id], false));
    play.ends_as("z1", "failed", left);
    play.called("deleteQueueItem", 1).await;
    play.read().await;
    // The agent has it, or somebody else took it out.
    play.server().answer("command_record", json!({ "result": { "status": "accepted" } }));
    play.state(queued(&[], false));
    play.called("command_record", 1).await;
    sleep(PATIENCE).await;
    assert_eq!(play.calls("sendText").len(), 2);
}

// -- stops

#[tokio::test(start_paused = true)]
async fn a_stop_names_what_it_is_for_unless_a_goal_is_to_be_paused_too() {
    let works = json!([{ "kind": "primaryTurn", "foregroundExecutionId": "exec_1" }]);
    let works = json!({ "control": { "activeWorks": works } });
    for (state, expected) in
        [(works.clone(), json!("exec_1")), (both(works, goal("active")), Value::Null)]
    {
        let play = Play::opened().await;
        play.run("a", "t1", "z1").await;
        play.state(state);
        play.read().await;
        play.cancel().await;
        let stop = &play.calls("stop")[0]["payload"];
        assert_eq!(stop["expectedForegroundExecutionId"], expected);
    }
}

#[tokio::test(start_paused = true)]
async fn a_message_that_is_stopped_before_it_is_sent_anew_never_is() {
    let play = Play::opened().await;
    play.server().fail("sendText", refused(HELD_QUEUE));
    let (sending, _) = play.sent("a", "t1", "hello").await;
    play.read().await;
    play.cancel().await;
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Unknown);
    sleep(PATIENCE).await;
    assert_eq!(play.calls("sendText").len(), 1);
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
}

#[tokio::test(start_paused = true)]
async fn a_stopped_turn_is_over_when_its_row_says_so() {
    let play = Play::opened().await;
    play.run("a", "t1", "z1").await;
    assert_eq!(play.driver.stop_verdict(FENCE), StopVerdict::Settle);
    play.cancel().await;
    assert_eq!(play.driver.stop_verdict(FENCE), StopVerdict::Wait);
    sleep(PATIENCE).await;
    assert!(play.ends().is_empty(), "it still runs");
    play.is_cut_off("z1");
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
    assert_eq!(play.driver.stop_verdict(FENCE), StopVerdict::Settle);
    assert_eq!(play.calls("stop").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_message_that_is_stopped_before_it_goes_out_never_does() {
    let play = Play::opened().await;
    let uploading = play.server().hold("upload");
    let sending = play.send(with_picture("a", "t1", "look"));
    play.called("upload", 1).await;
    play.cancel().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
    drop(uploading);
    rejected(sending.await.unwrap());
    sleep(PATIENCE).await;
    assert!(play.calls("sendText").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_message_that_begins_after_its_stop_is_stopped_again() {
    let play = Play::opened().await;
    let _held = play.server().hold("sendText");
    let (sending, id) = play.sent("a", "t1", "hello").await;
    play.cancel().await;
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Unknown);
    play.begins("z1", &id);
    play.called("stop", 2).await;
    play.is_cut_off("z1");
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
    sleep(PATIENCE).await;
    assert_eq!(play.calls("sendText").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stopped_message_is_out_of_the_queue_before_the_next_one_goes() {
    let play = Play::opened().await;
    play.begins_itself("z0", "backgroundResult");
    play.read().await;
    let (sending, id) = play.sent("a", "t1", "hello").await;
    play.state(queued(&[&id], true));
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);
    play.cancel().await;
    play.ends_as("z0", "completedInterrupted", queued(&[&id], false));
    let deleted = play.called("deleteQueueItem", 1).await;
    assert_eq!(deleted["payload"]["queueItemId"], format!("queue_{id}"));

    let sending = play.send(dispatch("b", "t2", "next"));
    play.read().await;
    assert_eq!(play.calls("sendText").len(), 1, "the first one is still there");
    play.state(queued(&[], true));
    let next = play.called("sendText", 2).await;
    assert_eq!(next["payload"]["text"], "next");
    assert!(next["payload"].get("heldQueueDisposition").is_none());
    let cancelled = |turn: &str| ended(turn, StopReason::Cancelled);
    assert_eq!(play.ends(), [cancelled("agent-turn-1"), cancelled("t1")]);
    play.begins("z1", next["id"].as_str().unwrap());
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
}

/// The other order, in which the turn ends first, is the one above.
#[tokio::test(start_paused = true)]
async fn a_stop_is_over_only_when_the_agents_own_turn_is_too() {
    let play = Play::opened().await;
    play.begins_itself("z0", "backgroundResult");
    play.read().await;
    let (sending, id) = play.sent("a", "t1", "hello").await;
    play.state(queued(&[&id], true));
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);
    play.cancel().await;
    play.called("deleteQueueItem", 1).await;
    play.state(queued(&[], true));
    play.read().await;
    assert!(play.ends().is_empty(), "the agent is still at it");
    assert_eq!(play.driver.stop_verdict(FENCE), StopVerdict::Wait);
    play.is_cut_off("z0");
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
    assert_eq!(play.driver.stop_verdict(FENCE), StopVerdict::Settle);
}

#[tokio::test(start_paused = true)]
async fn an_unanswered_stop_ends_the_server_only_when_nobody_else_is_on_it() {
    for is_alone in [true, false] {
        let play = Play::opened().await;
        play.run("a", "t1", "z1").await;
        let _other = (!is_alone).then(|| play.server().lease());
        let _held = play.server().hold("stop");
        let driver = Arc::clone(&play.driver);
        let stopping = tokio::spawn(async move { driver.cancel(FENCE).await });
        play.called("stop", 1).await;
        let expected = match is_alone {
            true => StopVerdict::Restart,
            false => StopVerdict::Wait,
        };
        assert_eq!(play.driver.stop_verdict(FENCE), expected);
        assert_eq!(play.server().is_reserved(), is_alone);
        stopping.abort();
    }
}

#[tokio::test(start_paused = true)]
async fn stopping_everything_stops_what_the_agent_would_say_of_it_too() {
    let play = Play::opened().await;
    play.run("a", "t1", "z1").await;
    let work = |status: &str| {
        json!({ "backgroundWorks": [{
            "workId": "exec_1", "kind": "bash", "title": "sleep", "status": status,
            "startedAt": 1_000, "cancellable": status == "running",
        }] })
    };
    play.state(work("running"));
    play.read().await;
    let tasks = play.driver.task_control().unwrap();
    assert!(!tasks.stop_task(FENCE, "exec_9").await.unwrap());

    let driver = Arc::clone(&play.driver);
    let stopping = tokio::spawn(async move { driver.cancel_all(FENCE).await });
    let cancelled = play.called("cancelBackgroundWork", 1).await;
    assert_eq!(cancelled["payload"]["workId"], "exec_1");
    play.ends_as("z1", "completedInterrupted", work("resultPending"));
    stopping.await.unwrap().unwrap();
    assert_eq!(play.calls("cancelBackgroundWork").len(), 1);
    play.begins_itself("z2", "backgroundResult");
    play.called("stop", 2).await;
    play.ends_as("z2", "completedInterrupted", json!({ "backgroundWorks": [] }));
    play.read().await;
    let cancelled = |turn: &str| ended(turn, StopReason::Cancelled);
    assert_eq!(play.ends(), [cancelled("t1"), cancelled("agent-turn-1")]);

    // After the next message it is told again.
    play.run("b", "t2", "z3").await;
    play.succeeds("z3");
    play.begins_itself("z4", "backgroundResult");
    play.succeeds("z4");
    play.read().await;
    assert_eq!(play.calls("stop").len(), 2);
    assert_eq!(play.ends().pop(), Some(ended("agent-turn-2", StopReason::EndTurn)));
}

#[tokio::test(start_paused = true)]
async fn a_turn_no_row_tells_the_end_of_is_over_when_zcode_is_at_nothing() {
    let play = Play::opened().await;
    play.run("a", "t1", "z1").await;
    play.state(at_rest());
    play.read().await;
    assert!(play.ends().is_empty(), "its row may be on its way");
    sleep(PATIENCE).await;
    let once = [ended("t1", StopReason::Cancelled)];
    assert_eq!(play.ends(), once);
    play.is_cut_off("z1");
    play.read().await;
    assert_eq!(play.ends(), once);
    play.run("b", "t2", "z2").await;
}

// -- the goal

#[tokio::test(start_paused = true)]
async fn a_goal_goes_on_by_itself_until_it_is_stopped_and_when_it_is_resumed() {
    let play = Play::opened().await;
    let sending = play.send(dispatch("a", "t1", "/goal ship it"));
    let set = play.called("sendGoalCommand", 1).await;
    assert_eq!(set["payload"]["text"], "ship it");
    play.begins("z1", set["id"].as_str().unwrap());
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
    play.succeeds("z1");
    play.state(goal("active"));
    play.begins_itself("z2", "goalContinuation");
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);
    assert_eq!(play.host.log().goal_runs, [true]);

    // A message that waited would wait for the goal to be reached.
    let (sending, id) = play.sent("b", "t2", "hurry").await;
    assert_eq!(play.calls("sendText")[0]["payload"]["requestedDelivery"], "guide");
    play.joins("z2", &id);
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
    play.cancel().await;
    play.ends_as("z2", "completedInterrupted", goal("paused"));
    play.read().await;
    assert_eq!(play.ends().pop(), Some(ended("t2", StopReason::Cancelled)));
    assert_eq!(play.host.log().goal_runs, [true, false]);

    let sending = play.send(dispatch("c", "t3", "/goal resume"));
    let id = play.id_of("resumeGoal", 1).await;
    play.state(goal("active"));
    play.begins("z3", &id);
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
    assert_eq!(play.host.log().goal_runs, [true, false, true]);
    assert_eq!(play.calls("sendGoalCommand").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_goal_that_is_stopped_before_it_is_there_is_paused_when_it_is() {
    let play = Play::opened().await;
    let sending = play.send(dispatch("a", "t1", "/goal ship it"));
    let id = play.id_of("sendGoalCommand", 1).await;
    play.begins("z1", &id);
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
    play.succeeds("z1");
    play.read().await;
    play.cancel().await;
    assert!(play.calls("pauseGoal").is_empty(), "there is none yet");
    play.state(goal("active"));
    play.called("pauseGoal", 1).await;
    play.state(goal("paused"));
    play.read().await;
    assert_eq!(play.host.log().goal_runs.last(), Some(&false));
}

#[tokio::test(start_paused = true)]
async fn a_goal_is_paused_before_it_is_cleared() {
    let play = Play::opened().await;
    play.state(goal("active"));
    play.begins_itself("z1", "goalContinuation");
    play.read().await;
    play.goal(GoalAction::Pause).await;
    assert_eq!(play.calls("pauseGoal").len(), 1);

    let ends = async {
        play.called("pauseGoal", 2).await;
        play.read().await;
        assert!(play.calls("clear_goal").is_empty(), "its turn still runs");
        play.ends_as("z1", "completedInterrupted", goal("paused"));
    };
    tokio::join!(play.goal(GoalAction::Clear), ends);
    assert_eq!(play.calls("clear_goal").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_goal_resumed_without_a_message_goes_on_in_the_agents_turn() {
    let play = Play::opened().await;
    play.state(goal("paused"));
    play.read().await;
    play.goal(GoalAction::Resume).await;
    assert_eq!(play.host.log().goal_runs, [true]);
    let id = play.id_of("resumeGoal", 1).await;
    play.state(goal("active"));
    play.begins("z1", &id);
    play.read().await;
    play.ends_as("z1", "completedSuccess", goal("verified"));
    play.read().await;
    assert_eq!(play.ends(), [ended("agent-turn-1", StopReason::EndTurn)]);
    assert_eq!(play.host.log().goal_runs, [true, false]);
}

#[tokio::test(start_paused = true)]
async fn a_goal_that_is_stopped_before_it_goes_on_is_paused_again() {
    let play = Play::opened().await;
    play.state(goal("paused"));
    play.read().await;
    play.goal(GoalAction::Resume).await;
    play.cancel().await;
    assert!(play.calls("pauseGoal").is_empty(), "it isn't at it yet");
    play.state(goal("active"));
    play.called("pauseGoal", 1).await;
    play.state(goal("paused"));
    play.read().await;
    assert_eq!(play.host.log().goal_runs.last(), Some(&false));

    // One that ZCode refuses to resume doesn't run.
    play.server().fail("resumeGoal", refused("activeTurn"));
    let goals = play.driver.goals().unwrap();
    assert!(goals.goal(FENCE, GoalAction::Resume).await.is_err());
    assert_eq!(play.host.log().goal_runs.last(), Some(&false));
}

// -- what ZCode asks

#[tokio::test(start_paused = true)]
async fn an_answered_request_is_asked_again_only_when_zcode_keeps_it() {
    let play = Play::opened().await;
    play.run("a", "t1", "z1").await;
    let asks = |ids: &[&str]| {
        let pending = |id: &&str| {
            let once = "allowOnce";
            let option = json!({ "optionId": once, "label": "Allow once", "kind": once });
            json!({
                "interactionId": id, "createdAt": 1,
                "payload": {
                    "kind": "permission", "toolCallId": "call", "toolName": "Bash",
                    "options": [option],
                },
            })
        };
        json!({ "pendingInteractions": ids.iter().map(pending).collect::<Vec<_>>() })
    };
    let opened = || -> Vec<String> {
        let log = play.host.log();
        log.opened.iter().map(|request| request.request_id.as_str().to_owned()).collect()
    };
    let allow = |id: &str| {
        let (driver, id) = (Arc::clone(&play.driver), RequestId::new(id));
        async move {
            let once = RequestAnswer::Option {
                option_id: "allowOnce".to_owned(),
                feedback: None,
            };
            driver.respond(FENCE, &id, once).await.unwrap();
        }
    };
    play.state(asks(&["p1"]));
    play.read().await;
    allow("p1").await;
    // Something else changes before ZCode has dropped it.
    play.state(asks(&["p1", "p2"]));
    play.read().await;
    assert_eq!(opened(), ["p1", "p2"]);
    play.state(asks(&["p2"]));
    sleep(PATIENCE).await;
    assert_eq!(opened(), ["p1", "p2"]);

    // ZCode does nothing with this one.
    allow("p2").await;
    sleep(PATIENCE).await;
    assert_eq!(opened(), ["p1", "p2", "p2:1"]);
    assert!(play.host.log().withdrawn.is_empty());
}

// -- what is missed, and what is over

#[tokio::test(start_paused = true)]
async fn a_sub_agents_conversation_is_followed_for_as_long_as_it_runs() {
    let play = Play::opened().await;
    play.run("a", "t1", "z1").await;
    play.zcode.has("sess_child", vec![header(1, "c1", "userInput", None, "running")]);
    let agents = |running: Value| {
        json!({ "subagents": { "childSessionIds": ["sess_child"], "running": running } })
    };
    play.state(agents(json!([{ "childSessionId": "sess_child" }])));
    assert_eq!(play.called("follow", 2).await["session"], "sess_child");
    let over = play.zcode.over("sess_child", "c1", "completedSuccess");
    play.zcode.changes("sess_child", over, at_rest());
    play.read().await;
    assert!(play.calls("unfollow").is_empty(), "the one above says that it runs");
    play.state(agents(json!([])));
    assert_eq!(play.called("unfollow", 1).await["session"], "sess_child");
    play.succeeds("z1");
    play.read().await;
    assert_eq!(play.server().followed(), ["sess_new"]);
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);
}

#[tokio::test(start_paused = true)]
async fn a_turn_that_ended_in_a_frame_that_got_lost_ends_all_the_same() {
    let play = Play::opened().await;
    play.run("a", "t1", "z1").await;
    let over = play.zcode.over("sess_new", "z1", "completedSuccess");
    play.zcode.changed("sess_new", over, at_rest());
    play.state(json!({ "meta": { "title": "Hello", "titleSource": "generated" } }));
    let again = play.called("follow", 2).await;
    assert!(!again["since"].is_null());
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);
    assert_eq!(play.answers(), ["answer"]);
    assert_eq!(play.last(|patch| patch.title).as_deref(), Some("Hello"));
}

#[tokio::test(start_paused = true)]
async fn a_frame_that_cant_be_read_is_asked_for_again_at_once_and_not_for_ever() {
    let play = Play::opened().await;
    play.run("a", "t1", "z1").await;
    let over = play.zcode.over("sess_new", "z1", "completedSuccess");
    play.zcode.changed("sess_new", over, at_rest());
    let missed = Inbound::Missed {
        session: "sess_new".to_owned(),
    };
    // Nothing comes after it.
    play.server().say(missed.clone());
    let again = play.called("follow", 2).await;
    assert!(again["since"].is_null(), "nobody knows how far that was");
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);

    // It can't be read the next time either.
    play.zcode.side("sess_new", |side| side.is_mute = true);
    for _ in 0..6 {
        play.server().say(missed.clone());
        play.read().await;
    }
    play.exited().await;
    assert_eq!(play.calls("follow").len(), 7);
}

#[tokio::test(start_paused = true)]
async fn a_conversation_that_cant_be_told_any_more_is_over() {
    // ZCode doesn't say what was missed.
    let play = Play::opened().await;
    play.run("a", "t1", "z1").await;
    play.zcode.side("sess_new", |side| side.is_mute = true);
    for _ in 0..20 {
        play.server().fail("follow", unclear());
    }
    play.zcode.changed("sess_new", Vec::new(), json!({}));
    play.state(json!({}));
    play.exited().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::Error)]);
    play.close().await;
    assert_eq!(play.server().leases(), 0);

    // It was closed elsewhere.
    let play = Play::opened().await;
    play.server().say(Inbound::Lifecycle(Lifecycle {
        session_id: "sess_new".to_owned(),
        state: LifecycleState::Unloaded,
    }));
    play.exited().await;

    // It was rewound to before all there is of it here.
    let play = Play::new("sess_a").await;
    play.zcode.has("sess_a", exchange(50, "z9"));
    play.zcode.side("sess_a", |side| side.has_older = true);
    play.resume(opening()).await.unwrap();
    play.zcode.removes("sess_a", 4);
    let why = play.exited().await;
    assert!(why.message.contains("rewound"), "{why}");
    assert!(play.cuts().is_empty(), "nobody knows where that is");
}

// -- forks and rewinds

#[tokio::test(start_paused = true)]
async fn a_fork_takes_over_and_the_session_it_is_of_is_closed() {
    let play = Play::resumed(two_turns()).await;
    // One that can't be opened changes nothing.
    play.server().fail("resume_session", refused("-32603"));
    play.fork(None).await.unwrap_err();
    assert_eq!((play.server().leases(), play.server().followed()), (1, vec!["sess_a".to_owned()]));

    let made = json!({ "type": "forkAssistant", "sessionId": "sess_fork" });
    play.server().answer("forkAssistant", json!({ "status": "accepted", "result": made }));
    play.zcode.has("sess_fork", two_turns());
    assert_eq!(play.fork(None).await.unwrap().session_id, "sess_fork");
    let target = &play.calls("forkAssistant")[1]["payload"]["target"];
    assert_eq!(*target, json!({ "rowId": 6, "entityId": "msg_6" }));
    assert_eq!(play.server().followed(), ["sess_fork"]);
    assert_eq!(play.server().leases(), 1);
    assert_eq!(play.calls("close_session").pop(), Some(json!({ "session": "sess_a" })));

    let (sending, _) = play.sent("a", "t1", "go on").await;
    assert_eq!(play.calls("sendText")[0]["session"], "sess_fork");
    sending.abort();
}

#[tokio::test(start_paused = true)]
async fn a_fork_never_has_more_than_was_asked_for() {
    let mut rows = [two_turns(), exchange(7, "z3")].concat();
    // ZCode can't fork at the end of the second turn.
    rows[5]["actions"] = json!({ "canFork": false });
    for (message, expected) in [("msg_2", 3), ("msg_5", 3), ("msg_8", 9)] {
        let play = Play::resumed(rows.clone()).await;
        play.zcode.has("sess_new", Vec::new());
        play.fork(Some(message)).await.unwrap();
        let target = &play.calls("forkAssistant")[0]["payload"]["target"];
        assert_eq!(target["rowId"], expected, "{message}");
    }

    rows[2]["actions"] = json!({ "canFork": false });
    let play = Play::resumed(rows).await;
    for message in ["msg_5", "msg_99"] {
        let error = failure(play.fork(Some(message)).await.unwrap_err());
        assert_eq!(error.class, FailureClass::Request, "{message}");
    }
    assert!(play.calls("forkAssistant").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_rewind_is_done_when_its_rows_are_gone() {
    for (files, scope) in [(true, "both"), (false, "conversation")] {
        let play = Play::resumed(two_turns()).await;
        let rewinding = play.rewind("msg_5", files);
        let asked = play.called("rewind", 1).await;
        assert_eq!(asked, json!({ "session": "sess_a", "message": "msg_5", "scope": scope }));
        let rows = vec![
            header(7, "z3", "userInput", None, "running"),
            said(8, "z3", "/rewind", None),
        ];
        play.zcode.changes("sess_a", rows, works());
        play.read().await;
        assert!(!rewinding.is_finished(), "it is only at it");
        play.zcode.removes("sess_a", 4);
        rewinding.await.unwrap().unwrap();
        assert_eq!(play.cuts(), [play.item("msg_5")]);
        assert!(play.items().is_empty() && play.host.log().turns.is_empty(), "its turn is gone");
        play.run("a", "t1", "z4").await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_rewind_that_fails_stays_in_the_conversation_as_a_turn() {
    let play = Play::resumed(two_turns()).await;
    let rewinding = play.rewind("msg_5", true);
    play.called("rewind", 1).await;
    let rows = vec![header(7, "z3", "userInput", None, "running")];
    play.zcode.changes("sess_a", rows, works());
    play.ends_as("z3", "failed", failed_with("fault", "There is no checkpoint"));
    let why = failure(rewinding.await.unwrap().unwrap_err());
    assert!(why.message.contains("no checkpoint"), "{why}");
    assert_eq!(play.ends(), [ended("agent-turn-1", StopReason::Error)]);
    assert!(play.cuts().is_empty());
    play.run("a", "t1", "z4").await;
}

#[tokio::test(start_paused = true)]
async fn a_rewind_goes_back_to_where_a_turn_began_and_only_at_rest() {
    let mut rows = two_turns();
    let mut joined = said(7, "z2", "and this", None);
    joined["guided"] = json!(true);
    rows.push(joined);
    let play = Play::resumed(rows).await;
    let unknown = play.rewind("msg_99", true).await.unwrap();
    assert!(matches!(unknown, Err(DriverError::NotRecorded)));
    let error = failure(play.rewind("msg_7", true).await.unwrap().unwrap_err());
    assert!(error.message.contains("joined a turn"), "{error}");
    play.run("a", "t1", "z3").await;
    let error = failure(play.rewind("msg_5", true).await.unwrap().unwrap_err());
    assert!(error.message.contains("still working"), "{error}");
    failure(play.fork(None).await.unwrap_err());
    assert!(play.calls("rewind").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_rewind_counts_only_when_it_was_codegs_that_took_the_message() {
    // ZCode refuses it, and somebody else was first.
    let play = Play::resumed(two_turns()).await;
    let held = play.server().hold("rewind");
    play.server().fail("rewind", refused("rewindUnavailable"));
    let rewinding = play.rewind("msg_5", true);
    play.called("rewind", 1).await;
    play.zcode.removes("sess_a", 4);
    play.read().await;
    drop(held);
    let why = failure(rewinding.await.unwrap().unwrap_err());
    assert_eq!(why.native_code.as_deref(), Some("rewindUnavailable"));
    assert_eq!(play.cuts(), [play.item("msg_5")], "it is shown as it is");

    // ZCode is at it when somebody else was first, and finds nothing to take away.
    let play = Play::resumed(two_turns()).await;
    let rewinding = play.rewind("msg_5", true);
    play.called("rewind", 1).await;
    play.zcode.removes("sess_a", 4);
    play.begins_itself("z3", "userInput");
    play.succeeds("z3");
    let why = failure(rewinding.await.unwrap().unwrap_err());
    assert!(why.message.contains("didn't take the session back"), "{why}");
    play.read().await;
    assert_eq!(play.ends(), [ended("agent-turn-1", StopReason::EndTurn)]);
}

#[tokio::test(start_paused = true)]
async fn a_rewind_nobody_knows_the_end_of_ends_the_connection() {
    let play = Play::resumed(two_turns()).await;
    let error = failure(play.rewind("msg_5", true).await.unwrap().unwrap_err());
    assert!(error.message.contains("didn't say whether"), "{error}");
    assert_eq!(play.calls("rewind").len(), 1);
    let why = play.exited().await;
    assert!(why.message.contains("Open the session again"), "{why}");
}

// -- several on one server

/// Two conversations on one server, a turn running in each.
async fn two() -> (Play, Play) {
    let zcode = Zcode::new();
    let one = Play::on(&zcode, launch(), "sess_a").await;
    let other = Play::on(&zcode, launch(), "sess_b").await;
    for play in [&one, &other] {
        zcode.has(play.session, Vec::new());
        play.resume(opening()).await.unwrap();
        play.run("a", "t1", "z1").await;
    }
    (one, other)
}

#[tokio::test(start_paused = true)]
async fn a_conversation_that_closes_leaves_the_others_on_its_server_alone() {
    let (one, other) = two().await;
    one.close().await;
    assert_eq!(one.ends(), [ended("t1", StopReason::Cancelled)]);
    assert_eq!((one.server().leases(), one.server().followed()), (1, vec!["sess_b".to_owned()]));
    assert!(one.calls("stop").is_empty(), "closing it was enough");

    assert!(other.ends().is_empty());
    other.succeeds("z1");
    other.read().await;
    assert_eq!(other.ends(), [ended("t1", StopReason::EndTurn)]);
    other.run("b", "t2", "z2").await;
    assert_eq!(one.ends().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_session_that_isnt_closed_is_an_error_until_its_server_goes() {
    let (one, other) = two().await;
    // No turn runs, which says nothing of what is in the background.
    one.succeeds("z1");
    one.read().await;
    one.server().fail("close_session", unclear());
    let error = failure(one.driver.close(FENCE).await.unwrap_err());
    assert!(error.message.contains("may still work on it"), "{error}");
    assert_eq!(one.server().leases(), 1);
    assert!(other.ends().is_empty());

    // The last one takes the server with it.
    other.server().fail("close_session", unclear());
    other.close().await;
    assert_eq!(other.server().leases(), 0);
    assert_eq!(other.ends(), [ended("t1", StopReason::Cancelled)]);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_others_are_on_has_more_time_to_close_a_session() {
    let (one, other) = two().await;
    let held = one.server().hold("close_session");
    let answering = async {
        sleep(CLOSE_WAIT * 2).await;
        drop(held);
    };
    let ((), closed) = tokio::join!(answering, one.driver.close(FENCE));
    closed.unwrap();
    assert_eq!((one.server().leases(), one.server().followed()), (1, vec!["sess_b".to_owned()]));

    // Not for ever.
    let third = Play::on(&other.zcode, launch(), "sess_c").await;
    other.zcode.has("sess_c", Vec::new());
    third.resume(opening()).await.unwrap();
    let _held = other.server().hold("close_session");
    let began = Instant::now();
    let error = failure(other.driver.close(FENCE).await.unwrap_err());
    assert!(error.message.contains("may still work on it"), "{error}");
    let taken = began.elapsed();
    assert!(taken < CLOSE_WAIT + SHARED_CLOSE_WAIT + STOP_WAIT, "{taken:?}");
}

#[tokio::test(start_paused = true)]
async fn a_server_that_dies_ends_all_its_conversations() {
    let (one, other) = two().await;
    let report = ExitReport {
        status: None,
        stderr: "out of memory".to_owned(),
    };
    assert!(one.server().say(Inbound::Exited(report)));
    for play in [&one, &other] {
        let why = play.exited().await;
        assert!(why.message.contains("out of memory"), "{why}");
        assert_eq!(play.ends(), [ended("t1", StopReason::Error)]);
        rejected(play.send(dispatch("b", "t2", "more")).await.unwrap());
        play.close().await;
        assert_eq!(play.ends().len(), 1);
    }
}

// -- closing

#[tokio::test(start_paused = true)]
async fn closing_ends_the_turn_that_runs_and_nothing_follows() {
    let play = Play::opened().await;
    play.run("a", "t1", "z1").await;
    play.close().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
    assert_eq!(play.server().names().last(), Some(&"close_session"));
    assert_eq!(play.server().leases(), 0);
    let log = play.host.log();
    play.succeeds("z1");
    rejected(play.send(dispatch("b", "t2", "more")).await.unwrap());
    let exited = timeout(PATIENCE, play.driver.exited(FENCE)).await;
    assert!(exited.is_err(), "it was Codeg that closed it");
    assert_eq!(play.host.log(), log);
}

#[tokio::test(start_paused = true)]
async fn a_close_zcode_doesnt_answer_is_over_in_time() {
    let play = Play::opened().await;
    play.run("a", "t1", "z1").await;
    let _held = play.server().hold("close_session");
    let began = Instant::now();
    play.close().await;
    assert!(began.elapsed() < CLOSE_WAIT + STOP_WAIT, "{:?}", began.elapsed());
    assert_eq!(play.server().leases(), 0);
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
}

// -- the rest

#[tokio::test(start_paused = true)]
async fn a_text_is_written_without_a_word_in_the_session() {
    let play = Play::new("sess_new").await;
    play.zcode.has("sess_new", Vec::new());
    let title = OneShot {
        system_prompt: "Write a title.".to_owned(),
        title: "Title".to_owned(),
    };
    let open = OpenSession {
        one_shot: Some(title),
        mcp_servers: vec![codeg_mcp()],
        ..opening()
    };
    play.open(open).await.unwrap();
    assert!(play.calls("createSession")[0]["payload"].get("mcpServers").is_none());

    play.server().answer("generate_text", json!("A title"));
    let outcome = play.send(dispatch("a", "t1", "hello")).await.unwrap();
    assert_eq!(outcome, DispatchOutcome::Accepted);
    play.read().await;
    assert_eq!(play.answers(), ["A title"]);
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);

    let _held = play.server().hold("generate_text");
    play.send(dispatch("b", "t2", "hello")).await.unwrap();
    let asked = play.called("generate_text", 2).await;
    play.cancel().await;
    let cancelled = play.called("cancel_generate_text", 1).await;
    assert_eq!(cancelled["operation_id"], asked["operationId"]);
    play.read().await;
    assert_eq!(play.ends().pop(), Some(ended("t2", StopReason::Cancelled)));
    assert!(play.calls("sendText").is_empty() && play.calls("stop").is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_option_is_confirmed_once_the_state_has_it() {
    let play = Play::opened().await;
    let setting = play.set("mode", "yolo");
    let switch = play.called("switchCollaborationMode", 1).await;
    assert_eq!(switch["payload"], json!({ "mode": "yolo" }));
    play.state(runs_on("fake-1", "yolo"));
    let current = OptionValue::String("yolo".to_owned());
    assert_eq!(setting.await.unwrap(), SetterOutcome::Confirmed { current });

    let unknown = play.set("model", "custom:codeg\\gone").await.unwrap();
    assert!(matches!(unknown, SetterOutcome::Refused { .. }));
    assert_eq!(play.set("effort", "high").await.unwrap(), SetterOutcome::NotExecuted);
    assert_eq!(play.set("mode", "plan").await.unwrap(), SetterOutcome::Accepted);
    play.server().fail("switchCollaborationMode", refused("activeTurn"));
    let refused = play.set("mode", "plan").await.unwrap();
    assert!(matches!(refused, SetterOutcome::Refused { .. }));
}

#[tokio::test(start_paused = true)]
async fn a_title_zcode_writes_is_told_and_the_users_own_is_not() {
    let play = Play::opened().await;
    play.driver.set_title(FENCE, "Mine").await.unwrap();
    assert_eq!(play.calls("renameSession")[0]["payload"], json!({ "title": "Mine" }));
    play.state(json!({ "meta": { "title": "Mine", "titleSource": "custom" } }));
    play.read().await;
    assert_eq!(play.last(|patch| patch.title), None);
    play.state(json!({ "meta": { "title": "Its own", "titleSource": "generated" } }));
    play.read().await;
    assert_eq!(play.last(|patch| patch.title).as_deref(), Some("Its own"));
}
