//! Changes of source on live connections: the engine, the switch, the stops,
//! the manager and the shell as they are, between sources whose launches exist
//! only here. The agents are FakeDrivers, or over ACP the scripted processes of
//! [`acp`]. What is looked at before a message is in [`before`], what clients
//! ask for in [`commands`], what goes to another agent in [`another_agent`],
//! what goes along whole to another folder in [`keep_all`], what is known of a
//! message whose answer got lost in [`delivery`], and what goes on by itself after
//! a restart in [`after_restart`].

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use codeg_protocol::agent::{
    AccountMode, BackgroundTaskKind, Carried, ConfigOption, CredentialBinding, LimitHit,
    LimitKind, LimitScope, MoveReason, OptionApply, OptionCategory, OptionKind, OutReason,
    PickReason, ProviderBinding, SourcePolicy, StopReason, TurnId, TurnSummary, UserBlock,
    UserMessageSource, ValueSource, WhenOut,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, IntoActiveModel, QueryFilter, QueryOrder, Set};

use super::*;
use crate::acp::prompt_admission::PromptSource;
use crate::db::entities::conversation_instance_move;
use crate::db::service::agent_instance_service::{InstancePatch, NewInstance};
use crate::db::service::agent_setting_service::{self, AgentDefaultInput};
use crate::db::service::conversation_source_service::NextSource;
use crate::db::test_helpers::{
    fresh_in_memory_db, own_conversation_ids, seed_conversation, seed_folder,
};
use crate::driver::fake::{FakeCall, FakeCommand, FakeDriver, FakeStep};
use crate::driver::shell::testing::{eventually, every_capability, launch, FakeFactory};
use crate::driver::{DriverError, TurnEnd};
use crate::drivers::codex::pool::{CodexPool, PoolConfig};
use crate::sources::stops::{LiveStops, Stops, CONTINUATION_MESSAGE};
use crate::sources::switch::{self, SwitchError, SwitchRequest, Switched};
use crate::sources::testing as sources;

mod acp;
mod after_restart;
mod another_agent;
mod before;
mod commands;
mod delivery;
mod keep_all;

const SESSION: &str = "5d0f4c1e-0000-4000-8000-0000000000a1";
/// The native session a move opens afresh, and one opened after that.
const FRESH: &str = "5d0f4c1e-0000-4000-8000-0000000000f1";
const FRESH_AGAIN: &str = "5d0f4c1e-0000-4000-8000-0000000000f2";
/// The model, what the first source calls it, and what every other one does.
const MODEL: &str = "claude-opus-5-5-20261101";
const OPUS: &str = "opus";
const OPUS_THERE: &str = "opus-at-work";
/// Another model of theirs.
const SMALL: &str = "small";

fn text(text: &str) -> Vec<PromptInputBlock> {
    vec![PromptInputBlock::Text {
        text: text.to_owned(),
    }]
}

/// Long enough for whatever would still happen.
async fn calm() {
    tokio::time::sleep(Duration::from_millis(60)).await;
}

#[tokio::test]
async fn what_comes_too_late_is_still_heard() {
    let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
    let late = || {
        let tell = tell.clone();
        move |said: &str| tell.send(said.to_owned()).unwrap()
    };
    let soon = within(Duration::from_secs(60), tokio::spawn(async { "soon" }), late()).await;
    assert_eq!(soon, Some("soon"));

    let (answer, answered) = tokio::sync::oneshot::channel();
    let asking = tokio::spawn(async move { answered.await.unwrap() });
    assert_eq!(within(Duration::from_millis(5), asking, late()).await, None);
    answer.send("later").unwrap();
    assert_eq!(told.recv().await.as_deref(), Some("later"));
    assert!(told.try_recv().is_err(), "what came in time isn't told again");
}

/// The variable that names the folder of an agent hosted natively here.
fn home_var(kind: AgentType) -> Option<&'static str> {
    match kind {
        AgentType::ClaudeCode => Some("CLAUDE_CONFIG_DIR"),
        AgentType::Codex => Some("CODEX_HOME"),
        _ => None,
    }
}

/// The sources: how each launches, where it leads and what it offers.
struct FakeAccounts {
    /// What runs an agent that is hosted natively.
    factory: Arc<FakeFactory>,
    /// What runs the other agents.
    agents: Arc<acp::Agents>,
    launches: Mutex<HashMap<AgentInstanceId, ResolvedLaunch>>,
    /// Those that can't start a session.
    blocked: Mutex<HashSet<AgentInstanceId>>,
    /// Those whose launch can't be put together any more.
    lost: Mutex<HashSet<AgentInstanceId>>,
    /// Where one leads that isn't here can't be told.
    routes: Mutex<HashMap<AgentInstanceId, LastRoute>>,
    offers: Vec<ConfigChoice>,
}

impl FakeAccounts {
    fn add(&self, on: &AgentInstanceId) {
        let mut resolved = launch();
        // What is known of an account is kept by its credential, for the whole
        // process.
        let own = uuid::Uuid::new_v4();
        resolved.credential_binding = CredentialBinding::new(format!("moves:{own}"));
        resolved.instance = on.clone();
        lock(&self.launches).insert(on.clone(), resolved);
    }

    fn all(&self) -> Vec<AgentInstanceId> {
        lock(&self.launches).keys().cloned().collect()
    }

    fn of(&self, on: &AgentInstanceId) -> ResolvedLaunch {
        lock(&self.launches)[on].clone()
    }

    fn change(&self, on: &AgentInstanceId, change: impl FnOnce(&mut ResolvedLaunch)) {
        change(lock(&self.launches).get_mut(on).unwrap());
    }

    fn leads_to(&self, on: &AgentInstanceId, route: LastRoute) {
        lock(&self.routes).insert(on.clone(), route);
    }
}

#[async_trait]
impl Accounts for FakeAccounts {
    async fn launch(
        &self,
        instance: &AgentInstanceId,
        _session_id: Option<&str>,
    ) -> Result<ResolvedLaunch, String> {
        if lock(&self.lost).contains(instance) {
            return Err(format!("{instance} is gone"));
        }
        Ok(self.of(instance))
    }

    async fn describe(&self, instance: &AgentInstanceId) -> Result<ResolvedLaunch, String> {
        Ok(self.of(instance))
    }

    fn readiness(&self, instance: &AgentInstanceId) -> Standing {
        if lock(&self.blocked).contains(instance) {
            Standing::Blocked
        } else {
            Standing::Ready
        }
    }

