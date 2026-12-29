//! ZCode driver: the app-server of the user's own ZCode app, JSON lines over
//! stdio (`zcode app-server --stdio`; runtime 0.18.4, app 4.2.1, or later).
//!
//! Conversations with the same launch share a server ([`pool`]). The driver has a
//! lease on one, asks through [`ZCodeApi`] and hears [`Inbound`]
//! ([`transport`]); both are spelled in [`types`]. What a conversation is stands
//! in its rows and its state, and nowhere else: an answer to a command says at
//! most that ZCode has it.
//!
//! The session has one actor, which takes [`Inbound`] in order. For a
//! frame it does this under the session's lock:
//!
//! 1. [`rows`]: the frame goes to the [`Rows`](rows::Rows) of its conversation,
//!    the session's own or a sub-agent's, which say what is new, or what is to be
//!    read first;
//! 2. for each of the news, in order: [`turn`], for where a turn begins, a
//!    message is taken up and a turn ends; [`items`], the
//!    [`Projector`](items::Projector), which holds the session's requests
//!    ([`requests`]) and background work ([`background`]) too; and, when the state
//!    changed, what is the session's own: title, options ([`options`]), context
//!    usage, retries, whether a goal runs ([`goal`]);
//! 3. for [`News::CutOutOfSight`](rows::News::CutOutOfSight), the last there is:
//!    the connection ends, as when the process is gone.
//!
//! It delivers what came of that after releasing the lock, a turn's end after
//! its items, and wakes the calls that wait for something to change.
//!
//! - **Opening** ([`open`]). A session is created, or
//!   [resumed](ZCodeApi::resume_session) with the MCP servers of this connection
//!   ([`mcp`]), before it is followed: following alone would open it without them.
//!   Its first news are what it is at: a turn that runs, what it asks, its
//!   background work.
//! - **Sub-agents.** [`News::Subagent`](rows::News::Subagent) has the driver
//!   follow another conversation. It ends that once that one's turn is over and
//!   the one above lists it as running no more.
//! - **Sending** ([`send`]). The message, read by [`prompt`] and [`commands`], is
//!   [claimed](items::Projector::claim) and [booked](turn::Turns::goes_out), then
//!   sent: its row may come before the answer.
//! - **Stopping** ([`stop`]), and what no row tells the end of.
//! - **Forks and rewinds** ([`cut`]). A fork is a session of its own, which has a
//!   lease, `Rows` and a projector of its own: it opens like any other, and only
//!   then is the first one closed. A rewind is over when its rows are gone
//!   ([`News::Removed`](rows::News::Removed)).
//! - **Somebody else's rewind** may go back further than the rows there are. Then
//!   nobody knows where the cut is, and what is shown can't be mended: the driver
//!   ends the connection, and when it opens again the whole history is read, with
//!   what other agents said in it. `thread.reset`, which would drop that, is never
//!   sent. What another ZCode process does to the session no server of Codeg's
//!   hears: it is seen in ZCode's database ([`store`]), before the next message.
//! - **One-shot sessions** ([`one_shot`]) have a session only for the models it
//!   offers. Nothing is said in it, so ZCode never saves it.
//! - **Closing** ends the session on the server and lets go of the lease, both
//!   within one limit. ZCode ends whatever goes on in the session first, and says
//!   nothing of it any more: the driver settles its own turns and items. The same
//!   when the process is gone ([`Inbound::Exited`]). When ZCode doesn't say that
//!   the session is closed, the process has to go, which it does with its last
//!   lease. While others have one, ZCode gets more time, and then closing fails: the
//!   session may still be written to.
//!
//! ZCode asks nobody whether a folder is to be trusted when Codeg opens a session
//! there, so there is nothing to answer for the user either.

pub mod account;
pub mod background;
mod client;
pub mod commands;
mod credentials;
mod cut;
pub mod goal;
pub mod items;
mod launch;
pub mod limits;
mod mcp;
pub mod one_shot;
mod open;
pub mod options;
mod plans;
pub mod pool;
pub mod prompt;
pub mod requests;
pub mod rows;
#[cfg(any(test, feature = "test-utils"))]
pub mod scripted;
mod send;
mod session;
mod stop;
pub mod store;
#[cfg(test)]
mod tests;
mod tokens;
pub mod transport;
pub mod turn;
pub mod types;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use codeg_protocol::agent::{
    DispatchOutcome, Failure, GoalAction, ItemId, OptionValue, RequestAnswer, RequestId,
    ResolvedLaunch, SessionCapabilities, SetterOutcome, SteerOutcome,
};
use codeg_protocol::models::agent::AgentType;
use tokio::sync::watch;

