//! Pi `--mode rpc` driver (DESIGN §3.2, §16.4).
//! `mod.rs` is task D4's.
//!
//! One `pi --mode rpc` process per session ([`transport`]). [`PiDriver`]
//! opens it as a new session (`--session-id`), a resumed one (`--session
//! <file>`) or a fork (`--fork <file> --session-id`), checks with
//! `get_state` that Pi opened what was planned ([`session`]), and then a
//! session actor reads Pi's frames in order: items through the event sink
//! ([`items`]), turn facts through the TurnController's handle ([`turn`]),
//! failures classified by [`limits`]. The actor collects what to deliver
//! under the session lock and delivers it after releasing it; a call
//! waiting on what the actor learns (`wait_until`) is woken after every
//! delivery.
//!
//! A fork or a rewind is a session of its own: its file (`--fork`, then
//! RPC `fork` at an item) opened by a process of its own, which replaces
//! the session's once it is up; until then, and on any failure, the old
//! process goes on.
//!
//! Every prompt is RPC `prompt`; a `!cmd` is text like any other (Pi's
//! shell escape is its TUI's, and would run a command nobody approved).
//! The slash commands pi-acp offered are the exception ([`commands`]):
//! answered here, but for `/compact`, which is RPC `compact`, run as the
//! prompt's turn, prompts held until it ends.
//!
//! A launch for a source that is one provider runs on that one alone
//! ([`source`]): Codeg's extension hides the others, and the driver refuses
//! a session whose model isn't the provider's.
//!
//! Capabilities: the catalog's. Codeg's MCP servers reach Pi through the
//! Codeg extension, loaded with `-e` ([`extension`]); Pi's extension
//! dialogs (`extension_ui_request`) are requests ([`requests`]), answered
//! through [`AgentDriver::respond`]. Project trust is asked before the
//! session starts ([`trust`]); sign-in is [`auth`]'s.

pub mod auth;
pub mod commands;
pub mod extension;
pub mod items;
pub mod limits;
pub mod requests;
pub mod scope;
pub mod session;
pub mod source;
pub mod transport;
pub mod trust;
pub mod turn;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use codeg_history::parsers::pi::{pi_session_events, pi_session_file};
use codeg_protocol::agent::{
    AgentEvent, CancelCause, ConfigChoice, ConfigOption, ContextUsage, CredentialBinding,
    DispatchOutcome, Failure, FailureClass, InitialOption, InitialOptionOutcome,
    InitialOptionResult, Item, ItemBody, ItemId, ItemStatus, NoticeCode, NoticeSeverity,
    OptionApply, OptionCategory, OptionKind, OptionValue, Request, RequestAnswer, RequestId,
    ResolvedLaunch, RetryStatus, SessionCapabilities, SessionPatch, SetterOutcome, SteerOutcome,
    StopReason, TurnId, UserMessageSource, ValueSource,
};
use codeg_protocol::models::agent::AgentType;
use serde_json::{json, Value};
use tempfile::TempPath;
use tokio::sync::{mpsc, watch, Notify};

use self::items::Projector;
use self::requests::{Dialogs, Incoming};
use self::scope::ModelRow;
use self::session::{Mismatch, ModelRef, OpenedState, Start};
use self::source::Limit;
use self::transport::{
    ExitReport, Inbound, Queued, Response, StderrNotice, Transport, TransportError,
};
use self::turn::{Answer, Effect, FollowUp, Op, OpKind, Stage, StreamingBehavior, TurnState};
use crate::agents::catalog;
use crate::driver::process::LaunchSpec;
use crate::driver::shell::SessionTarget;
use crate::driver::{
    AgentDriver, Compacting, Dispatch, DispatchUpdate, DriverContext, DriverError, DriverFactory,
    Fence, Forked, Forking, Initialized, McpServer, OpenSession, ResumeSession, Rewinding,
    SessionOpened, Steering, StopVerdict, TurnEnd, TurnRef,
};
use crate::drivers::error_output;
use crate::drivers::unknown::Unknowns;

/// The model option's id.
pub const MODEL_OPTION: &str = "model";
/// The thinking-level option's id.
pub const THOUGHT_OPTION: &str = "thought_level";

/// How long a command may go unanswered. Pi answers `prompt` after its
/// preflight (input hooks, a compaction), which can take longer: the prompt
/// is `Admitted` then, and settled by what follows.
const RESPONSE_WAIT: Duration = Duration::from_secs(30);
/// How long `prompt` waits for Pi's `message_start` of the user message
/// after `started`, before it returns `Admitted`.
const CONFIRM_WAIT: Duration = Duration::from_secs(2);
/// `get_entries`, `get_available_*`; and how long `compact` waits for the
/// session to have read its answer.
const QUERY_WAIT: Duration = Duration::from_secs(5);
/// `clear_queue` before `abort`.
const QUEUE_WAIT: Duration = Duration::from_secs(2);
/// A process that failed `get_state`: how long its exit report may take.
const STARTUP_EXIT_WAIT: Duration = Duration::from_secs(3);
/// A manual compaction runs a model call.
const COMPACT_WAIT: Duration = Duration::from_secs(600);
/// After the process is reaped, how long the actor may take to finish.
const ACTOR_STOP_WAIT: Duration = Duration::from_secs(5);

/// What Pi exits with when `--session <id>` names no session it has.
const NO_SESSION_FOUND: &str = "No session found matching";

/// The text Pi refuses a too-small compaction with.
const NOTHING_TO_COMPACT: &str = "Nothing to compact";

/// The capabilities this driver declares: the catalog's (`mcp_delivery:
/// extension`, the Codeg extension).
pub fn declared_caps() -> SessionCapabilities {
    catalog::static_caps(AgentType::Pi)
}

/// Starts the `pi --mode rpc` processes: the real one, or a test's.
pub trait PiSpawner: Send + Sync {
    fn spawn(&self, spec: &LaunchSpec)
        -> std::io::Result<(Transport, mpsc::UnboundedReceiver<Inbound>)>;
}

/// Starts real processes through `driver::process`.
#[derive(Debug, Default)]
pub struct ProcessSpawner;

impl PiSpawner for ProcessSpawner {
    fn spawn(
        &self,
        spec: &LaunchSpec,
    ) -> std::io::Result<(Transport, mpsc::UnboundedReceiver<Inbound>)> {
        Transport::spawn(spec)
    }
}

/// The Pi driver kind.
pub struct PiFactory {
    spawner: Arc<dyn PiSpawner>,
    /// Where the Codeg extension's file is written for each launch.
    extension_root: PathBuf,
}

impl PiFactory {
    pub fn new() -> Self {
        Self::with_spawner(Arc::new(ProcessSpawner), extension::default_root())
    }

    /// A factory whose drivers start their processes with `spawner` (tests
    /// run them over in-memory pipes) and write the Codeg extension under
    /// `extension_root`.
    pub fn with_spawner(spawner: Arc<dyn PiSpawner>, extension_root: PathBuf) -> Self {
        Self {
            spawner,
            extension_root,
        }
    }
}

impl Default for PiFactory {
    fn default() -> Self {
        Self::new()
    }
}

/// The registered Pi factory.
pub fn factory() -> Arc<dyn DriverFactory> {
    Arc::new(PiFactory::new())
}

#[async_trait]
impl DriverFactory for PiFactory {
    fn declared(&self) -> SessionCapabilities {
        declared_caps()
    }

    async fn create(
        &self,
        fence: Fence,
        launch: ResolvedLaunch,
        ctx: DriverContext,
    ) -> Result<Arc<dyn AgentDriver>, DriverError> {
        Ok(Arc::new(PiDriver {
            fence,
            launch,
            ctx,
            declared: declared_caps(),
            spawner: self.spawner.clone(),
            extension_root: self.extension_root.clone(),
            live: watch::channel(None).0,
            started: Mutex::new(None),
            lifecycle: tokio::sync::Mutex::new(()),
            closed: AtomicBool::new(false),
            copied: AtomicBool::new(false),
        }))
    }
}

/// One Pi session (module docs).
pub struct PiDriver {
    fence: Fence,
    launch: ResolvedLaunch,
    ctx: DriverContext,
    declared: SessionCapabilities,
    spawner: Arc<dyn PiSpawner>,
    extension_root: PathBuf,
    /// The running process, once a session is open; `exited` follows it
    /// across a fork or a rewind.
    live: watch::Sender<Option<Arc<Live>>>,
    /// The process started last. That of an open that was dropped isn't
    /// `live`, and is the close's to end.
    started: Mutex<Option<Arc<Transport>>>,
    /// Serializes opening, closing, forking and rewinding.
    lifecycle: tokio::sync::Mutex<()>,
    closed: AtomicBool,
    /// The session that is opened next was just copied here.
    copied: AtomicBool,
}

/// A running process and its session.
struct Live {
    shared: Arc<Shared>,
    transport: Arc<Transport>,
    /// How the process ended, once the actor has handled its exit.
    ended: watch::Receiver<Option<Ended>>,
    /// How it was opened, for the processes a fork or rewind starts.
    open: OpenSession,
    /// The file with its instructions, there as long as the process is.
    _instructions: Option<TempPath>,
}

/// How a session's process ended.
#[derive(Debug, Clone)]
enum Ended {
    /// Codeg closed its stdin.
    Closed,
    /// By itself.
    ByItself(Failure),
}

impl Live {
    /// The process gone by itself, its turns and items settled; never when
    /// Codeg closed it.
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
}

/// What the actor and the driver's calls share.
struct Shared {
    fence: Fence,
    ctx: DriverContext,
    binding: CredentialBinding,
    state: Mutex<State>,
    /// Notified after every delivery: a call waiting on the state
    /// ([`wait_until`]) looks again.
    changed: Notify,
    /// Set once `close` returned: nothing more is delivered.
    silent: AtomicBool,
    notices: AtomicU64,
    unknown: Unknowns,
}

struct State {
    session_id: String,
    session_file: Option<PathBuf>,
    projector: Projector,
    turns: TurnState,
    /// Codeg closed stdin: an exit now is a stop, not a crash.
    closing: bool,
    /// Between `compaction_start` and `compaction_end`.
    compacting: bool,
    /// The `compact` command in flight, until the actor has read its answer.
    compact_request: Option<String>,
    /// A Codeg `/compact` prompt's turn, until its compaction ends.
    compact_turn: Option<CompactTurn>,
    /// Pi's extension dialogs ([`requests`]).
    dialogs: Dialogs,
    /// The turn `cancel` stopped last: nobody is asked for it any more.
    stopped: Option<TurnId>,
    model: Option<ModelRef>,
    context_window: Option<u64>,
    /// The last context usage reported, re-sized when the model changes.
    context_used: Option<u64>,
    reasoning: bool,
    thinking_level: Option<String>,
    /// `get_available_models`' models.
    models: Vec<Value>,
    /// The scope of the models offered ([`scope::enabled_models`]).
    enabled_models: Option<Vec<String>>,
    /// The one provider the launch may use.
    limit: Option<Limit>,
    /// `get_available_thinking_levels`' levels.
    levels: Vec<String>,
}

/// The turn of a Codeg `/compact` prompt.
#[derive(Debug, Clone)]
struct CompactTurn {
    turn: TurnRef,
    op_id: String,
    /// `cancel` stopped it (`abort`).
    cancelled: bool,
}

impl State {
    /// Prompts are held (§3.2): a compaction runs or was asked for.
    fn is_compacting(&self) -> bool {
        self.compacting || self.compact_request.is_some()
    }

    /// The turn items belong to: the run's, else a `/compact` prompt's.
    fn turn_id(&self) -> Option<TurnId> {
        self.turns.current_id().cloned().or_else(|| {
            self.compact_turn
                .as_ref()
                .map(|compact| compact.turn.turn_id.clone())
        })
    }

    /// Whether a dialog that comes now, in the turn `turn_id`, is one of what
    /// `cancel` stopped.
    fn is_stopping(&self, turn_id: Option<&TurnId>) -> bool {
        match turn_id {
            Some(_) => turn_id == self.stopped.as_ref(),
            None => self.turns.is_stopping_a_preflight(),
        }
    }

