//! Runtime self-knowledge for the in-place updater: where our own
//! executable lives, whether we run under our supervisor, and how the
//! restart will be carried out.
//!
//! All of this is server/CLI-only — the desktop (Tauri) build never
//! reaches this module; it self-updates through `tauri-plugin-updater`.

use std::path::PathBuf;
use std::sync::OnceLock;

/// Exit code the worker uses to ask the supervisor for an upgrade restart.
/// Distinct from a crash so the supervisor can apply the configured
/// relaunch delay deterministically. `86` is otherwise unused by us.
pub const EXIT_RESTART: i32 = 86;

/// Set to `1` by the supervisor on the worker it spawns.
pub const ENV_SUPERVISED: &str = "CODEG_SUPERVISED";
/// Relaunch delay (milliseconds) the supervisor waits before respawning a
/// worker that exited with [`EXIT_RESTART`]. The worker reports the same
/// value to the frontend so its countdown matches reality.
pub const ENV_RESTART_DELAY_MS: &str = "CODEG_RESTART_DELAY_MS";
/// Deployment marker baked into the Docker image (`docker`). Only used for
/// user-facing messaging ("permanent across recreation needs a pull").
pub const ENV_RUNTIME: &str = "CODEG_RUNTIME";

/// Default relaunch delay when `CODEG_RESTART_DELAY_MS` is unset.
pub const DEFAULT_RESTART_DELAY_MS: u64 = 2000;

/// Grace window (seconds) the supervisor gives a freshly-upgraded worker to
/// prove it can stay up. A worker spawned *after* an upgrade that exits
/// abnormally within this window is treated as a failed boot and auto-rolled
/// back to the previous version; a crash after it has run longer is treated
/// as an ordinary runtime fault and propagated (the new version had already
/// demonstrated it can start).
pub const ENV_UPGRADE_TRIAL_SECS: &str = "CODEG_UPGRADE_TRIAL_SECS";

/// Default trial window when `CODEG_UPGRADE_TRIAL_SECS` is unset. A binary
/// that cannot boot fails near-instantly; this is generous enough to never
/// misfire on a server that is genuinely (if slowly) coming up.
pub const DEFAULT_UPGRADE_TRIAL_SECS: u64 = 30;

/// Set by the Windows re-exec path on the process it spawns: the pid of the
/// server being replaced. Windows has no atomic `exec`, so the new process can
/// reach its port bind while the old one still holds it; binding waits for this
/// pid to exit instead of losing the race (see [`wait_for_predecessor_exit`]).
/// Unix re-exec replaces the image in place and never sets it.
pub const ENV_REEXEC_PREDECESSOR_PID: &str = "CODEG_REEXEC_PREDECESSOR_PID";

/// The predecessor pid, when the environment names a valid pid that is not
/// this process (a stale value must not make the server wait for itself).
pub fn predecessor_pid() -> Option<u32> {
    std::env::var(ENV_REEXEC_PREDECESSOR_PID)
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid != std::process::id())
}

/// Wait (bounded by `budget`) for a re-exec predecessor to exit before the
/// server binds its port. Returns immediately everywhere the wait is not
/// needed — Unix (exec replaced the process, so the port is already ours), a
/// missing or bogus pid, or a process that already exited. On a wait that hits
/// the budget the caller binds anyway: the port is then taken by something
/// else, and the plain bind error says so.
pub fn wait_for_predecessor_exit(budget: std::time::Duration) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
        use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
        let Some(pid) = predecessor_pid() else { return };
        // SAFETY: OpenProcess only looks up a process; a null handle means the
        // pid is gone or not ours to wait on, and the bind is the arbiter.
        let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            return;
        }
        // `u32::MAX` would be `INFINITE`: the wait stays bounded.
        let ms = budget.as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32;
        // SAFETY: `handle` is a live handle owned here; one blocking wait.
        unsafe { WaitForSingleObject(handle, ms) };
        unsafe { CloseHandle(handle) };
    }
    #[cfg(not(windows))]
    {
        let _ = budget;
    }
}

/// How the running server applies an in-place update + restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateCapability {
    /// Worker runs under our supervisor (PID 1 in Docker). Upgrade = swap
    /// files on disk, then `exit(EXIT_RESTART)`; the supervisor relaunches.
    Supervised,
    /// Standalone, no supervisor. Upgrade = swap files, then re-exec self.
    Reexec,
}

