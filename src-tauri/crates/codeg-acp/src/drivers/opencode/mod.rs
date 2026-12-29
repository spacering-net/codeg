//! OpenCode driver: `opencode serve`, over HTTP and its event stream.
//!
//! One server per connection ([`server`]). What it says comes to the session in
//! one order ([`events`]), what the driver wants goes through [`OpenCodeApi`]
//! ([`client`]), and both are spelled in [`types`].
//!
//! The session ([`session`]) has one actor, which takes
//! [`Inbound`](events::Inbound) in order. For an event it does this under the
//! session's lock:
//!
//! 1. [`turn`]: an execution's start or end, a message's delivery;
//! 2. [`items`]: the [`Projector`](items::Projector), which holds the session's
//!    requests ([`requests`]) and background work ([`background`]) too;
//! 3. what is the session's own: title, options ([`options`]), commands
//!    ([`commands`]), context usage, retries, the goal ([`goal`]).
//!
//! It delivers what came of that after releasing the lock, the turn's end last,
//! and wakes the calls that wait for the state to change: what a call to
//! OpenCode leads to is learned from its events, not from its answer.
//!
//! - **Opening** ([`open`]). The stream is read before the session is created or looked up;
//!   the MCP servers are added to its folder, the instructions are set, and
//!   what the session stands at ([`events::standing`]) is told to the projector.
//!   Once the folder's plugins are loaded, [`keeps_snapshots`] says whether a
//!   rewind can bring files back. A folder that was shut down
//!   (`location.shutdown`) gets its MCP servers again.
//! - **Sending** ([`send`]). What a message says is read by [`prompt`] and
//!   [`commands`]; it has an op at [`turn`] from before it goes out until its
//!   turn is over.
//! - **A rewind** ([`rewind`]) is staged, then committed. The next prompt would
//!   commit one that was left staged, so OpenCode is asked before each: one of
//!   Codeg's is cleared; any other is shown, and nothing is sent until it is
//!   decided.
//! - **A fork** is a session of its own on the same server, with a projector of
//!   its own.
//! - **One-shot sessions** are none of OpenCode's ([`one_shot`]).
//! - **Closing** interrupts what runs and waits for its end before the server is
//!   stopped ([`server`] says why).
//! - **After Codeg was cut off** ([`elsewhere`]) the user's own OpenCode may have
//!   gone on with the session.
//! - **Messages written outside Codeg** are noticed without a server ([`store`]).
//! - **An automation** runs in one of the user's servers, whichever that is, so
//!   its turn may be one of another conversation's session. That one shows it as
//!   it does what was written outside Codeg; what it asks is declined
//!   ([`items`]).

pub mod background;
pub mod client;
pub mod commands;
mod elsewhere;
pub mod events;
pub mod goal;
pub mod items;
pub mod limits;
pub mod one_shot;
mod open;
pub mod options;
pub mod prompt;
pub mod requests;
pub mod rewind;
#[cfg(any(test, feature = "test-utils"))]
pub mod scripted;
mod send;
pub mod server;
pub mod session;
pub mod store;
#[cfg(test)]
mod tests;
pub mod turn;
pub mod types;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use codeg_protocol::agent::{
    DispatchOutcome, Failure, GoalAction, ItemId, OptionValue, RequestAnswer, RequestId,
    ResolvedLaunch, SessionCapabilities, SetterOutcome, SteerOutcome,
};
use codeg_protocol::models::agent::AgentType;
use tokio::sync::watch;

pub use self::client::OpenCodeApi;
use self::client::{ApiResult, ErrorTag};
use self::items::{row_of, Out};
use self::open::{failed, request_failure, Found, Target, LOOK_AGAIN};
pub(crate) use self::open::{PLUGINS_WAIT, STILL_LOADING};
use self::options::Change;
use self::requests::NotTaken;
use self::send::failure_of;
use self::server::{ProcessStarter, ServerHandle, ServerStarter};
use self::session::{lock, outs, read_rows, turn_effects, Effect, Ended, Shared, Task};
use self::turn::OpKind;
use self::types::{
    new_message_id, snapshots_enabled, Delivery, JobInfo, JobStatus, LocationRef, MessageQuery,
    Revert,
};
use crate::acp::opencode_source::Limit;
use crate::agents::catalog;
use crate::driver::process::ending;
use crate::driver::{
    AgentDriver, Compacting, Dispatch, DriverContext, DriverError, DriverFactory, Fence, Forked,
    Forking, Goals, Initialized, OpenSession, ResumeSession, Rewinding, SessionOpened, Steering,
    StopVerdict, TaskControl,
};

