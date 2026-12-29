//! A connection hosted on a [`FakeDriver`] (tests only), for the tests of what
//! reads hosted connections, here and in the crates above: their prompts go
//! the way they do on a real one, and the agent does what the test says.
//! Nothing here touches a real home or data dir.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, CredentialBinding, Failure, Item, ItemBody, ItemId, ItemStatus,
    ResolvedLaunch, SessionCapabilities, StopReason,
};
use tokio::sync::{mpsc, RwLock};

use super::{ConnectionShell, HostLaunch};
use crate::acp::connection::ConnectionCommand;
use crate::acp::session_state::SessionState;
use crate::acp::types::EventEnvelope;
use crate::driver::fake::{FakeCommand, FakeDriver, FakeStep};
use crate::driver::{
    AgentDriver, DriverContext, DriverError, DriverFactory, Fence, TurnEnd, TurnRef,
};
use crate::web::event_bridge::EventEmitter;

/// The one driver of the connection.
#[derive(Default)]
struct OneFake {
    driver: OnceLock<Arc<FakeDriver>>,
}

#[async_trait]
impl DriverFactory for OneFake {
    fn declared(&self) -> SessionCapabilities {
        SessionCapabilities::default()
    }

    async fn create(
        &self,
        fence: Fence,
        _launch: ResolvedLaunch,
        ctx: DriverContext,
    ) -> Result<Arc<dyn AgentDriver>, DriverError> {
        let driver = Arc::new(FakeDriver::new(fence, ctx));
        let _ = self.driver.set(Arc::clone(&driver));
        Ok(driver)
    }
}

/// See the module docs.
pub struct HostedOnFake {
    pub driver: Arc<FakeDriver>,
    pub(super) shell: Arc<ConnectionShell>,
    state: Arc<RwLock<SessionState>>,
}

impl HostedOnFake {
    /// Host the connection whose state is `state` and whose commands come in
    /// on `commands`, until those end. Returns once its session is open.
    pub async fn start(
        commands: mpsc::Receiver<ConnectionCommand>,
        state: Arc<RwLock<SessionState>>,
        emitter: EventEmitter,
    ) -> Self {
        let (connection_id, agent) = {
            let s = state.read().await;
            (s.connection_id.clone(), s.agent_type)
        };
        let factory = Arc::new(OneFake::default());
        let mut launch = HostLaunch::new(
            factory.clone(),
            ResolvedLaunch {
                instance: AgentInstanceId::default_for(agent),
                program: PathBuf::from("fake-agent"),
                args: Vec::new(),
                env_set: BTreeMap::new(),
                env_remove: Vec::new(),
                home: BTreeMap::new(),
                credential_binding: CredentialBinding::new("fake:fixture"),
                provider_binding: None,
            },
            "/nonexistent/codeg-hosted-on-fake",
            Arc::clone(&state),
            emitter,
        );
        launch.trust_store = None;
        let shell = Arc::new(ConnectionShell::new(connection_id, commands));
        let hosting = Arc::clone(&shell);
        // On a thread of its own, as a real connection: its future isn't `Send`.
        let runtime = tokio::runtime::Handle::current();
        std::thread::spawn(move || {
            runtime.block_on(async move {
                let _ = hosting.host(launch).await;
            });
        });
        until("the session is open", || {
            shell.transcript_snapshot().session.session_id.is_some()
        })
        .await;
        let driver = factory.driver.get().expect("it opened the session");
        Self {
            driver: Arc::clone(driver),
            shell,
            state,
        }
    }

    /// Have its shell found by the connection's id, as a real connection's
    /// is ([`super::shell_of`]). The ids are the whole process's: one no
    /// other test uses.
    pub fn register(&self) {
        self.shell.register();
    }

    /// The turn of the prompt sent last, once the agent has it.
    pub async fn turn(&self) -> TurnRef {
        let prompts = || -> Vec<TurnRef> {
            self.driver
                .commands()
                .into_iter()
                .filter_map(|command| match command {
                    FakeCommand::Prompt(dispatch) => Some(dispatch.turn),
                    _ => None,
                })
                .collect()
        };
        until("the agent has the prompt", || {
            prompts().len() as u64 > self.shell.turn_status().completed
        })
        .await;
        prompts().pop().expect("just seen")
    }

    /// The agent answers the prompt sent last with `said` (nothing, when it is
    /// empty), and its turn ends.
    pub async fn finish_turn(&self, said: &str, stop_reason: StopReason, failure: Option<Failure>) {
        let turn = self.turn().await;
        let ended = self.shell.turn_status().completed + 1;
        let mut steps = Vec::new();
        if !said.is_empty() {
            steps.push(FakeStep::Emit(AgentEvent::ItemUpsert {
                item: Item {
                    id: ItemId::new(format!("answer-{ended}")),
                    turn_id: Some(turn.turn_id.clone()),
                    parent_id: None,
                    status: ItemStatus::Completed,
                    at: None,
                    body: ItemBody::AssistantText {
                        text: said.to_owned(),
                    },
                },
            }));
        }
        steps.push(FakeStep::TurnEnded(TurnEnd {
            turn,
            stop_reason,
            failure,
        }));
        self.driver.play(steps).await;
        until("the turn ends", || {
            self.shell.turn_status().completed >= ended
        })
        .await;
    }

    /// All that the readers inside Codeg were told of the connection.
    pub async fn told(&self) -> Vec<Arc<EventEnvelope>> {
        self.shell.published.fed().await;
        self.state.read().await.in_process_events_retained_after(0)
    }
}

async fn until(what: &str, check: impl Fn() -> bool) {
    for _ in 0..1000 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting until {what}");
}
