//! The commands on an in-memory database, every folder inside the test's own:
//! never a real home, a CLI or the network.

use std::fs;
use std::sync::Arc;

use async_trait::async_trait;
use codeg_protocol::agent::{NewSessionRule, SignInInteraction, SignInPhase, WhenOut};
use sea_orm::sea_query::Expr;
use sea_orm::{ActiveModelTrait, Set};
use serde_json::json;
use tokio::sync::broadcast;

use super::*;
use crate::acp::connection::ConnectionCommand;
use crate::acp::types::ConnectionStatus;
use crate::agent_auth::hooks::ExecutableLocator;
use crate::agent_auth::ClientOrigin;
use crate::agents::resolver::managed_home_dir;
use crate::app_error::AppErrorCode;
use crate::commands::acp::with_shell;
use crate::commands::model_provider::model_provider_delete_impact_core;
use crate::db::entities::automation::{IsolationMode, TriggerKind};
use crate::db::entities::conversation_instance_move::MoveStatus;
use crate::db::entities::{
    assistant, automation, chat_channel, chat_channel_sender_context, conversation_instance_move,
    conversation_source, work_task_template,
};
use crate::db::service::agent_setting_service::{self, AgentDefaultInput};
use crate::db::service::app_metadata_service;
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use crate::driver::{AccountLogin, AuthReport, DriverError, LoginAttempt, LoginStart};
use crate::sources::SOURCES_CHANGED_EVENT;
use crate::terminal::manager::TerminalManager;
use crate::web::event_bridge::{WebEvent, WebEventBroadcaster};

fn id(raw: &str) -> AgentInstanceId {
    raw.parse().expect("a valid id")
}

/// `value` as the frontend sends it.
fn sent<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> T {
    serde_json::from_value(value).expect("the frontend's shape")
}

fn refused_as(error: &AppCommandError, code: AppErrorCode) -> bool {
    std::mem::discriminant(&error.code) == std::mem::discriminant(&code)
}

/// A CLI's home with a login, a config and a session in it.
fn fill_home(home: &Path) {
    fs::create_dir_all(home.join("sessions")).unwrap();
    fs::write(home.join("sessions").join("rollout.jsonl"), "{}\n").unwrap();
    fs::write(home.join("config.toml"), "model = \"mine\"\n").unwrap();
    fs::write(home.join("auth.json"), "login").unwrap();
}

fn has_login(home: &Path) -> bool {
    home.join("auth.json").exists()
}

/// Finds every CLI, none of which is run.
struct AllInstalled;

#[async_trait]
impl ExecutableLocator for AllInstalled {
    async fn locate(&self, instance: &AgentInstanceId) -> Option<PathBuf> {
        Some(Path::new("/fixture/bin").join(&*instance.kind().as_wire()))
    }
}

/// An in-app sign-in nobody finishes.
struct Unfinished;

#[async_trait]
impl AccountLogin for Unfinished {
    async fn begin(&self, _: &ResolvedLaunch, _: bool) -> Result<LoginStart, DriverError> {
        Ok(LoginStart {
            interaction: SignInInteraction::Unknown,
            attempt: Arc::new(Self),
        })
    }
}

#[async_trait]
impl LoginAttempt for Unfinished {
    async fn submit_code(&self, _: &str) -> Result<(), DriverError> {
        Ok(())
    }

    async fn wait(&self) -> Result<AuthReport, DriverError> {
        std::future::pending().await
    }

    async fn cancel(&self) {}
}

struct Fixture {
    db: AppDatabase,
    manager: ConnectionManager,
    sign_in: SignInService,
    emitter: EventEmitter,
    events: broadcast::Receiver<WebEvent>,
    data_dir: PathBuf,
    tmp: tempfile::TempDir,
}

impl Fixture {
    /// `kinds` turned on, the folder of each CLI inside the test's.
    async fn new(kinds: &[AgentType]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let db = fresh_in_memory_db().await;
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let events = broadcaster.subscribe();
        let sign_in = SignInService::with_locator(
            handle(&db),
            data_dir.clone(),
            TerminalManager::new(),
            EventEmitter::Noop,
            Arc::new(AllInstalled),
        );
        let fixture = Self {
            db,
            manager: ConnectionManager::new(),
            sign_in,
            emitter: EventEmitter::test_web_only(broadcaster),
            events,
            data_dir,
            tmp,
        };
        for kind in kinds {
            let home = fixture.own_home(*kind);
            fs::create_dir_all(&home).unwrap();
            fixture.turn_on(*kind, &home, &[]).await;
        }
        fixture
    }

    /// Where `kind`'s CLI keeps its own files here.
    fn own_home(&self, kind: AgentType) -> PathBuf {
        self.tmp.path().join(&*kind.as_wire())
    }

    /// `kind`'s settings row, its CLI's folder at `home`, with `env` beside.
    async fn turn_on(&self, kind: AgentType, home: &Path, env: &[(&str, &str)]) {
        agent_setting_service::ensure_defaults(
            &self.db.conn,
            &[AgentDefaultInput {
                agent_type: kind,
                registry_id: kind.as_wire().into_owned(),
                default_sort_order: 0,
            }],
        )
        .await
        .expect("the agent's row");
        let var = catalog::record(kind).expect("its record").home_vars[0][0].clone();
        let mut all = BTreeMap::from([(var, home.to_str().unwrap().to_owned())]);
        all.extend(
            env.iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
        );
        agent_setting_service::update_preferences(
            &self.db.conn,
            kind,
            true,
            Some(serde_json::to_string(&all).unwrap()),
        )
        .await
        .expect("the agent's env");
    }

    async fn put(&self, new: NewInstance) -> AgentInstanceId {
        agent_instance_service::create(&self.db.conn, new)
            .await
            .expect("added")
            .id
    }

    /// A login in a folder Codeg makes, which is there and filled.
    async fn login(&self, raw: &str) -> PathBuf {
        self.put(NewInstance::login(id(raw).kind(), id(raw).slug().unwrap()))
            .await;
        let home = self.made_home(raw);
        fill_home(&home);
        home
    }

    fn made_home(&self, raw: &str) -> PathBuf {
        managed_home_dir(&self.data_dir, &id(raw))
    }

    async fn provider(&self, name: &str, protocol: ProviderProtocol) -> model_provider::Model {
        model_provider_service::create_single(
            &self.db.conn,
            name,
            protocol,
            "https://gw.example/v1",
            "sk-gateway-a1b2",
        )
        .await
    }

    async fn row(&self, raw: &str) -> Option<agent_instance::Model> {
        agent_instance_service::get_row(&self.db.conn, &id(raw))
            .await
            .unwrap()
    }

    async fn is_removed(&self, raw: &str) -> bool {
        self.row(raw).await.expect("the row").removed_at.is_some()
    }

    /// The sources in `kind`'s list.
    async fn listed(&self, kind: AgentType) -> Vec<String> {
        agent_instance_service::list_rows(&self.db.conn, Some(kind), false)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.id)
            .collect()
    }

    async fn add_login(
        &self,
        input: serde_json::Value,
    ) -> Result<AgentInstanceId, AppCommandError> {
        source_add_login_core(&self.db, &self.sign_in, &self.data_dir, sent(input)).await
    }

    async fn update(
        &self,
        raw: &str,
        patch: serde_json::Value,
    ) -> Result<SourceSummary, AppCommandError> {
        source_update_core(&self.db, &self.emitter, id(raw), sent(patch)).await
    }

    async fn impact(&self, raw: &str) -> RemoveImpact {
        source_remove_impact_core(&self.db, &self.data_dir, id(raw))
            .await
            .expect("the impact")
    }

    async fn start_removing(
        &self,
        raw: &str,
        sign_out: bool,
    ) -> Result<Option<JoinHandle<()>>, AppCommandError> {
        remove_source(
            &self.db,
            &self.manager,
            &self.sign_in,
            &self.emitter,
            &self.data_dir,
            id(raw),
            sign_out,
            false,
        )
        .await
    }

    /// Removed, and whatever is left to do then done.
    async fn remove(&self, raw: &str) {
        let rest = self.start_removing(raw, false).await.expect("removed");
        if let Some(rest) = rest {
            rest.await.expect("done with it");
        }
    }

    /// A conversation of `kind` whose row says `on`.
    async fn conversation(&self, kind: AgentType, on: Option<&str>) -> i32 {
        let project = self.tmp.path().join("project");
        fs::create_dir_all(&project).unwrap();
        let folder = seed_folder(&self.db, project.to_str().unwrap()).await;
        let conversation_id = seed_conversation(&self.db, folder, kind).await;
        conversation::Entity::update_many()
            .col_expr(
                conversation::Column::AgentInstance,
                Expr::value(on.map(str::to_owned)),
            )
            .filter(conversation::Column::Id.eq(conversation_id))
            .exec(&self.db.conn)
            .await
            .expect("the conversation is on it");
        conversation_id
    }

    /// A session on `raw`, in the middle of a turn or not.
    async fn session(
        &self,
        name: &str,
        raw: &str,
        busy: bool,
    ) -> tokio::sync::mpsc::Receiver<ConnectionCommand> {
        let commands = self
            .manager
            .insert_test_connection_on(name, id(raw), None, EventEmitter::Noop)
            .await;
        if busy {
            self.status(name, ConnectionStatus::Prompting).await;
        }
        commands
    }

    async fn status(&self, name: &str, status: ConnectionStatus) {
        let state = {
            let connections = self.manager.connections.lock().await;
            Arc::clone(&connections.get(name).expect("the session").state)
        };
        state.write().await.status = status;
    }

    async fn is_open(&self, name: &str) -> bool {
        self.manager.connections.lock().await.contains_key(name)
    }

    /// The names in the trash.
    fn trashed(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(shadow_home::trash_dir(&self.data_dir)) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// The kinds the lists were told of since the last look.
    fn told(&mut self) -> Vec<String> {
        let mut kinds = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            if event.channel == SOURCES_CHANGED_EVENT {
                kinds.push(event.payload["kind"].as_str().unwrap().to_owned());
            }
        }
        kinds
    }
}