    /// Take the model fields of a `get_state` read back after a setter.
    fn read_back(&mut self, opened: &OpenedState) {
        self.model = opened.model.clone().or_else(|| self.model.clone());
        self.context_window = opened.context_window;
        self.reasoning = opened.reasoning;
        if opened.thinking_level.is_some() {
            self.thinking_level = opened.thinking_level.clone();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Deliver `effects` in order, then wake the calls waiting on the
    /// state. Never called with the state locked. The dialogs see them
    /// first: a tool call awaiting a confirm shows it, a turn that ends
    /// takes its dialogs along.
    fn deliver(&self, effects: impl IntoIterator<Item = Effect>) {
        let mut effects: Vec<Effect> = effects.into_iter().collect();
        if !effects.is_empty() {
            self.lock().dialogs.decorate(&mut effects);
        }
        for effect in effects {
            if self.silent.load(Ordering::Acquire) {
                break;
            }
            match effect {
                Effect::Event(event) => {
                    self.ctx.events.emit(self.fence, event);
                }
                Effect::TurnEnded(end) => self.ctx.turns.turn_ended(self.fence, end),
                Effect::DispatchUpdate(update) => {
                    self.ctx.turns.dispatch_update(self.fence, update)
                }
                Effect::SteerConsumed(op_id) => self.ctx.turns.steer_consumed(self.fence, &op_id),
                Effect::ClearLimits { provider, model } => {
                    crate::usage_limits::clear_on_success(
                        &self.binding,
                        &provider,
                        model.as_deref(),
                    )
                }
            }
        }
        self.changed.notify_waiters();
    }

    /// A notice item of this session (stderr, a refused compaction). Its
    /// text goes as Pi wrote it, without a `NoticeCode`.
    fn notice(
        &self,
        state: &State,
        severity: NoticeSeverity,
        text: String,
        detail: Option<String>,
    ) -> Effect {
        self.coded_notice(state, severity, text, detail, None, BTreeMap::new())
    }

    /// What Codeg answers a command with ([`commands`]).
    fn reply(&self, turn_id: TurnId, text: String) -> Effect {
        let n = self.notices.fetch_add(1, Ordering::Relaxed);
        let id = {
            let state = self.lock();
            let segment = state.projector.segment();
            ItemId::new(format!("{segment}:pi:{}:~reply@{n}", state.session_id))
        };
        Effect::Event(AgentEvent::ItemUpsert {
            item: Item {
                id,
                turn_id: Some(turn_id),
                parent_id: None,
                status: ItemStatus::Completed,
                at: Some(Utc::now()),
                body: ItemBody::AssistantText { text },
            },
        })
    }

    /// A notice item; Codeg's own carry a `code` the UI localizes.
    fn coded_notice(
        &self,
        state: &State,
        severity: NoticeSeverity,
        text: String,
        detail: Option<String>,
        code: Option<NoticeCode>,
        params: BTreeMap<String, String>,
    ) -> Effect {
        let n = self.notices.fetch_add(1, Ordering::Relaxed);
        let id = ItemId::new(format!(
            "{}:pi:{}:~notice@{n}",
            state.projector.segment(),
            state.session_id
        ));
        Effect::Event(AgentEvent::ItemUpsert {
            item: Item {
                id,
                turn_id: state.turn_id(),
                parent_id: None,
                status: ItemStatus::Completed,
                at: Some(Utc::now()),
                body: ItemBody::Notice {
                    severity,
                    text,
                    detail,
                    code,
                    params,
                },
            },
        })
    }
}

/// Tell the session what there is to type: the built-in commands and Pi's
/// own, which it lists. Nothing once the process is gone.
async fn tell_commands(
    shared: &Shared,
    transport: &Transport,
    launch: ResolvedLaunch,
    cwd: PathBuf,
) {
    let listed = query_list(transport, "get_commands", "commands").await;
    let skills = tokio::task::spawn_blocking(move || scope::skill_commands(&launch, &cwd))
        .await
        .unwrap_or(true);
    if transport.is_open() {
        shared.deliver([patch(SessionPatch {
            commands: Some(commands::menu(&listed, skills)),
            ..SessionPatch::default()
        })]);
    }
}

/// Wait until `done` holds for the session state, looking again after
/// every change the actor or a call delivers, or until `deadline`: whether
/// it held.
async fn wait_until(
    shared: &Shared,
    deadline: Option<Duration>,
    done: impl Fn(&State) -> bool,
) -> bool {
    let wait = async {
        loop {
            let notified = shared.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let held = {
                let state = shared.lock();
                done(&state)
            };
            if held {
                return;
            }
            notified.await;
        }
    };
    match deadline {
        Some(deadline) => tokio::time::timeout(deadline, wait).await.is_ok(),
        None => {
            wait.await;
            true
        }
    }
}

fn events(events: Vec<AgentEvent>) -> impl Iterator<Item = Effect> {
    events.into_iter().map(Effect::Event)
}

fn patch(patch: SessionPatch) -> Effect {
    Effect::Event(AgentEvent::SessionPatch {
        patch: Box::new(patch),
    })
}

fn str_of<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

/// The length of the list `value.<key>`.
fn len_of(value: &Value, key: &str) -> usize {
    value.get(key).and_then(Value::as_array).map_or(0, Vec::len)
}

/// What an `extension_error` says, with what failed: a command, a skill or
/// an extension's file.
fn extension_failure(event: &Value) -> String {
    let error = str_of(event, "error")
        .or_else(|| str_of(event, "message"))
        .unwrap_or("unknown error");
    let Some(source) = str_of(event, "extensionPath").filter(|source| !source.is_empty()) else {
        return format!("Extension error: {error}");
    };
    match str_of(event, "event") {
        Some("command") => {
            let name = source.strip_prefix("command:").unwrap_or(source);
            format!("/{name} failed: {error}")
        }
        Some("skill_expansion") => format!("Skill \"{source}\" could not be loaded: {error}"),
        _ => format!("Extension \"{source}\" error: {error}"),
    }
}

/// A user message Pi marks as an extension's (`source: "extension"`) or a
/// custom one (`customType`): no prompt of Codeg's.
fn is_extension_message(message: &Value) -> bool {
    str_of(message, "source") == Some("extension") || message.get("customType").is_some()
}

fn request_failure(message: impl Into<String>) -> DriverError {
    DriverError::failed(Failure::new(FailureClass::Request, message))
}

/// A session file a fork or rewind made, checked before anything about it
/// is published.
struct Replacement {
    session_id: String,
    file: PathBuf,
    records: Vec<Value>,
}

/// A session file Codeg made for one operation, and the id Pi reported for
/// it: removed only while its header still names that session.
struct Owned {
    file: PathBuf,
    session_id: String,
}

/// The session id and file Pi reported for a fork.
type Reported = (String, Option<PathBuf>);

/// The fork Pi reported, when its file is there and is that session: Pi
/// writes no file for a branch without a reply, and would give it a new id
/// on the next open.
async fn validated(session_id: String, file: Option<PathBuf>) -> Result<Replacement, DriverError> {
    let Some(file) = file else {
        return Err(request_failure(format!(
            "pi reported no file for session {session_id}"
        )));
    };
    let records = read_records(file.clone()).await;
    match session::header_id(&records) {
        Some(id) if id == session_id => Ok(Replacement {
            session_id,
            file,
            records,
        }),
        Some(id) => Err(request_failure(format!(
            "{} holds session {id}, not {session_id}",
            file.display()
        ))),
        None => Err(request_failure(format!(
            "pi did not write {} for session {session_id}",
            file.display()
        ))),
    }
}

/// Remove `owned`, a file Codeg made and nobody was told of, when its
/// header still names the session Pi reported for it; never `keep` (the
/// session's own file), never a file Codeg can't prove it made.
async fn discard(owned: &Owned, keep: &Path) {
    let file = owned.file.as_path();
    if file == keep {
        return;
    }
    let records = read_records(owned.file.clone()).await;
    if session::header_id(&records) != Some(owned.session_id.as_str()) {
        tracing::debug!(
            target: "codeg_lib::drivers::pi",
            file = %file.display(),
            session = %owned.session_id,
            "left a pi session file that isn't the one codeg made"
        );
        return;
    }
    if let Err(error) = tokio::fs::remove_file(file).await {
        if error.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!(
                target: "codeg_lib::drivers::pi",
                file = %file.display(),
                %error,
                "could not remove a pi session file codeg made"
            );
        }
    }
}

/// What a fork process left, checked ([`validated`]). The `--fork` copy
/// Codeg made on the way goes, unless it is the fork itself (no cut) or
/// sits where Pi reported the fork: nothing at a reported path is removed.
async fn settle_fork(
    copy: Option<Owned>,
    reported: Result<Reported, DriverError>,
    keep: &Path,
) -> Result<Replacement, DriverError> {
    let (at, checked) = match reported {
        Ok((session_id, file)) => (file.clone(), validated(session_id, file).await),
        Err(error) => (None, Err(error)),
    };
    if let Some(copy) = copy {
        if at.as_deref() != Some(copy.file.as_path()) {
            discard(&copy, keep).await;
        }
    }
    checked
}

impl PiDriver {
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

    fn live(&self) -> Option<Arc<Live>> {
        self.live.borrow().clone()
    }

    fn live_or_closed(&self) -> Result<Arc<Live>, DriverError> {
        self.live().ok_or(DriverError::Closed)
    }

    fn install(&self, live: Arc<Live>) {
        self.live.send_replace(Some(live));
    }

    /// Start a process for `start`, check it opened the plan, apply the
    /// initial options, and run its actor. The caller installs it.
    /// `require_model`: a replacement (fork / rewind) that doesn't run
    /// `plan_model` after the switch is refused; an ordinary open runs on
    /// whatever Pi applied and reports it.
    async fn open_process(
        &self,
        start: Start,
        open: OpenSession,
        plan_model: Option<ModelRef>,
        require_model: bool,
        records: Option<Vec<Value>>,
        replay: bool,
    ) -> Result<(SessionOpened, Arc<Live>), DriverError> {
        let instructions = instructions_of(&open).await?;
        let mut spec = session::launch_spec(
            &self.launch,
            &open.cwd,
            &start,
            &open.trust,
            instructions.as_deref(),
        );
        let limit = Limit::of(&self.launch);
        if let Some(one_shot) = &open.one_shot {
            spec.args.extend(session::one_shot_args(one_shot));
            // No server to register, so only a limited launch has a use for
            // the Codeg extension.
            if limit.is_some() {
                self.load_extension(&mut spec, &[]).await?;
            }
        } else {
            // The Codeg extension and the servers it registers: every process
            // that runs the session (a pi-acp-era one too) loads it.
            self.load_extension(&mut spec, &open.mcp_servers).await?;
        }
        let starts_on = limit
            .as_ref()
            .and_then(|limit| limit.starts_on(plan_model.as_ref()));
        if let Some(model) = starts_on {
            spec.args
                .extend([source::MODEL_FLAG.to_owned(), model.to_string()]);
        }
        let (transport, mut inbound) = self.spawner.spawn(&spec).map_err(|error| {
            DriverError::failed(limits::transport_failure(format!(
                "could not start {}: {error}",
                spec.program.display()
            )))
        })?;
        let transport = Arc::new(transport);
        *lock(&self.started) = Some(Arc::clone(&transport));
        error_output::share(&self.ctx.events, transport.stderr());
        let state = match transport
            .request_within(json!({"type": "get_state"}), RESPONSE_WAIT)
            .await
        {
            Ok(response) if response.success => response.data,
            Ok(response) => {
                transport.shutdown().await;
                return Err(DriverError::failed(limits::command_failure(
                    "get_state",
                    &response.error_text(),
                )));
            }
            Err(_) => {
                // Pi exited before it answered (a missing `-e` extension,
                // a bad flag): say why, from its stderr.
                let why = startup_exit(&mut inbound).await;
                transport.shutdown().await;
                if matches!(start, Start::ResumeId { .. }) && why.contains(NO_SESSION_FOUND) {
                    // Pi writes a session's file with its first message: a
                    // chat never prompted has none.
                    let mut failure = Failure::new(FailureClass::Request, why);
                    failure.native_code = Some(SessionTarget::NOT_FOUND.to_owned());
                    return Err(DriverError::failed(failure));
                }
                if let Some(limit) = limit.filter(|_| why.contains(source::NO_SUCH_MODEL)) {
                    // Pi doesn't know the provider the source runs on.
                    tracing::warn!(
                        target: "codeg_lib::drivers::pi",
                        instance = %self.launch.instance,
                        %why,
                        "pi has no model of the source's provider"
                    );
                    return Err(DriverError::failed(limit.refusal()));
                }
                return Err(DriverError::failed(limits::transport_failure(format!(
                    "pi did not start: {why}"
                ))));
            }
        };
        let mut opened = OpenedState::of(&state);
        let settled = settle_opened(
            &transport,
            &mut opened,
            &start,
            plan_model.as_ref(),
            require_model,
            limit.as_ref(),
            &open,
        )
        .await;
        match settled {
            Ok(initial_options) => {
                self.start_session(
                    transport,
                    inbound,
                    opened,
                    start,
                    open,
                    instructions,
                    records,
                    replay,
                    initial_options,
                )
                .await
            }
            Err(error) => {
                transport.shutdown().await;
                Err(error)
            }
        }
    }

    /// Load Codeg's extension in the process `spec` is for, with the
    /// `servers` it registers.
    async fn load_extension(
        &self,
        spec: &mut LaunchSpec,
        servers: &[McpServer],
    ) -> Result<(), DriverError> {
        let root = self.extension_root.clone();
        let written = tokio::task::spawn_blocking(move || extension::ensure(&root))
            .await
            .unwrap_or_else(|error| Err(std::io::Error::other(error.to_string())));
        let file = written.map_err(|error| {
            DriverError::failed(limits::transport_failure(format!(
                "could not write codeg's pi extension under {}: {error}",
                self.extension_root.display()
            )))
        })?;
        extension::apply(spec, &file, servers);
        Ok(())
    }

