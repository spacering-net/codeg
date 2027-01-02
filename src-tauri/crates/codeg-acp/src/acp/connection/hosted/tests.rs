//! Hosted connections through the manager, on FakeDriver (task W1).

use codeg_history::segments::last_item;
use codeg_protocol::acp::delegation::transport::AskAnswer;
use codeg_protocol::acp::question::QuestionSpec;
use codeg_protocol::agent::{
    AgentInstanceId, ConfigChoice, CredentialBinding, DispatchOutcome, Failure, FailureClass,
    GoalAction, MoveMethod, MoveReason, OptionApply, RequestAnswer, RequestId, StopReason, TurnId,
    UserBlock, ValueSource,
};
use sea_orm::ActiveValue::Set;
use sea_orm::{ActiveModelTrait, EntityTrait};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::acp::current_connection::testing::add_move;
use crate::acp::ext_launch::LaunchPurpose;
use crate::acp::ext_permission::PermissionSettlement;
use crate::acp::manager::{ConnectionManager, SpawnOutcome};
use crate::acp::prompt_admission::PromptSource;
use crate::acp::rewind::{RewindTarget, REASON_UNAVAILABLE};
use crate::acp::turn_end_hold::{wait_until_settled, HoldOutcome, HoldTiming};
use crate::acp::types::EventEnvelope;
use crate::cli_run::{CliRunTag, PermissionPolicy, RootSeed, CLI_OWNER_LABEL};
use crate::db::entities::conversation;
use crate::db::entities::conversation_instance_move::{self, MoveStatus};
use crate::db::service::pending_question_service::QuestionState;
use crate::db::service::{collab_service, conversation_service};
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use crate::db::AppDatabase;
use crate::driver::fake::{FakeCall, FakeCommand, FakeDriver, FakeStep};
use crate::driver::registry::install_trust_stores;
use crate::driver::shell::testing::{
    approval, eventually, every_capability, launch, trust_card, FakeFactory,
};
use crate::driver::{Dispatch, TrustAnswer, TrustStore, TurnEnd, TurnHold, TurnRef};
use crate::drivers::codex::pool::{CodexPool, PoolConfig};
use crate::parsers::{build_agent_parser, AgentEnv};

const SESSION: &str = "3f1c9a52-7f0e-4c0e-9a55-0d2f6f2b8a10";

/// A manager and the fake driver factory its connections are spawned with. A
/// launch's home is a temporary folder: nothing reads the real one.
struct Rig {
    manager: ConnectionManager,
    factory: Arc<FakeFactory>,
    home: tempfile::TempDir,
}

struct Live {
    connection_id: String,
    hosted: Arc<Hosted>,
    state: Arc<RwLock<SessionState>>,
}

impl Live {
    /// The user messages the connection shows.
    fn shown(&self) -> Vec<String> {
        self.hosted.shell().read_transcript(|transcript| {
            transcript
                .items()
                .filter_map(|item| match &item.body {
                    ItemBody::UserMessage { content, .. } => match content.first() {
                        Some(UserBlock::Text { text }) => Some(text.clone()),
                        _ => None,
                    },
                    _ => None,
                })
                .collect()
        })
    }
}

impl Rig {
    fn new() -> Self {
        Self {
            manager: ConnectionManager::new(),
            factory: FakeFactory::new(every_capability()),
            home: tempfile::tempdir().unwrap(),
        }
    }

    fn launch(&self, kind: AgentType) -> ResolvedLaunch {
        let var = match kind {
            AgentType::ClaudeCode => "CLAUDE_CONFIG_DIR",
            AgentType::OpenCode => "XDG_DATA_HOME",
            AgentType::ZCode if cfg!(windows) => "USERPROFILE",
            AgentType::ZCode => "HOME",
            _ => "CODEX_HOME",
        };
        let mut home = self.home.path().to_path_buf();
        let mut resolved = launch();
        resolved.instance = AgentInstanceId::default_for(kind);
        resolved
            .env_set
            .insert(var.to_string(), home.to_string_lossy().into_owned());
        if kind == AgentType::OpenCode {
            home.push("opencode");
        }
        resolved.home.insert(var.to_string(), home);
        resolved
    }

    fn folder(&self) -> String {
        self.home.path().to_string_lossy().into_owned()
    }

    async fn spawn(&self, kind: AgentType, session_id: Option<&str>) -> (Live, bool) {
        self.spawn_for(kind, session_id, None).await
    }

    async fn spawn_for(
        &self,
        kind: AgentType,
        session_id: Option<&str>,
        conversation_id: Option<i32>,
    ) -> (Live, bool) {
        let outcome = self.connect(kind, session_id, conversation_id).await;
        let hosted = of(&outcome.connection_id).expect("a driver hosts it");
        let live = Live {
            state: self
                .manager
                .get_state(&outcome.connection_id)
                .await
                .expect("it is in the map"),
            connection_id: outcome.connection_id,
            hosted,
        };
        eventually("the session is open", || live.hosted.is_open()).await;
        (live, outcome.reused)
    }

    /// The connect alone, whatever the session is at when it returns.
    async fn connect(
        &self,
        kind: AgentType,
        session_id: Option<&str>,
        conversation_id: Option<i32>,
    ) -> SpawnOutcome {
        self.manager
            .spawn_agent_seeded(
                LaunchPurpose::Session,
                AgentInstanceId::default_for(kind),
                Some(self.folder()),
                session_id.map(str::to_string),
                self.launch(kind),
                "main".to_string(),
                EventEmitter::Noop,
                Some("plan".to_string()),
                BTreeMap::from([("model".to_string(), "fast".to_string())]),
                SpawnSeed {
                    driver: Some(self.factory.clone()),
                    conversation_id,
                    ..SpawnSeed::default()
                },
            )
            .await
            .expect("the connection starts")
    }

    async fn codex(&self) -> (Live, Arc<FakeDriver>) {
        let (live, _) = self.spawn(AgentType::Codex, None).await;
        (live, self.factory.driver(0).await)
    }

    async fn prompt(&self, live: &Live, text: &str) -> Result<(), AcpError> {
        self.manager
            .send_prompt(&live.connection_id, blocks(text), PromptSource::user())
            .await
            .map(|_| ())
    }
}

fn blocks(text: &str) -> Vec<PromptInputBlock> {
    vec![PromptInputBlock::Text {
        text: text.to_string(),
    }]
}

fn dispatches(driver: &FakeDriver) -> Vec<Dispatch> {
    driver
        .commands()
        .into_iter()
        .filter_map(|command| match command {
            FakeCommand::Prompt(dispatch) => Some(dispatch),
            _ => None,
        })
        .collect()
}

/// The turn of the `count`th prompt, once the driver has it.
async fn turn_of(driver: &FakeDriver, count: usize) -> TurnRef {
    eventually("the prompt reaches the driver", || {
        dispatches(driver).len() >= count
    })
    .await;
    dispatches(driver)[count - 1].turn.clone()
}

async fn end(driver: &FakeDriver, turn: TurnRef) {
    driver
        .play(vec![FakeStep::TurnEnded(TurnEnd {
            turn,
            stop_reason: StopReason::EndTurn,
            failure: None,
        })])
        .await;
}

