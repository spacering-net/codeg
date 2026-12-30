//! Connections of the kinds a native driver hosts (task W1): Claude Code,
//! Codex and Pi run on `ConnectionShell::host`, never on `run_connection`.
//!
//! [`spawn_hosted_connection`] is [`super::spawn_agent_connection`] for them:
//! the same map entry, state seeds, fingerprint, codeg-mcp injection, driver
//! thread and teardown, around the host loop. What a hosted connection was
//! started with is kept in [`Hosted`] for as long as its thread runs
//! ([`of`]); the manager asks it what an ACP connection's `SessionState` would
//! say, since a hosted one's turns, requests, options and capabilities live
//! in its shell. The free functions that take a `SessionState`
//! ([`turn_in_flight`], [`turns_completed`]) answer for both. What the
//! connection has in common with an ACP one, a move to another account among
//! it, is its [`SessionHost`]'s.
//!
//! A custom agent whose recipe launches one of these CLIs has a kind of its
//! own and stays on ACP. A one-shot generation (`acp::one_shot`) is hosted
//! like a conversation; its driver is told ([`HostLaunch::one_shot`]), and it
//! is offered no MCP server and asked no trust question.

use std::borrow::Cow;
use std::ops::Deref;
use std::sync::atomic::AtomicU64;
use std::sync::{Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, Utc};
use codeg_extension::hooks::Origin;
use codeg_history::item_ids::opencode::{history_id, HistoryRef};
use codeg_history::item_ids::zcode::{item_id, ItemRef};
use codeg_history::segments::{segments_of, SegmentAt, SegmentReader, SegmentStore, Stretch};
use codeg_protocol::agent::{
    AgentEvent, ApprovalOption, ApprovalSubject, BackgroundTaskKind, ConfigOption, Failure,
    FailureClass, InitialOption, IntentAction, IntentScope, Item, ItemBody, ItemId, ItemStatus,
    McpDelivery, OptionCategory, OptionIntent, OptionKind, OptionValue, Request, RequestAnswer,
    RequestId, RequestPayload, ResolvedLaunch, RespondOutcome, SessionCapabilities, SlashCommand,
    UserMessageSource,
};
use tokio::sync::Semaphore;

pub(crate) use super::session_host::{
    holds_session, moves_write, rewound_sessions, turn_in_flight,
};
use super::session_host::{self, remember_models, Registration, Session, SessionHost};
use super::*;
use crate::acp::ext_launch::{with_extension_env, LaunchExtensions};
use crate::acp::manager::ConnectionBusy;
use crate::acp::one_shot;
use crate::acp::question::{
    build_outcome, redacted_outcome, QuestionAnswer, QuestionOutcome, QuestionSpec,
    RegisteredQuestion,
};
use crate::acp::selection::SelectionPersister;
use crate::acp::session_state::{RequestResolution, Transcript};
use crate::acp::turn_end_hold::{TurnEndProbe, MAX_DESCRIPTION_CHARS, MAX_RUNNING_LISTED};
use crate::acp::types::{AgentOptionsSnapshot, AnswerOrigin, AnswerOutcome, AnswerResolution};
use crate::agents::history_group::{store_location, StoreLocation};
use crate::app_error::AppCommandError;
use crate::driver::broker::CardOutcome;
use crate::driver::shell::{
    call_json, contract_origin, question_answer, question_origin, question_specs, request_answer,
    selection_of, HistorySource, HostError, HostLaunch, OpenSessionError, Reconnect,
    ReconnectError, SessionTarget, TrustPolicy, ORIGINAL_SEGMENT,
};
use crate::driver::{DriverError, DriverFactory};
use crate::drivers::opencode::store::newest_messages;
use crate::drivers::runtime::{self, RunningCli};
use crate::drivers::zcode::store as zcode;
use crate::models::pet::PetPermissionSummary;
use crate::models::ConversationSelection;

// ---------------------------------------------------------------------------
// The live hosted connections
// ---------------------------------------------------------------------------

/// One connection a native driver hosts, from before its map entry exists
/// until its thread ends.
pub(crate) struct Hosted {
    pub(super) host: Arc<SessionHost>,
    declared: SessionCapabilities,
    /// The saved native session the connection was started on.
    started_on: Option<String>,
    /// What is saved of the conversation, as its transcript started with it.
    history: Option<Arc<dyn HistorySource>>,
    /// The native session whose file the shell watches, once one is known.
    watched: Mutex<Option<String>>,
    /// What a write from outside Codeg still asks for, once its file is noted.
    owed: Mutex<Option<Owed>>,
    /// Held by codeg-mcp's question while it waits ([`Self::ask`]).
    asking: Arc<Semaphore>,
}

impl Deref for Hosted {
    type Target = SessionHost;

    fn deref(&self) -> &SessionHost {
        &self.host
    }
}

/// What [`Hosted::reload_if_changed`] has left to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owed {
    /// Look for messages the connection doesn't know.
    Look,
    /// The agent has them; the transcript doesn't show them yet.
    Show,
}

