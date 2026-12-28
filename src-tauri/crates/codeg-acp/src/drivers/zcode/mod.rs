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
//! - **Opening.** A session is created, or [resumed](ZCodeApi::resume_session)
//!   with the MCP servers of this connection, before it is followed: following
//!   alone would open it without them. A server that was shared may still have
//!   it from before, with the old ones, so it is
//!   [closed](ZCodeApi::close_session) there first. Its first news are what it is
//!   at: a turn that runs, what it asks, its background work.
//! - **Sub-agents.** [`News::Subagent`](rows::News::Subagent) has the driver
//!   follow another conversation. It ends that once that one's turn is over and
//!   the one above lists it as running no more.
//! - **Sending.** The message is [claimed](items::Projector::claim) and
//!   [booked](turn::Turns::sent), then sent: its row may come before the answer.
//! - **A fork** is a session of its own on the same server, which has it without
//!   MCP servers: it is closed and resumed with them. It has `Rows` and a
//!   projector of its own.
//! - **A rewind** is over when its rows are gone
//!   ([`News::Removed`](rows::News::Removed)). The row of the message it goes to is
//!   looked for before, and as long as it isn't there an older page is read
//!   ([`older_before`](rows::Rows::older_before),
//!   [`rows_page`](ZCodeApi::rows_page), [`fill`](rows::Rows::fill)), so that
//!   the rows it takes away were there. The same for a fork.
//! - **Somebody else's rewind** may go back further than the rows there are. Then
//!   nobody knows where the cut is, and what is shown can't be mended: the driver
//!   ends the connection, and when it opens again the whole history is read, with
//!   what other agents said in it. `thread.reset`, which would drop that, is never
//!   sent.
//! - **One-shot sessions** are none of ZCode's ([`one_shot`]).
//! - **Closing** ends the session on the server and lets go of the lease, both
//!   within one limit. ZCode ends whatever goes on in the session first, and says
//!   nothing of it any more: the driver settles its own turns and items. The same
//!   when the process is gone ([`Inbound::Exited`]).

pub mod account;
pub mod background;
pub mod goal;
pub mod items;
pub mod limits;
pub mod one_shot;
pub mod options;
pub mod pool;
pub mod requests;
pub mod rows;
#[cfg(any(test, feature = "test-utils"))]
pub mod scripted;
pub mod transport;
pub mod turn;
pub mod types;

use std::sync::Arc;

use async_trait::async_trait;
use codeg_protocol::agent::{
    DispatchOutcome, Failure, FailureClass, GoalAction, ItemId, OptionValue, RequestAnswer,
    RequestId, ResolvedLaunch, SessionCapabilities, SetterOutcome, SteerOutcome,
};
use codeg_protocol::models::agent::AgentType;

use self::pool::{ProcessPool, ServerPool};
pub use self::transport::{Inbound, ZCodeApi};
use crate::agents::catalog;
use crate::driver::{
    AgentDriver, Compacting, Dispatch, DriverContext, DriverError, DriverFactory, Fence, Forked,
    Forking, Goals, Initialized, OpenSession, ResumeSession, SessionOpened, Steering, TaskControl,
};

/// The capabilities this driver declares: the catalog's.
pub fn declared_caps() -> SessionCapabilities {
    catalog::static_caps(AgentType::ZCode)
}

/// The ZCode driver kind.
pub struct ZCodeFactory {
    pool: Arc<dyn ServerPool>,
}

impl ZCodeFactory {
    /// A factory whose drivers get their servers from `pool`.
    pub fn new(pool: Arc<dyn ServerPool>) -> Self {
        Self { pool }
    }
}

/// The factory to register, with the one pool of the process.
pub fn factory() -> Arc<dyn DriverFactory> {
    Arc::new(ZCodeFactory::new(Arc::new(ProcessPool)))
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
        Ok(Arc::new(ZCodeDriver {
            fence,
            launch,
            ctx,
            pool: Arc::clone(&self.pool),
        }))
    }
}

/// One ZCode session (module docs).
pub struct ZCodeDriver {
    fence: Fence,
    launch: ResolvedLaunch,
    ctx: DriverContext,
    pool: Arc<dyn ServerPool>,
}

