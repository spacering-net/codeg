//! codex driver: `transport` (task D1).
//!
//! One `codex app-server` process, spoken to over its stdio as JSONL
//! JSON-RPC (DESIGN §3.1, §16.3), through A1's [`process`] and [`framing`]
//! (8 MiB lines). Shared by every connection the pool leases it to.
//!
//! **One resident reader task** reads every frame, in order, and:
//!
//! - completes Codeg's requests by id ([`CodexTransport::call`]);
//! - routes the server's requests and notifications by `threadId` to the
//!   thread's [`ThreadSubscription`], in arrival order per thread;
//! - buffers the frames of a thread nobody has claimed yet — a V2 child is
//!   announced only by its parent's `subAgentActivity` (§16.9), and a new
//!   thread's first frames can beat the `thread/start` response to the driver
//!   — until [`CodexTransport::claim_thread`], within a cap;
//! - hands process-level notifications (account, rate limits, …) to every
//!   [`CodexTransport::subscribe_process`] subscriber;
//! - keeps what Codex told of the account's rate limits, for every session on
//!   the process ([`CodexTransport::rate_limits`]);
//! - refuses a server request nobody can answer, so Codex never waits on
//!   one: one without a thread, one for a released thread, one dropped from
//!   a full buffer, one still unread when its subscription goes, one whose
//!   subscriber is gone.
//!
//! Every frame gets an arrival sequence number. A response and a thread's
//! events travel on different channels, so `turn/completed` can be seen
//! before the `turn/start` response it followed or preceded: compare
//! [`Sequenced::seq`] with [`TransportEvent::seq`] (D2 reconciles).
//!
//! Requests run concurrently and are cancel-safe: dropping a call forgets its
//! id, and a late answer is dropped. A request refused with "thread … is
//! closing; retry" is retried for up to 10 s, woken by `thread/closed` and
//! every 200 ms (§3.1 pitfall).
//!
//! **The end.** When the process dies, is closed, or the last handle goes,
//! every pending request fails and every subscriber gets exactly one
//! [`EventKind::Closed`] as its last event, then its stream ends. Routing
//! and delivery happen under one lock, so nothing the reader has taken in
//! can overtake `Closed`, and frames read after it are dropped.
//!
//! **Silence** ([`CodexTransport::hangs`]). Some requests take Codex minutes
//! (`thread/start` with a slow MCP server, a compaction), so an old request
//! says nothing about the process. While one is unanswered and no frame of any
//! kind came for [`SILENCE`], it is asked for something it has at hand
//! (`account/read` without a refresh: 0.179.0 answers in milliseconds, signed
//! out as well). Two such probes in a row without a frame, and it hangs. One
//! alone may be a computer that just woke up.
//!
//! **Over-long lines** (over 8 MiB) can't be read, only attributed from
//! their first 4 KiB ([`FrameError::LineTooLong`]'s prefix): see
//! [`RequestError::ResponseTooLarge`] for responses and requests, and
//! [`EventsLost`] for notifications.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures::future::{BoxFuture, Shared};
use futures::FutureExt;
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, watch, Notify};
use tokio::time::Instant;

use super::limits::merge_rate_limits;
use super::types::{
    error_frame, frame_thread_id, notification_frame, request_frame, response_frame, AccountRead,
    ClientMethod, GetAccountRateLimitsResponse, Incoming, Initialize, InitializeParams,
    InitializeResponse, RequestId, RpcError, ServerNotification, ServerRequest,
};
use crate::acp::stderr_tail::{sanitize_diagnostic, StderrTail};
use crate::driver::framing::{FrameError, JsonlReader, JsonlWriter, MAX_LINE_BYTES};
use crate::driver::process::{self, ChildProcess, LaunchSpec, ShutdownPolicy};
use crate::drivers::unknown::Unknowns;

/// How Codex is ended: stdin closed (it exits on EOF), then `SIGTERM`, then
/// the group is killed.
pub const SHUTDOWN_POLICY: ShutdownPolicy =
    ShutdownPolicy::close_stdin_then_terminate(Duration::from_secs(5), Duration::from_secs(2));

/// How long the reader waits, after stdout ends, for the exit status and
/// the stderr text that go into [`TransportClosed`].
const EXIT_REPORT_WAIT: Duration = Duration::from_secs(2);

/// How long an app-server that owes an answer may say nothing before it is
/// probed.
const SILENCE: Duration = Duration::from_secs(15);
/// How long it has for any sign of life after a probe, and after one because
/// the user stops a turn ([`CodexTransport::urge`]).
const PROBE_WAIT: Duration = Duration::from_secs(10);
const URGED_PROBE_WAIT: Duration = Duration::from_secs(8);
/// How many probes in a row go unanswered before it counts as hung.
const PROBES: u32 = 2;

/// Limits of one transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportConfig {
    /// The longest line accepted (LF excluded).
    pub max_line_bytes: usize,
    /// How long a request refused with "is closing" keeps being retried.
    pub closing_retry_budget: Duration,
    /// How often it is retried when no `thread/closed` comes.
    pub closing_retry_poll: Duration,
    /// Unclaimed threads buffered at once; the oldest buffer goes first.
    pub max_unclaimed_threads: usize,
    /// Frames buffered per unclaimed thread; later ones are counted as lost
    /// ([`ThreadSubscription::lost_events`]).
    pub max_unclaimed_events: usize,
    /// Released threads remembered, so their late frames are dropped rather
    /// than buffered.
    pub max_released_threads: usize,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            max_line_bytes: MAX_LINE_BYTES,
            closing_retry_budget: Duration::from_secs(10),
            closing_retry_poll: Duration::from_millis(200),
            max_unclaimed_threads: 64,
            max_unclaimed_events: 4096,
            max_released_threads: 256,
        }
    }
}

// ---------------------------------------------------------------------------
// Public values.
// ---------------------------------------------------------------------------

/// A value and its place in the arrival order of the transport's frames.
#[derive(Debug, Clone, PartialEq)]
pub struct Sequenced<T> {
    pub seq: u64,
    pub value: T,
}

/// One frame for a thread or for the process.
#[derive(Debug, Clone, PartialEq)]
pub struct TransportEvent {
    /// Arrival order across the whole transport (responses included).
    pub seq: u64,
    pub kind: EventKind,
}

// Both big variants are decoded frames, moved once into a channel.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum EventKind {
    Notification(ServerNotification),
    /// Answer it with [`CodexTransport::respond`] or
    /// [`CodexTransport::respond_error`]; Codex waits.
    Request(InboundRequest),
    /// Frames for this thread may have been lost (see [`EventsLost`]):
    /// resync from `thread/read`.
    EventsLost(EventsLost),
    /// The process is gone. The last event of every stream.
    Closed(Arc<TransportClosed>),
}

/// A server notification came on a line over the limit and could not be
/// read. It may have been a terminal one (`turn/completed`, an
/// `item/completed` with a long `aggregatedOutput`), so the driver must not
/// wait for it: it resyncs the thread from `thread/read`.
///
/// When the line's first 4 KiB name `params.threadId`, only that thread
/// gets it (buffered like any frame if it is unclaimed). Otherwise every
/// live subscription gets it — thread and process subscribers
/// ([`CodexTransport::subscribe_process`]) alike — and every unclaimed
/// buffer counts one lost frame ([`ThreadSubscription::lost_events`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventsLost {
    /// The notification's method, when the prefix holds it whole.
    pub method: Option<String>,
    /// The thread it named; `None` when it was delivered to everyone.
    pub thread_id: Option<String>,
    /// The line's length and the limit it was over.
    pub len: usize,
    pub limit: usize,
}

/// A request from the server.
#[derive(Debug, Clone, PartialEq)]
pub struct InboundRequest {
    pub id: RequestId,
    pub request: ServerRequest,
}

/// What `initialize` reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handshake {
    pub user_agent: String,
    /// Codex's version, parsed from `userAgent`.
    pub version: Option<semver::Version>,
    pub codex_home: Option<PathBuf>,
    pub platform_os: Option<String>,
}

impl From<InitializeResponse> for Handshake {
    fn from(response: InitializeResponse) -> Self {
        Self {
            version: response.version(),
            codex_home: response.codex_home.map(PathBuf::from),
            platform_os: response.platform_os,
            user_agent: response.user_agent,
        }
    }
}

/// Why the transport ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseCause {
    /// The process closed its stdout (it exited).
    Eof,
    /// Codeg closed it ([`CodexTransport::close`]) or dropped the last
    /// handle.
    Shutdown,
    /// It stopped responding, and Codeg gave it up
    /// ([`CodexTransport::give_up`]).
    Hung,
    ReadFailed(String),
    WriteFailed(String),
}

/// How the process ended, as far as it could be seen.
#[derive(Clone, PartialEq, Eq)]
pub struct TransportClosed {
    pub cause: CloseCause,
    pub exit: Option<ExitStatus>,
    /// The process's stderr (its last 1 MiB), credential-shaped text
    /// masked, local paths kept.
    stderr: Option<String>,
}

impl TransportClosed {
    /// `stderr` is sanitized here ([`sanitize_diagnostic`]).
    pub fn new(cause: CloseCause, exit: Option<ExitStatus>, stderr: Option<&str>) -> Self {
        Self {
            cause,
            exit,
            stderr: stderr.map(sanitize_diagnostic),
        }
    }

    /// The sanitized stderr.
    pub fn stderr(&self) -> Option<&str> {
        self.stderr.as_deref()
    }

    /// The last non-blank stderr line, e.g. ``Error: unknown configuration
    /// field `x` for -c/--config. …``.
    pub fn last_stderr_line(&self) -> Option<&str> {
        self.stderr
            .as_deref()?
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
    }

    /// The `-c` key Codex refused at startup (§16.9: it exits 1 with that
    /// stderr). A config error, readiness `broken`.
    pub fn unknown_config_field(&self) -> Option<&str> {
        let stderr = self.stderr.as_deref()?;
        let (_, rest) = stderr.split_once("unknown configuration field `")?;
        let (field, _) = rest.split_once('`')?;
        Some(field)
    }
}

/// The stderr capture itself is left out: its size and last line only.
impl fmt::Debug for TransportClosed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransportClosed")
            .field("cause", &self.cause)
            .field("exit", &self.exit)
            .field("stderr_bytes", &self.stderr.as_ref().map(String::len))
            .field("last_stderr_line", &self.last_stderr_line())
            .finish()
    }
}

impl fmt::Display for TransportClosed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.cause {
            CloseCause::Eof => f.write_str("codex app-server exited")?,
            CloseCause::Shutdown => f.write_str("codex app-server was shut down")?,
            CloseCause::Hung => f.write_str("Codex stopped responding, so Codeg restarted it.")?,
            CloseCause::ReadFailed(error) => {
                write!(f, "reading from codex app-server failed: {error}")?
            }
            CloseCause::WriteFailed(error) => {
                write!(f, "writing to codex app-server failed: {error}")?
            }
        }
        if let Some(status) = self.exit {
            write!(f, " ({status})")?;
        }
        if let Some(line) = self.last_stderr_line() {
            write!(f, ": {line}")?;
        }
        Ok(())
    }
}

