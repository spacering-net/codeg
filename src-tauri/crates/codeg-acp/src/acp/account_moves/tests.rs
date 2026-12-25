//! Account moves on hosted connections (task E1): the engine, the relay, the
//! manager and the shell as they are, on FakeDriver, between accounts that
//! exist only here.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::AtomicUsize;
use std::sync::{Mutex, MutexGuard, PoisonError};

use codeg_protocol::agent::{
    AccountMode, ConfigOption, LimitHit, LimitKind, LimitScope, OptionApply, OptionCategory,
    OptionKind, ProviderBinding, StopReason, TurnId, TurnSummary, ValueSource,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, IntoActiveModel, QueryFilter, QueryOrder, Set};
use tokio::sync::Semaphore;

use super::*;
use crate::acp::ext_launch::LaunchPurpose;
use crate::acp::prompt_admission::PromptSource;
use crate::db::entities::conversation_instance_move;
use crate::db::service::agent_instance_service::{self, NewInstance};
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use crate::driver::fake::{FakeCall, FakeCommand, FakeDriver, FakeStep};
use crate::driver::shell::testing::{eventually, every_capability, launch, FakeFactory};
use crate::driver::{DriverError, TurnEnd};
use crate::drivers::codex::pool::{CodexPool, PoolConfig};
use crate::limit_relay::testing::{calm, default_instance, instance, model_choice, text, MODEL};
use crate::limit_relay::CONTINUATION_MESSAGE;

const SESSION: &str = "5d0f4c1e-0000-4000-8000-0000000000a1";
const OTHER_SESSION: &str = "5d0f4c1e-0000-4000-8000-0000000000a2";
/// The native session a move opens afresh.
const FRESH: &str = "5d0f4c1e-0000-4000-8000-0000000000f1";
/// What the second account calls the model.
const WORK_MODEL: &str = "opus-at-work";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn work() -> AgentInstanceId {
    instance("work")
}

/// The accounts: how each launches and the models it offers.
struct FakeAccounts {
    launches: Mutex<HashMap<AgentInstanceId, ResolvedLaunch>>,
    /// One permit lets one account say what it offers.
    asking: Semaphore,
    asked: AtomicUsize,
}

impl FakeAccounts {
    fn of(&self, instance: &AgentInstanceId) -> ResolvedLaunch {
        lock(&self.launches)[instance].clone()
    }

    fn change(&self, instance: &AgentInstanceId, change: impl FnOnce(&mut ResolvedLaunch)) {
        change(lock(&self.launches).get_mut(instance).unwrap());
    }

    /// Accounts don't say what they offer until [`Self::answer`].
    fn hold(&self) {
        self.asking.forget_permits(self.asking.available_permits());
    }

    fn answer(&self) {
        self.asking.add_permits(1);
    }
}

#[async_trait]
impl Accounts for FakeAccounts {
    async fn launch(
        &self,
        instance: &AgentInstanceId,
        _session_id: Option<&str>,
    ) -> Result<ResolvedLaunch, String> {
        Ok(self.of(instance))
    }

    async fn describe(&self, instance: &AgentInstanceId) -> Result<ResolvedLaunch, String> {
        Ok(self.of(instance))
    }

    fn readiness(&self, _instance: &AgentInstanceId) -> (AccountState, Option<String>) {
        (AccountState::Ready, None)
    }

    async fn ask_models(&self, _instance: &AgentInstanceId) -> Vec<ConfigChoice> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.asking.acquire().await.unwrap().forget();
        let value = WORK_MODEL.to_owned();
        vec![ConfigChoice {
            value,
            ..model_choice(Some(MODEL))
        }]
    }
}

/// A manager whose conversations move between Claude's default account and
/// `work`. Both keep their sessions in one folder until [`Rig::set_apart`].
struct Rig {
    manager: ConnectionManager,
    db: AppDatabase,
    folder: i32,
    factory: Arc<FakeFactory>,
    accounts: Arc<FakeAccounts>,
    moves: Arc<AccountMoves>,
    home: tempfile::TempDir,
}

struct Live {
    connection_id: String,
    hosted: Arc<Hosted>,
}

impl Live {
    /// `count` turns are over, and none runs.
    async fn settled(&self, count: u64) {
        eventually("the turn settles", || {
            let status = self.hosted.shell().turn_status();
            status.completed == count && status.open.is_none()
        })
        .await;
    }

    async fn settled_move(&self) {
        eventually("the move is settled", || !self.hosted.is_moving()).await;
    }