    /// The session of a process that opened its plan: its state, its
    /// history when replayed, its actor.
    #[allow(clippy::too_many_arguments)]
    async fn start_session(
        &self,
        transport: Arc<Transport>,
        inbound: mpsc::UnboundedReceiver<Inbound>,
        opened: OpenedState,
        start: Start,
        open: OpenSession,
        instructions: Option<TempPath>,
        records: Option<Vec<Value>>,
        replay: bool,
        initial_options: Vec<InitialOptionResult>,
    ) -> Result<(SessionOpened, Arc<Live>), DriverError> {
        let resumed = matches!(start, Start::Resume { .. } | Start::ResumeId { .. });
        let records = match (records, &opened.session_file) {
            (None, Some(file)) if resumed => Some(read_records(file.clone()).await),
            (records, _) => records,
        };
        // Live item IDs are history's: keyed by the file's header id.
        let header = records
            .as_deref()
            .filter(|_| resumed)
            .and_then(session::header_id)
            .map(str::to_owned);
        // Pi may open a session of its own in the place of a file it doesn't take.
        let reports = opened.session_id.as_deref();
        let copied = self.copied.swap(false, Ordering::AcqRel);
        if copied && (header.is_none() || reports != header.as_deref()) {
            let why = format!("pi opened {reports:?} for the copy of {header:?}");
            transport.shutdown().await;
            return Err(request_failure(why));
        }
        let session_id = header
            .or_else(|| opened.session_id.clone())
            .or_else(|| start.expected_id().map(str::to_owned))
            .unwrap_or_default();
        if session_id.is_empty() {
            transport.shutdown().await;
            return Err(request_failure("pi reported no session id"));
        }

        let limit = Limit::of(&self.launch);
        let models = query_list(&transport, "get_available_models", "models").await;
        let models = match &limit {
            Some(limit) => limit.own(models),
            None => models,
        };
        let levels = query_levels(&transport).await;
        let enabled_models = tokio::task::spawn_blocking({
            let (launch, cwd) = (self.launch.clone(), open.cwd.clone());
            move || scope::enabled_models(&launch, &cwd)
        })
        .await
        .ok()
        .flatten();
        let binding = self.launch.credential_binding.clone();
        let mut projector =
            Projector::new(open.segment.clone(), session_id.clone(), binding.clone());
        if let (true, Some(records)) = (resumed, records.as_deref()) {
            projector.claim_existing(records);
        }
        let history_file = opened.session_file.clone().or(match &start {
            Start::Resume { file } => Some(file.clone()),
            _ => None,
        });
        let state = State {
            session_id: session_id.clone(),
            session_file: opened.session_file.clone(),
            projector,
            turns: TurnState::default(),
            closing: false,
            compacting: opened.compacting,
            compact_request: None,
            compact_turn: None,
            dialogs: Dialogs::new(self.fence),
            stopped: None,
            model: opened.model.clone(),
            context_window: opened.context_window,
            context_used: None,
            reasoning: opened.reasoning,
            thinking_level: opened.thinking_level.clone(),
            models,
            enabled_models,
            limit,
            levels,
        };
        let options = build_options(&state);
        let shared = Arc::new(Shared {
            fence: self.fence,
            ctx: self.ctx.clone(),
            binding,
            state: Mutex::new(state),
            changed: Notify::new(),
            silent: AtomicBool::new(false),
            notices: AtomicU64::new(0),
            unknown: Unknowns::new(&self.launch.instance),
        });

        if replay {
            // History first, as history reads the file (its active branch,
            // keyed by its header id), then whatever the process sends.
            let history = match history_file {
                Some(path) => history_items(path, open.segment.clone()).await,
                None => Vec::new(),
            };
            shared.deliver(history.into_iter().map(Effect::Event));
        }
        // A folder whose own config Pi skips without anyone asked: say so,
        // once per open.
        let skipped = tokio::task::spawn_blocking({
            let (launch, cwd, trust) = (self.launch.clone(), open.cwd.clone(), open.trust.clone());
            move || trust::skipped(&launch, &cwd, &trust)
        })
        .await
        .ok()
        .flatten();
        if let Some(path) = skipped {
            let effect = {
                let state = shared.lock();
                shared.coded_notice(
                    &state,
                    NoticeSeverity::Info,
                    format!("Pi skips the config of {path}: the folder isn't trusted"),
                    None,
                    Some(NoticeCode::FolderConfigSkipped),
                    BTreeMap::from([("path".to_owned(), path)]),
                )
            };
            shared.deliver([effect]);
        }

        let (ended_tx, ended) = watch::channel(None);
        tokio::spawn(run_actor(shared.clone(), transport.clone(), inbound, ended_tx));
        if open.one_shot.is_none() {
            let (shared, transport) = (shared.clone(), transport.clone());
            let (launch, cwd) = (self.launch.clone(), open.cwd.clone());
            tokio::spawn(async move { tell_commands(&shared, &transport, launch, cwd).await });
        }
        let live = Arc::new(Live {
            shared,
            transport,
            ended,
            open,
            _instructions: instructions,
        });
        Ok((
            SessionOpened {
                session_id,
                capabilities: self.declared,
                options,
                initial_options,
            },
            live,
        ))
    }

    /// Open an existing session: by its file, found the way history finds
    /// it when not given.
    async fn open_existing(
        &self,
        fence: Fence,
        resume: ResumeSession,
        replay: bool,
    ) -> Result<SessionOpened, DriverError> {
        self.check(fence)?;
        let _lifecycle = self.lifecycle.lock().await;
        self.refuse_second_session()?;
        // By its absolute path: `--session` resolves a relative one against
        // the cwd.
        let file = match resume.store.clone() {
            Some(file) => Some(std::path::absolute(&file).unwrap_or(file)),
            None => {
                let dir = session::sessions_dir(&self.launch);
                let id = resume.session_id.clone();
                tokio::task::spawn_blocking(move || {
                    dir.and_then(|dir| pi_session_file(&dir, &id))
                })
                .await
                .ok()
                .flatten()
            }
        };
        let records = match &file {
            Some(path) => Some(read_records(path.clone()).await).filter(|r| !r.is_empty()),
            None => None,
        };
        let start = match (&file, &records) {
            // RPC exits on a session without a cwd: fork it into this folder.
            (Some(file), Some(records)) if !session::header_has_cwd(records) => Start::Fork {
                from: file.clone(),
                session_id: session::new_session_id(),
            },
            (Some(file), _) => Start::Resume { file: file.clone() },
            (None, _) => Start::ResumeId {
                session_id: resume.session_id.clone(),
            },
        };
        let plan_model = initial_model(&resume.open)
            .or_else(|| records.as_deref().and_then(session::last_model));
        let (opened, live) = self
            .open_process(start, resume.open, plan_model, false, records, replay)
            .await?;
        self.install(live);
        Ok(opened)
    }

    fn refuse_second_session(&self) -> Result<(), DriverError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(DriverError::Closed);
        }
        if self.live().is_some() {
            return Err(request_failure("this driver already has a pi session open"));
        }
        Ok(())
    }

    /// Stop `live`'s process (stdin closed, the grace, then the kill) and
    /// wait until its actor has handled the exit; then it is silent.
    async fn stop_live(live: &Live) {
        live.shared.lock().closing = true;
        live.transport.shutdown().await;
        let mut ended = live.ended.clone();
        let _ = tokio::time::timeout(ACTOR_STOP_WAIT, ended.wait_for(Option::is_some)).await;
        live.shared.silent.store(true, Ordering::Release);
    }

    /// A process forking `file` (`--fork`, a copy under a fresh id), then,
    /// at the user entry `at_entry` when given, branching the copy before
    /// that message (RPC `fork`); stopped once Pi has written the fork. The
    /// copy, once Pi reported it, comes back whatever else failed, so it is
    /// removed or kept, never lost.
    async fn fork_process(
        &self,
        file: &Path,
        at_entry: Option<&str>,
        open: &OpenSession,
    ) -> (Option<Owned>, Result<Reported, DriverError>) {
        let start = Start::Fork {
            from: file.to_path_buf(),
            session_id: session::new_session_id(),
        };
        let instructions = match instructions_of(open).await {
            Ok(instructions) => instructions,
            Err(error) => return (None, Err(error)),
        };
        let mut spec = session::launch_spec(
            &self.launch,
            &open.cwd,
            &start,
            &open.trust,
            instructions.as_deref(),
        );
        // It only forks, so it needs no server. But the extension is what
        // takes the source's key out of its environment, and without it Pi
        // doesn't know the provider the session ran on.
        if Limit::of(&self.launch).is_some() {
            if let Err(error) = self.load_extension(&mut spec, &[]).await {
                return (None, Err(error));
            }
        }
        let (transport, mut inbound) = match self.spawner.spawn(&spec) {
            Ok(spawned) => spawned,
            Err(error) => {
                let failure = limits::transport_failure(format!(
                    "could not start {}: {error}",
                    spec.program.display()
                ));
                return (None, Err(DriverError::failed(failure)));
            }
        };
        // Its frames go nowhere: it only forks.
        tokio::spawn(async move { while inbound.recv().await.is_some() {} });
        let mut copy = None;
        let result = fork_steps(&transport, &start, at_entry, &mut copy).await;
        transport.shutdown().await;
        (copy, result)
    }

    /// The model and thinking level the session runs with now, as initial
    /// options for the process that replaces it.
    fn current_options(live: &Live) -> (OpenSession, Option<ModelRef>) {
        let state = live.shared.lock();
        let mut open = live.open.clone();
        open.initial_options
            .retain(|option| option.id != MODEL_OPTION && option.id != THOUGHT_OPTION);
        if let Some(model) = &state.model {
            open.initial_options.push(InitialOption {
                id: MODEL_OPTION.to_owned(),
                value: OptionValue::String(model.to_string()),
            });
        }
        if let Some(level) = &state.thinking_level {
            open.initial_options.push(InitialOption {
                id: THOUGHT_OPTION.to_owned(),
                value: OptionValue::String(level.clone()),
            });
        }
        (open, state.model.clone())
    }

    /// Replace `live`'s process with one opening `start` (a fork's or a
    /// rewind's session), on the model, thinking level and options the
    /// session runs with now; a model Pi can't restore refuses it. Until
    /// the new process is up the old one goes on, and on failure it stays
    /// the session's, the file `made` for the new one (never `keep`)
    /// removed. Then the old process is stopped as Codeg's (`exited` never
    /// fires for it), its dialogs withdrawn, and the new one installed.
    async fn replace_live(
        &self,
        live: &Arc<Live>,
        start: Start,
        records: Option<Vec<Value>>,
        made: Option<Owned>,
        keep: &Path,
    ) -> Result<SessionOpened, DriverError> {
        let (open, plan_model) = Self::current_options(live);
        let (opened, replacing) = match self
            .open_process(start, open, plan_model, true, records, false)
            .await
        {
            Ok(opened) => opened,
            Err(error) => {
                if let Some(made) = &made {
                    discard(made, keep).await;
                }
                return Err(error);
            }
        };
        // The old process's dialogs (one opened between turns) go with it.
        let orphans = live.shared.lock().dialogs.drain();
        Self::stop_live(live).await;
        self.install(replacing);
        withdraw_dialogs(&self.ctx, self.fence, orphans);
        Ok(opened)
    }
}

/// The file with the instructions of `open`, if it has any.
async fn instructions_of(open: &OpenSession) -> Result<Option<TempPath>, DriverError> {
    let text = open.instructions.clone();
    let Some(text) = text.filter(|text| !text.trim().is_empty()) else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || session::instructions_file(&text))
        .await
        .unwrap_or_else(|error| Err(std::io::Error::other(error.to_string())))
        .map(Some)
        .map_err(|error| {
            DriverError::failed(limits::transport_failure(format!(
                "could not write codeg's instructions for pi: {error}"
            )))
        })
}

/// Check what `get_state` says the process opened against the plan, make
/// one model switch (to the model asked for, else back from one Pi fell
/// back from), read back what it applied, and only then the thinking level
/// (a model switch can reset it). An option Pi ignored is `NotExecuted`,
/// and the options show the model Pi runs (an alias, a provider-prefixed
/// id). Only with `require_model` (a fork / rewind replacement) does a
/// planned model Pi doesn't run refuse the open.
///
/// A launch limited to one provider is held to it: the switch goes to the
/// model of that provider nearest to the plan, and a session that still runs
/// on another provider is refused.
async fn settle_opened(
    transport: &Transport,
    opened: &mut OpenedState,
    start: &Start,
    plan_model: Option<&ModelRef>,
    require_model: bool,
    limit: Option<&Limit>,
    open: &OpenSession,
) -> Result<Vec<InitialOptionResult>, DriverError> {
    let expected_file = match start {
        Start::Resume { file } => Some(file.clone()),
        _ => None,
    };
    // The session and the file are the plan's, or the open is refused.
    let found = session::check_state(opened, start, expected_file.as_deref(), None);
    if let Some(mismatch) = found.into_iter().next() {
        return Err(request_failure(mismatch.to_string()));
    }
    let target = match limit {
        Some(limit) => Some(offered_model(transport, opened, limit, plan_model).await?),
        None => initial_model(open).or_else(|| plan_model.cloned()),
    };
    if let Some(mut target) = target {
        if !runs_on(opened, &target.to_string()) {
            if limit.is_none() && target.id.contains('/') {
                let models = query_list(transport, "get_available_models", "models").await;
                target = ModelRef::among(&models, &target.to_string()).unwrap_or(target);
            }
            let mismatch = Mismatch::Model {
                expected: target.clone(),
                got: opened.model.clone(),
            };
            match set_model(transport, &target).await {
                Ok(()) => read_state(transport, opened).await?,
                Err(error) if require_model => {
                    return Err(request_failure(format!(
                        "{mismatch}, and switching failed: {error}"
                    )));
                }
                // It runs on what Pi chose; the options say which.
                Err(error) => tracing::debug!(
                    target: "codeg_lib::drivers::pi",
                    %mismatch,
                    %error,
                    "pi kept its model"
                ),
            }
        }
    }
    if let Some(limit) = limit.filter(|limit| !limit.allows(opened.model.as_ref())) {
        return Err(DriverError::failed(limit.refusal()));
    }
    if let Some(level) = initial_text(open, THOUGHT_OPTION) {
        if opened.thinking_level.as_deref() != Some(level)
            && set_thinking_level(transport, level).await.is_ok()
        {
            read_state(transport, opened).await?;
        }
    }
    if let Some(expected) = plan_model.filter(|_| require_model) {
        if !runs_on(opened, &expected.to_string()) {
            let mismatch = Mismatch::Model {
                expected: expected.clone(),
                got: opened.model.clone(),
            };
            return Err(request_failure(mismatch.to_string()));
        }
    }
    Ok(open
        .initial_options
        .iter()
        .map(|option| {
            let applied = match (option.id.as_str(), &option.value) {
                (MODEL_OPTION, OptionValue::String(value)) => match (limit, &opened.model) {
                    // The model asked for, at the provider it runs on here.
                    (Some(_), Some(model)) => source::names(value, model),
                    _ => runs_on(opened, value),
                },
                (THOUGHT_OPTION, OptionValue::String(value)) => {
                    opened.thinking_level.as_deref() == Some(value.as_str())
                }
                _ => false,
            };
            InitialOptionResult {
                id: option.id.clone(),
                outcome: if applied {
                    InitialOptionOutcome::Confirmed
                } else {
                    InitialOptionOutcome::NotExecuted
                },
            }
        })
        .collect())
}

