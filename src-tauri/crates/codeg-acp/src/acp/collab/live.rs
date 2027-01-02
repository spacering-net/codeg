//! [`Sessions`] on the real connections.
//!
//! An agent another one started is opened for nobody: no window takes it along
//! as it closes, and nobody is asked whether its folder is trusted. It is let
//! go of like any other once it is idle, and opened again where it left off.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use codeg_core::commands::folders::emit_folder_deleted;
use codeg_protocol::agent::{AgentInstanceId, ItemBody, TurnOrigin, UserMessageSource};
use sea_orm::EntityTrait;
use tokio_util::sync::CancellationToken;

use super::sessions::{
    LastStep, LeftRunning, Look, Outgoing, Running, SendError, Sessions, Settled, Takes,
};
use super::turns::EndedTurn;
use super::view::{CollabChanged, COLLAB_CHANGED_EVENT};
use super::{log, options, worktree, Collab};
use crate::acp::account_moves::{wait_until_open, MODE_OPTION};
use crate::acp::agent_mentions::{render_assistant_brief, render_operation_frame};
use crate::acp::connection::{hosted, session_host, SpawnSeed, SteerOutcome};
use crate::acp::delegation::instances::conversation_instance;
use crate::acp::emit::emit_with_state_built;
use crate::acp::error::AcpError;
use crate::acp::ext_launch::LaunchPurpose;
use crate::acp::manager::{ConnectionBusy, ConnectionManager, LiveConnection};
use crate::acp::prompt_admission;
use crate::acp::prompt_receipt::{PromptReceipt, PromptReceiptSink, ReceiptVia};
use crate::acp::session_state::{SessionState, StartFailure};
use crate::acp::turn_end_hold::{
    should_hold, wait_until_settled, HoldOutcome, HoldTiming,
};
use crate::acp::types::{
    AcpEvent, ConnectionStatus, PromptInputBlock, PromptSendOutcome,
};
use crate::commands::acp::{resolve_connect_selection, resolve_for_spawn, verify_agent_installed};
use crate::commands::conversation_ops::{conversation_segments, emit_conversation_upsert};
use crate::commands::history_transcript::conversation_items;
use crate::db::entities::collab_run::RunState;
use crate::db::entities::collab_session as session;
use crate::db::entities::conversation;
use crate::db::service::collab_service as svc;
use crate::db::service::pending_question_service::{self, QuestionState};
use crate::db::service::{conversation_service, conversation_stop_service, folder_service};
use crate::db::AppDatabase;
use crate::driver::turn::SteerState;
use crate::models::agent::AgentType;
use crate::sources::start::OWNER;
use crate::sources::{before, switch};
use crate::web::event_bridge::{emit_event, EventEmitter};

/// What an agent said as it ended before its session was open.
fn said_by(failure: &StartFailure) -> Option<String> {
    let failure = failure.lock().unwrap_or_else(PoisonError::into_inner);
    failure.as_ref().map(|failure| failure.message.clone())
}

/// How long an agent that is open may take to say what can be set.
const OPTIONS_WAIT: Duration = Duration::from_secs(60);
/// How long one takes to confirm a setting.
const SET_WAIT: Duration = Duration::from_secs(30);
/// Most of a step's name in a list, in characters.
const STEP_CHARS: usize = 120;

pub struct LiveSessions {
    manager: ConnectionManager,
    db: AppDatabase,
    data_dir: PathBuf,
    emitter: EventEmitter,
    /// The engine, for what the connection says of a message.
    engine: OnceLock<Collab>,
}

/// What an agent is opened with.
struct Setup {
    mode: Option<String>,
    config: BTreeMap<String, String>,
    /// The mode is what the user picked or the settings say, not the parent's.
    fixed_mode: bool,
}

impl LiveSessions {
    pub fn new(
        manager: ConnectionManager,
        db: AppDatabase,
        data_dir: PathBuf,
        emitter: EventEmitter,
    ) -> Self {
        Self {
            manager,
            db,
            data_dir,
            emitter,
            engine: OnceLock::new(),
        }
    }

    pub fn set_engine(&self, engine: Collab) {
        let _ = self.engine.set(engine);
    }