/// How long what runs may take to end as the connection closes. Then its server
/// is killed.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
/// How much of that stopping the background jobs may take.
const JOBS_WAIT: Duration = Duration::from_secs(2);

/// The capabilities this driver declares: the catalog's.
pub fn declared_caps() -> SessionCapabilities {
    catalog::static_caps(AgentType::OpenCode)
}

/// Whether OpenCode keeps snapshots of the folder `at`, without which a rewind
/// brings no file back: it does in a git repository, unless the configuration
/// says otherwise. Right only once the folder's plugins are loaded.
///
/// A few folders have none all the same: the user's home, the root of a disk,
/// and one that holds OpenCode's own data. There a staged rewind shows it
/// ([`OpenCodeApi::stage_revert`]).
pub async fn keeps_snapshots(api: &dyn OpenCodeApi, at: &LocationRef) -> ApiResult<bool> {
    if api.vcs(at).await?.provider.as_deref() != Some("git") {
        return Ok(false);
    }
    Ok(snapshots_enabled(&api.config(at).await?))
}

/// The OpenCode driver kind.
pub struct OpenCodeFactory {
    starter: Arc<dyn ServerStarter>,
}

impl OpenCodeFactory {
    pub fn new() -> Self {
        Self::with_starter(Arc::new(ProcessStarter))
    }

    /// A factory whose drivers get their servers from `starter`.
    pub fn with_starter(starter: Arc<dyn ServerStarter>) -> Self {
        Self { starter }
    }
}

impl Default for OpenCodeFactory {
    fn default() -> Self {
        Self::new()
    }
}

/// The factory to register.
pub fn factory() -> Arc<dyn DriverFactory> {
    Arc::new(OpenCodeFactory::new())
}

#[async_trait]
impl DriverFactory for OpenCodeFactory {
    fn declared(&self) -> SessionCapabilities {
        declared_caps()
    }

    async fn create(
        &self,
        fence: Fence,
        launch: ResolvedLaunch,
        ctx: DriverContext,
    ) -> Result<Arc<dyn AgentDriver>, DriverError> {
        Ok(Arc::new(OpenCodeDriver {
            fence,
            launch,
            ctx,
            starter: Arc::clone(&self.starter),
            live: watch::channel(None).0,
            started: Mutex::new(None),
            lifecycle: tokio::sync::Mutex::new(()),
            closed: AtomicBool::new(false),
        }))
    }
}

/// One OpenCode session (module docs).
pub struct OpenCodeDriver {
    fence: Fence,
    launch: ResolvedLaunch,
    ctx: DriverContext,
    starter: Arc<dyn ServerStarter>,
    /// The session, once it is open.
    live: watch::Sender<Option<Arc<Live>>>,
    /// The server started last. That of an opening that was dropped isn't
    /// `live`, and is the close's to stop.
    started: Mutex<Option<Arc<dyn ServerHandle>>>,
    /// Serializes opening, closing, forking and rewinding.
    lifecycle: tokio::sync::Mutex<()>,
    closed: AtomicBool,
}

/// A session and the server that runs it.
struct Live {
    shared: Arc<Shared>,
    /// How it was opened.
    open: OpenSession,
    /// The one provider the launch may use.
    limit: Option<Limit>,
    /// The folder Codeg's MCP servers were added to last; held while they are.
    mounted: tokio::sync::Mutex<Option<LocationRef>>,
    /// How the server ended, once everything that settled is told.
    ended: watch::Receiver<Option<Ended>>,
}