/// The model a process limited to one provider is to run on, of those Pi
/// offers.
async fn offered_model(
    transport: &Transport,
    opened: &OpenedState,
    limit: &Limit,
    plan_model: Option<&ModelRef>,
) -> Result<ModelRef, DriverError> {
    let command = json!({"type": "get_available_models"});
    let response = transport
        .request_within(command, RESPONSE_WAIT)
        .await
        .map_err(|error| DriverError::failed(limits::transport_failure(error.to_string())))?;
    if !response.success {
        return Err(DriverError::failed(limits::command_failure(
            "get_available_models",
            &response.error_text(),
        )));
    }
    let offered: Vec<ModelRef> = limit
        .own(list_of(&response.data, "models"))
        .iter()
        .filter_map(ModelRef::of_model)
        .collect();
    limit
        .opens_on(plan_model, opened.model.as_ref(), &offered)
        .cloned()
        .ok_or_else(|| DriverError::failed(limit.refusal()))
}

/// Whether the process runs on the model whose option value is `value`.
fn runs_on(opened: &OpenedState, value: &str) -> bool {
    opened
        .model
        .as_ref()
        .is_some_and(|model| model.to_string() == value)
}

/// What Pi applied after a setter, read back into `opened`.
async fn read_state(transport: &Transport, opened: &mut OpenedState) -> Result<(), DriverError> {
    let applied = get_state(transport).await?;
    opened.model = applied.model;
    opened.context_window = applied.context_window;
    opened.reasoning = applied.reasoning;
    opened.thinking_level = applied.thinking_level;
    Ok(())
}

/// The fork process's commands (see [`PiDriver::fork_process`]): what
/// Pi reported for the fork. `copy` is set as soon as Pi reports the
/// `--fork` copy under the id Codeg minted, before anything can fail.
async fn fork_steps(
    transport: &Transport,
    start: &Start,
    at_entry: Option<&str>,
    copy: &mut Option<Owned>,
) -> Result<Reported, DriverError> {
    let state = get_state(transport).await?;
    if let Some(mismatch) = session::check_state(&state, start, None, None).into_iter().next() {
        return Err(request_failure(mismatch.to_string()));
    }
    if let (Some(file), Some(session_id)) = (&state.session_file, start.expected_id()) {
        *copy = Some(Owned {
            file: file.clone(),
            session_id: session_id.to_owned(),
        });
    }
    let Some(entry) = at_entry else {
        return Ok((state.session_id.unwrap_or_default(), state.session_file));
    };
    let response = transport
        .request_within(json!({"type": "fork", "entryId": entry}), RESPONSE_WAIT)
        .await
        .map_err(|error| DriverError::failed(limits::transport_failure(error.to_string())))?;
    if !response.success {
        return Err(DriverError::failed(limits::command_failure(
            "fork",
            &response.error_text(),
        )));
    }
    if response.data.get("cancelled").and_then(Value::as_bool) == Some(true) {
        return Err(request_failure("pi cancelled the fork"));
    }
    // RPC `fork` rebinds the process to the new file.
    let forked = get_state(transport).await?;
    match forked.session_id {
        Some(id) => Ok((id, forked.session_file)),
        None => Err(request_failure("pi reported no session id after the fork")),
    }
}

async fn get_state(transport: &Transport) -> Result<OpenedState, DriverError> {
    let response = transport
        .request_within(json!({"type": "get_state"}), RESPONSE_WAIT)
        .await
        .map_err(|error| DriverError::failed(limits::transport_failure(error.to_string())))?;
    if !response.success {
        return Err(DriverError::failed(limits::command_failure(
            "get_state",
            &response.error_text(),
        )));
    }
    Ok(OpenedState::of(&response.data))
}

async fn set_model(transport: &Transport, model: &ModelRef) -> Result<(), String> {
    let command = json!({"type": "set_model", "provider": model.provider, "modelId": model.id});
    match transport.request_within(command, RESPONSE_WAIT).await {
        Ok(response) if response.success => Ok(()),
        Ok(response) => Err(response.error_text()),
        Err(error) => Err(error.to_string()),
    }
}

async fn set_thinking_level(transport: &Transport, level: &str) -> Result<(), String> {
    let command = json!({"type": "set_thinking_level", "level": level});
    match transport.request_within(command, RESPONSE_WAIT).await {
        Ok(response) if response.success => Ok(()),
        Ok(response) => Err(response.error_text()),
        Err(error) => Err(error.to_string()),
    }
}

/// `data.<key>` of a query (or `data` itself when it is the list); empty
/// when Pi doesn't answer it.
async fn query_list(transport: &Transport, command: &str, key: &str) -> Vec<Value> {
    match transport
        .request_within(json!({ "type": command }), QUERY_WAIT)
        .await
    {
        Ok(response) if response.success => list_of(&response.data, key),
        _ => Vec::new(),
    }
}

/// `data.<key>`, or `data` itself when it is the list.
fn list_of(data: &Value, key: &str) -> Vec<Value> {
    match data {
        Value::Array(list) => list.clone(),
        data => data
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
    }
}

/// The thinking levels the current model takes.
async fn query_levels(transport: &Transport) -> Vec<String> {
    query_list(transport, "get_available_thinking_levels", "levels")
        .await
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

async fn read_records(path: PathBuf) -> Vec<Value> {
    tokio::task::spawn_blocking(move || session::read_records(&path))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
}

/// The items history reads from the session file at `path`
/// (`parsers::pi`), the IDs the live items bind to.
async fn history_items(path: PathBuf, segment: String) -> Vec<AgentEvent> {
    tokio::task::spawn_blocking(move || pi_session_events(&path, &segment).1)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|event| matches!(event, AgentEvent::ItemUpsert { .. }))
        .collect()
}

/// The item IDs of `events`, each once, in order.
fn upsert_ids(events: Vec<AgentEvent>) -> Vec<ItemId> {
    let mut seen = HashSet::new();
    events
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } => Some(item.id),
            _ => None,
        })
        .filter(|id| seen.insert(id.clone()))
        .collect()
}

/// After a rewind to `before`: each item of `old` before it, and its ID in
/// `new`, which copied its entry under its own session id.
fn retained_rebinds(
    old: &Path,
    new: &Path,
    segment: &str,
    before: &ItemId,
) -> Vec<(ItemId, ItemId)> {
    let (old_session, old_events) = pi_session_events(old, segment);
    let (new_session, new_events) = pi_session_events(new, segment);
    let in_new: HashSet<ItemId> = upsert_ids(new_events).into_iter().collect();
    let old_prefix = format!("{segment}:pi:{old_session}:");
    let new_prefix = format!("{segment}:pi:{new_session}:");
    upsert_ids(old_events)
        .into_iter()
        .take_while(|id| id != before)
        .filter_map(|id| {
            let rest = id.as_str().strip_prefix(&old_prefix)?;
            let to = ItemId::new(format!("{new_prefix}{rest}"));
            (to != id && in_new.contains(&to)).then_some((id, to))
        })
        .collect()
}

/// Why a process that never answered `get_state` exited: its exit report
/// and stderr notices.
async fn startup_exit(inbound: &mut mpsc::UnboundedReceiver<Inbound>) -> String {
    let mut notices = Vec::new();
    let report = tokio::time::timeout(STARTUP_EXIT_WAIT, async {
        while let Some(message) = inbound.recv().await {
            match message {
                Inbound::Notice(notice) => notices.push(notice.text),
                Inbound::Exited(report) => return Some(report),
                Inbound::Event(_) => {}
            }
        }
        None
    })
    .await
    .ok()
    .flatten();
    let mut why = report.map_or_else(|| "no answer".to_owned(), |report| report.describe());
    for notice in notices {
        if !why.contains(&notice) {
            why.push_str("; ");
            why.push_str(&notice);
        }
    }
    why
}

/// The initial `model` option, as a model.
fn initial_model(open: &OpenSession) -> Option<ModelRef> {
    initial_text(open, MODEL_OPTION).and_then(ModelRef::parse)
}

/// The initial option `id`'s text value.
fn initial_text<'o>(open: &'o OpenSession, id: &str) -> Option<&'o str> {
    open.initial_options
        .iter()
        .find(|option| option.id == id)
        .and_then(|option| match &option.value {
            OptionValue::String(value) => Some(value.as_str()),
            OptionValue::Bool(_) => None,
        })
}

/// The option catalog with current values: the model, and the thinking
/// level when the model reasons. The models are the ones Pi's `enabledModels`
/// keeps to, and always the one in effect.
fn build_options(state: &State) -> Vec<ConfigOption> {
    let current = state.model.as_ref().map(ToString::to_string);
    let shown = |provider: &str| match &state.limit {
        Some(limit) => limit.shown(provider).to_owned(),
        None => provider.to_owned(),
    };
    let mut rows = Vec::new();
    let mut choices: Vec<ConfigChoice> = state
        .models
        .iter()
        .filter_map(|model| {
            let model_ref = ModelRef::of_model(model)?;
            let name = str_of(model, "name").unwrap_or(model_ref.id.as_str());
            rows.push(ModelRow::new(&model_ref.provider, &model_ref.id, name));
            Some(ConfigChoice {
                value: model_ref.to_string(),
                name: format!("{} / {name}", shown(&model_ref.provider)),
                description: None,
                model_id: Some(model_ref.id.clone()),
                context_window: model.get("contextWindow").and_then(Value::as_u64),
            })
        })
        .collect();
    let patterns = state.enabled_models.as_deref().unwrap_or_default();
    if let Some(scope) = scope::models_in(patterns, &rows) {
        choices.retain(|choice| {
            Some(&choice.value) == current.as_ref() || scope.contains(&choice.value)
        });
    }
    if let Some(model) = &state.model {
        let value = model.to_string();
        if !choices.iter().any(|choice| choice.value == value) {
            choices.insert(
                0,
                ConfigChoice {
                    value,
                    name: format!("{} / {}", shown(&model.provider), model.id),
                    description: None,
                    model_id: Some(model.id.clone()),
                    context_window: state.context_window,
                },
            );
        }
    }
    let mut options = vec![ConfigOption {
        id: MODEL_OPTION.to_owned(),
        name: "Model".to_owned(),
        description: None,
        category: OptionCategory::Model,
        kind: OptionKind::Select {
            value: current,
            choices,
        },
        apply: OptionApply::Live,
        recommended: None,
        pending: None,
        value_source: ValueSource::Applied,
        disabled_reason: None,
        model_levels: BTreeMap::new(),
    }];
    let levels: Vec<String> = if state.levels.is_empty() {
        state.thinking_level.iter().cloned().collect()
    } else {
        state.levels.clone()
    };
    if state.reasoning || levels.len() > 1 {
        options.push(ConfigOption {
            id: THOUGHT_OPTION.to_owned(),
            name: "Thinking".to_owned(),
            description: None,
            category: OptionCategory::ThoughtLevel,
            kind: OptionKind::Select {
                value: state.thinking_level.clone(),
                choices: levels
                    .into_iter()
                    .map(|level| ConfigChoice {
                        name: level.clone(),
                        value: level,
                        description: None,
                        model_id: None,
                        context_window: None,
                    })
                    .collect(),
            },
            apply: OptionApply::Live,
            recommended: None,
            pending: None,
            value_source: ValueSource::Applied,
            disabled_reason: None,
            model_levels: BTreeMap::new(),
        });
    }
    options
}

/// The tokens in use after an assistant message.
fn context_used(message: &Value) -> Option<u64> {
    let usage = message.get("usage")?;
    let field = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    let used = match field("totalTokens") {
        0 => field("input") + field("output") + field("cacheRead") + field("cacheWrite"),
        total => total,
    };
    (used > 0).then_some(used)
}

/// The context window in use after an assistant message.
fn context_usage(message: &Value, size: Option<u64>) -> Option<ContextUsage> {
    let size = size?;
    context_used(message).map(|used| ContextUsage { used, size })
}

/// The entry id an item ID of this session names, when it is durable.
fn entry_of(item: &ItemId, session_id: &str) -> Option<String> {
    let marker = format!(":pi:{session_id}:");
    let at = item.as_str().find(&marker)? + marker.len();
    let entry = item.as_str()[at..].split(':').next()?;
    (!entry.is_empty() && !entry.starts_with('~') && !entry.starts_with('#'))
        .then(|| entry.to_owned())
}

fn is_user_record(record: &Value) -> bool {
    str_of(record, "type") == Some("message")
        && record
            .get("message")
            .is_some_and(|message| str_of(message, "role") == Some("user"))
}

