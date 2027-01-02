//! What the readers inside Codeg hear of a hosted session (task A36), next to
//! what the same session gives them on ACP.

use codeg_history::history_events::NATIVE_CALL_ID_KEY;
use codeg_protocol::agent::{
    ApprovalOption, ConfigChoice, ConfigOption, ContextUsage, FormChoice, FormField,
    FormFieldKind, IntentAction, IntentScope, OptionApply, OptionCategory, OptionIntent,
    OptionKind, QuestionReply, ResponseRoute, SlashCommand, ValueSource,
};

use super::super::on_fake::HostedOnFake;
use super::super::testing::{
    approval, eventually, every_capability, host_launch, session_state, FakeFactory, FakeHistory,
    Wire,
};
use super::super::{ConnectionShell, HistorySource, SessionTarget};
use super::*;
use crate::acp::connection::ConnectionCommand;
use crate::acp::question::{QuestionAnswer, QuestionAnswerItem, REDACTED_SECRET};
use crate::driver::fake::FakeStep;
use crate::driver::turn::{HeldAs, HeldTurns};
use crate::driver::{EventSink, Fence, TurnEnd, TurnRef};

/// An event as ACP gives it.
fn acp(event: Value) -> AcpEvent {
    serde_json::from_value(event).expect("an AcpEvent")
}

/// `value` without the moments it names.
fn untimed(mut value: Value) -> Value {
    fn strip(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                for key in ["created_at", "decided_at", "at"] {
                    fields.remove(key);
                }
                fields.values_mut().for_each(strip);
            }
            Value::Array(values) => values.iter_mut().for_each(strip),
            _ => {}
        }
    }
    strip(&mut value);
    value
}

fn shown(event: &AcpEvent) -> Value {
    untimed(serde_json::to_value(event).expect("it serializes"))
}

fn types(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|event| event["type"].as_str().unwrap_or_default())
        .collect()
}

/// What the readers of the state go by.
fn read(s: &SessionState) -> Value {
    untimed(json!({
        "status": s.status,
        "session": s.external_id,
        "in_flight": s.turn_in_flight,
        "turns": s.turns_completed,
        "abnormal": s.last_turn_ended_abnormally,
        "says": s.live_message.as_ref().map(|live| json!([live.content, live.turn_error])),
        "calls": s.active_tool_calls,
        "permission": s.pending_permission,
        "question": s.pending_question,
        "approvals": s.tool_approvals,
        "failures": s.session_failures,
        "answer": s.last_assistant_text,
        "answer_error": s.last_turn_error,
        "error": s.last_error,
    }))
}

/// The state of an ACP connection on `session` whose turn runs.
async fn on_acp(session: &str) -> Arc<RwLock<SessionState>> {
    let state = session_state("conn-acp");
    let started = AcpEvent::SessionStarted {
        session_id: session.to_owned(),
    };
    emit_with_state(&state, &EventEmitter::Noop, started).await;
    // As its prompt was admitted.
    state.write().await.turn_in_flight = true;
    state
}

async fn give(state: &Arc<RwLock<SessionState>>, events: &[AcpEvent]) {
    for event in events {
        emit_with_state(state, &EventEmitter::Noop, event.clone()).await;
    }
}

fn item(id: &str, turn: &TurnId, status: ItemStatus, body: ItemBody) -> AgentEvent {
    AgentEvent::ItemUpsert {
        item: Item {
            id: ItemId::new(id),
            turn_id: Some(turn.clone()),
            parent_id: None,
            status,
            at: None,
            body,
        },
    }
}

fn says(id: &str, turn: &TurnId, text: &str) -> AgentEvent {
    let body = ItemBody::AssistantText {
        text: text.to_owned(),
    };
    item(id, turn, ItemStatus::Completed, body)
}

/// A shell call running `ls`, which the agent knows as `toolu_1`.
fn runs_ls(id: &str, turn: &TurnId) -> AgentEvent {
    let call = serde_json::from_value(json!({
        "name": "Bash",
        "canonical": "shell",
        "title": "ls",
        "input": { "command": "ls" },
        "extra": { (NATIVE_CALL_ID_KEY): "toolu_1" },
    }))
    .expect("a tool call");
    let body = ItemBody::ToolCall(Box::new(call));
    item(id, turn, ItemStatus::InProgress, body)
}

fn outputs(id: &str, text: &str) -> AgentEvent {
    AgentEvent::ItemAppendOutput {
        item_id: ItemId::new(id),
        text: text.to_owned(),
        replace: false,
    }
}

fn closes(id: &str, status: ItemStatus) -> AgentEvent {
    AgentEvent::ItemClose {
        item_id: ItemId::new(id),
        status,
    }
}

fn started(turn: &TurnId, attempt: u32, origin: TurnOrigin) -> AgentEvent {
    AgentEvent::TurnStarted {
        turn_id: turn.clone(),
        attempt,
        origin,
    }
}

fn completed(turn: &TurnId, stop_reason: StopReason, failure: Option<Failure>) -> AgentEvent {
    AgentEvent::TurnCompleted {
        turn_id: turn.clone(),
        attempt: 1,
        origin: TurnOrigin::Prompt,
        stop_reason,
        failure,
    }
}

fn opens(request: Request) -> AgentEvent {
    AgentEvent::RequestOpen { request }
}

fn answered(id: &str, answer: RequestAnswer) -> AgentEvent {
    AgentEvent::RequestResolved {
        request_id: RequestId::new(id),
        answer,
        origin: Some(AnswerOrigin::User),
    }
}

fn allow() -> RequestAnswer {
    RequestAnswer::Option {
        option_id: "allow".to_owned(),
        feedback: None,
    }
}

fn patches(patch: SessionPatch) -> AgentEvent {
    AgentEvent::SessionPatch {
        patch: Box::new(patch),
    }
}

/// A feed told what a test publishes.
struct Fed {
    feed: Feed,
    state: Arc<RwLock<SessionState>>,
    seen: usize,
}

impl Fed {
    async fn new() -> Self {
        let state = session_state("conn-fed");
        let feed = Feed::start(Arc::clone(&state), EventEmitter::Noop, AgentType::Codex);
        Self {
            feed,
            state,
            seen: 0,
        }
    }