use self::items::Out;
use self::open::Target;
use self::pool::{Hold, ProcessPool, ServerPool};
use self::requests::NotTaken;
use self::session::{
    failed, failure_of, outs, request_failure, transport_failure, turn_effects, Effect, Ended,
    Shared,
};
use self::transport::ApiError;
pub use self::transport::{Inbound, ZCodeApi};
use self::turn::OpKind;
use self::types::{new_command_id, Command};
use crate::agents::catalog;
use crate::driver::{
    AgentDriver, CommandLine, Compacting, Dispatch, DriverContext, DriverError, DriverFactory,
    Fence, Forked, Forking, Goals, Initialized, OpenSession, ResumeSession, Rewinding,
    SessionOpened, Steering, StopVerdict, TaskControl,
};

/// How long ZCode may take to end what goes on in a session that closes, before its
/// process has to go.
const CLOSE_WAIT: Duration = Duration::from_secs(4);
/// How much longer when it can't go, as others are on it: a computer that is busy
/// takes its time, and a close that fails ends the connection. In all it stays below
/// the 15 s that opening the conversation again waits for this one.
const SHARED_CLOSE_WAIT: Duration = Duration::from_secs(8);
/// How long a text that is written may take to be given up then.
const STOP_WAIT: Duration = Duration::from_secs(1);

/// The capabilities this driver declares: the catalog's.
pub fn declared_caps() -> SessionCapabilities {
    catalog::static_caps(AgentType::ZCode)
}

/// The ZCode driver kind.
pub struct ZCodeFactory {
    pool: Arc<dyn ServerPool>,
    /// Where Codeg's records of the conversations are that it had with ZCode through
    /// a bridge.
    records: Option<PathBuf>,
}

impl ZCodeFactory {
    /// A factory whose drivers get their servers from `pool`.
    pub fn new(pool: Arc<dyn ServerPool>) -> Self {
        Self {
            pool,
            records: None,
        }
    }

    fn driver(&self, fence: Fence, launch: ResolvedLaunch, ctx: DriverContext) -> ZCodeDriver {
        ZCodeDriver {
            fence,
            launch,
            ctx,
            pool: Arc::clone(&self.pool),
            records: self.records.clone(),
            stands_in: AtomicBool::new(false),
            live: watch::channel(None).0,
            lifecycle: tokio::sync::Mutex::new(()),
            closed: AtomicBool::new(false),
        }
    }
}

/// The factory to register, with the one pool of the process.
pub fn factory() -> Arc<dyn DriverFactory> {
    Arc::new(ZCodeFactory {
        pool: Arc::new(ProcessPool::default()),
        records: Some(codeg_base::paths::codeg_acp_transcripts_root()),
    })
}

#[async_trait]
impl DriverFactory for ZCodeFactory {
    fn declared(&self) -> SessionCapabilities {
        declared_caps()
    }

    async fn create(
        &self,
        fence: Fence,
        launch: ResolvedLaunch,
        ctx: DriverContext,
    ) -> Result<Arc<dyn AgentDriver>, DriverError> {
        Ok(Arc::new(self.driver(fence, launch, ctx)))
    }

    /// It needs the tables a server does: they say what to sign in to.
    async fn command_line(
        &self,
        launch: &ResolvedLaunch,
    ) -> Result<Option<CommandLine>, DriverError> {
        let prepared = launch::prepare(launch, &launch::default_files_root()).await;
        let prepared = prepared.map_err(request_failure)?;
        Ok(Some(CommandLine {
            spec: prepared.bare,
            files: Box::new(prepared.files),
        }))
    }
}

/// One ZCode session (module docs).
pub struct ZCodeDriver {
    fence: Fence,
    launch: ResolvedLaunch,
    ctx: DriverContext,
    pool: Arc<dyn ServerPool>,
    /// As in [`ZCodeFactory`].
    records: Option<PathBuf>,
    /// Whether the session is an empty one, in the place of a conversation that ZCode
    /// doesn't have ([`open`]).
    stands_in: AtomicBool,
    /// The session, once it is open.
    live: watch::Sender<Option<Arc<Live>>>,
    /// Serializes opening, closing, forking and rewinding.
    lifecycle: tokio::sync::Mutex<()>,
    closed: AtomicBool,
}

/// A session and its place on a server.
struct Live {
    shared: Arc<Shared>,
    /// Dropped with an opening nobody waits for any more, it lets go, too.
    hold: Arc<dyn Hold>,
    /// How it was opened.
    open: OpenSession,
    /// How the connection ended, once everything it settled is told.
    ended: watch::Receiver<Option<Ended>>,
}

