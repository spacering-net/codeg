//! Starting an agent CLI as a child process, watching it, and ending it
//! (task A1; DESIGN §2.1 "drivers own their transport", §3.1–§3.3, §16.4).
//!
//! Shared by the ACP transport (`acp::agent_process`) and the native drivers
//! (Codex app-server, Pi RPC, Claude stream-json), which all run a CLI and
//! talk to it over its stdio:
//!
//! * [`LaunchSpec`] and [`build_command`]: the command for a launch — codeg's
//!   "an empty value removes the variable" env convention, the AppImage
//!   environment restore, the cwd, no console window on Windows, and the
//!   `pushd` detour a UNC workspace behind a Windows batch launcher needs.
//! * [`pump_stderr`]: reads the child's stderr line by line into a hook — the
//!   place an `acp::stderr_tail::StderrTail` is fed from — and keeps the last
//!   1 MiB for the exit report.
//! * [`monitor_child`] and its `ChildGuard`: ACP's way of owning a child. The
//!   whole tree is told to stop on drop and killed when it doesn't, and the
//!   exit is reported only once the child is really reaped.
//! * [`spawn`] → [`ChildProcess`]: the native drivers' way. The child leads a
//!   process group of its own (a Job Object on Windows), a reaper task owns
//!   it, [`ChildProcess::exit_status`] is a future for its exit, and
//!   [`ChildProcess::shutdown`] (or a drop) ends it the way its
//!   [`ShutdownPolicy`] says: stdin closed first, the group killed only once
//!   the grace has run out.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::{oneshot, watch};

use crate::acp::ext_agent::ExtensionProcessHold;
use crate::process_tree::{OwnedGroup, SpawnOwnedError};

/// Called once a child has been reaped: its pid is free for the OS to reuse.
pub type ExitCallback = Arc<dyn Fn() + Send + Sync + 'static>;

/// Called with each line a child writes to stderr, without the line ending.
pub type LineHook = Arc<dyn Fn(&str) + Send + Sync + 'static>;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// How much of a child's stderr [`pump_stderr`] keeps for the exit report.
const MAX_STDERR_CAPTURE_BYTES: usize = 1024 * 1024;

/// How long an ACP agent that was told to stop has for it before it is killed,
/// and how often what it started is looked at meanwhile.
const STOP_WAIT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });
const STOP_LOOK: Duration = Duration::from_millis(500);

/// Windows' extended-length spelling of a UNC path, e.g. what
/// `fs::canonicalize` returns for `\\server\share`.
const VERBATIM_UNC_PREFIX: &str = r"\\?\UNC\";

// ── Launch ──────────────────────────────────────────────────────────────

/// What to run: the program, its arguments and environment, and where.
///
/// Plain data, so a driver can build one, test it, and only then start it
/// ([`spawn`], or [`build_command`] for a caller that spawns by itself).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchSpec {
    /// The program. A bare name is looked up on `PATH`.
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Applied in order over the environment codeg itself runs with. An
    /// EMPTY value means "ensure this variable is ABSENT from the child"
    /// rather than "set it empty": the child otherwise inherits codeg's
    /// environment, and this lets the launch layer strip an inherited value
    /// deterministically — e.g. Cursor's subscription mode removing a leaked
    /// `CURSOR_API_KEY` so the CLI uses its browser-login credential. No
    /// caller needs a variable that is set but empty.
    pub env: Vec<(String, String)>,
    /// The child's working directory; codeg's own when `None`. Some CLIs take
    /// their working directory from the process cwd rather than from the
    /// protocol (Hermes' local backend force-exports `TERMINAL_CWD`).
    pub current_dir: Option<PathBuf>,
}

impl LaunchSpec {
    /// A launch of `program` with no arguments, no environment changes and
    /// codeg's own cwd.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            ..Self::default()
        }
    }
}

/// The command for `spec`, its three standard streams piped.
///
/// `spec.env` goes over codeg's own environment, then
/// `appimage_env::restore_tokio`: the session's environment, not the one an
/// AppImage's launcher set up for codeg itself (and never codeg's own
/// settings). On Windows no console window is opened, and a UNC
/// `current_dir` behind a batch launcher goes through `pushd` (see
/// `windows_pushd_cwd`).
///
/// Fails only for that detour: an argument `cmd.exe` cannot be handed safely
/// (a line break or NUL), or a launcher path that is not Unicode.
pub fn build_command(spec: &LaunchSpec) -> std::io::Result<tokio::process::Command> {
    // cmd.exe cannot use a UNC path as its process cwd, and a batch launcher
    // always runs under cmd.exe (std spawns one for any `.cmd`/`.bat`
    // program). Left alone it drops the cwd for `C:\Windows`, so that one
    // combination is launched through a `pushd` detour instead, which maps
    // the share to a temporary drive first. `None` on every other host and
    // every other launch — and the single decision both branches below read.
    let pushd_cwd = if cfg!(windows) {
        windows_pushd_cwd(spec.current_dir.as_deref(), &spec.program)
    } else {
        None
    };
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;

        if let Some(dir) = pushd_cwd.as_deref() {
            let command_line = make_unc_batch_command_line(dir, &spec.program, &spec.args)?;
            let mut command = tokio::process::Command::new(system_cmd_exe());
            command.as_std_mut().raw_arg(command_line);
            command
        } else {
            let mut command = tokio::process::Command::new(&spec.program);
            command.args(&spec.args);
            command
        }
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut command = tokio::process::Command::new(&spec.program);
        command.args(&spec.args);
        command
    };
    for (name, value) in &spec.env {
        // codeg convention: an empty value removes the variable (see
        // `LaunchSpec::env`).
        if value.is_empty() {
            cmd.env_remove(name);
        } else {
            cmd.env(name, value);
        }
    }
    // The session's environment, not the one an AppImage's launcher set up
    // for codeg itself. After the launch env, whose PATH is built from
    // codeg's own.
    crate::appimage_env::restore_tokio(&mut cmd);
    if let Some(dir) = &spec.current_dir {
        // The `pushd` detour already owns the cwd for this launch, and
        // handing the same UNC path to `CreateProcess` is the very thing
        // cmd.exe would refuse.
        if pushd_cwd.is_none() {
            cmd.current_dir(dir);
        }
    }
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    Ok(cmd)
}

