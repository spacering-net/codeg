use codeg_protocol::agent::{
    AgentInstanceId, EventEnvelope as Published, RequestPayload, TurnOrigin, TurnSummary,
};
use serde_json::json;
use tokio::sync::{mpsc, RwLock};

use super::*;
use crate::acp::connection::ConnectionCommand;
use crate::acp::emit::emit_with_state;
use crate::acp::rewind::Unanswered;
use crate::acp::session_state::{RequestResolution, Transcript};
use crate::driver::shell::testing::{launch, FakeHistory, Wire};
use crate::driver::shell::ConnectionShell;
use crate::models::agent::AgentType;
use crate::web::event_bridge::EventEmitter;

/// A session whose events are emitted the way the connection loop emits them.
struct Session {
    shell: ConnectionShell,
    state: Arc<RwLock<SessionState>>,
    mirror: Arc<Mirror>,
    emitter: EventEmitter,
    wire: Wire,
    _commands: mpsc::Sender<ConnectionCommand>,
}

impl Session {
    async fn start() -> Self {
        Self::with_history(None).await
    }

    async fn with_history(history: Option<Arc<FakeHistory>>) -> Self {
        let (commands, rx) = mpsc::channel(4);
        let shell = ConnectionShell::new("conn-mirror", rx);
        let (emitter, wire) = Wire::new();
        let mut launch = launch();
        launch.instance = AgentInstanceId::default_for(AgentType::Gemini);
        let history = history.map(|history| history as Arc<dyn HistorySource>);
        let mirror = Mirror::new(shell.publisher(&emitter), launch, "s0", history);
        let mut state = SessionState::new(
            "conn-mirror".to_string(),
            AgentType::Gemini,
            None,
            "test-window".to_string(),
            None,
        );
        state.mirror = Some(Arc::clone(&mirror));
        let session = Self {
            shell,
            state: Arc::new(RwLock::new(state)),
            mirror,
            emitter,
            wire,
            _commands: commands,
        };
        session.say(json!({"type": "session_started", "session_id": "S1"})).await;
        session
    }

    /// Emit the event `event` is on the wire.
    async fn say(&self, event: Value) {
        let event = serde_json::from_value(event).expect("an ACP event");
        emit_with_state(&self.state, &self.emitter, event).await;
    }

    async fn status(&self, status: &str) {
        self.say(json!({"type": "status_changed", "status": status})).await;
    }

    /// A prompt's turn begins, the way the loop begins one.
    async fn prompt(&self, id: &str, text: &str) {
        self.status("prompting").await;
        self.say(json!({
            "type": "user_message",
            "message_id": id,
            "blocks": [{"type": "text", "text": text}],
        }))
        .await;
    }

    async fn text(&self, text: &str) {
        self.say(json!({"type": "content_delta", "text": text})).await;
    }

    async fn end(&self, stop_reason: &str) {
        self.say(json!({
            "type": "turn_complete",
            "session_id": "S1",
            "stop_reason": stop_reason,
            "agent_type": "gemini",
        }))
        .await;
        self.status("connected").await;
    }

    async fn ask(&self, id: &str, tool_call: Value) {
        self.say(json!({
            "type": "permission_request",
            "request_id": id,
            "tool_call": tool_call,
            "options": [
                {"option_id": "yes", "name": "Allow", "kind": "allow_once"},
                {"option_id": "no", "name": "Reject", "kind": "reject_once"},
            ],
        }))
        .await;
    }

    fn turns(&self) -> Vec<TurnSummary> {
        self.shell.read_transcript(|t| t.turns().cloned().collect())
    }

    fn items(&self) -> Vec<Item> {
        self.shell.read_transcript(|t| t.items().cloned().collect())
    }

    fn open_requests(&self) -> Vec<Request> {
        self.shell.read_transcript(|t| t.open_requests().to_vec())
    }

    fn resolution(&self, id: &str) -> Option<RequestResolution> {
        self.shell
            .read_transcript(|t| t.resolution(&RequestId::new(id)).cloned())
    }
}