    fn turns(&self) -> Vec<TurnSummary> {
        self.hosted
            .shell()
            .read_transcript(|transcript| transcript.turns().cloned().collect())
    }

    fn items(&self) -> Vec<Item> {
        self.hosted.shell().read_transcript(|transcript| {
            transcript
                .items()
                .filter(|item| item.status != ItemStatus::Retracted)
                .cloned()
                .collect()
        })
    }

    /// The accounts of every divider shown.
    fn dividers(&self) -> Vec<(AgentInstanceId, AgentInstanceId)> {
        self.items()
            .into_iter()
            .filter_map(|item| match item.body {
                ItemBody::SegmentBoundary {
                    from_instance,
                    to_instance,
                    ..
                } => Some((from_instance, to_instance)),
                _ => None,
            })
            .collect()
    }

    /// The params of every notice `code`.
    fn notices(&self, code: NoticeCode) -> Vec<BTreeMap<String, String>> {
        self.items()
            .into_iter()
            .filter_map(|item| match item.body {
                ItemBody::Notice {
                    code: Some(told),
                    params,
                    ..
                } if told == code => Some(params),
                _ => None,
            })
            .collect()
    }
}

fn session_file(home: &Path, session: &str) -> PathBuf {
    home.join(format!("projects/-work-demo/{session}.jsonl"))
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A session file that holds one message of the user's.
fn write_session(home: &Path, session: &str, message: &str) {
    let line = serde_json::json!({
        "type": "user",
        "sessionId": session,
        "version": "2.1.0",
        "message": {"role": "user", "content": message}
    });
    write(&session_file(home, session), &format!("{line}\n"));
}

fn model_config() -> ConfigOption {
    ConfigOption {
        id: "model".to_owned(),
        name: "Model".to_owned(),
        description: None,
        category: OptionCategory::Model,
        kind: OptionKind::Select {
            value: Some("opus".to_owned()),
            choices: vec![model_choice(Some(MODEL))],
        },
        apply: OptionApply::Live,
        recommended: None,
        pending: None,
        value_source: ValueSource::Applied,
        disabled_reason: None,
        model_levels: BTreeMap::new(),
    }
}

impl Rig {
    async fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, &home.path().to_string_lossy()).await;
        let new = NewInstance {
            kind: AgentType::ClaudeCode,
            slug: "work".to_owned(),
            name: "Work".to_owned(),
            color: None,
            account_mode: AccountMode::SeparateFolder,
            home_dir: None,
            share_with: None,
            env: Default::default(),
        };
        agent_instance_service::create(&db.conn, new).await.unwrap();
        agent_instance_service::set_auto_switch_on_limit(&db.conn, true)
            .await
            .unwrap();

        // The evidence of a limit is kept by credential for the whole process:
        // each test has its own.
        let run = uuid::Uuid::new_v4();
        let mut launches = HashMap::new();
        for on in [default_instance(), work()] {
            let mut resolved = launch();
            resolved.credential_binding =
                CredentialBinding::from(format!("account-moves-test:{run}:{on}"));
            resolved.instance = on.clone();
            launches.insert(on, resolved);
        }
        let accounts = Arc::new(FakeAccounts {
            launches: Mutex::new(launches),
            asking: Semaphore::new(1_000),
            asked: AtomicUsize::new(0),
        });
        let manager = ConnectionManager::new();
        let factory = FakeFactory::new(every_capability());
        factory.offer(vec![model_config()]);
        let seam: Arc<dyn Accounts> = accounts.clone();
        let moves = AccountMoves::new(
            manager.clone_ref(),
            &db.conn,
            home.path().join("data"),
            EventEmitter::Noop,
            seam,
        );
        let rig = Self {
            manager,
            db,
            folder,
            factory,
            accounts,
            moves,
            home,
        };
        rig.keep_sessions_in(&default_instance(), "claude");
        rig.keep_sessions_in(&work(), "claude");
        rig
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn keep_sessions_in(&self, instance: &AgentInstanceId, name: &str) {
        let dir = self.dir(name);
        self.accounts.change(instance, |launch| {
            let var = "CLAUDE_CONFIG_DIR".to_owned();
            launch
                .env_set
                .insert(var.clone(), dir.to_string_lossy().into_owned());
            launch.home.insert(var, dir);
        });
    }

    /// `work` keeps its sessions in a folder of its own from now on, where
    /// another file is in the way of `session`: moving there starts fresh.
    fn set_apart(&self, session: &str) {
        self.keep_sessions_in(&work(), "claude-work");
        write_session(&self.dir("claude"), session, "fix the build");
        write(
            &session_file(&self.dir("claude-work"), session),
            "somebody else's\n",
        );
    }

    /// A conversation on the default account, its native session open.
    async fn open(&self, session: &str) -> (Live, i32) {
        let id = seed_conversation(&self.db, self.folder, AgentType::ClaudeCode).await;
        let mut row = self.row(id).await.into_active_model();
        row.external_id = Set(Some(session.to_owned()));
        row.update(&self.db.conn).await.unwrap();
        (self.connect(Some(session), Some(id)).await, id)
    }

    async fn connect(&self, session: Option<&str>, conversation_id: Option<i32>) -> Live {
        let outcome = self
            .manager
            .spawn_agent_seeded(
                LaunchPurpose::Session,
                default_instance(),
                Some(self.cwd()),
                session.map(str::to_owned),
                self.accounts.of(&default_instance()),
                "main".to_owned(),
                EventEmitter::Noop,
                Some("plan".to_owned()),
                BTreeMap::from([("model".to_owned(), "opus".to_owned())]),
                crate::acp::connection::SpawnSeed {
                    driver: Some(self.factory.clone()),
                    conversation_id,
                    ..Default::default()
                },
            )
            .await
            .expect("the connection starts");
        let hosted = hosted::of(&outcome.connection_id).expect("a driver hosts it");
        eventually("the session is open", || hosted.is_open()).await;
        Live {
            connection_id: outcome.connection_id,
            hosted,
        }
    }

    fn cwd(&self) -> String {
        self.home.path().to_string_lossy().into_owned()
    }

    async fn prompt(&self, live: &Live, message: &str) {
        self.manager
            .send_prompt(&live.connection_id, text(message), PromptSource::user())
            .await
            .expect("admitted");
    }

    async fn move_by_hand(&self, conversation_id: i32) -> MoveOutcome {
        let (conn, opts) = (&self.db.conn, MoveOpts::manual(false));
        moves::continue_under(conn, &*self.moves, conversation_id, &work(), opts)
            .await
            .expect("it moves")
    }

    async fn row(&self, id: i32) -> conversation::Model {
        conversation::Entity::find_by_id(id)
            .one(&self.db.conn)
            .await
            .unwrap()
            .unwrap()
    }

    /// How each move of the conversation ended.
    async fn moved(&self, id: i32) -> Vec<MoveStatus> {
        conversation_instance_move::Entity::find()
            .filter(conversation_instance_move::Column::ConversationId.eq(id))
            .order_by_asc(conversation_instance_move::Column::Seq)
            .all(&self.db.conn)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.status)
            .collect()
    }

    /// The connection holding `session` for `on`, as opening it again finds
    /// it.
    async fn holding(&self, on: &AgentInstanceId, session: &str) -> Option<String> {
        let cwd = PathBuf::from(self.cwd());
        self.manager
            .find_connection_for_reuse(on, Some(&cwd), Some(session))
            .await
    }

    /// The row, the manager's entry, the session view and what the connection
    /// runs on all say `on`, in the native session `session`.
    async fn agrees(&self, live: &Live, id: i32, on: &AgentInstanceId, session: &str) {
        let binding = self.accounts.of(on).credential_binding;
        let row = self.row(id).await;
        let stored = stored_instance(&row.agent_type, row.agent_instance.as_deref());
        assert_eq!(stored.as_ref(), Some(on), "the row");
        assert_eq!(row.external_id.as_deref(), Some(session), "the row");
        assert!(!live.hosted.is_moving());
        let runs_on = live.hosted.launch();
        assert_eq!(runs_on.instance, *on, "the connection");
        assert_eq!(runs_on.credential_binding, binding, "the connection");
        let shown = live.hosted.shell().read_transcript(|transcript| {
            let session = transcript.session();
            (session.instance.clone(), session.credential_binding.clone())
        });
        assert_eq!(shown, (Some(on.clone()), Some(binding)), "the session view");
        let holding = self.holding(on, session).await;
        assert_eq!(holding.as_ref(), Some(&live.connection_id), "the manager");
        let other = if on.is_default() {
            work()
        } else {
            default_instance()
        };
        assert_eq!(self.holding(&other, session).await, None, "the manager");
    }

    fn hit(&self, on: &AgentInstanceId) -> LimitHit {
        LimitHit {
            kind: LimitKind::Window,
            scope: LimitScope::Account,
            window_id: Some("five_hour".to_owned()),
            credential_binding: self.accounts.of(on).credential_binding,
            provider: usage_limits::evidence::ANTHROPIC.to_owned(),
        }
    }

    /// The failure of a turn that hit the limit of `on`.
    fn limit(&self, on: &AgentInstanceId) -> Failure {
        Failure {
            reset_at: Some(Utc::now() + chrono::Duration::days(2)),
            limit: Some(self.hit(on)),
            ..Failure::new(FailureClass::UsageLimit, "the limit is reached")
        }
    }

    /// `on` is at its limit already.
    fn exhaust(&self, on: &AgentInstanceId) {
        usage_limits::record_hit(
            &self.accounts.of(on).credential_binding,
            usage_limits::evidence::ANTHROPIC,
            self.hit(on),
            Some(Utc::now() + chrono::Duration::days(2)),
            None,
            &EventEmitter::Noop,
        );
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

/// The only prompt `driver` gets, once it has it.
async fn prompted(driver: &FakeDriver) -> Dispatch {
    eventually("the prompt reaches the driver", || !prompts(driver).is_empty()).await;
    let mut all = prompts(driver);
    assert_eq!(all.len(), 1);
    all.remove(0)
}

fn ended(turn: TurnRef, stop_reason: StopReason, failure: Option<Failure>) -> Vec<FakeStep> {
    vec![FakeStep::TurnEnded(TurnEnd {
        turn,
        stop_reason,
        failure,
    })]
}

async fn succeed(driver: &FakeDriver, turn: TurnRef) {
    driver.play(ended(turn, StopReason::EndTurn, None)).await;
}

fn item(id: &str, turn: Option<&TurnId>, body: ItemBody) -> FakeStep {
    FakeStep::Emit(AgentEvent::ItemUpsert {
        item: Item {
            id: ItemId::new(id),
            turn_id: turn.cloned(),
            parent_id: None,
            status: ItemStatus::Completed,
            at: None,
            body,
        },
    })
}

fn said(id: &str, message: &str) -> FakeStep {
    let body = ItemBody::UserMessage {
        source: UserMessageSource::Prompt,
        content: vec![UserBlock::Text {
            text: message.to_owned(),
        }],
        op_id: None,
    };
    item(id, None, body)
}

/// The native session `driver` resumed, and its options.
fn resumed(driver: &FakeDriver) -> Option<(String, Vec<(String, OptionValue)>)> {
    driver.commands().into_iter().find_map(|command| match command {
        FakeCommand::ResumeSession(resume) => {
            let options = resume.open.initial_options;
            let options = options.into_iter().map(|option| (option.id, option.value));
            Some((resume.session_id, options.collect()))
        }
        _ => None,
    })
}

/// The segment of the session `driver` opened afresh.
fn opened_segment(driver: &FakeDriver) -> Option<String> {
    driver.commands().into_iter().find_map(|command| match command {
        FakeCommand::NewSession(open) => Some(open.segment),
        _ => None,
    })
}

// ── On a usage limit ────────────────────────────────────────────────────

#[tokio::test]
async fn a_turn_goes_on_under_the_next_account_on_the_same_connection() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    let first = rig.factory.driver(0).await;
    first.push_outcome(DispatchOutcome::Rejected {
        failure: rig.limit(&default_instance()),
    });
    rig.prompt(&live, "fix it").await;

    let next = rig.factory.driver(1).await;
    let again = prompted(&next).await;
    let refused = prompted(&first).await;
    // It was not consumed: the same message, as the turn's next attempt.
    assert_eq!(again.input, refused.input);
    assert_eq!(again.turn.turn_id, refused.turn.turn_id);
    assert_eq!(again.turn.attempt, 2);
    assert!(first.commands().contains(&FakeCommand::Close));
    let (session, options) = resumed(&next).expect("resumed");
    assert_eq!(session, SESSION);
    let value = |value: &str| OptionValue::String(value.to_owned());
    assert!(options.contains(&("mode".to_owned(), value("plan"))));
    // Its own name for the same model.
    assert!(options.contains(&("model".to_owned(), value(WORK_MODEL))));
    rig.agrees(&live, id, &work(), SESSION).await;

    succeed(&next, again.turn).await;
    live.settled(1).await;
    let turns = live.turns();
    assert_eq!(turns.len(), 1, "one turn, whoever ran it");
    assert_eq!(turns[0].stop_reason, Some(StopReason::EndTurn));
    assert_eq!(turns[0].failure, None);
    assert_eq!(live.dividers(), [(default_instance(), work())]);
    assert_eq!(live.notices(NoticeCode::AccountSwitched).len(), 1);
    assert_eq!(rig.moved(id).await, [MoveStatus::Committed]);
}

