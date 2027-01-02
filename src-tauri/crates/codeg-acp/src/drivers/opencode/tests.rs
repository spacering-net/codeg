//! The driver over a server the test plays ([`scripted`]), in every order of
//! answers and events that a real one may have. Time is paused, so waiting for
//! an event that never comes takes none.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;

use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, ContextUsage, CredentialBinding, FailureClass, InitialOption,
    InitialOptionOutcome, ItemBody, ItemStatus, OptionKind, RewindSupport, SessionPatch,
    StopReason, TurnId,
};
use futures::FutureExt;
use serde_json::{json, Value};
use tokio::task::JoinHandle;

use super::client::ApiError;
use super::events::{Inbound, Standing};
use super::scripted::{ScriptedApi, ScriptedServer, ScriptedStarter};
use super::server::{ExitReport, StartError};
use super::*;
use crate::acp::opencode_source::NO_MODELS;
use crate::driver::fake::{FakeHost, FakeTurnCall};
use crate::driver::shell::SessionTarget;
use crate::driver::{create_driver, DispatchUpdate, McpServer, OneShot, TrustDecision, TurnRef};
use crate::drivers::{CODEG_MCP_AUTO_ALLOWED, CODEG_MCP_SERVER};

const FENCE: Fence = Fence(3);

fn launch() -> ResolvedLaunch {
    ResolvedLaunch {
        instance: AgentInstanceId::default_for(AgentType::OpenCode),
        program: PathBuf::from("opencode"),
        args: Vec::new(),
        env_set: BTreeMap::from([("SET".to_owned(), "1".to_owned())]),
        env_remove: vec!["GONE".to_owned()],
        home: BTreeMap::new(),
        credential_binding: CredentialBinding::new("open_code:fixture"),
        provider_binding: None,
    }
}

