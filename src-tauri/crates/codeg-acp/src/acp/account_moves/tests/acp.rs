//! Changes of source on ACP connections. Each process of the agent is one scripted here:
//! it answers by itself what opens a session, and leaves its prompts to the
//! test.

use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;

use agent_client_protocol::{
    on_receive_notification, on_receive_request, Agent, Channel, Client, ConnectionTo,
    DynConnectTo, Error, Responder, UntypedMessage,
};
use serde_json::{json, Value};
use tokio::sync::{broadcast, Notify};
use tokio::task::JoinHandle;

use super::another_agent::{now_at, pick, picked, said_no, sending, talking, MESSAGE};
use super::delivery::{comes_to, known, message, send};
use super::*;
use crate::acp::error::AcpError;
use crate::acp::send_requests::PromptDelivery;
use crate::acp::types::{EventEnvelope, PromptSendOutcome};
use crate::commands::conversation_source::conversation_source_get_core;
use crate::db::service::conversation_stop_service;
use crate::driver::turn::Rest;

const LIMIT: &str = "You have reached your usage limit.";

/// How a process takes the request for its session.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Start {
    #[default]
    Opens,
    /// It answers with an error.
    Refuses,
    /// Not before [`Process::open`].
    Waits,
    /// It takes no option before it lists them ([`Process::list`]).
    ListsLate,
}

type Connect = dyn Fn(&ResolvedLaunch) -> DynConnectTo<Client> + Send + Sync;

/// The agent's processes, in the order they were started.
#[derive(Default)]
pub(super) struct Agents {
    started: Mutex<Vec<Arc<Process>>>,
    next: Mutex<VecDeque<Start>>,
}

impl Agents {
    /// What a launch connects to.
    pub(super) fn scripted(
        self: &Arc<Self>,
    ) -> Arc<Connect> {
        let agents = Arc::clone(self);
        Arc::new(move |launch: &ResolvedLaunch| {
            let (client_end, agent_end) = Channel::duplex();
            agents.start(launch.instance.clone(), agent_end);
            DynConnectTo::<Client>::new(client_end)
        })
    }

    /// How the next process starts.
    fn next(&self, start: Start) {
        lock(&self.next).push_back(start);
    }

    fn start(&self, on: AgentInstanceId, agent_end: Channel) {
        let mut started = lock(&self.started);
        let process = Arc::new(Process {
            on,
            start: lock(&self.next).pop_front().unwrap_or_default(),
            session: Mutex::new(if started.is_empty() { SESSION } else { FRESH }.to_owned()),
            model: Mutex::new("sonnet".to_owned()),
            listed: AtomicBool::new(false),
            asked: Mutex::new(Vec::new()),
            client: Mutex::new(None),
            opening: Mutex::new(None),
            prompts: Mutex::new(VecDeque::new()),
            exit: Notify::new(),
            gone: AtomicBool::new(false),
        });
        started.push(Arc::clone(&process));
        tokio::spawn(async move {
            let (asked, told, running) = (
                Arc::clone(&process),
                Arc::clone(&process),
                Arc::clone(&process),
            );
            let _ = Agent
                .builder()
                .on_receive_request(
                    async move |request: UntypedMessage,
                                responder: Responder<Value>,
                                client: ConnectionTo<Client>| {
                        asked.answer(request, responder, client)
                    },
                    on_receive_request!(),
                )
                .on_receive_notification(
                    async move |note: UntypedMessage, _client: ConnectionTo<Client>| {
                        lock(&told.asked).push((note.method.clone(), note.params.clone()));
                        Ok(())
                    },
                    on_receive_notification!(),
                )
                .connect_with(agent_end, async move |client: ConnectionTo<Client>| {
                    tokio::select! {
                        () = client.incoming_closed() => {}
                        () = running.exit.notified() => {}
                    }
                    Ok(())
                })
                .await;
            process.gone.store(true, Ordering::SeqCst);
        });
    }

    fn started(&self) -> usize {
        lock(&self.started).len()
    }

    /// The `index`th process, once it is started.
    async fn process(&self, index: usize) -> Arc<Process> {
        eventually("the process is started", || self.started() > index).await;
        Arc::clone(&lock(&self.started)[index])
    }
}

/// One process of the agent.
pub(super) struct Process {
    /// The source it was started for.
    on: AgentInstanceId,
    start: Start,
    /// The session it has open, or gives a new one.
    session: Mutex<String>,
    model: Mutex<String>,
    listed: AtomicBool,
    /// What it was sent, in order.
    asked: Mutex<Vec<(String, Value)>>,
    client: Mutex<Option<ConnectionTo<Client>>>,
    /// The request for its session, while it waits.
    opening: Mutex<Option<Responder<Value>>>,
    /// The prompts it didn't answer yet.
    prompts: Mutex<VecDeque<Responder<Value>>>,
    exit: Notify,
    gone: AtomicBool,
}