    async fn route(&self, instance: &AgentInstanceId) -> Option<LastRoute> {
        lock(&self.routes).get(instance).cloned()
    }

    async fn ask_models(&self, _instance: &AgentInstanceId) -> Vec<ConfigChoice> {
        self.offers.clone()
    }

    fn seed(&self, instance: &AgentInstanceId) -> SpawnSeed {
        let mut seed = SpawnSeed::default();
        if home_var(instance.kind()).is_some() {
            seed.driver = Some(self.factory.clone());
        } else {
            seed.scripted = Some(self.agents.scripted());
        }
        seed
    }
}

/// A manager whose conversations move between an agent's own settings and other
/// sources of it, `work` first. They keep their sessions in one folder until
/// [`Rig::set_apart`].
struct Rig {
    kind: AgentType,
    manager: ConnectionManager,
    db: AppDatabase,
    folder: i32,
    /// What runs an agent that is hosted natively.
    factory: Arc<FakeFactory>,
    /// What runs the other agents.
    agents: Arc<acp::Agents>,
    accounts: Arc<FakeAccounts>,
    moves: Arc<AccountMoves>,
    home: tempfile::TempDir,
}

struct Live {
    connection_id: String,
    host: Arc<SessionHost>,
}

impl Live {
    /// `count` turns are over, and none runs.
    async fn settled(&self, count: u64) {
        eventually("the turn settles", || {
            let status = self.host.shell().turn_status();
            status.completed == count && status.open.is_none()
        })
        .await;
    }

    async fn settled_move(&self) {
        eventually("the move is settled", || !self.host.is_moving()).await;
    }

    fn turns(&self) -> Vec<TurnSummary> {
        self.host
            .shell()
            .read_transcript(|transcript| transcript.turns().cloned().collect())
    }

    fn items(&self) -> Vec<Item> {
        self.host.shell().read_transcript(|transcript| {
            transcript
                .items()
                .filter(|item| item.status != ItemStatus::Retracted)
                .cloned()
                .collect()
        })
    }

    /// Every divider shown: from where, to where, and why.
    fn dividers(&self) -> Vec<(AgentInstanceId, AgentInstanceId, MoveReason)> {
        self.items()
            .into_iter()
            .filter_map(|item| match item.body {
                ItemBody::SegmentBoundary {
                    from_instance,
                    to_instance,
                    reason,
                    ..
                } => Some((from_instance, to_instance, reason)),
                _ => None,
            })
            .collect()
    }

    /// The messages of the user's shown.
    fn messages(&self) -> Vec<String> {
        messages_in(self.items())
    }

    /// Where it was said that the conversation didn't go.
    fn told_stays(&self) -> Vec<String> {
        self.items()
            .into_iter()
            .filter_map(|item| match item.body {
                ItemBody::Notice {
                    code: Some(NoticeCode::NotSwitched),
                    params,
                    ..
                } => params.get("to").cloned(),
                _ => None,
            })
            .collect()
    }
}

/// The messages of the user's among `items`.
fn messages_in(items: Vec<Item>) -> Vec<String> {
    items
        .into_iter()
        .filter_map(|item| match item.body {
            ItemBody::UserMessage { content, .. } => Some(content),
            _ => None,
        })
        .flatten()
        .filter_map(|block| match block {
            UserBlock::Text { text } => Some(text),
            _ => None,
        })
        .collect()
}