/// What `src/lib/api/sources.ts` sends: camelCase, what is optional left out,
/// and a `null` apart from an absent field.
#[test]
fn the_frontend_shapes_deserialize() {
    let login: AddLoginInput = sent(json!({ "kind": "codex" }));
    assert_eq!(login.kind, AgentType::Codex);
    assert!(login.account_mode.is_none() && login.home_dir.is_none() && login.env.is_empty());
    let login: AddLoginInput = sent(json!({
        "kind": "codex",
        "name": "Work",
        "accountMode": "share_history",
        "homeDir": "/work/codex",
        "shareWith": "codex@home",
        "env": { "HTTPS_PROXY": "http://proxy" },
    }));
    assert_eq!(login.account_mode, Some(AccountMode::ShareHistory));
    assert_eq!(login.share_with, Some(id("codex@home")));
    assert_eq!(login.home_dir.as_deref(), Some("/work/codex"));

    let provider: AddProviderInput = sent(json!({
        "providerId": 3,
        "targets": [{ "kind": "claude_code", "protocol": "anthropic_messages" }],
    }));
    assert_eq!(provider.provider_id, 3);
    assert_eq!(provider.targets[0].protocol, ProviderProtocol::AnthropicMessages);
    let built_in: AddBuiltInInput =
        sent(json!({ "kind": "pi", "nativeProvider": "openrouter" }));
    assert_eq!(built_in.native_provider, "openrouter");

    let nothing: UpdateSourceInput = sent(json!({}));
    assert!(nothing.color.is_none() && nothing.default_model.is_none());
    let patch: UpdateSourceInput = sent(json!({
        "color": null,
        "autoUse": false,
        "defaultModel": "opus",
        "fallbackModel": null,
        "provider": { "protocol": "openai_chat", "model": null },
    }));
    assert_eq!(patch.color, Some(None));
    assert_eq!(patch.auto_use, Some(false));
    assert_eq!(patch.default_model, Some(Some("opus".to_owned())));
    assert_eq!(patch.fallback_model, Some(None));
    let used = patch.provider.expect("how it talks to it");
    assert_eq!(used.protocol, ProviderProtocol::OpenaiChat);
    assert_eq!(used.model, None);
}

// ---------------------------------------------------------------------------
// Adding
// ---------------------------------------------------------------------------

#[test]
fn a_login_never_goes_where_one_is_replaced() {
    use AccountMode::{SameFolder, SeparateFolder, ShareHistory};
    let both: &[AccountMode] = &[ShareHistory, SeparateFolder];
    let shared: &[AccountMode] = &[ShareHistory];
    let taken = Err(FolderTaken::Something);
    for (room, modes, place) in [
        // Nothing is there: the terminal is signed in with it.
        (&Ok(Room::Own), both, Some(Place::Own)),
        (&Ok(Room::Own), &[], Some(Place::Own)),
        (&Ok(Room::Beside), both, Some(Place::Beside(SameFolder))),
        (&Ok(Room::Beside), &[], Some(Place::Beside(SameFolder))),
        (&taken, both, Some(Place::Beside(SeparateFolder))),
        (&taken, shared, Some(Place::Beside(ShareHistory))),
        // A kind with one login.
        (&taken, &[], None),
    ] {
        assert_eq!(place_of_login(room, modes), place, "{room:?} {modes:?}");
    }
}

/// The agent's own folder is chosen as such, or by its path, and is refused
/// once something is in it.
#[tokio::test]
async fn the_agents_own_folder_can_be_chosen_while_it_is_free() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    let home = f.own_home(AgentType::Codex);
    let chosen = json!({ "kind": "codex", "accountMode": "same_folder" });
    assert_eq!(f.add_login(chosen.clone()).await.unwrap(), id("codex"));
    let written = json!({ "kind": "codex", "homeDir": home.join(".") });
    assert_eq!(f.add_login(written.clone()).await.unwrap(), id("codex"));

    // Beside a provider of its settings it is a source of its own, without a
    // folder that is spelled out.
    let provider = "model_provider = \"gw\"\n[model_providers.gw]\nname = \"gw\"\n\
                    base_url = \"https://gw.example/v1\"\nexperimental_bearer_token = \"sk\"\n";
    fs::write(home.join("config.toml"), provider).unwrap();
    let beside = f.add_login(written.clone()).await.unwrap();
    let row = f.row(&beside.to_string()).await.expect("a row of its own");
    assert_eq!(row.account_mode.as_deref(), Some("same_folder"));
    assert_eq!(row.home_dir, None);
    signed_in(&f.db, &f.emitter, &beside).await.unwrap();
    // Its login is gone again: signing in brings the same source back.
    assert_eq!(f.add_login(chosen.clone()).await.unwrap(), beside);

    // Whose folder it is has to be clear.
    let both = json!({
        "kind": "codex",
        "accountMode": "same_folder",
        "shareWith": beside.to_string(),
    });
    let error = f.add_login(both).await.unwrap_err();
    assert!(refused_as(&error, AppErrorCode::InvalidInput), "{error:?}");

    fs::write(home.join("auth.json"), r#"{"OPENAI_API_KEY":"sk-own"}"#).unwrap();
    for input in [chosen, written] {
        let error = f.add_login(input).await.unwrap_err();
        assert!(refused_as(&error, AppErrorCode::AlreadyExists), "{error:?}");
        assert_eq!(
            error.i18n_key.as_deref(),
            Some("SourceSettings.errors.defaultTaken")
        );
    }
    let elsewhere = f.add_login(json!({ "kind": "codex" })).await.unwrap();
    let row = f.row(&elsewhere.to_string()).await.unwrap();
    assert_eq!(row.account_mode.as_deref(), Some("separate_folder"));
}