fn opening() -> OpenSession {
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

fn codeg_mcp() -> McpServer {
    McpServer::Stdio {
        name: CODEG_MCP_SERVER.to_owned(),
        command: PathBuf::from("codeg-mcp"),
        args: Vec::new(),
        env: BTreeMap::new(),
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

fn turn(turn_id: &str) -> TurnRef {
    TurnRef {
        turn_id: TurnId::new(turn_id),
        attempt: 1,
    }
}

fn unclear() -> ApiError {
    ApiError::Unclear("the connection was reset".to_owned())
}

fn refused(status: u16, tag: &str, message: &str) -> ApiError {
    ApiError::refused(status, &json!({ "_tag": tag, "message": message }).to_string())
}

/// Two exchanges.
fn two_turns() -> Value {
    let answer = |id: &str, text: &str| {
        json!({
            "id": id, "type": "assistant", "agent": "build", "finish": "stop",
            "model": { "providerID": "p", "id": "m" },
            "content": [{ "type": "text", "text": text }], "time": { "created": 1 },
        })
    };
    let user = |id: &str, text: &str| {
        json!({ "id": id, "type": "user", "text": text, "time": { "created": 1 } })
    };
    let idle = |id: &str| {
        json!({ "id": id, "type": "idle", "outcome": "succeeded", "time": { "created": 1 } })
    };
    json!({
        "data": [
            user("msg_1", "one"), answer("msg_2", "1"), idle("msg_3"),
            user("msg_4", "two"), answer("msg_5", "2"), idle("msg_6"),
        ],
    })
}

/// A driver and the server it runs on.
struct Play {
    server: Arc<ScriptedServer>,
    host: Arc<FakeHost>,
    driver: Arc<dyn AgentDriver>,
    /// The session that is open.
    session: Mutex<String>,
    /// How many events there were.
    seq: AtomicU64,
}

impl Play {
    async fn new() -> Self {
        let starter = ScriptedStarter::new();
        let server = Arc::clone(&starter.server);
        let host = FakeHost::new(FENCE);
        let factory = OpenCodeFactory::with_starter(Arc::new(starter));
        let driver = create_driver(&factory, FENCE, launch(), host.context()).await.unwrap();
        Self {
            server,
            host,
            driver,
            session: Mutex::default(),
            seq: AtomicU64::new(0),
        }
    }

    /// One with a new session open.
    async fn opened() -> Self {
        let play = Self::new().await;
        play.open(opening()).await;
        play
    }

    /// One with the session `ses_a` open, which was there before.
    async fn resumed(info: Value) -> Self {
        let play = Self::new().await;
        play.resume(info, opening()).await.unwrap();
        play
    }

    fn api(&self) -> &ScriptedApi {
        &self.server.api
    }

    /// The folder has the models `p/m`, with two efforts, and `p/n`, and two
    /// modes.
    fn offers(&self) {
        let limit = json!({ "context": 1000, "output": 100 });
        let efforts = json!([{ "id": "low" }, { "id": "high" }]);
        self.api().answer(
            "models",
            json!([
                {
                    "id": "m", "providerID": "p", "name": "M", "limit": limit,
                    "variants": efforts,
                },
                { "id": "n", "providerID": "p", "name": "N", "limit": limit },
            ]),
        );
        self.api().answer(
            "agents",
            json!([
                { "id": "build", "name": "Build", "mode": "primary" },
                { "id": "plan", "name": "Plan", "mode": "primary" },
                { "id": "explore", "name": "Explore", "mode": "subagent" },
            ]),
        );
    }

    async fn open(&self, open: OpenSession) -> SessionOpened {
        self.offers();
        let opened = self.driver.new_session(FENCE, open).await.unwrap();
        *lock(&self.session) = opened.session_id.clone();
        opened
    }

    async fn resume(
        &self,
        mut info: Value,
        open: OpenSession,
    ) -> Result<SessionOpened, DriverError> {
        if info["id"].is_null() {
            info["id"] = json!("ses_a");
        }
        let session = info["id"].as_str().unwrap().to_owned();
        if info["location"].is_null() {
            info["location"] = json!({ "directory": "/project" });
        }
        // Looked up, and looked at again once it is open.
        self.api().answer("session", info.clone());
        self.api().answer("session", info);
        self.offers();
        *lock(&self.session) = session.clone();
        let resume = ResumeSession {
            session_id: session,
            store: None,
            open,
        };
        self.driver.resume_session(FENCE, resume).await
    }

    fn session(&self) -> String {
        lock(&self.session).clone()
    }

    /// Asked next, OpenCode says that a rewind to before the message `staged` is
    /// staged in the session, or none.
    fn stands(&self, staged: Option<&str>) {
        let mut info = json!({ "id": self.session(), "location": { "directory": "/project" } });
        if let Some(message) = staged {
            info["revert"] = json!({ "messageID": message, "snapshot": "tree" });
        }
        self.api().answer("session", info);
    }

    /// The frame of the `seq`th event, about the session.
    fn frame(&self, seq: u64, kind: &str, mut data: Value) -> Value {
        let session = self.session();
        data["sessionID"] = json!(session);
        json!({
            "id": format!("evt_{seq:04}"),
            "created": seq,
            "type": kind,
            "data": data,
            "durable": { "aggregateID": session, "seq": seq },
        })
    }

    /// OpenCode's next event is `kind`.
    fn says(&self, kind: &str, data: Value) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        assert!(self.server.event(self.frame(seq, kind, data)));
    }

    fn enqueued(&self, id: &str, text: &str) {
        let item = json!({ "type": "user", "delivery": "steer", "payload": { "text": text } });
        self.says("session.inbox.enqueued", json!({ "inboxID": id, "item": item }));
    }

    /// What a goal goes on with is in the inbox, as the message `id`.
    fn round_enqueued(&self, id: &str) {
        let payload = json!({
            "text": "The user resumed the goal.",
            "metadata": { "source": "goal", "goalID": "goal_1" },
        });
        let item = json!({ "type": "synthetic", "delivery": "steer", "payload": payload });
        self.says("session.inbox.enqueued", json!({ "inboxID": id, "item": item }));
    }

    fn delivered(&self, id: &str) {
        self.says("session.inbox.delivered", json!({ "inboxID": id }));
    }

    fn cancelled(&self, id: &str) {
        self.says("session.inbox.cancelled", json!({ "inboxID": id }));
    }

    fn starts(&self) {
        self.says("session.execution.started", json!({}));
    }

    fn succeeds(&self) {
        self.says("session.execution.succeeded", json!({}));
    }

    fn step_starts(&self, id: &str) {
        let model = json!({ "providerID": "p", "id": "m" });
        self.says(
            "session.step.started",
            json!({ "assistantMessageID": id, "agent": "build", "model": model, "started": 1 }),
        );
    }

    fn step_ends(&self, id: &str, finish: &str) {
        let tokens = json!({ "input": 100, "output": 20 });
        self.says(
            "session.step.ended",
            json!({ "assistantMessageID": id, "finish": finish, "tokens": tokens }),
        );
    }

    /// `session.tool.<what>` of the call `call`, in the message `msg_<call>`.
    fn tool(&self, call: &str, what: &str, mut data: Value) {
        data["assistantMessageID"] = json!(format!("msg_{call}"));
        data["id"] = json!(call);
        self.says(&format!("session.tool.{what}"), data);
    }

    /// The agent runs a command, in the shell `shell`.
    fn runs_command(&self, call: &str, shell: &str) {
        self.step_starts(&format!("msg_{call}"));
        self.tool(call, "input.started", json!({ "name": "shell" }));
        self.tool(call, "called", json!({ "input": { "command": "make" } }));
        self.tool(call, "progress", json!({ "metadata": { "shellID": shell } }));
    }

    /// The stream runs again after a break, with these messages of the session
    /// since.
    fn caught_up(&self, rows: Value) {
        let standing = Standing {
            messages: vec![(self.session(), serde_json::from_value(rows).unwrap())],
            ..Standing::default()
        };
        self.server.say(Inbound::Lost {
            reason: "no heartbeat".to_owned(),
        });
        self.server.say(Inbound::CaughtUp(Box::new(standing)));
    }

    /// Send `text`, for the outcome.
    fn send(&self, op_id: &str, turn_id: &str, text: &str) -> JoinHandle<DispatchOutcome> {
        let driver = Arc::clone(&self.driver);
        let dispatch = dispatch(op_id, turn_id, text);
        tokio::spawn(async move { driver.prompt(FENCE, dispatch).await })
    }

    /// The same, and the id the message went out under.
    async fn sent(
        &self,
        op_id: &str,
        turn_id: &str,
        text: &str,
    ) -> (JoinHandle<DispatchOutcome>, String) {
        let before = self.api().calls_of("prompt").len();
        let sending = self.send(op_id, turn_id, text);
        let call = self.api().called("prompt", before + 1).await;
        let id = call["prompt"]["id"].as_str().unwrap().to_owned();
        (sending, id)
    }

    /// Send a message an execution takes up, and leave that running: its id.
    async fn run(&self, op_id: &str, turn_id: &str) -> String {
        let (sending, id) = self.sent(op_id, turn_id, "hello").await;
        self.enqueued(&id, "hello");
        self.starts();
        self.delivered(&id);
        assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
        id
    }

    fn cancel(&self) -> JoinHandle<Result<(), DriverError>> {
        let driver = Arc::clone(&self.driver);
        tokio::spawn(async move { driver.cancel(FENCE).await })
    }

    /// The user has the goal go on.
    fn resume_goal(&self) -> JoinHandle<Result<(), DriverError>> {
        let driver = Arc::clone(&self.driver);
        tokio::spawn(async move { driver.goals().unwrap().goal(FENCE, GoalAction::Resume).await })
    }

    fn close(&self) -> JoinHandle<Result<(), DriverError>> {
        let driver = Arc::clone(&self.driver);
        tokio::spawn(async move { driver.close(FENCE).await })
    }

    /// Let the driver take in what was said.
    async fn read(&self) {
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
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

    fn events(&self) -> Vec<AgentEvent> {
        self.host.log().events
    }

    /// The last thing told of the session that `told` reads.
    fn patch<T>(&self, told: impl Fn(SessionPatch) -> Option<T>) -> Option<T> {
        self.events().into_iter().rev().find_map(|event| match event {
            AgentEvent::SessionPatch { patch } => told(*patch),
            _ => None,
        })
    }

    /// The notices and the answers Codeg gave itself.
    fn told(&self) -> Vec<String> {
        let texts = self.events().into_iter().filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } => match item.body {
                ItemBody::Notice { text, .. } | ItemBody::AssistantText { text } => Some(text),
                _ => None,
            },
            _ => None,
        });
        texts.collect()
    }

    /// The items the conversation was cut at.
    fn cuts(&self) -> Vec<String> {
        let cuts = self.events().into_iter().filter_map(|event| match event {
            AgentEvent::ThreadTruncate { item_id } => Some(item_id.as_str().to_owned()),
            _ => None,
        });
        cuts.collect()
    }

    /// What was told of the output of commands that run.
    fn written(&self) -> Vec<String> {
        let texts = self.events().into_iter().filter_map(|event| match event {
            AgentEvent::ItemAppendOutput { text, .. } => Some(text),
            _ => None,
        });
        texts.collect()
    }

    /// From here on no command's output is asked for.
    async fn reads_no_output(&self) {
        let asked = self.api().calls_of("shell_output").len();
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(self.api().calls_of("shell_output").len(), asked);
    }

    fn item(&self, message: &str) -> ItemId {
        ItemId::new(format!("s0:opencode:{}:{message}", self.session()))
    }

    async fn steer(&self, op_id: &str, text: &str) -> Result<SteerOutcome, DriverError> {
        let steering = self.driver.steering().unwrap();
        steering.steer(FENCE, dispatch(op_id, "t1", text)).await
    }

    async fn fork(&self, message: &str) -> Result<Forked, DriverError> {
        let forking = self.driver.forking().unwrap();
        forking.fork(FENCE, Some(self.item(message))).await
    }

    async fn rewind(&self, message: &str, files: bool) -> Result<(), DriverError> {
        let rewinding = self.driver.rewinding().unwrap();
        rewinding.rewind(FENCE, self.item(message), files).await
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

// -- opening

#[tokio::test]
async fn a_driver_can_be_made_for_all_the_catalog_promises() {
    let play = Play::new().await;
    let driver = &play.driver;
    assert_eq!(driver.initialize(FENCE).await.unwrap().capabilities, declared_caps());
    let stale = driver.close(Fence(2)).await;
    assert!(matches!(stale, Err(DriverError::StaleFence { .. })));
    driver.close(FENCE).await.unwrap();
    let late = driver.new_session(FENCE, opening()).await;
    assert!(matches!(late, Err(DriverError::Closed)));
}

#[tokio::test]
async fn snapshots_are_kept_in_a_git_repository_that_has_them_on() {
    let (api, at) = (ScriptedApi::new(), LocationRef::new("/project"));
    assert_eq!(keeps_snapshots(&api, &at).await, Ok(true));

    let off = json!([{ "type": "document", "info": { "snapshots": false } }]);
    api.answer("config", off);
    assert_eq!(keeps_snapshots(&api, &at).await, Ok(false));

    for elsewhere in [
        json!({ "branch": {} }),
        json!({ "provider": "hg", "branch": {} }),
    ] {
        api.answer("vcs", elsewhere);
        assert_eq!(keeps_snapshots(&api, &at).await, Ok(false));
    }
}

#[tokio::test(start_paused = true)]
async fn a_new_session_opens_on_what_the_user_chose() {
    let play = Play::new().await;
    play.api().answer("vcs", json!({ "branch": {} }));
    let option = |id: &str, value: &str| InitialOption {
        id: id.to_owned(),
        value: OptionValue::String(value.to_owned()),
    };
    let opened = play
        .open(OpenSession {
            mcp_servers: vec![codeg_mcp()],
            initial_options: vec![
                option("model", "p/m"),
                option("effort", "high"),
                option("mode", "plan"),
                option("mode", "explore"),
            ],
            instructions: Some("Be brief".to_owned()),
            ..opening()
        })
        .await;

    let created = play.api().called("create_session", 1).await;
    let session = &created["session"];
    assert_eq!(session["id"], opened.session_id.as_str());
    assert_eq!(session["location"], json!({ "directory": "/project" }));
    assert_eq!(session["agent"], "plan");
    assert_eq!(session["model"], json!({ "providerID": "p", "id": "m", "variant": "high" }));
    let allowed = session["permissions"].as_array().unwrap();
    assert_eq!(allowed.len(), CODEG_MCP_AUTO_ALLOWED.len());
    assert_eq!(
        allowed[0],
        json!({
            "action": format!("codeg-mcp_{}", CODEG_MCP_AUTO_ALLOWED[0]),
            "resource": "*", "effect": "allow",
        })
    );
    let instructions = play.api().called("set_instructions", 1).await;
    assert_eq!(instructions["text"], "Be brief");

    let ids: Vec<&str> = opened.options.iter().map(|option| option.id.as_str()).collect();
    assert_eq!(ids, ["model", "effort", "mode"]);
    let outcomes = opened.initial_options.iter().map(|option| option.outcome);
    let (confirmed, not) = (InitialOptionOutcome::Confirmed, InitialOptionOutcome::NotExecuted);
    assert_eq!(outcomes.collect::<Vec<_>>(), [confirmed, confirmed, confirmed, not]);
    assert!(opened.capabilities.rewind <= RewindSupport::Conversation, "no repository");

    let launched = play.server.launches().remove(0);
    assert_eq!(launched.current_dir, Some(PathBuf::from("/project")));
    let env = |name: &str, value: &str| (name.to_owned(), value.to_owned());
    assert_eq!(launched.env, [env("GONE", ""), env("SET", "1")]);
    let at = LocationRef::new("/project");
    assert_eq!(play.server.followed(), [(opened.session_id, at)]);

    let twice = play.driver.new_session(FENCE, opening()).await;
    assert_eq!(failure(twice.unwrap_err()).class, FailureClass::Request);
}

#[tokio::test(start_paused = true)]
async fn an_opening_that_fails_leaves_no_server_and_can_be_tried_again() {
    let play = Play::new().await;
    play.server.refuse(StartError::TimedOut);
    let error = play.driver.new_session(FENCE, opening()).await.unwrap_err();
    assert_eq!(failure(error).class, FailureClass::Transport);

    // Its plugins are loaded, and there is no model.
    let error = play.driver.new_session(FENCE, opening()).await.unwrap_err();
    assert_eq!(failure(error).message, NO_MODELS);
    assert_eq!(play.server.ended(), (1, 0));
    assert!(play.api().calls_of("create_session").is_empty());

    play.open(opening()).await;
    play.run("a", "t1").await;
}

#[tokio::test(start_paused = true)]
async fn an_opening_waits_for_the_plugins_as_long_as_a_busy_computer_takes() {
    let play = Play::new().await;
    // One look every 100 ms: 40 s of them.
    for _ in 0..400 {
        play.api().answer("plugins", json!([]));
    }
    play.open(opening()).await;
    let names = play.api().names();
    let looks = names.iter().take_while(|name| **name != "models");
    assert_eq!(looks.filter(|name| **name == "plugins").count(), 401);

    // Never loaded, they are what is the matter, not the provider's models.
    let play = Play::new().await;
    for _ in 0..1000 {
        play.api().answer("plugins", json!([]));
    }
    let error = play.driver.new_session(FENCE, opening()).await.unwrap_err();
    let failure = failure(error);
    assert!(failure.message.contains("loading its plugins"), "{}", failure.message);
    assert_eq!(failure.native_code, None);
}

#[tokio::test(start_paused = true)]
async fn a_session_goes_on_where_it_was_whoever_made_it() {
    let play = Play::new().await;
    let gone = refused(404, "SessionNotFoundError", "Session not found");
    play.api().fail("session", gone);
    let resume = ResumeSession {
        session_id: "ses_b".to_owned(),
        store: None,
        open: opening(),
    };
    let error = play.driver.resume_session(FENCE, resume).await.unwrap_err();
    let code = failure(error).native_code;
    assert_eq!(code.as_deref(), Some(SessionTarget::NOT_FOUND));

    let info = json!({
        "location": { "directory": "/project/sub" }, "projectID": "project", "title": "Tidy up",
        "agent": "build", "model": { "providerID": "p", "id": "m" },
    });
    let other = InitialOption {
        id: "model".to_owned(),
        value: OptionValue::String("p/n".to_owned()),
    };
    let open = OpenSession {
        initial_options: vec![other],
        ..opening()
    };
    let opened = play.resume(info, open).await.unwrap();
    assert_eq!(opened.session_id, "ses_a");
    let model = play.api().called("select_model", 1).await;
    assert_eq!(model["model"], json!({ "providerID": "p", "id": "n" }));
    assert!(play.api().calls_of("select_agent").is_empty(), "it has that mode");
    assert!(play.api().calls_of("create_session").is_empty());
    let at = LocationRef::new("/project/sub");
    assert_eq!(play.server.followed(), [("ses_a".to_owned(), at)]);

    play.says("session.renamed", json!({ "title": "Tidy up" }));
    play.read().await;
    assert_eq!(play.patch(|patch| patch.title), None, "that is no news");
}

/// One that ran on a source's provider, which this launch doesn't have.
#[tokio::test(start_paused = true)]
async fn a_session_whose_model_is_gone_goes_on_with_the_default_one() {
    let play = Play::new().await;
    // Its model could still turn up, so the folder is asked for a while.
    for _ in 0..100 {
        play.offers();
    }
    let info = json!({ "agent": "build", "model": { "providerID": "codeg-1", "id": "m" } });
    let open = OpenSession {
        initial_options: vec![InitialOption {
            id: "model".to_owned(),
            value: OptionValue::String("codeg-1/m".to_owned()),
        }],
        ..opening()
    };
    let opened = play.resume(info, open).await.unwrap();
    let model = play.api().called("select_model", 1).await;
    assert_eq!(model["model"], json!({ "providerID": "p", "id": "m" }));
    // Who insists on that model is told that it isn't on it.
    assert_eq!(opened.initial_options[0].outcome, InitialOptionOutcome::NotExecuted);
    let OptionKind::Select { value, choices } = &opened.options[0].kind else {
        panic!("not a list: {:?}", opened.options[0]);
    };
    assert_eq!((value.as_deref(), choices.len()), (Some("p/m"), 2));
}

#[tokio::test(start_paused = true)]
async fn a_session_with_nothing_to_run_on_opens_but_takes_no_message() {
    let play = Play::new().await;
    let info = json!({
        "id": "ses_a", "location": { "directory": "/project" },
        "agent": "build", "model": { "providerID": "codeg-1", "id": "m" },
    });
    let open = OpenSession {
        initial_options: vec![InitialOption {
            id: "model".to_owned(),
            value: OptionValue::String("codeg-1/m".to_owned()),
        }],
        ..opening()
    };
    // The models are gone from the second look on.
    let opened = play.resume(info.clone(), open).await.unwrap();
    assert_eq!(opened.initial_options[0].outcome, InitialOptionOutcome::NotExecuted);
    let OptionKind::Select { value, choices } = &opened.options[0].kind else {
        panic!("not a list: {:?}", opened.options[0]);
    };
    assert_eq!((value, choices.len()), (&None, 0));
    match play.send("a", "t1", "hello").await.unwrap() {
        DispatchOutcome::Rejected { failure } => assert_eq!(failure.message, NO_MODELS),
        outcome => panic!("it was sent: {outcome:?}"),
    }
    assert!(play.api().calls_of("prompt").is_empty());

    // There are some again.
    play.api().answer("session", info);
    play.offers();
    play.run("b", "t2").await;
    let model = &play.api().calls_of("select_model")[0]["model"];
    assert_eq!(*model, json!({ "providerID": "p", "id": "m" }));
    assert!(play.patch(|patch| patch.options).is_some());
}

#[tokio::test(start_paused = true)]
async fn a_session_keeps_a_model_that_turns_up_late() {
    let play = Play::new().await;
    play.api().answer("models", json!([{ "id": "n", "providerID": "p", "name": "N" }]));
    play.api().answer("agents", json!([]));
    let info = json!({ "agent": "build", "model": { "providerID": "p", "id": "m" } });
    play.resume(info, opening()).await.unwrap();
    assert!(play.api().calls_of("select_model").is_empty());
    assert_eq!(play.api().calls_of("models").len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_session_of_an_unrelated_folder_isnt_opened() {
    // Folders in no project are all in the global one.
    for (its, asked) in [("other", "project"), ("global", "global")] {
        let play = Play::new().await;
        play.api().answer("project", json!(asked));
        let info = json!({ "location": { "directory": "/elsewhere" }, "projectID": its });
        let error = play.resume(info, opening()).await.unwrap_err();
        let message = failure(error).message;
        assert!(message.contains("/elsewhere") && message.contains("/project"), "{message}");
        assert_eq!(play.api().names(), ["session", "project"], "nothing is read there");
        assert_eq!(play.server.ended(), (1, 0));
    }
}

#[tokio::test(start_paused = true)]
async fn a_session_that_runs_as_it_opens_is_in_a_turn_of_the_agents() {
    let play = Play::new().await;
    play.api().answer("active_sessions", json!(["ses_a"]));
    play.resume(json!({}), opening()).await.unwrap();
    let agents = FakeTurnCall::AgentTurnStarted(turn("agent-turn-1"));
    assert_eq!(play.host.log().turns, [agents]);
    play.succeeds();
    play.read().await;
    assert_eq!(play.ends(), [ended("agent-turn-1", StopReason::EndTurn)]);
}

#[tokio::test(start_paused = true)]
async fn loading_shows_the_goals_cards_again_and_resuming_doesnt() {
    let notice = json!({
        "id": "msg_1", "type": "synthetic", "text": "Go on",
        "metadata": { "source": "goal", "goalID": "goal_1" }, "time": { "created": 1 },
    });
    let goal = json!({
        "id": "goal_1", "objective": "Ship it", "status": "paused", "rounds": 1, "maxRounds": 9,
    });
    for replay in [true, false] {
        let play = Play::new().await;
        play.api().answer("messages", json!({ "data": [notice] }));
        play.api().answer("goal", goal.clone());
        if replay {
            play.offers();
            let resume = ResumeSession {
                session_id: "ses_a".to_owned(),
                store: None,
                open: opening(),
            };
            play.driver.load_session(FENCE, resume).await.unwrap();
        } else {
            play.resume(json!({}), opening()).await.unwrap();
        }
        let card = |event: &AgentEvent| matches!(event, AgentEvent::ItemUpsert { .. });
        assert_eq!(play.events().iter().any(card), replay);
        assert_eq!(play.host.log().goal_runs, [false]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_message_waits_for_codegs_mcp_servers_which_come_back_with_the_folder() {
    let play = Play::new().await;
    let server = |status: Value| json!([{ "name": CODEG_MCP_SERVER, "status": status }]);
    play.api().answer("mcp_servers", server(json!({ "status": "pending" })));
    let missing = json!({ "status": "failed", "error": "no such file" });
    play.api().answer("mcp_servers", server(missing));
    let with_mcp = OpenSession {
        mcp_servers: vec![codeg_mcp()],
        ..opening()
    };
    play.open(with_mcp).await;
    play.run("a", "t1").await;
    let asked = play.api().names();
    let place = |name: &str| asked.iter().rposition(|asked| *asked == name);
    assert!(place("mcp_servers") < place("prompt"));
    let told = play.told();
    assert_eq!(told.len(), 1);
    assert!(told[0].ends_with("codeg-mcp: no such file"));
    play.succeeds();
    play.read().await;

    play.run("b", "t2").await;
    assert_eq!(play.api().calls_of("add_mcp_server").len(), 1, "it is there");
    play.succeeds();
    play.server.event(json!({
        "id": "evt_x", "type": "location.shutdown", "data": {},
        "location": { "directory": "/project" },
    }));
    play.read().await;
    play.run("c", "t3").await;
    assert_eq!(play.api().calls_of("add_mcp_server").len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_rewind_left_staged_is_cleared_when_it_is_codegs_and_shown_when_it_isnt() {
    let staged = json!({ "id": "ses_left", "revert": { "messageID": "msg_9" } });
    let play = Play::resumed(staged.clone()).await;
    assert_eq!(play.told(), [rewind::ELSEWHERE]);
    assert!(play.api().calls_of("clear_revert").is_empty(), "it isn't Codeg's to undo");

    rewind::note("ses_left", "msg_9");
    let play = Play::resumed(staged).await;
    assert!(play.told().is_empty());
    assert_eq!(play.api().calls_of("clear_revert").len(), 1);
    play.run("a", "t1").await;
    assert_eq!(play.api().calls_of("clear_revert").len(), 1);
    assert!(!rewind::is_ours("ses_left", "msg_9"));
}

#[tokio::test(start_paused = true)]
async fn a_rewind_decided_while_the_session_was_closed_is_codegs_no_longer() {
    let play = Play::opened().await;
    play.api().answer("messages", two_turns());
    play.stands(None);
    // It is staged, and nobody says so.
    play.api().fail("session", unclear());
    play.rewind("msg_4", false).await.unwrap_err();
    play.close().await.unwrap().unwrap();
    assert!(rewind::is_ours(&play.session(), "msg_4"));

    // It was undone there, and is staged again once the session is open.
    let play = Play::resumed(json!({ "id": play.session() })).await;
    play.stands(Some("msg_4"));
    let outcome = play.send("a", "t1", "hello").await.unwrap();
    assert!(matches!(outcome, DispatchOutcome::Rejected { .. }));
    assert_eq!(play.told(), [rewind::ELSEWHERE]);
    assert!(play.api().calls_of("clear_revert").is_empty(), "it isn't Codeg's to undo");
}

#[tokio::test(start_paused = true)]
async fn a_rewind_staged_elsewhere_meanwhile_is_decided_before_anything_else() {
    let play = Play::opened().await;
    play.run("a", "t1").await;
    play.succeeds();
    play.read().await;

    // No event told of it.
    play.stands(Some("msg_1"));
    let outcome = play.send("b", "t2", "hello").await.unwrap();
    let DispatchOutcome::Rejected { failure: why } = outcome else {
        panic!("OpenCode would commit the rewind");
    };
    assert_eq!(why.message, rewind::ELSEWHERE);
    play.stands(Some("msg_1"));
    let error = play.rewind("msg_4", false).await.unwrap_err();
    assert_eq!(failure(error).message, rewind::ELSEWHERE);
    assert_eq!(play.told(), [rewind::ELSEWHERE], "once is enough");
    assert_eq!(play.api().calls_of("prompt").len(), 1);
    for name in ["stage_revert", "commit_revert", "clear_revert"] {
        assert!(play.api().calls_of(name).is_empty(), "{name}");
    }

    // It was undone there.
    play.run("c", "t3").await;
}

// -- turns

#[tokio::test(start_paused = true)]
async fn an_execution_is_a_turn_and_ends_as_its_last_step_did() {
    let play = Play::opened().await;
    let ends = [
        ("t1", "stop", StopReason::EndTurn),
        ("t2", "length", StopReason::MaxTokens),
        ("t3", "content-filter", StopReason::Refusal),
    ];
    for (turn_id, finish, _) in ends {
        play.run(turn_id, turn_id).await;
        play.step_starts(&format!("msg_{turn_id}"));
        play.step_ends(&format!("msg_{turn_id}"), finish);
        play.succeeds();
        play.read().await;
    }
    assert_eq!(play.ends(), ends.map(|(turn_id, _, why)| ended(turn_id, why)));
    let sent = &play.api().calls_of("prompt")[0]["prompt"];
    assert_eq!((&sent["text"], &sent["delivery"]), (&json!("hello"), &json!("steer")));

    let full = ContextUsage {
        used: 120,
        size: 1000,
    };
    assert_eq!(play.patch(|patch| patch.context_usage), Some(full));
}

#[tokio::test(start_paused = true)]
async fn a_failed_execution_says_why_and_a_retry_is_no_failure() {
    let play = Play::opened().await;
    play.run("a", "t1").await;
    play.step_starts("msg_s1");
    let busy = json!({ "type": "provider.rate-limit", "message": "Slow down" });
    play.says(
        "session.retry.scheduled",
        json!({ "assistantMessageID": "msg_s1", "attempt": 2, "at": 1000, "error": busy }),
    );
    play.read().await;
    let retry = play.patch(|patch| patch.retry).flatten().unwrap();
    assert_eq!((retry.attempt, retry.message.as_deref()), (Some(2), Some("Slow down")));
    assert!(play.ends().is_empty());

    play.step_starts("msg_s1");
    play.read().await;
    assert_eq!(play.patch(|patch| patch.retry), Some(None));
    let used_up = json!({ "type": "provider.quota", "message": "Used up" });
    play.says("session.execution.failed", json!({ "error": used_up }));
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::Error)]);
    let failure = play.failure().unwrap();
    assert_eq!(failure.class, FailureClass::UsageLimit);
    assert_eq!(failure.limit.unwrap().provider, "p");
}

#[tokio::test(start_paused = true)]
async fn events_may_come_before_the_answer() {
    let play = Play::opened().await;
    let _trying = play.api().hold("prompt");
    let (sending, id) = play.sent("a", "t1", "hello").await;
    play.enqueued(&id, "hello");
    play.starts();
    play.delivered(&id);
    play.succeeds();
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
    assert_eq!(play.ends().len(), 1);
    assert_eq!(play.host.log().turns.len(), 1, "no turn of the agent's, and no update");
}

#[tokio::test(start_paused = true)]
async fn a_delivery_after_the_answer_is_told_once() {
    let play = Play::opened().await;
    play.run("a", "t1").await;
    let (sending, id) = play.sent("b", "t2", "next").await;
    play.enqueued(&id, "next");
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);
    play.delivered(&id);
    play.delivered(&id);
    play.read().await;
    let update = DispatchUpdate {
        op_id: "b".to_owned(),
        turn: turn("t2"),
        outcome: DispatchOutcome::Accepted,
    };
    assert_eq!(play.host.log().turns, [FakeTurnCall::DispatchUpdate(update)]);
}

#[tokio::test(start_paused = true)]
async fn a_message_whose_answer_got_lost_is_looked_for_and_never_sent_again() {
    let play = Play::opened().await;
    play.api().fail("prompt", unclear());
    play.run("a", "t1").await;
    play.succeeds();
    play.read().await;

    // Nobody knows of this one, until the agent has it after all.
    play.api().fail("prompt", unclear());
    let (sending, id) = play.sent("b", "t2", "hello").await;
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Unknown);
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(play.api().calls_of("prompt").len(), 2);
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)], "the turn is left open");
    play.enqueued(&id, "hello");
    play.starts();
    play.delivered(&id);
    play.succeeds();
    play.read().await;
    assert_eq!(play.ends()[1..], [ended("t2", StopReason::EndTurn)]);
}

#[tokio::test(start_paused = true)]
async fn a_message_nothing_takes_up_is_taken_out_of_the_inbox() {
    let play = Play::opened().await;
    play.api().fail("prompt", unclear());
    let (sending, id) = play.sent("a", "t1", "hello").await;
    let waits = json!({
        "id": id, "sessionID": play.session(), "type": "user", "delivery": "steer",
        "payload": { "text": "hello" },
    });
    play.api().answer("inbox", json!([waits]));
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);
    assert!(play.ends().is_empty());

    assert_eq!(play.api().called("cancel_inbox", 1).await["id"], id.as_str());
    play.cancelled(&id);
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
}