/// The file of `session` in a folder of `kind`'s.
fn session_file(kind: AgentType, home: &Path, session: &str) -> PathBuf {
    home.join(match kind {
        AgentType::Codex => {
            format!("sessions/2026/12/20/rollout-2026-12-20T09-00-00-{session}.jsonl")
        }
        _ => format!("projects/-work-demo/{session}.jsonl"),
    })
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A saved session that holds `message` of the user's, or nothing said yet.
fn saved_session(kind: AgentType, session: &str, message: Option<&str>) -> String {
    let at = "2026-12-20T09:00:00.000Z";
    let mut lines = Vec::new();
    if kind == AgentType::Codex {
        let meta = serde_json::json!({
            "id": session, "timestamp": at, "cwd": "/work/demo", "model_provider": "openai"
        });
        lines.push(serde_json::json!({
            "timestamp": at, "type": "session_meta", "payload": meta
        }));
        lines.extend(message.map(|message| {
            let said = serde_json::json!({"type": "user_message", "message": message});
            serde_json::json!({"timestamp": at, "type": "event_msg", "payload": said})
        }));
    } else {
        lines.push(match message {
            Some(message) => serde_json::json!({
                "type": "user",
                "sessionId": session,
                "version": "2.1.0",
                "message": {"role": "user", "content": message}
            }),
            None => serde_json::json!({
                "type": "mode", "sessionId": session, "version": "2.1.0"
            }),
        });
    }
    lines.iter().map(|line| format!("{line}\n")).collect()
}

/// The model a FakeDriver runs on, and what else it has.
fn model_config() -> ConfigOption {
    ConfigOption {
        id: "model".to_owned(),
        name: "Model".to_owned(),
        description: None,
        category: OptionCategory::Model,
        kind: OptionKind::Select {
            value: Some(OPUS.to_owned()),
            choices: vec![choice(OPUS, Some(MODEL), Some(200_000))],
        },
        apply: OptionApply::Live,
        recommended: None,
        pending: None,
        value_source: ValueSource::Applied,
        disabled_reason: None,
        model_levels: BTreeMap::new(),
    }
}

fn choice(value: &str, model_id: Option<&str>, window: Option<u64>) -> ConfigChoice {
    ConfigChoice {
        value: value.to_owned(),
        name: value.to_owned(),
        description: None,
        model_id: model_id.map(str::to_owned),
        context_window: window,
    }
}

impl Rig {
    async fn new() -> Self {
        Self::of(AgentType::ClaudeCode).await
    }

    async fn of(kind: AgentType) -> Self {
        let home = tempfile::tempdir().unwrap();
        let db = fresh_in_memory_db().await;
        own_conversation_ids(&db).await;
        let folder = seed_folder(&db, &home.path().to_string_lossy()).await;
        let listed = AgentDefaultInput {
            agent_type: kind,
            registry_id: kind.as_wire().into_owned(),
            default_sort_order: 0,
        };
        agent_setting_service::ensure_defaults(&db.conn, &[listed])
            .await
            .unwrap();
        // Whoever looks at the agent's own settings looks here.
        let env = home_var(kind).map(|var| {
            let dir = home.path().join("home").to_string_lossy().into_owned();
            serde_json::json!({ var: dir }).to_string()
        });
        agent_setting_service::update_preferences(&db.conn, kind, true, env)
            .await
            .unwrap();
        let offers = if home_var(kind).is_some() {
            vec![
                choice(OPUS_THERE, Some(MODEL), Some(200_000)),
                choice(SMALL, Some("claude-small"), Some(200_000)),
            ]
        } else {
            // All an ACP agent says of a model.
            ["sonnet", OPUS, "haiku"]
                .map(|model| choice(model, Some(model), None))
                .to_vec()
        };
        let factory = FakeFactory::new(every_capability());
        factory.offer(vec![model_config()]);
        let agents: Arc<acp::Agents> = Arc::default();
        let accounts = Arc::new(FakeAccounts {
            factory: Arc::clone(&factory),
            agents: Arc::clone(&agents),
            launches: Mutex::default(),
            blocked: Mutex::default(),
            lost: Mutex::default(),
            routes: Mutex::default(),
            offers,
        });
        let manager = ConnectionManager::new();
        let seam: Arc<dyn Accounts> = accounts.clone();
        let moves = AccountMoves::new(
            manager.clone_ref(),
            &db.conn,
            home.path().join("data"),
            EventEmitter::Noop,
            seam,
        );
        let rig = Self {
            kind,
            manager,
            db,
            folder,
            factory,
            agents,
            accounts,
            moves,
            home,
        };
        rig.accounts.add(&rig.here());
        rig.keep_sessions_in(&rig.here(), "home");
        if home_var(kind).is_some() {
            rig.add("work").await;
        } else {
            let login = NewInstance {
                account_mode: AccountMode::SameFolder,
                ..NewInstance::login(kind, "work")
            };
            agent_instance_service::create(&rig.db.conn, login)
                .await
                .unwrap();
            rig.accounts.add(&rig.there());
        }
        rig
    }

    /// Another source, last in the list, whose sessions are where the others'
    /// are.
    async fn add(&self, slug: &str) -> AgentInstanceId {
        let id = sources::add(&self.db, self.kind, slug).await;
        self.accounts.add(&id);
        self.keep_sessions_in(&id, "home");
        id
    }

    /// Another agent on its own settings, whose sessions are in a folder of
    /// their own.
    async fn another(&self, kind: AgentType) -> AgentInstanceId {
        let id = sources::own(&self.db, kind).await;
        let name = format!("home-{}", kind.as_wire());
        let env = home_var(kind).map(|var| {
            let dir = self.dir(&name).to_string_lossy().into_owned();
            serde_json::json!({ var: dir }).to_string()
        });
        agent_setting_service::update_preferences(&self.db.conn, kind, true, env)
            .await
            .unwrap();
        self.accounts.add(&id);
        self.keep_sessions_in(&id, &name);
        id
    }

    /// The agent's own settings.
    fn here(&self) -> AgentInstanceId {
        AgentInstanceId::default_for(self.kind)
    }

    /// `work`.
    fn there(&self) -> AgentInstanceId {
        AgentInstanceId::new(self.kind, "work").unwrap()
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn data_dir(&self) -> PathBuf {
        self.dir("data")
    }

    fn keep_sessions_in(&self, on: &AgentInstanceId, name: &str) {
        let Some(var) = home_var(on.kind()) else {
            return;
        };
        let dir = self.dir(name);
        self.accounts.change(on, |launch| {
            let value = dir.to_string_lossy().into_owned();
            launch.env_set.insert(var.to_owned(), value);
            launch.home.insert(var.to_owned(), dir);
        });
    }

    /// `work` keeps its sessions in a folder of its own from now on: a
    /// conversation that goes there, as `session` is to, starts afresh.
    fn set_apart(&self, session: &str) {
        self.keep_sessions_in(&self.there(), "home-work");
        self.save_in("home", session, Some("fix the build"));
    }

    /// The next source a conversation goes to doesn't start, neither in the
    /// session it has nor in a new one.
    fn next_source_fails(&self) {
        for call in [FakeCall::ResumeSession, FakeCall::NewSession] {
            self.factory.prepare_next(move |driver| fails(driver, call));
        }
    }

    /// `session` is saved in the folder `name`.
    fn save_in(&self, name: &str, session: &str, message: Option<&str>) {
        write(
            &session_file(self.kind, &self.dir(name), session),
            &saved_session(self.kind, session, message),
        );
    }

    /// What is done when a source stops working, and once it is back.
    async fn policy(&self, policy: SourcePolicy) {
        agent_instance_service::set_policy(&self.db.conn, self.kind, &policy)
            .await
            .unwrap();
    }

    async fn switches_by_itself(&self) {
        self.policy(SourcePolicy {
            when_out: WhenOut::SwitchInOrder,
            ..SourcePolicy::default()
        })
        .await;
    }

    /// "Use automatically" is off for `on`.
    async fn by_hand_only(&self, on: &AgentInstanceId) {
        let by_hand_only = InstancePatch {
            auto_use: Some(false),
            ..InstancePatch::default()
        };
        agent_instance_service::update(&self.db.conn, on, by_hand_only)
            .await
            .unwrap();
    }

    /// A conversation on the agent's own settings, its session open.
    async fn open(&self, session: &str) -> (Live, i32) {
        self.open_for(&self.here(), session).await
    }

    /// A conversation on `on`, its session open.
    async fn open_for(&self, on: &AgentInstanceId, session: &str) -> (Live, i32) {
        let id = self.saved(on, session).await;
        (self.connect(on, Some(session), Some(id)).await, id)
    }

    /// A conversation on `on` that nobody has open.
    async fn saved(&self, on: &AgentInstanceId, session: &str) -> i32 {
        let id = seed_conversation(&self.db, self.folder, self.kind).await;
        let mut row = self.row(id).await.into_active_model();
        row.external_id = Set(Some(session.to_owned()));
        row.agent_instance = Set((!on.is_default()).then(|| on.to_string()));
        row.update(&self.db.conn).await.unwrap();
        let file = session_file(self.kind, &self.dir("home"), session);
        if home_var(self.kind).is_some() && !file.exists() {
            self.save_in("home", session, None);
        }
        id
    }

    /// A connection whose session is open.
    async fn connect(
        &self,
        on: &AgentInstanceId,
        session: Option<&str>,
        conversation_id: Option<i32>,
    ) -> Live {
        let live = self.start(on, session, conversation_id).await;
        eventually("the session is open", || live.host.is_open()).await;
        live
    }

    async fn start(
        &self,
        on: &AgentInstanceId,
        session: Option<&str>,
        conversation_id: Option<i32>,
    ) -> Live {
        let seed = SpawnSeed {
            conversation_id,
            ..self.accounts.seed(on)
        };
        let outcome = self
            .manager
            .spawn_agent_seeded(
                LaunchPurpose::Session,
                on.clone(),
                Some(self.cwd()),
                session.map(str::to_owned),
                self.accounts.of(on),
                "main".to_owned(),
                EventEmitter::Noop,
                Some("plan".to_owned()),
                BTreeMap::from([(MODEL_OPTION.to_owned(), OPUS.to_owned())]),
                seed,
            )
            .await
            .expect("the connection starts");
        let host = session_host::of(&outcome.connection_id).expect("it is live");
        Live {
            connection_id: outcome.connection_id,
            host,
        }
    }

    /// Look at the ends of the connection's turns, as `stops::attach` does in
    /// the app.
    fn watch(&self, live: &Live) {
        let db = || AppDatabase {
            conn: self.db.conn.clone(),
        };
        let runtime = LiveStops::new(
            self.manager.clone_ref(),
            db(),
            self.data_dir(),
            EventEmitter::Noop,
        );
        let stops = Stops::new(db(), self.data_dir(), EventEmitter::Noop, Arc::new(runtime));
        stops.attach(&live.connection_id, live.host.shell().turns());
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

    /// Switch the conversation by hand, between turns.
    async fn switch(&self, id: i32, to: &AgentInstanceId) -> Switched {
        self.try_switch(SwitchRequest::new(id, to.clone(), PickReason::ByHand))
            .await
            .expect("it switches")
    }

    async fn try_switch(&self, request: SwitchRequest) -> Result<Switched, SwitchError> {
        switch::switch(&self.manager, request).await
    }

    async fn row(&self, id: i32) -> conversation::Model {
        self.moves.row(id).await.unwrap()
    }

    /// Why the conversation is on the source it is on.
    async fn reason(&self, id: i32) -> Option<PickReason> {
        let row = conversation_source_service::get(&self.db.conn, id).await;
        conversation_source_service::reason_of(&row.unwrap()?)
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
        assert_eq!(source_of(&row).as_ref(), Ok(on), "the row");
        assert_eq!(row.external_id.as_deref(), Some(session), "the row");
        assert!(!live.host.is_moving());
        let runs_on = live.host.launch();
        assert_eq!(runs_on.instance, *on, "the connection");
        assert_eq!(runs_on.credential_binding, binding, "the connection");
        let shown = live.host.shell().read_transcript(|transcript| {
            let session = transcript.session();
            (session.instance.clone(), session.credential_binding.clone())
        });
        assert_eq!(shown, (Some(on.clone()), Some(binding)), "the session view");
        for held in self.accounts.all() {
            let holding = self.holding(&held, session).await;
            let expected = (held == *on).then_some(&live.connection_id);
            assert_eq!(holding.as_ref(), expected, "the manager, for {held}");
        }
    }

    /// The failure of a turn that hit the limit of `on`.
    fn limit(&self, on: &AgentInstanceId) -> Failure {
        let launch = self.accounts.of(on);
        let hit = LimitHit {
            kind: LimitKind::Window,
            scope: LimitScope::Account,
            window_id: Some("five_hour".to_owned()),
            provider: evidence_provider(&launch, None, None),
            credential_binding: launch.credential_binding,
        };
        Failure {
            reset_at: Some(Utc::now() + chrono::Duration::days(2)),
            limit: Some(hit),
            ..Failure::new(FailureClass::UsageLimit, "the limit is reached")
        }
    }
}

/// `driver` doesn't do what `call` asks of it.
fn fails(driver: &FakeDriver, call: FakeCall) {
    let failure = Failure::new(FailureClass::Transport, "it didn't start");
    driver.fail_next(call, DriverError::failed(failure));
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

fn item(id: &str, turn: Option<&TurnId>, status: ItemStatus, body: ItemBody) -> FakeStep {
    FakeStep::Emit(AgentEvent::ItemUpsert {
        item: Item {
            id: ItemId::new(id),
            turn_id: turn.cloned(),
            parent_id: None,
            status,
            at: None,
            body,
        },
    })
}

/// A message of the user's.
fn said(id: &str, turn: Option<&TurnId>, message: &str) -> FakeStep {
    let body = ItemBody::UserMessage {
        source: UserMessageSource::Prompt,
        content: vec![UserBlock::Text {
            text: message.to_owned(),
        }],
        op_id: None,
    };
    item(id, turn, ItemStatus::Completed, body)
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
fn opened_afresh(driver: &FakeDriver) -> Option<String> {
    driver.commands().into_iter().find_map(|command| match command {
        FakeCommand::NewSession(open) => Some(open.segment),
        _ => None,
    })
}

/// The arguments that have Codex run on `provider`.
fn on_provider(provider: &str) -> Vec<String> {
    vec!["-c".to_owned(), format!("model_provider=\"{provider}\"")]
}

fn value(value: &str) -> OptionValue {
    OptionValue::String(value.to_owned())
}

/// The agent holds what the user said, and the shell knows its file: one it
/// doesn't know reads as written by someone else.
async fn is_watched(live: &Live) {
    eventually("its file is watched", || {
        live.host.shell().check_native_file() == Some(NativeFileCheck::Unchanged)
    })
    .await;
}

/// The agent of a connection's first session leaves something running. Returns
/// its name.
async fn works_beside(rig: &Rig, live: &Live) -> String {
    let name = "npm run dev";
    let task = ItemBody::BackgroundTask {
        task_id: "t1".to_owned(),
        kind: BackgroundTaskKind::Shell,
        name: name.to_owned(),
        description: None,
        can_stop: false,
        summary: None,
        output_path: None,
        tool_call: None,
        phase: None,
        current_agent: None,
        last_tool: None,
    };
    let first = rig.factory.driver(0).await;
    first.play(vec![item("t1", None, ItemStatus::InProgress, task)]).await;
    eventually("it is seen", || !live.host.background_tasks().is_empty()).await;
    name.to_owned()
}

// ── By hand ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_switch_takes_the_connection_along() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    let first = rig.factory.driver(0).await;
    let before = rig.accounts.of(&rig.here()).credential_binding;

    let switched = rig.switch(id, &rig.there()).await;
    assert_eq!(switched.carried, Carried::Native);
    rig.agrees(&live, id, &rig.there(), SESSION).await;
    assert_eq!(live.dividers(), [(rig.here(), rig.there(), MoveReason::Manual)]);
    assert_eq!(rig.reason(id).await, Some(PickReason::ByHand));
    assert!(first.commands().contains(&FakeCommand::Close));
    let next = rig.factory.driver(1).await;
    let (session, options) = resumed(&next).expect("resumed");
    assert_eq!(session, SESSION);
    assert!(options.contains(&("mode".to_owned(), value("plan"))));
    // Its own name for the same model.
    assert!(options.contains(&("model".to_owned(), value(OPUS_THERE))));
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
    let now = rig.accounts.of(&rig.there()).credential_binding;
    rig.manager.credentials_changed(&now, &pool);
    eventually("it starts again", || rig.factory.created() == 3).await;
}

#[tokio::test]
async fn a_switch_that_fails_leaves_everything_as_it_was() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    rig.next_source_fails();
    let request = SwitchRequest::new(id, rig.there(), PickReason::ByHand);
    let refused = rig.try_switch(request).await;
    let Err(SwitchError::Failed { message, sent, .. }) = refused else {
        panic!("{refused:?}");
    };
    assert!(message.contains("it didn't start"), "{message}");
    assert!(!sent);
    // Back on what was let go of.
    let back = rig.factory.driver(3).await;
    assert_eq!(resumed(&back).expect("resumed").0, SESSION);
    rig.agrees(&live, id, &rig.here(), SESSION).await;
    assert!(live.dividers().is_empty());
    assert_eq!(rig.reason(id).await, None);
    assert_eq!(rig.moved(id).await, [MoveStatus::RolledBack]);

    // And it takes the next message.
    rig.prompt(&live, "try again").await;
    assert_eq!(prompted(&back).await.input, text("try again"));
}

/// It was to go on in the session it has, and that doesn't open there.
#[tokio::test]
async fn a_session_that_does_not_open_there_gives_way_to_a_new_one() {
    let rig = Rig::new().await;
    rig.save_in("home", SESSION, Some("fix the build"));
    let (live, id) = rig.open(SESSION).await;
    is_watched(&live).await;
    let first = rig.factory.driver(0).await;
    first.play(vec![said("u1", None, "fix the build")]).await;
    rig.factory
        .prepare_next(|driver| fails(driver, FakeCall::ResumeSession));
    rig.factory
        .prepare_next(|driver| driver.set_session_id(FRESH));
    let switched = rig.switch(id, &rig.there()).await;
    assert_eq!(switched.carried, Carried::Recent);

    rig.prompt(&live, "and the tests").await;
    let next = rig.factory.driver(2).await;
    is_behind_handoff(&prompted(&next).await, "and the tests");
    live.settled_move().await;
    rig.agrees(&live, id, &rig.there(), FRESH).await;
    assert_eq!(rig.moved(id).await, [MoveStatus::Committed]);
    assert_eq!(live.dividers(), [(rig.here(), rig.there(), MoveReason::Manual)]);
}

/// Nobody agreed to another model than the one that was picked, nor to a new
/// session for its sake.
#[tokio::test]
async fn a_model_that_was_picked_is_the_one_it_starts_on() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    let on = |model: &str| SwitchRequest {
        model: Some(model.to_owned()),
        ..SwitchRequest::new(id, rig.there(), PickReason::ByHand)
    };
    rig.factory
        .prepare_next(|driver| driver.ignore_initial_option("model"));
    let refused = rig.try_switch(on(SMALL)).await;
    assert!(matches!(refused, Err(SwitchError::Failed { .. })), "{refused:?}");
    rig.agrees(&live, id, &rig.here(), SESSION).await;

    rig.try_switch(on(SMALL)).await.expect("it switches");
    rig.agrees(&live, id, &rig.there(), SESSION).await;
    let next = rig.factory.driver(3).await;
    let (_, options) = resumed(&next).expect("resumed");
    assert!(options.contains(&("model".to_owned(), value(SMALL))));
}

#[tokio::test]
async fn a_conversation_nobody_has_open_switches_too() {
    let rig = Rig::new().await;
    let id = rig.saved(&rig.here(), SESSION).await;
    let conn = &rig.db.conn;
    let saved = crate::models::ConversationSelection {
        config_values: BTreeMap::from([(MODEL_OPTION.to_owned(), OPUS_THERE.to_owned())]),
        ..Default::default()
    };
    conversation_service::set_selector_state(conn, id, &saved)
        .await
        .unwrap();

    let switched = rig.switch(id, &rig.there()).await;
    assert_eq!(switched.carried, Carried::Native);
    assert_eq!(switched.model.as_deref(), Some(OPUS_THERE));
    let row = rig.row(id).await;
    assert_eq!(source_of(&row), Ok(rig.there()));
    assert_eq!(row.external_id.as_deref(), Some(SESSION));
    assert_eq!(rig.reason(id).await, Some(PickReason::ByHand));
    assert_eq!(rig.factory.created(), 0, "whoever opens it starts it");
    let after = conversation_service::get_selector_state(conn, id).await.unwrap();
    assert_eq!(after, Some(saved));
}

/// It goes back to a session only when it is known where it left it: also right
/// after a switch inside that session.
#[tokio::test]
async fn a_switch_inside_a_session_leaves_its_end_where_it_is() {
    let rig = Rig::new().await;
    let id = rig.saved(&rig.here(), SESSION).await;
    let said = serde_json::json!({
        "type": "user",
        "uuid": "u1",
        "sessionId": SESSION,
        "version": "2.1.0",
        "timestamp": "2026-12-20T09:00:00.000Z",
        "message": {"role": "user", "content": "fix the build"}
    });
    write(
        &session_file(rig.kind, &rig.dir("home"), SESSION),
        &format!("{said}\n"),
    );
    let end = rig.moves.last_saved(id).await.expect("something is saved");
    let switched = rig.switch(id, &rig.there()).await;
    assert_eq!(switched.carried, Carried::Native);
    assert_eq!(rig.moves.last_saved(id).await, Some(end));
}

#[tokio::test]
async fn nothing_switches_while_a_turn_runs() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    rig.prompt(&live, "fix it").await;
    let turn = prompted(&*rig.factory.driver(0).await).await.turn;
    let request = SwitchRequest::new(id, rig.there(), PickReason::ByHand);
    let refused = rig.try_switch(request).await;
    assert_eq!(refused.unwrap_err(), SwitchError::TurnRunning);
    assert_eq!(rig.factory.created(), 1);
    assert_eq!(live.host.shell().turn_status().open.map(|open| open.turn), Some(turn));
}

#[tokio::test]
async fn background_work_is_stopped_only_when_that_was_asked_for() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    let tasks = vec![works_beside(&rig, &live).await];

    let request = SwitchRequest::new(id, rig.there(), PickReason::ByHand);
    let refused = rig.try_switch(request.clone()).await;
    assert_eq!(refused.unwrap_err(), SwitchError::Busy { tasks: tasks.clone() });
    rig.agrees(&live, id, &rig.here(), SESSION).await;

    let request = SwitchRequest {
        stop_background: true,
        ..request
    };
    let switched = rig.try_switch(request).await.expect("it switches");
    assert_eq!(switched.stopped_tasks, tasks);
    rig.agrees(&live, id, &rig.there(), SESSION).await;
    assert!(live.host.background_tasks().is_empty());
}