#[tokio::test]
async fn a_login_is_a_source_once_it_is_signed_in_to() {
    let mut f = Fixture::new(&[AgentType::Codex]).await;
    // Nothing is set up: the CLI's own folder, and no row for it.
    let own = f.add_login(json!({ "kind": "codex" })).await.unwrap();
    assert_eq!(own, id("codex"));
    assert!(f.row("codex").await.is_none());

    let auth = f.own_home(AgentType::Codex).join("auth.json");
    fs::write(auth, r#"{"tokens":{"access_token":"t"}}"#).unwrap();
    let work = f
        .add_login(json!({ "kind": "codex", "name": "Work" }))
        .await
        .unwrap();
    assert_eq!(work, id("codex@work"));
    let row = f.row("codex@work").await.unwrap();
    assert!(row.pending);
    assert_eq!(row.account_mode.as_deref(), Some("separate_folder"));
    assert!(f.listed(AgentType::Codex).await.is_empty());
    assert!(f.told().is_empty(), "nothing is in a list yet");

    // Looked at while it isn't being signed in to: found signed in all the same.
    found_signed_in(&f.db, &f.emitter, &work).await.unwrap();
    assert_eq!(f.listed(AgentType::Codex).await, ["codex@work"]);
    assert_eq!(f.told(), ["codex"]);

    // The next one, without a name, and finished by its sign-in.
    let next = f.add_login(json!({ "kind": "codex" })).await.unwrap();
    assert_eq!(next, id("codex@account"));
    signed_in(&f.db, &f.emitter, &next).await.unwrap();
    let row = f.row("codex@account").await.unwrap();
    assert!(row.auto_use, "the user signed in for it");
    assert_eq!(f.listed(AgentType::Codex).await, ["codex@work", "codex@account"]);
}

#[tokio::test]
async fn the_own_settings_are_a_source_when_signed_in_to_but_not_again_by_themselves() {
    let mut f = Fixture::new(&[AgentType::Codex]).await;
    let own = id("codex");
    found_signed_in(&f.db, &f.emitter, &own).await.unwrap();
    assert_eq!(f.listed(AgentType::Codex).await, ["codex"]);
    assert_eq!(f.told(), ["codex"]);
    f.remove("codex").await;
    f.told();

    // Removed by the user, they stay away until the user signs in to them.
    found_signed_in(&f.db, &f.emitter, &own).await.unwrap();
    assert!(f.listed(AgentType::Codex).await.is_empty());
    assert!(f.told().is_empty());
    signed_in(&f.db, &f.emitter, &own).await.unwrap();
    assert_eq!(f.listed(AgentType::Codex).await, ["codex"]);
    assert_eq!(f.told(), ["codex"]);

    // Or asks for what was found.
    f.remove("codex").await;
    let back = source_add_found_core(
        &f.db,
        &f.emitter,
        &f.data_dir,
        AgentType::Codex,
        FoundWhich::Own,
    )
    .await
    .expect("back");
    assert_eq!(back.id, own);
    assert!(back.auto_use, "the only one");
}

#[tokio::test]
async fn a_login_beside_a_key_is_added_once() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    let add = || {
        source_add_found_core(
            &f.db,
            &f.emitter,
            &f.data_dir,
            AgentType::Codex,
            FoundWhich::Login,
        )
    };
    let missing = add().await.unwrap_err();
    assert!(refused_as(&missing, AppErrorCode::NotFound), "{missing:?}");

    let home = f.own_home(AgentType::Codex);
    fs::write(
        home.join("config.toml"),
        "model_provider = \"relay\"\n\n[model_providers.relay]\n\
         base_url = \"https://relay.example/v1\"\nexperimental_bearer_token = \"sk-relay-a1b2\"\n",
    )
    .unwrap();
    fs::write(home.join("auth.json"), r#"{"tokens":{"access_token":"t"}}"#).unwrap();
    // Asked for twice at once.
    let (added, twice) = match tokio::join!(add(), add()) {
        (Ok(added), Err(twice)) | (Err(twice), Ok(added)) => (added, twice),
        both => panic!("one is the login beside it: {both:?}"),
    };
    assert_eq!(added.id, id("codex@account"));
    assert_eq!(added.account_mode, Some(AccountMode::SameFolder));
    assert!(refused_as(&twice, AppErrorCode::AlreadyExists), "{twice:?}");
}

/// A key only the login shell exports, which an agent that is signed in doesn't
/// run on, is a source of its own once it is asked for: with its address.
#[tokio::test]
async fn a_key_left_in_the_login_shell_is_added_with_its_address() {
    let (claude, grok) = (AgentType::ClaudeCode, AgentType::Grok);
    let f = Fixture::new(&[claude, grok]).await;
    let add = |kind: AgentType| {
        source_add_found_core(&f.db, &f.emitter, &f.data_dir, kind, FoundWhich::Key)
    };
    let login = r#"{"claudeAiOauth": {"accessToken": "tok"}}"#;
    fs::write(f.own_home(claude).join(".credentials.json"), login).unwrap();
    let login = r#"{"https://auth.x.ai::1": {"key": "tok", "email": "me@example.com"}}"#;
    fs::write(f.own_home(grok).join("auth.json"), login).unwrap();
    let missing = add(claude).await.unwrap_err();
    assert!(refused_as(&missing, AppErrorCode::NotFound), "{missing:?}");

    let shell = [
        ("ANTHROPIC_AUTH_TOKEN", "sk-shell-a1b2"),
        ("ANTHROPIC_BASE_URL", "https://gw.example"),
        ("XAI_API_KEY", "xai-shell-c3d4"),
        ("GROK_XAI_API_BASE_URL", "https://xai.example/v1"),
    ];
    with_shell(&shell, async {
        let added = add(claude).await.expect("a source");
        let used = added.provider.expect("a model provider");
        let row = model_provider_service::get_by_id(&f.db.conn, used.id).await;
        let row = row.unwrap().expect("its row");
        assert_eq!(row.api_key, "sk-shell-a1b2");
        let url = endpoint_url(&row, ProviderProtocol::AnthropicMessages);
        assert_eq!(url.as_deref(), Some("https://gw.example"));

        let added = add(grok).await.expect("a source");
        let env = agent_instance_service::env_of(&f.db.conn, &added.id).await.unwrap();
        let own: BTreeMap<_, _> = shell[2..].iter().copied().collect();
        assert!(env.iter().map(|(name, value)| (name.as_str(), value.as_str())).eq(own));
    })
    .await;
}

/// A kind with one login has it in its own folder, beside a key at most.
#[tokio::test]
async fn a_kind_with_one_login_takes_no_second() {
    let f = Fixture::new(&[]).await;
    let kind = AgentType::CodeBuddy;
    let home = f.own_home(kind);
    // Its login is below the user's home, not in its own.
    let users = (
        if cfg!(windows) { "USERPROFILE" } else { "HOME" },
        f.tmp.path().to_str().unwrap(),
    );
    f.turn_on(kind, &home, &[("CODEBUDDY_API_KEY", "ck-a1b2c3d4e5"), users])
        .await;
    let login = f.add_login(json!({ "kind": "code_buddy" })).await.unwrap();
    let row = f.row(&login.to_string()).await.unwrap();
    assert_eq!(row.account_mode.as_deref(), Some("same_folder"));
    signed_in(&f.db, &f.emitter, &login).await.unwrap();

    let second = f.add_login(json!({ "kind": "code_buddy" })).await.unwrap_err();
    assert!(refused_as(&second, AppErrorCode::InvalidInput), "{second:?}");
    let apart = f
        .add_login(json!({ "kind": "code_buddy", "accountMode": "separate_folder" }))
        .await
        .unwrap_err();
    assert!(refused_as(&apart, AppErrorCode::InvalidInput), "{apart:?}");

    let unknown = AddLoginInput {
        kind: AgentType::custom("nobody-knows-it").unwrap(),
        name: None,
        account_mode: None,
        home_dir: None,
        share_with: None,
        env: BTreeMap::new(),
    };
    let error = source_add_login_core(&f.db, &f.sign_in, &f.data_dir, unknown)
        .await
        .unwrap_err();
    assert!(refused_as(&error, AppErrorCode::InvalidInput), "{error:?}");
}

/// A folder left where a source's would go is another one's: it stays, and the
/// source gets another id.
#[tokio::test]
async fn a_left_over_folder_is_not_taken_over() {
    let f = Fixture::new(&[AgentType::Codex, AgentType::CodeBuddy, AgentType::OpenCode]).await;
    let left = f.made_home("codex@work");
    fill_home(&left);
    // An empty one is nobody's.
    fs::create_dir_all(f.made_home("codex@work-2")).unwrap();
    let work = json!({ "kind": "codex", "name": "Work", "accountMode": "separate_folder" });
    assert_eq!(f.add_login(work).await.unwrap(), id("codex@work-2"));
    assert!(has_login(&left));

    // Nor under the id of one that has its folder elsewhere, or none.
    let mine = f.tmp.path().join("mine");
    let named = json!({ "kind": "codex", "name": "Work", "homeDir": mine });
    // Its name became "Work 2", which has an id already.
    assert_eq!(f.add_login(named).await.unwrap(), id("codex@work-2-2"));
    for raw in ["codex@gateway", "code_buddy@key", "open_code@openrouter"] {
        fill_home(&f.made_home(raw));
    }
    let provider = f.provider("Gateway", ProviderProtocol::OpenaiResponses).await;
    let targets = json!([{ "kind": "codex", "protocol": "openai_responses" }]);
    let input = sent(json!({ "providerId": provider.id, "targets": targets }));
    let added = source_add_provider_core(&f.db, &f.emitter, &f.data_dir, input)
        .await
        .unwrap();
    assert_eq!(added[0].id, id("codex@gateway-2"));
    let env = json!({ "CODEBUDDY_API_KEY": "ck-a1b2c3d4e5" });
    let input = sent(json!({ "kind": "code_buddy", "env": env }));
    let added = source_add_key_core(&f.db, &f.emitter, &f.data_dir, input).await;
    assert_eq!(added.unwrap().id, id("code_buddy@key-2"));
    let input = sent(json!({ "kind": "open_code", "nativeProvider": "openrouter" }));
    let added = source_add_built_in_core(&f.db, &f.emitter, &f.data_dir, input).await;
    assert_eq!(added.unwrap().id, id("open_code@openrouter-2"));
}

#[tokio::test]
async fn a_login_given_up_leaves_nothing() {
    let mut f = Fixture::new(&[AgentType::Codex]).await;
    let apart = json!({ "kind": "codex", "accountMode": "separate_folder" });
    let given_up = f.add_login(apart.clone()).await.unwrap();
    let home = f.made_home("codex@account");
    fill_home(&home);
    f.login("codex@there").await;
    let cancel = |id: AgentInstanceId| {
        let (db, data_dir) = (&f.db, &f.data_dir);
        async move { super::given_up(db, &EventEmitter::Noop, data_dir, &id, &|| true).await }
    };

    cancel(given_up.clone()).await;
    assert!(f.row("codex@account").await.is_none());
    assert!(!home.exists());
    let trashed = f.trashed();
    assert_eq!(trashed.len(), 1, "{trashed:?}");
    assert!(!has_login(&shadow_home::trash_dir(&f.data_dir).join(&trashed[0])));

    // One that is a source, the own settings, and one that is gone: nothing.
    for other in [given_up, id("codex@there"), id("codex")] {
        cancel(other).await;
    }
    assert_eq!(f.listed(AgentType::Codex).await, ["codex@there"]);

    // A folder the user named is the user's.
    let mine = f.tmp.path().join("mine");
    fill_home(&mine);
    let named = f
        .add_login(json!({ "kind": "codex", "name": "Mine", "homeDir": mine }))
        .await
        .unwrap();
    cancel(named).await;
    assert!(has_login(&mine));
    assert!(f.told().is_empty());
}

/// A sign-in starts in a folder that is there, and one given up before
/// anything came of it leaves none, in the trash neither.
#[tokio::test]
async fn a_sign_in_has_its_folder_and_an_empty_one_just_goes() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    let apart = json!({ "kind": "codex", "accountMode": "separate_folder" });
    let added = f.add_login(apart).await.unwrap();
    let home = f.made_home(&added.to_string());
    assert!(!home.exists(), "nothing runs in it yet");

    f.sign_in.register(AgentType::Codex, Arc::new(Unfinished));
    f.sign_in
        .start(added.clone(), None, ClientOrigin::Desktop)
        .await
        .expect("begun");
    assert!(home.is_dir());

    f.sign_in.cancel_and_wait(&added).await;
    assert!(f.row(&added.to_string()).await.is_none(), "its end clears it up");
    assert!(!home.exists());
    assert!(f.trashed().is_empty());
}

/// A login that is still being added goes on without its page: whoever adds one
/// in the same folder gets that sign-in, and one that is over leaves it.
#[tokio::test]
async fn a_second_login_in_a_folder_joins_the_first() {
    let mut f = Fixture::new(&[AgentType::Codex, AgentType::Pi]).await;
    let mine = f.tmp.path().join("mine");
    fill_home(&mine);
    let add = |name: &str| json!({ "kind": "codex", "name": name, "homeDir": mine });
    f.sign_in.register(AgentType::Codex, Arc::new(Unfinished));
    let begin = |input: serde_json::Value| {
        let (db, sign_in, data_dir, emitter) = (&f.db, &f.sign_in, &f.data_dir, &f.emitter);
        async move {
            let origin = ClientOrigin::Desktop;
            source_sign_in_core(db, sign_in, data_dir, emitter, sent(input), None, origin).await
        }
    };
    let first = begin(add("First")).await.expect("begun");
    assert_eq!(first.id, id("codex@first"));

    // However the folder is written.
    let same = json!({ "kind": "codex", "name": "Second", "homeDir": mine.join(".") });
    let second = begin(same).await.expect("the same one");
    assert_eq!((&second.id, second.flow.id), (&first.id, first.flow.id));
    // Another agent's login would lie beside it under the same name.
    let pis = f.add_login(json!({ "kind": "pi", "homeDir": mine })).await.unwrap_err();
    assert!(refused_as(&pis, AppErrorCode::AlreadyExists), "{pis:?}");

    f.sign_in.cancel_and_wait(&first.id).await;
    assert!(f.row("codex@first").await.is_none());
    assert!(has_login(&mine), "the folder is the user's");
    let next = f.add_login(add("Third")).await.expect("the folder is free");
    signed_in(&f.db, &f.emitter, &next).await.unwrap();
    let error = f.add_login(add("Fourth")).await.unwrap_err();
    assert!(refused_as(&error, AppErrorCode::AlreadyExists), "{error:?}");
    assert_eq!(f.listed(AgentType::Codex).await, ["codex@third"]);
    f.told();
}

/// What was given up is dropped only while it is that: the next one may have
/// its id by then. And one that is gone doesn't come back signed in.
#[tokio::test]
async fn a_login_given_up_late_takes_nothing_with_it() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    let apart = json!({ "kind": "codex", "accountMode": "separate_folder" });
    let added = f.add_login(apart).await.unwrap();
    let drop = |still: bool| {
        let (db, data_dir, id) = (&f.db, &f.data_dir, added.clone());
        async move { super::given_up(db, &EventEmitter::Noop, data_dir, &id, &|| still).await }
    };
    drop(false).await;
    assert!(f.row(&added.to_string()).await.is_some());
    drop(true).await;
    assert!(f.row(&added.to_string()).await.is_none());
    assert!(signed_in(&f.db, &f.emitter, &added).await.is_err());
}