/// The first user message entry after `entry` on the active branch
/// (`active`, [`session::active_records`]).
fn user_entry_after(active: &[&Value], entry: &str) -> Option<String> {
    let at = active
        .iter()
        .position(|record| str_of(record, "id") == Some(entry))?;
    active[at + 1..]
        .iter()
        .find(|record| is_user_record(record))
        .and_then(|record| str_of(record, "id"))
        .map(str::to_owned)
}

/// Whether `entry` is a user message on the active branch.
fn is_user_entry(active: &[&Value], entry: &str) -> bool {
    active
        .iter()
        .any(|record| str_of(record, "id") == Some(entry) && is_user_record(record))
}

/// The first user message entry of the active branch: a branch before it
/// holds no reply, so Pi never writes it.
fn first_user_entry<'v>(active: &[&'v Value]) -> Option<&'v str> {
    active
        .iter()
        .copied()
        .find(|record| is_user_record(record))
        .and_then(|record| str_of(record, "id"))
}

// ---------------------------------------------------------------------------
// The session actor.
// ---------------------------------------------------------------------------

async fn run_actor(
    shared: Arc<Shared>,
    transport: Arc<Transport>,
    mut inbound: mpsc::UnboundedReceiver<Inbound>,
    ended: watch::Sender<Option<Ended>>,
) {
    let mut report = None;
    while let Some(message) = inbound.recv().await {
        match message {
            Inbound::Event(event) => handle_event(&shared, &transport, event).await,
            Inbound::Notice(notice) => handle_notice(&shared, notice),
            Inbound::Exited(exited) => {
                report = Some(exited);
                break;
            }
        }
    }
    let report = report.unwrap_or(ExitReport {
        status: None,
        stderr: String::new(),
    });
    // Told only once everything it settled is delivered.
    let how = handle_exit(&shared, report).await;
    let _ = ended.send(Some(how));
}

fn handle_notice(shared: &Shared, notice: StderrNotice) {
    let effect = {
        let state = shared.lock();
        shared.notice(&state, notice.severity, notice.text, notice.detail)
    };
    shared.deliver([effect]);
}

async fn handle_event(shared: &Arc<Shared>, transport: &Arc<Transport>, event: Value) {
    let kind = str_of(&event, "type").unwrap_or_default().to_owned();
    // `message_update` carries no `message`: `Null`, the stream goes on.
    let message = event.get("message").cloned().unwrap_or(Value::Null);
    let role = str_of(&message, "role").map(str::to_owned);

    // A run nobody prompted is the agent's turn; ask for it first, so the
    // items the run opens carry it.
    let own = {
        let state = shared.lock();
        match (kind.as_str(), role.as_deref()) {
            ("agent_start", _) => state.turns.agent_start_is_own(),
            ("message_start", Some("user")) => {
                state.turns.user_message_is_own(is_extension_message(&message))
            }
            _ => false,
        }
    };
    let agent_turn = if own {
        shared.ctx.turns.agent_turn_started(shared.fence)
    } else {
        None
    };

    let mut effects: Vec<Effect> = Vec::new();
    let mut follow_ups: Vec<FollowUp> = Vec::new();
    let mut bind = false;
    let mut dialog: Option<Incoming> = None;
    {
        let mut guard = shared.lock();
        let state = &mut *guard;
        if kind == "message_start" {
            if let Some(turn) = agent_turn.clone() {
                state.turns.agent_turn(turn);
            }
        }
        let turn_id = state.turn_id();
        match kind.as_str() {
            "agent_start" => state.turns.on_agent_start(agent_turn),
            "message_start" => match role.as_deref() {
                Some("user") => {
                    let (source, op_id, turn_id, found) =
                        state.turns.on_user_message(is_extension_message(&message));
                    effects.extend(found);
                    effects.extend(events(state.projector.user_started(
                        &message,
                        source,
                        op_id,
                        turn_id.as_ref(),
                    )));
                }
                Some("assistant") => effects.extend(events(
                    state.projector.assistant_started(&message, turn_id.as_ref()),
                )),
                _ => {}
            },
            "message_update" => {
                let update = event.get("assistantMessageEvent").unwrap_or(&Value::Null);
                effects.extend(events(state.projector.assistant_update(
                    &message,
                    update,
                    turn_id.as_ref(),
                )));
            }
            "message_end" => {
                if role.as_deref() == Some("assistant") {
                    state.turns.on_assistant_end(&message);
                    if let Some(usage) = context_usage(&message, state.context_window) {
                        state.context_used = Some(usage.used);
                        effects.push(patch(SessionPatch {
                            context_usage: Some(usage),
                            ..SessionPatch::default()
                        }));
                    }
                }
                effects.extend(events(state.projector.message_ended(
                    &message,
                    turn_id.as_ref(),
                    UserMessageSource::Agent,
                    None,
                )));
                bind = matches!(
                    role.as_deref(),
                    Some("user" | "assistant" | "custom" | "bashExecution")
                );
            }
            "tool_execution_start" => {
                effects.extend(events(state.projector.tool_started(&event)))
            }
            "tool_execution_update" => {
                effects.extend(events(state.projector.tool_updated(&event)))
            }
            "tool_execution_end" => effects.extend(events(state.projector.tool_ended(&event))),
            "agent_settled" => {
                let aborted = event.get("aborted").and_then(Value::as_bool) == Some(true);
                // Items close before the turn ends.
                effects.extend(events(state.projector.settle(aborted)));
                effects.extend(state.turns.on_settled(aborted, &shared.binding));
            }
            "queue_update" => state
                .turns
                .on_queue_update(len_of(&event, "steering"), len_of(&event, "followUp")),
            // The answers sent with `echo`, in their place among the events.
            "response" => {
                let request = str_of(&event, "id").unwrap_or_default();
                let success = event.get("success").and_then(Value::as_bool) == Some(true);
                let data = event.get("data").unwrap_or(&Value::Null);
                match str_of(&event, "command") {
                    Some("prompt") => {
                        let answer = if success {
                            Answer::Disposition(str_of(data, "disposition"))
                        } else {
                            Answer::Refused(str_of(&event, "error").unwrap_or("pi refused it"))
                        };
                        let (found, follow) = state.turns.on_response(request, answer);
                        effects.extend(found);
                        follow_ups.extend(follow);
                    }
                    Some("clear_queue") if success => {
                        effects.extend(state.turns.on_queue_cleared())
                    }
                    Some("compact")
                        if state.compact_request.as_deref() == Some(request) =>
                    {
                        state.compact_request = None;
                    }
                    _ => {}
                }
            }
            "compaction_start" => {
                state.compacting = true;
                effects.extend(events(state.projector.compaction_started(turn_id.as_ref())));
            }
            "compaction_end" => {
                state.compacting = false;
                let (compacted, outcome) = state.projector.compaction_ended(&event);
                effects.extend(events(compacted));
                // A manual one's refusal is `compact`'s to report.
                if let Some(error) = outcome
                    .error
                    .filter(|_| outcome.reason.as_deref() != Some("manual"))
                {
                    effects.push(shared.notice(state, NoticeSeverity::Warning, error, None));
                }
                bind = true;
            }
            "auto_retry_start" => {
                let next_at = event
                    .get("delayMs")
                    .and_then(Value::as_i64)
                    .map(|delay| Utc::now() + chrono::Duration::milliseconds(delay));
                effects.push(patch(SessionPatch {
                    retry: Some(Some(RetryStatus {
                        attempt: event
                            .get("attempt")
                            .and_then(Value::as_u64)
                            .and_then(|n| u32::try_from(n).ok()),
                        max_attempts: event
                            .get("maxAttempts")
                            .and_then(Value::as_u64)
                            .and_then(|n| u32::try_from(n).ok()),
                        next_at,
                        message: str_of(&event, "errorMessage").map(str::to_owned),
                        limit: None,
                    })),
                    ..SessionPatch::default()
                }));
            }
            "auto_retry_end" => effects.push(patch(SessionPatch {
                retry: Some(None),
                ..SessionPatch::default()
            })),
            "entry_appended" => {
                let entry = event.get("entry").unwrap_or(&Value::Null);
                effects.extend(events(state.projector.entry_appended(entry, turn_id.as_ref())));
            }
            "thinking_level_changed" => {
                if let Some(level) = str_of(&event, "level") {
                    state.thinking_level = Some(level.to_owned());
                    effects.push(patch(SessionPatch {
                        options: Some(build_options(state)),
                        ..SessionPatch::default()
                    }));
                }
            }
            "extension_error" => {
                let text = extension_failure(&event);
                effects.push(shared.notice(state, NoticeSeverity::Error, text, None));
            }
            // Named by `/name` or by an extension; Pi doesn't title sessions
            // on its own.
            "session_info_changed" => {
                let name = str_of(&event, "name").map(str::trim);
                if let Some(name) = name.filter(|name| !name.is_empty()) {
                    effects.push(patch(SessionPatch {
                        title: Some(name.to_owned()),
                        ..SessionPatch::default()
                    }));
                }
            }
            "extension_ui_request" => match state.dialogs.on_request(&event, turn_id.clone()) {
                Incoming::Notice { severity, text } => {
                    effects.push(shared.notice(state, severity, text, None));
                }
                Incoming::Open { request, .. } if state.is_stopping(turn_id.as_ref()) => {
                    let id = request.request_id.as_str();
                    state.dialogs.expire(id);
                    let frame = requests::cancelled(id);
                    dialog = Some(Incoming::Refuse { frame });
                }
                Incoming::Open {
                    request,
                    timeout,
                    tool,
                } => {
                    // The tool call it is the approval of: awaiting it now.
                    if let Some(item) = tool.as_ref().and_then(|id| state.projector.held(id)) {
                        effects.push(Effect::Event(AgentEvent::ItemUpsert { item: item.clone() }));
                    }
                    dialog = Some(Incoming::Open {
                        request,
                        timeout,
                        tool,
                    });
                }
                Incoming::Refuse { frame } => {
                    let method = str_of(&event, "method").unwrap_or("a dialog without a method");
                    let told = shared.unknown.declined(method, turn_id);
                    effects.extend(told.map(Effect::Event));
                    dialog = Some(Incoming::Refuse { frame });
                }
                Incoming::Ignore => {}
            },
            // Known, with nothing to show. `agent_end` is no end: a retry may
            // follow.
            "turn_start"
            | "turn_end"
            | "agent_end"
            | "summarization_retry_scheduled"
            | "summarization_retry_attempt_start"
            | "summarization_retry_finished"
            | "bash_execution_update" => {}
            "" => shared.unknown.frame("an event without a type"),
            newer => shared.unknown.frame(newer),
        }
    }
    shared.deliver(effects);
    match dialog {
        Some(Incoming::Open {
            request, timeout, ..
        }) => open_dialog(shared, transport, request, timeout).await,
        Some(Incoming::Refuse { frame }) => {
            let _ = transport.write(&frame).await;
        }
        _ => {}
    }
    // Dialogs of a turn that ended, should Pi still wait on them.
    let cancels = shared.lock().dialogs.take_cancels();
    for id in cancels {
        let _ = transport.write(&requests::cancelled(&id)).await;
    }
    for follow_up in follow_ups {
        // Nobody waits on these answers; `clear_queue`'s reaches the actor.
        let _ = match follow_up {
            FollowUp::Abort => transport.send(json!({"type": "abort"})).await,
            FollowUp::ClearQueue => {
                let id = transport.reserve_id();
                transport
                    .send_as(id, json!({"type": "clear_queue"}), true)
                    .await
            }
        };
    }
    if bind {
        bind_entries(shared, transport).await;
    }
}

/// Publish the dialog `request`. One the broker won't hold (a stale fence)
/// is answered `cancelled`, so Pi doesn't wait on it; one Pi gives up on
/// after `timeout` is withdrawn then.
async fn open_dialog(
    shared: &Arc<Shared>,
    transport: &Transport,
    request: Request,
    timeout: Option<Duration>,
) {
    let id = request.request_id.clone();
    let opened = !shared.silent.load(Ordering::Acquire)
        && shared.ctx.requests.open(shared.fence, request);
    if !opened {
        let lapsed = shared.lock().dialogs.expire(id.as_str());
        if lapsed.is_some() {
            let _ = transport.write(&requests::cancelled(id.as_str())).await;
        }
        return;
    }
    let Some(after) = timeout else {
        return;
    };
    let shared = shared.clone();
    tokio::spawn(async move {
        tokio::time::sleep(after).await;
        // Pi resolved it on its own, saying nothing.
        let Some(lapsed) = shared.lock().dialogs.expire(id.as_str()) else {
            return;
        };
        if shared.silent.load(Ordering::Acquire) {
            return;
        }
        shared
            .ctx
            .requests
            .withdraw(shared.fence, &id, CancelCause::TimedOut);
        let held = {
            let state = shared.lock();
            lapsed
                .tool
                .as_ref()
                .and_then(|tool| state.projector.held(tool).cloned())
        };
        shared.deliver(held.map(|item| Effect::Event(AgentEvent::ItemUpsert { item })));
    });
}