#[tokio::test(start_paused = true)]
async fn a_message_that_ran_while_the_stream_was_away_ends_as_it_did() {
    let play = Play::opened().await;
    let (sending, id) = play.sent("a", "t1", "hello").await;
    let rows = json!([
        { "id": id, "type": "user", "text": "hello", "time": { "created": 1 } },
        {
            "id": "msg_s1", "type": "assistant", "agent": "build", "finish": "stop",
            "model": { "providerID": "p", "id": "m" }, "content": [], "time": { "created": 2 },
        },
        { "id": "msg_0005", "type": "idle", "outcome": "succeeded", "time": { "created": 5 } },
    ]);
    play.api().answer("messages", json!({ "data": rows }));
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);
    tokio::time::sleep(Duration::from_secs(20)).await;
    // The session is idle, and OpenCode has nothing against taking it out.
    assert_eq!(play.api().calls_of("cancel_inbox").len(), 1);
    assert!(play.ends().is_empty(), "how it went is still to be told");
    play.caught_up(rows);
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);
    let agents = |call: &FakeTurnCall| matches!(call, FakeTurnCall::AgentTurnStarted(_));
    assert!(!play.host.log().turns.iter().any(agents));
}

#[tokio::test(start_paused = true)]
async fn a_refused_message_is_rejected_and_opens_nothing() {
    let play = Play::opened().await;
    play.api().fail("prompt", refused(400, "InvalidRequestError", "File is too large"));
    let DispatchOutcome::Rejected { failure } = play.send("a", "t1", "hello").await.unwrap() else {
        panic!("it was refused");
    };
    assert_eq!(failure.message, "File is too large");
    let stale = play.driver.prompt(Fence(1), dispatch("b", "t1", "hello")).await;
    assert!(matches!(stale, DispatchOutcome::Rejected { .. }));
    assert_eq!(play.api().calls_of("prompt").len(), 1);
    assert!(play.host.log().turns.is_empty());
    play.run("c", "t2").await;
}