#[tokio::test]
async fn a_turn_that_did_some_work_is_told_to_go_on() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    let first = rig.factory.driver(0).await;
    rig.prompt(&live, "fix it").await;
    let turn = prompted(&first).await.turn;
    let reply = ItemBody::AssistantText {
        text: "On it.".to_owned(),
    };
    first.play(vec![item("a1", Some(&turn.turn_id), reply)]).await;
    let limit = rig.limit(&default_instance());
    first
        .play(ended(turn.clone(), StopReason::Error, Some(limit)))
        .await;

    let next = rig.factory.driver(1).await;
    let again = prompted(&next).await;
    assert_eq!(again.input, text(CONTINUATION_MESSAGE));
    assert_eq!(again.turn.turn_id, turn.turn_id);
    rig.agrees(&live, id, &work(), SESSION).await;
}

#[tokio::test]
async fn an_account_that_does_not_open_leaves_everything_on_the_old_one() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    let first = rig.factory.driver(0).await;
    let limit = rig.limit(&default_instance());
    first.push_outcome(DispatchOutcome::Rejected {
        failure: limit.clone(),
    });
    rig.factory.prepare_next(|driver| {
        let failure = Failure::new(FailureClass::Transport, "it didn't start");
        driver.fail_next(FakeCall::ResumeSession, DriverError::failed(failure));
    });
    rig.prompt(&live, "fix it").await;

    live.settled(1).await;
    calm().await;
    // Back on what was let go of, with the turn's own failure, told once.
    assert_eq!(rig.factory.created(), 3);
    let back = rig.factory.driver(2).await;
    assert_eq!(resumed(&back).expect("resumed").0, SESSION);
    assert!(prompts(&back).is_empty());
    rig.agrees(&live, id, &default_instance(), SESSION).await;
    let turns = live.turns();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].failure, Some(limit));
    assert_eq!(live.hosted.shell().turn_status().completed, 1);
    let told = live.notices(NoticeCode::AccountNotSwitched);
    assert_eq!(told.len(), 1);
    assert_eq!(told[0]["reason"], "move_failed");
    assert!(live.dividers().is_empty());
    assert_eq!(rig.moved(id).await, [MoveStatus::RolledBack]);

    // And it takes the next message.
    rig.prompt(&live, "try again").await;
    assert_eq!(prompted(&back).await.input, text("try again"));
}