/// The settled turn has reached the connection's own state.
async fn settled(live: &Live, completed: u64) {
    for _ in 0..1000 {
        {
            let state = live.state.read().await;
            if turns_completed(&state) == completed
                && state.turns_completed == completed
                && !turn_in_flight(&state)
            {
                return;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("the turn never settled");
}

async fn ended_connection(connection_id: &str) {
    eventually("the connection ends", || of(connection_id).is_none()).await;
}

fn payloads(
    events: &mut tokio::sync::broadcast::Receiver<Arc<EventEnvelope>>,
) -> Vec<AcpEvent> {
    std::iter::from_fn(|| events.try_recv().ok())
        .map(|envelope| envelope.payload.clone())
        .collect()
}

fn select(id: &str, category: OptionCategory, value: &str, choices: &[&str]) -> ConfigOption {
    ConfigOption {
        id: id.to_string(),
        name: id.to_string(),
        description: None,
        category,
        kind: OptionKind::Select {
            value: Some(value.to_string()),
            choices: choices
                .iter()
                .map(|choice| ConfigChoice {
                    value: choice.to_string(),
                    name: choice.to_string(),
                    description: None,
                    model_id: None,
                    context_window: None,
                })
                .collect(),
        },
        apply: OptionApply::Live,
        recommended: None,
        pending: None,
        value_source: ValueSource::Applied,
        disabled_reason: None,
        model_levels: BTreeMap::new(),
    }
}

fn user_item(id: &str, turn: &TurnId, text: &str) -> AgentEvent {
    AgentEvent::ItemUpsert {
        item: Item {
            id: ItemId::new(id),
            turn_id: Some(turn.clone()),
            parent_id: None,
            status: ItemStatus::Completed,
            at: None,
            body: ItemBody::UserMessage {
                source: UserMessageSource::Prompt,
                content: vec![UserBlock::Text {
                    text: text.to_string(),
                }],
                op_id: None,
            },
        },
    }
}

#[tokio::test]
async fn a_prompt_runs_on_the_driver_and_one_turn_at_a_time() {
    let rig = Rig::new();
    let (live, driver) = rig.codex().await;
    let Some(FakeCommand::NewSession(open)) = driver.commands().into_iter().nth(1) else {
        panic!("a new session opens: {:?}", driver.commands());
    };
    let picked: Vec<_> = open
        .initial_options
        .iter()
        .map(|option| (option.id.as_str(), option.value.clone()))
        .collect();
    assert_eq!(
        picked,
        vec![
            ("mode", OptionValue::String("plan".to_string())),
            ("model", OptionValue::String("fast".to_string())),
        ]
    );
    assert_eq!(open.segment, ORIGINAL_SEGMENT);

    rig.prompt(&live, "first").await.expect("admitted");
    let turn = turn_of(&driver, 1).await;
    assert!(turn_in_flight(&*live.state.read().await));
    let shown = rig.manager.list_connections().await;
    assert_eq!(shown[0].status, ConnectionStatus::Prompting);
    assert!(
        matches!(
            rig.prompt(&live, "second").await,
            Err(AcpError::TurnInProgress)
        ),
        "one turn at a time"
    );

    end(&driver, turn).await;
    settled(&live, 1).await;
    let shown = rig.manager.list_connections().await;
    assert_eq!(shown[0].status, ConnectionStatus::Connected);
    rig.prompt(&live, "third").await.expect("admitted again");
    turn_of(&driver, 2).await;
}

/// The lifecycle worker keeps a hosted connection's row as an ACP one's: its
/// session once it is open, its status at each turn's end.
#[tokio::test]
async fn the_lifecycle_worker_keeps_the_conversation_row() {
    use crate::acp::lifecycle;
    use crate::db::entities::conversation::ConversationStatus;

    for (stop_reason, status) in [
        (StopReason::EndTurn, "pending_review"),
        (StopReason::MaxTokens, "cancelled"),
    ] {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/nonexistent/codeg-hosted-row").await;
        let rig = Rig::new();
        let (live, driver) = rig.codex().await;
        let row = seed_conversation(&db, folder_id, AgentType::Codex).await;
        conversation_service::update_status(&db.conn, row, ConversationStatus::InProgress)
            .await
            .unwrap();
        live.state.write().await.conversation_id = Some(row);
        rig.prompt(&live, "work").await.expect("admitted");
        let turn = turn_of(&driver, 1).await;
        driver
            .play(vec![FakeStep::TurnEnded(TurnEnd {
                turn,
                stop_reason,
                failure: None,
            })])
            .await;
        settled(&live, 1).await;

        let told = live.state.read().await.in_process_events_retained_after(0);
        for event in &told {
            lifecycle::handle_event(&db.conn, &rig.manager, event, None)
                .await
                .unwrap();
        }
        let saved = conversation_service::get_by_id(&db.conn, row).await.unwrap();
        assert_eq!(saved.status, status, "{stop_reason:?}");
        let session = live.state.read().await.external_id.clone();
        assert!(session.is_some());
        assert_eq!(saved.external_id, session, "{stop_reason:?}");
    }
}

/// The agent proved it never took the prompt in: the turn that was cut off
/// before it is still there to continue, and names what was lost. When nobody
/// can tell, it isn't offered again: the message may be with the agent.
#[tokio::test]
async fn a_refused_prompt_puts_the_cut_off_mark_back_and_an_unclear_one_does_not() {
    use crate::acp::lifecycle::connection_worker_loop;
    use crate::models::{BackgroundWork, CutOff};

    for refused in [true, false] {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/nonexistent/codeg-hosted-cut-off").await;
        let rig = Rig::new();
        rig.manager.install_selection_db(db.conn.clone());
        let (live, driver) = rig.codex().await;
        let row = seed_conversation(&db, folder_id, AgentType::Codex).await;
        let cut_off = CutOff {
            at: Utc::now(),
            lost: vec![BackgroundWork::new(BackgroundTaskKind::Shell, "pnpm dev")],
        };
        assert!(conversation_service::put_back_cut_off(&db.conn, row, &cut_off)
            .await
            .unwrap());
        live.state.write().await.conversation_id = Some(row);

        if refused {
            let failure = Failure::new(FailureClass::Request, "too many images");
            driver.fail_next(FakeCall::Prompt, DriverError::failed(failure));
        } else {
            driver.push_outcome(DispatchOutcome::Unknown);
        }
        rig.prompt(&live, "go on").await.expect("admitted");
        if !refused {
            let turn = turn_of(&driver, 1).await;
            end(&driver, turn).await;
        }
        settled(&live, 1).await;
        assert_eq!(cut_off_at(&db, row).await, None, "taken by the prompt");

        let told = live.state.read().await.in_process_events_retained_after(0);
        let (events, worker) = tokio::sync::mpsc::channel(told.len());
        for event in told {
            events.send(event).await.unwrap();
        }
        drop(events);
        connection_worker_loop(
            live.connection_id.clone(),
            db.conn.clone(),
            rig.manager.clone_ref(),
            worker,
        )
        .await;
        // It goes back in a task of its own, which holds the prompt lock from
        // its first step on.
        tokio::task::yield_now().await;
        let prompt_lock = {
            let connections = rig.manager.connections.lock().await;
            connections[&live.connection_id].prompt_lock.clone()
        };
        let _over = prompt_lock.lock().await;
        assert_eq!(cut_off_at(&db, row).await, refused.then_some(cut_off.at));
        let left = conversation_service::get_by_id(&db.conn, row).await.unwrap();
        let named = if refused { cut_off.lost } else { Vec::new() };
        assert_eq!(left.background_work, named, "refused: {refused}");
    }
}

async fn cut_off_at(db: &crate::db::AppDatabase, row: i32) -> Option<DateTime<Utc>> {
    let row = conversation_service::get_by_id(&db.conn, row).await;
    row.unwrap().cut_off_at
}

#[tokio::test]
async fn opening_a_live_session_again_hands_the_connection_back() {
    let rig = Rig::new();
    let (first, reused) = rig.spawn(AgentType::Codex, Some(SESSION)).await;
    assert!(!reused);
    let driver = rig.factory.driver(0).await;
    assert!(
        matches!(&driver.commands()[1], FakeCommand::ResumeSession(resume) if resume.session_id == SESSION),
        "resumed, not replayed: {:?}",
        driver.commands()
    );
    let (second, reused) = rig.spawn(AgentType::Codex, Some(SESSION)).await;
    assert!(reused);
    assert_eq!(first.connection_id, second.connection_id);
    assert_eq!(rig.factory.created(), 1);
}

/// Asks to trust a folder that holds [`ASKS_TRUST`], once: the other tests'
/// folders have nothing to ask.
struct MarkedFolders;

const ASKS_TRUST: &str = "asks-trust";

#[async_trait::async_trait]
impl TrustStore for MarkedFolders {
    async fn pending_card(
        &self,
        _launch: &ResolvedLaunch,
        cwd: &std::path::Path,
        answered: &[TrustAnswer],
    ) -> Result<Option<Request>, DriverError> {
        let asks = answered.is_empty() && cwd.join(ASKS_TRUST).exists();
        Ok(asks.then(|| trust_card("trust-1")))
    }
}

/// A [`Rig`] whose folder asks to be trusted.
fn untrusted_rig() -> Rig {
    fn marked_folders(_kind: AgentType) -> Option<Arc<dyn TrustStore>> {
        Some(Arc::new(MarkedFolders))
    }
    static INSTALLED: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| install_trust_stores(marked_folders));
    assert!(*INSTALLED, "nothing else did");
    let rig = Rig::new();
    std::fs::write(rig.home.path().join(ASKS_TRUST), "").unwrap();
    rig
}

/// The client can show a trust card only once it has the connection: neither
/// the connect that brings it up nor one that opens the conversation again
/// meanwhile waits for the answer, and both get the same connection.
#[tokio::test]
async fn a_trust_card_holds_no_connect_back_and_starts_no_second_connection() {
    let rig = untrusted_rig();
    let limit = std::time::Duration::from_secs(10);

    let connect = rig.connect(AgentType::Codex, Some(SESSION), None);
    let first = tokio::time::timeout(limit, connect)
        .await
        .expect("the connect doesn't wait for the answer");
    let hosted = of(&first.connection_id).expect("a driver hosts it");
    assert!(hosted.waits_on_answer() && !hosted.is_open());

    let connect = rig.connect(AgentType::Codex, Some(SESSION), None);
    let second = tokio::time::timeout(limit, connect)
        .await
        .expect("nor does the next one");
    assert!(second.reused);
    assert_eq!(second.connection_id, first.connection_id);
    assert_eq!(rig.factory.created(), 1);

    let card = hosted
        .shell()
        .read_transcript(|transcript| transcript.open_requests()[0].request_id.clone());
    rig.manager
        .respond_permission(&first.connection_id, card.as_str(), "trust")
        .await
        .expect("the card is answered");
    eventually("the session is open", || hosted.is_open()).await;
}

fn which(id: &str) -> Vec<QuestionSpec> {
    let option = |label: &str| codeg_protocol::acp::question::QuestionOption {
        label: label.to_string(),
        description: String::new(),
    };
    vec![QuestionSpec {
        id: id.to_string(),
        question: "Which?".to_string(),
        header: "Pick".to_string(),
        multi_select: false,
        options: vec![option("A"), option("B")],
        is_secret: false,
        allow_other: true,
    }]
}

fn pick(id: &str, label: &str) -> RequestAnswer {
    RequestAnswer::Answers {
        answers: vec![codeg_protocol::agent::QuestionReply {
            question_id: id.to_string(),
            labels: vec![label.to_string()],
        }],
    }
}

/// The ids of the cards the clients show.
fn cards(live: &Live) -> Vec<String> {
    live.hosted.shell().read_transcript(|transcript| {
        let open = transcript.open_requests().iter();
        open.map(|request| request.request_id.to_string()).collect()
    })
}

/// The question the connection's state names, for the readers inside Codeg.
async fn state_asks(live: &Live, wanted: Option<&str>) {
    for _ in 0..1000 {
        let asked = live.state.read().await.pending_question.clone();
        if asked.as_ref().map(|asked| asked.question_id.as_str()) == wanted {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("the state never named {wanted:?}");
}

/// The agent's call of codeg-mcp's `ask_user_question`, on a connection that
/// runs a conversation of its own.
struct Asks {
    db: AppDatabase,
    conversation_id: i32,
}

impl Asks {
    async fn on(rig: &Rig, live: &Live) -> Self {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, &rig.folder()).await;
        let conversation_id = seed_conversation(&db, folder, AgentType::Codex).await;
        rig.manager.install_selection_db(db.conn.clone());
        crate::acp::collab::live::install(
            &rig.manager,
            AppDatabase {
                conn: db.conn.clone(),
            },
            rig.home.path().to_path_buf(),
            EventEmitter::Noop,
            crate::acp::collab::tools::starts_nothing(),
        );
        live.state.write().await.conversation_id = Some(conversation_id);
        Self {
            db,
            conversation_id,
        }
    }

    /// Returns what the call gets, and the question once its card shows.
    async fn ask(
        rig: &Rig,
        live: &Live,
        gone: &CancellationToken,
    ) -> (tokio::task::JoinHandle<AskAnswer>, String) {
        let manager = rig.manager.clone_ref();
        let (id, gone) = (live.connection_id.clone(), gone.clone());
        let call = tokio::spawn(async move {
            manager.ask_user(&id, which("one"), None, None, gone).await
        });
        eventually("the card shows", || cards(live).len() == 1).await;
        (call, cards(live).remove(0))
    }

    async fn state_of(&self, question: &str) -> QuestionState {
        let row = pending_question_service::get(&self.db.conn, question).await;
        row.unwrap().expect("it is kept").state
    }
}

/// codeg-mcp's `ask_user_question`: no driver asks it, and the clients read
/// what waits for the user from the transcript alone.
#[tokio::test]
async fn a_question_of_codegs_own_tool_is_a_card_the_clients_answer() {
    let rig = Rig::new();
    let (live, driver) = rig.codex().await;
    let asks = Asks::on(&rig, &live).await;
    let id = live.connection_id.as_str();
    rig.prompt(&live, "work").await.unwrap();
    turn_of(&driver, 1).await;

    let gone = CancellationToken::new();
    let (call, asked) = Asks::ask(&rig, &live, &gone).await;
    state_asks(&live, Some(&asked)).await;

    // As the conversation's card answers it.
    let request = RequestId::new(asked.as_str());
    let answer = |label| {
        crate::commands::transcript::conversation_request_respond_core(
            &rig.manager,
            id,
            request.clone(),
            pick("one", label),
        )
    };
    assert_eq!(answer("B").await.unwrap(), RespondOutcome::Applied);
    assert_eq!(answer("A").await.unwrap(), RespondOutcome::AlreadyResolved);
    let AskAnswer::Answered {
        outcome,
        delivery_id: Some(_),
    } = call.await.unwrap()
    else {
        panic!("the call gets the answer");
    };
    let outcome: QuestionOutcome = serde_json::from_value(outcome).unwrap();
    assert_eq!(outcome.answers[0].question, "Which?");
    assert_eq!(outcome.answers[0].selected, ["B"]);
    assert!(cards(&live).is_empty());
    state_asks(&live, None).await;
    let resolved = live
        .hosted
        .shell()
        .read_transcript(|transcript| transcript.resolution(&request).cloned());
    assert!(
        matches!(resolved, Some(RequestResolution::Resolved { .. })),
        "and the clients hear that it was answered: {resolved:?}"
    );

    // As an assistant, a chat channel or codeg-cli answers it.
    let (call, asked) = Asks::ask(&rig, &live, &gone).await;
    let declined = QuestionAnswer {
        answers: Vec::new(),
        declined: true,
    };
    rig.manager
        .answer_question(id, &asked, declined)
        .await
        .unwrap();
    let AskAnswer::Answered {
        outcome,
        delivery_id: None,
    } = call.await.unwrap()
    else {
        panic!("told so");
    };
    assert_eq!(outcome["declined"], true);
    assert!(cards(&live).is_empty());
    assert_eq!(asks.state_of(&asked).await, QuestionState::Closed);
}

#[tokio::test]
async fn a_question_outlives_its_call_its_turn_and_its_session() {
    let rig = Rig::new();
    let (live, driver) = rig.codex().await;
    let asks = Asks::on(&rig, &live).await;
    rig.prompt(&live, "work").await.unwrap();
    let turn = turn_of(&driver, 1).await;

    // The tool call was given up.
    let gone = CancellationToken::new();
    let (call, asked) = Asks::ask(&rig, &live, &gone).await;
    gone.cancel();
    assert_eq!(call.await.unwrap(), AskAnswer::Waiting);
    assert_eq!(asks.state_of(&asked).await, QuestionState::Detached);
    assert_eq!(cards(&live), std::slice::from_ref(&asked));

    // The turn it was asked in ended, and the agent waits for nothing.
    end(&driver, turn).await;
    settled(&live, 1).await;
    assert_eq!(cards(&live), std::slice::from_ref(&asked));
    state_asks(&live, Some(&asked)).await;
    assert!(!live.hosted.waits_on_answer());

    // Another session took the place of the one it was asked in: nobody hears
    // that the question was settled.
    let mut events = live.state.read().await.in_process_stream().subscribe();
    live.hosted.restart().await.expect("the session runs again");
    assert!(cards(&live).is_empty(), "its card went with the session");
    rig.manager
        .show_questions(&asks.db.conn, asks.conversation_id)
        .await;
    assert_eq!(cards(&live), std::slice::from_ref(&asked));
    live.hosted.shell().told().await;
    assert!(settled_in(&mut events).is_empty());

    let answered = crate::commands::transcript::conversation_request_respond_core(
        &rig.manager,
        &live.connection_id,
        RequestId::new(asked.as_str()),
        pick("one", "A"),
    )
    .await;
    assert_eq!(answered.unwrap(), RespondOutcome::Applied);
    assert!(cards(&live).is_empty());
    let inbox = collab_service::inbox(&asks.db.conn, asks.conversation_id).await;
    let inbox = inbox.unwrap();
    assert_eq!(inbox.len(), 1, "it goes to the agent as a message");
    assert!(inbox[0].body.contains("Question: Which?\nAnswer: A"));
    live.hosted.shell().told().await;
    let settled = settled_in(&mut events);
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].0, asked);
    assert!(settled[0].1.is_answer(), "and that it was, once it is");
}

/// The questions the rest of Codeg heard were settled, and how.
fn settled_in(
    events: &mut tokio::sync::broadcast::Receiver<Arc<EventEnvelope>>,
) -> Vec<(String, AnswerResolution)> {
    let settled = payloads(events).into_iter().filter_map(|event| match event {
        AcpEvent::QuestionResolved {
            question_id,
            resolution,
        } => Some((question_id, resolution.expect("how"))),
        _ => None,
    });
    settled.collect()
}

/// A stop closes it, also between two sessions, when no card shows it.
#[tokio::test]
async fn a_question_closed_with_its_card_gone_is_told_all_the_same() {
    let rig = Rig::new();
    let (live, driver) = rig.codex().await;
    let asks = Asks::on(&rig, &live).await;
    rig.prompt(&live, "work").await.unwrap();
    let turn = turn_of(&driver, 1).await;
    let gone = CancellationToken::new();
    let (call, asked) = Asks::ask(&rig, &live, &gone).await;
    gone.cancel();
    call.await.unwrap();
    end(&driver, turn).await;
    settled(&live, 1).await;

    let mut events = live.state.read().await.in_process_stream().subscribe();
    live.hosted.restart().await.expect("the session runs again");
    let collab = rig.manager.collab().unwrap();
    collab.user_stops(asks.conversation_id).await;
    let settled = settled_in(&mut events);
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].0, asked);
    assert!(!settled[0].1.is_answer());
    state_asks(&live, None).await;
}