#[tokio::test(start_paused = true)]
async fn an_execution_that_fails_before_its_prompt_ends_the_prompts_turn() {
    let play = Play::opened().await;
    let (sending, id) = play.sent("a", "t1", "hello").await;
    play.enqueued(&id, "hello");
    play.starts();
    let error = json!({ "type": "provider.no-route", "message": "No such model" });
    play.says("session.execution.failed", json!({ "error": error }));
    play.api().called("cancel_inbox", 1).await;
    assert!(play.ends().is_empty(), "OpenCode still has the prompt");
    play.cancelled(&id);
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);
    assert_eq!(play.ends(), [ended("t1", StopReason::Error)]);
    assert_eq!(play.failure().unwrap().message, "No such model");
}

#[tokio::test(start_paused = true)]
async fn an_execution_nobody_asked_for_is_a_turn_of_the_agents() {
    let play = Play::opened().await;
    play.starts();
    play.read().await;
    let agents = FakeTurnCall::AgentTurnStarted(turn("agent-turn-1"));
    assert_eq!(play.host.log().turns, [agents]);
    play.step_starts("msg_s1");
    play.step_ends("msg_s1", "stop");
    play.succeeds();
    play.read().await;
    assert_eq!(play.ends(), [ended("agent-turn-1", StopReason::EndTurn)]);
}

#[tokio::test(start_paused = true)]
async fn what_a_break_hid_is_read_from_the_messages_and_counted_once() {
    let play = Play::opened().await;
    // Events 1 to 3.
    let id = play.run("a", "t1").await;
    play.caught_up(json!([
        { "id": id, "type": "user", "text": "hello", "time": { "created": 1 } },
        {
            "id": "msg_s1", "type": "assistant", "agent": "build", "finish": "length",
            "model": { "providerID": "p", "id": "m" }, "content": [],
            "tokens": { "input": 500, "output": 0 }, "time": { "created": 4 },
        },
        { "id": "msg_0006", "type": "idle", "outcome": "succeeded", "time": { "created": 6 } },
    ]));
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::MaxTokens)]);
    let used = play.patch(|patch| patch.context_usage).unwrap().used;
    assert_eq!(used, 500);

    // The new stream begins with what the messages told of already.
    let again = [
        ("session.execution.started", json!({}), 2),
        ("session.inbox.delivered", json!({ "inboxID": id }), 3),
        ("session.execution.succeeded", json!({}), 6),
    ];
    let before = play.host.log().turns;
    for (kind, data, seq) in again {
        play.server.event(play.frame(seq, kind, data));
    }
    play.read().await;
    assert_eq!(play.host.log().turns, before);

    play.seq.store(6, Ordering::Relaxed);
    play.starts();
    play.read().await;
    assert_eq!(play.host.log().turns.len(), before.len() + 1, "this one is new");
}

#[tokio::test(start_paused = true)]
async fn what_ran_and_ended_in_a_break_has_a_turn_of_its_own() {
    let play = Play::opened().await;
    let id = play.run("a", "t1").await;
    let answer = |id: &str, at: u64| {
        json!({
            "id": id, "type": "assistant", "agent": "build", "finish": "stop",
            "model": { "providerID": "p", "id": "m" },
            "content": [{ "type": "text", "text": "It works." }],
            "time": { "created": at, "completed": at },
        })
    };
    let idle = |id: &str, at: u64| {
        json!({ "id": id, "type": "idle", "outcome": "succeeded", "time": { "created": at } })
    };
    // The end of a background command started the second one.
    let note = "<background-result kind=\"shell\" />";
    play.caught_up(json!([
        { "id": id, "type": "user", "text": "hello", "time": { "created": 1 } },
        answer("msg_s1", 4),
        idle("msg_0005", 5),
        { "id": "msg_note", "type": "synthetic", "text": note, "time": { "created": 6 } },
        answer("msg_s2", 7),
        idle("msg_0008", 8),
    ]));
    play.read().await;
    let agents = FakeTurnCall::AgentTurnStarted(turn("agent-turn-1"));
    let turns = play.host.log().turns;
    assert_eq!(turns.len(), 3);
    assert_eq!(turns[1], agents, "after the end of the first");
    assert_eq!(
        play.ends(),
        [ended("t1", StopReason::EndTurn), ended("agent-turn-1", StopReason::EndTurn)]
    );
    let turn_of = |message: &str| {
        let id = play.item(&format!("{message}:text"));
        play.events().into_iter().find_map(|event| match event {
            AgentEvent::ItemUpsert { item } if item.id == id => item.turn_id,
            _ => None,
        })
    };
    assert_eq!(turn_of("msg_s1"), Some(TurnId::new("t1")));
    assert_eq!(turn_of("msg_s2"), Some(TurnId::new("agent-turn-1")));
}

#[tokio::test(start_paused = true)]
async fn what_a_sub_agent_did_before_is_read_once_it_goes_on() {
    let play = Play::opened().await;
    play.run("a", "t1").await;
    let agent = json!({
        "sessionID": "ses_child", "description": "count", "prompt": "Go on", "agent": "general",
    });
    play.step_starts("msg_call_5");
    play.tool("call_5", "input.started", json!({ "name": "subagent" }));
    play.tool("call_5", "called", json!({ "input": agent }));
    let works = json!({ "sessionID": "ses_child", "status": "running" });
    play.tool("call_5", "progress", json!({ "metadata": works }));

    let child = |seq: u64, what: &str, mut data: Value| {
        data["sessionID"] = json!("ses_child");
        data["assistantMessageID"] = json!("msg_child_2");
        play.server.event(json!({
            "id": format!("evt_child_{seq}"), "created": seq, "type": format!("session.{what}"),
            "data": data,
        }));
    };
    play.read().await;
    play.api().fail("messages", unclear());
    let model = json!({ "providerID": "p", "id": "m" });
    child(1, "step.started", json!({ "agent": "general", "model": model, "started": 1 }));
    child(2, "tool.input.started", json!({ "id": "call_7", "name": "shell" }));
    play.read().await;
    let read = || {
        let asked = play.api().calls_of("messages").into_iter();
        asked.filter(|call| call["session"] == "ses_child").count()
    };
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(read(), 1, "it is tried again with the next event");

    let made = |call: &str| {
        let input = json!({ "command": "ls" });
        json!([{
            "type": "tool", "id": call, "name": "shell", "time": { "created": 1 },
            "state": {
                "status": "completed", "input": input, "metadata": { "exit": 0 },
                "content": [{ "type": "text", "text": "one" }],
            },
        }])
    };
    let answer = |id: &str, content: Value| {
        json!({
            "id": id, "type": "assistant", "agent": "general", "content": content,
            "model": { "providerID": "p", "id": "m" }, "time": { "created": 1 },
        })
    };
    let rows = [answer("msg_child_1", made("call_6")), answer("msg_child_2", json!([]))];
    play.api().answer("messages", json!({ "data": rows }));
    child(3, "tool.called", json!({ "id": "call_7", "input": { "command": "ls" } }));
    child(4, "tool.success", json!({ "id": "call_7", "content": [], "metadata": { "exit": 0 } }));
    play.read().await;
    assert_eq!(read(), 2);
    for place in 0..2 {
        let id = play.item(&format!("tool:call_5:child:tool:{place}"));
        let is_shown = |event: &AgentEvent| match event {
            AgentEvent::ItemUpsert { item } => item.id == id,
            _ => false,
        };
        assert!(play.events().iter().any(is_shown), "the call in the place {place}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_end_nobody_saw_is_asked_for() {
    let play = Play::opened().await;
    play.run("a", "t1").await;
    play.caught_up(json!([]));
    play.read().await;
    assert!(play.ends().is_empty());
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
}

#[tokio::test(start_paused = true)]
async fn an_end_whose_event_is_late_is_what_the_messages_say() {
    let play = Play::opened().await;
    let (sending, id) = play.sent("a", "t1", "hello").await;
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);
    // Events 1 to 3 come so late that the session is idle by now.
    play.enqueued(&id, "hello");
    play.starts();
    play.delivered(&id);
    let read = play.api().calls_of("messages").len();
    play.api().fail("messages", unclear());
    let rows = json!([
        { "id": id, "type": "user", "text": "hello", "time": { "created": 1 } },
        {
            "id": "msg_s1", "type": "assistant", "agent": "build", "finish": "length",
            "model": { "providerID": "p", "id": "m" }, "content": [], "time": { "created": 3 },
        },
        { "id": "msg_0004", "type": "idle", "outcome": "succeeded", "time": { "created": 4 } },
    ]);
    play.api().answer("messages", json!({ "data": rows }));
    play.api().called("messages", read + 1).await;
    play.read().await;
    assert!(play.ends().is_empty(), "nobody knows how it ended");
    play.api().called("messages", read + 2).await;
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::MaxTokens)]);

    let before = play.host.log().turns;
    play.succeeds();
    play.read().await;
    assert_eq!(play.host.log().turns, before, "it is told once");
    play.run("b", "t2").await;
}

#[tokio::test(start_paused = true)]
async fn an_end_nobody_saw_leaves_no_call_open() {
    let play = Play::opened().await;
    play.run("a", "t1").await;
    play.runs_command("call_1", "sh_1");
    play.read().await;
    let status = || {
        let call = play.item("tool:call_1");
        play.events().into_iter().rev().find_map(|event| match event {
            AgentEvent::ItemUpsert { item } if item.id == call => Some(item.status),
            _ => None,
        })
    };
    assert_eq!(status(), Some(ItemStatus::InProgress));
    play.cancel().await.unwrap().unwrap();
    assert_eq!(status(), Some(ItemStatus::Cancelled));
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
}

#[tokio::test(start_paused = true)]
async fn what_a_command_writes_is_read_for_as_long_as_it_runs() {
    let play = Play::opened().await;
    play.run("a", "t1").await;
    let page = |output: &str, cursor: u64| {
        json!({ "output": output, "cursor": cursor, "size": cursor })
    };
    play.api().answer("shell_output", page("one\n", 4));
    play.api().fail("shell_output", unclear());
    play.api().answer("shell_output", page("two\n", 8));
    let started = tokio::time::Instant::now();
    play.runs_command("call_1", "sh_1");
    play.api().called("shell_output", 4).await;
    assert_eq!(started.elapsed().as_secs(), 4, "once a second");
    let asked = play.api().calls_of("shell_output");
    assert_eq!(asked[0]["shell"], "sh_1");
    let from: Vec<u64> = asked.iter().filter_map(|call| call["cursor"].as_u64()).collect();
    assert_eq!(from, [0, 4, 4, 8]);
    assert_eq!(play.written(), ["one\n", "two\n"]);

    play.tool("call_1", "success", json!({ "content": [] }));
    play.read().await;
    play.reads_no_output().await;
    // The next one is read, too, and none once the connection is closed.
    play.runs_command("call_2", "sh_2");
    let next = play.api().called("shell_output", 5).await;
    assert_eq!(next["shell"], "sh_2");
    play.close().await.unwrap().unwrap();
    play.reads_no_output().await;
}

