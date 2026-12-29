//! Test support for the host loop (tests only): a factory of FakeDrivers, a
//! launch nothing runs, a trust store, a history source, and a tap on what
//! goes out on `agent://event`. Nothing here touches a real home or data dir.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, ApprovalOption, ApprovalSubject, ConfigOption, CredentialBinding,
    EventEnvelope, ForkSupport, IntentAction, IntentScope, OptionIntent, Request, RequestId,
    RequestPayload, ResolvedLaunch, ResponseRoute, RewindSupport, SessionCapabilities,
    SessionPatch, SteeringMode, TurnId,
};
use tokio::sync::{broadcast, RwLock, Semaphore};

use super::{HistoryAt, HistorySource, HostLaunch, AGENT_EVENT_CHANNEL};
use crate::acp::session_state::{SessionState, Transcript};
use crate::acp::{EventBusMetrics, InternalEventBus};
use crate::app_error::AppCommandError;
use crate::driver::fake::{FakeDriver, FakeOptional};
use crate::driver::{
    AgentDriver, DriverContext, DriverError, DriverFactory, EventSink, Fence, TrustAnswer,
    TrustStore,
};
use crate::models::agent::AgentType;
use crate::web::event_bridge::{EventEmitter, WebEvent, WebEventBroadcaster};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Every optional capability.
pub(crate) fn every_capability() -> SessionCapabilities {
    SessionCapabilities {
        fork: ForkSupport::Checkpoint,
        rewind: RewindSupport::Files,
        compact: true,
        steering: SteeringMode::Inject,
        goal: true,
        async_tasks: true,
        ..SessionCapabilities::default()
    }
}

/// A launch nothing runs: the fake has no process.
pub(crate) fn launch() -> ResolvedLaunch {
    ResolvedLaunch {
        instance: AgentInstanceId::default_for(AgentType::Codex),
        program: PathBuf::from("fake-agent"),
        args: Vec::new(),
        env_set: BTreeMap::new(),
        env_remove: Vec::new(),
        home: BTreeMap::new(),
        credential_binding: CredentialBinding::new("fake:fixture"),
        provider_binding: None,
    }
}

pub(crate) fn session_state(connection_id: &str) -> Arc<RwLock<SessionState>> {
    Arc::new(RwLock::new(SessionState::new(
        connection_id.to_string(),
        AgentType::Codex,
        None,
        "test-window".to_string(),
        None,
    )))
}

/// A host of `factory`'s drivers in a folder that is never touched, with no
/// trust store.
pub(crate) fn host_launch(
    factory: Arc<FakeFactory>,
    state: Arc<RwLock<SessionState>>,
    emitter: EventEmitter,
) -> HostLaunch {
    let mut launch = HostLaunch::new(
        factory,
        launch(),
        "/nonexistent/codeg-host-test",
        state,
        emitter,
    );
    launch.trust_store = None;
    launch
}

/// How the sink stood when a driver was created: what the reconnect order
/// is checked by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Probe {
    pub fence: Fence,
    /// The sink took an event of the new fence.
    pub takes_new: bool,
    /// The sink dropped an event of the fence before.
    pub drops_old: bool,
}

type Prepare = Box<dyn FnOnce(&FakeDriver) + Send>;

/// Creates FakeDrivers declaring `declared`, keeps them for the test to
/// script, and (when probing) checks the sink as each is created.
pub(crate) struct FakeFactory {
    declared: SessionCapabilities,
    optional: FakeOptional,
    probe: bool,
    /// The options each driver created from now on offers.
    options: Mutex<Vec<ConfigOption>>,
    /// Run on the next drivers, one each, before anything calls them.
    prepare: Mutex<VecDeque<Prepare>>,
    launches: Mutex<Vec<ResolvedLaunch>>,
    drivers: Mutex<Vec<Arc<FakeDriver>>>,
    probes: Mutex<Vec<Probe>>,
}

impl FakeFactory {
    /// With exactly the optional methods `declared` gates.
    pub(crate) fn new(declared: SessionCapabilities) -> Arc<Self> {
        Arc::new(Self::build(declared, false))
    }

    /// Also probes the sink as each driver is created (it publishes a
    /// `session.patch` title under each fence it tries).
    pub(crate) fn probing(declared: SessionCapabilities) -> Arc<Self> {
        Arc::new(Self::build(declared, true))
    }

