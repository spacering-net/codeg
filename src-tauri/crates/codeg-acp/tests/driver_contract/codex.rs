//! The Codex driver's adapter: the driver on in-memory app-servers
//! (`drivers::codex::testing`), pooled and one per conversation, each
//! answering the way Codex 0.179.0 does (`tests/recordings/codex/0.179.0`)
//! and playing each beat with the frames the app-server sends for it.
//!
//! Every scenario is played except a dispatch Codex handles itself: Codex
//! sends every prompt to the model.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use codeg_acp::driver::{create_driver, AgentDriver, DriverContext, DriverError, Fence, TurnRef};
use codeg_acp::drivers::codex::pool::{CodexPool, PoolConfig, PoolMode};
use codeg_acp::drivers::codex::testing::{FakeCodex, ScriptedSpawner};
use codeg_acp::drivers::codex::{declared_caps, CodexFactory, TERMINATE_BACKGROUND};
use codeg_history::item_ids::codex::{history_id, HistoryRef};
use codeg_protocol::agent::{
    AgentInstanceId, CredentialBinding, ItemId, ResolvedLaunch, SessionCapabilities,
};
use codeg_protocol::models::agent::AgentType;
use serde_json::{json, Value};

use crate::harness::{Beat, Call, DriverUnderTest, ProcessMode, SessionUnderTest};
use crate::scenarios::{Grade, Scenario, TurnEndPath};

/// The segment `harness::open_session` opens.
const SEGMENT: &str = "s0";
/// A server request no Codex sends: the driver refuses it on the thread's
/// reader, after everything sent before it, so its answer says the driver
/// has caught up.
const SYNC: &str = "codeg/contract/sync";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The native turn the script runs for the dispatch `op_id` on `thread`.
fn native_of(thread: &str, op_id: &str) -> String {
    format!("{thread}-{op_id}")
}

pub fn launch() -> ResolvedLaunch {
    ResolvedLaunch {
        instance: AgentInstanceId::default_for(AgentType::Codex),
        // Never started: the spawner is in memory.
        program: PathBuf::from("codex"),
        args: Vec::new(),
        env_set: BTreeMap::new(),
        env_remove: Vec::new(),
        home: BTreeMap::new(),
        credential_binding: CredentialBinding::new("codex:contract"),
        provider_binding: None,
    }
}

#[derive(Default)]
pub struct CodexUnderTest {
    /// One pool per scenario and mode, so a scenario's sessions share it
    /// the way a kind's conversations do.
    rigs: Mutex<Vec<(Scenario, ProcessMode, Arc<Rig>)>>,
}

impl CodexUnderTest {
    fn rig(&self, scenario: Scenario, mode: ProcessMode) -> Arc<Rig> {
        let mut rigs = lock(&self.rigs);
        if let Some((_, _, rig)) = rigs
            .iter()
            .find(|(known, known_mode, _)| *known == scenario && *known_mode == mode)
        {
            return rig.clone();
        }
        let rig = Arc::new(Rig::new(scenario, mode));
        rigs.push((scenario, mode, rig.clone()));
        rig
    }
}

/// Every app-server started, with its script's state.
type Servers = Arc<Mutex<Vec<(FakeCodex, Arc<Server>)>>>;

/// A pool of scripted app-servers.
struct Rig {
    factory: CodexFactory,
    servers: Servers,
}

impl Rig {
    fn new(scenario: Scenario, mode: ProcessMode) -> Self {
        let servers: Servers = Arc::default();
        let spawner = ScriptedSpawner::new({
            let servers = servers.clone();
            move |fake: FakeCodex| {
                let server = Arc::new(Server::new(scenario));
                lock(&servers).push((fake.clone(), server.clone()));
                let mut frames = fake.frames();
                tokio::spawn(async move {
                    while let Some(frame) = frames.recv().await {
                        if !fake.handshake(&frame) {
                            server.answer(&fake, &frame);
                        }
                    }
                });
            }
        });
        let config = PoolConfig {
            mode: match mode {
                ProcessMode::Pooled => PoolMode::Shared,
                ProcessMode::PerConversation => PoolMode::PerConnection,
            },
            ..PoolConfig::default()
        };
        Self {
            factory: CodexFactory::new(CodexPool::with_spawner(config, spawner)),
            servers,
        }
    }

    /// The app-server the last lease went to.
    fn last_server(&self) -> (FakeCodex, Arc<Server>) {
        lock(&self.servers)
            .last()
            .cloned()
            .expect("the pool started an app-server")
    }
}

/// One app-server's script.
struct Server {
    scenario: Scenario,
    state: Mutex<ServerState>,
}