#[tokio::test(start_paused = true)]
async fn a_session_that_moved_during_a_break_is_followed_there() {
    let play = Play::new().await;
    let with_mcp = OpenSession {
        mcp_servers: vec![codeg_mcp()],
        ..opening()
    };
    play.open(with_mcp).await;
    play.read().await;
    let moved = json!({ "id": play.session(), "location": { "directory": "/other" } });
    play.api().answer("session", moved);
    play.caught_up(json!([]));
    play.read().await;
    let other = LocationRef::new("/other");
    assert_eq!(play.server.followed(), [(play.session(), other)]);
    play.run("a", "t1").await;
    let added = play.api().calls_of("add_mcp_server");
    assert_eq!(added.last().unwrap()["at"], json!({ "directory": "/other" }));
}

#[tokio::test(start_paused = true)]
async fn a_server_that_goes_ends_what_was_open_before_the_exit_is_told() {
    let play = Play::opened().await;
    assert!(play.driver.exited(FENCE).now_or_never().is_none());
    play.run("a", "t1").await;
    play.server.say(Inbound::Exited(ExitReport {
        status: None,
        stderr: "database is locked".to_owned(),
    }));
    let failure = play.driver.exited(FENCE).await;
    assert_eq!(failure.native_code.as_deref(), Some(Failure::PROCESS_EXITED));
    assert!(failure.message.ends_with("database is locked"));
    assert_eq!(play.ends(), [ended("t1", StopReason::Error)]);
    assert_eq!(play.failure(), Some(failure.clone()));
    assert_eq!(play.driver.exited(FENCE).now_or_never(), Some(failure), "asked again");
}

// -- steers

#[tokio::test(start_paused = true)]
async fn a_steer_joins_the_turn_and_needs_one() {
    let play = Play::opened().await;
    assert_eq!(play.steer("x", "more").await.unwrap(), SteerOutcome::PromptRequired);

    let release = play.api().hold("prompt");
    let (sending, id) = play.sent("a", "t1", "hello").await;
    let steering = tokio::spawn({
        let driver = Arc::clone(&play.driver);
        async move {
            let steer = dispatch("b", "t1", "more");
            driver.steering().unwrap().steer(FENCE, steer).await
        }
    });
    play.read().await;
    assert_eq!(play.api().calls_of("prompt").len(), 1, "it would be read first");
    release.send(()).unwrap();
    play.enqueued(&id, "hello");
    play.starts();
    play.delivered(&id);
    assert_eq!(steering.await.unwrap().unwrap(), SteerOutcome::Injected);
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);

    let steer = play.api().called("prompt", 2).await["prompt"]["id"].clone();
    play.delivered(steer.as_str().unwrap());
    play.read().await;
    let consumed = FakeTurnCall::SteerConsumed("b".to_owned());
    assert_eq!(play.host.log().turns.last(), Some(&consumed));
    let compaction = play.steer("c", "/compact").await.unwrap();
    assert_eq!(compaction, SteerOutcome::PromptRequired);
    play.succeeds();
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);
}

#[tokio::test(start_paused = true)]
async fn a_steer_that_comes_too_late_is_a_turn_of_the_agents_and_not_of_the_old_one() {
    let play = Play::opened().await;
    play.run("a", "t1").await;
    assert_eq!(play.steer("b", "more").await.unwrap(), SteerOutcome::Injected);
    let steer = play.api().called("prompt", 2).await["prompt"]["id"].clone();
    let steer = steer.as_str().unwrap();
    play.enqueued(steer, "more");
    play.succeeds();
    play.starts();
    play.delivered(steer);
    play.succeeds();
    play.read().await;

    let turns = play.host.log().turns;
    let agents = FakeTurnCall::AgentTurnStarted(turn("agent-turn-1"));
    let consumed = FakeTurnCall::SteerConsumed("b".to_owned());
    assert_eq!(turns[1..3], [agents, consumed]);
    assert_eq!(
        play.ends(),
        [ended("t1", StopReason::EndTurn), ended("agent-turn-1", StopReason::EndTurn)]
    );
}

// -- stopping

#[tokio::test(start_paused = true)]
async fn a_stop_ends_the_turn_with_its_execution() {
    let play = Play::opened().await;
    play.run("a", "t1").await;
    let stopping = play.cancel();
    play.api().called("interrupt", 1).await;
    play.read().await;
    assert!(play.ends().is_empty() && !stopping.is_finished(), "the answer isn't the end");
    play.says("session.execution.interrupted", json!({ "reason": "user" }));
    stopping.await.unwrap().unwrap();
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
    assert_eq!(play.driver.stop_verdict(FENCE), StopVerdict::Settle);

    // One whose end is never seen.
    play.run("b", "t2").await;
    play.cancel().await.unwrap().unwrap();
    assert_eq!(play.ends()[1..], [ended("t2", StopReason::Cancelled)]);

    // One that runs on for a while, though OpenCode answered.
    let running = json!([play.session()]);
    play.run("c", "t3").await;
    play.api().answer("active_sessions", running.clone());
    play.api().answer("active_sessions", running.clone());
    play.cancel().await.unwrap().unwrap();
    assert_eq!(play.driver.stop_verdict(FENCE), StopVerdict::Wait);
    assert_eq!(play.ends().len(), 2);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(play.ends()[2..], [ended("t3", StopReason::Cancelled)]);
    assert_eq!(play.driver.stop_verdict(FENCE), StopVerdict::Settle);

    // One OpenCode doesn't answer.
    play.run("d", "t4").await;
    play.api().fail("interrupt", unclear());
    play.api().answer("active_sessions", running);
    assert!(play.cancel().await.unwrap().is_err());
    assert_eq!(play.driver.stop_verdict(FENCE), StopVerdict::Restart);
}

#[tokio::test(start_paused = true)]
async fn a_stop_takes_back_what_the_agent_hasnt_got() {
    let play = Play::opened().await;
    play.run("a", "t1").await;
    let (sending, id) = play.sent("b", "t2", "next").await;
    play.enqueued(&id, "next");
    play.read().await;
    let stopping = play.cancel();
    // Whatever that answered.
    let taken_back = play.api().called("cancel_inbox", 1).await;
    assert_eq!(taken_back["id"], id.as_str());
    play.says("session.execution.interrupted", json!({ "reason": "user" }));
    play.cancelled(&id);
    stopping.await.unwrap().unwrap();
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);
    assert_eq!(
        play.ends(),
        [ended("t1", StopReason::Cancelled), ended("t2", StopReason::Cancelled)]
    );
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(play.api().calls_of("prompt").len(), 2, "nothing is sent again");
}

#[tokio::test(start_paused = true)]
async fn a_stop_ends_the_tries_of_a_message_and_stops_one_that_comes_in_behind_it() {
    let play = Play::opened().await;
    let trying = play.api().hold("prompt");
    let (sending, _) = play.sent("a", "t1", "hello").await;
    let asked = tokio::time::Instant::now();
    play.cancel().await.unwrap().unwrap();
    assert!(trying.is_closed(), "it isn't sent again");
    assert!(asked.elapsed() < Duration::from_secs(5), "the hung call doesn't hold it up");
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);

    // The last try of this one got through.
    let _trying = play.api().hold("prompt");
    let (sending, id) = play.sent("b", "t2", "hello").await;
    let stopping = play.cancel();
    play.api().called("interrupt", 2).await;
    play.read().await;
    play.enqueued(&id, "hello");
    play.starts();
    play.delivered(&id);
    play.api().called("interrupt", 3).await;
    play.says("session.execution.interrupted", json!({ "reason": "user" }));
    stopping.await.unwrap().unwrap();
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
    assert_eq!(play.ends()[1..], [ended("t2", StopReason::Cancelled)]);
    let agents = |call: &FakeTurnCall| matches!(call, FakeTurnCall::AgentTurnStarted(_));
    assert!(!play.host.log().turns.iter().any(agents));
    play.run("c", "t3").await;
}

#[tokio::test(start_paused = true)]
async fn a_message_the_agent_has_isnt_tried_again_and_is_stopped_with_its_turn() {
    let play = Play::opened().await;
    let trying = play.api().hold("prompt");
    let (sending, id) = play.sent("a", "t1", "hello").await;
    play.enqueued(&id, "hello");
    play.read().await;
    assert!(!trying.is_closed(), "it may still be what starts the agent");
    play.starts();
    play.delivered(&id);
    play.read().await;
    assert!(trying.is_closed(), "it would come back once it is rewound");
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
    let stopping = play.cancel();
    play.api().called("interrupt", 1).await;
    play.says("session.execution.interrupted", json!({ "reason": "user" }));
    stopping.await.unwrap().unwrap();
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
    assert!(play.api().calls_of("cancel_inbox").is_empty());
}

/// The user stops the turn with a steer in the inbox, and that can't be taken
/// out at first: its id, and the stop.
async fn a_steer_stopped(play: &Play) -> (String, JoinHandle<Result<(), DriverError>>) {
    play.run("a", "t1").await;
    assert_eq!(play.steer("b", "more").await.unwrap(), SteerOutcome::Injected);
    let steer = play.api().called("prompt", 2).await["prompt"]["id"].clone();
    let steer = steer.as_str().unwrap().to_owned();
    play.enqueued(&steer, "more");
    play.read().await;
    play.api().fail("cancel_inbox", unclear());
    let stopping = play.cancel();
    play.api().called("cancel_inbox", 1).await;
    (steer, stopping)
}

/// The same once the turn is over, and the steer was tried again in vain: its
/// id, and the inbox.
async fn a_steer_left(play: &Play) -> (String, Value) {
    let (steer, stopping) = a_steer_stopped(play).await;
    let inbox = json!([{
        "id": steer, "sessionID": play.session(), "type": "user", "delivery": "steer",
        "payload": { "text": "more" },
    }]);
    play.api().answer("inbox", inbox.clone());
    play.says("session.execution.interrupted", json!({ "reason": "user" }));
    stopping.await.unwrap().unwrap();
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
    play.api().called("cancel_inbox", 2).await;
    play.read().await;
    (steer, inbox)
}