/// Each item in a word and its text.
fn told(items: &[Item]) -> Vec<(&'static str, String)> {
    items
        .iter()
        .map(|item| match &item.body {
            ItemBody::UserMessage { content, .. } => (
                "user",
                serde_json::to_value(content).expect("content")[0]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            ),
            ItemBody::AssistantText { text } => ("reply", text.clone()),
            ItemBody::Reasoning { text } => ("thought", text.clone()),
            ItemBody::ToolCall(call) => ("call", call.output.clone().unwrap_or_default()),
            ItemBody::Error { failure } => ("error", failure.message.clone()),
            _ => ("other", String::new()),
        })
        .collect()
}

fn options_of(request: &Request) -> &[ApprovalOption] {
    match &request.payload {
        RequestPayload::Approval { options, .. } => options,
        other => panic!("an approval, not {other:?}"),
    }
}

#[tokio::test]
async fn a_turn_is_published_as_the_session_has_it() {
    let mut session = Session::start().await;
    session.prompt("m1", "list the files").await;
    session.say(json!({"type": "thinking", "text": "Let me look."})).await;
    session
        .say(json!({
            "type": "tool_call",
            "tool_call_id": "c1",
            "title": "ls",
            "kind": "execute",
            "status": "in_progress",
            "raw_input": "{\"command\":\"ls\"}",
        }))
        .await;
    session
        .say(json!({
            "type": "tool_call_update",
            "tool_call_id": "c1",
            "status": "completed",
            "raw_output": "a.txt",
        }))
        .await;
    session.text("There is ").await;
    session.text("one file.").await;
    session.end("end_turn").await;

    let items = session.items();
    let expected = [
        ("user", "list the files"),
        ("thought", "Let me look."),
        ("call", "a.txt"),
        ("reply", "There is one file."),
    ];
    assert_eq!(
        told(&items),
        expected.map(|(kind, text)| (kind, text.to_owned()))
    );
    // The same reply Codeg's own readers have of the session.
    assert_eq!(
        session.state.read().await.last_assistant_text.as_deref(),
        Some("There is one file.")
    );
    let turns = session.turns();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].origin, TurnOrigin::Prompt);
    assert_eq!(turns[0].stop_reason, Some(StopReason::EndTurn));
    assert!(items
        .iter()
        .all(|item| item.turn_id.as_ref() == Some(&turns[0].turn_id)));

    // A client that applies what was sent has the same transcript.
    let sent: Vec<Published> = session.wire.envelopes();
    let mut client = Transcript::new();
    for envelope in &sent {
        client.apply(envelope);
    }
    let ours = session.shell.transcript_snapshot();
    let theirs = client.snapshot();
    assert_eq!(theirs.seq, ours.seq);
    assert_eq!(theirs.turns, ours.turns);
    assert_eq!(theirs.items, ours.items);
    assert_eq!(theirs.session, ours.session);
}

/// Of a message between agents that went into the turn nobody but Codeg tells,
/// and it is no note of the user's.
#[tokio::test]
async fn messages_between_agents_begin_a_turn_or_join_it() {
    let session = Session::start().await;
    session.prompt("cd-1", "Review the diff").await;
    session.text("Looking.").await;
    session.mirror.delivered("cd-2", "<codeg-message session_id=\"1\" relation=\"parent\">\nHurry.\n</codeg-message>".into());
    session.text("Done.").await;
    session.end("end_turn").await;

    let items = session.items();
    let expected = [
        ("user", "Review the diff"),
        ("reply", "Looking."),
        ("user", "<codeg-message session_id=\"1\" relation=\"parent\">\nHurry.\n</codeg-message>"),
        ("reply", "Done."),
    ];
    assert_eq!(told(&items), expected.map(|(kind, text)| (kind, text.to_owned())));
    let sent: Vec<_> = items
        .iter()
        .filter_map(|item| match &item.body {
            ItemBody::UserMessage { source, op_id, .. } => Some((*source, op_id.as_deref())),
            _ => None,
        })
        .collect();
    let collab = codeg_protocol::agent::UserMessageSource::Collab;
    assert_eq!(sent, [(collab, Some("cd-1")), (collab, Some("cd-2"))]);
    assert_eq!(session.turns().len(), 1);
    assert!(session.state.read().await.feedback.is_empty());
}