#[tokio::test]
async fn a_conversation_set_to_stay_ends_on_its_limit() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    let mut row = rig.row(id).await.into_active_model();
    row.instance_pinned = Set(true);
    row.update(&rig.db.conn).await.unwrap();
    let first = rig.factory.driver(0).await;
    let limit = rig.limit(&default_instance());
    first.push_outcome(DispatchOutcome::Rejected {
        failure: limit.clone(),
    });
    rig.prompt(&live, "fix it").await;

    live.settled(1).await;
    calm().await;
    assert_eq!(live.turns()[0].failure, Some(limit));
    assert_eq!(live.hosted.shell().turn_status().completed, 1);
    let told = live.notices(NoticeCode::AccountNotSwitched);
    assert_eq!(told[0]["reason"], "pinned");
    assert_eq!(rig.factory.created(), 1);
    assert!(rig.moved(id).await.is_empty());
}

#[tokio::test]
async fn two_conversations_that_fail_at_once_both_go_on_once() {
    let rig = Rig::new().await;
    let (one, first_id) = rig.open(SESSION).await;
    let (two, second_id) = rig.open(OTHER_SESSION).await;
    for index in 0..2 {
        let driver = rig.factory.driver(index).await;
        driver.push_outcome(DispatchOutcome::Rejected {
            failure: rig.limit(&default_instance()),
        });
    }
    tokio::join!(rig.prompt(&one, "one"), rig.prompt(&two, "two"));

    let (third, fourth) = (rig.factory.driver(2).await, rig.factory.driver(3).await);
    let mut went_out = Vec::new();
    for driver in [&third, &fourth] {
        let dispatch = prompted(driver).await;
        went_out.push((resumed(driver).expect("resumed").0, dispatch.input));
        succeed(driver, dispatch.turn).await;
    }
    went_out.sort_by(|a, b| a.0.cmp(&b.0));
    let sent = |session: &str, message: &str| (session.to_owned(), text(message));
    assert_eq!(went_out, [sent(SESSION, "one"), sent(OTHER_SESSION, "two")]);
    one.settled(1).await;
    two.settled(1).await;
    calm().await;
    assert_eq!(rig.factory.created(), 4);
    rig.agrees(&one, first_id, &work(), SESSION).await;
    rig.agrees(&two, second_id, &work(), OTHER_SESSION).await;
}