impl Live {
    /// The server gone by itself; never when Codeg closed it.
    async fn exited(&self) -> Failure {
        let mut ended = self.ended.clone();
        let failure = match ended.wait_for(Option::is_some).await {
            Ok(ended) => match &*ended {
                Some(Ended::ByItself(failure)) => Some(failure.clone()),
                _ => None,
            },
            Err(_) => None,
        };
        match failure {
            Some(failure) => failure,
            None => std::future::pending().await,
        }
    }

    /// The background jobs of the session and its sub-agents that run.
    async fn jobs(&self) -> Vec<String> {
        let running = |job: &&JobInfo| job.status == JobStatus::Running;
        let ids = |job: &JobInfo| job.id.clone();
        match self.shared.api.jobs(&self.shared.session()).await {
            Ok(jobs) => jobs.iter().filter(running).map(ids).collect(),
            // Experimental: what the events told of them, then.
            Err(_) => self.shared.lock().projector.background().running().map(ids).collect(),
        }
    }

    /// Stop every background job. The agent isn't told, which would start it
    /// again.
    async fn stop_jobs(&self) {
        for job in self.jobs().await {
            if let Err(error) = self.shared.api.cancel_job(&job, true).await {
                tracing::debug!(
                    target: "codeg_lib::drivers::opencode",
                    %error,
                    "OpenCode didn't stop a background job"
                );
            }
        }
    }

    /// Whether nothing runs: a session can't be cut in the middle of a turn.
    fn idle(&self) -> Result<(), DriverError> {
        let state = self.shared.lock();
        if state.one_shot {
            return Err(request_failure("There is no session, only a text"));
        }
        match state.turns.is_busy() {
            true => Err(request_failure("OpenCode is still working on this session")),
            false => Ok(()),
        }
    }

    /// The rewind that is staged now, whoever did that. One that isn't Codeg's
    /// is shown, and has taken the place of Codeg's.
    async fn staged(&self) -> Result<Option<Revert>, DriverError> {
        let shared = &self.shared;
        let session = shared.session();
        let info = shared.api.session(&session).await.map_err(failed)?;
        let others = |revert: &Revert| !rewind::is_ours(&session, &revert.message_id);
        if info.revert.as_ref().is_some_and(others) {
            rewind::forget(&session);
        }
        shared.update(|state| state.staged(info.revert.as_ref()).into_iter().collect());
        Ok(info.revert)
    }

    /// See to it that no rewind is staged ([`rewind`] says why): one of Codeg's
    /// is cleared, any other is an error. Whether one of Codeg's that nobody
    /// knew the outcome of turns out to be done.
    async fn unstage(&self) -> Result<bool, DriverError> {
        let (shared, api) = (&self.shared, self.shared.api.as_ref());
        let session = shared.session();
        if let Some(revert) = self.staged().await? {
            if !rewind::is_ours(&session, &revert.message_id) {
                return Err(request_failure(rewind::ELSEWHERE));
            }
            api.clear_revert(&session).await.map_err(failed)?;
            // What was still to come of it isn't taken for another client's.
            shared.read_so_far().await;
            rewind::forget(&session);
            shared.update(|state| {
                state.rewinding = None;
                state.staged(None).into_iter().collect()
            });
            return Ok(false);
        }
        let Some(message) = shared.lock().rewinding.clone() else {
            return Ok(false);
        };
        let rows = read_rows(api, &session).await.map_err(failed)?;
        let is_done = !rows.iter().any(|row| row.id == message);
        if !is_done {
            // It was undone: the same one staged again is another client's.
            rewind::forget(&session);
        }
        shared.update(|state| match is_done {
            true => state.rewound(&rows, &message),
            false => {
                state.rewinding = None;
                Vec::new()
            }
        });
        Ok(is_done)
    }

    /// See to it that the next message has a model to go to, and sets off nothing
    /// but itself: that no rewind is staged, and nothing the user stopped waits in
    /// the inbox.
    async fn make_way(&self) -> Result<(), DriverError> {
        self.settle_model().await?;
        self.unstage().await?;
        if self.shared.is_rid_of_stopped().await {
            return Ok(());
        }
        let why = "OpenCode still has a message that was stopped, and would answer it with the \
                   next one";
        Err(request_failure(why))
    }

