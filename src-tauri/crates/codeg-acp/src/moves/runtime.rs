//! The seam between the move engine and the live side: instance resolution,
//! the conversation's live state and the drivers. `acp::account_moves`
//! implements [`MoveRuntime`] on the connection manager; [`FakeMoveRuntime`]
//! stands in for it in tests.

use std::path::PathBuf;

use async_trait::async_trait;
use codeg_history::acp::types::PromptInputBlock;
use codeg_history::segments::SegmentStore;
use codeg_protocol::agent::{
    AgentInstanceId, DispatchOutcome, Item, ItemId, LastRoute, MoveError, ResolvedLaunch,
    SwitchStart,
};

use super::session::{self, SessionFiles};
use super::store::NativeStore;
use super::{files, history};
use crate::agents::history_group::{self, StoreKey};
use crate::driver::shell::NativeFileCheck;
use crate::driver::TurnRef;
use crate::models::agent::AgentType;

/// What the engine needs to know about one instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceView {
    /// Its `ResolvedLaunch` (the resolver's output): where its native
    /// session store is, and its history group. A deleted instance still
    /// resolves: its tombstone keeps its home.
    pub launch: ResolvedLaunch,
    /// It could launch now (readiness `ready`, enabled, signed in).
    pub ready: bool,
    /// The model provider its sessions run under, when that decides who can go
    /// on in them: Codex's effective `model_provider` id. `None`: the kind's own
    /// (`openai`), or it doesn't matter.
    pub provider: Option<String>,
    /// Where it leads now, when that can be told.
    pub route: Option<LastRoute>,
}

impl InstanceView {
    /// Its native session store ([`NativeStore::of_launch`]).
    pub fn store(&self) -> Result<NativeStore, MoveError> {
        NativeStore::of_launch(&self.launch)
    }

    /// Its history group's key (`history_group::store_location`): equal for
    /// two instances that read and write one native session store.
    pub fn group_key(&self) -> StoreKey {
        StoreKey::of(
            &self.launch.instance,
            &history_group::store_location(&self.launch),
        )
    }
}

/// The conversation's live state, from its connection when it has one; the
/// default when it has none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveState {
    /// A live connection hosts the conversation.
    pub connected: bool,
    /// The turn running now.
    pub running_turn: Option<TurnRef>,
    /// The most recent turn, running or ended.
    pub latest_turn: Option<TurnRef>,
    /// Turn-scoped requests still open (approvals, questions).
    pub turn_requests: u32,
    /// Background work still running (task names, for the card and the
    /// notice).
    pub background_tasks: Vec<String>,
    /// What else ends when its connection does (delegated subagents still
    /// running, remote control), by name: nothing between two sources of one
    /// agent, which keep the connection.
    pub ends_with_connection: Vec<String>,
    /// ConnectionShell's external-writer check of the native session file
    /// (§16.8): `None` while the connection names no file.
    pub native_file: Option<NativeFileCheck>,
    /// The last item of the transcript: the move's anchor.
    pub last_item: Option<ItemId>,
}

/// What releasing A did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Released {
    /// Requests that outlive the turn, withdrawn with the cause `moved`.
    pub withdrawn_requests: u32,
}

/// How to open the conversation under B. The runtime turns it into the
/// driver's `ResumeSession` / `OpenSession` (cwd, MCP servers, options and
/// trust are its).
#[derive(Debug, Clone, PartialEq)]
pub enum ResumePlan {
    /// Resume the native session (`ResumeInGroup`).
    Existing {
        session_id: String,
        /// `ResumeSession.store`: the native file to open (Codex rollout `path`,
        /// Pi `--session`). Pi's driver checks `get_state.sessionFile` against
        /// it.
        store: Option<PathBuf>,
    },
    /// Resume the native session, whose files were copied to the target's folder
    /// (`ResumeCopied`). It is opened there whoever has the conversation open: a
    /// copy that doesn't open gives way to a new session, which nobody could see to
    /// later on.
    Copied {
        session_id: String,
        /// As in [`Self::Existing`].
        store: Option<PathBuf>,
        /// The sessions it goes on from, the oldest first: opened before it
        /// ([`crate::driver::AgentDriver::learn_sessions`]).
        ancestors: Vec<String>,
        /// As in [`Self::NewSession`].
        owner: Option<String>,
    },
    /// Resume a native session the conversation left as a new segment
    /// (`ResumeWithHandoff`): what the session holds already belongs to earlier
    /// segments, and the first message brings the handoff.
    Returned {
        session_id: String,
        /// As in [`Self::Existing`].
        store: Option<PathBuf>,
        /// As in [`Self::NewSession`].
        segment: String,
        /// As in [`Self::NewSession`].
        owner: Option<String>,
    },
    /// A new native session, keyed under `segment` (`OpenSession.segment`:
    /// `s<move seq>`). It starts with nothing: the first message brings the
    /// handoff.
    NewSession {
        segment: String,
        /// The owner label of the connection opened for it when nobody has the
        /// conversation open. `None`: no window's, and nobody's work.
        owner: Option<String>,
    },
}