#[tokio::test(start_paused = true)]
async fn a_stop_is_none_of_what_the_agent_began_before_it_was_through() {
    let play = Play::opened().await;
    let (steer, stopping) = a_steer_stopped(&play).await;
    // The end of a background command wakes the agent right behind the stop.
    play.api().answer("active_sessions", json!([play.session()]));
    play.says("session.execution.interrupted", json!({ "reason": "user" }));
    play.starts();
    play.api().called("cancel_inbox", 2).await;
    assert!(!stopping.is_finished(), "it is tried again before that");
    // The agent had it already.
    play.delivered(&steer);
    stopping.await.unwrap().unwrap();
    assert_eq!(play.api().calls_of("interrupt").len(), 1);

    play.step_starts("msg_s1");
    play.step_ends("msg_s1", "stop");
    play.succeeds();
    play.read().await;
    assert_eq!(
        play.ends(),
        [ended("t1", StopReason::Cancelled), ended("agent-turn-1", StopReason::EndTurn)]
    );
    assert_eq!(play.api().calls_of("interrupt").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_steer_that_couldnt_be_taken_back_is_tried_again_and_before_the_agent_goes_on() {
    let play = Play::opened().await;
    let (steer, inbox) = a_steer_left(&play).await;
    play.api().answer("inbox", inbox);
    play.api().called("cancel_inbox", 3).await;
    play.read().await;

    // A background command ended, and the agent goes on by itself.
    let since = tokio::time::Instant::now();
    play.api().answer("active_sessions", json!([play.session()]));
    play.starts();
    play.api().called("cancel_inbox", 4).await;
    assert!(since.elapsed() < Duration::from_millis(500), "it would be read next");
    play.step_starts("msg_s1");
    play.step_ends("msg_s1", "stop");
    play.succeeds();
    play.read().await;
    assert_eq!(play.ends()[1..], [ended("agent-turn-1", StopReason::EndTurn)]);

    // It is gone.
    tokio::time::sleep(Duration::from_secs(60)).await;
    let taken_out = play.api().calls_of("cancel_inbox");
    assert_eq!(taken_out.len(), 4);
    assert!(taken_out.iter().all(|call| call["id"] == steer.as_str()));
}

#[tokio::test(start_paused = true)]
async fn a_steer_that_couldnt_be_taken_back_doesnt_run_with_the_next_message() {
    let play = Play::opened().await;
    let (steer, inbox) = a_steer_left(&play).await;
    play.api().answer("inbox", inbox);
    let outcome = play.send("c", "t2", "next").await.unwrap();
    assert!(matches!(outcome, DispatchOutcome::Rejected { .. }), "it is there still");
    assert_eq!(play.api().calls_of("prompt").len(), 2);

    // It is gone the next time, and isn't asked for any more.
    for (op_id, turn_id) in [("d", "t3"), ("e", "t4")] {
        play.run(op_id, turn_id).await;
        play.succeeds();
        play.read().await;
        let taken_out = play.api().calls_of("cancel_inbox");
        assert_eq!(taken_out.len(), 4);
        assert!(taken_out.iter().all(|call| call["id"] == steer.as_str()));
    }
}

// -- commands

#[tokio::test(start_paused = true)]
async fn a_command_is_the_turn_of_the_message_it_sends() {
    let play = Play::new().await;
    play.api().answer("commands", json!([{ "name": "review" }]));
    play.api().answer("skills", json!([{ "id": "deploy", "name": "deploy" }]));
    play.open(opening()).await;
    let menu = play.patch(|patch| patch.commands).unwrap();
    let names: Vec<&str> = menu.iter().map(|command| command.name.as_str()).collect();
    assert_eq!(names, ["review", "compact", "deploy"]);

    let release = play.api().hold("command");
    let sending = play.send("a", "t1", "/review the diff");
    let command = play.api().called("command", 1).await["command"].clone();
    assert_eq!((&command["name"], &command["text"]), (&json!("review"), &json!("the diff")));
    play.enqueued("msg_review", "Review the diff");
    play.read().await;
    release.send(()).unwrap();
    play.starts();
    play.delivered("msg_review");
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Accepted);
    play.succeeds();
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);

    play.sent("b", "t2", "/deploy now").await;
    let sent = &play.api().calls_of("prompt")[0]["prompt"];
    assert_eq!(sent["skills"], json!([{ "id": "deploy" }]));
    assert_eq!(sent["text"], "/deploy now");
}

#[tokio::test(start_paused = true)]
async fn a_command_isnt_done_when_only_the_events_of_its_message_are_late() {
    let play = Play::new().await;
    play.api().answer("commands", json!([{ "name": "review" }]));
    play.open(opening()).await;
    let row = json!({
        "id": "msg_review", "type": "user", "text": "Review the diff", "time": { "created": 1 },
    });
    // Asked after the command, and again when nothing seems to take it up.
    play.api().answer("last_seq", json!(4));
    play.api().answer("messages", json!({ "data": [row] }));
    play.api().answer("messages", json!({ "data": [row] }));
    let outcome = play.send("a", "t1", "/review").await.unwrap();
    assert_eq!(outcome, DispatchOutcome::Admitted);
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(play.told().is_empty() && play.ends().is_empty());

    let idle = json!({
        "id": "msg_0005", "type": "idle", "outcome": "succeeded", "time": { "created": 5 },
    });
    play.caught_up(json!([row, idle]));
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);
}

#[tokio::test(start_paused = true)]
async fn whether_a_command_sent_a_message_is_asked_until_opencode_says() {
    let play = Play::new().await;
    play.api().answer("commands", json!([{ "name": "goal" }]));
    play.open(opening()).await;
    // Neither its events nor its messages can be had at first.
    let asked = play.api().calls_of("inbox").len();
    for _ in 0..2 {
        play.api().fail("last_seq", unclear());
        play.api().fail("inbox", unclear());
    }
    let outcome = play.send("a", "t1", "/goal pause").await.unwrap();
    assert_eq!(outcome, DispatchOutcome::Handled);
    assert_eq!(play.told(), ["Ran /goal."]);
    assert_eq!(play.api().calls_of("inbox").len(), asked + 2);
    assert_eq!(play.api().calls_of("command").len(), 1, "it is run once");

    // Nor ever, until the user stops.
    for _ in 0..100 {
        play.api().fail("last_seq", unclear());
        play.api().fail("inbox", unclear());
    }
    let sending = play.send("b", "t2", "/goal pause");
    play.api().called("inbox", asked + 4).await;
    assert!(!sending.is_finished());
    play.cancel().await.unwrap().unwrap();
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);
    assert_eq!(play.ends(), [ended("t2", StopReason::Cancelled)]);
    assert_eq!(play.api().calls_of("command").len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_command_without_a_message_is_answered_by_codeg() {
    let play = Play::new().await;
    play.api().answer("commands", json!([{ "name": "goal" }]));
    play.open(opening()).await;
    let outcome = play.send("a", "t1", "/goal pause").await.unwrap();
    assert_eq!(outcome, DispatchOutcome::Handled);
    let why = refused(400, "CommandExecutionError", "There is no goal");
    play.api().fail("command", why);
    let outcome = play.send("b", "t2", "/goal resume").await.unwrap();
    assert_eq!(outcome, DispatchOutcome::Handled);
    assert_eq!(play.told(), ["Ran /goal.", "There is no goal"]);
    let unknown = refused(404, "CommandNotFoundError", "No such command");
    play.api().fail("command", unknown);
    let outcome = play.send("c", "t3", "/goal").await.unwrap();
    assert!(matches!(outcome, DispatchOutcome::Rejected { .. }));
    assert!(play.host.log().turns.is_empty());
}

#[tokio::test(start_paused = true)]
async fn two_compactions_that_became_one_are_both_settled() {
    let play = Play::opened().await;
    let first = play.send("a", "t1", "/compact");
    let id = play.api().called("compact", 1).await["id"].clone();
    let joined = json!({
        "id": id, "sessionID": play.session(), "type": "compaction", "delivery": "steer",
        "payload": {},
    });
    play.api().answer("compact", joined);
    let second = play.send("b", "t2", "/compact");
    play.api().called("compact", 2).await;
    play.read().await;
    play.starts();
    play.delivered(id.as_str().unwrap());
    play.succeeds();
    assert_eq!(first.await.unwrap(), DispatchOutcome::Accepted);
    assert_eq!(second.await.unwrap(), DispatchOutcome::Accepted);
    assert_eq!(
        play.ends(),
        [ended("t1", StopReason::EndTurn), ended("t2", StopReason::EndTurn)]
    );
}

#[tokio::test(start_paused = true)]
async fn a_goal_another_server_paused_is_no_longer_said_to_run() {
    let play = Play::opened().await;
    let goal = |status: &str| {
        json!({
            "id": "goal_1", "objective": "Ship it", "status": status, "rounds": 1, "maxRounds": 9,
        })
    };
    play.run("a", "t1").await;
    play.says("rpc.opencode.goal.changed", json!({ "goal": goal("active") }));
    play.read().await;
    play.api().answer("goal", goal("paused"));
    play.succeeds();
    play.read().await;
    assert_eq!(play.host.log().goal_runs, [false, true, false]);
    assert!(play.api().calls_of("command").is_empty(), "it isn't resumed");

    // The user goes on with it, and gives it up.
    let goals = play.driver.goals().unwrap();
    goals.goal(FENCE, GoalAction::Resume).await.unwrap();
    goals.goal(FENCE, GoalAction::Clear).await.unwrap();
    let commands = play.api().calls_of("command");
    let said = |at: usize| (&commands[at]["command"]["name"], &commands[at]["command"]["text"]);
    assert_eq!(said(0), (&json!("goal"), &json!("resume")));
    assert_eq!(said(1), (&json!("goal"), &json!("clear")));
}

#[tokio::test(start_paused = true)]
async fn a_goal_goes_on_behind_nothing_that_was_stopped() {
    let play = Play::opened().await;
    let (steer, inbox) = a_steer_left(&play).await;
    play.api().answer("inbox", inbox);
    let error = play.resume_goal().await.unwrap().unwrap_err();
    assert!(failure(error).message.contains("a message that was stopped"));
    assert!(play.api().calls_of("command").is_empty());

    // It is gone the next time.
    play.resume_goal().await.unwrap().unwrap();
    assert_eq!(play.api().calls_of("command").len(), 1);
    let taken_out = play.api().calls_of("cancel_inbox");
    assert_eq!(taken_out.len(), 4);
    assert!(taken_out.iter().all(|call| call["id"] == steer.as_str()));
}

#[tokio::test(start_paused = true)]
async fn a_stop_takes_back_what_a_resumed_goal_goes_on_with() {
    // The agent is at work, and hasn't got it yet.
    let play = Play::opened().await;
    play.run("a", "t1").await;
    let answering = play.api().hold("command");
    let resuming = play.resume_goal();
    play.api().called("command", 1).await;
    play.round_enqueued("msg_round");
    play.read().await;
    answering.send(()).unwrap();
    resuming.await.unwrap().unwrap();
    let stopping = play.cancel();
    assert_eq!(play.api().called("cancel_inbox", 1).await["id"], "msg_round");
    play.says("session.execution.interrupted", json!({ "reason": "user" }));
    play.cancelled("msg_round");
    stopping.await.unwrap().unwrap();
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
    assert_eq!(play.api().calls_of("command").len(), 1, "OpenCode paused the goal itself");

    // The stop comes before OpenCode is through with it.
    let play = Play::opened().await;
    play.run("a", "t1").await;
    let answering = play.api().hold("command");
    let resuming = play.resume_goal();
    play.api().called("command", 1).await;
    let stopping = play.cancel();
    play.api().called("interrupt", 1).await;
    play.says("session.execution.interrupted", json!({ "reason": "user" }));
    play.round_enqueued("msg_round");
    play.read().await;
    answering.send(()).unwrap();
    assert_eq!(play.api().called("cancel_inbox", 1).await["id"], "msg_round");
    play.cancelled("msg_round");
    stopping.await.unwrap().unwrap();
    resuming.await.unwrap().unwrap();
    let last = &play.api().calls_of("command")[1]["command"];
    assert_eq!((&last["name"], &last["text"]), (&json!("goal"), &json!("pause")));
}

/// Neither the answer to the command came nor the event that tells of its message.
#[tokio::test(start_paused = true)]
async fn a_stop_takes_back_what_a_goal_goes_on_with_that_nothing_told_of() {
    let play = Play::opened().await;
    play.run("a", "t1").await;
    play.api().fail("command", unclear());
    play.api().answer("last_seq", json!(1_000));
    let payload = json!({
        "text": "The user resumed the goal.",
        "metadata": { "source": "goal", "goalID": "goal_1" },
    });
    let inbox = json!([{
        "id": "msg_round", "sessionID": play.session(), "type": "synthetic",
        "delivery": "steer", "payload": payload,
    }]);
    for _ in 0..2 {
        play.api().answer("inbox", inbox.clone());
    }
    play.resume_goal().await.unwrap().unwrap_err();
    let stopping = play.cancel();
    assert_eq!(play.api().called("cancel_inbox", 1).await["id"], "msg_round");
    play.says("session.execution.interrupted", json!({ "reason": "user" }));
    play.cancelled("msg_round");
    stopping.await.unwrap().unwrap();
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
    assert_eq!(play.api().calls_of("command").len(), 1, "it isn't asked for again");
}

#[tokio::test(start_paused = true)]
async fn a_resumed_goal_runs_in_a_turn_of_the_agents() {
    let play = Play::opened().await;
    let answering = play.api().hold("command");
    let resuming = play.resume_goal();
    play.api().called("command", 1).await;
    play.round_enqueued("msg_round");
    play.starts();
    play.delivered("msg_round");
    play.read().await;
    answering.send(()).unwrap();
    resuming.await.unwrap().unwrap();
    play.succeeds();
    play.read().await;
    let agents = FakeTurnCall::AgentTurnStarted(turn("agent-turn-1"));
    assert_eq!(play.host.log().turns[0], agents);
    assert_eq!(play.ends(), [ended("agent-turn-1", StopReason::EndTurn)]);

    // OpenCode refuses one that isn't paused, and nothing is left of that.
    let why = refused(400, "CommandExecutionError", "No paused goal to resume.");
    play.api().fail("command", why);
    let error = play.resume_goal().await.unwrap().unwrap_err();
    assert_eq!(failure(error).message, "No paused goal to resume.");
    play.run("a", "t1").await;
    play.cancel().await.unwrap().unwrap();
    assert!(play.api().calls_of("cancel_inbox").is_empty());
}

// -- options, requests, background work

#[tokio::test(start_paused = true)]
async fn an_option_changes_at_once_or_not_at_all() {
    let play = Play::opened().await;
    let set = |id: &'static str, value: &str| {
        let value = OptionValue::String(value.to_owned());
        play.driver.set_option(FENCE, id, value)
    };
    let high = SetterOutcome::Confirmed {
        current: OptionValue::String("high".to_owned()),
    };
    assert_eq!(set("effort", "high").await.unwrap(), high);
    let model = &play.api().calls_of("select_model")[0]["model"];
    assert_eq!(*model, json!({ "providerID": "p", "id": "m", "variant": "high" }));
    assert!(play.patch(|patch| patch.options).is_some());
    // OpenCode says so, too.
    let news = play.events().len();
    play.says("session.model.selected", json!({ "model": model }));
    play.read().await;
    assert_eq!(play.events().len(), news);

    assert_eq!(set("speed", "fast").await.unwrap(), SetterOutcome::NotExecuted);
    let refusal = set("model", "p/x").await.unwrap();
    assert!(matches!(refusal, SetterOutcome::Refused { .. }));
    assert!(play.api().calls_of("select_agent").is_empty());
    play.api().fail("select_agent", refused(404, "AgentNotFoundError", "No such agent"));
    let message = "No such agent".to_owned();
    assert_eq!(set("mode", "plan").await.unwrap(), SetterOutcome::Refused { message });
    assert_eq!(play.events().len(), news);
}