/// Signing in there would replace the login that is in it.
#[tokio::test]
async fn a_folder_another_source_runs_in_is_no_home_for_a_login() {
    // Gemini CLI has a folder of its own in the one it is given.
    for kind in [AgentType::Codex, AgentType::Gemini] {
        let f = Fixture::new(&[kind]).await;
        let made = f.login(&format!("{}@work", kind.as_wire())).await;
        #[cfg(unix)]
        let other_name = {
            let link = f.tmp.path().join("link");
            std::os::unix::fs::symlink(&made, &link).unwrap();
            link
        };
        #[cfg(not(unix))]
        let other_name = made.clone();
        for dir in [made.join("."), other_name] {
            let login = json!({ "kind": kind, "homeDir": dir });
            let error = f.add_login(login).await.unwrap_err();
            assert!(refused_as(&error, AppErrorCode::AlreadyExists), "{error:?}");
        }
    }
    let f = Fixture::new(&[AgentType::Codex, AgentType::Pi]).await;
    // Another agent keeps its login under the same name.
    let pis = json!({ "kind": "codex", "homeDir": f.own_home(AgentType::Pi) });
    let error = f.add_login(pis).await.unwrap_err();
    assert!(refused_as(&error, AppErrorCode::AlreadyExists), "{error:?}");
    let owner = error.i18n_params.unwrap()["owner"].clone();
    assert_eq!(owner, AgentType::Pi.to_string());
}

#[tokio::test]
async fn logins_the_last_run_left_unfinished_are_dropped() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    let apart = json!({ "kind": "codex", "accountMode": "separate_folder" });
    f.add_login(apart).await.unwrap();
    f.login("codex@there").await;
    let hour = chrono::Duration::hours(1);

    // Begun since the start.
    drop_left_over(&f.db, &f.data_dir, Utc::now() - hour)
        .await
        .unwrap();
    assert!(f.row("codex@account").await.is_some());
    drop_left_over(&f.db, &f.data_dir, Utc::now() + hour)
        .await
        .unwrap();
    assert!(f.row("codex@account").await.is_none());
    assert_eq!(f.listed(AgentType::Codex).await, ["codex@there"]);
}

/// The key goes in with what its form asks for and nothing else, and never
/// comes out again.
#[tokio::test]
async fn a_vendors_key_is_kept_and_never_shown() {
    let f = Fixture::new(&[AgentType::CodeBuddy]).await;
    let added = source_add_key_core(
        &f.db,
        &f.emitter,
        &f.data_dir,
        sent(json!({
            "kind": "code_buddy",
            "env": {
                "CODEBUDDY_API_KEY": " ck-secret-key-a1b2 ",
                "CODEBUDDY_BASE_URL": "https://cb.example",
                "CODEBUDDY_INTERNET_ENVIRONMENT": " ",
                "PATH": "/elsewhere",
            },
        })),
    )
    .await
    .expect("added");
    assert_eq!(added.id, id("code_buddy@key"));
    let stored = |url: &str| {
        BTreeMap::from([
            ("CODEBUDDY_API_KEY".to_owned(), "ck-secret-key-a1b2".to_owned()),
            ("CODEBUDDY_BASE_URL".to_owned(), url.to_owned()),
        ])
    };
    let kept = || agent_instance_service::env_of(&f.db.conn, &added.id);
    assert_eq!(kept().await.unwrap(), stored("https://cb.example"));

    let mut shown = source_get_env_core(&f.db.conn, added.id.clone())
        .await
        .unwrap();
    assert_eq!(shown["CODEBUDDY_BASE_URL"], "https://cb.example");
    assert!(shown["CODEBUDDY_API_KEY"].ends_with("a1b2"));
    assert!(!shown["CODEBUDDY_API_KEY"].contains("secret"));

    // Saved as it was shown, the key is the one that is there.
    shown.insert("CODEBUDDY_BASE_URL".into(), "https://other.example".into());
    f.update("code_buddy@key", json!({ "env": shown })).await.unwrap();
    assert_eq!(kept().await.unwrap(), stored("https://other.example"));

    // Under another name it would be shown, and the mask of another key is
    // from before this one: nothing is stored.
    let shown = source_get_env_core(&f.db.conn, added.id.clone())
        .await
        .unwrap();
    let mut renamed = shown.clone();
    let key = renamed.remove("CODEBUDDY_API_KEY").unwrap();
    renamed.insert("CODEBUDDY_BASE_URL".into(), key);
    let mut stale = shown;
    stale.insert("CODEBUDDY_API_KEY".into(), crate::sources::mask::mask("ck-older-key-c3d4"));
    for env in [renamed, stale] {
        let patch = json!({ "name": "Changed", "env": env });
        let error = f.update("code_buddy@key", patch).await.unwrap_err();
        assert!(refused_as(&error, AppErrorCode::InvalidInput), "{error:?}");
        assert!(error.message.contains("Enter the value again"), "{error:?}");
        assert_eq!(kept().await.unwrap(), stored("https://other.example"));
        assert_eq!(f.row("code_buddy@key").await.unwrap().name, "");
    }

    for (kind, env) in [
        ("code_buddy", json!({ "CODEBUDDY_API_KEY": " " })),
        ("codex", json!({ "OPENAI_API_KEY": "sk-a1b2c3d4e5" })),
    ] {
        let input = sent(json!({ "kind": kind, "env": env }));
        let error = source_add_key_core(&f.db, &f.emitter, &f.data_dir, input)
            .await
            .unwrap_err();
        assert!(refused_as(&error, AppErrorCode::InvalidInput), "{kind}: {error:?}");
    }
    for gone in ["code_buddy@nobody", "pi"] {
        let error = source_get_env_core(&f.db.conn, id(gone)).await.unwrap_err();
        assert!(refused_as(&error, AppErrorCode::InvalidInput), "{gone}: {error:?}");
    }
}

/// What costs by use is used without the user only when there is nothing
/// else.
#[tokio::test]
async fn only_a_login_is_used_automatically_beside_others() {
    let f = Fixture::new(&[AgentType::Kiro]).await;
    let key = |value: &str| {
        let input = json!({ "kind": "kiro", "env": { "KIRO_API_KEY": value } });
        source_add_key_core(&f.db, &f.emitter, &f.data_dir, sent(input))
    };
    let first = key("key-first-a1b2").await.unwrap();
    assert!(first.auto_use, "the only one");
    let second = key("key-second-c3d4").await.unwrap();
    assert!(!second.auto_use);
    let login = f
        .add_login(json!({ "kind": "kiro", "accountMode": "separate_folder" }))
        .await
        .unwrap();
    signed_in(&f.db, &f.emitter, &login).await.unwrap();
    assert!(f.row(&login.to_string()).await.unwrap().auto_use);
}

