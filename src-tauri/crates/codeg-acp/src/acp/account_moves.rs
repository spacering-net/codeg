//! Account moves on the live connections (task E1): what the move engine
//! ([`MoveRuntime`]) and the usage-limit relay ([`RelayRuntime`]) drive.
//!
//! A conversation a native driver hosts keeps its connection through a move:
//! [`Hosted::release`] lets go of its session, [`Hosted::open_under`] opens
//! one under the other account, and the turn that goes on is dispatched into
//! it (`connection::hosted::swap`). A conversation on an ACP connection, or
//! on none, has nothing to swap: its connection is closed, and the next one
//! opens on the account its row names.
//!
//! # Settling
//!
//! The engine writes the row after the new session opened, and rolls it back
//! when something fails. [`MoveRuntime::restore_queue`] is its last word:
//! `AccountMoves::settle` then makes the connection agree with the row. The
//! right session is open (after a rollback, the one that was let go of), the
//! manager's entry and the session view name its account, and prompts are
//! admitted again.
//!
//! A fresh session without a first message stays open beside a row that is
//! still on the old account: the conversation's next message is kept at the
//! send gate and goes out behind the handoff ([`AccountMoves::send_first`]),
//! which commits the move. A connection that ends before that takes the move
//! back with it.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, AuthState, BlockReason, ConfigChoice, CredentialBinding,
    DispatchOutcome, Failure, FailureClass, InitialOption, InitialOptionOutcome, Item, ItemBody,
    ItemId, ItemStatus, LaunchState, MoveError, MoveMethod, MoveOutcome, MovePlan, MoveReason,
    NoticeCode, NoticeSeverity, OptionValue, ResolvedLaunch, SessionPatch, UserBlock,
    UserMessageSource,
};
use sea_orm::{DatabaseConnection, EntityTrait};

use crate::acp::connection::hosted::swap::{known_models, model_option, Opening};
use crate::acp::connection::hosted::{self, Hosted};
use crate::acp::connection::ConnectionCommand;
use crate::acp::emit::emit_with_state;
use crate::acp::error::AcpError;
use crate::acp::manager::{ConnectionManager, LiveConnection};
use crate::acp::one_shot::is_one_shot_owner;
use crate::acp::types::AcpEvent;
use crate::agents::resolver::LaunchCommand;
use crate::commands::acp::{resolve_for_spawn, resolve_launch_for_instance};
use crate::commands::conversation_ops::emit_conversation_upsert;
use crate::db::entities::conversation;
use crate::db::entities::conversation_instance_move::MoveStatus;
use crate::db::service::conversation_service;
use crate::db::service::personal_agent_service::stored_instance;
use crate::db::AppDatabase;
use crate::driver::shell::{NativeFileCheck, SessionTarget};
use crate::driver::turn::SessionEnd;
use crate::driver::{Dispatch, TurnRef};
use crate::limit_relay::{
    self, AccountState, AccountView, AttemptFacts, LaunchCheck, LimitRelay, LiveConversation,
    ModelInUse, NotSwitched, Preflight, RelayRuntime,
};
use crate::models::agent::AgentType;
use crate::moves::{
    self, FirstTurnVerdict, HandoffSend, InstanceView, LiveState, MoveOpts, MoveRuntime, Released,
    ResumePlan, Resumed,
};
use crate::readiness::ReadinessService;
use crate::usage_limits::{self, Exhaustion};
use crate::web::event_bridge::EventEmitter;

#[cfg(test)]
mod tests;

/// How long an account that has no session open may take to say which models
/// it offers. Asking goes on behind that, for the next time.
const MODELS_WAIT: Duration = Duration::from_secs(20);

/// How long the agent may take to stop one background task.
const STOP_WAIT: Duration = Duration::from_secs(10);

/// How long an ACP agent may take to exit.
const CLOSE_WAIT: Duration = Duration::from_secs(10);

/// How long a session may take to open before a prompt waiting to be checked
/// goes out unchecked, and how often that is looked at.
const OPEN_WAIT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 50 });

/// How often, and how far apart, the native history is read for a prompt it
/// doesn't hold yet.
const HISTORY_READS: u32 = 5;
const HISTORY_READ_INTERVAL: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 300 });

// ---------------------------------------------------------------------------
// The accounts
// ---------------------------------------------------------------------------

/// The accounts a conversation can move between. A seam: the real ones read
/// the user's home.
#[async_trait]
pub(crate) trait Accounts: Send + Sync {
    /// What a session of `instance` is started with (`session_id`: the one it
    /// resumes). Refused when the account can't be used.
    async fn launch(
        &self,
        instance: &AgentInstanceId,
        session_id: Option<&str>,
    ) -> Result<ResolvedLaunch, String>;

