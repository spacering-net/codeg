//! One `pi --mode rpc` process and its JSONL wire (DESIGN §3.2, §16.4).
//!
//! - **One process per session**, started through `driver::process` from
//!   the session's [`LaunchSpec`] ([`Transport::spawn`]); tests run the same
//!   machinery over in-memory pipes ([`Transport::over`]).
//! - **Framing**: strict JSONL, LF only (`driver::framing`): Pi's own docs warn
//!   that U+2028 / U+2029 may appear raw inside a JSON string.
//! - **Commands** carry an `id` (`codeg-<n>`); the response with that id
//!   resolves the command, so commands run concurrently ([`Transport::send`]).
//!   Everything else Pi writes is an event and reaches the session, in order,
//!   as [`Inbound::Event`]; so does the response of a command sent with
//!   `echo` ([`Transport::send_as`]: `prompt`, `clear_queue`), in its place
//!   among the events.
//! - **stderr**: a `Warning:` / `Error:` line, with the indented, blank,
//!   `File:` and `Hint:` lines that continue it, becomes one
//!   [`Inbound::Notice`]; every other line only goes to the log. The warning
//!   every new `--session-id` prints ("No project session found with id …;
//!   creating a new session with that id.") is expected and dropped.
//! - **Shutdown** ([`Transport::shutdown`]) closes stdin and nothing else,
//!   waits up to 12 s, then kills the process group: a second trigger can
//!   cost Pi a rotated OAuth token (§16.4), so there is never a `SIGTERM`.
//! - When stdout ends, [`Inbound::Exited`] comes last, after every notice,
//!   with the exit status and the stderr Pi left.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use codeg_protocol::agent::NoticeSeverity;
use futures::future::Shared;
use futures::FutureExt;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::acp::stderr_tail::{sanitize_diagnostic, StderrTail};
use crate::driver::framing::{JsonlReader, JsonlWriter};
use crate::driver::process::{self, ChildProcess, LaunchSpec, LineHook, ShutdownPolicy};

/// The longest line that is read. A message is on one with all its pictures,
/// each up to some 5 MB, and the answer to `get_entries` has several messages.
const MAX_LINE: usize = 64 * 1024 * 1024;

/// How long Pi gets to exit once its stdin is closed (§16.4: 10–15 s).
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(12);

/// Close stdin, wait [`SHUTDOWN_GRACE`], kill the group. Nothing else.
pub const SHUTDOWN_POLICY: ShutdownPolicy = ShutdownPolicy::close_stdin_then_kill(SHUTDOWN_GRACE);

/// How long a stderr group waits for a continuation line before it is
/// reported.
const NOTICE_IDLE: Duration = Duration::from_millis(200);

/// How long the end of stdout waits for the stderr notices and the exit
/// status before reporting the exit without them.
const EXIT_REPORT_WAIT: Duration = Duration::from_secs(2);

/// How long closing stdin waits for a write in progress.
const WRITER_STOP_WAIT: Duration = Duration::from_secs(2);

/// The benign warning a new `--session-id` prints (`notes/live/pi.md`).
const NEW_SESSION_WARNING: &str = "Warning: No project session found with id";

/// A command's response.
#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    pub command: String,
    pub success: bool,
    /// `data`, `null` when absent.
    pub data: Value,
    /// Pi's `error` text when `success` is false.
    pub error: Option<String>,
}

impl Response {
    fn from_frame(frame: &Value) -> Self {
        Self {
            command: frame
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            success: frame.get("success").and_then(Value::as_bool) == Some(true),
            data: frame.get("data").cloned().unwrap_or(Value::Null),
            error: frame
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_owned),
        }
    }

    /// Pi's error text, or a placeholder naming the command.
    pub fn error_text(&self) -> String {
        self.error
            .clone()
            .unwrap_or_else(|| format!("pi refused `{}`", self.command))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    /// The process is gone, or stdin was closed; nothing was written.
    #[error("the pi process is not running")]
    Closed,
    /// Writing the command failed; it may be torn on the wire.
    #[error("could not write to pi: {0}")]
    Write(String),
    /// No response within the deadline; the command was written.
    #[error("pi did not answer `{0}` in time")]
    Timeout(String),
}

