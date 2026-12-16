//! Removes the relay devices that stayed away for 90 days' worth of hours
//! this computer ran with relay access on. Only those hours count, so a
//! computer that was off for months does not drop every device when it comes
//! back. The counter lives in the database (`relay_device.inactive_hours`):
//! several runtimes sharing a data directory count an hour once, and a
//! device's connection, recorded by any of them, zeroes it.
//!
//! A connection is recorded when it opens; the tunnels that stay open are
//! marked as seen every ten minutes here, so a device connected for months
//! never looks inactive.

use std::sync::Weak;
use std::time::Duration;

use tokio::time::MissedTickBehavior;

use super::RelayRuntime;
use crate::db::service::relay_service;

/// How often the devices with a ready tunnel are marked as seen; well
/// within the hour after which a device not seen counts as away.
const TICK: Duration = Duration::from_secs(10 * 60);

const SECS_PER_HOUR: i64 = 3600;

/// Starts the cleanup task. It ends once the runtime is gone.
pub(super) fn spawn(runtime: Weak<RelayRuntime>) {
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(TICK);
        // After a sleep, one tick rather than a burst of the missed ones:
        // hours the computer slept are not made up.
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // The hour last scanned by this task. The database counts an hour
        // once anyway; this only saves the statements on the other ticks.
        let mut scanned_hour: Option<i64> = None;
        loop {
            ticks.tick().await;
            let Some(runtime) = runtime.upgrade() else {
                return;
            };
            touch_live_devices(&runtime).await;
            // An hour counts when relay access was on at some point in it,
            // so the first tick that finds it on scans the hour.
            let hour = chrono::Utc::now().timestamp().div_euclid(SECS_PER_HOUR);
            let due = scanned_hour != Some(hour) && runtime.relay_enabled();
            if due && scan(&runtime, hour).await {
                scanned_hour = Some(hour);
            }
        }
    });
}

async fn touch_live_devices(runtime: &RelayRuntime) {
    let ids = runtime.live_device_ids();
    if ids.is_empty() {
        return;
    }
    if let Err(error) = relay_service::touch_relay_devices(&runtime.deps.db, &ids).await {
        tracing::warn!(target: "codeg_lib::relay", "[RELAY] live devices not marked as seen: {error}");
    }
}

/// Counts `hour` for the devices away and removes those due. `false` when a
/// step failed, so the next tick scans the hour again (counting it again is
/// a no-op).
async fn scan(runtime: &RelayRuntime, hour: i64) -> bool {
    let db = &runtime.deps.db;
    if let Err(error) = relay_service::count_inactive_relay_devices(db, hour).await {
        tracing::warn!(target: "codeg_lib::relay", "[RELAY] inactive devices not counted: {error}");
        return false;
    }
    let ids = match relay_service::stale_relay_device_ids(db).await {
        Ok(ids) => ids,
        Err(error) => {
            tracing::warn!(target: "codeg_lib::relay", "[RELAY] stale devices unreadable: {error}");
            return false;
        }
    };
    let mut ok = true;
    for id in ids {
        // The delete checks again that the device is still due: one that
        // reconnected since it was selected stays, and nothing follows.
        match relay_service::delete_stale_relay_device(db, id).await {
            Ok(true) => {
                tracing::info!(target: "codeg_lib::relay", "[RELAY] device {id} removed: unused for 90 days");
                runtime.device_removed(id).await;
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(target: "codeg_lib::relay", "[RELAY] stale device {id} not removed: {error}");
                ok = false;
            }
        }
    }
    ok
}
