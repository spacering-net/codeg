//! Another account's session on a hosted connection (task E1).
//!
//! An account move, by hand or on a usage limit, keeps the connection: its
//! id, its shell, its transcript and the turn that goes on. Only the agent's
//! session is replaced ([`ConnectionShell::release_session`], then
//! [`ConnectionShell::open_session`]), and with it what [`Hosted`] says it
//! runs on, so whatever looks at the connection's account later (a changed
//! credential, a write from outside Codeg) looks at the new one.
//!
//! From the release until the move is settled ([`Hosted::finish_move`],
//! called by `acp::account_moves`) the connection keeps what it let go of,
//! holds its own prompt lock, and counts as busy. A fresh session that waits
//! for the user's next message gives the lock back for that one message
//! ([`Hosted::keep_first`]).

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};

use codeg_history::segments::Boundary;
use codeg_protocol::agent::{
    AgentInstanceId, CancelCause, ConfigChoice, CredentialBinding, Ineligible, MoveError,
};
use tokio::sync::OwnedMutexGuard;

use super::*;
use crate::acp::ext_launch::with_extension_env;
use crate::driver::shell::{OpenSessionError, SessionSwap, SwappedSession};
use crate::driver::turn::SessionEnd;
use crate::drivers::runtime::RunningCli;
use crate::limit_relay::ModelInUse;

/// What a hosted connection's session runs on.
#[derive(Clone)]
pub(crate) struct Session {
    /// As its process was started.
    pub launch: ResolvedLaunch,
    /// The transcript segment its items are in.
    pub segment: String,
    /// The fingerprint of its launch as configured
    /// ([`AgentConnection::config_fingerprint`]).
    pub fingerprint: String,
    /// Keeps the copy of the CLI it runs from being cleaned up. The first
    /// session's is held by the connection's thread.
    #[allow(dead_code)] // held for its `Drop`
    pub running: Option<Arc<RunningCli>>,
}

/// A move of the connection's conversation, while one is at work or waits.
#[derive(Default)]
pub(super) struct Moving {
    /// What the move let go of. Set for as long as the move isn't settled.
    previous: Option<Previous>,
    /// The connection's prompt lock: no prompt is admitted meanwhile.
    guard: Option<OwnedMutexGuard<()>>,
    waiting: Option<Waits>,
    /// The message the waiting session is opened with, until the handoff goes
    /// out ahead of it.
    first: Option<ConnectionCommand>,
    /// The sessions moves opened here afresh: the move writes their ids to the
    /// conversation, not whoever sees them start.
    opened: HashSet<String>,
}

#[derive(Clone)]
struct Previous {
    /// `None` when no native session was open.
    swap: Option<SessionSwap>,
    session: Session,
}

/// A fresh session that waits for the conversation's next message.
struct Waits {
    moves: Arc<AccountMoves>,
    conversation_id: i32,
    /// The native session the conversation is still on.
    row_session: Option<String>,
    /// The message came: it is on its way.
    sending: bool,
}

/// How [`Hosted::open_under`] opens a session.
pub(crate) struct Opening {
    pub session: SessionTarget,
    pub segment: String,
    pub options: Vec<InitialOption>,
    /// The move that opens `segment`, when it is a new one.
    pub boundary: Option<Boundary>,
}

fn failed(error: impl ToString) -> MoveError {
    MoveError::Failed {
        message: error.to_string(),
    }
}

impl Hosted {
    fn session(&self) -> Session {
        lock(&self.session).clone()
    }

    /// The fingerprint of the launch the session runs on, as configured.
    pub(crate) fn fingerprint(&self) -> String {
        lock(&self.session).fingerprint.clone()
    }

    pub(crate) fn segment(&self) -> String {
        lock(&self.session).segment.clone()
    }

    pub(crate) fn unattended(&self) -> bool {
        self.unattended
    }

    /// A move let go of the connection's session and isn't settled yet; that
    /// includes a fresh session waiting for the next message.
    pub(crate) fn is_moving(&self) -> bool {
        lock(&self.moving).previous.is_some()
    }

    /// Whether a move opened the native session `session_id` here afresh.
    pub(crate) fn opened_by_move(&self, session_id: &str) -> bool {
        lock(&self.moving).opened.contains(session_id)
    }

    /// Whether the conversation is on the native session `session_id`, though
    /// a fresh one waits here for its next message.
    pub(crate) fn holds_session(&self, session_id: &str) -> bool {
        lock(&self.moving)
            .waiting
            .as_ref()
            .is_some_and(|waits| waits.row_session.as_deref() == Some(session_id))
    }

    /// A move opened the native session `session_id` here afresh.
    pub(crate) fn note_opened(&self, session_id: &str) {
        lock(&self.moving).opened.insert(session_id.to_owned());
    }