    fn build(declared: SessionCapabilities, probe: bool) -> Self {
        Self {
            declared,
            optional: FakeOptional {
                steering: declared.steering == SteeringMode::Inject,
                forking: declared.fork != ForkSupport::None,
                rewinding: declared.rewind != RewindSupport::None,
                compacting: declared.compact,
                task_control: declared.async_tasks,
                goals: declared.goal,
                option_probe: true,
            },
            probe,
            options: Mutex::new(Vec::new()),
            prepare: Mutex::default(),
            launches: Mutex::new(Vec::new()),
            drivers: Mutex::new(Vec::new()),
            probes: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn created(&self) -> usize {
        lock(&self.drivers).len()
    }

    /// Every driver created from now on offers `options`.
    pub(crate) fn offer(&self, options: Vec<ConfigOption>) {
        *lock(&self.options) = options;
    }

    /// Script the next driver as it is created; asked again, the one after it.
    pub(crate) fn prepare_next(&self, prepare: impl FnOnce(&FakeDriver) + Send + 'static) {
        lock(&self.prepare).push_back(Box::new(prepare));
    }

    /// What each driver was launched with.
    pub(crate) fn launches(&self) -> Vec<ResolvedLaunch> {
        lock(&self.launches).clone()
    }

    pub(crate) fn probes(&self) -> Vec<Probe> {
        lock(&self.probes).clone()
    }

    /// The `index`th driver created, once it is.
    pub(crate) async fn driver(&self, index: usize) -> Arc<FakeDriver> {
        eventually("the driver is created", || self.created() > index).await;
        Arc::clone(&lock(&self.drivers)[index])
    }
}

fn probe_event() -> AgentEvent {
    AgentEvent::SessionPatch {
        patch: Box::new(SessionPatch {
            title: Some("probe".to_string()),
            ..SessionPatch::default()
        }),
    }
}

#[async_trait]
impl DriverFactory for FakeFactory {
    fn declared(&self) -> SessionCapabilities {
        self.declared
    }

    async fn create(
        &self,
        fence: Fence,
        launch: ResolvedLaunch,
        ctx: DriverContext,
    ) -> Result<Arc<dyn AgentDriver>, DriverError> {
        if self.probe {
            let sink: &dyn EventSink = ctx.events.as_ref();
            let takes_new = sink.emit(fence, probe_event());
            let drops_old = !sink.emit(Fence(fence.0.saturating_sub(1)), probe_event());
            lock(&self.probes).push(Probe {
                fence,
                takes_new,
                drops_old,
            });
        }
        let driver = Arc::new(FakeDriver::new(fence, ctx).with_optional(self.optional));
        driver.set_capabilities(self.declared);
        driver.set_options(lock(&self.options).clone());
        let prepare = lock(&self.prepare).pop_front();
        if let Some(prepare) = prepare {
            prepare(&driver);
        }
        lock(&self.launches).push(launch);
        lock(&self.drivers).push(Arc::clone(&driver));
        Ok(driver)
    }
}

/// A trust store that asks `cards` in order, one more after each answer.
#[derive(Default)]
pub(crate) struct FakeTrust {
    cards: Vec<Request>,
    /// What it answers itself, before any card.
    own: Option<TrustAnswer>,
    /// How many answers each `pending_card` call was given.
    asked: Mutex<Vec<usize>>,
    recorded: Mutex<Vec<TrustAnswer>>,
}

impl FakeTrust {
    pub(crate) fn asking(cards: Vec<Request>) -> Arc<Self> {
        Arc::new(Self {
            cards,
            ..Self::default()
        })
    }

    /// One that answers `own` itself and asks nothing after it.
    pub(crate) fn answering(own: TrustAnswer) -> Arc<Self> {
        Arc::new(Self {
            own: Some(own),
            ..Self::default()
        })
    }

    pub(crate) fn asked(&self) -> Vec<usize> {
        lock(&self.asked).clone()
    }

    pub(crate) fn recorded(&self) -> Vec<TrustAnswer> {
        lock(&self.recorded).clone()
    }
}

#[async_trait]
impl TrustStore for FakeTrust {
    async fn own_answer(
        &self,
        _launch: &ResolvedLaunch,
        _cwd: &Path,
    ) -> Result<Option<TrustAnswer>, DriverError> {
        Ok(self.own.clone())
    }

    async fn pending_card(
        &self,
        _launch: &ResolvedLaunch,
        _cwd: &Path,
        answered: &[TrustAnswer],
    ) -> Result<Option<Request>, DriverError> {
        lock(&self.asked).push(answered.len());
        Ok(self.cards.get(answered.len()).cloned())
    }

    async fn record(
        &self,
        _launch: &ResolvedLaunch,
        _cwd: &Path,
        answer: &TrustAnswer,
    ) -> Result<(), DriverError> {
        lock(&self.recorded).push(answer.clone());
        Ok(())
    }
}

/// A history source with the histories a test gives it, by native session
/// (`None`: what is asked for as a new session opens). A session it was given
/// none for can't be read.
pub(crate) struct FakeHistory {
    held: Mutex<HashMap<Option<String>, Vec<AgentEvent>>>,
    asked: Mutex<Vec<(Option<i32>, Option<String>)>>,
    /// A read waits for a permit.
    gate: Semaphore,
}

impl FakeHistory {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            held: Mutex::new(HashMap::new()),
            asked: Mutex::new(Vec::new()),
            gate: Semaphore::new(Semaphore::MAX_PERMITS),
        })
    }

    /// `session`'s history is `events` from now on.
    pub(crate) fn hold(&self, session: Option<&str>, events: Vec<AgentEvent>) {
        lock(&self.held).insert(session.map(str::to_owned), events);
    }

    /// Reads wait from now on, until [`Self::open_gate`].
    pub(crate) fn close_gate(&self) {
        self.gate.forget_permits(Semaphore::MAX_PERMITS);
    }

    pub(crate) fn open_gate(&self) {
        self.gate.add_permits(1);
    }

    /// The conversation and session of each read, in order.
    pub(crate) fn asked(&self) -> Vec<(Option<i32>, Option<String>)> {
        lock(&self.asked).clone()
    }
}

