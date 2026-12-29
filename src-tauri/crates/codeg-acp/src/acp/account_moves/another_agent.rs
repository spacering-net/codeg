//! A conversation that goes to another agent, on the live connections.
//!
//! A connection is for one agent, and goes with it. What such a move opens
//! takes a connection of its own, in the place of the one there was and for the
//! same owner ([`AccountMoves::open_in_place`]): what comes before its session
//! is up — the trust question, a slow start, a sign-in that is missing — is seen
//! where the conversation is, and the connection that was left says last where
//! that went ([`ConnectionManager::replace_connection`]). When the move comes to
//! nothing, the agent that was left is opened again the same way, by the row
//! ([`AccountMoves::open_by_row`]).
//!
//! The move's message goes through the send gate of the new connection, as any
//! prompt does, and is only then sent with the conversation so far ahead of it
//! ([`AccountMoves::admit_handed`]).
//!
//! [`ConnectionManager::replace_connection`]: crate::acp::manager::ConnectionManager

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use codeg_protocol::agent::{
    AgentInstanceId, DispatchOutcome, Item, ItemBody, ItemId, MoveError, MoveMethod, MoveOutcome,
    MoveReason, PickReason, RefuseReason, Request, RequestPayload, SwitchStart,
};
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;

use super::receipt::Word;
use super::{
    ends_with_its_turn, failed, lock, not_sent, source_of, AccountMoves, CLOSE_WAIT, MODEL_OPTION,
    OWNER, POLL,
};
use crate::acp::connection::hosted;
use crate::acp::connection::session_host::{self, SessionHost};
use crate::acp::connection::SpawnSeed;
use crate::acp::emit::emit_with_state;
use crate::acp::error::AcpError;
use crate::acp::ext_launch::LaunchPurpose;
use crate::acp::manager::LiveConnection;
use crate::acp::selection::selection_snapshot;
use crate::acp::session_state::StartFailure;
use crate::acp::types::{AcpEvent, ConnectionStatus, PromptSendOutcome};
use crate::agents::catalog::{self, PermissionLevel};
use crate::commands::acp::resolve_connect_selection;
use crate::commands::history_transcript::conversation_items;
use crate::db::entities::conversation;
use crate::db::service::conversation_source_service::{self, NextSource};
use crate::db::service::{conversation_service, folder_service};
use crate::driver::shell::CloseCause;
use crate::driver::turn::SessionEnd;
use crate::models::agent::AgentType;
use crate::models::ConversationSelection;
use crate::moves::{self, MoveOpts, OnModel};
use crate::sources::another_agent::Draft;
use crate::sources::announce_conversation_source;
use crate::sources::before::has_session;
use crate::sources::stops::GivesWay;
use crate::sources::switch::SwitchError;

/// The mode's option in a conversation's saved selection.
pub(crate) const MODE_OPTION: &str = "mode";

/// Take out of `options`, saved ones of `agent`'s, what says how much it does
/// without asking: another mode is said beside them.
pub(crate) fn drop_mode(agent: AgentType, options: &mut BTreeMap<String, String>) {
    options.remove(MODE_OPTION);
    let record = catalog::record(agent);
    if let Some(full_access) = record.and_then(|record| record.full_access_option.as_ref()) {
        options.remove(full_access);
    }
}

/// How long a session may take to open, not counting what the user is asked
/// first.
const START_WAIT: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 180 });

/// How long an agent whose session is open may take to say which mode it is in.
const MODE_WAIT: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 5000 });

/// What the names of the work that ends with a connection call remote control,
/// and a request that doesn't say what it asks.
const REMOTE_CONTROL: &str = "Remote Control";
const QUESTION: &str = "A question";

/// A conversation whose agent changes, while [`AccountMoves::change_agent`] is
/// at work on it.
pub(super) struct Leaving {
    /// How much the next one may do without asking.
    may: PermissionLevel,
    /// Who the next one is opened for when nobody has the conversation open.
    owner: Option<String>,
    /// The connection its clients know, though it may have ended since.
    at: Option<LiveConnection>,
    /// Why that one ended before its session opened.
    start_failure: StartFailure,
    /// What the next one is opened with: the pick for the next message, from
    /// when the move is written down until it is settled.
    with: Option<NextSource>,
    /// Why the other agent wasn't to be had: the engine only knows that.
    stopped: Option<SwitchError>,
}