fn is_windows_unc_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.starts_with(r"\\?\unc\")
        || (path.starts_with(r"\\") && !path.starts_with(r"\\?\") && !path.starts_with(r"\\.\"))
}

fn is_windows_batch_file(command: &std::path::Path) -> bool {
    let lower = command.to_string_lossy().to_ascii_lowercase();
    lower.ends_with(".cmd") || lower.ends_with(".bat")
}

/// True for a path `cmd.exe` runs outright, without consulting a search order:
/// drive-absolute (`C:\…`, `C:/…`) or UNC (`\\…`).
///
/// `Path::is_absolute` cannot answer this — it follows the HOST's rules, and
/// this decision has to hold (and be testable) on the Linux CI that runs this
/// crate's tests. Drive-relative (`C:x`) and root-relative (`\x`) both resolve
/// against the *current* drive and directory, so neither counts.
///
/// A forward-slash UNC spelling (`//server/share/agent.cmd`) is deliberately
/// NOT recognised, and neither is one as the cwd. Win32 accepts it, but cmd
/// reads a leading `/` inconsistently, and nothing reaches this crate spelled
/// that way — `which`, `PathBuf::join` and the OS dialogs all hand back
/// backslashes. Such a launch keeps the direct spawn, which is to say the
/// behaviour it already had; widening a hand-built cmd command line to cover
/// a shape no caller produces would cost more than it buys.
fn is_absolute_windows_path(path: &std::path::Path) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    if text.starts_with(r"\\") {
        return true;
    }
    let bytes = text.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

/// The directory `pushd` has to map for this launch, or `None` when the plain
/// direct spawn is the right one.
///
/// This is the ONLY place that decides a launch takes the cmd detour: both the
/// command line and the `current_dir` call read it, so they cannot drift apart
/// and leave `cmd.exe` holding a UNC cwd it would silently trade for
/// `C:\Windows` — the very bug the detour exists to fix.
///
/// The launcher must already be an absolute path. Rust resolves a bare program
/// name against PATH and pointedly NOT against the child's cwd; cmd.exe's own
/// search order starts at the current directory, which `pushd` has just pointed
/// at the workspace. Taking the detour with a relative launcher would therefore
/// let an `agent.cmd` committed to the repo shadow the trusted one on PATH, so
/// that shape keeps the direct spawn instead — the cwd stays wrong there, which
/// is exactly what it already was.
///
/// The answer is the plain `\\server\share\…` spelling with any trailing
/// separator removed, because `pushd` is a cmd BUILT-IN rather than a batch
/// file, and cmd parses its own command line:
///
/// * it cannot resolve an extended-length `\\?\UNC\…` path at all (the shape
///   `fs::canonicalize` hands back on Windows), and
/// * it never undoes the `\` doubling `append_windows_batch_arg` applies to a
///   trailing backslash — right for an argument a batch file re-parses, wrong
///   here, where the doubled pair would reach `pushd` verbatim.
///
/// Either shape makes `pushd` fail, and `&&` then takes the whole agent launch
/// down with it. Every other path survives that quoting byte-for-byte, so the
/// two agree once these two shapes are ruled out.
fn windows_pushd_cwd(
    current_dir: Option<&std::path::Path>,
    command: &std::path::Path,
) -> Option<String> {
    if !is_windows_batch_file(command) || !is_absolute_windows_path(command) {
        return None;
    }
    let dir = current_dir?.to_str()?;
    if !is_windows_unc_path(dir) {
        return None;
    }
    // `\\?\UNC\server\share` → `\\server\share`; a plain UNC path keeps its
    // own leading pair. Casing is not ours to predict — Windows accepts
    // `\\?\unc\` as readily as `\\?\UNC\`.
    let rest = match dir.get(..VERBATIM_UNC_PREFIX.len()) {
        Some(head) if head.eq_ignore_ascii_case(VERBATIM_UNC_PREFIX) => {
            &dir[VERBATIM_UNC_PREFIX.len()..]
        }
        // `is_windows_unc_path` already proved the first two bytes are ASCII
        // backslashes, so this can neither split a character nor run past the
        // end.
        _ => &dir[2..],
    };
    Some(format!(r"\\{}", rest.trim_end_matches(['\\', '/'])))
}

#[cfg(windows)]
fn system_cmd_exe() -> PathBuf {
    // Avoid resolving cmd.exe from a potentially untrusted workspace. Agent
    // environment overrides are applied only after this path is selected.
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join("cmd.exe")
}

/// Append one argument using the same defensive quoting rules Rust's standard
/// library applies when it launches a Windows batch file. In particular, cmd
/// metacharacters stay quoted and percent signs cannot expand environment vars.
#[cfg(any(windows, test))]
fn append_windows_batch_arg(output: &mut String, arg: &str) -> std::io::Result<()> {
    if arg.contains(['\r', '\n', '\0']) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "batch file arguments may not contain line breaks or NUL bytes",
        ));
    }

    const UNQUOTED: &str = r"#$*+-./:?@\_";
    let quote = arg.is_empty()
        || arg.ends_with('\\')
        || arg.chars().any(|ch| {
            (ch.is_ascii() && !(ch.is_ascii_alphanumeric() || UNQUOTED.contains(ch)))
                || ch.is_control()
        });

    if quote {
        output.push('"');
    }
    let mut backslashes = 0;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
            continue;
        }
        if ch == '"' {
            output.extend(std::iter::repeat_n('\\', backslashes * 2));
            output.push_str("\"\"");
        } else {
            output.extend(std::iter::repeat_n('\\', backslashes));
            if ch == '%' || ch == '\r' {
                output.push_str("%%cd:~,");
            }
            output.push(ch);
        }
        backslashes = 0;
    }
    if quote {
        output.extend(std::iter::repeat_n('\\', backslashes * 2));
        output.push('"');
    } else {
        output.extend(std::iter::repeat_n('\\', backslashes));
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn make_unc_batch_command_line(
    cwd: &str,
    command: &std::path::Path,
    args: &[String],
) -> std::io::Result<String> {
    let mut line = String::from("/e:ON /v:OFF /d /s /c \"pushd ");
    append_windows_batch_arg(&mut line, cwd)?;
    // Do not use `call`: it reparses arguments and can expand metacharacters a
    // second time. The batch file may take over this short-lived cmd process.
    line.push_str(" && ");
    append_windows_batch_arg(
        &mut line,
        command.to_str().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "batch file path is not valid Unicode",
            )
        })?,
    )?;
    for arg in args {
        line.push(' ');
        append_windows_batch_arg(&mut line, arg)?;
    }
    line.push('"');
    Ok(line)
}

// ── stderr ──────────────────────────────────────────────────────────────

/// Reads `stderr` to its end on a task of its own, handing every line to
/// `on_line`, and sends what it kept — the last 1 MiB, marked when cut — once
/// the stream closes.
///
/// `on_line` is where a session's `acp::stderr_tail::StderrTail` is fed from
/// (it redacts on write), and where a driver picks out lines it surfaces
/// itself (Pi's `Warning:` / `Error:` notices, §16.4). The kept text is for
/// the exit report ([`ChildExitError::Exited`]); it is not redacted.
///
/// A line that is not valid UTF-8 is skipped.
pub fn pump_stderr(stderr: ChildStderr, on_line: Option<LineHook>) -> oneshot::Receiver<String> {
    use futures::io::BufReader;
    use futures::AsyncBufReadExt;
    use futures::StreamExt;
    use tokio_util::compat::TokioAsyncReadCompatExt;

    let (stderr_tx, stderr_rx) = oneshot::channel::<String>();
    tokio::spawn(async move {
        let stderr_reader = BufReader::new(stderr.compat());
        let mut stderr_lines = stderr_reader.lines();
        let mut collected = String::new();
        let mut truncated = false;
        while let Some(line_result) = stderr_lines.next().await {
            if let Ok(line) = line_result {
                if let Some(ref on_line) = on_line {
                    on_line(&line);
                }
                // Always collect for error reporting
                if !collected.is_empty() {
                    truncated |=
                        append_limited_utf8(&mut collected, "\n", MAX_STDERR_CAPTURE_BYTES);
                }
                truncated |= append_limited_utf8(&mut collected, &line, MAX_STDERR_CAPTURE_BYTES);
            }
        }
        if truncated {
            let prefix = "[stderr truncated to last 1 MiB]\n";
            let mut marked = String::with_capacity(prefix.len() + collected.len());
            marked.push_str(prefix);
            marked.push_str(&collected);
            collected = marked;
        }
        let _ = stderr_tx.send(collected);
    });
    stderr_rx
}

fn append_limited_utf8(output: &mut String, chunk: &str, limit: usize) -> bool {
    output.push_str(chunk);
    if output.len() <= limit {
        return false;
    }

    let mut start = output.len().saturating_sub(limit);
    while start < output.len() && !output.is_char_boundary(start) {
        start += 1;
    }

    output.drain(..start);
    true
}

// ── Exit report ─────────────────────────────────────────────────────────

/// Why a child's run ended badly.
#[derive(Debug, thiserror::Error)]
pub enum ChildExitError {
    /// The exit could not be observed.
    #[error("Failed to wait for process: {0}")]
    Wait(#[source] std::io::Error),
    /// The child exited unsuccessfully; `stderr` is what [`pump_stderr`]
    /// kept of its stderr (empty if it wrote none).
    #[error("Process exited with {status}{}", stderr_suffix(.stderr))]
    Exited { status: ExitStatus, stderr: String },
}

fn stderr_suffix(stderr: &str) -> String {
    if stderr.is_empty() {
        String::new()
    } else {
        format!(": {stderr}")
    }
}

// ── ACP: a child owned by its monitor future ────────────────────────────

/// A wrapper around Child that kills the process tree when dropped.
struct ChildGuard {
    /// `None` once the child has been handed to the detached reaper in `drop`.
    child: Option<Child>,
    /// Fired exactly once, at the moment the child is *reaped* — see
    /// `AcpAgent::on_exit` for why that moment, and only that moment, is the
    /// one worth reporting.
    exit_callback: Option<ExitCallback>,
    /// An extension agent's registration with the revocation gate; `None` for
    /// every other agent. Released once the child is reaped (never before:
    /// a revocation's drain waits for the process to be gone).
    extension_hold: Option<ExtensionProcessHold>,
}

impl ChildGuard {
    async fn wait(&mut self) -> std::io::Result<ExitStatus> {
        let Some(child) = self.child.as_mut() else {
            return Err(std::io::Error::other("child already handed to the reaper"));
        };
        let status = child.wait().await;
        if status.is_ok() {
            // `wait` succeeded, so the child has been reaped and its pid is
            // free for the OS to reassign.
            self.notify_exit();
            drop(self.extension_hold.take());
        }
        status
    }