    /// Interrupt what runs, wait for its end, and stop the server ([`server`]
    /// says why in this order).
    async fn close(&self) {
        let _ending = ending();
        let shared = &self.shared;
        shared.lock().closing = true;
        if tokio::time::timeout(CLOSE_WAIT, self.quiet()).await.is_err() {
            shared.server.kill();
        }
        shared.server.stop().await;
        shared.update(|state| state.settle(None));
        shared.silence();
    }

    /// Leave nothing running, and no session nobody said anything to.
    async fn quiet(&self) {
        let (shared, api) = (&self.shared, self.shared.api.as_ref());
        if shared.lock().one_shot {
            return;
        }
        shared.update(|state| turn_effects(state.turns.stop()).collect());
        // What is known to run comes first: nothing else may use up its time.
        let session = shared.session();
        let is_known = shared.lock().turns.is_stopping();
        if is_known {
            let _ = api.interrupt(&session).await;
        }
        let _ = tokio::time::timeout(JOBS_WAIT, self.stop_jobs()).await;
        shared.is_rid_of_stopped().await;
        loop {
            let running = match api.active_sessions().await {
                Ok(active) => active,
                // The events tell, then.
                Err(_) if shared.lock().turns.is_running() => vec![session.clone()],
                Err(_) => Vec::new(),
            };
            if running.is_empty() {
                break;
            }
            // The sub-agents' sessions, too, and those whose automations run
            // here: any of them would stay claimed. The first interrupt may have
            // failed, and one that is stopping isn't stopped twice.
            for id in &running {
                let _ = api.interrupt(id).await;
            }
            tokio::time::sleep(LOOK_AGAIN).await;
        }
        shared.read_so_far().await;
        if shared.lock().fresh {
            let last = MessageQuery {
                limit: Some(1),
                ..MessageQuery::default()
            };
            let said = api.messages(&session, &last).await;
            if said.is_ok_and(|page| page.messages.is_empty()) {
                let _ = api.delete_session(&session).await;
            }
        }
    }
}

impl OpenCodeDriver {
    fn check(&self, fence: Fence) -> Result<(), DriverError> {
        if fence == self.fence {
            Ok(())
        } else {
            Err(DriverError::StaleFence {
                current: self.fence,
                got: fence,
            })
        }
    }

    /// The open session, for a call with `fence`.
    fn live(&self, fence: Fence) -> Result<Arc<Live>, DriverError> {
        self.check(fence)?;
        self.live.borrow().clone().ok_or(DriverError::Closed)
    }

    async fn open_target(
        &self,
        fence: Fence,
        open: OpenSession,
        target: Target,
    ) -> Result<SessionOpened, DriverError> {
        self.check(fence)?;
        let _lifecycle = self.lifecycle.lock().await;
        if self.closed.load(Ordering::Acquire) {
            return Err(DriverError::Closed);
        }
        if self.live.borrow().is_some() {
            return Err(request_failure("This driver already has a session open"));
        }
        self.open(open, target).await
    }
}

#[async_trait]
impl AgentDriver for OpenCodeDriver {
    async fn initialize(&self, fence: Fence) -> Result<Initialized, DriverError> {
        self.check(fence)?;
        // What there is to choose from is known once a session's folder is.
        Ok(Initialized {
            capabilities: declared_caps(),
            options: Vec::new(),
            version: None,
        })
    }

    async fn new_session(
        &self,
        fence: Fence,
        open: OpenSession,
    ) -> Result<SessionOpened, DriverError> {
        self.open_target(fence, open, Target::New).await
    }

