//! A conversation's change of source on the live connections: what the move
//! engine ([`MoveRuntime`]) drives, and what `sources::switch` and
//! `sources::before` go by.
//!
//! A conversation keeps its connection through a move, whichever way its agent
//! is driven: [`SessionHost::release`] lets go of its session,
//! [`SessionHost::open_under`] opens one on the other source, and the turn
//! that goes on is dispatched into it (`connection::session_host`). A
//! conversation on no connection has nothing to swap: the next one opens on
//! the source its row names. Only a new session needs one, to wait there for
//! the conversation's next message: one is opened for it.
//!
//! # Settling
//!
//! The engine writes the row after the new session opened, and rolls it back
//! when something fails. [`MoveRuntime::restore_queue`] is its last word:
//! `AccountMoves::settle` then makes the connection agree with the row. The
//! right session is open (after a rollback, the one that was let go of), the
//! manager's entry and the session view name its source, and prompts are
//! admitted again.
//!
//! A fresh session without a first message stays open beside a row that is
//! still on the old source: the conversation's next message is kept at the
//! send gate and goes out behind the handoff ([`AccountMoves::send_first`]),
//! which commits the move. A connection that ends before that takes the move
//! back with it.
//!
//! # Another agent
//!
//! A connection can't change its agent: a move to another one, and the way back
//! when that comes to nothing, end the conversation's connection and open one in
//! its place ([`another_agent`]). Settling goes by the row there too.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, ConfigChoice, DispatchOutcome, Failure, FailureClass,
    InitialOption, InitialOptionOutcome, Item, ItemBody, ItemId, ItemStatus, LastRoute, MoveError,
    NoticeCode, NoticeSeverity, OptionValue, Request, ResolvedLaunch, SwitchStart,
};
use sea_orm::{DatabaseConnection, EntityTrait};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use self::receipt::Word;
use crate::acp::connection::hosted;
use crate::acp::connection::session_host::{
    self, default_model, known_models, model_option, Opening, SessionHost,
};
use crate::acp::connection::{agent_takes_codeg_mcp, service_of, ConnectionCommand, SpawnSeed};
use crate::acp::emit::emit_with_state;
use crate::acp::ext_launch::LaunchPurpose;
use crate::acp::manager::{ConnectionManager, LiveConnection};
use crate::acp::types::AcpEvent;
use crate::agents::catalog;
use crate::agents::resolver::LaunchCommand;
use crate::commands::acp::{
    resolve_connect_selection, resolve_for_spawn, resolve_launch_for_instance,
};
use crate::commands::conversation_ops::emit_conversation_upsert;
use crate::commands::history_transcript::conversation_items;
use crate::db::entities::conversation;
use crate::db::entities::conversation_instance_move::MoveStatus;
use crate::db::service::personal_agent_service::stored_instance;
use crate::db::service::{
    agent_instance_service, conversation_service, conversation_source_service, folder_service,
};
use crate::db::AppDatabase;
use crate::driver::shell::{NativeFileCheck, SessionTarget};
use crate::driver::turn::{SessionEnd, TurnController};
use crate::driver::{Dispatch, TurnRef};
use crate::models::agent::AgentType;
use crate::moves::{
    self, GoOnTurn, HandoffSend, InstanceView, LiveState, MoveRuntime, NotOpened, OnModel,
    Released, ResumePlan, Resumed,
};
use crate::sources::announce_conversation_source;
use crate::sources::model_match::{matching_choice, ModelInUse};
use crate::sources::picker::{self, Standing};
use crate::sources::route;
use crate::sources::stops::delivered;
use crate::usage_limits;
use crate::web::event_bridge::EventEmitter;

mod another_agent;
mod one_look;
mod receipt;
#[cfg(test)]
mod tests;

pub(crate) use self::another_agent::{drop_mode, Handed, MODE_OPTION};
pub(crate) use self::one_look::OneLook;

/// How long an account that has no session open may take to say which models
/// it offers. Asking goes on behind that, and clients hear when it came.
const MODELS_WAIT: Duration = Duration::from_secs(20);

/// How long the agent may take to stop one background task.
const STOP_WAIT: Duration = Duration::from_secs(10);

/// How long an ACP agent may take to exit.
const CLOSE_WAIT: Duration = Duration::from_secs(10);

/// How long a session may take to open before what waits for it goes on
/// without, and how often that is looked at.
const OPEN_WAIT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 50 });

/// Who a conversation is opened for that nobody has open, where nobody says:
/// no window, which would take it along as it closes.
const OWNER: &str = "web";

/// The model's option in a conversation's saved selection.
pub(crate) const MODEL_OPTION: &str = "model";

// ---------------------------------------------------------------------------
// The sources
// ---------------------------------------------------------------------------

/// The sources a conversation can move between. A seam: the real ones read
/// the user's home.
#[async_trait]
pub(crate) trait Accounts: Send + Sync {
    /// What a session of `instance` is started with (`session_id`: the one it
    /// resumes). Refused when the source can't be used.
    async fn launch(
        &self,
        instance: &AgentInstanceId,
        session_id: Option<&str>,
    ) -> Result<ResolvedLaunch, String>;

    /// How `instance` is set up, without starting anything: also one that is
    /// turned off or deleted.
    async fn describe(&self, instance: &AgentInstanceId) -> Result<ResolvedLaunch, String>;

    /// Whether it could start a session now.
    fn readiness(&self, instance: &AgentInstanceId) -> Standing;

    /// Where it leads now, when that can be told.
    async fn route(&self, instance: &AgentInstanceId) -> Option<LastRoute>;

    /// Have `instance` say which models it offers, by opening a session of its
    /// own.
    async fn ask_models(&self, instance: &AgentInstanceId) -> Vec<ConfigChoice>;

    /// What a connection a move opens on `instance` is started with beside its
    /// launch.
    fn seed(&self, _instance: &AgentInstanceId) -> SpawnSeed {
        SpawnSeed::default()
    }
}

struct RealAccounts {
    db: AppDatabase,
    data_dir: PathBuf,
    manager: ConnectionManager,
    emitter: EventEmitter,
}

/// What `asking` comes to within `wait`. `late` is called with what comes after
/// that.
async fn within<T: Send + 'static>(
    wait: Duration,
    mut asking: JoinHandle<T>,
    late: impl FnOnce(T) + Send + 'static,
) -> Option<T> {
    match tokio::time::timeout(wait, &mut asking).await {
        Ok(said) => said.ok(),
        Err(_) => {
            tokio::spawn(async move {
                if let Ok(said) = asking.await {
                    late(said);
                }
            });
            None
        }
    }
}

#[async_trait]
impl Accounts for RealAccounts {
    async fn launch(
        &self,
        instance: &AgentInstanceId,
        session_id: Option<&str>,
    ) -> Result<ResolvedLaunch, String> {
        resolve_for_spawn(&self.db, instance, session_id, &self.data_dir)
            .await
            .map_err(|error| error.to_string())
    }

