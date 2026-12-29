//! The session of a live connection, whichever way its agent is driven: a
//! native driver's ([`hosted`]), or the process of an ACP agent. What another
//! source's session needs to take its place.
//!
//! A move keeps the connection: its id, its shell, its transcript and the turn
//! that goes on. Only the agent's session is replaced
//! ([`ConnectionShell::release_session`], then
//! [`ConnectionShell::open_session`]), and with it what [`SessionHost`] says
//! it runs on, so whatever looks at the connection's account later (a changed
//! credential, a write from outside Codeg) looks at the new one.
//!
//! From the release until the move is settled ([`SessionHost::finish_move`],
//! called by `acp::account_moves`) the connection keeps what it let go of,
//! holds its own prompt lock, and counts as busy. A fresh session that waits
//! for the user's next message gives the lock back for that one message
//! ([`SessionHost::keep_first`]).
//!
//! Another agent's session takes a connection of its own kind
//! ([`ConnectionManager::replace_connection`](crate::acp::manager::ConnectionManager)):
//! it is opened there the same way, and [`SessionHost::arrives`] says so until
//! the move is settled.

use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use chrono::Utc;
use codeg_history::segments::Boundary;
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, CancelCause, ConfigChoice, ConfigOption, CredentialBinding,
    Ineligible, InitialOption, Item, LastRoute, MoveError, OptionCategory, OptionKind, PickReason,
    ResolvedLaunch, SessionPatch, TurnOrigin,
};
use tokio::sync::OwnedMutexGuard;

use super::hosted::{self, running_tasks, Hosted};
use super::*;
use crate::acp::account_moves::AccountMoves;
use crate::driver::shell::{SessionSwap, SessionTarget, SwappedSession};
use crate::driver::turn::SessionEnd;
use crate::drivers::runtime::RunningCli;
use crate::sources::model_match::ModelInUse;
use crate::sources::open::OpenSession;
use crate::sources::route::leads_elsewhere;
use crate::sources::stops::last_text;

/// How long the end of a turn that was held back may take to be told, and how
/// often that is looked at.
const END_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
const END_POLL: std::time::Duration = std::time::Duration::from_millis(5);

// ---------------------------------------------------------------------------
// The live connections
// ---------------------------------------------------------------------------

enum Live {
    Native(Arc<Hosted>),
    Acp(Arc<SessionHost>),
}

impl Live {
    fn host(&self) -> &Arc<SessionHost> {
        match self {
            Self::Native(hosted) => &hosted.host,
            Self::Acp(host) => host,
        }
    }
}

/// Every live connection, from before its map entry exists until its thread
/// ends.
static LIVE: LazyLock<Mutex<HashMap<String, Live>>> = LazyLock::new(Default::default);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The session of the connection `connection_id`; `None` once its thread has
/// ended.
pub(crate) fn of(connection_id: &str) -> Option<Arc<SessionHost>> {
    lock(&LIVE)
        .get(connection_id)
        .map(|live| Arc::clone(live.host()))
}

/// The connection `connection_id` when a native driver hosts it
/// ([`hosted::of`]).
pub(super) fn native(connection_id: &str) -> Option<Arc<Hosted>> {
    match lock(&LIVE).get(connection_id)? {
        Live::Native(hosted) => Some(Arc::clone(hosted)),
        Live::Acp(_) => None,
    }
}

/// The connection a native driver hosts whose session is the agent's own
/// `session_id`.
pub(crate) fn on_session(session_id: &str) -> Option<Arc<Hosted>> {
    let native: Vec<Arc<Hosted>> = lock(&LIVE)
        .values()
        .filter_map(|live| match live {
            Live::Native(hosted) => Some(Arc::clone(hosted)),
            Live::Acp(_) => None,
        })
        .collect();
    native
        .into_iter()
        .find(|hosted| hosted.session_id().as_deref() == Some(session_id))
}

/// Whether the conversation on `connection_id` is on the native session
/// `session_id`, though another account's waits there for its next message.
pub(crate) fn holds_session(connection_id: &str, session_id: &str) -> bool {
    of(connection_id).is_some_and(|host| host.holds_session(session_id))
}

/// Whether the conversation's native session is an account move's to write
/// ([`SessionHost::opened_by_move`]), not whoever sees `session_id` start on
/// `connection_id`.
pub(crate) fn moves_write(connection_id: &str, session_id: &str) -> bool {
    of(connection_id).is_some_and(|host| host.is_moving() || host.opened_by_move(session_id))
}