/// The model a session is opened with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum OnModel {
    /// The one it was on.
    #[default]
    AsItWas,
    /// This value of the source's; `None`: the one it starts new sessions
    /// with. The session says itself what it makes of it.
    Choice(Option<String>),
    /// This one or not at all.
    Only(String),
}

impl OnModel {
    pub fn value(&self) -> Option<&str> {
        match self {
            Self::AsItWas => None,
            Self::Choice(value) => value.as_deref(),
            Self::Only(value) => Some(value.as_str()),
        }
    }
}

/// The held turn a new session goes on with, and what it is sent first.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GoOnTurn<'a> {
    pub turn: &'a TurnRef,
    pub message: &'a [PromptInputBlock],
}

/// What resuming under B did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resumed {
    /// The native session id under B (a fresh session's new id).
    pub session_id: String,
}

/// Why nothing was opened under B.
#[derive(Debug, Clone, PartialEq)]
pub struct NotOpened {
    pub error: MoveError,
    /// It is the session there was that doesn't open: a new one may.
    pub session: bool,
}

impl From<MoveError> for NotOpened {
    fn from(error: MoveError) -> Self {
        let session = false;
        Self { error, session }
    }
}

/// The live side of a move. Every method concerns one conversation, which
/// the engine holds the move lock of while it calls.
#[async_trait]
pub trait MoveRuntime: Send + Sync {
    /// Resolve `instance` (its `ResolvedLaunch` and readiness).
    async fn instance_view(&self, instance: &AgentInstanceId) -> Result<InstanceView, MoveError>;

    /// The conversation's live state; the default when no connection hosts
    /// it.
    async fn conversation_state(&self, conversation_id: i32) -> LiveState;

    /// Stop the conversation's background work; the names of what was
    /// stopped.
    async fn stop_background(&self, conversation_id: i32) -> Vec<String>;

    /// Release A and return once its writer has stopped (the drivers' `close`
    /// contract: Claude and Pi exit, Codex `thread/closed` / `notLoaded`).
    /// Queued prompts are parked (ConnectionShell); requests that outlive the
    /// turn are withdrawn with the cause `moved`. A held turn that `goes_on`
    /// stays open. Nothing to do with no live connection.
    ///
    /// A move to another agent ends the connection itself: only its own process
    /// has to be gone, not one other conversations share, and it leaves no
    /// `Disconnected` behind.
    async fn release(&self, conversation_id: i32, goes_on: bool) -> Result<Released, MoveError>;

    /// The last item of the conversation's current session as its agent saved
    /// it, read after [`Self::release`]: where the segment ends. `None`: it
    /// can't be told, or the session has nothing.
    async fn saved_end(&self, _conversation_id: i32) -> Option<ItemId> {
        None
    }

    /// Whether the conversation can go on in the session `session_id` of `kind` in
    /// `store`, which it left after the item `end`, from there
    /// ([`files::is_as_left`]). Reads the session.
    async fn is_as_left(
        &self,
        kind: AgentType,
        store: SegmentStore,
        session_id: String,
        end: String,
    ) -> bool {
        let look = move || files::is_as_left(kind, &store, &session_id, &end);
        tokio::task::spawn_blocking(look).await.unwrap_or(false)
    }

    /// The files of the session `session_id` of `kind` in `store`; `None`: it isn't
    /// there. Reads names and headers.
    async fn session_files(
        &self,
        kind: AgentType,
        store: NativeStore,
        session_id: String,
    ) -> Option<SessionFiles> {
        let find = move || session::find(kind, &store, &session_id);
        tokio::task::spawn_blocking(find).await.ok().flatten()
    }

    /// Whether nothing can be read of the conversation that a new session could be
    /// told.
    async fn nothing_to_tell(&self, conversation_id: i32) -> bool {
        let items = self.transcript_items(conversation_id).await;
        let look = move || history::carried(&items, None).is_empty();
        tokio::task::spawn_blocking(look).await.unwrap_or(true)
    }

    /// Open the conversation under `target`, on `model`. On an error nothing of
    /// the target's is left running, and a new session is tried when that says so
    /// ([`NotOpened::session`]): not once somebody closed the conversation, nor
    /// for a model it doesn't start on.
    ///
    /// When `target` is another agent than the conversation's connection was
    /// for, that connection is released already and this opens another one, for
    /// the same owner; the session starts with `start`, and its mode is in
    /// effect when this returns. After a rollback [`Self::restore_queue`] opens
    /// the conversation again where its row says.
    async fn resume_under(
        &self,
        conversation_id: i32,
        target: &AgentInstanceId,
        plan: ResumePlan,
        model: &OnModel,
        start: &SwitchStart,
    ) -> Result<Resumed, NotOpened>;