// ── In a fresh session ──────────────────────────────────────────────────

/// A conversation that is to go on with `work` in a new session, which waits
/// for the next message.
async fn waiting(rig: &Rig) -> (Live, i32) {
    rig.set_apart(SESSION);
    let (live, id) = rig.open(SESSION).await;
    is_watched(&live).await;
    let first = rig.factory.driver(0).await;
    first.play(vec![said("u1", None, "fix the build")]).await;
    rig.factory
        .prepare_next(|driver| driver.set_session_id(FRESH));
    let switched = rig.switch(id, &rig.there()).await;
    assert_eq!(switched.carried, Carried::Recent);
    assert!(live.host.is_moving());
    (live, id)
}

/// The conversation so far, told ahead of the message `sent` begins with.
fn told_so_far(sent: &Dispatch) -> &str {
    assert_eq!(sent.input.len(), 2, "{:?}", sent.input);
    let PromptInputBlock::Text { text } = &sent.input[0] else {
        panic!("the conversation so far comes first");
    };
    text
}

/// `message` went out behind what was said so far, "fix the build".
fn is_behind_handoff(sent: &Dispatch, message: &str) {
    let told = told_so_far(sent);
    assert!(told.contains("User: fix the build"), "{told}");
    assert_eq!(sent.input[1..], text(message));
}