/// A request that didn't get a result.
#[derive(Debug, thiserror::Error)]
pub enum RequestError {
    /// Codex refused it.
    #[error("{method}: {error}")]
    Rpc {
        method: &'static str,
        error: Box<RpcError>,
    },
    #[error("{method}: {closed}")]
    Closed {
        method: &'static str,
        closed: Arc<TransportClosed>,
    },
    /// A line over the limit was, or may have been, this request's
    /// response. Ask for less (a smaller page, `excludeTurns`).
    ///
    /// The line's id is read from its first 4 KiB. With it, only that
    /// request fails. Without it (the id comes after a long field), the
    /// line can't be attributed and **every pending request fails** with
    /// this error: deterministic, and none waits for good. A line with a
    /// top-level `method` is the server's, and fails nothing: a request is
    /// refused, a notification becomes [`EventKind::EventsLost`].
    #[error(
        "{method}: the response is {len} bytes, over the {limit}-byte line limit; ask for less"
    )]
    ResponseTooLarge {
        method: &'static str,
        len: usize,
        limit: usize,
    },
    #[error("{method}: could not encode the params: {source}")]
    Encode {
        method: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("{method}: the result did not decode: {source}")]
    Decode {
        method: &'static str,
        #[source]
        source: serde_json::Error,
    },
}

impl RequestError {
    /// Codex's refusal, when it was one.
    pub fn rpc(&self) -> Option<&RpcError> {
        match self {
            Self::Rpc { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// A frame that couldn't be sent.
#[derive(Debug, thiserror::Error)]
pub enum SendError {
    #[error("{0}")]
    Closed(Arc<TransportClosed>),
    #[error("could not encode a frame: {0}")]
    Encode(#[source] serde_json::Error),
}

/// `claim_thread` for a thread that already has a subscription.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("thread {0} is already claimed on this app-server")]
pub struct AlreadyClaimed(pub String);

// ---------------------------------------------------------------------------
// The transport.
// ---------------------------------------------------------------------------

/// A handle on one app-server process. Cheap to clone; the process lives
/// until [`Self::close`] or the last handle goes.
#[derive(Clone)]
pub struct CodexTransport {
    inner: Arc<Inner>,
}

impl fmt::Debug for CodexTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodexTransport")
            .field("closed", &self.closed_reason())
            .finish_non_exhaustive()
    }
}

struct Inner {
    config: TransportConfig,
    next_id: AtomicI64,
    writer: mpsc::UnboundedSender<WriterCommand>,
    /// Routing state. Frames are routed *and delivered* under this lock, so
    /// delivery order is routing order.
    state: Mutex<State>,
    /// Bumped on every `thread/closed` and at the end: wakes "is closing"
    /// retries.
    thread_closed: watch::Sender<u64>,
    closed: watch::Sender<Option<Arc<TransportClosed>>>,
    /// Set by `close`, so the end reads as `Shutdown`.
    closing: AtomicBool,
    /// Claim serials, so a stale subscription's drop can't remove a newer
    /// route.
    next_claim: AtomicU64,
    /// The process, for a real app-server. Dropping it ends the process by
    /// [`SHUTDOWN_POLICY`].
    child: Mutex<Option<ChildProcess>>,
    gone: Gone,
    hearing: Arc<Hearing>,
    /// For what names no thread; the rest is its connection's to tell.
    unknown: Unknowns,
    /// The last lines of the process's stderr, redacted.
    stderr: Arc<StderrTail>,
}

/// When the app-server was last heard, for [`CodexTransport::hangs`].
struct Hearing {
    /// Since when it has owed an answer and said nothing. `None` while it owes
    /// none. Receivers only hear of it becoming one or the other.
    silent_since: watch::Sender<Option<Instant>>,
    /// Told at every frame.
    heard: Notify,
    /// Told when the user stops a turn: probe at once.
    urged: Notify,
}

impl Hearing {
    fn new() -> Self {
        Self {
            silent_since: watch::channel(None).0,
            heard: Notify::new(),
            urged: Notify::new(),
        }
    }

    /// A request goes out.
    fn asked(&self) {
        self.silent_since.send_if_modified(|since| {
            let first = since.is_none();
            since.get_or_insert_with(Instant::now);
            first
        });
    }

    /// A frame came; whether it still `owes` an answer.
    fn heard(&self, owes: bool) {
        self.silent_since.send_if_modified(|since| {
            let turned = since.is_some() != owes;
            *since = owes.then(Instant::now);
            turned
        });
        self.heard.notify_waiters();
    }

    /// Resolves once the app-server hangs. No timer runs while it owes
    /// nothing.
    async fn lost(&self, transport: &Weak<Inner>) {
        let mut silent = self.silent_since.subscribe();
        loop {
            let _ = silent.wait_for(Option::is_some).await;
            let Some(since) = *self.silent_since.borrow() else {
                continue;
            };
            let urged = tokio::select! {
                () = tokio::time::sleep_until(since + SILENCE) => false,
                () = self.urged.notified() => true,
            };
            if !urged && *self.silent_since.borrow() != Some(since) {
                continue;
            }
            let wait = if urged { URGED_PROBE_WAIT } else { PROBE_WAIT };
            let mut missed = 0;
            while missed < PROBES && !self.probe(transport, wait).await {
                missed += 1;
            }
            if missed == PROBES {
                return;
            }
        }
    }

    /// Ask for something local, and whether anything is heard within `wait`.
    /// Any frame will do, a refusal as well.
    async fn probe(&self, transport: &Weak<Inner>, wait: Duration) -> bool {
        // Counts what comes from here on.
        let heard = self.heard.notified();
        let id = match transport.upgrade() {
            Some(transport) => transport.send_probe(),
            // The last handle went: its end is told, not this.
            None => std::future::pending().await,
        };
        let alive = tokio::time::timeout(wait, heard).await.is_ok();
        // A missed one is owed no answer, or it had the next ones sent.
        if let Some(transport) = transport.upgrade() {
            transport.lock().pending.remove(&id);
        }
        alive
    }
}

/// Resolves once a process is gone; `false` when nobody can say any more.
pub(super) type Gone = Shared<BoxFuture<'static, bool>>;

enum WriterCommand {
    Line(String),
    Close,
}

#[derive(Default)]
struct State {
    seq: u64,
    pending: HashMap<i64, Pending>,
    threads: HashMap<String, Route>,
    unclaimed: HashMap<String, Unclaimed>,
    /// Unclaimed thread ids, oldest first.
    unclaimed_order: VecDeque<String>,
    released: VecDeque<String>,
    process: Vec<mpsc::UnboundedSender<TransportEvent>>,
    /// See [`CodexTransport::rate_limits`].
    rate_limits: Option<GetAccountRateLimitsResponse>,
    closed: Option<Arc<TransportClosed>>,
}

/// A request waiting for its response (the caller keeps the method name).
struct Pending {
    tx: oneshot::Sender<Reply>,
}

/// A request's outcome, as the reader hands it over.
type Reply = Result<Sequenced<Value>, Failure>;

enum Failure {
    Rpc(RpcError),
    Closed(Arc<TransportClosed>),
    TooLarge { len: usize, limit: usize },
}

struct Route {
    claim: u64,
    tx: mpsc::UnboundedSender<TransportEvent>,
}

#[derive(Default)]
struct Unclaimed {
    events: VecDeque<TransportEvent>,
    lost: u64,
}

/// One hand-over, made while the state lock is held.
enum Delivery {
    Respond(oneshot::Sender<Reply>, Reply),
    Event(mpsc::UnboundedSender<TransportEvent>, Box<TransportEvent>),
    Refuse(RequestId, RpcError),
}

impl CodexTransport {
    /// Start `codex app-server` per `spec` (the pool builds it) and speak to
    /// it. Must run inside a Tokio runtime.
    pub fn spawn(spec: &LaunchSpec, config: TransportConfig) -> std::io::Result<Self> {
        let mut child = process::spawn(spec, SHUTDOWN_POLICY)?;
        let missing = |stream: &str| {
            std::io::Error::other(format!(
                "{}: no {stream} pipe",
                spec.program.display()
            ))
        };
        let stdin = child.stdin.take().ok_or_else(|| missing("stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| missing("stdout"))?;
        let tail = Arc::new(StderrTail::new());
        let stderr = child.stderr.take().map(|stderr| {
            let tail = Arc::clone(&tail);
            process::pump_stderr(stderr, Some(Arc::new(move |line: &str| tail.push(line))))
        });
        let gone = child.exit_status().map(|status| status.is_some()).boxed();
        let exit = child.exit_status();
        let report = async move {
            let status = exit.await;
            let stderr = match stderr {
                Some(text) => text.await.ok(),
                None => None,
            };
            ExitReport { status, stderr }
        }
        .boxed();
        let process = Process {
            child,
            gone,
            report,
            tail,
        };
        Ok(Self::start_with(stdout, stdin, config, Some(process)))
    }

    /// Speak JSON-RPC over `reader` / `writer` (an in-memory duplex in
    /// tests and in the contract suite's replay).
    pub fn start<R, W>(reader: R, writer: W, config: TransportConfig) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::start_with(reader, writer, config, None)
    }

    fn start_with<R, W>(
        reader: R,
        writer: W,
        config: TransportConfig,
        process: Option<Process>,
    ) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (reading, stream_end) = oneshot::channel::<()>();
        let (child, gone, exit, stderr) = match process {
            Some(Process {
                child,
                gone,
                report,
                tail,
            }) => (Some(child), gone, Some(report), tail),
            // Without a process the end of its stream has to do.
            None => (None, stream_end.map(|_| true).boxed(), None, Arc::default()),
        };
        let (writer_tx, writer_rx) = mpsc::unbounded_channel();
        let reader = JsonlReader::with_max_line(reader, config.max_line_bytes);
        let inner = Arc::new(Inner {
            config,
            next_id: AtomicI64::new(1),
            writer: writer_tx,
            state: Mutex::new(State::default()),
            thread_closed: watch::channel(0).0,
            closed: watch::channel(None).0,
            closing: AtomicBool::new(false),
            next_claim: AtomicU64::new(1),
            child: Mutex::new(child),
            gone: gone.shared(),
            hearing: Arc::new(Hearing::new()),
            unknown: Unknowns::new("codex"),
            stderr,
        });
        tokio::spawn(run_writer(
            Arc::downgrade(&inner),
            JsonlWriter::new(writer),
            writer_rx,
        ));
        let read = run_reader(Arc::downgrade(&inner), reader, exit);
        tokio::spawn(async move {
            read.await;
            drop(reading);
        });
        Self { inner }
    }

    /// The last lines of the process's stderr, redacted, while it runs too.
    pub fn stderr(&self) -> &Arc<StderrTail> {
        &self.inner.stderr
    }

    /// `initialize` (`experimentalApi: true`), then `initialized`.
    pub async fn initialize(&self, params: &InitializeParams) -> Result<Handshake, RequestError> {
        let response = self.call::<Initialize>(params).await?;
        self.notify("initialized", Value::Null)
            .map_err(|error| match error {
                SendError::Closed(closed) => RequestError::Closed {
                    method: "initialized",
                    closed,
                },
                SendError::Encode(source) => RequestError::Encode {
                    method: "initialized",
                    source,
                },
            })?;
        Ok(Handshake::from(response))
    }

    /// Call `M`.
    pub async fn call<M: ClientMethod>(
        &self,
        params: &M::Params,
    ) -> Result<M::Response, RequestError> {
        Ok(self.call_sequenced::<M>(params).await?.value)
    }

    /// Call `M`; the result carries the response's arrival order.
    pub async fn call_sequenced<M: ClientMethod>(
        &self,
        params: &M::Params,
    ) -> Result<Sequenced<M::Response>, RequestError> {
        let params = serde_json::to_value(params).map_err(|source| RequestError::Encode {
            method: M::METHOD,
            source,
        })?;
        let response = self.request(M::METHOD, params).await?;
        let value = serde_json::from_value(response.value).map_err(|source| {
            RequestError::Decode {
                method: M::METHOD,
                source,
            }
        })?;
        Ok(Sequenced {
            seq: response.seq,
            value,
        })
    }

    /// A raw request: `params` (`Null` for none), the raw result. Retries
    /// "is closing" refusals (see the module docs).
    pub async fn request(
        &self,
        method: &'static str,
        params: Value,
    ) -> Result<Sequenced<Value>, RequestError> {
        let deadline = tokio::time::Instant::now() + self.inner.config.closing_retry_budget;
        loop {
            // Subscribed before sending, so a `thread/closed` between the
            // refusal and the wait is not missed.
            let mut closed_threads = self.inner.thread_closed.subscribe();
            let outcome = self.request_once(method, params.clone()).await;
            let closing = matches!(
                &outcome,
                Err(RequestError::Rpc { error, .. }) if error.is_thread_closing()
            );
            let now = tokio::time::Instant::now();
            if !closing || now >= deadline {
                return outcome;
            }
            let wait = self.inner.config.closing_retry_poll.min(deadline - now);
            tracing::debug!(
                target: "codeg_lib::drivers::codex::transport",
                "[codex] {method}: thread is closing, retrying"
            );
            tokio::select! {
                _ = closed_threads.changed() => {}
                () = tokio::time::sleep(wait) => {}
            }
        }
    }

    async fn request_once(
        &self,
        method: &'static str,
        params: Value,
    ) -> Result<Sequenced<Value>, RequestError> {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut state = self.inner.lock();
            if let Some(closed) = &state.closed {
                return Err(RequestError::Closed {
                    method,
                    closed: closed.clone(),
                });
            }
            state.pending.insert(id, Pending { tx });
            self.inner.hearing.asked();
        }
        // From here a dropped call forgets its id.
        let guard = PendingGuard {
            inner: &self.inner,
            id,
        };
        let frame = request_frame(&RequestId::Integer(id), method, params);
        if let Err(error) = self.inner.send_frame(&frame) {
            return Err(match error {
                SendError::Closed(closed) => RequestError::Closed { method, closed },
                SendError::Encode(source) => RequestError::Encode { method, source },
            });
        }
        let outcome = rx.await;
        drop(guard);
        match outcome {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(Failure::Rpc(error))) => Err(RequestError::Rpc {
                method,
                error: Box::new(error),
            }),
            Ok(Err(Failure::Closed(closed))) => Err(RequestError::Closed { method, closed }),
            Ok(Err(Failure::TooLarge { len, limit })) => {
                Err(RequestError::ResponseTooLarge { method, len, limit })
            }
            // The sender went without an answer: only when the transport
            // was torn down.
            Err(_) => Err(RequestError::Closed {
                method,
                closed: self.inner.closed_or_shutdown(),
            }),
        }
    }

    /// Send a client notification (`initialized`).
    pub fn notify(&self, method: &str, params: Value) -> Result<(), SendError> {
        self.inner.send_frame(&notification_frame(method, params))
    }

    /// Answer a server request.
    pub fn respond<T: Serialize>(&self, id: &RequestId, result: &T) -> Result<(), SendError> {
        let result = serde_json::to_value(result).map_err(SendError::Encode)?;
        self.inner.send_frame(&response_frame(id, result))
    }

    /// Refuse a server request.
    pub fn respond_error(&self, id: &RequestId, error: &RpcError) -> Result<(), SendError> {
        self.inner.send_frame(&error_frame(id, error))
    }

    /// Take over `thread_id`'s frames: those buffered so far, in order, then
    /// the live ones. A thread has one subscription at a time; dropping it
    /// releases the thread: its unread requests are refused, and later
    /// frames for it are dropped (its server requests refused) until it is
    /// claimed again.
    pub fn claim_thread(&self, thread_id: &str) -> Result<ThreadSubscription, AlreadyClaimed> {
        let (tx, rx) = mpsc::unbounded_channel();
        let claim = self.inner.next_claim.fetch_add(1, Ordering::Relaxed);
        let lost;
        {
            let mut state = self.inner.lock();
            if state.threads.contains_key(thread_id) {
                return Err(AlreadyClaimed(thread_id.to_owned()));
            }
            state.released.retain(|released| released != thread_id);
            let buffered = state.unclaimed.remove(thread_id).unwrap_or_default();
            state.unclaimed_order.retain(|id| id != thread_id);
            lost = buffered.lost;
            for event in buffered.events {
                let _ = tx.send(event);
            }
            match state.closed.clone() {
                Some(closed) => {
                    let seq = state.next_seq();
                    let _ = tx.send(TransportEvent {
                        seq,
                        kind: EventKind::Closed(closed),
                    });
                }
                None => {
                    state.threads.insert(thread_id.to_owned(), Route { claim, tx });
                }
            }
        }
        Ok(ThreadSubscription {
            thread_id: thread_id.to_owned(),
            claim,
            events: rx,
            lost,
            transport: Arc::downgrade(&self.inner),
        })
    }

    /// Process-level notifications (no `threadId`: account, rate limits, a
    /// process-level MCP server, warnings), to every subscriber, then one
    /// [`EventKind::Closed`].
    pub fn subscribe_process(&self) -> mpsc::UnboundedReceiver<TransportEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut state = self.inner.lock();
        match state.closed.clone() {
            Some(closed) => {
                let seq = state.next_seq();
                let _ = tx.send(TransportEvent {
                    seq,
                    kind: EventKind::Closed(closed),
                });
            }
            None => state.process.push(tx),
        }
        rx
    }