    /// Send the first message of a new segment: `handoff` (the earlier
    /// conversation; empty when nothing of it goes, and for a slash command,
    /// which has to start the message) ahead of `first_message`, as one user
    /// message. `turn` names the held turn whose next attempt it is, with the
    /// whole message; else it is the one the send gate kept, or the one the move
    /// was asked for with
    /// ([`MoveOpts::first_message`](super::MoveOpts::first_message)). The
    /// outcome is the delivery evidence; the engine never sends twice.
    ///
    /// To another agent `Rejected` takes the move back, so it is only for a
    /// message that certainly didn't arrive, as with no connection open: one that
    /// was written and not answered is `Unknown`, whatever ended the connection,
    /// or `Admitted`, which proves as little. The engine writes the message's
    /// `sent_prompt` down as sent right before this and settles it by the outcome.
    /// A runtime that sees the evidence before the outcome is out may confirm it
    /// there and then (`sent_prompt_service::note_confirmed`): that only shortens
    /// the time in which a crash leaves the user to say.
    async fn send_handoff(
        &self,
        conversation_id: i32,
        handoff: &str,
        first_message: &str,
        turn: Option<GoOnTurn<'_>>,
    ) -> DispatchOutcome;

    /// Hand the parked prompts on: to B after a commit, back to A after a
    /// rollback, which is open there again after a move to another agent. A new
    /// session may still wait for its first message, and has the conversation
    /// open. Not called while nobody knows whether another agent has its first
    /// message, nor after a rollback that failed.
    async fn restore_queue(&self, conversation_id: i32);

    /// The conversation's items, oldest first: the live transcript's, else the
    /// saved history's (`history_transcript::conversation_items`), whatever
    /// became of the account it was on.
    async fn transcript_items(&self, conversation_id: i32) -> Vec<Item>;

    /// The context window of the model the conversation goes on with under
    /// `target` (`model`), in tokens; `None` when it isn't known.
    async fn context_window(
        &self,
        _conversation_id: i32,
        _target: &AgentInstanceId,
        _model: &OnModel,
    ) -> Option<u64> {
        None
    }

    /// Whether a session under `target` can look up what a conversation held
    /// (codeg-mcp's `get_session_info`).
    async fn looks_up(&self, target: &AgentInstanceId) -> bool;
}

// ---------------------------------------------------------------------------
// The fake
// ---------------------------------------------------------------------------

/// One call the engine made on a [`FakeMoveRuntime`].
#[cfg(any(test, feature = "test-utils"))]
#[derive(Debug, Clone, PartialEq)]
pub enum FakeMoveCall {
    StopBackground(i32),
    Release(i32),
    ResumeUnder {
        conversation_id: i32,
        target: AgentInstanceId,
        plan: ResumePlan,
        start: SwitchStart,
    },
    SendHandoff {
        conversation_id: i32,
        handoff: String,
        first_message: String,
    },
    RestoreQueue(i32),
}

/// What a [`FakeMoveRuntime`] answers, and what it was asked.
#[cfg(any(test, feature = "test-utils"))]
#[derive(Debug, Clone)]
pub struct FakeState {
    pub views: std::collections::HashMap<AgentInstanceId, InstanceView>,
    pub live: LiveState,
    pub release_error: Option<MoveError>,
    /// What stops any session from being opened. `Failed` says that it is the
    /// session's fault.
    pub resume_error: Option<MoveError>,
    /// What stops a session there is from being opened again, not a new one.
    pub reopen_error: Option<MoveError>,
    /// The session the agent opens in the place of one it was given.
    pub opens_instead: Option<String>,
    /// The id a new session gets.
    pub new_session_id: String,
    pub dispatch: DispatchOutcome,
    pub items: Vec<Item>,
    pub saved_end: Option<ItemId>,
    /// Whether a session it goes back to is as it was left; `None`: its files say.
    pub as_left: Option<bool>,
    pub context_window: Option<u64>,
    pub looks_up: bool,
    pub calls: Vec<FakeMoveCall>,
}

#[cfg(any(test, feature = "test-utils"))]
impl Default for FakeState {
    fn default() -> Self {
        Self {
            views: Default::default(),
            live: LiveState::default(),
            release_error: None,
            resume_error: None,
            reopen_error: None,
            opens_instead: None,
            new_session_id: "fresh-session".to_owned(),
            dispatch: DispatchOutcome::Accepted,
            items: Vec::new(),
            saved_end: None,
            as_left: Some(true),
            context_window: None,
            looks_up: false,
            calls: Vec::new(),
        }
    }
}