/// The message a conversation goes to another agent with, while the switch is
/// at work ([`AccountMoves::hand`]).
pub(crate) struct Handed {
    /// What it goes by; `None`: it goes there whatever is picked.
    pub pick: Option<NextSource>,
    /// Taken as it is sent.
    pub draft: Option<Draft>,
    /// What became of it then.
    pub sent: Option<Result<PromptSendOutcome, AcpError>>,
    /// Told once the other agent works on it, when its word on the message is
    /// still to come: nobody is given it back from then on.
    pub works: Option<oneshot::Sender<()>>,
    /// What stopped the conversation, which is over by then.
    pub stop: Option<GivesWay>,
    /// That word. The agent's turn doesn't end before this is let go of.
    pub word: Option<watch::Receiver<Word>>,
}

/// Over once dropped, whatever became of the change.
struct Changing<'a> {
    moves: &'a AccountMoves,
    conversation_id: i32,
}

impl Drop for Changing<'_> {
    fn drop(&mut self) {
        lock(&self.moves.leaving).remove(&self.conversation_id);
    }
}

impl AccountMoves {
    /// Whether the conversation is on its way to another agent, or back.
    pub(crate) fn is_changing(&self, conversation_id: i32) -> bool {
        lock(&self.leaving).contains_key(&conversation_id)
    }