    /// With the turn `t1` running, which is told already.
    async fn in_turn() -> (Self, TurnId) {
        let mut fed = Self::new().await;
        let turn = TurnId::new("t1");
        fed.hears(vec![started(&turn, 1, TurnOrigin::Prompt)]).await;
        (fed, turn)
    }

    /// What the readers are told of `events`.
    async fn hears(&mut self, events: Vec<AgentEvent>) -> Vec<Value> {
        for event in &events {
            self.feed.event(event);
        }
        self.feed.settled().await;
        let told = self.state.read().await.in_process_events_retained_after(0);
        let new = told[self.seen..]
            .iter()
            .map(|envelope| shown(&envelope.payload))
            .collect();
        self.seen = told.len();
        new
    }
}

/// A connection hosted on the fake driver, and its queue.
async fn hosted() -> (
    HostedOnFake,
    mpsc::Sender<ConnectionCommand>,
    Arc<RwLock<SessionState>>,
) {
    let (tx, rx) = mpsc::channel(16);
    let state = session_state("conn-hosted");
    let hosted = HostedOnFake::start(rx, Arc::clone(&state), EventEmitter::Noop).await;
    (hosted, tx, state)
}

fn prompt(text: &str) -> ConnectionCommand {
    ConnectionCommand::Prompt {
        blocks: vec![crate::acp::types::PromptInputBlock::Text {
            text: text.to_owned(),
        }],
        user_message: None,
        internal_suffix: Vec::new(),
        reply_token: None,
        receipt: None,
        extension_frames: Vec::new(),
        origin: None,
    }
}

fn ended(turn: &TurnRef, stop_reason: StopReason, failure: Option<Failure>) -> FakeStep {
    FakeStep::TurnEnded(TurnEnd {
        turn: turn.clone(),
        stop_reason,
        failure,
    })
}

/// Everything told from `seen` on.
async fn told_since(hosted: &HostedOnFake, seen: usize) -> Vec<Value> {
    hosted.told().await[seen..]
        .iter()
        .map(|envelope| shown(&envelope.payload))
        .collect()
}

/// The id the one open request was published under.
async fn open_request(hosted: &HostedOnFake) -> RequestId {
    eventually("the request is open", || {
        !hosted.shell.transcript_snapshot().open_requests.is_empty()
    })
    .await;
    hosted.shell.transcript_snapshot().open_requests[0]
        .request_id
        .clone()
}

// ── Whole turns, on the fake driver ─────────────────────────────────────

#[tokio::test]
async fn a_turn_reads_as_the_same_turn_on_acp() {
    let (hosted, tx, state) = hosted().await;
    let seen = hosted.told().await.len();
    let sent = state.read().await.client_seq();
    tx.send(prompt("what is here?")).await.unwrap();
    let turn = hosted.turn().await;
    let id = &turn.turn_id;

    let mut card = approval("req-1", Some(id.clone()));
    card.item_id = Some(ItemId::new("call"));
    let thought = ItemBody::Reasoning {
        text: "Let me look.".to_owned(),
    };
    let first = ItemBody::AssistantText {
        text: "Look".to_owned(),
    };
    let steps = vec![
        FakeStep::Emit(item("thought", id, ItemStatus::Completed, thought)),
        FakeStep::Emit(item("first", id, ItemStatus::InProgress, first)),
        FakeStep::Emit(AgentEvent::ItemAppendText {
            item_id: ItemId::new("first"),
            channel: TextChannel::Text,
            from: 4,
            text: "ing.".to_owned(),
        }),
        FakeStep::Emit(closes("first", ItemStatus::Completed)),
        FakeStep::Emit(runs_ls("call", id)),
        FakeStep::OpenRequest(card),
        FakeStep::Emit(outputs("call", "a.txt\n")),
        FakeStep::Emit(outputs("call", "b.txt\n")),
        FakeStep::Emit(closes("call", ItemStatus::Completed)),
        FakeStep::Emit(says("last", id, "Two files.")),
        ended(&turn, StopReason::EndTurn, None),
    ];
    let driver = Arc::clone(&hosted.driver);
    let playing = tokio::spawn(async move { driver.play(steps).await });

    // Up to the request, which waits.
    let request_id = open_request(&hosted).await;
    let session = state.read().await.external_id.clone().expect("it is open");
    let asked = vec![
        acp(json!({ "type": "status_changed", "status": "prompting" })),
        acp(json!({ "type": "thinking", "text": "Let me look." })),
        acp(json!({ "type": "content_delta", "text": "Look" })),
        acp(json!({ "type": "content_delta", "text": "ing." })),
        acp(json!({
            "type": "tool_call", "tool_call_id": "toolu_1", "title": "ls", "kind": "execute",
            "status": "in_progress", "raw_input": "{\"command\":\"ls\"}",
        })),
        acp(json!({
            "type": "permission_request", "request_id": request_id.as_str(),
            "tool_call": {
                "toolCallId": "toolu_1", "title": "Run `ls`?", "tool_name": "Bash",
                "kind": "execute", "rawInput": { "command": "ls" }, "locations": null,
            },
            "options": [
                { "option_id": "allow", "name": "allow", "kind": "allow_once" },
                { "option_id": "deny", "name": "deny", "kind": "reject_once" },
            ],
            "queued": 0,
        })),
    ];
    let told = told_since(&hosted, seen).await;
    assert_eq!(told, asked.iter().map(shown).collect::<Vec<_>>());
    let same = on_acp(&session).await;
    give(&same, &asked).await;
    assert_eq!(read(&*state.read().await), read(&*same.read().await));

    // Answered, and on to the end.
    hosted
        .shell
        .respond(&request_id, allow(), AnswerOrigin::User)
        .await
        .expect("answered");
    playing.await.unwrap();
    eventually("the turn ends", || hosted.shell.turn_status().completed == 1).await;
    let rest = vec![
        acp(json!({
            "type": "permission_resolved", "request_id": request_id.as_str(),
            "option_id": "allow", "origin": { "kind": "user" },
        })),
        acp(json!({
            "type": "tool_approval",
            "approval": {
                "tool_call_id": "toolu_1", "option_kind": "allow_once", "option_name": "allow",
                "origin": "user", "decided_at": Utc::now(),
            },
        })),
        acp(json!({
            "type": "tool_call_update", "tool_call_id": "toolu_1", "raw_output": "a.txt\n",
        })),
        acp(json!({
            "type": "tool_call_update", "tool_call_id": "toolu_1", "raw_output": "b.txt\n",
            "raw_output_append": true,
        })),
        acp(json!({
            "type": "tool_call_update", "tool_call_id": "toolu_1", "title": "ls",
            "status": "completed", "raw_output": "a.txt\nb.txt\n",
        })),
        acp(json!({ "type": "content_delta", "text": "Two files." })),
        acp(json!({
            "type": "turn_complete", "session_id": session, "stop_reason": "end_turn",
            "agent_type": AgentType::Codex.to_string(),
        })),
    ];
    let told = told_since(&hosted, seen + asked.len()).await;
    assert_eq!(told, rest.iter().map(shown).collect::<Vec<_>>());
    give(&same, &rest).await;
    let state = state.read().await;
    assert_eq!(read(&state), read(&*same.read().await));
    assert_eq!(state.turns_completed, 1);
    assert!(!state.turn_in_flight);

    // Of all this the clients hear that a turn ran; the rest is in the
    // published stream.
    let clients: Vec<Value> = state
        .recent_events_retained_after(sent)
        .iter()
        .map(|envelope| shown(&envelope.payload))
        .collect();
    let clients = types(&clients);
    assert_eq!(clients.first(), Some(&"status_changed"), "{clients:?}");
    assert_eq!(clients.last(), Some(&"turn_complete"), "{clients:?}");
    for kind in ["content_delta", "thinking", "tool_call", "permission_request"] {
        assert!(!clients.contains(&kind), "{kind} in {clients:?}");
    }
}