    async fn describe(&self, instance: &AgentInstanceId) -> Result<ResolvedLaunch, String> {
        let command = LaunchCommand::default();
        resolve_launch_for_instance(&self.db, instance, command, None, &self.data_dir, true)
            .await
            .map_err(|error| error.to_string())
    }

    fn readiness(&self, instance: &AgentInstanceId) -> Standing {
        picker::standing_of(instance)
    }

    async fn route(&self, instance: &AgentInstanceId) -> Option<LastRoute> {
        route::route_of(&self.db, &self.data_dir, instance).await
    }

    async fn ask_models(&self, instance: &AgentInstanceId) -> Vec<ConfigChoice> {
        let (launch, manager) = match self.launch(instance, None).await {
            Ok(launch) => (launch, self.manager.clone_ref()),
            Err(error) => {
                tracing::info!(target: "codeg_lib::acp::account_moves", %instance, %error,
                    "the source can't be asked for its models");
                return Vec::new();
            }
        };
        let binding = launch.credential_binding.clone();
        let (asked, signed_in) = (instance.clone(), binding.clone());
        // On a task of its own: given up on, it still closes its session, and
        // what it says is kept.
        let asking = tokio::spawn(async move {
            let offered = manager
                .probe_agent_options(None, launch, Default::default())
                .await;
            match offered {
                Ok(offered) => {
                    session_host::note_new_session(&asked, &signed_in, &offered.config_options);
                    known_models(&asked, &signed_in)
                }
                Err(error) => {
                    tracing::info!(target: "codeg_lib::acp::account_moves",
                        instance = %asked, %error,
                        "the source didn't say which models it offers");
                    None
                }
            }
        });
        // Whoever asked went on without it: a card that lists what a stopped
        // conversation can go on with is read again. Only once it is known, or
        // that would ask again, and so on.
        let (emitter, kind) = (self.emitter.clone(), instance.kind());
        let late = move |models: Option<Vec<ConfigChoice>>| {
            if models.is_some() {
                crate::sources::announce(&emitter, kind);
            }
        };
        let said = within(MODELS_WAIT, asking, late).await.flatten();
        // Another one that asked may have heard meanwhile.
        said.or_else(|| known_models(instance, &binding)).unwrap_or_default()
    }
}

/// The provider an account's usage evidence is kept under, as its driver
/// records it. Pi's one login file holds several: `asked` names the one, or
/// `model`, the session's model value (`provider/id`), does.
pub(crate) fn evidence_provider(
    launch: &ResolvedLaunch,
    asked: Option<&str>,
    model: Option<&str>,
) -> String {
    let bound = || {
        launch
            .provider_binding
            .as_ref()
            .map(|binding| binding.provider.as_str())
            .filter(|provider| !provider.is_empty())
    };
    match launch.instance.kind() {
        AgentType::Codex => crate::drivers::codex::limits::provider_of(launch).to_owned(),
        AgentType::Pi => asked
            .or_else(|| model?.split_once('/').map(|(provider, _)| provider))
            .or_else(bound)
            .unwrap_or_default()
            .to_owned(),
        AgentType::ClaudeCode => {
            bound().unwrap_or(usage_limits::evidence::ANTHROPIC).to_owned()
        }
        _ => service_of(launch),
    }
}

/// The model provider `launch`'s sessions run under
/// (`InstanceView::provider`).
fn session_provider(launch: &ResolvedLaunch) -> Option<String> {
    if launch.instance.kind() != AgentType::Codex {
        return launch
            .provider_binding
            .as_ref()
            .map(|binding| binding.provider.clone());
    }
    codex_model_provider(&launch.args).or_else(|| {
        let config = launch.home.get("CODEX_HOME")?.join("config.toml");
        let config: toml::Table = std::fs::read_to_string(config).ok()?.parse().ok()?;
        config.get("model_provider")?.as_str().map(str::to_owned)
    })
}

/// The `model_provider` Codex's arguments set last.
fn codex_model_provider(args: &[String]) -> Option<String> {
    args.iter().rev().find_map(|arg| {
        let pair = arg.strip_prefix("--config=").unwrap_or(arg);
        let value = pair.trim_start().strip_prefix("model_provider")?;
        let value = value.trim_start().strip_prefix('=')?.trim();
        let value = value.trim_matches('"').trim_matches('\'');
        (!value.is_empty()).then(|| value.to_owned())
    })
}

// ---------------------------------------------------------------------------
// The runtime
// ---------------------------------------------------------------------------

/// Moves conversations between sources on `manager`'s connections. One per
/// process ([`install`]).
pub struct AccountMoves {
    me: Weak<Self>,
    pub(crate) manager: ConnectionManager,
    pub(crate) db: AppDatabase,
    pub(crate) data_dir: PathBuf,
    pub(crate) emitter: EventEmitter,
    pub(crate) accounts: Arc<dyn Accounts>,
    /// The conversations that couldn't go back to the source an automatic
    /// switch had left: tried once, until they are switched again.
    not_back: Mutex<HashSet<i32>>,
    /// The conversations whose agent changes right now.
    leaving: Mutex<HashMap<i32, another_agent::Leaving>>,
    /// The messages they go to the next one with.
    handed: Mutex<HashMap<i32, Handed>>,
}

/// Put moves on `manager`'s connections, for the whole process. Once, at
/// startup, before any connection opens.
pub fn install(
    manager: ConnectionManager,
    db: &DatabaseConnection,
    data_dir: PathBuf,
    emitter: EventEmitter,
) {
    let accounts = Arc::new(RealAccounts {
        db: AppDatabase { conn: db.clone() },
        data_dir: data_dir.clone(),
        manager: manager.clone_ref(),
        emitter: emitter.clone(),
    });
    AccountMoves::new(manager, db, data_dir, emitter, accounts);
}

/// The model a conversation runs on: its source's value, and what that is.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ModelNow {
    pub value: Option<String>,
    pub model: ModelInUse,
}

/// What a conversation goes on with on another source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelGoes {
    /// That source's value; `None`: whatever it starts new sessions with.
    pub value: Option<String>,
    /// It is the model the conversation is on, or that has none to choose.
    pub same: bool,
}

impl AccountMoves {
    /// On `manager`'s connections from now on.
    pub(crate) fn new(
        manager: ConnectionManager,
        db: &DatabaseConnection,
        data_dir: PathBuf,
        emitter: EventEmitter,
        accounts: Arc<dyn Accounts>,
    ) -> Arc<Self> {
        let account_moves = Arc::new_cyclic(|me| Self {
            me: me.clone(),
            manager: manager.clone_ref(),
            db: AppDatabase { conn: db.clone() },
            data_dir,
            emitter,
            accounts,
            not_back: Mutex::default(),
            leaving: Mutex::default(),
            handed: Mutex::default(),
        });
        manager.install_moves(Arc::clone(&account_moves));
        account_moves
    }

    pub(crate) async fn row(&self, conversation_id: i32) -> Result<conversation::Model, MoveError> {
        conversation::Entity::find_by_id(conversation_id)
            .one(&self.db.conn)
            .await
            .map_err(failed)?
            .ok_or_else(|| failed(format!("there is no conversation {conversation_id}")))
    }