/// The next driver refuses to open its session.
fn refuse_next(rig: &Rig, native_code: Option<&str>, message: &str) {
    let mut failure = Failure::new(FailureClass::Request, message);
    failure.native_code = native_code.map(str::to_string);
    rig.factory.prepare_next(move |driver| {
        driver.fail_next(FakeCall::ResumeSession, DriverError::failed(failure));
    });
}

/// The connect that opens a session ends with it and gives its reason, be it
/// told in the clients' banner or as the connection's error.
#[tokio::test]
async fn a_failed_start_is_reported_at_once() {
    let gone = Some(SessionTarget::NOT_FOUND);
    for (native_code, message, code) in [
        (gone, "no rollout found", Some("resource_not_found")),
        (None, "the settings file is broken", None),
    ] {
        let rig = Rig::new();
        refuse_next(&rig, native_code, message);
        // Of a saved conversation: one never prompted would start afresh.
        let connect = rig.connect(AgentType::Codex, Some(SESSION), Some(7));
        let ended = tokio::time::timeout(std::time::Duration::from_secs(10), connect)
            .await
            .expect("the wait ends with the connection");
        let told = ended.failure.expect("the reason");
        assert_eq!(told.message, message);
        assert_eq!(told.code.as_deref(), code);
    }
}

/// A connect let go for a trust card has not failed. A session refused after
/// the answer is told on the connection, its state included.
#[tokio::test]
async fn a_trust_card_still_returns_early() {
    let rig = untrusted_rig();
    refuse_next(&rig, Some(SessionTarget::NOT_FOUND), "no rollout found");
    let connect = rig.connect(AgentType::Codex, Some(SESSION), Some(7));
    let opened = tokio::time::timeout(std::time::Duration::from_secs(10), connect)
        .await
        .expect("the connect doesn't wait for the answer");
    assert_eq!(opened.failure, None);
    let id = opened.connection_id;
    let hosted = of(&id).expect("a driver hosts it");
    assert!(hosted.waits_on_answer());
    let state = rig.manager.get_state(&id).await.expect("it is in the map");

    let card = hosted
        .shell()
        .read_transcript(|transcript| transcript.open_requests()[0].request_id.clone());
    // The connection may be gone before it says the answer counted.
    let _ = rig
        .manager
        .respond_permission(&id, card.as_str(), "trust")
        .await;
    ended_connection(&id).await;
    let told = state.read().await.last_error.clone().expect("the reason");
    assert_eq!(told.message, "no rollout found");
    assert_eq!(told.code.as_deref(), Some("resource_not_found"));
}