#[tokio::test]
async fn a_permission_is_a_card_on_its_call_until_it_is_answered() {
    let session = Session::start().await;
    session.prompt("m1", "clean up").await;
    // Asked before the call was reported.
    session
        .ask(
            "p1",
            json!({
                "toolCallId": "c1",
                "title": "rm -r build",
                "kind": "execute",
                "rawInput": {"command": "rm -r build", "description": "Remove the build"},
                "_meta": {"permission": {"version": 1, "description": "It deletes files."}},
            }),
        )
        .await;

    let open = session.open_requests();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].request_id, RequestId::new("p1"));
    assert_eq!(open[0].turn_id, Some(session.turns()[0].turn_id.clone()));
    let item_id = open[0].item_id.clone().expect("the call's item");
    let items = session.items();
    let ItemBody::ToolCall(call) = &items.last().expect("the call").body else {
        panic!("a call: {items:?}");
    };
    assert_eq!(items.last().expect("the call").id, item_id);
    assert_eq!(
        call.input.as_ref().and_then(|input| text_at(input, &["command"])),
        Some("rm -r build")
    );
    let RequestPayload::Approval { title, detail, .. } = &open[0].payload else {
        panic!("an approval");
    };
    assert_eq!(title, "Remove the build");
    assert_eq!(detail.as_deref(), Some("It deletes files."));
    let intents: Vec<_> = options_of(&open[0])
        .iter()
        .map(|option| option.intent.expect("known").action)
        .collect();
    assert_eq!(intents, [IntentAction::Allow, IntentAction::Reject]);

    session
        .say(json!({
            "type": "permission_resolved",
            "request_id": "p1",
            "option_id": "yes",
            "origin": {"kind": "extension", "instance": "acme.guard"},
        }))
        .await;
    assert!(session.open_requests().is_empty());
    let Some(RequestResolution::Resolved { answer, origin }) = session.resolution("p1") else {
        panic!("resolved: {:?}", session.resolution("p1"));
    };
    assert_eq!(
        answer,
        RequestAnswer::Option {
            option_id: "yes".to_owned(),
            feedback: None
        }
    );
    assert_eq!(
        origin,
        Some(AnswerOrigin::Extension {
            instance: "acme.guard".to_owned()
        })
    );

    // The call goes on under the same item.
    session
        .say(json!({
            "type": "tool_call",
            "tool_call_id": "c1",
            "title": "rm -r build",
            "kind": "execute",
            "status": "completed",
            "raw_output": "gone",
        }))
        .await;
    assert_eq!(session.items().last().map(|item| item.id.clone()), Some(item_id));
}

#[tokio::test]
async fn a_request_nobody_answered_is_withdrawn() {
    let session = Session::start().await;
    session.prompt("m1", "go").await;
    session.ask("p1", json!({"toolCallId": "c1", "title": "Write"})).await;
    session
        .say(json!({"type": "permission_resolved", "request_id": "p1"}))
        .await;
    assert_eq!(
        session.resolution("p1"),
        Some(RequestResolution::Withdrawn {
            cause: CancelCause::AgentWithdrew
        })
    );
    // One the turn takes with it.
    session.ask("p2", json!({"toolCallId": "c1", "title": "Write"})).await;
    session.end("cancelled").await;
    assert_eq!(
        session.resolution("p2"),
        Some(RequestResolution::Withdrawn {
            cause: CancelCause::TurnEnded
        })
    );
}