impl Live {
    /// The connection over by itself; never when Codeg closed it.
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

    /// End the session, with all that goes on in it, and let go of the server. An
    /// error when ZCode may go on with it all the same.
    async fn close(&self) -> Result<(), DriverError> {
        let shared = &self.shared;
        shared.update(|state| {
            state.closing = true;
            turn_effects(state.turns.stop()).collect()
        });
        if shared.lock().one_shot {
            // Whoever writes the text gives it up now.
            shared.wait_until(STOP_WAIT, |state| !state.turns.is_busy()).await;
        }
        let mut closed = shared.api.close_session(&shared.session);
        let mut answer = tokio::time::timeout(CLOSE_WAIT, &mut closed).await;
        if answer.is_err() && !self.hold.reserve() {
            answer = tokio::time::timeout(SHARED_CLOSE_WAIT, closed).await;
        }
        let why = match answer {
            Ok(Ok(()) | Err(ApiError::NotSent(_))) => None,
            Ok(Err(error)) => Some(error.to_string()),
            Err(_) => Some("it did not answer in time".to_owned()),
        };
        // The last one on a server ends that, and all that is on it.
        let goes_on = why.is_some() && !self.hold.reserve();
        self.hold.release().await;
        shared.update(|state| state.settle(None));
        shared.silence();
        match why {
            Some(why) if goes_on => {
                let what = "ZCode didn't close the session, and may still work on it";
                Err(DriverError::failed(transport_failure(format!("{what}: {why}"))))
            }
            _ => Ok(()),
        }
    }
}

impl ZCodeDriver {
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

    /// The same, for a call about the conversation itself.
    fn conversation(&self, fence: Fence) -> Result<Arc<Live>, DriverError> {
        let live = self.live(fence)?;
        match self.stands_in.load(Ordering::Acquire) {
            true => Err(open::only_recorded()),
            false => Ok(live),
        }
    }

    async fn open_first(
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
        let (opened, live) = self.open(open, target).await?;
        self.live.send_replace(Some(live));
        Ok(opened)
    }
}

#[async_trait]
impl AgentDriver for ZCodeDriver {
    async fn initialize(&self, fence: Fence) -> Result<Initialized, DriverError> {
        self.check(fence)?;
        // What there is to choose from is known once a session is open.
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
        self.open_first(fence, open, Target::New).await
    }

    /// The parser has the history: nothing is said again.
    async fn load_session(
        &self,
        fence: Fence,
        resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError> {
        self.resume_session(fence, resume).await
    }

    async fn resume_session(
        &self,
        fence: Fence,
        resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError> {
        let session_id = resume.session_id;
        if !self.is_only_recorded(&session_id).await {
            return self.open_first(fence, resume.open, Target::Existing(session_id)).await;
        }
        let opened = self.open_first(fence, resume.open, Target::New).await?;
        self.stands_in.store(true, Ordering::Release);
        Ok(SessionOpened {
            session_id,
            ..opened
        })
    }

    async fn prompt(&self, fence: Fence, dispatch: Dispatch) -> DispatchOutcome {
        let live = match self.conversation(fence) {
            Ok(live) => live,
            Err(error) => {
                return DispatchOutcome::Rejected {
                    failure: failure_of(error),
                }
            }
        };
        match live.open.one_shot.clone() {
            Some(one_shot) => live.shared.write(one_shot, dispatch),
            None => live.shared.send(dispatch, OpKind::Prompt).await,
        }
    }

    async fn cancel(&self, fence: Fence) -> Result<(), DriverError> {
        self.live(fence)?.shared.halt().await.map_err(failed)
    }

    async fn cancel_all(&self, fence: Fence) -> Result<(), DriverError> {
        self.live(fence)?.shared.halt_all().await.map_err(failed)
    }

    fn stop_verdict(&self, fence: Fence) -> StopVerdict {
        let Ok(live) = self.live(fence) else {
            return StopVerdict::Settle;
        };
        if !live.shared.lock().turns.is_stopping() {
            return StopVerdict::Settle;
        }
        // It is over once the rows say so. A server that others are on isn't ended.
        match live.shared.stop_answered.load(Ordering::Acquire) || !live.hold.reserve() {
            true => StopVerdict::Wait,
            false => StopVerdict::Restart,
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
        let change = {
            let state = shared.lock();
            options::change(&state.catalog, &state.state().config, id, &value)
        };
        let wanted = match change {
            None => return Ok(SetterOutcome::NotExecuted),
            Some(Err(message)) => return Ok(SetterOutcome::Refused { message }),
            Some(Ok(wanted)) => wanted,
        };
        let answer = shared.switch(&wanted).await;
        if let Err(error) = &answer {
            if error.did_nothing() {
                let message = error.to_string();
                return Ok(SetterOutcome::Refused { message });
            }
        }
        if shared.is_switched(&wanted).await {
            return Ok(SetterOutcome::Confirmed {
                current: OptionValue::String(value),
            });
        }
        // The state says so when it holds.
        answer.map(|()| SetterOutcome::Accepted).map_err(failed)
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
            if let Err(error) = reply.send(shared.api.as_ref(), &shared.session).await {
                shared.update(|state| {
                    outs(state.projector.undelivered(request_id)).collect()
                });
                return Err(failed(error));
            }
        }
        let (shared, request_id) = (Arc::clone(shared), request_id.clone());
        tokio::spawn(async move { shared.answered(&request_id).await });
        Ok(())
    }

    async fn close(&self, fence: Fence) -> Result<(), DriverError> {
        self.check(fence)?;
        let _lifecycle = self.lifecycle.lock().await;
        self.closed.store(true, Ordering::Release);
        match self.live.send_replace(None) {
            Some(live) => live.close().await,
            None => Ok(()),
        }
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
                // Opened, forked, or closed.
                Ok(()) = opened.changed() => {}
                failure = gone => return failure,
            }
        }
    }