    /// The account's rate limits as Codex told them since the process started
    /// or its account changed: `account/rateLimits/updated`, folded together.
    /// An update names no thread, and is in here before any later frame is
    /// delivered.
    pub fn rate_limits(&self) -> Option<GetAccountRateLimitsResponse> {
        self.inner.lock().rate_limits.clone()
    }

    /// Close stdin and end the process ([`SHUTDOWN_POLICY`]). Idempotent;
    /// [`Self::closed`] resolves once the reader has seen the end.
    pub fn close(&self) {
        self.inner.closing.store(true, Ordering::SeqCst);
        let _ = self.inner.writer.send(WriterCommand::Close);
        let child = self
            .inner
            .child
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        // Dropping it runs the shutdown policy on its own task.
        drop(child);
    }

    /// [`Self::close`], and when the process is gone.
    pub(super) fn end(&self) -> Gone {
        self.close();
        self.inner.gone.clone()
    }

    /// When the process is gone, once somebody ends it.
    pub(super) fn ending(&self) -> Option<Gone> {
        let closing = self.inner.closing.load(Ordering::SeqCst);
        closing.then(|| self.inner.gone.clone())
    }

    /// Resolves once the app-server hangs (see the module docs), `false` when
    /// it ends first. Doesn't keep the process alive.
    pub(super) fn hangs(&self) -> BoxFuture<'static, bool> {
        let transport = Arc::downgrade(&self.inner);
        let hearing = Arc::clone(&self.inner.hearing);
        let mut closed = self.inner.closed.subscribe();
        async move {
            tokio::select! {
                biased;
                _ = closed.wait_for(Option::is_some) => false,
                () = hearing.lost(&transport) => true,
            }
        }
        .boxed()
    }

    /// The user stops a turn: an app-server that owes an answer is probed at
    /// once.
    pub(super) fn urge(&self) {
        self.inner.hearing.urged.notify_one();
    }

    /// It hangs: end the transport for everyone who uses it. The process is
    /// still there ([`Self::end`]).
    pub(super) fn give_up(&self) {
        self.inner.finish(CloseCause::Hung, ExitReport::default());
    }

    pub fn is_closed(&self) -> bool {
        self.inner.lock().closed.is_some()
    }

    pub fn closed_reason(&self) -> Option<Arc<TransportClosed>> {
        self.inner.lock().closed.clone()
    }

    /// Resolves once the transport has ended.
    pub async fn closed(&self) -> Arc<TransportClosed> {
        let mut closed = self.inner.closed.subscribe();
        let ended = closed.wait_for(Option::is_some).await;
        match ended {
            Ok(reason) => reason.clone().unwrap_or_else(|| self.inner.closed_or_shutdown()),
            Err(_) => self.inner.closed_or_shutdown(),
        }
    }

    /// The process id of a spawned app-server.
    pub fn pid(&self) -> Option<u32> {
        self.inner
            .child
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(ChildProcess::id)
    }

    #[cfg(test)]
    fn pending_count(&self) -> usize {
        self.inner.lock().pending.len()
    }
}

impl State {
    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn is_released(&self, thread_id: &str) -> bool {
        self.released.iter().any(|released| released == thread_id)
    }

    fn remember_released(&mut self, thread_id: &str, max: usize) {
        if !self.is_released(thread_id) {
            self.released.push_back(thread_id.to_owned());
        }
        while self.released.len() > max {
            self.released.pop_front();
        }
    }