    async fn setup(&self, row: &session::Model, kind: AgentType) -> Setup {
        let id = row.conversation_id;
        let ran_as = conversation_service::get_assistant_run(&self.db.conn, id).await;
        let (mode, config) = match ran_as {
            Ok(Some(Some(assistant))) => (
                assistant.agent_options.mode_id,
                assistant.agent_options.config_values,
            ),
            _ => {
                let config = self.engine.get().map(Collab::config).unwrap_or_default();
                let options = config.agent_defaults.get(&kind).map(|d| d.options.clone());
                options
                    .map(|options| (options.mode_id, options.config_values))
                    .unwrap_or_default()
            }
        };
        // What the user picked for this one comes before what the settings say
        // for all. It was readable when the agent was started.
        let named = options::parse(row.options.as_deref().unwrap_or_default()).unwrap_or_default();
        let named_mode = named.iter().find(|(key, _)| key == MODE_OPTION);
        let mode = named_mode.map(|(_, mode)| mode.clone()).or(mode);
        let fixed_mode = mode.is_some()
            || config.contains_key(MODE_OPTION)
            || options::names_mode(kind, &named);
        let inherited = match row.parent_id {
            Some(parent) if !fixed_mode => {
                switch::mode_like(&self.manager, parent, kind, false).await
            }
            _ => None,
        };
        Setup {
            mode: mode.or(inherited),
            config,
            fixed_mode,
        }
    }

    async fn dir_of(&self, folder_id: i32) -> Result<String, String> {
        folder_service::get_folder_by_id(&self.db.conn, folder_id)
            .await
            .map_err(|error| error.to_string())?
            .map(|folder| folder.path)
            .ok_or_else(|| "the folder it works in is gone.".to_owned())
    }

    /// The agent of `row` was never open: open it in its folder, with the
    /// settings it was asked for.
    async fn open_new(&self, row: &session::Model) -> Result<(), String> {
        let id = row.conversation_id;
        let there = conversation_service::get_by_id(&self.db.conn, id)
            .await
            .map_err(|error| error.to_string())?;
        let column = crate::acp::delegation::instances::conversation_column(&self.db.conn, id)
            .await
            .map_err(|error| error.to_string())?;
        let on = conversation_instance(there.agent_type, column.as_deref());
        let mut folder_id = there.folder_id;
        let mut dir = self.dir_of(folder_id).await?;
        if svc::wants_worktree(row) {
            let branch = row.worktree_branch.as_deref().unwrap_or_default();
            let made = worktree::make(Path::new(&dir), branch).await?;
            let root = made.workspace.to_string_lossy().into_owned();
            let conn = &self.db.conn;
            let kept = async {
                let folder =
                    folder_service::ensure_worktree_folder_closed(conn, &root, folder_id).await?;
                svc::set_worktree(conn, id, folder.id, &made.base, &made.branch).await?;
                Ok::<_, crate::db::error::DbError>(folder.id)
            };
            folder_id = match kept.await {
                Ok(folder_id) => folder_id,
                Err(error) => {
                    // Nobody would find it again.
                    worktree::remove_if_untouched(&made.root, &made.base, &made.branch).await;
                    return Err(error.to_string());
                }
            };
            dir = root;
        }
        let setup = self.setup(row, on.kind()).await;
        let own_mode = setup.mode.is_none();
        let seed = SpawnSeed {
            unattended: true,
            conversation_id: Some(id),
            folder_id: Some(folder_id),
            ..SpawnSeed::default()
        };
        let failure = Arc::clone(&seed.start_failure);
        let live = self
            .spawn(&on, dir, None, setup.mode, setup.config, seed, row.root_id)
            .await?;
        if let Some(state) = self.manager.get_state(&live).await {
            let stand_in = state.read().await.stand_in.clone();
            if let Some(stand_in) = stand_in {
                stand_in.set_own_mode(own_mode);
            }
        }
        let named = options::parse(row.options.as_deref().unwrap_or_default())?;
        if let Err(why) = self.set_named(&live, &named).await {
            let why = self.why_gone(&live, &failure).await.unwrap_or(why);
            let _ = self.manager.let_go(&live).await;
            return Err(why);
        }
        let bound = self.manager.bind_selection_conversation(&live, id, None).await;
        match bound {
            Ok(()) => Ok(()),
            Err(error) => {
                let why = self.why_gone(&live, &failure).await;
                Err(why.unwrap_or_else(|| error.to_string()))
            }
        }
    }

    /// What the agent of `connection_id` said as it went, when it is gone: whoever
    /// turns to the connection then hears only that there is none.
    async fn why_gone(&self, connection_id: &str, failure: &StartFailure) -> Option<String> {
        let gone = self.manager.get_state(connection_id).await.is_none();
        said_by(failure).filter(|_| gone)
    }