/// A notice from stderr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StderrNotice {
    pub severity: NoticeSeverity,
    /// The `Warning:` / `Error:` line.
    pub text: String,
    /// The lines that continue it, when there are any.
    pub detail: Option<String>,
}

/// How the process ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitReport {
    /// `None` when there is no process to observe (in-memory pipes) or the
    /// exit could not be observed.
    pub status: Option<ExitStatus>,
    /// The stderr Pi left (its last MiB), redacted.
    pub stderr: String,
}

impl ExitReport {
    /// One line for a failure message: the status and the stderr's last line.
    pub fn describe(&self) -> String {
        let status = match self.status {
            Some(status) => format!("pi exited ({status})"),
            None => "pi exited".to_owned(),
        };
        match self.stderr.lines().rev().find(|line| !line.trim().is_empty()) {
            Some(last) => format!("{status}: {}", last.trim()),
            None => status,
        }
    }
}

/// What the process sent, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Inbound {
    /// A frame that isn't a response.
    Event(Value),
    Notice(StderrNotice),
    /// stdout ended; always the last message.
    Exited(ExitReport),
}

/// A written command waiting for its response.
#[derive(Debug)]
pub struct PendingResponse {
    pub id: String,
    command: String,
    rx: oneshot::Receiver<Response>,
}

impl PendingResponse {
    /// The response; [`TransportError::Closed`] when stdout ended first.
    pub async fn response(self) -> Result<Response, TransportError> {
        self.rx.await.map_err(|_| TransportError::Closed)
    }

    /// The response within `deadline`.
    pub async fn response_within(self, deadline: Duration) -> Result<Response, TransportError> {
        let command = self.command.clone();
        match tokio::time::timeout(deadline, self.response()).await {
            Ok(result) => result,
            Err(_) => Err(TransportError::Timeout(command)),
        }
    }
}

/// A command serialized with its id, ready to queue
/// ([`Transport::enqueue`]).
#[derive(Debug)]
pub struct Frame {
    id: String,
    command: String,
    line: String,
    echo: bool,
}

/// A frame in the writer's queue, behind every frame queued before it.
pub struct Queued {
    pending: PendingResponse,
    written: oneshot::Receiver<Result<(), String>>,
    waiters: Pending,
}

impl Queued {
    /// Once the writer wrote it: the handle its response comes through.
    pub async fn written(self) -> Result<PendingResponse, TransportError> {
        let failed = match self.written.await {
            Ok(Ok(())) => return Ok(self.pending),
            Ok(Err(error)) => TransportError::Write(error),
            Err(_) => TransportError::Closed,
        };
        forget(&self.waiters, &self.pending.id);
        Err(failed)
    }
}

/// A command waiting for its response; `echo`: the response also reaches
/// the session as an event, in order with the frames before it.
struct Waiter {
    tx: oneshot::Sender<Response>,
    echo: bool,
}

/// The commands waiting for their responses, by id; `None` once stdout has
/// ended and nothing can answer any more.
type Pending = Arc<Mutex<Option<HashMap<String, Waiter>>>>;
type ExitFuture = Pin<Box<dyn Future<Output = Option<ExitStatus>> + Send>>;

/// One line to write, and where to say whether it was.
struct Outgoing {
    line: String,
    written: oneshot::Sender<Result<(), String>>,
}

/// The wire to one Pi process.
pub struct Transport {
    writer: Mutex<Option<mpsc::UnboundedSender<Outgoing>>>,
    writer_task: Mutex<Option<JoinHandle<()>>>,
    pending: Pending,
    next_id: AtomicU64,
    child: Mutex<Option<ChildProcess>>,
    /// The process's end, for whoever waits for it.
    ended: Option<Shared<ExitFuture>>,
    pid: Option<u32>,
    /// The last lines of its stderr, redacted.
    stderr: Arc<StderrTail>,
}

impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transport")
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

impl Transport {
    /// Start `spec` (a `pi --mode rpc …` launch) and wire it up.
    ///
    /// Must be called inside a Tokio runtime.
    pub fn spawn(spec: &LaunchSpec) -> std::io::Result<(Self, mpsc::UnboundedReceiver<Inbound>)> {
        let mut child = process::spawn(spec, SHUTDOWN_POLICY)?;
        let missing = |stream: &str| {
            std::io::Error::other(format!("{}: no {stream} pipe", spec.program.display()))
        };
        let stdin = child.stdin.take().ok_or_else(|| missing("stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| missing("stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| missing("stderr"))?;
        let (line_tx, line_rx) = mpsc::unbounded_channel::<String>();
        let hook: LineHook = Arc::new(move |line: &str| {
            let _ = line_tx.send(line.to_owned());
        });
        let tail = process::pump_stderr(stderr, Some(hook));
        let exit: ExitFuture = Box::pin(child.exit_status());
        let pid = child.id();
        Ok(Self::assemble(
            stdout,
            stdin,
            line_rx,
            tail,
            Some(exit),
            Some(child),
            pid,
        ))
    }

    /// The same wiring over any pipes: a test's in-memory Pi.
    pub fn over<R, W, E>(stdout: R, stdin: W, stderr: E) -> (Self, mpsc::UnboundedReceiver<Inbound>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
        E: AsyncRead + Unpin + Send + 'static,
    {
        let (line_tx, line_rx) = mpsc::unbounded_channel::<String>();
        let (tail_tx, tail_rx) = oneshot::channel::<String>();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            let mut kept = String::new();
            while let Ok(Some(line)) = lines.next_line().await {
                if !kept.is_empty() {
                    kept.push('\n');
                }
                kept.push_str(&line);
                let _ = line_tx.send(line);
            }
            let _ = tail_tx.send(kept);
        });
        Self::assemble(stdout, stdin, line_rx, tail_rx, None, None, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn assemble<R, W>(
        stdout: R,
        stdin: W,
        stderr_lines: mpsc::UnboundedReceiver<String>,
        stderr_tail: oneshot::Receiver<String>,
        exit: Option<ExitFuture>,
        child: Option<ChildProcess>,
        pid: Option<u32>,
    ) -> (Self, mpsc::UnboundedReceiver<Inbound>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (inbound_tx, inbound_rx) = mpsc::unbounded_channel();
        let pending: Pending = Arc::new(Mutex::new(Some(HashMap::new())));
        let (out_tx, out_rx) = mpsc::unbounded_channel::<Outgoing>();
        let writer_task = tokio::spawn(write_loop(JsonlWriter::new(stdin), out_rx));
        let stderr = Arc::new(StderrTail::new());
        let notices = tokio::spawn(group_stderr(
            stderr_lines,
            inbound_tx.clone(),
            Arc::clone(&stderr),
        ));
        tokio::spawn(read_loop(
            JsonlReader::with_max_line(stdout, MAX_LINE),
            pending.clone(),
            inbound_tx,
            notices,
            stderr_tail,
            exit,
        ));
        let ended = child.as_ref().map(|child| child.exit_status().boxed().shared());
        let transport = Self {
            writer: Mutex::new(Some(out_tx)),
            writer_task: Mutex::new(Some(writer_task)),
            pending,
            next_id: AtomicU64::new(0),
            child: Mutex::new(child),
            ended,
            pid,
            stderr,
        };
        (transport, inbound_rx)
    }

    /// The process id, when there is a process.
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// The last lines of the process's stderr, redacted.
    pub fn stderr(&self) -> &Arc<StderrTail> {
        &self.stderr
    }

    /// A fresh command id (`codeg-<n>`), for a caller that must know it
    /// before the command is written ([`Self::send_as`]).
    pub fn reserve_id(&self) -> String {
        format!("codeg-{}", self.next_id.fetch_add(1, Ordering::Relaxed) + 1)
    }

    /// Write `command` (a JSON object; its `id` is set here) and return once
    /// it is on the wire. The response comes through the returned handle.
    pub async fn send(&self, command: Value) -> Result<PendingResponse, TransportError> {
        let id = self.reserve_id();
        self.send_as(id, command, false).await
    }

    /// [`Self::send`] with the id `id`. `echo`: the response also arrives as
    /// an [`Inbound::Event`], after the events Pi wrote before it, even when
    /// nobody waits on the returned handle any more.
    pub async fn send_as(
        &self,
        id: String,
        command: Value,
        echo: bool,
    ) -> Result<PendingResponse, TransportError> {
        let frame = self.frame(id, command, echo)?;
        self.enqueue(frame)?.written().await
    }

    /// `command` (a JSON object) serialized with the id `id`; `echo` as for
    /// [`Self::send_as`].
    pub fn frame(
        &self,
        id: String,
        mut command: Value,
        echo: bool,
    ) -> Result<Frame, TransportError> {
        let Some(object) = command.as_object_mut() else {
            return Err(TransportError::Write("a command must be a JSON object".into()));
        };
        let name = object
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        object.insert("id".to_owned(), Value::String(id.clone()));
        let line = serde_json::to_string(&command)
            .map_err(|error| TransportError::Write(error.to_string()))?;
        Ok(Frame {
            id,
            command: name,
            line,
            echo,
        })
    }

    /// Queue `frame` for the writer without waiting (a channel send, so a
    /// caller can do it under its own lock, together with what it records
    /// about the write); [`Queued::written`] then waits for the write.
    /// [`TransportError::Closed`]: stdin is closed or stdout has ended, and
    /// nothing was queued.
    pub fn enqueue(&self, frame: Frame) -> Result<Queued, TransportError> {
        let sender = lock(&self.writer).clone().ok_or(TransportError::Closed)?;
        let (tx, rx) = oneshot::channel();
        let waiter = Waiter {
            tx,
            echo: frame.echo,
        };
        // Under the lock the reader ends the waiting with: a command queued
        // after stdout ended would wait for an answer that can't come.
        lock(&self.pending)
            .as_mut()
            .ok_or(TransportError::Closed)?
            .insert(frame.id.clone(), waiter);
        let (written_tx, written_rx) = oneshot::channel();
        let outgoing = Outgoing {
            line: frame.line,
            written: written_tx,
        };
        if sender.send(outgoing).is_err() {
            forget(&self.pending, &frame.id);
            return Err(TransportError::Closed);
        }
        Ok(Queued {
            pending: PendingResponse {
                id: frame.id,
                command: frame.command,
                rx,
            },
            written: written_rx,
            waiters: self.pending.clone(),
        })
    }

    /// Write `frame` as is, expecting no response (`extension_ui_response`).
    pub async fn write(&self, frame: &Value) -> Result<(), TransportError> {
        let line =
            serde_json::to_string(frame).map_err(|error| TransportError::Write(error.to_string()))?;
        self.write_line(line).await
    }

    async fn write_line(&self, line: String) -> Result<(), TransportError> {
        let sender = lock(&self.writer).clone();
        let Some(sender) = sender else {
            return Err(TransportError::Closed);
        };
        let (written_tx, written_rx) = oneshot::channel();
        let outgoing = Outgoing {
            line,
            written: written_tx,
        };
        if sender.send(outgoing).is_err() {
            return Err(TransportError::Closed);
        }
        match written_rx.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(TransportError::Write(error)),
            Err(_) => Err(TransportError::Closed),
        }
    }

    /// [`Self::send`], then the response.
    pub async fn request(&self, command: Value) -> Result<Response, TransportError> {
        self.send(command).await?.response().await
    }

    /// [`Self::send`], then the response within `deadline`.
    pub async fn request_within(
        &self,
        command: Value,
        deadline: Duration,
    ) -> Result<Response, TransportError> {
        self.send(command).await?.response_within(deadline).await
    }

    /// Whether Pi still takes commands and answers them: stdin is open and
    /// stdout hasn't ended.
    pub fn is_open(&self) -> bool {
        lock(&self.writer).is_some() && lock(&self.pending).is_some()
    }

    /// Close stdin (the one shutdown trigger) once the write in progress, if
    /// any, is done. Idempotent.
    pub async fn close_stdin(&self) {
        drop(lock(&self.writer).take());
        let task = lock(&self.writer_task).take();
        if let Some(mut task) = task {
            if tokio::time::timeout(WRITER_STOP_WAIT, &mut task)
                .await
                .is_err()
            {
                // A write stuck on a full pipe: drop it, and stdin with it.
                task.abort();
            }
        }
    }

    /// End the process: close stdin, give it [`SHUTDOWN_GRACE`], then kill
    /// the group. Returns once it has been reaped (at once without a
    /// process), also when a call before this one is ending it, or was dropped
    /// while it did. Idempotent; stdout's end still arrives as
    /// [`Inbound::Exited`].
    pub async fn shutdown(&self) {
        self.close_stdin().await;
        let child = lock(&self.child).take();
        if let Some(child) = child {
            let status = child.shutdown().await;
            tracing::debug!(
                target: "codeg_lib::drivers::pi::transport",
                pid = ?self.pid,
                ?status,
                "pi process ended"
            );
        } else if let Some(ended) = self.ended.clone() {
            ended.await;
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Stop waiting for the response to the command `id`.
fn forget(pending: &Pending, id: &str) -> Option<Waiter> {
    lock(pending).as_mut()?.remove(id)
}

/// Writes queued lines one at a time; stdin closes when the queue does.
async fn write_loop<W: AsyncWrite + Unpin>(
    mut writer: JsonlWriter<W>,
    mut queue: mpsc::UnboundedReceiver<Outgoing>,
) {
    while let Some(outgoing) = queue.recv().await {
        let result = writer
            .send_line(outgoing.line)
            .await
            .map_err(|error| error.to_string());
        let failed = result.is_err();
        let _ = outgoing.written.send(result);
        if failed {
            break;
        }
    }
}

/// Reads stdout to its end: responses to their commands, the rest to the
/// session. Then the exit report.
async fn read_loop<R: AsyncRead + Unpin>(
    mut reader: JsonlReader<R>,
    pending: Pending,
    inbound: mpsc::UnboundedSender<Inbound>,
    notices: JoinHandle<()>,
    stderr_tail: oneshot::Receiver<String>,
    exit: Option<ExitFuture>,
) {
    while let Some(frame) = reader.next::<Value>().await {
        let frame = match frame {
            Ok(frame) => frame,
            Err(error) if error.is_recoverable() => {
                tracing::warn!(
                    target: "codeg_lib::drivers::pi::transport",
                    error = %crate::acp::stderr_tail::summarize_parser_error(&error.to_string()),
                    "pi wrote a line that is not a frame"
                );
                continue;
            }
            Err(error) => {
                tracing::warn!(
                    target: "codeg_lib::drivers::pi::transport",
                    %error,
                    "pi stdout failed"
                );
                break;
            }
        };
        if frame.get("type").and_then(Value::as_str) == Some("response") {
            let id = frame.get("id").and_then(Value::as_str);
            let waiting = id.and_then(|id| forget(&pending, id));
            match waiting {
                Some(waiting) => {
                    let response = Response::from_frame(&frame);
                    if waiting.echo {
                        let _ = inbound.send(Inbound::Event(frame));
                    }
                    let _ = waiting.tx.send(response);
                }
                None => {
                    let error = frame
                        .get("error")
                        .and_then(Value::as_str)
                        .map(sanitize_diagnostic)
                        .unwrap_or_default();
                    tracing::debug!(
                        target: "codeg_lib::drivers::pi::transport",
                        id = %id.map(sanitize_diagnostic).unwrap_or_default(),
                        error = %error,
                        "pi answered a command nobody waits for"
                    );
                }
            }
            continue;
        }
        let _ = inbound.send(Inbound::Event(frame));
    }
    // Every command still waiting gets `Closed`, and so does every later one.
    drop(lock(&pending).take());
    let _ = tokio::time::timeout(EXIT_REPORT_WAIT, notices).await;
    let stderr = tokio::time::timeout(EXIT_REPORT_WAIT, stderr_tail)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    let status = match exit {
        Some(exit) => tokio::time::timeout(SHUTDOWN_GRACE + EXIT_REPORT_WAIT, exit)
            .await
            .ok()
            .flatten(),
        None => None,
    };
    let _ = inbound.send(Inbound::Exited(ExitReport {
        status,
        stderr: sanitize_diagnostic(&stderr),
    }));
}

/// A `Warning:` / `Error:` line and the lines that continue it.
struct Group {
    severity: NoticeSeverity,
    text: String,
    detail: Vec<String>,
}

/// Groups stderr lines into notices (module docs), and keeps the last ones in
/// `tail`.
async fn group_stderr(
    mut lines: mpsc::UnboundedReceiver<String>,
    inbound: mpsc::UnboundedSender<Inbound>,
    tail: Arc<StderrTail>,
) {
    let mut group: Option<Group> = None;
    loop {
        let line = if group.is_some() {
            match tokio::time::timeout(NOTICE_IDLE, lines.recv()).await {
                Ok(line) => line,
                Err(_) => {
                    flush(&mut group, &inbound);
                    continue;
                }
            }
        } else {
            lines.recv().await
        };
        let Some(line) = line else {
            break;
        };
        tail.push(&line);
        let line = sanitize_diagnostic(&line);
        tracing::debug!(
            target: "codeg_lib::drivers::pi::transport",
            line = %line,
            "pi stderr"
        );
        if let Some(severity) = severity_of(&line) {
            flush(&mut group, &inbound);
            group = Some(Group {
                severity,
                text: line.trim_end().to_owned(),
                detail: Vec::new(),
            });
        } else if let Some(open) = group.as_mut().filter(|_| continues(&line)) {
            open.detail.push(line.trim_end().to_owned());
        } else {
            flush(&mut group, &inbound);
        }
    }
    flush(&mut group, &inbound);
}

fn flush(group: &mut Option<Group>, inbound: &mpsc::UnboundedSender<Inbound>) {
    let Some(mut done) = group.take() else {
        return;
    };
    if is_benign(&done.text) {
        return;
    }
    while done.detail.last().is_some_and(|line| line.trim().is_empty()) {
        done.detail.pop();
    }
    let detail = (!done.detail.is_empty()).then(|| done.detail.join("\n"));
    let _ = inbound.send(Inbound::Notice(StderrNotice {
        severity: done.severity,
        text: done.text,
        detail,
    }));
}

fn severity_of(line: &str) -> Option<NoticeSeverity> {
    if line.starts_with("Warning:") {
        Some(NoticeSeverity::Warning)
    } else if line.starts_with("Error:") {
        Some(NoticeSeverity::Error)
    } else {
        None
    }
}

/// Whether `line` continues the notice before it.
fn continues(line: &str) -> bool {
    line.trim().is_empty()
        || line.starts_with(' ')
        || line.starts_with('\t')
        || line.starts_with("File:")
        || line.starts_with("Hint:")
}

/// The new-session warning, which every `--session-id` launch prints.
fn is_benign(text: &str) -> bool {
    text.starts_with(NEW_SESSION_WARNING) && text.contains("creating a new session with that id")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncWriteExt, DuplexStream};

    /// An open that is dropped while it ends its process leaves the wait for
    /// that to the driver's close.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_shutdown_after_a_dropped_one_waits_for_the_process() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let gone = dir.path().join("gone");
        let (transport, _inbound) = Transport::spawn(&LaunchSpec {
            args: vec![
                "-c".to_owned(),
                "cat > /dev/null; sleep 0.5; : > \"$0\"".to_owned(),
                gone.to_string_lossy().into_owned(),
            ],
            ..LaunchSpec::new("/bin/sh")
        })
        .expect("a shell");
        let dropped = tokio::time::timeout(Duration::from_millis(100), transport.shutdown());
        assert!(dropped.await.is_err(), "it takes its time");
        transport.shutdown().await;
        assert!(gone.exists(), "its process has gone");
    }

    struct Wire {
        transport: Transport,
        inbound: mpsc::UnboundedReceiver<Inbound>,
        /// Pi's side of stdout.
        stdout: DuplexStream,
        /// Pi's side of stdin.
        stdin: BufReader<DuplexStream>,
        stderr: DuplexStream,
    }

    fn wire() -> Wire {
        let (stdout_pi, stdout_codeg) = tokio::io::duplex(1 << 16);
        let (stdin_codeg, stdin_pi) = tokio::io::duplex(1 << 16);
        let (stderr_pi, stderr_codeg) = tokio::io::duplex(1 << 16);
        let (transport, inbound) = Transport::over(stdout_codeg, stdin_codeg, stderr_codeg);
        Wire {
            transport,
            inbound,
            stdout: stdout_pi,
            stdin: BufReader::new(stdin_pi),
            stderr: stderr_pi,
        }
    }

    async fn read_command(stdin: &mut BufReader<DuplexStream>) -> Value {
        let mut line = String::new();
        stdin.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn write(stream: &mut DuplexStream, text: &str) {
        stream.write_all(text.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
    }

    #[tokio::test]
    async fn responses_resolve_their_commands_in_any_order() {
        let mut wire = wire();
        let transport = Arc::new(wire.transport);
        let first = transport
            .send(json!({"type": "get_state"}))
            .await
            .unwrap();
        let second = transport
            .send(json!({"type": "get_commands"}))
            .await
            .unwrap();
        let sent_first = read_command(&mut wire.stdin).await;
        let sent_second = read_command(&mut wire.stdin).await;
        assert_eq!(sent_first["id"], "codeg-1");
        assert_eq!(sent_second["id"], "codeg-2");
        // Answered out of order, an event in between.
        write(
            &mut wire.stdout,
            "{\"id\":\"codeg-2\",\"type\":\"response\",\"command\":\"get_commands\",\"success\":true,\"data\":{\"commands\":[]}}\n\
             {\"type\":\"agent_start\"}\n\
             {\"id\":\"codeg-1\",\"type\":\"response\",\"command\":\"get_state\",\"success\":false,\"error\":\"nope\"}\n",
        )
        .await;
        let second = second.response().await.unwrap();
        assert!(second.success);
        assert_eq!(second.data, json!({"commands": []}));
        let first = first.response().await.unwrap();
        assert!(!first.success);
        assert_eq!(first.error.as_deref(), Some("nope"));
        assert_eq!(
            wire.inbound.recv().await,
            Some(Inbound::Event(json!({"type": "agent_start"})))
        );
    }

    #[tokio::test]
    async fn a_line_break_inside_a_string_is_not_a_frame_boundary() {
        let mut wire = wire();
        // U+2028 raw inside the JSON string: one frame.
        write(
            &mut wire.stdout,
            "{\"type\":\"message_update\",\"text\":\"a\u{2028}b\"}\r\n",
        )
        .await;
        let Some(Inbound::Event(frame)) = wire.inbound.recv().await else {
            panic!("expected an event");
        };
        assert_eq!(frame["text"], "a\u{2028}b");
    }

    #[tokio::test]
    async fn a_message_with_several_pictures_is_read() {
        let mut wire = wire();
        let picture = "A".repeat(5 << 20);
        let content = vec![json!({"type": "image", "data": picture}); 3];
        let frame = json!({"type": "message_start", "message": {"content": content}});
        write(&mut wire.stdout, &format!("{frame}\n")).await;
        assert!(wire.inbound.recv().await == Some(Inbound::Event(frame)));
    }

    #[tokio::test(start_paused = true)]
    async fn stderr_warnings_become_notices_and_the_new_session_warning_is_dropped() {
        let mut wire = wire();
        write(
            &mut wire.stderr,
            "Warning: No project session found with id 'e01c'; creating a new session with that id.\n\
             some log line\n\
             Warning: Could not restore model gs/gpt-5.6-sol. Using gs2/gpt-5.6-sol\n\
             Error: Failed to load extension \"/x/ext.ts\": not found\n\
             Hint: check the path\n\
             \n",
        )
        .await;
        drop(wire.stderr);
        drop(wire.stdout);
        let mut got = Vec::new();
        while let Some(message) = wire.inbound.recv().await {
            got.push(message);
        }
        assert_eq!(
            got[0],
            Inbound::Notice(StderrNotice {
                severity: NoticeSeverity::Warning,
                text: "Warning: Could not restore model gs/gpt-5.6-sol. Using gs2/gpt-5.6-sol"
                    .to_string(),
                detail: None,
            })
        );
        assert_eq!(
            got[1],
            Inbound::Notice(StderrNotice {
                severity: NoticeSeverity::Error,
                text: "Error: Failed to load extension \"/x/ext.ts\": not found".to_string(),
                detail: Some("Hint: check the path".to_string()),
            })
        );
        let Inbound::Exited(report) = &got[2] else {
            panic!("expected the exit last, got {:?}", got[2]);
        };
        assert!(report.stderr.contains("Failed to load extension"));
        assert_eq!(got.len(), 3);
    }

    #[tokio::test]
    async fn stdout_ending_fails_waiting_commands_and_reports_the_exit_last() {
        let mut wire = wire();
        let transport = Arc::new(wire.transport);
        let pending = transport
            .send(json!({"type": "prompt", "message": "hi"}))
            .await
            .unwrap();
        let _ = read_command(&mut wire.stdin).await;
        drop(wire.stdout);
        drop(wire.stderr);
        assert_eq!(pending.response().await, Err(TransportError::Closed));
        assert!(matches!(
            wire.inbound.recv().await,
            Some(Inbound::Exited(_))
        ));
    }

    /// Stdin can still take a command after stdout ended (the session works
    /// through the events Pi left, a child of Pi's holds the pipe): nobody
    /// would answer it.
    #[tokio::test]
    async fn a_command_after_stdout_ended_is_refused_not_left_waiting() {
        let mut wire = wire();
        let transport = wire.transport;
        drop(wire.stdout);
        drop(wire.stderr);
        assert!(matches!(
            wire.inbound.recv().await,
            Some(Inbound::Exited(_))
        ));
        assert!(!transport.is_open());
        assert_eq!(
            transport.send(json!({"type": "get_entries"})).await.err(),
            Some(TransportError::Closed)
        );
        // Nothing reached stdin, which only ends now.
        transport.shutdown().await;
        let mut line = String::new();
        assert_eq!(wire.stdin.read_line(&mut line).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn shutdown_closes_stdin_once_and_then_refuses_commands() {
        let mut wire = wire();
        let transport = Arc::new(wire.transport);
        transport.shutdown().await;
        // Pi sees its stdin end: the one trigger.
        let mut line = String::new();
        assert_eq!(wire.stdin.read_line(&mut line).await.unwrap(), 0);
        assert!(!transport.is_open());
        assert_eq!(
            transport.send(json!({"type": "get_state"})).await.err(),
            Some(TransportError::Closed)
        );
        // A second shutdown is a no-op.
        transport.shutdown().await;
    }

    #[test]
    fn the_shutdown_policy_never_sends_a_second_signal() {
        assert_eq!(SHUTDOWN_POLICY.terminate_grace, None);
        assert_eq!(SHUTDOWN_POLICY.stdin_grace, Duration::from_secs(12));
    }
}