#[tokio::test]
async fn a_turn_stopped_while_an_account_is_looked_for_stays_stopped() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    rig.accounts.hold();
    let first = rig.factory.driver(0).await;
    first.push_outcome(DispatchOutcome::Rejected {
        failure: rig.limit(&default_instance()),
    });
    rig.prompt(&live, "fix it").await;
    eventually("the other account is asked", || {
        rig.accounts.asked.load(Ordering::SeqCst) == 1
    })
    .await;

    let stopped = rig.manager.cancel(&rig.db.conn, &live.connection_id).await;
    stopped.expect("the stop is taken");
    live.settled(1).await;
    rig.accounts.answer();
    calm().await;
    assert_eq!(live.turns()[0].stop_reason, Some(StopReason::Cancelled));
    assert_eq!(live.hosted.shell().turn_status().completed, 1);
    assert_eq!(rig.factory.created(), 1, "nothing moved");
    assert!(rig.moved(id).await.is_empty());
}

#[tokio::test]
async fn an_agent_that_exits_while_an_account_is_looked_for_is_not_brought_back() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    rig.accounts.hold();
    let first = rig.factory.driver(0).await;
    first.push_outcome(DispatchOutcome::Rejected {
        failure: rig.limit(&default_instance()),
    });
    rig.prompt(&live, "fix it").await;
    eventually("the other account is asked", || {
        rig.accounts.asked.load(Ordering::SeqCst) == 1
    })
    .await;

    first.exit(Failure::new(FailureClass::Transport, "claude went away"));
    let connection_id = live.connection_id.as_str();
    eventually("the connection ends", || hosted::of(connection_id).is_none()).await;
    rig.accounts.answer();
    calm().await;
    assert_eq!(live.hosted.shell().turn_status().completed, 1);
    assert_eq!(rig.factory.created(), 1);
    assert!(rig.moved(id).await.is_empty());
    assert_eq!(rig.row(id).await.agent_instance, None);
}