#[tokio::test]
async fn a_fresh_session_takes_the_conversation_over_with_the_next_message() {
    let rig = Rig::new().await;
    let (live, id) = waiting(&rig).await;
    // The new session is open, and the conversation is still on the old one.
    let next = rig.factory.driver(1).await;
    assert_eq!(opened_afresh(&next).as_deref(), Some("s1"));
    assert_eq!(live.dividers(), [(rig.here(), rig.there(), MoveReason::Manual)]);
    let row = rig.row(id).await;
    assert_eq!(row.agent_instance, None);
    assert_eq!(row.external_id.as_deref(), Some(SESSION));
    assert!(hosted::moves_write(&live.connection_id, FRESH));
    // Who connects is told where the next message goes.
    let on = rig.manager.source_of(&live.connection_id).await;
    assert_eq!(on, Some(rig.there()));
    let runs = rig.manager.runs_on(&rig.db.conn, id).await;
    let runs = runs.expect("read").expect("its row");
    assert_eq!(runs.connection_id.as_ref(), Some(&live.connection_id));
    assert_eq!(runs.instance, rig.there());
    let holding = rig.holding(&rig.here(), SESSION).await;
    assert_eq!(holding.as_ref(), Some(&live.connection_id));

    rig.prompt(&live, "and the tests").await;
    let sent = prompted(&next).await;
    assert!(told_so_far(&sent).contains("User: fix the build"));
    assert_eq!(sent.input[1..], text("and the tests"));
    live.settled_move().await;
    rig.agrees(&live, id, &rig.there(), FRESH).await;
    assert_eq!(rig.moved(id).await, [MoveStatus::Committed]);

    succeed(&next, sent.turn).await;
    live.settled(1).await;
    // From here on messages go out as they are.
    rig.prompt(&live, "thanks").await;
    eventually("the next prompt goes out", || prompts(&next).len() == 2).await;
    assert_eq!(prompts(&next)[1].input, text("thanks"));
}

