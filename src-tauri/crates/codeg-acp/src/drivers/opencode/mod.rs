//! OpenCode driver: `opencode serve`, over HTTP and its event stream.
//!
//! One server per connection ([`server`]). What it says comes to the session in
//! one order ([`events`]), what the driver wants goes through [`OpenCodeApi`]
//! ([`client`]), and both are spelled in [`types`].
//!
//! The session has one actor, which takes [`Inbound`](events::Inbound) in order.
//! For an event it does this under the session's lock:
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
//! - **Opening.** The stream is read before the session is created or looked up;
//!   the MCP servers are added to its folder, the instructions are set, and
//!   what the session stands at ([`events::standing`]) is told to the projector.
//!   Once the folder's plugins are loaded, [`keeps_snapshots`] says whether a
//!   rewind can bring files back. A folder that was shut down
//!   (`location.shutdown`) gets its MCP servers again.
//! - **A rewind** is staged, then committed. One of Codeg's that was left staged
//!   is finished or cleared before any prompt, since the next prompt would
//!   commit it. One that isn't Codeg's is shown, not decided.
//! - **A fork** is a session of its own on the same server, with a projector of
//!   its own.
//! - **One-shot sessions** are none of OpenCode's ([`one_shot`]).
//! - **Closing** interrupts what runs and waits for its end before the server is
//!   stopped ([`server`] says why).

pub mod background;
pub mod client;
pub mod commands;
pub mod events;
pub mod goal;
pub mod items;
pub mod limits;
pub mod one_shot;
pub mod options;
pub mod requests;
#[cfg(any(test, feature = "test-utils"))]
pub mod scripted;
pub mod server;
pub mod turn;
pub mod types;

use std::sync::Arc;

use async_trait::async_trait;
use codeg_protocol::agent::{
    DispatchOutcome, Failure, FailureClass, GoalAction, ItemId, OptionValue, RequestAnswer,
    RequestId, ResolvedLaunch, SessionCapabilities, SetterOutcome, SteerOutcome,
};
use codeg_protocol::models::agent::AgentType;

use self::client::ApiResult;
pub use self::client::OpenCodeApi;
use self::server::{ProcessStarter, ServerStarter};
use self::types::{snapshots_enabled, LocationRef};
use crate::agents::catalog;
use crate::driver::{
    AgentDriver, Compacting, Dispatch, DriverContext, DriverError, DriverFactory, Fence, Forked,
    Forking, Goals, Initialized, OpenSession, ResumeSession, Rewinding, SessionOpened, Steering,
    TaskControl,
};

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
        }))
    }
}

/// One OpenCode session (module docs).
pub struct OpenCodeDriver {
    fence: Fence,
    launch: ResolvedLaunch,
    ctx: DriverContext,
    starter: Arc<dyn ServerStarter>,
}

/// The failure of what the driver can't do so far.
fn not_yet(what: &str) -> Failure {
    let message = format!("Codeg can't {what} through OpenCode's own server yet");
    Failure::new(FailureClass::Request, message)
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

    fn refuse<T>(&self, fence: Fence, what: &str) -> Result<T, DriverError> {
        self.check(fence)?;
        Err(DriverError::failed(not_yet(what)))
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
    async fn steer(&self, fence: Fence, _dispatch: Dispatch) -> Result<SteerOutcome, DriverError> {
        self.refuse(fence, "steer a turn")
    }
}

#[async_trait]
impl Forking for OpenCodeDriver {
    async fn fork(&self, fence: Fence, _at: Option<ItemId>) -> Result<Forked, DriverError> {
        self.refuse(fence, "fork a session")
    }
}

#[async_trait]
impl Rewinding for OpenCodeDriver {
    async fn rewind(
        &self,
        fence: Fence,
        _before: ItemId,
        _restore_files: bool,
    ) -> Result<(), DriverError> {
        self.refuse(fence, "rewind a session")
    }
}

#[async_trait]
impl Compacting for OpenCodeDriver {
    async fn compact(&self, fence: Fence) -> Result<(), DriverError> {
        self.refuse(fence, "compact a session")
    }
}

#[async_trait]
impl TaskControl for OpenCodeDriver {
    async fn stop_task(&self, fence: Fence, _task_id: &str) -> Result<bool, DriverError> {
        self.refuse(fence, "stop background work")
    }
}

#[async_trait]
impl Goals for OpenCodeDriver {
    async fn goal(&self, fence: Fence, _action: GoalAction) -> Result<(), DriverError> {
        self.refuse(fence, "change a goal")
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use codeg_protocol::agent::{AgentInstanceId, CredentialBinding};
    use serde_json::json;

    use super::scripted::{ScriptedApi, ScriptedStarter};
    use super::*;
    use crate::driver::create_driver;
    use crate::driver::fake::FakeHost;

    #[tokio::test]
    async fn a_driver_can_be_made_for_all_the_catalog_promises() {
        let factory = OpenCodeFactory::with_starter(Arc::new(ScriptedStarter::new()));
        let launch = ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::OpenCode),
            program: PathBuf::from("opencode"),
            args: Vec::new(),
            env_set: BTreeMap::new(),
            env_remove: Vec::new(),
            home: BTreeMap::new(),
            credential_binding: CredentialBinding::new("open_code:fixture"),
            provider_binding: None,
        };
        let ctx = FakeHost::new(Fence(1)).context();
        let driver = create_driver(&factory, Fence(1), launch, ctx).await.unwrap();

        assert_eq!(driver.initialize(Fence(1)).await.unwrap().capabilities, declared_caps());
        let stale = driver.close(Fence(2)).await;
        assert!(matches!(stale, Err(DriverError::StaleFence { .. })));
        driver.close(Fence(1)).await.unwrap();
    }

    #[tokio::test]
    async fn snapshots_are_kept_in_a_git_repository_that_has_them_on() {
        let (api, at) = (ScriptedApi::new(), LocationRef::new("/project"));
        assert_eq!(keeps_snapshots(&api, &at).await, Ok(true));

        let off = json!([{ "type": "document", "info": { "snapshots": false } }]);
        api.answer("config", off);
        assert_eq!(keeps_snapshots(&api, &at).await, Ok(false));

        for elsewhere in [
            json!({ "branch": {} }),
            json!({ "provider": "hg", "branch": {} }),
        ] {
            api.answer("vcs", elsewhere);
            assert_eq!(keeps_snapshots(&api, &at).await, Ok(false));
        }
    }
}