    fn begin_change(
        &self,
        conversation_id: i32,
        may: PermissionLevel,
        owner: Option<String>,
    ) -> Changing<'_> {
        let leaving = Leaving {
            may,
            owner,
            at: None,
            start_failure: StartFailure::default(),
            with: None,
            stopped: None,
        };
        lock(&self.leaving).insert(conversation_id, leaving);
        Changing {
            moves: self,
            conversation_id,
        }
    }

    /// Have the switch that comes next send `handed` ([`Self::admit_handed`]).
    pub(crate) fn hand(&self, conversation_id: i32, handed: Handed) {
        lock(&self.handed).insert(conversation_id, handed);
    }

    /// What became of it.
    pub(crate) fn take_handed(&self, conversation_id: i32) -> Option<Handed> {
        lock(&self.handed).remove(&conversation_id)
    }

    pub(super) fn keep_word(&self, conversation_id: i32, word: watch::Receiver<Word>) {
        if let Some(handed) = lock(&self.handed).get_mut(&conversation_id) {
            handed.word = Some(word);
        }
    }

    /// The other agent works on the message that was handed over.
    pub(super) fn is_at_work(&self, conversation_id: i32) {
        let (works, stop) = match lock(&self.handed).get_mut(&conversation_id) {
            Some(handed) => (handed.works.take(), handed.stop.take()),
            None => (None, None),
        };
        if let Some(stop) = stop {
            stop.went();
        }
        if let Some(works) = works {
            let _ = works.send(());
        }
    }

    // ── The change ──────────────────────────────────────────────────────

    /// Move the conversation of `row` to `to`, another agent's source, or back
    /// from one where it only waited. `may`: how much that may do without
    /// asking. `unopened`: its connection, when that has no session to let go of.
    /// On an error it is where it was, but for one that says that the message
    /// may have arrived, and for one on its way back that didn't come to what was
    /// asked for.
    pub(crate) async fn change_agent(
        &self,
        row: &conversation::Model,
        to: &AgentInstanceId,
        may: PermissionLevel,
        unopened: Option<(LiveConnection, Arc<SessionHost>)>,
        opts: MoveOpts,
    ) -> Result<MoveOutcome, SwitchError> {
        let (conn, id) = (&self.db.conn, row.id);
        let from = source_of(row)?;
        let picked = self.next(id).await;
        let (start, model) = (opts.start.clone(), opts.model.clone());
        let _changing = self.begin_change(id, may, opts.owner.clone());
        if let Some(leaving) = lock(&self.leaving).get_mut(&id) {
            leaving.with = Some(NextSource {
                start: start.clone(),
                ..NextSource::new(to.clone(), model.value().map(str::to_owned))
            });
        }
        let was_open = unopened.is_some();
        let closed = match unopened {
            Some((live, host)) => self.close_unopened(id, live, &host).await,
            None => Ok(()),
        };
        let moved = match closed {
            Ok(()) => moves::continue_under(conn, self, id, to, opts).await,
            Err(error) => Err(error),
        };
        let outcome = match moved {
            Ok(outcome) => outcome,
            Err(error) => {
                let unsettled = matches!(error, MoveError::NotTaken { sent: true, .. });
                if was_open && !unsettled && self.manager.connection_of(id).await.is_none() {
                    self.open_again(id).await;
                }
                return Err(self.what_stopped(id).unwrap_or_else(|| error.into()));
            }
        };
        if from.kind() == to.kind() {
            // Back from where it only waited. Whoever has a message for it sends
            // that once it is known to be as it was to be.
            self.begins_on(id, to, &start, &model).await?;
            return Ok(outcome);
        }
        // Nothing was said in it yet: its row says the other agent already.
        let begins = !outcome.pending
            && outcome.method == MoveMethod::ResumeInGroup
            && self.row(id).await.is_ok_and(|row| !has_session(&row));
        if begins {
            if let Err(error) = self.begins_on(id, to, &start, &model).await {
                self.take_back(row, &from, picked).await;
                return Err(error);
            }
        }
        Ok(outcome)
    }

    /// End `live`, whose session never opened, and wait until it has.
    async fn close_unopened(
        &self,
        conversation_id: i32,
        live: LiveConnection,
        host: &SessionHost,
    ) -> Result<(), MoveError> {
        host.shell().mark_closing(CloseCause::Move);
        // One that failed meanwhile is gone already.
        let _ = self.manager.disconnect(&live.id).await;
        if let Some(leaving) = lock(&self.leaving).get_mut(&conversation_id) {
            leaving.at = Some(live);
        }
        tokio::time::timeout(CLOSE_WAIT, host.ended())
            .await
            .map_err(|_| failed("the conversation's agent didn't stop"))
    }

    /// The conversation's row says `on` by now, without a message on its way there:
    /// see that it opens there the way it was to.
    async fn begins_on(
        &self,
        conversation_id: i32,
        on: &AgentInstanceId,
        start: &SwitchStart,
        model: &OnModel,
    ) -> Result<(), SwitchError> {
        if self.hosting(conversation_id).await.is_none() {
            self.open_by_row(conversation_id).await?;
        }
        if let Some(stopped) = self.what_stopped(conversation_id) {
            return Err(stopped);
        }
        let Some((live, host)) = self.hosting(conversation_id).await else {
            return Err(SwitchError::failed(self.why_not_open(conversation_id, on)));
        };
        if !opens(&host).await {
            return Err(SwitchError::failed(self.why_not_open(conversation_id, on)));
        }
        if let OnModel::Only(model) = model {
            if host.model_value().as_ref() != Some(model) {
                let message = format!("{on} didn't start on {model}");
                return Err(SwitchError::failed(message));
            }
        }
        self.check_mode(conversation_id, &live, on.kind(), start).await?;
        host.tell_picked(PickReason::ByHand);
        Ok(())
    }

    /// The conversation of `row`, in which nothing was said, doesn't begin where
    /// it was opened: it is as it was, `picked` too.
    async fn take_back(
        &self,
        row: &conversation::Model,
        from: &AgentInstanceId,
        picked: Option<NextSource>,
    ) {
        let (conn, id) = (&self.db.conn, row.id);
        let opts = MoveOpts::new(MoveReason::Manual);
        if let Err(error) = moves::continue_under(conn, self, id, from, opts).await {
            tracing::warn!(target: "codeg_lib::acp::account_moves::another_agent",
                conversation_id = id, %error,
                "a conversation that hadn't begun wasn't taken back to its agent");
            return;
        }
        let kept = async {
            if let Some(selection) = ConversationSelection::parse(row.selector_state.as_deref()) {
                conversation_service::set_selector_state(conn, id, &selection).await?;
            }
            if self.next(id).await.is_none() {
                conversation_source_service::set_next(conn, id, picked.as_ref()).await?;
            }
            Ok::<_, crate::db::error::DbError>(())
        };
        if let Err(error) = kept.await {
            tracing::warn!(target: "codeg_lib::acp::account_moves::another_agent",
                conversation_id = id, %error, "what was picked wasn't written down again");
        }
    }

    /// The user's word on a message to another agent nobody knows the fate of:
    /// the conversation goes on there (`goes_on`), or with the agent it was
    /// with, which is opened again in the place of the other one.
    pub(crate) async fn settle_change(
        &self,
        conversation_id: i32,
        goes_on: bool,
    ) -> Result<(), MoveError> {
        let id = conversation_id;
        let _changing = self.begin_change(id, PermissionLevel::Full, None);
        moves::settle_pending_handoff(&self.db.conn, self, id, goes_on).await?;
        // Codeg may have been started again since the message went out: then the
        // conversation is open with the agent it was with, or nowhere.
        let on = source_of(&self.row(id).await?)?.kind();
        let is_there = |host: &SessionHost| host.launch().instance.kind() == on;
        let open = self.hosting(id).await;
        if !open.is_some_and(|(_, host)| is_there(&host)) {
            self.open_again(id).await;
        }
        if let Some((live, host)) = self.hosting(id).await {
            if !is_there(&host) {
                // That failed. Whoever opens it next is told why.
                let _ = self.manager.disconnect(&live.id).await;
            }
        }
        Ok(())
    }

    // ── Connections ─────────────────────────────────────────────────────

    /// Open the conversation of `row` on `on`, in the place of the connection it
    /// has, for the same owner. In `mode` and with `options`, as a connection
    /// that is opened asks for them. On an error the one it had is still there.
    async fn open_in_place(
        &self,
        row: &conversation::Model,
        on: &AgentInstanceId,
        session_id: Option<&str>,
        mode: Option<String>,
        options: BTreeMap<String, String>,
    ) -> Result<Arc<SessionHost>, MoveError> {
        let id = row.id;
        let (stood, asked_by) = match lock(&self.leaving).get(&id) {
            Some(leaving) => (leaving.at.clone(), leaving.owner.clone()),
            None => (None, None),
        };
        let before = self.manager.connection_of(id).await.or(stood);
        let owner = before
            .as_ref()
            .map(|before| before.owner_window_label.clone())
            .or(asked_by)
            .unwrap_or_else(|| OWNER.to_owned());
        let folder = folder_service::get_folder_by_id(&self.db.conn, row.folder_id)
            .await
            .map_err(failed)?
            .ok_or_else(|| failed("the conversation's folder is gone"))?;
        let launch = self.accounts.launch(on, session_id).await.map_err(failed)?;
        let start_failure = StartFailure::default();
        let seed = SpawnSeed {
            conversation_id: Some(id),
            folder_id: Some(row.folder_id),
            start_failure: Arc::clone(&start_failure),
            ..self.accounts.seed(on)
        };
        let spawned = self
            .manager
            .spawn_agent_seeded(
                LaunchPurpose::Session,
                on.clone(),
                Some(folder.path),
                session_id.map(str::to_owned),
                launch,
                owner,
                self.emitter.clone(),
                mode,
                options,
                seed,
            )
            .await
            .map_err(failed)?;
        let opened = self.manager.live_connection(&spawned.connection_id).await;
        let host = session_host::of(&spawned.connection_id).filter(|_| spawned.failure.is_none());
        let Some((live, host)) = opened.zip(host) else {
            let failure = spawned.failure.map(|failure| failure.message);
            let why = failure.or_else(|| said_by(&start_failure));
            return Err(failed(why.unwrap_or_else(|| format!("{on} didn't start"))));
        };
        if source_of(row)?.kind() != on.kind() {
            host.begin_arrival();
        }
        if let Some(before) = &before {
            let by = live.id.as_str();
            self.manager
                .replace_connection(before, by, on.clone(), id)
                .await;
        }
        if let Some(leaving) = lock(&self.leaving).get_mut(&id) {
            leaving.at = Some(live);
            leaving.start_failure = start_failure;
        }
        if before.is_none() {
            // Nobody was told where it is.
            announce_conversation_source(&self.emitter, id);
        }
        Ok(host)
    }

    /// Open the conversation where its row says, in the place of the connection
    /// it has.
    pub(super) async fn open_by_row(&self, conversation_id: i32) -> Result<(), MoveError> {
        let row = self.row(conversation_id).await?;
        let on = source_of(&row)?;
        let session = row.external_id.clone().filter(|id| !id.is_empty());
        let saved = resolve_connect_selection(
            &self.db.conn,
            &self.manager,
            &on,
            Some(conversation_id),
            session.as_deref(),
            None,
            BTreeMap::new(),
        )
        .await;
        let host = self
            .open_in_place(
                &row,
                &on,
                session.as_deref(),
                saved.mode_id,
                saved.config_values,
            )
            .await?;
        self.keep_selection(&host, conversation_id, saved.composer_mode_id)
            .await;
        Ok(())
    }

    /// [`Self::open_by_row`], where a failure is left to whoever opens the
    /// conversation next.
    pub(super) async fn open_again(&self, conversation_id: i32) {
        if let Err(error) = self.open_by_row(conversation_id).await {
            tracing::warn!(target: "codeg_lib::acp::account_moves::another_agent",
                conversation_id, %error,
                "the conversation couldn't be opened again with its agent");
            self.tell_ended(conversation_id).await;
        }
    }

    /// Nothing takes the place of the connection the conversation had: its clients
    /// hear that it ended, where it was closed for one that would.
    async fn tell_ended(&self, conversation_id: i32) {
        let at = lock(&self.leaving).get(&conversation_id).and_then(|on| on.at.clone());
        let Some(at) = at.filter(|at| session_host::of(&at.id).is_none()) else {
            return;
        };
        let status = ConnectionStatus::Disconnected;
        if at.state.read().await.status != status {
            emit_with_state(&at.state, &at.emitter, AcpEvent::StatusChanged { status }).await;
        }
    }

    /// What is set on the connection of `host` is kept with the conversation from
    /// now on.
    pub(super) async fn keep_selection(
        &self,
        host: &SessionHost,
        conversation_id: i32,
        composer_mode_id: Option<String>,
    ) {
        let bound = self
            .manager
            .bind_selection_conversation(
                host.shell().connection_id(),
                conversation_id,
                composer_mode_id,
            )
            .await;
        if let Err(error) = bound {
            tracing::warn!(target: "codeg_lib::acp::account_moves::another_agent",
                conversation_id, %error, "the conversation's settings aren't kept");
        }
    }

    /// Whether the connection the conversation had, which has ended, was another
    /// agent's than its row names.
    pub(super) async fn ended_elsewhere(&self, conversation_id: i32) -> bool {
        let at = lock(&self.leaving).get(&conversation_id).and_then(|on| on.at.clone());
        let (Some(at), Ok(row)) = (at, self.row(conversation_id).await) else {
            return false;
        };
        let kind = at.state.read().await.agent_type;
        source_of(&row).is_ok_and(|on| on.kind() != kind)
    }

    /// The connection to open a session of `target` on, for a conversation that
    /// `hosting` has: `None` when that is the one to use. Another agent's session
    /// takes a connection of its own, whose first session is let go of again: the
    /// move says which one the conversation goes on in.
    pub(super) async fn host_for_another(
        &self,
        conversation_id: i32,
        hosting: Option<&(LiveConnection, Arc<SessionHost>)>,
        target: &AgentInstanceId,
        model: &OnModel,
        start: &SwitchStart,
    ) -> Result<Option<Arc<SessionHost>>, MoveError> {
        let row = self.row(conversation_id).await?;
        let its_own = source_of(&row)?.kind() == target.kind();
        let there = match hosting {
            Some((_, host)) => host.launch().instance.kind() == target.kind(),
            None => its_own,
        };
        let opened_for_it = hosting.is_some_and(|(live, _)| {
            let leaving = lock(&self.leaving);
            let at = leaving.get(&conversation_id).and_then(|on| on.at.as_ref());
            at.is_some_and(|at| at.id == live.id)
        });
        if there && (its_own || opened_for_it) {
            return Ok(None);
        }
        let mut options = start.options.clone();
        if let Some(model) = model.value() {
            options.insert(MODEL_OPTION.to_owned(), model.to_owned());
        }
        let host = self
            .open_in_place(&row, target, None, start.mode.clone(), options)
            .await
            .map_err(|error| self.refuse(conversation_id, error.into()))?;
        if !opens(&host).await {
            let why = SwitchError::failed(self.why_not_open(conversation_id, target));
            return Err(self.refuse(conversation_id, why));
        }
        host.release(SessionEnd::Closed { failure: None })
            .await
            .map_err(|error| self.refuse(conversation_id, error.into()))?;
        Ok(Some(host))
    }

    /// A session of another agent is open on `host` for the conversation: it is
    /// the conversation's connection, unless it does more without asking than
    /// anybody agreed to.
    pub(super) async fn has_arrived(
        &self,
        conversation_id: i32,
        host: &SessionHost,
        start: &SwitchStart,
    ) -> Result<(), MoveError> {
        let connection_id = host.shell().connection_id();
        let Some(live) = self.manager.live_connection(connection_id).await else {
            let on = host.launch().instance;
            let why = SwitchError::failed(self.why_not_open(conversation_id, &on));
            return Err(self.refuse(conversation_id, why));
        };
        let kind = host.launch().instance.kind();
        if let Err(error) = self.check_mode(conversation_id, &live, kind, start).await {
            host.release(SessionEnd::Closed { failure: None }).await?;
            return Err(self.refuse(conversation_id, error));
        }
        if let Some(mode) = &start.mode {
            // The user's own, or one that does no more than theirs did.
            live.state.write().await.picked_mode = Some(mode.clone());
        }
        let folder_id = self.row(conversation_id).await?.folder_id;
        // Its row names the agent it leaves until this one has the message: the
        // first prompt can't be what links the two.
        let linked = AcpEvent::ConversationLinked {
            conversation_id,
            folder_id,
            parent_conversation_id: None,
            parent_tool_use_id: None,
        };
        emit_with_state(&live.state, &live.emitter, linked).await;
        Ok(())
    }

    pub(super) fn note_stopped(&self, conversation_id: i32, error: SwitchError) {
        if let Some(leaving) = lock(&self.leaving).get_mut(&conversation_id) {
            leaving.stopped = Some(error);
        }
    }

    /// Have the engine open nothing else in the place of what `error` stopped.
    fn refuse(&self, conversation_id: i32, error: SwitchError) -> MoveError {
        self.note_stopped(conversation_id, error);
        MoveError::Refused {
            reason: RefuseReason::Other,
        }
    }

    fn what_stopped(&self, conversation_id: i32) -> Option<SwitchError> {
        let mut leaving = lock(&self.leaving);
        leaving.get_mut(&conversation_id)?.stopped.take()
    }

    /// Why the connection opened for the conversation has no session, in its own
    /// words where it had any.
    fn why_not_open(&self, conversation_id: i32, on: &AgentInstanceId) -> String {
        let failure = lock(&self.leaving)
            .get(&conversation_id)
            .map(|leaving| Arc::clone(&leaving.start_failure));
        failure
            .and_then(|failure| said_by(&failure))
            .unwrap_or_else(|| format!("the session of {on} couldn't be opened"))
    }

    /// Whether what the session on `live` does without asking was agreed to: no
    /// more than the user set for the switch, else than the agent the conversation
    /// leaves does.
    async fn check_mode(
        &self,
        conversation_id: i32,
        live: &LiveConnection,
        kind: AgentType,
        start: &SwitchStart,
    ) -> Result<(), SwitchError> {
        let may = lock(&self.leaving)
            .get(&conversation_id)
            .map_or(PermissionLevel::Ask, |leaving| leaving.may);
        // Whatever it always does, when no mode was set.
        let any = start.unlisted_ok && start.mode.is_none();
        if any || may == PermissionLevel::Full {
            return Ok(());
        }
        let until = Instant::now() + MODE_WAIT;
        let selection = loop {
            let selection = selection_snapshot(&*live.state.read().await).in_force();
            let mode = &selection.mode_id;
            let told = mode.is_some() && (start.mode.is_none() || *mode == start.mode);
            if told || Instant::now() >= until {
                break selection;
            }
            tokio::time::sleep(POLL).await;
        };
        let mode = selection.mode_id;
        let does = catalog::record(kind)
            .and_then(|record| record.level_in(mode.as_deref(), &selection.config_values));
        if is_agreed(mode.as_deref(), does, start, may) {
            Ok(())
        } else {
            Err(SwitchError::Mode { mode })
        }
    }

    // ── The message ─────────────────────────────────────────────────────

    /// Have the message the conversation goes to another agent with admitted on
    /// `live`, whose send gate keeps it for the handoff. Not once something else
    /// was picked. `Some`: it isn't sent.
    pub(super) async fn admit_handed(
        &self,
        conversation_id: i32,
        live: &LiveConnection,
        host: &SessionHost,
    ) -> Option<DispatchOutcome> {
        let pick = lock(&self.handed)
            .get(&conversation_id)
            .filter(|handed| handed.draft.is_some())
            .map(|handed| handed.pick.clone())?;
        let with = lock(&self.leaving)
            .get(&conversation_id)
            .and_then(|leaving| leaving.with.clone());
        let still = |now: &NextSource| Some(now) == pick.as_ref() || Some(now) == with.as_ref();
        if pick.is_some() && !self.next(conversation_id).await.as_ref().is_some_and(still) {
            return Some(not_sent("something else was picked for the next message"));
        }
        let folder_id = match self.row(conversation_id).await {
            Ok(row) => row.folder_id,
            Err(error) => return Some(not_sent(&error.to_string())),
        };
        let draft = lock(&self.handed)
            .get_mut(&conversation_id)
            .and_then(|handed| handed.draft.take())?;
        host.expect_first();
        let sent = self
            .manager
            .send_draft(&live.id, folder_id, conversation_id, draft, true)
            .await;
        let admitted = matches!(sent, Ok(PromptSendOutcome::Admitted { .. }));
        if let Some(handed) = lock(&self.handed).get_mut(&conversation_id) {
            handed.sent = Some(sent);
        }
        if admitted {
            return None;
        }
        host.forget_first();
        Some(not_sent("the message wasn't admitted"))
    }

    // ── What ends with the agent ────────────────────────────────────────

    /// What still runs in the conversation and ends with its connection, by
    /// name.
    pub(crate) async fn at_work(&self, conversation_id: i32) -> Vec<String> {
        let Some((live, host)) = self.hosting(conversation_id).await else {
            return Vec::new();
        };
        let mut names = host.background_tasks();
        names.extend(self.ends_with(&live).await);
        names
    }

    /// The subagents Codeg runs for `live`'s conversation, remote control, and
    /// what it asks beside its turns: the background work isn't among it.
    pub(super) async fn ends_with(&self, live: &LiveConnection) -> Vec<String> {
        let (children, remote_control) = {
            let state = live.state.read().await;
            let remote_control = match hosted::of(&live.id) {
                Some(hosted) => hosted.remote_controlled(),
                // One that started with the session was handed to nobody.
                None => state
                    .remote_control
                    .as_ref()
                    .is_some_and(|remote_control| !remote_control.at_startup),
            };
            (state.delegated_children.clone(), remote_control)
        };
        let mut names = Vec::new();
        for child in &children {
            let Some(child) = self.manager.live_connection(child).await else {
                continue;
            };
            let row = match child.conversation_id {
                Some(id) => self.row(id).await.ok(),
                None => None,
            };
            let title = row.and_then(|row| row.title);
            let kind = child.state.read().await.agent_type;
            names.push(
                title
                    .filter(|title| !title.trim().is_empty())
                    .unwrap_or_else(|| kind.to_string()),
            );
        }
        if remote_control {
            names.push(REMOTE_CONTROL.to_owned());
        }
        // What is asked before a session opens leaves nothing behind.
        if let Some(host) = session_host::of(&live.id).filter(|host| host.is_open()) {
            names.extend(host.shell().read_transcript(|transcript| {
                let requests = transcript.open_requests().iter();
                requests
                    .filter(|request| !ends_with_its_turn(request))
                    .map(asked)
                    .collect::<Vec<_>>()
            }));
        }
        names
    }

    /// The last item of the session the conversation was on, as its agent saved
    /// it.
    pub(super) async fn last_saved(&self, conversation_id: i32) -> Option<ItemId> {
        let items = conversation_items(&self.db, &self.data_dir, conversation_id).await;
        // A divider the session went on behind doesn't end it.
        let is_start = |item: &Item| {
            matches!(&item.body, ItemBody::SegmentBoundary { method, .. } if method.opens_segment())
        };
        items
            .into_iter()
            .rev()
            .take_while(|item| !is_start(item))
            .find(|item| {
                !matches!(
                    item.body,
                    ItemBody::SegmentBoundary { .. } | ItemBody::Notice { .. }
                )
            })
            .map(|item| item.id)
    }
}