#[tokio::test]
async fn a_provider_is_added_to_all_the_agents_or_to_none() {
    let mut f = Fixture::new(&[AgentType::ClaudeCode, AgentType::Codex]).await;
    let provider = model_provider_service::create(
        &f.db.conn,
        ProviderFields {
            name: "Zhipu".into(),
            api_key: "sk-gateway-a1b2".into(),
            endpoints: [ProviderProtocol::AnthropicMessages, ProviderProtocol::OpenaiResponses]
                .map(|protocol| ProviderEndpoint {
                    protocol,
                    base_url: "https://gw.example".into(),
                })
                .into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let add = |targets: serde_json::Value| {
        let input = json!({ "providerId": provider.id, "targets": targets });
        source_add_provider_core(&f.db, &f.emitter, &f.data_dir, sent(input))
    };
    let claude = json!({
        "kind": "claude_code",
        "protocol": "anthropic_messages",
        "model": r#"{"main":"glm-5.2"}"#,
    });
    let codex = json!({ "kind": "codex", "protocol": "openai_responses" });

    // Codex doesn't talk that format: Claude Code gets nothing either.
    let wrong = json!([claude, { "kind": "codex", "protocol": "anthropic_messages" }]);
    let error = add(wrong).await.unwrap_err();
    assert!(refused_as(&error, AppErrorCode::InvalidInput), "{error:?}");
    let unreadable =
        json!([{ "kind": "claude_code", "protocol": "anthropic_messages", "model": "glm" }]);
    let error = add(unreadable).await.unwrap_err();
    assert!(refused_as(&error, AppErrorCode::InvalidInput), "{error:?}");
    assert!(f.listed(AgentType::ClaudeCode).await.is_empty());

    let added = add(json!([claude])).await.expect("added");
    assert_eq!(added[0].id, id("claude_code@zhipu"));
    assert_eq!(added[0].source_type, SourceType::Provider);
    assert!(added[0].auto_use, "the only one");
    // Claude Code has it already: Codex gets nothing either.
    let error = add(json!([codex, claude])).await.unwrap_err();
    assert!(refused_as(&error, AppErrorCode::AlreadyExists), "{error:?}");
    assert!(f.listed(AgentType::Codex).await.is_empty());
    assert_eq!(f.told(), ["claude_code"]);

    let gone = sent(json!({ "providerId": provider.id + 1, "targets": [codex] }));
    let error = source_add_provider_core(&f.db, &f.emitter, &f.data_dir, gone)
        .await
        .unwrap_err();
    assert!(refused_as(&error, AppErrorCode::NotFound), "{error:?}");
}

#[tokio::test]
async fn a_provider_the_cli_keeps_is_added_once() {
    let f = Fixture::new(&[AgentType::OpenCode]).await;
    let add = |kind: &str, provider: &str| {
        let input = json!({ "kind": kind, "nativeProvider": provider });
        source_add_built_in_core(&f.db, &f.emitter, &f.data_dir, sent(input))
    };
    let added = add("open_code", " openrouter ").await.expect("added");
    assert_eq!(added.id, id("open_code@openrouter"));
    assert_eq!(added.native_provider.as_deref(), Some("openrouter"));
    let twice = add("open_code", "openrouter").await.unwrap_err();
    assert!(refused_as(&twice, AppErrorCode::AlreadyExists), "{twice:?}");
    for (kind, provider) in [("open_code", " "), ("codex", "openrouter")] {
        let error = add(kind, provider).await.unwrap_err();
        assert!(refused_as(&error, AppErrorCode::InvalidInput), "{kind}: {error:?}");
    }
}

#[tokio::test]
async fn the_own_key_is_saved_as_one_provider() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    let home = f.own_home(AgentType::Codex);
    let save = || source_save_as_provider_core(&f.db, &f.data_dir, AgentType::Codex);
    fs::write(home.join("auth.json"), r#"{"tokens":{"access_token":"t"}}"#).unwrap();
    let login = save().await.unwrap_err();
    assert!(refused_as(&login, AppErrorCode::InvalidInput), "{login:?}");

    fs::write(home.join("auth.json"), r#"{"OPENAI_API_KEY":"sk-own-a1b2c3d4"}"#).unwrap();
    fs::write(
        home.join("config.toml"),
        "openai_base_url = \"https://gw.example/v1/\"\n",
    )
    .unwrap();
    let saved = save().await.expect("saved");
    let provider = provider_of(&f.db.conn, saved).await.unwrap();
    assert_eq!(provider.name, "gw.example");
    assert_eq!(provider.api_key, "sk-own-a1b2c3d4");
    let url = endpoint_url(&provider, ProviderProtocol::OpenaiResponses).expect("its address");
    assert!(url.starts_with("https://gw.example/v1"), "{url}");
    // The one that is there.
    assert_eq!(save().await.expect("found"), saved);
    assert_eq!(model_provider_service::list_all(&f.db.conn).await.unwrap().len(), 1);
}

// ---------------------------------------------------------------------------
// Changing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_change_is_told_and_a_refused_one_is_not() {
    let mut f = Fixture::new(&[AgentType::Codex]).await;
    f.login("codex@work").await;
    f.login("codex@side").await;

    let changed = f
        .update("codex@work", json!({ "name": "Day job", "color": "teal" }))
        .await
        .unwrap();
    assert_eq!((changed.name.as_str(), changed.color.as_deref()), ("Day job", Some("teal")));
    let changed = f
        .update("codex@work", json!({ "color": null, "enabled": false }))
        .await
        .unwrap();
    assert!(changed.color.is_none() && !changed.enabled);
    assert_eq!(f.told(), ["codex", "codex"]);

    sources_reorder_core(
        &f.db.conn,
        &f.emitter,
        AgentType::Codex,
        vec![id("codex@side")],
    )
    .await
    .unwrap();
    assert_eq!(f.listed(AgentType::Codex).await, ["codex@side", "codex@work"]);
    assert_eq!(f.told(), ["codex"]);

    let policy = SourcePolicy {
        new_session: NewSessionRule::MostLeft,
        when_out: WhenOut::SwitchInOrder,
        background: BackgroundRule::Fixed {
            instance: id("codex@side"),
        },
        ..SourcePolicy::default()
    };
    let set = |policy: SourcePolicy| {
        source_policy_set_core(&f.db.conn, &f.emitter, AgentType::Codex, policy)
    };
    set(policy.clone()).await.unwrap();
    let stored = agent_instance_service::policy_of(&f.db.conn, AgentType::Codex).await;
    assert_eq!(stored.unwrap(), policy);
    let on = |raw| SourcePolicy {
        background: BackgroundRule::Fixed { instance: id(raw) },
        ..policy.clone()
    };
    let error = set(on("claude_code")).await.unwrap_err();
    assert!(refused_as(&error, AppErrorCode::InvalidInput), "{error:?}");
    // One that is gone is the default rule again, as its removal made it.
    set(on("codex@ghost")).await.unwrap();
    let stored = agent_instance_service::policy_of(&f.db.conn, AgentType::Codex).await;
    assert_eq!(stored.unwrap().background, BackgroundRule::default());
    set(SourcePolicy {
        keep_for_me: 101,
        ..policy.clone()
    })
    .await
    .unwrap_err();
    assert_eq!(f.told(), ["codex", "codex"]);

    let ghost = f.update("codex@ghost", json!({ "name": "x" })).await.unwrap_err();
    assert!(refused_as(&ghost, AppErrorCode::NotFound), "{ghost:?}");
    let error = sources_reorder_core(
        &f.db.conn,
        &f.emitter,
        AgentType::Codex,
        vec![id("codex@ghost")],
    )
    .await
    .unwrap_err();
    assert!(refused_as(&error, AppErrorCode::NotFound), "{error:?}");
    // It runs on no provider.
    let provider = json!({ "provider": { "protocol": "openai_responses", "model": null } });
    let error = f.update("codex@work", provider).await.unwrap_err();
    assert!(refused_as(&error, AppErrorCode::InvalidInput), "{error:?}");
    assert!(f.told().is_empty(), "no change, nobody is told");
}

#[tokio::test]
async fn how_a_source_uses_its_provider_can_be_changed() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    let provider = f.provider("Gateway", ProviderProtocol::OpenaiResponses).await;
    let added = source_add_provider_core(
        &f.db,
        &f.emitter,
        &f.data_dir,
        sent(json!({
            "providerId": provider.id,
            "targets": [{ "kind": "codex", "protocol": "openai_responses" }],
        })),
    )
    .await
    .unwrap();
    assert_eq!(added[0].id, id("codex@gateway"));

    let used = |protocol: &str| json!({ "provider": { "protocol": protocol, "model": "gpt-5.5" } });
    let changed = f.update("codex@gateway", used("openai_responses")).await.unwrap();
    assert_eq!(changed.provider.unwrap().model.as_deref(), Some("gpt-5.5"));
    // The provider has no such address, and Codex no such format.
    for protocol in ["gemini", "openai_chat"] {
        let error = f.update("codex@gateway", used(protocol)).await.unwrap_err();
        assert!(refused_as(&error, AppErrorCode::InvalidInput), "{protocol}: {error:?}");
    }
}

/// Repair is for a login that shares another's history.
#[tokio::test]
async fn only_a_shared_folder_is_repaired() {
    let f = Fixture::new(&[AgentType::Pi]).await;
    f.login("pi@apart").await;
    let repair =
        |raw: &str| source_repair_sharing_core(&f.db, &f.emitter, &f.data_dir, id(raw));
    for not_sharing in ["pi", "pi@apart", "pi@ghost"] {
        let error = repair(not_sharing).await.unwrap_err();
        assert!(refused_as(&error, AppErrorCode::InvalidInput), "{not_sharing}: {error:?}");
    }
    f.put(NewInstance {
        account_mode: AccountMode::ShareHistory,
        ..NewInstance::login(AgentType::Pi, "sharer")
    })
    .await;
    repair("pi@sharer").await.expect("nothing to lay out");
}

// ---------------------------------------------------------------------------
// Removing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn what_a_removal_touches_is_said_before_it() {
    let f = Fixture::new(&[AgentType::Pi]).await;
    f.login("pi@work").await;
    f.conversation(AgentType::Pi, Some("pi@work")).await;
    f.conversation(AgentType::Pi, Some("pi@work")).await;
    f.conversation(AgentType::Pi, None).await;
    fix_an_automation(&f, "Nightly", "pi@work").await;
    assert_eq!(
        f.impact("pi@work").await,
        RemoveImpact {
            conversations: 2,
            fixed: vec!["Nightly".to_owned()],
            last: true,
            shared_by: Vec::new(),
            can_sign_out: true,
        }
    );

    // Shared with, its login stays.
    f.put(NewInstance {
        account_mode: AccountMode::ShareHistory,
        share_with: Some(id("pi@work")),
        ..NewInstance::login(AgentType::Pi, "sharer")
    })
    .await;
    let impact = f.impact("pi@work").await;
    assert_eq!(impact.shared_by, [id("pi@sharer")]);
    assert!(!impact.can_sign_out && !impact.last);

    // The agent's own: conversations from before there were others are on it.
    agent_instance_service::put_own(&f.db.conn, AgentType::Pi, true)
        .await
        .unwrap();
    let impact = f.impact("pi").await;
    assert_eq!(impact.conversations, 1);
    assert!(!impact.can_sign_out);
}

#[tokio::test]
async fn any_source_goes_the_last_one_too() {
    let mut f = Fixture::new(&[AgentType::Codex]).await;
    agent_instance_service::put_own(&f.db.conn, AgentType::Codex, true)
        .await
        .unwrap();
    f.login("codex@work").await;
    for raw in ["codex@work", "codex"] {
        f.remove(raw).await;
        assert!(f.is_removed(raw).await, "{raw}");
        assert_eq!(f.told(), ["codex"]);
    }
    assert!(f.listed(AgentType::Codex).await.is_empty());
    assert!(f.own_home(AgentType::Codex).is_dir(), "the agent's folder is its own");

    // Once more is nothing, and one that never was isn't there.
    f.remove("codex@work").await;
    let ghost = f.start_removing("codex@ghost", false).await.unwrap_err();
    assert!(refused_as(&ghost, AppErrorCode::NotFound), "{ghost:?}");
    assert!(f.told().is_empty());
}

