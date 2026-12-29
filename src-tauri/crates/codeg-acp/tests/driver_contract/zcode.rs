//! The ZCode driver's adapter: the driver on a server the script plays
//! (`drivers::zcode::scripted`), which the conversations of one launch share. For
//! each beat the script changes the rows and the state of a conversation the way
//! ZCode 4.2.1 does (`tests/recordings/zcode/4.2.1`), and says so.
//!
//! - What outlives a turn is asked through a sub-agent in the background, by an
//!   MCP server: a permission would be that of a call, which would be shown, and
//!   be open when the turn ends.
//! - ZCode takes back nothing of what it wrote, so nothing is half-streamed.
//! - A frame it sends twice is known by its count. What it may say again is a row
//!   as it is, and all there is, in a snapshot: that is how the end of a turn
//!   comes again.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use codeg_acp::driver::{create_driver, AgentDriver, DriverContext, DriverError, Fence};
use codeg_acp::drivers::zcode::pool::ExitReport;
use codeg_acp::drivers::zcode::scripted::{ScriptedPool, ScriptedServer};
use codeg_acp::drivers::zcode::transport::{ApiError, Inbound};
use codeg_acp::drivers::zcode::types::topic_of;
use codeg_acp::drivers::zcode::{declared_caps, ZCodeFactory};
use codeg_protocol::agent::{
    AgentInstanceId, CredentialBinding, ItemId, ResolvedLaunch, SessionCapabilities,
};
use codeg_protocol::models::agent::AgentType;
use serde_json::{json, Map, Value};
use tokio::sync::oneshot;

use crate::harness::{Beat, Call, DriverUnderTest, ProcessMode, SessionUnderTest};
use crate::scenarios::{Grade, Scenario, TurnEndPath};

/// The request for the command that runs, and the MCP server's.
const COMMAND_ASK: &str = "perm_command";
const SERVER_ASK: &str = "mcp-elicit-1";

/// The ZCode driver over scripted servers.
#[derive(Default)]
pub struct ZCodeUnderTest {
    pool: Arc<ScriptedPool>,
    /// How many sessions there were.
    opened: AtomicUsize,
}

#[async_trait]
impl DriverUnderTest for ZCodeUnderTest {
    fn name(&self) -> &str {
        "zcode"
    }

    fn modes(&self) -> Vec<ProcessMode> {
        vec![ProcessMode::Pooled]
    }