    #[allow(clippy::too_many_arguments)]
    async fn spawn(
        &self,
        on: &AgentInstanceId,
        dir: String,
        session_id: Option<String>,
        mode: Option<String>,
        config: BTreeMap<String, String>,
        seed: SpawnSeed,
        root_id: i32,
    ) -> Result<String, String> {
        let launch = resolve_for_spawn(&self.db, on, session_id.as_deref(), &self.data_dir)
            .await
            .map_err(|error| error.to_string())?;
        verify_agent_installed(on.kind())
            .await
            .map_err(|error| error.to_string())?;
        let failure = Arc::clone(&seed.start_failure);
        let spawned = self
            .manager
            .spawn_agent_seeded(
                LaunchPurpose::Session,
                on.clone(),
                Some(dir),
                session_id,
                launch,
                OWNER.to_owned(),
                self.emitter.clone(),
                mode,
                config,
                seed,
            )
            .await
            .map_err(|error| error.to_string())?;
        let id = spawned.connection_id;
        // A headless run's rules hold for all it starts. Before anything can
        // be asked for.
        if !spawned.reused {
            self.take_run_tag(root_id, &id).await;
        }
        let host = session_host::of(&id);
        let open = match (&spawned.failure, &host) {
            (None, Some(host)) => wait_until_open(host).await,
            _ => false,
        };
        if open {
            return Ok(id);
        }
        let said = spawned.failure.map(|failure| failure.message).or_else(|| said_by(&failure));
        let _ = self.manager.let_go(&id).await;
        Err(said.unwrap_or_else(|| "its session did not open.".to_owned()))
    }

    async fn take_run_tag(&self, root_id: i32, connection_id: &str) {
        let Some(root) = self.manager.connection_of(root_id).await else {
            return;
        };
        let tag = root.state.read().await.cli_run.clone();
        let own = self.manager.get_state(connection_id).await;
        if let (Some(tag), Some(own)) = (tag, own) {
            own.write().await.cli_run = Some(tag);
        }
    }