/// Bind live items to the entries Pi has persisted (`get_entries`). When it
/// doesn't answer, or more than a line may hold, they are read from its file:
/// the next answer starts behind what is bound now.
async fn bind_entries(shared: &Shared, transport: &Transport) {
    let (since, file) = {
        let state = shared.lock();
        if !state.projector.has_unbound() {
            return;
        }
        let since = state.projector.cursor().map(str::to_owned);
        (since, state.session_file.clone())
    };
    let mut command = json!({"type": "get_entries"});
    if let Some(since) = &since {
        command["since"] = Value::String(since.clone());
    }
    let mut response = transport.request_within(command, QUERY_WAIT).await;
    if since.is_some() && matches!(&response, Ok(answer) if !answer.success) {
        response = transport
            .request_within(json!({"type": "get_entries"}), QUERY_WAIT)
            .await;
    }
    let entries = match response {
        Ok(answer) if answer.success => answer
            .data
            .get("entries")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        _ => match file {
            Some(file) => read_records(file).await,
            None => return,
        },
    };
    let bound = shared.lock().projector.bind(&entries);
    shared.deliver(events(bound));
}

/// The process is gone: bind what is left from the file, settle the items
/// and every turn Codeg holds open. How it ended.
async fn handle_exit(shared: &Shared, report: ExitReport) -> Ended {
    let file = shared.lock().session_file.clone();
    let records = match file {
        Some(path) => read_records(path).await,
        None => Vec::new(),
    };
    let mut effects: Vec<Effect> = Vec::new();
    let (orphans, ended) = {
        let mut guard = shared.lock();
        let state = &mut *guard;
        state.compacting = false;
        state.compact_request = None;
        // Its dialogs went with it.
        let orphans = state.dialogs.drain();
        effects.extend(events(state.projector.finish(&records)));
        let mut failure = limits::transport_failure(report.describe());
        failure.native_code = Some(Failure::PROCESS_EXITED.to_owned());
        let ended = if state.closing {
            Ended::Closed
        } else {
            Ended::ByItself(failure.clone())
        };
        if let Some(compact) = state.compact_turn.take() {
            // As `on_exit` ends the others: a stop Pi never answered included.
            effects.push(Effect::TurnEnded(TurnEnd {
                turn: compact.turn,
                stop_reason: if state.closing {
                    StopReason::Cancelled
                } else {
                    StopReason::Error
                },
                failure: (!state.closing).then(|| failure.clone()),
            }));
        }
        effects.extend(state.turns.on_exit(state.closing, failure));
        (orphans, ended)
    };
    if !shared.silent.load(Ordering::Acquire) {
        withdraw_dialogs(&shared.ctx, shared.fence, orphans);
    }
    shared.deliver(effects);
    tracing::debug!(
        target: "codeg_lib::drivers::pi",
        status = ?report.status,
        "pi session process exited"
    );
    ended
}

/// Withdraw Pi's dialogs `ids`, gone with the process that asked them.
fn withdraw_dialogs(ctx: &DriverContext, fence: Fence, ids: Vec<String>) {
    for id in ids {
        ctx.requests
            .withdraw(fence, &RequestId::new(id), CancelCause::SessionEnded);
    }
}

/// One look at a registered op about to be written.
enum Write {
    /// A compaction holds it: wait again.
    Held,
    /// `cancel` withdrew it: never written.
    Withdrawn,
    /// Queued for the writer, marked written.
    Queued(Queued),
    /// It can't be written.
    Failed(DispatchOutcome),
}

/// Write the registered op `op_id` as `command` once no compaction holds it
/// (§3.2), and wait for Pi's answer, which the actor reads in order with the
/// events. `Some` when it never got as far: the write failed.
///
/// The frame is serialized first; then, under the session lock, the op is
/// checked once more (withdrawn, a compaction begun), marked written and
/// queued for the writer (a channel send). Only after the lock is released
/// does the call wait for the write. A `cancel` that takes the lock first
/// means the frame is never queued; one that comes after finds it written.
async fn send_op(live: &Live, op_id: &str, command: Value) -> Option<DispatchOutcome> {
    let request = live.transport.reserve_id();
    let mut frame = match live.transport.frame(request.clone(), command, true) {
        Ok(frame) => Some(frame),
        Err(_) => return Some(live.shared.lock().turns.write_failed(op_id, false)),
    };
    let queued = loop {
        // `cancel` withdraws it while it waits.
        wait_until(&live.shared, None, |state| {
            !state.is_compacting() || !state.turns.is_waiting(op_id)
        })
        .await;
        let step = {
            let mut state = live.shared.lock();
            if !state.turns.is_waiting(op_id) {
                Write::Withdrawn
            } else if state.is_compacting() {
                Write::Held
            } else {
                match frame.take().map(|frame| live.transport.enqueue(frame)) {
                    Some(Ok(queued)) => {
                        state.turns.begin_write(op_id, &request);
                        Write::Queued(queued)
                    }
                    Some(Err(error)) => {
                        let torn = !matches!(error, TransportError::Closed);
                        Write::Failed(state.turns.write_failed(op_id, torn))
                    }
                    None => Write::Failed(state.turns.write_failed(op_id, false)),
                }
            }
        };
        match step {
            Write::Held => continue,
            Write::Withdrawn => return None,
            Write::Failed(outcome) => return Some(outcome),
            Write::Queued(queued) => break queued,
        }
    };
    if let Err(error) = queued.written().await {
        let torn = !matches!(error, TransportError::Closed);
        return Some(live.shared.lock().turns.write_failed(op_id, torn));
    }
    wait_until(&live.shared, Some(RESPONSE_WAIT), |state| {
        state
            .turns
            .op(op_id)
            .is_none_or(|op| op.stage != Stage::Written)
    })
    .await;
    None
}

/// The current model and thinking level after a setter, read back from Pi
/// (it clamps a level the model doesn't take and still answers success),
/// and the options and context window that follow from them.
async fn read_back(live: &Live, model_changed: bool) -> Option<OpenedState> {
    let applied = get_state(&live.transport).await.ok();
    let levels = if model_changed {
        Some(query_levels(&live.transport).await)
    } else {
        None
    };
    let effects = {
        let mut state = live.shared.lock();
        if let Some(applied) = &applied {
            state.read_back(applied);
        }
        if let Some(levels) = levels {
            state.levels = levels;
        }
        let context_usage = match (model_changed, state.context_used, state.context_window) {
            (true, Some(used), Some(size)) => Some(ContextUsage { used, size }),
            _ => None,
        };
        [patch(SessionPatch {
            options: Some(build_options(&state)),
            context_usage,
            ..SessionPatch::default()
        })]
    };
    live.shared.deliver(effects);
    applied
}

#[async_trait]
impl AgentDriver for PiDriver {
    async fn initialize(&self, fence: Fence) -> Result<Initialized, DriverError> {
        self.check(fence)?;
        // Nothing to negotiate before a process runs: one process per
        // session, started by `new_session` / `load_session`.
        Ok(Initialized {
            capabilities: self.declared,
            options: Vec::new(),
            version: None,
        })
    }

    async fn new_session(
        &self,
        fence: Fence,
        open: OpenSession,
    ) -> Result<SessionOpened, DriverError> {
        self.check(fence)?;
        let _lifecycle = self.lifecycle.lock().await;
        self.refuse_second_session()?;
        let start = Start::New {
            session_id: session::new_session_id(),
        };
        let plan_model = initial_model(&open);
        let (opened, live) = self.open_process(start, open, plan_model, false, None, false).await?;
        self.install(live);
        Ok(opened)
    }