/// [`runs_ls`], as the agent's own reviewer approved it.
fn reviewed_call(id: &str, turn: &TurnId) -> AgentEvent {
    let mut reviewed = runs_ls(id, turn);
    if let AgentEvent::ItemUpsert { item } = &mut reviewed {
        if let ItemBody::ToolCall(call) = &mut item.body {
            call.approval = serde_json::from_value(json!({
                "request_id": "review:toolu_1", "label": "Risk: low",
                "intent": { "action": "allow", "scope": "once" },
                "origin": { "type": "auto_review" }, "at": Utc::now(),
            }))
            .expect("an approval");
        }
    }
    reviewed
}

#[tokio::test]
async fn what_the_agents_own_reviewer_decided_is_kept_as_an_approval() {
    let (mut fed, turn) = Fed::in_turn().await;
    fed.hears(vec![runs_ls("call", &turn)]).await;
    let reviewed = reviewed_call("call", &turn);
    let told = fed.hears(vec![reviewed]).await;
    let kept = acp(json!({
        "type": "tool_approval",
        "approval": {
            "tool_call_id": "toolu_1", "option_kind": "allow_once", "option_name": "Risk: low",
            "origin": "auto_review", "decided_at": Utc::now(),
        },
    }));
    assert_eq!(told, vec![shown(&kept)]);
    // Once, whatever else comes of the call.
    let more = vec![
        runs_ls("call", &turn),
        closes("call", ItemStatus::Completed),
        completed(&turn, StopReason::EndTurn, None),
    ];
    let told = fed.hears(more).await;
    assert!(!types(&told).contains(&"tool_approval"), "{told:?}");
    // A sub-agent's, which works on after the turn.
    let told = fed.hears(vec![reviewed_call("late", &turn)]).await;
    assert_eq!(told, vec![shown(&kept)]);
}

#[tokio::test]
async fn a_failed_turn_reads_as_the_same_failure_on_acp() {
    let (hosted, tx, state) = hosted().await;
    let seen = hosted.told().await.len();
    tx.send(prompt("work")).await.unwrap();
    let failure = Failure::new(FailureClass::Request, "the model is gone");
    hosted
        .finish_turn("On it.", StopReason::Error, Some(failure))
        .await;

    let last = hosted.shell.turn_status().last_terminal;
    let turn = last.expect("it ended").turn.turn_id;
    let session = state.read().await.external_id.clone().expect("it is open");
    let events = vec![
        acp(json!({ "type": "status_changed", "status": "prompting" })),
        acp(json!({ "type": "content_delta", "text": "On it." })),
        acp(json!({
            "type": "session_failure",
            "record": {
                "id": format!("turn:{turn}"), "revision": 1, "category": "request",
                "severity": "error", "title": "the model is gone", "echoed_in_reply": true,
            },
        })),
        acp(json!({
            "type": "turn_complete", "session_id": session, "stop_reason": "end_turn",
            "agent_type": AgentType::Codex.to_string(), "failure": "the model is gone",
        })),
    ];
    let told = told_since(&hosted, seen).await;
    assert_eq!(told, events.iter().map(shown).collect::<Vec<_>>());
    let same = on_acp(&session).await;
    give(&same, &events).await;
    assert_eq!(read(&*state.read().await), read(&*same.read().await));
}

#[tokio::test]
async fn a_cancelled_turn_takes_its_open_request_with_it() {
    let (hosted, tx, state) = hosted().await;
    let seen = hosted.told().await.len();
    tx.send(prompt("work")).await.unwrap();
    let turn = hosted.turn().await;
    let card = approval("req-1", Some(turn.turn_id.clone()));
    let driver = Arc::clone(&hosted.driver);
    let playing =
        tokio::spawn(async move { driver.play(vec![FakeStep::OpenRequest(card)]).await });
    let request_id = open_request(&hosted).await;
    tx.send(ConnectionCommand::Cancel).await.unwrap();
    hosted
        .driver
        .play(vec![ended(&turn, StopReason::Cancelled, None)])
        .await;
    eventually("the turn ends", || hosted.shell.turn_status().completed == 1).await;

    let told = told_since(&hosted, seen).await;
    assert_eq!(
        types(&told),
        [
            "status_changed",
            "permission_request",
            "permission_resolved",
            "turn_complete"
        ]
    );
    assert_eq!(told[2]["request_id"], request_id.as_str());
    assert!(told[2].get("option_id").is_none(), "nobody answered it");
    assert_eq!(told[3]["stop_reason"], "cancelled");
    let state = state.read().await;
    assert!(state.pending_permission.is_none());
    assert!(!state.turn_in_flight);
    assert_eq!(state.turns_completed, 1);
    playing.abort();
}