/// The sessions of `connection_id` whose conversation goes on in another one
/// since a rewind.
pub(crate) fn rewound_sessions(connection_id: &str) -> Vec<String> {
    of(connection_id).map_or_else(Vec::new, |host| {
        lock(&host.rewound).iter().cloned().collect()
    })
}

/// Whether a turn runs on the connection of `state`, or one was admitted and
/// is about to, or one waits to go on under another account.
pub(crate) fn turn_in_flight(state: &SessionState) -> bool {
    match of(&state.connection_id) {
        Some(host) => host.turn_in_flight(state),
        None => state.turn_in_flight,
    }
}

/// Keeps a connection in [`LIVE`]; dropped after its teardown, which it tells
/// whoever waits for it ([`SessionHost::ended`]).
pub(super) struct Registration(String);

impl Registration {
    pub(super) fn native(hosted: Arc<Hosted>) -> Self {
        let connection_id = hosted.shell.connection_id().to_owned();
        lock(&LIVE).insert(connection_id.clone(), Live::Native(hosted));
        Self(connection_id)
    }

    pub(super) fn acp(host: Arc<SessionHost>) -> Self {
        let connection_id = host.shell.connection_id().to_owned();
        lock(&LIVE).insert(connection_id.clone(), Live::Acp(host));
        Self(connection_id)
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let live = lock(&LIVE).remove(&self.0);
        if let Some(live) = live {
            live.host().ended.cancel();
        }
    }
}

// ---------------------------------------------------------------------------
// The session
// ---------------------------------------------------------------------------

/// One connection's session, and what it takes to replace it.
pub(crate) struct SessionHost {
    pub(super) shell: Arc<ConnectionShell>,
    /// A native driver runs it, not an ACP agent's process.
    pub(super) native: bool,
    /// What it runs on now.
    pub(super) session: Mutex<Session>,
    /// Counts it as one of the sessions open on its source.
    pub(super) open: Mutex<Arc<OpenSession>>,
    /// What the launch's extensions add to the process's environment, whatever
    /// account it runs on.
    pub(super) extension_env: BTreeMap<String, String>,
    /// Nobody watches it (`hosted::trust_policy`).
    pub(super) unattended: bool,
    pub(super) moving: Mutex<Moving>,
    /// The sessions a rewind put another in the place of
    /// ([`Self::rewinding`]).
    pub(super) rewound: Mutex<HashSet<String>>,
    pub(super) state: Arc<RwLock<SessionState>>,
    pub(super) emitter: EventEmitter,
    /// The connection's own ([`AgentConnection::prompt_lock`]): a prompt is
    /// admitted, and the session restarted between turns, under it.
    pub(super) prompt_lock: Arc<tokio::sync::Mutex<()>>,
    /// Its agent is gone, and its thread is done ([`Registration`]).
    pub(super) ended: CancellationToken,
}

/// What a connection's session runs on.
#[derive(Clone)]
pub(crate) struct Session {
    /// As a native driver's process was started; for an ACP agent as it was
    /// resolved.
    pub launch: ResolvedLaunch,
    /// Where that leads, as it was when the session was opened, if that could
    /// be told.
    pub route: Option<LastRoute>,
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
    /// The move sends that message itself: the send gate only keeps it.
    expects_first: bool,
    /// The conversation comes here from another agent's connection.
    arrives: bool,
    /// The sessions moves opened here afresh: the move writes their ids to the
    /// conversation, not whoever sees them start.
    opened: HashSet<String>,
}

#[derive(Clone)]
struct Previous {
    /// `None` when no native session was open.
    swap: Option<SessionSwap>,
    session: Session,
    /// See `SessionState::from_elsewhere`.
    from_elsewhere: bool,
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

/// How [`SessionHost::open_under`] opens a session.
pub(crate) struct Opening {
    pub session: SessionTarget,
    pub segment: String,
    /// What a new session is given of the conversation before its first
    /// message.
    pub history: Vec<Item>,
    pub options: Vec<InitialOption>,
    /// The move that opens `segment`, when it is a new one.
    pub boundary: Option<Boundary>,
    /// Where the source leads ([`Session::route`]).
    pub route: Option<LastRoute>,
    /// See `SessionState::from_elsewhere`.
    pub from_elsewhere: bool,
}

fn failed(error: impl ToString) -> MoveError {
    MoveError::Failed {
        message: error.to_string(),
    }
}

impl SessionHost {
    pub(crate) fn shell(&self) -> &Arc<ConnectionShell> {
        &self.shell
    }

    /// A native driver runs the session, not an ACP agent's process.
    pub(crate) fn is_native(&self) -> bool {
        self.native
    }

    /// Resolves once its agent is gone, and let the session go.
    pub(crate) async fn ended(&self) {
        self.ended.cancelled().await;
    }