#[tokio::test]
async fn a_plan_is_read_on_the_permission_card() {
    let session = Session::start().await;
    session.prompt("m1", "plan it").await;
    session
        .say(json!({
            "type": "permission_request",
            "request_id": "p1",
            "tool_call": {
                "toolCallId": "c1",
                "title": "Ready to code?",
                "rawInput": {"plan": "1. Do it"},
            },
            "options": [
                {"option_id": "exit-plan-default", "name": "Yes", "kind": "allow_once"},
            ],
        }))
        .await;
    let open = session.open_requests();
    assert_eq!(open[0].item_id, None);
    let RequestPayload::Approval {
        subject,
        title,
        detail,
        ..
    } = &open[0].payload
    else {
        panic!("an approval");
    };
    assert_eq!(*subject, ApprovalSubject::Tool);
    assert_eq!(title, "Ready to code?");
    assert_eq!(detail.as_deref(), Some("1. Do it"));
}

#[tokio::test]
async fn a_question_keeps_the_answer_it_got() {
    let session = Session::start().await;
    session.prompt("m1", "pick").await;
    let question = |id: &str, text: &str| {
        json!({
            "id": id,
            "question": text,
            "header": "Pick",
            "multi_select": false,
            "options": [
                {"label": "A", "description": ""},
                {"label": "B", "description": ""},
            ],
        })
    };
    session
        .say(json!({
            "type": "question_request",
            "question_id": "q1",
            "questions": [question("one", "First?"), question("two", "Second?")],
        }))
        .await;
    assert!(matches!(
        &session.open_requests()[0].payload,
        RequestPayload::Question { questions } if questions.len() == 2
    ));
    // The first one was left out.
    session
        .say(json!({
            "type": "question_resolved",
            "question_id": "q1",
            "resolution": {
                "answer": {
                    "answers": [{
                        "question": "Second?",
                        "header": "Pick",
                        "multi_select": false,
                        "selected": ["B"],
                    }],
                    "declined": false,
                },
                "origin": {"kind": "chat_channel"},
                "at": "2026-01-01T00:00:00Z",
            },
        }))
        .await;
    assert_eq!(
        session.resolution("q1"),
        Some(RequestResolution::Resolved {
            answer: RequestAnswer::Answers {
                answers: vec![QuestionReply {
                    question_id: "two".to_owned(),
                    labels: vec!["B".to_owned()],
                }],
            },
            origin: Some(AnswerOrigin::ChatChannel),
        })
    );
}

#[tokio::test]
async fn a_plan_approval_goes_back_with_its_notes() {
    let session = Session::start().await;
    session.prompt("m1", "plan it").await;
    session
        .say(json!({
            "type": "plan_approval_request",
            "approval_id": "a1",
            "tool_call_id": "c1",
            "plan_markdown": "# Plan",
        }))
        .await;
    assert_eq!(options_of(&session.open_requests()[0]).len(), 1);
    session
        .say(json!({
            "type": "plan_approval_resolved",
            "approval_id": "a1",
            "resolution": {
                "answer": {"decision": "request_changes", "feedback": "smaller"},
                "origin": {"kind": "user"},
                "at": "2026-01-01T00:00:00Z",
            },
        }))
        .await;
    assert_eq!(
        session.resolution("a1"),
        Some(RequestResolution::Resolved {
            answer: RequestAnswer::Decline {
                feedback: Some("smaller".to_owned())
            },
            origin: Some(AnswerOrigin::User),
        })
    );
}

/// What a card's answer is to the agent, and what the agent's record of it is
/// to the card.
#[test]
fn a_plan_answer_survives_both_ways() {
    let answers = [
        RequestAnswer::Option {
            option_id: APPROVE_PLAN.to_owned(),
            feedback: None,
        },
        RequestAnswer::Decline {
            feedback: Some("smaller".to_owned()),
        },
        RequestAnswer::Decline { feedback: None },
    ];
    for answer in answers {
        assert_eq!(plan_decision(&answer).map(plan_answer), Some(answer));
    }
    assert_eq!(plan_decision(&RequestAnswer::Accept), None);
}

