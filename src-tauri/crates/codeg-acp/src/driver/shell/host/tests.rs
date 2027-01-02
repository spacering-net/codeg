//! The host loop on FakeDriver (task A2, phase 2).

use std::collections::BTreeMap;

use codeg_protocol::agent::{
    AnswerOrigin, Item, ItemBody, ItemStatus, StopReason, TurnId, UserBlock, UserMessageSource,
    ValueSource,
};
use tokio::sync::oneshot;

use super::super::testing::{
    approval, eventually, every_capability, host_launch, launch, session_state, transcript_of,
    trust_card, FakeFactory, FakeHistory, FakeTrust, Probe, Wire,
};
use super::super::ConnectionEnd;
use super::*;
use crate::acp::fork::ForkPoint;
use crate::acp::UserMessageBlock;
use crate::driver::fake::{FakeCall, FakeCommand, FakeDriver, FakeStep};
use crate::driver::{
    Compacting, DispatchUpdate, Forking, Goals, Initialized, OptionProbe, Rewinding,
    SessionOpened, Steering, TaskControl, TurnEnd,
};
use crate::models::agent::AgentType;

mod stop;
mod swap;

struct Harness {
    shell: ConnectionShell,
    tx: mpsc::Sender<ConnectionCommand>,
    factory: Arc<FakeFactory>,
    state: Arc<RwLock<SessionState>>,
    emitter: EventEmitter,
}

impl Harness {
    fn launch(&self) -> HostLaunch {
        host_launch(
            Arc::clone(&self.factory),
            Arc::clone(&self.state),
            self.emitter.clone(),
        )
    }
}

fn harness(declared: SessionCapabilities) -> (Harness, Wire) {
    harness_with(FakeFactory::new(declared))
}

fn harness_with(factory: Arc<FakeFactory>) -> (Harness, Wire) {
    let (tx, rx) = mpsc::channel(16);
    let (emitter, wire) = Wire::new();
    let harness = Harness {
        shell: ConnectionShell::new("conn-host", rx),
        tx,
        factory,
        state: session_state("conn-host"),
        emitter,
    };
    (harness, wire)
}

fn block(text: &str) -> PromptInputBlock {
    PromptInputBlock::Text {
        text: text.to_string(),
    }
}

fn prompt(text: &str) -> ConnectionCommand {
    prompt_command(vec![block(text)], None)
}

/// A prompt the UI sent under `client_message_id`, echoed as its
/// `UserMessage`.
fn prompt_from_ui(text: &str, client_message_id: &str) -> ConnectionCommand {
    let echo = vec![UserMessageBlock::Text {
        text: text.to_string(),
    }];
    ConnectionCommand::Prompt {
        blocks: vec![block(text)],
        user_message: Some((client_message_id.to_string(), echo)),
        internal_suffix: Vec::new(),
        reply_token: None,
        receipt: None,
        extension_frames: Vec::new(),
        origin: None,
    }
}

/// The `user_message` item a driver reports for `dispatch`, stamped with its
/// id.
fn reported_user_message(id: &str, dispatch: &Dispatch, text: &str) -> AgentEvent {
    let body = ItemBody::UserMessage {
        source: UserMessageSource::Prompt,
        content: vec![UserBlock::Text {
            text: text.to_string(),
        }],
        op_id: Some(dispatch.op_id.clone()),
    };
    item(id, Some(&dispatch.turn.turn_id), body)
}

fn user_message_op_id(shell: &ConnectionShell, id: &str) -> Option<String> {
    match shell.transcript_item(&ItemId::new(id))?.body {
        ItemBody::UserMessage { op_id, .. } => op_id,
        _ => None,
    }
}

fn prompts(driver: &FakeDriver) -> Vec<Dispatch> {
    driver
        .commands()
        .into_iter()
        .filter_map(|command| match command {
            FakeCommand::Prompt(dispatch) => Some(dispatch),
            _ => None,
        })
        .collect()
}

fn item(id: &str, turn: Option<&TurnId>, body: ItemBody) -> AgentEvent {
    AgentEvent::ItemUpsert {
        item: Item {
            id: ItemId::new(id),
            turn_id: turn.cloned(),
            parent_id: None,
            status: ItemStatus::Completed,
            at: None,
            body,
        },
    }
}

fn upsert(id: &str) -> AgentEvent {
    let text = ItemBody::AssistantText {
        text: id.to_string(),
    };
    item(id, None, text)
}

fn user_message(id: &str, turn: Option<&TurnId>, text: &str) -> AgentEvent {
    let body = ItemBody::UserMessage {
        source: UserMessageSource::Prompt,
        content: vec![UserBlock::Text {
            text: text.to_string(),
        }],
        op_id: None,
    };
    item(id, turn, body)
}

fn fork_from(turn: Option<&TurnId>) -> (ConnectionCommand, ForkReply) {
    let (reply, forked) = oneshot::channel();
    let command = ConnectionCommand::Fork {
        fork_point: turn.map(|turn| ForkPoint {
            message_id: turn.to_string(),
            message_fingerprint: None,
            message_occurrence: None,
        }),
        extensions: Default::default(),
        reply,
    };
    (command, forked)
}

type ForkReply = oneshot::Receiver<Result<ForkProtocolResult, AcpError>>;

fn rewind_to(cursor_id: &str) -> (ConnectionCommand, RewindReply) {
    let (reply, rewound) = oneshot::channel();
    let command = ConnectionCommand::Rewind {
        cursor_id: cursor_id.to_string(),
        restore_files: false,
        reply,
    };
    (command, rewound)
}

type RewindReply = oneshot::Receiver<Result<RewindOutcome, AcpError>>;

fn forks(driver: &FakeDriver) -> Vec<Option<ItemId>> {
    driver
        .commands()
        .into_iter()
        .filter_map(|command| match command {
            FakeCommand::Fork { at } => Some(at),
            _ => None,
        })
        .collect()
}

fn ended(turn: &TurnRef, stop_reason: StopReason) -> FakeStep {
    FakeStep::TurnEnded(TurnEnd {
        turn: turn.clone(),
        stop_reason,
        failure: None,
    })
}

fn allow() -> RequestAnswer {
    RequestAnswer::Option {
        option_id: "allow".to_string(),
        feedback: None,
    }
}

async fn opened(shell: &ConnectionShell) {
    eventually("the session is open", || {
        shell.transcript_snapshot().session.session_id.is_some()
    })
    .await;
}

/// Wait for the native request `native` of the current generation to be
/// open; its published id.
async fn request_open(shell: &ConnectionShell, native: &str) -> RequestId {
    let published = request_id_for(shell.current(), &RequestId::new(native));
    eventually("the request is open", || {
        shell
            .transcript_snapshot()
            .open_requests
            .iter()
            .any(|request| request.request_id == published)
    })
    .await;
    published
}

fn turns_started(events: &[AgentEvent]) -> Vec<TurnId> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::TurnStarted { turn_id, .. } => Some(turn_id.clone()),
            _ => None,
        })
        .collect()
}

fn turns_completed(events: &[AgentEvent]) -> Vec<(TurnId, StopReason)> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::TurnCompleted {
                turn_id,
                stop_reason,
                ..
            } => Some((turn_id.clone(), *stop_reason)),
            _ => None,
        })
        .collect()
}

// ── Start (module docs, 1) ──────────────────────────────────────────────

#[tokio::test]
async fn the_start_initializes_settles_trust_then_opens_the_session() {
    let (h, mut wire) = harness(every_capability());
    let trust = FakeTrust::asking(vec![trust_card("trust-1")]);
    let initial = vec![InitialOption {
        id: "model".to_string(),
        value: OptionValue::String("fast".to_string()),
    }];
    let mut launch = h.launch();
    launch.trust_store = Some(trust.clone() as Arc<dyn TrustStore>);
    launch.initial_options = initial.clone();
    launch.segment = "s2".to_string();
    let mut status = h.state.read().await.in_process_stream().subscribe();

    let host = h.shell.host(launch);
    let test = async {
        let driver = h.factory.driver(0).await;
        let card = request_open(&h.shell, "trust-1").await;
        assert_eq!(
            driver.commands(),
            vec![FakeCommand::Initialize],
            "initialized, and nothing opened while the card waits"
        );
        let trusted = RequestAnswer::Option {
            option_id: "trust".to_string(),
            feedback: None,
        };
        let outcome = h
            .shell
            .respond(&card, trusted, AnswerOrigin::User)
            .await
            .expect("a hosted connection answers");
        assert_eq!(outcome, RespondOutcome::Applied);
        opened(&h.shell).await;
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
        driver
    };
    let (result, driver) = tokio::join!(host, test);
    result.expect("a clean end");

    let commands = driver.commands();
    assert_eq!(commands[0], FakeCommand::Initialize);
    let FakeCommand::NewSession(open) = &commands[1] else {
        panic!("the session opens second: {commands:?}");
    };
    let answer = TrustAnswer {
        subject: ApprovalSubject::WorkspaceTrust,
        answer: RequestAnswer::Option {
            option_id: "trust".to_string(),
            feedback: None,
        },
    };
    assert_eq!(open.trust, TrustDecision::Answered(vec![answer.clone()]));
    assert_eq!(open.initial_options, initial);
    assert_eq!(open.segment, "s2", "items keyed under the launch's segment");
    assert_eq!(trust.asked(), vec![0, 1], "asked again after the answer");
    assert_eq!(trust.recorded(), vec![answer], "the answer was written");
    assert_eq!(commands.last(), Some(&FakeCommand::Close));

    // The card was on the wire and resolved before the session reported.
    let events = wire.events();
    let open_at = events
        .iter()
        .position(|event| matches!(event, AgentEvent::RequestOpen { .. }))
        .expect("the card opened");
    let resolved_at = events
        .iter()
        .position(|event| matches!(event, AgentEvent::RequestResolved { .. }))
        .expect("and resolved");
    let session_at = events
        .iter()
        .position(|event| {
            matches!(event, AgentEvent::SessionPatch { patch } if patch.session_id.is_some())
        })
        .expect("then the session reported");
    assert!(open_at < resolved_at && resolved_at < session_at, "{events:?}");

    // On `acp://event`, as the ACP loop: Connected, then SessionStarted.
    let mut lifecycle = Vec::new();
    while let Ok(envelope) = status.try_recv() {
        lifecycle.push(envelope.payload.clone());
    }
    let connected = lifecycle.iter().position(|event| {
        matches!(
            event,
            AcpEvent::StatusChanged {
                status: ConnectionStatus::Connected
            }
        )
    });
    let started = lifecycle.iter().position(|event| match event {
        AcpEvent::SessionStarted { session_id } => session_id == "fake-session",
        _ => false,
    });
    assert!(connected.is_some() && connected < started, "{lifecycle:?}");
}

#[tokio::test]
async fn a_declined_trust_card_fails_the_start_with_a_typed_error() {
    let (h, _wire) = harness(every_capability());
    let trust = FakeTrust::asking(vec![trust_card("trust-1")]);
    let mut launch = h.launch();
    launch.trust_store = Some(trust.clone() as Arc<dyn TrustStore>);

    let host = h.shell.host(launch);
    let test = async {
        let driver = h.factory.driver(0).await;
        let card = request_open(&h.shell, "trust-1").await;
        let declined = RequestAnswer::Decline { feedback: None };
        let outcome = h
            .shell
            .respond(&card, declined, AnswerOrigin::User)
            .await
            .expect("a hosted connection answers");
        assert_eq!(outcome, RespondOutcome::Applied);
        driver
    };
    let (result, driver) = tokio::join!(host, test);

    let error = result.expect_err("declining fails the start");
    assert!(matches!(error, HostError::TrustDeclined { .. }), "{error:?}");
    assert_eq!(error.code(), Some("workspace_trust_declined"));
    assert_eq!(
        driver.commands(),
        vec![FakeCommand::Initialize, FakeCommand::Close],
        "no session was opened in the folder"
    );
    assert!(trust.recorded().is_empty());
    assert_eq!(h.shell.close_cause(), Some(CloseCause::Exited));
}