#[tokio::test(start_paused = true)]
async fn a_title_codeg_set_is_no_news() {
    let play = Play::opened().await;
    play.driver.set_title(FENCE, "Mine").await.unwrap();
    assert_eq!(play.api().calls_of("rename_session")[0]["title"], "Mine");
    play.says("session.renamed", json!({ "title": "Mine" }));
    play.read().await;
    assert_eq!(play.patch(|patch| patch.title), None);
    play.says("session.renamed", json!({ "title": "Theirs" }));
    play.read().await;
    assert_eq!(play.patch(|patch| patch.title).as_deref(), Some("Theirs"));
}

#[tokio::test(start_paused = true)]
async fn an_answer_to_a_request_nobody_waits_for_is_refused() {
    let play = Play::opened().await;
    let id = RequestId::new("per_1");
    let decline = RequestAnswer::Decline { feedback: None };
    let answer = play.driver.respond(FENCE, &id, decline.clone()).await;
    assert!(matches!(answer, Err(DriverError::UnknownRequest(_))));
    play.close().await.unwrap().unwrap();
    let late = play.driver.respond(FENCE, &id, decline).await;
    assert!(matches!(late, Err(DriverError::Closed)));
}

/// Nobody answered in time. Without a word the rejection would end the turn.
#[tokio::test(start_paused = true)]
async fn a_permission_refused_once_is_rejected_with_a_note() {
    let play = Play::opened().await;
    let asked = json!({
        "id": "per_1", "sessionID": "ses_a", "action": "bash", "resources": ["make"],
    });
    play.says("permission.asked", asked);
    play.read().await;
    let id = RequestId::new("per_1");
    let refused = play.driver.refuse_once(FENCE, &id, "Nobody was there.").await;
    refused.unwrap();
    let replies = play.api().calls_of("reply_permission");
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["reply"], "reject");
    assert_eq!(replies[0]["message"], "Nobody was there.");
}

/// OpenCode runs an automation of any session in one of its servers.
#[tokio::test(start_paused = true)]
async fn what_another_conversation_asks_here_is_declined_and_told_of_once() {
    let play = Play::opened().await;
    let hears = |id: &str, kind: &str, data: Value| {
        let frame = json!({ "id": id, "created": 1, "type": kind, "data": data });
        assert!(play.server.event(frame));
    };
    let place = json!({ "directory": "/project" });
    let theirs = json!({ "id": "ses_b", "title": "Checks", "location": place });
    play.api().answer("session", theirs);
    for id in ["per_1", "per_2"] {
        let asked = json!({
            "id": id, "sessionID": "ses_b", "action": "bash", "resources": ["make"],
        });
        hears(id, "permission.asked", asked);
    }
    let fields = json!([{ "key": "ok", "type": "boolean" }]);
    let form = json!({ "id": "frm_1", "sessionID": "ses_b", "title": "Go on?", "fields": fields });
    hears("frm_1", "form.created", json!({ "form": form }));
    play.read().await;

    let replies = play.api().calls_of("reply_permission");
    let declined: Vec<_> = replies.iter().map(|it| (&it["request"], &it["reply"])).collect();
    let reject = json!("reject");
    assert_eq!(declined, [(&json!("per_1"), &reject), (&json!("per_2"), &reject)]);
    let cancelled = play.api().calls_of("cancel_form");
    assert_eq!(cancelled.len(), 1);
    // With a note the agent goes on.
    assert!(replies.iter().chain(&cancelled).all(|reply| reply["message"].is_string()));
    let told = play.told();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("Checks") && told[0].contains("bash: make"), "{told:?}");
    let asks = |event: &AgentEvent| matches!(event, AgentEvent::RequestOpen { .. });
    assert!(!play.events().iter().any(asks));
}

#[tokio::test(start_paused = true)]
async fn one_background_job_is_stopped_and_the_others_run_on() {
    let play = Play::opened().await;
    let job = |id: &str, status: &str| {
        json!({
            "kind": "shell", "id": id, "sessionID": play.session(), "status": status,
            "time": { "started": 1 }, "shellID": id, "command": "sleep 60",
        })
    };
    let tasks = play.driver.task_control().unwrap();
    let jobs = json!([job("sh_1", "running"), job("sh_2", "running"), job("sh_3", "completed")]);
    play.api().answer("jobs", jobs.clone());
    assert!(tasks.stop_task(FENCE, "sh_1").await.unwrap());
    play.api().answer("jobs", jobs.clone());
    assert!(!tasks.stop_task(FENCE, "sh_3").await.unwrap(), "it is over");
    let stopped = |job: &str| json!({ "job": job, "quiet": true });
    assert_eq!(play.api().calls_of("cancel_job"), [stopped("sh_1")]);

    play.api().answer("jobs", jobs);
    play.driver.cancel_all(FENCE).await.unwrap();
    let all = [stopped("sh_1"), stopped("sh_1"), stopped("sh_2")];
    assert_eq!(play.api().calls_of("cancel_job"), all);
}

// -- fork and rewind