/// What `request` asks, in a line.
fn asked(request: &Request) -> String {
    let text = match &request.payload {
        RequestPayload::Approval { title, .. } => title.as_str(),
        RequestPayload::Question { questions } => questions
            .first()
            .map_or("", |question| question.question.as_str()),
        RequestPayload::Form { message, .. } | RequestPayload::Url { message, .. } => {
            message.as_str()
        }
        _ => "",
    };
    match text.trim() {
        "" => QUESTION.to_owned(),
        text => text.to_owned(),
    }
}

/// Whether a session in `mode` that does `does` without asking is what was agreed
/// to. Where nobody can tell what it does, the mode has to be the one that was
/// asked for, or the user said that any will do.
fn is_agreed(
    mode: Option<&str>,
    does: Option<PermissionLevel>,
    start: &SwitchStart,
    may: PermissionLevel,
) -> bool {
    match does {
        Some(does) => does <= may,
        None => start.unlisted_ok || (mode.is_some() && mode == start.mode.as_deref()),
    }
}

/// Whether the connection's first session opens. What the user is asked before
/// may take any time.
async fn opens(host: &SessionHost) -> bool {
    let mut until = Instant::now() + START_WAIT;
    while !host.is_open() && host.shell().close_cause().is_none() && !host.has_ended() {
        if host.asks_first() {
            until = Instant::now() + START_WAIT;
        }
        if Instant::now() >= until {
            break;
        }
        tokio::time::sleep(POLL).await;
    }
    if !host.is_open() && host.shell().close_cause().is_some() {
        // Why comes with its end.
        let _ = tokio::time::timeout(CLOSE_WAIT, host.ended()).await;
    }
    host.is_open()
}