/// A folder Claude Code would ask about, with a server of its own, over the
/// store that asks.
fn asked_by_claude(h: &Harness, root: &std::path::Path) -> HostLaunch {
    let folder = root.join("project");
    for dir in [&folder, &root.join("home/.claude")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(folder.join(".mcp.json"), r#"{"mcpServers":{"team-db":{}}}"#).unwrap();
    let mut launch = h.launch();
    launch.cwd = folder;
    launch.trust_store = Some(Arc::new(crate::drivers::claude::trust::fixture_store(root)));
    launch
}

/// Answer the card that offers it with the option of its own that reads
/// `label`.
async fn answer_labelled(shell: &ConnectionShell, label: &str) {
    let mut offered = None;
    eventually("a card offers it", || {
        let open = shell.transcript_snapshot().open_requests;
        offered = open.iter().find_map(|request| {
            let RequestPayload::Approval { options, .. } = &request.payload else {
                return None;
            };
            let option = options.iter().find(|option| option.label == label)?;
            Some((request.request_id.clone(), option.option_id.clone()))
        });
        offered.is_some()
    })
    .await;
    let (card, option_id) = offered.expect("offered");
    let answer = RequestAnswer::Option {
        option_id,
        feedback: None,
    };
    let outcome = shell
        .respond(&card, answer, AnswerOrigin::User)
        .await
        .expect("a hosted connection answers");
    assert_eq!(outcome, RespondOutcome::Applied, "{label}");
}

/// Claude Code's card has its own way to refuse, the only one its users are
/// shown: an option like any other.
#[tokio::test]
async fn the_card_s_own_no_exit_fails_the_start_too() {
    let root = tempfile::tempdir().unwrap();
    let (h, _wire) = harness(every_capability());
    let launch = asked_by_claude(&h, root.path());

    let host = h.shell.host(launch);
    let test = async {
        let driver = h.factory.driver(0).await;
        answer_labelled(&h.shell, "No, exit").await;
        driver
    };
    let (result, driver) = tokio::join!(host, test);

    let error = result.expect_err("refusing fails the start");
    assert_eq!(error.code(), Some("workspace_trust_declined"));
    let project = root.path().join("project");
    assert!(error.to_string().contains(&project.display().to_string()));
    assert_eq!(
        driver.commands(),
        vec![FakeCommand::Initialize, FakeCommand::Close],
        "no session was opened in the folder"
    );
    let saved = root.path().join("home/.claude.json");
    assert!(!saved.exists(), "and nothing was saved");
}

/// "No" to what a trusted folder brings along starts without that.
#[tokio::test]
async fn a_no_to_a_server_of_the_folder_goes_on_without_it() {
    let root = tempfile::tempdir().unwrap();
    let (h, _wire) = harness(every_capability());
    let launch = asked_by_claude(&h, root.path());

    let host = h.shell.host(launch);
    let test = async {
        answer_labelled(&h.shell, "Yes, I trust this folder").await;
        answer_labelled(&h.shell, "Continue without using this MCP server").await;
        opened(&h.shell).await;
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn an_unattended_start_never_shows_a_trust_card() {
    let (h, mut wire) = harness(every_capability());
    let trust = FakeTrust::asking(vec![trust_card("trust-1")]);
    let mut launch = h.launch();
    launch.trust_store = Some(trust.clone() as Arc<dyn TrustStore>);
    launch.trust = TrustPolicy::Unattended;

    let host = h.shell.host(launch);
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
        driver
    };
    let (result, driver) = tokio::join!(host, test);
    result.expect("a clean end");

    let FakeCommand::NewSession(open) = &driver.commands()[1] else {
        panic!("the session opens");
    };
    assert_eq!(open.trust, TrustDecision::Unattended);
    assert_eq!(trust.asked(), vec![0]);
    assert!(trust.recorded().is_empty());
    assert!(
        !wire
            .events()
            .iter()
            .any(|event| matches!(event, AgentEvent::RequestOpen { .. })),
        "nothing was shown"
    );
}

#[tokio::test]
async fn an_answer_codeg_gives_itself_is_neither_shown_nor_recorded() {
    let own = TrustAnswer {
        subject: ApprovalSubject::WorkspaceTrust,
        answer: RequestAnswer::Option {
            option_id: "untrusted".to_string(),
            feedback: None,
        },
    };
    for (policy, decided) in [
        (
            TrustPolicy::Interactive,
            TrustDecision::Answered(vec![own.clone()]),
        ),
        (TrustPolicy::Unattended, TrustDecision::Unattended),
    ] {
        let (h, mut wire) = harness(every_capability());
        let trust = FakeTrust::answering(own.clone());
        let mut launch = h.launch();
        launch.trust_store = Some(trust.clone() as Arc<dyn TrustStore>);
        launch.trust = policy;

        let host = h.shell.host(launch);
        let test = async {
            let driver = h.factory.driver(0).await;
            opened(&h.shell).await;
            h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
            driver
        };
        let (result, driver) = tokio::join!(host, test);
        result.expect("a clean end");

        let FakeCommand::NewSession(open) = &driver.commands()[1] else {
            panic!("the session opens");
        };
        assert_eq!(open.trust, decided);
        assert!(trust.recorded().is_empty());
        assert!(!wire
            .events()
            .iter()
            .any(|event| matches!(event, AgentEvent::RequestOpen { .. })));
    }
}

// ── Serve (module docs, 2) ──────────────────────────────────────────────

#[tokio::test]
async fn a_prompt_runs_in_exactly_one_turn() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        h.tx.send(prompt("hello")).await.unwrap();
        eventually("the prompt reaches the driver", || prompts(&driver).len() == 1).await;
        let dispatch = prompts(&driver).remove(0);
        assert_eq!(dispatch.input, vec![block("hello")]);
        assert_eq!(
            h.shell.turn_status().open.map(|open| open.turn),
            Some(dispatch.turn.clone()),
            "the prompt's turn was started before it went out"
        );
        driver.play(vec![ended(&dispatch.turn, StopReason::EndTurn)]).await;
        eventually("the turn settles", || h.shell.turn_status().completed == 1).await;
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
        dispatch
    };
    let (result, dispatch) = tokio::join!(host, test);
    result.expect("a clean end");

    let events = wire.events();
    assert_eq!(turns_started(&events), vec![dispatch.turn.turn_id.clone()]);
    assert_eq!(
        turns_completed(&events),
        vec![(dispatch.turn.turn_id.clone(), StopReason::EndTurn)]
    );
    let snapshot = h.shell.transcript_snapshot();
    assert_eq!(snapshot.turns.len(), 1);
    assert_eq!(snapshot.turns[0].stop_reason, Some(StopReason::EndTurn));
}

#[tokio::test]
async fn a_prompt_goes_out_under_the_id_the_ui_sent_it_with() {
    let (h, _wire) = harness(every_capability());
    let mut lifecycle = h.state.read().await.in_process_stream().subscribe();
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        h.tx.send(prompt_from_ui("hello", "optimistic-1")).await.unwrap();
        eventually("the prompt goes out", || prompts(&driver).len() == 1).await;
        let dispatch = prompts(&driver).remove(0);
        assert_eq!(dispatch.op_id, "optimistic-1");
        // The driver reports the prompt's `user_message` with the id it was
        // handed.
        driver
            .play(vec![
                FakeStep::Emit(reported_user_message("user-1", &dispatch, "hello")),
                ended(&dispatch.turn, StopReason::EndTurn),
            ])
            .await;
        eventually("the turn settles", || h.shell.turn_status().completed == 1).await;
        assert_eq!(
            user_message_op_id(&h.shell, "user-1").as_deref(),
            Some("optimistic-1")
        );

        // A sender that gives no id gets one minted.
        h.tx.send(prompt("again")).await.unwrap();
        eventually("the next prompt goes out", || prompts(&driver).len() == 2).await;
        let minted = prompts(&driver).remove(1).op_id;
        assert!(!minted.is_empty() && minted != "optimistic-1");
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");

    // The echo the composer's optimistic message is matched with: the same id.
    let mut echoed = Vec::new();
    while let Ok(envelope) = lifecycle.try_recv() {
        if let AcpEvent::UserMessage { message_id, .. } = &envelope.payload {
            echoed.push(message_id.clone());
        }
    }
    assert_eq!(echoed, vec!["optimistic-1".to_string()]);
}

#[tokio::test]
async fn a_prompt_sent_while_a_turn_runs_waits_for_it() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        h.tx.send(prompt("first")).await.unwrap();
        eventually("the first prompt goes out", || prompts(&driver).len() == 1).await;
        let first = prompts(&driver).remove(0);
        h.tx.send(prompt("second")).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert_eq!(prompts(&driver).len(), 1, "the second waits for the turn");
        driver.play(vec![ended(&first.turn, StopReason::EndTurn)]).await;
        eventually("the second goes out", || prompts(&driver).len() == 2).await;
        let second = prompts(&driver).remove(1);
        assert_eq!(second.input, vec![block("second")]);
        assert_ne!(second.turn.turn_id, first.turn.turn_id);
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn a_steer_with_no_running_turn_goes_out_as_a_prompt() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        let (reply, answered) = oneshot::channel();
        let (recorded, recorded_rx) = oneshot::channel();
        h.tx.send(ConnectionCommand::Steer {
            note_id: "note".to_string(),
            admitted_turns_completed: 0,
            blocks: vec![block("nudge")],
            expect_turns_completed: None,
            only_into_turn: false,
            extension_frames: Vec::new(),
            reply,
            recorded: recorded_rx,
        })
        .await
        .unwrap();
        assert!(matches!(answered.await.unwrap(), Ok(SteerOutcome::Submitted)));
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert!(prompts(&driver).is_empty(), "not before its note is recorded");
        recorded.send("note".to_string()).unwrap();
        eventually("it goes out as a prompt", || prompts(&driver).len() == 1).await;
        let resent = prompts(&driver).remove(0);
        assert_eq!(resent.input, vec![block("nudge")]);
        assert_eq!(resent.op_id, "note", "under the note's id");
        assert!(
            !driver
                .commands()
                .iter()
                .any(|command| matches!(command, FakeCommand::Steer(_))),
            "nothing was injected"
        );
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn a_steer_into_the_running_turn_is_injected() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        h.tx.send(prompt("work")).await.unwrap();
        eventually("the prompt goes out", || prompts(&driver).len() == 1).await;
        let turn = prompts(&driver).remove(0).turn;
        let (reply, answered) = oneshot::channel();
        let (recorded, recorded_rx) = oneshot::channel();
        h.tx.send(ConnectionCommand::Steer {
            note_id: "note".to_string(),
            admitted_turns_completed: 0,
            blocks: vec![block("also this")],
            expect_turns_completed: Some(0),
            only_into_turn: false,
            extension_frames: Vec::new(),
            reply,
            recorded: recorded_rx,
        })
        .await
        .unwrap();
        assert!(matches!(answered.await.unwrap(), Ok(SteerOutcome::Injected)));
        recorded.send(String::new()).unwrap();
        let steered: Vec<Dispatch> = driver
            .commands()
            .into_iter()
            .filter_map(|command| match command {
                FakeCommand::Steer(dispatch) => Some(dispatch),
                _ => None,
            })
            .collect();
        assert_eq!(steered.len(), 1);
        assert_eq!(steered[0].turn, turn, "into the running turn");
        assert_eq!(steered[0].input, vec![block("also this")]);
        assert_eq!(prompts(&driver).len(), 1, "not sent again as a prompt");
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

/// Codex takes no steer while its turn waits on an approval: the sender is
/// answered at once, the card can still be answered, and the note goes out as
/// the next prompt.
#[tokio::test]
async fn a_steer_the_running_turn_refuses_under_a_card_is_the_next_prompt() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        h.tx.send(prompt("work")).await.unwrap();
        eventually("the prompt goes out", || prompts(&driver).len() == 1).await;
        let turn = prompts(&driver).remove(0).turn;
        let ask = approval("ask", Some(turn.turn_id.clone()));
        let asking = driver.play(vec![FakeStep::OpenRequest(ask)]);
        let steering = async {
            let card = request_open(&h.shell, "ask").await;
            driver.push_steer_outcome(DriverSteerOutcome::PromptRequired);
            let (reply, answered) = oneshot::channel();
            let (recorded, recorded_rx) = oneshot::channel();
            h.tx.send(ConnectionCommand::Steer {
                note_id: "note".to_string(),
                admitted_turns_completed: 0,
                blocks: vec![block("the other way")],
                expect_turns_completed: Some(0),
                only_into_turn: false,
                extension_frames: Vec::new(),
                reply,
                recorded: recorded_rx,
            })
            .await
            .unwrap();
            assert!(matches!(answered.await.unwrap(), Ok(SteerOutcome::Submitted)));
            recorded.send("note".to_string()).unwrap();
            let settled = h.shell.respond(&card, allow(), AnswerOrigin::User).await;
            settled.expect("the card is answered");
        };
        tokio::join!(asking, steering);
        assert_eq!(prompts(&driver).len(), 1, "not into the running turn");
        driver.play(vec![ended(&turn, StopReason::EndTurn)]).await;
        eventually("the note goes out", || prompts(&driver).len() == 2).await;
        let resent = prompts(&driver).remove(1);
        assert_eq!(resent.input, vec![block("the other way")]);
        assert_eq!(resent.op_id, "note");
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

async fn steer_only(h: &Harness, id: &str) -> Result<SteerOutcome, AcpError> {
    let (reply, answered) = oneshot::channel();
    let (_, recorded) = oneshot::channel();
    h.tx.send(ConnectionCommand::Steer {
        note_id: id.to_string(),
        admitted_turns_completed: 0,
        blocks: vec![block("also this")],
        expect_turns_completed: Some(0),
        only_into_turn: true,
        extension_frames: Vec::new(),
        reply,
        recorded,
    })
    .await
    .unwrap();
    answered.await.unwrap()
}

/// A message that is for the running turn alone never becomes a prompt: its
/// sender hears that no turn took it, and has it still.
#[tokio::test]
async fn a_steer_for_the_running_turn_only_is_never_sent_as_a_prompt() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        let none_runs = steer_only(&h, "cd-1").await;
        assert!(matches!(none_runs, Err(AcpError::NoActiveTurn)), "{none_runs:?}");

        h.tx.send(prompt("work")).await.unwrap();
        eventually("the prompt goes out", || prompts(&driver).len() == 1).await;
        driver.push_steer_outcome(DriverSteerOutcome::PromptRequired);
        let refused = steer_only(&h, "cd-2").await;
        assert!(matches!(refused, Err(AcpError::NoActiveTurn)), "{refused:?}");
        let taken = steer_only(&h, "cd-3").await;
        assert!(matches!(taken, Ok(SteerOutcome::Injected)), "{taken:?}");

        let turn = prompts(&driver).remove(0).turn;
        driver.play(vec![ended(&turn, StopReason::EndTurn)]).await;
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert_eq!(prompts(&driver).len(), 1, "nothing goes out behind it");
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

/// A message the open turn refused waits for that turn to end. A stop sent
/// meanwhile is the open turn's: it reaches the driver at once, and the
/// message still starts the next turn.
#[tokio::test]
async fn a_message_waiting_for_the_open_turn_does_not_hold_back_its_stop() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        h.tx.send(prompt("work")).await.unwrap();
        eventually("the prompt goes out", || prompts(&driver).len() == 1).await;
        let turn = prompts(&driver).remove(0).turn;
        driver.push_steer_outcome(DriverSteerOutcome::PromptRequired);
        let (reply, answered) = oneshot::channel();
        let (recorded, recorded_rx) = oneshot::channel();
        h.tx.send(ConnectionCommand::Steer {
            note_id: "note".to_string(),
            admitted_turns_completed: 0,
            blocks: vec![block("the other way")],
            expect_turns_completed: Some(0),
            only_into_turn: false,
            extension_frames: Vec::new(),
            reply,
            recorded: recorded_rx,
        })
        .await
        .unwrap();
        assert!(matches!(answered.await.unwrap(), Ok(SteerOutcome::Submitted)));
        recorded.send("note".to_string()).unwrap();

        h.tx.send(ConnectionCommand::Cancel).await.unwrap();
        eventually("the stop reaches the driver", || {
            driver.commands().contains(&FakeCommand::Cancel)
        })
        .await;
        assert_eq!(prompts(&driver).len(), 1, "the message still waits");

        driver.play(vec![ended(&turn, StopReason::Cancelled)]).await;
        eventually("the message goes out", || prompts(&driver).len() == 2).await;
        assert_eq!(prompts(&driver)[1].input, vec![block("the other way")]);
        let open = h.shell.turn_status().open.expect("its turn runs");
        assert!(!open.cancel_requested, "the stop was the turn's before it");
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn cancel_reaches_the_driver_while_its_prompt_is_still_out() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        // The prompt doesn't return until its request is answered.
        driver.script(
            FakeCall::Prompt,
            vec![FakeStep::OpenRequest(approval("req-hold", None))],
        );
        h.tx.send(prompt("long")).await.unwrap();
        request_open(&h.shell, "req-hold").await;
        let turn = prompts(&driver).remove(0).turn;

        h.tx.send(ConnectionCommand::Cancel).await.unwrap();
        eventually("the cancel reaches the driver", || {
            driver.commands().contains(&FakeCommand::Cancel)
        })
        .await;
        assert_eq!(
            driver.waiting_requests(),
            vec![RequestId::new("req-hold")],
            "the prompt is still out"
        );
        assert!(h.shell.turn_status().open.is_some_and(|open| open.cancel_requested));

        driver.play(vec![ended(&turn, StopReason::Cancelled)]).await;
        eventually("the turn settles", || h.shell.turn_status().completed == 1).await;

        // The cancelled prompt's call never returns (its request is still
        // open), and still the next prompt goes out.
        h.tx.send(prompt("next")).await.unwrap();
        eventually("the next prompt goes out", || prompts(&driver).len() == 2).await;
        let next = prompts(&driver).remove(1);
        assert_eq!(next.input, vec![block("next")]);
        assert_ne!(next.turn, turn, "in a turn of its own");
        assert_eq!(
            driver.waiting_requests(),
            vec![RequestId::new("req-hold")],
            "the first call is still out"
        );
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
        turn
    };
    let (result, turn) = tokio::join!(host, test);
    result.expect("a clean end");
    let completed = turns_completed(&wire.events());
    assert_eq!(completed[0], (turn.turn_id, StopReason::Cancelled));
}