    /// Where `instance` leads now, when that can be told.
    pub(crate) async fn route(&self, instance: &AgentInstanceId) -> Option<LastRoute> {
        self.accounts.route(instance).await
    }

    /// The conversation's last message went where its session was opened.
    pub(crate) async fn note_route(&self, conversation_id: i32, host: &SessionHost) {
        let Some(route) = host.route() else {
            return;
        };
        let conn = &self.db.conn;
        let noted =
            conversation_source_service::set_last_route(conn, conversation_id, Some(&route)).await;
        if let Err(error) = noted {
            tracing::warn!(target: "codeg_lib::acp::account_moves",
                conversation_id, %error, "where the conversation's message went wasn't noted");
        }
    }

    /// The conversation couldn't go back; `false`: that was known.
    pub(crate) fn note_not_back(&self, conversation_id: i32) -> bool {
        lock(&self.not_back).insert(conversation_id)
    }

    pub(crate) fn could_not_go_back(&self, conversation_id: i32) -> bool {
        lock(&self.not_back).contains(&conversation_id)
    }

    /// It is somewhere else now.
    pub(crate) fn may_go_back(&self, conversation_id: i32) {
        lock(&self.not_back).remove(&conversation_id);
    }

    /// The connection of the conversation.
    pub(crate) async fn hosting(
        &self,
        conversation_id: i32,
    ) -> Option<(LiveConnection, Arc<SessionHost>)> {
        let live = self.manager.connection_of(conversation_id).await?;
        let host = session_host::of(&live.id)?;
        Some((live, host))
    }

    // ── Settling ────────────────────────────────────────────────────────

    /// The engine is done with the conversation: have its connection agree
    /// with its row (see the module docs).
    async fn settle(&self, conversation_id: i32) {
        let lock = moves::conversation_lock(conversation_id);
        let guard = lock.lock().await;
        emit_conversation_upsert(&self.emitter, &self.db.conn, conversation_id).await;
        announce_conversation_source(&self.emitter, conversation_id);
        let Some(live) = self.manager.connection_of(conversation_id).await else {
            drop(guard);
            // It ended meanwhile, and a fresh session that waited with it.
            self.drop_waiting(conversation_id).await;
            if self.ended_elsewhere(conversation_id).await {
                self.open_again(conversation_id).await;
            }
            return;
        };
        let Some(host) = session_host::of(&live.id)
            .filter(|host| host.is_moving() || host.arrives())
        else {
            return;
        };
        if let Err(error) = self.settle_on(&live, &host, conversation_id).await {
            let kind = host.launch().instance.kind();
            let goes_on = self.row(conversation_id).await.and_then(|row| source_of(&row));
            if !host.arrives() && goes_on.is_ok_and(|on| on.kind() != kind) {
                // The agent it leaves is still there, and has it back once the
                // change is given up.
                self.note_stopped(conversation_id, error.into());
                return;
            }
            tracing::warn!(target: "codeg_lib::acp::account_moves",
                conversation_id, %error,
                "after a move, no session could be opened: closing the connection");
            let agent_type = live.state.read().await.agent_type.to_string();
            emit_with_state(
                &live.state,
                &live.emitter,
                AcpEvent::Error {
                    message: error.to_string(),
                    agent_type,
                    code: None,
                    details: None,
                    terminal: true,
                },
            )
            .await;
            host.finish_move();
            let _ = self.manager.let_go(&live.id).await;
        }
    }

    async fn settle_on(
        &self,
        live: &LiveConnection,
        host: &Arc<SessionHost>,
        conversation_id: i32,
    ) -> Result<(), MoveError> {
        let conn = &self.db.conn;
        let row = self.row(conversation_id).await?;
        let on = source_of(&row)?;
        let external_id = row.external_id.filter(|id| !id.is_empty());
        let open = host.shell().has_session();
        if open && moves::waiting_handoff(conn, conversation_id).await?.is_some() {
            // The clients see where the next message goes; the manager's entry
            // stays with the row.
            host.tell_source();
            if let Some(me) = self.me.upgrade() {
                host.wait_for_first(me, conversation_id, external_id);
            }
            return Ok(());
        }
        if host.launch().instance.kind() != on.kind() {
            return self.open_by_row(conversation_id).await;
        }
        let was_on = host.previous_instance();
        if open && host.launch().instance != on {
            // The row went back, and what was opened couldn't be let go of.
            host.release(SessionEnd::Closed { failure: None }).await?;
        }
        if !host.shell().has_session() {
            let reopened = was_on.as_ref() == Some(&on) && host.reopen_previous().await?;
            if !reopened {
                self.open_as_saved(host, conversation_id, &on, external_id)
                    .await?;
            }
        }
        self.now_on(live, host).await;
        if was_on.is_some() {
            self.show_boundary(host, conversation_id, &on).await;
            show_once(host);
        }
        let arrived = host.arrives();
        host.finish_move();
        if arrived {
            self.keep_selection(host, conversation_id, None).await;
        }
        Ok(())
    }

    /// Open the session the conversation's row names, on the source it names.
    async fn open_as_saved(
        &self,
        host: &Arc<SessionHost>,
        conversation_id: i32,
        on: &AgentInstanceId,
        external_id: Option<String>,
    ) -> Result<(), MoveError> {
        let conn = &self.db.conn;
        let launch = self
            .accounts
            .launch(on, external_id.as_deref())
            .await
            .map_err(failed)?;
        let segment = hosted::current_segment(Some(conn), Some(conversation_id), on).await;
        let options = host
            .previous_session()
            .map(|(_, options)| options)
            .unwrap_or_default();
        let session = match &external_id {
            Some(session_id) => SessionTarget::Resume {
                session_id: session_id.clone(),
                store: None,
            },
            None => SessionTarget::New,
        };
        let route = self.route(on).await;
        let from_elsewhere = host.leaves_for(on, route.as_ref());
        let opened = host
            .open_under(
                launch,
                Opening {
                    session,
                    segment,
                    options,
                    boundary: None,
                    route,
                    from_elsewhere,
                },
            )
            .await?;
        if external_id.is_none() {
            // Nobody else writes it while the conversation moves.
            host.note_opened(&opened.session_id);
            conversation_service::bind_external_id(
                conn,
                conversation_id,
                &opened.session_id,
                &[],
            )
            .await
            .map_err(failed)?;
            emit_conversation_upsert(&self.emitter, conn, conversation_id).await;
        }
        Ok(())
    }

    /// The manager's entry and the session view name the source the session
    /// runs on.
    async fn now_on(&self, live: &LiveConnection, host: &SessionHost) {
        let on = host.launch().instance;
        self.manager
            .set_instance(&live.id, on, host.fingerprint())
            .await;
        host.tell_source();
    }