// ── By hand ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_move_from_the_menu_takes_the_connection_along() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    let before = rig.accounts.of(&default_instance()).credential_binding;

    let outcome = rig.move_by_hand(id).await;
    assert_eq!(outcome.method, MoveMethod::ResumeInGroup);
    assert!(!outcome.pending);
    rig.agrees(&live, id, &work(), SESSION).await;
    assert_eq!(live.dividers(), [(default_instance(), work())]);
    let next = rig.factory.driver(1).await;
    rig.prompt(&live, "go on").await;
    let sent = prompted(&next).await;
    assert_eq!(sent.input, text("go on"));
    succeed(&next, sent.turn).await;
    live.settled(1).await;

    // A changed credential is looked for where the session is now.
    let pool = CodexPool::new(PoolConfig::default());
    rig.manager.credentials_changed(&before, &pool);
    calm().await;
    assert_eq!(rig.factory.created(), 2, "not its account any more");
    let now = rig.accounts.of(&work()).credential_binding;
    rig.manager.credentials_changed(&now, &pool);
    eventually("it starts again", || rig.factory.created() == 3).await;
}

/// A conversation whose move to `work` opened a fresh session, which waits
/// for the next message.
async fn waiting(rig: &Rig) -> (Live, i32) {
    rig.set_apart(SESSION);
    let (live, id) = rig.open(SESSION).await;
    // Its file is noted first: one it doesn't know reads as written outside.
    eventually("its file is watched", || {
        live.hosted.shell().check_native_file() == Some(NativeFileCheck::Unchanged)
    })
    .await;
    let first = rig.factory.driver(0).await;
    first.play(vec![said("u1", "fix the build")]).await;
    rig.factory
        .prepare_next(|driver| driver.set_session_id(FRESH));
    let outcome = rig.move_by_hand(id).await;
    assert_eq!(outcome.method, MoveMethod::FreshWithHandoff);
    assert!(outcome.pending);
    (live, id)
}