    fn notify_exit(&mut self) {
        if let Some(callback) = self.exit_callback.take() {
            callback();
        }
    }
}

/// `SIGKILL` for `pid` and everything it started.
async fn kill_outright(pid: u32) {
    let config = kill_tree::Config {
        signal: "SIGKILL".to_owned(),
        ..Default::default()
    };
    let _ = crate::process_tree::tokio::kill_tree_with_config(pid, &config).await;
}

/// Kill those of `pids` that are still there [`STOP_WAIT`] after they were told
/// to stop. One that goes is forgotten at once: nothing holds its number, which
/// another process may be given next.
async fn kill_what_stays(mut pids: Vec<u32>) {
    let stop_by = tokio::time::Instant::now() + STOP_WAIT;
    while !pids.is_empty() && tokio::time::Instant::now() < stop_by {
        tokio::time::sleep(STOP_LOOK).await;
        pids.retain(|pid| is_there(*pid));
    }
    for pid in pids {
        // Not one that went with another just now.
        if is_there(pid) {
            kill_outright(pid).await;
        }
    }
}

/// Whether `pid` is a process codeg may signal.
#[cfg(unix)]
fn is_there(pid: u32) -> bool {
    // SAFETY: signal 0 only asks; nothing is sent.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

/// Windows has no polite stop: what was told to is gone.
#[cfg(not(unix))]
fn is_there(_pid: u32) -> bool {
    false
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let Some(pid) = child.id() else {
            // Already reaped, so the pid is free — report the exit.
            let _ = child.start_kill();
            self.notify_exit();
            return;
        };

        let told = crate::process_tree::blocking::kill_tree(pid).unwrap_or_default();
        // What the child started. Once it is gone nothing leads from it to
        // these any more, and behind a launcher they are the agent itself.
        let below: Vec<u32> = told
            .into_iter()
            .filter_map(|output| match output {
                kill_tree::Output::Killed { process_id, .. } => Some(process_id),
                kill_tree::Output::MaybeAlreadyTerminated { .. } => None,
            })
            .filter(|started| *started != pid)
            .collect();

        // `kill_tree` only signals (SIGTERM on Unix) and does not wait, so the
        // process may well outlive this call. Keep OWNING the child until it is
        // really reaped, and report the exit from there.
        //
        // Simply dropping it here would hand it to Tokio's orphan queue, which
        // reaps it out of sight: the pid would silently become reusable while a
        // host still held it as "this agent", and a later kill could land on an
        // unrelated process tree. Holding the child keeps the pid pinned — a
        // zombie on Unix, an open process handle on Windows — until we ourselves
        // observe the exit and say so.
        let exit_callback = self.exit_callback.take();
        // An extension agent's registration goes with the child to the reaper.
        let extension_hold = self.extension_hold.take();
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                if extension_hold.is_none() {
                    handle.spawn(kill_what_stays(below));
                }
                handle.spawn(async move {
                    // One that outlives the polite stop above is killed: a
                    // frozen agent never hears that, and would run on for
                    // good. An extension agent's tree is owned as a group (Job
                    // on Windows) and goes as a whole. Any other's is looked up
                    // again by its pid, which is the child's until it is reaped
                    // here.
                    let grace = match extension_hold {
                        Some(_) => crate::acp::ext_agent::AGENT_TERMINATE_GRACE,
                        None => STOP_WAIT,
                    };
                    let reaped = match tokio::time::timeout(grace, child.wait()).await {
                        Ok(waited) => waited,
                        Err(_elapsed) => {
                            match extension_hold.as_ref() {
                                Some(hold) => {
                                    let _ = hold.group().kill();
                                }
                                None => kill_outright(pid).await,
                            }
                            child.wait().await
                        }
                    };
                    // Same gate as `ChildGuard::wait`: only a successful `wait`
                    // proves the child was reaped. Reporting an exit we failed
                    // to observe would tell the host to stop tracking a pid
                    // whose process may still be running.
                    if reaped.is_ok() {
                        if let Some(callback) = exit_callback {
                            callback();
                        }
                    }
                    drop(extension_hold);
                });
            }
            Err(_) => {
                // Dropped outside a runtime, so there is nothing to reap on.
                // Fall back to the previous behaviour and deliberately stay
                // silent about an exit we cannot observe.
                drop(child);
                drop(extension_hold);
            }
        }
    }
}

/// Waits for a child process and returns an error if it exits with non-zero status.
///
/// The error message includes any stderr output collected by [`pump_stderr`].
/// Dropping the returned future drops a `ChildGuard`, which signals the
/// child's process tree and — given a runtime to reap on — keeps owning the
/// child until it is really gone. Neither half is unconditional: see
/// `AcpAgent::on_exit` for why the kill is only a signal, and
/// `ChildGuard::drop` for why a drop outside a runtime stays silent.
///
/// That much has to survive a drop landing *before the first poll*, which is
/// why this is deliberately NOT an `async fn`: an `async fn` body does not run
/// until it is first polled, so the guard below would not exist yet and the
/// captured raw `Child` would be dropped on its own instead. Tokio never kills
/// on that path and reaps the child out of sight (at once if it has already
/// exited, via the orphan queue otherwise), so a live agent survives as an
/// orphan, `exit_callback` never fires, and the host is left publishing a pid
/// the OS may since have reassigned. The test
/// `dropping_an_unpolled_child_monitor_still_reaps_and_reports_exit` is what
/// catches a change back to `async fn`.
///
/// `+ Send` is stated rather than left to auto-trait leakage because ACP's
/// `ConnectTo::connect_to` promises a `Send` future and holds this one across
/// an await: without the bound, a non-`Send` capture added here would be
/// reported against that impl rather than against this function.
pub(crate) fn monitor_child(
    child: Child,
    stderr_rx: oneshot::Receiver<String>,
    exit_callback: Option<ExitCallback>,
    extension_hold: Option<ExtensionProcessHold>,
) -> impl Future<Output = Result<(), ChildExitError>> + Send {
    // Construct the guard before returning the future. `connect_to` races this
    // future against the protocol driver; when that driver wins before the
    // child monitor's first poll, dropping the future must still drop a guard
    // that owns the child and starts the detached reap.
    let guard = ChildGuard {
        child: Some(child),
        exit_callback,
        extension_hold,
    };

    async move {
        let mut guard = guard;

        // Wait for the child to exit
        let status = guard.wait().await.map_err(ChildExitError::Wait)?;

        if status.success() {
            Ok(())
        } else {
            // Get stderr content if available
            let stderr = stderr_rx.await.unwrap_or_default();
            Err(ChildExitError::Exited { status, stderr })
        }
    }
}

// ── Native drivers: a child owned by a reaper task ──────────────────────

/// How [`ChildProcess::shutdown`] — or dropping a [`ChildProcess`] — ends the
/// child. Closing its stdin always comes first: it is how each of these CLIs
/// is asked to finish and save its state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShutdownPolicy {
    /// How long the child gets to exit on its own once its stdin is closed.
    pub stdin_grace: Duration,
    /// `Some(grace)`: next, ask the whole group to stop (`SIGTERM`; Windows
    /// has no polite signal for a job, so there this is already the kill) and
    /// give it `grace` more. `None`: no second request at all.
    pub terminate_grace: Option<Duration>,
}

impl ShutdownPolicy {
    /// Close stdin, wait up to `grace`, then kill the process group. Nothing
    /// else is ever sent: Pi (§16.4) can lose a rotated OAuth token to a
    /// second trigger, so it gets stdin's end, 10–15 s, and then `SIGKILL`.
    pub const fn close_stdin_then_kill(grace: Duration) -> Self {
        Self {
            stdin_grace: grace,
            terminate_grace: None,
        }
    }

    /// Close stdin, wait up to `stdin_grace`, `SIGTERM` the group, wait up to
    /// `terminate_grace`, then kill it. Claude (§3.3): 2 s, then 5 s.
    pub const fn close_stdin_then_terminate(
        stdin_grace: Duration,
        terminate_grace: Duration,
    ) -> Self {
        Self {
            stdin_grace,
            terminate_grace: Some(terminate_grace),
        }
    }
}

/// The CLIs [`spawn`] started that are not reaped yet, by pid.
static LIVE: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());

fn live() -> MutexGuard<'static, BTreeSet<u32>> {
    LIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The pids of the CLIs [`spawn`] started that are not reaped yet: what a
/// host's shutdown kills when their policies outlast it. A pid leaves as its
/// process is reaped, from when on the OS may hand it to another one: read
/// them right before signalling.
pub(crate) fn live_pids() -> Vec<u32> {
    live().iter().copied().collect()
}

/// How many [`Ending`] there are.
static ENDING: LazyLock<watch::Sender<usize>> = LazyLock::new(|| watch::channel(0).0);

/// Held while a driver brings what its CLI runs to an end before it closes it,
/// where a CLI killed in the middle of that does harm: a host's shutdown gives
/// it a little longer ([`none_ending`]).
pub struct Ending(());

pub fn ending() -> Ending {
    ENDING.send_modify(|count| *count += 1);
    Ending(())
}

impl Drop for Ending {
    fn drop(&mut self) {
        ENDING.send_modify(|count| *count -= 1);
    }
}

/// Wait until there is no [`Ending`], for `within` at most.
pub(crate) async fn none_ending(within: Duration) {
    let mut ending = ENDING.subscribe();
    let none = async {
        let _ = ending.wait_for(|count| *count == 0).await;
    };
    let _ = tokio::time::timeout(within, none).await;
}

/// What the reaper task has seen of the child.
#[derive(Debug, Clone, Copy)]
enum ExitState {
    Running,
    /// Reaped with this status.
    Exited(ExitStatus),
    /// The reaper's `wait` failed: whether the child is gone is unknown.
    Lost,
}