/// The source that is listed for the agent's own settings, the same key at
/// the same address, takes them along: they would be back in its place else.
#[tokio::test]
async fn the_own_settings_go_with_the_source_that_stands_for_them() {
    for known_before in [true, false] {
        let f = Fixture::new(&[AgentType::Codex]).await;
        let home = f.own_home(AgentType::Codex);
        fs::write(home.join("auth.json"), r#"{"OPENAI_API_KEY":"sk-gateway-a1b2"}"#).unwrap();
        fs::write(
            home.join("config.toml"),
            "openai_base_url = \"https://gw.example/v1\"\n",
        )
        .unwrap();
        if known_before {
            agent_instance_service::put_own(&f.db.conn, AgentType::Codex, true)
                .await
                .unwrap();
        }
        let provider = f.provider("Gateway", ProviderProtocol::OpenaiResponses).await;
        let binding = checked_binding(
            &provider,
            AgentType::Codex,
            ProviderProtocol::OpenaiResponses,
            None,
        )
        .unwrap();
        f.put(NewInstance::provider(AgentType::Codex, "gw", binding))
            .await;
        assert!(f.impact("codex@gw").await.last, "{known_before}");

        f.remove("codex@gw").await;
        assert!(f.is_removed("codex@gw").await);
        assert!(f.is_removed("codex").await, "{known_before}");
        // The files are the user's.
        assert!(has_login(&home));
    }
}

/// But not with what was just added and turned out to be the same account:
/// they are listed as they were.
#[tokio::test]
async fn the_own_settings_stay_when_the_same_account_was_added_again() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    let home = f.own_home(AgentType::Codex);
    fs::write(home.join("auth.json"), r#"{"OPENAI_API_KEY":"sk-gateway-a1b2"}"#).unwrap();
    fs::write(
        home.join("config.toml"),
        "openai_base_url = \"https://gw.example/v1\"\n",
    )
    .unwrap();
    agent_instance_service::put_own(&f.db.conn, AgentType::Codex, true)
        .await
        .unwrap();
    let provider = f.provider("Gateway", ProviderProtocol::OpenaiResponses).await;
    let protocol = ProviderProtocol::OpenaiResponses;
    let binding = checked_binding(&provider, AgentType::Codex, protocol, None).unwrap();
    f.put(NewInstance::provider(AgentType::Codex, "gw", binding))
        .await;
    let listed = || async {
        let kinds = list::kind_sources(&f.db, &f.data_dir, Some(AgentType::Codex))
            .await
            .unwrap();
        let ids = kinds[0].sources.iter().map(|source| source.id.to_string());
        ids.collect::<Vec<_>>()
    };
    assert_eq!(listed().await, ["codex@gw"]);

    let rest = remove_source(
        &f.db,
        &f.manager,
        &f.sign_in,
        &f.emitter,
        &f.data_dir,
        id("codex@gw"),
        false,
        true,
    )
    .await
    .expect("removed");
    rest.expect("something left to do").await.unwrap();
    assert!(f.is_removed("codex@gw").await);
    assert_eq!(listed().await, ["codex"]);
}

async fn fix_an_automation(f: &Fixture, name: &str, on: &str) -> i32 {
    let now = Utc::now();
    automation::ActiveModel {
        name: Set(name.to_owned()),
        enabled: Set(true),
        trigger_kind: Set(TriggerKind::Manual),
        timezone: Set("UTC".to_owned()),
        agent_type: Set(id(on).kind().as_wire().into_owned()),
        isolation: Set(IsolationMode::SharedInRoot),
        is_remote_branch: Set(false),
        config: Set("{}".to_owned()),
        unseen_failures: Set(0),
        created_at: Set(now),
        updated_at: Set(now),
        agent_instance: Set(Some(on.to_owned())),
        ..Default::default()
    }
    .insert(&f.db.conn)
    .await
    .expect("the automation")
    .id
}

/// Whatever was fixed to a source picks by the rules once it is gone;
/// whatever is fixed to another keeps it. Conversations stay on it.
#[tokio::test]
async fn what_was_fixed_to_a_removed_source_goes_by_the_rules() {
    let f = Fixture::new(&[AgentType::Pi]).await;
    f.login("pi@work").await;
    f.login("pi@home").await;
    let conn = &f.db.conn;
    let now = Utc::now();
    let on_it = fix_an_automation(&f, "Nightly", "pi@work").await;
    let elsewhere = fix_an_automation(&f, "Weekly", "pi@home").await;
    let reviewer = assistant::ActiveModel {
        uid: Set("reviewer".to_owned()),
        name: Set("Reviewer".to_owned()),
        description: Set(String::new()),
        avatar: Set("{}".to_owned()),
        agent_type: Set("pi".to_owned()),
        agent_options: Set("{}".to_owned()),
        label_snapshot: Set("{}".to_owned()),
        instructions: Set(String::new()),
        enabled: Set(true),
        sort_order: Set(0),
        revision: Set(1),
        created_at: Set(now),
        updated_at: Set(now),
        agent_instance: Set(Some("pi@work".to_owned())),
        ..Default::default()
    }
    .insert(conn)
    .await
    .expect("the assistant");
    let channel = chat_channel::ActiveModel {
        name: Set("Ops".to_owned()),
        channel_type: Set("telegram".to_owned()),
        enabled: Set(true),
        config_json: Set("{}".to_owned()),
        daily_report_enabled: Set(false),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(conn)
    .await
    .expect("the channel");
    let chat = chat_channel_sender_context::ActiveModel {
        channel_id: Set(channel.id),
        sender_id: Set("someone".to_owned()),
        current_agent_type: Set(Some("pi".to_owned())),
        auto_approve: Set(false),
        created_at: Set(now),
        updated_at: Set(now),
        current_agent_instance: Set(Some("pi@work".to_owned())),
        ..Default::default()
    }
    .insert(conn)
    .await
    .expect("the chat");
    let template = work_task_template::ActiveModel {
        name: Set("Fix".to_owned()),
        title: Set("Fix".to_owned()),
        config: Set(json!({ "agent_type": "pi@work" }).to_string()),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(conn)
    .await
    .expect("the board's template");
    let conversation_id = f.conversation(AgentType::Pi, Some("pi@work")).await;
    conversation_source::ActiveModel {
        conversation_id: Set(conversation_id),
        next_instance: Set(Some("pi@work".to_owned())),
        next_model: Set(Some("opus".to_owned())),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(conn)
    .await
    .expect("its next message");
    let defaults = json!({ "pi": { "agent_instance": "pi@work", "mode_id": "auto" } });
    for key in ["delegation.agent_defaults", "somebody.else"] {
        app_metadata_service::upsert_value(conn, key, &defaults.to_string())
            .await
            .unwrap();
    }
    let policy = SourcePolicy {
        when_out: WhenOut::Stop,
        background: BackgroundRule::Fixed {
            instance: id("pi@work"),
        },
        ..SourcePolicy::default()
    };
    agent_instance_service::set_policy(conn, AgentType::Pi, &policy)
        .await
        .unwrap();

    let told_of = f.impact("pi@work").await.fixed;
    assert_eq!(told_of, ["Nightly", "Reviewer", "Ops"]);
    f.remove("pi@work").await;

    let automation_on = |row: i32| async move {
        let row = automation::Entity::find_by_id(row).one(conn).await;
        row.unwrap().unwrap().agent_instance
    };
    assert_eq!(automation_on(on_it).await, None);
    assert_eq!(automation_on(elsewhere).await.as_deref(), Some("pi@home"));
    let after = assistant::Entity::find_by_id(reviewer.id).one(conn).await;
    let after = after.unwrap().unwrap();
    assert_eq!(after.agent_instance, None);
    assert!(after.revision > reviewer.revision, "an open editor reads it again");
    let after = chat_channel_sender_context::Entity::find_by_id(chat.id)
        .one(conn)
        .await;
    assert_eq!(after.unwrap().unwrap().current_agent_instance, None);
    let after = work_task_template::Entity::find_by_id(template.id).one(conn).await;
    assert_eq!(after.unwrap().unwrap().config, json!({ "agent_type": "pi" }).to_string());
    let after = conversation_source::Entity::find_by_id(conversation_id)
        .one(conn)
        .await;
    let after = after.unwrap().unwrap();
    // The message says that it is gone.
    assert_eq!(after.next_instance.as_deref(), Some("pi@work"));
    assert_eq!(after.next_model.as_deref(), Some("opus"));
    let metadata = |key: &'static str| async move {
        let raw = app_metadata_service::get_value(conn, key).await;
        serde_json::from_str::<serde_json::Value>(&raw.unwrap().unwrap()).unwrap()
    };
    assert_eq!(
        metadata("delegation.agent_defaults").await,
        json!({ "pi": { "mode_id": "auto" } })
    );
    assert_eq!(metadata("somebody.else").await, defaults);
    let after = agent_instance_service::policy_of(conn, AgentType::Pi).await;
    assert_eq!(
        after.unwrap(),
        SourcePolicy {
            when_out: WhenOut::Stop,
            ..SourcePolicy::default()
        }
    );

    let row = conversation::Entity::find_by_id(conversation_id).one(conn).await;
    assert_eq!(row.unwrap().unwrap().agent_instance.as_deref(), Some("pi@work"));
}

/// A turn that runs is finished first; the source is out of the list at once,
/// and its folder is looked at only when nothing uses it any more.
#[tokio::test]
async fn a_running_turn_ends_before_the_folder_goes() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    let home = f.login("codex@busy").await;
    let _busy = f.session("busy", "codex@busy", true).await;
    let _idle = f.session("idle", "codex@busy", false).await;
    let _other = f.session("other", "codex", false).await;

    let rest = f
        .start_removing("codex@busy", false)
        .await
        .expect("removed")
        .expect("something is left to do");
    assert!(f.is_removed("codex@busy").await);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!rest.is_finished());
    assert!(f.is_open("busy").await && !f.is_open("idle").await);
    assert!(has_login(&home), "its agent still runs on it");

    f.status("busy", ConnectionStatus::Connected).await;
    rest.await.expect("done with it");
    assert!(!f.is_open("busy").await && f.is_open("other").await);
    assert!(!home.exists());
}

/// The folder Codeg made goes to the trash whole, in one rename, without its
/// login, when no conversation leads there.
#[tokio::test]
async fn an_unreferenced_folder_goes_to_the_trash() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    let home = f.login("codex@loose").await;
    f.login("codex@other").await;
    // History elsewhere doesn't keep it.
    f.conversation(AgentType::Codex, Some("codex@other")).await;
    f.conversation(AgentType::Codex, None).await;

    f.remove("codex@loose").await;
    assert!(fs::symlink_metadata(&home).is_err(), "moved away");
    let names = f.trashed();
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(names[0].starts_with("codex@loose-"), "{names:?}");
    let moved = shadow_home::trash_dir(&f.data_dir).join(&names[0]);
    assert!(!has_login(&moved));
    assert_eq!(
        fs::read_to_string(moved.join("config.toml")).unwrap(),
        "model = \"mine\"\n"
    );
    assert!(moved.join("sessions").join("rollout.jsonl").is_file());
}

/// The sign-in goes too, wherever in the folder the agent keeps it, signed
/// out or not.
#[tokio::test]
async fn a_folder_in_the_trash_has_no_sign_in_of_any_agent() {
    for (kind, secret) in [
        (AgentType::Grok, "auth.json"),
        (AgentType::Gemini, ".gemini/oauth_creds.json"),
        (AgentType::KimiCode, "credentials/kimi-code.json"),
    ] {
        let f = Fixture::new(&[kind]).await;
        let raw = format!("{}@work", kind.as_wire());
        let file = f.login(&raw).await.join(secret);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "token").unwrap();

        f.remove(&raw).await;
        let names = f.trashed();
        assert_eq!(names.len(), 1, "{names:?}");
        let moved = shadow_home::trash_dir(&f.data_dir).join(&names[0]);
        assert!(moved.join("config.toml").is_file(), "{raw}");
        assert!(!moved.join(secret).exists(), "{raw}");
    }
}

/// What the page says after the upgrade tells of the list as it was.
#[tokio::test]
async fn the_note_after_the_upgrade_goes_with_the_first_one_removed() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    f.login("codex@work").await;
    let labels = json!({ "from": "Work", "to": "Work" }).to_string();
    app_metadata_service::upsert_value(&f.db.conn, "sources.upgrade_note.codex", &labels)
        .await
        .unwrap();
    let notes = || crate::source_conversion::source_upgrade_notes(&f.db);
    assert_eq!(notes().await.unwrap().len(), 1);

    f.remove("codex@work").await;
    assert!(notes().await.unwrap().is_empty());
}

