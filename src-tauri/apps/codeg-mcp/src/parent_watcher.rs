//! Self-cleanup watchdog for `codeg-mcp`.
//!
//! On Windows, child processes don't die with their parent automatically.
//! On Unix the kernel closes the inherited pipe ends so `stdin` reads EOF
//! and the loop exits — usually. In both worlds a misbehaving intermediate
//! (agent CLI that hangs, parent codeg crash that orphans the agent) can
//! leave `codeg-mcp` running forever, holding open the binary file and a
//! companion connection that no one will ever read from.
//!
//! When the parent codeg / codeg-server passes `--parent-pid <pid>` on
//! the command line, `codeg-mcp` spawns this watchdog. It polls the OS
//! every couple of seconds and, the moment the parent PID stops existing,
//! tears down the process. Polling (vs. a kernel notification) keeps the
//! implementation tiny and identical across platforms; the 2 s tick is
//! invisible next to the other work `codeg-mcp` does.
//!
//! The check is intentionally not exposed as a long-lived handle — there
//! is no graceful "stop watching" path because the only outcome is
//! `process::exit`.
//!
//! Backward compatibility: the `--parent-pid` flag is optional. Older
//! parents that don't pass it get today's behavior (no watchdog).

use std::time::Duration;

/// Default polling cadence. Fast enough that a stale `codeg-mcp.exe`
/// releases its file handle well before a follow-up install retry, slow
/// enough that the poll cost is invisible.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Return `true` if a process with `pid` is currently alive (running, not
/// a zombie awaiting reap on Unix; not exited on Windows).
///
/// Best-effort: any unexpected OS error is treated as "alive" so a
/// permission glitch can't cause the watchdog to kill `codeg-mcp` while
/// the parent is in fact still running.
pub fn parent_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        unix_parent_alive(pid)
    }
    #[cfg(windows)]
    {
        windows_parent_alive(pid)
    }
}

#[cfg(unix)]
fn unix_parent_alive(pid: u32) -> bool {
    // `kill(pid, 0)` is the POSIX existence probe — no signal is sent, the
    // kernel just validates the target. Result == 0 means alive; ESRCH
    // means gone; EPERM means alive but inaccessible (treat as alive).
    if pid == 0 {
        return false;
    }
    let r = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if r == 0 {
        return true;
    }
    matches!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(e) if e == libc::EPERM
    )
}

/// Whether a failed `OpenProcess` still leaves the parent possibly running.
/// Only `ERROR_INVALID_PARAMETER` positively means "no such pid"; access-denied
/// and anything else mean the process may well be running and we simply cannot
/// see it (the same rule `scratch_dir::probe_pid` applies).
#[cfg(windows)]
fn open_failure_means_alive(code: u32) -> bool {
    use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;
    code != ERROR_INVALID_PARAMETER
}

/// Open `pid` for liveness queries. The error is the `GetLastError` code.
#[cfg(windows)]
fn windows_open_parent(pid: u32) -> Result<std::os::windows::io::OwnedHandle, u32> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    // PROCESS_QUERY_LIMITED_INFORMATION is the lightest right that still
    // works on Vista+ even for processes owned by other integrity levels;
    // it's enough for OpenProcess + GetExitCodeProcess.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return Err(unsafe { GetLastError() });
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle as _) })
}

#[cfg(windows)]
fn windows_handle_alive(handle: &std::os::windows::io::OwnedHandle) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::STILL_ACTIVE;
    use windows_sys::Win32::System::Threading::GetExitCodeProcess;

    let mut code: u32 = 0;
    let read_ok = unsafe { GetExitCodeProcess(handle.as_raw_handle() as _, &mut code as *mut u32) };
    // STILL_ACTIVE (259) is what Windows returns while a process is running.
    // A process that happened to exit with code 259 will be misreported as
    // alive for one extra poll — harmless for our purpose.
    read_ok != 0 && code == STILL_ACTIVE as u32
}

#[cfg(windows)]
fn windows_parent_alive(pid: u32) -> bool {
    windows_parent_alive_with(pid, windows_open_parent)
}

/// [`windows_parent_alive`] with the `OpenProcess` step injectable, so tests
/// can drive the open-failure branch.
#[cfg(windows)]
fn windows_parent_alive_with(
    pid: u32,
    open: impl FnOnce(u32) -> Result<std::os::windows::io::OwnedHandle, u32>,
) -> bool {
    if pid == 0 {
        return false;
    }
    match open(pid) {
        Ok(handle) => windows_handle_alive(&handle),
        Err(code) => open_failure_means_alive(code),
    }
}

/// Long-running task: poll `pid` until it no longer exists, then return.
/// The caller is expected to terminate the process at that point — this
/// function itself does not call `process::exit` so it stays testable.
///
/// On Windows the process handle is opened once and kept for the whole wait:
/// the OS never reuses a PID while a handle to the process is open, so a
/// recycled PID cannot make a dead parent look alive.
pub async fn wait_for_parent_exit(pid: u32, interval: Duration) {
    if pid == 0 {
        return;
    }
    #[cfg(windows)]
    let held = windows_open_parent(pid).ok();
    loop {
        #[cfg(windows)]
        let alive = match &held {
            Some(handle) => windows_handle_alive(handle),
            None => parent_alive(pid),
        };
        #[cfg(not(windows))]
        let alive = parent_alive(pid);
        if !alive {
            return;
        }
        tokio::time::sleep(interval).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn own_pid_is_alive() {
        assert!(parent_alive(std::process::id()));
    }

    #[test]
    fn pid_zero_is_dead() {
        // Treated as "not a valid target" on every platform we support.
        assert!(!parent_alive(0));
    }

    #[test]
    fn obviously_missing_pid_is_dead() {
        // A PID that almost certainly doesn't exist on a freshly booted
        // host. Windows reuses PIDs aggressively, so we pick something
        // way out of the usual range; if this ever flakes we can swap to
        // spawning a child and reaping it.
        assert!(!parent_alive(0x7FFF_FFF0));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn watcher_returns_immediately_for_dead_pid() {
        // start_paused keeps tokio time deterministic — if the watcher
        // wrongly slept here, the test would hang because nothing advances
        // time, surfacing the regression rather than passing by accident.
        wait_for_parent_exit(0, Duration::from_secs(60)).await;
    }

    #[cfg(windows)]
    #[test]
    fn access_denied_open_failure_counts_as_alive() {
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER};
        assert!(open_failure_means_alive(ERROR_ACCESS_DENIED));
        assert!(!open_failure_means_alive(ERROR_INVALID_PARAMETER));
        assert!(windows_parent_alive_with(1234, |_| Err(ERROR_ACCESS_DENIED)));
        assert!(!windows_parent_alive_with(1234, |_| Err(ERROR_INVALID_PARAMETER)));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn watcher_returns_once_the_parent_exits() {
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "ping -n 60 127.0.0.1 >NUL"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("spawn child");
        let pid = child.id();
        let watcher = tokio::spawn(wait_for_parent_exit(pid, Duration::from_millis(50)));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            !watcher.is_finished(),
            "watcher exited while the parent ran"
        );
        child.kill().expect("kill child");
        tokio::time::timeout(Duration::from_secs(10), watcher)
            .await
            .expect("watcher did not notice the exit")
            .unwrap();
        let _ = child.wait();
    }
}