    async fn set_title(&self, fence: Fence, title: &str) -> Result<(), DriverError> {
        let live = self.live(fence)?;
        let shared = &live.shared;
        {
            let mut state = shared.lock();
            if state.one_shot {
                return Ok(());
            }
            // The state that says so is no news.
            state.title = Some(title.to_owned());
        }
        let rename = Command::RenameSession {
            title: title.to_owned(),
        };
        let session = Some(shared.session.as_str());
        let renamed = shared.api.command(session, &new_command_id(), &rename, None).await;
        renamed.map(|_| ()).map_err(failed)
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
impl Steering for ZCodeDriver {
    async fn steer(&self, fence: Fence, dispatch: Dispatch) -> Result<SteerOutcome, DriverError> {
        self.live(fence)?.shared.steer(dispatch).await
    }
}

#[async_trait]
impl Forking for ZCodeDriver {
    async fn fork(&self, fence: Fence, at: Option<ItemId>) -> Result<Forked, DriverError> {
        let _lifecycle = self.lifecycle.lock().await;
        let live = self.conversation(fence)?;
        let shared = &live.shared;
        shared.lock().can_be_cut()?;
        let session_id = shared.fork(at.as_ref()).await?;
        let mut open = live.open.clone();
        {
            let state = shared.lock();
            open.initial_options = options::kept(&state.state().config);
            if state.instructions.is_empty() {
                // They are in what was said before.
                open.instructions = None;
            }
        }
        let (_, fork) = self.open(open, Target::Existing(session_id.clone())).await?;
        self.live.send_replace(Some(fork));
        if let Err(error) = live.close().await {
            // Nobody goes on with it here.
            tracing::warn!(
                target: "codeg_lib::drivers::zcode",
                %error,
                "the session a fork was made of is still open at ZCode"
            );
        }
        Ok(Forked { session_id })
    }
}

#[async_trait]
impl Rewinding for ZCodeDriver {
    async fn rewind(
        &self,
        fence: Fence,
        before: ItemId,
        restore_files: bool,
    ) -> Result<(), DriverError> {
        let _lifecycle = self.lifecycle.lock().await;
        let live = self.conversation(fence)?;
        live.shared.lock().can_be_cut()?;
        live.shared.rewind(&before, restore_files).await
    }
}

#[async_trait]
impl Compacting for ZCodeDriver {
    async fn compact(&self, fence: Fence) -> Result<(), DriverError> {
        self.conversation(fence)?.shared.compact().await
    }
}

#[async_trait]
impl TaskControl for ZCodeDriver {
    async fn stop_task(&self, fence: Fence, task_id: &str) -> Result<bool, DriverError> {
        self.live(fence)?.shared.stop_work(Some(task_id)).await.map_err(failed)
    }
}

#[async_trait]
impl Goals for ZCodeDriver {
    async fn goal(&self, fence: Fence, action: GoalAction) -> Result<(), DriverError> {
        let live = self.live(fence)?;
        match action {
            GoalAction::Pause => live.shared.pause_goal().await.map_err(failed),
            GoalAction::Resume => live.shared.resume_goal().await,
            GoalAction::Clear => live.shared.clear_goal().await.map_err(failed),
        }
    }
}