/// What a key ran in is a view of the user's own folder: it goes, a
/// conversation on it or not, and what its links lead to stays.
#[cfg(unix)]
#[tokio::test]
async fn the_view_a_removed_key_ran_in_goes() {
    let f = Fixture::new(&[AgentType::Gemini]).await;
    f.put(NewInstance::key(AgentType::Gemini, "key", BTreeMap::new()))
        .await;
    f.conversation(AgentType::Gemini, Some("gemini@key")).await;
    let own = f.own_home(AgentType::Gemini).join("oauth_creds.json");
    fs::write(&own, "login").unwrap();
    let view = f.made_home("gemini@key");
    fs::create_dir_all(&view).unwrap();
    std::os::unix::fs::symlink(&own, view.join("oauth_creds.json")).unwrap();

    f.remove("gemini@key").await;
    assert!(fs::symlink_metadata(&view).is_err(), "moved away");
    assert_eq!(f.trashed().len(), 1);
    assert_eq!(fs::read_to_string(&own).unwrap(), "login");
}

/// The files a Cline source of a model provider ran on are Codeg's: they go,
/// a conversation on it or not, which is in the user's own folder.
#[tokio::test]
async fn the_files_of_a_removed_cline_source_go() {
    let f = Fixture::new(&[AgentType::Cline]).await;
    let provider = f.provider("Gateway", ProviderProtocol::OpenaiChat).await;
    let binding = checked_binding(
        &provider,
        AgentType::Cline,
        ProviderProtocol::OpenaiChat,
        None,
    )
    .unwrap();
    f.put(NewInstance::provider(AgentType::Cline, "gw", binding))
        .await;
    f.conversation(AgentType::Cline, Some("cline@gw")).await;
    let made = f.made_home("cline@gw");
    fs::create_dir_all(made.join("settings")).unwrap();
    fs::write(made.join("settings/providers.json"), "{}").unwrap();

    f.remove("cline@gw").await;
    assert!(!made.exists());
    assert_eq!(f.trashed().len(), 1);
}

/// A folder a conversation or a move record leads into stays where it is;
/// only its login goes.
#[tokio::test]
async fn a_folder_with_history_stays_without_its_login() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    let kept = f.login("codex@kept").await;
    let moved = f.login("codex@moved").await;
    f.conversation(AgentType::Codex, Some("codex@kept")).await;
    // A segment whose store names a path in codex@moved's home, between
    // sources that lead nowhere near it.
    let conversation_id = f.conversation(AgentType::Codex, None).await;
    let store = json!({ "env": { "CODEX_HOME": moved.join(".").to_str().unwrap() } });
    conversation_instance_move::ActiveModel {
        conversation_id: Set(conversation_id),
        seq: Set(1),
        from_instance: Set("codex".into()),
        to_instance: Set("codex".into()),
        from_store: Set(Some(store.to_string())),
        to_store: Set(None),
        method: Set("resume_in_group".into()),
        reason: Set("manual".into()),
        actor: Set("interactive".into()),
        status: Set(MoveStatus::Committed),
        created_at: Set(Utc::now()),
        ..Default::default()
    }
    .insert(&f.db.conn)
    .await
    .expect("the move record");

    for (raw, home) in [("codex@kept", &kept), ("codex@moved", &moved)] {
        f.remove(raw).await;
        assert!(!has_login(home), "{raw}");
        assert!(home.join("config.toml").is_file(), "{raw}");
        assert!(home.join("sessions").join("rollout.jsonl").is_file(), "{raw}");
    }
    assert!(f.trashed().is_empty());
}

/// Whatever others need of a removed login stays, the login included, until
/// the last of them is gone too.
#[tokio::test]
async fn a_folder_others_use_stays_until_they_are_gone() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    let ridden = f.login("codex@ridden").await;
    let key = NewInstance {
        share_with: Some(id("codex@ridden")),
        ..NewInstance::key(AgentType::Codex, "rider", BTreeMap::new())
    };
    f.put(key).await;

    // Asked to sign it out too: it is the rider's login as well.
    let rest = f.start_removing("codex@ridden", true).await.expect("removed");
    rest.expect("something is left to do").await.unwrap();
    assert!(f.is_removed("codex@ridden").await);
    assert!(has_login(&ridden));
    assert!(f.trashed().is_empty());

    f.remove("codex@rider").await;
    assert!(!ridden.exists());
    assert_eq!(f.trashed().len(), 1);
}

/// A login another source runs on too, whatever way it got into the folder, is
/// not signed out: not on its own, nor with the source.
#[tokio::test]
async fn a_login_another_source_runs_on_is_not_signed_out() {
    for linked in [false, cfg!(unix)] {
        let f = Fixture::new(&[AgentType::Codex]).await;
        let home = f.login("codex@work").await;
        assert!(f.impact("codex@work").await.can_sign_out, "{linked}");
        let mut named = home.join(".");
        if linked {
            named = f.tmp.path().join("link");
            #[cfg(unix)]
            std::os::unix::fs::symlink(&home, &named).unwrap();
        }
        f.put(NewInstance {
            home_dir: Some(named.to_str().unwrap().to_owned()),
            ..NewInstance::login(AgentType::Codex, "same")
        })
        .await;

        let work = id("codex@work");
        assert!(!f.impact("codex@work").await.can_sign_out, "{linked}");
        let error = check_sign_out(&f.db, &f.data_dir, &work).await.unwrap_err();
        assert!(refused_as(&error, AppErrorCode::InvalidInput), "{error:?}");
        assert!(error.i18n_key.is_some(), "{error:?}");
        let rest = f.start_removing("codex@work", true).await.expect("removed");
        rest.expect("something is left to do").await.unwrap();
        assert!(f.is_removed("codex@work").await);
        assert!(has_login(&home), "{linked}");
    }
}

/// A sign-in that goes on when its source is removed ends with it, and what
/// readiness finds later doesn't bring the source back.
#[tokio::test]
async fn a_running_sign_in_ends_with_its_source() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    let own = id("codex");
    agent_instance_service::put_own(&f.db.conn, AgentType::Codex, true)
        .await
        .unwrap();
    f.sign_in.register(AgentType::Codex, Arc::new(Unfinished));
    f.sign_in
        .start(own.clone(), None, ClientOrigin::Desktop)
        .await
        .expect("begun");
    assert!(f.sign_in.under_way(&own));

    f.remove("codex").await;
    let flow = f.sign_in.flow(&own).expect("how it ended");
    assert_eq!(flow.phase, SignInPhase::Cancelled);
    found_signed_in(&f.db, &f.emitter, &own).await.unwrap();
    assert!(f.is_removed("codex").await);
}

/// A folder the user named is never touched, its login included, nor the one
/// Codeg would have made.
#[tokio::test]
async fn a_folder_the_user_named_is_never_touched() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    let mine = f.tmp.path().join("mine");
    let unused = f.made_home("codex@mine");
    for home in [&mine, &unused] {
        fill_home(home);
    }
    f.put(NewInstance {
        home_dir: Some(mine.to_str().unwrap().to_owned()),
        ..NewInstance::login(AgentType::Codex, "mine")
    })
    .await;

    f.remove("codex@mine").await;
    assert!(f.is_removed("codex@mine").await);
    for home in [&mine, &unused] {
        assert!(has_login(home), "{}", home.display());
        assert!(home.join("config.toml").is_file());
    }
    assert!(f.trashed().is_empty());
}

/// A home that is a link (to wherever) is left as it is, and what it points
/// to too.
#[cfg(unix)]
#[tokio::test]
async fn a_linked_folder_is_never_touched() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    let elsewhere = f.tmp.path().join("elsewhere");
    fill_home(&elsewhere);
    f.put(NewInstance::login(AgentType::Codex, "linked")).await;
    let home = f.made_home("codex@linked");
    fs::create_dir_all(home.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &home).unwrap();

    f.remove("codex@linked").await;
    assert_eq!(fs::read_link(&home).unwrap(), elsewhere);
    assert!(has_login(&elsewhere));
    assert!(f.trashed().is_empty());
}

/// The agent's own folder, or one another login names, can be the one Codeg
/// made: it stays then as it is.
#[tokio::test]
async fn a_folder_another_source_resolves_to_stays() {
    let f = Fixture::new(&[]).await;
    let target = f.made_home("codex@target");
    f.turn_on(AgentType::Codex, &target, &[]).await;
    f.login("codex@target").await;
    let second = f.login("codex@second").await;
    f.put(NewInstance {
        home_dir: Some(second.join(".").to_str().unwrap().to_owned()),
        ..NewInstance::login(AgentType::Codex, "mine")
    })
    .await;

    for (raw, home) in [("codex@target", &target), ("codex@second", &second)] {
        f.remove(raw).await;
        assert!(f.is_removed(raw).await, "{raw}");
        assert!(has_login(home), "{raw}");
    }
    assert!(f.trashed().is_empty());
}

/// Reached through a link it is the same folder.
#[cfg(unix)]
#[tokio::test]
async fn a_folder_reached_through_a_link_stays() {
    let f = Fixture::new(&[]).await;
    let alias = f.tmp.path().join("alias");
    f.turn_on(AgentType::Codex, &alias, &[]).await;
    let home = f.login("codex@aliased").await;
    std::os::unix::fs::symlink(&home, &alias).unwrap();

    f.remove("codex@aliased").await;
    assert!(has_login(&home));
    assert!(f.trashed().is_empty());
}

/// What a restart cut off is done at the next start.
#[tokio::test]
async fn folders_of_removed_sources_are_settled_at_the_start() {
    let f = Fixture::new(&[AgentType::Codex]).await;
    let gone = f.login("codex@gone").await;
    let there = f.login("codex@there").await;
    agent_instance_service::tombstone(&f.db.conn, &id("codex@gone"))
        .await
        .unwrap();
    homes::clean_up(&f.db, &f.manager, &f.data_dir, None).await;
    assert!(!gone.exists());
    assert!(has_login(&there));
}

#[tokio::test]
async fn a_providers_sources_go_with_it() {
    let mut f = Fixture::new(&[AgentType::ClaudeCode, AgentType::Codex]).await;
    let provider = f.provider("Gateway", ProviderProtocol::OpenaiResponses).await;
    let other = f.provider("Other", ProviderProtocol::OpenaiResponses).await;
    for (slug, provider) in [("gateway", &provider), ("other", &other)] {
        let binding = checked_binding(
            provider,
            AgentType::Codex,
            ProviderProtocol::OpenaiResponses,
            None,
        )
        .unwrap();
        f.put(NewInstance::provider(AgentType::Codex, slug, binding))
            .await;
    }

    let there = |id: i32| {
        let conn = &f.db.conn;
        async move {
            let row = model_provider_service::get_by_id(conn, id).await;
            row.unwrap().is_some()
        }
    };
    remove_provider(&f.db, &f.data_dir, &f.emitter, provider.id)
        .await
        .unwrap();
    assert!(!there(provider.id).await && there(other.id).await);
    // Used by none: nobody to tell.
    let unused = f.provider("Unused", ProviderProtocol::OpenaiResponses).await;
    remove_provider(&f.db, &f.data_dir, &f.emitter, unused.id)
        .await
        .unwrap();
    assert!(!there(unused.id).await);
    assert_eq!(f.listed(AgentType::Codex).await, ["codex@other"]);
    assert_eq!(f.told(), ["codex"]);
}