/// As with another agent: it goes on in the session it left there, told what
/// happened since.
#[tokio::test]
async fn back_in_the_folder_it_left_a_conversation_goes_on_in_its_session() {
    let rig = Rig::new().await;
    rig.set_apart(SESSION);
    let (live, id) = rig.open(SESSION).await;
    is_watched(&live).await;
    let saved = rig.moves.last_saved(id).await.expect("something is saved");
    let first = rig.factory.driver(0).await;
    first
        .play(vec![said(saved.as_str(), None, "fix the build")])
        .await;
    rig.factory
        .prepare_next(|driver| driver.set_session_id(FRESH));
    rig.switch(id, &rig.there()).await;
    rig.prompt(&live, "and the tests").await;
    let next = rig.factory.driver(1).await;
    let turn = prompted(&next).await.turn;
    live.settled_move().await;
    let answer = ItemBody::AssistantText {
        text: "The tests pass".to_owned(),
    };
    let answer = item("s1:a1", Some(&turn.turn_id), ItemStatus::Completed, answer);
    next.play(vec![answer]).await;
    succeed(&next, turn).await;
    live.settled(1).await;

    let back = rig.switch(id, &rig.here()).await;
    assert_eq!(back.carried, Carried::SinceThen);
    let again = rig.factory.driver(2).await;
    assert_eq!(resumed(&again).expect("resumed").0, SESSION);
    assert!(hosted::moves_write(&live.connection_id, SESSION));
    rig.prompt(&live, "and the docs").await;
    let sent = prompted(&again).await;
    let told = told_so_far(&sent);
    assert!(told.contains("The tests pass"), "{told}");
    assert!(!told.contains("fix the build"), "it knows that: {told}");
    assert_eq!(sent.input[1..], text("and the docs"));
    live.settled_move().await;
    rig.agrees(&live, id, &rig.here(), SESSION).await;
    assert_eq!(rig.moved(id).await, [MoveStatus::Committed; 2]);
    let went = [
        (rig.here(), rig.there(), MoveReason::Manual),
        (rig.there(), rig.here(), MoveReason::Manual),
    ];
    assert_eq!(live.dividers(), went);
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
    rig.agrees(&live, id, &rig.here(), SESSION).await;
    assert_eq!(rig.moved(id).await, [MoveStatus::RolledBack]);
    assert!(live.dividers().is_empty(), "it didn't go");
    let there = [rig.there().to_string()];
    eventually("it is said", || live.told_stays() == there).await;
    let back = rig.factory.driver(2).await;
    assert_eq!(resumed(&back).expect("resumed").0, SESSION);
    assert!(prompts(&back).is_empty(), "nothing is sent twice unasked");
}