    pub(crate) fn has_ended(&self) -> bool {
        self.ended.is_cancelled()
    }

    fn session(&self) -> Session {
        lock(&self.session).clone()
    }

    /// What the session runs on now: its account and credential.
    pub(crate) fn launch(&self) -> ResolvedLaunch {
        lock(&self.session).launch.clone()
    }

    /// Where the session's source led when it was opened.
    pub(crate) fn route(&self) -> Option<LastRoute> {
        lock(&self.session).route.clone()
    }

    /// Whether the session, opened again on `on`, which leads to `now`, goes on
    /// somewhere else than it is.
    pub(crate) fn leaves_for(&self, on: &AgentInstanceId, now: Option<&LastRoute>) -> bool {
        let session = lock(&self.session);
        let then = session.route.as_ref();
        session.launch.instance != *on
            || then.zip(now).is_some_and(|(then, now)| leads_elsewhere(on, then, now))
    }

    /// The session, as one of those open on its source.
    pub(crate) fn open_session(&self) -> Arc<OpenSession> {
        Arc::clone(&lock(&self.open))
    }

    /// The agent is about to be told to rewind, and may put another session in
    /// the place of this one: Pi does. Whoever sees that one start is to know
    /// that it is the same conversation. Returns the session it is on, for
    /// [`Self::rewound`].
    pub(crate) fn rewinding(&self) -> Option<String> {
        let session_id = self.session_id()?;
        lock(&self.rewound).insert(session_id.clone());
        Some(session_id)
    }

    /// The agent is done with a rewind that began on `session_id`, or refused
    /// it. Returns the session it goes on in when that is another one.
    pub(crate) fn rewound(&self, session_id: Option<String>) -> Option<String> {
        let (from, now) = (session_id?, self.session_id()?);
        if from != now {
            return Some(now);
        }
        lock(&self.rewound).remove(&from);
        None
    }

    fn session_id(&self) -> Option<String> {
        self.shell
            .read_transcript(|transcript| transcript.session().session_id.clone())
    }

    /// Publish `event` on the connection.
    pub(crate) fn publish(&self, event: AgentEvent) {
        self.shell
            .event_sink(&self.emitter)
            .emit(self.shell.current(), event);
    }

    /// Have the clients know what the session runs on.
    pub(crate) fn tell_source(&self) {
        let launch = self.launch();
        let patch = Box::new(SessionPatch {
            instance: Some(launch.instance),
            credential_binding: Some(launch.credential_binding),
            ..SessionPatch::default()
        });
        self.publish(AgentEvent::SessionPatch { patch });
    }

    /// Why a new conversation's session runs on its source; `None` for a
    /// session whose source nobody looks at again.
    pub(crate) fn picked(&self) -> Option<PickReason> {
        self.shell
            .read_transcript(|transcript| transcript.session().picked.clone())
    }

    /// Have it known that `reason` picked the source.
    pub(crate) fn tell_picked(&self, reason: PickReason) {
        let patch = Box::new(SessionPatch {
            picked: Some(reason),
            ..SessionPatch::default()
        });
        self.publish(AgentEvent::SessionPatch { patch });
    }

    /// See the free function. A prompt the manager admitted is in flight
    /// before the loop starts its turn. A hosted connection stamps
    /// `turns_completed` at the admission, so once its turn settled the flag
    /// means nothing any more; an ACP one clears the flag itself, and only a
    /// turn that goes on after its end was told is not in it yet.
    pub(crate) fn turn_in_flight(&self, state: &SessionState) -> bool {
        let status = self.shell.turn_status();
        if self.native {
            return status.open.is_some()
                || (state.turn_in_flight && state.turns_completed == status.completed);
        }
        state.turn_in_flight
            || status
                .open
                .is_some_and(|open| open.origin == TurnOrigin::Prompt)
    }

    /// A turn that was held open and just given up on still counts as running
    /// until the connection's loop has said that it ended: wait for that.
    pub(crate) async fn end_told(&self) {
        let told = async {
            while self.shell.owes_end() {
                tokio::time::sleep(END_POLL).await;
            }
        };
        let _ = tokio::time::timeout(END_WAIT, told).await;
    }

    /// Whether the connection's first session opened: its options and
    /// capabilities are the session's own from then on.
    pub(crate) fn is_open(&self) -> bool {
        if self.native {
            self.shell
                .read_transcript(|transcript| transcript.session().capabilities.is_some())
        } else {
            self.shell.opened_once()
        }
    }