    /// Let go of the session for a move; how many requests that withdrew.
    /// `end` says what becomes of an open turn: one that is `Closed` is only
    /// ever what the move opened itself, as it doesn't start while a turn
    /// runs. Letting go again keeps what was let go of first.
    pub(crate) async fn release(&self, end: SessionEnd) -> Result<u32, MoveError> {
        let (first, held) = {
            let moving = lock(&self.moving);
            (moving.previous.is_none(), moving.guard.is_some())
        };
        let guard = if held {
            None
        } else {
            Some(Arc::clone(&self.prompt_lock).lock_owned().await)
        };
        if first {
            // Since the move looked at the conversation, a turn started, or a
            // prompt was admitted that is about to start one. A turn the move
            // carries on is open.
            let carried =
                end == SessionEnd::Continued && self.shell.turn_status().open.is_some();
            if !carried && self.turn_in_flight(&*self.state.read().await) {
                return Err(MoveError::Ineligible {
                    reason: Ineligible::TurnRunning,
                });
            }
        }
        let released = self
            .shell
            .release_session(end, CancelCause::Moved)
            .await
            .map_err(failed)?;
        let session = self.session();
        let mut moving = lock(&self.moving);
        if guard.is_some() {
            moving.guard = guard;
        }
        moving.previous.get_or_insert(Previous {
            swap: released.previous,
            session,
        });
        Ok(released.withdrawn_requests)
    }

    /// Open a session under `launch` (another account's, as resolved) on the
    /// released connection, and run on it from now on. On an error the
    /// connection is still released.
    pub(crate) async fn open_under(
        self: &Arc<Self>,
        mut launch: ResolvedLaunch,
        opening: Opening,
    ) -> Result<SwappedSession, MoveError> {
        let kind = launch.instance.kind();
        // As the manager does for a new connection.
        launch
            .env_remove
            .retain(|name| name != crate::cli_run::CLI_CALLER_ENV);
        launch.env_set.insert(
            crate::cli_run::CLI_CALLER_ENV.to_owned(),
            self.shell.connection_id().to_owned(),
        );
        let runtime_env = acp_spawn_env(&launch);
        let fingerprint = crate::commands::acp::fingerprint_config(kind, &runtime_env);
        let process_env = with_extension_env(&runtime_env, &self.extension_env);
        let process = process_launch(launch, &process_env);
        let running = runtime::installed().map(|clis| {
            static SWAPS: AtomicU64 = AtomicU64::new(0);
            let nth = SWAPS.fetch_add(1, Ordering::Relaxed);
            // The first session's copy is marked under the connection's id.
            let key = format!("{}/{nth}", self.shell.connection_id());
            Arc::new(clis.running(&key, &process.program))
        });
        if running.is_some() && kind == AgentType::Codex {
            crate::acp::codex_catalog_refresh::before_launch(&process_env).await;
        }
        let Opening {
            session,
            segment,
            options,
            boundary,
        } = opening;
        let swap = SessionSwap {
            launch: process.clone(),
            session,
            segment: segment.clone(),
            initial_options: options,
            boundary,
        };
        let opened = match self.shell.open_session(swap).await {
            Ok(opened) => opened,
            Err(error) => {
                if let OpenSessionError::Host(host) = &error {
                    if let Some(running) = running.as_ref().filter(|_| process_went_away(host)) {
                        running.failed_to_start();
                    }
                    if is_auth_failure(host) {
                        crate::drivers::startup::report_auth_failure(&process.instance);
                    }
                }
                return Err(failed(error));
            }
        };
        if let Some(running) = &running {
            running.started();
        }
        self.run_on(Session {
            launch: process,
            segment,
            fingerprint,
            running,
        })
        .await;
        remember_models(self);
        Ok(opened)
    }

    /// Open again what the move let go of; `false` when no session was open
    /// then.
    pub(crate) async fn reopen_previous(self: &Arc<Self>) -> Result<bool, MoveError> {
        let previous = lock(&self.moving).previous.clone();
        let Some(Previous {
            swap: Some(swap),
            session,
        }) = previous
        else {
            return Ok(false);
        };
        self.shell.open_session(swap).await.map_err(failed)?;
        self.run_on(session).await;
        Ok(true)
    }

    /// The account the session that was let go of ran on.
    pub(crate) fn previous_instance(&self) -> Option<AgentInstanceId> {
        lock(&self.moving)
            .previous
            .as_ref()
            .map(|previous| previous.session.launch.instance.clone())
    }

    /// The segment and the options, at their last values, of the session that
    /// was let go of; `None` when none was open.
    pub(crate) fn previous_session(&self) -> Option<(String, Vec<InitialOption>)> {
        let moving = lock(&self.moving);
        let swap = moving.previous.as_ref()?.swap.as_ref()?;
        Some((swap.segment.clone(), swap.initial_options.clone()))
    }

    async fn run_on(self: &Arc<Self>, session: Session) {
        let launch = session.launch.clone();
        *lock(&self.session) = session;
        // Both are about the other session's file.
        *lock(&self.owed) = None;
        *lock(&self.watched) = None;
        if self.extension_env.is_empty() {
            name_usage_report(&self.state, &self.emitter, &launch).await;
        } else if runtime::installed().is_some()
            && matches!(
                launch.instance.kind(),
                AgentType::ClaudeCode | AgentType::Codex
            )
        {
            crate::driver::shell::bind_usage_limits(
                &self.state,
                &self.emitter,
                launch.instance.kind(),
                acp_spawn_env(&launch),
            );
        }
        self.watch_native_file().await;
    }