/// Leaves every held turn to the test.
struct Holder;

impl HeldTurns for Holder {
    fn held(&self, _turn: &TurnRef, _failure: &Failure, _how: HeldAs) {}
}

#[tokio::test]
async fn a_continued_turn_ends_once() {
    let (hosted, tx, state) = hosted().await;
    assert!(hosted.shell.turns.set_held_turns(Arc::new(Holder)));
    let seen = hosted.told().await.len();
    tx.send(prompt("work")).await.unwrap();
    let turn = hosted.turn().await;
    let limit = Failure::new(FailureClass::UsageLimit, "the limit is reached");
    hosted
        .driver
        .play(vec![
            FakeStep::Emit(says("half", &turn.turn_id, "First half.")),
            ended(&turn, StopReason::Error, Some(limit)),
        ])
        .await;
    let taken = hosted.shell.turn_status();
    assert!(taken.open.is_some_and(|open| open.deferred.is_some()));
    let next = hosted
        .shell
        .turns
        .begin_attempt(&turn, None)
        .expect("the turn goes on");
    hosted
        .driver
        .play(vec![
            FakeStep::Emit(says("rest", &next.turn_id, "Second half.")),
            ended(&next, StopReason::EndTurn, None),
        ])
        .await;

    let told = told_since(&hosted, seen).await;
    assert_eq!(
        types(&told),
        ["status_changed", "content_delta", "content_delta", "turn_complete"]
    );
    assert_eq!(told[1]["text"], "First half.");
    assert_eq!(told[2]["text"], "\n\nSecond half.");
    assert_eq!(told[3]["stop_reason"], "end_turn");
    let state = state.read().await;
    assert_eq!(state.turns_completed, 1);
    assert!(state.session_failures.is_empty(), "the limit ended nothing");
}