#[derive(Default)]
struct ServerState {
    /// Server request ids: unique per process, as Codex's are.
    next_request: i64,
    threads: u32,
    /// Sessions whose `thread/start` hasn't come yet, in order.
    waiting: VecDeque<Arc<Mutex<Option<String>>>>,
}

impl Server {
    fn new(scenario: Scenario) -> Self {
        Self {
            scenario,
            state: Mutex::default(),
        }
    }

    fn next_request(&self) -> i64 {
        let mut state = lock(&self.state);
        state.next_request += 1;
        state.next_request
    }

    fn answer(&self, fake: &FakeCodex, frame: &Value) {
        let (Some(method), Some(_)) = (frame["method"].as_str(), frame.get("id")) else {
            return;
        };
        let params = &frame["params"];
        let result = match method {
            "model/list" => json!({ "data": [], "nextCursor": null }),
            "collaborationMode/list" => json!({ "data": [] }),
            "configRequirements/read" => json!({ "requirements": null }),
            "thread/start" => {
                let thread = {
                    let mut state = lock(&self.state);
                    state.threads += 1;
                    let thread = format!("thread-{}", state.threads);
                    if let Some(slot) = state.waiting.pop_front() {
                        *lock(&slot) = Some(thread.clone());
                    }
                    thread
                };
                json!({ "thread": { "id": thread }, "model": "gpt-fixture" })
            }
            "turn/start" => return self.turn_start(fake, frame),
            "turn/interrupt" | "thread/settings/update" => json!({}),
            "thread/unsubscribe" => {
                fake.respond(frame, json!({ "status": "unsubscribed" }));
                fake.notify("thread/closed", json!({ "threadId": params["threadId"] }));
                return;
            }
            TERMINATE_BACKGROUND => json!({ "terminated": false }),
            _ => {
                fake.respond_error(frame, -32601, "not in the contract script");
                return;
            }
        };
        fake.respond(frame, result);
    }

    fn turn_start(&self, fake: &FakeCodex, frame: &Value) {
        let params = &frame["params"];
        let thread = params["threadId"].as_str().unwrap_or_default();
        let op_id = params["clientUserMessageId"].as_str().unwrap_or_default();
        let native = native_of(thread, op_id);
        match self.scenario {
            Scenario::Dispatch(Grade::Rejected) => {
                fake.respond_error(frame, -32600, "turn/start refused: no such model");
                return;
            }
            // Gone with the prompt written.
            Scenario::Dispatch(Grade::Unknown) => {
                fake.exit();
                return;
            }
            // Never answered.
            Scenario::StuckDispatch => return,
            _ => {}
        }
        fake.respond(frame, json!({ "turn": turn(&native, "inProgress") }));
        fake.notify(
            "turn/started",
            json!({ "threadId": thread, "turn": turn(&native, "inProgress") }),
        );
        // Without the echo the prompt comes back admitted.
        if self.scenario != Scenario::Dispatch(Grade::AdmittedThenAccepted) {
            echo(fake, thread, &native, op_id);
        }
    }
}

fn turn(id: &str, status: &str) -> Value {
    json!({ "id": id, "items": [], "status": status })
}

/// The prompt `op_id`'s user message, started and completed.
fn echo(fake: &FakeCodex, thread: &str, native: &str, op_id: &str) {
    let message = json!({
        "type": "userMessage",
        "id": format!("{native}-user"),
        "clientId": op_id,
        "content": [{ "type": "text", "text": "Run the tests.", "text_elements": [] }],
    });
    item(fake, "item/started", thread, native, message.clone());
    item(fake, "item/completed", thread, native, message);
}

fn item(fake: &FakeCodex, method: &str, thread: &str, native: &str, item: Value) {
    fake.notify(
        method,
        json!({ "item": item, "threadId": thread, "turnId": native }),
    );
}

fn command(id: &str, status: &str) -> Value {
    json!({
        "type": "commandExecution",
        "id": id,
        "command": "cargo test",
        "cwd": "driver-contract-fixture",
        "processId": null,
        "source": null,
        "status": status,
        "commandActions": [],
        "aggregatedOutput": null,
        "exitCode": null,
        "durationMs": null,
    })
}

#[async_trait]
impl DriverUnderTest for CodexUnderTest {
    fn name(&self) -> &str {
        "codex"
    }

    fn modes(&self) -> Vec<ProcessMode> {
        vec![ProcessMode::Pooled, ProcessMode::PerConversation]
    }