    /// The move is settled: the connection is open, on the account its
    /// conversation is on.
    pub(crate) fn finish_move(&self) {
        let mut moving = lock(&self.moving);
        moving.previous = None;
        moving.waiting = None;
        moving.guard = None;
    }

    /// The session a move opened afresh waits for the next message of
    /// `conversation_id`, which is on `row_session` until then.
    pub(crate) fn wait_for_first(
        &self,
        moves: Arc<AccountMoves>,
        conversation_id: i32,
        row_session: Option<String>,
    ) {
        let mut moving = lock(&self.moving);
        moving.waiting = Some(Waits {
            moves,
            conversation_id,
            row_session,
            sending: false,
        });
        moving.guard = None;
    }

    /// The send gate admitted `command`. When a fresh session waits for it, it
    /// is kept and the handoff goes out ahead of it, which commits the move;
    /// otherwise it comes back, to be queued as usual.
    pub(crate) fn keep_first(
        self: &Arc<Self>,
        command: ConnectionCommand,
    ) -> Option<ConnectionCommand> {
        let (moves, conversation_id) = {
            let mut moving = lock(&self.moving);
            let Some(waits) = moving.waiting.as_mut().filter(|waits| !waits.sending) else {
                return Some(command);
            };
            waits.sending = true;
            let to = (Arc::clone(&waits.moves), waits.conversation_id);
            moving.first = Some(command);
            to
        };
        let hosted = Arc::clone(self);
        tokio::spawn(async move { moves.send_first(&hosted, conversation_id).await });
        None
    }

    /// The text of the message kept for the waiting session.
    pub(crate) fn first_text(&self) -> Option<String> {
        match lock(&self.moving).first.as_ref()? {
            ConnectionCommand::Prompt { blocks, .. } => {
                crate::limit_relay::last_text(blocks).map(str::to_owned)
            }
            _ => None,
        }
    }

    pub(crate) fn take_first(&self) -> Option<ConnectionCommand> {
        lock(&self.moving).first.take()
    }

    /// The connection is over. A fresh session that waited went with it: its
    /// move is rolled back.
    pub(super) async fn connection_ended(&self) {
        let waiting = {
            let mut moving = lock(&self.moving);
            moving.first = None;
            moving.waiting.take()
        };
        if let Some(waits) = waiting {
            waits.moves.drop_waiting(waits.conversation_id).await;
        }
    }

    /// The model the session runs on.
    pub(crate) fn model_in_use(&self) -> ModelInUse {
        let options = self.options();
        let Some((_, Some(value), choices)) = model_option(&options) else {
            return ModelInUse::default();
        };
        choices
            .iter()
            .find(|choice| choice.value == value)
            .map(|choice| ModelInUse {
                model_id: choice.model_id.clone(),
                context_window: choice.context_window,
            })
            .unwrap_or_default()
    }

    /// The model option's value.
    pub(crate) fn model_value(&self) -> Option<String> {
        let options = self.options();
        let (_, value, _) = model_option(&options)?;
        value.map(str::to_owned)
    }
}

/// The model option: its id, its current value and its choices.
pub(crate) fn model_option(
    options: &[ConfigOption],
) -> Option<(&str, Option<&str>, &[ConfigChoice])> {
    options.iter().find_map(|option| match &option.kind {
        OptionKind::Select { value, choices } if option.category == OptionCategory::Model => {
            Some((option.id.as_str(), value.as_deref(), choices.as_slice()))
        }
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// The models each account offers
// ---------------------------------------------------------------------------

type Offered = (CredentialBinding, Vec<ConfigChoice>);

/// What each account's last session offered, with the credential it ran on:
/// asking an account that has no session open takes starting one.
static MODELS: LazyLock<Mutex<HashMap<AgentInstanceId, Offered>>> =
    LazyLock::new(Default::default);

/// Keep the models `hosted`'s session offers.
pub(super) fn remember_models(hosted: &Hosted) {
    let options = hosted.options();
    let Some((_, _, choices)) = model_option(&options).filter(|(.., all)| !all.is_empty()) else {
        return;
    };
    let launch = hosted.launch();
    lock(&MODELS).insert(
        launch.instance,
        (launch.credential_binding, choices.to_vec()),
    );
}

/// The models `instance` offered while signed in with `binding`, if one of its
/// sessions said.
pub(crate) fn known_models(
    instance: &AgentInstanceId,
    binding: &CredentialBinding,
) -> Option<Vec<ConfigChoice>> {
    lock(&MODELS)
        .get(instance)
        .filter(|(with, _)| with == binding)
        .map(|(_, choices)| choices.clone())
}

/// The credential of `binding` changed: what it was offered may not be any
/// more.
pub(crate) fn forget_models(binding: &CredentialBinding) {
    lock(&MODELS).retain(|_, (with, _)| with != binding);
}