#[tokio::test]
async fn the_history_a_session_starts_with_is_not_told() {
    let old = TurnId::new("old");
    let history = FakeHistory::new();
    history.hold(
        Some("native-1"),
        vec![
            started(&old, 1, TurnOrigin::Prompt),
            says("old-answer", &old, "Said long ago."),
            runs_ls("old-call", &old),
            completed(&old, StopReason::EndTurn, None),
        ],
    );
    let (tx, rx) = mpsc::channel(16);
    let state = session_state("conn-seeded");
    let (emitter, _wire) = Wire::new();
    let factory = FakeFactory::new(every_capability());
    let mut launch = host_launch(factory, Arc::clone(&state), emitter);
    launch.session = SessionTarget::Resume {
        session_id: "native-1".to_owned(),
        store: None,
    };
    launch.history = Some(history as Arc<dyn HistorySource>);
    let shell: ConnectionShell = ConnectionShell::new("conn-seeded", rx);
    let host = shell.host(launch);
    let test = async {
        eventually("the session is open", || {
            shell.transcript_snapshot().session.session_id.is_some()
        })
        .await;
        assert_eq!(shell.transcript_snapshot().items.len(), 2);
        shell.published.fed().await;
        tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");

    let state = state.read().await;
    let told: Vec<Value> = state
        .in_process_events_retained_after(0)
        .iter()
        .map(|envelope| shown(&envelope.payload))
        .collect();
    let told = types(&told);
    assert!(told.contains(&"session_started"), "{told:?}");
    for kind in ["content_delta", "tool_call", "turn_complete"] {
        assert!(!told.contains(&kind), "{kind} in {told:?}");
    }
    assert_eq!(state.turns_completed, 0);
    assert!(state.live_message.is_none());
}

// ── Turn ends ───────────────────────────────────────────────────────────

#[tokio::test]
async fn every_end_has_the_reason_the_readers_know() {
    let failed = |class| Some(Failure::new(class, "it broke"));
    let mut gone = Failure::new(FailureClass::Transport, "it broke");
    gone.native_code = Some(Failure::PROCESS_EXITED.to_string());
    // The end, whether the agent went, and: the reason, the kinds before it.
    let cases = [
        (StopReason::EndTurn, None, false, "end_turn", vec![]),
        (StopReason::Cancelled, None, false, "cancelled", vec![]),
        (StopReason::Superseded, None, false, "cancelled", vec![]),
        (StopReason::MaxTokens, None, false, "max_tokens", vec!["error"]),
        (StopReason::Refusal, None, false, "refusal", vec!["error"]),
        (StopReason::Error, None, false, "unknown", vec!["error"]),
        (
            StopReason::Error,
            failed(FailureClass::Request),
            false,
            "end_turn",
            vec!["session_failure"],
        ),
        (
            StopReason::Error,
            failed(FailureClass::Auth),
            false,
            "auth_required",
            vec!["session_failure", "error"],
        ),
        (
            StopReason::Error,
            failed(FailureClass::Transport),
            true,
            "rejected",
            vec!["session_failure"],
        ),
        // Its driver says so before the connection hears of it.
        (
            StopReason::Error,
            Some(gone),
            false,
            "rejected",
            vec!["session_failure"],
        ),
        // Someone stopped it: not a failure.
        (
            StopReason::Cancelled,
            failed(FailureClass::Transport),
            false,
            "cancelled",
            vec![],
        ),
    ];
    for (stop_reason, failure, exited, reason, before) in cases {
        let (mut fed, turn) = Fed::in_turn().await;
        if exited {
            fed.feed.exited();
        }
        let label = format!("{stop_reason:?} {failure:?}");
        let told = fed.hears(vec![completed(&turn, stop_reason, failure)]).await;
        let (end, rest) = told.split_last().expect("the turn's end");
        assert_eq!(types(rest), before, "{label}");
        assert_eq!(end["type"], "turn_complete", "{label}");
        assert_eq!(end["stop_reason"], reason, "{label}");
        // Said by the end itself where no `error` says it: one tells the
        // auth failure before, one the agent's exit after.
        let untold = reason == "end_turn" && before == ["session_failure"];
        let failure = if untold { json!("it broke") } else { Value::Null };
        assert_eq!(end["failure"], failure, "{label}");
        let state = fed.state.read().await;
        assert_eq!(state.turns_completed, 1, "{label}");
        assert!(!state.turn_in_flight, "{label}");
    }
}

#[tokio::test]
async fn a_turn_the_agent_starts_ends_as_its_own() {
    let mut fed = Fed::new().await;
    let turn = TurnId::new("own");
    fed.hears(vec![started(&turn, 1, TurnOrigin::Agent)]).await;
    assert!(fed.state.read().await.agent_initiated_turn);
    let told = fed
        .hears(vec![
            says("news", &turn, "The build is done."),
            AgentEvent::TurnCompleted {
                turn_id: turn.clone(),
                attempt: 1,
                origin: TurnOrigin::Agent,
                stop_reason: StopReason::EndTurn,
                failure: None,
            },
        ])
        .await;
    assert_eq!(types(&told), ["content_delta", "turn_complete"]);
    let origin = serde_json::to_value(TurnCompletionOrigin::AgentInitiated).unwrap();
    assert_eq!(told[1]["origin"], origin);
    assert!(!fed.state.read().await.turn_in_flight);
}

#[tokio::test]
async fn an_item_error_the_end_does_not_repeat_is_a_notice() {
    for (last_words, notices) in [("the stream broke", 0), ("another error", 1)] {
        let (mut fed, turn) = Fed::in_turn().await;
        let body = ItemBody::Error {
            failure: Failure::new(FailureClass::Transport, "the stream broke"),
        };
        let failure = Failure::new(FailureClass::Request, last_words);
        let told = fed
            .hears(vec![
                item("error", &turn, ItemStatus::Failed, body),
                completed(&turn, StopReason::Error, Some(failure)),
            ])
            .await;
        let told = types(&told);
        let count = told.iter().filter(|kind| **kind == "session_notice").count();
        assert_eq!(count, notices, "{told:?}");
        assert_eq!(told.last(), Some(&"turn_complete"));
    }
}

/// Pi says in an item that the token limit cut its reply off, and ends the
/// turn on it with no failure: one notice, the reason's.
#[tokio::test]
async fn a_cut_off_reply_is_told_once() {
    let (mut fed, turn) = Fed::in_turn().await;
    let body = ItemBody::Error {
        failure: Failure::new(FailureClass::Other, "Response was truncated."),
    };
    let told = fed
        .hears(vec![
            item("error", &turn, ItemStatus::Completed, body),
            completed(&turn, StopReason::MaxTokens, None),
        ])
        .await;
    assert_eq!(types(&told), ["error", "turn_complete"]);
    assert_eq!(told[0]["code"], "turn_failed_max_tokens");
    assert_eq!(told[1]["stop_reason"], "max_tokens");
}

// ── Items ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn what_is_retracted_is_taken_back() {
    let (mut fed, turn) = Fed::in_turn().await;
    fed.hears(vec![says("draft", &turn, "Not this."), runs_ls("call", &turn)])
        .await;
    let told = fed
        .hears(vec![
            closes("draft", ItemStatus::Retracted),
            closes("call", ItemStatus::Retracted),
            says("final", &turn, "This."),
        ])
        .await;
    assert_eq!(
        types(&told),
        ["turn_retrying", "tool_call_update", "content_delta"]
    );
    assert_eq!(told[0]["echoed_text"], "Not this.");
    // No retry for the clients to show.
    let clients = fed.state.read().await.recent_events_retained_after(0);
    assert!(!clients
        .iter()
        .any(|event| matches!(event.payload, AcpEvent::TurnRetrying { .. })));
    assert_eq!(told[1]["tool_call_id"], "toolu_1");
    assert_eq!(told[1]["status"], "failed");
    fed.hears(vec![completed(&turn, StopReason::EndTurn, None)])
        .await;
    let answer = fed.state.read().await.last_assistant_text.clone();
    assert_eq!(answer.as_deref(), Some("This."));
}

#[tokio::test]
async fn an_output_is_told_by_what_is_new_of_it() {
    let (mut fed, turn) = Fed::in_turn().await;
    let replaces = AgentEvent::ItemAppendOutput {
        item_id: ItemId::new("call"),
        text: "c".to_owned(),
        replace: true,
    };
    let told = fed
        .hears(vec![
            runs_ls("call", &turn),
            outputs("call", "a"),
            outputs("call", ""),
            outputs("call", "b"),
            replaces.clone(),
            // Nothing new.
            replaces,
            outputs("call", "d"),
            closes("call", ItemStatus::Completed),
        ])
        .await;
    let told: Vec<_> = told[1..]
        .iter()
        .map(|event| {
            let appended = event["raw_output_append"] == true;
            (event["raw_output"].as_str(), appended)
        })
        .collect();
    assert_eq!(
        told,
        [
            (Some("a"), false),
            (Some("b"), true),
            (Some("c"), false),
            (Some("d"), true),
            (Some("cd"), false),
        ]
    );
}

#[tokio::test]
async fn a_background_task_outlives_its_turn() {
    let (mut fed, turn) = Fed::in_turn().await;
    let task = |status| {
        let body = ItemBody::BackgroundTask {
            task_id: "b1".to_owned(),
            kind: BackgroundTaskKind::Shell,
            name: "gate".to_owned(),
            description: Some("run the gate".to_owned()),
            can_stop: true,
            summary: None,
            output_path: None,
            tool_call: Some(ItemId::new("call")),
            phase: None,
            current_agent: None,
            last_tool: None,
        };
        item("task", &turn, status, body)
    };
    let told = fed
        .hears(vec![
            runs_ls("call", &turn),
            closes("call", ItemStatus::Completed),
            task(ItemStatus::InProgress),
            // Nothing new.
            task(ItemStatus::InProgress),
            completed(&turn, StopReason::EndTurn, None),
        ])
        .await;
    assert_eq!(
        types(&told),
        ["tool_call", "tool_call_update", "async_task", "turn_complete"]
    );
    assert_eq!(told[2]["delta"]["state"], "running");
    assert_eq!(told[2]["delta"]["tool_call_id"], "toolu_1");
    assert!(fed.state.read().await.async_tasks.contains_key("b1"));

    let told = fed.hears(vec![task(ItemStatus::Completed)]).await;
    assert_eq!(types(&told), ["async_task"]);
    assert_eq!(told[0]["delta"]["state"], "completed");
    assert_eq!(told[0]["delta"]["tool_call_id"], "toolu_1");
}