    /// Set what the user named, one after the other: what one offers can hang
    /// on another. What isn't offered is refused, never left out.
    async fn set_named(
        &self,
        connection_id: &str,
        named: &[(String, String)],
    ) -> Result<(), String> {
        if named.is_empty() {
            return Ok(());
        }
        let snapshot = self
            .manager
            .wait_for_session_options(connection_id, OPTIONS_WAIT)
            .await
            .map_err(|error| error.to_string())?;
        let mut offered = snapshot.config_options;
        for (key, value) in named {
            if key == MODE_OPTION {
                self.manager.note_picked_mode(connection_id, value).await;
                // It has modes beside its options: it was opened in this one.
                if let (None, Some(modes)) = (options::find(&offered, key), &snapshot.modes) {
                    if modes.current_mode_id == *value {
                        continue;
                    }
                    let ids = modes.available_modes.iter().map(|mode| mode.id.as_str());
                    let all: Vec<&str> = ids.collect();
                    if !all.contains(&value.as_str()) {
                        let all = all.join(", ");
                        return Err(format!("it has no mode `{value}`. It has: {all}."));
                    }
                    let set = self.manager.set_mode_and_wait(connection_id, value.clone());
                    match tokio::time::timeout(SET_WAIT, set).await {
                        Ok(Ok(_)) => continue,
                        Ok(Err(error)) => {
                            return Err(format!("it did not take the mode `{value}`: {error}"));
                        }
                        Err(_) => return Err(format!("it did not take the mode `{value}`.")),
                    }
                }
            }
            let refused = || options::not_offered(&offered, key, value);
            let option = options::find(&offered, key).ok_or_else(refused)?;
            if options::holds(option, value) {
                continue;
            }
            if !options::values(option).contains(value) {
                return Err(refused());
            }
            let set = self.manager.set_config_option_and_wait(
                connection_id,
                option.id.clone(),
                value.clone(),
            );
            match tokio::time::timeout(SET_WAIT, set).await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    return Err(format!("it did not take `{key}={value}`: {error}"));
                }
                Err(_) => return Err(format!("it did not answer to `{key}={value}`.")),
            }
            offered = self
                .manager
                .wait_for_session_options(connection_id, OPTIONS_WAIT)
                .await
                .map_err(|error| error.to_string())?
                .config_options;
            let holds = options::find(&offered, key).is_some_and(|now| options::holds(now, value));
            if !holds {
                return Err(options::not_offered(&offered, key, value));
            }
        }
        Ok(())
    }

    /// Open the agent again in the session it had; where that is gone, in a
    /// new one that is told what was said.
    async fn open_again(&self, row: &session::Model) -> Result<(), String> {
        let id = row.conversation_id;
        let conn = &self.db.conn;
        let joined = before::before_open(&self.manager, id, OWNER)
            .await
            .map_err(|error| AcpError::from(error).to_string())?;
        if joined.is_some() {
            return Ok(());
        }
        let there = conversation_service::get_by_id(conn, id)
            .await
            .map_err(|error| error.to_string())?;
        let column = crate::acp::delegation::instances::conversation_column(conn, id)
            .await
            .map_err(|error| error.to_string())?;
        let on = conversation_instance(there.agent_type, column.as_deref());
        let dir = self.dir_of(there.folder_id).await?;
        let session_id = there.external_id.clone();
        let selection = resolve_connect_selection(
            conn,
            &self.manager,
            &on,
            Some(id),
            session_id.as_deref(),
            None,
            BTreeMap::new(),
        )
        .await;
        let seed = SpawnSeed {
            // The user's own, at the root, was open for them.
            unattended: row.parent_id.is_some(),
            must_resume: true,
            conversation_id: Some(id),
            folder_id: Some(there.folder_id),
            ..SpawnSeed::default()
        };
        let failure = Arc::clone(&seed.start_failure);
        let opened = self
            .spawn(
                &on,
                dir,
                session_id,
                selection.mode_id,
                selection.config_values,
                seed,
                row.root_id,
            )
            .await;
        match opened {
            Ok(connection_id) => {
                if let Some(picked) = selection.picked_mode {
                    self.manager.note_picked_mode(&connection_id, &picked).await;
                }
                let bound = self
                    .manager
                    .bind_selection_conversation(&connection_id, id, selection.composer_mode_id)
                    .await;
                match bound {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        let why = self.why_gone(&connection_id, &failure).await;
                        Err(why.unwrap_or_else(|| error.to_string()))
                    }
                }
            }
            Err(why) => {
                tracing::info!(target: "codeg_lib::acp::collab::live",
                    conversation_id = id, %why,
                    "[collab] the agent's session did not open again; a new one is told of it");
                match switch::carry_less(&self.manager, id, None, None, None, true).await {
                    Ok(Some(_)) => Ok(()),
                    Ok(None) => Err(why),
                    Err(error) => {
                        log("the agent could not go on in a new session", id, &error);
                        Err(why)
                    }
                }
            }
        }
    }

    /// How `live`'s turn stands. `None`: none runs.
    async fn turn_of(&self, live: &LiveConnection) -> Option<Running> {
        let state = live.state.read().await;
        let open = session_host::of(&live.id).and_then(|host| host.shell().turn_status().open);
        let own = state.agent_initiated_turn
            || open.as_ref().is_some_and(|turn| turn.origin == TurnOrigin::Agent);
        if !hosted::turn_in_flight(&state) && !own && state.status != ConnectionStatus::Prompting {
            return None;
        }
        Some(Running {
            connection_id: live.id.clone(),
            turn: hosted::turns_completed(&state),
            delivery_id: state.collab_delivery.clone().filter(|_| !own),
            own,
            takes: self.takes_in(&state),
        })
    }

    /// How a message gets into a turn of the session of `state`.
    fn takes_in(&self, state: &SessionState) -> Takes {
        if self.manager.steers(state) {
            Takes::Steer
        } else if state.feedback_tool_available {
            Takes::Pull
        } else {
            Takes::Nothing
        }
    }

    /// Have the agent do no more without asking than its parent now may: before
    /// each turn it begins for another agent. A mode the user or the settings
    /// chose stays, and so does the one the agent starts with by itself, while
    /// its parent's asks for everything.
    async fn follow_parent(&self, connection_id: &str, id: i32) {
        let Ok(Some(row)) = svc::session(&self.db.conn, id).await else {
            return;
        };
        let Some(parent) = row.parent_id else {
            return;
        };
        let Some(state) = self.manager.get_state(connection_id).await else {
            return;
        };
        let (kind, picked, stand_in, now) = {
            let state = state.read().await;
            let selection = crate::acp::selection::selection_snapshot(&state).in_force();
            let now = selection
                .mode_id
                .or_else(|| selection.config_values.get(MODE_OPTION).cloned());
            let picked = state.picked_mode.is_some();
            (state.agent_type, picked, state.stand_in.clone(), now)
        };
        let stays = picked || self.setup(&row, kind).await.fixed_mode;
        if let Some(stand_in) = &stand_in {
            stand_in.allow_tools(!stays && switch::may_do_all(&self.manager, parent, kind).await);
        }
        if stays {
            return;
        }
        let Some(want) = switch::mode_like(&self.manager, parent, kind, true).await else {
            return;
        };
        if now.as_deref() == Some(want.as_str()) || now.is_none() {
            return;
        }
        let asks = switch::mode_like(&self.manager, parent, kind, false).await.is_none();
        let own_mode = stand_in.as_ref().is_some_and(|stand_in| stand_in.has_own_mode());
        if asks && own_mode {
            return;
        }
        if let Some(stand_in) = &stand_in {
            stand_in.set_own_mode(false);
        }
        let set = self.manager.follow_mode(connection_id, want);
        if let Ok(Err(error)) = tokio::time::timeout(SET_WAIT, set).await {
            log("the agent's mode did not follow its parent's", id, &error);
        }
    }

    /// What goes after a message: the frame that names it, and for the first
    /// one a session gets, who the assistant is that it works as.
    async fn suffix(&self, connection_id: &str, message: &Outgoing) -> Vec<PromptInputBlock> {
        let mut frames: Vec<String> =
            render_operation_frame(&message.delivery_id).into_iter().collect();
        let first = match self.manager.get_state(connection_id).await {
            Some(state) => state.read().await.turns_completed == 0,
            None => false,
        };
        if first {
            let id = message.conversation_id;
            let ran_as = conversation_service::get_assistant_run(&self.db.conn, id).await;
            if let Ok(Some(Some(assistant))) = ran_as {
                frames.extend(render_assistant_brief(&assistant.name, &assistant.instructions));
            }
        }
        frames
            .into_iter()
            .map(|text| PromptInputBlock::Text { text })
            .collect()
    }
}