    fn supports(&self, scenario: Scenario) -> Result<(), &'static str> {
        match scenario {
            Scenario::Dispatch(Grade::Handled) => {
                Err("the scenario's prompt is not a command Codeg runs itself")
            }
            Scenario::UpsertWithoutStart => {
                Err("nothing is replayed: after a break there is a snapshot of all rows")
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
        let server = self.pool.server();
        let session = format!("sess_{}", self.opened.fetch_add(1, Ordering::Relaxed));
        let created = json!({ "type": "createSession", "sessionId": session });
        server.answer("createSession", json!({ "status": "accepted", "result": created }));
        let held = match scenario {
            Scenario::StuckDispatch => Some(server.hold("sendText")),
            Scenario::Dispatch(Grade::Rejected) => {
                let reason = "guard.actionUnavailable";
                server.answer("sendText", json!({ "status": "rejected", "reasonCode": reason }));
                None
            }
            _ => None,
        };
        let script = Arc::new(Mutex::new(Script::new(scenario, session, Arc::clone(&server))));
        on_call(&server, &script, "follow", Script::followed);
        on_call(&server, &script, "sendText", Script::prompted);
        on_call(&server, &script, "resolveInteraction", Script::answered);

        let factory = ZCodeFactory::new(self.pool.clone());
        let driver = create_driver(&factory, fence, launch(), ctx).await?;
        Ok(Box::new(ZCodeSession {
            driver,
            script,
            _held: held,
        }))
    }
}

fn launch() -> ResolvedLaunch {
    ResolvedLaunch {
        instance: AgentInstanceId::default_for(AgentType::ZCode),
        // Never started: the server is in memory.
        program: PathBuf::from("zcode"),
        args: Vec::new(),
        env_set: BTreeMap::new(),
        env_remove: Vec::new(),
        home: BTreeMap::new(),
        credential_binding: CredentialBinding::new("zcode:driver-contract"),
        provider_binding: None,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// From now on the script does `then` whenever `name` was called.
fn on_call(
    server: &Arc<ScriptedServer>,
    script: &Arc<Mutex<Script>>,
    name: &'static str,
    then: fn(&mut Script, &Value),
) {
    let (server, script) = (Arc::clone(server), Arc::clone(script));
    tokio::spawn(async move {
        let mut nth = 1;
        loop {
            let call = server.called(name, nth).await;
            then(&mut lock(&script), &call);
            nth += 1;
        }
    });
}

/// A conversation as ZCode has it.
struct Conversation {
    /// How many frames there were.
    seq: u64,
    rows: BTreeMap<u64, Value>,
    state: Map<String, Value>,
}

impl Conversation {
    fn new() -> Self {
        // The model the driver asks for.
        let model = json!({ "provider": "custom:codeg", "model": "fake-1" });
        Self {
            seq: 1,
            rows: BTreeMap::new(),
            state: Map::from_iter([("config".to_owned(), model)]),
        }
    }
}

/// The server's side of one session.
struct Script {
    scenario: Scenario,
    session: String,
    server: Arc<ScriptedServer>,
    /// The session's, and its sub-agent's once there is one.
    conversations: BTreeMap<String, Conversation>,
    /// The op id of the prompt the harness is about to send.
    op_id: String,
    /// The ids of the commands that sent messages.
    commands: Vec<String>,
    writes: Vec<String>,
    /// The messages the agent hasn't, each with its command.
    queue: Vec<(String, String)>,
    /// The header of the turn that runs.
    turn: Option<Value>,
    /// That of the last one that is over.
    ended: Option<Value>,
    /// The command that runs.
    call: Option<Value>,
}

impl Script {
    fn new(scenario: Scenario, session: String, server: Arc<ScriptedServer>) -> Self {
        let conversation = (session.clone(), Conversation::new());
        Self {
            scenario,
            session,
            server,
            conversations: BTreeMap::from([conversation]),
            op_id: String::new(),
            commands: Vec::new(),
            writes: Vec::new(),
            queue: Vec::new(),
            turn: None,
            ended: None,
            call: None,
        }
    }

    // -- what the driver calls ---------------------------------------------

    fn followed(&mut self, call: &Value) {
        let session = call["session"].as_str().unwrap_or_default();
        // Another session's script has its own.
        if self.conversations.contains_key(session) {
            self.shows(session);
        }
    }

    fn prompted(&mut self, call: &Value) {
        let id = call["id"].as_str().unwrap_or_default().to_owned();
        // ZCode does only once what is sent under one id.
        if call["session"] != self.session.as_str() || self.commands.contains(&id) {
            return;
        }
        self.commands.push(id.clone());
        self.writes.push(self.op_id.clone());
        if matches!(
            self.scenario,
            Scenario::StuckDispatch | Scenario::Dispatch(Grade::Rejected | Grade::Unknown)
        ) {
            return;
        }
        let text = call["payload"]["text"].as_str().unwrap_or_default();
        self.queue.push((id, text.to_owned()));
        let is_admitted_only = self.scenario == Scenario::Dispatch(Grade::AdmittedThenAccepted);
        if self.turn.is_some() || is_admitted_only {
            let queue = self.queued();
            self.changes(Vec::new(), queue);
        } else {
            self.takes_up();
        }
    }

    fn answered(&mut self, call: &Value) {
        if call["session"] == self.session.as_str() {
            let interaction = call["payload"]["interactionId"].as_str();
            let asks = self.asks_without(interaction.unwrap_or_default());
            self.changes(Vec::new(), asks);
        }
    }

    // -- what it says ------------------------------------------------------

    fn frame(&self, session: &str, from: u64, to: u64, payload: Value) {
        let frame = json!({
            "topic": topic_of(session), "fromSeq": from, "toSeq": to, "payload": payload,
        });
        let frame = serde_json::from_value(frame).expect("a frame is read");
        self.server.say(Inbound::Frame(frame));
    }

    /// All there is of `session`.
    fn shows(&self, session: &str) {
        let conversation = &self.conversations[session];
        let rows: Vec<&Value> = conversation.rows.values().collect();
        let first = conversation.rows.keys().next();
        let mut snapshot = json!(conversation.state);
        snapshot["sessionId"] = json!(session);
        snapshot["logEpoch"] = json!("epoch");
        snapshot["seq"] = json!(conversation.seq);
        snapshot["rows"] = json!({ "totalCount": rows.len(), "firstRowId": first, "window": rows });
        let payload = json!({ "kind": "snapshot", "snapshot": snapshot });
        self.frame(session, 0, conversation.seq, payload);
    }

    /// The session's own conversation has `rows`, new or changed, and `state`.
    fn changes(&mut self, rows: Vec<Value>, state: Value) {
        let Some(conversation) = self.conversations.get_mut(&self.session) else {
            return;
        };
        let mut deltas = Vec::new();
        for row in rows {
            let id = row["rowId"].as_u64().expect("a row has an id");
            let is_new = conversation.rows.insert(id, row.clone()).is_none();
            let op = if is_new { "row.appended" } else { "row.upserted" };
            deltas.push(json!({ "op": op, "row": row }));
        }
        if let Value::Object(patch) = state {
            deltas.push(json!({ "op": "state.updated", "patch": patch }));
            conversation.state.extend(patch);
        }
        let from = conversation.seq;
        conversation.seq += 1;
        let payload = json!({ "kind": "deltas", "deltas": deltas });
        self.frame(&self.session, from, from + 1, payload);
    }

    /// The `nth` new row, counted from 0, of the turn that runs.
    fn row(&self, nth: u64, entity: &str, kind: &str, body: Value) -> Value {
        let turn = self.turn.as_ref().map(|header| header["turnId"].clone());
        self.row_of(turn.unwrap_or_default(), nth, entity, kind, body)
    }

    fn row_of(&self, turn: Value, nth: u64, entity: &str, kind: &str, body: Value) -> Value {
        let last = self.conversations[&self.session].rows.keys().next_back();
        let mut row = body;
        row["rowId"] = json!(last.copied().unwrap_or(0) + 1 + nth);
        row["turnId"] = turn;
        row["entityId"] = json!(entity);
        row["createdAt"] = json!(1_000);
        row["kind"] = json!(kind);
        row
    }

    fn queued(&self) -> Value {
        let item = |(command, text): &(String, String)| {
            json!({
                "queueItemId": format!("queue_{command}"), "sourceCommandId": command,
                "text": text,
            })
        };
        let items: Vec<Value> = self.queue.iter().map(item).collect();
        json!({ "queue": { "items": items, "autoDrain": true } })
    }

    /// The state's requests but for `interaction`, and for those with an answer:
    /// ZCode drops one as it accepts that.
    fn asks_without(&self, interaction: &str) -> Value {
        let answers = self.server.calls_of("resolveInteraction");
        let is_answered = |ask: &Value| {
            let mut own = answers.iter().filter(|call| call["session"] == self.session.as_str());
            own.any(|call| call["payload"]["interactionId"] == ask["interactionId"])
        };
        let state = &self.conversations[&self.session].state;
        let asks = state.get("pendingInteractions").and_then(Value::as_array);
        let mut asks = asks.cloned().unwrap_or_default();
        asks.retain(|ask| ask["interactionId"] != interaction && !is_answered(ask));
        json!({ "pendingInteractions": asks })
    }

    /// A turn begins, for `command`: its header, which is told with the state.
    fn begins(&mut self, origin: &str, turn: &str, command: &str) -> (Value, Value) {
        let header = json!({
            "origin": origin, "executionKind": "agent", "sourceCommandId": command,
            "state": "running", "startedAt": 1_000,
        });
        let header = self.row_of(json!(turn), 0, turn, "turnHeader", header);
        self.turn = Some(header.clone());
        let work = json!({
            "kind": "primaryTurn", "foregroundExecutionId": format!("run_{turn}"),
            "sourceCommandId": command,
        });
        let control = json!({ "activeWorks": [work], "lastError": null, "apiRetry": null });
        (header, json!({ "control": control }))
    }

    /// The agent takes up the first message that waits, with a turn of its own.
    fn takes_up(&mut self) {
        if self.queue.is_empty() {
            return;
        }
        let (command, text) = self.queue.remove(0);
        let turn = format!("msg_{command}");
        let (header, mut state) = self.begins("userInput", &turn, &command);
        state["queue"] = self.queued()["queue"].clone();
        let input = json!({ "text": text, "origin": "realUser", "sourceCommandId": command });
        let input = self.row(1, &turn, "userInput", input);
        self.changes(vec![header, input], state);
    }

    /// Background work has ended, and the agent is told so.
    fn begins_itself(&mut self) {
        let (header, state) = self.begins("backgroundResult", "msg_wake", "zcodes-own");
        self.changes(vec![header], state);
    }

    fn command(&self, nth: u64, call: &str, tool: &str, status: &str, input: Value) -> Value {
        let body = json!({
            "assistantResponseId": "msg_works", "toolCallId": call, "toolName": tool,
            "status": status, "inputText": input.to_string(), "input": input,
        });
        self.row(nth, call, "toolCall", body)
    }

    /// A sub-agent in the background, one of whose MCP servers asks, and a command
    /// that needs a permission.
    fn works(&mut self) {
        let child = format!("{}_agent", self.session);
        let input = json!({ "description": "look", "prompt": "Look", "run_in_background": true });
        let mut launch = self.command(0, "call_agent", "Agent", "success", input);
        launch["output"] = json!({ "text": "Async agent launched successfully." });
        let agent = json!({
            "parentToolCallId": "call_agent", "subagentType": "Explore", "status": "running",
            "summaryText": "look", "childSessionId": child, "backgrounded": true,
            "workId": "agent_look",
        });
        let agent = self.row(1, "agent_look", "subagent", agent);
        let input = json!({ "command": "cargo test" });
        let call = self.command(2, "call_command", "Bash", "pendingApproval", input);
        self.call = Some(call.clone());

        let running = json!({
            "childSessionId": child, "agentId": "agent_look", "toolCallId": "call_agent",
            "subagentType": "Explore", "title": "look", "status": "running",
            "stopControl": { "taskId": "agent_look", "executionId": "run_agent" },
        });
        let work = json!({
            "workId": "agent_look", "kind": "subagent", "title": "look", "status": "running",
            "startedAt": 1_000, "cancellable": true, "childSessionId": child,
        });
        let permission = json!({
            "kind": "permission", "toolCallId": "call_command", "toolName": "Bash",
            "summary": "", "detail": { "command": "cargo test" },
            "options": [
                { "optionId": "allowOnce", "label": "Allow once", "kind": "allowOnce" },
                { "optionId": "deny", "label": "Deny", "kind": "deny" },
            ],
        });
        let mut question = asks_to_sign_in();
        question["origin"] =
            json!({ "kind": "subagent", "agentType": "Explore", "childSessionId": child });
        let state = json!({
            "subagents": { "childSessionIds": [child], "running": [running] },
            "backgroundWorks": [work],
            "pendingInteractions": [
                { "interactionId": COMMAND_ASK, "payload": permission },
                { "interactionId": SERVER_ASK, "payload": question },
            ],
        });
        let mut looks = Conversation::new();
        let turn = json!("msg_look");
        let header = json!({ "origin": "userInput", "state": "running" });
        let input = json!({ "text": "Look", "origin": "realUser" });
        for (id, kind, mut row) in [(1, "turnHeader", header), (2, "userInput", input)] {
            row["rowId"] = json!(id);
            row["turnId"] = turn.clone();
            row["entityId"] = turn.clone();
            row["createdAt"] = json!(1_000);
            row["kind"] = json!(kind);
            looks.rows.insert(id, row);
        }
        self.conversations.insert(child, looks);
        self.changes(vec![launch, agent, call], state);
    }

    /// The command ends as `status`, and what it asked is over: another client
    /// allowed it, or the turn was stopped.
    fn command_ends(&mut self, status: &str) {
        let Some(mut call) = self.call.take() else {
            return;
        };
        call["status"] = json!(status);
        let asks = self.asks_without(COMMAND_ASK);
        self.changes(vec![call], asks);
    }

    /// The turn that runs is over: its header says how.
    fn ends(&mut self, how: &str, last_error: Value) {
        let Some(mut header) = self.turn.take() else {
            return;
        };
        header["state"] = json!(how);
        header["endedAt"] = json!(2_000);
        self.ended = Some(header.clone());
        let control = json!({ "activeWorks": [], "lastError": last_error, "apiRetry": null });
        self.changes(vec![header], json!({ "control": control }));
    }

    fn succeeds(&mut self) {
        self.command_ends("success");
        let says = |text: &str, state: &str| {
            json!({ "assistantResponseId": "msg_reply", "text": text, "state": state })
        };
        let mut reply = self.row(0, "msg_reply", "assistantText", says("All tests", "streaming"));
        self.changes(vec![reply.clone()], Value::Null);
        reply["text"] = json!("All tests pass.");
        reply["state"] = json!("complete");
        self.changes(vec![reply], Value::Null);
        self.ends("completedSuccess", Value::Null);
    }

    /// The plan is used up.
    fn fails(&mut self) {
        self.command_ends("success");
        let attribution = json!({
            "source": "provider", "reason": "rate_limited", "statusCode": 429,
            "providerErrorCode": "1308", "providerId": "custom:codeg", "modelId": "fake-1",
        });
        let error = json!({
            "code": "model_rate_limited", "message": "Too many requests.", "source": "provider",
            "at": 1_500,
            "underlyingErrorMessage": "Usage limit reached for 5 hour",
            "attribution": attribution,
        });
        self.ends("failed", error);
    }

    fn is_stopped(&mut self) {
        self.command_ends("cancelled");
        self.ends("completedInterrupted", Value::Null);
    }

    /// The header of the last turn that is over is sent once more, as when
    /// something else in it changed, and then all there is.
    fn repeats_the_end(&mut self) {
        let header = self.ended.clone();
        self.changes(header.into_iter().collect(), Value::Null);
        self.shows(&self.session);
    }
}

/// What an MCP server asks, of no call.
fn asks_to_sign_in() -> Value {
    json!({
        "kind": "userInput", "prompt": "Sign in", "freeText": false,
        "toolName": "McpElicitation",
        "questions": [{
            "question": "Go on?", "header": "Go on",
            "options": [{ "value": "true", "label": "Yes" }, { "value": "false", "label": "No" }],
        }],
    })
}

struct ZCodeSession {
    driver: Arc<dyn AgentDriver>,
    script: Arc<Mutex<Script>>,
    /// Keeps a prompt from being answered.
    _held: Option<oneshot::Sender<()>>,
}

#[async_trait]
impl SessionUnderTest for ZCodeSession {
    fn driver(&self) -> Arc<dyn AgentDriver> {
        self.driver.clone()
    }

    fn declared(&self) -> SessionCapabilities {
        declared_caps()
    }

    fn prepare(&self, call: Call<'_>) {
        let Call::Prompt(dispatch) = call else {
            return;
        };
        let mut script = lock(&self.script);
        script.op_id = dispatch.op_id.clone();
        if script.scenario == Scenario::Dispatch(Grade::Unknown) {
            // Nothing says any more what became of it.
            for name in ["sendText", "command_record"] {
                for _ in 0..100 {
                    let error = ApiError::Unclear("timed out".to_owned());
                    script.server.fail(name, error);
                }
            }
        }
    }

    async fn beat(&self, beat: Beat) {
        let mut script = lock(&self.script);
        match beat {
            Beat::Work(_) => script.works(),
            Beat::End(_, TurnEndPath::EndTurn) => script.succeeds(),
            Beat::End(_, TurnEndPath::Failure) => script.fails(),
            Beat::End(_, TurnEndPath::Cancel) => script.is_stopped(),
            Beat::End(_, TurnEndPath::ProcessExit) => {
                script.server.say(Inbound::Exited(ExitReport::default()));
            }
            // What was sent meanwhile has waited for that.
            Beat::End(_, TurnEndPath::Superseded) => {
                script.command_ends("success");
                script.ends("completedSuccess", Value::Null);
                script.takes_up();
            }
            Beat::RepeatEnd(_) => script.repeats_the_end(),
            Beat::AgentTurn => script.begins_itself(),
            Beat::Confirm(..) => script.takes_up(),
            Beat::Aside => {
                let ask = json!({ "interactionId": SERVER_ASK, "payload": asks_to_sign_in() });
                script.changes(Vec::new(), json!({ "pendingInteractions": [ask] }));
            }
            // Not in the scenarios ZCode plays (`supports`).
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