    fn note_rate_limits(&mut self, notification: &ServerNotification) {
        match notification {
            ServerNotification::AccountRateLimitsUpdated(update) => {
                let known = self
                    .rate_limits
                    .get_or_insert_with(|| GetAccountRateLimitsResponse {
                        rate_limits: update.rate_limits.clone(),
                        rate_limits_by_limit_id: None,
                        ordinary_usage_allowed: None,
                    });
                merge_rate_limits(known, update);
            }
            // Signed in or out: they were the last account's.
            ServerNotification::AccountUpdated(_) => self.rate_limits = None,
            _ => {}
        }
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send_frame(&self, frame: &Value) -> Result<(), SendError> {
        let line = serde_json::to_string(frame).map_err(SendError::Encode)?;
        if let Some(closed) = self.lock().closed.clone() {
            return Err(SendError::Closed(closed));
        }
        self.writer
            .send(WriterCommand::Line(line))
            .map_err(|_| SendError::Closed(self.closed_or_shutdown()))
    }

    /// Something came from the app-server.
    fn heard(&self) {
        let state = self.lock();
        self.hearing.heard(!state.pending.is_empty());
    }

    /// Ask for something Codex answers from memory. Nobody reads the answer.
    fn send_probe(&self) -> i64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, _) = oneshot::channel();
        self.lock().pending.insert(id, Pending { tx });
        let params = serde_json::json!({ "refreshToken": false });
        let _ = self.send_frame(&request_frame(
            &RequestId::Integer(id),
            AccountRead::METHOD,
            params,
        ));
        id
    }

    fn closed_or_shutdown(&self) -> Arc<TransportClosed> {
        self.lock().closed.clone().unwrap_or_else(|| {
            Arc::new(TransportClosed::new(CloseCause::Shutdown, None, None))
        })
    }

    /// One frame from the reader: routed and delivered under the lock.
    fn dispatch(&self, value: Value) {
        let incoming = match Incoming::from_value(value) {
            Ok(incoming) => incoming,
            Err(_) => {
                tracing::warn!(
                    target: "codeg_lib::drivers::codex::transport",
                    "[codex] skipped a line that is no JSON-RPC frame"
                );
                return;
            }
        };
        let mut deliveries = Vec::new();
        let mut thread_closed = false;
        {
            let mut state = self.lock();
            if state.closed.is_some() {
                // After the end nothing more is delivered.
                return;
            }
            let seq = state.next_seq();
            match incoming {
                Incoming::Response { id, result } => {
                    if let Some(pending) = take_pending(&mut state, &id) {
                        deliveries.push(Delivery::Respond(
                            pending.tx,
                            Ok(Sequenced { seq, value: result }),
                        ));
                    }
                }
                Incoming::Error { id, error } => {
                    match id.and_then(|id| take_pending(&mut state, &id)) {
                        Some(pending) => {
                            deliveries.push(Delivery::Respond(pending.tx, Err(Failure::Rpc(error))))
                        }
                        None => tracing::warn!(
                            target: "codeg_lib::drivers::codex::transport",
                            "[codex] an error for no pending request: code {}",
                            error.code
                        ),
                    }
                }
                Incoming::Request { id, method, params } => {
                    let thread_id = frame_thread_id(&params).map(str::to_owned);
                    let request = ServerRequest::from_parts(&method, params);
                    let event = TransportEvent {
                        seq,
                        kind: EventKind::Request(InboundRequest {
                            id: id.clone(),
                            request,
                        }),
                    };
                    match thread_id {
                        None => {
                            self.unknown.frame(&method);
                            deliveries.push(Delivery::Refuse(
                                id,
                                RpcError::new(
                                    RpcError::METHOD_NOT_FOUND,
                                    format!("Codeg does not handle `{method}`"),
                                ),
                            ))
                        }
                        Some(thread_id) => {
                            self.route(&mut state, &thread_id, event, &mut deliveries)
                        }
                    }
                }
                Incoming::Notification { method, params } => {
                    let thread_id = frame_thread_id(&params).map(str::to_owned);
                    let notification = ServerNotification::from_parts(&method, params);
                    if thread_id.is_none() && notification.is_news() {
                        self.unknown.frame(&method);
                    }
                    thread_closed = matches!(notification, ServerNotification::ThreadClosed(_));
                    state.note_rate_limits(&notification);
                    let event = TransportEvent {
                        seq,
                        kind: EventKind::Notification(notification),
                    };
                    match thread_id {
                        Some(thread_id) => {
                            self.route(&mut state, &thread_id, event, &mut deliveries)
                        }
                        None => {
                            state.process.retain(|tx| !tx.is_closed());
                            for tx in &state.process {
                                deliveries
                                    .push(Delivery::Event(tx.clone(), Box::new(event.clone())));
                            }
                        }
                    }
                }
            }
            deliver(&self.writer, deliveries);
        }
        if thread_closed {
            self.thread_closed.send_modify(|count| *count += 1);
        }
    }

    /// Route `event` for `thread_id`: to its subscription, into its buffer,
    /// or nowhere for a released thread (refusing a request).
    fn route(
        &self,
        state: &mut State,
        thread_id: &str,
        event: TransportEvent,
        deliveries: &mut Vec<Delivery>,
    ) {
        if let Some(route) = state.threads.get(thread_id) {
            if !route.tx.is_closed() {
                deliveries.push(Delivery::Event(route.tx.clone(), Box::new(event)));
                return;
            }
            // The subscription went and its drop hasn't run yet: released.
            state.threads.remove(thread_id);
            state.remember_released(thread_id, self.config.max_released_threads);
        }
        if state.is_released(thread_id) {
            if let EventKind::Request(request) = event.kind {
                deliveries.push(Delivery::Refuse(request.id, released_refusal(thread_id)));
            }
            return;
        }
        if !state.unclaimed.contains_key(thread_id) {
            while state.unclaimed_order.len() >= self.config.max_unclaimed_threads.max(1) {
                let Some(oldest) = state.unclaimed_order.pop_front() else {
                    break;
                };
                if let Some(evicted) = state.unclaimed.remove(&oldest) {
                    tracing::warn!(
                        target: "codeg_lib::drivers::codex::transport",
                        "[codex] dropped {} buffered frames of unclaimed thread {oldest}",
                        evicted.events.len()
                    );
                    refuse_buffered(&oldest, evicted.events, deliveries);
                }
            }
            state.unclaimed_order.push_back(thread_id.to_owned());
        }
        let max_events = self.config.max_unclaimed_events;
        let buffer = state.unclaimed.entry(thread_id.to_owned()).or_default();
        if buffer.events.len() < max_events {
            buffer.events.push_back(event);
        } else {
            buffer.lost += 1;
            refuse_buffered(thread_id, [event], deliveries);
        }
    }

    /// An over-long line (see [`RequestError::ResponseTooLarge`]).
    fn oversized(&self, len: usize, limit: usize, prefix: &str) {
        let head = scan_frame_head(prefix);
        let mut state = self.lock();
        if state.closed.is_some() {
            return;
        }
        state.next_seq();
        let mut deliveries = Vec::new();
        if head.method {
            match head.id {
                Some(id) => deliveries.push(Delivery::Refuse(
                    RequestId::Integer(id),
                    RpcError::new(
                        RpcError::INTERNAL_ERROR,
                        format!("the request is over Codeg's {limit}-byte line limit"),
                    ),
                )),
                None => {
                    tracing::warn!(
                        target: "codeg_lib::drivers::codex::transport",
                        "[codex] a {len}-byte app-server notification is over the line limit"
                    );
                    self.events_lost(&mut state, head, len, limit, &mut deliveries);
                }
            }
        } else {
            let ids: Vec<i64> = match head.id {
                Some(id) => vec![id],
                None => {
                    let mut ids: Vec<i64> = state.pending.keys().copied().collect();
                    ids.sort_unstable();
                    ids
                }
            };
            tracing::warn!(
                target: "codeg_lib::drivers::codex::transport",
                "[codex] a {len}-byte app-server response is over the line limit; failing {}",
                if head.id.is_some() { "its request" } else { "every pending request" }
            );
            for id in ids {
                if let Some(pending) = state.pending.remove(&id) {
                    deliveries.push(Delivery::Respond(
                        pending.tx,
                        Err(Failure::TooLarge { len, limit }),
                    ));
                }
            }
        }
        deliver(&self.writer, deliveries);
    }

    /// An unreadable notification: [`EventsLost`] to its thread, or to
    /// every live subscription.
    fn events_lost(
        &self,
        state: &mut State,
        head: FrameHead,
        len: usize,
        limit: usize,
        deliveries: &mut Vec<Delivery>,
    ) {
        let seq = state.seq;
        let event = |thread_id: Option<String>| TransportEvent {
            seq,
            kind: EventKind::EventsLost(EventsLost {
                method: head.method_name.clone(),
                thread_id,
                len,
                limit,
            }),
        };
        match head.thread_id.clone() {
            Some(thread_id) => {
                let lost = event(Some(thread_id.clone()));
                self.route(state, &thread_id, lost, deliveries);
            }
            None => {
                let routes = state.threads.values().map(|route| &route.tx);
                for tx in routes.chain(&state.process).filter(|tx| !tx.is_closed()) {
                    deliveries.push(Delivery::Event(tx.clone(), Box::new(event(None))));
                }
                for buffer in state.unclaimed.values_mut() {
                    buffer.lost += 1;
                }
            }
        }
    }

    /// The end (see the module docs). Later calls do nothing.
    fn finish(&self, cause: CloseCause, report: ExitReport) {
        let cause = if self.closing.load(Ordering::SeqCst) && cause == CloseCause::Eof {
            CloseCause::Shutdown
        } else {
            cause
        };
        let closed = Arc::new(TransportClosed::new(
            cause,
            report.status,
            report.stderr.as_deref(),
        ));
        {
            let mut state = self.lock();
            if state.closed.is_some() {
                return;
            }
            let mut deliveries = Vec::new();
            close_state(&mut state, &closed, &mut deliveries);
            deliver(&self.writer, deliveries);
        }
        tracing::debug!(
            target: "codeg_lib::drivers::codex::transport",
            "[codex] app-server transport ended: {closed}"
        );
        self.closed.send_replace(Some(closed));
        self.thread_closed.send_modify(|count| *count += 1);
    }

    /// A subscription went: stop routing to it and drop its late frames.
    fn release(&self, thread_id: &str, claim: u64) {
        let mut state = self.lock();
        if state
            .threads
            .get(thread_id)
            .is_some_and(|route| route.claim == claim)
        {
            state.threads.remove(thread_id);
            if state.closed.is_none() {
                state.remember_released(thread_id, self.config.max_released_threads);
            }
        }
    }
}

/// The last handle went while subscriptions may live on: they still get
/// their one `Closed`, and buffered requests are refused (the process reads
/// them before its stdin closes).
impl Drop for Inner {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        if state.closed.is_some() {
            return;
        }
        let closed = Arc::new(TransportClosed::new(CloseCause::Shutdown, None, None));
        let mut deliveries = Vec::new();
        close_state(state, &closed, &mut deliveries);
        deliver(&self.writer, deliveries);
    }
}

/// Mark `state` closed: fail every pending request, queue one `Closed` per
/// subscriber (their senders go with it, so the streams end after it), and
/// refuse the buffered requests.
fn close_state(state: &mut State, closed: &Arc<TransportClosed>, deliveries: &mut Vec<Delivery>) {
    state.closed = Some(closed.clone());
    for (_, pending) in state.pending.drain() {
        deliveries.push(Delivery::Respond(
            pending.tx,
            Err(Failure::Closed(closed.clone())),
        ));
    }
    let routes: Vec<Route> = state.threads.drain().map(|(_, route)| route).collect();
    let process = std::mem::take(&mut state.process);
    for tx in routes.into_iter().map(|route| route.tx).chain(process) {
        let seq = state.next_seq();
        deliveries.push(Delivery::Event(
            tx,
            Box::new(TransportEvent {
                seq,
                kind: EventKind::Closed(closed.clone()),
            }),
        ));
    }
    for (thread_id, buffer) in state.unclaimed.drain() {
        refuse_buffered(&thread_id, buffer.events, deliveries);
    }
    state.unclaimed_order.clear();
}

/// Hand the deliveries over. A request whose subscriber is gone is refused.
fn deliver(writer: &mpsc::UnboundedSender<WriterCommand>, deliveries: Vec<Delivery>) {
    for delivery in deliveries {
        match delivery {
            Delivery::Respond(tx, outcome) => {
                // The caller may have gone (cancelled).
                let _ = tx.send(outcome);
            }
            Delivery::Event(tx, event) => {
                if let Err(mpsc::error::SendError(event)) = tx.send(*event) {
                    if let EventKind::Request(request) = event.kind {
                        refuse(writer, &request.id, &gone_refusal());
                    }
                }
            }
            Delivery::Refuse(id, error) => refuse(writer, &id, &error),
        }
    }
}

fn refuse(writer: &mpsc::UnboundedSender<WriterCommand>, id: &RequestId, error: &RpcError) {
    if let Ok(line) = serde_json::to_string(&error_frame(id, error)) {
        let _ = writer.send(WriterCommand::Line(line));
    }
}

fn released_refusal(thread_id: &str) -> RpcError {
    RpcError::new(
        RpcError::INTERNAL_ERROR,
        format!("Codeg has closed thread {thread_id}"),
    )
}

fn gone_refusal() -> RpcError {
    RpcError::new(
        RpcError::INTERNAL_ERROR,
        "Codeg is no longer listening on this thread",
    )
}

fn take_pending(state: &mut State, id: &RequestId) -> Option<Pending> {
    match id {
        RequestId::Integer(id) => state.pending.remove(id),
        RequestId::String(_) => None,
    }
}

/// Refuse the server requests among dropped buffered frames: Codex would
/// otherwise wait on them for good.
fn refuse_buffered(
    thread_id: &str,
    events: impl IntoIterator<Item = TransportEvent>,
    deliveries: &mut Vec<Delivery>,
) {
    for event in events {
        if let EventKind::Request(request) = event.kind {
            deliveries.push(Delivery::Refuse(
                request.id,
                RpcError::new(
                    RpcError::INTERNAL_ERROR,
                    format!("Codeg dropped a request for unclaimed thread {thread_id}"),
                ),
            ));
        }
    }
}

// ---------------------------------------------------------------------------
// The head of an over-long line.
// ---------------------------------------------------------------------------

/// What the first bytes of an over-long line say about it.
#[derive(Debug, Default, PartialEq, Eq)]
struct FrameHead {
    /// A top-level integer `id`, when the prefix holds it whole.
    id: Option<i64>,
    /// A top-level `method` is in the prefix: the server's request or
    /// notification, not a response.
    method: bool,
    /// The method's name, when the prefix holds it whole.
    method_name: Option<String>,
    /// `params.threadId`, when the prefix holds it whole.
    thread_id: Option<String>,
}