#[tokio::test]
async fn a_compaction_is_told_between_turns_too() {
    let mut fed = Fed::new().await;
    let compacted = AgentEvent::ItemUpsert {
        item: Item {
            id: ItemId::new("compacted"),
            turn_id: None,
            parent_id: None,
            status: ItemStatus::Completed,
            at: None,
            body: ItemBody::Unmodelled {
                frame: COMPACTION.to_owned(),
                payload: Some(json!({
                    "meta": { "contextCompaction": { "version": 1, "preTokens": 900 } },
                })),
                truncated: false,
            },
        },
    };
    let told = fed.hears(vec![compacted]).await;
    assert_eq!(types(&told), ["tool_call"]);
    assert_eq!(told[0]["title"], CONTEXT_COMPACTION_TITLE);
    assert_eq!(told[0]["status"], "completed");
    assert_eq!(told[0]["meta"]["contextCompaction"]["preTokens"], 900);
}

#[tokio::test]
async fn a_goal_keeps_the_session_busy_until_it_rests() {
    let mut fed = Fed::new().await;
    let session = |id: &str| {
        patches(SessionPatch {
            session_id: Some(id.to_owned()),
            capabilities: Some(every_capability()),
            ..SessionPatch::default()
        })
    };
    fed.hears(vec![session("native-1")]).await;
    // No item says it: a resumed session's goal has its items in the history.
    fed.feed.goal(true);
    assert!(fed.hears(Vec::new()).await.is_empty());
    {
        let state = fed.state.read().await;
        assert!(state.goal_active);
        let actions = state.goal_actions.clone().expect("the card's controls");
        assert_eq!(actions, ["pause", "resume", "clear"]);
    }
    fed.feed.goal(false);
    fed.hears(Vec::new()).await;
    assert!(!fed.state.read().await.goal_active);

    // A fork has no goal of its own yet.
    fed.feed.goal(true);
    fed.hears(vec![session("native-2")]).await;
    assert!(!fed.state.read().await.goal_active);

    // One that takes no goal offers no controls.
    let none = codeg_protocol::agent::SessionCapabilities {
        goal: false,
        ..every_capability()
    };
    let patch = patches(SessionPatch {
        capabilities: Some(none),
        ..SessionPatch::default()
    });
    fed.hears(vec![patch]).await;
    let state = fed.state.read().await;
    assert_eq!(state.goal_actions, Some(Vec::new()));
}

/// The published stream passes a driver's word on, from its live generation
/// only.
#[tokio::test]
async fn only_the_live_generation_says_whether_the_goal_runs() {
    let (hosted, _tx, state) = hosted().await;
    let published = &hosted.shell.published;
    let live = hosted.shell.current();
    published.goal_runs(live, true);
    published.goal_runs(Fence(live.0 + 1), false);
    published.fed().await;
    assert!(state.read().await.goal_active);
}

/// How long the agent waits for a job it scheduled reaches the session's
/// readers, from the live generation only.
#[tokio::test]
async fn a_scheduled_job_is_told_to_the_session() {
    let (hosted, _tx, state) = hosted().await;
    let published = &hosted.shell.published;
    let live = hosted.shell.current();
    let until = Utc::now() + chrono::Duration::minutes(20);
    published.waits_until(live, Some(until));
    published.waits_until(Fence(live.0 + 1), None);
    published.fed().await;
    assert_eq!(state.read().await.waits_until, Some(until));
    published.waits_until(live, None);
    published.fed().await;
    assert_eq!(state.read().await.waits_until, None);
}

/// Claude's: it starts under an id of its own, and its boundary names it and
/// says what it dropped.
#[tokio::test]
async fn a_compaction_is_one_call_from_its_start_to_its_counts() {
    let (mut fed, turn) = Fed::in_turn().await;
    let compaction = |id: &str, status, record: Value| AgentEvent::ItemUpsert {
        item: Item {
            id: ItemId::new(id),
            turn_id: Some(turn.clone()),
            parent_id: None,
            status,
            at: None,
            body: ItemBody::Unmodelled {
                frame: COMPACTION.to_owned(),
                payload: Some(json!({ "meta": { "contextCompaction": record } })),
                truncated: false,
            },
        },
    };
    let told = fed
        .hears(vec![compaction("start", ItemStatus::InProgress, json!({"version": 1}))])
        .await;
    assert_eq!(types(&told), ["tool_call"]);
    assert_eq!(told[0]["title"], CONTEXT_COMPACTION_TITLE);
    assert_eq!(told[0]["status"], "in_progress");
    let call = told[0]["tool_call_id"].clone();

    let counts = json!({"version": 1, "preTokens": 3005, "postTokens": 2590});
    let told = fed
        .hears(vec![
            AgentEvent::ItemRebind {
                from: ItemId::new("start"),
                to: ItemId::new("boundary"),
            },
            compaction("boundary", ItemStatus::Completed, counts.clone()),
        ])
        .await;
    assert_eq!(types(&told), ["tool_call_update"]);
    assert_eq!(told[0]["tool_call_id"], call);
    assert_eq!(told[0]["status"], "completed");
    assert_eq!(told[0]["meta"]["contextCompaction"], counts);
}

// ── Requests ────────────────────────────────────────────────────────────