#[tokio::test]
async fn a_permission_answer_goes_through_the_broker_to_the_driver() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        driver.script(
            FakeCall::Prompt,
            vec![FakeStep::OpenRequest(approval("req-1", None))],
        );
        h.tx.send(prompt("run ls")).await.unwrap();
        let request = request_open(&h.shell, "req-1").await;

        let (reply, settled) = oneshot::channel();
        h.tx.send(ConnectionCommand::RespondPermission {
            request_id: request.as_str().to_string(),
            option_id: "allow".to_string(),
            origin: PermissionAnswerOrigin::User,
            reply,
        })
        .await
        .unwrap();
        assert_eq!(settled.await.unwrap(), PermissionSettlement::Settled);
        assert!(driver.commands().contains(&FakeCommand::Respond {
            request_id: RequestId::new("req-1"),
            answer: allow(),
        }));

        // A second answer finds it answered.
        let (reply, settled) = oneshot::channel();
        h.tx.send(ConnectionCommand::RespondPermission {
            request_id: request.as_str().to_string(),
            option_id: "deny".to_string(),
            origin: PermissionAnswerOrigin::ChatChannel,
            reply,
        })
        .await
        .unwrap();
        assert_eq!(settled.await.unwrap(), PermissionSettlement::NotFound);
        let responds = driver
            .commands()
            .iter()
            .filter(|command| matches!(command, FakeCommand::Respond { .. }))
            .count();
        assert_eq!(responds, 1, "only the winner reached the agent");
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
    let resolved: Vec<AgentEvent> = wire
        .events()
        .into_iter()
        .filter(|event| matches!(event, AgentEvent::RequestResolved { .. }))
        .collect();
    assert_eq!(
        resolved,
        vec![AgentEvent::RequestResolved {
            request_id: request_id_for(Fence(1), &RequestId::new("req-1")),
            answer: allow(),
            origin: Some(AnswerOrigin::User),
        }]
    );
}