    /// The divider of a move that goes on in the same native session, as
    /// history gives it; a fresh one's came with its session.
    async fn show_boundary(
        &self,
        host: &SessionHost,
        conversation_id: i32,
        on: &AgentInstanceId,
    ) {
        let committed = MoveStatus::Committed;
        match moves::last_boundary(&self.db.conn, conversation_id, committed).await {
            Ok(Some(last)) if last.to_instance == *on && !last.method.opens_segment() => {
                let item = last.item(&host.segment());
                host.publish(AgentEvent::ItemUpsert { item });
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(target: "codeg_lib::acp::account_moves",
                conversation_id, %error, "the move couldn't be read"),
        }
    }

    /// A new session that waited here is let go of: its divider goes with it.
    async fn withdraw_boundary(&self, host: &SessionHost, conversation_id: i32) {
        if !host.waits_for_first() {
            return;
        }
        let pending = MoveStatus::Pending;
        match moves::last_boundary(&self.db.conn, conversation_id, pending).await {
            Ok(Some(boundary)) => host.publish(AgentEvent::ItemClose {
                item_id: boundary.item_id(&host.segment()),
                status: ItemStatus::Retracted,
            }),
            Ok(None) => {}
            Err(error) => tracing::warn!(target: "codeg_lib::acp::account_moves",
                conversation_id, %error, "the move couldn't be read"),
        }
    }

    // ── Models ──────────────────────────────────────────────────────────

    /// The models `instance` offers, asked for when none of its sessions said.
    pub(crate) async fn models(&self, instance: &AgentInstanceId) -> Vec<ConfigChoice> {
        let known = match self.accounts.describe(instance).await {
            Ok(launch) => known_models(instance, &launch.credential_binding),
            Err(_) => return Vec::new(),
        };
        match known {
            Some(models) => models,
            None => self.accounts.ask_models(instance).await,
        }
    }

    /// The model the conversation runs on, on `on`: its session's, or the one
    /// saved with it while nobody has it open.
    pub(crate) async fn model_now(&self, conversation_id: i32, on: &AgentInstanceId) -> ModelNow {
        if let Some((_, host)) = self.hosting(conversation_id).await {
            if host.is_open() && host.launch().instance == *on {
                return ModelNow::of(&host);
            }
        }
        let Some(value) = self.saved_model(conversation_id).await else {
            return ModelNow::default();
        };
        let known = match self.accounts.describe(on).await {
            Ok(launch) => known_models(on, &launch.credential_binding).unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        let model = known
            .iter()
            .find(|choice| choice.value == value)
            .map(|choice| ModelInUse {
                model_id: choice.model_id.clone(),
                context_window: choice.context_window,
                by_id_only: !is_native(on.kind()) && choice.context_window.is_none(),
            })
            .unwrap_or_default();
        ModelNow {
            value: Some(value),
            model,
        }
    }

    async fn saved_model(&self, conversation_id: i32) -> Option<String> {
        let saved = conversation_service::get_selector_state(&self.db.conn, conversation_id)
            .await
            .inspect_err(|error| {
                tracing::warn!(target: "codeg_lib::acp::account_moves",
                    conversation_id, %error, "the conversation's model couldn't be read");
            });
        saved.ok()??.in_force().config_values.remove(MODEL_OPTION)
    }

    /// What the conversation goes on with on `to`: the same model where `to`
    /// has it ([`same_model`]), else the one it was on when it left `to`
    /// before, else the one the user has `to` use instead.
    pub(crate) async fn model_on(
        &self,
        conversation_id: i32,
        now: &ModelNow,
        to: &AgentInstanceId,
    ) -> ModelGoes {
        let Some(value) = now.value.as_deref() else {
            return ModelGoes {
                value: None,
                same: true,
            };
        };
        let choices = self.models(to).await;
        let conn = &self.db.conn;
        let left = moves::last_left(conn, conversation_id, to).await.ok().flatten();
        if let Some(value) = same_model(value, left.as_deref(), &now.model, &choices) {
            return ModelGoes {
                value: Some(value),
                same: true,
            };
        }
        let instead = match left {
            Some(left) => Some(left),
            None => agent_instance_service::get_row(conn, to)
                .await
                .ok()
                .flatten()
                .and_then(|row| row.fallback_model),
        };
        ModelGoes {
            value: instead,
            same: false,
        }
    }

    // ── A fresh session that waits ──────────────────────────────────────

    /// The conversation's next message came while a fresh session waited for
    /// it: send it behind the handoff, which commits the move. Called by the
    /// send gate, which kept the message ([`SessionHost::keep_first`]).
    pub(crate) async fn send_first(&self, host: &Arc<SessionHost>, conversation_id: i32) {
        let first = host.first_message().unwrap_or_default();
        let to = host.launch().instance;
        let sent =
            moves::commit_pending_handoff_on_send(&self.db.conn, self, conversation_id, &first)
                .await;
        if matches!(&sent, Ok(HandoffSend::Committed(outcome)) if !outcome.pending) {
            self.note_route(conversation_id, host).await;
        }
        let stays = match sent {
            Ok(HandoffSend::NoPendingMove | HandoffSend::Committed(_)) => None,
            Ok(
                HandoffSend::NotCommitted { dispatch } | HandoffSend::Unsettled { dispatch },
            ) => Some(match dispatch {
                DispatchOutcome::Rejected { failure } => failure.message,
                _ => "the new session didn't confirm the message".to_owned(),
            }),
            Err(error) => Some(error.to_string()),
        };
        self.settle(conversation_id).await;
        if let Some(error) = stays {
            if let Some((_, host)) = self.hosting(conversation_id).await {
                tell_stays(&host, &to, error);
            }
        }
        // It went nowhere: no fresh session waited any more.
        let Some(command) = host.take_first() else {
            return;
        };
        let commands = self
            .manager
            .live_connection(host.shell().connection_id())
            .await
            .map(|live| live.commands);
        if let Some(commands) = commands {
            let _ = commands.send(command).await;
        }
    }

    /// Roll back the fresh session that waited on a connection that is gone.
    pub(crate) async fn drop_waiting(&self, conversation_id: i32) {
        let hosting = self.hosting(conversation_id).await;
        if hosting.is_some_and(|(_, host)| host.waits_for_first()) {
            // It waits on another connection by now.
            return;
        }
        let dropped = moves::drop_waiting_handoff(&self.db.conn, self, conversation_id).await;
        if let Err(error) = dropped {
            tracing::warn!(target: "codeg_lib::acp::account_moves",
                conversation_id, %error, "a waiting move couldn't be rolled back");
        }
        emit_conversation_upsert(&self.emitter, &self.db.conn, conversation_id).await;
        announce_conversation_source(&self.emitter, conversation_id);
    }

    // ── A session of its own ────────────────────────────────────────────

    /// A conversation that hasn't begun starts on `to` instead, on `picked` or
    /// not at all where a model was picked with it: nothing to move, only
    /// another session on its connection. On an error it is where it was.
    pub(crate) async fn start_on(
        &self,
        live: &LiveConnection,
        host: &Arc<SessionHost>,
        to: &AgentInstanceId,
        picked: Option<&str>,
    ) -> Result<(), MoveError> {
        let launch = self.accounts.launch(to, None).await.map_err(failed)?;
        let now = ModelNow::of(host);
        let model = match (picked, now.value.as_deref()) {
            (Some(picked), _) => Some(picked.to_owned()),
            (None, Some(value)) => same_model(value, None, &now.model, &self.models(to).await),
            (None, None) => None,
        };
        let route = self.route(to).await;
        host.release(SessionEnd::Closed { failure: None }).await?;
        let opening = Opening {
            session: SessionTarget::New,
            segment: host.segment(),
            options: host.options_for(model.as_deref()),
            boundary: None,
            route,
            from_elsewhere: false,
        };
        let opened = open_on_model(host, launch, opening, picked).await;
        if opened.is_err() {
            if let Err(error) = host.reopen_previous().await {
                tracing::warn!(target: "codeg_lib::acp::account_moves",
                    connection_id = %live.id, %error,
                    "the chat's session couldn't be opened again");
                host.finish_move();
                let _ = self.manager.let_go(&live.id).await;
                return Err(error);
            }
        }
        self.now_on(live, host).await;
        host.finish_move();
        opened.map(drop).map_err(|not_opened| not_opened.error)
    }

    /// Nobody has the conversation open, and it goes on in a new session on
    /// `target`: open a connection of `owner`'s for that to wait on.
    async fn open_for_fresh(
        &self,
        conversation_id: i32,
        target: &AgentInstanceId,
        owner: Option<&str>,
    ) -> Result<Arc<SessionHost>, MoveError> {
        let conn = &self.db.conn;
        let row = self.row(conversation_id).await?;
        let on = source_of(&row)?;
        let folder = folder_service::get_folder_by_id(conn, row.folder_id)
            .await
            .map_err(failed)?
            .ok_or_else(|| failed("the conversation's folder is gone"))?;
        let launch = self.accounts.launch(target, None).await.map_err(failed)?;
        let mut selection = resolve_connect_selection(
            conn,
            &self.manager,
            target,
            Some(conversation_id),
            None,
            None,
            BTreeMap::new(),
        )
        .await;
        // The one of the source it leaves.
        selection.config_values.remove(MODEL_OPTION);
        let seed = SpawnSeed {
            conversation_id: Some(conversation_id),
            folder_id: Some(row.folder_id),
            moved_here: true,
            ..self.accounts.seed(target)
        };
        let spawned = self
            .manager
            .spawn_agent_seeded(
                LaunchPurpose::Session,
                target.clone(),
                Some(folder.path),
                None,
                launch,
                owner.unwrap_or(OWNER).to_owned(),
                self.emitter.clone(),
                selection.mode_id,
                selection.config_values,
                seed,
            )
            .await
            .map_err(failed)?;
        let id = spawned.connection_id;
        let ready = async {
            let host = session_host::of(&id).filter(|_| spawned.failure.is_none())?;
            wait_until_open(&host).await.then_some(host)
        };
        let Some(host) = ready.await else {
            let _ = self.manager.let_go(&id).await;
            return Err(failed("the new session couldn't be opened"));
        };
        self.manager
            .set_instance(&id, on, host.fingerprint())
            .await;
        let bound = self
            .manager
            .bind_selection_conversation(&id, conversation_id, selection.composer_mode_id)
            .await;
        let released = match bound {
            Ok(()) => host
                .release(SessionEnd::Closed { failure: None })
                .await
                .map(drop),
            Err(error) => Err(failed(error)),
        };
        if let Err(error) = released {
            let _ = self.manager.let_go(&id).await;
            return Err(error);
        }
        Ok(host)
    }
}

impl ModelNow {
    pub(crate) fn of(host: &SessionHost) -> Self {
        Self {
            value: host.model_value(),
            model: host.model_in_use(),
        }
    }
}

/// The value of `choices` that is the model `value`, which is `model`: the same
/// one by what is known of it, else the same name of nothing else. Where
/// several are the same one (OpenCode's own settings can have a model from two
/// services), it is `value` itself, else `left`, which the conversation was on
/// there before.
fn same_model(
    value: &str,
    left: Option<&str>,
    model: &ModelInUse,
    choices: &[ConfigChoice],
) -> Option<String> {
    let at = |value: &str| choices.iter().find(|choice| choice.value == value);
    let known = [Some(value), left]
        .into_iter()
        .flatten()
        .filter_map(at)
        .filter(|choice| choice.model_id == model.model_id)
        .find_map(|choice| matching_choice(model, std::slice::from_ref(choice)));
    if let Some(same) = known.or_else(|| matching_choice(model, choices)) {
        return Some(same);
    }
    let named = at(value)?;
    let another = model
        .model_id
        .as_deref()
        .zip(named.model_id.as_deref())
        .is_some_and(|(one, other)| one != other);
    let smaller = model
        .context_window
        .zip(named.context_window)
        .is_some_and(|(had, has)| has < had - had / 100);
    (!another && !smaller).then(|| named.value.clone())
}

fn is_native(kind: AgentType) -> bool {
    catalog::record(kind).is_some_and(|record| record.protocol.is_native())
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn failed(error: impl ToString) -> MoveError {
    MoveError::Failed {
        message: error.to_string(),
    }
}

/// The source the conversation's row names.
pub(crate) fn source_of(row: &conversation::Model) -> Result<AgentInstanceId, MoveError> {
    stored_instance(&row.agent_type, row.agent_instance.as_deref())
        .ok_or_else(|| failed(format!("conversation {} has no known agent", row.id)))
}

/// Whether the connection's session opened, waited for a while.
pub(crate) async fn wait_until_open(host: &SessionHost) -> bool {
    wait_while_opening(host, |_| false).await
}

/// As [`wait_until_open`], but not for an answer of the user's.
pub(crate) async fn opens_by_itself(host: &SessionHost) -> bool {
    wait_while_opening(host, SessionHost::asks_first).await
}

async fn wait_while_opening(host: &SessionHost, unless: impl Fn(&SessionHost) -> bool) -> bool {
    let opening = async {
        while !host.is_open() && host.shell().close_cause().is_none() && !unless(host) {
            tokio::time::sleep(POLL).await;
        }
    };
    let _ = tokio::time::timeout(OPEN_WAIT, opening).await;
    host.is_open()
}

/// The message a new session began with may be the one the session before never
/// answered: it shows once, where it is answered, as in the saved history.
fn show_once(host: &SessionHost) {
    let again = host.shell().read_transcript(|transcript| {
        let items: Vec<&Item> = transcript.items().collect();
        let divider = items
            .iter()
            .rposition(|item| matches!(item.body, ItemBody::SegmentBoundary { .. }))?;
        let (before, after) = (&items[..divider], &items[divider + 1..]);
        moves::said_again(before.iter().copied(), after.iter().copied())
    });
    if let Some(item_id) = again {
        let status = ItemStatus::Retracted;
        host.publish(AgentEvent::ItemClose { item_id, status });
    }
}

/// Say that the conversation stays where it is, though it was to go to `to`,
/// and nobody asked for that just now.
pub(crate) fn tell_stays(host: &SessionHost, to: &AgentInstanceId, error: String) {
    let item = Item {
        id: ItemId::new(format!("codeg:move:{}", uuid::Uuid::new_v4())),
        turn_id: None,
        parent_id: None,
        status: ItemStatus::Completed,
        at: Some(Utc::now()),
        body: ItemBody::Notice {
            severity: NoticeSeverity::Warning,
            text: format!("The conversation stays on its connection: {error}"),
            detail: None,
            code: Some(NoticeCode::NotSwitched),
            params: BTreeMap::from([
                ("to".to_owned(), to.to_string()),
                ("error".to_owned(), error),
            ]),
        },
    };
    host.publish(AgentEvent::ItemUpsert { item });
}

/// Say that the conversation goes on with `to` knowing only the latest, though all
/// of it was to go along.
pub(crate) fn tell_not_whole(host: &SessionHost, to: &AgentInstanceId) {
    let item = Item {
        id: ItemId::new(format!("codeg:move:{}", uuid::Uuid::new_v4())),
        turn_id: None,
        parent_id: None,
        status: ItemStatus::Completed,
        at: Some(Utc::now()),
        body: ItemBody::Notice {
            severity: NoticeSeverity::Warning,
            text: "The whole conversation couldn't be kept: only its latest part went along"
                .to_owned(),
            detail: None,
            code: Some(NoticeCode::NotKeptWhole),
            params: BTreeMap::from([("to".to_owned(), to.to_string())]),
        },
    };
    host.publish(AgentEvent::ItemUpsert { item });
}

/// Open a session under `launch`. One that doesn't confirm `only`, the model
/// asked for, is let go of again: nobody agreed to another.
async fn open_on_model(
    host: &Arc<SessionHost>,
    launch: ResolvedLaunch,
    opening: Opening,
    only: Option<&str>,
) -> Result<String, NotOpened> {
    let instance = launch.instance.clone();
    let id = host.model_option_id();
    let session = true;
    let opened = host
        .open_under(launch, opening)
        .await
        .map_err(|error| NotOpened { error, session })?;
    let confirmed = opened
        .initial_options
        .iter()
        .any(|option| option.id == id && option.outcome == InitialOptionOutcome::Confirmed);
    if let Some(model) = only.filter(|_| !confirmed) {
        host.release(SessionEnd::Continued).await?;
        return Err(failed(format!("{instance} didn't start on {model}")).into());
    }
    Ok(opened.session_id)
}

impl SessionHost {
    /// The id of the model option, as the agent names it.
    fn model_option_id(&self) -> String {
        self.shell()
            .read_transcript(|transcript| {
                let options = transcript.session().options.as_deref()?;
                model_option(options).map(|(id, ..)| id.to_owned())
            })
            .unwrap_or_else(|| MODEL_OPTION.to_owned())
    }

    /// The options of the session that was let go of, with `model` in place of
    /// its model (`None`: without one, the source's default).
    fn options_for(&self, model: Option<&str>) -> Vec<InitialOption> {
        let options = self
            .previous_session()
            .map(|(_, options)| options)
            .unwrap_or_default();
        with_model(options, &self.model_option_id(), model)
    }
}

/// `options` with the model option `id` at `model`, or without it.
fn with_model(
    mut options: Vec<InitialOption>,
    id: &str,
    model: Option<&str>,
) -> Vec<InitialOption> {
    let at = options.iter().position(|option| option.id == id);
    match (at, model) {
        (Some(at), Some(model)) => options[at].value = OptionValue::String(model.to_owned()),
        (Some(at), None) => {
            options.remove(at);
        }
        (None, Some(model)) => options.push(InitialOption {
            id: id.to_owned(),
            value: OptionValue::String(model.to_owned()),
        }),
        (None, None) => {}
    }
    options
}

// ---------------------------------------------------------------------------
// What the move engine drives
// ---------------------------------------------------------------------------

#[async_trait]
impl MoveRuntime for AccountMoves {
    async fn instance_view(&self, instance: &AgentInstanceId) -> Result<InstanceView, MoveError> {
        let launch = self.accounts.describe(instance).await.map_err(failed)?;
        let of = launch.clone();
        let provider = tokio::task::spawn_blocking(move || session_provider(&of))
            .await
            .map_err(failed)?;
        Ok(InstanceView {
            launch,
            ready: self.accounts.readiness(instance) == Standing::Ready,
            provider,
            route: self.route(instance).await,
        })
    }

    async fn conversation_state(&self, conversation_id: i32) -> LiveState {
        let Some(live) = self.manager.connection_of(conversation_id).await else {
            return LiveState::default();
        };
        let Some(host) = session_host::of(&live.id) else {
            return acp_state(&live).await;
        };
        let status = host.shell().turn_status();
        // What another program wrote since is shown first, and then belongs to
        // what moves. In the middle of a turn the agent itself is writing.
        let native_file = match hosted::of(&live.id) {
            Some(hosted) if status.open.is_none() => {
                hosted.reload_if_free().await;
                hosted.shell().check_native_file()
            }
            _ => None,
        };
        let running_turn = status.open.map(|open| open.turn);
        let latest_turn = running_turn
            .clone()
            .or_else(|| status.last_terminal.map(|last| last.turn));
        let (turn_requests, last_item) = host.shell().read_transcript(|transcript| {
            let requests = transcript.open_requests().iter();
            let requests = requests.filter(|request| ends_with_its_turn(request)).count();
            let last = transcript
                .items()
                .filter(|item| {
                    !matches!(
                        item.body,
                        ItemBody::SegmentBoundary { .. } | ItemBody::Notice { .. }
                    )
                })
                .last()
                .map(|item| item.id.clone());
            (u32::try_from(requests).unwrap_or(u32::MAX), last)
        });
        LiveState {
            connected: true,
            running_turn,
            latest_turn,
            turn_requests,
            background_tasks: host.background_tasks(),
            ends_with_connection: self.ends_with(&live).await,
            native_file: native_file.filter(|check| *check == NativeFileCheck::Changed),
            last_item,
        }
    }

    async fn stop_background(&self, conversation_id: i32) -> Vec<String> {
        let Some((live, host)) = self.hosting(conversation_id).await else {
            return Vec::new();
        };
        let stopped = host.background_tasks();
        let running = || {
            host.shell().read_transcript(|transcript| {
                transcript
                    .items()
                    .filter(|item| item.status == ItemStatus::InProgress)
                    .filter_map(|item| match &item.body {
                        ItemBody::BackgroundTask {
                            task_id, can_stop, ..
                        } => Some((item.id.clone(), task_id.clone(), *can_stop)),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
        };
        for (_, task_id, can_stop) in running() {
            if !can_stop {
                continue;
            }
            let stop = self.manager.stop_async_task(&live.id, &task_id);
            if !matches!(tokio::time::timeout(STOP_WAIT, stop).await, Ok(Ok(true))) {
                tracing::info!(target: "codeg_lib::acp::account_moves",
                    conversation_id, task_id,
                    "a background task didn't stop: it ends with its session");
            }
        }
        // What didn't say so itself ends with the session about to close.
        for (item_id, ..) in running() {
            let status = ItemStatus::Cancelled;
            host.publish(AgentEvent::ItemClose { item_id, status });
        }
        stopped
    }

    async fn release(&self, conversation_id: i32, goes_on: bool) -> Result<Released, MoveError> {
        let Some(live) = self.manager.connection_of(conversation_id).await else {
            return Ok(Released::default());
        };
        let Some(host) = session_host::of(&live.id) else {
            // Closing already: its process writes the conversation until it is
            // gone.
            let _ = self.manager.let_go(&live.id).await;
            let gone = async {
                while live.child_pid.load(Ordering::SeqCst) != 0 {
                    tokio::time::sleep(POLL).await;
                }
            };
            return match tokio::time::timeout(CLOSE_WAIT, gone).await {
                Ok(()) => Ok(Released::default()),
                Err(_) => Err(failed("the conversation's agent didn't stop")),
            };
        };
        let end = if goes_on {
            SessionEnd::Continued
        } else {
            // No turn is open, but for the message a fresh session was opened
            // with, when that didn't take.
            SessionEnd::Closed {
                failure: Some(Failure::new(
                    FailureClass::Request,
                    "The new session didn't take this message. The conversation stays on its \
                     connection: send it again.",
                )),
            }
        };
        self.withdraw_boundary(&host, conversation_id).await;
        let withdrawn_requests = host.release(end).await?;
        Ok(Released { withdrawn_requests })
    }

    async fn saved_end(&self, conversation_id: i32) -> Option<ItemId> {
        self.last_saved(conversation_id).await
    }

    async fn resume_under(
        &self,
        conversation_id: i32,
        target: &AgentInstanceId,
        plan: ResumePlan,
        model: &OnModel,
        start: &SwitchStart,
    ) -> Result<Resumed, NotOpened> {
        let hosting = self.hosting(conversation_id).await;
        let another = self
            .host_for_another(conversation_id, hosting.as_ref(), target, model, start)
            .await?;
        let host = match (another, hosting, &plan) {
            (Some(host), ..) => host,
            (None, Some((_, host)), _) => host,
            // Whoever opens the conversation next opens it there.
            (None, None, ResumePlan::Existing { session_id, .. }) => {
                return Ok(Resumed {
                    session_id: session_id.clone(),
                })
            }
            (
                None,
                None,
                ResumePlan::NewSession { owner, .. }
                | ResumePlan::Returned { owner, .. }
                | ResumePlan::Copied { owner, .. },
            ) => {
                let owner = owner.as_deref();
                self.open_for_fresh(conversation_id, target, owner).await?
            }
        };
        let options = match model {
            // The session says itself what it makes of the selection.
            OnModel::AsItWas => host
                .previous_session()
                .map(|(_, options)| options)
                .unwrap_or_default(),
            model => host.options_for(model.value()),
        };
        let route = self.route(target).await;
        let from_elsewhere = match &plan {
            ResumePlan::Returned { session_id, .. } => {
                moves::was_on_another(&self.db.conn, conversation_id, session_id, target)
                    .await
                    .map_err(failed)?
            }
            ResumePlan::Copied { .. } => true,
            _ => host.leaves_for(target, route.as_ref()),
        };
        let goes_on = matches!(
            plan,
            ResumePlan::Existing { .. } | ResumePlan::Copied { .. }
        );
        let (session, segment, boundary) = match plan {
            ResumePlan::Existing { session_id, store } => {
                let segment = match host.previous_session() {
                    Some((segment, _)) => segment,
                    None => host.segment(),
                };
                let session = SessionTarget::Resume { session_id, store };
                (session, segment, None)
            }
            ResumePlan::Copied {
                session_id,
                store,
                ancestors,
                ..
            } => {
                // The connection may have been opened for this just now.
                let conn = Some(&self.db.conn);
                let segment = hosted::current_segment(conn, Some(conversation_id), target).await;
                let session = SessionTarget::Copied {
                    session_id,
                    store,
                    ancestors,
                };
                (session, segment, None)
            }
            ResumePlan::Returned {
                session_id,
                store,
                segment,
                ..
            } => {
                let pending = MoveStatus::Pending;
                let boundary = moves::last_boundary(&self.db.conn, conversation_id, pending)
                    .await
                    .map_err(failed)?;
                let session = SessionTarget::Resume { session_id, store };
                (session, segment, boundary)
            }
            ResumePlan::NewSession { segment, .. } => {
                let pending = MoveStatus::Pending;
                let boundary = moves::last_boundary(&self.db.conn, conversation_id, pending)
                    .await
                    .map_err(failed)?;
                (SessionTarget::New, segment, boundary)
            }
        };
        let resumed = match &session {
            SessionTarget::Resume { session_id, .. }
            | SessionTarget::Copied { session_id, .. } => Some(session_id.as_str()),
            _ => None,
        };
        let launch = self
            .accounts
            .launch(target, resumed)
            .await
            .map_err(failed)?;
        let opening = Opening {
            session,
            segment,
            options,
            boundary,
            route,
            from_elsewhere,
        };
        let only = match model {
            OnModel::Only(value) => Some(value.as_str()),
            _ => None,
        };
        let session_id = match open_on_model(&host, launch, opening, only).await {
            Ok(session_id) => session_id,
            Err(mut not_opened) => {
                // Who closed the conversation meanwhile wants no other opened.
                not_opened.session &= self.hosting(conversation_id).await.is_some();
                return Err(not_opened);
            }
        };
        if !goes_on {
            host.note_opened(&session_id);
        }
        if host.arrives() {
            self.has_arrived(conversation_id, &host, start).await?;
        }
        Ok(Resumed { session_id })
    }

    async fn send_handoff(
        &self,
        conversation_id: i32,
        handoff: &str,
        _first_message: &str,
        turn: Option<GoOnTurn<'_>>,
    ) -> DispatchOutcome {
        let Some((live, host)) = self.hosting(conversation_id).await else {
            return not_sent("the conversation's connection ended");
        };
        let sent = match turn {
            Some(next) => send_attempt(&host, handoff, next).await,
            None => {
                let admitted = self.admit_handed(conversation_id, &live, &host).await;
                if let Some(outcome) = admitted {
                    return outcome;
                }
                send_kept(&live, &host, handoff).await
            }
        };
        let Sent {
            turn,
            op_id,
            outcome: mut known,
            word,
        } = match sent {
            Ok(sent) => sent,
            Err(outcome) => return *outcome,
        };
        let turns = host.shell().turns();
        if let Some(word) = word {
            self.keep_word(conversation_id, word.clone());
            let works = || self.is_at_work(conversation_id);
            return receipt::came_of(turns, &turn, word, works).await;
        }
        loop {
            known = delivered(turns, &turn, &op_id, known).await;
            // An ACP agent says nothing of a message until it answers it,
            // however long that takes.
            let settled = !matches!(known, DispatchOutcome::Admitted | DispatchOutcome::Unknown);
            if settled || host.is_native() || !is_running(turns, &turn) {
                break;
            }
        }
        if refused_history(turns, &turn) {
            // The session took the message, and then what it holds from before was
            // refused. It starts over from here, not from the source it left.
            return DispatchOutcome::Accepted;
        }
        known
    }

    async fn restore_queue(&self, conversation_id: i32) {
        self.settle(conversation_id).await;
    }

    async fn transcript_items(&self, conversation_id: i32) -> Vec<Item> {
        match self.hosting(conversation_id).await {
            // What another agent's connection shows isn't all of it.
            Some((_, host)) if !host.arrives() => host
                .shell()
                .read_transcript(|transcript| transcript.items().cloned().collect()),
            _ => conversation_items(&self.db, &self.data_dir, conversation_id).await,
        }
    }

    async fn context_window(
        &self,
        conversation_id: i32,
        target: &AgentInstanceId,
        model: &OnModel,
    ) -> Option<u64> {
        let binding = self.accounts.describe(target).await.ok()?.credential_binding;
        let models = known_models(target, &binding)?;
        let choice = |value: String| models.iter().find(|choice| choice.value == value);
        let value = match model {
            OnModel::AsItWas => self.model_now(conversation_id, target).await.value,
            model => model.value().map(str::to_owned),
        };
        value
            .and_then(choice)
            .or_else(|| default_model(target, &binding).and_then(choice))?
            .context_window
    }

    async fn looks_up(&self, target: &AgentInstanceId) -> bool {
        agent_takes_codeg_mcp(target.kind()) && self.manager.offers_session_info().await
    }
}

/// A new session's first message, on its way.
struct Sent {
    turn: TurnRef,
    op_id: String,
    outcome: DispatchOutcome,
    /// An ACP agent's on a message that takes a conversation to it: all there is
    /// to go by.
    word: Option<watch::Receiver<Word>>,
}

/// Whether `request` is over with the turn it belongs to.
fn ends_with_its_turn(request: &Request) -> bool {
    request.turn_id.is_some() && !request.outlives_turn
}

fn not_sent(why: &str) -> DispatchOutcome {
    DispatchOutcome::Rejected {
        failure: Failure::new(FailureClass::Request, why),
    }
}

/// Send the next attempt of the held turn.
async fn send_attempt(
    host: &SessionHost,
    handoff: &str,
    next: GoOnTurn<'_>,
) -> Result<Sent, Box<DispatchOutcome>> {
    let turns = host.shell().turns();
    let op_id = uuid::Uuid::new_v4().to_string();
    let Some(turn) = turns.continue_held(next.turn, Some(&op_id)) else {
        return Err(Box::new(not_sent("the turn is over")));
    };
    let mut input = Vec::with_capacity(next.message.len() + 1);
    if !handoff.trim().is_empty() {
        let text = handoff.to_owned();
        input.push(PromptInputBlock::Text { text });
    }
    input.extend_from_slice(next.message);
    let dispatch = Dispatch {
        op_id: op_id.clone(),
        turn: turn.clone(),
        input,
    };
    let outcome = host.shell().dispatch_attempt(dispatch).await;
    if matches!(outcome, DispatchOutcome::Rejected { .. }) {
        // Nothing was sent: the turn goes on elsewhere, or ends the way it was
        // carried on from, not on this.
        return Err(Box::new(outcome));
    }
    turns.record_dispatch(&op_id, &turn, outcome.clone());
    Ok(Sent {
        turn,
        op_id,
        outcome,
        word: None,
    })
}

/// Send the message the send gate kept, attachments and all.
async fn send_kept(
    live: &LiveConnection,
    host: &SessionHost,
    handoff: &str,
) -> Result<Sent, Box<DispatchOutcome>> {
    let Some(mut command) = host.take_first() else {
        return Err(Box::new(not_sent("there is no message to send")));
    };
    // A conversation with nothing said yet has none.
    if let ConnectionCommand::Prompt { blocks, .. } = &mut command {
        if !handoff.trim().is_empty() {
            let text = handoff.to_owned();
            blocks.insert(0, PromptInputBlock::Text { text });
        }
    }
    let turns = host.shell().turns();
    let mut word = None;
    if host.arrives() && !host.is_native() {
        // A command has no handoff, and goes as it was written.
        word = receipt::listen(&mut command, turns, !handoff.trim().is_empty());
    }
    let before = turns.status().completed;
    if live.commands.send(command).await.is_err() {
        return Err(Box::new(not_sent("the conversation's connection ended")));
    }
    // The loop starts its turn; one that is over already ended on it.
    let started = async {
        loop {
            let status = turns.status();
            let dispatched = match status.open {
                Some(open) => open.dispatch.map(|dispatch| (open.turn, dispatch)),
                None if status.completed > before => status
                    .last_terminal
                    .and_then(|last| last.dispatch.map(|dispatch| (last.turn, dispatch))),
                None => None,
            };
            if let Some(dispatched) = dispatched {
                break Some(dispatched);
            }
            if host.shell().close_cause().is_some() {
                break None;
            }
            tokio::time::sleep(POLL).await;
        }
    };
    match tokio::time::timeout(OPEN_WAIT, started).await {
        Ok(Some((turn, dispatch))) => Ok(Sent {
            turn,
            op_id: dispatch.op_id,
            outcome: dispatch.outcome.unwrap_or(DispatchOutcome::Admitted),
            word,
        }),
        Ok(None) | Err(_) => Err(Box::new(DispatchOutcome::Unknown)),
    }
}

/// `turn` runs still; one whose end is held back doesn't.
fn is_running(turns: &TurnController, turn: &TurnRef) -> bool {
    turns
        .status()
        .open
        .is_some_and(|open| open.turn == *turn && open.deferred.is_none())
}

/// `turn` ended because the agent couldn't read what its session holds from
/// before, and is held to go on in a new one.
fn refused_history(turns: &TurnController, turn: &TurnRef) -> bool {
    turns
        .status()
        .open
        .filter(|open| open.turn == *turn)
        .and_then(|open| open.deferred?.failure)
        .is_some_and(|failure| failure.history_incompatible)
}

/// The live state of a conversation whose connection is closing. Its turns have
/// no contract ids; one that runs only has to count as running.
async fn acp_state(live: &LiveConnection) -> LiveState {
    let state = live.state.read().await;
    let turn = |no: u64| TurnRef {
        turn_id: codeg_protocol::agent::TurnId::new(format!("{}:{no}", live.id)),
        attempt: 1,
    };
    let running_turn = state.turn_in_flight.then(|| turn(state.turns_completed));
    LiveState {
        connected: true,
        latest_turn: running_turn.clone(),
        running_turn,
        turn_requests: u32::from(state.waits_on_answer()),
        ..LiveState::default()
    }
}