#[async_trait]
impl HistorySource for FakeHistory {
    async fn read(&self, at: HistoryAt) -> Result<Transcript, AppCommandError> {
        let session = at.session.map(|session| session.session_id);
        lock(&self.asked).push((at.conversation_id, session.clone()));
        drop(self.gate.acquire().await);
        let held = lock(&self.held).get(&session).cloned();
        match held {
            Some(events) => Ok(transcript_of(&events)),
            None => Err(AppCommandError::io_error("the fixture history can't be read")),
        }
    }
}

/// The transcript `events` make.
pub(crate) fn transcript_of(events: &[AgentEvent]) -> Transcript {
    let mut transcript = Transcript::new();
    for (seq, event) in (1u64..).zip(events) {
        transcript.apply_event(seq, event, Utc::now());
    }
    transcript
}

/// A workspace-trust card with a "trust" option.
pub(crate) fn trust_card(id: &str) -> Request {
    Request {
        request_id: RequestId::new(id),
        turn_id: None,
        item_id: None,
        response_route: ResponseRoute::Live,
        outlives_turn: false,
        payload: RequestPayload::Approval {
            subject: ApprovalSubject::WorkspaceTrust,
            title: "Trust this folder?".to_string(),
            detail: None,
            path: Some("/nonexistent/codeg-host-test".to_string()),
            entries: Vec::new(),
            options: vec![option("trust", IntentAction::Allow, IntentScope::Always)],
        },
    }
}

/// A tool approval of `turn` with allow-once and reject-once options.
pub(crate) fn approval(id: &str, turn: Option<TurnId>) -> Request {
    Request {
        request_id: RequestId::new(id),
        turn_id: turn,
        item_id: None,
        response_route: ResponseRoute::Live,
        outlives_turn: false,
        payload: RequestPayload::Approval {
            subject: ApprovalSubject::Tool,
            title: "Run `ls`?".to_string(),
            detail: None,
            path: None,
            entries: Vec::new(),
            options: vec![
                option("allow", IntentAction::Allow, IntentScope::Once),
                option("deny", IntentAction::Reject, IntentScope::Once),
            ],
        },
    }
}

fn option(id: &str, action: IntentAction, scope: IntentScope) -> ApprovalOption {
    ApprovalOption {
        option_id: id.to_string(),
        label: id.to_string(),
        description: None,
        intent: Some(OptionIntent { action, scope }),
        target_mode: None,
        subject: None,
    }
}

/// An emitter whose `agent://event` envelopes the test reads back.
pub(crate) struct Wire {
    events: broadcast::Receiver<WebEvent>,
    seen: Vec<EventEnvelope>,
}

impl Wire {
    pub(crate) fn new() -> (EventEmitter, Self) {
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let bus = Arc::new(InternalEventBus::new(Arc::new(EventBusMetrics::default())));
        let events = broadcaster.subscribe();
        let emitter = EventEmitter::WebOnly { broadcaster, bus };
        (
            emitter,
            Self {
                events,
                seen: Vec::new(),
            },
        )
    }

    /// Everything sent on `agent://event` so far, in order.
    pub(crate) fn envelopes(&mut self) -> Vec<EventEnvelope> {
        while let Ok(event) = self.events.try_recv() {
            if event.channel != AGENT_EVENT_CHANNEL {
                continue;
            }
            let envelope = serde_json::from_value::<EventEnvelope>((*event.payload).clone())
                .expect("an agent://event payload is an envelope");
            self.seen.push(envelope);
        }
        self.seen.clone()
    }

    /// The events sent so far.
    pub(crate) fn events(&mut self) -> Vec<AgentEvent> {
        self.envelopes()
            .into_iter()
            .map(|envelope| envelope.event)
            .collect()
    }
}

/// Wait until `check` holds (up to 5 s), letting the host loop run.
pub(crate) async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting until {what}");
}
