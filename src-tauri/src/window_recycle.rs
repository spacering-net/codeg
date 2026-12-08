//! Reload the main window's renderer after it has been left hidden long enough.
//!
//! A long-lived WebView2 renderer accumulates memory that no amount of JS
//! garbage collection returns. Measured on this app under a heavy working
//! session: a freshly loaded renderer sits at ~190-240 MB with a live JS heap of
//! ~40 MB, and after hours of streaming long transcripts the same renderer's
//! working set reaches 900-1140 MB. `HeapProfiler.collectGarbage` plus a
//! critical `Memory.simulatePressureNotification` releases only ~39 MB of that,
//! so the remainder is Blink/partitionAlloc retention rather than garbage, and
//! the renderer is by far the largest single process in the app's tree.
//!
//! Tauri exposes no per-view "trim" call, so the only reliable way to give that
//! memory back is to reload the page and let the frontend re-hydrate from the
//! backend — which it already does on any browser refresh (connections are
//! keyed by session id and re-attach to the live agent state, and composer
//! drafts are persisted as the person types).
//!
//! Guards, because the person must never watch the app blink:
//! * only while the window is hidden (minimized, or not visible at all) — never
//!   in front of the person;
//! * only after it has been hidden continuously for the threshold, so glancing
//!   away or alt-tabbing does not count;
//! * never while any connection has a turn in flight
//!   ([`ConnectionManager::busy_connections`]), so a background agent that is
//!   mid-answer keeps the renderer it is streaming into;
//! * the hidden clock restarts after a reload, and a reload clears the
//!   re-arm flag, so this fires **once per hidden period** — the next reload
//!   waits until the window has been visible again (memory only grows while
//!   the app is being used, so a second reload of an untouched hidden window
//!   would buy nothing).

use std::time::Duration;

use tauri::Manager;

use crate::acp::manager::ConnectionManager;

/// Minutes a window must stay hidden before its renderer is reloaded. Override
/// with `CODEG_RENDERER_RECYCLE_MIN`; `0` disables the recycler entirely.
pub const DEFAULT_RECYCLE_AFTER_MIN: u64 = 15;
/// How often the recycler looks at the window. Cheap: one visibility query plus
/// a short lock on the connections map.
pub const RECYCLE_INTERVAL_SECS: u64 = 60;

/// Read the hidden-for threshold from `CODEG_RENDERER_RECYCLE_MIN`, falling
/// back to [`DEFAULT_RECYCLE_AFTER_MIN`]. `0` disables (returns `None`); an
/// unparseable value is treated as "use the default" so a typo cannot silently
/// turn the recycler off.
pub fn recycle_after_from_env() -> Option<Duration> {
    let minutes = match std::env::var("CODEG_RENDERER_RECYCLE_MIN") {
        Ok(raw) => raw.parse::<u64>().unwrap_or(DEFAULT_RECYCLE_AFTER_MIN),
        Err(_) => DEFAULT_RECYCLE_AFTER_MIN,
    };
    if minutes == 0 {
        return None;
    }
    Some(Duration::from_secs(minutes * 60))
}

/// Whether the renderer should be reloaded now.
///
/// Split out from the task so the policy is readable and testable without a
/// window or a runtime: hidden long enough, and nothing running that a reload
/// would interrupt.
pub fn should_recycle(hidden_for: Duration, threshold: Duration, busy_connections: usize) -> bool {
    busy_connections == 0 && hidden_for >= threshold
}

/// Long-running task that reloads the main window's renderer once it has been
/// hidden for `threshold`. Spawned from the Tauri `setup` hook; never exits on
/// its own (process exit cleans up).
pub async fn window_recycle_task(
    app: tauri::AppHandle,
    manager: ConnectionManager,
    threshold: Duration,
    interval: Duration,
) {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // First `tick()` returns immediately; skip it so the clock starts settled.
    ticker.tick().await;
    let mut hidden_since: Option<std::time::Instant> = None;
    // Cleared when the window becomes visible again: one reload per hidden
    // period, because nothing accumulates while it is hidden.
    let mut recycled_this_period = false;
    loop {
        ticker.tick().await;
        let Some(window) = app.get_webview_window("main") else {
            hidden_since = None;
            recycled_this_period = false;
            continue;
        };
        let hidden = window.is_minimized().unwrap_or(false) || !window.is_visible().unwrap_or(true);
        if !hidden {
            hidden_since = None;
            recycled_this_period = false;
            continue;
        }
        if recycled_this_period {
            continue;
        }
        let since = *hidden_since.get_or_insert_with(std::time::Instant::now);
        let hidden_for = since.elapsed();
        if !should_recycle(hidden_for, threshold, manager.busy_connections().await) {
            continue;
        }
        match window.reload() {
            Ok(()) => {
                recycled_this_period = true;
                tracing::info!(
                    "[RECYCLE] reloaded hidden renderer after {}s hidden to release its accumulated memory",
                    hidden_for.as_secs()
                );
            }
            // Keep the clock running: a failed reload is retried on the next
            // tick rather than waiting out the whole threshold again.
            Err(err) => tracing::warn!("[RECYCLE] renderer reload failed: {err}"),
        }
        hidden_since = Some(std::time::Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recycles_only_when_hidden_long_enough_and_idle() {
        let threshold = Duration::from_secs(15 * 60);
        // Hidden, but only just: a glance away is not a reason to reload.
        assert!(!should_recycle(Duration::from_secs(60), threshold, 0));
        // Hidden long enough with nothing running.
        assert!(should_recycle(Duration::from_secs(15 * 60), threshold, 0));
        assert!(should_recycle(Duration::from_secs(16 * 60), threshold, 0));
        // Hidden long enough, but an agent is mid-turn.
        assert!(!should_recycle(Duration::from_secs(60 * 60), threshold, 1));
    }

    /// Env assertions run in one test: cargo runs tests in parallel and they
    /// share the process environment.
    #[test]
    fn recycle_after_env_parsing() {
        std::env::set_var("CODEG_RENDERER_RECYCLE_MIN", "0");
        assert!(recycle_after_from_env().is_none());

        std::env::set_var("CODEG_RENDERER_RECYCLE_MIN", "not-a-number");
        assert_eq!(
            recycle_after_from_env().unwrap().as_secs(),
            DEFAULT_RECYCLE_AFTER_MIN * 60
        );

        std::env::set_var("CODEG_RENDERER_RECYCLE_MIN", "5");
        assert_eq!(recycle_after_from_env().unwrap().as_secs(), 5 * 60);

        std::env::remove_var("CODEG_RENDERER_RECYCLE_MIN");
        assert_eq!(
            recycle_after_from_env().unwrap().as_secs(),
            DEFAULT_RECYCLE_AFTER_MIN * 60
        );
    }
}