/// What the question before says is what the deletion takes: the agent's own
/// settings too, and the conversations on them, when they are the same key.
#[tokio::test]
async fn a_providers_deletion_says_all_it_takes_along() {
    for (key, same_as_own) in [("sk-gateway-a1b2", true), ("sk-another-c3d4", false)] {
        let f = Fixture::new(&[AgentType::Codex]).await;
        let provider = f.provider("Gateway", ProviderProtocol::OpenaiResponses).await;
        let home = f.own_home(AgentType::Codex);
        let auth = json!({ "OPENAI_API_KEY": key }).to_string();
        fs::write(home.join("auth.json"), auth).unwrap();
        fs::write(
            home.join("config.toml"),
            "openai_base_url = \"https://gw.example/v1\"\n",
        )
        .unwrap();
        let binding = checked_binding(
            &provider,
            AgentType::Codex,
            ProviderProtocol::OpenaiResponses,
            None,
        )
        .unwrap();
        f.put(NewInstance::provider(AgentType::Codex, "gw", binding))
            .await;
        // On it, on the own settings (from before there were others, too), and
        // none of it: a deleted one, another agent's.
        f.conversation(AgentType::Codex, Some("codex@gw")).await;
        f.conversation(AgentType::Codex, Some("codex")).await;
        f.conversation(AgentType::Codex, None).await;
        f.conversation(AgentType::Pi, None).await;
        let deleted = f.conversation(AgentType::Codex, Some("codex@gw")).await;
        conversation::Entity::update_many()
            .col_expr(conversation::Column::DeletedAt, Expr::value(Utc::now()))
            .filter(conversation::Column::Id.eq(deleted))
            .exec(&f.db.conn)
            .await
            .unwrap();

        let told = model_provider_delete_impact_core(&f.db, &f.data_dir, provider.id)
            .await
            .unwrap();
        let taken: Vec<String> = told
            .sources
            .iter()
            .map(|source| source.instance.to_string())
            .collect();
        let (sources, conversations): (&[&str], u32) = if same_as_own {
            (&["codex@gw", "codex"], 3)
        } else {
            (&["codex@gw"], 1)
        };
        assert_eq!(taken, sources);
        assert_eq!(told.conversations, conversations);

        remove_provider(&f.db, &f.data_dir, &f.emitter, provider.id)
            .await
            .unwrap();
        assert!(f.is_removed("codex@gw").await);
        let own = f.row("codex").await;
        assert_eq!(own.is_some_and(|row| row.removed_at.is_some()), same_as_own);
    }
}

/// And whoever is fixed to a source of it, whichever agent's, with the agents
/// that have no other one.
#[tokio::test]
async fn a_providers_deletion_says_who_is_fixed_to_it_and_who_has_none_left() {
    let f = Fixture::new(&[AgentType::Codex, AgentType::Pi]).await;
    let protocol = ProviderProtocol::OpenaiResponses;
    let provider = f.provider("Gateway", protocol).await;
    for kind in [AgentType::Codex, AgentType::Pi] {
        let binding = checked_binding(&provider, kind, protocol, None).unwrap();
        f.put(NewInstance::provider(kind, "gw", binding)).await;
    }
    f.login("pi@work").await;
    fix_an_automation(&f, "Nightly", "codex@gw").await;
    fix_an_automation(&f, "Weekly", "pi@gw").await;
    fix_an_automation(&f, "Daily", "pi@work").await;

    let mut told = model_provider_delete_impact_core(&f.db, &f.data_dir, provider.id)
        .await
        .unwrap();
    told.fixed.sort();
    assert_eq!(told.fixed, ["Nightly", "Weekly"]);
    assert_eq!(told.last, [AgentType::Codex]);
}

/// A provider that is deleted while it is added to an agent: the source goes
/// along, or isn't added.
#[tokio::test]
async fn no_source_is_left_on_a_deleted_provider() {
    for add_first in [true, false] {
        let f = Fixture::new(&[AgentType::Codex]).await;
        let provider = f.provider("Gateway", ProviderProtocol::OpenaiResponses).await;
        let targets = json!([{ "kind": "codex", "protocol": "openai_responses" }]);
        let input = sent(json!({ "providerId": provider.id, "targets": targets }));
        let add = source_add_provider_core(&f.db, &f.emitter, &f.data_dir, input);
        let delete = remove_provider(&f.db, &f.data_dir, &f.emitter, provider.id);
        let deleted = if add_first {
            tokio::join!(add, delete).1
        } else {
            tokio::join!(delete, add).0
        };
        deleted.expect("deleted");
        assert!(f.listed(AgentType::Codex).await.is_empty(), "{add_first}");
    }
}

// ---------------------------------------------------------------------------
// Shared history
// ---------------------------------------------------------------------------

#[cfg(unix)]
mod shadow {
    use super::*;

    const BASE_CONFIG: &str = "model = \"base\"\n";

    /// Codex's own folder, filled, and `codex@work` sharing its history from
    /// the folder Codeg makes for it.
    async fn fixture() -> (Fixture, PathBuf, PathBuf) {
        let f = Fixture::new(&[AgentType::Codex]).await;
        let base = f.own_home(AgentType::Codex);
        fill_home(&base);
        fs::write(base.join("config.toml"), BASE_CONFIG).unwrap();
        f.put(NewInstance {
            account_mode: AccountMode::ShareHistory,
            ..NewInstance::login(AgentType::Codex, "work")
        })
        .await;
        let shadow = f.made_home("codex@work");
        fs::create_dir_all(&shadow).unwrap();
        (f, base, shadow)
    }

    async fn repair(f: &Fixture) {
        source_repair_sharing_core(&f.db, &f.emitter, &f.data_dir, id("codex@work"))
            .await
            .expect("repaired");
    }

    fn assert_base_intact(base: &Path) {
        assert_eq!(
            fs::read_to_string(base.join("config.toml")).unwrap(),
            BASE_CONFIG
        );
        assert!(base.join("sessions").join("rollout.jsonl").is_file());
        assert!(has_login(base));
    }

    /// "Repair shared folder" moves the shadow's own copy aside and links the
    /// base's in its place. Removing the login, which no conversation is on,
    /// moves the shadow to the trash whole, its links as they were, the base
    /// untouched.
    #[tokio::test]
    async fn a_shared_folder_is_repaired_and_removed() {
        let (f, base, shadow) = fixture().await;
        fs::write(shadow.join("config.toml"), "model = \"mine\"\n").unwrap();
        repair(&f).await;
        for name in ["config.toml", "sessions"] {
            assert_eq!(fs::read_link(shadow.join(name)).unwrap(), base.join(name));
        }
        let aside: Vec<String> = fs::read_dir(&shadow)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("config.toml.codeg-conflict-"))
            .collect();
        assert_eq!(aside.len(), 1, "{aside:?}");
        assert_eq!(
            fs::read_to_string(shadow.join(&aside[0])).unwrap(),
            "model = \"mine\"\n"
        );
        fs::write(shadow.join("auth.json"), "shadow-login").unwrap();

        f.remove("codex@work").await;
        assert_base_intact(&base);
        assert!(fs::symlink_metadata(&shadow).is_err(), "moved away");
        let names = f.trashed();
        assert_eq!(names.len(), 1, "{names:?}");
        let moved = shadow_home::trash_dir(&f.data_dir).join(&names[0]);
        assert_eq!(
            fs::read_link(moved.join("sessions")).unwrap(),
            base.join("sessions")
        );
        assert!(!has_login(&moved));
    }

    /// A shadow a conversation is on stays where it is, its links included, so
    /// the threads naming its paths still read; only its own login goes.
    #[tokio::test]
    async fn a_shared_folder_with_history_stays_without_its_login() {
        let (f, base, shadow) = fixture().await;
        repair(&f).await;
        fs::write(shadow.join("auth.json"), "shadow-login").unwrap();
        f.conversation(AgentType::Codex, Some("codex@work")).await;

        f.remove("codex@work").await;
        assert_base_intact(&base);
        assert!(!has_login(&shadow));
        assert_eq!(
            fs::read_link(shadow.join("sessions")).unwrap(),
            base.join("sessions")
        );
        assert!(f.trashed().is_empty());
    }

    /// A login's folder another one's history is laid over stays, with the
    /// login, when it is removed.
    #[tokio::test]
    async fn a_base_stays_while_another_shares_it() {
        let (f, _, _) = fixture().await;
        let base = f.login("codex@base").await;
        f.put(NewInstance {
            account_mode: AccountMode::ShareHistory,
            share_with: Some(id("codex@base")),
            ..NewInstance::login(AgentType::Codex, "over")
        })
        .await;
        let shadow = f.made_home("codex@over");
        fs::create_dir_all(&shadow).unwrap();
        source_repair_sharing_core(&f.db, &f.emitter, &f.data_dir, id("codex@over"))
            .await
            .expect("laid out");

        f.remove("codex@base").await;
        assert!(has_login(&base));
        assert!(shadow.join("sessions").join("rollout.jsonl").is_file());
    }

    /// Shadow homes work here, so Codex offers both ways.
    #[tokio::test]
    async fn codex_offers_shared_history_where_it_works() {
        let (f, _, _) = fixture().await;
        assert_eq!(
            account_modes_offered(&f.db, &f.data_dir, AgentType::Codex).await,
            [AccountMode::SeparateFolder, AccountMode::ShareHistory]
        );
        let shared = json!({ "kind": "codex", "name": "Shared", "shareWith": "codex" });
        let added = f.add_login(shared).await.unwrap();
        let row = f.row(&added.to_string()).await.unwrap();
        assert_eq!(row.account_mode.as_deref(), Some("share_history"));
        assert_eq!(row.share_with.as_deref(), Some("codex"));
    }
}

#[tokio::test]
async fn the_ways_to_keep_a_login_come_from_the_catalog() {
    let f = Fixture::new(&[]).await;
    let modes = |kind: AgentType| account_modes_offered(&f.db, &f.data_dir, kind);
    assert_eq!(modes(AgentType::ClaudeCode).await, [AccountMode::SeparateFolder]);
    assert!(modes(AgentType::OpenCode).await.is_empty());
    assert!(modes(AgentType::custom("my-agent").unwrap()).await.is_empty());
}