#[tokio::test]
async fn a_failed_turn_says_why_once() {
    let session = Session::start().await;
    session.prompt("m1", "go").await;
    session
        .say(json!({
            "type": "session_failure",
            "record": {
                "id": "f1",
                "revision": 1,
                "category": "service",
                "severity": "error",
                "title": "Overloaded",
            },
        }))
        .await;
    // The adapter ends it normally all the same.
    session.end("end_turn").await;
    let turn = &session.turns()[0];
    assert_eq!(turn.stop_reason, Some(StopReason::Error));
    assert_eq!(
        turn.failure.as_ref().map(|failure| failure.message.as_str()),
        Some("Overloaded")
    );
    let errors = told(&session.items())
        .into_iter()
        .filter(|(kind, _)| *kind == "error")
        .count();
    assert_eq!(errors, 1);

    // The next turn starts clean.
    session.prompt("m2", "again").await;
    session.text("Done.").await;
    session.end("end_turn").await;
    let turn = &session.turns()[1];
    assert_eq!(turn.stop_reason, Some(StopReason::EndTurn));
    assert_eq!(turn.failure, None);
}

#[tokio::test]
async fn a_turn_of_the_agents_own_gives_way_to_a_prompt() {
    let session = Session::start().await;
    assert!(session.state.write().await.begin_agent_initiated_turn());
    session.status("prompting").await;
    session.text("Your build is done.").await;
    session
        .say(json!({
            "type": "turn_complete",
            "origin": "agent_initiated_superseded",
            "session_id": "S1",
            "stop_reason": "cancelled",
            "agent_type": "gemini",
        }))
        .await;
    session.prompt("m1", "thanks").await;
    session.end("cancelled").await;

    let ends: Vec<_> = session
        .turns()
        .iter()
        .map(|turn| (turn.origin, turn.stop_reason))
        .collect();
    assert_eq!(
        ends,
        [
            (TurnOrigin::Agent, Some(StopReason::Superseded)),
            (TurnOrigin::Prompt, Some(StopReason::Cancelled)),
        ]
    );
    assert_eq!(
        told(&session.items()),
        [
            ("reply", "Your build is done.".to_owned()),
            ("user", "thanks".to_owned()),
        ]
    );
}

#[tokio::test]
async fn a_connection_that_breaks_ends_its_turn() {
    let session = Session::start().await;
    session.prompt("m1", "go").await;
    session.text("On it").await;
    session.ask("p1", json!({"toolCallId": "c1", "title": "Write"})).await;
    let broke = AcpEvent::Error {
        message: "the agent exited".to_owned(),
        agent_type: "gemini".to_owned(),
        code: Some("process_exited".to_owned()),
        details: None,
        terminal: true,
    };
    emit_with_state(&session.state, &session.emitter, broke).await;
    session.status("error").await;
    assert!(session.turns()[0].is_running());
    session.status("disconnected").await;

    let turn = &session.turns()[0];
    assert_eq!(turn.stop_reason, Some(StopReason::Error));
    assert_eq!(
        turn.failure.as_ref().map(|failure| failure.class),
        Some(FailureClass::Transport)
    );
    assert!(session.open_requests().is_empty());
}

/// A reply and its turn, as a history has them.
fn saved(turn: &str, text: &str) -> Vec<AgentEvent> {
    let turn_id = TurnId::new(turn);
    vec![
        AgentEvent::TurnStarted {
            turn_id: turn_id.clone(),
            attempt: 1,
            origin: TurnOrigin::Prompt,
        },
        AgentEvent::ItemUpsert {
            item: Item {
                id: ItemId::new(format!("{turn}-reply")),
                turn_id: Some(turn_id.clone()),
                parent_id: None,
                status: codeg_protocol::agent::ItemStatus::Completed,
                at: None,
                body: ItemBody::AssistantText {
                    text: text.to_owned(),
                },
            },
        },
        AgentEvent::TurnCompleted {
            turn_id,
            attempt: 1,
            origin: TurnOrigin::Prompt,
            stop_reason: StopReason::EndTurn,
            failure: None,
        },
    ]
}