#[tokio::test]
async fn a_fresh_session_takes_the_conversation_over_with_the_next_message() {
    let rig = Rig::new().await;
    let (live, id) = waiting(&rig).await;
    // The new session is open, and the conversation is still on the old one.
    let next = rig.factory.driver(1).await;
    assert_eq!(opened_segment(&next).as_deref(), Some("s1"));
    assert!(live.hosted.is_moving());
    assert_eq!(live.dividers(), [(default_instance(), work())]);
    let row = rig.row(id).await;
    assert_eq!(row.agent_instance, None);
    assert_eq!(row.external_id.as_deref(), Some(SESSION));
    assert!(hosted::moves_write(&live.connection_id, FRESH));
    let holding = rig.holding(&default_instance(), SESSION).await;
    assert_eq!(holding.as_ref(), Some(&live.connection_id));

    write_session(&rig.dir("claude-work"), FRESH, "and the tests");
    rig.prompt(&live, "and the tests").await;
    let sent = prompted(&next).await;
    assert_eq!(sent.input.len(), 2);
    let PromptInputBlock::Text { text: handoff } = &sent.input[0] else {
        panic!("the conversation so far comes first");
    };
    assert!(handoff.contains("User: fix the build"));
    assert_eq!(sent.input[1..], text("and the tests"));
    live.settled_move().await;
    rig.agrees(&live, id, &work(), FRESH).await;
    assert_eq!(rig.moved(id).await, [MoveStatus::Committed]);

    succeed(&next, sent.turn).await;
    live.settled(1).await;
    // From here on messages go out as they are. (The file held a message the
    // fake agent never showed.)
    let file = session_file(&rig.dir("claude-work"), FRESH);
    std::fs::remove_file(file).unwrap();
    rig.prompt(&live, "thanks").await;
    eventually("the next prompt goes out", || prompts(&next).len() == 2).await;
    assert_eq!(prompts(&next)[1].input, text("thanks"));
}

#[tokio::test]
async fn a_first_message_that_is_not_taken_leaves_the_conversation_where_it_was() {
    let rig = Rig::new().await;
    let (live, id) = waiting(&rig).await;
    let next = rig.factory.driver(1).await;
    next.push_outcome(DispatchOutcome::Rejected {
        failure: Failure::new(FailureClass::Request, "not now"),
    });
    rig.prompt(&live, "and the tests").await;

    live.settled(1).await;
    live.settled_move().await;
    rig.agrees(&live, id, &default_instance(), SESSION).await;
    assert_eq!(rig.moved(id).await, [MoveStatus::RolledBack]);
    assert!(live.dividers().is_empty(), "it didn't move");
    eventually("it is said", || {
        live.notices(NoticeCode::AccountNotSwitched).len() == 1
    })
    .await;
    let back = rig.factory.driver(2).await;
    assert_eq!(resumed(&back).expect("resumed").0, SESSION);
    assert!(prompts(&back).is_empty(), "nothing is sent twice unasked");
}

#[tokio::test]
async fn a_fresh_session_that_waits_goes_with_its_connection() {
    let rig = Rig::new().await;
    let (live, id) = waiting(&rig).await;
    rig.manager.disconnect(&live.connection_id).await.unwrap();
    for _ in 0..1000 {
        if rig.moved(id).await == [MoveStatus::RolledBack] {
            let row = rig.row(id).await;
            assert_eq!(row.agent_instance, None);
            assert_eq!(row.external_id.as_deref(), Some(SESSION));
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the move still waits");
}

#[tokio::test]
async fn a_new_session_on_the_same_account_takes_over_as_well() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    let first = rig.factory.driver(0).await;
    rig.prompt(&live, "fix it").await;
    let turn = prompted(&first).await.turn;
    let unreadable = Failure::new(FailureClass::Request, "invalid signature");
    first
        .play(ended(turn.clone(), StopReason::Error, Some(unreadable)))
        .await;
    live.settled(1).await;

    rig.factory
        .prepare_next(|driver| driver.set_session_id(FRESH));
    let on = default_instance();
    let outcome = moves::start_fresh(&rig.db.conn, &*rig.moves, id, &on, turn)
        .await
        .unwrap();
    assert!(outcome.pending);
    write_session(&rig.dir("claude"), FRESH, "fix it now");
    rig.prompt(&live, "fix it now").await;
    let next = rig.factory.driver(1).await;
    // Nothing of the conversation was shown yet: there is nothing to sum up.
    assert_eq!(prompted(&next).await.input, text("fix it now"));
    live.settled_move().await;
    rig.agrees(&live, id, &on, FRESH).await;
}

// ── Before a prompt ─────────────────────────────────────────────────────

#[tokio::test]
async fn a_prompt_to_an_account_at_its_limit_goes_to_the_next_one() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    rig.exhaust(&default_instance());
    rig.prompt(&live, "fix it").await;

    let next = rig.factory.driver(1).await;
    let sent = prompted(&next).await;
    assert_eq!(sent.input, text("fix it"));
    assert_eq!(sent.turn.attempt, 1);
    assert!(prompts(&*rig.factory.driver(0).await).is_empty());
    rig.agrees(&live, id, &work(), SESSION).await;
    assert_eq!(live.notices(NoticeCode::AccountSwitched).len(), 1);
}