#[tokio::test]
async fn a_permission_decision_picks_the_option_of_its_intent() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        driver.script(
            FakeCall::Prompt,
            vec![FakeStep::OpenRequest(approval("req-1", None))],
        );
        h.tx.send(prompt("run ls")).await.unwrap();
        let request = request_open(&h.shell, "req-1").await;
        let (reply, settled) = oneshot::channel();
        h.tx.send(ConnectionCommand::RespondPermissionDecision {
            request_id: request.as_str().to_string(),
            decision: PermissionDecision::RejectOnce,
            reason: Some("not now".to_string()),
            origin: PermissionAnswerOrigin::User,
            reply,
        })
        .await
        .unwrap();
        let (settlement, picked) = settled.await.unwrap();
        assert_eq!(settlement, PermissionSettlement::Settled);
        assert_eq!(picked.as_deref(), Some("deny"));
        assert!(driver.commands().contains(&FakeCommand::Respond {
            request_id: RequestId::new("req-1"),
            answer: RequestAnswer::Option {
                option_id: "deny".to_string(),
                feedback: Some("not now".to_string()),
            },
        }));
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn absent_capabilities_answer_not_supported() {
    let (h, _wire) = harness(SessionCapabilities::default());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        // An edit and a fork that would otherwise resolve.
        let turn = TurnId::new("turn-1");
        let sink = h.shell.event_sink(&h.emitter);
        sink.emit(Fence(1), user_message("user-1", Some(&turn), "hello"));

        for turn in [None, Some(&turn)] {
            let (fork, forked) = fork_from(turn);
            h.tx.send(fork).await.unwrap();
            let error = forked.await.unwrap().expect_err("no fork");
            assert!(error.to_string().contains("does not support session/fork"), "{error}");
        }

        let (rewind, rewound) = rewind_to("user-1");
        h.tx.send(rewind).await.unwrap();
        let error = rewound.await.unwrap().expect_err("no rewind");
        assert!(
            error.to_string().contains("does not support editing a sent message"),
            "{error}"
        );

        let (reply, stopped) = oneshot::channel();
        h.tx.send(ConnectionCommand::StopAsyncTask {
            task_id: "task-1".to_string(),
            reply,
        })
        .await
        .unwrap();
        let error = stopped.await.unwrap().expect_err("no task control");
        assert!(
            error.to_string().contains("stop_task is not supported by this agent"),
            "{error}"
        );

        let (reply, landed) = oneshot::channel();
        h.tx.send(ConnectionCommand::GoalControl {
            action: GoalControlAction::Pause,
            reply: Some(reply),
        })
        .await
        .unwrap();
        assert!(!landed.await.unwrap(), "no goal control");

        // Nothing optional reached the driver.
        assert!(driver.commands().iter().all(|command| matches!(
            command,
            FakeCommand::Initialize | FakeCommand::NewSession(_)
        )));
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn a_setter_reaches_the_driver_and_its_outcome_comes_back() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        let (reply, answered) = oneshot::channel();
        h.tx.send(ConnectionCommand::SetConfigOption {
            config_id: "model".to_string(),
            value_id: "fast".to_string(),
            reply: Some(reply),
        })
        .await
        .unwrap();
        assert_eq!(
            answered.await.unwrap(),
            Ok(SetterOutcome::Confirmed {
                current: "fast".to_string()
            })
        );
        assert!(driver.commands().contains(&FakeCommand::SetOption {
            id: "model".to_string(),
            value: OptionValue::String("fast".to_string()),
        }));
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn whoever_controls_a_goal_hears_that_it_failed() {
    let (h, _wire) = harness(every_capability());
    let mut told = h.state.read().await.in_process_stream().subscribe();
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        let refusal = Failure::new(FailureClass::Request, "No paused goal to resume.");
        driver.fail_next(FakeCall::Goal, DriverError::failed(refusal));
        let (reply, landed) = oneshot::channel();
        h.tx.send(ConnectionCommand::GoalControl {
            action: GoalControlAction::Resume,
            reply: Some(reply),
        })
        .await
        .unwrap();
        assert!(!landed.await.unwrap());
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
    let mut errors = Vec::new();
    while let Ok(envelope) = told.try_recv() {
        if let AcpEvent::Error { message, code, .. } = &envelope.payload {
            errors.push((message.clone(), code.clone()));
        }
    }
    let why = "Failed to control goal: No paused goal to resume.".to_string();
    assert_eq!(errors, [(why, Some(GOAL_CONTROL_FAILED_ERROR_CODE.to_string()))]);
}

// ── Generations (module docs, 3) ────────────────────────────────────────

#[tokio::test]
async fn a_reconnect_replaces_the_generation_in_order_and_drops_stale_events() {
    let (h, mut wire) = harness_with(FakeFactory::probing(every_capability()));
    let host = h.shell.host(h.launch());
    let test = async {
        let first = h.factory.driver(0).await;
        first.script(
            FakeCall::Prompt,
            vec![FakeStep::OpenRequest(approval("req-old", None))],
        );
        h.tx.send(prompt("before")).await.unwrap();
        request_open(&h.shell, "req-old").await;
        let old_turn = prompts(&first).remove(0).turn;

        let fence = h
            .shell
            .reconnect(Reconnect::default())
            .await
            .expect("reconnected");
        assert_eq!(fence, Fence(2));
        assert_eq!(h.shell.current(), Fence(2));
        let second = h.factory.driver(1).await;
        assert_eq!(second.fence(), Fence(2));

        // The old driver talks after it was replaced: dropped.
        first.play(vec![FakeStep::Emit(upsert("stale"))]).await;
        second.play(vec![FakeStep::Emit(upsert("fresh"))]).await;
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
        (first, second, old_turn)
    };
    let (result, (first, second, old_turn)) = tokio::join!(host, test);
    result.expect("a clean end");

    // (3) before (4): the sink was on the new fence, and off the old one,
    // when the new driver was created.
    assert_eq!(
        h.factory.probes(),
        vec![
            Probe {
                fence: Fence(1),
                takes_new: true,
                drops_old: true,
            },
            Probe {
                fence: Fence(2),
                takes_new: true,
                drops_old: true,
            },
        ]
    );
    // (1) and (2) before (3): what the old session left open ended under its
    // fence, before the sink moved (the second probe is the first event of
    // the new fence).
    let envelopes = wire.envelopes();
    let probe_at = envelopes
        .iter()
        .enumerate()
        .filter(|(_, envelope)| match &envelope.event {
            AgentEvent::SessionPatch { patch } => patch.title.as_deref() == Some("probe"),
            _ => false,
        })
        .map(|(at, _)| at)
        .collect::<Vec<_>>();
    assert_eq!(probe_at.len(), 2, "both probes went out");
    let completed_at = envelopes
        .iter()
        .position(|envelope| match &envelope.event {
            AgentEvent::TurnCompleted {
                turn_id,
                stop_reason,
                ..
            } => *turn_id == old_turn.turn_id && *stop_reason == StopReason::Cancelled,
            _ => false,
        })
        .expect("the old turn settled");
    let withdrawn_at = envelopes
        .iter()
        .position(|envelope| match &envelope.event {
            AgentEvent::RequestWithdrawn { request_id, cause } => {
                *request_id == request_id_for(Fence(1), &RequestId::new("req-old"))
                    && *cause == CancelCause::SessionEnded
            }
            _ => false,
        })
        .expect("the old request was withdrawn");
    assert!(completed_at < probe_at[1] && withdrawn_at < probe_at[1]);
    // One seq counter, no gaps, the transcript's.
    for (at, envelope) in envelopes.iter().enumerate() {
        assert_eq!(envelope.seq, at as u64 + 1);
        assert_eq!(envelope.connection_id, "conn-host");
    }
    let snapshot = h.shell.transcript_snapshot();
    assert_eq!(snapshot.seq, envelopes.len() as u64);
    assert!(snapshot.items.iter().any(|item| item.id.as_str() == "fresh"));
    assert!(!snapshot.items.iter().any(|item| item.id.as_str() == "stale"));

    // The old driver was let go; the new one resumed the same session.
    assert!(first.commands().contains(&FakeCommand::Close));
    let commands = second.commands();
    assert_eq!(commands[0], FakeCommand::Initialize);
    let FakeCommand::ResumeSession(resume) = &commands[1] else {
        panic!("the new driver resumes: {commands:?}");
    };
    assert_eq!(resume.session_id, "fake-session");
    assert_eq!(resume.open.segment, ORIGINAL_SEGMENT, "the same segment");
}

#[tokio::test]
async fn a_fork_keeps_the_fence() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        // No turn named: the tip.
        let (fork, forked) = fork_from(None);
        h.tx.send(fork).await.unwrap();
        let result = forked.await.unwrap().expect("forked");
        assert_eq!(result.forked_session_id, "fake-session-fork");
        assert_eq!(result.original_session_id, "fake-session");
        assert_eq!(h.shell.current(), Fence(1), "the generation stays");
        assert_eq!(h.factory.created(), 1, "the same driver");
        assert_eq!(forks(&driver), vec![None]);
        assert_eq!(
            h.shell.transcript_snapshot().session.session_id.as_deref(),
            Some("fake-session-fork")
        );

        // The same driver keeps taking the generation's calls.
        h.tx.send(prompt("after the fork")).await.unwrap();
        eventually("the prompt goes out", || prompts(&driver).len() == 1).await;
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn a_fork_from_a_turn_goes_at_the_turns_first_item() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        // A turn of two items, the first the prompt's.
        h.tx.send(prompt("explain")).await.unwrap();
        eventually("the prompt goes out", || prompts(&driver).len() == 1).await;
        let turn = prompts(&driver).remove(0).turn;
        let turn_id = turn.turn_id.clone();
        driver
            .play(vec![
                FakeStep::Emit(user_message("user-a", Some(&turn_id), "explain")),
                FakeStep::Emit(item(
                    "reply-a",
                    Some(&turn_id),
                    ItemBody::AssistantText {
                        text: "because".to_string(),
                    },
                )),
                ended(&turn, StopReason::EndTurn),
            ])
            .await;
        eventually("the turn settles", || h.shell.turn_status().completed == 1).await;

        let (fork, forked) = fork_from(Some(&turn_id));
        h.tx.send(fork).await.unwrap();
        forked.await.unwrap().expect("forked");
        assert_eq!(forks(&driver), vec![Some(ItemId::new("user-a"))]);

        // A turn the transcript doesn't hold forks nowhere.
        let (fork, forked) = fork_from(Some(&TurnId::new("turn-gone")));
        h.tx.send(fork).await.unwrap();
        let error = forked.await.unwrap().expect_err("no such turn");
        assert!(error.to_string().contains("turn-gone"), "{error}");
        assert_eq!(forks(&driver).len(), 1, "the driver wasn't asked");
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn an_edit_rewinds_to_its_user_message_then_the_edited_prompt_goes_out() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        let sink = h.shell.event_sink(&h.emitter);
        sink.emit(Fence(1), user_message("user-1", None, "first   draft"));
        sink.emit(Fence(1), upsert("reply-1"));

        // The cursor: the item, checked by its text.
        let user = ItemId::new("user-1");
        let cursor = h.shell.rewind_cursor(&user, "first draft").expect("found");
        assert_eq!(cursor, "user-1");
        let mismatch = h.shell.rewind_cursor(&user, "another text");
        assert!(mismatch.unwrap_err().to_string().contains("does not match"));
        let not_a_message = h.shell.rewind_cursor(&ItemId::new("reply-1"), "reply-1");
        assert!(not_a_message.unwrap_err().to_string().contains("not in the agent's history"));

        // A cursor that names no user message: refused, nothing changed.
        let (rewind, rewound) = rewind_to("reply-1");
        h.tx.send(rewind).await.unwrap();
        let outcome = rewound.await.unwrap().expect("answered");
        assert!(!outcome.rewound);
        assert_eq!(outcome.reason.as_deref(), Some(REASON_UNAVAILABLE));
        assert!(
            !driver
                .commands()
                .iter()
                .any(|command| matches!(command, FakeCommand::Rewind { .. })),
            "the driver wasn't asked"
        );

        // Rewound to before it, then the edited message admitted.
        let (rewind, rewound) = rewind_to(&cursor);
        h.tx.send(rewind).await.unwrap();
        let outcome = rewound.await.unwrap().expect("answered");
        assert_eq!(
            outcome,
            RewindOutcome {
                rewound: true,
                reason: None,
            }
        );
        h.tx.send(prompt("second draft")).await.unwrap();
        eventually("the edited prompt goes out", || prompts(&driver).len() == 1).await;
        let commands = driver.commands();
        let rewound_at = commands
            .iter()
            .position(|command| {
                *command
                    == FakeCommand::Rewind {
                        before: user.clone(),
                        // Files stay as they are: nobody asked to restore them.
                        restore_files: false,
                    }
            })
            .expect("the driver rewound the conversation to the item");
        let prompted_at = commands
            .iter()
            .position(|command| matches!(command, FakeCommand::Prompt(_)))
            .expect("then prompted");
        assert!(rewound_at < prompted_at);
        assert_eq!(prompts(&driver)[0].input, vec![block("second draft")]);
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

/// #1576: a message stopped before the agent wrote it down has nothing to
/// cut but the transcript; one that was answered is refused as before.
#[tokio::test]
async fn an_edit_of_a_message_the_agent_never_recorded_cuts_the_transcript_only() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        let sink = h.shell.event_sink(&h.emitter);
        sink.emit(Fence(1), user_message("user-1", None, "first"));
        sink.emit(Fence(1), upsert("reply-1"));
        sink.emit(Fence(1), user_message("user-2", None, "second"));
        let held = |id: &str| h.shell.transcript_item(&ItemId::new(id)).is_some();

        driver.fail_next(FakeCall::Rewind, DriverError::NotRecorded);
        let (rewind, rewound) = rewind_to("user-1");
        h.tx.send(rewind).await.unwrap();
        let outcome = rewound.await.unwrap().expect("answered");
        assert!(!outcome.rewound, "it was answered: more than it would go");
        assert!(held("user-1") && held("user-2"));

        driver.fail_next(FakeCall::Rewind, DriverError::NotRecorded);
        let (rewind, rewound) = rewind_to("user-2");
        h.tx.send(rewind).await.unwrap();
        let outcome = rewound.await.unwrap().expect("answered");
        assert_eq!(
            outcome,
            RewindOutcome {
                rewound: true,
                reason: None,
            }
        );
        assert!(held("reply-1") && !held("user-2"));
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

// ── End (module docs, 4) ────────────────────────────────────────────────

#[tokio::test]
async fn the_close_cause_is_recorded_first_and_decides_what_the_open_turn_becomes() {
    for cause in [CloseCause::Disconnect, CloseCause::Move] {
        let (h, mut wire) = harness(every_capability());
        let host = h.shell.host(h.launch());
        let test = async {
            let driver = h.factory.driver(0).await;
            driver.script(
                FakeCall::Prompt,
                vec![FakeStep::OpenRequest(approval("req-1", None))],
            );
            h.tx.send(prompt("work")).await.unwrap();
            request_open(&h.shell, "req-1").await;
            // The move engine records its cause before it disconnects.
            if cause == CloseCause::Move {
                h.shell.mark_closing(CloseCause::Move);
            }
            h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
            driver
        };
        let (result, driver) = tokio::join!(host, test);
        assert!(result.is_ok(), "a clean end: {result:?}");
        assert_eq!(h.shell.close_cause(), Some(cause));
        assert_eq!(driver.commands().last(), Some(&FakeCommand::Close));

        let events = wire.events();
        let withdrawn = events.iter().find_map(|event| match event {
            AgentEvent::RequestWithdrawn { cause, .. } => Some(*cause),
            _ => None,
        });
        let status = h.shell.turn_status();
        if cause == CloseCause::Move {
            // Not a turn end: the turn waits for the conversation's next
            // instance.
            assert!(turns_completed(&events).is_empty(), "{events:?}");
            assert!(status.open.is_some_and(|open| open.deferred.is_some()));
            assert_eq!(withdrawn, Some(CancelCause::Moved));
        } else {
            assert_eq!(turns_completed(&events).len(), 1);
            assert_eq!(turns_completed(&events)[0].1, StopReason::Cancelled);
            assert_eq!(withdrawn, Some(CancelCause::SessionEnded));
        }

        // The teardown after keeps the cause. It ends Disconnected, unless the
        // conversation goes on at another connection: whoever closed this one
        // says so, and that is the last of it.
        let end = ConnectionEnd {
            agent_type: AgentType::Codex,
            state: Arc::clone(&h.state),
            emitter: EventEmitter::Noop,
            selection: None,
            delegation: None,
            launch_credentials: Default::default(),
        };
        h.shell.finish(end, result).await;
        assert_eq!(h.shell.close_cause(), Some(cause));
        let ended = h.state.read().await.status == ConnectionStatus::Disconnected;
        assert_eq!(ended, cause == CloseCause::Disconnect);
    }
}

// ── The published stream ────────────────────────────────────────────────

#[tokio::test]
async fn the_sink_sequences_reduces_and_sends_the_current_fence_only() {
    let (h, mut wire) = harness(every_capability());
    let sink = h.shell.event_sink(&h.emitter);
    assert!(sink.emit(Fence(1), upsert("a")));
    assert!(sink.emit(Fence(1), upsert("b")));
    assert!(!sink.emit(Fence(2), upsert("future")), "not this generation's");

    let envelopes = wire.envelopes();
    assert_eq!(
        envelopes.iter().map(|envelope| envelope.seq).collect::<Vec<_>>(),
        vec![1, 2]
    );
    let snapshot = h.shell.transcript_snapshot();
    assert_eq!(snapshot.seq, 2);
    let ids: Vec<&str> = snapshot.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(ids, vec!["a", "b"]);
    assert!(h.shell.transcript_item(&ItemId::new("b")).is_some());
    assert!(h.shell.transcript_item(&ItemId::new("future")).is_none());
}

/// The agent says the prompt back with what Codeg wrote after it: the
/// conversation shows the user's words, and edit-and-resend finds them.
#[tokio::test]
async fn a_prompt_said_back_shows_without_what_codeg_added() {
    let (h, _wire) = harness(every_capability());
    let sink = h.shell.event_sink(&h.emitter);
    let mut sent = vec![block("[@Codex](codeg://agent/codex) look at the build")];
    crate::acp::agent_mentions::append_agent_routes(&mut sent, true);
    let [PromptInputBlock::Text { text }, PromptInputBlock::Text { text: route }] = &sent[..]
    else {
        panic!("no route was added: {sent:?}")
    };
    let said = |content: &[&str]| {
        let content = content
            .iter()
            .map(|text| UserBlock::Text {
                text: (*text).to_owned(),
            })
            .collect();
        ItemBody::UserMessage {
            source: UserMessageSource::Prompt,
            content,
            op_id: None,
        }
    };
    // One text each, as Codex says it back, and one text in all, as others do.
    let joined = format!("{text}\n\n{route}");
    for (id, content) in [("two", vec![&text[..], &route[..]]), ("one", vec![&joined[..]])] {
        sink.emit(Fence(1), item(id, None, said(&content)));
        let shown = h.shell.transcript_item(&ItemId::new(id)).expect("shown");
        assert_eq!(shown.body, said(&[text]), "{id}");
        assert!(h.shell.rewind_cursor(&ItemId::new(id), text).is_ok(), "{id}");
    }
    assert!(sink.emit(Fence(1), item("route", None, said(&[route]))));
    assert!(h.shell.transcript_item(&ItemId::new("route")).is_none(), "nobody wrote it");
}

/// A message between agents is one by what it was sent under, or by a frame
/// that only Codeg can have written.
#[tokio::test]
async fn a_message_between_agents_is_no_prompt_of_the_users() {
    let (h, _wire) = harness(every_capability());
    let sink = h.shell.event_sink(&h.emitter);
    let report = "<codeg-report session_id=\"7\" title=\"ui\" status=\"completed\">\nDone.\n</codeg-report>";
    let frame = crate::acp::agent_mentions::render_operation_frame("cd-1").expect("a frame");
    let bare = frame.replace('\u{1e}', " ");
    let said = |text: &str, op_id: Option<&str>| ItemBody::UserMessage {
        source: UserMessageSource::Steer,
        content: vec![UserBlock::Text {
            text: text.to_owned(),
        }],
        op_id: op_id.map(str::to_owned),
    };
    let shown = |id: &str, text: &str, op_id: Option<&str>| {
        sink.emit(Fence(1), item(id, None, said(text, op_id)));
        let ItemBody::UserMessage {
            source,
            content,
            op_id,
        } = h.shell.transcript_item(&ItemId::new(id)).expect("shown").body
        else {
            panic!("not a user message");
        };
        assert_eq!(content, vec![UserBlock::Text { text: report.to_owned() }], "{id}");
        (source, op_id)
    };
    let (framed, stored) = (format!("{report}\n\n{frame}"), format!("{report}\n\n{bare}"));
    let collab = |op_id: &str| (UserMessageSource::Collab, Some(op_id.to_owned()));
    assert_eq!(shown("sent", report, Some("cd-1")), collab("cd-1"));
    assert_eq!(shown("echo", &framed, Some("cd-1")), collab("cd-1"));
    // Without an id, and one that went out again under another.
    assert_eq!(shown("told", &framed, None), collab("cd-1"));
    assert_eq!(shown("again", &framed, Some("op-2")), collab("op-2"));
    // The user sent this one, whatever it says.
    let own = (UserMessageSource::Steer, Some("op-3".to_owned()));
    assert_eq!(shown("own", report, Some("op-3")), own);
    assert_eq!(shown("copied", &stored, Some("op-3")), own);
    assert_eq!(shown("typed", &stored, None), (UserMessageSource::Steer, None));
}

#[tokio::test]
async fn a_connection_no_driver_hosts_answers_not_supported() {
    let (_tx, rx) = mpsc::channel::<ConnectionCommand>(1);
    let shell = ConnectionShell::new("conn-acp", rx);
    let result = shell
        .respond(&RequestId::new("req-1"), allow(), AnswerOrigin::User)
        .await;
    assert!(matches!(result, Err(RespondError::NotHosted)));
    assert!(matches!(
        shell.reconnect(Reconnect::default()).await,
        Err(ReconnectError::NotHosted)
    ));
}

// ── Answers across generations ──────────────────────────────────────────

#[tokio::test]
async fn an_answer_to_an_earlier_generation_never_reaches_a_reused_native_id() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let first = h.factory.driver(0).await;
        first.script(
            FakeCall::Prompt,
            vec![FakeStep::OpenRequest(approval("req-1", None))],
        );
        h.tx.send(prompt("one")).await.unwrap();
        let stale = request_open(&h.shell, "req-1").await;

        h.shell
            .reconnect(Reconnect::default())
            .await
            .expect("reconnected");
        let second = h.factory.driver(1).await;
        // The new process starts its ids over: the same native id, the
        // same option.
        let asked = second.play(vec![FakeStep::OpenRequest(approval("req-1", None))]);
        let answers = async {
            let fresh = request_open(&h.shell, "req-1").await;
            assert_ne!(fresh, stale, "published apart");
            // The delayed approval of the first generation's card.
            let late = h
                .shell
                .respond(&stale, allow(), AnswerOrigin::User)
                .await
                .expect("a hosted connection answers");
            assert_eq!(late, RespondOutcome::Gone);
            assert!(
                !second
                    .commands()
                    .iter()
                    .any(|command| matches!(command, FakeCommand::Respond { .. })),
                "the new request wasn't answered"
            );
            let open = h.shell.transcript_snapshot().open_requests;
            assert!(open.iter().any(|request| request.request_id == fresh));

            let answered = h
                .shell
                .respond(&fresh, allow(), AnswerOrigin::User)
                .await
                .expect("a hosted connection answers");
            assert_eq!(answered, RespondOutcome::Applied);
        };
        let ((), ()) = tokio::join!(asked, answers);
        assert!(
            second.commands().contains(&FakeCommand::Respond {
                request_id: RequestId::new("req-1"),
                answer: allow(),
            }),
            "the agent got it under its own id"
        );
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn an_answer_whose_caller_goes_away_is_still_delivered_and_settled() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        // Taking the answer holds the driver until its other request goes.
        driver.script(
            FakeCall::Respond,
            vec![FakeStep::OpenRequest(approval("hold", None))],
        );
        let asked = driver.play(vec![FakeStep::OpenRequest(approval("req-1", None))]);
        let rest = async {
            let request = request_open(&h.shell, "req-1").await;
            // The HTTP request is dropped while the answer is with the agent.
            let answering = h.shell.respond(&request, allow(), AnswerOrigin::User);
            let dropped = tokio::time::timeout(Duration::from_millis(50), answering).await;
            assert!(dropped.is_err(), "still with the agent when dropped");
            request_open(&h.shell, "hold").await;

            // The delivery runs on and settles the request as delivered.
            driver
                .play(vec![FakeStep::Withdraw(
                    RequestId::new("hold"),
                    CancelCause::AgentWithdrew,
                )])
                .await;
            eventually("the answer settles", || {
                !h.shell
                    .transcript_snapshot()
                    .open_requests
                    .iter()
                    .any(|open| open.request_id == request)
            })
            .await;
            let again = h
                .shell
                .respond(&request, allow(), AnswerOrigin::User)
                .await
                .expect("a hosted connection answers");
            assert_eq!(again, RespondOutcome::AlreadyResolved);
            request
        };
        let ((), request) = tokio::join!(asked, rest);
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
        request
    };
    let (result, request) = tokio::join!(host, test);
    result.expect("a clean end");
    let events = wire.events();
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::RequestResolved { request_id, .. } if *request_id == request
    )));
    assert!(!events.iter().any(|event| matches!(
        event,
        AgentEvent::RequestWithdrawn { request_id, .. } if *request_id == request
    )));
}