/// What the connection says of a message it carries.
struct Hears {
    engine: Collab,
    conversation_id: i32,
}

#[async_trait]
impl PromptReceiptSink for Hears {
    async fn attempted(&self, op_id: &str) -> Result<(), String> {
        self.engine.attempted(self.conversation_id, op_id).await
    }

    async fn received(&self, op_id: &str, _via: ReceiptVia) {
        self.engine.received(op_id).await;
    }
}

/// Whether `error` says that the message did not go out for a reason that
/// passes: a turn began, the connection went or is on its way elsewhere.
fn passes(error: &AcpError) -> bool {
    matches!(
        error,
        AcpError::TurnInProgress
            | AcpError::NoActiveTurn
            | AcpError::ConnectionNotFound(_)
            | AcpError::ConnectionReplaced { .. }
            | AcpError::ProcessExited
    )
}

#[async_trait]
impl Sessions for LiveSessions {
    async fn look(&self, conversation_id: i32) -> Look {
        if let Some(moves) = self.manager.moves() {
            if moves.is_changing(conversation_id) {
                return Look::Held;
            }
        }
        let stopped = conversation_stop_service::get(&self.db.conn, conversation_id).await;
        if !matches!(stopped, Ok(None)) {
            return Look::Held;
        }
        // An assistant's own session is its engine's to open and to write to,
        // which takes what comes for it there (`personal_agent`).
        let there = conversation_service::get_by_id(&self.db.conn, conversation_id).await;
        if there.is_ok_and(|there| there.kind == conversation::ConversationKind::Personal) {
            return Look::Held;
        }
        let Some(live) = self.manager.connection_of(conversation_id).await else {
            return Look::Closed;
        };
        // A call that waits for the user's answer has the agent; a question
        // no call waits for any more has nobody.
        let questions = pending_question_service::open_in(&self.db.conn, conversation_id).await;
        let called = questions
            .is_ok_and(|open| open.iter().any(|asked| asked.state == QuestionState::Attached));
        let host = session_host::of(&live.id);
        {
            let state = live.state.read().await;
            let opening = state.status == ConnectionStatus::Connecting
                || host.as_ref().is_some_and(|host| !host.is_open());
            let card = called
                || state.waits_on_answer()
                || hosted::of(&live.id).is_some_and(|hosted| hosted.waits_on_answer());
            let limit = host
                .as_ref()
                .is_some_and(|host| host.shell().turn_status().waiting_on_limit());
            if opening || card || limit || state.rewind_hold.is_some() {
                return Look::Held;
            }
        }
        match self.turn_of(&live).await {
            Some(turn) => Look::Running(turn),
            None => Look::Idle {
                connection_id: live.id,
            },
        }
    }

    async fn open(&self, row: &session::Model) -> Result<(), String> {
        let there = conversation_service::get_by_id(&self.db.conn, row.conversation_id)
            .await
            .map_err(|error| error.to_string())?;
        let opened = if there.external_id.is_none() && row.parent_id.is_some() {
            Box::pin(self.open_new(row)).await
        } else {
            Box::pin(self.open_again(row)).await
        };
        opened.map_err(|why| match why.trim() {
            "" => "it could not be opened.".to_owned(),
            why => why.to_owned(),
        })
    }

    async fn send(&self, connection_id: &str, message: &Outgoing) -> Result<(), SendError> {
        let id = message.conversation_id;
        let Some(engine) = self.engine.get().cloned() else {
            return Err(SendError::NotNow);
        };
        let there = conversation_service::get_by_id(&self.db.conn, id)
            .await
            .map_err(|error| SendError::Refused(error.to_string()))?;
        self.follow_parent(connection_id, id).await;
        let receipt = PromptReceipt {
            op_id: message.delivery_id.clone(),
            sink: Arc::new(Hears {
                engine,
                conversation_id: id,
            }),
        };
        let suffix = self.suffix(connection_id, message).await;
        let sent = self
            .manager
            .send_delivery(&self.db, connection_id, there.folder_id, message, suffix, receipt)
            .await;
        match sent {
            Ok(PromptSendOutcome::Admitted { .. }) => Ok(()),
            Ok(PromptSendOutcome::Denied(denial)) => Err(SendError::Refused(denial.reason)),
            Ok(PromptSendOutcome::Rerouted(reroute)) => {
                if let Some(handle) = reroute.handle {
                    crate::acp::prompt_admission::release_prompt_handles(&[handle]);
                }
                Err(SendError::NotNow)
            }
            Ok(_) => Err(SendError::NotNow),
            Err(error) if passes(&error) => Err(SendError::NotNow),
            Err(error @ AcpError::DeliveryUnknown) => Err(SendError::Unknown(error.to_string())),
            Err(error) => Err(SendError::Refused(error.to_string())),
        }
    }