#[tokio::test]
async fn a_process_that_exits_ends_the_connection_with_its_error() {
    let rig = Rig::new();
    let (live, driver) = rig.codex().await;
    let mut events = live.state.read().await.in_process_stream().subscribe();
    driver.exit(Failure::new(FailureClass::Transport, "codex went away"));
    ended_connection(&live.connection_id).await;

    let payloads = payloads(&mut events);
    assert!(
        payloads.iter().any(|event| matches!(
            event,
            AcpEvent::Error { message, code: Some(code), terminal: true, .. }
                if message.contains("codex went away") && code == "process_exited"
        )),
        "{payloads:?}"
    );
    assert!(matches!(
        payloads.last(),
        Some(AcpEvent::StatusChanged {
            status: ConnectionStatus::Disconnected
        })
    ));
    for _ in 0..1000 {
        if rig.manager.get_state(&live.connection_id).await.is_none() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("the ended connection stayed in the map");
}

/// An agent that goes in a turn is told once, by the connection's error:
/// whether its driver ended the turn on the way out or left it open, and also
/// when somebody disconnects on that end, before the exit is heard of.
#[tokio::test]
async fn an_exit_in_a_turn_is_told_once() {
    for (ended, disconnected) in [(true, false), (false, false), (true, true)] {
        let rig = Rig::new();
        let (live, driver) = rig.codex().await;
        let mut events = live.state.read().await.in_process_stream().subscribe();
        rig.prompt(&live, "work").await.expect("admitted");
        let turn = turn_of(&driver, 1).await;
        let mut gone = Failure::new(FailureClass::Transport, "codex went away");
        gone.native_code = Some(Failure::PROCESS_EXITED.to_string());
        if ended {
            driver
                .play(vec![FakeStep::TurnEnded(TurnEnd {
                    turn,
                    stop_reason: StopReason::Error,
                    failure: Some(gone.clone()),
                })])
                .await;
            // Its readers hear of the end before the process is gone.
            settled(&live, 1).await;
        }
        if disconnected {
            let left = rig.manager.disconnect(&live.connection_id).await;
            left.expect("it was connected");
        } else {
            driver.exit(gone);
        }
        ended_connection(&live.connection_id).await;

        let label = format!("ended: {ended}, disconnected: {disconnected}");
        let payloads = payloads(&mut events);
        let ends: Vec<_> = payloads
            .iter()
            .filter_map(|event| match event {
                AcpEvent::TurnComplete {
                    stop_reason,
                    failure,
                    ..
                } => Some((stop_reason.as_str(), failure.as_deref())),
                _ => None,
            })
            .collect();
        assert_eq!(ends, [("rejected", None)], "{label}: {payloads:?}");
        let errors: Vec<_> = payloads
            .iter()
            .filter_map(|event| match event {
                AcpEvent::Error { code, terminal, .. } => Some((code.as_deref(), *terminal)),
                _ => None,
            })
            .collect();
        assert_eq!(errors, [(Some("process_exited"), true)], "{label}: {payloads:?}");
    }
}

#[tokio::test]
async fn the_idle_sweep_spares_a_working_session() {
    let rig = Rig::new();
    let (live, driver) = rig.codex().await;
    rig.prompt(&live, "work").await.expect("admitted");
    let turn = turn_of(&driver, 1).await;
    assert_eq!(rig.manager.sweep_idle(std::time::Duration::ZERO).await, 0);

    // The turn waits on a card: still not idle, and the lists show it.
    let asking = {
        let driver = Arc::clone(&driver);
        let request = approval("ask-1", Some(turn.turn_id.clone()));
        tokio::spawn(async move { driver.play(vec![FakeStep::OpenRequest(request)]).await })
    };
    eventually("the card is open", || live.hosted.waits_on_answer()).await;
    assert_eq!(rig.manager.sweep_idle(std::time::Duration::ZERO).await, 0);
    let glance = rig.manager.session_glances().await.remove(0);
    assert!(glance.running);
    assert_eq!(glance.wait.map(|wait| wait.kind), Some("permission"));

    // Answered through the manager, by the published id.
    let request_id = live
        .hosted
        .shell()
        .read_transcript(|transcript| transcript.open_requests()[0].request_id.clone());
    let settlement = rig
        .manager
        .respond_permission(&live.connection_id, request_id.as_str(), "allow")
        .await
        .expect("the answer goes to the driver");
    assert_eq!(settlement, PermissionSettlement::Settled);
    asking.await.unwrap();
    assert!(driver.commands().contains(&FakeCommand::Respond {
        request_id: RequestId::new("ask-1"),
        answer: RequestAnswer::Option {
            option_id: "allow".to_string(),
            feedback: None,
        },
    }));

    end(&driver, turn).await;
    settled(&live, 1).await;
    for _ in 0..1000 {
        if rig.manager.sweep_idle(std::time::Duration::ZERO).await == 1 {
            ended_connection(&live.connection_id).await;
            assert!(driver.commands().contains(&FakeCommand::Close));
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("an idle session is swept");
}

/// A turn that waits for a usage limit to reset shows nothing for hours:
/// whoever waits for the connection's work to be done goes on waiting.
#[tokio::test]
async fn a_wait_for_a_reset_is_no_stall() {
    let rig = Rig::new();
    let (live, driver) = rig.codex().await;
    rig.prompt(&live, "work").await.expect("admitted");
    let turn = turn_of(&driver, 1).await;
    let parked = TurnHold::UsageLimit {
        failure: Failure::new(FailureClass::UsageLimit, "used up"),
    };
    driver
        .play(vec![FakeStep::Hold(turn.clone(), Some(parked))])
        .await;

    let ms = std::time::Duration::from_millis;
    let timing = HoldTiming {
        poll: ms(1),
        quiet: ms(5),
        cap: ms(20),
        own_work: true,
    };
    let stop = CancellationToken::new();
    let waiting = wait_until_settled(&rig.manager, &live.connection_id, timing, &stop);
    let given_up = tokio::time::timeout(ms(200), waiting).await;
    assert!(given_up.is_err(), "not past the cap: {given_up:?}");

    driver
        .play(vec![FakeStep::Hold(turn.clone(), None)])
        .await;
    end(&driver, turn).await;
    settled(&live, 1).await;
    let done = wait_until_settled(&rig.manager, &live.connection_id, timing, &stop).await;
    assert_eq!(done.outcome, HoldOutcome::Drained);
}

#[tokio::test]
async fn the_controls_reach_the_driver() {
    let rig = Rig::new();
    let (live, driver) = rig.codex().await;
    let id = live.connection_id.as_str();
    let manager = &rig.manager;

    assert_eq!(
        manager
            .set_config_option_and_wait(id, "model".to_string(), "slow".to_string())
            .await
            .unwrap(),
        SetterOutcome::Confirmed {
            current: "slow".to_string()
        }
    );
    manager
        .set_mode_and_wait(id, "build".to_string())
        .await
        .unwrap();
    manager
        .goal_control(id, GoalControlAction::Pause)
        .await
        .unwrap();
    assert!(manager.stop_async_task(id, "task-1").await.unwrap());

    // A note steers the running turn; a stop is aimed at one turn.
    rig.prompt(&live, "work").await.unwrap();
    let turn = turn_of(&driver, 1).await;
    manager
        .submit_feedback(id, "also the tests".to_string(), None)
        .await
        .expect("steered");
    manager.interrupt_turn_if(id, 7).await.unwrap();
    manager.interrupt_turn_if(id, 0).await.unwrap();
    eventually("the turn is stopped", || {
        driver.commands().contains(&FakeCommand::Cancel)
    })
    .await;
    end(&driver, turn).await;
    settled(&live, 1).await;

    let commands = driver.commands();
    let count = |wanted: &FakeCommand| commands.iter().filter(|seen| *seen == wanted).count();
    assert_eq!(count(&FakeCommand::Cancel), 1, "not the one aimed at turn 7");
    assert_eq!(count(&FakeCommand::Goal(GoalAction::Pause)), 1);
    assert_eq!(
        count(&FakeCommand::StopTask {
            task_id: "task-1".to_string()
        }),
        1
    );
    assert_eq!(
        count(&FakeCommand::SetOption {
            id: "model".to_string(),
            value: OptionValue::String("slow".to_string()),
        }),
        1
    );
    assert!(commands
        .iter()
        .any(|command| matches!(command, FakeCommand::Steer(_))));

    manager.disconnect(id).await.unwrap();
    ended_connection(id).await;
}

/// An agent refuses a second writer on a session, or lets both write.
#[tokio::test]
async fn a_session_opened_again_at_once_waits_until_it_is_let_go() {
    let rig = Rig::new();
    let (closing, _) = rig.spawn(AgentType::Codex, Some(SESSION)).await;
    let let_go = rig.factory.driver(0).await.hold_close();
    rig.manager
        .disconnect(&closing.connection_id)
        .await
        .unwrap();

    let reopening = rig.spawn(AgentType::Codex, Some(SESSION));
    tokio::pin!(reopening);
    let early = std::time::Duration::from_millis(200);
    let early = tokio::time::timeout(early, &mut reopening).await;
    assert!(early.is_err() && rig.factory.created() == 1);
    // Another conversation has nothing to wait for.
    rig.spawn(AgentType::Codex, None).await;
    assert_eq!(rig.factory.created(), 2);

    drop(let_go);
    let (reopened, reused) = reopening.await;
    assert!(!reused);
    assert_ne!(reopened.connection_id, closing.connection_id);
    assert_eq!(rig.factory.created(), 3);
}

#[tokio::test]
async fn an_edited_message_and_a_fork_go_by_the_transcripts_ids() {
    let rig = Rig::new();
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, &rig.folder()).await;
    let (live, driver) = rig.codex().await;
    let id = live.connection_id.as_str();
    rig.manager
        .send_prompt_linked(&db, id, blocks("first"), Some(folder), None)
        .await
        .expect("sent, and its conversation created");
    let turn = turn_of(&driver, 1).await;
    driver
        .play(vec![FakeStep::Emit(user_item(
            "u1",
            &turn.turn_id,
            "first",
        ))])
        .await;
    end(&driver, turn.clone()).await;
    settled(&live, 1).await;

    let edit = |item_id: &str| RewindTarget {
        item_id: item_id.to_string(),
        text: "first".to_string(),
        restore_files: true,
    };
    let unknown = rig
        .manager
        .send_prompt_linked_rewinding(&db, id, blocks("again"), None, None, None, edit("u9"))
        .await;
    assert!(unknown.is_err(), "a message the transcript doesn't hold");
    rig.manager
        .send_prompt_linked_rewinding(&db, id, blocks("again"), None, None, None, edit("u1"))
        .await
        .expect("cut and sent");
    let edited = turn_of(&driver, 2).await;
    let rewound = FakeCommand::Rewind {
        before: ItemId::new("u1"),
        restore_files: true,
    };
    assert!(driver.commands().contains(&rewound));
    driver
        .play(vec![FakeStep::Emit(user_item(
            "u2",
            &edited.turn_id,
            "again",
        ))])
        .await;
    end(&driver, edited.clone()).await;
    settled(&live, 2).await;

    let forked = rig
        .manager
        .fork_session(&db, id, None, None, Some(edited.turn_id.to_string()))
        .await
        .expect("forked");
    assert_eq!(forked.original_session_id, "fake-session");
    assert_eq!(forked.forked_session_id, "fake-session-fork");
    assert!(driver
        .commands()
        .iter()
        .any(|command| matches!(command, FakeCommand::Fork { at: Some(_) })));
}

/// Pi rewinds by going on in a new session: that is the same conversation. One
/// that comes later and has nothing to do with the rewind is not.
#[tokio::test]
async fn a_session_a_rewind_opened_stays_on_its_conversation() {
    use crate::acp::lifecycle;

    let renamed = |session_id: &str| {
        FakeStep::Emit(AgentEvent::SessionPatch {
            patch: Box::new(codeg_protocol::agent::SessionPatch {
                session_id: Some(session_id.to_string()),
                ..Default::default()
            }),
        })
    };
    for (rewound, later, sessions) in [
        (Some("after"), None, vec!["after"]),
        (None, None, vec!["fake-session"]),
        (None, Some("other"), vec!["fake-session", "other"]),
        (Some("after"), Some("other"), vec!["after", "other"]),
    ] {
        let rig = Rig::new();
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, &rig.folder()).await;
        let (live, driver) = rig.codex().await;
        let id = live.connection_id.as_str();
        rig.manager
            .send_prompt_linked(&db, id, blocks("first"), Some(folder), None)
            .await
            .expect("sent");
        let turn = turn_of(&driver, 1).await;
        let said = user_item("u1", &turn.turn_id, "first");
        driver.play(vec![FakeStep::Emit(said)]).await;
        end(&driver, turn).await;
        settled(&live, 1).await;

        let mut steps = vec![FakeStep::Emit(AgentEvent::ThreadTruncate {
            item_id: ItemId::new("u1"),
        })];
        steps.extend(rewound.map(renamed));
        driver.script(FakeCall::Rewind, steps);
        let edit = RewindTarget {
            item_id: "u1".to_string(),
            text: "first".to_string(),
            restore_files: false,
        };
        rig.manager
            .send_prompt_linked_rewinding(&db, id, blocks("again"), None, None, None, edit)
            .await
            .expect("cut and sent");
        let turn = turn_of(&driver, 2).await;
        end(&driver, turn).await;
        settled(&live, 2).await;
        driver.play(later.map(renamed).into_iter().collect()).await;
        let last = *sessions.last().unwrap();
        for _ in 0..100 {
            if live.state.read().await.external_id.as_deref() == Some(last) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let told = live.state.read().await.in_process_events_retained_after(0);
        for event in &told {
            lifecycle::handle_event(&db.conn, &rig.manager, event, None)
                .await
                .unwrap();
        }
        let mut rows: Vec<String> = conversation::Entity::find()
            .all(&db.conn)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|row| row.external_id)
            .collect();
        rows.sort();
        assert_eq!(rows, sessions, "{rewound:?}, {later:?}");
    }
}

/// What another agent or account did since would be gone.
#[tokio::test]
async fn what_came_before_the_last_change_is_neither_edited_nor_forked() {
    let rig = Rig::new();
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, &rig.folder()).await;
    let (live, driver) = rig.codex().await;
    let id = live.connection_id.as_str();
    rig.manager
        .send_prompt_linked(&db, id, blocks("first"), Some(folder), None)
        .await
        .expect("sent, and its conversation created");
    let turn = turn_of(&driver, 1).await;
    let message = "s0:codex:thread:u1";
    driver
        .play(vec![FakeStep::Emit(user_item(
            message,
            &turn.turn_id,
            "first",
        ))])
        .await;
    end(&driver, turn.clone()).await;
    settled(&live, 1).await;
    let row = live.state.read().await.conversation_id.expect("linked");
    let accounts = ["codex", "codex@work"];
    add_move(&db.conn, row, 1, accounts, MoveStatus::Committed).await;

    let edit = RewindTarget {
        item_id: message.to_string(),
        text: "first".to_string(),
        restore_files: false,
    };
    let edited = rig
        .manager
        .send_prompt_linked_rewinding(&db, id, blocks("again"), None, None, None, edit)
        .await
        .map(|_| ());
    let forked = rig
        .manager
        .fork_session(&db, id, None, None, Some(turn.turn_id.to_string()))
        .await
        .map(|_| ());
    let edited = edited.expect_err("not in its session");
    assert!(
        matches!(&edited, AcpError::RewindRefused(reason) if reason == REASON_UNAVAILABLE),
        "{edited}"
    );
    let forked = forked.expect_err("not in its session").to_string();
    assert!(forked.contains("last changed its agent"), "{forked}");
    assert!(!driver.commands().iter().any(|command| matches!(
        command,
        FakeCommand::Rewind { .. } | FakeCommand::Fork { .. }
    )));
}