/// One open container while scanning.
struct Open {
    object: bool,
    /// An object's next string is a key.
    expect_key: bool,
}

/// Scan the keys of a JSON object's truncated text: the top level's `id`
/// and `method`, and `params.threadId`. Other nested values and strings are
/// skipped; scanning stops where the prefix ends.
fn scan_frame_head(prefix: &str) -> FrameHead {
    let bytes = prefix.as_bytes();
    let mut head = FrameHead::default();
    let mut at = skip_ws(bytes, 0);
    if bytes.get(at) != Some(&b'{') {
        return head;
    }
    at += 1;
    let mut stack = vec![Open {
        object: true,
        expect_key: true,
    }];
    // The top-level `params` object is open (or about to be).
    let mut params_next = false;
    let mut in_params = false;
    while at < bytes.len() {
        let depth = stack.len();
        match bytes[at] {
            b'"' => {
                let Some(end) = string_end(bytes, at) else {
                    return head;
                };
                let top = stack.last_mut().expect("not empty");
                if !(top.object && top.expect_key) {
                    at = end;
                    continue;
                }
                top.expect_key = false;
                let key = &bytes[at + 1..end - 1];
                let colon = skip_ws(bytes, end);
                if bytes.get(colon) != Some(&b':') {
                    return head;
                }
                let value = skip_ws(bytes, colon + 1);
                if depth == 1 {
                    params_next = false;
                    match key {
                        b"id" => head.id = integer_at(bytes, value),
                        b"method" => {
                            head.method = true;
                            head.method_name = string_at(bytes, value);
                        }
                        b"params" => params_next = true,
                        _ => {}
                    }
                } else if depth == 2 && in_params && key == b"threadId" {
                    head.thread_id = string_at(bytes, value);
                }
                at = value;
                continue;
            }
            b'{' | b'[' => {
                let object = bytes[at] == b'{';
                if depth == 1 {
                    in_params = object && params_next;
                    params_next = false;
                }
                stack.push(Open {
                    object,
                    expect_key: object,
                });
            }
            b'}' | b']' => {
                stack.pop();
                match stack.len() {
                    0 => return head,
                    1 => in_params = false,
                    _ => {}
                }
            }
            b',' => {
                if let Some(top) = stack.last_mut() {
                    top.expect_key = top.object;
                }
            }
            _ => {}
        }
        at += 1;
    }
    head
}

/// The plain (escape-free) string at `at`, unless the prefix cuts it short.
fn string_at(bytes: &[u8], at: usize) -> Option<String> {
    if bytes.get(at) != Some(&b'"') {
        return None;
    }
    let end = string_end(bytes, at)?;
    let text = std::str::from_utf8(&bytes[at + 1..end - 1]).ok()?;
    (!text.is_empty() && !text.contains('\\')).then(|| text.to_owned())
}

fn skip_ws(bytes: &[u8], mut at: usize) -> usize {
    while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
        at += 1;
    }
    at
}

/// Just past the string that starts (with its `"`) at `start`; `None` when
/// the prefix ends inside it.
fn string_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut at = start + 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'"' => return Some(at + 1),
            _ => at += 1,
        }
    }
    None
}

/// The integer at `at`, unless the prefix cuts it short.
fn integer_at(bytes: &[u8], at: usize) -> Option<i64> {
    let mut end = at;
    if bytes.get(end) == Some(&b'-') {
        end += 1;
    }
    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
        end += 1;
    }
    if end >= bytes.len() {
        return None;
    }
    std::str::from_utf8(&bytes[at..end]).ok()?.parse().ok()
}

/// Removes a pending request whose call was dropped. The app-server goes on
/// owing the answer until it is heard ([`Hearing::silent_since`]): most calls
/// are given up on before [`SILENCE`] is over, and would never show a hang.
struct PendingGuard<'a> {
    inner: &'a Inner,
    id: i64,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.inner.lock().pending.remove(&self.id);
    }
}

/// One thread's frames, in arrival order. Ends after [`EventKind::Closed`].
pub struct ThreadSubscription {
    thread_id: String,
    claim: u64,
    events: mpsc::UnboundedReceiver<TransportEvent>,
    lost: u64,
    transport: Weak<Inner>,
}

impl fmt::Debug for ThreadSubscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThreadSubscription")
            .field("thread_id", &self.thread_id)
            .field("lost", &self.lost)
            .finish_non_exhaustive()
    }
}

impl ThreadSubscription {
    pub fn thread_id(&self) -> &str {
        &self.thread_id
    }

    /// The next frame; `None` once the stream has ended.
    pub async fn next(&mut self) -> Option<TransportEvent> {
        self.events.recv().await
    }

    /// The next frame if one is waiting.
    pub fn try_next(&mut self) -> Option<TransportEvent> {
        self.events.try_recv().ok()
    }

    /// Frames dropped while the thread was unclaimed and its buffer full: a
    /// non-zero count means the driver resyncs from `thread/read`.
    pub fn lost_events(&self) -> u64 {
        self.lost
    }
}

/// Releases the thread and refuses the server requests still unread.
impl Drop for ThreadSubscription {
    fn drop(&mut self) {
        // From here a send fails, and the deliverer refuses a request.
        self.events.close();
        let Some(inner) = self.transport.upgrade() else {
            return;
        };
        inner.release(&self.thread_id, self.claim);
        let mut unread = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            if let EventKind::Request(request) = event.kind {
                unread.push(Delivery::Refuse(
                    request.id,
                    released_refusal(&self.thread_id),
                ));
            }
        }
        deliver(&inner.writer, unread);
    }
}

// ---------------------------------------------------------------------------
// Tasks.
// ---------------------------------------------------------------------------

/// A spawned app-server.
struct Process {
    child: ChildProcess,
    gone: BoxFuture<'static, bool>,
    report: BoxFuture<'static, ExitReport>,
    tail: Arc<StderrTail>,
}

#[derive(Debug, Default)]
struct ExitReport {
    status: Option<ExitStatus>,
    /// Raw; sanitized into [`TransportClosed`].
    stderr: Option<String>,
}

/// The one writer: frames in order, each flushed. Ends (closing the pipe)
/// on `Close`, when every handle is gone, or on a write error.
async fn run_writer<W: AsyncWrite + Unpin>(
    inner: Weak<Inner>,
    mut writer: JsonlWriter<W>,
    mut commands: mpsc::UnboundedReceiver<WriterCommand>,
) {
    while let Some(command) = commands.recv().await {
        let line = match command {
            WriterCommand::Line(line) => line,
            WriterCommand::Close => break,
        };
        if let Err(error) = writer.send_line(line).await {
            if let Some(inner) = inner.upgrade() {
                inner.finish(
                    CloseCause::WriteFailed(error.to_string()),
                    ExitReport::default(),
                );
            }
            break;
        }
    }
    // Shut the stream down rather than only drop it: a split or shared
    // stream (the in-memory duplex) shows EOF to the peer only then.
    let mut stream = writer.into_inner();
    let _ = stream.shutdown().await;
}

