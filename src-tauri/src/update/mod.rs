//! In-place self-update for the standalone server / Docker runtime.
//!
//! Desktop (Tauri) builds never drive this — they update through
//! `tauri-plugin-updater`. Here the running worker downloads the signed
//! release bundle for its platform, verifies it, swaps `codeg-server` +
//! `codeg-mcp` + `web/` on disk (keeping `.bak`), and then restarts:
//!
//! - **Supervised** (our `--supervise` parent, PID 1 in Docker): the worker
//!   exits with [`runtime::EXIT_RESTART`] and the supervisor relaunches it
//!   after `CODEG_RESTART_DELAY_MS`.
//! - **Standalone** (no supervisor): the worker re-execs itself.

pub mod database;
pub mod install;
pub mod runtime;
pub mod speech;
pub mod state;
pub mod verify;
pub mod version;

use std::time::Duration;

pub use install::{InstallOutcome, UpdatePhase};
pub use runtime::{capability, restart_delay_ms, runtime_label, UpdateCapability};
pub use state::{new_handle as new_update_state_handle, AppUpdateState, AppUpdateStateHandle};

/// Schedule a restart that fires *after* the current HTTP response has had
/// time to flush, so the frontend receives its acknowledgement before the
/// socket drops. Returns immediately.
///
/// `hold` is the `system_op_lock` guard. It is kept alive until the process
/// exits, so a concurrent perform/rollback cannot slip into the window between
/// responding and exiting only to be killed mid-operation. `restart_now` never
/// returns, so the guard dies with the process — there is no path that leaks
/// the lock and wedges future operations.
///
/// Right before, the server's one shutdown path runs
/// (`extensions::runtime::process::shut_down_server`): CLI access stops, the
/// extensions get their budget, and every agent connection and terminal
/// ends. A re-exec keeps this process's children (they would be orphans
/// under the new image), and an exit for the supervisor runs no destructor.
pub fn schedule_restart(
    hold: tokio::sync::OwnedMutexGuard<()>,
    state: std::sync::Arc<crate::app_state::AppState>,
) {
    tokio::spawn(async move {
        // Give axum a moment to write the response body to the client.
        tokio::time::sleep(Duration::from_millis(400)).await;
        let _hold = hold;
        // Nothing new starts behind the shutdown (this also removes the
        // discovery file; the new image publishes its own).
        state.cli_access.stop().await;
        crate::extensions::runtime::process::shut_down_server(&state).await;
        restart_now();
    });
}

fn restart_now() -> ! {
    match runtime::capability() {
        UpdateCapability::Supervised => {
            tracing::info!("[update] exiting for supervisor relaunch");
            std::process::exit(runtime::EXIT_RESTART);
        }
        UpdateCapability::Reexec => reexec(),
    }
}

#[cfg(unix)]
fn reexec() -> ! {
    use std::os::unix::process::CommandExt;
    let exe = runtime::self_exe();
    let args: Vec<String> = std::env::args().skip(1).collect();
    tracing::info!("[update] re-exec {} {:?}", exe.display(), args);
    // `exec` only returns on failure (it replaces the process image). The
    // listening socket is marked CLOEXEC at bind time, so it closes here and
    // the new image rebinds cleanly.
    let err = std::process::Command::new(&exe).args(&args).exec();
    tracing::error!("[update] re-exec failed: {err}; exiting");
    std::process::exit(runtime::EXIT_RESTART);
}

#[cfg(windows)]
fn reexec() -> ! {
    let exe = runtime::self_exe();
    let args: Vec<String> = std::env::args().skip(1).collect();
    tracing::info!("[update] re-spawn {} {:?}", exe.display(), args);
    // The child waits for this pid before binding: on Windows the spawn
    // starts while the port is still ours (see `wait_for_predecessor_exit`).
    match std::process::Command::new(&exe)
        .args(&args)
        .env(
            runtime::ENV_REEXEC_PREDECESSOR_PID,
            std::process::id().to_string(),
        )
        .spawn()
    {
        Ok(_) => std::process::exit(0),
        Err(e) => {
            tracing::error!("[update] re-spawn failed: {e}");
            std::process::exit(runtime::EXIT_RESTART);
        }
    }
}