/// Without that message its agent would know nothing of what came before.
#[tokio::test]
async fn the_message_that_told_the_agent_the_past_is_neither_edited_nor_forked_before() {
    let told = format!(
        "This conversation continues from an earlier session (with Claude Code). {}\n\ngo on",
        crate::moves::HANDOFF_FOOTER
    );
    // As the agent's history has it, and live: what Codeg sent, and what the user
    // wrote.
    let shown = [(told.as_str(), None), ("go on", Some("op-1"))];
    for method in [MoveMethod::FreshWithHandoff, MoveMethod::ResumeWithHandoff] {
        for (text, op_id) in shown {
            let rig = Rig::new();
            let db = fresh_in_memory_db().await;
            let folder = seed_folder(&db, &rig.folder()).await;
            let (live, driver) = rig.codex().await;
            let id = live.connection_id.as_str();
            rig.manager
                .send_prompt_linked(&db, id, blocks("first"), Some(folder), None)
                .await
                .expect("sent, and its conversation created");
            let turn = turn_of(&driver, 1).await;
            let row = live.state.read().await.conversation_id.expect("linked");
            let accounts = ["codex@work", "codex"];
            add_move(&db.conn, row, 1, accounts, MoveStatus::Committed).await;

            let boundary = ItemBody::SegmentBoundary {
                from_instance: "codex@work".parse().unwrap(),
                to_instance: AgentInstanceId::default_for(AgentType::Codex),
                method,
                reason: MoveReason::Manual,
                because: None,
                window: None,
                model: None,
            };
            let mut items = vec![("s1:boundary", None, boundary)];
            let mut say = |ids: [&'static str; 2],
                           turn_id: &'static str,
                           text: &str,
                           op_id: Option<&str>| {
                let message = ItemBody::UserMessage {
                    source: UserMessageSource::Prompt,
                    content: vec![UserBlock::Text {
                        text: text.to_string(),
                    }],
                    op_id: op_id.map(str::to_string),
                };
                let reply = ItemBody::AssistantText {
                    text: "Done.".to_string(),
                };
                items.push((ids[0], Some(turn_id), message));
                items.push((ids[1], Some(turn_id), reply));
            };
            say(["s1:u1", "s1:a1"], "t-status", "/status", Some("op-0"));
            let mut out_of_reach = vec![("s1:u1", "/status")];
            if method == MoveMethod::ResumeWithHandoff {
                say(["s1:u2", "s1:a2"], "t-typed", "in a terminal", None);
                out_of_reach.push(("s1:u2", "in a terminal"));
            }
            say(["s1:u3", "s1:a3"], "t-told", text, op_id);
            out_of_reach.push(("s1:u3", text));
            // Steered into its turn, which an agent may only cut as a whole.
            say(["s1:u4", "s1:a4"], "t-told", "and the docs", Some("op-2"));
            out_of_reach.push(("s1:u4", "and the docs"));
            say(["s1:u5", "s1:a5"], "t-after", "thanks", Some("op-3"));
            let steps = items.into_iter().map(|(id, turn_id, body)| {
                FakeStep::Emit(AgentEvent::ItemUpsert {
                    item: Item {
                        id: ItemId::new(id),
                        turn_id: turn_id.map(TurnId::new),
                        parent_id: None,
                        status: ItemStatus::Completed,
                        at: None,
                        body,
                    },
                })
            });
            driver.play(steps.collect()).await;
            end(&driver, turn).await;
            settled(&live, 1).await;

            let edit = |(item_id, text): (&str, &str)| {
                let target = RewindTarget {
                    item_id: item_id.to_string(),
                    text: text.to_string(),
                    restore_files: false,
                };
                rig.manager.send_prompt_linked_rewinding(
                    &db,
                    id,
                    blocks("again"),
                    None,
                    None,
                    None,
                    target,
                )
            };
            for message in out_of_reach {
                let refused = edit(message).await.map(|_| ()).expect_err(message.0);
                assert!(
                    matches!(&refused, AcpError::RewindRefused(why) if why == REASON_UNAVAILABLE),
                    "{method:?}, {message:?}: {refused}"
                );
            }
            let forked = rig
                .manager
                .fork_session(&db, id, None, None, Some("t-status".to_string()))
                .await
                .map(|_| ())
                .expect_err("it would not have been told")
                .to_string();
            assert!(forked.contains("last changed its agent"), "{forked}");
            let shell = live.hosted.shell();
            let last = shell.last_item_of(&TurnId::new("t-told")).unwrap();
            assert!(!shell.would_forget(&last, true), "a fork there keeps what it was told");
            assert!(!driver.commands().iter().any(|command| matches!(
                command,
                FakeCommand::Rewind { .. } | FakeCommand::Fork { .. }
            )));

            edit(("s1:u5", "thanks")).await.expect("cut and sent");
            let cut = driver.commands().iter().any(|command| {
                matches!(command, FakeCommand::Rewind { before, .. } if before.as_str() == "s1:u5")
            });
            assert!(cut);
        }
    }
}

#[tokio::test]
async fn the_conversations_selection_is_the_sessions_options() {
    let rig = Rig::new();
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, &rig.folder()).await;
    let row = seed_conversation(&db, folder, AgentType::Codex).await;
    rig.manager.install_selection_db(db.conn.clone());
    let (live, driver) = rig.codex().await;
    let publish = |mode: &str, model: &str| {
        FakeStep::Emit(AgentEvent::SessionPatch {
            patch: Box::new(codeg_protocol::agent::SessionPatch {
                options: Some(vec![
                    select("mode", OptionCategory::Mode, mode, &["plan", "build"]),
                    select("model", OptionCategory::Model, model, &["fast", "slow"]),
                ]),
                ..Default::default()
            }),
        })
    };
    driver.play(vec![publish("plan", "fast")]).await;
    rig.manager
        .bind_selection_conversation(&live.connection_id, row, None)
        .await
        .unwrap();
    let stored = conversation_service::get_selector_state(&db.conn, row)
        .await
        .unwrap()
        .expect("stored as it is bound");
    assert_eq!(stored.mode_id.as_deref(), Some("plan"));
    assert_eq!(
        stored.config_values,
        BTreeMap::from([("model".to_string(), "fast".to_string())])
    );

    driver.play(vec![publish("build", "slow")]).await;
    rig.manager
        .set_config_option_and_wait(&live.connection_id, "model".into(), "slow".into())
        .await
        .unwrap();
    let stored = conversation_service::get_selector_state(&db.conn, row)
        .await
        .unwrap()
        .expect("stored again after the change");
    assert_eq!(stored.mode_id.as_deref(), Some("build"));
    assert_eq!(stored.config_values["model"], "slow");
}

/// A client keeps a pick that came as a turn ran, however often it had to ask.
#[tokio::test]
async fn a_pick_during_a_turn_is_told_as_not_taken_and_taken_after_it() {
    let rig = Rig::new();
    let (live, driver) = rig.codex().await;
    let id = live.connection_id.as_str();
    let effort = ConfigOption {
        apply: OptionApply::IdleOnly,
        ..select("effort", OptionCategory::ThoughtLevel, "high", &["low", "high"])
    };
    let options = codeg_protocol::agent::SessionPatch {
        options: Some(vec![effort]),
        ..Default::default()
    };
    driver
        .play(vec![FakeStep::Emit(AgentEvent::SessionPatch {
            patch: Box::new(options),
        })])
        .await;
    let pick = |request: &'static str| {
        let request = Some(request.to_string());
        rig.manager
            .set_config_option_once(request, id, "effort".into(), "low".into())
    };

    rig.prompt(&live, "work").await.unwrap();
    let turn = turn_of(&driver, 1).await;
    assert!(!pick("p-1").await.unwrap());
    assert!(!pick("p-1").await.unwrap(), "its answer had got lost");
    end(&driver, turn).await;
    settled(&live, 1).await;
    assert!(!pick("p-1").await.unwrap(), "the same ask, set only once");
    assert!(pick("p-2").await.unwrap());
}

/// Kept on the row to show, and not asked for when the conversation is opened
/// again: the agent's own settings decide then too.
#[tokio::test]
async fn what_nobody_chose_is_stored_as_such() {
    let rig = Rig::new();
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, &rig.folder()).await;
    let row = seed_conversation(&db, folder, AgentType::Codex).await;
    rig.manager.install_selection_db(db.conn.clone());
    let (live, driver) = rig.codex().await;
    let unchosen = |option: ConfigOption| ConfigOption {
        value_source: ValueSource::Default,
        ..option
    };
    let options = vec![
        unchosen(select("mode", OptionCategory::Mode, "build", &["plan", "build"])),
        unchosen(select("effort", OptionCategory::ThoughtLevel, "low", &["low", "high"])),
        select("model", OptionCategory::Model, "fast", &["fast", "slow"]),
    ];
    let patch = codeg_protocol::agent::SessionPatch {
        options: Some(options),
        ..Default::default()
    };
    driver
        .play(vec![FakeStep::Emit(AgentEvent::SessionPatch {
            patch: Box::new(patch),
        })])
        .await;
    rig.manager
        .bind_selection_conversation(&live.connection_id, row, None)
        .await
        .unwrap();
    let stored = conversation_service::get_selector_state(&db.conn, row)
        .await
        .unwrap()
        .expect("stored as it is bound");
    assert_eq!(stored.mode_id, None);
    assert_eq!(
        stored.config_values,
        BTreeMap::from([("model".to_string(), "fast".to_string())])
    );
    assert_eq!(
        stored.unchosen,
        BTreeMap::from([
            ("effort".to_string(), "low".to_string()),
            ("mode".to_string(), "build".to_string()),
        ])
    );
}

#[tokio::test]
async fn an_old_clients_mode_and_effort_are_set_natively() {
    let rig = Rig::new();
    let (live, driver) = rig.codex().await;
    rig.manager
        .set_mode_and_wait(&live.connection_id, "agent".into())
        .await
        .unwrap();
    rig.manager
        .set_config_option_and_wait(
            &live.connection_id,
            "reasoning_effort".into(),
            "high".into(),
        )
        .await
        .unwrap();
    let set: Vec<_> = driver
        .commands()
        .into_iter()
        .filter_map(|command| match command {
            FakeCommand::SetOption { id, value } => Some((id, value)),
            _ => None,
        })
        .collect();
    let string = |value: &str| OptionValue::String(value.to_string());
    assert_eq!(
        set,
        vec![
            ("mode".to_string(), string("auto-review")),
            ("effort".to_string(), string("high")),
        ]
    );
}