#[tokio::test]
async fn approvals_show_one_at_a_time() {
    let (mut fed, turn) = Fed::in_turn().await;
    let told = fed
        .hears(vec![
            opens(approval("first", Some(turn.clone()))),
            opens(approval("second", Some(turn.clone()))),
        ])
        .await;
    assert_eq!(types(&told), ["permission_request", "permission_queue_depth"]);
    assert_eq!(told[1]["depth"], 1);

    let told = fed.hears(vec![answered("first", allow())]).await;
    assert_eq!(types(&told), ["permission_request", "permission_resolved"]);
    assert_eq!(told[0]["request_id"], "second");
    assert_eq!(told[0]["queued"], 0);
    assert_eq!(told[1]["request_id"], "first");
    let showing = fed.state.read().await.pending_permission.clone();
    assert_eq!(showing.map(|card| card.request_id).as_deref(), Some("second"));

    let told = fed.hears(vec![answered("second", allow())]).await;
    assert_eq!(types(&told), ["permission_resolved"]);
    assert!(fed.state.read().await.pending_permission.is_none());
}

#[tokio::test]
async fn a_call_an_extension_answered_for_says_which_and_why() {
    let (mut fed, turn) = Fed::in_turn().await;
    fed.hears(vec![runs_ls("call", &turn)]).await;
    let mut card = approval("req", Some(turn));
    card.item_id = Some(ItemId::new("call"));
    let resolved = AgentEvent::RequestResolved {
        request_id: RequestId::new("req"),
        answer: RequestAnswer::Option {
            option_id: "allow".to_owned(),
            feedback: Some("on the list".to_owned()),
        },
        origin: Some(AnswerOrigin::Extension {
            instance: "acme.guard".to_owned(),
        }),
    };
    let told = fed.hears(vec![opens(card), resolved]).await;
    let kept = told.last().expect("an approval");
    assert_eq!(kept["type"], "tool_approval");
    assert_eq!(kept["approval"]["tool_call_id"], "toolu_1");
    assert_eq!(kept["approval"]["origin"], "extension");
    let name = kept["approval"]["option_name"].as_str().unwrap();
    assert!(name.ends_with(" · acme.guard: on the list"), "{name}");
}

#[tokio::test]
async fn a_request_that_outlives_its_turn_still_shows() {
    let (mut fed, turn) = Fed::in_turn().await;
    let mut card = approval("req", Some(turn.clone()));
    card.outlives_turn = true;
    let told = fed
        .hears(vec![opens(card), completed(&turn, StopReason::EndTurn, None)])
        .await;
    assert_eq!(types(&told), ["permission_request", "turn_complete"]);
    assert!(fed.state.read().await.pending_permission.is_some());
    let told = fed.hears(vec![answered("req", allow())]).await;
    assert_eq!(types(&told), ["permission_resolved"]);
    assert!(fed.state.read().await.pending_permission.is_none());
}

#[tokio::test]
async fn a_plan_is_known_by_its_mark_and_names_its_modes() {
    use crate::acp::types::PlanPermission;

    let (mut fed, turn) = Fed::in_turn().await;
    let mut card = approval("plan", Some(turn));
    card.payload = RequestPayload::Approval {
        subject: ApprovalSubject::Plan,
        title: "Ready to code?".to_owned(),
        detail: Some("1. Fix it".to_owned()),
        path: None,
        entries: Vec::new(),
        options: vec![ApprovalOption {
            option_id: "go".to_owned(),
            label: "Yes".to_owned(),
            description: None,
            intent: Some(OptionIntent {
                action: IntentAction::Allow,
                scope: IntentScope::Once,
            }),
            target_mode: Some("acceptEdits".to_owned()),
            subject: None,
        }],
    };
    fed.hears(vec![opens(card)]).await;
    let state = fed.state.read().await;
    let shown = state.pending_permission.as_ref().expect("it shows");
    assert_eq!(shown.tool_call["rawInput"]["plan"], "1. Fix it");
    assert!(PlanPermission::of(&shown.tool_call, &shown.options).is_some());
    let meta = shown.options[0].meta.as_ref().expect("the mode");
    assert_eq!(meta["targetMode"], "acceptEdits");
}

fn asks_for_a_key(turn: &TurnId) -> Request {
    let questions = serde_json::from_value(json!([{
        "id": "key", "question": "The API key?", "header": "Key", "multi_select": false,
        "options": [], "is_secret": true, "allow_other": true,
    }]))
    .expect("a question");
    Request {
        request_id: RequestId::new("ask"),
        turn_id: Some(turn.clone()),
        item_id: None,
        response_route: ResponseRoute::Live,
        outlives_turn: false,
        payload: RequestPayload::Question { questions },
    }
}

#[tokio::test]
async fn a_question_is_told_and_its_secret_answer_is_not() {
    let (mut fed, turn) = Fed::in_turn().await;
    let told = fed.hears(vec![opens(asks_for_a_key(&turn))]).await;
    assert_eq!(types(&told), ["question_request"]);
    assert_eq!(told[0]["question_id"], "ask");
    assert!(fed.state.read().await.pending_question.is_some());

    let answer = RequestAnswer::Answers {
        answers: vec![QuestionReply {
            question_id: "key".to_owned(),
            labels: vec!["sk-fixture".to_owned()],
        }],
    };
    let told = fed.hears(vec![answered("ask", answer)]).await;
    assert_eq!(types(&told), ["question_resolved"]);
    let told = told[0].to_string();
    assert!(told.contains(REDACTED_SECRET), "{told}");
    assert!(!told.contains("sk-fixture"), "{told}");
    assert!(fed.state.read().await.pending_question.is_none());
}

/// A form with one field of each kind the cards tell apart.
fn form() -> RequestPayload {
    let field = |key: &str, title: &str, kind| FormField {
        key: key.to_owned(),
        title: Some(title.to_owned()),
        description: None,
        required: true,
        kind,
    };
    let choice = |value: &str, title: &str| FormChoice {
        value: value.to_owned(),
        title: Some(title.to_owned()),
    };
    RequestPayload::Form {
        server: Some("deploy".to_owned()),
        message: "Where to?".to_owned(),
        fields: vec![
            field(
                "count",
                "How many",
                FormFieldKind::Number {
                    integer: true,
                    minimum: None,
                    maximum: None,
                    default: None,
                },
            ),
            field("dry", "Dry run", FormFieldKind::Boolean { default: None }),
            field(
                "region",
                "Region",
                FormFieldKind::Choice {
                    choices: vec![choice("eu-1", "Europe"), choice("us-1", "America")],
                    default: None,
                },
            ),
        ],
    }
}