    fn supports(&self, scenario: Scenario) -> Result<(), &'static str> {
        match scenario {
            Scenario::Dispatch(Grade::Handled) => {
                Err("the scenario's prompt is not a command Codeg runs itself")
            }
            _ => Ok(()),
        }
    }

    async fn open(
        &self,
        scenario: Scenario,
        mode: ProcessMode,
        fence: Fence,
        ctx: DriverContext,
    ) -> Result<Box<dyn SessionUnderTest>, DriverError> {
        let rig = self.rig(scenario, mode);
        let driver = create_driver(&rig.factory, fence, launch(), ctx).await?;
        let (fake, server) = rig.last_server();
        let thread = Arc::new(Mutex::new(None));
        lock(&server.state).waiting.push_back(thread.clone());
        Ok(Box::new(CodexSessionUnderTest {
            driver,
            fake,
            server,
            thread,
            native: Mutex::default(),
        }))
    }
}

/// What this session's native side has done so far.
#[derive(Default)]
struct Native {
    /// Each dispatch's turn and op id, in order.
    prompts: Vec<(TurnRef, String)>,
    /// The turns the agent started itself.
    agent_turns: Vec<String>,
    /// The last terminal frame sent for each native turn.
    ends: Vec<(String, Value)>,
    half_streamed: Vec<ItemId>,
}

struct CodexSessionUnderTest {
    driver: Arc<dyn AgentDriver>,
    fake: FakeCodex,
    server: Arc<Server>,
    /// The session's thread, once `thread/start` named it.
    thread: Arc<Mutex<Option<String>>>,
    native: Mutex<Native>,
}

impl CodexSessionUnderTest {
    fn thread(&self) -> String {
        lock(&self.thread)
            .clone()
            .expect("the session's thread has started")
    }

    /// The native turn running `turn`: its dispatch's, else the agent's own.
    fn native_turn(&self, turn: &TurnRef) -> String {
        let native = lock(&self.native);
        let prompted = native
            .prompts
            .iter()
            .rev()
            .find(|(prompted, _)| prompted == turn)
            .map(|(_, op_id)| native_of(&self.thread(), op_id));
        prompted
            .or_else(|| native.agent_turns.last().cloned())
            .unwrap_or_else(|| panic!("no native turn runs {turn:?}"))
    }

    fn request(&self, method: &str, params: Value) {
        self.fake.request(self.server.next_request(), method, params);
    }