/// A Claude session opened on a file in the rig's home that holds one message,
/// "hello", with the history its connection starts from.
struct OnFile {
    rig: Rig,
    db: crate::db::AppDatabase,
    conversation_id: i32,
    file: PathBuf,
    live: Live,
}

impl OnFile {
    async fn open() -> Self {
        Self::open_moved(false).await
    }

    /// `back`: the conversation came back to the session from another agent,
    /// and "hello" is from before that. The transcript doesn't hold it: the
    /// session is a fork, with ids of its own, of the one that is shown there.
    async fn open_moved(back: bool) -> Self {
        let rig = Rig::new();
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, &rig.folder()).await;
        let conversation_id = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        rig.manager
            .install_history(db.conn.clone(), rig.home.path().join("data"));
        let project = rig.home.path().join("projects").join("-work");
        std::fs::create_dir_all(&project).unwrap();
        let file = project.join(format!("{SESSION}.jsonl"));
        std::fs::write(&file, "").unwrap();
        append(&file, &message("hello"));
        if back {
            let env = AgentEnv::with_overrides(&[("CLAUDE_CONFIG_DIR", rig.folder().as_str())]);
            let events = build_agent_parser(AgentType::ClaudeCode, &env)
                .read_events(SESSION, "s0")
                .unwrap();
            let left = last_item(&events).unwrap().as_str();
            let (claude, codex) = ("claude_code", "codex");
            committed_move(&db, conversation_id, 1, (claude, codex), None).await;
            committed_move(&db, conversation_id, 2, (codex, claude), Some(left)).await;
            // Where the connection's segment is looked up.
            rig.manager.install_selection_db(db.conn.clone());
        }
        let (live, _) = rig
            .spawn_for(AgentType::ClaudeCode, Some(SESSION), Some(conversation_id))
            .await;
        eventually("the file is watched", || {
            live.hosted.shell().native_file().is_some()
        })
        .await;
        Self {
            rig,
            db,
            conversation_id,
            file,
            live,
        }
    }

    /// The user messages the connection shows.
    fn shown(&self) -> Vec<String> {
        self.live.shown()
    }

    async fn delete_conversation(&self, deleted: bool) {
        delete_conversation(&self.db, self.conversation_id, deleted).await;
    }
}

/// While it is deleted, the history of the conversation can't be read.
async fn delete_conversation(db: &crate::db::AppDatabase, id: i32, deleted: bool) {
    conversation::ActiveModel {
        id: Set(id),
        deleted_at: Set(deleted.then(Utc::now)),
        ..Default::default()
    }
    .update(&db.conn)
    .await
    .unwrap();
}

/// The conversation went `from` one agent `to` the other: into a new session,
/// or back into one after its item `to_start`.
async fn committed_move(
    db: &crate::db::AppDatabase,
    conversation_id: i32,
    seq: i32,
    (from, to): (&str, &str),
    to_start: Option<&str>,
) {
    let method = match to_start {
        Some(_) => "resume_with_handoff",
        None => "fresh_with_handoff",
    };
    conversation_instance_move::ActiveModel {
        conversation_id: Set(conversation_id),
        seq: Set(seq),
        from_instance: Set(from.into()),
        to_instance: Set(to.into()),
        method: Set(method.into()),
        reason: Set("switched".into()),
        actor: Set("interactive".into()),
        status: Set(MoveStatus::Committed),
        to_start: Set(to_start.map(str::to_owned)),
        created_at: Set(Utc::now()),
        ..Default::default()
    }
    .insert(&db.conn)
    .await
    .unwrap();
}

/// The record of a user message.
fn message(text: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "user",
        "uuid": uuid::Uuid::new_v4().to_string(),
        "sessionId": SESSION,
        "cwd": "/work",
        "timestamp": "2026-12-24T08:00:00.000Z",
        "message": { "role": "user", "content": text },
    })
}

fn append(file: &std::path::Path, record: &serde_json::Value) {
    let written = std::fs::read_to_string(file).unwrap();
    std::fs::write(file, format!("{written}{record}\n")).unwrap();
}

#[tokio::test]
async fn a_message_written_by_another_program_restarts_the_session() {
    let on = OnFile::open().await;
    assert_eq!(on.shown(), ["hello"], "it starts with its history");
    on.live.hosted.reload_if_changed().await;
    assert_eq!(on.rig.factory.created(), 1, "nothing wrote to it");
    // A record of the CLI's own after the turn is nothing new.
    let title = serde_json::json!({
        "type": "ai-title",
        "sessionId": SESSION,
        "aiTitle": "a greeting",
    });
    append(&on.file, &title);
    on.live.hosted.reload_if_changed().await;
    assert_eq!(on.rig.factory.created(), 1, "no message is new");

    append(&on.file, &message("from the terminal"));
    on.live.hosted.reload_if_changed().await;
    assert_eq!(on.rig.factory.created(), 2, "the session was opened again");
    let driver = on.rig.factory.driver(1).await;
    assert!(
        matches!(&driver.commands()[1], FakeCommand::ResumeSession(resume) if resume.session_id == SESSION)
    );
    assert_eq!(on.shown(), ["hello", "from the terminal"]);
    on.live.hosted.reload_if_changed().await;
    assert_eq!(on.rig.factory.created(), 2, "and only once");
}

/// What the session holds from before the conversation came back to it is no
/// news, though the transcript doesn't know it.
#[tokio::test]
async fn a_session_come_back_to_is_looked_at_from_where_it_was_left() {
    let on = OnFile::open_moved(true).await;
    assert_eq!(on.live.hosted.segment(), "s2");
    let title = serde_json::json!({
        "type": "ai-title",
        "sessionId": SESSION,
        "aiTitle": "a greeting",
    });
    append(&on.file, &title);
    on.live.hosted.reload_if_changed().await;
    assert_eq!(on.rig.factory.created(), 1, "no message is new");
    assert_eq!(on.live.hosted.native_events().await, Some(Vec::new()));

    append(&on.file, &message("from the terminal"));
    on.live.hosted.reload_if_changed().await;
    assert_eq!(on.rig.factory.created(), 2, "the session was opened again");
    assert_eq!(on.shown(), ["from the terminal"]);
}

#[tokio::test]
async fn an_admitted_prompt_is_not_ended_by_a_reload() {
    let on = OnFile::open().await;
    append(&on.file, &message("from the terminal"));
    // As the send gate leaves it, before the loop started the turn.
    on.live.state.write().await.turn_in_flight = true;
    on.live.hosted.reload_if_changed().await;
    assert_eq!(on.rig.factory.created(), 1);

    on.live.state.write().await.turn_in_flight = false;
    {
        let _admitting = on.live.hosted.prompt_lock.lock().await;
        on.live.hosted.reload_if_free().await;
        assert_eq!(on.rig.factory.created(), 1, "nor one being admitted");
    }
    on.live.hosted.reload_if_free().await;
    assert_eq!(on.rig.factory.created(), 2);
}

/// A driver knows its session, not the connection that has it, and a session
/// needn't have Codeg's MCP server, which is told the connection.
#[tokio::test]
async fn a_session_leads_to_its_connection_and_what_waits_there() {
    let rig = Rig::new();
    let [session_id, other] = [0; 2].map(|_| uuid::Uuid::new_v4().to_string());
    let (live, _) = rig.spawn(AgentType::Codex, Some(&session_id)).await;
    let found = session_host::on_session(&session_id).expect("its connection");
    assert!(Arc::ptr_eq(&found, &live.hosted));
    assert!(session_host::on_session(&other).is_none());

    assert!(!found.is_busy().await);
    // As the send gate leaves it, before the loop started the turn.
    live.state.write().await.turn_in_flight = true;
    assert!(found.is_busy().await);
}

#[tokio::test]
async fn what_was_written_outside_is_shown_once_it_can_be_read() {
    let on = OnFile::open().await;
    append(&on.file, &message("from the terminal"));
    on.delete_conversation(true).await;
    on.live.hosted.reload_if_changed().await;
    assert_eq!(on.rig.factory.created(), 2, "the agent has it");
    assert_eq!(on.shown(), ["hello"], "the history can't be read");

    on.delete_conversation(false).await;
    on.live.hosted.reload_if_changed().await;
    assert_eq!(on.shown(), ["hello", "from the terminal"]);
    assert_eq!(on.rig.factory.created(), 2, "without another restart");
}

#[tokio::test]
async fn a_history_the_transcript_had_to_start_without_is_shown_once_it_can_be_read() {
    let on = OnFile::open().await;
    let before = &on.live.connection_id;
    on.rig.manager.disconnect(before).await.unwrap();
    ended_connection(before).await;

    on.delete_conversation(true).await;
    let (live, reused) = on
        .rig
        .spawn_for(AgentType::ClaudeCode, Some(SESSION), Some(on.conversation_id))
        .await;
    assert!(!reused);
    eventually("the file is watched", || lock(&live.hosted.watched).is_some()).await;
    live.hosted.reload_if_changed().await;
    assert!(live.shown().is_empty(), "the history can't be read");

    on.delete_conversation(false).await;
    live.hosted.reload_if_changed().await;
    assert_eq!(live.shown(), ["hello"]);
    assert_eq!(on.rig.factory.created(), 2, "the agent had it all along");
}

#[cfg(unix)]
#[tokio::test]
async fn a_changed_file_that_could_not_be_read_is_read_again() {
    use std::os::unix::fs::PermissionsExt;

    let on = OnFile::open().await;
    append(&on.file, &message("from the terminal"));
    let allow = |mode: u32| {
        std::fs::set_permissions(&on.file, std::fs::Permissions::from_mode(mode)).unwrap()
    };
    allow(0o000);
    if std::fs::File::open(&on.file).is_ok() {
        return; // root reads it all the same
    }
    on.live.hosted.reload_if_changed().await;
    assert_eq!(on.rig.factory.created(), 1);

    // The file itself is as it was noted then.
    allow(0o600);
    on.live.hosted.reload_if_changed().await;
    assert_eq!(on.rig.factory.created(), 2);
    assert_eq!(on.shown(), ["hello", "from the terminal"]);
}

/// OpenCode's database in the rig's home, with the session `ses_a`.
fn opencode_database(rig: &Rig) -> rusqlite::Connection {
    let data_dir = rig.home.path().join("opencode");
    std::fs::create_dir_all(&data_dir).unwrap();
    let store = rusqlite::Connection::open(data_dir.join("opencode.db")).unwrap();
    store
        .execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, \
             directory TEXT NOT NULL, title TEXT, time_created INTEGER NOT NULL, \
             time_updated INTEGER NOT NULL);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
             type TEXT NOT NULL, seq INTEGER NOT NULL, time_created INTEGER NOT NULL, \
             time_updated INTEGER NOT NULL, data TEXT NOT NULL);
             INSERT INTO session_v2 VALUES ('ses_a', NULL, '/work', 'A greeting', 1, 1);",
        )
        .unwrap();
    store
}