impl Process {
    fn answer(
        &self,
        request: UntypedMessage,
        responder: Responder<Value>,
        client: ConnectionTo<Client>,
    ) -> Result<(), Error> {
        lock(&self.client).get_or_insert(client);
        let params = &request.params;
        // The test may answer a prompt as soon as it is known to be here.
        let mut asked = lock(&self.asked);
        asked.push((request.method.clone(), params.clone()));
        if request.method == "session/prompt" {
            lock(&self.prompts).push_back(responder);
            return Ok(());
        }
        drop(asked);
        let answer = match request.method.as_str() {
            "initialize" => Ok(json!({
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": true}
            })),
            "session/new" | "session/load" => {
                if let Some(session) = params["sessionId"].as_str() {
                    *lock(&self.session) = session.to_owned();
                }
                match self.start {
                    Start::Refuses => Err(Error::new(-32603, "it doesn't start")),
                    Start::Waits => {
                        *lock(&self.opening) = Some(responder);
                        return Ok(());
                    }
                    Start::Opens | Start::ListsLate => Ok(self.opened()),
                }
            }
            "session/set_config_option" if !self.lists() => {
                Err(Error::new(-32602, "there is no such option yet"))
            }
            "session/set_config_option" => {
                let value = params["value"].as_str().expect("a value");
                *lock(&self.model) = value.to_owned();
                Ok(json!({"configOptions": self.options()}))
            }
            _ => Ok(json!({})),
        };
        responder.respond_with_result(answer)
    }

    fn lists(&self) -> bool {
        self.start != Start::ListsLate || self.listed.load(Ordering::SeqCst)
    }

    fn opened(&self) -> Value {
        let mut session = json!({
            "sessionId": lock(&self.session).clone(),
            "modes": {
                "currentModeId": "default",
                "availableModes": [
                    {"id": "default", "name": "Default"},
                    {"id": "plan", "name": "Plan"}
                ]
            }
        });
        if self.lists() {
            session["configOptions"] = self.options();
        }
        session
    }

    fn options(&self) -> Value {
        json!([{
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": lock(&self.model).clone(),
            "options": [
                {"value": "sonnet", "name": "Sonnet"},
                {"value": "opus", "name": "Opus"},
                {"value": "haiku", "name": "Haiku"}
            ]
        }])
    }

    // ── What it was asked ───────────────────────────────────────────────

    /// The params of every `method` it was sent.
    fn requests(&self, method: &str) -> Vec<Value> {
        lock(&self.asked)
            .iter()
            .filter(|(asked, _)| asked == method)
            .map(|(_, params)| params.clone())
            .collect()
    }

    /// The session it was asked to load.
    fn loaded(&self) -> Option<String> {
        let load = self.requests("session/load").pop()?;
        load["sessionId"].as_str().map(str::to_owned)
    }