/// The failure of what the driver can't do so far.
fn not_yet(what: &str) -> Failure {
    let message = format!("Codeg can't {what} through ZCode's own server yet");
    Failure::new(FailureClass::Request, message)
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

    fn refuse<T>(&self, fence: Fence, what: &str) -> Result<T, DriverError> {
        self.check(fence)?;
        Err(DriverError::failed(not_yet(what)))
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
        _open: OpenSession,
    ) -> Result<SessionOpened, DriverError> {
        self.refuse(fence, "open a session")
    }

    async fn load_session(
        &self,
        fence: Fence,
        _resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError> {
        self.refuse(fence, "reopen a session")
    }

    async fn resume_session(
        &self,
        fence: Fence,
        _resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError> {
        self.refuse(fence, "reopen a session")
    }

    async fn prompt(&self, fence: Fence, _dispatch: Dispatch) -> DispatchOutcome {
        let failure = match self.check(fence) {
            Ok(()) => not_yet("send a message"),
            Err(stale) => Failure::new(FailureClass::Transport, stale.to_string()),
        };
        DispatchOutcome::Rejected { failure }
    }

    async fn cancel(&self, fence: Fence) -> Result<(), DriverError> {
        self.refuse(fence, "stop a turn")
    }

    async fn set_option(
        &self,
        fence: Fence,
        _id: &str,
        _value: OptionValue,
    ) -> Result<SetterOutcome, DriverError> {
        self.refuse(fence, "change an option")
    }

    async fn respond(
        &self,
        fence: Fence,
        request_id: &RequestId,
        _answer: RequestAnswer,
    ) -> Result<(), DriverError> {
        self.check(fence)?;
        Err(DriverError::UnknownRequest(request_id.clone()))
    }

    async fn close(&self, fence: Fence) -> Result<(), DriverError> {
        self.check(fence)
    }

    fn steering(&self) -> Option<&dyn Steering> {
        Some(self)
    }

    fn forking(&self) -> Option<&dyn Forking> {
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
    async fn steer(&self, fence: Fence, _dispatch: Dispatch) -> Result<SteerOutcome, DriverError> {
        self.refuse(fence, "steer a turn")
    }
}

#[async_trait]
impl Forking for ZCodeDriver {
    async fn fork(&self, fence: Fence, _at: Option<ItemId>) -> Result<Forked, DriverError> {
        self.refuse(fence, "fork a session")
    }
}

#[async_trait]
impl Compacting for ZCodeDriver {
    async fn compact(&self, fence: Fence) -> Result<(), DriverError> {
        self.refuse(fence, "compact a session")
    }
}

#[async_trait]
impl TaskControl for ZCodeDriver {
    async fn stop_task(&self, fence: Fence, _task_id: &str) -> Result<bool, DriverError> {
        self.refuse(fence, "stop background work")
    }
}

#[async_trait]
impl Goals for ZCodeDriver {
    async fn goal(&self, fence: Fence, _action: GoalAction) -> Result<(), DriverError> {
        self.refuse(fence, "change a goal")
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use codeg_protocol::agent::{AgentInstanceId, CredentialBinding};

    use super::scripted::ScriptedPool;
    use super::*;
    use crate::driver::create_driver;
    use crate::driver::fake::FakeHost;

    pub(super) fn launch() -> ResolvedLaunch {
        ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::ZCode),
            program: PathBuf::from("zcode.cjs"),
            args: Vec::new(),
            env_set: BTreeMap::new(),
            env_remove: Vec::new(),
            home: BTreeMap::new(),
            credential_binding: CredentialBinding::new("zcode:fixture"),
            provider_binding: None,
        }
    }

    #[tokio::test]
    async fn a_driver_can_be_made_for_all_the_catalog_promises() {
        let factory = ZCodeFactory::new(Arc::new(ScriptedPool::new()));
        let ctx = FakeHost::new(Fence(1)).context();
        let driver = create_driver(&factory, Fence(1), launch(), ctx).await;
        let driver = driver.unwrap_or_else(|error| panic!("{error}"));

        let made = driver.initialize(Fence(1)).await.unwrap();
        assert_eq!(made.capabilities, declared_caps());
        let stale = driver.close(Fence(2)).await;
        assert!(matches!(stale, Err(DriverError::StaleFence { .. })));
        driver.close(Fence(1)).await.unwrap();
    }
}