/// Starts `spec` as the root of a process tree Codeg owns: on Unix the leader
/// of a new process group, on Windows the first process of a Job Object that
/// is ended when the last handle on it goes (`process_tree::spawn_owned`).
/// All three standard streams are piped and left on the returned
/// [`ChildProcess`] for the driver to take.
///
/// A reaper task owns the child from here on: it reaps it, then kills
/// whatever the child left running in its group, then reports the exit
/// ([`ChildProcess::exit_status`]). `policy` is how the child is ended when
/// the driver stops it ([`ChildProcess::shutdown`]) or lets go of it.
///
/// The reaper, and every shutdown sequence after it, runs on the runtime this
/// is called in, so the returned [`ChildProcess`] can be shut down or dropped
/// from anywhere afterwards. The error names the program.
///
/// # Panics
///
/// Outside a Tokio runtime.
pub fn spawn(spec: &LaunchSpec, policy: ShutdownPolicy) -> std::io::Result<ChildProcess> {
    let runtime = tokio::runtime::Handle::current();
    let command = build_command(spec)?;
    let mut owned = crate::process_tree::spawn_owned(command).map_err(|error| {
        let kind = match &error {
            SpawnOwnedError::Spawn(source) | SpawnOwnedError::Group(source) => source.kind(),
            _ => std::io::ErrorKind::Other,
        };
        std::io::Error::new(kind, format!("{}: {error}", spec.program.display()))
    })?;
    let stdin = owned.stdin.take();
    let stdout = owned.stdout.take();
    let stderr = owned.stderr.take();
    let pid = owned.id();
    let (child, group) = owned.into_child();
    // Armed before the reaper task exists: a task that never runs, or is torn
    // down with its runtime mid-wait, drops it and so still kills the group.
    let group_kill = GroupKillGuard::armed(group.clone());
    let (exit_tx, exit_rx) = watch::channel(ExitState::Running);
    // Before the reaper can take it out again.
    live().insert(group.root_pid());
    runtime.spawn(reap(child, group_kill, exit_tx));
    Ok(ChildProcess {
        stdin,
        stdout,
        stderr,
        pid,
        group,
        exit: exit_rx,
        policy,
        runtime,
        shut_down: false,
    })
}

/// Kills a process group when dropped, unless a sweep has already done it.
///
/// The reaper's hold on the tree. On Unix dropping an `OwnedGroup` signals
/// nothing, and `ChildGuard`'s fallback walks descendants by parent id, which
/// misses a process re-parented away from a dead root that is still in the
/// group. This guard is what ends such a process when the reaper task is
/// dropped before it finished: never polled, or cancelled with its runtime.
struct GroupKillGuard {
    /// `None` once disarmed.
    group: Option<OwnedGroup>,
    root_pid: u32,
}

impl GroupKillGuard {
    fn armed(group: OwnedGroup) -> Self {
        Self {
            root_pid: group.root_pid(),
            group: Some(group),
        }
    }

    /// Kills the group now; disarmed only once that succeeded, so a failed
    /// sweep is tried once more on drop.
    fn sweep(&mut self) -> std::io::Result<()> {
        if let Some(group) = &self.group {
            group.kill()?;
        }
        self.group = None;
        Ok(())
    }
}

impl Drop for GroupKillGuard {
    fn drop(&mut self) {
        if let Some(group) = self.group.take() {
            if let Err(error) = group.kill() {
                tracing::warn!(
                    target: "codeg_lib::driver::process",
                    "[process] killing process group {} on teardown: {error}",
                    self.root_pid
                );
            }
        }
    }
}

/// The reaper task [`spawn`] starts: owns the child until it is reaped.
///
/// Dropped before that — never polled, or cancelled with its runtime — it
/// still ends the tree: `group` kills the whole group, and the child (or the
/// `ChildGuard` it is held in) kills it and its descendants by parent id.
/// Which of the two drops first does not matter: even if the root is reaped
/// before `group` signals, a process group's id is not handed out again while
/// any member of the group is alive, and an empty group is just `ESRCH`.
async fn reap(child: Child, mut group: GroupKillGuard, exit: watch::Sender<ExitState>) {
    let root_pid = group.root_pid;
    let mut guard = ChildGuard {
        child: Some(child),
        exit_callback: Some(Arc::new(move || {
            live().remove(&root_pid);
        })),
        extension_hold: None,
    };
    let state = match guard.wait().await {
        Ok(status) => {
            // What the root left behind in its group goes with it.
            if let Err(error) = group.sweep() {
                tracing::debug!(
                    target: "codeg_lib::driver::process",
                    "[process] sweeping process group {} after its root exited: {error}",
                    group.root_pid
                );
            }
            ExitState::Exited(status)
        }
        Err(error) => {
            // Whether the root is gone is unknown: `group` stays armed and
            // kills the group as this task ends.
            tracing::warn!(
                target: "codeg_lib::driver::process",
                "[process] waiting for process {}: {error}",
                group.root_pid
            );
            ExitState::Lost
        }
    };
    exit.send_replace(state);
}

/// The exit [`ExitState`] settles on: `Some` once the child has been reaped,
/// `None` when it cannot be observed (a failed `wait`, or the reaper gone
/// with its runtime).
async fn wait_exit(mut exit: watch::Receiver<ExitState>) -> Option<ExitStatus> {
    let state = match exit
        .wait_for(|state| !matches!(state, ExitState::Running))
        .await
    {
        Ok(state) => *state,
        Err(_closed) => return None,
    };
    match state {
        ExitState::Exited(status) => Some(status),
        ExitState::Running | ExitState::Lost => None,
    }
}

/// The steps of a [`ShutdownPolicy`], from closing stdin to the final reap.
async fn run_shutdown(
    stdin: Option<ChildStdin>,
    group: OwnedGroup,
    exit: watch::Receiver<ExitState>,
    policy: ShutdownPolicy,
) -> Option<ExitStatus> {
    // The one request each of these CLIs honours: the end of its input. A
    // driver that took stdin has dropped it already.
    drop(stdin);
    if let Ok(status) = tokio::time::timeout(policy.stdin_grace, wait_exit(exit.clone())).await {
        return status;
    }
    if let Some(grace) = policy.terminate_grace {
        tracing::debug!(
            target: "codeg_lib::driver::process",
            "[process] {} still running {:?} after its stdin closed; terminating its group",
            group.root_pid(),
            policy.stdin_grace
        );
        if let Err(error) = group.terminate() {
            tracing::warn!(
                target: "codeg_lib::driver::process",
                "[process] terminating process group {}: {error}",
                group.root_pid()
            );
        }
        if let Ok(status) = tokio::time::timeout(grace, wait_exit(exit.clone())).await {
            return status;
        }
    }
    tracing::debug!(
        target: "codeg_lib::driver::process",
        "[process] {} did not exit within its grace; killing its group",
        group.root_pid()
    );
    if let Err(error) = group.kill() {
        tracing::warn!(
            target: "codeg_lib::driver::process",
            "[process] killing process group {}: {error}",
            group.root_pid()
        );
    }
    wait_exit(exit).await
}

/// A CLI started by [`spawn`]: its stdio, its exit, and the way to end it.
///
/// The pipes are public fields, like `tokio::process::Child`'s, so a
/// transport can take them by value (a `framing::JsonlWriter` over stdin, a
/// `framing::JsonlReader` over stdout, [`pump_stderr`] over stderr).
///
/// Dropping it without [`Self::shutdown`] runs the same [`ShutdownPolicy`]
/// in the background (closing stdin if it is still here). A child that has
/// already exited is left alone either way.
///
/// Shutdown sequences run on the runtime the child was spawned on, next to
/// its reaper, whichever thread or executor the drop or `shutdown` happens
/// on. Once that runtime is gone the sequence is cancelled as it is spawned,
/// and there is nothing left for it to do: the reaper went with the runtime,
/// and its guard killed the group as it did.
pub struct ChildProcess {
    pub stdin: Option<ChildStdin>,
    pub stdout: Option<ChildStdout>,
    pub stderr: Option<ChildStderr>,
    pid: Option<u32>,
    group: OwnedGroup,
    exit: watch::Receiver<ExitState>,
    policy: ShutdownPolicy,
    /// The runtime [`spawn`] was called in, which runs the reaper.
    runtime: tokio::runtime::Handle,
    /// Set once `shutdown` has taken over, so `drop` does not start another.
    shut_down: bool,
}

impl std::fmt::Debug for ChildProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChildProcess")
            .field("pid", &self.pid)
            .field("policy", &self.policy)
            .field("exit", &*self.exit.borrow())
            .finish_non_exhaustive()
    }
}

impl ChildProcess {
    /// The child's process id, for a host's shutdown backstop to record.
    /// Stop using it once [`Self::exit_status`] resolves with `Some`: the
    /// child has been reaped and the OS may hand the id to another process.
    pub fn id(&self) -> Option<u32> {
        self.pid
    }