/// True when this process was spawned by our `--supervise` parent.
pub fn is_supervised() -> bool {
    std::env::var(ENV_SUPERVISED)
        .map(|v| v == "1")
        .unwrap_or(false)
}

pub fn capability() -> UpdateCapability {
    if is_supervised() {
        UpdateCapability::Supervised
    } else {
        UpdateCapability::Reexec
    }
}

/// Best-effort container detection. Explicit env marker first (we set it in
/// the image), then the `/.dockerenv` sentinel as a fallback.
pub fn is_docker() -> bool {
    if std::env::var(ENV_RUNTIME)
        .map(|v| v.eq_ignore_ascii_case("docker"))
        .unwrap_or(false)
    {
        return true;
    }
    std::path::Path::new("/.dockerenv").exists()
}

/// `"docker"` or `"standalone"` — only drives frontend messaging.
pub fn runtime_label() -> &'static str {
    if is_docker() {
        "docker"
    } else {
        "standalone"
    }
}

/// Relaunch delay in milliseconds, read from the environment with a sane
/// default. Clamped to a minimum so the frontend countdown never lands on
/// zero and starts polling before the process is even gone.
pub fn restart_delay_ms() -> u64 {
    std::env::var(ENV_RESTART_DELAY_MS)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_RESTART_DELAY_MS)
        .max(200)
}

/// Upgrade trial window in seconds, read from the environment with a sane
/// default. See [`ENV_UPGRADE_TRIAL_SECS`].
pub fn upgrade_trial_secs() -> u64 {
    std::env::var(ENV_UPGRADE_TRIAL_SECS)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_UPGRADE_TRIAL_SECS)
        .max(1)
}

/// Absolute path of our own executable, captured once at startup so it
/// survives the in-place swap (after which `current_exe()` may resolve to a
/// `" (deleted)"` path on Linux). [`prime_self_exe`] must be called before
/// the first update swaps the binary.
static SELF_EXE: OnceLock<PathBuf> = OnceLock::new();

/// Capture and cache the executable path. Call once, early in `main`,
/// before any thread or update can rename the binary.
pub fn prime_self_exe() {
    let _ = self_exe();
}

pub fn self_exe() -> PathBuf {
    SELF_EXE
        .get_or_init(|| {
            std::env::current_exe().unwrap_or_else(|_| {
                // Last-resort fallback: resolve via PATH at exec time.
                PathBuf::from(if cfg!(windows) {
                    "codeg-server.exe"
                } else {
                    "codeg-server"
                })
            })
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn predecessor_pid_reads_a_usable_pid() {
        temp_env::with_var(ENV_REEXEC_PREDECESSOR_PID, Some(" 4242 "), || {
            assert_eq!(predecessor_pid(), Some(4242));
        });
        temp_env::with_var(ENV_REEXEC_PREDECESSOR_PID, Some("not-a-pid"), || {
            assert_eq!(predecessor_pid(), None);
        });
        temp_env::with_var(ENV_REEXEC_PREDECESSOR_PID, Some("0"), || {
            assert_eq!(predecessor_pid(), Some(0));
        });
        // A stale value naming this very process must not make it wait.
        temp_env::with_var(
            ENV_REEXEC_PREDECESSOR_PID,
            Some(std::process::id().to_string()),
            || {
                assert_eq!(predecessor_pid(), None);
            },
        );
    }

    #[test]
    fn waiting_for_an_absent_predecessor_returns_at_once() {
        // A pid that surely does not exist (reserved low + huge), and no env
        // at all: both must fall through without spending the budget.
        temp_env::with_var(ENV_REEXEC_PREDECESSOR_PID, Some("4294967295"), || {
            let start = std::time::Instant::now();
            wait_for_predecessor_exit(std::time::Duration::from_secs(30));
            assert!(start.elapsed() < std::time::Duration::from_secs(5));
        });
        temp_env::with_var(ENV_REEXEC_PREDECESSOR_PID, None::<String>, || {
            wait_for_predecessor_exit(std::time::Duration::from_secs(30));
        });
    }
}