#[tokio::test]
async fn a_new_chat_on_an_account_at_its_limit_starts_on_the_next_one() {
    let rig = Rig::new().await;
    let live = rig.connect(None, None).await;
    rig.exhaust(&default_instance());
    rig.prompt(&live, "hello").await;

    let next = rig.factory.driver(1).await;
    assert_eq!(prompted(&next).await.input, text("hello"));
    assert!(opened_segment(&next).is_some());
    assert!(prompts(&*rig.factory.driver(0).await).is_empty());
    assert_eq!(live.hosted.launch().instance, work());
    assert!(!live.hosted.is_moving());
    assert!(live.dividers().is_empty(), "there is nothing before it");
    assert_eq!(live.notices(NoticeCode::AccountSwitched).len(), 1);
}

// ── What an account is ──────────────────────────────────────────────────

#[test]
fn codex_says_its_provider_in_its_last_argument_for_it() {
    let provider = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        codex_model_provider(&args)
    };
    assert_eq!(provider(&["app-server"]), None);
    assert_eq!(
        provider(&["-c", "model_provider=\"first\"", "-c", "model_provider = 'codeg'"]),
        Some("codeg".to_owned())
    );
    assert_eq!(
        provider(&["--config=model_provider=\"codeg\""]),
        Some("codeg".to_owned())
    );
    assert_eq!(provider(&["-c", "model_providers.codeg.name=\"x\""]), None);
}

#[test]
fn evidence_is_kept_under_the_provider_the_driver_names() {
    let of = |kind: AgentType, provider: Option<&str>| {
        let mut resolved = launch();
        resolved.instance = AgentInstanceId::default_for(kind);
        resolved.provider_binding = provider.map(|provider| ProviderBinding {
            provider: provider.to_owned(),
            base_url: None,
        });
        resolved
    };
    let claude = of(AgentType::ClaudeCode, None);
    assert_eq!(evidence_provider(&claude, None, None), "anthropic");
    let gateway = of(AgentType::ClaudeCode, Some("gateway"));
    assert_eq!(evidence_provider(&gateway, None, None), "gateway");
    let codex = of(AgentType::Codex, None);
    assert_eq!(evidence_provider(&codex, None, None), "openai");
    // Pi's login holds several: the one asked about, else the model's.
    let pi = of(AgentType::Pi, None);
    let model = Some("openrouter/some/model");
    assert_eq!(evidence_provider(&pi, None, model), "openrouter");
    assert_eq!(evidence_provider(&pi, Some("zai"), model), "zai");
}

#[test]
fn a_session_opens_with_the_model_it_is_told() {
    let option = |id: &str, value: &str| InitialOption {
        id: id.to_owned(),
        value: OptionValue::String(value.to_owned()),
    };
    let had = vec![option("mode", "plan"), option("model", "opus")];
    assert_eq!(
        with_model(had.clone(), "model", Some("sonnet")),
        [option("mode", "plan"), option("model", "sonnet")]
    );
    assert_eq!(with_model(had, "model", None), [option("mode", "plan")]);
    assert_eq!(
        with_model(Vec::new(), "model", Some("sonnet")),
        [option("model", "sonnet")]
    );
}

/// A Codex account no argument routes runs on what its `config.toml` names,
/// whatever providers the launch defines.
#[test]
fn a_codex_account_its_file_routes_is_on_that_provider() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "model_provider = \"relay\"\n").unwrap();
    let mut account = launch();
    let home = home.path().to_path_buf();
    account.home = BTreeMap::from([("CODEX_HOME".to_owned(), home)]);
    let define = "model_providers.codeg-openai.name=\"OpenAI\"";
    account.args = vec!["-c".to_owned(), define.to_owned()];
    assert_eq!(session_provider(&account).as_deref(), Some("relay"));

    let pick = "model_provider=\"codeg-openai\"";
    account.args.extend(["-c".to_owned(), pick.to_owned()]);
    assert_eq!(session_provider(&account).as_deref(), Some("codeg-openai"));
}