/// Nothing was said there yet.
#[tokio::test]
async fn a_fresh_session_that_waits_is_let_go_of_on_the_way_back() {
    let rig = Rig::new().await;
    let (live, id) = waiting(&rig).await;
    let next = rig.moves.next(id).await;
    assert_eq!(next.map(|next| next.instance), Some(rig.there()));
    let back = rig.switch(id, &rig.here()).await;
    assert_eq!(back.carried, Carried::Native);
    rig.agrees(&live, id, &rig.here(), SESSION).await;
    assert!(live.dividers().is_empty());
    assert_eq!(rig.moved(id).await, [MoveStatus::RolledBack]);
    assert_eq!(rig.moves.next(id).await, None);
}

#[tokio::test]
async fn a_fresh_session_that_waits_goes_with_its_connection() {
    let rig = Rig::new().await;
    let (live, id) = waiting(&rig).await;
    rig.manager.disconnect(&live.connection_id).await.unwrap();
    is_taken_back(&rig, id).await;
}

/// The conversation's move is taken back: its row stays where it was.
async fn is_taken_back(rig: &Rig, id: i32) {
    for _ in 0..1000 {
        if rig.moved(id).await == [MoveStatus::RolledBack] {
            let row = rig.row(id).await;
            assert_eq!(row.agent_instance, None);
            assert_eq!(row.external_id.as_deref(), Some(SESSION));
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the move isn't taken back");
}

#[tokio::test]
async fn a_new_session_takes_over_on_the_same_source_as_well() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    let first = rig.factory.driver(0).await;
    rig.prompt(&live, "fix it").await;
    let turn = prompted(&first).await.turn;
    let unreadable = Failure::new(FailureClass::Request, "invalid signature");
    first.play(ended(turn, StopReason::Error, Some(unreadable))).await;
    live.settled(1).await;

    rig.factory
        .prepare_next(|driver| driver.set_session_id(FRESH));
    let switched = switch::carry_less(&rig.manager, id, None, None, None, false).await;
    let carried = switched.expect("it goes on").map(|switched| switched.carried);
    assert_eq!(carried, Some(Carried::Recent));
    assert!(live.host.is_moving());
    rig.prompt(&live, "fix it now").await;
    let next = rig.factory.driver(1).await;
    // Nothing of the conversation was shown yet: there is nothing to sum up.
    assert_eq!(prompted(&next).await.input, text("fix it now"));
    live.settled_move().await;
    rig.agrees(&live, id, &rig.here(), FRESH).await;
    // There is nothing else to try after that.
    let turn = prompted(&next).await.turn;
    succeed(&next, turn).await;
    live.settled(2).await;
    let less = switch::carry_less(&rig.manager, id, None, None, None, false).await;
    assert_eq!(less, Ok(None));
}

// ── A source that stops working ─────────────────────────────────────────

#[tokio::test]
async fn a_turn_goes_on_with_the_next_source_on_the_same_connection() {
    let rig = Rig::new().await;
    rig.switches_by_itself().await;
    let (live, id) = rig.open(SESSION).await;
    rig.watch(&live);
    let first = rig.factory.driver(0).await;
    first.push_outcome(DispatchOutcome::Rejected {
        failure: rig.limit(&rig.here()),
    });
    rig.prompt(&live, "fix it").await;

    let next = rig.factory.driver(1).await;
    let again = prompted(&next).await;
    let refused = prompted(&first).await;
    // It was not consumed: the same message, as the turn's next attempt.
    assert_eq!(again.input, refused.input);
    assert_eq!(again.turn.turn_id, refused.turn.turn_id);
    assert_eq!(again.turn.attempt, 2);
    assert_eq!(resumed(&next).expect("resumed").0, SESSION);
    rig.agrees(&live, id, &rig.there(), SESSION).await;

    succeed(&next, again.turn).await;
    live.settled(1).await;
    let turns = live.turns();
    assert_eq!(turns.len(), 1, "one turn, whoever ran it");
    assert_eq!(turns[0].stop_reason, Some(StopReason::EndTurn));
    assert_eq!(turns[0].failure, None);
    assert_eq!(live.dividers(), [(rig.here(), rig.there(), MoveReason::Switched)]);
    let because = OutReason::UsageLimit;
    let from = rig.here();
    assert_eq!(rig.reason(id).await, Some(PickReason::Switched { from, because }));
    assert_eq!(rig.moved(id).await, [MoveStatus::Committed]);
}

#[tokio::test]
async fn a_turn_that_did_some_work_is_told_to_go_on() {
    let rig = Rig::new().await;
    rig.switches_by_itself().await;
    let (live, id) = rig.open(SESSION).await;
    rig.watch(&live);
    let first = rig.factory.driver(0).await;
    rig.prompt(&live, "fix it").await;
    let turn = prompted(&first).await.turn;
    let reply = ItemBody::AssistantText {
        text: "On it.".to_owned(),
    };
    let reply = item("a1", Some(&turn.turn_id), ItemStatus::Completed, reply);
    first.play(vec![reply]).await;
    let limit = rig.limit(&rig.here());
    first
        .play(ended(turn.clone(), StopReason::Error, Some(limit)))
        .await;

    let next = rig.factory.driver(1).await;
    let again = prompted(&next).await;
    assert_eq!(again.input, text(CONTINUATION_MESSAGE));
    assert_eq!(again.turn.turn_id, turn.turn_id);
    rig.agrees(&live, id, &rig.there(), SESSION).await;
}

/// The new session gets the message nobody answered as its first one: it isn't
/// in what the session is told of the conversation too, and shows once.
#[tokio::test]
async fn a_message_nobody_answered_is_said_once_in_a_fresh_session() {
    let rig = Rig::new().await;
    rig.switches_by_itself().await;
    rig.set_apart(SESSION);
    let (live, id) = rig.open(SESSION).await;
    is_watched(&live).await;
    rig.watch(&live);
    let message = "and the tests";
    let first = rig.factory.driver(0).await;
    first.play(vec![said("u1", None, "fix the build")]).await;
    first.script(FakeCall::Prompt, vec![said("u2", None, message)]);
    first.push_outcome(DispatchOutcome::Rejected {
        failure: rig.limit(&rig.here()),
    });
    rig.factory.prepare_next(move |driver| {
        driver.set_session_id(FRESH);
        driver.script(FakeCall::Prompt, vec![said("u3", None, message)]);
    });
    rig.prompt(&live, message).await;

    let next = rig.factory.driver(1).await;
    let sent = prompted(&next).await;
    let so_far = told_so_far(&sent);
    assert!(so_far.contains("User: fix the build"), "{so_far}");
    assert!(!so_far.contains(message), "{so_far}");
    assert_eq!(sent.input[1..], text(message));
    eventually("it is over there", || !live.host.is_moving()).await;
    rig.agrees(&live, id, &rig.there(), FRESH).await;
    let shown = live.messages().into_iter().filter(|shown| shown == message);
    assert_eq!(shown.count(), 1);
}

/// The session opens there, and with the first message it turns out that what it
/// holds can't be read: the conversation starts over there, not back where it was.
#[tokio::test]
async fn a_conversation_that_is_refused_after_all_starts_over_there() {
    let rig = Rig::of(AgentType::Codex).await;
    let (live, id) = rig.open(SESSION).await;
    rig.watch(&live);
    let first = rig.factory.driver(0).await;
    first.play(vec![said("u1", None, "fix the build")]).await;
    rig.factory.prepare_next(|driver| {
        driver.push_outcome(DispatchOutcome::Rejected {
            failure: Failure {
                history_incompatible: true,
                ..Failure::new(FailureClass::Request, "invalid encrypted content")
            },
        });
    });
    let switched = rig.switch(id, &rig.there()).await;
    assert_eq!(switched.carried, Carried::Native);

    rig.factory
        .prepare_next(|driver| driver.set_session_id(FRESH));
    rig.prompt(&live, "and the tests").await;
    let over = rig.factory.driver(2).await;
    let sent = prompted(&over).await;
    is_behind_handoff(&sent, "and the tests");
    assert_eq!(opened_afresh(&over).as_deref(), Some("s2"));
    live.settled_move().await;
    rig.agrees(&live, id, &rig.there(), FRESH).await;
    assert_eq!(rig.moved(id).await, [MoveStatus::Committed; 2]);
    succeed(&over, sent.turn).await;
    live.settled(1).await;
    assert!(live.told_stays().is_empty());
    assert_eq!(live.turns().len(), 1);
}

// ── What a source is ──────────────────────────────────────────────────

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

/// OpenCode's own settings can have one model from two services, each with its
/// own bill: a conversation comes back to the one it was on, and where nobody
/// knows which that was, to neither.
#[test]
fn a_model_two_services_have_is_the_one_it_was_on() {
    let own = [
        choice("personal/m", Some("m"), None),
        choice("work/m", Some("m"), None),
        choice("work/n", Some("n"), None),
    ];
    let goes = |value: &str, left: Option<&str>, model: &str| {
        let model = ModelInUse {
            model_id: Some(model.to_owned()),
            context_window: None,
            by_id_only: true,
        };
        same_model(value, left, &model, &own)
    };
    let work = Some("work/m".to_owned());
    assert_eq!(goes("work/m", Some("personal/m"), "m"), work);
    assert_eq!(goes("codeg-1a/m", Some("work/m"), "m"), work);
    assert_eq!(goes("codeg-1a/m", None, "m"), None);
    // It was on another model there.
    assert_eq!(goes("codeg-1a/m", Some("work/n"), "m"), None);
    let only = Some("work/n".to_owned());
    assert_eq!(goes("codeg-1a/n", Some("work/m"), "n"), only);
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

/// An agent another one starts is let do as much without asking as the user lets
/// that one, as far as they picked it (`acp::collab`).
#[tokio::test]
async fn an_agent_started_by_another_may_do_no_more_than_that_one() {
    use AgentType::{CodeBuddy, Codex, Cursor, Pi};

    let rig = Rig::new().await;
    rig.manager.install_moves(Arc::clone(&rig.moves));
    let parent = rig.saved(&rig.here(), SESSION).await;
    let cases = [
        // The parent's mode, whether the user picked it, what each starts in.
        ("bypassPermissions", true, Some("full-access"), Some("bypassPermissions")),
        ("bypassPermissions", false, None, None),
        ("acceptEdits", true, Some("read-only"), Some("acceptEdits")),
        ("default", true, None, None),
    ];
    for (mode, picked, codex, code_buddy) in cases {
        let selection = crate::models::ConversationSelection {
            mode_id: Some(mode.to_owned()),
            picked_mode: picked.then(|| mode.to_owned()),
            ..Default::default()
        };
        conversation_service::set_selector_state(&rig.db.conn, parent, &selection)
            .await
            .unwrap();
        for (kind, starts_in) in [(Codex, codex), (CodeBuddy, code_buddy), (Pi, None)] {
            let like = switch::mode_like(&rig.manager, parent, kind, false).await;
            assert_eq!(like.as_deref(), starts_in, "{kind:?} as {mode}");
        }
        // The one that asks nothing is followed by those without a mode for it
        // too: Codeg allows what they ask about.
        let all = picked && mode == "bypassPermissions";
        for (kind, unasked) in [(Codex, false), (Pi, all), (Cursor, all)] {
            let allowed = switch::may_do_all(&rig.manager, parent, kind).await;
            assert_eq!(allowed, unasked, "{kind:?} as {mode}");
        }
    }
    // Before a later turn, one that took after it asks again too.
    let again = switch::mode_like(&rig.manager, parent, Codex, true).await;
    assert_eq!(again.as_deref(), Some("read-only"));
}