    async fn steer(
        &self,
        connection_id: &str,
        turn: u64,
        message: &Outgoing,
    ) -> Result<(), SendError> {
        let Some(text) = render_operation_frame(&message.delivery_id) else {
            return Err(SendError::Refused("it could not be named.".to_owned()));
        };
        let steered = self
            .manager
            .steer_delivery(connection_id, turn, PromptInputBlock::Text { text }, message)
            .await;
        match steered {
            Ok(SteerOutcome::Injected | SteerOutcome::StartedNewTurn) => Ok(()),
            Ok(_) => Err(SendError::NotNow),
            Err(AcpError::PromptDenied(why)) => Err(SendError::Refused(why)),
            Err(error @ AcpError::ProcessExited) => Err(SendError::Unknown(error.to_string())),
            Err(error) if passes(&error) => Err(SendError::NotNow),
            Err(error) => Err(SendError::Unknown(error.to_string())),
        }
    }

    async fn screened(
        &self,
        connection_id: &str,
        message: &Outgoing,
    ) -> Result<String, SendError> {
        match self.manager.admit_delivery(connection_id, message).await {
            Ok((blocks, frames)) => {
                let texts = blocks.iter().chain(&frames).filter_map(|block| match block {
                    PromptInputBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                });
                Ok(texts.collect::<Vec<_>>().join("\n\n"))
            }
            Err(AcpError::PromptDenied(why)) => Err(SendError::Refused(why)),
            Err(_) => Err(SendError::NotNow),
        }
    }

    fn screens(&self) -> bool {
        prompt_admission::admits_prompts()
    }

    async fn has_read(&self, conversation_id: i32, delivery_id: &str) -> Option<bool> {
        let live = self.manager.connection_of(conversation_id).await?;
        let open = session_host::of(&live.id)?.shell().turn_status().open?;
        let steer = open.steers.iter().find(|steer| steer.op_id == delivery_id)?;
        Some(steer.state == SteerState::Consumed)
    }

    async fn own_record_names(&self, conversation_id: i32, delivery_id: &str) -> bool {
        let Ok(read) = conversation_segments(&self.db.conn, conversation_id).await else {
            return false;
        };
        let needle = delivery_id.to_owned();
        let looked = tokio::task::spawn_blocking(move || {
            read.segments.iter().any(|segment| {
                let (Some(session), Some(env)) =
                    (segment.external_id.as_deref(), segment.env.as_ref())
                else {
                    return false;
                };
                crate::parsers::build_agent_parser(segment.kind, env)
                    .own_record_contains(session, &needle)
                    == Some(true)
            })
        });
        looked.await.unwrap_or(false)
    }

    async fn in_users_turn(&self, conversation_id: i32) -> bool {
        let Some(live) = self.manager.connection_of(conversation_id).await else {
            return false;
        };
        let Some(turn) = self.turn_of(&live).await.filter(|turn| !turn.own) else {
            return false;
        };
        match turn.delivery_id.as_deref() {
            None => true,
            // Of a run only when one is at work.
            Some(super::GOES_ON) => {
                let run = svc::open_run_of(&self.db.conn, conversation_id).await;
                !run.is_ok_and(|run| run.is_some_and(|run| run.state == RunState::Running))
            }
            Some(_) => false,
        }
    }

    async fn last_reply(&self, conversation_id: i32, deliveries: &[String]) -> Option<String> {
        let items = conversation_items(&self.db, &self.data_dir, conversation_id).await;
        let mut reply = None;
        for item in items.iter().rev() {
            match &item.body {
                ItemBody::AssistantText { text } if !text.trim().is_empty() => {
                    reply.get_or_insert_with(|| text.clone());
                }
                // What it said to the user is not for others.
                ItemBody::UserMessage { source, op_id, .. } => {
                    let of_these = op_id.as_ref().is_some_and(|id| deliveries.contains(id));
                    return reply.filter(|_| *source == UserMessageSource::Collab && of_these);
                }
                _ => {}
            }
        }
        None
    }

    async fn ended_turns(&self, conversation_id: i32) -> Vec<EndedTurn> {
        match self.manager.connection_of(conversation_id).await {
            Some(live) => live.state.write().await.take_ended_turns(),
            None => Vec::new(),
        }
    }