#[test]
fn a_form_is_answered_on_a_question_card() {
    let payload = form();
    let specs = question_specs(&payload).expect("it shows as questions");
    let asked: Vec<&str> = specs.iter().map(|spec| spec.question.as_str()).collect();
    assert_eq!(asked, ["Where to?\nHow many", "Dry run", "Region"]);
    let labels = |spec: usize| -> Vec<&str> {
        let options = specs[spec].options.iter();
        options.map(|option| option.label.as_str()).collect()
    };
    assert_eq!(labels(1), ["Yes", "No"]);
    assert_eq!(labels(2), ["Europe", "America"]);

    let picked = |id: &str, label: &str| QuestionAnswerItem {
        question_id: id.to_owned(),
        labels: vec![label.to_owned()],
    };
    let given = QuestionAnswer {
        answers: vec![
            picked("count", "3"),
            picked("dry", "No"),
            picked("region", "Europe"),
        ],
        declined: false,
    };
    let answer = request_answer(&payload, &given);
    let RequestAnswer::Form { values } = &answer else {
        panic!("a form's values: {answer:?}");
    };
    assert_eq!(
        json!(values),
        json!({ "count": 3, "dry": false, "region": "eu-1" })
    );
    assert_eq!(question_answer(&payload, &answer), given, "and back");

    let declined = QuestionAnswer {
        answers: Vec::new(),
        declined: true,
    };
    let answer = request_answer(&payload, &declined);
    assert_eq!(answer, RequestAnswer::Decline { feedback: None });
    assert_eq!(question_answer(&payload, &answer), declined);
}

#[test]
fn a_link_is_confirmed_or_declined() {
    let link = RequestPayload::Url {
        server: None,
        message: "Sign in".to_owned(),
        url: "https://example.invalid/login".to_owned(),
    };
    let specs = question_specs(&link).expect("it shows as a question");
    assert_eq!(specs[0].question, "Sign in\nhttps://example.invalid/login");
    for (label, answer) in [
        ("Continue", RequestAnswer::Accept),
        ("Decline", RequestAnswer::Decline { feedback: None }),
    ] {
        let given = QuestionAnswer {
            answers: vec![QuestionAnswerItem {
                question_id: specs[0].id.clone(),
                labels: vec![label.to_owned()],
            }],
            declined: false,
        };
        assert_eq!(request_answer(&link, &given), answer, "{label}");
    }
}

// ── The session ─────────────────────────────────────────────────────────

fn model(value: &str) -> ConfigOption {
    ConfigOption {
        id: "model".to_owned(),
        name: "Model".to_owned(),
        description: None,
        category: OptionCategory::Model,
        kind: OptionKind::Select {
            value: Some(value.to_owned()),
            choices: ["fast", "deep"]
                .map(|choice| ConfigChoice {
                    value: choice.to_owned(),
                    name: choice.to_owned(),
                    description: None,
                    model_id: None,
                    context_window: None,
                })
                .to_vec(),
        },
        apply: OptionApply::Live,
        recommended: None,
        pending: None,
        value_source: ValueSource::Applied,
        disabled_reason: None,
        model_levels: Default::default(),
    }
}

#[tokio::test]
async fn a_session_is_told_whole_once_and_then_by_what_changes() {
    let mut fed = Fed::new().await;
    let commands = vec![SlashCommand {
        name: "review".to_owned(),
        description: None,
        input_hint: None,
    }];
    let told = fed
        .hears(vec![patches(SessionPatch {
            session_id: Some("native-1".to_owned()),
            options: Some(vec![model("fast")]),
            commands: Some(commands),
            capabilities: Some(every_capability()),
            ..SessionPatch::default()
        })])
        .await;
    let kinds = types(&told);
    assert_eq!(kinds.first(), Some(&"session_started"));
    assert_eq!(kinds.last(), Some(&"selectors_ready"));
    for kind in [
        "session_config_options",
        "prompt_capabilities",
        "fork_supported",
        "rewind_supported",
        "available_commands",
    ] {
        let times = kinds.iter().filter(|told| **told == kind).count();
        assert_eq!(times, 1, "{kind} in {kinds:?}");
    }
    {
        let state = fed.state.read().await;
        assert_eq!(state.external_id.as_deref(), Some("native-1"));
        assert!(state.fork_supported && state.selectors_ready);
        assert!(state.rewind_supported && state.rewind_files);
        assert!(state.native_steering.is_some());
        assert_eq!(state.available_commands.len(), 1);
        // The clients' composer reads these too.
        let clients = state.recent_events_retained_after(0);
        assert_eq!(clients.len(), kinds.len());
    }

    let told = fed
        .hears(vec![
            patches(SessionPatch {
                options: Some(vec![model("deep")]),
                ..SessionPatch::default()
            }),
            patches(SessionPatch {
                context_usage: Some(ContextUsage {
                    used: 10,
                    size: 100,
                }),
                ..SessionPatch::default()
            }),
            // The same again.
            patches(SessionPatch {
                options: Some(vec![model("deep")]),
                ..SessionPatch::default()
            }),
            patches(SessionPatch {
                prompt_suggestion: Some(Some("run the tests".to_owned())),
                remote_control: Some(None),
                retry: Some(None),
                ..SessionPatch::default()
            }),
        ])
        .await;
    assert_eq!(
        types(&told),
        [
            "session_config_options",
            "usage_update",
            "prompt_suggestion",
            "remote_control"
        ]
    );

    // Going back takes the next prompt along.
    let back = || AgentEvent::ThreadTruncate {
        item_id: ItemId::new("gone"),
    };
    let told = fed.hears(vec![back()]).await;
    assert_eq!(types(&told), ["prompt_suggestion"]);
    assert!(fed.state.read().await.prompt_suggestion.is_none());
    assert!(fed.hears(vec![back()]).await.is_empty());
}