// ── A stop before the prompt is written ─────────────────────────────────

/// A sender whose `attempted` waits until the test opens the gate.
struct GatedReceipt {
    gate: Mutex<Option<oneshot::Receiver<()>>>,
}

#[async_trait::async_trait]
impl PromptReceiptSink for GatedReceipt {
    async fn attempted(&self, _op_id: &str) -> Result<(), String> {
        let gate = lock(&self.gate).take();
        if let Some(gate) = gate {
            let _ = gate.await;
        }
        Ok(())
    }

    async fn received(&self, _op_id: &str, _via: ReceiptVia) {}
}

#[tokio::test]
async fn a_prompt_stopped_before_it_is_written_never_goes_and_settles_once() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        let (open_gate, gate) = oneshot::channel();
        let receipt = PromptReceipt {
            op_id: "op-gated".to_string(),
            sink: Arc::new(GatedReceipt {
                gate: Mutex::new(Some(gate)),
            }),
        };
        h.tx.send(ConnectionCommand::Prompt {
            blocks: vec![block("never")],
            user_message: None,
            internal_suffix: Vec::new(),
            reply_token: None,
            receipt: Some(receipt),
            extension_frames: Vec::new(),
            origin: None,
        })
        .await
        .unwrap();
        eventually("the turn opens", || h.shell.turn_status().open.is_some()).await;

        // Stopped while the sender is still asked.
        h.tx.send(ConnectionCommand::Cancel).await.unwrap();
        eventually("the turn settles", || h.shell.turn_status().completed == 1).await;
        open_gate.send(()).unwrap();

        // The next prompt goes; the stopped one never did.
        h.tx.send(prompt("next")).await.unwrap();
        eventually("the next prompt goes out", || prompts(&driver).len() == 1).await;
        let sent = prompts(&driver);
        assert_eq!(sent[0].input, vec![block("next")]);
        assert_ne!(sent[0].op_id, "op-gated");
        assert!(
            !driver.commands().contains(&FakeCommand::Cancel),
            "the idle driver had nothing to stop"
        );
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
    let completed = turns_completed(&wire.events());
    assert_eq!(
        completed[0].1,
        StopReason::Cancelled,
        "the stopped turn, once: {completed:?}"
    );
    assert_eq!(
        completed.len(),
        2,
        "the stopped turn and the next one's end on disconnect"
    );
}

// ── A session the agent has nothing of ──────────────────────────────────

fn not_found() -> DriverError {
    let mut failure = Failure::new(FailureClass::Request, "no session is saved under that id");
    failure.native_code = Some(SessionTarget::NOT_FOUND.to_string());
    DriverError::Failed(Box::new(failure))
}

/// Host a launch that opens `session`, whose open the driver refuses with
/// `error`. A trust card holds the start back while the refusal is scripted;
/// `meanwhile` runs then too.
async fn refused_open(
    h: &Harness,
    session: SessionTarget,
    error: DriverError,
    meanwhile: impl Future<Output = ()>,
) -> (Result<(), HostError>, Arc<FakeDriver>) {
    let call = match &session {
        SessionTarget::Load { .. } => FakeCall::LoadSession,
        _ => FakeCall::ResumeSession,
    };
    let trust = FakeTrust::asking(vec![trust_card("trust-1")]);
    let mut launch = h.launch();
    launch.session = session;
    launch.trust_store = Some(trust as Arc<dyn TrustStore>);
    let host = h.shell.host(launch);
    let test = async {
        let driver = h.factory.driver(0).await;
        let card = request_open(&h.shell, "trust-1").await;
        driver.fail_next(call, error);
        meanwhile.await;
        let trusted = RequestAnswer::Option {
            option_id: "trust".to_string(),
            feedback: None,
        };
        h.shell
            .respond(&card, trusted, AnswerOrigin::User)
            .await
            .expect("a hosted connection answers");
        // A disconnect would stop a start that still runs.
        eventually("the session is open, or the start failed", || {
            h.shell.transcript_snapshot().session.session_id.is_some()
                || h.shell.close_cause().is_some()
        })
        .await;
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
        driver
    };
    tokio::join!(host, test)
}

fn saved(session_id: &str) -> SessionTarget {
    SessionTarget::Resume {
        session_id: session_id.to_string(),
        store: Some(PathBuf::from("fixture-store-1")),
    }
}

/// The refusal stood: nothing new was opened, and the caller is told why.
fn assert_not_found(result: Result<(), HostError>, driver: &FakeDriver) {
    let error = result.expect_err("the start fails");
    let HostError::Driver { op, source } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(*op, "open_session");
    assert!(session_not_found(source), "{source:?}");
    assert!(driver.expects_saved(), "the driver is not to open one either");
    assert!(
        !driver
            .commands()
            .iter()
            .any(|command| matches!(command, FakeCommand::NewSession(_))),
        "a conversation with history is never replaced by an empty one"
    );
}

#[tokio::test]
async fn a_chat_never_prompted_starts_afresh_when_its_session_was_not_saved() {
    let load = SessionTarget::Load {
        session_id: "native-1".to_string(),
        store: None,
    };
    for session in [saved("native-1"), load] {
        let (h, mut wire) = harness(every_capability());
        let state = Arc::clone(&h.state);
        // The first prompt, typed while the session opens, links the row.
        let linked = async move {
            state.write().await.conversation_id = Some(7);
        };
        let (result, driver) = refused_open(&h, session, not_found(), linked).await;
        result.expect("a clean end");
        assert!(!driver.expects_saved());
        let commands = driver.commands();
        let (FakeCommand::ResumeSession(refused) | FakeCommand::LoadSession(refused)) =
            &commands[1]
        else {
            panic!("the saved session is asked for first: {commands:?}");
        };
        let FakeCommand::NewSession(open) = &commands[2] else {
            panic!("then a new one is opened: {commands:?}");
        };
        assert_eq!(open, &refused.open, "with the same settings");
        assert!(
            wire.events().iter().any(|event| matches!(
                event,
                AgentEvent::SessionPatch { patch }
                    if patch.session_id.as_deref() == Some("fake-session")
            )),
            "the connection is on the new session"
        );
    }
}

#[tokio::test]
async fn a_saved_conversation_keeps_its_not_found_error() {
    // Opened from history, bound to its row, or linked by its prompt.
    let marks: [fn(&mut SessionState); 3] = [
        |state| state.opened_conversation_id = Some(7),
        |state| state.selection_conversation_id = Some(7),
        |state| state.conversation_id = Some(7),
    ];
    for mark in marks {
        let (h, _wire) = harness(every_capability());
        mark(&mut *h.state.write().await);
        let (result, driver) = refused_open(&h, saved("native-1"), not_found(), async {}).await;
        assert_not_found(result, &driver);
    }
}

#[tokio::test]
async fn another_refusal_never_starts_a_new_session() {
    let (h, _wire) = harness(every_capability());
    let mut busy = Failure::new(FailureClass::Request, "the session has an active writer");
    busy.native_code = Some("-32600".to_string());
    let busy = DriverError::Failed(Box::new(busy));
    let (result, driver) = refused_open(&h, saved("native-1"), busy, async {}).await;
    let error = result.expect_err("the start fails");
    assert_eq!(error.to_string(), "the session has an active writer");
    assert_eq!(driver.commands().len(), 3, "{:?}", driver.commands());
}

/// Two reconnects of a chat whose session the agent doesn't have: before its
/// first prompt, and after one that no conversation was linked for.
#[tokio::test]
async fn a_reconnect_starts_afresh_only_before_the_first_prompt() {
    for prompted in [false, true] {
        let (h, _wire) = harness(every_capability());
        let trust = FakeTrust::asking(vec![trust_card("trust-1")]);
        let mut launch = h.launch();
        launch.trust_store = Some(trust as Arc<dyn TrustStore>);
        let trusted = || RequestAnswer::Option {
            option_id: "trust".to_string(),
            feedback: None,
        };
        let host = h.shell.host(launch);
        let test = async {
            let first = h.factory.driver(0).await;
            let card = request_open(&h.shell, "trust-1").await;
            let answered = h.shell.respond(&card, trusted(), AnswerOrigin::User).await;
            answered.expect("a hosted connection answers");
            opened(&h.shell).await;
            if prompted {
                h.tx.send(prompt("hello")).await.unwrap();
                eventually("the prompt is written", || prompts(&first).len() == 1).await;
            }
            let again = async {
                let second = h.factory.driver(1).await;
                let card = request_open(&h.shell, "trust-1").await;
                second.fail_next(FakeCall::ResumeSession, not_found());
                let answered = h.shell.respond(&card, trusted(), AnswerOrigin::User).await;
                answered.expect("a hosted connection answers");
                second
            };
            let (reconnected, second) =
                tokio::join!(h.shell.reconnect(Reconnect::default()), again);
            if reconnected.is_ok() {
                h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
            }
            (reconnected, second)
        };
        let (result, (reconnected, second)) = tokio::join!(host, test);
        if prompted {
            assert_eq!(reconnected, Err(ReconnectError::Ended));
            assert_not_found(result, &second);
        } else {
            reconnected.expect("reconnected");
            result.expect("a clean end");
            let commands = second.commands();
            assert!(
                matches!(commands[2], FakeCommand::NewSession(_)),
                "{commands:?}"
            );
        }
    }
}

// ── The session a reconnect resumes ─────────────────────────────────────

fn resumed(driver: &FakeDriver) -> Option<(String, Option<PathBuf>)> {
    driver.commands().into_iter().find_map(|command| match command {
        FakeCommand::ResumeSession(resume) => Some((resume.session_id, resume.store)),
        _ => None,
    })
}

#[tokio::test]
async fn a_reconnect_resumes_the_session_the_connection_is_on_now() {
    let (h, _wire) = harness(every_capability());
    let mut launch = h.launch();
    launch.session = SessionTarget::Resume {
        session_id: "native-1".to_string(),
        store: Some(PathBuf::from("fixture-store-1")),
    };
    let host = h.shell.host(launch);
    let test = async {
        h.factory.driver(0).await;
        opened(&h.shell).await;
        h.shell
            .reconnect(Reconnect::default())
            .await
            .expect("reconnected");
        let second = h.factory.driver(1).await;

        // `/clear`: the agent is on another session now.
        let cleared = AgentEvent::SessionPatch {
            patch: Box::new(SessionPatch {
                session_id: Some("native-2".to_string()),
                ..SessionPatch::default()
            }),
        };
        second.play(vec![FakeStep::Emit(cleared)]).await;
        h.shell
            .reconnect(Reconnect::default())
            .await
            .expect("reconnected again");
        let third = h.factory.driver(2).await;
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
        (second, third)
    };
    let (result, (second, third)) = tokio::join!(host, test);
    result.expect("a clean end");
    assert_eq!(
        resumed(&second),
        Some((
            "native-1".to_string(),
            Some(PathBuf::from("fixture-store-1"))
        )),
        "the same session, from its store"
    );
    assert_eq!(
        resumed(&third),
        Some(("native-2".to_string(), None)),
        "the session `/clear` moved to, whose store isn't the old one"
    );
}

#[tokio::test]
async fn a_reconnect_whose_old_driver_cannot_let_go_ends_the_connection() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let first = h.factory.driver(0).await;
        opened(&h.shell).await;
        let held = Failure::new(FailureClass::Transport, "the session writer is still held");
        first.fail_next(FakeCall::Close, DriverError::Failed(Box::new(held)));
        h.shell.reconnect(Reconnect::default()).await
    };
    let (result, reconnected) = tokio::join!(host, test);
    assert_eq!(reconnected, Err(ReconnectError::Ended));
    let error = result.expect_err("the connection ends");
    assert!(
        matches!(error, HostError::Driver { op: "close", .. }),
        "{error:?}"
    );
    assert_eq!(h.shell.close_cause(), Some(CloseCause::Exited));
    assert_eq!(h.factory.created(), 1, "no second writer was started");
}

// ── Option apply rules ──────────────────────────────────────────────────

fn option(id: &str, apply: OptionApply) -> ConfigOption {
    ConfigOption {
        id: id.to_string(),
        name: id.to_string(),
        description: None,
        category: OptionCategory::Other,
        kind: OptionKind::Select {
            value: Some("low".to_string()),
            choices: Vec::new(),
        },
        apply,
        recommended: None,
        pending: None,
        value_source: ValueSource::Applied,
        disabled_reason: None,
        model_levels: BTreeMap::new(),
    }
}

fn catalog(options: Vec<ConfigOption>) -> FakeStep {
    FakeStep::Emit(AgentEvent::SessionPatch {
        patch: Box::new(SessionPatch {
            options: Some(options),
            ..SessionPatch::default()
        }),
    })
}

fn set(id: &str, value: &str, reply: SetterReply) -> ConnectionCommand {
    ConnectionCommand::SetConfigOption {
        config_id: id.to_string(),
        value_id: value.to_string(),
        reply: Some(reply),
    }
}