#[tokio::test]
async fn an_opened_conversation_starts_with_its_history() {
    let history = FakeHistory::new();
    history.hold(Some("S1"), saved("old", "Hello."));
    let mut session = Session::with_history(Some(Arc::clone(&history))).await;
    let at = HistoryAt {
        conversation_id: Some(7),
        session: Some(session.mirror.live_session("S1".to_owned())),
    };
    session
        .mirror
        .read_history(at, session.shell.await_history());
    session.mirror.history_read().await;
    assert!(session.shell.has_history().await);
    assert_eq!(history.asked(), [(Some(7), Some("S1".to_owned()))]);

    // What the agent replays of it belongs to no turn.
    session.text("Hello.").await;
    session.prompt("m1", "more").await;
    session.text("Sure.").await;
    session.end("end_turn").await;
    let expected = [("reply", "Hello."), ("user", "more"), ("reply", "Sure.")];
    assert_eq!(
        told(&session.items()),
        expected.map(|(kind, text)| (kind, text.to_owned()))
    );
    // The clients find a gap where the history came in.
    let seqs: Vec<u64> = session.wire.envelopes().iter().map(|event| event.seq).collect();
    assert!(seqs.windows(2).any(|pair| pair[1] != pair[0] + 1), "{seqs:?}");
}

#[tokio::test]
async fn a_fork_continues_from_its_own_history() {
    let history = FakeHistory::new();
    history.hold(Some("S2"), saved("kept", "First."));
    let session = Session::with_history(Some(Arc::clone(&history))).await;
    for (id, reply) in [("m1", "First."), ("m2", "Second.")] {
        session.prompt(id, "go").await;
        session.text(reply).await;
        session.end("end_turn").await;
    }
    session.mirror.reseed(Some(7), "S2".to_owned()).await;
    session.say(json!({"type": "session_started", "session_id": "S2"})).await;
    assert_eq!(told(&session.items()), [("reply", "First.".to_owned())]);
    assert_eq!(
        session.shell.transcript_snapshot().session.session_id.as_deref(),
        Some("S2")
    );

    // One whose history can't be read keeps what is on screen.
    let shown = session.items();
    session.mirror.reseed(Some(7), "S3".to_owned()).await;
    assert_eq!(session.items(), shown);
}

/// Where a message on screen is found in the agent's history, and where a
/// fork "from" a turn cuts the transcript.
#[tokio::test]
async fn a_message_is_placed_among_the_ones_like_it() {
    let session = Session::start().await;
    for (id, text) in [("m1", "go  on"), ("m2", "stop"), ("m3", "go on")] {
        session.prompt(id, text).await;
        session.text("ok").await;
        session.end("end_turn").await;
    }
    let users: Vec<ItemId> = session
        .items()
        .into_iter()
        .filter(|item| matches!(item.body, ItemBody::UserMessage { .. }))
        .map(|item| item.id)
        .collect();
    let place = session.shell.message_place(&users[0]).expect("a message");
    assert_eq!((place.text.as_str(), place.repeats), ("go on", 1));
    let place = session.shell.message_place(&users[2]).expect("a message");
    assert_eq!((place.text.as_str(), place.repeats), ("go on", 0));
    assert_eq!(place.unanswered, None);

    let turns = session.turns();
    assert_eq!(
        session.shell.message_after(&turns[0].turn_id),
        Some(Some(users[1].clone()))
    );
    assert_eq!(session.shell.message_after(&turns[2].turn_id), Some(None));
    assert_eq!(session.shell.message_after(&TurnId::new("gone")), None);

    session.mirror.truncate(users[1].clone());
    assert_eq!(session.turns().len(), 1);

    // Stopped before a word of a reply.
    session.prompt("m4", "go on").await;
    session.end("cancelled").await;
    let stopped = session.items().pop().expect("the message").id;
    let place = session.shell.message_place(&stopped).expect("a message");
    let last = Unanswered {
        previous: Some("go on".to_owned()),
        copies: 1,
    };
    assert_eq!(place.unanswered, Some(last));
    let place = session.shell.message_place(&users[0]).expect("a message");
    assert_eq!(place.unanswered, None);
}