    /// How `instance` is set up, without starting anything: also one that is
    /// turned off or deleted.
    async fn describe(&self, instance: &AgentInstanceId) -> Result<ResolvedLaunch, String>;

    /// Whether it could start a session now, and its CLI's version when known.
    fn readiness(&self, instance: &AgentInstanceId) -> (AccountState, Option<String>);

    /// Have `instance` say which models it offers, by opening a session of its
    /// own.
    async fn ask_models(&self, instance: &AgentInstanceId) -> Vec<ConfigChoice>;
}

struct RealAccounts {
    db: AppDatabase,
    data_dir: PathBuf,
    readiness: Arc<ReadinessService>,
    manager: ConnectionManager,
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

    fn readiness(&self, instance: &AgentInstanceId) -> (AccountState, Option<String>) {
        let Some(snapshot) = self.readiness.snapshot(instance) else {
            return (AccountState::Blocked, None);
        };
        let state = match snapshot.launch {
            LaunchState::Blocked {
                reason: BlockReason::NeedsSignIn,
            } => AccountState::NeedsSignIn,
            LaunchState::Blocked { .. } => AccountState::Blocked,
            _ if snapshot.auth == AuthState::SignedOut => AccountState::NeedsSignIn,
            _ => AccountState::Ready,
        };
        (state, snapshot.version)
    }

    async fn ask_models(&self, instance: &AgentInstanceId) -> Vec<ConfigChoice> {
        let (launch, manager) = match self.launch(instance, None).await {
            Ok(launch) => (launch, self.manager.clone_ref()),
            Err(error) => {
                tracing::info!(target: "codeg_lib::acp::account_moves", %instance, %error,
                    "the account can't be asked for its models");
                return Vec::new();
            }
        };
        let binding = launch.credential_binding.clone();
        // On a task of its own: given up on, it still closes its session.
        let probe = tokio::spawn(async move {
            manager
                .probe_agent_options(None, launch, Default::default())
                .await
        });
        match tokio::time::timeout(MODELS_WAIT, probe).await {
            Ok(Ok(Ok(_))) => known_models(instance, &binding).unwrap_or_default(),
            Ok(Ok(Err(error))) => {
                tracing::info!(target: "codeg_lib::acp::account_moves", %instance, %error,
                    "the account didn't say which models it offers");
                Vec::new()
            }
            Ok(Err(_)) | Err(_) => Vec::new(),
        }
    }
}