fn options_sent(driver: &FakeDriver) -> Vec<(String, OptionValue)> {
    driver
        .commands()
        .into_iter()
        .filter_map(|command| match command {
            FakeCommand::SetOption { id, value } => Some((id, value)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn option_changes_follow_the_options_apply_rule() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        driver
            .play(vec![catalog(vec![
                option("effort", OptionApply::IdleOnly),
                option("sandbox", OptionApply::NewSession),
            ])])
            .await;
        h.tx.send(prompt("work")).await.unwrap();
        eventually("the turn runs", || prompts(&driver).len() == 1).await;
        let turn = prompts(&driver).remove(0).turn;

        // `idle_only` mid-turn: nothing waits for the turn; not sent.
        let (reply, effort) = oneshot::channel();
        h.tx.send(set("effort", "high", reply)).await.unwrap();
        assert_eq!(effort.await.unwrap(), Ok(SetterOutcome::TurnRuns));

        // `new_session`: not for this session; nothing sent, and said so.
        let (reply, sandbox) = oneshot::channel();
        h.tx.send(set("sandbox", "strict", reply)).await.unwrap();
        assert_eq!(sandbox.await.unwrap(), Ok(SetterOutcome::NotExecuted));
        assert!(options_sent(&driver).is_empty(), "nothing went out");

        // Between turns, `idle_only` goes out at once.
        driver.play(vec![ended(&turn, StopReason::EndTurn)]).await;
        eventually("the turn settles", || h.shell.turn_status().completed == 1).await;
        let (reply, effort) = oneshot::channel();
        h.tx.send(set("effort", "high", reply)).await.unwrap();
        assert_eq!(
            effort.await.unwrap(),
            Ok(SetterOutcome::Confirmed {
                current: "high".to_string()
            })
        );
        assert_eq!(
            options_sent(&driver),
            vec![("effort".to_string(), OptionValue::String("high".to_string()))]
        );

        // The next session opens with the new-session change.
        h.shell
            .reconnect(Reconnect::default())
            .await
            .expect("reconnected");
        let second = h.factory.driver(1).await;
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
        second
    };
    let (result, second) = tokio::join!(host, test);
    result.expect("a clean end");
    let commands = second.commands();
    let FakeCommand::ResumeSession(resume) = &commands[1] else {
        panic!("the next session resumes: {commands:?}");
    };
    assert!(resume.open.initial_options.contains(&InitialOption {
        id: "sandbox".to_string(),
        value: OptionValue::String("strict".to_string()),
    }));
    assert!(options_sent(&second).is_empty());
}

/// Holds what it is told of, and leaves it held.
struct Holding;

impl crate::driver::turn::HeldTurns for Holding {
    fn held(&self, _turn: &TurnRef, _failure: &Failure, _how: crate::driver::turn::HeldAs) {}
}

#[tokio::test]
async fn a_turn_held_after_its_end_takes_idle_only_changes() {
    let (h, _wire) = harness(every_capability());
    assert!(h.shell.turns.set_held_turns(Arc::new(Holding)));
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        driver
            .play(vec![catalog(vec![option("effort", OptionApply::IdleOnly)])])
            .await;
        h.tx.send(prompt("work")).await.unwrap();
        eventually("the turn runs", || prompts(&driver).len() == 1).await;
        let turn = prompts(&driver).remove(0).turn;
        let failure = Failure::new(FailureClass::UsageLimit, "limit reached");
        driver
            .play(vec![FakeStep::TurnEnded(TurnEnd {
                turn: turn.clone(),
                stop_reason: StopReason::Error,
                failure: Some(failure),
            })])
            .await;
        eventually("the turn is held", || h.shell.turns.is_deferred(&turn)).await;

        let (reply, effort) = oneshot::channel();
        h.tx.send(set("effort", "high", reply)).await.unwrap();
        assert_eq!(
            effort.await.unwrap(),
            Ok(SetterOutcome::Confirmed {
                current: "high".to_string()
            })
        );
        assert_eq!(options_sent(&driver).len(), 1);
        assert!(h.shell.turns.is_deferred(&turn), "it is still open");
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

/// A sender that records how its prompt was confirmed; with a gate, the
/// first telling waits for it.
#[derive(Default)]
struct RecordingReceipt {
    received: Mutex<Vec<ReceiptVia>>,
    gate: Mutex<Option<oneshot::Receiver<()>>>,
}

#[async_trait::async_trait]
impl PromptReceiptSink for RecordingReceipt {
    async fn attempted(&self, _op_id: &str) -> Result<(), String> {
        Ok(())
    }

    async fn received(&self, _op_id: &str, via: ReceiptVia) {
        let gate = lock(&self.gate).take();
        if let Some(gate) = gate {
            let _ = gate.await;
        }
        lock(&self.received).push(via);
    }
}

#[tokio::test]
async fn a_stopped_prompt_answering_turns_later_still_settles_its_receipt() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        // The first prompt's call doesn't return until its request goes.
        driver.script(
            FakeCall::Prompt,
            vec![FakeStep::OpenRequest(approval("req-hold", None))],
        );
        let sink = Arc::new(RecordingReceipt::default());
        let receipt = PromptReceipt {
            op_id: "op-1".to_string(),
            sink: Arc::clone(&sink) as Arc<dyn PromptReceiptSink>,
        };
        h.tx.send(ConnectionCommand::Prompt {
            blocks: vec![block("first")],
            user_message: None,
            internal_suffix: Vec::new(),
            reply_token: None,
            receipt: Some(receipt),
            extension_frames: Vec::new(),
            origin: None,
        })
        .await
        .unwrap();
        request_open(&h.shell, "req-hold").await;
        let first = prompts(&driver).remove(0).turn;
        h.tx.send(ConnectionCommand::Cancel).await.unwrap();
        eventually("the cancel reaches the driver", || {
            driver.commands().contains(&FakeCommand::Cancel)
        })
        .await;
        driver.play(vec![ended(&first, StopReason::Cancelled)]).await;
        eventually("the first turn settles", || h.shell.turn_status().completed == 1).await;

        // A whole turn runs and settles meanwhile.
        h.tx.send(prompt("second")).await.unwrap();
        eventually("the second prompt goes out", || prompts(&driver).len() == 2).await;
        let second = prompts(&driver).remove(1).turn;
        driver.play(vec![ended(&second, StopReason::EndTurn)]).await;
        eventually("the second turn settles", || h.shell.turn_status().completed == 2).await;
        assert!(lock(&sink.received).is_empty(), "not answered yet");

        // Only now does the first call return, accepted.
        driver
            .play(vec![FakeStep::Withdraw(
                RequestId::new("req-hold"),
                CancelCause::AgentWithdrew,
            )])
            .await;
        eventually("its receipt settles", || !lock(&sink.received).is_empty()).await;
        assert_eq!(*lock(&sink.received), vec![ReceiptVia::PromptResponse]);
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

/// A prompt carrying `sink`'s receipt under `op_id`.
fn prompt_with_receipt(text: &str, op_id: &str, sink: &Arc<RecordingReceipt>) -> ConnectionCommand {
    let receipt = PromptReceipt {
        op_id: op_id.to_string(),
        sink: Arc::clone(sink) as Arc<dyn PromptReceiptSink>,
    };
    ConnectionCommand::Prompt {
        blocks: vec![block(text)],
        user_message: None,
        internal_suffix: Vec::new(),
        reply_token: None,
        receipt: Some(receipt),
        extension_frames: Vec::new(),
        origin: None,
    }
}

#[tokio::test]
async fn a_confirmation_and_a_reconnect_ready_together_tell_the_sink_once() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        // Written, delivery not confirmed yet.
        driver.push_outcome(DispatchOutcome::Admitted);
        let sink = Arc::new(RecordingReceipt::default());
        h.tx.send(prompt_with_receipt("hello", "op-1", &sink))
            .await
            .unwrap();
        eventually("the prompt is written", || prompts(&driver).len() == 1).await;
        let turn = prompts(&driver).remove(0).turn;
        eventually("its answer is recorded", || {
            h.shell
                .turn_status()
                .open
                .and_then(|open| open.dispatch)
                .is_some_and(|dispatch| dispatch.outcome == Some(DispatchOutcome::Admitted))
        })
        .await;

        // The confirmation and the reconnect reach the loop together.
        let update = DispatchUpdate {
            op_id: "op-1".to_string(),
            turn,
            outcome: DispatchOutcome::Accepted,
        };
        driver.play(vec![FakeStep::DispatchUpdate(update)]).await;
        h.shell
            .reconnect(Reconnect::default())
            .await
            .expect("reconnected");
        eventually("the sink is told", || !lock(&sink.received).is_empty()).await;
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
        sink
    };
    let (result, sink) = tokio::join!(host, test);
    result.expect("a clean end");
    assert_eq!(*lock(&sink.received), vec![ReceiptVia::PromptResponse]);
}

/// Run once, on the next `close` of a driver: what happens while a
/// reconnect is under way, after the old session ended.
type CloseHook = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

/// `inner`'s drivers, each running the close hook first.
struct HookedFactory {
    inner: Arc<FakeFactory>,
    on_close: CloseHook,
}

#[async_trait::async_trait]
impl DriverFactory for HookedFactory {
    fn declared(&self) -> SessionCapabilities {
        self.inner.declared()
    }

    async fn create(
        &self,
        fence: Fence,
        launch: ResolvedLaunch,
        ctx: DriverContext,
    ) -> Result<Arc<dyn AgentDriver>, DriverError> {
        let inner = self.inner.create(fence, launch, ctx).await?;
        Ok(Arc::new(HookedDriver {
            inner,
            on_close: Arc::clone(&self.on_close),
        }))
    }
}

struct HookedDriver {
    inner: Arc<dyn AgentDriver>,
    on_close: CloseHook,
}

#[async_trait::async_trait]
impl AgentDriver for HookedDriver {
    async fn initialize(&self, fence: Fence) -> Result<Initialized, DriverError> {
        self.inner.initialize(fence).await
    }

    async fn new_session(
        &self,
        fence: Fence,
        open: OpenSession,
    ) -> Result<SessionOpened, DriverError> {
        self.inner.new_session(fence, open).await
    }

    async fn load_session(
        &self,
        fence: Fence,
        resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError> {
        self.inner.load_session(fence, resume).await
    }

    async fn resume_session(
        &self,
        fence: Fence,
        resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError> {
        self.inner.resume_session(fence, resume).await
    }

    async fn prompt(&self, fence: Fence, dispatch: Dispatch) -> DispatchOutcome {
        self.inner.prompt(fence, dispatch).await
    }

    async fn cancel(&self, fence: Fence) -> Result<(), DriverError> {
        self.inner.cancel(fence).await
    }

    async fn set_option(
        &self,
        fence: Fence,
        id: &str,
        value: OptionValue,
    ) -> Result<DriverSetterOutcome, DriverError> {
        self.inner.set_option(fence, id, value).await
    }

    async fn respond(
        &self,
        fence: Fence,
        request_id: &RequestId,
        answer: RequestAnswer,
    ) -> Result<(), DriverError> {
        self.inner.respond(fence, request_id, answer).await
    }

    async fn close(&self, fence: Fence) -> Result<(), DriverError> {
        let hook = lock(&self.on_close).take();
        if let Some(hook) = hook {
            hook();
        }
        self.inner.close(fence).await
    }

    async fn exited(&self, fence: Fence) -> Failure {
        self.inner.exited(fence).await
    }

    fn steering(&self) -> Option<&dyn Steering> {
        self.inner.steering()
    }

    fn forking(&self) -> Option<&dyn Forking> {
        self.inner.forking()
    }

    fn rewinding(&self) -> Option<&dyn Rewinding> {
        self.inner.rewinding()
    }

    fn compacting(&self) -> Option<&dyn Compacting> {
        self.inner.compacting()
    }

    fn task_control(&self) -> Option<&dyn TaskControl> {
        self.inner.task_control()
    }

    fn goals(&self) -> Option<&dyn Goals> {
        self.inner.goals()
    }

    fn option_probe(&self) -> Option<&dyn OptionProbe> {
        self.inner.option_probe()
    }
}

/// `h`'s launch, its drivers running `on_close` first.
fn hooked_launch(h: &Harness, on_close: &CloseHook) -> HostLaunch {
    let factory = Arc::new(HookedFactory {
        inner: Arc::clone(&h.factory),
        on_close: Arc::clone(on_close),
    });
    let mut launch = HostLaunch::new(
        factory,
        launch(),
        "/nonexistent/codeg-host-test",
        Arc::clone(&h.state),
        h.emitter.clone(),
    );
    launch.trust_store = None;
    launch
}

#[tokio::test]
async fn a_confirmation_queued_as_a_reconnect_ends_the_session_still_tells_the_sink() {
    let (h, _wire) = harness(every_capability());
    let on_close = CloseHook::default();
    let host = h.shell.host(hooked_launch(&h, &on_close));
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        // Written, delivery not confirmed yet.
        driver.push_outcome(DispatchOutcome::Admitted);
        let sink = Arc::new(RecordingReceipt::default());
        h.tx.send(prompt_with_receipt("hello", "op-1", &sink))
            .await
            .unwrap();
        eventually("the prompt is written", || prompts(&driver).len() == 1).await;
        eventually("its answer is recorded", || {
            h.shell
                .turn_status()
                .open
                .and_then(|open| open.dispatch)
                .is_some_and(|dispatch| dispatch.outcome == Some(DispatchOutcome::Admitted))
        })
        .await;

        // The loop is already in the reconnect, past the old session's end,
        // when the confirmation is queued (as a driver thread recording
        // `Accepted` after the loop last looked would leave it).
        let signals = lock(&h.shell.observer.listener)
            .clone()
            .expect("the loop listens");
        *lock(&on_close) = Some(Box::new(move || {
            let _ = signals.send(Signal::Delivery {
                op_id: "op-1".to_string(),
                outcome: DispatchOutcome::Accepted,
            });
        }));
        h.shell
            .reconnect(Reconnect::default())
            .await
            .expect("reconnected");
        assert!(lock(&on_close).is_none(), "queued during the reconnect");
        eventually("the sink is told", || !lock(&sink.received).is_empty()).await;
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
        sink
    };
    let (result, sink) = tokio::join!(host, test);
    result.expect("a clean end");
    assert_eq!(*lock(&sink.received), vec![ReceiptVia::PromptResponse]);
}

#[tokio::test]
async fn a_slow_sink_told_across_a_reconnect_is_told_once_to_the_end() {
    let (h, _wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        let (open_gate, gate) = oneshot::channel();
        let sink = Arc::new(RecordingReceipt::default());
        *lock(&sink.gate) = Some(gate);
        h.tx.send(prompt_with_receipt("hello", "op-1", &sink))
            .await
            .unwrap();
        // Accepted, and its sink is being told when the reconnect comes.
        eventually("the sink is being told", || lock(&sink.gate).is_none()).await;
        assert_eq!(prompts(&driver).len(), 1);
        h.shell
            .reconnect(Reconnect::default())
            .await
            .expect("reconnected");
        assert!(lock(&sink.received).is_empty(), "still being told");

        open_gate.send(()).unwrap();
        eventually("the telling ends", || !lock(&sink.received).is_empty()).await;
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
        sink
    };
    let (result, sink) = tokio::join!(host, test);
    result.expect("a clean end");
    assert_eq!(
        *lock(&sink.received),
        vec![ReceiptVia::PromptResponse],
        "once, and never again"
    );
}

// ── The agent's process goes by itself ──────────────────────────────────

fn crash() -> Failure {
    Failure::new(FailureClass::Transport, "the agent exited with code 3")
}

/// The end of `result`, a connection whose process went by itself: its
/// error, in the driver's words, and the recorded cause.
fn assert_exited(h: &Harness, result: &Result<(), HostError>) {
    let error = result.as_ref().expect_err("the connection ends on its own");
    assert!(matches!(error, HostError::Exited(_)), "{error:?}");
    assert_eq!(error.code(), Some("process_exited"));
    assert_eq!(error.to_string(), crash().message);
    assert_eq!(h.shell.close_cause(), Some(CloseCause::Exited));
}

/// The turn ends on the wire: stop reason and failure.
fn turn_outcomes(events: &[AgentEvent]) -> Vec<(StopReason, Option<Failure>)> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::TurnCompleted {
                stop_reason,
                failure,
                ..
            } => Some((*stop_reason, failure.clone())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn an_exit_while_idle_withdraws_the_open_card_and_ends_the_connection() {
    let (h, mut wire) = harness(every_capability());
    let mut lifecycle = h.state.read().await.in_process_stream().subscribe();
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        h.tx.send(prompt("work")).await.unwrap();
        eventually("the prompt goes out", || prompts(&driver).len() == 1).await;
        let turn = prompts(&driver).remove(0).turn;
        // A card of the turn that outlives it.
        let mut card = approval("req-1", Some(turn.turn_id.clone()));
        card.outlives_turn = true;
        tokio::spawn({
            let driver = Arc::clone(&driver);
            async move { driver.play(vec![FakeStep::OpenRequest(card)]).await }
        });
        let published = request_open(&h.shell, "req-1").await;
        driver.play(vec![ended(&turn, StopReason::EndTurn)]).await;
        eventually("the turn settles", || h.shell.turn_status().completed == 1).await;
        let still_open = h.shell.transcript_snapshot().open_requests;
        assert_eq!(still_open.len(), 1, "the card outlives its turn");

        driver.exit(crash());
        (driver, published)
    };
    let (result, (driver, published)) = tokio::join!(host, test);
    assert_exited(&h, &result);
    assert_eq!(driver.commands().last(), Some(&FakeCommand::Close));
    assert_eq!(h.factory.created(), 1, "nothing restarts it");

    let events = wire.events();
    let withdrawn: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::RequestWithdrawn { request_id, cause } => {
                Some((request_id.clone(), *cause))
            }
            _ => None,
        })
        .collect();
    assert_eq!(withdrawn, vec![(published, CancelCause::SessionEnded)]);
    assert!(h.shell.transcript_snapshot().open_requests.is_empty());
    assert_eq!(turn_outcomes(&events), vec![(StopReason::EndTurn, None)]);

    // The clients are told, and no longer read it as connected.
    let end = ConnectionEnd {
        agent_type: AgentType::Codex,
        state: Arc::clone(&h.state),
        emitter: EventEmitter::Noop,
        selection: None,
        delegation: None,
        launch_credentials: Default::default(),
    };
    h.shell.finish(end, result).await;
    assert_eq!(h.state.read().await.status, ConnectionStatus::Disconnected);
    let mut errors = Vec::new();
    while let Ok(envelope) = lifecycle.try_recv() {
        if let AcpEvent::Error { message, code, .. } = &envelope.payload {
            errors.push((message.clone(), code.clone()));
        }
    }
    assert_eq!(
        errors,
        vec![(crash().message, Some("process_exited".to_string()))]
    );
}