/// The user message `msg_<seq>` in that session.
fn opencode_message(store: &rusqlite::Connection, seq: i64, text: &str) {
    let data = serde_json::json!({ "text": text, "time": { "created": seq } });
    store
        .execute(
            "INSERT INTO session_message VALUES (?1, 'ses_a', 'user', ?2, ?2, ?2, ?3)",
            rusqlite::params![format!("msg_{seq}"), seq, data.to_string()],
        )
        .unwrap();
}

/// Nothing is new in the session: what was sent since is shown. The messages
/// before it are owed all the same.
#[tokio::test]
async fn opencodes_history_is_shown_once_it_can_be_read_though_nothing_is_new() {
    let rig = Rig::new();
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, &rig.folder()).await;
    let conversation_id = seed_conversation(&db, folder, AgentType::OpenCode).await;
    rig.manager
        .install_history(db.conn.clone(), rig.home.path().join("data"));
    let store = opencode_database(&rig);
    opencode_message(&store, 1, "hello");
    delete_conversation(&db, conversation_id, true).await;
    let (live, _) = rig
        .spawn_for(AgentType::OpenCode, Some("ses_a"), Some(conversation_id))
        .await;
    let driver = rig.factory.driver(0).await;
    rig.prompt(&live, "go on").await.unwrap();
    let turn = turn_of(&driver, 1).await;
    opencode_message(&store, 2, "go on");
    let message_id = "msg_2";
    let sent = history_id("s0", "ses_a", HistoryRef::Message { message_id });
    let sent = user_item(sent.as_str(), &turn.turn_id, "go on");
    driver.play(vec![FakeStep::Emit(sent)]).await;
    end(&driver, turn).await;
    settled(&live, 1).await;
    live.hosted.reload_if_changed().await;
    assert_eq!(live.shown(), ["go on"], "the history can't be read");

    delete_conversation(&db, conversation_id, false).await;
    live.hosted.reload_if_changed().await;
    assert_eq!(live.shown(), ["hello", "go on"]);
    assert_eq!(rig.factory.created(), 1, "the agent had it all along");
}

/// Codex lets no other program write to a session it has open, so there is no
/// file to watch.
#[tokio::test]
async fn codexs_history_is_shown_once_it_can_be_read() {
    let rig = Rig::new();
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, &rig.folder()).await;
    let conversation_id = seed_conversation(&db, folder, AgentType::Codex).await;
    rig.manager
        .install_history(db.conn.clone(), rig.home.path().join("data"));
    let day = rig.home.path().join("sessions").join("2026").join("12").join("24");
    std::fs::create_dir_all(&day).unwrap();
    let record = |kind: &str, payload: serde_json::Value| {
        let timestamp = "2026-12-24T08:00:00.000Z";
        serde_json::json!({ "timestamp": timestamp, "type": kind, "payload": payload }).to_string()
    };
    let rollout = [
        record("session_meta", serde_json::json!({ "id": SESSION, "cwd": "/work" })),
        record(
            "event_msg",
            serde_json::json!({ "type": "task_started", "turn_id": "turn-1" }),
        ),
        record(
            "event_msg",
            serde_json::json!({ "type": "user_message", "message": "hello" }),
        ),
    ];
    let file = day.join(format!("rollout-2026-12-24T08-00-00-{SESSION}.jsonl"));
    std::fs::write(file, rollout.join("\n")).unwrap();

    delete_conversation(&db, conversation_id, true).await;
    let (live, _) = rig
        .spawn_for(AgentType::Codex, Some(SESSION), Some(conversation_id))
        .await;
    live.hosted.reload_if_changed().await;
    assert!(live.shown().is_empty(), "the history can't be read");
    delete_conversation(&db, conversation_id, false).await;
    live.hosted.reload_if_changed().await;
    assert_eq!(live.shown(), ["hello"]);
    assert_eq!(rig.factory.created(), 1);
}

/// OpenCode reads the session from its database for every turn.
#[tokio::test]
async fn a_message_written_to_opencodes_database_is_shown_without_a_restart() {
    let rig = Rig::new();
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, &rig.folder()).await;
    let conversation_id = seed_conversation(&db, folder, AgentType::OpenCode).await;
    rig.manager
        .install_history(db.conn.clone(), rig.home.path().join("data"));
    let store = opencode_database(&rig);
    let write = |seq: i64, text: &str| opencode_message(&store, seq, text);
    write(1, "hello");
    let (live, _) = rig
        .spawn_for(AgentType::OpenCode, Some("ses_a"), Some(conversation_id))
        .await;
    assert_eq!(live.shown(), ["hello"], "it starts with its history");
    live.hosted.reload_if_changed().await;
    assert_eq!(live.shown(), ["hello"]);

    write(2, "from the terminal");
    live.state.write().await.turn_in_flight = true;
    live.hosted.reload_if_changed().await;
    assert_eq!(live.shown(), ["hello"], "not while a turn runs");
    live.state.write().await.turn_in_flight = false;
    live.hosted.reload_if_changed().await;
    assert_eq!(live.shown(), ["hello", "from the terminal"]);

    // An automation's turn has no message of a person's.
    let answer = serde_json::json!({
        "content": [{ "type": "text", "text": "All is well" }], "time": { "created": 3 },
    });
    store
        .execute(
            "INSERT INTO session_message VALUES ('msg_3', 'ses_a', 'assistant', 3, 3, 3, ?1)",
            [answer.to_string()],
        )
        .unwrap();
    live.hosted.reload_if_changed().await;
    let has_answer = live.hosted.shell().read_transcript(|transcript| {
        let mut bodies = transcript.items().map(|item| &item.body);
        bodies.any(|body| matches!(body, ItemBody::AssistantText { text } if text == "All is well"))
    });
    assert!(has_answer);
    assert_eq!(live.shown(), ["hello", "from the terminal"]);
    assert_eq!(rig.factory.created(), 1, "the agent has it already");
}

/// ZCode has the session in memory, with what was taken out in its app. The mark
/// names only what the last rewind went back to, which Codeg may not show.
#[tokio::test]
async fn a_session_rewound_in_zcodes_app_is_opened_again() {
    let rig = Rig::new();
    let folder = rig.home.path().join(".zcode/cli/db");
    std::fs::create_dir_all(&folder).unwrap();
    let store = rusqlite::Connection::open(folder.join("db.sqlite")).unwrap();
    store
        .execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT, \
             directory TEXT NOT NULL, title TEXT NOT NULL, revert TEXT, \
             time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
             time_created INTEGER NOT NULL, data TEXT NOT NULL, sequence INTEGER);
             INSERT INTO session VALUES ('sess_a', NULL, '/work', 'Hello', NULL, 1, 1);",
        )
        .unwrap();
    let write = |seq: i64| {
        store
            .execute(
                "INSERT INTO message VALUES (?1, 'sess_a', ?2, '{\"role\":\"user\"}', ?2)",
                rusqlite::params![format!("msg_{seq}"), seq],
            )
            .unwrap();
    };
    write(5);
    let (live, _) = rig.spawn(AgentType::ZCode, Some("sess_a")).await;
    let driver = rig.factory.driver(0).await;
    rig.prompt(&live, "hello").await.unwrap();
    let turn = turn_of(&driver, 1).await;
    let hello = user_item("s0:zcode:sess_a:msg_5", &turn.turn_id, "hello");
    driver.play(vec![FakeStep::Emit(hello)]).await;
    end(&driver, turn).await;
    settled(&live, 1).await;

    live.hosted.reload_if_changed().await;
    assert_eq!(rig.factory.created(), 1);
    // Another one was sent there, and taken back.
    write(7);
    let rewind = |kept: &[&str]| {
        let mark = serde_json::json!({
            "targetMessageID": "msg_7", "keptMessageIDs": kept,
            "branchCutAfterMessageID": "msg_7",
        });
        store
            .execute("UPDATE session SET revert = ?1", [mark.to_string()])
            .unwrap();
    };
    rewind(&["msg_5"]);
    live.hosted.reload_if_changed().await;
    assert_eq!(rig.factory.created(), 1, "Codeg has what is left");
    // The one before it was taken back first.
    rewind(&[]);
    live.hosted.reload_if_changed().await;
    assert_eq!(rig.factory.created(), 2);
}

#[tokio::test]
async fn a_changed_credential_restarts_the_idle_sessions_on_it() {
    let rig = Rig::new();
    let (live, driver) = rig.codex().await;
    rig.prompt(&live, "work").await.unwrap();
    let turn = turn_of(&driver, 1).await;
    let pool = CodexPool::new(PoolConfig::default());
    let binding = live.hosted.launch().credential_binding.clone();

    rig.manager
        .credentials_changed(&CredentialBinding::new("codex:someone-else"), &pool);
    rig.manager.credentials_changed(&binding, &pool);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(rig.factory.created(), 1, "not under a running turn");

    end(&driver, turn).await;
    settled(&live, 1).await;
    eventually("the session starts again", || rig.factory.created() == 2).await;
}

#[tokio::test]
async fn a_changed_credential_waits_for_a_prompt_being_admitted() {
    let rig = Rig::new();
    let (live, driver) = rig.codex().await;
    let pool = CodexPool::new(PoolConfig::default());
    let binding = live.hosted.launch().credential_binding.clone();
    let soon = std::time::Duration::from_millis(50);

    let admitting = live.hosted.prompt_lock.lock().await;
    assert!(
        tokio::time::timeout(soon, rig.prompt(&live, "too early"))
            .await
            .is_err(),
        "the manager admits prompts under the same lock"
    );
    rig.manager.credentials_changed(&binding, &pool);
    tokio::time::sleep(soon).await;
    assert_eq!(rig.factory.created(), 1, "not while one is admitted");
    // As the send gate leaves it, before the loop started the turn.
    live.state.write().await.turn_in_flight = true;
    drop(admitting);
    tokio::time::sleep(soon).await;
    assert_eq!(rig.factory.created(), 1, "nor before its turn starts");
    assert!(dispatches(&driver).is_empty());

    live.state.write().await.turn_in_flight = false;
    eventually("the session starts again", || rig.factory.created() == 2).await;
}

#[tokio::test]
async fn a_changed_credential_leaves_a_released_session_to_its_swap() {
    let rig = Rig::new();
    let (live, _driver) = rig.codex().await;
    let shell = live.hosted.shell();
    let released = shell
        .release_session(
            crate::driver::turn::SessionEnd::Continued,
            codeg_protocol::agent::CancelCause::Moved,
        )
        .await
        .expect("released");
    let pool = CodexPool::new(PoolConfig::default());
    let binding = live.hosted.launch().credential_binding.clone();
    rig.manager.credentials_changed(&binding, &pool);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(rig.factory.created(), 1, "the swap opens the next session");

    let previous = released.previous.expect("a session was open");
    shell.open_session(previous).await.expect("opened again");
    eventually("then it starts on the new credential", || {
        rig.factory.created() == 3
    })
    .await;
}