    async fn load_session(
        &self,
        fence: Fence,
        resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError> {
        self.open_existing(fence, resume, true).await
    }

    async fn resume_session(
        &self,
        fence: Fence,
        resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError> {
        self.open_existing(fence, resume, false).await
    }

    async fn learn_sessions(
        &self,
        _fence: Fence,
        _ancestors: &[String],
        _open: &OpenSession,
    ) -> Result<(), DriverError> {
        self.copied.store(true, Ordering::Release);
        Ok(())
    }

    async fn prompt(&self, fence: Fence, dispatch: Dispatch) -> DispatchOutcome {
        if fence != self.fence {
            return DispatchOutcome::Rejected {
                failure: limits::transport_failure(format!(
                    "stale call: fence {fence:?}, the driver is at {:?}",
                    self.fence
                )),
            };
        }
        let Some(live) = self.live() else {
            return DispatchOutcome::Rejected {
                failure: limits::transport_failure("no pi session is open"),
            };
        };
        let (message, images) = turn::prompt_input(&dispatch.input);
        if images.is_empty() {
            if let Some(instructions) = commands::compact(&message) {
                return self.compact_turn(&live, dispatch, instructions).await;
            }
            if let Some(command) = commands::parse(&message) {
                let text = commands::run(&live, &self.launch, command).await;
                let reply = live.shared.reply(dispatch.turn.turn_id.clone(), text);
                live.shared.deliver([reply]);
                return DispatchOutcome::Handled;
            }
        }
        let op_id = dispatch.op_id.clone();
        let op = Op::new(&op_id, &dispatch.turn, OpKind::Prompt);
        live.shared.lock().turns.register(op);
        let command = turn::prompt_command(&message, &images, StreamingBehavior::FollowUp);
        if let Some(outcome) = send_op(&live, &op_id, command).await {
            return outcome;
        }
        let coming = |stage: &Stage| matches!(stage, Stage::Started | Stage::Consumed);
        let started = live
            .shared
            .lock()
            .turns
            .op(&op_id)
            .is_some_and(|op| coming(&op.stage));
        if started {
            // Its run is on its way, or Pi took it off its queue: give its
            // user message a moment.
            wait_until(&live.shared, Some(CONFIRM_WAIT), |state| {
                state.turns.op(&op_id).is_none_or(|op| !coming(&op.stage))
            })
            .await;
        }
        let (outcome, effects) = live.shared.lock().turns.finish(&op_id);
        live.shared.deliver(effects);
        outcome
    }

    async fn cancel(&self, fence: Fence) -> Result<(), DriverError> {
        self.check(fence)?;
        let Some(live) = self.live() else {
            return Ok(());
        };
        // Withdraw what waits for a compaction before anything is sent. A
        // compaction Pi started during the run goes with it: `abort` ends
        // both, and without one Pi would run on after compacting.
        let (plan, stop_compaction, asked) = {
            let mut guard = live.shared.lock();
            let state = &mut *guard;
            // A `/compact` prompt's compaction is Codeg's: `abort` stops it.
            let stop_compaction = match state.compact_turn.as_mut() {
                Some(compact) if !compact.cancelled => {
                    compact.cancelled = true;
                    true
                }
                _ => false,
            };
            let plan = state.turns.cancel_pending();
            state.stopped = state.turn_id();
            let asked = state.dialogs.stop(state.turns.is_stopping_a_preflight());
            (plan, stop_compaction, asked)
        };
        live.shared.deliver([]);
        for id in &asked {
            let id = RequestId::new(id.as_str());
            self.ctx
                .requests
                .withdraw(self.fence, &id, CancelCause::TurnEnded);
        }
        if plan.clear_queue {
            // First, so nothing queued starts after the stop; its answer
            // reaches the actor, which cancels what it dropped.
            let id = live.transport.reserve_id();
            if let Ok(pending) = live
                .transport
                .send_as(id, json!({"type": "clear_queue"}), true)
                .await
            {
                let _ = pending.response_within(QUEUE_WAIT).await;
            }
        }
        if plan.abort || stop_compaction {
            // Pi answers `abort` only after the run settled; the turn ends
            // at `agent_settled{aborted:true}` (a `/compact` turn when its
            // `compact` is answered).
            let _ = live.transport.send(json!({"type": "abort"})).await;
        }
        // After the abort, so that no other tool call starts: Pi waits for these
        // before it ends the turn.
        for id in &asked {
            let _ = live.transport.write(&requests::cancelled(id)).await;
        }
        Ok(())
    }

    /// Pi answers a stop by ending the turn, so one whose turn is still open
    /// hangs.
    fn stop_verdict(&self, fence: Fence) -> StopVerdict {
        if self.check(fence).is_ok() {
            StopVerdict::Restart
        } else {
            StopVerdict::Settle
        }
    }

    async fn set_option(
        &self,
        fence: Fence,
        id: &str,
        value: OptionValue,
    ) -> Result<SetterOutcome, DriverError> {
        self.check(fence)?;
        let live = self.live_or_closed()?;
        let OptionValue::String(value) = value else {
            return Ok(SetterOutcome::NotExecuted);
        };
        match id {
            MODEL_OPTION => {
                let listed = ModelRef::among(&live.shared.lock().models, &value);
                let Some(model) = listed.or_else(|| ModelRef::parse(&value)) else {
                    return Ok(SetterOutcome::Refused {
                        message: format!("`{value}` is not a provider/model value"),
                    });
                };
                if let Err(message) = set_model(&live.transport, &model).await {
                    return Ok(SetterOutcome::Refused { message });
                }
                let applied = read_back(&live, true).await;
                Ok(match applied.and_then(|applied| applied.model) {
                    Some(current) => SetterOutcome::Confirmed {
                        current: OptionValue::String(current.to_string()),
                    },
                    None => SetterOutcome::Accepted,
                })
            }
            THOUGHT_OPTION => {
                if let Err(message) = set_thinking_level(&live.transport, &value).await {
                    return Ok(SetterOutcome::Refused { message });
                }
                let applied = read_back(&live, false).await;
                Ok(match applied.and_then(|applied| applied.thinking_level) {
                    Some(current) => SetterOutcome::Confirmed {
                        current: OptionValue::String(current),
                    },
                    None => SetterOutcome::Accepted,
                })
            }
            _ => Ok(SetterOutcome::NotExecuted),
        }
    }

    async fn respond(
        &self,
        fence: Fence,
        request_id: &RequestId,
        answer: RequestAnswer,
    ) -> Result<(), DriverError> {
        self.check(fence)?;
        let live = self.live_or_closed()?;
        // Taken from the open dialogs under the lock: one answer each.
        let (answered, held) = {
            let mut guard = live.shared.lock();
            let state = &mut *guard;
            let Some(answered) = state.dialogs.answer(request_id.as_str(), &answer) else {
                return Err(DriverError::UnknownRequest(request_id.clone()));
            };
            let held = answered
                .tool
                .as_ref()
                .and_then(|tool| state.projector.held(tool).cloned());
            (answered, held)
        };
        // The tool call shows the answer and runs on. Before Pi has it: what
        // Pi reports next (the call's end) is newer than `held`.
        live.shared
            .deliver(held.map(|item| Effect::Event(AgentEvent::ItemUpsert { item })));
        live.transport
            .write(&answered.frame)
            .await
            .map_err(|error| DriverError::failed(limits::transport_failure(error.to_string())))
    }

    async fn close(&self, fence: Fence) -> Result<(), DriverError> {
        self.check(fence)?;
        let _lifecycle = self.lifecycle.lock().await;
        self.closed.store(true, Ordering::Release);
        let live = self.live.send_replace(None);
        if let Some(live) = live {
            Self::stop_live(&live).await;
        }
        let started = lock(&self.started).take();
        if let Some(transport) = started {
            transport.shutdown().await;
        }
        Ok(())
    }

    /// The session's process gone by itself, once `handle_exit` has
    /// delivered what it settled. A fork's or rewind's replacement is
    /// watched in the place of the process it stopped; pending while no
    /// session is open.
    async fn exited(&self, fence: Fence) -> Failure {
        if fence != self.fence {
            return std::future::pending().await;
        }
        let mut installed = self.live.subscribe();
        loop {
            let live = installed.borrow_and_update().clone();
            let gone = async {
                match &live {
                    Some(live) => live.exited().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                // Closed, or replaced: what the old process did is over.
                Ok(()) = installed.changed() => {}
                failure = gone => return failure,
            }
        }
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
}

#[async_trait]
impl Steering for PiDriver {
    async fn steer(&self, fence: Fence, dispatch: Dispatch) -> Result<SteerOutcome, DriverError> {
        self.check(fence)?;
        let live = self.live_or_closed()?;
        if live.shared.lock().turns.current().is_none() {
            return Ok(SteerOutcome::PromptRequired);
        }
        let (message, images) = turn::prompt_input(&dispatch.input);
        if images.is_empty() && commands::is_command(&message) {
            return Ok(SteerOutcome::PromptRequired);
        }
        let op_id = dispatch.op_id.clone();
        let op = Op::new(&op_id, &dispatch.turn, OpKind::Steer);
        live.shared.lock().turns.register(op);
        let command = turn::prompt_command(&message, &images, StreamingBehavior::Steer);
        if let Some(outcome) = send_op(&live, &op_id, command).await {
            return match outcome {
                DispatchOutcome::Rejected { failure } => Err(DriverError::failed(failure)),
                _ => Err(DriverError::failed(limits::transport_failure(
                    "the steer may be torn on the wire",
                ))),
            };
        }
        let mut state = live.shared.lock();
        state.turns.finish_steer(&op_id)
    }
}

#[async_trait]
impl Forking for PiDriver {
    async fn fork(&self, fence: Fence, at: Option<ItemId>) -> Result<Forked, DriverError> {
        self.check(fence)?;
        let _lifecycle = self.lifecycle.lock().await;
        let live = self.live_or_closed()?;
        let (file, session_id, busy) = {
            let state = live.shared.lock();
            (
                state.session_file.clone(),
                state.session_id.clone(),
                state.turns.is_busy() || state.compact_turn.is_some(),
            )
        };
        if busy {
            return Err(request_failure("stop the running turn before forking"));
        }
        let Some(file) = file else {
            return Err(request_failure("the pi session has no file to fork yet"));
        };
        // Fork at an item keeps its turn: cut before the next user message
        // of the active branch.
        let cut = match &at {
            None => None,
            Some(item) => {
                let entry = entry_of(item, &session_id).ok_or_else(|| {
                    request_failure(format!("{item} is not saved in the pi session yet"))
                })?;
                let records = read_records(file.clone()).await;
                let active = session::active_records(&records);
                if !active.iter().any(|record| str_of(record, "id") == Some(entry.as_str())) {
                    return Err(request_failure(format!(
                        "{item} is not on the session's current branch"
                    )));
                }
                let cut = user_entry_after(&active, &entry);
                if cut.is_some() && cut.as_deref() == first_user_entry(&active) {
                    return Err(request_failure(
                        "nothing to fork before the session's first prompt",
                    ));
                }
                cut
            }
        };
        let (copy, reported) = self.fork_process(&file, cut.as_deref(), &live.open).await;
        let replacement = settle_fork(copy, reported, &file).await?;
        // The session goes on in the fork: its file opened by a process of
        // its own, the parent's stopped once that one is up.
        let made = Owned {
            file: replacement.file.clone(),
            session_id: replacement.session_id.clone(),
        };
        let start = Start::Resume {
            file: replacement.file.clone(),
        };
        let opened = self
            .replace_live(&live, start, Some(replacement.records), Some(made), &file)
            .await?;
        // The host reports the fork's id; its options are the new process's.
        self.ctx.events.emit(
            self.fence,
            AgentEvent::SessionPatch {
                patch: Box::new(SessionPatch {
                    options: Some(opened.options),
                    ..SessionPatch::default()
                }),
            },
        );
        Ok(Forked {
            session_id: opened.session_id,
        })
    }
}

#[async_trait]
impl Rewinding for PiDriver {
    async fn rewind(
        &self,
        fence: Fence,
        before: ItemId,
        restore_files: bool,
    ) -> Result<(), DriverError> {
        self.check(fence)?;
        if restore_files {
            // `rewind: conversation`: Pi keeps no file checkpoints.
            return Err(DriverError::Unsupported { op: "rewind_files" });
        }
        let _lifecycle = self.lifecycle.lock().await;
        let live = self.live_or_closed()?;
        let (file, session_id, busy) = {
            let state = live.shared.lock();
            (
                state.session_file.clone(),
                state.session_id.clone(),
                state.turns.is_busy() || state.compact_turn.is_some(),
            )
        };
        if busy {
            return Err(request_failure("stop the running turn before rewinding"));
        }
        let Some(file) = file else {
            return Err(request_failure("the pi session has no file to rewind"));
        };
        let records = read_records(file.clone()).await;
        let active = session::active_records(&records);
        let entry = entry_of(&before, &session_id)
            .filter(|entry| is_user_entry(&active, entry))
            .ok_or_else(|| {
                request_failure(format!(
                    "{before} is not a saved user message of this pi session's current branch"
                ))
            })?;
        let first_prompt = first_user_entry(&active) == Some(entry.as_str());
        let segment = live.open.segment.clone();

        // The replacement, checked before anything is published.
        let (start, replacement_file, rebinds, truncate_at) = if first_prompt {
            // Nothing before the first prompt to keep, and Pi writes no
            // branch without a reply: a new session.
            let old = file.clone();
            let first = tokio::task::spawn_blocking({
                let segment = segment.clone();
                move || upsert_ids(pi_session_events(&old, &segment).1).into_iter().next()
            })
            .await
            .ok()
            .flatten();
            let start = Start::New {
                session_id: session::new_session_id(),
            };
            (start, None, Vec::new(), first.unwrap_or_else(|| before.clone()))
        } else {
            let (copy, reported) = self.fork_process(&file, Some(&entry), &live.open).await;
            let replacement = settle_fork(copy, reported, &file).await?;
            let rebinds = tokio::task::spawn_blocking({
                let (old, new) = (file.clone(), replacement.file.clone());
                let (segment, before) = (segment.clone(), before.clone());
                move || retained_rebinds(&old, &new, &segment, &before)
            })
            .await
            .unwrap_or_default();
            let start = Start::Resume {
                file: replacement.file.clone(),
            };
            (start, Some(replacement), rebinds, before.clone())
        };
        // The original goes on until the replacement is up; on failure the
        // unpublished file goes.
        let (records, made) = match replacement_file {
            Some(replacement) => (
                Some(replacement.records),
                Some(Owned {
                    file: replacement.file,
                    session_id: replacement.session_id,
                }),
            ),
            None => (None, None),
        };
        let opened = self.replace_live(&live, start, records, made, &file).await?;
        let mut published = vec![AgentEvent::ThreadTruncate {
            item_id: truncate_at,
        }];
        published.extend(
            rebinds
                .into_iter()
                .map(|(from, to)| AgentEvent::ItemRebind { from, to }),
        );
        published.push(AgentEvent::SessionPatch {
            patch: Box::new(SessionPatch {
                session_id: Some(opened.session_id),
                options: Some(opened.options),
                ..SessionPatch::default()
            }),
        });
        for event in published {
            self.ctx.events.emit(self.fence, event);
        }
        Ok(())
    }
}

#[async_trait]
impl Compacting for PiDriver {
    async fn compact(&self, fence: Fence) -> Result<(), DriverError> {
        self.check(fence)?;
        let live = self.live_or_closed()?;
        // Prompts are held from now until the actor has read the answer
        // (after the compaction's own frames).
        let request = live.transport.reserve_id();
        live.shared.lock().compact_request = Some(request.clone());
        let sent = live
            .transport
            .send_as(request.clone(), json!({"type": "compact"}), true)
            .await;
        let answer = match sent {
            Ok(pending) => pending.response_within(COMPACT_WAIT).await,
            Err(error) => Err(error),
        };
        match settle_compact(&live.shared, &request, answer).await {
            Ok(None) => {
                live.shared.deliver([]);
                Ok(())
            }
            // Not a failure: there was nothing to do (`compact-nothing-to-compact`).
            Ok(Some(text)) => {
                let effect = {
                    let state = live.shared.lock();
                    live.shared.notice(&state, NoticeSeverity::Info, text, None)
                };
                live.shared.deliver([effect]);
                Ok(())
            }
            Err(failure) => {
                live.shared.deliver([]);
                Err(DriverError::failed(failure))
            }
        }
    }
}

/// Wait until the actor has read the answer to the `compact` command
/// `request` (after the compaction's own frames), stop holding prompts for
/// it, and read the answer: `Ok(Some(text))` when there was nothing to
/// compact.
#[allow(clippy::result_large_err)]
async fn settle_compact(
    shared: &Shared,
    request: &str,
    answer: Result<Response, TransportError>,
) -> Result<Option<String>, Failure> {
    if answer.is_ok() {
        wait_until(shared, Some(QUERY_WAIT), |state| {
            state.compact_request.as_deref() != Some(request)
        })
        .await;
    }
    {
        let mut state = shared.lock();
        if state.compact_request.as_deref() == Some(request) {
            state.compact_request = None;
        }
    }
    let answer = answer.map_err(|error| limits::transport_failure(error.to_string()))?;
    if answer.success {
        return Ok(None);
    }
    let error = answer.error_text();
    if error.contains(NOTHING_TO_COMPACT) {
        return Ok(Some(error));
    }
    Err(limits::command_failure("compact", &error))
}

impl PiDriver {
    /// A `/compact` prompt, run as its turn: RPC `compact` (with its
    /// instructions), prompts held until it ends. `Admitted` once written;
    /// its answer confirms the dispatch and ends the turn: "nothing to
    /// compact" normally, with a notice; a stop as cancelled.
    async fn compact_turn(
        &self,
        live: &Arc<Live>,
        dispatch: Dispatch,
        instructions: Option<String>,
    ) -> DispatchOutcome {
        let request = live.transport.reserve_id();
        let turn = dispatch.turn.clone();
        {
            let mut state = live.shared.lock();
            if state.turns.is_busy() || state.is_compacting() || state.compact_turn.is_some() {
                return DispatchOutcome::Rejected {
                    failure: Failure::new(
                        FailureClass::Request,
                        "pi compacts only between turns: stop the running one first",
                    ),
                };
            }
            state.compact_request = Some(request.clone());
            state.compact_turn = Some(CompactTurn {
                turn: turn.clone(),
                op_id: dispatch.op_id.clone(),
                cancelled: false,
            });
        }
        let mut command = json!({"type": "compact"});
        if let Some(text) = instructions {
            command["customInstructions"] = Value::String(text);
        }
        let pending = match live.transport.send_as(request.clone(), command, true).await {
            Ok(pending) => pending,
            Err(error) => {
                {
                    let mut state = live.shared.lock();
                    if state.compact_request.as_deref() == Some(request.as_str()) {
                        state.compact_request = None;
                    }
                    let ours = state
                        .compact_turn
                        .as_ref()
                        .is_some_and(|compact| compact.turn == turn);
                    if ours {
                        state.compact_turn = None;
                    }
                }
                live.shared.deliver([]);
                return match error {
                    TransportError::Closed => DispatchOutcome::Rejected {
                        failure: limits::transport_failure(error.to_string()),
                    },
                    // Torn on the wire: Pi may have it.
                    _ => DispatchOutcome::Unknown,
                };
            }
        };
        let shared = live.shared.clone();
        tokio::spawn(async move {
            let answer = pending.response_within(COMPACT_WAIT).await;
            let answered = answer.is_ok();
            let result = settle_compact(&shared, &request, answer).await;
            let effects = {
                let mut state = shared.lock();
                let ours = state
                    .compact_turn
                    .as_ref()
                    .is_some_and(|compact| compact.turn == turn);
                // Not ours any more: the process's exit ended the turn.
                let mut effects = Vec::new();
                if let (true, Ok(Some(text))) = (ours, &result) {
                    let notice = shared.notice(&state, NoticeSeverity::Info, text.clone(), None);
                    effects.push(notice);
                }
                if let Some(compact) = state.compact_turn.take_if(|compact| compact.turn == turn) {
                    if answered {
                        effects.push(Effect::DispatchUpdate(DispatchUpdate {
                            op_id: compact.op_id.clone(),
                            turn: compact.turn.clone(),
                            outcome: DispatchOutcome::Accepted,
                        }));
                    }
                    let (stop_reason, failure) = match result {
                        // Unanswered, the process went (or hangs): no answer
                        // to the stop either.
                        _ if compact.cancelled && answered => (StopReason::Cancelled, None),
                        Ok(_) => (StopReason::EndTurn, None),
                        Err(failure) => (StopReason::Error, Some(failure)),
                    };
                    effects.push(Effect::TurnEnded(TurnEnd {
                        turn: compact.turn,
                        stop_reason,
                        failure,
                    }));
                }
                effects
            };
            shared.deliver(effects);
        });
        DispatchOutcome::Admitted
    }
}

// ---------------------------------------------------------------------------
// A scripted Pi for tests.
// ---------------------------------------------------------------------------

/// Pi processes in memory, for this crate's tests and the driver contract
/// suite: each spawn gets a [`testing::FakePi`] over in-memory pipes.
#[cfg(any(test, feature = "test-utils"))]
pub mod testing {
    use std::collections::{HashMap, VecDeque};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::sync::mpsc;

    use super::transport::{Inbound, Transport};
    use super::{lock, PiSpawner};
    use crate::driver::process::LaunchSpec;

    enum Out {
        Stdout(String),
        Stderr(String),
        Exit,
    }

    struct Inner {
        spec: LaunchSpec,
        out: mpsc::UnboundedSender<Out>,
        commands: Mutex<Option<mpsc::UnboundedReceiver<Value>>>,
        seen: Mutex<Vec<Value>>,
    }

    /// One in-memory Pi process: what it was launched with, the commands
    /// Codeg wrote to it, and its stdout / stderr.
    #[derive(Clone)]
    pub struct FakePi {
        inner: Arc<Inner>,
    }

    impl FakePi {
        pub fn spec(&self) -> &LaunchSpec {
            &self.inner.spec
        }

        /// The value after `flag` in its argv.
        pub fn arg(&self, flag: &str) -> Option<String> {
            let args = &self.inner.spec.args;
            let at = args.iter().position(|arg| arg == flag)?;
            args.get(at + 1).cloned()
        }

        /// Write one stdout frame.
        pub fn send(&self, frame: &Value) {
            let _ = self.inner.out.send(Out::Stdout(frame.to_string()));
        }

        /// Write one raw stdout line.
        pub fn send_raw(&self, line: &str) {
            let _ = self.inner.out.send(Out::Stdout(line.to_owned()));
        }

        /// Write one stderr line.
        pub fn stderr(&self, line: &str) {
            let _ = self.inner.out.send(Out::Stderr(line.to_owned()));
        }

        /// Answer `command` (its `id`).
        pub fn respond(&self, command: &Value, success: bool, data: Value) {
            let mut frame = json!({
                "type": "response",
                "command": command["type"],
                "success": success,
            });
            if let Some(id) = command.get("id") {
                frame["id"] = id.clone();
            }
            if success {
                if !data.is_null() {
                    frame["data"] = data;
                }
            } else {
                frame["error"] = data;
            }
            self.send(&frame);
        }

        /// The process exits: stdout and stderr close.
        pub fn exit(&self) {
            let _ = self.inner.out.send(Out::Exit);
        }

        /// The commands Codeg writes, as they come; `None` once stdin closed.
        /// Taken once.
        pub fn commands(&self) -> mpsc::UnboundedReceiver<Value> {
            lock(&self.inner.commands)
                .take()
                .expect("the command stream is taken once")
        }

        /// Every command written so far.
        pub fn seen(&self) -> Vec<Value> {
            lock(&self.inner.seen).clone()
        }
    }

    type OnSpawn = Box<dyn Fn(FakePi) + Send + Sync>;

    /// A [`PiSpawner`] whose processes are [`FakePi`]s; `on_spawn` sets each
    /// one up (answers its commands, plays its frames).
    pub struct ScriptedSpawner {
        on_spawn: OnSpawn,
        spawned: Mutex<Vec<FakePi>>,
    }

    impl ScriptedSpawner {
        pub fn new(on_spawn: impl Fn(FakePi) + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Self {
                on_spawn: Box::new(on_spawn),
                spawned: Mutex::new(Vec::new()),
            })
        }

        /// Every process started so far, in order.
        pub fn spawned(&self) -> Vec<FakePi> {
            lock(&self.spawned).clone()
        }
    }

    impl PiSpawner for ScriptedSpawner {
        fn spawn(
            &self,
            spec: &LaunchSpec,
        ) -> std::io::Result<(Transport, mpsc::UnboundedReceiver<Inbound>)> {
            let (stdout_pi, stdout_codeg) = tokio::io::duplex(1 << 20);
            let (stdin_codeg, stdin_pi) = tokio::io::duplex(1 << 20);
            let (stderr_pi, stderr_codeg) = tokio::io::duplex(1 << 16);
            let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Out>();
            let (command_tx, command_rx) = mpsc::unbounded_channel::<Value>();
            let pi = FakePi {
                inner: Arc::new(Inner {
                    spec: spec.clone(),
                    out: out_tx,
                    commands: Mutex::new(Some(command_rx)),
                    seen: Mutex::new(Vec::new()),
                }),
            };
            tokio::spawn(async move {
                let mut stdout = Some(stdout_pi);
                let mut stderr = Some(stderr_pi);
                while let Some(out) = out_rx.recv().await {
                    match out {
                        Out::Stdout(line) => {
                            if let Some(stdout) = stdout.as_mut() {
                                let _ = stdout.write_all(format!("{line}\n").as_bytes()).await;
                            }
                        }
                        Out::Stderr(line) => {
                            if let Some(stderr) = stderr.as_mut() {
                                let _ = stderr.write_all(format!("{line}\n").as_bytes()).await;
                            }
                        }
                        Out::Exit => {
                            stderr.take();
                            stdout.take();
                            break;
                        }
                    }
                }
            });
            let reader = pi.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdin_pi).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let Ok(command) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    lock(&reader.inner.seen).push(command.clone());
                    let _ = command_tx.send(command);
                }
                // stdin closed: Pi saves and exits (§16.4).
                drop(command_tx);
                reader.exit();
            });
            lock(&self.spawned).push(pi.clone());
            (self.on_spawn)(pi);
            Ok(Transport::over(stdout_codeg, stdin_codeg, stderr_codeg))
        }
    }

    /// How a replay maps a recording onto the process under test.
    #[derive(Debug, Clone, Default)]
    pub struct Rewrite {
        /// `get_state.sessionFile` (and what `get_entries` reads).
        pub session_file: Option<PathBuf>,
        /// `get_state.sessionId`; else the process's `--session-id`.
        pub session_id: Option<String>,
        /// The recorded process exited on its own after its last frame.
        pub exit_at_end: bool,
    }

    /// One recorded process, lock-stepped against the commands Codeg writes:
    /// a command of the type the recording sent next releases the frames
    /// the recording has after it, the recorded command ids rewritten to
    /// Codeg's; any other command gets a synthetic answer (`get_entries`
    /// from the session file, `get_state` from the first recorded state with
    /// the synthetic `set_model` / `set_thinking_level` applied). The frames
    /// before the first command come at once.
    pub fn replay(pi: FakePi, records: Vec<Value>, rewrite: Rewrite) {
        let mut chunks: VecDeque<(Option<Value>, Vec<Value>)> = VecDeque::new();
        chunks.push_back((None, Vec::new()));
        for record in records {
            if record["dir"] == "c2a" {
                chunks.push_back((Some(record["line"].clone()), Vec::new()));
            } else if let Some((_, lines)) = chunks.back_mut() {
                lines.push(record);
            }
        }
        let first_state = chunks
            .iter()
            .flat_map(|(_, lines)| lines.iter())
            .map(|record| &record["line"])
            .find(|line| line["type"] == "response" && line["command"] == "get_state")
            .map(|line| line["data"].clone());
        let session_id = rewrite
            .session_id
            .clone()
            .or_else(|| pi.arg("--session-id"));
        let mut player = Player {
            commands: pi.commands(),
            pi,
            session_file: rewrite.session_file,
            session_id,
            ids: HashMap::new(),
            state: first_state.unwrap_or_else(|| json!({})),
        };
        let exit_at_end = rewrite.exit_at_end;
        tokio::spawn(async move {
            if let Some((_, lines)) = chunks.pop_front() {
                player.play(&lines);
            }
            if chunks.is_empty() && exit_at_end {
                player.pi.exit();
            }
            while let Some(command) = player.commands.recv().await {
                let kind = command["type"].as_str().unwrap_or_default().to_owned();
                let next_matches = chunks
                    .front()
                    .and_then(|(recorded, _)| recorded.as_ref())
                    .is_some_and(|recorded| recorded["type"] == kind.as_str());
                if next_matches {
                    let (recorded, lines) = chunks.pop_front().expect("checked");
                    if let Some(id) = recorded.as_ref().and_then(|r| r["id"].as_str()) {
                        player.ids.insert(id.to_owned(), command["id"].clone());
                    }
                    player.play(&lines);
                    if chunks.is_empty() && exit_at_end {
                        player.pi.exit();
                    }
                    continue;
                }
                player.synthesize(&command);
            }
        });
    }

    /// The replaying side of [`replay`].
    struct Player {
        pi: FakePi,
        commands: mpsc::UnboundedReceiver<Value>,
        session_file: Option<PathBuf>,
        session_id: Option<String>,
        /// Recorded command id → the id Codeg sent.
        ids: HashMap<String, Value>,
        /// What a synthetic `get_state` answers.
        state: Value,
    }

    impl Player {
        fn fix_state(&self, data: &mut Value) {
            if let Some(file) = &self.session_file {
                data["sessionFile"] = Value::String(file.to_string_lossy().into_owned());
            }
            if let Some(id) = &self.session_id {
                data["sessionId"] = Value::String(id.clone());
            }
        }

        fn play(&self, lines: &[Value]) {
            for record in lines {
                let mut line = record["line"].clone();
                match record["dir"].as_str() {
                    Some("stderr") => {
                        if let Some(text) = line.as_str() {
                            self.pi.stderr(text);
                        }
                        continue;
                    }
                    Some("a2c") => {}
                    _ => continue,
                }
                if let Some(text) = line.as_str() {
                    self.pi.send_raw(text);
                    continue;
                }
                let recorded = line["id"].as_str().and_then(|id| self.ids.get(id)).cloned();
                if let Some(id) = recorded {
                    line["id"] = id;
                }
                if line["type"] == "response" && line["command"] == "get_state" {
                    if let Some(data) = line.get_mut("data") {
                        self.fix_state(data);
                    }
                }
                self.pi.send(&line);
            }
        }

        fn synthesize(&mut self, command: &Value) {
            let pi = &self.pi;
            match command["type"].as_str().unwrap_or_default() {
                "get_state" => {
                    let mut data = self.state.clone();
                    self.fix_state(&mut data);
                    pi.respond(command, true, data);
                }
                "set_model" => {
                    if !self.state["model"].is_object() {
                        self.state["model"] = json!({});
                    }
                    self.state["model"]["provider"] = command["provider"].clone();
                    self.state["model"]["id"] = command["modelId"].clone();
                    pi.respond(command, true, Value::Null);
                }
                "set_thinking_level" => {
                    self.state["thinkingLevel"] = command["level"].clone();
                    pi.respond(command, true, Value::Null);
                }
                "get_entries" => {
                    let entries = match &self.session_file {
                        Some(path) => entries_of(path),
                        None => Vec::new(),
                    };
                    pi.respond(command, true, json!({ "entries": entries }));
                }
                "get_available_models" => {
                    let models: Vec<Value> = self.state.get("model").cloned().into_iter().collect();
                    pi.respond(command, true, json!({ "models": models }));
                }
                "get_available_thinking_levels" => pi.respond(
                    command,
                    true,
                    json!({ "levels": ["off", "minimal", "low", "medium", "high"] }),
                ),
                "clear_queue" => pi.respond(
                    command,
                    true,
                    json!({ "steering": [], "followUp": [] }),
                ),
                "extension_ui_response" => {}
                _ => pi.respond(command, true, Value::Null),
            }
        }
    }

    /// A session file's entries (its records without the header).
    pub fn entries_of(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|record| record["type"] != "session")
            .collect()
    }

    /// Copy a recorded session file into `dir`, its header id set to `id`
    /// (a new session gets the id Codeg minted).
    pub fn copy_session(from: &Path, dir: &Path, id: Option<&str>) -> PathBuf {
        let text = std::fs::read_to_string(from)
            .unwrap_or_else(|error| panic!("{}: {error}", from.display()));
        let name = from.file_name().expect("a file name");
        let to = dir.join(name);
        let lines: Vec<String> = text
            .lines()
            .map(|line| match (id, serde_json::from_str::<Value>(line)) {
                (Some(id), Ok(mut record)) if record["type"] == "session" => {
                    record["id"] = Value::String(id.to_owned());
                    record.to_string()
                }
                _ => line.to_owned(),
            })
            .collect();
        std::fs::write(&to, lines.join("\n") + "\n")
            .unwrap_or_else(|error| panic!("{}: {error}", to.display()));
        to
    }
}

#[cfg(test)]
mod tests;