#[tokio::test]
async fn an_exit_in_a_turn_gives_it_one_terminal_outcome() {
    // Whether the driver ended its turn on the way out, or said nothing.
    for reported in [true, false] {
        let (h, mut wire) = harness(every_capability());
        let host = h.shell.host(h.launch());
        let test = async {
            let driver = h.factory.driver(0).await;
            // The prompt's own call is still out when the process goes.
            driver.script(
                FakeCall::Prompt,
                vec![FakeStep::OpenRequest(approval("req-1", None))],
            );
            h.tx.send(prompt("work")).await.unwrap();
            request_open(&h.shell, "req-1").await;
            let turn = prompts(&driver).remove(0).turn;
            let mut steps = Vec::new();
            if reported {
                steps.push(FakeStep::TurnEnded(TurnEnd {
                    turn,
                    stop_reason: StopReason::Error,
                    failure: Some(crash()),
                }));
            }
            steps.push(FakeStep::Exit(crash()));
            driver.play(steps).await;
        };
        let (result, ()) = tokio::join!(host, test);
        assert_exited(&h, &result);
        assert_eq!(
            turn_outcomes(&wire.events()),
            vec![(StopReason::Error, Some(crash()))],
            "reported by the driver: {reported}"
        );
        assert!(h.shell.turn_status().open.is_none());
    }
}

#[tokio::test]
async fn a_turn_settled_just_before_the_exit_is_reported_settled() {
    let (h, mut wire) = harness(every_capability());
    let host = h.shell.host(h.launch());
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        driver.push_outcome(DispatchOutcome::Admitted);
        let sink = Arc::new(RecordingReceipt::default());
        h.tx.send(prompt_with_receipt("hello", "op-1", &sink))
            .await
            .unwrap();
        eventually("its answer is recorded", || {
            h.shell
                .turn_status()
                .open
                .and_then(|open| open.dispatch)
                .is_some_and(|dispatch| dispatch.outcome == Some(DispatchOutcome::Admitted))
        })
        .await;
        let turn = prompts(&driver).remove(0).turn;
        // All of it before the loop looks again.
        let confirmed = DispatchUpdate {
            op_id: "op-1".to_string(),
            turn: turn.clone(),
            outcome: DispatchOutcome::Accepted,
        };
        driver
            .play(vec![
                FakeStep::DispatchUpdate(confirmed),
                ended(&turn, StopReason::EndTurn),
                FakeStep::Exit(crash()),
            ])
            .await;
        sink
    };
    let (result, sink) = tokio::join!(host, test);
    assert_exited(&h, &result);
    assert_eq!(
        turn_outcomes(&wire.events()),
        vec![(StopReason::EndTurn, None)],
        "the exit fails no turn that was over"
    );
    eventually("the sink is told", || !lock(&sink.received).is_empty()).await;
    assert_eq!(*lock(&sink.received), vec![ReceiptVia::PromptResponse]);
}

#[tokio::test]
async fn an_exit_during_a_close_is_no_error() {
    // The process goes while the driver closes, or with the disconnect sent
    // and not read yet.
    for closing in [true, false] {
        let (h, _wire) = harness(every_capability());
        let on_close = CloseHook::default();
        let host = h.shell.host(hooked_launch(&h, &on_close));
        let test = async {
            let driver = h.factory.driver(0).await;
            opened(&h.shell).await;
            if closing {
                let going = Arc::clone(&driver);
                *lock(&on_close) = Some(Box::new(move || going.exit(crash())));
            }
            h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
            if !closing {
                driver.exit(crash());
            }
            driver
        };
        let (result, driver) = tokio::join!(host, test);
        assert!(result.is_ok(), "a clean end: {result:?}");
        assert_eq!(h.shell.close_cause(), Some(CloseCause::Disconnect));
        assert_eq!(driver.commands().last(), Some(&FakeCommand::Close));
        let gone = driver.exited(driver.fence()).now_or_never();
        assert_eq!(gone, Some(crash()), "the process did go by itself");
    }
}

#[tokio::test]
async fn an_exit_of_the_old_driver_during_a_reconnect_is_no_error() {
    let (h, _wire) = harness(every_capability());
    let on_close = CloseHook::default();
    let host = h.shell.host(hooked_launch(&h, &on_close));
    let test = async {
        let first = h.factory.driver(0).await;
        opened(&h.shell).await;
        let going = Arc::clone(&first);
        *lock(&on_close) = Some(Box::new(move || going.exit(crash())));
        h.shell
            .reconnect(Reconnect::default())
            .await
            .expect("reconnected");
        assert!(lock(&on_close).is_none(), "it went during the reconnect");
        // The new driver serves; the old one's exit ends nothing.
        let second = h.factory.driver(1).await;
        h.tx.send(prompt("after")).await.unwrap();
        eventually("the new driver gets it", || prompts(&second).len() == 1).await;
        // Its own does.
        second.exit(crash());
    };
    let (result, ()) = tokio::join!(host, test);
    assert_exited(&h, &result);
}

#[tokio::test]
async fn an_exit_while_a_trust_card_waits_fails_the_start() {
    let (h, mut wire) = harness(every_capability());
    let trust = FakeTrust::asking(vec![trust_card("trust-1")]);
    let mut launch = h.launch();
    launch.trust_store = Some(trust.clone() as Arc<dyn TrustStore>);

    let host = h.shell.host(launch);
    let test = async {
        let driver = h.factory.driver(0).await;
        let card = request_open(&h.shell, "trust-1").await;
        driver.exit(crash());
        (driver, card)
    };
    let (result, (driver, card)) = tokio::join!(host, test);
    assert_exited(&h, &result);
    assert_eq!(
        driver.commands(),
        vec![FakeCommand::Initialize, FakeCommand::Close],
        "no session was opened"
    );
    assert!(trust.recorded().is_empty());
    assert!(wire.events().iter().any(|event| matches!(
        event,
        AgentEvent::RequestWithdrawn { request_id, cause: CancelCause::SessionEnded }
            if *request_id == card
    )));
}

// ── The conversation's history (`super::super::history`) ────────────────

/// Turn `turn` as a history has it: its prompt `<turn>:user` and its answer
/// `<turn>:reply`.
fn past_turn(turn: &str) -> Vec<AgentEvent> {
    let turn_id = TurnId::new(turn);
    let reply = ItemBody::AssistantText {
        text: format!("answer of {turn}"),
    };
    vec![
        AgentEvent::TurnStarted {
            turn_id: turn_id.clone(),
            attempt: 1,
            origin: TurnOrigin::Prompt,
        },
        user_message(&format!("{turn}:user"), Some(&turn_id), &format!("ask {turn}")),
        item(&format!("{turn}:reply"), Some(&turn_id), reply),
        AgentEvent::TurnCompleted {
            turn_id,
            attempt: 1,
            origin: TurnOrigin::Prompt,
            stop_reason: StopReason::EndTurn,
            failure: None,
        },
    ]
}

fn past_turns(turns: &[&str]) -> Vec<AgentEvent> {
    turns.iter().flat_map(|turn| past_turn(turn)).collect()
}

fn resuming(h: &Harness, session_id: &str, history: &Arc<FakeHistory>) -> HostLaunch {
    let mut launch = h.launch();
    launch.session = SessionTarget::Resume {
        session_id: session_id.to_string(),
        store: None,
    };
    launch.history = Some(Arc::clone(history) as Arc<dyn HistorySource>);
    launch
}

fn item_ids(shell: &ConnectionShell) -> Vec<String> {
    let snapshot = shell.transcript_snapshot();
    snapshot.items.iter().map(|item| item.id.to_string()).collect()
}

/// The `seq`s sent that don't follow the one before: where a client that got
/// everything finds a gap.
fn gaps(wire: &mut Wire) -> Vec<u64> {
    let mut expected = 1;
    let mut gaps = Vec::new();
    for envelope in wire.envelopes() {
        if envelope.seq != expected {
            gaps.push(envelope.seq);
        }
        expected = envelope.seq + 1;
    }
    gaps
}