fn said_by(failure: &StartFailure) -> Option<String> {
    let failure = failure.lock().unwrap_or_else(PoisonError::into_inner);
    failure.as_ref().map(|failure| failure.message.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mode_is_agreed_to_when_it_does_no_more_than_it_may() {
        use PermissionLevel::{Ask, Auto, Edits, Full};
        let agreed = |mode, does, wanted: Option<&str>| {
            let start = SwitchStart {
                mode: wanted.map(str::to_owned),
                ..SwitchStart::default()
            };
            is_agreed(mode, does, &start, Edits)
        };
        assert!(agreed(Some("plan"), Some(Ask), None));
        assert!(agreed(Some("edits"), Some(Edits), Some("edits")));
        assert!(!agreed(Some("auto"), Some(Auto), Some("edits")));
        // An option beside the mode has it ask nothing.
        assert!(!agreed(Some("edits"), Some(Full), Some("edits")));
        // Nobody can tell what it does, or it doesn't say which one it is in.
        assert!(agreed(Some("build"), None, Some("build")));
        assert!(!agreed(Some("build"), None, None));
        assert!(!agreed(None, None, None));
        assert!(!agreed(None, None, Some("plan")));

        let any = SwitchStart {
            mode: Some("plan".to_owned()),
            unlisted_ok: true,
            ..SwitchStart::default()
        };
        assert!(is_agreed(Some("build"), None, &any, Ask));
        assert!(!is_agreed(Some("edits"), Some(Edits), &any, Ask));
    }
}