/// The provider an account's usage evidence is kept under, as its driver
/// records it. Pi's one login file holds several: `asked` names the one, or
/// `model`, the session's model value (`provider/id`), does.
fn evidence_provider(launch: &ResolvedLaunch, asked: Option<&str>, model: Option<&str>) -> String {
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
        _ => bound().unwrap_or(usage_limits::evidence::ANTHROPIC).to_owned(),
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

/// Moves conversations between accounts on `manager`'s connections. One per
/// process ([`install`]).
pub struct AccountMoves {
    me: Weak<Self>,
    manager: ConnectionManager,
    db: AppDatabase,
    data_dir: PathBuf,
    emitter: EventEmitter,
    accounts: Arc<dyn Accounts>,
    relay: OnceLock<Arc<LimitRelay>>,
}

/// Put moves and the usage-limit relay on `manager`'s connections, for the
/// whole process. Once, at startup, before any connection opens.
pub fn install(
    manager: ConnectionManager,
    db: &DatabaseConnection,
    data_dir: PathBuf,
    emitter: EventEmitter,
    readiness: Arc<ReadinessService>,
) {
    let accounts = Arc::new(RealAccounts {
        db: AppDatabase { conn: db.clone() },
        data_dir: data_dir.clone(),
        readiness,
        manager: manager.clone_ref(),
    });
    let account_moves = AccountMoves::new(manager, db, data_dir, emitter, accounts);
    limit_relay::install(Arc::clone(account_moves.relay()));
    moves::set_move_runtime(account_moves);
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
            emitter: emitter.clone(),
            accounts,
            relay: OnceLock::new(),
        });
        let runtime: Arc<dyn RelayRuntime> = account_moves.clone();
        let relay = LimitRelay::new(db.clone(), emitter, runtime);
        let _ = account_moves.relay.set(relay);
        manager.install_moves(Arc::clone(&account_moves));
        account_moves
    }

    pub(crate) fn relay(&self) -> &Arc<LimitRelay> {
        self.relay
            .get()
            .expect("the relay is set before anyone gets hold of its runtime")
    }

    async fn row(&self, conversation_id: i32) -> Result<conversation::Model, MoveError> {
        conversation::Entity::find_by_id(conversation_id)
            .one(&self.db.conn)
            .await
            .map_err(failed)?
            .ok_or_else(|| failed(format!("there is no conversation {conversation_id}")))
    }

    /// The hosted connection of the conversation.
    async fn hosting(&self, conversation_id: i32) -> Option<(LiveConnection, Arc<Hosted>)> {
        let live = self.manager.connection_of(conversation_id).await?;
        let hosted = hosted::of(&live.id)?;
        Some((live, hosted))
    }

    // ── Settling ────────────────────────────────────────────────────────

    /// The engine is done with the conversation: have its connection agree
    /// with its row (see the module docs).
    async fn settle(&self, conversation_id: i32) {
        let lock = moves::conversation_lock(conversation_id);
        let guard = lock.lock().await;
        emit_conversation_upsert(&self.emitter, &self.db.conn, conversation_id).await;
        let Some(live) = self.manager.connection_of(conversation_id).await else {
            drop(guard);
            // It ended meanwhile, and a fresh session that waited with it.
            self.drop_waiting(conversation_id).await;
            return;
        };
        let Some(hosted) = hosted::of(&live.id).filter(|hosted| hosted.is_moving()) else {
            return;
        };
        if let Err(error) = self.settle_on(&live, &hosted, conversation_id).await {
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
            hosted.finish_move();
            let _ = self.manager.disconnect(&live.id).await;
        }
    }

    async fn settle_on(
        &self,
        live: &LiveConnection,
        hosted: &Arc<Hosted>,
        conversation_id: i32,
    ) -> Result<(), MoveError> {
        let conn = &self.db.conn;
        let row = self.row(conversation_id).await?;
        let on = stored_instance(&row.agent_type, row.agent_instance.as_deref())
            .ok_or_else(|| failed(format!("conversation {conversation_id} has no known agent")))?;
        let external_id = row.external_id.filter(|id| !id.is_empty());
        let open = hosted.shell().has_session();
        if open && moves::waiting_handoff(conn, conversation_id).await? {
            if let Some(me) = self.me.upgrade() {
                hosted.wait_for_first(me, conversation_id, external_id);
            }
            return Ok(());
        }
        let was_on = hosted.previous_instance();
        if open && hosted.launch().instance != on {
            // The row went back, and what was opened couldn't be let go of.
            hosted.release(SessionEnd::Closed { failure: None }).await?;
        }
        if !hosted.shell().has_session() {
            let reopened = was_on.as_ref() == Some(&on) && hosted.reopen_previous().await?;
            if !reopened {
                self.open_as_saved(hosted, conversation_id, &on, external_id)
                    .await?;
            }
        }
        self.now_on(live, hosted).await;
        if was_on.is_some_and(|was_on| was_on != on) {
            self.show_boundary(live, hosted, conversation_id, &on).await;
        }
        hosted.finish_move();
        Ok(())
    }

    /// Open the session the conversation's row names, on the account it names.
    async fn open_as_saved(
        &self,
        hosted: &Arc<Hosted>,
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
        let options = hosted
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
        let opened = hosted
            .open_under(
                launch,
                Opening {
                    session,
                    segment,
                    options,
                    boundary: None,
                },
            )
            .await?;
        if external_id.is_none() {
            // Nobody else writes it while the conversation moves.
            hosted.note_opened(&opened.session_id);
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

    /// The manager's entry and the session view name the account the session
    /// runs on.
    async fn now_on(&self, live: &LiveConnection, hosted: &Hosted) {
        let launch = hosted.launch();
        self.manager
            .set_instance(&live.id, launch.instance.clone(), hosted.fingerprint())
            .await;
        publish(
            live,
            hosted,
            AgentEvent::SessionPatch {
                patch: Box::new(SessionPatch {
                    instance: Some(launch.instance),
                    credential_binding: Some(launch.credential_binding),
                    ..SessionPatch::default()
                }),
            },
        );
    }

    /// The divider of a move that goes on in the same native session, as
    /// history gives it; a fresh one's came with its session.
    async fn show_boundary(
        &self,
        live: &LiveConnection,
        hosted: &Hosted,
        conversation_id: i32,
        on: &AgentInstanceId,
    ) {
        let committed = MoveStatus::Committed;
        match moves::last_boundary(&self.db.conn, conversation_id, committed).await {
            Ok(Some(last))
                if last.to_instance == *on && last.method != MoveMethod::FreshWithHandoff =>
            {
                let item = last.item(&hosted.segment());
                publish(live, hosted, AgentEvent::ItemUpsert { item });
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(target: "codeg_lib::acp::account_moves",
                conversation_id, %error, "the move couldn't be read"),
        }
    }

    // ── A fresh session that waits ──────────────────────────────────────

    /// The conversation's next message came while a fresh session waited for
    /// it: send it behind the handoff, which commits the move. Called by the
    /// send gate, which kept the message ([`Hosted::keep_first`]).
    pub(crate) async fn send_first(&self, hosted: &Arc<Hosted>, conversation_id: i32) {
        // A message with no text (only an image) is confirmed by the end of
        // the handoff before it.
        let text = hosted
            .first_text()
            .unwrap_or_else(|| moves::HANDOFF_FOOTER.to_owned());
        let sent =
            moves::commit_pending_handoff_on_send(&self.db.conn, self, conversation_id, &text)
                .await;
        let stays = match sent {
            Ok(HandoffSend::NoPendingMove | HandoffSend::Committed(_)) => None,
            Ok(HandoffSend::NotCommitted { dispatch }) => Some(match dispatch {
                DispatchOutcome::Rejected { failure } => failure.message,
                _ => "the new session didn't confirm the message".to_owned(),
            }),
            Err(error) => Some(error.to_string()),
        };
        self.settle(conversation_id).await;
        if let Some(error) = stays {
            if let Some((live, hosted)) = self.hosting(conversation_id).await {
                tell_stays(&live, &hosted, error);
            }
        }
        // It went nowhere: no fresh session waited any more.
        let Some(command) = hosted.take_first() else {
            return;
        };
        let commands = self
            .manager
            .live_connection(hosted.shell().connection_id())
            .await
            .map(|live| live.commands);
        if let Some(commands) = commands {
            let _ = commands.send(command).await;
        }
    }

    /// Roll back the fresh session that waited on a connection that is gone.
    pub(crate) async fn drop_waiting(&self, conversation_id: i32) {
        let dropped = moves::drop_waiting_handoff(&self.db.conn, self, conversation_id).await;
        if let Err(error) = dropped {
            tracing::warn!(target: "codeg_lib::acp::account_moves",
                conversation_id, %error, "a waiting move couldn't be rolled back");
        }
        emit_conversation_upsert(&self.emitter, &self.db.conn, conversation_id).await;
    }

    // ── Before a prompt ─────────────────────────────────────────────────

    /// The usage-limit check before a prompt goes to `connection_id` (§5C
    /// "Pre-flight check"), for the conversation it is bound to or
    /// `conversation_id`, the one it is about to be. An exhausted account
    /// hands the conversation to another first; an error means the prompt
    /// isn't to be sent. Call without the connection's prompt lock.
    pub(crate) async fn before_prompt(
        &self,
        connection_id: &str,
        conversation_id: Option<i32>,
    ) -> Result<(), AcpError> {
        let Some(live) = self.manager.live_connection(connection_id).await else {
            return Ok(());
        };
        let Some(hosted) = hosted::of(connection_id) else {
            return Ok(());
        };
        if is_one_shot_owner(&live.state.read().await.owner_window_label) {
            return Ok(());
        }
        let account = hosted.launch();
        if !hosted.is_open() {
            // Which model it is comes with the session. Only an account that
            // has nothing left at all is worth waiting for.
            let provider = evidence_provider(&account, None, None);
            let binding = &account.credential_binding;
            if !usage_limits::is_exhausted(binding, &provider, None).is_exhausted() {
                return Ok(());
            }
            let opening = async {
                while !hosted.is_open() && hosted.shell().close_cause().is_none() {
                    tokio::time::sleep(POLL).await;
                }
            };
            let _ = tokio::time::timeout(OPEN_WAIT, opening).await;
        }
        let busy = hosted.turn_in_flight(&*live.state.read().await);
        if busy || !hosted.is_open() || hosted.is_moving() {
            return Ok(());
        }
        let model = hosted.model_in_use();
        let provider = evidence_provider(&account, None, hosted.model_value().as_deref());
        let exhausted = usage_limits::is_exhausted(
            &account.credential_binding,
            &provider,
            model.model_id.as_deref(),
        );
        if !exhausted.is_exhausted() {
            return Ok(());
        }
        let conversation_id = live.conversation_id.or(conversation_id);
        let check = LaunchCheck {
            conversation_id,
            instance: account.instance.clone(),
            model,
            provider: (account.instance.kind() == AgentType::Pi).then_some(provider),
            unattended: hosted.unattended(),
        };
        let (to, model, failure) = match self.relay().preflight(&check).await {
            Preflight::Launch => return Ok(()),
            Preflight::Refuse(failure) => return Err(AcpError::protocol(failure.message)),
            Preflight::LaunchOn {
                instance,
                model,
                failure,
            } => (instance, model, failure),
        };
        let moved = match conversation_id {
            Some(conversation_id) => self
                .relay()
                .move_ahead(conversation_id, &check, &to, model, failure.clone())
                .await
                .map(|_| ()),
            None => {
                self.start_on(&live, &hosted, &check, &to, model, &failure)
                    .await
            }
        };
        match moved {
            Ok(()) => Ok(()),
            Err(error) => {
                tracing::info!(target: "codeg_lib::acp::account_moves",
                    connection_id, to = %to, %error,
                    "the prompt couldn't go to another account");
                if check.unattended {
                    Err(AcpError::protocol(failure.message))
                } else {
                    // They see what comes of it.
                    Ok(())
                }
            }
        }
    }

    /// A new chat, whose conversation doesn't exist yet, starts on `to`
    /// instead: nothing to move, only another session on its connection.
    async fn start_on(
        &self,
        live: &LiveConnection,
        hosted: &Arc<Hosted>,
        check: &LaunchCheck,
        to: &AgentInstanceId,
        model: String,
        failure: &Failure,
    ) -> Result<(), MoveError> {
        let launch = self.accounts.launch(to, None).await.map_err(failed)?;
        hosted.release(SessionEnd::Closed { failure: None }).await?;
        let options = hosted.options_for(Some(&model));
        let opening = Opening {
            session: SessionTarget::New,
            segment: hosted.segment(),
            options,
            boundary: None,
        };
        let opened = open_on_model(hosted, launch, opening, Some(&model), true).await;
        if opened.is_err() {
            if let Err(error) = hosted.reopen_previous().await {
                tracing::warn!(target: "codeg_lib::acp::account_moves",
                    connection_id = %live.id, %error,
                    "the chat's session couldn't be opened again");
                hosted.finish_move();
                let _ = self.manager.disconnect(&live.id).await;
                return Err(error);
            }
        }
        self.now_on(live, hosted).await;
        hosted.finish_move();
        opened?;
        limit_relay::tell_switched(
            &live_conversation(live, hosted, 0),
            None,
            &check.instance,
            to,
            check.model.model_id.clone(),
            failure,
            &MoveOutcome {
                method: MoveMethod::FreshWithHandoff,
                pending: false,
                withdrawn_requests: 0,
                stopped_tasks: Vec::new(),
            },
        );
        Ok(())
    }
}

fn failed(error: impl ToString) -> MoveError {
    MoveError::Failed {
        message: error.to_string(),
    }
}

fn publish(live: &LiveConnection, hosted: &Hosted, event: AgentEvent) {
    let shell = hosted.shell();
    shell.event_sink(&live.emitter).emit(shell.current(), event);
}

fn live_conversation(
    live: &LiveConnection,
    hosted: &Hosted,
    conversation_id: i32,
) -> LiveConversation {
    let shell = Arc::clone(hosted.shell());
    let sink = shell.event_sink(&live.emitter);
    LiveConversation {
        conversation_id,
        turns: Arc::clone(shell.turns()),
        publish: Arc::new(move |event| {
            sink.emit(shell.current(), event);
        }),
        unattended: hosted.unattended(),
    }
}

/// Say that the conversation stays on its account: the message that was to
/// open the new session didn't take.
fn tell_stays(live: &LiveConnection, hosted: &Hosted, error: String) {
    let Some(explanation) = (NotSwitched::MoveFailed { error }).explanation() else {
        return;
    };
    let item = Item {
        id: ItemId::new(format!("codeg:move:{}", uuid::Uuid::new_v4())),
        turn_id: None,
        parent_id: None,
        status: ItemStatus::Completed,
        at: Some(Utc::now()),
        body: ItemBody::Notice {
            severity: NoticeSeverity::Warning,
            text: explanation.text,
            detail: None,
            code: Some(NoticeCode::AccountNotSwitched),
            params: explanation.params,
        },
    };
    publish(live, hosted, AgentEvent::ItemUpsert { item });
}

/// Open a session under `launch`, on `model` when one is wanted. With
/// `strict`, one that doesn't confirm the model is let go of again: nobody
/// agreed to another.
async fn open_on_model(
    hosted: &Arc<Hosted>,
    launch: ResolvedLaunch,
    opening: Opening,
    model: Option<&str>,
    strict: bool,
) -> Result<String, MoveError> {
    let instance = launch.instance.clone();
    let id = hosted.model_option_id();
    let opened = hosted.open_under(launch, opening).await?;
    let confirmed = opened
        .initial_options
        .iter()
        .any(|option| option.id == id && option.outcome == InitialOptionOutcome::Confirmed);
    if let Some(model) = model.filter(|_| strict && !confirmed) {
        hosted.release(SessionEnd::Continued).await?;
        return Err(failed(format!("{instance} didn't start on {model}")));
    }
    Ok(opened.session_id)
}

impl Hosted {
    /// The id of the model option, as the driver names it.
    fn model_option_id(&self) -> String {
        self.shell()
            .read_transcript(|transcript| {
                let options = transcript.session().options.as_deref()?;
                model_option(options).map(|(id, ..)| id.to_owned())
            })
            .unwrap_or_else(|| "model".to_owned())
    }

    /// The options of the session that was let go of, with `model` in place of
    /// its model (`None`: without one, the account's default).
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
        let (state, cli_version) = self.accounts.readiness(instance);
        let of = launch.clone();
        let provider = tokio::task::spawn_blocking(move || session_provider(&of))
            .await
            .map_err(failed)?;
        Ok(InstanceView {
            launch,
            ready: state == AccountState::Ready,
            cli_version,
            provider,
        })
    }

    async fn conversation_state(&self, conversation_id: i32) -> LiveState {
        let Some(live) = self.manager.connection_of(conversation_id).await else {
            return LiveState::default();
        };
        let Some(hosted) = hosted::of(&live.id) else {
            return acp_state(&live).await;
        };
        let status = hosted.shell().turn_status();
        // What another program wrote since is shown first, and then belongs to
        // what moves. In the middle of a turn the agent itself is writing.
        let native_file = if status.open.is_none() {
            hosted.reload_if_free().await;
            hosted.shell().check_native_file()
        } else {
            None
        };
        let running_turn = status.open.map(|open| open.turn);
        let latest_turn = running_turn
            .clone()
            .or_else(|| status.last_terminal.map(|last| last.turn));
        let (turn_requests, last_item) = hosted.shell().read_transcript(|transcript| {
            let requests = transcript
                .open_requests()
                .iter()
                .filter(|request| request.turn_id.is_some() && !request.outlives_turn)
                .count();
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
            background_tasks: hosted.background_tasks(),
            native_file: native_file.filter(|check| *check == NativeFileCheck::Changed),
            last_item,
        }
    }

    async fn stop_background(&self, conversation_id: i32) -> Vec<String> {
        let Some((live, hosted)) = self.hosting(conversation_id).await else {
            return Vec::new();
        };
        let stopped = hosted.background_tasks();
        let running = || {
            hosted.shell().read_transcript(|transcript| {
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
            publish(&live, &hosted, AgentEvent::ItemClose { item_id, status });
        }
        stopped
    }

    async fn release(&self, conversation_id: i32) -> Result<Released, MoveError> {
        let Some(live) = self.manager.connection_of(conversation_id).await else {
            return Ok(Released::default());
        };
        let Some(hosted) = hosted::of(&live.id) else {
            // Its process writes the conversation until it is gone.
            let _ = self.manager.disconnect(&live.id).await;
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
        let end = if self.relay().carries_turn(conversation_id) {
            SessionEnd::Continued
        } else {
            // No turn is open, but for the message a fresh session was opened
            // with, when that didn't take.
            SessionEnd::Closed {
                failure: Some(Failure::new(
                    FailureClass::Request,
                    "The new session didn't take this message. The conversation stays on its \
                     account: send it again.",
                )),
            }
        };
        let withdrawn_requests = hosted.release(end).await?;
        Ok(Released { withdrawn_requests })
    }

    async fn resume_under(
        &self,
        conversation_id: i32,
        target: &AgentInstanceId,
        plan: ResumePlan,
    ) -> Result<Resumed, MoveError> {
        let Some((_, hosted)) = self.hosting(conversation_id).await else {
            // Whoever opens the conversation next opens it there.
            return match plan {
                ResumePlan::Existing { session_id, .. } => Ok(Resumed { session_id }),
                ResumePlan::NewSession { .. } => Err(failed(
                    "it goes on in a new session, which needs the conversation to be open: open \
                     it, then move it",
                )),
            };
        };
        let reason = self.relay().moving_reason(conversation_id);
        let model = self.relay().model_for(conversation_id);
        let options = match reason {
            // The user picked the account: the session says itself what it
            // makes of the selection.
            None => hosted
                .previous_session()
                .map(|(_, options)| options)
                .unwrap_or_default(),
            Some(_) => hosted.options_for(model.as_deref()),
        };
        let (session, segment, boundary) = match plan {
            ResumePlan::Existing { session_id, store } => {
                let segment = match hosted.previous_session() {
                    Some((segment, _)) => segment,
                    None => hosted.segment(),
                };
                (SessionTarget::Resume { session_id, store }, segment, None)
            }
            ResumePlan::NewSession { segment } => {
                let pending = MoveStatus::Pending;
                let boundary = moves::last_boundary(&self.db.conn, conversation_id, pending)
                    .await
                    .map_err(failed)?;
                (SessionTarget::New, segment, boundary)
            }
        };
        let fresh = session == SessionTarget::New;
        let resumed = match &session {
            SessionTarget::Resume { session_id, .. } => Some(session_id.as_str()),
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
        };
        let strict = reason == Some(MoveReason::UsageLimitAuto);
        let session_id = open_on_model(&hosted, launch, opening, model.as_deref(), strict).await?;
        if fresh {
            hosted.note_opened(&session_id);
        }
        Ok(Resumed { session_id })
    }

    async fn send_handoff(
        &self,
        conversation_id: i32,
        handoff: &str,
        _first_message: &str,
    ) -> DispatchOutcome {
        if let Some(outcome) = self.relay().send_handoff(conversation_id, handoff).await {
            return outcome;
        }
        let not_sent = |why: &str| DispatchOutcome::Rejected {
            failure: Failure::new(FailureClass::Request, why),
        };
        let Some((live, hosted)) = self.hosting(conversation_id).await else {
            return not_sent("the conversation's connection ended");
        };
        // The message itself, attachments and all, not only its text.
        let Some(mut command) = hosted.take_first() else {
            return not_sent("there is no message to send");
        };
        // A conversation with nothing said yet has none.
        if let ConnectionCommand::Prompt { blocks, .. } = &mut command {
            if !handoff.trim().is_empty() {
                let text = handoff.to_owned();
                blocks.insert(0, PromptInputBlock::Text { text });
            }
        }
        let turns = hosted.shell().turns();
        let before = turns.status().completed;
        if live.commands.send(command).await.is_err() {
            return not_sent("the conversation's connection ended");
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
                if hosted.shell().close_cause().is_some() {
                    break None;
                }
                tokio::time::sleep(POLL).await;
            }
        };
        match tokio::time::timeout(OPEN_WAIT, started).await {
            Ok(Some((turn, dispatch))) => {
                let known = dispatch.outcome.unwrap_or(DispatchOutcome::Admitted);
                limit_relay::delivered(turns, &turn, &dispatch.op_id, known).await
            }
            Ok(None) | Err(_) => DispatchOutcome::Unknown,
        }
    }

    async fn restore_queue(&self, conversation_id: i32) {
        self.settle(conversation_id).await;
    }

    async fn transcript_items(&self, conversation_id: i32) -> Vec<Item> {
        match self.hosting(conversation_id).await {
            Some((_, hosted)) => hosted
                .shell()
                .read_transcript(|transcript| transcript.items().cloned().collect()),
            None => Vec::new(),
        }
    }
}

/// The live state of a conversation on an ACP connection. Its turns have no
/// contract ids; one that runs only has to count as running.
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
        turn_requests: u32::from(
            state.pending_permission.is_some()
                || state.pending_question.is_some()
                || state.pending_plan_approval.is_some(),
        ),
        ..LiveState::default()
    }
}

// ---------------------------------------------------------------------------
// What the relay drives
// ---------------------------------------------------------------------------

#[async_trait]
impl RelayRuntime for AccountMoves {
    async fn conversation_on(&self, connection_id: &str) -> Option<LiveConversation> {
        let live = self.manager.live_connection(connection_id).await?;
        let hosted = hosted::of(connection_id)?;
        Some(live_conversation(&live, &hosted, live.conversation_id?))
    }

    async fn live(&self, conversation_id: i32) -> Option<LiveConversation> {
        let (live, hosted) = self.hosting(conversation_id).await?;
        Some(live_conversation(&live, &hosted, conversation_id))
    }

    async fn model_in_use(&self, conversation_id: i32) -> ModelInUse {
        match self.hosting(conversation_id).await {
            Some((_, hosted)) => hosted.model_in_use(),
            None => ModelInUse::default(),
        }
    }

    async fn account(
        &self,
        instance: &AgentInstanceId,
        provider: Option<&str>,
    ) -> Result<AccountView, String> {
        let launch = self.accounts.describe(instance).await?;
        Ok(AccountView {
            provider: evidence_provider(&launch, provider, None),
            binding: launch.credential_binding,
            state: self.accounts.readiness(instance).0,
        })
    }

    async fn models(&self, instance: &AgentInstanceId) -> Vec<ConfigChoice> {
        let known = match self.accounts.describe(instance).await {
            Ok(launch) => known_models(instance, &launch.credential_binding),
            Err(_) => return Vec::new(),
        };
        match known {
            Some(models) => models,
            None => self.accounts.ask_models(instance).await,
        }
    }

    async fn attempt_facts(
        &self,
        conversation_id: i32,
        turn: &TurnRef,
        op_id: &str,
    ) -> AttemptFacts {
        let Some((_, hosted)) = self.hosting(conversation_id).await else {
            return AttemptFacts::default();
        };
        let input = hosted
            .shell()
            .last_dispatch()
            .filter(|dispatch| dispatch.op_id == op_id)
            .map(|dispatch| dispatch.input);
        let (message, output) = hosted.shell().read_transcript(|transcript| {
            let mut message = None;
            let mut output = false;
            for item in transcript.items() {
                if item.turn_id.as_ref() != Some(&turn.turn_id) {
                    continue;
                }
                match &item.body {
                    ItemBody::UserMessage { op_id: sent, .. } if sent.as_deref() == Some(op_id) => {
                        message = Some(item.clone());
                        output = false;
                    }
                    ItemBody::AssistantText { .. }
                    | ItemBody::Reasoning { .. }
                    | ItemBody::ToolCall(_)
                    | ItemBody::Plan { .. }
                    | ItemBody::Todo { .. }
                    | ItemBody::ImageGeneration { .. }
                    | ItemBody::Subagent { .. }
                    | ItemBody::BackgroundTask { .. } => output = true,
                    _ => {}
                }
            }
            (message, output)
        });
        let mut recorded = None;
        for read in 0..HISTORY_READS {
            if read > 0 {
                tokio::time::sleep(HISTORY_READ_INTERVAL).await;
            }
            let (hosted, message) = (Arc::clone(&hosted), message.clone());
            recorded = tokio::task::spawn_blocking(move || is_recorded(&hosted, message.as_ref()))
                .await
                .ok()
                .flatten();
            if recorded != Some(false) {
                break;
            }
        }
        AttemptFacts {
            input,
            recorded,
            output,
        }
    }

    async fn confirm_limit(
        &self,
        binding: &CredentialBinding,
        provider: &str,
        model: Option<&str>,
    ) -> Exhaustion {
        let (db, emitter, dir) = (&self.db, &self.emitter, self.data_dir.as_path());
        usage_limits::confirm(db, emitter, dir, binding, provider, model).await
    }

    async fn move_plan(
        &self,
        conversation_id: i32,
        to: &AgentInstanceId,
    ) -> Result<MovePlan, MoveError> {
        moves::move_plan(&self.db.conn, self, conversation_id, to).await
    }

    async fn continue_under(
        &self,
        conversation_id: i32,
        to: &AgentInstanceId,
        opts: MoveOpts,
    ) -> Result<MoveOutcome, MoveError> {
        moves::continue_under(&self.db.conn, self, conversation_id, to, opts).await
    }

    async fn fresh_under_current(
        &self,
        conversation_id: i32,
        opts: MoveOpts,
    ) -> Result<MoveOutcome, MoveError> {
        moves::fresh_under_current(&self.db.conn, self, conversation_id, opts).await
    }

    async fn first_turn_failed(
        &self,
        conversation_id: i32,
        failure: &Failure,
    ) -> Result<FirstTurnVerdict, MoveError> {
        moves::first_turn_failed(&self.db.conn, self, conversation_id, failure).await
    }

    async fn prompt(&self, conversation_id: i32, dispatch: Dispatch) -> DispatchOutcome {
        match self.hosting(conversation_id).await {
            Some((_, hosted)) => hosted.shell().dispatch_attempt(dispatch).await,
            None => DispatchOutcome::Rejected {
                failure: Failure::new(
                    FailureClass::Request,
                    "the conversation's connection ended",
                ),
            },
        }
    }
}

/// Whether the native session's files hold `message`, the live item of a
/// prompt; `None` when they can't be read, or the agent never showed it.
fn is_recorded(hosted: &Hosted, message: Option<&Item>) -> Option<bool> {
    let events = hosted
        .native_events()?
        .ok()
        .filter(|events| !events.is_empty())?;
    let message = message?;
    let saved = |item: &Item| {
        if item.id == message.id {
            return true;
        }
        // The live item keeps the id it was sent under until the agent echoes
        // it: a message the conversation doesn't know, that says the same.
        user_text(item).is_some_and(|text| Some(text) == user_text(message))
            && hosted
                .shell()
                .read_transcript(|transcript| transcript.item(&item.id).is_none())
    };
    Some(events.iter().any(|event| {
        matches!(event, AgentEvent::ItemUpsert { item } if saved(item))
    }))
}

/// The text of a message a person sent.
fn user_text(item: &Item) -> Option<String> {
    let ItemBody::UserMessage {
        source, content, ..
    } = &item.body
    else {
        return None;
    };
    if *source == UserMessageSource::Agent {
        return None;
    }
    let texts: Vec<&str> = content
        .iter()
        .filter_map(|block| match block {
            UserBlock::Text { text } => Some(text.trim()),
            _ => None,
        })
        .collect();
    Some(texts.join("\n"))
}