    async fn takes(&self, conversation_id: i32) -> Takes {
        // An assistant hears of it with its next delivery (`personal_agent`).
        let there = conversation_service::get_by_id(&self.db.conn, conversation_id).await;
        if there.is_ok_and(|there| there.kind == conversation::ConversationKind::Personal) {
            return Takes::Nothing;
        }
        match self.manager.connection_of(conversation_id).await {
            Some(live) => self.takes_in(&*live.state.read().await),
            None => Takes::Nothing,
        }
    }

    async fn reaches_others(&self, conversation_id: i32) -> bool {
        match self.manager.connection_of(conversation_id).await {
            Some(live) => live.state.read().await.agent_tools_available,
            None => false,
        }
    }

    async fn left_running(&self, conversation_id: i32) -> Option<Box<dyn LeftRunning>> {
        let timing = HoldTiming::from_env();
        let live = self.manager.connection_of(conversation_id).await?;
        let probe = should_hold(&self.manager, &live.id, "end_turn", &timing).await?;
        // Agents it started are waited for another way.
        if probe.blocker != Some(ConnectionBusy::BackgroundWork) {
            return None;
        }
        Some(Box::new(Behind {
            manager: self.manager.clone_ref(),
            connection_id: live.id,
            since: probe.turn_ended_at(),
            timing,
        }))
    }

    async fn cancel(&self, conversation_id: i32, work: bool) {
        // One that waits for a limit goes on by itself, unless it is told.
        crate::sources::stops::moved_on(conversation_id).await;
        let Some(live) = self.manager.connection_of(conversation_id).await else {
            return;
        };
        let conn = &self.db.conn;
        let stopped = match work {
            true => self.manager.stop_own_work(conn, &live.id).await,
            false => self.manager.cancel(conn, &live.id).await,
        };
        if let Err(error) = stopped {
            log("the agent's turn was not stopped", conversation_id, &error);
        }
    }

    async fn close(&self, conversation_id: i32) {
        crate::sources::stops::moved_on(conversation_id).await;
        while let Some(live) = self.manager.connection_of(conversation_id).await {
            if self.manager.let_go(&live.id).await.is_err() {
                return;
            }
        }
    }

    async fn discard(&self, conversation_id: i32) {
        self.close(conversation_id).await;
        let conn = &self.db.conn;
        let made = match svc::session(conn, conversation_id).await {
            Ok(Some(row)) => row.worktree_base.zip(row.worktree_branch),
            _ => None,
        };
        let there = conversation::Entity::find_by_id(conversation_id).one(conn).await;
        let (Some((base, branch)), Ok(Some(there))) = (made, there) else {
            return;
        };
        let folder = folder_service::get_folder_by_id(conn, there.folder_id).await;
        let Ok(Some(folder)) = folder else {
            return;
        };
        if !worktree::remove_if_untouched(Path::new(&folder.path), &base, &branch).await {
            return;
        }
        if let Ok(true) = folder_service::retire_folder_if_unused(conn, folder.id).await {
            emit_folder_deleted(&self.emitter, folder.id);
        }
    }

    async fn connection_of(&self, conversation_id: i32) -> Option<String> {
        Some(self.manager.connection_of(conversation_id).await?.id)
    }

    async fn in_a_turn(&self) -> Vec<(i32, Option<DateTime<Utc>>)> {
        let mut out = Vec::new();
        for live in self.manager.with_conversations().await {
            let Some(id) = live.conversation_id else {
                continue;
            };
            if self.turn_of(&live).await.is_none() {
                continue;
            }
            let state = live.state.read().await;
            out.push((id, state.live_message.as_ref().map(|reply| reply.started_at)));
        }
        out
    }

    async fn still_at(&self, conversation_id: i32, since: DateTime<Utc>) -> bool {
        let Some(live) = self.manager.connection_of(conversation_id).await else {
            return false;
        };
        if self.turn_of(&live).await.is_none() {
            return false;
        }
        // None ended since. When this one began nothing says for sure: what is
        // kept is its first output.
        let status = session_host::of(&live.id).map(|host| host.shell().turn_status());
        let last = status.and_then(|status| status.last_terminal).map(|last| last.at);
        let ended = last.max(live.state.read().await.last_turn_completed_at);
        ended.is_none_or(|ended| ended <= since)
    }

    async fn last_step(&self, conversation_id: i32) -> Option<LastStep> {
        let live = self.manager.connection_of(conversation_id).await?;
        let state = live.state.read().await;
        let blocked = state.blocking_prompt(STEP_CHARS);
        Some(LastStep {
            what: state.latest_step(STEP_CHARS),
            at: state.last_event_at,
            waits_for_user: blocked.map(|on| on.title.unwrap_or_else(|| "an answer".to_owned())),
        })
    }