#[tokio::test(start_paused = true)]
async fn a_fork_keeps_the_whole_turn_and_takes_the_sessions_place() {
    let play = Play::opened().await;
    let old = play.session();
    let job = json!([{
        "kind": "shell", "id": "sh_1", "sessionID": old, "status": "running",
        "time": { "started": 1 }, "shellID": "sh_1", "command": "sleep 60",
    }]);
    play.api().answer("messages", two_turns());
    // What the new one has, then the old one's.
    play.api().answer("jobs", json!([]));
    play.api().answer("jobs", job);
    let forked = play.fork("msg_1").await.unwrap().session_id;
    let asked = play.api().calls_of("fork_session");
    assert_eq!(asked, [json!({ "session": old, "before": "msg_4" })]);
    let at = LocationRef::new("/project");
    assert_eq!(play.server.followed(), [(forked.clone(), at)]);
    assert_eq!(play.api().calls_of("cancel_job"), [json!({ "job": "sh_1", "quiet": true })]);

    // The old one isn't listened to any more.
    play.starts();
    play.read().await;
    assert!(play.host.log().turns.is_empty());
    *lock(&play.session) = forked.clone();
    play.run("a", "t1").await;
    assert_eq!(play.api().calls_of("prompt")[0]["session"], forked.as_str());
    let error = play.fork("msg_1").await.unwrap_err();
    assert_eq!(failure(error).class, FailureClass::Request, "it is at work");
    assert_eq!(play.api().calls_of("fork_session").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_fork_keeps_a_steer_the_same_execution_took_up() {
    let play = Play::opened().await;
    let first = play.run("a", "t1").await;
    // The agent had said its last words, but a goal kept it at work.
    play.enqueued("msg_steer", "more");
    play.delivered("msg_steer");
    play.succeeds();
    play.read().await;
    let user = |id: &str| json!({ "id": id, "type": "user", "text": "hello" });
    let answer = |id: &str| json!({ "id": id, "type": "assistant", "finish": "stop" });
    let rows = json!({
        "data": [
            user(&first), answer("msg_x"), user("msg_steer"), answer("msg_y"),
            user("msg_next"), answer("msg_z"),
        ],
    });
    play.api().answer("messages", rows);
    play.fork(&first).await.unwrap();
    assert_eq!(play.api().calls_of("fork_session")[0]["before"], "msg_next");
}

/// Such a turn begins with the goal's card, which is no message.
#[tokio::test(start_paused = true)]
async fn a_turn_that_is_only_a_goals_can_be_forked() {
    let play = Play::opened().await;
    let mut rows = two_turns();
    rows["data"][0] = json!({
        "id": "msg_1", "type": "synthetic", "time": { "created": 1 },
        "text": "<untrusted_objective>\nShip it\n</untrusted_objective>",
        "metadata": { "source": "goal", "goalID": "goal_1" },
    });
    play.api().answer("messages", rows.clone());
    play.fork("tool:opencode-goal-goal_1-1").await.unwrap();
    assert_eq!(play.api().calls_of("fork_session")[0]["before"], "msg_4");

    let other = Play::opened().await;
    other.api().answer("messages", rows);
    let error = other.fork("tool:opencode-goal-goal_1-2").await.unwrap_err();
    assert_eq!(failure(error).class, FailureClass::Request);
}

#[tokio::test(start_paused = true)]
async fn a_rewind_cuts_the_conversation_once() {
    let play = rewinding(Some("msg_4")).await;
    play.rewind("msg_4", false).await.unwrap();
    let session = play.session();
    let staged = json!({ "session": session, "message": "msg_4", "files": false });
    assert_eq!(play.api().calls_of("stage_revert"), [staged]);
    assert_eq!(play.api().calls_of("commit_revert").len(), 1);
    let revert = json!({ "revert": { "messageID": "msg_4" } });
    play.says("session.revert.staged", revert);
    play.says("session.revert.committed", json!({ "to": "msg_4" }));
    play.read().await;
    assert_eq!(play.cuts(), [play.item("msg_4").as_str()]);
    assert!(play.told().is_empty());
    play.run("a", "t1").await;
    assert!(play.api().calls_of("clear_revert").is_empty(), "nothing is staged");

    play.succeeds();
    play.read().await;
    play.api().answer("messages", two_turns());
    let gone = play.rewind("msg_7", false).await;
    assert!(matches!(gone, Err(DriverError::NotRecorded)));
    play.api().answer("messages", two_turns());
    let answer = play.rewind("msg_5:text", false).await;
    assert!(matches!(answer, Err(DriverError::NotRecorded)), "that isn't the user's");
}

/// About to rewind to before `msg_4`. Nothing is staged so far, and once Codeg
/// has staged that, a rewind to before `staged` is.
async fn rewinding(staged: Option<&str>) -> Play {
    let play = Play::opened().await;
    play.api().answer("messages", two_turns());
    play.stands(None);
    play.stands(staged);
    play
}

#[tokio::test(start_paused = true)]
async fn a_rewind_another_client_changed_meanwhile_isnt_finished() {
    // By one of its own.
    let play = rewinding(Some("msg_1")).await;
    let error = play.rewind("msg_4", false).await.unwrap_err();
    assert_eq!(failure(error).message, rewind::ELSEWHERE);
    assert_eq!(play.told(), [rewind::ELSEWHERE]);
    // That one goes to the same message now, which doesn't make it Codeg's.
    play.stands(Some("msg_4"));
    let outcome = play.send("a", "t1", "hello").await.unwrap();
    assert!(matches!(outcome, DispatchOutcome::Rejected { .. }));

    // By undoing it.
    let undone = rewinding(None).await;
    undone.api().answer("messages", two_turns());
    let error = undone.rewind("msg_4", false).await.unwrap_err();
    assert!(failure(error).message.contains("undone"));
    undone.stands(Some("msg_4"));
    let outcome = undone.send("a", "t1", "hello").await.unwrap();
    assert!(matches!(outcome, DispatchOutcome::Rejected { .. }));

    for play in [play, undone] {
        for name in ["commit_revert", "clear_revert", "prompt"] {
            assert!(play.api().calls_of(name).is_empty(), "{name}");
        }
        assert!(play.cuts().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn a_rewind_whose_staging_got_no_answer_is_finished_or_cleared() {
    // It was staged.
    let play = rewinding(Some("msg_4")).await;
    play.api().fail("stage_revert", unclear());
    play.rewind("msg_4", false).await.unwrap();
    assert_eq!(play.api().calls_of("commit_revert").len(), 1);
    assert_eq!(play.cuts(), [play.item("msg_4").as_str()]);

    // It wasn't, until later.
    let play = rewinding(None).await;
    play.api().fail("stage_revert", unclear());
    play.rewind("msg_4", false).await.unwrap_err();
    play.stands(Some("msg_4"));
    play.run("a", "t1").await;
    assert_eq!(play.api().calls_of("clear_revert").len(), 1);
    assert!(play.api().calls_of("commit_revert").is_empty() && play.cuts().is_empty());

    // Another client's is.
    let play = rewinding(Some("msg_1")).await;
    play.api().fail("stage_revert", unclear());
    let error = play.rewind("msg_4", false).await.unwrap_err();
    assert_eq!(failure(error).message, rewind::ELSEWHERE);
    assert_eq!(play.told(), [rewind::ELSEWHERE]);
    let names = play.api().names();
    assert!(!names.contains(&"commit_revert") && !names.contains(&"clear_revert"));
    assert!(play.cuts().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_rewind_whose_end_got_no_answer_is_what_the_session_says() {
    // It is done.
    let play = rewinding(Some("msg_4")).await;
    play.api().fail("commit_revert", unclear());
    play.rewind("msg_4", false).await.unwrap();
    assert_eq!(play.cuts().len(), 1);

    // It is staged still: the next message would do it.
    let play = rewinding(Some("msg_4")).await;
    play.api().fail("commit_revert", unclear());
    play.stands(Some("msg_4"));
    play.rewind("msg_4", false).await.unwrap_err();
    assert_eq!(play.api().calls_of("clear_revert").len(), 1);
    assert!(play.cuts().is_empty());

    // Another client's took its place.
    let play = rewinding(Some("msg_4")).await;
    play.api().fail("commit_revert", unclear());
    play.stands(Some("msg_1"));
    let error = play.rewind("msg_4", false).await.unwrap_err();
    assert_eq!(failure(error).message, rewind::ELSEWHERE);
    assert!(play.api().calls_of("clear_revert").is_empty(), "it isn't Codeg's to undo");
    assert!(play.cuts().is_empty());

    // Another client undid it.
    let play = rewinding(Some("msg_4")).await;
    play.api().fail("commit_revert", unclear());
    play.api().answer("messages", two_turns());
    play.rewind("msg_4", false).await.unwrap_err();
    assert!(play.cuts().is_empty());
    // And staged the same again.
    play.stands(Some("msg_4"));
    let outcome = play.send("a", "t1", "hello").await.unwrap();
    assert!(matches!(outcome, DispatchOutcome::Rejected { .. }));
    assert!(play.api().calls_of("clear_revert").is_empty(), "it isn't Codeg's to undo");

    // Nobody says, until the next message.
    let play = rewinding(Some("msg_4")).await;
    play.api().fail("commit_revert", unclear());
    play.api().fail("session", unclear());
    play.rewind("msg_4", false).await.unwrap_err();
    assert!(play.cuts().is_empty());
    play.run("a", "t1").await;
    assert_eq!(play.cuts(), [play.item("msg_4").as_str()]);
}

#[tokio::test(start_paused = true)]
async fn a_rewind_that_cant_bring_the_files_back_is_undone() {
    let play = Play::opened().await;
    play.api().answer("messages", two_turns());
    let staged = json!({ "messageID": "msg_4" });
    play.api().answer("stage_revert", staged.clone());
    play.stands(None);
    // Looked at, and cleared.
    let folder = json!({ "directory": "/project" });
    let info = json!({ "id": play.session(), "location": folder, "revert": staged });
    play.api().answer("session", info.clone());
    play.api().answer("session", info);
    let error = play.rewind("msg_4", true).await.unwrap_err();
    assert!(failure(error).message.contains("no earlier versions"));
    assert_eq!(play.api().calls_of("clear_revert").len(), 1);
    assert!(play.api().calls_of("commit_revert").is_empty());
    assert!(play.cuts().is_empty());

    play.api().answer("messages", two_turns());
    play.stands(None);
    play.stands(Some("msg_4"));
    play.rewind("msg_4", true).await.unwrap();
    assert_eq!(play.cuts().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn another_clients_rewind_is_told_and_followed() {
    let play = Play::resumed(json!({})).await;
    let revert = json!({ "revert": { "messageID": "msg_4" } });
    play.says("session.revert.staged", revert.clone());
    play.says("session.revert.staged", revert);
    play.read().await;
    assert_eq!(play.told().len(), 1);
    play.says("session.revert.committed", json!({ "to": "msg_4" }));
    play.read().await;
    assert_eq!(play.cuts(), ["s0:opencode:ses_a:msg_4"]);
}

// -- one text, and the end

fn title() -> OpenSession {
    OpenSession {
        one_shot: Some(OneShot {
            system_prompt: "Write a title.".to_owned(),
            title: "Title".to_owned(),
        }),
        ..opening()
    }
}

#[tokio::test(start_paused = true)]
async fn one_text_is_written_without_a_session() {
    let play = Play::new().await;
    play.api().answer("generate_text", json!("Tidy up"));
    play.open(title()).await;
    let folder = play.server.launches()[0].current_dir.clone();
    assert_eq!(folder, Some(std::env::temp_dir()), "not the conversation's");
    let outcome = play.send("a", "t1", "hello").await.unwrap();
    assert_eq!(outcome, DispatchOutcome::Accepted);
    play.read().await;
    assert_eq!(play.told(), ["Tidy up"]);
    assert_eq!(play.ends(), [ended("t1", StopReason::EndTurn)]);
    play.close().await.unwrap().unwrap();
    for name in ["create_session", "messages", "goal", "interrupt"] {
        assert!(play.api().calls_of(name).is_empty(), "{name}");
    }

    let play = Play::new().await;
    let held = play.api().hold("generate_text");
    play.open(title()).await;
    play.send("a", "t1", "hello").await.unwrap();
    play.cancel().await.unwrap().unwrap();
    play.read().await;
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
    assert_eq!(play.driver.stop_verdict(FENCE), StopVerdict::Settle);
    drop(held);
}

#[tokio::test(start_paused = true)]
async fn closing_waits_for_the_end_of_what_runs_and_is_quiet_afterwards() {
    let play = Play::opened().await;
    play.run("a", "t1").await;
    let session = play.session();
    play.api().answer("active_sessions", json!([session, "ses_child"]));
    play.api().answer("active_sessions", json!([session]));
    let waiting = tokio::spawn({
        let driver = Arc::clone(&play.driver);
        async move { driver.exited(FENCE).await }
    });
    let closing = play.close();
    play.api().called("interrupt", 2).await;
    play.read().await;
    assert_eq!(play.server.ended(), (0, 0), "it would stay claimed");
    play.says("session.execution.interrupted", json!({ "reason": "user" }));
    closing.await.unwrap().unwrap();
    assert_eq!(play.server.ended(), (1, 0));
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
    assert!(play.api().calls_of("delete_session").is_empty());

    let log = play.host.log();
    play.starts();
    play.server.say(Inbound::Exited(ExitReport::default()));
    play.read().await;
    assert_eq!(play.host.log(), log);
    assert!(!waiting.is_finished(), "a close is no exit");
    waiting.abort();
    let late = play.driver.prompt(FENCE, dispatch("b", "t2", "hello")).await;
    assert!(matches!(late, DispatchOutcome::Rejected { .. }));
    play.close().await.unwrap().unwrap();
    assert_eq!(play.server.ended(), (1, 0));
}

#[tokio::test(start_paused = true)]
async fn closing_ends_what_runs_though_nothing_is_said_of_jobs_and_sessions() {
    let play = Play::opened().await;
    play.run("a", "t1").await;
    let _stuck = play.api().hold("jobs");
    for _ in 0..100 {
        play.api().fail("active_sessions", unclear());
    }
    let closing = play.close();
    play.api().called("interrupt", 1).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(play.server.ended(), (0, 0), "it would stay claimed");
    play.says("session.execution.interrupted", json!({ "reason": "user" }));
    closing.await.unwrap().unwrap();
    assert_eq!(play.server.ended(), (1, 0));
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
    let asked = play.api().names();
    let stopped = asked.iter().position(|name| *name == "interrupt");
    assert!(stopped < asked.iter().rposition(|name| *name == "jobs"));
}

#[tokio::test(start_paused = true)]
async fn closing_stops_again_what_the_first_interrupt_didnt() {
    for is_answered in [false, true] {
        let play = Play::opened().await;
        play.run("a", "t1").await;
        let session = play.session();
        if !is_answered {
            play.api().fail("interrupt", unclear());
        }
        play.api().answer("active_sessions", json!([session]));
        let closing = play.close();
        play.api().called("interrupt", 2).await;
        play.says("session.execution.interrupted", json!({ "reason": "user" }));
        closing.await.unwrap().unwrap();
        // Another server would go on with a turn that was left running.
        let own = json!({ "session": session });
        assert_eq!(play.api().calls_of("interrupt"), [own.clone(), own]);
        assert_eq!(play.server.ended(), (1, 0));
        assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_session_nothing_was_said_in_goes_with_its_connection() {
    let play = Play::opened().await;
    play.close().await.unwrap().unwrap();
    let deleted = play.api().calls_of("delete_session");
    assert_eq!(deleted, [json!({ "session": play.session() })]);

    let play = Play::resumed(json!({})).await;
    play.close().await.unwrap().unwrap();
    assert!(play.api().calls_of("delete_session").is_empty(), "it isn't Codeg's");
}

#[tokio::test(start_paused = true)]
async fn a_session_whose_only_message_never_got_there_stays_for_its_conversation() {
    let play = Play::opened().await;
    play.api().fail("prompt", refused(400, "InvalidRequestError", "File is too large"));
    let outcome = play.send("a", "t1", "hello").await.unwrap();
    assert!(matches!(outcome, DispatchOutcome::Rejected { .. }));
    play.close().await.unwrap().unwrap();
    assert!(play.api().calls_of("delete_session").is_empty());

    let play = Play::new().await;
    play.api().answer("commands", json!([{ "name": "goal" }]));
    play.open(opening()).await;
    let outcome = play.send("a", "t1", "/goal pause").await.unwrap();
    assert_eq!(outcome, DispatchOutcome::Handled);
    play.close().await.unwrap().unwrap();
    assert!(play.api().calls_of("delete_session").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_server_that_doesnt_answer_is_killed_and_a_hung_call_is_let_go() {
    let play = Play::opened().await;
    let held = play.api().hold("prompt");
    let (sending, _) = play.sent("a", "t1", "hello").await;
    play.api().answer("active_sessions", json!([play.session()]));
    let stuck = play.api().hold("interrupt");
    play.close().await.unwrap().unwrap();
    assert_eq!(play.server.ended(), (1, 1));
    assert_eq!(play.ends(), [ended("t1", StopReason::Cancelled)]);
    drop((held, stuck));
    assert_eq!(sending.await.unwrap(), DispatchOutcome::Admitted);
    assert_eq!(play.ends().len(), 1);
}