/// A scripted [`MoveRuntime`]: instance views and answers set up front,
/// every call recorded.
#[cfg(any(test, feature = "test-utils"))]
#[derive(Debug, Default)]
pub struct FakeMoveRuntime {
    state: std::sync::Mutex<FakeState>,
}

#[cfg(any(test, feature = "test-utils"))]
impl FakeMoveRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    /// Change what it answers.
    pub fn set(&self, change: impl FnOnce(&mut FakeState)) {
        change(&mut self.lock());
    }

    pub fn with_view(self, instance: AgentInstanceId, view: InstanceView) -> Self {
        self.set(|state| {
            state.views.insert(instance, view);
        });
        self
    }

    /// Every call so far, in order.
    pub fn calls(&self) -> Vec<FakeMoveCall> {
        self.lock().calls.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn record(&self, call: FakeMoveCall) {
        self.lock().calls.push(call);
    }
}

#[cfg(any(test, feature = "test-utils"))]
#[async_trait]
impl MoveRuntime for FakeMoveRuntime {
    async fn instance_view(&self, instance: &AgentInstanceId) -> Result<InstanceView, MoveError> {
        self.lock()
            .views
            .get(instance)
            .cloned()
            .ok_or_else(|| MoveError::Failed {
                message: format!("no instance {instance}"),
            })
    }

    async fn conversation_state(&self, _conversation_id: i32) -> LiveState {
        self.lock().live.clone()
    }

    async fn stop_background(&self, conversation_id: i32) -> Vec<String> {
        self.record(FakeMoveCall::StopBackground(conversation_id));
        std::mem::take(&mut self.lock().live.background_tasks)
    }

    async fn release(&self, conversation_id: i32, _goes_on: bool) -> Result<Released, MoveError> {
        self.record(FakeMoveCall::Release(conversation_id));
        match self.lock().release_error.clone() {
            Some(error) => Err(error),
            None => Ok(Released::default()),
        }
    }

    async fn saved_end(&self, _conversation_id: i32) -> Option<ItemId> {
        self.lock().saved_end.clone()
    }

    async fn is_as_left(
        &self,
        kind: AgentType,
        store: SegmentStore,
        session_id: String,
        end: String,
    ) -> bool {
        let said = self.lock().as_left;
        said.unwrap_or_else(|| files::is_as_left(kind, &store, &session_id, &end))
    }

    async fn resume_under(
        &self,
        conversation_id: i32,
        target: &AgentInstanceId,
        plan: ResumePlan,
        _model: &OnModel,
        start: &SwitchStart,
    ) -> Result<Resumed, NotOpened> {
        self.record(FakeMoveCall::ResumeUnder {
            conversation_id,
            target: target.clone(),
            plan: plan.clone(),
            start: start.clone(),
        });
        let state = self.lock();
        let opens_again = !matches!(plan, ResumePlan::NewSession { .. });
        let error = state
            .resume_error
            .clone()
            .or_else(|| state.reopen_error.clone().filter(|_| opens_again));
        if let Some(error) = error {
            let session = matches!(error, MoveError::Failed { .. });
            return Err(NotOpened { error, session });
        }
        Ok(Resumed {
            session_id: match plan {
                ResumePlan::Existing { session_id, .. }
                | ResumePlan::Copied { session_id, .. }
                | ResumePlan::Returned { session_id, .. } => {
                    state.opens_instead.clone().unwrap_or(session_id)
                }
                ResumePlan::NewSession { .. } => state.new_session_id.clone(),
            },
        })
    }

    async fn send_handoff(
        &self,
        conversation_id: i32,
        handoff: &str,
        first_message: &str,
        _turn: Option<GoOnTurn<'_>>,
    ) -> DispatchOutcome {
        self.record(FakeMoveCall::SendHandoff {
            conversation_id,
            handoff: handoff.to_owned(),
            first_message: first_message.to_owned(),
        });
        self.lock().dispatch.clone()
    }

    async fn restore_queue(&self, conversation_id: i32) {
        self.record(FakeMoveCall::RestoreQueue(conversation_id));
    }

    async fn transcript_items(&self, _conversation_id: i32) -> Vec<Item> {
        self.lock().items.clone()
    }

    async fn context_window(
        &self,
        _conversation_id: i32,
        _target: &AgentInstanceId,
        _model: &OnModel,
    ) -> Option<u64> {
        self.lock().context_window
    }

    async fn looks_up(&self, _target: &AgentInstanceId) -> bool {
        self.lock().looks_up
    }
}
