//! The OpenCode driver's adapter: the driver on a server the script plays
//! (`drivers::opencode::scripted`), one per connection, that says for each beat
//! what OpenCode 2.6.7 does (`tests/recordings/opencode/2.6.7-server`).
//!
//! - What outlives a turn is asked by a sub-agent in the background. It asks
//!   through a sub-agent of its own: its own call would be shown, and be open
//!   when the turn ends.
//! - OpenCode takes back nothing of what it wrote, so nothing is
//!   half-streamed.
//! - It says everything once and in order. Only what follows a broken stream
//!   may repeat what was known by then: that is how a terminal frame comes
//!   again.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use codeg_acp::driver::{create_driver, AgentDriver, DriverContext, DriverError, Fence};
use codeg_acp::drivers::opencode::client::ApiError;
use codeg_acp::drivers::opencode::events::{Inbound, Standing};
use codeg_acp::drivers::opencode::scripted::{ScriptedServer, ScriptedStarter};
use codeg_acp::drivers::opencode::server::ExitReport;
use codeg_acp::drivers::opencode::types::{Event, EventBody, GLOBAL_SESSION};
use codeg_acp::drivers::opencode::{declared_caps, OpenCodeFactory};
use codeg_protocol::agent::{
    AgentInstanceId, CredentialBinding, ItemId, ResolvedLaunch, SessionCapabilities,
};
use codeg_protocol::models::agent::AgentType;
use serde_json::{json, Value};
use tokio::sync::oneshot;

use crate::harness::{Beat, Call, DriverUnderTest, ProcessMode, SessionUnderTest};
use crate::scenarios::{Grade, Scenario, TurnEndPath};

/// The session of the sub-agent, and that of the sub-agent's own.
const CHILD: &str = "ses_child";
const GRANDCHILD: &str = "ses_grandchild";

/// The OpenCode driver over a scripted server.
pub struct OpenCodeUnderTest;

#[async_trait]
impl DriverUnderTest for OpenCodeUnderTest {
    fn name(&self) -> &str {
        "opencode"
    }

    fn modes(&self) -> Vec<ProcessMode> {
        vec![ProcessMode::PerConversation]
    }

    fn supports(&self, scenario: Scenario) -> Result<(), &'static str> {
        match scenario {
            Scenario::Dispatch(Grade::Handled) => {
                Err("the scenario's prompt is not a command Codeg runs itself")
            }
            Scenario::UpsertWithoutStart => {
                Err("nothing is replayed: after a break the messages themselves are read")
            }
            _ => Ok(()),
        }
    }

    async fn open(
        &self,
        scenario: Scenario,
        _mode: ProcessMode,
        fence: Fence,
        ctx: DriverContext,
    ) -> Result<Box<dyn SessionUnderTest>, DriverError> {
        let starter = ScriptedStarter::new();
        let server = Arc::clone(&starter.server);
        // No session opens without one to run on.
        let model = json!({ "id": "fixture-model", "providerID": "fixture", "name": "Fixture" });
        server.api.answer("models", json!([model]));
        let held = match scenario {
            Scenario::StuckDispatch => Some(server.api.hold("prompt")),
            Scenario::Dispatch(Grade::Rejected) => {
                let refusal = r#"{"_tag":"InvalidRequestError","message":"No such model"}"#;
                server.api.fail("prompt", ApiError::refused(400, refusal));
                None
            }
            _ => None,
        };
        let script = Arc::new(Mutex::new(Script::new(scenario, Arc::clone(&server))));
        tokio::spawn(take_prompts(Arc::clone(&server), Arc::clone(&script)));
        tokio::spawn(take_interrupts(server, Arc::clone(&script)));

        let factory = OpenCodeFactory::with_starter(Arc::new(starter));
        let driver = create_driver(&factory, fence, launch(), ctx).await?;
        Ok(Box::new(OpenCodeSession {
            driver,
            script,
            _held: held,
        }))
    }
}