/// Whether another process can write to a session of `kind` meanwhile, in a file
/// of the session's own. Codex keeps a writer lock on its.
fn is_file_watched(kind: AgentType) -> bool {
    matches!(kind, AgentType::ClaudeCode | AgentType::Pi)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The hosted connection `connection_id`; `None` for an ACP one, and once its
/// thread has ended.
pub(crate) fn of(connection_id: &str) -> Option<Arc<Hosted>> {
    session_host::native(connection_id)
}

/// Whether `connection_id` was started on the saved session `session_id`,
/// which `SessionState::external_id` names only once it is open.
pub(crate) fn started_on(connection_id: &str, session_id: &str) -> bool {
    of(connection_id).is_some_and(|hosted| hosted.started_on.as_deref() == Some(session_id))
}

/// The status the session lists show: a hosted connection reads `Prompting`
/// from the moment its prompt is admitted, before the state hears of the turn.
pub(crate) fn shown_status(state: &SessionState) -> ConnectionStatus {
    let running = state.status == ConnectionStatus::Connected
        && of(&state.connection_id).is_some_and(|hosted| hosted.turn_in_flight(state));
    if running {
        ConnectionStatus::Prompting
    } else {
        state.status.clone()
    }
}

/// How many turns the connection of `state` has completed (a turn's
/// identity while it runs).
pub(crate) fn turns_completed(state: &SessionState) -> u64 {
    match of(&state.connection_id) {
        Some(hosted) => hosted.shell.turn_status().completed,
        None => state.turns_completed,
    }
}

impl Hosted {
    /// Whether it is on the native session `session_id`, or about to be.
    pub(crate) async fn is_on(&self, session_id: &str) -> bool {
        let open = self.state.read().await.external_id.clone();
        // Still opening it: a trust card may hold that back.
        let on = open.or_else(|| self.started_on.clone());
        on.as_deref() == Some(session_id) || self.holds_session(session_id)
    }

    /// The session's effective capabilities; what its driver declares until
    /// it is open.
    pub(crate) fn capabilities(&self) -> SessionCapabilities {
        self.shell
            .read_transcript(|transcript| transcript.session().capabilities)
            .unwrap_or(self.declared)
    }

    /// A card waits for an answer.
    pub(crate) fn waits_on_answer(&self) -> bool {
        self.shell
            .read_transcript(|transcript| !transcript.open_requests().is_empty())
    }

    /// The oldest card that waits, in the shapes the session lists read.
    pub(crate) fn waiting(&self, state: &SessionState) -> Option<Waiting> {
        self.shell.read_transcript(|transcript| {
            let requests = transcript.open_requests();
            let request = requests.first()?;
            let item = request
                .item_id
                .as_ref()
                .and_then(|item_id| transcript.item(item_id));
            Some(Waiting::of(
                request,
                item,
                state.last_activity_at,
                requests.len() - 1,
            ))
        })
    }

    /// The user handed the session to claude.ai/code or a phone (not a remote
    /// control that started with the session on its own).
    pub(crate) fn remote_controlled(&self) -> bool {
        self.shell.read_transcript(|transcript| {
            transcript
                .session()
                .remote_control
                .as_ref()
                .is_some_and(|remote| !remote.at_startup)
        })
    }

    /// The mode and options the session runs with, those nobody chose apart.
    pub(crate) fn selection(&self) -> ConversationSelection {
        selection_of(self.options())
    }

    /// `turn_end_hold`'s reading of the connection. The agent's own turns are
    /// turns here, so what a background reply is on ACP is the last turn's.
    pub(crate) fn turn_end_probe(
        &self,
        state: &SessionState,
        now: DateTime<Utc>,
        child_live: impl Fn(&str) -> bool,
    ) -> TurnEndProbe {
        let blocker = if self.waits_on_answer() {
            Some(ConnectionBusy::PendingPermission)
        } else if self.capabilities().resumes_after_background_work
            && self.has_background_work(now)
        {
            Some(ConnectionBusy::BackgroundWork)
        } else if state
            .delegated_children
            .iter()
            .any(|child| child_live(child))
        {
            Some(ConnectionBusy::DelegatedChild)
        } else if self.turn_in_flight(state) {
            Some(ConnectionBusy::Turn)
        } else {
            None
        };
        let turns = self.shell.turn_status();
        let waits_on_limit = turns.waiting_on_limit();
        let ended_at = turns.last_terminal.map(|last| last.at);
        let (events, running, output_at) = self.shell.read_transcript(|transcript| {
            let tasks = running_tasks(transcript);
            let output_at = tasks.iter().filter_map(|(_, output)| *output).max();
            let names = tasks.into_iter().map(|(name, _)| name).collect();
            (transcript.seq(), names, output_at)
        });
        TurnEndProbe {
            blocker,
            activity: (ended_at, None, output_at),
            events,
            last_background_reply: None,
            last_turn: ended_at.map(|at| (at, self.last_reply().map(|(_, text)| text))),
            waits_on_limit,
            running,
        }
    }

    /// The last turn's answer, with when the turn ended.
    pub(crate) fn last_reply(&self) -> Option<(DateTime<Utc>, String)> {
        let at = self.shell.turn_status().last_terminal?.at;
        let text = self
            .shell
            .read_transcript(|transcript| transcript.latest_assistant_text(usize::MAX))?;
        Some((at, text))
    }

    /// What the last turn failed with, if it did.
    pub(crate) fn last_error(&self) -> Option<String> {
        let failure = self.shell.turn_status().last_terminal?.outcome.failure?;
        Some(failure.message)
    }

    /// Ask the user `questions` for codeg-mcp's `ask_user_question`: a card
    /// of the transcript, which is where the clients read what waits for them.
    /// It goes with its turn, its session, or its receiver; the receiver then
    /// gets no answer. `None` while the connection has no session, and while
    /// another such question waits: whoever answers in the user's place looks
    /// at one at a time.
    pub(crate) fn ask(&self, questions: Vec<QuestionSpec>) -> Option<RegisteredQuestion> {
        let asking = Arc::clone(&self.asking).try_acquire_owned().ok()?;
        let payload = RequestPayload::Question {
            questions: questions.clone(),
        };
        let native = RequestId::new(uuid::Uuid::new_v4().to_string());
        let card = match self.shell.ask(&native, payload.clone()) {
            Ok(card) => card,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::acp::connection::hosted",
                    connection_id = %self.shell.connection_id(), %error,
                    "a question could not be shown");
                return None;
            }
        };
        let question_id = card.request_id().to_string();
        let (mut asker, answer_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            tokio::select! {
                outcome = card.outcome() => {
                    // Before the agent hears of it, and may ask the next.
                    drop(asking);
                    if let CardOutcome::Answered(given) = outcome {
                        let answer = question_answer(&payload, &given.answer);
                        let _ = asker.send(build_outcome(&questions, &answer));
                    }
                }
                // Nobody waits for the answer any more: the card goes too.
                () = asker.closed() => {}
            }
        });
        Some(RegisteredQuestion {
            question_id,
            answer_rx,
        })
    }

    /// Answer the question `question_id`, the agent's own or codeg-mcp's
    /// ([`Self::ask`]), with what its card says. The first answer wins, as in
    /// the manager's registry.
    pub(crate) async fn answer_question(
        &self,
        question_id: &str,
        answer: &QuestionAnswer,
        origin: AnswerOrigin,
    ) -> AnswerOutcome {
        let request_id = RequestId::new(question_id);
        let payload = self.shell.read_transcript(|transcript| {
            transcript
                .open_requests()
                .iter()
                .find(|request| request.request_id == request_id)
                .map(|request| request.payload.clone())
        });
        let asked = payload.and_then(|payload| Some((question_specs(&payload)?, payload)));
        let Some((questions, payload)) = asked else {
            return self.answered_question(&request_id);
        };
        let given = request_answer(&payload, answer);
        let responded = self
            .shell
            .respond(&request_id, given, contract_origin(&origin))
            .await;
        match responded {
            Ok(RespondOutcome::Applied) => AnswerOutcome::Answered(AnswerResolution {
                answer: serde_json::to_value(redacted_outcome(&questions, answer)).ok(),
                origin: Some(origin),
                at: Utc::now(),
            }),
            Ok(RespondOutcome::AlreadyResolved) => self.answered_question(&request_id),
            Ok(RespondOutcome::Gone) => AnswerOutcome::Withdrawn,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::acp::connection::hosted",
                    connection_id = %self.shell.connection_id(), %error,
                    "an answer to question {question_id} did not apply");
                AnswerOutcome::Withdrawn
            }
        }
    }

    /// How the question `request_id` was settled before. The questions are
    /// gone with the card, and one may have asked for a secret: only that it
    /// was answered, and whether it was declined, is told.
    fn answered_question(&self, request_id: &RequestId) -> AnswerOutcome {
        let settled = self
            .shell
            .read_transcript(|transcript| transcript.resolution(request_id).cloned());
        let Some(RequestResolution::Resolved { answer, origin }) = settled else {
            return AnswerOutcome::Withdrawn;
        };
        let outcome = QuestionOutcome {
            answers: Vec::new(),
            declined: matches!(answer, RequestAnswer::Decline { .. }),
        };
        AnswerOutcome::AlreadyAnswered(AnswerResolution {
            answer: serde_json::to_value(outcome).ok(),
            origin: question_origin(origin.as_ref()),
            at: Utc::now(),
        })
    }

    /// The option snapshot an agent probe answers with, once the session is
    /// open.
    pub(crate) fn options_snapshot(&self) -> Option<AgentOptionsSnapshot> {
        remember_models(self);
        let (options, commands, capabilities) = self.shell.read_transcript(|transcript| {
            let session = transcript.session();
            (
                session.options.clone(),
                session.commands.clone(),
                session.capabilities,
            )
        });
        Some(probe_snapshot(
            options.unwrap_or_default(),
            commands.unwrap_or_default(),
            &capabilities?,
        ))
    }

    /// Run the session again under a new generation, as it stands. Another
    /// account's is opened by [`Self::open_under`].
    pub(crate) async fn restart(&self) -> Result<(), ReconnectError> {
        self.shell.reconnect(Reconnect::default()).await.map(|_| ())
    }

    /// Whether a turn runs, or a prompt was admitted that is about to start
    /// one; or the session is released, which its swap opens again; or a move
    /// isn't settled.
    pub(crate) async fn is_busy(&self) -> bool {
        !self.shell.has_session()
            || self.is_moving()
            || self.turn_in_flight(&*self.state.read().await)
    }

    /// Wait until no turn runs, then [`Self::restart`]: a credential change
    /// reaches a session between its turns. Under the prompt lock, so that no
    /// prompt is admitted between the look and the restart: one sent
    /// meanwhile goes to the new session.
    pub(crate) async fn restart_when_idle(&self) {
        const POLL: std::time::Duration = std::time::Duration::from_millis(500);
        loop {
            {
                let _no_prompt = self.prompt_lock.lock().await;
                if self.shell.close_cause().is_some() {
                    return;
                }
                let idle = !self.is_busy().await
                    && self.is_open()
                    && !self.has_background_work(Utc::now());
                if idle {
                    if let Err(error) = self.restart().await {
                        tracing::warn!(target: "codeg_lib::acp::connection::hosted",
                            connection_id = %self.shell.connection_id(), %error,
                            "the session could not be restarted on its new credential");
                    }
                    return;
                }
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// The connection runs on another session now ([`SessionHost`]).
    pub(super) async fn session_replaced(self: &Arc<Self>) {
        let launch = self.launch();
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

    // ── Writes from outside Codeg (§16.8) ───────────────────────────────

    /// The native session file, for the kinds whose file is watched
    /// ([`is_file_watched`]).
    fn native_file(&self, session_id: &str) -> Option<PathBuf> {
        let launch = self.launch();
        let StoreLocation::Dir(dir) = store_location(&launch) else {
            return None;
        };
        match launch.instance.kind() {
            AgentType::ClaudeCode => {
                crate::parsers::claude::find_session_file_in(&dir, session_id)
            }
            AgentType::Pi => crate::parsers::pi::pi_session_file(&dir, session_id),
            _ => None,
        }
    }

    /// The database the native session is in, for the kinds that keep all their
    /// sessions in one.
    fn native_database(&self) -> Option<PathBuf> {
        let launch = self.launch();
        let kind = launch.instance.kind();
        if kind == AgentType::ZCode {
            return Some(zcode::database(&launch));
        }
        if kind != AgentType::OpenCode {
            return None;
        }
        let store =
            SegmentStore::from_home(kind, &launch.home, &launch.env_set, &launch.env_remove)?;
        crate::parsers::opencode::resolve_opencode_db_path_for_env(&store.to_agent_env())
    }

    pub(super) fn session_id(&self) -> Option<String> {
        self.shell
            .read_transcript(|transcript| transcript.session().session_id.clone())
    }

    /// Watch the open session's file from now on, if it has one yet.
    async fn watch_native_file(self: &Arc<Self>) -> bool {
        let Some(session_id) = self.session_id() else {
            return false;
        };
        let hosted = Arc::clone(self);
        let id = session_id.clone();
        let file = tokio::task::spawn_blocking(move || hosted.native_file(&id))
            .await
            .ok()
            .flatten();
        let Some(file) = file else { return false };
        self.shell.note_native_file(file);
        *lock(&self.watched) = Some(session_id);
        true
    }

    /// Before the conversation goes on (it is opened again, sent to, edited,
    /// forked): when another process wrote messages into the native session
    /// since this connection last saw its file, start the agent on it again.
    /// The CLI running now read the file when it started and would go on from
    /// the conversation as it was.
    ///
    /// A changed file alone says little, as the CLI writes its last records
    /// after the turn's end: only a user message the connection doesn't know
    /// restarts it. Nothing happens while a turn runs.
    ///
    /// The caller holds the connection's prompt lock: no prompt is admitted
    /// between the look and the restart.
    pub(crate) async fn reload_if_changed(self: &Arc<Self>) {
        if let Some(database) = self.native_database() {
            self.reload_if_behind(database).await;
            return;
        }
        if !is_file_watched(self.launch().instance.kind()) {
            // Nothing can be new; a history the transcript had to start
            // without is owed.
            if self.shell.lacks_history() && !self.is_busy().await {
                self.show_history().await;
            }
            return;
        }
        let watching = match (self.session_id(), lock(&self.watched).as_ref()) {
            (None, _) => return,
            (Some(now), Some(watched)) => now == *watched,
            (Some(_), None) => false,
        };
        let unchanged =
            watching && self.shell.check_native_file() == Some(NativeFileCheck::Unchanged);
        // A history the transcript had to start without is owed as well.
        let owed = (*lock(&self.owed)).or(self.shell.lacks_history().then_some(Owed::Show));
        if (unchanged && owed.is_none()) || self.is_busy().await {
            return;
        }
        if !(unchanged && owed == Some(Owed::Show)) && !self.reopen_if_foreign(owed).await {
            return;
        }
        if self.show_history().await {
            *lock(&self.owed) = None;
        }
    }

    /// Show the history as the agent has it now; whether that went well.
    async fn show_history(&self) -> bool {
        match self.shell.reload_history().await {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::acp::connection::hosted",
                    connection_id = %self.shell.connection_id(), %error,
                    "what was written outside Codeg isn't shown yet");
                false
            }
        }
    }

    /// [`Self::reload_if_changed`] for a session in `database`. OpenCode reads it
    /// there for every turn, so it has what another process wrote: only the
    /// transcript is behind. ZCode has it in memory, and opens it again, after
    /// a rewind, too.
    async fn reload_if_behind(self: &Arc<Self>, database: PathBuf) {
        let Some(session_id) = self.session_id() else {
            return;
        };
        if self.is_busy().await {
            return;
        }
        let hosted = Arc::clone(self);
        let look = move || {
            let is_rewound = hosted.has_rewound_message(&database, &session_id);
            let lacks = hosted.lacks_newest_message(&database, &session_id);
            (is_rewound, lacks)
        };
        let look = tokio::task::spawn_blocking(look).await;
        let (is_rewound, lacks) = look.unwrap_or_default();
        // One message tells, as long as nothing is new. The history has the
        // last word: it leaves out what it can't show.
        let behind = is_rewound || (lacks && self.has_foreign_message().await == Some(true));
        // The agent may have started a turn of its own meanwhile.
        if !(behind || self.shell.lacks_history()) || self.is_busy().await {
            return;
        }
        // A look before this one may have opened it, and not shown it.
        let is_owed = *lock(&self.owed) == Some(Owed::Show);
        if self.launch().instance.kind() == AgentType::ZCode && behind && !is_owed {
            if !self.open_again().await {
                return;
            }
            *lock(&self.owed) = Some(Owed::Show);
        }
        if self.show_history().await {
            *lock(&self.owed) = None;
        }
    }

    /// Whether the transcript doesn't have the newest message a person sent to
    /// the session `session_id` in `database`, or, with OpenCode, the newest one
    /// of the agent's.
    fn lacks_newest_message(&self, database: &Path, session_id: &str) -> bool {
        let segment = lock(&self.session).segment.clone();
        if self.launch().instance.kind() == AgentType::ZCode {
            let newest = self.read_there(zcode::newest_user_message(database, session_id));
            return newest.is_some_and(|message_id| {
                let message_id = message_id.as_str();
                !self.is_shown(&item_id(&segment, session_id, ItemRef::User { message_id }))
            });
        }
        let [sent, written] = self.read_there(newest_messages(database, session_id));
        let sent = sent.as_deref();
        let sent = sent.map(|message_id| HistoryRef::Message { message_id });
        let written = written.as_deref();
        let written = written.map(|message_id| HistoryRef::AssistantText { message_id });
        let mut newest = sent.into_iter().chain(written);
        newest.any(|message| !self.is_shown(&history_id(&segment, session_id, message)))
    }

    /// Whether a rewind outside Codeg took the newest message of the transcript
    /// out of the session `session_id` in `database`: one of Codeg's own takes it
    /// out of both.
    fn has_rewound_message(&self, database: &Path, session_id: &str) -> bool {
        if self.launch().instance.kind() != AgentType::ZCode {
            return false;
        }
        let segment = lock(&self.session).segment.clone();
        let before_id = item_id(&segment, session_id, ItemRef::User { message_id: "" });
        let newest = self.shell.read_transcript(|transcript| {
            let messages = transcript
                .items()
                .filter(|item| matches!(item.body, ItemBody::UserMessage { .. }));
            messages
                .filter_map(|item| item.id.as_str().strip_prefix(before_id.as_str()))
                .last()
                .map(str::to_owned)
        });
        newest.is_some_and(|message_id| {
            self.read_there(zcode::is_rewound(database, session_id, &message_id))
        })
    }

    /// What was read in the session's database: nothing when that failed.
    fn read_there<T: Default>(&self, read: rusqlite::Result<T>) -> T {
        read.unwrap_or_else(|error| {
            tracing::warn!(target: "codeg_lib::acp::connection::hosted",
                connection_id = %self.shell.connection_id(), %error,
                "the session's database could not be read");
            T::default()
        })
    }

    fn is_shown(&self, item: &ItemId) -> bool {
        self.shell
            .read_transcript(|transcript| transcript.item(item).is_some())
    }

    /// Read the changed file, and start the agent on it again when it holds a
    /// message the connection doesn't know. Whether the history is to be
    /// shown again now; `owed` is what an earlier look left to do.
    async fn reopen_if_foreign(self: &Arc<Self>, owed: Option<Owed>) -> bool {
        // The file is noted before it is read, so that a write meanwhile
        // shows the next time. From here on the note no longer tells that
        // there is something to read: `owed` does, until it was dealt with.
        *lock(&self.owed) = Some(Owed::Look);
        if !self.watch_native_file().await {
            return false;
        }
        match self.has_foreign_message().await {
            None => return false,
            Some(false) => {
                let show = owed.filter(|owed| *owed == Owed::Show);
                *lock(&self.owed) = show;
                return show.is_some();
            }
            Some(true) => {}
        }
        // The agent may have started a turn of its own meanwhile.
        if self.is_busy().await {
            return false;
        }
        if !self.open_again().await {
            return false;
        }
        *lock(&self.owed) = Some(Owed::Show);
        self.watch_native_file().await;
        true
    }

    /// Start the agent again on the session, which was written to outside Codeg:
    /// whether that went well.
    async fn open_again(&self) -> bool {
        tracing::info!(target: "codeg_lib::acp::connection::hosted",
            connection_id = %self.shell.connection_id(),
            "the session was written to outside Codeg; opening it again");
        let restarted = self.restart().await;
        if let Err(error) = &restarted {
            tracing::warn!(target: "codeg_lib::acp::connection::hosted",
                connection_id = %self.shell.connection_id(), %error,
                "the session could not be opened again");
        }
        restarted.is_ok()
    }

    /// [`Self::reload_if_changed`] for a conversation that is only opened
    /// again. Whoever holds the prompt lock is not waited for: a prompt or a
    /// fork looks at the file itself, and a restart may wait on a card the
    /// client answers once it has the connection.
    pub(crate) async fn reload_if_free(self: &Arc<Self>) {
        if let Ok(_no_prompt) = self.prompt_lock.try_lock() {
            self.reload_if_changed().await;
        }
    }

    /// Whether the session's file holds a user message the connection's
    /// transcript doesn't (history gives an item the id its live frame gets);
    /// `None` when it could not be read. With OpenCode an answer counts, too:
    /// an automation of the session runs in any of the user's OpenCode
    /// processes, without a message of anybody's.
    async fn has_foreign_message(&self) -> Option<bool> {
        let events = self.native_events().await?;
        let mut ids = user_messages(&events);
        if self.launch().instance.kind() == AgentType::OpenCode {
            ids.extend(answers(&events));
        }
        let foreign = self
            .shell
            .read_transcript(|transcript| ids.iter().any(|id| transcript.item(id).is_none()));
        Some(foreign)
    }

    /// What the native session's files hold now of the segment the connection
    /// is in, read as the conversation's history is: of a session it came back
    /// to not what an earlier segment shows. Nothing for a kind whose store
    /// can't be located. `None` before a session is open, and when it can't be
    /// read.
    pub(crate) async fn native_events(&self) -> Option<Vec<AgentEvent>> {
        let external_id = self.session_id()?;
        let (launch, label) = {
            let session = lock(&self.session);
            (session.launch.clone(), session.segment.clone())
        };
        let kind = launch.instance.kind();
        let store =
            SegmentStore::from_home(kind, &launch.home, &launch.env_set, &launch.env_remove);
        let Some(store) = store else {
            return Some(Vec::new());
        };
        let read = async {
            let stretch = self
                .current_stretch(&label)
                .await
                .map_err(|error| error.to_string())?;
            let events = tokio::task::spawn_blocking(move || {
                let env = store.to_agent_env();
                let at = SegmentAt {
                    label: &label,
                    kind,
                    env: &env,
                    external_id: &external_id,
                    stretch: &stretch,
                    is_current: true,
                };
                let events = SegmentReader::default().events(at);
                events.map_err(|error| error.to_string())
            });
            events.await.map_err(|error| error.to_string())?
        };
        match read.await {
            Ok(events) => Some(events),
            Err(error) => {
                tracing::warn!(target: "codeg_lib::acp::connection::hosted",
                    connection_id = %self.shell.connection_id(), %error,
                    "the session's file could not be read");
                None
            }
        }
    }

    /// What of its session is the segment's the connection is in, `label`: all
    /// of it, unless a move opened the segment.
    async fn current_stretch(&self, label: &str) -> Result<Stretch, AppCommandError> {
        match &self.history {
            Some(history) if label != ORIGINAL_SEGMENT => {
                let conversation_id = self.state.read().await.known_conversation_id();
                history.current_stretch(conversation_id, label).await
            }
            _ => Ok(Stretch::default()),
        }
    }
}

/// The background work that still runs: what it is, and when its output last
/// grew. The agent's own turn is not listed (`turn_end_hold::running_work`).
pub(super) fn running_tasks(transcript: &Transcript) -> Vec<(String, Option<DateTime<Utc>>)> {
    transcript
        .items()
        .filter(|item| item.status == ItemStatus::InProgress)
        .filter_map(|item| match &item.body {
            ItemBody::BackgroundTask {
                kind,
                name,
                description,
                output_path,
                ..
            } if *kind != BackgroundTaskKind::Turn => {
                let what = description
                    .as_deref()
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or(name);
                let output_at = output_path
                    .as_deref()
                    .and_then(|path| std::fs::metadata(path).and_then(|meta| meta.modified()).ok())
                    .map(DateTime::<Utc>::from);
                Some((clip(what, MAX_DESCRIPTION_CHARS), output_at))
            }
            _ => None,
        })
        .take(MAX_RUNNING_LISTED)
        .collect()
}

/// A card that waits on the user ([`Hosted::waiting`]).
pub(crate) struct Waiting {
    /// `permission`, `question` or `plan`.
    pub kind: &'static str,
    /// What is asked: the call's title, the first question, the plan's first
    /// line.
    pub text: String,
    pub since: DateTime<Utc>,
    /// How many more wait behind it.
    pub queued: u32,
    /// One the lists can answer in place (`respond_permission`).
    pub permission: Option<PetPermissionSummary>,
}

impl Waiting {
    fn of(
        request: &Request,
        item: Option<&Item>,
        fallback_since: DateTime<Utc>,
        behind: usize,
    ) -> Self {
        let mut permission = None;
        let (kind, text) = match &request.payload {
            RequestPayload::Approval {
                subject: ApprovalSubject::Plan,
                title,
                detail,
                ..
            } => {
                let first_line = detail
                    .iter()
                    .flat_map(|plan| plan.lines())
                    .map(|line| line.trim().trim_start_matches('#').trim())
                    .find(|line| !line.is_empty());
                ("plan", first_line.unwrap_or(title).to_owned())
            }
            RequestPayload::Approval { title, options, .. } => {
                permission = Some(PetPermissionSummary {
                    request_id: request.request_id.as_str().to_owned(),
                    tool_call: tool_call_json(title, item),
                    options: options.iter().map(permission_option).collect(),
                });
                ("permission", title.clone())
            }
            RequestPayload::Question { questions } => (
                "question",
                questions
                    .first()
                    .map(|question| question.question.clone())
                    .unwrap_or_default(),
            ),
            RequestPayload::Form { message, .. } | RequestPayload::Url { message, .. } => {
                ("question", message.clone())
            }
            _ => ("question", String::new()),
        };
        Self {
            kind,
            text: clip(&text, 200),
            since: item.and_then(|item| item.at).unwrap_or(fallback_since),
            queued: u32::try_from(behind).unwrap_or(u32::MAX),
            permission,
        }
    }
}

fn clip(text: &str, max_chars: usize) -> String {
    text.trim().chars().take(max_chars).collect()
}

/// The call an approval is about, for the lists; only its title when it is
/// about no call.
fn tool_call_json(title: &str, item: Option<&Item>) -> serde_json::Value {
    item.and_then(|item| call_json(title, item))
        .unwrap_or_else(|| serde_json::json!({ "title": title }))
}

/// `option` as an ACP permission request offers it; the mode a plan goes on
/// in with it is its `targetMode`, the value its label names its `subject`.
pub(crate) fn permission_option(option: &ApprovalOption) -> PermissionOptionInfo {
    let kind = match option.intent {
        Some(OptionIntent {
            action: IntentAction::Allow,
            scope: IntentScope::Once,
        }) => "allow_once",
        Some(OptionIntent {
            action: IntentAction::Allow,
            ..
        }) => "allow_always",
        Some(OptionIntent {
            action: IntentAction::Reject,
            scope: IntentScope::Once,
        }) => "reject_once",
        Some(OptionIntent {
            action: IntentAction::Reject,
            ..
        }) => "reject_always",
        None => "",
    };
    let meta: std::collections::BTreeMap<String, String> = [
        ("targetMode", &option.target_mode),
        ("subject", &option.subject),
    ]
    .into_iter()
    .filter_map(|(key, value)| Some((key.to_owned(), value.clone()?)))
    .collect();
    PermissionOptionInfo {
        option_id: option.option_id.clone(),
        name: option.label.clone(),
        kind: kind.to_owned(),
        meta: (!meta.is_empty()).then(|| serde_json::json!(meta)),
    }
}

/// The messages people sent, by item id.
fn user_messages(events: &[AgentEvent]) -> Vec<ItemId> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } => match &item.body {
                ItemBody::UserMessage { source, .. } if *source != UserMessageSource::Agent => {
                    Some(item.id.clone())
                }
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// What the agent said, by item id.
fn answers(events: &[AgentEvent]) -> impl Iterator<Item = ItemId> + '_ {
    events.iter().filter_map(|event| match event {
        AgentEvent::ItemUpsert { item } => {
            matches!(item.body, ItemBody::AssistantText { .. }).then(|| item.id.clone())
        }
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// Spawning
// ---------------------------------------------------------------------------

/// The driver that hosts a new connection of `kind`, whoever owns it (a
/// conversation, a probe, a one-shot generation); `None` runs it on ACP.
pub(crate) fn driver_of(kind: AgentType) -> Option<Arc<dyn DriverFactory>> {
    crate::driver::registry::hosts_natively(kind)
        .then(|| crate::driver::registry::factory_for(kind))
        .flatten()
}

/// The conversation on `instance` that owns the native session `session_id`,
/// for a caller that opens a session without saying whose it is. Another
/// account may have a session of the same id (a moved conversation's copy).
pub(crate) async fn conversation_of(
    db: &sea_orm::DatabaseConnection,
    instance: &codeg_protocol::agent::AgentInstanceId,
    session_id: &str,
) -> Option<i32> {
    use crate::acp::delegation::instances::{conversation_instance, conversation_of_session};

    let kind = instance.kind();
    match conversation_of_session(db, kind, session_id, Some(instance)).await {
        Ok(row) => row
            .filter(|row| conversation_instance(kind, row.agent_instance.as_deref()) == *instance)
            .map(|row| row.id),
        Err(error) => {
            tracing::warn!(target: "codeg_lib::acp::connection::hosted",
                "the conversation of session {session_id} could not be looked up: {error}");
            None
        }
    }
}

/// The label of the transcript segment `conversation_id`'s session is in now:
/// `s0`, or `s<seq>` since the last account move that started a new session.
pub(crate) async fn current_segment(
    db: Option<&sea_orm::DatabaseConnection>,
    conversation_id: Option<i32>,
    instance: &codeg_protocol::agent::AgentInstanceId,
) -> String {
    let original = || ORIGINAL_SEGMENT.to_owned();
    let (Some(db), Some(conversation_id)) = (db, conversation_id) else {
        return original();
    };
    match read_current_segment(db, conversation_id, instance).await {
        Ok(label) => label.unwrap_or_else(original),
        Err(error) => {
            tracing::warn!(target: "codeg_lib::acp::connection::hosted",
                "the conversation's account moves could not be read: {error}");
            original()
        }
    }
}

async fn read_current_segment(
    db: &sea_orm::DatabaseConnection,
    conversation_id: i32,
    instance: &codeg_protocol::agent::AgentInstanceId,
) -> Result<Option<String>, sea_orm::DbErr> {
    use crate::db::entities::conversation_instance_move::{Column, Entity, MoveStatus};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};

    let moves = Entity::find()
        .filter(Column::ConversationId.eq(conversation_id))
        .filter(Column::Status.eq(MoveStatus::Committed))
        .order_by_asc(Column::Seq)
        .all(db)
        .await?;
    let segments = segments_of(instance.clone(), None, &moves);
    Ok(segments.last().map(|segment| segment.label.clone()))
}

/// What [`spawn_hosted_connection`] starts.
pub(crate) struct HostedSpawn {
    pub factory: Arc<dyn DriverFactory>,
    pub connection_id: String,
    pub working_dir: Option<String>,
    /// The native session to go on with; `None` starts a new one.
    pub session_id: Option<String>,
    /// The conversation's transcript segment ([`current_segment`]).
    pub segment: String,
    /// What the live transcript starts with.
    pub history: Option<Arc<dyn HistorySource>>,
    pub resolved: ResolvedLaunch,
    pub owner_window_label: String,
    pub emitter: EventEmitter,
    pub connections: Arc<tokio::sync::Mutex<HashMap<String, AgentConnection>>>,
    pub preferred_mode_id: Option<String>,
    pub preferred_config_values: BTreeMap<String, String>,
    pub delegation_injection: Option<DelegationInjection>,
    pub seed: SpawnSeed,
    pub selection: Arc<SelectionPersister>,
}

/// Start a connection hosted by `factory`'s driver. As
/// [`super::spawn_agent_connection`]: the entry is in the map when this
/// returns, it is removed when the connection ends, and the receiver fires
/// once the session is open.
pub(crate) async fn spawn_hosted_connection(
    spawn: HostedSpawn,
) -> Result<oneshot::Receiver<()>, AcpError> {
    let HostedSpawn {
        factory,
        connection_id,
        working_dir,
        session_id,
        segment,
        history,
        mut resolved,
        owner_window_label,
        emitter,
        connections,
        preferred_mode_id,
        preferred_config_values,
        delegation_injection,
        mut seed,
        selection,
    } = spawn;
    let agent_type = resolved.instance.kind();
    let instance = seed
        .instance
        .take()
        .unwrap_or_else(|| resolved.instance.clone());
    if instance != resolved.instance {
        return Err(AcpError::protocol(format!(
            "the launch was resolved for {}, not for {instance}",
            resolved.instance
        )));
    }
    let runtime_env = acp_spawn_env(&resolved);
    let cwd = resolve_working_dir(working_dir.as_deref());
    let (mut initial_state, session_started) = crate::driver::shell::seed_state(
        &connection_id,
        agent_type,
        working_dir.as_deref(),
        &owner_window_label,
        &mut seed,
    );
    initial_state.start_failure = std::mem::take(&mut seed.start_failure);
    // Every driver takes Codeg's instructions with the session.
    initial_state.ext_system_prompt_supported = true;
    let trust = trust_policy(&owner_window_label, &seed);
    let asks_trust = if seed.moved_here {
        TrustPolicy::Unattended
    } else {
        trust
    };
    let one_shot = one_shot::is_one_shot_owner(&owner_window_label).then(one_shot::session);
    let state = Arc::new(RwLock::new(initial_state));
    emit_with_state(
        &state,
        &emitter,
        AcpEvent::StatusChanged {
            status: ConnectionStatus::Connecting,
        },
    )
    .await;

    let mut launch = seed.launch;
    let launch_credentials = std::mem::take(&mut launch.mcp_credentials);
    let process_env = crate::acp::ext_launch::agent_env(&runtime_env, &launch);
    // Neither applies to a launch nothing real runs (tests).
    if runtime::installed().is_some() {
        if agent_type == AgentType::Codex {
            crate::acp::codex_catalog_refresh::before_launch(&process_env).await;
        }
        // An extension's env may have moved the agent to another login than
        // the one the launch was resolved with: its limits are that one's.
        // `process_launch` does it for Claude, by the resolver's own list.
        match &process_env {
            Cow::Owned(started) if agent_type != AgentType::ClaudeCode => {
                crate::commands::acp::rebind_credentials(&mut resolved, &runtime_env, started)
                    .await;
            }
            _ => {}
        }
    }
    let host_tools = HostToolsPolicy::from_env(&runtime_env);
    // Of the launch as configured, which a later settings save is compared
    // with: not of what the located CLI adds to it.
    let config_fingerprint = crate::commands::acp::fingerprint_config(agent_type, &runtime_env);
    let process = process_launch(resolved, &process_env);
    name_usage_report(&state, &emitter, &process).await;

    let (cmd_tx, cmd_rx) = mpsc::channel::<ConnectionCommand>(32);
    let shell = Arc::new(ConnectionShell::new(connection_id.clone(), cmd_rx));
    let history_arrival = history.is_some().then(|| shell.await_history());
    shell.register();
    let prompt_lock = Arc::new(tokio::sync::Mutex::new(()));
    let hosted = Arc::new(Hosted {
        host: Arc::new(SessionHost {
            shell: Arc::clone(&shell),
            native: true,
            session: Mutex::new(Session {
                launch: process.clone(),
                route: seed.route.take(),
                segment: segment.clone(),
                fingerprint: config_fingerprint.clone(),
                running: None,
            }),
            open: Mutex::new(Arc::new(OpenSession::on(&instance))),
            extension_env: match &process_env {
                Cow::Owned(_) => launch.opened.env.clone(),
                Cow::Borrowed(_) => BTreeMap::new(),
            },
            unattended: trust == TrustPolicy::Unattended,
            moving: Mutex::default(),
            rewound: Mutex::default(),
            state: Arc::clone(&state),
            emitter: emitter.clone(),
            prompt_lock: Arc::clone(&prompt_lock),
            ended: CancellationToken::new(),
        }),
        declared: factory.declared(),
        started_on: session_id.clone(),
        history: history.clone(),
        watched: Mutex::new(None),
        owed: Mutex::new(None),
        asking: Arc::new(Semaphore::new(1)),
    });
    let registration = Registration::native(Arc::clone(&hosted));
    hosted.tell_source();
    // A one-shot generation is over with its answer.
    if one_shot.is_none() {
        crate::sources::stops::attach(&connection_id, shell.turns());
    }

    connections.lock().await.insert(
        connection_id.clone(),
        AgentConnection {
            id: connection_id.clone(),
            agent_type,
            instance,
            owner_window_label,
            cmd_tx,
            // The host loop reads its commands from the start, a disconnect
            // among them: there is no handshake to cancel apart from it.
            handshake: CancellationToken::new(),
            state: Arc::clone(&state),
            emitter: emitter.clone(),
            prompt_lock,
            last_observed_fingerprint: config_fingerprint.clone(),
            config_fingerprint,
            // The driver owns its process and stops it itself; a quit too short
            // for that finds it in `driver::process::live_pids`.
            child_pid: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        },
    );

    let runtime_handle = tokio::runtime::Handle::current();
    let cleanup = ConnectionCleanupGuard {
        connections,
        connection_id: connection_id.clone(),
        runtime: runtime_handle.clone(),
    };
    let conn_id = connection_id.clone();
    let thread = crate::driver::shell::spawn_connection_thread(
        format!("agent-conn-{connection_id}"),
        runtime_handle,
        cleanup,
        move || async move {
            // After the teardown below, which still reads it.
            let _registration = registration;
            let running =
                runtime::installed().map(|clis| clis.running(&conn_id, &process.program));
            // A one-shot generation answers without tools, and every server is
            // one more process to start before it can.
            let mcp_servers = if one_shot.is_some() {
                Vec::new()
            } else {
                offered_mcp_servers(
                    &factory.declared(),
                    &launch,
                    &state,
                    delegation_injection.as_ref(),
                    &conn_id,
                    &cwd,
                    host_tools,
                    &runtime_env,
                )
                .await
            };
            let instructions = session_instructions(&state, &emitter, &launch).await;
            let mut host = HostLaunch::new(
                factory,
                process,
                cwd,
                Arc::clone(&state),
                emitter.clone(),
            );
            host.session = match &session_id {
                // The host starts the transcript with the conversation's
                // history: the driver has nothing to replay.
                Some(session_id) => SessionTarget::Resume {
                    session_id: session_id.clone(),
                    store: None,
                },
                None => SessionTarget::New,
            };
            host.segment = segment;
            host.history = history;
            host.history_arrival = history_arrival;
            host.initial_options =
                initial_options(agent_type, preferred_mode_id, preferred_config_values);
            host.mcp_servers = mcp_servers;
            host.instructions = instructions;
            host.trust = asks_trust;
            host.delegation = delegation_injection.clone();
            host.one_shot = one_shot;

            let mut events = state.read().await.event_stream().subscribe();
            let mut opened = false;
            let result = {
                let hosting = shell.host(host);
                tokio::pin!(hosting);
                loop {
                    tokio::select! {
                        result = &mut hosting => break result,
                        started = session_opened(&mut events), if !opened => {
                            opened = true;
                            if !started {
                                continue;
                            }
                            if let Some(running) = &running {
                                running.started();
                            }
                            let hosted = Arc::clone(&hosted);
                            let selection = Arc::clone(&selection);
                            let state = Arc::clone(&state);
                            let emitter = emitter.clone();
                            tokio::spawn(async move {
                                remember_models(&hosted);
                                let id = hosted.shell.connection_id().to_owned();
                                selection.persist(&id, &state, Some(&emitter)).await;
                                hosted.watch_native_file().await;
                            });
                        }
                    }
                }
            };
            let result = match result {
                Ok(()) => Ok(()),
                Err(error) => {
                    if !opened && process_went_away(&error) {
                        if let Some(running) = &running {
                            running.failed_to_start();
                        }
                    }
                    if is_auth_failure(&error) {
                        let on = hosted.launch().instance;
                        crate::drivers::startup::report_auth_failure(&on);
                    }
                    told_open_failure(error, session_id, &state, &emitter).await
                }
            };
            shell
                .finish(
                    ConnectionEnd {
                        agent_type,
                        state,
                        emitter,
                        selection: Some(selection),
                        delegation: delegation_injection,
                        launch_credentials,
                    },
                    result,
                )
                .await;
            hosted.connection_ended().await;
        },
    );
    if let Err(error) = thread {
        // The dropped closure removed the entry and the registration.
        tracing::error!(target: "codeg_lib::acp::connection::hosted",
            "failed to spawn connection driver thread: {error}");
        return Err(AcpError::SpawnFailed(format!(
            "connection driver thread: {error}"
        )));
    }
    Ok(session_started)
}

/// Who answers the folder's trust questions (§6): nobody watches a run
/// Codeg's assistants, the work board, an automation or another agent
/// started, a headless one ([`SpawnSeed::of_cli_run`]), nor a probe of the
/// agent's options or a one-shot generation.
pub(super) fn trust_policy(owner_window_label: &str, seed: &SpawnSeed) -> TrustPolicy {
    let origin = crate::acp::ext_launch::launch_origin(owner_window_label);
    if seed.unattended
        || seed.personal_agent
        || one_shot::is_one_shot_owner(owner_window_label)
        || matches!(
            origin,
            Origin::Assistant | Origin::Automation | Origin::Task
        )
    {
        TrustPolicy::Unattended
    } else {
        TrustPolicy::Interactive
    }
}

/// `launch` with the environment its process gets: what the ACP path gives
/// one (`env` over Codeg's own settings: proxy, colour, PATH), then what the
/// located CLI needs. A Claude launch an extension's env moved to another
/// login is bound to that one.
fn process_launch(mut launch: ResolvedLaunch, env: &BTreeMap<String, String>) -> ResolvedLaunch {
    if launch.instance.kind() == AgentType::ClaudeCode {
        let resolved = acp_spawn_env(&launch);
        crate::drivers::claude::launch::rebind(&mut launch, resolved, env);
    }
    let (set, removed): (Vec<_>, Vec<_>) = merge_agent_env(&[], env, None)
        .into_iter()
        .partition(|(_, value)| !value.is_empty());
    launch.env_set = set.into_iter().collect();
    launch.env_remove = removed.into_iter().map(|(name, _)| name).collect();
    let located = runtime::installed().and_then(|clis| clis.located(&launch.program));
    if let Some(located) = located {
        for (name, value) in located.env {
            launch.env_set.insert(name, value);
        }
        for (name, value) in located.cli.launch_env() {
            launch
                .env_set
                .entry((*name).to_owned())
                .or_insert_with(|| (*value).to_owned());
        }
    }
    let ResolvedLaunch {
        env_set,
        env_remove,
        ..
    } = &mut launch;
    env_remove.retain(|name| !env_set.contains_key(name));
    launch
}

/// What a session under `launch` starts with when it takes the place of
/// `host`'s, whose agent gets `runtime_env`: the launch as its process gets
/// it, and the mark that keeps the CLI it runs from being cleaned up.
pub(super) async fn prepare_swap(
    host: &SessionHost,
    launch: ResolvedLaunch,
    runtime_env: &BTreeMap<String, String>,
) -> (ResolvedLaunch, Option<Arc<RunningCli>>) {
    let process_env = with_extension_env(runtime_env, &host.extension_env);
    let process = process_launch(launch, &process_env);
    let running = runtime::installed().map(|clis| {
        static SWAPS: AtomicU64 = AtomicU64::new(0);
        let nth = SWAPS.fetch_add(1, Ordering::Relaxed);
        // The first session's copy is marked under the connection's id.
        let key = format!("{}/{nth}", host.shell.connection_id());
        Arc::new(clis.running(&key, &process.program))
    });
    if running.is_some() && process.instance.kind() == AgentType::Codex {
        crate::acp::codex_catalog_refresh::before_launch(&process_env).await;
    }
    (process, running)
}

/// The session under `launch` didn't open: what that says about the CLI
/// `running` and the account's sign-in.
pub(super) fn swap_failed(
    launch: &ResolvedLaunch,
    running: Option<&RunningCli>,
    error: &OpenSessionError,
) {
    let OpenSessionError::Host(error) = error else {
        return;
    };
    if let Some(running) = running.filter(|_| process_went_away(error)) {
        running.failed_to_start();
    }
    if is_auth_failure(error) {
        crate::drivers::startup::report_auth_failure(&launch.instance);
    }
}

/// Name the usage report the session's limits are shown from: the one of the
/// account `launch` is bound to, by the rules that account really runs
/// under. None is shown while the usage page lists no such report (a key, a
/// gateway).
async fn name_usage_report(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    launch: &ResolvedLaunch,
) {
    let binding = crate::usage_limits::PassiveBinding {
        agent: launch.instance.kind(),
        report_id: launch.credential_binding.as_str().to_owned(),
        fingerprint: None,
    };
    emit_with_state_built(state, emitter, move |s| {
        let report_id = binding.report_id.clone();
        s.usage_limits_binding = Some(binding);
        Some(AcpEvent::UsageLimitsReport { report_id })
    })
    .await;
}

/// The stored selection as a session's initial options. Every driver names
/// its mode option `mode`; many selections keep the mode there only, and
/// `mode` wins over it. Old clients and drafts still send the adapters' ids.
fn initial_options(
    kind: AgentType,
    mode: Option<String>,
    config_values: BTreeMap<String, String>,
) -> Vec<InitialOption> {
    let ConversationSelection {
        mode_id: mode,
        mut config_values,
        ..
    } = crate::native_cutover::to_native(
        kind,
        ConversationSelection {
            mode_id: mode.filter(|mode| !mode.is_empty()),
            composer_mode_id: None,
            picked_mode: None,
            config_values,
            unchosen: BTreeMap::new(),
        },
    );
    let configured = config_values.remove("mode");
    let mode = mode.or(configured);
    mode.map(|value| ("mode".to_owned(), value))
        .into_iter()
        .chain(config_values)
        .map(|(id, value)| InitialOption {
            id,
            value: OptionValue::String(value),
        })
        .collect()
}

/// The MCP servers the session is offered, with the ACP path's rules: the
/// user's own unless the agent reads them from its config, the launch's
/// extension servers, and codeg-mcp. What codeg-mcp was given is noted on the
/// state, as the ACP handshake does.
#[allow(clippy::too_many_arguments)]
async fn offered_mcp_servers(
    declared: &SessionCapabilities,
    launch: &LaunchExtensions,
    state: &RwLock<SessionState>,
    delegation: Option<&DelegationInjection>,
    connection_id: &str,
    cwd: &Path,
    host_tools: HostToolsPolicy,
    runtime_env: &BTreeMap<String, String>,
) -> Vec<crate::driver::McpServer> {
    if declared.mcp_delivery == McpDelivery::None {
        return Vec::new();
    }
    let (agent_type, mut groups) = {
        let s = state.read().await;
        let groups = LaunchGroups {
            tasks: s.owner_window_label == "work_task",
            result: s.cli_output_schema.is_some(),
            personal_agent: s.personal_agent,
            extension_tools: None,
        };
        (s.agent_type, groups)
    };
    groups.extension_tools = launch.offers_extension_tools().then_some(agent_type);
    let mut servers = if declared.reads_own_mcp_config {
        Vec::new()
    } else {
        let env = crate::parsers::AgentEnv::from_overrides(runtime_env.clone());
        load_mcp_servers_for_agent_with_env(agent_type, &env)
    };
    crate::acp::ext_launch::merge_mcp_servers(&mut servers, launch);
    let injected = match delegation {
        Some(injection) => {
            inject_codeg_mcp(
                &mut servers,
                injection,
                connection_id,
                cwd,
                groups,
                host_tools,
            )
            .await
        }
        None => None,
    };
    if let Some(injected) = injected {
        let mut s = state.write().await;
        s.delegation_token = Some(injected.token);
        s.delegation_enabled = injected.delegation_enabled;
        s.feedback_tool_available = injected.feedback_available;
        s.result_tool_available = injected.result_enabled;
    }
    servers
        .into_iter()
        .filter_map(|server| driver_mcp_server(agent_type, server))
        .collect()
}

/// `server` as a driver takes it. No native CLI is handed an SSE server.
fn driver_mcp_server(agent_type: AgentType, server: McpServer) -> Option<crate::driver::McpServer> {
    match server {
        McpServer::Stdio(server) => Some(crate::driver::McpServer::Stdio {
            name: server.name,
            command: server.command,
            args: server.args,
            env: server
                .env
                .into_iter()
                .map(|variable| (variable.name, variable.value))
                .collect(),
        }),
        McpServer::Http(server) => Some(crate::driver::McpServer::Http {
            name: server.name,
            url: server.url,
            headers: server
                .headers
                .into_iter()
                .map(|header| (header.name, header.value))
                .collect(),
        }),
        McpServer::Sse(server) => {
            tracing::warn!(target: "codeg_lib::acp::connection::hosted",
                "[{agent_type}] skip SSE MCP server '{}'", server.name);
            None
        }
        _ => None,
    }
}

/// The launch's extension instructions as text for the system prompt; its
/// notices are shown on the way.
async fn session_instructions(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    launch: &LaunchExtensions,
) -> Option<String> {
    if !launch.needs_delivery() {
        return None;
    }
    let prompt =
        crate::acp::ext_launch::deliver_instructions(state, emitter, launch, true).await?;
    let texts: Vec<String> = prompt
        .content
        .into_iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n\n"))
}

/// Resolves once the session is open (`true`), or never will say so
/// (`false`: the connection's events are over).
async fn session_opened(
    events: &mut tokio::sync::broadcast::Receiver<Arc<crate::acp::types::EventEnvelope>>,
) -> bool {
    use tokio::sync::broadcast::error::RecvError;
    loop {
        match events.recv().await {
            Ok(envelope) => {
                if matches!(envelope.payload, AcpEvent::SessionStarted { .. }) {
                    return true;
                }
            }
            Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => return false,
        }
    }
}

// ---------------------------------------------------------------------------
// How a start fails
// ---------------------------------------------------------------------------

fn failure_of(error: &HostError) -> Option<&Failure> {
    match error {
        HostError::Driver {
            source: DriverError::Failed(failure),
            ..
        }
        | HostError::Exited(failure) => Some(failure),
        _ => None,
    }
}

fn is_auth_failure(error: &HostError) -> bool {
    failure_of(error).is_some_and(|failure| failure.class == FailureClass::Auth)
}

fn process_went_away(error: &HostError) -> bool {
    matches!(
        error,
        HostError::Exited(_)
            | HostError::Driver {
                source: DriverError::Closed,
                ..
            }
    )
}

/// The code clients know a refused session by (`AcpEvent::SessionLoadFailed`),
/// as [`classify_session_load_failure`] gives it for an ACP agent; `None`
/// when the failure says nothing about the session.
fn open_failure_code(failure: &Failure) -> Option<&'static str> {
    match failure.native_code.as_deref() {
        Some(SessionTarget::NOT_FOUND) => return Some("resource_not_found"),
        // Claude Code's `startup_failure_reason`.
        Some("session_held_by_background") => return Some("session_busy"),
        Some("worktree_resume_refused" | "worktree_unverified") => {
            return Some("session_unavailable")
        }
        _ => {}
    }
    if failure.message.contains("No conversation found") {
        return Some("resource_not_found");
    }
    classify_session_load_failure(
        agent_client_protocol::schema::v1::ErrorCode::InternalError,
        &failure.message,
    )
}

/// Tell the clients an existing session could not be opened the way the ACP
/// path does: the banner that offers to reload or to start a new
/// conversation, and no error besides. Any other failure is the
/// connection's error.
async fn told_open_failure(
    error: HostError,
    session_id: Option<String>,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
) -> Result<(), HostError> {
    let refused = match &error {
        HostError::Driver {
            op: "open_session",
            source: DriverError::Failed(failure),
        } => open_failure_code(failure).map(|code| (code, failure.message.clone())),
        _ => None,
    };
    let session_id = match session_id {
        Some(session_id) => Some(session_id),
        // A new generation of a session started here.
        None => state.read().await.external_id.clone(),
    };
    let (Some((code, message)), Some(session_id)) = (refused, session_id) else {
        return Err(error);
    };
    let message = if code == "provider_mismatch" {
        codex_provider_refusal_text(&message).to_owned()
    } else {
        message
    };
    tracing::warn!(target: "codeg_lib::acp::connection::hosted",
        "the session could not be opened ({message}); surfacing as session_load_failed={code}");
    emit_with_state(
        state,
        emitter,
        AcpEvent::SessionLoadFailed {
            session_id,
            message,
            code: code.to_owned(),
        },
    )
    .await;
    emit_with_state(
        state,
        emitter,
        AcpEvent::StatusChanged {
            status: ConnectionStatus::Error,
        },
    )
    .await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Setters
// ---------------------------------------------------------------------------

/// The user-facing error a refused mode or option change leaves on an ACP
/// connection, for a hosted one whose change nobody waits for.
pub(crate) fn setter_failed(agent_type: AgentType, option: Option<&str>, why: &str) -> AcpEvent {
    let (message, code) = match option {
        None => (
            format!("Failed to set mode: {why}"),
            SET_MODE_FAILED_ERROR_CODE,
        ),
        Some(_) => (
            format!("Failed to set config option: {why}"),
            SET_CONFIG_OPTION_FAILED_ERROR_CODE,
        ),
    };
    AcpEvent::Error {
        message,
        agent_type: agent_type.to_string(),
        code: Some(code.to_owned()),
        details: None,
        terminal: false,
    }
}

// ---------------------------------------------------------------------------
// The probe's snapshot
// ---------------------------------------------------------------------------

/// A session's options, commands and prompt content in the shape the probe's
/// callers and `SessionState`'s readers (`crate::driver::shell`'s feed) take.
/// The mode is both the session's modes and one of its options, as ACP agents
/// send it: whoever lists the options takes the mode from them, and reads
/// `modes` only for an agent that has no options.
pub(crate) fn probe_snapshot(
    options: Vec<ConfigOption>,
    commands: Vec<SlashCommand>,
    capabilities: &SessionCapabilities,
) -> AgentOptionsSnapshot {
    let levels = options
        .iter()
        .find(|option| option.category == OptionCategory::ThoughtLevel)
        .map(|option| option.model_levels.clone())
        .unwrap_or_default();
    let mut modes = None;
    let mut config_options = Vec::new();
    for option in options {
        if option.category == OptionCategory::Mode && modes.is_none() {
            modes = mode_state(option.clone());
        }
        config_options.push(config_option_info(option, &levels));
    }
    AgentOptionsSnapshot {
        modes,
        config_options,
        available_commands: commands
            .into_iter()
            .map(|command| AvailableCommandInfo {
                name: command.name,
                description: command.description.unwrap_or_default(),
                input_hint: command.input_hint,
                skill: false,
                skill_path: None,
            })
            .collect(),
        prompt_capabilities: Some(PromptCapabilitiesInfo {
            image: capabilities.prompt.image,
            audio: capabilities.prompt.audio,
            embedded_context: capabilities.prompt.embedded_context,
        }),
        unapplied_config_ids: Vec::new(),
    }
}

fn mode_state(option: ConfigOption) -> Option<SessionModeStateInfo> {
    let OptionKind::Select { value, choices } = option.kind else {
        return None;
    };
    Some(SessionModeStateInfo {
        current_mode_id: value.unwrap_or_default(),
        available_modes: choices
            .into_iter()
            .map(|choice| SessionModeInfo {
                id: choice.value,
                name: choice.name,
                description: choice.description,
            })
            .collect(),
    })
}

fn config_option_info(
    option: ConfigOption,
    levels: &BTreeMap<String, Vec<String>>,
) -> SessionConfigOptionInfo {
    let is_model = option.category == OptionCategory::Model;
    let kind = match option.kind {
        OptionKind::Select { value, choices } => {
            SessionConfigKindInfo::Select(SessionConfigSelectInfo {
                current_value: value.unwrap_or_default(),
                options: choices
                    .into_iter()
                    .map(|choice| SessionConfigSelectOptionInfo {
                        reasoning_efforts: levels
                            .get(&choice.value)
                            .filter(|_| is_model)
                            .map(|values| ModelReasoningEffortsInfo {
                                values: values.clone(),
                                recommended: None,
                            }),
                        value: choice.value,
                        name: choice.name,
                        description: choice.description,
                    })
                    .collect(),
                groups: Vec::new(),
            })
        }
        OptionKind::Boolean { value } => SessionConfigKindInfo::Boolean(SessionConfigBooleanInfo {
            current_value: value,
        }),
    };
    let category = match option.category {
        OptionCategory::Mode => Some("mode"),
        OptionCategory::Model => Some("model"),
        OptionCategory::ThoughtLevel => Some("thought_level"),
        OptionCategory::ModelConfig => Some("model_config"),
        OptionCategory::Speed => Some("speed"),
        _ => None,
    };
    SessionConfigOptionInfo {
        id: option.id,
        name: option.name,
        description: option.description,
        category: category.map(str::to_owned),
        kind,
        recommended_value: option.recommended,
    }
}

#[cfg(test)]
mod tests;