    /// Whether the user has to answer something before the first session opens,
    /// like whether the folder is trusted: that may take any time.
    pub(crate) fn asks_first(&self) -> bool {
        !self.is_open()
            && self
                .shell
                .read_transcript(|transcript| !transcript.open_requests().is_empty())
    }

    pub(super) fn options(&self) -> Vec<ConfigOption> {
        self.shell
            .read_transcript(|transcript| transcript.session().options.clone())
            .unwrap_or_default()
    }

    pub(crate) fn has_background_work(&self, now: chrono::DateTime<Utc>) -> bool {
        self.shell
            .read_transcript(|transcript| transcript.has_active_background_work(now))
    }

    /// The names of the background work that still runs.
    pub(crate) fn background_tasks(&self) -> Vec<String> {
        if !self.has_background_work(Utc::now()) {
            return Vec::new();
        }
        self.shell
            .read_transcript(running_tasks)
            .into_iter()
            .map(|(name, _)| name)
            .collect()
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

    /// The connection was opened for a conversation that comes from another
    /// agent, and until it is with this one ([`Self::finish_move`]).
    pub(crate) fn begin_arrival(&self) {
        lock(&self.moving).arrives = true;
    }

    /// Whether the conversation still is another agent's.
    pub(crate) fn arrives(&self) -> bool {
        lock(&self.moving).arrives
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
        self.end_told().await;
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
        let from_elsewhere = self.state.read().await.from_elsewhere;
        let mut moving = lock(&self.moving);
        if guard.is_some() {
            moving.guard = guard;
        }
        moving.previous.get_or_insert(Previous {
            swap: released.previous,
            session,
            from_elsewhere,
        });
        Ok(released.withdrawn_requests)
    }

    /// Open a session under `launch` (another account's, as resolved) on the
    /// released connection, and run on it from now on. On an error the
    /// connection is still released.
    pub(crate) async fn open_under(
        &self,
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
        let (launch, running) = if self.native {
            hosted::prepare_swap(self, launch, &runtime_env).await
        } else {
            (launch, None)
        };
        let Opening {
            session,
            segment,
            history,
            options,
            boundary,
            route,
            from_elsewhere,
        } = opening;
        self.state.write().await.from_elsewhere = from_elsewhere;
        let swap = SessionSwap {
            launch: launch.clone(),
            session,
            segment: segment.clone(),
            history,
            initial_options: options,
            boundary,
        };
        let opened = match self.shell.open_session(swap).await {
            Ok(opened) => opened,
            Err(error) => {
                hosted::swap_failed(&launch, running.as_deref(), &error);
                return Err(failed(error));
            }
        };
        if let Some(running) = &running {
            running.started();
        }
        self.run_on(Session {
            launch,
            route,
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
    pub(crate) async fn reopen_previous(&self) -> Result<bool, MoveError> {
        let previous = lock(&self.moving).previous.clone();
        let Some(Previous {
            swap: Some(swap),
            session,
            from_elsewhere,
        }) = previous
        else {
            return Ok(false);
        };
        // It comes from the target where that had opened it already.
        let from_elsewhere = from_elsewhere
            || self.leaves_for(&session.launch.instance, session.route.as_ref());
        self.state.write().await.from_elsewhere = from_elsewhere;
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

    async fn run_on(&self, session: Session) {
        *lock(&self.open) = Arc::new(OpenSession::on(&session.launch.instance));
        *lock(&self.session) = session;
        if let Some(hosted) = native(self.shell.connection_id()) {
            hosted.session_replaced().await;
        }
    }

    /// The move is settled: the connection is open, on the account its
    /// conversation is on.
    pub(crate) fn finish_move(&self) {
        let mut moving = lock(&self.moving);
        moving.previous = None;
        moving.waiting = None;
        moving.guard = None;
        moving.expects_first = false;
        moving.arrives = false;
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

    /// The move at work sends the session's first message through the send gate,
    /// which keeps it ([`Self::take_first`]).
    pub(crate) fn expect_first(&self) {
        let mut moving = lock(&self.moving);
        moving.expects_first = true;
        moving.guard = None;
    }

    pub(crate) fn expects_first(&self) -> bool {
        lock(&self.moving).expects_first
    }

    /// It didn't come to that.
    pub(crate) fn forget_first(&self) {
        let mut moving = lock(&self.moving);
        moving.expects_first = false;
        moving.first = None;
    }

    /// Whether a fresh session waits here for the conversation's next message.
    pub(crate) fn waits_for_first(&self) -> bool {
        lock(&self.moving).waiting.is_some()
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
            if std::mem::take(&mut moving.expects_first) {
                moving.first = Some(command);
                return None;
            }
            let Some(waits) = moving.waiting.as_mut().filter(|waits| !waits.sending) else {
                return Some(command);
            };
            waits.sending = true;
            let to = (Arc::clone(&waits.moves), waits.conversation_id);
            moving.first = Some(command);
            to
        };
        let host = Arc::clone(self);
        tokio::spawn(async move { moves.send_first(&host, conversation_id).await });
        None
    }

    /// The text of the message kept for the waiting session.
    pub(crate) fn first_text(&self) -> Option<String> {
        match lock(&self.moving).first.as_ref()? {
            ConnectionCommand::Prompt { blocks, .. } => last_text(blocks).map(str::to_owned),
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
                model_id: self.model_id(choice),
                context_window: choice.context_window,
                by_id_only: !self.native && choice.context_window.is_none(),
            })
            .unwrap_or_default()
    }

    /// The model behind `choice`. An ACP agent says no more than the value.
    fn model_id(&self, choice: &ConfigChoice) -> Option<String> {
        choice.model_id.clone().or_else(|| {
            let kind = lock(&self.session).launch.instance.kind();
            (!self.native).then(|| model_named(kind, &choice.value))
        })
    }

    /// The model option's value.
    pub(crate) fn model_value(&self) -> Option<String> {
        let options = self.options();
        let (_, value, _) = model_option(&options)?;
        value.map(str::to_owned)
    }
}

/// The model a `value` of an ACP agent's model option stands for, on each of
/// its sources.
fn model_named(kind: AgentType, value: &str) -> String {
    crate::acp::dialect::dialect_for(kind).model_name(value).to_owned()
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

struct Offered {
    /// The credential it was signed in with.
    binding: CredentialBinding,
    choices: Vec<ConfigChoice>,
    /// The one a new session runs on by itself, once that was seen.
    default: Option<String>,
}

/// What each account's last session offered: asking an account that has no
/// session open takes starting one.
static MODELS: LazyLock<Mutex<HashMap<AgentInstanceId, Offered>>> =
    LazyLock::new(Default::default);

/// Keep the models `host`'s session offers.
pub(super) fn remember_models(host: &SessionHost) {
    let options = host.options();
    let Some((_, _, choices)) = model_option(&options).filter(|(.., all)| !all.is_empty()) else {
        return;
    };
    let mut choices = choices.to_vec();
    for choice in &mut choices {
        choice.model_id = host.model_id(choice);
    }
    let launch = host.launch();
    let binding = launch.credential_binding;
    let mut models = lock(&MODELS);
    let default = models
        .remove(&launch.instance)
        .filter(|known| known.binding == binding)
        .and_then(|known| known.default);
    models.insert(
        launch.instance,
        Offered {
            binding,
            choices,
            default,
        },
    );
}

/// `instance` offers `options` to a new session that asked for nothing.
pub(crate) fn note_new_session(
    instance: &AgentInstanceId,
    binding: &CredentialBinding,
    options: &[SessionConfigOptionInfo],
) {
    let options = crate::acp::items::config_options(options);
    let Some((_, Some(value), choices)) = model_option(&options) else {
        return;
    };
    let mut models = lock(&MODELS);
    let known = models.get_mut(instance).filter(|known| known.binding == *binding);
    if let Some(known) = known {
        known.default = Some(value.to_owned());
        return;
    }
    // An agent that says so without a session. One a native driver hosts
    // always opened one.
    if hosted::driver_of(instance.kind()).is_none() {
        let mut choices = choices.to_vec();
        for choice in &mut choices {
            choice.model_id = Some(model_named(instance.kind(), &choice.value));
        }
        models.insert(
            instance.clone(),
            Offered {
                binding: binding.clone(),
                choices,
                default: Some(value.to_owned()),
            },
        );
    }
}

/// The models `instance` offered while signed in with `binding`, if one of its
/// sessions said.
pub(crate) fn known_models(
    instance: &AgentInstanceId,
    binding: &CredentialBinding,
) -> Option<Vec<ConfigChoice>> {
    lock(&MODELS)
        .get(instance)
        .filter(|known| known.binding == *binding)
        .map(|known| known.choices.clone())
}

/// The model a new session of `instance` runs on by itself, if one said.
pub(crate) fn default_model(
    instance: &AgentInstanceId,
    binding: &CredentialBinding,
) -> Option<String> {
    lock(&MODELS)
        .get(instance)
        .filter(|known| known.binding == *binding)
        .and_then(|known| known.default.clone())
}

/// The credential of `binding` changed: what it was offered may not be any
/// more.
pub(crate) fn forget_models(binding: &CredentialBinding) {
    lock(&MODELS).retain(|_, known| known.binding != *binding);
}