fn launch() -> ResolvedLaunch {
    ResolvedLaunch {
        instance: AgentInstanceId::default_for(AgentType::OpenCode),
        // Never started: the server is in memory.
        program: PathBuf::from("opencode"),
        args: Vec::new(),
        env_set: BTreeMap::new(),
        env_remove: Vec::new(),
        home: BTreeMap::new(),
        credential_binding: CredentialBinding::new("open_code:driver-contract"),
        provider_binding: None,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the server does with each message it is sent.
async fn take_prompts(server: Arc<ScriptedServer>, script: Arc<Mutex<Script>>) {
    let mut nth = 1;
    loop {
        let call = server.api.called("prompt", nth).await;
        lock(&script).prompted(&call["prompt"]);
        nth += 1;
    }
}

/// Closing interrupts what runs, and OpenCode ends it. A turn's `cancel` has a
/// beat of its own for that.
async fn take_interrupts(server: Arc<ScriptedServer>, script: Arc<Mutex<Script>>) {
    let mut nth = 1;
    loop {
        server.api.called("interrupt", nth).await;
        nth += 1;
        let mut script = lock(&script);
        if script.closing && script.running {
            script.interrupted();
        }
    }
}

/// A tool call: its session, its message, its own id.
#[derive(Clone, Copy)]
struct ToolRef<'a>(&'a str, &'a str, &'a str);

/// The server's side of one session.
struct Script {
    scenario: Scenario,
    server: Arc<ScriptedServer>,
    /// How many events there were; the ids of what they make are counted by it.
    told: u64,
    /// The op id of the prompt the harness is about to send.
    op_id: String,
    /// The messages it was sent, by the ids Codeg gave them.
    messages: Vec<String>,
    writes: Vec<String>,
    /// Those the agent hasn't got yet.
    inbox: Vec<String>,
    /// An execution runs.
    running: bool,
    /// The message whose command runs.
    works_in: Option<String>,
    /// The event that ended the last execution that is over.
    ended: Option<Value>,
    /// The harness closes the session.
    closing: bool,
}

impl Script {
    fn new(scenario: Scenario, server: Arc<ScriptedServer>) -> Self {
        Self {
            scenario,
            server,
            told: 0,
            op_id: String::new(),
            messages: Vec::new(),
            writes: Vec::new(),
            inbox: Vec::new(),
            running: false,
            works_in: None,
            ended: None,
            closing: false,
        }
    }

    // -- what the driver calls ---------------------------------------------

    /// The session the driver opened.
    fn session(&self) -> String {
        let created = self.server.api.calls_of("create_session");
        let id = created.first().and_then(|call| call["session"]["id"].as_str());
        id.expect("the driver created a session").to_owned()
    }

    fn prompted(&mut self, prompt: &Value) {
        let id = prompt["id"].as_str().unwrap_or_default().to_owned();
        // OpenCode takes a message it has already for the same one.
        if self.messages.contains(&id) {
            return;
        }
        self.messages.push(id.clone());
        self.writes.push(self.op_id.clone());
        if matches!(
            self.scenario,
            Scenario::StuckDispatch | Scenario::Dispatch(Grade::Rejected | Grade::Unknown)
        ) {
            return;
        }
        let item = json!({
            "type": "user", "delivery": "steer", "payload": { "text": prompt["text"] },
        });
        self.own("inbox.enqueued", json!({ "inboxID": id, "item": item }));
        self.inbox.push(id);
        // One that runs already takes it up before its next step.
        if !self.running {
            self.starts();
            if self.scenario != Scenario::Dispatch(Grade::AdmittedThenAccepted) {
                self.delivers();
            }
        }
    }

    // -- what it says ------------------------------------------------------

    /// Sends the event `kind`, and returns its frame.
    fn tell(&mut self, kind: &str, data: Value) -> Value {
        self.told += 1;
        let frame = json!({
            "id": format!("evt_{:04}", self.told),
            "created": 1_000 + self.told,
            "type": kind,
            "data": data,
        });
        self.send(frame.clone());
        frame
    }

    fn send(&self, frame: Value) {
        let event = Event::read(frame).expect("an event has a type");
        assert!(!matches!(event.body, EventBody::Unknown { .. }), "{event:?}");
        self.server.say(Inbound::Event(Box::new(event)));
    }

    /// `session.<what>` of `session`.
    fn of(&mut self, session: &str, what: &str, mut data: Value) -> Value {
        data["sessionID"] = json!(session);
        self.tell(&format!("session.{what}"), data)
    }

    /// The same, of the conversation's own.
    fn own(&mut self, what: &str, data: Value) -> Value {
        let session = self.session();
        self.of(&session, what, data)
    }

    fn starts(&mut self) {
        self.running = true;
        self.own("execution.started", json!({}));
    }

    /// The agent gets what waits.
    fn delivers(&mut self) {
        for id in std::mem::take(&mut self.inbox) {
            self.own("inbox.delivered", json!({ "inboxID": id }));
        }
    }

    /// The agent of `session` starts a message, whose id this is.
    fn step(&mut self, session: &str) -> String {
        let id = format!("msg_reply_{:04}", self.told);
        let data = json!({
            "assistantMessageID": id, "agent": "build", "started": 1_000 + self.told,
            "model": { "providerID": "fixture", "id": "fixture-model" },
        });
        self.of(session, "step.started", data);
        id
    }

    fn step_ends(&mut self, session: &str, message: &str, finish: &str) {
        let data = json!({ "assistantMessageID": message, "finish": finish });
        self.of(session, "step.ended", data);
    }

    fn tool(&mut self, what: &str, ToolRef(session, message, call): ToolRef<'_>, mut data: Value) {
        data["assistantMessageID"] = json!(message);
        data["id"] = json!(call);
        self.of(session, &format!("tool.{what}"), data);
    }

    /// The call runs.
    fn calls(&mut self, at: ToolRef<'_>, name: &str, input: Value) {
        self.tool("input.started", at, json!({ "name": name }));
        self.tool("input.ended", at, json!({ "text": "" }));
        self.tool("called", at, json!({ "input": input, "executed": false }));
    }

    fn asks(&mut self, id: &str, ToolRef(session, message, call): ToolRef<'_>) {
        let asked = json!({
            "id": id, "sessionID": session, "action": "shell",
            "resources": ["cargo test"], "save": ["cargo test *"],
            "source": { "type": "tool", "messageID": message, "id": call },
        });
        self.tell("permission.asked", asked);
    }

    /// The call launches a sub-agent, whose session is `child`, in the
    /// background.
    fn launches(&mut self, at: ToolRef<'_>, child: &str) {
        let input = json!({ "description": "look", "prompt": "Look", "agent": "general" });
        self.calls(at, "subagent", input);
        let folder = json!({ "directory": "/project" });
        let created = json!({ "parentID": at.0, "location": folder });
        self.of(child, "created", created);
        let works = json!({ "sessionID": child, "status": "running" });
        self.tool("progress", at, json!({ "metadata": works }));
        let info = json!({
            "kind": "subagent", "id": child, "sessionID": at.0, "status": "running",
            "title": "look", "time": { "started": 1_000 + self.told },
            "childSessionID": child, "agent": "General", "description": "look",
        });
        self.tell("experimental.job.updated", json!({ "info": info }));
        let content = json!([{ "type": "text", "text": "It works in the background." }]);
        self.tool("success", at, json!({ "content": content, "metadata": works }));
        self.of(child, "execution.started", json!({}));
    }

    /// A sub-agent in the background, whose own one asks, and a command that
    /// runs and asks too.
    fn works(&mut self) {
        let session = self.session();
        let message = self.step(&session);
        self.launches(ToolRef(&session, &message, "call_agent"), CHILD);
        let within = self.step(CHILD);
        self.launches(ToolRef(CHILD, &within, "call_further"), GRANDCHILD);
        let deepest = self.step(GRANDCHILD);
        self.asks("per_agent", ToolRef(GRANDCHILD, &deepest, "call_deepest"));

        let command = ToolRef(&session, &message, "call_command");
        self.calls(command, "shell", json!({ "command": "cargo test" }));
        self.asks("per_command", command);
        self.works_in = Some(message);
    }

    /// The command ends, and with it the step it was in.
    fn command_ends(&mut self) {
        let Some(message) = self.works_in.take() else {
            return;
        };
        let session = self.session();
        // Another client allowed it.
        let reply = json!({
            "sessionID": session, "requestID": "per_command", "reply": "once",
        });
        self.tell("permission.replied", reply);
        let content = json!([{ "type": "text", "text": "ok" }]);
        let data = json!({ "content": content, "metadata": { "status": "completed" } });
        self.tool("success", ToolRef(&session, &message, "call_command"), data);
        self.step_ends(&session, &message, "tool-calls");
    }

    /// `execution.<how>`: the execution is over.
    fn ends(&mut self, how: &str, data: Value) {
        let frame = self.own(&format!("execution.{how}"), data);
        self.running = false;
        self.ended = Some(frame);
    }

    fn succeeds(&mut self) {
        self.command_ends();
        let session = self.session();
        let message = self.step(&session);
        let part = |key: &str, text: &str| {
            json!({ "assistantMessageID": message, "ordinal": 0, key: text })
        };
        let reply = "All tests pass.";
        self.own("text.started", part("text", ""));
        self.own("text.delta", part("delta", reply));
        self.own("text.ended", part("text", reply));
        self.step_ends(&session, &message, "stop");
        self.ends("succeeded", json!({}));
    }

    /// The plan is used up.
    fn fails(&mut self) {
        self.command_ends();
        let session = self.session();
        let message = self.step(&session);
        let error = json!({
            "type": "provider.quota", "message": "You have used up your plan", "status": 429,
        });
        let data = json!({ "assistantMessageID": message, "error": error });
        self.own("step.failed", data);
        self.ends("failed", json!({ "error": error }));
    }

    fn interrupted(&mut self) {
        if let Some(message) = self.works_in.take() {
            let session = self.session();
            let error = json!({
                "type": "tool.execution",
                "message": "Command interrupted by the user before it started.",
            });
            let command = ToolRef(&session, &message, "call_command");
            self.tool("failed", command, json!({ "error": error }));
            let error = json!({ "type": "aborted", "message": "Step interrupted" });
            let data = json!({ "assistantMessageID": message, "error": error });
            self.own("step.failed", data);
        }
        self.ends("interrupted", json!({ "reason": "user" }));
    }

    /// The stream breaks and is opened again, and tells once more of the end of
    /// the last execution.
    fn repeats_the_end(&mut self) {
        let reason = "the connection was reset".to_owned();
        self.server.say(Inbound::Lost { reason });
        let running = self.running.then(|| self.session());
        self.server.say(Inbound::CaughtUp(Box::new(Standing {
            running: running.into_iter().collect(),
            ..Standing::default()
        })));
        if let Some(frame) = self.ended.clone() {
            self.send(frame);
        }
    }
}

struct OpenCodeSession {
    driver: Arc<dyn AgentDriver>,
    script: Arc<Mutex<Script>>,
    /// Keeps a prompt from being answered.
    _held: Option<oneshot::Sender<()>>,
}

#[async_trait]
impl SessionUnderTest for OpenCodeSession {
    fn driver(&self) -> Arc<dyn AgentDriver> {
        self.driver.clone()
    }

    fn declared(&self) -> SessionCapabilities {
        declared_caps()
    }

    fn prepare(&self, call: Call<'_>) {
        let mut script = lock(&self.script);
        let api = Arc::clone(&script.server.api);
        match call {
            Call::Prompt(dispatch) => {
                if script.scenario == Scenario::Dispatch(Grade::Unknown) {
                    // Nothing says any more what became of it.
                    for name in ["prompt", "inbox", "messages"] {
                        for _ in 0..100 {
                            api.fail(name, ApiError::Unclear("timed out".to_owned()));
                        }
                    }
                }
                script.op_id = dispatch.op_id.clone();
            }
            Call::Cancel | Call::Close => {
                script.closing = matches!(call, Call::Close);
                if script.running {
                    api.answer("interrupt", json!(true));
                    // It is still running if it is asked before it has ended.
                    api.answer("active_sessions", json!([script.session()]));
                }
            }
            Call::Respond(_) | Call::StopTask => {}
        }
    }

    async fn beat(&self, beat: Beat) {
        let mut script = lock(&self.script);
        match beat {
            Beat::Work(_) => script.works(),
            Beat::End(_, TurnEndPath::EndTurn) => script.succeeds(),
            Beat::End(_, TurnEndPath::Failure) => script.fails(),
            Beat::End(_, TurnEndPath::Cancel) => script.interrupted(),
            Beat::End(_, TurnEndPath::ProcessExit) => {
                script.running = false;
                script.server.say(Inbound::Exited(ExitReport::default()));
            }
            // The execution goes on with the prompt before its next step.
            Beat::End(_, TurnEndPath::Superseded) => {
                script.command_ends();
                script.delivers();
            }
            Beat::RepeatEnd(_) => script.repeats_the_end(),
            // A background command of an earlier turn has ended.
            Beat::AgentTurn => {
                let id = "msg_note".to_owned();
                let note = json!({ "text": "<background-result kind=\"shell\" />" });
                let item = json!({ "type": "synthetic", "delivery": "steer", "payload": note });
                script.own("inbox.enqueued", json!({ "inboxID": id, "item": item }));
                script.inbox.push(id);
                script.starts();
                script.delivers();
            }
            Beat::Confirm(..) => script.delivers(),
            // An MCP server asks.
            Beat::Aside => {
                let fields = json!([{ "key": "ok", "type": "boolean" }]);
                let form = json!({
                    "id": "frm_aside", "sessionID": GLOBAL_SESSION, "title": "Sign in",
                    "fields": fields,
                });
                script.tell("form.created", json!({ "form": form }));
            }
            // Not in the scenarios OpenCode plays (`supports`).
            Beat::Rejoin(_) => {}
        }
    }

    fn writes(&self) -> Vec<String> {
        lock(&self.script).writes.clone()
    }

    fn half_streamed(&self) -> Vec<ItemId> {
        Vec::new()
    }
}