    /// The models it was asked to run.
    fn models(&self) -> Vec<String> {
        self.requests("session/set_config_option")
            .iter()
            .map(|params| params["value"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The texts of each prompt.
    fn prompted(&self) -> Vec<Vec<String>> {
        let texts = |params: &Value| -> Vec<String> {
            let blocks = params["prompt"].as_array().unwrap().iter();
            blocks.map(|block| block["text"].as_str().unwrap().to_owned()).collect()
        };
        self.requests("session/prompt").iter().map(texts).collect()
    }

    /// The texts of the `index`th prompt, once it has it.
    async fn prompt(&self, index: usize) -> Vec<String> {
        eventually("the prompt reaches the agent", || self.prompted().len() > index).await;
        self.prompted().swap_remove(index)
    }

    fn is_gone(&self) -> bool {
        self.gone.load(Ordering::SeqCst)
    }

    // ── What it does ────────────────────────────────────────────────────

    fn client(&self) -> ConnectionTo<Client> {
        lock(&self.client).clone().expect("it was asked something")
    }

    fn update(&self, update: Value) {
        let session = lock(&self.session).clone();
        let update = json!({"sessionId": session, "update": update});
        let note = UntypedMessage::new("session/update", update).unwrap();
        self.client().send_notification(note).unwrap();
    }

    fn says(&self, text: &str) {
        self.update(json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": text}
        }));
    }

    /// It lists its options now.
    fn list(&self) {
        self.listed.store(true, Ordering::SeqCst);
        self.update(json!({
            "sessionUpdate": "config_option_update",
            "configOptions": self.options()
        }));
    }

    /// Its session opens ([`Start::Waits`]).
    fn open(&self) {
        let responder = lock(&self.opening).take().expect("it was asked for one");
        responder.respond_with_result(Ok(self.opened())).unwrap();
    }

    /// It asks whether it may run a command.
    fn asks(&self) -> JoinHandle<Result<Value, Error>> {
        let request = json!({
            "sessionId": lock(&self.session).clone(),
            "toolCall": {
                "toolCallId": "call-1",
                "title": "Run the tests",
                "kind": "execute",
                "status": "pending"
            },
            "options": [
                {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                {"optionId": "deny", "name": "Deny", "kind": "reject_once"}
            ]
        });
        let request = UntypedMessage::new("session/request_permission", request).unwrap();
        tokio::spawn(self.client().send_request(request).block_task())
    }

    /// It answers the oldest prompt.
    fn answers(&self, answer: Result<Value, Error>) {
        let responder = lock(&self.prompts).pop_front().expect("a prompt");
        responder.respond_with_result(answer).unwrap();
    }

    fn succeeds(&self) {
        self.says("Done.");
        self.answers(Ok(json!({"stopReason": "end_turn"})));
    }

    /// It refuses the prompt: its source is at its limit.
    fn hits_the_limit(&self) {
        let resets_at = (Utc::now() + chrono::Duration::days(2)).to_rfc3339();
        let error = json!({
            "code": -32003,
            "message": LIMIT,
            "data": {"resetsAt": resets_at}
        });
        self.answers(Err(serde_json::from_value(error).unwrap()));
    }
}

/// What the rest of Codeg hears of the turns' ends.
struct Ends(broadcast::Receiver<Arc<EventEnvelope>>);

impl Ends {
    async fn of(rig: &Rig, live: &Live) -> Self {
        let live = rig.manager.live_connection(&live.connection_id).await.unwrap();
        let stream = live.state.read().await.in_process_stream();
        Self(stream.subscribe())
    }

    /// The stop reasons told since the last look.
    fn told(&mut self) -> Vec<String> {
        let mut told = Vec::new();
        while let Ok(envelope) = self.0.try_recv() {
            if let AcpEvent::TurnComplete { stop_reason, .. } = &envelope.payload {
                told.push(stop_reason.clone());
            }
        }
        told
    }

    /// The stop reasons of all the turns that end, once one did.
    async fn all(&mut self) -> Vec<String> {
        let mut told = Vec::new();
        eventually("the turn's end is told", || {
            told.extend(self.told());
            !told.is_empty()
        })
        .await;
        calm().await;
        told.extend(self.told());
        told
    }
}

/// A conversation in the agent's first process.
async fn opened(rig: &Rig) -> (Live, i32, Arc<Process>) {
    let (live, id) = rig.open(SESSION).await;
    let first = rig.agents.process(0).await;
    assert_eq!(first.on, rig.here());
    assert_eq!(first.loaded().as_deref(), Some(SESSION));
    (live, id, first)
}

async fn turn_in_flight(rig: &Rig, live: &Live) -> bool {
    let live = rig.manager.live_connection(&live.connection_id).await.unwrap();
    let state = live.state.read().await;
    state.turn_in_flight
}

/// Its turn is held open until someone answers.
async fn is_held(live: &Live) {
    eventually("the turn is held", || {
        let open = live.host.shell().turn_status().open;
        open.is_some_and(|open| open.rest == Some(Rest::ForAnswer))
    })
    .await;
}

/// Over ACP, by an agent whose sessions both sources read.
async fn over_acp() -> Rig {
    Rig::of(AgentType::OpenClaw).await
}

// ── By hand ─────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_puts_another_process_in_the_place_of_the_first() {
    let rig = over_acp().await;
    let (live, id, first) = opened(&rig).await;
    let mut ends = Ends::of(&rig, &live).await;
    // Picked since it opened.
    rig.manager
        .set_config_option(&live.connection_id, "model".to_owned(), "haiku".to_owned())
        .await
        .unwrap();
    eventually("the model is set", || {
        live.host.model_value().as_deref() == Some("haiku")
    })
    .await;

    let switched = rig.switch(id, &rig.there()).await;
    assert_eq!(switched.carried, Carried::Native);
    eventually("the first process ends", || first.is_gone()).await;
    let next = rig.agents.process(1).await;
    assert_eq!(next.on, rig.there());
    // The same session, with everything as it was picked.
    assert_eq!(next.loaded().as_deref(), Some(SESSION));
    assert!(next.requests("session/new").is_empty());
    assert_eq!(next.models(), ["haiku"]);
    assert_eq!(next.requests("session/set_mode")[0]["modeId"], "plan");
    rig.agrees(&live, id, &rig.there(), SESSION).await;
    assert_eq!(live.dividers(), [(rig.here(), rig.there(), MoveReason::Manual)]);

    rig.prompt(&live, "go on").await;
    assert_eq!(next.prompt(0).await, ["go on"]);
    next.succeeds();
    assert_eq!(ends.all().await, ["end_turn"]);
    live.settled(1).await;
    assert!(first.prompted().is_empty());
    assert_eq!(rig.agents.started(), 2);
}

/// The models of the other source aren't those it has here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_is_told_that_its_last_turn_went_somewhere_else() {
    async fn told(rig: &Rig, live: &Live) -> bool {
        let state = rig.manager.get_state(&live.connection_id).await.unwrap();
        let state = state.read().await;
        state.from_elsewhere
    }
    async fn again(rig: &Rig, live: Live, id: i32) -> Live {
        rig.manager.disconnect(&live.connection_id).await.unwrap();
        live.host.ended().await;
        rig.connect(&rig.there(), Some(SESSION), Some(id)).await
    }
    let rig = over_acp().await;
    let (live, id, _) = opened(&rig).await;
    assert!(!told(&rig, &live).await);
    for on in [rig.there(), rig.here(), rig.there()] {
        rig.switch(id, &on).await;
        assert!(told(&rig, &live).await, "{on}");
    }