    async fn tell_lists(&self, conversation_ids: &[i32]) {
        for id in conversation_ids {
            emit_conversation_upsert(&self.emitter, &self.db.conn, *id).await;
        }
    }

    async fn tell_left(&self, conversation_id: i32, left: AcpEvent) {
        let asks = matches!(&left, AcpEvent::AgentsAtWork { asks: true, .. });
        if asks || self.manager.shows_question(conversation_id).await {
            self.manager
                .show_questions(&self.db.conn, conversation_id)
                .await;
        }
        let Some(live) = self.manager.connection_of(conversation_id).await else {
            return;
        };
        emit_with_state_built(&live.state, &live.emitter, |state| {
            let AcpEvent::AgentsAtWork { agents, mail, asks } = &left else {
                return None;
            };
            let known = state.agents_at_work == *agents
                && state.agents_mail == *mail
                && state.agents_asks == *asks;
            (!known).then_some(left)
        })
        .await;
    }

    async fn note_moved(&self, root_id: i32, at: DateTime<Utc>) {
        if let Some(live) = self.manager.connection_of(root_id).await {
            let mut state = live.state.write().await;
            state.agents_moved_at = state.agents_moved_at.max(Some(at));
        }
    }

    fn tell_tree(&self, root_id: i32) {
        emit_event(&self.emitter, COLLAB_CHANGED_EVENT, CollabChanged { root_id });
    }
}

/// See [`LeftRunning`].
struct Behind {
    manager: ConnectionManager,
    connection_id: String,
    since: DateTime<Utc>,
    timing: HoldTiming,
}

#[async_trait]
impl LeftRunning for Behind {
    async fn settled(&mut self) -> Option<Settled> {
        let stop = CancellationToken::new();
        let settled =
            wait_until_settled(&self.manager, &self.connection_id, self.timing, &stop).await;
        let cut_short = [
            HoldOutcome::ConnectionLost,
            HoldOutcome::Stopped,
            HoldOutcome::Cancelled,
        ];
        if cut_short.contains(&settled.outcome) {
            return None;
        }
        let said = settled.last.as_ref().and_then(|probe| probe.last_background_reply.clone());
        Some(Settled {
            said: said.filter(|(at, _)| *at > self.since).map(|(_, text)| text),
            leftover: settled.leftover().to_vec(),
        })
    }
}

/// Make the engine for `manager`, and let the connections know of it. Started
/// apart ([`run`]): nothing goes out before the runtime is ready.
pub fn install(
    manager: &ConnectionManager,
    db: AppDatabase,
    data_dir: PathBuf,
    emitter: EventEmitter,
    starts: Arc<dyn super::Starts>,
) -> Collab {
    let sessions = Arc::new(LiveSessions::new(
        manager.clone_ref(),
        AppDatabase {
            conn: db.conn.clone(),
        },
        data_dir,
        emitter,
    ));
    let engine = Collab::new(
        db.conn,
        Arc::clone(&sessions) as Arc<dyn Sessions>,
        starts,
        super::Me::current(),
        super::Timing::default(),
    );
    sessions.set_engine(engine.clone());
    manager.install_collab(engine.clone());
    engine
}

/// Go on with what the last runtime left, and look after the trees from here
/// on.
pub async fn run(engine: Collab) {
    engine.go_on_after_start().await;
    engine.keep_looking().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Of an agent that never got its task nothing stays, unless something was
    /// put into the copy made for it.
    #[tokio::test]
    async fn the_worktree_of_an_agent_that_never_began_goes_with_it() {
        use crate::acp::collab::testing::start_in;
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};

        let (_dir, top) = worktree::tests::repository().await;
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, &top.to_string_lossy()).await;
        let root = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let conn = db.conn.clone();
        let sessions =
            LiveSessions::new(ConnectionManager::new(), db, top.clone(), EventEmitter::Noop);
        for (name, touched) in [("ui", false), ("docs", true)] {
            let id = start_in(&conn, root, name, Some(name)).await;
            let own = svc::session(&conn, id).await.unwrap().unwrap();
            let made = worktree::make(&top, &own.worktree_branch.unwrap()).await.unwrap();
            let path = made.workspace.to_string_lossy().into_owned();
            let own = folder_service::ensure_worktree_folder_closed(&conn, &path, folder)
                .await
                .unwrap();
            svc::set_worktree(&conn, id, own.id, &made.base, &made.branch).await.unwrap();
            if touched {
                std::fs::write(made.root.join("new.txt"), "new").unwrap();
            }
            assert!(svc::fail_start(&conn, id, "it ended.").await.unwrap());
            sessions.discard(id).await;
            assert_eq!(made.root.exists(), touched, "{name}");
            let there = folder_service::get_folder_by_id(&conn, own.id).await.unwrap();
            assert_eq!(there.is_some(), touched, "{name}");
        }
    }
}