/// The resident reader (see the module docs). Holds the transport weakly:
/// once every handle is gone it stops, and the process with it.
async fn run_reader<R: AsyncRead + Unpin>(
    inner: Weak<Inner>,
    mut reader: JsonlReader<R>,
    exit: Option<BoxFuture<'static, ExitReport>>,
) {
    let cause = loop {
        let frame = reader.next::<Value>().await;
        let Some(transport) = inner.upgrade() else {
            return;
        };
        match frame {
            None => break CloseCause::Eof,
            Some(Ok(value)) => transport.dispatch(value),
            Some(Err(FrameError::LineTooLong {
                len, limit, prefix, ..
            })) => transport.oversized(len, limit, &prefix),
            Some(Err(error)) if error.is_recoverable() => {
                // The line's text stays out of the log.
                tracing::warn!(
                    target: "codeg_lib::drivers::codex::transport",
                    "[codex] skipped an undecodable app-server line"
                );
            }
            Some(Err(error)) => break CloseCause::ReadFailed(error.to_string()),
        }
        transport.heard();
    };
    let report = match exit {
        Some(exit) => tokio::time::timeout(EXIT_REPORT_WAIT, exit)
            .await
            .unwrap_or_default(),
        None => ExitReport::default(),
    };
    if let Some(transport) = inner.upgrade() {
        transport.finish(cause, report);
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! An in-memory app-server peer for the transport and pool tests.

    use super::*;
    use tokio::io::{DuplexStream, ReadHalf, WriteHalf};

    /// The server's end of an in-memory transport.
    pub(crate) struct FakeServer {
        reader: JsonlReader<ReadHalf<DuplexStream>>,
        writer: Option<JsonlWriter<WriteHalf<DuplexStream>>>,
    }

    impl FakeServer {
        /// A transport and the peer it talks to.
        pub(crate) fn pair(config: TransportConfig) -> (CodexTransport, Self) {
            let (client, server) = tokio::io::duplex(1 << 20);
            let (client_read, client_write) = tokio::io::split(client);
            let (server_read, server_write) = tokio::io::split(server);
            let transport = CodexTransport::start(client_read, client_write, config);
            (
                transport,
                Self {
                    reader: JsonlReader::new(server_read),
                    writer: Some(JsonlWriter::new(server_write)),
                },
            )
        }

        /// The next frame the client wrote.
        pub(crate) async fn recv(&mut self) -> Value {
            self.reader
                .next::<Value>()
                .await
                .expect("the client wrote a frame")
                .expect("a valid frame")
        }

        /// The next frame, or `None` once the client's end has closed.
        pub(crate) async fn recv_eof(&mut self) -> Option<Value> {
            self.reader.next::<Value>().await.map(|frame| frame.expect("valid"))
        }

        pub(crate) async fn send(&mut self, frame: Value) {
            self.writer
                .as_mut()
                .expect("not hung up")
                .send(&frame)
                .await
                .expect("send");
        }

        pub(crate) async fn send_raw(&mut self, line: String) {
            self.writer
                .as_mut()
                .expect("not hung up")
                .send_line(line)
                .await
                .expect("send");
        }

        /// The process "dies": its stdout closes.
        pub(crate) async fn hang_up(&mut self) {
            if let Some(writer) = self.writer.take() {
                let mut stream = writer.into_inner();
                let _ = stream.shutdown().await;
            }
        }

        /// Answer the `initialize` handshake as 0.179.0 does.
        pub(crate) async fn handshake(&mut self) {
            let request = self.recv().await;
            assert_eq!(request["method"], "initialize");
            self.send(serde_json::json!({
                "id": request["id"],
                "result": {
                    "userAgent":
                        "codeg/0.179.0 (Mac OS 27.2.1; arm64) xterm-256color (codeg; 0.0.0)",
                    "codexHome": "/fixture/codex-home",
                    "platformFamily": "unix",
                    "platformOs": "macos"
                }
            }))
            .await;
            let initialized = self.recv().await;
            assert_eq!(initialized, serde_json::json!({"method": "initialized"}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::FakeServer;
    use super::*;
    use crate::drivers::codex::types::{
        ThreadIdParams, ThreadResume, ThreadResumeParams, ThreadTurnsList, ThreadTurnsListParams,
        ThreadUnsubscribe, TurnStart, TurnStartParams, TurnStatus, UserInput,
    };
    use serde_json::json;
    use tokio::task::JoinHandle;

    fn turn(id: &str, status: &str) -> Value {
        json!({
            "id": id, "clientTurnId": null, "rootTurnId": id, "items": [],
            "itemsView": "notLoaded", "status": status, "error": null,
            "startedAt": 1, "completedAt": null, "durationMs": null
        })
    }

    fn delta(thread: &str, text: &str) -> Value {
        json!({"method": "item/agentMessage/delta", "params": {
            "threadId": thread, "turnId": "u1", "itemId": "m1", "delta": text
        }})
    }

    fn delta_text(event: &TransportEvent) -> String {
        match &event.kind {
            EventKind::Notification(ServerNotification::AgentMessageDelta(delta)) => {
                delta.delta.clone()
            }
            other => panic!("expected a delta, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn the_handshake_reads_the_version() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let params = InitializeParams::codeg();
        let (handshake, ()) = tokio::join!(transport.initialize(&params), server.handshake());
        let handshake = handshake.expect("handshake");
        assert_eq!(handshake.version, Some(semver::Version::new(0, 179, 0)));
        assert_eq!(handshake.platform_os.as_deref(), Some("macos"));
    }

    /// `turn/completed` can come before the `turn/start` response: both are
    /// delivered, and their sequence numbers tell the order.
    #[tokio::test]
    async fn turn_completed_before_the_turn_start_response_keeps_arrival_order() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let mut thread = transport.claim_thread("t1").expect("claim");
        let params = TurnStartParams {
            thread_id: "t1".to_owned(),
            input: vec![UserInput::text("hi")],
            ..TurnStartParams::default()
        };
        let call = transport.call_sequenced::<TurnStart>(&params);
        let serve = async {
            let request = server.recv().await;
            assert_eq!(request["method"], "turn/start");
            assert!(request.get("jsonrpc").is_none());
            server
                .send(json!({"method": "turn/completed", "params": {
                    "threadId": "t1", "turn": turn("u1", "completed")
                }}))
                .await;
            server
                .send(json!({"id": request["id"], "result": {"turn": turn("u1", "inProgress")}}))
                .await;
        };
        let (response, ()) = tokio::join!(call, serve);
        let response = response.expect("turn/start");
        let completed = thread.next().await.expect("turn/completed");
        match &completed.kind {
            EventKind::Notification(ServerNotification::TurnCompleted(done)) => {
                assert_eq!(done.turn.status, TurnStatus::Completed);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(response.value.turn.status, TurnStatus::InProgress);
        assert!(completed.seq < response.seq, "arrival order is kept");
    }

    #[tokio::test]
    async fn two_threads_interleaved_each_see_their_own_frames_in_order() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let mut a = transport.claim_thread("A").expect("claim A");
        let mut b = transport.claim_thread("B").expect("claim B");
        for (thread, text) in [("A", "a1"), ("B", "b1"), ("A", "a2"), ("B", "b2"), ("A", "a3")] {
            server.send(delta(thread, text)).await;
        }
        let mut seen_a = Vec::new();
        for _ in 0..3 {
            seen_a.push(delta_text(&a.next().await.expect("A frame")));
        }
        let mut seen_b = Vec::new();
        for _ in 0..2 {
            seen_b.push(delta_text(&b.next().await.expect("B frame")));
        }
        assert_eq!(seen_a, ["a1", "a2", "a3"]);
        assert_eq!(seen_b, ["b1", "b2"]);
        assert!(a.try_next().is_none());
        assert!(b.try_next().is_none());
    }

    /// A child's frames wait for its claim — requests included — then
    /// arrive in order ahead of the live ones.
    #[tokio::test]
    async fn an_unclaimed_child_is_buffered_until_claimed() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let mut parent = transport.claim_thread("P").expect("claim P");
        server.send(delta("C", "c1")).await;
        server
            .send(json!({"method": "item/commandExecution/requestApproval", "id": 0, "params": {
                "kind": "command", "threadId": "C", "turnId": "u", "itemId": "i",
                "startedAtMs": 1, "environmentId": null
            }}))
            .await;
        server.send(delta("C", "c2")).await;
        // The parent announces the child, then the child goes on.
        server.send(delta("P", "spawned")).await;
        assert_eq!(delta_text(&parent.next().await.expect("parent")), "spawned");

        let mut child = transport.claim_thread("C").expect("claim C");
        server.send(delta("C", "c3")).await;
        assert_eq!(delta_text(&child.next().await.unwrap()), "c1");
        match child.next().await.unwrap().kind {
            EventKind::Request(InboundRequest {
                id,
                request: ServerRequest::CommandExecutionApproval(approval),
            }) => {
                assert_eq!(id, RequestId::Integer(0));
                assert_eq!(approval.thread_id, "C");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(delta_text(&child.next().await.unwrap()), "c2");
        assert_eq!(delta_text(&child.next().await.unwrap()), "c3");
        assert_eq!(child.lost_events(), 0);
        assert!(matches!(
            transport.claim_thread("C"),
            Err(AlreadyClaimed(id)) if id == "C"
        ));
    }

    #[tokio::test]
    async fn a_full_buffer_counts_lost_frames_and_refuses_their_requests() {
        let config = TransportConfig {
            max_unclaimed_events: 2,
            ..TransportConfig::default()
        };
        let (transport, mut server) = FakeServer::pair(config);
        server.send(delta("C", "c1")).await;
        server.send(delta("C", "c2")).await;
        server.send(delta("C", "c3")).await;
        server
            .send(json!({"method": "item/tool/requestUserInput", "id": 5, "params": {
                "threadId": "C", "turnId": "u", "itemId": "i", "questions": [],
                "isBlocking": true, "autoResolutionMs": null
            }}))
            .await;
        let refusal = server.recv().await;
        assert_eq!(refusal["id"], 5);
        assert_eq!(refusal["error"]["code"], RpcError::INTERNAL_ERROR);
        let mut child = transport.claim_thread("C").expect("claim");
        assert_eq!(child.lost_events(), 2);
        assert_eq!(delta_text(&child.next().await.unwrap()), "c1");
        assert_eq!(delta_text(&child.next().await.unwrap()), "c2");
        assert!(child.try_next().is_none());
    }

    #[tokio::test]
    async fn a_released_thread_drops_its_frames_and_refuses_its_requests() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        drop(transport.claim_thread("T").expect("claim"));
        server.send(delta("T", "late")).await;
        server
            .send(json!({"method": "item/fileChange/requestApproval", "id": 3, "params": {
                "threadId": "T", "turnId": "u", "itemId": "i", "startedAtMs": 1
            }}))
            .await;
        let refusal = server.recv().await;
        assert_eq!(refusal["id"], 3);
        assert!(refusal.get("error").is_some());
        // Claimed again (a resume), it starts clean.
        let mut again = transport.claim_thread("T").expect("claim again");
        assert!(again.try_next().is_none());
        server.send(delta("T", "fresh")).await;
        assert_eq!(delta_text(&again.next().await.unwrap()), "fresh");
    }

    #[tokio::test]
    async fn a_request_without_a_thread_is_refused() {
        let (_transport, mut server) = FakeServer::pair(TransportConfig::default());
        server
            .send(json!({"method": "account/chatgptAuthTokens/refresh", "id": 9, "params": {
                "reason": "unauthorized"
            }}))
            .await;
        let refusal = server.recv().await;
        assert_eq!(refusal["id"], 9);
        assert_eq!(refusal["error"]["code"], RpcError::METHOD_NOT_FOUND);
    }

    #[tokio::test]
    async fn process_level_notifications_reach_every_process_subscriber() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let mut first = transport.subscribe_process();
        let mut second = transport.subscribe_process();
        server
            .send(json!({"method": "account/rateLimits/updated", "params": {"rateLimits": {
                "limitId": "codex", "limitName": null, "primary": null, "secondary": null,
                "credits": null, "spendControlReached": null, "planType": null,
                "rateLimitReachedType": null
            }}}))
            .await;
        for subscriber in [&mut first, &mut second] {
            let event = subscriber.recv().await.expect("event");
            assert!(matches!(
                event.kind,
                EventKind::Notification(ServerNotification::AccountRateLimitsUpdated(_))
            ));
        }
    }

    #[tokio::test]
    async fn rate_limit_updates_add_up_until_the_account_changes() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let mut thread = transport.claim_thread("T").expect("claim");
        let update = |primary: Value, secondary: Value| {
            json!({"method": "account/rateLimits/updated", "params": {"rateLimits": {
                "limitId": "codex", "primary": primary, "secondary": secondary
            }}})
        };
        let window = |used: f64, resets_at: i64| {
            json!({"usedPercent": used, "resetsAt": resets_at})
        };
        assert_eq!(transport.rate_limits(), None);
        server.send(update(window(90.0, 100), window(40.0, 200))).await;
        server.send(update(window(100.0, 100), Value::Null)).await;
        server.send(delta("T", "after both")).await;
        assert_eq!(delta_text(&thread.next().await.unwrap()), "after both");
        let known = transport.rate_limits().expect("told").rate_limits;
        assert_eq!(known.primary.expect("told").used_percent, 100.0);
        assert_eq!(known.secondary.expect("kept").resets_at, Some(200));

        server
            .send(json!({"method": "account/updated", "params": {
                "authMode": "chatgpt", "planType": "plus"
            }}))
            .await;
        server.send(delta("T", "signed in again")).await;
        assert_eq!(delta_text(&thread.next().await.unwrap()), "signed in again");
        assert_eq!(transport.rate_limits(), None);
    }

    /// The process dies: pending requests fail, every subscriber hears it
    /// once, and its stream ends.
    #[tokio::test]
    async fn process_death_fails_pending_requests_and_notifies_once() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let mut thread = transport.claim_thread("T").expect("claim");
        let mut process = transport.subscribe_process();
        let params = ThreadIdParams::new("T");
        let call = transport.call::<ThreadUnsubscribe>(&params);
        let die = async {
            let request = server.recv().await;
            assert_eq!(request["method"], "thread/unsubscribe");
            server.hang_up().await;
        };
        let (outcome, ()) = tokio::join!(call, die);
        match outcome {
            Err(RequestError::Closed { method, closed }) => {
                assert_eq!(method, "thread/unsubscribe");
                assert_eq!(closed.cause, CloseCause::Eof);
            }
            other => panic!("expected Closed, got {other:?}"),
        }
        assert!(matches!(
            thread.next().await.map(|event| event.kind),
            Some(EventKind::Closed(_))
        ));
        assert!(thread.next().await.is_none(), "one Closed, then the end");
        assert!(matches!(
            process.recv().await.map(|event| event.kind),
            Some(EventKind::Closed(_))
        ));
        assert!(process.recv().await.is_none());
        assert!(transport.is_closed());
        assert_eq!(transport.closed().await.cause, CloseCause::Eof);
        // Afterwards, calls fail at once and claims end at once.
        assert!(matches!(
            transport.call::<ThreadUnsubscribe>(&params).await,
            Err(RequestError::Closed { .. })
        ));
        let mut late = transport.claim_thread("U").expect("claim");
        assert!(matches!(
            late.next().await.map(|event| event.kind),
            Some(EventKind::Closed(_))
        ));
        assert!(late.next().await.is_none());
    }

    /// "thread … is closing; retry" is retried once the thread has closed.
    #[tokio::test(start_paused = true)]
    async fn is_closing_is_retried_after_thread_closed() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let params = ThreadResumeParams {
            thread_id: "T".to_owned(),
            ..ThreadResumeParams::default()
        };
        let call = transport.call::<ThreadResume>(&params);
        let serve = async {
            let first = server.recv().await;
            assert_eq!(first["method"], "thread/resume");
            server
                .send(json!({"id": first["id"], "error": {
                    "code": -32600,
                    "message": "thread T is closing; retry thread/resume after the thread is closed"
                }}))
                .await;
            server
                .send(json!({"method": "thread/closed", "params": {"threadId": "T"}}))
                .await;
            let second = server.recv().await;
            assert_eq!(second["method"], "thread/resume");
            assert_ne!(second["id"], first["id"], "a new request id");
            server
                .send(json!({"id": second["id"], "result": {
                    "thread": {"id": "T", "status": {"type": "idle"}, "turns": []},
                    "model": "m", "modelProvider": "openai", "cwd": "/w",
                    "approvalPolicy": "never", "approvalsReviewer": "user",
                    "sandbox": {"type": "dangerFullAccess"}, "reasoningEffort": null,
                    "collaborationMode": null, "initialTurnsPage": null,
                    "turnsBackwardsCursor": null, "itemsBackwardsCursor": null
                }}))
                .await;
        };
        let (resumed, ()) = tokio::join!(call, serve);
        assert_eq!(resumed.expect("resumed").thread.id, "T");
    }

    /// The retry is bounded: past the budget the refusal is returned.
    #[tokio::test(start_paused = true)]
    async fn is_closing_retries_stop_at_the_budget() {
        let config = TransportConfig::default();
        let budget = config.closing_retry_budget;
        let poll = config.closing_retry_poll;
        let (transport, mut server) = FakeServer::pair(config);
        let params = ThreadResumeParams {
            thread_id: "T".to_owned(),
            ..ThreadResumeParams::default()
        };
        let started = tokio::time::Instant::now();
        let call = transport.call::<ThreadResume>(&params);
        let refuse = async {
            let mut attempts = 0u32;
            while let Some(request) = server.recv_eof().await {
                attempts += 1;
                server
                    .send(json!({"id": request["id"], "error": {
                        "code": -32600,
                        "message": "thread T is closing; retry after the thread is closed"
                    }}))
                    .await;
                if attempts > 1000 {
                    break;
                }
            }
            attempts
        };
        let outcome = tokio::select! {
            outcome = call => outcome,
            _ = refuse => panic!("the server stopped first"),
        };
        let error = outcome.expect_err("refused");
        assert!(error.rpc().is_some_and(RpcError::is_thread_closing), "{error}");
        let elapsed = started.elapsed();
        assert!(elapsed >= budget, "{elapsed:?}");
        assert!(elapsed < budget + poll * 2, "{elapsed:?}");
    }

    #[tokio::test]
    async fn a_dropped_call_forgets_its_id_and_a_late_answer_is_ignored() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let params = ThreadIdParams::new("T");
        {
            let call = transport.call::<ThreadUnsubscribe>(&params);
            futures::pin_mut!(call);
            assert!(call.as_mut().now_or_never().is_none());
            assert_eq!(transport.pending_count(), 1);
        }
        assert_eq!(transport.pending_count(), 0);
        let request = server.recv().await;
        server
            .send(json!({"id": request["id"], "result": {"status": "unsubscribed"}}))
            .await;
        // The transport is still good for the next call.
        let next = transport.call::<ThreadUnsubscribe>(&params);
        let serve = async {
            let request = server.recv().await;
            server
                .send(json!({"id": request["id"], "result": {"status": "notLoaded"}}))
                .await;
        };
        let (answer, ()) = tokio::join!(next, serve);
        assert_eq!(
            answer.expect("answered").status,
            crate::drivers::codex::types::ThreadUnsubscribeStatus::NotLoaded
        );
    }

    /// Concurrent calls are answered by id, in whatever order.
    #[tokio::test]
    async fn concurrent_calls_are_matched_by_id() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let a = ThreadIdParams::new("A");
        let b = ThreadIdParams::new("B");
        let calls = async {
            tokio::join!(
                transport.call::<ThreadUnsubscribe>(&a),
                transport.call::<ThreadUnsubscribe>(&b)
            )
        };
        let serve = async {
            let first = server.recv().await;
            let second = server.recv().await;
            let status = |request: &Value| {
                if request["params"]["threadId"] == "A" {
                    "notLoaded"
                } else {
                    "unsubscribed"
                }
            };
            // Answer the second first.
            server
                .send(json!({"id": second["id"], "result": {"status": status(&second)}}))
                .await;
            server
                .send(json!({"id": first["id"], "result": {"status": status(&first)}}))
                .await;
        };
        let ((a, b), ()) = tokio::join!(calls, serve);
        use crate::drivers::codex::types::ThreadUnsubscribeStatus as Status;
        assert_eq!(a.unwrap().status, Status::NotLoaded);
        assert_eq!(b.unwrap().status, Status::Unsubscribed);
    }

    fn approval(id: i64, thread: &str) -> Value {
        json!({"method": "item/commandExecution/requestApproval", "id": id, "params": {
            "kind": "command", "threadId": thread, "turnId": "u", "itemId": "i",
            "startedAtMs": 1, "environmentId": null
        }})
    }

    fn page(thread: &str) -> ThreadTurnsListParams {
        ThreadTurnsListParams {
            thread_id: thread.to_owned(),
            cursor: None,
            limit: Some(50),
            sort_direction: None,
            items_view: None,
        }
    }

    /// A request id from a frame the client wrote.
    fn id_of(frame: &Value) -> i64 {
        frame["id"].as_i64().expect("an integer id")
    }

    /// An approval nobody read when its subscription went is refused.
    #[tokio::test]
    async fn dropping_a_subscription_refuses_its_unread_requests() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let thread = transport.claim_thread("T").expect("claim");
        server.send(approval(5, "T")).await;
        server.send(delta("T", "after")).await;
        // Routing and delivery share the lock: at seq 2 both are queued.
        while transport.inner.lock().seq < 2 {
            tokio::task::yield_now().await;
        }
        drop(thread);
        let refusal = server.recv().await;
        assert_eq!(refusal["id"], 5);
        assert_eq!(refusal["error"]["code"], RpcError::INTERNAL_ERROR);
    }

    /// A request whose subscriber's receiver is gone is refused, not lost.
    #[tokio::test]
    async fn a_failed_delivery_refuses_the_request() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let (tx, rx) = mpsc::unbounded_channel();
        drop(rx);
        let request = ServerRequest::from_parts(
            "item/fileChange/requestApproval",
            json!({"threadId": "T", "turnId": "u", "itemId": "i", "startedAtMs": 1}),
        );
        let event = TransportEvent {
            seq: 1,
            kind: EventKind::Request(InboundRequest {
                id: RequestId::Integer(8),
                request,
            }),
        };
        deliver(
            &transport.inner.writer,
            vec![Delivery::Event(tx, Box::new(event))],
        );
        let refusal = server.recv().await;
        assert_eq!(refusal["id"], 8);
        assert_eq!(refusal["error"]["code"], RpcError::INTERNAL_ERROR);
    }

    /// The end racing the reader: `Closed` is still the last event, once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn closed_is_last_even_when_the_end_races_the_reader() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let mut thread = transport.claim_thread("T").expect("claim");
        let inner = transport.inner.clone();
        let flood = async {
            for n in 0..500 {
                server.send(delta("T", &n.to_string())).await;
            }
        };
        let end = async {
            for _ in 0..50 {
                tokio::task::yield_now().await;
            }
            inner.finish(
                CloseCause::WriteFailed("broken pipe".to_owned()),
                ExitReport::default(),
            );
        };
        tokio::join!(flood, end);
        let mut events = Vec::new();
        while let Some(event) = thread.next().await {
            events.push(event);
        }
        let closed = events
            .iter()
            .filter(|event| matches!(event.kind, EventKind::Closed(_)))
            .count();
        assert_eq!(closed, 1, "one Closed");
        assert!(matches!(
            events.last().map(|event| &event.kind),
            Some(EventKind::Closed(_))
        ));
        // Delivered in arrival order.
        assert!(events.windows(2).all(|pair| pair[0].seq < pair[1].seq));
    }

    /// The last handle goes while subscriptions live on: each still gets
    /// one `Closed`, then its stream ends.
    #[tokio::test]
    async fn dropping_the_last_handle_closes_every_subscription_once() {
        let (transport, _server) = FakeServer::pair(TransportConfig::default());
        let mut thread = transport.claim_thread("T").expect("claim");
        let mut process = transport.subscribe_process();
        drop(transport);
        match thread.next().await.map(|event| event.kind) {
            Some(EventKind::Closed(closed)) => assert_eq!(closed.cause, CloseCause::Shutdown),
            other => panic!("expected Closed, got {other:?}"),
        }
        assert!(thread.next().await.is_none());
        assert!(matches!(
            process.recv().await.map(|event| event.kind),
            Some(EventKind::Closed(_))
        ));
        assert!(process.recv().await.is_none());
    }

    /// An over-long response whose id is in its head fails that request
    /// only, with a typed error; the others are answered.
    #[tokio::test]
    async fn an_oversized_response_fails_its_own_request() {
        let config = TransportConfig {
            max_line_bytes: 256,
            ..TransportConfig::default()
        };
        let (transport, mut server) = FakeServer::pair(config);
        let list = page("T");
        let other = ThreadIdParams::new("T");
        let calls = async {
            tokio::join!(
                transport.call::<ThreadTurnsList>(&list),
                transport.call::<ThreadUnsubscribe>(&other)
            )
        };
        let serve = async {
            let first = server.recv().await;
            let second = server.recv().await;
            let (list, unsubscribe) = if first["method"] == "thread/turns/list" {
                (first, second)
            } else {
                (second, first)
            };
            let huge = format!(
                r#"{{"id":{},"result":{{"data":[],"pad":"{}"}}}}"#,
                id_of(&list),
                "x".repeat(1024)
            );
            server.send_raw(huge).await;
            server
                .send(json!({"id": unsubscribe["id"], "result": {"status": "unsubscribed"}}))
                .await;
        };
        let ((list, unsubscribe), ()) = tokio::join!(calls, serve);
        assert!(
            matches!(
                list,
                Err(RequestError::ResponseTooLarge {
                    method: "thread/turns/list",
                    limit: 256,
                    ..
                })
            ),
            "{list:?}"
        );
        assert!(unsubscribe.is_ok());
    }

    /// An over-long response whose id is past its head can't be
    /// attributed: every pending request fails with the same typed error.
    #[tokio::test]
    async fn an_unattributable_oversized_response_fails_every_pending_request() {
        let config = TransportConfig {
            max_line_bytes: 256,
            ..TransportConfig::default()
        };
        let (transport, mut server) = FakeServer::pair(config);
        let read = ThreadIdParams::new("T");
        let list = page("T");
        let calls = async {
            tokio::join!(
                transport.call::<ThreadUnsubscribe>(&read),
                transport.call::<ThreadTurnsList>(&list)
            )
        };
        let serve = async {
            let first = server.recv().await;
            let _second = server.recv().await;
            // `result` first and longer than the kept 4 KiB: no id in sight.
            let huge = format!(
                r#"{{"result":{{"pad":"{}"}},"id":{}}}"#,
                "x".repeat(8 * 1024),
                id_of(&first)
            );
            server.send_raw(huge).await;
        };
        let ((a, b), ()) = tokio::join!(calls, serve);
        assert!(matches!(a, Err(RequestError::ResponseTooLarge { .. })), "{a:?}");
        assert!(matches!(b, Err(RequestError::ResponseTooLarge { .. })), "{b:?}");
        assert_eq!(transport.pending_count(), 0);
    }

    /// An over-long server request is refused by its id, and fails nothing
    /// of Codeg's.
    #[tokio::test]
    async fn an_oversized_server_request_is_refused() {
        let config = TransportConfig {
            max_line_bytes: 256,
            ..TransportConfig::default()
        };
        let (transport, mut server) = FakeServer::pair(config);
        let other = ThreadIdParams::new("T");
        let call = transport.call::<ThreadUnsubscribe>(&other);
        let serve = async {
            let request = server.recv().await;
            let huge = format!(
                r#"{{"id":{},"method":"item/tool/requestUserInput","params":{{"pad":"{}"}}}}"#,
                id_of(&request),
                "x".repeat(1024)
            );
            server.send_raw(huge).await;
            let refusal = server.recv().await;
            assert_eq!(refusal["id"], request["id"]);
            assert!(refusal.get("error").is_some());
            server
                .send(json!({"id": request["id"], "result": {"status": "unsubscribed"}}))
                .await;
        };
        let (answer, ()) = tokio::join!(call, serve);
        assert!(answer.is_ok(), "{answer:?}");
    }

    fn small_lines() -> TransportConfig {
        TransportConfig {
            max_line_bytes: 256,
            ..TransportConfig::default()
        }
    }

    fn events_lost(event: &TransportEvent) -> &EventsLost {
        match &event.kind {
            EventKind::EventsLost(lost) => lost,
            other => panic!("expected EventsLost, got {other:?}"),
        }
    }

    /// An unreadable notification that names its thread up front: that
    /// thread, and only it, is told to resync.
    #[tokio::test]
    async fn an_oversized_notification_naming_its_thread_tells_that_thread() {
        let (transport, mut server) = FakeServer::pair(small_lines());
        let mut a = transport.claim_thread("A").expect("claim A");
        let mut b = transport.claim_thread("B").expect("claim B");
        let huge = format!(
            r#"{{"method":"turn/completed","params":{{"threadId":"A","turn":{{"pad":"{}"}}}}}}"#,
            "x".repeat(1024)
        );
        server.send_raw(huge).await;
        server.send(delta("B", "b1")).await;
        server.send(delta("A", "a1")).await;
        let lost = a.next().await.expect("A event");
        assert_eq!(
            events_lost(&lost),
            &EventsLost {
                method: Some("turn/completed".to_owned()),
                thread_id: Some("A".to_owned()),
                len: 1024 + 71,
                limit: 256,
            }
        );
        assert_eq!(delta_text(&a.next().await.unwrap()), "a1");
        // B carries on untouched.
        assert_eq!(delta_text(&b.next().await.unwrap()), "b1");
    }

    /// An unreadable notification whose thread is past its head: every live
    /// subscription is told, and an unclaimed buffer counts a lost frame.
    #[tokio::test]
    async fn an_unattributable_oversized_notification_tells_every_subscription() {
        let (transport, mut server) = FakeServer::pair(small_lines());
        let mut a = transport.claim_thread("A").expect("claim A");
        let mut b = transport.claim_thread("B").expect("claim B");
        let mut process = transport.subscribe_process();
        server.send(delta("C", "c1")).await;
        // `item` first and longer than the kept 4 KiB: no thread in sight.
        let huge = format!(
            r#"{{"method":"item/completed","params":{{"item":{{"aggregatedOutput":"{}"}},"threadId":"A"}}}}"#,
            "x".repeat(8 * 1024)
        );
        server.send_raw(huge).await;
        for subscription in [&mut a, &mut b] {
            let event = subscription.next().await.expect("event");
            let lost = events_lost(&event);
            assert_eq!(lost.thread_id, None);
            assert_eq!(lost.method.as_deref(), Some("item/completed"));
        }
        let event = process.recv().await.expect("process event");
        assert_eq!(events_lost(&event).thread_id, None);
        let c = transport.claim_thread("C").expect("claim C");
        assert_eq!(c.lost_events(), 1);
    }

    #[test]
    fn the_head_of_a_long_line_names_its_id_and_kind() {
        let head = |text: &str| scan_frame_head(text);
        assert_eq!(head(r#"{"id":12,"result":{"data":[{"id":99"#).id, Some(12));
        assert_eq!(
            head(r#" { "error" : {"message":"a \"quoted\" }"}, "id" : -3 , "x"#).id,
            Some(-3)
        );
        assert_eq!(
            head(r#"{"id":7,"method":"item/tool/call","params":{"threadId":"t9","x":"#),
            FrameHead {
                id: Some(7),
                method: true,
                method_name: Some("item/tool/call".to_owned()),
                thread_id: Some("t9".to_owned()),
            }
        );
        // `threadId` counts only directly under `params`.
        let nested = head(r#"{"method":"item/completed","params":{"item":{"threadId":"x"}"#);
        assert_eq!(nested.thread_id, None);
        assert!(nested.method);
        let after = head(r#"{"method":"m","params":{"item":{"a":[1,{"b":2}]},"threadId":"t1""#);
        assert_eq!(after.thread_id.as_deref(), Some("t1"));
        // A cut-off thread id or method name isn't taken.
        let cut = head(r#"{"method":"item/compl"#);
        assert!(cut.method);
        assert_eq!(cut.method_name, None);
        assert_eq!(head(r#"{"method":"m","params":{"threadId":"t"#).thread_id, None);
        // `threadId` elsewhere at the top level doesn't count either.
        assert_eq!(head(r#"{"threadId":"t","method":"m""#).thread_id, None);
        // Nested ids don't count; a cut-off id doesn't either.
        assert_eq!(head(r#"{"result":{"id":5,"x":"#), FrameHead::default());
        assert_eq!(head(r#"{"id":12"#), FrameHead::default());
        assert_eq!(head(r#"[1,2"#), FrameHead::default());
        assert!(head(r#"{"method":"#).method);
    }

    #[tokio::test]
    async fn answers_to_server_requests_are_written_back_by_id() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        transport
            .respond(&RequestId::Integer(0), &json!({"decision": "accept"}))
            .expect("respond");
        transport
            .respond_error(
                &RequestId::Integer(1),
                &RpcError::new(RpcError::INVALID_REQUEST, "no"),
            )
            .expect("refuse");
        assert_eq!(
            server.recv().await,
            json!({"id": 0, "result": {"decision": "accept"}})
        );
        assert_eq!(
            server.recv().await,
            json!({"id": 1, "error": {"code": -32600, "message": "no"}})
        );
    }

    #[tokio::test]
    async fn close_reads_as_shutdown() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        transport.close();
        // The client's end closes; the peer then exits.
        assert!(server.recv_eof().await.is_none());
        server.hang_up().await;
        assert_eq!(transport.closed().await.cause, CloseCause::Shutdown);
    }

    /// `transport`'s watch, while the server owes the answer to a request.
    async fn watched(transport: &CodexTransport, server: &mut FakeServer) -> JoinHandle<bool> {
        let hangs = tokio::spawn(transport.hangs());
        let asking = transport.clone();
        tokio::spawn(async move { asking.request("thread/start", json!({})).await.is_ok() });
        assert_eq!(server.recv().await["method"], "thread/start");
        hangs
    }

    /// Says nothing from `since` on: it hangs `after` that.
    async fn hung(hangs: JoinHandle<bool>, since: Instant, after: Duration) {
        assert!(hangs.await.expect("watched"));
        let took = since.elapsed();
        assert!(took >= after, "{took:?}");
        assert!(took < after + Duration::from_secs(1), "{took:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn an_error_reply_counts_as_alive() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let hangs = watched(&transport, &mut server).await;
        for _ in 0..4 {
            let probe = server.recv().await;
            assert_eq!(probe["method"], "account/read");
            assert_eq!(probe["params"], json!({"refreshToken": false}));
            server
                .send(json!({"id": probe["id"], "error": {"code": -32600, "message": "no"}}))
                .await;
        }
        assert!(!hangs.is_finished());
        hung(hangs, Instant::now(), SILENCE + PROBE_WAIT * 2).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_has_a_silent_server_probed_at_once() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let hangs = watched(&transport, &mut server).await;
        transport.urge();
        hung(hangs, Instant::now(), URGED_PROBE_WAIT * 2).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_owes_nothing_is_not_probed() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let hangs = watched(&transport, &mut server).await;
        server.send(json!({"id": 1, "result": {}})).await;
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert!(!hangs.is_finished());
        transport.close();
        assert_eq!(server.recv_eof().await, None);
        server.hang_up().await;
        assert!(!hangs.await.expect("watched"), "it ended, it didn't hang");
    }

    /// A missed probe has no others sent once everything else is answered.
    #[tokio::test(start_paused = true)]
    async fn a_missed_probe_is_owed_no_answer() {
        let (transport, mut server) = FakeServer::pair(TransportConfig::default());
        let hangs = watched(&transport, &mut server).await;
        assert_eq!(server.recv().await["method"], "account/read");
        let second = server.recv().await;
        server.send(json!({"id": second["id"], "result": {}})).await;
        server.send(json!({"id": 1, "result": {}})).await;
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert!(!hangs.is_finished());
        transport.close();
        assert_eq!(server.recv_eof().await, None);
    }

    /// Closing a session waits two seconds for Codex: that it is frozen shows
    /// all the same, before the next session gets it.
    #[tokio::test(start_paused = true)]
    async fn a_request_given_up_on_still_shows_a_hang() {
        let (transport, _server) = FakeServer::pair(TransportConfig::default());
        let hangs = tokio::spawn(transport.hangs());
        let asked = Instant::now();
        let asking = transport.request("thread/unsubscribe", json!({}));
        let answer = tokio::time::timeout(Duration::from_secs(2), asking).await;
        assert!(answer.is_err());
        hung(hangs, asked, SILENCE + PROBE_WAIT * 2).await;
    }

    #[test]
    fn the_exit_report_names_a_refused_config_key() {
        let closed = TransportClosed::new(
            CloseCause::Eof,
            None,
            Some(
                "Error: unknown configuration field `model_providers.*.codeg_unknown` for \
                 -c/--config. Use a dedicated flag or set the key in config.toml.\n",
            ),
        );
        assert_eq!(
            closed.unknown_config_field(),
            Some("model_providers.*.codeg_unknown")
        );
        assert!(closed.to_string().contains("unknown configuration field"));
        let quiet = TransportClosed::new(CloseCause::Shutdown, None, None);
        assert_eq!(quiet.unknown_config_field(), None);
        assert_eq!(quiet.to_string(), "codex app-server was shut down");
    }

    /// Credential-shaped stderr is masked before it is kept; local paths
    /// stay; `Debug` prints no capture.
    #[test]
    fn stderr_is_sanitized_and_kept_out_of_debug() {
        let closed = TransportClosed::new(
            CloseCause::Eof,
            None,
            Some(
                "loading /Users/someone/.codex/config.toml\n\
                 request failed: Authorization: Bearer sk-abcdefghijklmnopqrstuvwxyz\n\
                 Error: api_key=sk-zyxwvutsrqponmlkjihgfedcba rejected\n",
            ),
        );
        let stderr = closed.stderr().expect("kept");
        assert!(stderr.contains("/Users/someone/.codex/config.toml"), "{stderr}");
        assert!(!stderr.contains("abcdefghijklmnop"), "{stderr}");
        assert!(!stderr.contains("zyxwvutsrqpon"), "{stderr}");
        let shown = format!("{closed} {closed:?}");
        assert!(!shown.contains("zyxwvutsrqpon"), "{shown}");
        assert!(!shown.contains("loading /Users"), "Debug prints no capture: {shown}");
    }

    /// It answers nothing and doesn't exit.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_hung_servers_error_output_can_be_read() {
        let spec = LaunchSpec {
            args: vec![
                "-c".to_owned(),
                "echo 'stuck on api_key=hunter2' >&2; cat > /dev/null".to_owned(),
            ],
            ..LaunchSpec::new("/bin/sh")
        };
        let transport = CodexTransport::spawn(&spec, TransportConfig::default()).expect("a shell");
        let lines = || transport.stderr().tail_since(0, 20, 1024).lines;
        for _ in 0..1000 {
            if !lines().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(lines(), ["stuck on api_key=***"]);
        assert!(!transport.is_closed(), "it runs on");
    }
}