#[tokio::test]
async fn an_opened_session_starts_with_the_whole_history_and_replays_nothing() {
    let (h, mut wire) = harness(every_capability());
    h.state.write().await.conversation_id = Some(7);
    let names: Vec<String> = (0..125).map(|n| format!("t{n}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let past = past_turns(&names);
    let history = FakeHistory::new();
    history.hold(Some("native-1"), past.clone());
    let mut launch = resuming(&h, "native-1", &history);
    // The host has the history: a load resumes too.
    launch.session = SessionTarget::Load {
        session_id: "native-1".to_string(),
        store: Some(PathBuf::from("fixture-store-1")),
    };

    let host = h.shell.host(launch);
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        let live = h.shell.transcript_snapshot();
        let saved = transcript_of(&past);
        let view = saved.snapshot();
        assert_eq!(live.turns, view.turns);
        assert_eq!(live.items, view.items);
        assert_eq!(live.older, view.older);
        let cursor = live.older.expect("five older turns");
        let page = h.shell.transcript_page(&cursor, 120).expect("a fresh cursor");
        let view_page = saved.older_page(&cursor, 120).expect("a fresh cursor");
        assert_eq!(page.turns, view_page.turns);
        assert_eq!(page.items, view_page.items);
        assert_eq!(page.turns.len(), 5);
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
        driver
    };
    let (result, driver) = tokio::join!(host, test);
    result.expect("a clean end");

    assert_eq!(history.asked(), vec![(Some(7), Some("native-1".to_string()))]);
    assert_eq!(
        resumed(&driver),
        Some((
            "native-1".to_string(),
            Some(PathBuf::from("fixture-store-1"))
        ))
    );
    assert!(!driver
        .commands()
        .iter()
        .any(|command| matches!(command, FakeCommand::LoadSession(_))));
    // Nothing of it was sent; the session's report comes after the gap.
    let sent = wire.envelopes();
    assert!(!sent.iter().any(|sent| matches!(sent.event, AgentEvent::ItemUpsert { .. })));
    let opened_at = sent
        .iter()
        .find(|sent| {
            matches!(&sent.event, AgentEvent::SessionPatch { patch } if patch.session_id.is_some())
        })
        .expect("the session reported");
    assert_eq!(gaps(&mut wire), vec![opened_at.seq]);
}

/// The client gets the connection, and the conversation with it, while the
/// card waits: its connect waited for the session to open.
#[tokio::test]
async fn a_trust_card_shows_over_the_history_and_ends_the_connects_wait() {
    let (h, _wire) = harness(every_capability());
    let history = FakeHistory::new();
    history.hold(Some("native-1"), past_turns(&["t0"]));
    let trust = FakeTrust::asking(vec![trust_card("trust-1")]);
    let mut launch = resuming(&h, "native-1", &history);
    launch.trust_store = Some(trust as Arc<dyn TrustStore>);
    let connecting = h.state.write().await.install_session_started_signal();

    let host = h.shell.host(launch);
    let test = async {
        let driver = h.factory.driver(0).await;
        let card = request_open(&h.shell, "trust-1").await;
        tokio::time::timeout(Duration::from_secs(10), connecting)
            .await
            .expect("the connect doesn't wait for the answer")
            .expect("told, not dropped");
        assert_eq!(item_ids(&h.shell), vec!["t0:user", "t0:reply"]);
        assert!(resumed(&driver).is_none(), "nothing opened yet");

        let trusted = RequestAnswer::Option {
            option_id: "trust".to_string(),
            feedback: None,
        };
        let answered = h.shell.respond(&card, trusted, AnswerOrigin::User).await;
        answered.expect("a hosted connection answers");
        opened(&h.shell).await;
        assert_eq!(item_ids(&h.shell), vec!["t0:user", "t0:reply"]);
        assert_eq!(history.asked().len(), 1);
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn a_new_session_starts_with_what_the_conversation_had_before_it() {
    let (h, _wire) = harness(every_capability());
    h.state.write().await.opened_conversation_id = Some(7);
    let history = FakeHistory::new();
    history.hold(None, past_turns(&["before"]));
    let mut launch = resuming(&h, "unused", &history);
    launch.session = SessionTarget::New;

    let host = h.shell.host(launch);
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        assert_eq!(item_ids(&h.shell), vec!["before:user", "before:reply"]);
        assert_eq!(history.asked(), vec![(Some(7), None)]);
        assert!(matches!(driver.commands()[1], FakeCommand::NewSession(_)));
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

/// The clients of a conversation follow it to the connection it goes on at, and
/// ask for the transcript at once.
#[tokio::test]
async fn who_asks_for_the_transcript_gets_the_history_while_the_agent_starts() {
    let (h, _wire) = harness(every_capability());
    let history = FakeHistory::new();
    history.hold(None, past_turns(&["before"]));
    history.close_gate();
    let mut launch = resuming(&h, "unused", &history);
    launch.session = SessionTarget::New;
    launch.history_arrival = Some(h.shell.await_history());
    let asks = vec![FakeStep::OpenRequest(trust_card("trust-1"))];
    h.factory
        .prepare_next(move |driver| driver.script(FakeCall::Initialize, asks));

    let host = h.shell.host(launch);
    let test = async {
        eventually("the history is being read", || history.asked().len() == 1).await;
        let asked = h.shell.has_history();
        tokio::pin!(asked);
        assert!(asked.as_mut().now_or_never().is_none(), "it isn't in yet");
        history.open_gate();
        assert!(asked.await);
        assert_eq!(item_ids(&h.shell), vec!["before:user", "before:reply"]);
        // All of that while the agent still starts.
        let driver = h.factory.driver(0).await;
        eventually("it starts", || !driver.commands().is_empty()).await;
        assert_eq!(driver.commands(), vec![FakeCommand::Initialize]);
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
    assert!(h.shell.has_history().await);
}

#[tokio::test]
async fn who_waits_for_the_history_hears_when_the_connection_ends_without_it() {
    let (h, _wire) = harness(every_capability());
    let history = FakeHistory::new();
    history.close_gate();
    let mut launch = resuming(&h, "native-1", &history);
    launch.history_arrival = Some(h.shell.await_history());

    let host = h.shell.host(launch);
    let test = async {
        eventually("the history is being read", || history.asked().len() == 1).await;
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
    assert!(!h.shell.has_history().await);
    assert_eq!(h.factory.created(), 0, "no agent was started for it");
}

#[tokio::test]
async fn a_history_that_cannot_be_read_opens_the_session_with_an_empty_transcript() {
    let (h, _wire) = harness(every_capability());
    let history = FakeHistory::new();
    let host = h.shell.host(resuming(&h, "native-1", &history));
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        assert_eq!(history.asked().len(), 1);
        assert!(item_ids(&h.shell).is_empty());
        assert!(resumed(&driver).is_some());
        h.tx.send(prompt("still works")).await.unwrap();
        eventually("the prompt goes out", || prompts(&driver).len() == 1).await;
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("no failure to the user");
}

#[tokio::test]
async fn prompts_edits_and_forks_work_on_top_of_a_seeded_history() {
    let (h, _wire) = harness(every_capability());
    let history = FakeHistory::new();
    history.hold(Some("native-1"), past_turns(&["t0", "t1"]));
    let host = h.shell.host(resuming(&h, "native-1", &history));
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;

        // A new turn comes after the seeded ones, under an id of its own.
        h.tx.send(prompt("go on")).await.unwrap();
        eventually("the prompt goes out", || prompts(&driver).len() == 1).await;
        let turn = prompts(&driver).remove(0).turn;
        driver
            .play(vec![
                FakeStep::Emit(user_message("live-user", Some(&turn.turn_id), "go on")),
                ended(&turn, StopReason::EndTurn),
            ])
            .await;
        eventually("the turn settles", || h.shell.turn_status().completed == 1).await;
        let turns: Vec<TurnId> = h
            .shell
            .transcript_snapshot()
            .turns
            .into_iter()
            .map(|turn| turn.turn_id)
            .collect();
        let expected = vec![TurnId::new("t0"), TurnId::new("t1"), turn.turn_id.clone()];
        assert_eq!(turns, expected);
        assert_eq!(
            item_ids(&h.shell),
            vec!["t0:user", "t0:reply", "t1:user", "t1:reply", "live-user"]
        );

        // Seeded items and turns are found like live ones.
        assert_eq!(
            h.shell.first_item_of(&TurnId::new("t1")),
            Some(ItemId::new("t1:user"))
        );
        let cursor = h
            .shell
            .rewind_cursor(&ItemId::new("t1:user"), "ask t1")
            .expect("a seeded message");
        let (rewind, rewound) = rewind_to(&cursor);
        h.tx.send(rewind).await.unwrap();
        assert!(rewound.await.unwrap().expect("answered").rewound);
        let (fork, forked) = fork_from(Some(&TurnId::new("t0")));
        h.tx.send(fork).await.unwrap();
        forked.await.unwrap().expect("forked");
        assert_eq!(forks(&driver), vec![Some(ItemId::new("t0:user"))]);
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn a_fork_shows_its_own_history_past_a_gap() {
    let (h, mut wire) = harness(every_capability());
    let history = FakeHistory::new();
    history.hold(Some("native-1"), past_turns(&["t0", "t1"]));
    history.hold(Some("fake-session-fork"), past_turns(&["f0"]));
    let host = h.shell.host(resuming(&h, "native-1", &history));
    let test = async {
        h.factory.driver(0).await;
        opened(&h.shell).await;
        // The first prompt linked the chat meanwhile.
        h.state.write().await.conversation_id = Some(9);
        let before = h.shell.transcript_snapshot().seq;
        assert_eq!(gaps(&mut wire).len(), 1, "the open's");
        let (fork, forked) = fork_from(None);
        h.tx.send(fork).await.unwrap();
        forked.await.unwrap().expect("forked");

        assert_eq!(item_ids(&h.shell), vec!["f0:user", "f0:reply"]);
        let snapshot = h.shell.transcript_snapshot();
        assert_eq!(snapshot.session.session_id.as_deref(), Some("fake-session-fork"));
        assert!(snapshot.session.options.is_some(), "the session's state stays");
        let gaps = gaps(&mut wire);
        assert_eq!(gaps.len(), 2);
        assert_eq!(gaps[1], before + 2, "one seq nobody got");
        assert_eq!(
            history.asked()[1],
            (Some(9), Some("fake-session-fork".to_string()))
        );
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

fn says(id: &str, turn: Option<&str>, text: &str) -> FakeStep {
    let turn = turn.map(TurnId::new);
    let body = ItemBody::AssistantText {
        text: text.to_string(),
    };
    FakeStep::Emit(item(id, turn.as_ref(), body))
}

#[tokio::test]
async fn a_fork_keeps_what_it_said_while_its_history_was_read_and_nothing_of_the_parents() {
    let (h, _wire) = harness(every_capability());
    let history = FakeHistory::new();
    history.hold(Some("native-1"), past_turns(&["t0"]));
    history.hold(Some("fake-session-fork"), past_turns(&["f0"]));
    let host = h.shell.host(resuming(&h, "native-1", &history));
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        // The parent's last word comes while it is being forked.
        let last_words = vec![
            says("t0:reply", Some("t0"), "changed at the last moment"),
            says("parent-late", None, "new at the last moment"),
        ];
        driver.script(FakeCall::Fork, last_words);
        history.close_gate();
        let (fork, forked) = fork_from(None);
        h.tx.send(fork).await.unwrap();
        eventually("the history is being read", || history.asked().len() == 2).await;
        let parents = vec!["t0:user", "t0:reply", "parent-late"];
        assert_eq!(item_ids(&h.shell), parents, "still the parent's");
        driver
            .play(vec![
                says("f0:reply", Some("f0"), "newer than the file"),
                says("fork-late", None, "not in the file"),
            ])
            .await;
        history.open_gate();
        forked.await.unwrap().expect("forked");

        assert_eq!(item_ids(&h.shell), vec!["f0:user", "f0:reply", "fork-late"]);
        let reply = h.shell.transcript_item(&ItemId::new("f0:reply")).unwrap();
        assert_eq!(
            reply.body,
            ItemBody::AssistantText {
                text: "newer than the file".to_string()
            }
        );
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn a_reload_keeps_an_ended_turns_items_that_change_while_it_reads() {
    let (h, _wire) = harness(every_capability());
    let history = FakeHistory::new();
    history.hold(Some("native-1"), past_turns(&["t0", "t1"]));
    let host = h.shell.host(resuming(&h, "native-1", &history));
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        driver.play(vec![says("before", None, "live only")]).await;
        history.close_gate();
        let meanwhile = async {
            eventually("the history is being read", || history.asked().len() == 2).await;
            driver
                .play(vec![
                    says("t0:reply", Some("t0"), "the background task is done"),
                    says("report", None, "its report"),
                ])
                .await;
            history.open_gate();
        };
        let (reloaded, ()) = tokio::join!(h.shell.reload_history(), meanwhile);
        reloaded.expect("no turn ran");
        assert_eq!(
            item_ids(&h.shell),
            vec!["t0:user", "t0:reply", "t1:user", "t1:reply", "report"]
        );
        let reply = h.shell.transcript_item(&ItemId::new("t0:reply")).unwrap();
        assert_eq!(reply.turn_id, Some(TurnId::new("t0")));
        assert_eq!(
            reply.body,
            ItemBody::AssistantText {
                text: "the background task is done".to_string()
            }
        );
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn a_reconnect_keeps_the_transcript_live_items_included() {
    let (h, _wire) = harness(every_capability());
    let history = FakeHistory::new();
    history.hold(Some("native-1"), past_turns(&["t0"]));
    let host = h.shell.host(resuming(&h, "native-1", &history));
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        driver.play(vec![FakeStep::Emit(upsert("live-only"))]).await;
        h.shell
            .reconnect(Reconnect::default())
            .await
            .expect("reconnected");
        assert_eq!(item_ids(&h.shell), vec!["t0:user", "t0:reply", "live-only"]);
        assert_eq!(history.asked().len(), 1, "read once");
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn an_outside_change_reloads_the_history_between_turns_only() {
    let (h, mut wire) = harness(every_capability());
    let dir = tempfile::tempdir().expect("a temp dir");
    let file = dir.path().join("session.jsonl");
    std::fs::write(&file, "one").expect("write");
    let history = FakeHistory::new();
    history.hold(Some("native-1"), past_turns(&["t0"]));
    let host = h.shell.host(resuming(&h, "native-1", &history));
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        h.shell.note_native_file(&file);
        std::fs::write(&file, "one and two").expect("write");
        history.hold(Some("native-1"), past_turns(&["t0", "outside"]));
        let before = h.shell.transcript_snapshot().seq;
        h.shell.reload_history().await.expect("reloaded");
        assert_eq!(
            item_ids(&h.shell),
            vec!["t0:user", "t0:reply", "outside:user", "outside:reply"]
        );
        assert_eq!(h.shell.check_native_file(), Some(NativeFileCheck::Unchanged));
        // An event follows at once, so attached clients see the gap now.
        assert_eq!(gaps(&mut wire).last(), Some(&(before + 2)));

        // Unreadable: the transcript stays, and the file still counts as
        // changed.
        std::fs::write(&file, "one, two and three").expect("write");
        let other = AgentEvent::SessionPatch {
            patch: Box::new(SessionPatch {
                session_id: Some("native-unreadable".to_string()),
                ..SessionPatch::default()
            }),
        };
        driver.play(vec![FakeStep::Emit(other)]).await;
        let error = h.shell.reload_history().await.expect_err("unreadable");
        assert!(matches!(error, ReloadHistoryError::Unreadable(_)), "{error:?}");
        assert_eq!(item_ids(&h.shell).len(), 4);
        assert_eq!(h.shell.check_native_file(), Some(NativeFileCheck::Changed));

        h.tx.send(prompt("busy")).await.unwrap();
        eventually("the prompt goes out", || prompts(&driver).len() == 1).await;
        let asked = history.asked().len();
        let error = h.shell.reload_history().await.expect_err("a turn runs");
        assert!(matches!(error, ReloadHistoryError::TurnInProgress), "{error:?}");
        assert_eq!(history.asked().len(), asked, "nothing was read");
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
    let error = h.shell.reload_history().await.expect_err("ended");
    assert!(matches!(error, ReloadHistoryError::Ended), "{error:?}");
}

#[tokio::test]
async fn a_reload_overtaken_by_a_turn_of_the_agents_leaves_the_transcript() {
    let (h, _wire) = harness(every_capability());
    let history = FakeHistory::new();
    history.hold(Some("native-1"), past_turns(&["t0"]));
    let host = h.shell.host(resuming(&h, "native-1", &history));
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        history.close_gate();
        let overtaken = async {
            eventually("the history is being read", || history.asked().len() == 2).await;
            driver.play(vec![FakeStep::AgentTurnStarted]).await;
            let turn = h.shell.turn_status().open.expect("the agent's turn").turn;
            driver
                .play(vec![
                    FakeStep::Emit(item(
                        "woken",
                        Some(&turn.turn_id),
                        ItemBody::AssistantText {
                            text: "done".to_string(),
                        },
                    )),
                    ended(&turn, StopReason::EndTurn),
                ])
                .await;
            history.open_gate();
        };
        let (reloaded, ()) = tokio::join!(h.shell.reload_history(), overtaken);
        let error = reloaded.expect_err("the read may miss the turn");
        assert!(matches!(error, ReloadHistoryError::TurnInProgress), "{error:?}");
        assert_eq!(item_ids(&h.shell), vec!["t0:user", "t0:reply", "woken"]);
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}

#[tokio::test]
async fn a_connection_with_no_history_source_loads_as_before_and_reloads_nothing() {
    let (h, _wire) = harness(every_capability());
    let error = h.shell.reload_history().await.expect_err("not hosted yet");
    assert!(matches!(error, ReloadHistoryError::NotHosted), "{error:?}");
    let mut launch = h.launch();
    launch.session = SessionTarget::Load {
        session_id: "native-1".to_string(),
        store: None,
    };
    let host = h.shell.host(launch);
    let test = async {
        let driver = h.factory.driver(0).await;
        opened(&h.shell).await;
        assert!(matches!(driver.commands()[1], FakeCommand::LoadSession(_)));
        let error = h.shell.reload_history().await.expect_err("no source");
        assert!(matches!(error, ReloadHistoryError::NoSource), "{error:?}");
        h.tx.send(ConnectionCommand::Disconnect).await.unwrap();
    };
    let (result, ()) = tokio::join!(host, test);
    result.expect("a clean end");
}