    /// Return once the driver has processed everything sent so far on the
    /// thread.
    async fn caught_up(&self) {
        let id = self.server.next_request();
        self.fake
            .request(id, SYNC, json!({ "threadId": self.thread() }));
        let answered = || {
            self.fake
                .seen()
                .iter()
                .any(|frame| frame["id"] == id && frame.get("method").is_none())
        };
        for _ in 0..1_000 {
            if answered() {
                return;
            }
            tokio::task::yield_now().await;
        }
        for _ in 0..50 {
            if answered() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the driver never caught up: {:#?}", self.fake.seen());
    }

    /// End `native` with `status` (and `error`), remembering the frame.
    fn end(&self, native: &str, status: &str, error: Value) {
        let mut turn = turn(native, status);
        turn["error"] = error;
        let frame = json!({
            "method": "turn/completed",
            "params": { "threadId": self.thread(), "turn": turn },
        });
        self.fake.send(&frame);
        let mut state = lock(&self.native);
        state.ends.retain(|(ended, _)| ended != native);
        state.ends.push((native.to_owned(), frame));
    }

    /// A tool call left running, a reasoning draft half-streamed, a
    /// turn-scoped approval and a question that outlives the turn.
    async fn work(&self, native: &str) {
        let thread = self.thread();
        let call = format!("{native}-call");
        item(
            &self.fake,
            "item/started",
            &thread,
            native,
            command(&call, "inProgress"),
        );
        self.request(
            "item/commandExecution/requestApproval",
            json!({
                "threadId": thread,
                "turnId": native,
                "itemId": call,
                "command": "cargo test",
                "cwd": "driver-contract-fixture",
            }),
        );
        self.request(
            "item/tool/requestUserInput",
            json!({
                "threadId": thread,
                "turnId": native,
                "itemId": format!("{native}-ask"),
                "questions": [{
                    "id": "q1",
                    "header": "Target",
                    "question": "Which crate?",
                    "isOther": false,
                    "isSecret": false,
                    "options": [{ "label": "codeg-acp", "description": "" }],
                }],
                "isBlocking": false,
                "autoResolutionMs": null,
            }),
        );
        let think = format!("{native}-think");
        let reasoning = json!({ "type": "reasoning", "id": think, "summary": [], "content": [] });
        item(&self.fake, "item/started", &thread, native, reasoning);
        self.fake.notify(
            "item/reasoning/textDelta",
            json!({
                "threadId": thread,
                "turnId": native,
                "itemId": think,
                "delta": "Reading the failing test",
                "contentIndex": 0,
            }),
        );
        let draft = history_id(
            SEGMENT,
            &thread,
            native,
            HistoryRef::Other { native_id: &think },
        );
        lock(&self.native).half_streamed.push(draft);
        self.caught_up().await;
    }

    /// A rejoin replay: output for a command whose start never came, then
    /// its completion, twice.
    async fn rejoin(&self, native: &str) {
        let thread = self.thread();
        let call = format!("{native}-rejoined");
        self.fake.notify(
            "item/commandExecution/outputDelta",
            json!({
                "threadId": thread,
                "turnId": native,
                "itemId": call,
                "delta": "test result: ok\n",
            }),
        );
        for _ in 0..2 {
            item(
                &self.fake,
                "item/completed",
                &thread,
                native,
                command(&call, "completed"),
            );
        }
        self.caught_up().await;
    }
}

#[async_trait]
impl SessionUnderTest for CodexSessionUnderTest {
    fn driver(&self) -> Arc<dyn AgentDriver> {
        Arc::clone(&self.driver)
    }

    fn declared(&self) -> SessionCapabilities {
        declared_caps()
    }

    fn prepare(&self, call: Call<'_>) {
        if let Call::Prompt(dispatch) = call {
            lock(&self.native)
                .prompts
                .push((dispatch.turn.clone(), dispatch.op_id.clone()));
        }
    }

    async fn beat(&self, beat: Beat) {
        match beat {
            Beat::Work(turn) => self.work(&self.native_turn(&turn)).await,
            Beat::End(turn, path) => {
                let native = self.native_turn(&turn);
                match path {
                    TurnEndPath::EndTurn => self.end(&native, "completed", Value::Null),
                    // The agent stops what it was doing, a prompt or its own.
                    TurnEndPath::Cancel | TurnEndPath::Superseded => {
                        self.end(&native, "interrupted", Value::Null)
                    }
                    TurnEndPath::Failure => {
                        let error = json!({
                            "message": "Internal server error",
                            "codexErrorInfo": null,
                            "additionalDetails": null,
                        });
                        self.end(&native, "failed", error)
                    }
                    TurnEndPath::ProcessExit => self.fake.exit(),
                }
            }
            Beat::RepeatEnd(turn) => {
                let native = self.native_turn(&turn);
                let frame = lock(&self.native)
                    .ends
                    .iter()
                    .find(|(ended, _)| *ended == native)
                    .map(|(_, frame)| frame.clone())
                    .unwrap_or_else(|| panic!("{turn:?} has no terminal frame to repeat"));
                self.fake.send(&frame);
            }
            Beat::AgentTurn => {
                let thread = self.thread();
                let native = {
                    let mut state = lock(&self.native);
                    let native = format!("{thread}-wake-{}", state.agent_turns.len() + 1);
                    state.agent_turns.push(native.clone());
                    native
                };
                self.fake.notify(
                    "turn/started",
                    json!({ "threadId": thread, "turn": turn(&native, "inProgress") }),
                );
            }
            Beat::Confirm(op_id, _) => {
                let thread = self.thread();
                echo(&self.fake, &thread, &native_of(&thread, &op_id), &op_id);
            }
            Beat::Aside => {
                self.request(
                    "mcpServer/elicitation/request",
                    json!({
                        "threadId": self.thread(),
                        "turnId": null,
                        "serverName": "fixture-mcp",
                        "mode": "form",
                        "message": "Allow fixture-mcp to read the workspace?",
                        "requestedSchema": { "type": "object", "properties": {} },
                        "_meta": null,
                    }),
                );
                self.caught_up().await;
            }
            Beat::Rejoin(turn) => self.rejoin(&self.native_turn(&turn)).await,
        }
    }

    /// The op id of every `turn/start` written for this session's thread.
    fn writes(&self) -> Vec<String> {
        let Some(thread) = lock(&self.thread).clone() else {
            return Vec::new();
        };
        self.fake
            .requests("turn/start")
            .iter()
            .filter(|frame| frame["params"]["threadId"] == thread.as_str())
            .filter_map(|frame| frame["params"]["clientUserMessageId"].as_str())
            .map(str::to_owned)
            .collect()
    }

    fn half_streamed(&self) -> Vec<ItemId> {
        lock(&self.native).half_streamed.clone()
    }
}