    async fn load_session(
        &self,
        fence: Fence,
        resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError> {
        let target = Target::Existing {
            session: resume.session_id,
            replay: true,
        };
        self.open_target(fence, resume.open, target).await
    }

    async fn resume_session(
        &self,
        fence: Fence,
        resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError> {
        let target = Target::Existing {
            session: resume.session_id,
            replay: false,
        };
        self.open_target(fence, resume.open, target).await
    }

    async fn prompt(&self, fence: Fence, dispatch: Dispatch) -> DispatchOutcome {
        let live = match self.live(fence) {
            Ok(live) => live,
            Err(error) => {
                return DispatchOutcome::Rejected {
                    failure: failure_of(error),
                }
            }
        };
        match live.open.one_shot.clone() {
            Some(one_shot) => live.write(one_shot, dispatch).await,
            None => live.send(dispatch, OpKind::Prompt).await,
        }
    }

    async fn cancel(&self, fence: Fence) -> Result<(), DriverError> {
        self.live(fence)?.shared.halt().await.map_err(failed)
    }

    async fn cancel_all(&self, fence: Fence) -> Result<(), DriverError> {
        let live = self.live(fence)?;
        let halted = live.shared.halt().await;
        if live.open.one_shot.is_none() {
            live.stop_jobs().await;
        }
        halted.map_err(failed)
    }

    fn stop_verdict(&self, fence: Fence) -> StopVerdict {
        match self.live(fence) {
            Ok(live) if live.shared.lock().turns.is_stopping() => {
                match live.shared.answered_stop() {
                    // It is over once the execution has ended, not before.
                    true => StopVerdict::Wait,
                    false => StopVerdict::Restart,
                }
            }
            _ => StopVerdict::Settle,
        }
    }

    async fn set_option(
        &self,
        fence: Fence,
        id: &str,
        value: OptionValue,
    ) -> Result<SetterOutcome, DriverError> {
        let live = self.live(fence)?;
        let shared = &live.shared;
        let OptionValue::String(value) = value else {
            return Ok(SetterOutcome::NotExecuted);
        };
        let (session, change, one_shot) = {
            let state = shared.lock();
            let (catalog, limit) = (&state.catalog, live.limit.as_ref());
            let change = options::change(catalog, &state.selection, id, &value, limit);
            (state.session.clone(), change, state.one_shot)
        };
        let change = match change {
            None => return Ok(SetterOutcome::NotExecuted),
            Some(Err(message)) => return Ok(SetterOutcome::Refused { message }),
            Some(Ok(change)) => change,
        };
        let answer = match &change {
            _ if one_shot => Ok(()),
            Change::Model(model) => shared.api.select_model(&session, model).await,
            Change::Agent(agent) => shared.api.select_agent(&session, agent).await,
        };
        match answer {
            Err(error) if error.did_nothing() => {
                return Ok(SetterOutcome::Refused {
                    message: error.to_string(),
                })
            }
            answer => answer.map_err(failed)?,
        }
        shared.update(|state| {
            let mut selection = state.selection.clone();
            match change {
                Change::Model(model) => selection.model = Some(model),
                Change::Agent(agent) => selection.agent = Some(agent),
            }
            state.select(selection)
        });
        Ok(SetterOutcome::Confirmed {
            current: OptionValue::String(value),
        })
    }

    async fn respond(
        &self,
        fence: Fence,
        request_id: &RequestId,
        answer: RequestAnswer,
    ) -> Result<(), DriverError> {
        let live = self.live(fence)?;
        let shared = &live.shared;
        let mut answered = Ok(());
        let mut replies = Vec::new();
        shared.update(|state| match state.projector.answer(request_id, &answer) {
            Ok(found) => {
                let mut effects = Vec::new();
                for out in found {
                    match out {
                        Out::Reply(reply) => replies.push(reply),
                        out => effects.push(Effect::Out(out)),
                    }
                }
                effects
            }
            Err(NotTaken { error, again }) => {
                answered = Err(error);
                outs(again).collect()
            }
        });
        answered?;
        for reply in replies {
            let Err(error) = reply.send(shared.api.as_ref()).await else {
                continue;
            };
            shared.update(|state| outs(state.projector.undelivered(request_id, &error)).collect());
            return Err(match error.tag() {
                Some(
                    ErrorTag::PermissionNotFound
                    | ErrorTag::FormNotFound
                    | ErrorTag::FormAlreadySettled,
                ) => DriverError::UnknownRequest(request_id.clone()),
                _ => failed(error),
            });
        }
        Ok(())
    }

    async fn close(&self, fence: Fence) -> Result<(), DriverError> {
        self.check(fence)?;
        let _lifecycle = self.lifecycle.lock().await;
        self.closed.store(true, Ordering::Release);
        let live = self.live.send_replace(None);
        let started = lock(&self.started).take();
        match (live, started) {
            (Some(live), _) => live.close().await,
            (None, Some(server)) => server.stop().await,
            (None, None) => {}
        }
        Ok(())
    }

    async fn went_on_since(
        &self,
        fence: Fence,
        since: DateTime<Utc>,
    ) -> Result<bool, DriverError> {
        let live = self.live(fence)?;
        let session = live.shared.session();
        elsewhere::went_on_since(live.shared.api.as_ref(), &session, since).await
    }

    async fn exited(&self, fence: Fence) -> Failure {
        if fence != self.fence {
            return std::future::pending().await;
        }
        let mut opened = self.live.subscribe();
        loop {
            let live = opened.borrow_and_update().clone();
            let gone = async {
                match &live {
                    Some(live) => live.exited().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                // Opened, or closed.
                Ok(()) = opened.changed() => {}
                failure = gone => return failure,
            }
        }
    }

    async fn set_title(&self, fence: Fence, title: &str) -> Result<(), DriverError> {
        let live = self.live(fence)?;
        let session = {
            let mut state = live.shared.lock();
            if state.one_shot {
                return Ok(());
            }
            // The event that says so is no news.
            state.title = Some(title.to_owned());
            state.session.clone()
        };
        let api = &live.shared.api;
        api.rename_session(&session, title).await.map_err(failed)
    }

    fn steering(&self) -> Option<&dyn Steering> {
        Some(self)
    }

    fn forking(&self) -> Option<&dyn Forking> {
        Some(self)
    }

    fn rewinding(&self) -> Option<&dyn Rewinding> {
        Some(self)
    }

    fn compacting(&self) -> Option<&dyn Compacting> {
        Some(self)
    }

    fn task_control(&self) -> Option<&dyn TaskControl> {
        Some(self)
    }

    fn goals(&self) -> Option<&dyn Goals> {
        Some(self)
    }
}

#[async_trait]
impl Steering for OpenCodeDriver {
    async fn steer(&self, fence: Fence, dispatch: Dispatch) -> Result<SteerOutcome, DriverError> {
        self.live(fence)?.steer(dispatch).await
    }
}

#[async_trait]
impl Forking for OpenCodeDriver {
    async fn fork(&self, fence: Fence, at: Option<ItemId>) -> Result<Forked, DriverError> {
        let _lifecycle = self.lifecycle.lock().await;
        let live = self.live(fence)?;
        live.idle()?;
        live.unstage().await?;
        let (shared, api) = (&live.shared, live.shared.api.as_ref());
        let session = shared.session();
        let before = match &at {
            None => None,
            Some(item) => {
                let rows = read_rows(api, &session).await.map_err(failed)?;
                let at = row_of(&rows, &live.open.segment, &session, item)
                    .or_else(|| shared.lock().goal.row_of(&rows, item))
                    .ok_or_else(|| request_failure("OpenCode doesn't have this message"))?;
                let joined = |id: &str| shared.lock().turns.has_joined(id);
                rewind::after_turn(&rows, at, joined).map(str::to_owned)
            }
        };
        let forked = api.fork_session(&session, before.as_deref()).await;
        let info = forked.map_err(failed)?;
        let (id, at) = (info.id.clone(), info.location.clone());
        shared.server.follow(&id, &at);
        let found = match Found::read(api, info).await {
            Ok(found) => found,
            Err(error) => {
                shared.server.unfollow(&id);
                let _ = api.delete_session(&id).await;
                return Err(failed(error));
            }
        };
        // They were the other session's, which nobody reads from here on.
        live.stop_jobs().await;
        shared.server.unfollow(&session);
        shared.update(|state| {
            let chosen = (state.catalog.clone(), state.selection.clone());
            let mut effects = state.replace(found.state(self, &live.open, chosen));
            effects.extend(state.opened(&found.standing, &found.rows, found.goal));
            effects
        });
        Ok(Forked { session_id: id })
    }
}

#[async_trait]
impl Rewinding for OpenCodeDriver {
    async fn rewind(
        &self,
        fence: Fence,
        before: ItemId,
        restore_files: bool,
    ) -> Result<(), DriverError> {
        let _lifecycle = self.lifecycle.lock().await;
        let live = self.live(fence)?;
        live.idle()?;
        live.unstage().await?;
        let (shared, api) = (&live.shared, live.shared.api.as_ref());
        let session = shared.session();
        let rows = read_rows(api, &session).await.map_err(failed)?;
        let at = row_of(&rows, &live.open.segment, &session, &before)
            .filter(|at| rows[*at].is_user())
            .ok_or(DriverError::NotRecorded)?;
        let message = rows[at].id.as_str();

        rewind::note(&session, message);
        shared.lock().rewinding = Some(message.to_owned());
        let lost = match api.stage_revert(&session, message, restore_files).await {
            Ok(_) => None,
            Err(error) if error.did_nothing() => {
                rewind::forget(&session);
                shared.lock().rewinding = None;
                return Err(match error.tag() {
                    Some(ErrorTag::MessageNotFound) => DriverError::NotRecorded,
                    _ => failed(error),
                });
            }
            // It may be staged all the same.
            Err(error) => Some(error),
        };
        // A commit takes whatever is staged, and that may be another client's by
        // now.
        let revert = match (live.staged().await?, lost) {
            (Some(revert), _) if revert.message_id == message => revert,
            (Some(_), _) => return Err(request_failure(rewind::ELSEWHERE)),
            (None, Some(error)) => return Err(failed(error)),
            (None, None) => {
                let undone = "The rewind was undone in another OpenCode window";
                return match live.unstage().await? {
                    true => Ok(()),
                    false => Err(request_failure(undone)),
                };
            }
        };
        if restore_files && revert.snapshot.is_none() {
            live.unstage().await?;
            let why = "OpenCode keeps no earlier versions of the files in this folder, so they \
                       can't be brought back";
            return Err(request_failure(why));
        }
        if let Err(error) = api.commit_revert(&session).await {
            // It may be done all the same.
            return match live.unstage().await? {
                true => Ok(()),
                false => Err(failed(error)),
            };
        }
        shared.update(|state| state.rewound(&rows[..at], message));
        Ok(())
    }
}

#[async_trait]
impl Compacting for OpenCodeDriver {
    async fn compact(&self, fence: Fence) -> Result<(), DriverError> {
        let live = self.live(fence)?;
        live.make_way().await?;
        let (api, session) = (&live.shared.api, live.shared.session());
        let asked = api.compact(&session, &new_message_id(), Delivery::Steer).await;
        asked.map(|_| ()).map_err(failed)
    }
}

#[async_trait]
impl TaskControl for OpenCodeDriver {
    async fn stop_task(&self, fence: Fence, task_id: &str) -> Result<bool, DriverError> {
        let live = self.live(fence)?;
        if !live.jobs().await.iter().any(|job| job == task_id) {
            return Ok(false);
        }
        let stopped = live.shared.api.cancel_job(task_id, true).await;
        stopped.map(|()| true).map_err(failed)
    }
}

#[async_trait]
impl Goals for OpenCodeDriver {
    async fn goal(&self, fence: Fence, action: GoalAction) -> Result<(), DriverError> {
        let live = self.live(fence)?;
        let changed = match action {
            GoalAction::Resume => live.resume_goal().await,
            GoalAction::Pause | GoalAction::Clear => {
                let (api, session) = (&live.shared.api, live.shared.session());
                let changed = api.command(&session, &goal::command(action)).await;
                changed.map_err(failed)
            }
        };
        // The event tells of the change; it is only made sure of.
        live.shared.update(|_| vec![Effect::Task(Task::ReadGoal)]);
        changed
    }
}