    // Opened again before anything was said there, and after that.
    let live = again(&rig, live, id).await;
    assert!(told(&rig, &live).await);
    let leads_to = |address: &str| LastRoute {
        base_url: Some(address.to_owned()),
        ..LastRoute::default()
    };
    let relay = leads_to("https://relay.example.com");
    rig.accounts.leads_to(&rig.there(), relay.clone());
    conversation_source_service::set_last_route(&rig.db.conn, id, Some(&relay))
        .await
        .unwrap();
    let live = again(&rig, live, id).await;
    assert!(!told(&rig, &live).await);

    rig.accounts
        .leads_to(&rig.there(), leads_to("https://another.example.com"));
    let live = again(&rig, live, id).await;
    assert!(told(&rig, &live).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_sent_meanwhile_goes_to_the_next_process() {
    let rig = over_acp().await;
    let (live, id, first) = opened(&rig).await;
    rig.agents.next(Start::Waits);
    let sent = async {
        let next = rig.agents.process(1).await;
        eventually("its session is asked for", || next.loaded().is_some()).await;
        let opens = async {
            calm().await;
            assert!(next.prompted().is_empty());
            next.open();
        };
        tokio::join!(rig.prompt(&live, "go on"), opens);
        next
    };
    let there = rig.there();
    let (switched, next) = tokio::join!(rig.switch(id, &there), sent);
    assert_eq!(switched.carried, Carried::Native);
    assert_eq!(next.prompt(0).await, ["go on"]);
    assert!(first.prompted().is_empty());
    next.succeeds();
    live.settled(1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_process_that_does_not_start_leaves_everything_as_it_was() {
    let rig = over_acp().await;
    let (live, id, _first) = opened(&rig).await;
    let mut ends = Ends::of(&rig, &live).await;
    // Neither the session it has nor a new one.
    rig.agents.next(Start::Refuses);
    rig.agents.next(Start::Refuses);
    let request = SwitchRequest::new(id, rig.there(), PickReason::ByHand);
    let refused = rig.try_switch(request).await;
    assert!(matches!(refused, Err(SwitchError::Failed { .. })), "{refused:?}");
    // Back in the session it was in.
    assert_eq!(rig.agents.started(), 4);
    let back = rig.agents.process(3).await;
    assert_eq!(back.on, rig.here());
    assert_eq!(back.loaded().as_deref(), Some(SESSION));
    rig.agrees(&live, id, &rig.here(), SESSION).await;
    assert!(live.dividers().is_empty());
    assert_eq!(rig.moved(id).await, [MoveStatus::RolledBack]);
    assert!(ends.told().is_empty(), "no turn ran");
    let state = rig.manager.get_state(&live.connection_id).await.unwrap();
    assert!(!state.read().await.from_elsewhere, "it never left");
}

/// The conversation goes on in the one it had, with a message sent meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_process_that_never_opens_its_session_is_given_up_on() {
    let rig = over_acp().await;
    let (live, id, first) = opened(&rig).await;
    rig.agents.next(Start::Waits);
    rig.agents.next(Start::Waits);
    let request = SwitchRequest::new(id, rig.there(), PickReason::ByHand);
    let sent = async {
        let next = rig.agents.process(1).await;
        rig.prompt(&live, "go on").await;
        next
    };
    let (refused, next) = tokio::join!(rig.try_switch(request), sent);
    assert!(matches!(refused, Err(SwitchError::Failed { .. })), "{refused:?}");
    eventually("its process ends", || next.is_gone()).await;
    let anew = rig.agents.process(2).await;
    assert_eq!(anew.loaded(), None, "a new session there doesn't open either");
    let back = rig.agents.process(3).await;
    assert_eq!(back.on, rig.here());
    assert_eq!(back.loaded().as_deref(), Some(SESSION));
    assert_eq!(back.prompt(0).await, ["go on"]);
    rig.agrees(&live, id, &rig.here(), SESSION).await;
    assert!(first.prompted().is_empty());
    assert!(next.prompted().is_empty());
    assert_eq!(back.prompted().len(), 1);
}

/// An agent that lists its models only once it has loaded them gets the one
/// that was picked as soon as it does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn options_that_are_listed_late_are_set_then() {
    let rig = over_acp().await;
    let (live, id, _first) = opened(&rig).await;
    rig.agents.next(Start::ListsLate);
    rig.switch(id, &rig.there()).await;
    rig.agrees(&live, id, &rig.there(), SESSION).await;
    let next = rig.agents.process(1).await;
    let asked = next.models().len();

    next.list();
    eventually("the model is set", || next.models().len() > asked).await;
    calm().await;
    assert_eq!(next.models()[asked..], ["opus"], "once");
    assert_eq!(live.host.model_value().as_deref(), Some("opus"));
}

// ── A source that stops working ─────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_on_a_usage_limit_goes_on_in_the_next_process() {
    let rig = over_acp().await;
    rig.switches_by_itself().await;
    let (live, id, first) = opened(&rig).await;
    rig.watch(&live);
    let mut ends = Ends::of(&rig, &live).await;
    rig.prompt(&live, "fix it").await;
    assert_eq!(first.prompt(0).await, ["fix it"]);
    first.hits_the_limit();

    let next = rig.agents.process(1).await;
    // Nothing came of it: the same message again.
    assert_eq!(next.prompt(0).await, ["fix it"]);
    assert_eq!(next.models(), ["opus"]);
    rig.agrees(&live, id, &rig.there(), SESSION).await;
    // It is one turn, and it still runs.
    let status = live.host.shell().turn_status();
    assert_eq!(status.completed, 0);
    assert_eq!(status.open.map(|open| open.turn.attempt), Some(2));
    assert!(turn_in_flight(&rig, &live).await);
    assert!(ends.told().is_empty());

    next.succeeds();
    assert_eq!(ends.all().await, ["end_turn"]);
    live.settled(1).await;
    let turns = live.turns();
    assert_eq!(turns.len(), 1, "one turn, whoever ran it");
    assert_eq!(turns[0].stop_reason, Some(StopReason::EndTurn));
    assert_eq!(turns[0].failure, None);
    assert_eq!(live.dividers(), [(rig.here(), rig.there(), MoveReason::Switched)]);
    assert_eq!(rig.moved(id).await, [MoveStatus::Committed]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_the_first_process_asked_is_over_with_it() {
    let rig = over_acp().await;
    rig.switches_by_itself().await;
    let (live, _, first) = opened(&rig).await;
    rig.watch(&live);
    let open = || {
        live.host
            .shell()
            .read_transcript(|transcript| transcript.open_requests().len())
    };
    rig.prompt(&live, "fix it").await;
    first.prompt(0).await;
    first.says("On it.");
    let asked = first.asks();
    eventually("the question is shown", || open() == 1).await;
    first.hits_the_limit();

    let next = rig.agents.process(1).await;
    // It was at work already.
    assert_eq!(next.prompt(0).await, [CONTINUATION_MESSAGE]);
    assert_eq!(open(), 0);
    let answer = asked.await.unwrap().unwrap();
    assert_eq!(answer["outcome"]["outcome"], "cancelled");
}

/// An adapter may end the turn as if all went well, and say what went wrong
/// beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_limit_told_with_an_ordinary_end_counts_as_well() {
    let rig = over_acp().await;
    rig.switches_by_itself().await;
    let (live, _, first) = opened(&rig).await;
    rig.watch(&live);
    let mut ends = Ends::of(&rig, &live).await;
    rig.prompt(&live, "fix it").await;
    first.prompt(0).await;
    // When it resets is known, so nobody asks for it.
    usage_limits::record_failure(&rig.limit(&rig.here()), None, &EventEmitter::Noop);
    let record = json!({
        "id": "turn-1:error",
        "revision": 1,
        "category": "limit",
        "severity": "error",
        "title": LIMIT,
        "actions": []
    });
    first.answers(Ok(json!({
        "stopReason": "end_turn",
        "_meta": {"jetbrains": {"air": {"version": 1, "sessionFailure": record}}}
    })));

    let next = rig.agents.process(1).await;
    assert_eq!(next.prompt(0).await, ["fix it"]);
    assert!(ends.told().is_empty());
    next.succeeds();
    assert_eq!(ends.all().await, ["end_turn"]);
    live.settled(1).await;
    assert_eq!(live.turns().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_that_waits_can_be_stopped() {
    let rig = over_acp().await;
    let (live, id, first) = opened(&rig).await;
    let mut ends = Ends::of(&rig, &live).await;
    rig.watch(&live);
    rig.prompt(&live, "fix it").await;
    first.prompt(0).await;
    first.hits_the_limit();
    is_held(&live).await;
    assert!(ends.told().is_empty());

    let stopped = rig.manager.cancel(&rig.db.conn, &live.connection_id).await;
    stopped.expect("the stop is taken");
    assert_eq!(ends.all().await, ["cancelled"]);
    live.settled(1).await;
    calm().await;
    assert_eq!(live.turns()[0].stop_reason, Some(StopReason::Cancelled));
    assert!(!turn_in_flight(&rig, &live).await);
    assert!(ends.told().is_empty());
    assert_eq!(rig.agents.started(), 1, "nothing moved");
    assert!(rig.moved(id).await.is_empty());
}

/// The connection goes while its turn waits: by itself, or because it is
/// closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_that_waits_ends_with_its_connection() {
    for exits in [true, false] {
        let rig = over_acp().await;
        let (live, id, first) = opened(&rig).await;
        let mut ends = Ends::of(&rig, &live).await;
        rig.watch(&live);
        rig.prompt(&live, "fix it").await;
        first.prompt(0).await;
        first.hits_the_limit();
        is_held(&live).await;
        assert!(ends.told().is_empty());

        if exits {
            first.exit.notify_one();
        } else {
            rig.manager.disconnect(&live.connection_id).await.unwrap();
        }
        let connection_id = live.connection_id.as_str();
        eventually("the connection ends", || session_host::of(connection_id).is_none()).await;
        assert_eq!(ends.all().await.len(), 1, "exits: {exits}");
        calm().await;
        assert_eq!(live.host.shell().turn_status().completed, 1);
        assert_eq!(rig.agents.started(), 1);
        assert!(rig.moved(id).await.is_empty());
        assert_eq!(rig.row(id).await.agent_instance, None);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connection_closed_between_two_processes_takes_the_move_back() {
    let rig = over_acp().await;
    rig.switches_by_itself().await;
    let (live, id, first) = opened(&rig).await;
    rig.watch(&live);
    let mut ends = Ends::of(&rig, &live).await;
    rig.agents.next(Start::Waits);
    rig.prompt(&live, "fix it").await;
    first.prompt(0).await;
    first.hits_the_limit();
    let next = rig.agents.process(1).await;
    eventually("its session is asked for", || next.loaded().is_some()).await;
    assert!(ends.told().is_empty());

    rig.manager.disconnect(&live.connection_id).await.unwrap();
    let connection_id = live.connection_id.as_str();
    eventually("the connection ends", || session_host::of(connection_id).is_none()).await;
    eventually("its process ends", || next.is_gone()).await;
    assert_eq!(ends.all().await.len(), 1);
    is_taken_back(&rig, id).await;
    assert!(next.prompted().is_empty());
    assert_eq!(rig.agents.started(), 2);
}

// ── Before a message ────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_conversation_picked_another_source_starts_in_another_process() {
    let rig = over_acp().await;
    let live = rig.connect(&rig.here(), None, None).await;
    rig.manager.note_picked(&live.connection_id, PickReason::Only);
    rig.prompt(&live, "hello").await;

    let next = rig.agents.process(1).await;
    assert_eq!(next.prompt(0).await, ["hello"]);
    assert_eq!(next.requests("session/new").len(), 1);
    assert_eq!(live.host.launch().instance, rig.there());
    assert!(!live.host.is_moving());
    assert!(live.dividers().is_empty(), "there is nothing before it");
}

// ── In a fresh session ──────────────────────────────────────────────────

/// A conversation with a turn behind it, which goes on with `work` in a new
/// session only.
async fn set_apart(rig: &Rig) -> (Live, i32, Arc<Process>) {
    let (live, id, first) = opened(rig).await;
    let mut ends = Ends::of(rig, &live).await;
    rig.prompt(&live, "fix the build").await;
    first.prompt(0).await;
    first.succeeds();
    assert_eq!(ends.all().await, ["end_turn"]);
    // Another conversation has the session there already.
    let other = seed_conversation(&rig.db, rig.folder, rig.kind).await;
    let mut row = rig.row(other).await.into_active_model();
    row.external_id = Set(Some(SESSION.to_owned()));
    row.agent_instance = Set(Some(rig.there().to_string()));
    row.update(&rig.db.conn).await.unwrap();
    (live, id, first)
}

/// A conversation that is to go on with `work` in a new session, which waits
/// for the next message.
async fn waiting(rig: &Rig) -> (Live, i32, Arc<Process>) {
    let (live, id, _first) = set_apart(rig).await;
    let switched = rig.switch(id, &rig.there()).await;
    assert_eq!(switched.carried, Carried::Recent);
    assert!(live.host.is_moving());
    let next = rig.agents.process(1).await;
    assert_eq!(next.on, rig.there());
    assert_eq!(next.loaded(), None);
    (live, id, next)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fresh_process_takes_the_conversation_over_with_the_next_message() {
    let rig = over_acp().await;
    let (live, id, next) = waiting(&rig).await;
    assert_eq!(live.dividers(), [(rig.here(), rig.there(), MoveReason::Manual)]);
    let mut ends = Ends::of(&rig, &live).await;
    rig.prompt(&live, "and the tests").await;
    let sent = next.prompt(0).await;
    assert_eq!(sent.len(), 2);
    assert!(sent[0].contains("Assistant: Done."), "{}", sent[0]);
    assert_eq!(sent[1], "and the tests");
    // It has the message; whether it takes it, its first words tell.
    calm().await;
    assert!(live.host.is_moving());
    assert_eq!(rig.row(id).await.agent_instance, None);

    next.says("On it.");
    live.settled_move().await;
    rig.agrees(&live, id, &rig.there(), FRESH).await;
    assert_eq!(rig.moved(id).await, [MoveStatus::Committed]);
    next.succeeds();
    assert_eq!(ends.all().await, ["end_turn"]);
    // From here on messages go out as they are.
    rig.prompt(&live, "thanks").await;
    assert_eq!(next.prompt(1).await, ["thanks"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_message_an_acp_agent_refuses_leaves_the_conversation_where_it_was() {
    let rig = over_acp().await;
    let (live, id, next) = waiting(&rig).await;
    let mut ends = Ends::of(&rig, &live).await;
    rig.prompt(&live, "and the tests").await;
    next.prompt(0).await;
    next.answers(Err(Error::new(-32603, "not now")));

    assert_eq!(ends.all().await.len(), 1);
    live.settled(2).await;
    live.settled_move().await;
    rig.agrees(&live, id, &rig.here(), SESSION).await;
    assert_eq!(rig.moved(id).await, [MoveStatus::RolledBack]);
    assert!(live.dividers().is_empty(), "it didn't go");
    let there = [rig.there().to_string()];
    eventually("it is said", || live.told_stays() == there).await;
    let back = rig.agents.process(2).await;
    assert_eq!(back.loaded().as_deref(), Some(SESSION));
    assert!(back.prompted().is_empty(), "nothing is sent twice unasked");
}

/// The limit is reached, and the fresh process doesn't want the message either,
/// for a reason that ends the turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_a_fresh_process_refuses_as_well_was_not_sent() {
    let rig = over_acp().await;
    rig.switches_by_itself().await;
    let (live, id, first) = set_apart(&rig).await;
    rig.watch(&live);
    let sent = send(&rig, message(&rig, id, "m-1", Some(&live))).await;
    sent.expect("it goes out");
    first.prompt(1).await;
    first.hits_the_limit();
    let next = rig.agents.process(1).await;
    let again = next.prompt(0).await;
    assert_eq!(next.loaded(), None);
    assert_eq!(again.last().map(String::as_str), Some(MESSAGE));
    next.answers(Err(Error::new(-32603, "not now")));

    live.settled(2).await;
    comes_to(&rig, "m-1", None).await;
    assert_eq!(known(&rig, "m-1").await, PromptDelivery::NotSent);
}

/// Whether it took the message, nothing tells.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_stopped_before_it_said_anything_has_not_moved() {
    let rig = over_acp().await;
    let (live, id, next) = waiting(&rig).await;
    rig.prompt(&live, "and the tests").await;
    next.prompt(0).await;
    let stopped = rig.manager.cancel(&rig.db.conn, &live.connection_id).await;
    stopped.expect("the stop is taken");
    next.answers(Ok(json!({"stopReason": "cancelled"})));

    live.settled(2).await;
    live.settled_move().await;
    rig.agrees(&live, id, &rig.here(), SESSION).await;
    assert_eq!(rig.moved(id).await, [MoveStatus::RolledBack]);
    let back = rig.agents.process(2).await;
    assert_eq!(back.loaded().as_deref(), Some(SESSION));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fresh_process_that_waits_goes_with_its_connection() {
    let rig = over_acp().await;
    let (live, id, next) = waiting(&rig).await;
    rig.manager.disconnect(&live.connection_id).await.unwrap();
    eventually("its process ends", || next.is_gone()).await;
    is_taken_back(&rig, id).await;
}

// ── From another agent ──────────────────────────────────────────────────

/// A message that takes a conversation of Claude's to an agent over ACP, which has
/// it and didn't say so yet.
struct OnItsWay {
    rig: Rig,
    id: i32,
    to: AgentInstanceId,
    sent: JoinHandle<Result<PromptSendOutcome, AcpError>>,
    agent: Arc<Process>,
}

impl OnItsWay {
    async fn new() -> Self {
        let rig = Rig::new().await;
        let to = rig.another(AgentType::OpenClaw).await;
        let (live, id) = talking(&rig).await;
        pick(&rig, id, &to).await.unwrap();
        let sent = sending(&rig, &live);
        // The one before it only showed that the agent starts.
        let agent = rig.agents.process(1).await;
        assert!(agent.prompt(0).await.iter().any(|text| text == MESSAGE));
        Self {
            rig,
            id,
            to,
            sent,
            agent,
        }
    }

    /// The conversation is the agent's.
    async fn is_there(&self) {
        let there = now_at(&self.rig, self.id).await;
        self.rig.agrees(&there, self.id, &self.to, FRESH).await;
        assert_eq!(self.rig.moved(self.id).await, [MoveStatus::Committed]);
    }

    async fn is_not_known(&self) {
        assert_eq!(self.rig.moved(self.id).await, [MoveStatus::Pending]);
        assert_eq!(source_of(&self.rig.row(self.id).await), Ok(self.rig.here()));
    }
}

/// What it writes may be about anything: that it has the message is what it says
/// of that one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_conversation_is_the_other_agents_once_that_answered() {
    for fails in [false, true] {
        let mut way = OnItsWay::new().await;
        calm().await;
        assert!(!way.sent.is_finished());

        // From here on nobody has to send it again.
        way.agent.says("Looking.");
        let sent = (&mut way.sent).await.unwrap();
        assert_eq!(sent.unwrap(), PromptSendOutcome::admitted(Some(way.id)));
        calm().await;
        way.is_not_known().await;
        let (rig, id) = (&way.rig, way.id);
        let shown = conversation_source_get_core(&rig.manager, &rig.db, id).await;
        let shown = shown.unwrap();
        assert_eq!((&shown.instance, &shown.unsettled), (&way.to, &None));
        // What is picked meanwhile is for the message after.
        pick(rig, id, &rig.here()).await.unwrap();

        if fails {
            way.agent.hits_the_limit();
        } else {
            way.agent.succeeds();
        }
        now_at(rig, id).await.settled(1).await;
        way.is_there().await;
        assert_eq!(picked(rig, id).await, Some(rig.here()));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_the_other_agent_sends_back_has_arrived() {
    let mut way = OnItsWay::new().await;
    let marked = way.agent.prompt(0).await.pop().unwrap();
    assert_ne!(marked, MESSAGE);
    let sends_back = |text: &str| {
        way.agent.update(json!({
            "sessionUpdate": "user_message_chunk",
            "content": {"type": "text", "text": text}
        }));
    };
    // That may be any message.
    sends_back(MESSAGE);
    calm().await;
    way.is_not_known().await;
    assert!(!way.sent.is_finished());

    sends_back(&marked);
    let sent = (&mut way.sent).await.unwrap();
    assert_eq!(sent.unwrap(), PromptSendOutcome::admitted(Some(way.id)));
    way.is_there().await;
    // Its turn runs on.
    let there = now_at(&way.rig, way.id).await;
    assert!(turn_in_flight(&way.rig, &there).await);
    way.agent.succeeds();
    there.settled(1).await;
}

/// It comes back with why, and nothing of that agent's stays with the
/// conversation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_the_other_agent_answers_with_an_error_comes_back() {
    for held in [true, false] {
        let mut way = OnItsWay::new().await;
        if held {
            way.rig.watch(&now_at(&way.rig, way.id).await);
        }
        way.agent.hits_the_limit();
        let (code, params) = said_no((&mut way.sent).await.unwrap());
        assert_eq!(code, json!("source_not_switched"));
        let why = params["message"].as_str().expect("why");
        assert!(why.contains(LIMIT), "{why}");

        let (rig, id) = (&way.rig, way.id);
        let back = now_at(rig, id).await;
        rig.agrees(&back, id, &rig.here(), SESSION).await;
        assert_eq!(rig.moved(id).await, [MoveStatus::RolledBack]);
        assert_eq!(picked(rig, id).await, Some(way.to.clone()));
        calm().await;
        let stop = conversation_stop_service::get(&rig.db.conn, id).await;
        assert!(stop.unwrap().is_none(), "held: {held}");
    }
}

/// It had the message and went without a word on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nobody_knows_whether_an_agent_that_is_gone_had_the_message() {
    let mut way = OnItsWay::new().await;
    way.agent.exit.notify_one();
    let sent = (&mut way.sent).await.unwrap();
    assert_eq!(sent.unwrap(), PromptSendOutcome::admitted(Some(way.id)));
    way.is_not_known().await;
    let (rig, id) = (&way.rig, way.id);
    let shown = conversation_source_get_core(&rig.manager, &rig.db, id).await;
    assert_eq!(shown.unwrap().unsettled, Some(way.to.clone()));
}