    /// A future for the child's exit: `Some(status)` once it has been reaped
    /// (and whatever it left in its group killed), `None` if the exit cannot
    /// be observed. `'static` and cheap; take as many as needed, before or
    /// after the exit.
    pub fn exit_status(&self) -> impl Future<Output = Option<ExitStatus>> + Send + 'static {
        wait_exit(self.exit.clone())
    }

    /// Kills the whole process group now, without the policy's grace. Does
    /// nothing once the exit has been observed.
    pub fn kill(&self) -> std::io::Result<()> {
        if self.has_exited() {
            return Ok(());
        }
        self.group.kill()
    }

    /// Ends the child as its [`ShutdownPolicy`] says and waits until it has
    /// been reaped: closes stdin, gives it `stdin_grace` to exit, then (if the
    /// policy has the step) `SIGTERM`s the group and gives it
    /// `terminate_grace`, then kills the group. Nothing is signalled once the
    /// exit has been observed, and the kill never comes before the grace has
    /// run out.
    ///
    /// Closing stdin is the trigger, so a driver that took stdin (to write to
    /// it) drops it before calling this; otherwise the child never sees its
    /// input end and is killed when the grace runs out.
    ///
    /// Returns the exit status, as [`Self::exit_status`] does.
    ///
    /// Cancel-safe: from its first poll the sequence runs on a task of its
    /// own, so dropping this future (a `select!` or timeout around it) only
    /// stops waiting for the outcome; the policy still runs to the end.
    /// Dropped before its first poll, it drops the `ChildProcess`, which runs
    /// the policy just the same.
    ///
    /// Can be awaited on any executor, inside a Tokio runtime or not: the
    /// task is on the runtime the child was spawned on.
    pub async fn shutdown(mut self) -> Option<ExitStatus> {
        let sequence = self.start_shutdown();
        // The task owns the sequence now; `drop` must not start another.
        self.shut_down = true;
        // An error means the spawning runtime is gone, its reaper with it;
        // the exit is then as unobservable as `exit_status` says.
        sequence.await.unwrap_or_default()
    }

    /// Starts the shutdown sequence on the spawning runtime, closing stdin.
    fn start_shutdown(&mut self) -> tokio::task::JoinHandle<Option<ExitStatus>> {
        self.runtime.spawn(run_shutdown(
            self.stdin.take(),
            self.group.clone(),
            self.exit.clone(),
            self.policy,
        ))
    }

    fn has_exited(&self) -> bool {
        !matches!(*self.exit.borrow(), ExitState::Running)
    }
}