#[tokio::test]
async fn a_session_is_its_own_accounts_conversation() {
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, "/nonexistent/hosted-session").await;
    let default = AgentInstanceId::default_for(AgentType::Codex);
    let work = AgentInstanceId::new(AgentType::Codex, "work").unwrap();
    let on = |session: String, instance: Option<&AgentInstanceId>| {
        let instance = instance.map(ToString::to_string);
        let db = &db;
        async move {
            let id = seed_conversation(db, folder, AgentType::Codex).await;
            conversation::ActiveModel {
                id: Set(id),
                external_id: Set(Some(session)),
                agent_instance: Set(instance),
                ..Default::default()
            }
            .update(&db.conn)
            .await
            .unwrap();
            id
        }
    };
    let own = on(SESSION.to_string(), None).await;
    let copy = on(SESSION.to_string(), Some(&work)).await;
    // A session id that reads as another conversation's row id.
    let numeric = on(own.to_string(), Some(&work)).await;

    assert_eq!(conversation_of(&db.conn, &default, SESSION).await, Some(own));
    assert_eq!(conversation_of(&db.conn, &work, SESSION).await, Some(copy));
    let number = own.to_string();
    assert_eq!(conversation_of(&db.conn, &default, &number).await, None);
    assert_eq!(conversation_of(&db.conn, &work, &number).await, Some(numeric));
    let claude = AgentInstanceId::default_for(AgentType::ClaudeCode);
    assert_eq!(conversation_of(&db.conn, &claude, SESSION).await, None);

    conversation::ActiveModel {
        id: Set(own),
        deleted_at: Set(Some(Utc::now())),
        ..Default::default()
    }
    .update(&db.conn)
    .await
    .unwrap();
    assert_eq!(conversation_of(&db.conn, &default, SESSION).await, None);
}

#[tokio::test]
async fn the_segment_is_the_one_the_last_fresh_move_opened() {
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, "/nonexistent/hosted-segment").await;
    let row = seed_conversation(&db, folder, AgentType::Codex).await;
    let codex = AgentInstanceId::default_for(AgentType::Codex);
    let current = || current_segment(Some(&db.conn), Some(row), &codex);
    assert_eq!(current().await, "s0");
    for (seq, method) in [(1, "fresh_with_handoff"), (2, "resume_in_group")] {
        conversation_instance_move::ActiveModel {
            conversation_id: Set(row),
            seq: Set(seq),
            from_instance: Set("codex".into()),
            to_instance: Set("codex".into()),
            method: Set(method.into()),
            reason: Set("manual".into()),
            actor: Set("interactive".into()),
            status: Set(MoveStatus::Committed),
            created_at: Set(Utc::now()),
            ..Default::default()
        }
        .insert(&db.conn)
        .await
        .unwrap();
    }
    assert_eq!(current().await, "s1");
    assert_eq!(current_segment(None, Some(row), &codex).await, "s0");
}

#[test]
fn nobody_is_asked_to_trust_a_folder_in_a_run_nobody_watches() {
    let watched = SpawnSeed::default();
    for owner in ["main", "web", "chat_channel:telegram:1"] {
        assert_eq!(trust_policy(owner, &watched), TrustPolicy::Interactive);
    }
    for owner in [
        "automation",
        "work_task",
        "personal_agent",
        one_shot::OWNER_LABEL,
    ] {
        assert_eq!(
            trust_policy(owner, &watched),
            TrustPolicy::Unattended,
            "{owner}"
        );
    }
    let delegated = SpawnSeed {
        unattended: true,
        ..SpawnSeed::default()
    };
    assert_eq!(trust_policy("main", &delegated), TrustPolicy::Unattended);
    for policy in PermissionPolicy::ALL {
        let run = SpawnSeed::of_cli_run(RootSeed {
            tag: CliRunTag {
                run_id: "run".to_string(),
                policy,
                depth: 0,
            },
            output_schema: None,
            instance: AgentInstanceId::default_for(AgentType::ClaudeCode),
        });
        let asked = trust_policy(CLI_OWNER_LABEL, &run) == TrustPolicy::Interactive;
        assert_eq!(asked, policy == PermissionPolicy::Wait, "{policy:?}");
    }
}

#[test]
fn a_mode_saved_only_among_the_options_is_kept() {
    let options = |kind, mode: Option<&str>, saved: &[(&str, &str)]| -> Vec<(String, String)> {
        let saved = saved
            .iter()
            .map(|(id, value)| (id.to_string(), value.to_string()))
            .collect();
        initial_options(kind, mode.map(str::to_string), saved)
            .into_iter()
            .map(|option| match option.value {
                OptionValue::String(value) => (option.id, value),
                other => panic!("a string: {other:?}"),
            })
            .collect()
    };
    let pair = |id: &str, value: &str| (id.to_string(), value.to_string());
    let claude = AgentType::ClaudeCode;
    let saved = [("mode", "auto"), ("model", "fast")];
    for unnamed in [None, Some("")] {
        assert_eq!(
            options(claude, unnamed, &saved),
            vec![pair("mode", "auto"), pair("model", "fast")],
            "{unnamed:?}"
        );
    }
    assert_eq!(
        options(claude, Some("plan"), &saved),
        vec![pair("mode", "plan"), pair("model", "fast")],
        "a named mode wins"
    );
    assert_eq!(
        options(claude, None, &[("model", "fast")]),
        vec![pair("model", "fast")]
    );

    // What an old client sends, in the native drivers' ids.
    assert_eq!(
        options(AgentType::Codex, Some("agent"), &[("reasoning_effort", "high")]),
        vec![pair("mode", "auto-review"), pair("effort", "high")]
    );
    assert_eq!(
        options(AgentType::Pi, Some("high"), &[]),
        vec![pair("thought_level", "high")]
    );
}

#[tokio::test]
async fn the_limits_shown_are_those_of_the_launchs_account() {
    let rig = Rig::new();
    let (live, _driver) = rig.codex().await;
    let expected = rig.launch(AgentType::Codex).credential_binding;
    let shown = live.state.read().await.to_snapshot().usage_report_id;
    assert_eq!(shown.as_deref(), Some(expected.as_str()));
}

#[tokio::test]
async fn a_session_that_is_gone_shows_the_reload_banner() {
    let (state, emitter) = (
        crate::driver::shell::testing::session_state("conn-gone"),
        EventEmitter::Noop,
    );
    let mut events = state.read().await.in_process_stream().subscribe();
    let failed = |code: Option<&str>, message: &str| {
        let mut failure = Failure::new(FailureClass::Request, message);
        failure.native_code = code.map(str::to_string);
        HostError::Driver {
            op: "open_session",
            source: DriverError::failed(failure),
        }
    };
    let told = told_open_failure(
        failed(Some(SessionTarget::NOT_FOUND), "no rollout found"),
        Some(SESSION.to_string()),
        &state,
        &emitter,
    )
    .await;
    assert!(told.is_ok(), "told in the session's own banner");
    let payloads = payloads(&mut events);
    assert!(matches!(
        &payloads[0],
        AcpEvent::SessionLoadFailed { session_id, code, .. }
            if session_id == SESSION && code == "resource_not_found"
    ));
    assert!(!payloads
        .iter()
        .any(|event| matches!(event, AcpEvent::Error { .. })));

    // A failure that says nothing about the session is the connection's.
    let other = told_open_failure(
        failed(None, "something else"),
        Some(SESSION.to_string()),
        &state,
        &emitter,
    )
    .await;
    assert!(other.is_err());
}

#[test]
fn a_summary_s_option_keeps_the_mode_and_the_value_its_label_names() {
    let meta = |target_mode: Option<&str>, subject: Option<&str>| {
        let option = ApprovalOption {
            option_id: "go".to_owned(),
            label: "Yes".to_owned(),
            description: None,
            intent: None,
            target_mode: target_mode.map(str::to_owned),
            subject: subject.map(str::to_owned),
        };
        permission_option(&option).meta
    };
    assert_eq!(meta(None, None), None);
    assert_eq!(
        meta(None, Some("git push")),
        Some(serde_json::json!({ "subject": "git push" }))
    );
    assert_eq!(
        meta(Some("dontAsk"), Some("dontAsk")),
        Some(serde_json::json!({ "targetMode": "dontAsk", "subject": "dontAsk" }))
    );
}

#[test]
fn a_probe_lists_the_mode_twice_and_the_levels_with_the_models() {
    let mut effort = select("effort", OptionCategory::ThoughtLevel, "high", &["low", "high"]);
    effort.model_levels =
        BTreeMap::from([("fast".to_string(), vec!["low".to_string(), "high".to_string()])]);
    let snapshot = probe_snapshot(
        vec![
            select("mode", OptionCategory::Mode, "plan", &["plan", "build"]),
            select("model", OptionCategory::Model, "fast", &["fast", "slow"]),
            effort,
        ],
        vec![SlashCommand {
            name: "compact".to_string(),
            description: None,
            input_hint: None,
        }],
        &every_capability(),
    );
    assert_eq!(
        snapshot.modes.map(|modes| modes.current_mode_id).as_deref(),
        Some("plan")
    );
    let ids: Vec<_> = snapshot
        .config_options
        .iter()
        .map(|option| option.id.as_str())
        .collect();
    assert_eq!(ids, ["mode", "model", "effort"]);
    assert_eq!(snapshot.config_options[0].category.as_deref(), Some("mode"));
    let SessionConfigKindInfo::Select(model) = &snapshot.config_options[1].kind else {
        panic!("a select");
    };
    let levels = |index: usize| {
        model.options[index]
            .reasoning_efforts
            .as_ref()
            .map(|efforts| efforts.values.clone())
    };
    assert_eq!(levels(0), Some(vec!["low".to_string(), "high".to_string()]));
    assert_eq!(levels(1), None);
    assert_eq!(snapshot.available_commands[0].name, "compact");
}

#[test]
fn the_launch_environment_keeps_what_is_unset_out() {
    let mut resolved = launch();
    resolved.env_set.insert("KEEP".to_string(), "1".to_string());
    resolved.env_remove.push("GONE".to_string());
    let env = acp_spawn_env(&resolved);
    let process = process_launch(resolved, &env);
    assert_eq!(process.env_set.get("KEEP").map(String::as_str), Some("1"));
    assert!(!process.env_set.contains_key("GONE"));
    assert!(process.env_remove.contains(&"GONE".to_string()));
}

#[test]
fn a_claude_launch_given_another_credential_leaves_its_subscription() {
    let mut resolved = launch();
    resolved.instance = AgentInstanceId::default_for(AgentType::ClaudeCode);
    resolved.credential_binding = CredentialBinding::new("claude:fixture");
    let mut env = acp_spawn_env(&resolved);
    let same = process_launch(resolved.clone(), &env);
    assert_eq!(same.credential_binding, resolved.credential_binding);

    env.insert(
        "ANTHROPIC_CUSTOM_HEADERS".to_string(),
        "Authorization: Bearer fixture".to_string(),
    );
    let moved = process_launch(resolved, &env);
    let binding = moved.credential_binding.as_str();
    assert!(binding.starts_with("claude_code:"), "{binding}");
}