impl Drop for ChildProcess {
    fn drop(&mut self) {
        if self.shut_down || self.has_exited() {
            return;
        }
        // Detached: the sequence runs to the end on its own.
        drop(self.start_shutdown());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_append_limited_utf8_truncates_ascii() {
        let mut output = String::new();
        let truncated = append_limited_utf8(&mut output, "abcdefghij", 6);
        assert!(truncated);
        assert_eq!(output, "efghij");
    }

    #[test]
    fn test_append_limited_utf8_keeps_char_boundaries() {
        let mut output = String::new();
        let truncated = append_limited_utf8(&mut output, "A中文B", 5);
        assert!(truncated);
        assert_eq!(output, "文B");
    }

    #[tokio::test]
    async fn a_shutdown_waits_a_little_for_what_is_being_ended() {
        let held = ending();
        let before = std::time::Instant::now();
        let within = Duration::from_millis(40);
        none_ending(within).await;
        assert!(before.elapsed() >= within);

        // The tests around it end theirs in a moment, too.
        let within = Duration::from_secs(60);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            drop(held);
        });
        let waited = tokio::time::timeout(within, none_ending(within * 2)).await;
        assert!(waited.is_ok());
    }

    #[test]
    fn the_exit_report_carries_the_status_and_the_stderr_it_kept() {
        let wait = ChildExitError::Wait(std::io::Error::other("gone"));
        assert_eq!(wait.to_string(), "Failed to wait for process: gone");

        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;

            let status = ExitStatus::from_raw(1 << 8);
            let bare = ChildExitError::Exited {
                status,
                stderr: String::new(),
            };
            assert_eq!(bare.to_string(), "Process exited with exit status: 1");
            let with_stderr = ChildExitError::Exited {
                status,
                stderr: "boom".to_string(),
            };
            assert_eq!(
                with_stderr.to_string(),
                "Process exited with exit status: 1: boom"
            );
        }
    }

    // ── build_command ───────────────────────────────────────────────────

    #[test]
    fn build_command_applies_args_env_and_cwd() {
        use std::collections::HashMap;
        use std::ffi::OsStr;

        let dir = tempfile::tempdir().expect("temp dir");
        let spec = LaunchSpec {
            program: "agent".into(),
            args: vec!["--mode".into(), "rpc".into()],
            env: vec![
                ("CODEG_A1_SET".into(), "1".into()),
                ("CODEG_A1_REMOVED".into(), String::new()),
            ],
            current_dir: Some(dir.path().to_path_buf()),
        };
        let command = build_command(&spec).expect("command");
        let command = command.as_std();
        assert_eq!(command.get_program(), "agent");
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["--mode", "rpc"]);
        let envs: HashMap<&OsStr, Option<&OsStr>> = command.get_envs().collect();
        assert_eq!(
            envs.get(OsStr::new("CODEG_A1_SET")),
            Some(&Some(OsStr::new("1")))
        );
        // Empty means "remove", not "set empty".
        assert_eq!(envs.get(OsStr::new("CODEG_A1_REMOVED")), Some(&None));
        assert_eq!(command.get_current_dir(), Some(dir.path()));
    }

    /// The detour on the platform that takes it: `cmd.exe` runs the launcher,
    /// and the UNC cwd is `pushd`'s, never `CreateProcess`'s.
    #[cfg(windows)]
    #[test]
    fn build_command_sends_a_unc_batch_launch_through_pushd() {
        let spec = LaunchSpec {
            program: r"C:\npm\hermes.cmd".into(),
            args: vec!["acp".into()],
            env: Vec::new(),
            current_dir: Some(r"\\wsl.localhost\Ubuntu\home\user\repo".into()),
        };
        let command = build_command(&spec).expect("command");
        let command = command.as_std();
        assert_eq!(std::path::Path::new(command.get_program()), system_cmd_exe());
        assert_eq!(command.get_current_dir(), None);
    }

    #[test]
    fn detects_windows_unc_paths_without_misclassifying_device_or_drive_paths() {
        assert!(is_windows_unc_path(
            r"\\wsl.localhost\Ubuntu\home\user\repo"
        ));
        assert!(is_windows_unc_path(r"\\wsl$\Ubuntu\home\user\repo"));
        assert!(is_windows_unc_path(r"\\?\UNC\server\share\repo"));
        assert!(!is_windows_unc_path(r"C:\Users\user\repo"));
        assert!(!is_windows_unc_path(r"\\?\C:\Users\user\repo"));
        assert!(!is_windows_unc_path(r"\\.\pipe\codeg"));
    }

    #[test]
    fn detects_batch_launchers_case_insensitively() {
        assert!(is_windows_batch_file(std::path::Path::new("hermes.CmD")));
        assert!(is_windows_batch_file(std::path::Path::new("agent.BAT")));
        assert!(!is_windows_batch_file(std::path::Path::new("agent.exe")));
        assert!(!is_windows_batch_file(std::path::Path::new("hermes")));
    }

    /// The detour is a rescue for exactly one combination. Widening it would
    /// put a cmd.exe in front of agents that do not need one; narrowing it
    /// puts the agent back in `C:\Windows`.
    #[test]
    fn pushd_is_reserved_for_a_unc_workspace_behind_a_batch_launcher() {
        use std::path::Path;

        let batch = Path::new(r"C:\npm\hermes.cmd");
        let unc = Path::new(r"\\wsl.localhost\Ubuntu\home\user\repo");

        assert_eq!(
            windows_pushd_cwd(Some(unc), batch).as_deref(),
            Some(r"\\wsl.localhost\Ubuntu\home\user\repo")
        );
        // A native executable takes a UNC cwd fine — no cmd.exe involved.
        assert_eq!(
            windows_pushd_cwd(Some(unc), Path::new(r"C:\npm\uvx.exe")),
            None
        );
        assert_eq!(
            windows_pushd_cwd(Some(Path::new(r"C:\Users\user\repo")), batch),
            None
        );
        assert_eq!(windows_pushd_cwd(None, batch), None);
    }

    /// Rust resolves a bare program name against PATH and never against the
    /// child's cwd. cmd.exe searches the current directory FIRST — which
    /// `pushd` has just pointed at the workspace — so handing it a relative
    /// launcher would let a `hermes.cmd` committed to the repo run instead of
    /// the trusted one on PATH. Those launches keep the direct spawn.
    #[test]
    fn a_relative_launcher_never_takes_the_detour() {
        use std::path::Path;

        let unc = Path::new(r"\\wsl.localhost\Ubuntu\home\user\repo");
        for relative in [
            "hermes.cmd",
            r".\hermes.cmd",
            r"node_modules\.bin\hermes.cmd",
            // Root-relative and drive-relative both resolve against the drive
            // and directory `pushd` just changed.
            r"\hermes.cmd",
            "C:hermes.cmd",
        ] {
            assert_eq!(
                windows_pushd_cwd(Some(unc), Path::new(relative)),
                None,
                "{relative} would be resolved out of the workspace"
            );
        }
        for absolute in [
            r"C:\npm\hermes.cmd",
            r"c:/npm/hermes.cmd",
            r"\\tools\share\hermes.cmd",
        ] {
            assert!(
                windows_pushd_cwd(Some(unc), Path::new(absolute)).is_some(),
                "{absolute} needs the detour"
            );
        }
    }

    /// `pushd` is a cmd built-in, so cmd parses this argument itself: the two
    /// spellings it cannot resolve have to be gone before it ever sees them,
    /// or `&&` takes the whole agent launch down with the failed `pushd`.
    #[test]
    fn pushd_cwd_is_spelled_the_only_way_cmd_can_resolve_it() {
        use std::path::Path;

        let batch = Path::new(r"C:\npm\hermes.cmd");
        // The extended-length form is what `fs::canonicalize` hands back on
        // Windows, and cmd.exe supports none of it.
        for verbatim in [
            r"\\?\UNC\wsl.localhost\Ubuntu\home\user\repo",
            r"\\?\unc\wsl.localhost\Ubuntu\home\user\repo",
        ] {
            assert_eq!(
                windows_pushd_cwd(Some(Path::new(verbatim)), batch).as_deref(),
                Some(r"\\wsl.localhost\Ubuntu\home\user\repo")
            );
        }
        // A trailing separator comes out of `append_windows_batch_arg` as a
        // doubled backslash — correct for an argument a batch file re-parses,
        // but cmd never unescapes its own command line, so `pushd` would
        // receive the pair verbatim and reject the path.
        assert_eq!(
            windows_pushd_cwd(Some(Path::new(r"\\srv\share\repo\")), batch).as_deref(),
            Some(r"\\srv\share\repo")
        );
        assert_eq!(
            windows_pushd_cwd(Some(Path::new(r"\\srv\share\repo/")), batch).as_deref(),
            Some(r"\\srv\share\repo")
        );
    }

    #[test]
    fn unc_batch_command_uses_pushd_and_escapes_cmd_metacharacters() {
        let command = make_unc_batch_command_line(
            r"\\wsl.localhost\Ubuntu\home\a&b\repo",
            std::path::Path::new(r"C:\Program Files\nodejs\hermes.cmd"),
            &["acp".into(), "100% ready".into(), "x&whoami".into()],
        )
        .expect("valid command line");

        assert_eq!(
            command,
            r#"/e:ON /v:OFF /d /s /c "pushd "\\wsl.localhost\Ubuntu\home\a&b\repo" && "C:\Program Files\nodejs\hermes.cmd" acp "100%%cd:~,% ready" "x&whoami"""#
        );
    }

    #[test]
    fn unc_batch_command_rejects_line_breaks() {
        assert!(make_unc_batch_command_line(
            r"\\wsl.localhost\Ubuntu\home\user\repo",
            std::path::Path::new("hermes.cmd"),
            &["line\nbreak".into()],
        )
        .is_err());
    }

    // ── ChildGuard / monitor_child (ACP) ────────────────────────────────

    /// The exit callback is a promise about ONE thing: the pid has stopped
    /// naming this child and the OS may reassign it. These tests pin the three
    /// moments that promise is (and isn't) true. A host records the pid at spawn
    /// and kills that tree at shutdown, so firing early aims its kill at a
    /// stranger, and firing late leaves an orphan alive.
    ///
    /// Unix-only: they need a process that can refuse a kill signal, which has
    /// no Windows analogue (`TerminateProcess` is unconditional). The ownership
    /// property they cover is platform-neutral though — holding the `Child`
    /// keeps a Windows process handle open, which is exactly what stops the OS
    /// from reusing the pid there.
    #[cfg(unix)]
    fn counting_callback(calls: &Arc<std::sync::atomic::AtomicUsize>) -> ExitCallback {
        let calls = Arc::clone(calls);
        Arc::new(move || {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })
    }

    /// A reaped child means its pid is free for the OS to reassign, so the exit
    /// callback has to fire — a host still holding that pid would aim its
    /// shutdown kill at whatever inherits the number next.
    #[cfg(unix)]
    #[test]
    fn exit_callback_fires_once_the_child_is_reaped() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            let child = tokio::process::Command::new("/bin/sh")
                .args(["-c", "exit 0"])
                .spawn()
                .expect("spawn sh");
            let mut guard = ChildGuard {
                child: Some(child),
                exit_callback: Some(counting_callback(&calls)),
                extension_hold: None,
            };
            guard.wait().await.expect("wait");
            assert_eq!(
                calls.load(Ordering::SeqCst),
                1,
                "a reaped child must report its exit"
            );
            drop(guard);
        });
        // Exactly once, even though `drop` also runs its own notify path.
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// Regression for the select race in `connect_to`: the protocol side may
    /// finish before the child-monitor future receives its first poll. The
    /// monitor must already own a `ChildGuard`, otherwise dropping that
    /// unpolled future bypasses kill/reap and never fires `on_exit`.
    #[cfg(unix)]
    #[test]
    fn dropping_an_unpolled_child_monitor_still_reaps_and_reports_exit() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(async {
            let mut command = tokio::process::Command::new("/bin/sh");
            command.args(["-c", "sleep 30"]);
            command.stderr(std::process::Stdio::piped());
            let mut child = command.spawn().expect("spawn sh");
            let stderr = child.stderr.take().expect("stderr");
            let (stderr_tx, stderr_rx) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                use tokio::io::AsyncReadExt;
                let mut stderr = stderr;
                let mut bytes = Vec::new();
                let _ = stderr.read_to_end(&mut bytes).await;
                let _ = stderr_tx.send(String::from_utf8_lossy(&bytes).into_owned());
            });

            let monitor = monitor_child(child, stderr_rx, Some(counting_callback(&calls)), None);
            // Deliberately never poll it.
            drop(monitor);

            let mut reported = false;
            for _ in 0..200 {
                if calls.load(Ordering::SeqCst) == 1 {
                    reported = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert!(reported, "unpolled monitor bypassed the reap callback");
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// The monitor's report: a failed child brings what `pump_stderr` kept.
    #[cfg(unix)]
    #[test]
    fn a_failed_child_is_reported_with_its_stderr() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let error = rt.block_on(async {
            let mut child = tokio::process::Command::new("/bin/sh")
                .args(["-c", "echo boom >&2; exit 1"])
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("spawn sh");
            let stderr_rx = pump_stderr(child.stderr.take().expect("stderr"), None);
            monitor_child(child, stderr_rx, None, None)
                .await
                .expect_err("exit 1 is a failure")
        });
        assert_eq!(error.to_string(), "Process exited with exit status: 1: boom");
    }

    /// Dropping the guard kills the tree but does not wait, so the exit is not
    /// observed yet — and must not be reported yet. It has to be reported once
    /// the child actually dies, which only works because `drop` keeps owning the
    /// child instead of letting Tokio's orphan queue reap it out of sight.
    ///
    /// A current-thread runtime makes the ordering exact: the detached reaper
    /// cannot run during the synchronous assertion right after `drop`.
    #[cfg(unix)]
    #[test]
    fn dropping_the_guard_reports_the_exit_only_once_the_child_is_reaped() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(async {
            let child = tokio::process::Command::new("/bin/sh")
                .args(["-c", "sleep 30"])
                .spawn()
                .expect("spawn sh");
            let guard = ChildGuard {
                child: Some(child),
                exit_callback: Some(counting_callback(&calls)),
                extension_hold: None,
            };

            drop(guard);
            assert_eq!(
                calls.load(Ordering::SeqCst),
                0,
                "the kill was only signalled — the exit has not been observed yet"
            );

            let mut reported = false;
            for _ in 0..200 {
                if calls.load(Ordering::SeqCst) > 0 {
                    reported = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert!(
                reported,
                "the killed child was never reaped — its pid would stay published forever"
            );
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// The case that makes the whole design necessary: a child that ignores the
    /// signal to stop is STILL RUNNING after `drop`. Its pid must stay published
    /// so a host's shutdown backstop still sweeps it — reporting an exit here
    /// would disarm that backstop and leave a real orphan behind. It is killed
    /// once [`STOP_WAIT`] is over, and only then reported.
    #[cfg(unix)]
    #[test]
    fn a_child_that_ignores_the_stop_keeps_its_pid_published_until_it_is_killed() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        // The shell announces itself only AFTER installing the trap. Killing it
        // before that point would hit the default disposition and the test would
        // "fail" for a reason it isn't testing.
        let ready = std::env::temp_dir().join(format!(
            "codeg-agent-process-trap-ready-{}-{:p}",
            std::process::id(),
            &calls
        ));
        let _ = std::fs::remove_file(&ready);

        rt.block_on(async {
            // Ignores SIGTERM and respawns the `sleep` that `kill_tree` reaches,
            // so the whole tree outlives the guard's kill.
            let child = tokio::process::Command::new("/bin/sh")
                .args([
                    "-c",
                    &format!(
                        "trap '' TERM; echo ready > '{}'; while true; do sleep 1; done",
                        ready.display()
                    ),
                ])
                .spawn()
                .expect("spawn sh");
            let pid = child.id().expect("child has a pid").to_string();
            let guard = ChildGuard {
                child: Some(child),
                exit_callback: Some(counting_callback(&calls)),
                extension_hold: None,
            };

            let mut trapped = false;
            for _ in 0..200 {
                if ready.exists() {
                    trapped = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert!(trapped, "the shell never installed its SIGTERM trap");

            drop(guard);

            // Well past the signal it ignored. `kill -0` probes for existence
            // without sending anything.
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let alive = std::process::Command::new("kill")
                .args(["-0", &pid])
                .status()
                .expect("run kill -0")
                .success();
            assert!(
                alive,
                "test setup is wrong — the child was supposed to survive SIGTERM"
            );
            assert_eq!(
                calls.load(Ordering::SeqCst),
                0,
                "a still-running child must keep its pid published"
            );

            // And once it is killed, the exit is reported: the reaper is armed
            // the whole time, not abandoned.
            let mut reported = false;
            for _ in 0..500 {
                if calls.load(Ordering::SeqCst) > 0 {
                    reported = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert!(reported, "the reaper never observed the child's death");
        });
        let _ = std::fs::remove_file(&ready);
    }

    /// An agent behind a launcher that goes at the first signal: nothing leads
    /// from the launcher to it any more, and it is killed all the same.
    #[cfg(unix)]
    #[test]
    fn what_a_launcher_leaves_behind_is_killed() {
        let dir = tempfile::tempdir().expect("temp dir");
        let said = dir.path().join("pid");
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            let launcher = tokio::process::Command::new("/bin/sh")
                .args(["-c", "/bin/sh -c \"$AGENT\" & wait"])
                .env(
                    "AGENT",
                    "trap '' TERM; echo $$ > \"$SAID\"; while true; do sleep 1; done",
                )
                .env("SAID", &said)
                .spawn()
                .expect("spawn sh");
            let guard = ChildGuard {
                child: Some(launcher),
                exit_callback: None,
                extension_hold: None,
            };
            let mut agent = String::new();
            for _ in 0..500 {
                agent = std::fs::read_to_string(&said).unwrap_or_default();
                if agent.ends_with('\n') {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            let agent = agent.trim();
            assert!(!agent.is_empty(), "the agent never started");
            let alive = || {
                std::process::Command::new("kill")
                    .args(["-0", agent])
                    .stderr(std::process::Stdio::null())
                    .status()
                    .expect("run kill -0")
                    .success()
            };

            drop(guard);
            assert!(alive(), "the agent was supposed to ignore SIGTERM");
            let mut gone = false;
            for _ in 0..500 {
                gone = !alive();
                if gone {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert!(gone, "the agent outlived its launcher");
        });
    }

    /// An extension agent's in-flight item ends when `ChildGuard` reaps the
    /// child, not before: a revocation's drain waits for the process.
    #[test]
    fn extension_hold_is_released_once_the_child_is_reaped() {
        use codeg_extension::gate::RevocationGate;
        use codeg_extension::testing::activation;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(async {
            let activation = activation("acme.board", "a1");
            let gate = Arc::new(RevocationGate::new());
            gate.publish(activation.clone(), || Ok::<(), ()>(()))
                .expect("published");
            let spawn = crate::acp::ext_agent::ExtensionAgentSpawn {
                activation: activation.clone(),
                gate: Arc::clone(&gate),
            };
            let cmd = if cfg!(windows) {
                let mut cmd = tokio::process::Command::new("cmd");
                cmd.args(["/C", "exit", "0"]);
                cmd
            } else {
                let mut cmd = tokio::process::Command::new("/bin/sh");
                cmd.args(["-c", "exit 0"]);
                cmd
            };
            let (child, hold) =
                crate::acp::ext_agent::spawn_agent_child(Some(&spawn), cmd).expect("spawned");
            assert!(hold.is_some());
            assert_eq!(gate.in_flight(&activation), 1);
            let mut guard = ChildGuard {
                child: Some(child),
                exit_callback: None,
                extension_hold: hold,
            };
            assert!(guard.wait().await.expect("reaped").success());
            assert_eq!(gate.in_flight(&activation), 0);
        });
    }

    // ── spawn / ChildProcess (native drivers) ───────────────────────────

    #[cfg(unix)]
    fn sh(script: &str) -> LaunchSpec {
        LaunchSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            ..LaunchSpec::default()
        }
    }

    /// A child that does not read its stdin, so closing it changes nothing:
    /// it says `ready` once its trap is in place, and `term` on every SIGTERM
    /// it gets (which it survives).
    #[cfg(unix)]
    const IGNORES_STDIN: &str = "trap 'echo term' TERM; echo ready; while :; do sleep 1; done";

    /// Reads the child's first stdout line, so a test only signals it once its
    /// trap is installed.
    #[cfg(unix)]
    async fn ready(stdout: &mut tokio::io::BufReader<ChildStdout>) {
        use tokio::io::AsyncBufReadExt;

        let mut line = String::new();
        stdout.read_line(&mut line).await.expect("read stdout");
        assert_eq!(line.trim(), "ready");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_runs_the_spec_in_its_cwd_with_its_env() {
        use tokio::io::AsyncReadExt;

        let dir = tempfile::tempdir().expect("temp dir");
        let dir = dir.path().canonicalize().expect("canonical temp dir");
        let mut spec = sh(r#"printf '%s|' "$CODEG_A1_PROBE"; pwd -P"#);
        spec.env.push(("CODEG_A1_PROBE".into(), "yes".into()));
        spec.current_dir = Some(dir.clone());
        let mut child = spawn(&spec, ShutdownPolicy::close_stdin_then_kill(Duration::from_secs(1)))
            .expect("spawn");
        let mut out = String::new();
        child
            .stdout
            .take()
            .expect("stdout")
            .read_to_string(&mut out)
            .await
            .expect("read stdout");
        assert!(child.exit_status().await.expect("reaped").success());
        assert_eq!(out.trim(), format!("yes|{}", dir.display()));
    }

    #[tokio::test]
    async fn spawning_a_missing_program_names_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let missing = dir.path().join("no-such-agent");
        let error = spawn(
            &LaunchSpec::new(&missing),
            ShutdownPolicy::close_stdin_then_kill(Duration::from_secs(1)),
        )
        .expect_err("nothing to run");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(
            error.to_string().contains(&missing.display().to_string()),
            "{error}"
        );
    }

    /// The exit-status future: the same answer however often, and however
    /// late, it is asked.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_exit_status_future_reports_the_reaped_status() {
        let child = spawn(
            &sh("exit 3"),
            ShutdownPolicy::close_stdin_then_kill(Duration::from_secs(1)),
        )
        .expect("spawn");
        assert!(child.id().is_some());
        let first = child.exit_status();
        assert_eq!(first.await.expect("reaped").code(), Some(3));
        assert_eq!(child.exit_status().await.expect("reaped").code(), Some(3));
        // Already gone: neither `kill` nor the drop below signals anything.
        child.kill().expect("nothing to kill");
    }

    /// Stdin closes first, and a child that leaves on that is never signalled:
    /// it exits on its own, long before the grace would run out.
    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_closes_stdin_first_and_a_child_that_leaves_on_it_is_never_killed() {
        use tokio::io::AsyncReadExt;

        let mut child = spawn(
            &sh("cat > /dev/null; echo eof"),
            ShutdownPolicy::close_stdin_then_kill(Duration::from_secs(10)),
        )
        .expect("spawn");
        let mut stdout = child.stdout.take().expect("stdout");
        let started = std::time::Instant::now();
        let status = child.shutdown().await.expect("reaped");
        assert!(status.success(), "{status:?}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "waited out the grace instead of seeing the exit"
        );
        let mut out = String::new();
        stdout.read_to_string(&mut out).await.expect("read stdout");
        assert_eq!(out, "eof\n");
    }

    /// `shutdown` can be awaited away from the runtime that spawned the child
    /// — on an executor that is not Tokio's at all, or in another runtime —
    /// because its sequence runs on the spawning runtime.
    #[cfg(unix)]
    #[test]
    fn shutdown_can_be_awaited_off_the_runtime_that_spawned_the_child() {
        let spawning = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let spawn_cat = || {
            spawning.block_on(async {
                spawn(
                    &sh("cat > /dev/null"),
                    ShutdownPolicy::close_stdin_then_kill(Duration::from_secs(10)),
                )
                .expect("spawn")
            })
        };

        let child = spawn_cat();
        let status = futures::executor::block_on(child.shutdown()).expect("reaped");
        assert!(status.success(), "{status:?}");

        let other = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let child = spawn_cat();
        let status = other.block_on(child.shutdown()).expect("reaped");
        assert!(status.success(), "{status:?}");
    }

    /// Pi's policy (§16.4): stdin's end is the only request. A child that
    /// ignores it gets no SIGTERM at all — just the kill, and only once the
    /// grace has run out.
    #[cfg(unix)]
    #[tokio::test]
    async fn close_stdin_then_kill_sends_no_second_trigger_and_kills_only_after_the_grace() {
        use std::os::unix::process::ExitStatusExt;
        use tokio::io::AsyncReadExt;

        const GRACE: Duration = Duration::from_millis(400);
        let mut child = spawn(&sh(IGNORES_STDIN), ShutdownPolicy::close_stdin_then_kill(GRACE))
            .expect("spawn");
        let mut stdout = tokio::io::BufReader::new(child.stdout.take().expect("stdout"));
        ready(&mut stdout).await;

        let started = std::time::Instant::now();
        let status = child.shutdown().await.expect("reaped");
        assert!(started.elapsed() >= GRACE, "killed before the grace ran out");
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        let mut rest = String::new();
        stdout.read_to_string(&mut rest).await.expect("read stdout");
        assert!(!rest.contains("term"), "a second trigger was sent: {rest:?}");
    }

    /// Claude's policy (§3.3): stdin, then SIGTERM to the group, then the kill.
    #[cfg(unix)]
    #[tokio::test]
    async fn close_stdin_then_terminate_asks_the_group_before_killing_it() {
        use std::os::unix::process::ExitStatusExt;
        use tokio::io::AsyncReadExt;

        const STDIN_GRACE: Duration = Duration::from_millis(200);
        const TERMINATE_GRACE: Duration = Duration::from_millis(400);
        let mut child = spawn(
            &sh(IGNORES_STDIN),
            ShutdownPolicy::close_stdin_then_terminate(STDIN_GRACE, TERMINATE_GRACE),
        )
        .expect("spawn");
        let mut stdout = tokio::io::BufReader::new(child.stdout.take().expect("stdout"));
        ready(&mut stdout).await;

        let started = std::time::Instant::now();
        let status = child.shutdown().await.expect("reaped");
        assert!(started.elapsed() >= STDIN_GRACE + TERMINATE_GRACE);
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        let mut rest = String::new();
        stdout.read_to_string(&mut rest).await.expect("read stdout");
        assert!(rest.contains("term"), "SIGTERM never reached the group: {rest:?}");
    }

    /// A child that is stopped (`SIGSTOP`), as a hung agent looks: it sees
    /// neither its stdin close nor a SIGTERM, and both policies still end it.
    /// (macOS lets a SIGTERM with no handler end a stopped process at once.)
    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_ends_a_child_that_is_stopped() {
        use std::os::unix::process::ExitStatusExt;

        const GRACE: Duration = Duration::from_millis(100);
        for policy in [
            ShutdownPolicy::close_stdin_then_kill(GRACE),
            ShutdownPolicy::close_stdin_then_terminate(GRACE, GRACE),
        ] {
            let mut child = spawn(&sh("echo ready; cat > /dev/null"), policy).expect("spawn");
            let mut stdout = tokio::io::BufReader::new(child.stdout.take().expect("stdout"));
            ready(&mut stdout).await;
            let pid = child.id().expect("it runs") as libc::pid_t;
            // SAFETY: a signal to the child this test spawned and hasn't reaped.
            assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
            let status = tokio::time::timeout(Duration::from_secs(5), child.shutdown())
                .await
                .expect("bounded")
                .expect("reaped");
            assert!(
                matches!(status.signal(), Some(libc::SIGKILL | libc::SIGTERM)),
                "{status:?}"
            );
        }
    }

    /// Letting go of a `ChildProcess` runs its policy in the background:
    /// stdin closes, and a child that leaves on that exits cleanly.
    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_a_child_process_runs_its_policy() {
        let child = spawn(
            &sh("cat > /dev/null"),
            ShutdownPolicy::close_stdin_then_kill(Duration::from_secs(10)),
        )
        .expect("spawn");
        let exited = child.exit_status();
        drop(child);
        let status = tokio::time::timeout(Duration::from_secs(5), exited)
            .await
            .expect("the drop closed stdin")
            .expect("reaped");
        assert!(status.success(), "{status:?}");
    }

    /// A caller that gives up on `shutdown` mid-grace (a timeout or `select!`
    /// around it) stops waiting, not the policy: the child that ignores its
    /// stdin is still killed, once the grace has run out, and with no SIGTERM.
    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_shutdown_mid_grace_still_runs_the_policy() {
        use std::os::unix::process::ExitStatusExt;
        use tokio::io::AsyncReadExt;

        const GRACE: Duration = Duration::from_millis(400);
        let mut child = spawn(&sh(IGNORES_STDIN), ShutdownPolicy::close_stdin_then_kill(GRACE))
            .expect("spawn");
        let mut stdout = tokio::io::BufReader::new(child.stdout.take().expect("stdout"));
        ready(&mut stdout).await;
        let exited = child.exit_status();

        let started = std::time::Instant::now();
        tokio::time::timeout(Duration::from_millis(50), child.shutdown())
            .await
            .expect_err("still inside its grace");
        let status = tokio::time::timeout(Duration::from_secs(5), exited)
            .await
            .expect("the policy ran on after its caller gave up")
            .expect("reaped");
        assert!(started.elapsed() >= GRACE, "killed before the grace ran out");
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        let mut rest = String::new();
        stdout.read_to_string(&mut rest).await.expect("read stdout");
        assert!(!rest.contains("term"), "a second trigger was sent: {rest:?}");
    }

    /// Starts a child on a runtime of its own whose background `sleep` ignores
    /// SIGTERM (as its parent does), lets go of it there — its policy would
    /// wait out a minute — and tears the runtime down, with the reaper task
    /// polled by then or never polled at all. Returns the background
    /// process's pid.
    ///
    /// That process outlives `ChildGuard`'s SIGTERM to the tree and is
    /// re-parented once the root is killed, so only a kill of the whole group
    /// ends it.
    #[cfg(unix)]
    fn tear_down_a_runtime_around_a_child(poll_reaper: bool) -> String {
        let dir = tempfile::tempdir().expect("temp dir");
        let pid_file = dir.path().join("background.pid");
        let script = format!(
            "trap '' TERM; sleep 30 & echo $! > '{}'; while :; do sleep 1; done",
            pid_file.display()
        );
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(async {
            let child = spawn(
                &sh(&script),
                ShutdownPolicy::close_stdin_then_kill(Duration::from_secs(60)),
            )
            .expect("spawn");
            for _ in 0..250 {
                if std::fs::read_to_string(&pid_file).is_ok_and(|pid| pid.ends_with('\n')) {
                    break;
                }
                if poll_reaper {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                } else {
                    // Blocks the runtime's only thread, so the reaper task
                    // never gets its first poll.
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            drop(child);
        });
        drop(rt);
        let pid = std::fs::read_to_string(&pid_file)
            .expect("the background pid")
            .trim()
            .to_string();
        assert!(!pid.is_empty());
        pid
    }

    #[cfg(unix)]
    fn gone_within_5_s(pid: &str) -> bool {
        for _ in 0..250 {
            let alive = std::process::Command::new("kill")
                .args(["-0", pid])
                .stderr(std::process::Stdio::null())
                .status()
                .expect("run kill -0")
                .success();
            if !alive {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[cfg(unix)]
    #[test]
    fn a_reaper_torn_down_with_its_runtime_still_kills_the_group() {
        let background = tear_down_a_runtime_around_a_child(true);
        assert!(
            gone_within_5_s(&background),
            "a group member outlived the runtime"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_reaper_never_polled_still_kills_the_group() {
        let background = tear_down_a_runtime_around_a_child(false);
        assert!(
            gone_within_5_s(&background),
            "a group member outlived the runtime"
        );
    }

    /// `kill` ends the whole group at once, grandchildren included.
    #[cfg(unix)]
    #[tokio::test]
    async fn kill_ends_the_whole_group() {
        use std::os::unix::process::ExitStatusExt;
        use tokio::io::AsyncBufReadExt;

        let mut child = spawn(
            &sh("sleep 30 & echo $!; wait"),
            ShutdownPolicy::close_stdin_then_kill(Duration::from_secs(10)),
        )
        .expect("spawn");
        let mut stdout = tokio::io::BufReader::new(child.stdout.take().expect("stdout"));
        let mut grandchild = String::new();
        stdout.read_line(&mut grandchild).await.expect("read stdout");
        let grandchild = grandchild.trim().to_string();
        assert!(!grandchild.is_empty());

        child.kill().expect("kill");
        let status = child.exit_status().await.expect("reaped");
        assert_eq!(status.signal(), Some(libc::SIGKILL));

        let mut gone = false;
        for _ in 0..250 {
            let alive = std::process::Command::new("kill")
                .args(["-0", &grandchild])
                .stderr(std::process::Stdio::null())
                .status()
                .expect("run kill -0")
                .success();
            if !alive {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(gone, "the grandchild outlived its group's kill");
    }

    /// The stderr hook is where a session's `StderrTail` is fed from; the
    /// capture keeps the text for the exit report.
    #[cfg(unix)]
    #[tokio::test]
    async fn stderr_lines_reach_the_hook_and_the_capture() {
        use crate::acp::stderr_tail::StderrTail;

        let tail = Arc::new(StderrTail::new());
        let mut child = spawn(
            &sh("echo one >&2; echo two >&2"),
            ShutdownPolicy::close_stdin_then_kill(Duration::from_secs(1)),
        )
        .expect("spawn");
        let hook_tail = Arc::clone(&tail);
        let capture = pump_stderr(
            child.stderr.take().expect("stderr"),
            Some(Arc::new(move |line: &str| hook_tail.push(line))),
        );
        assert!(child.exit_status().await.expect("reaped").success());
        assert_eq!(capture.await.expect("captured"), "one\ntwo");
        assert_eq!(tail.tail_since(0, 10, 4096).lines, vec!["one", "two"]);
    }
}
