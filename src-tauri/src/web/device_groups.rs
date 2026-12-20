//! Device groups: the ways in of one phone. The Codeg app can reach a
//! computer directly (a `direct_device` with its `cdt_` token) and through a
//! relay (a `relay_device`); once it holds both, the two rows share a
//! `device_group` id. The device lists then show the phone once, and taking
//! any of its ways in away takes all of them: someone removing "the phone"
//! means the phone, not half of it.
//!
//! A phone gets its second way in through `POST /api/native/direct-route`
//! and `/api/native/relay-route` (`web::handlers::native_routes`), which put
//! the new device into the caller's group. The group id is random; it says
//! nothing about the phone.

use std::time::Duration;

use rand::RngCore;
use sea_orm::DatabaseConnection;

use crate::app_error::AppCommandError;
use crate::db::error::DbError;
use crate::db::service::{direct_device_service, relay_service};
use crate::relay::runtime::RelayRuntime;
use crate::web::direct_devices::DirectDevices;

/// For this long after the person at this computer let a device in, its
/// phone may add its other way in without being asked again: the scan they
/// just allowed is the same phone asking.
pub const FREE_ROUTE_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Held while a group is read and then written (a device joins one, one is
/// made, two are merged): two requests of one phone at once must not each
/// make a group of their own. Never held while the person is asked.
static WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn writing() -> tokio::sync::MutexGuard<'static, ()> {
    WRITES.lock().await
}

/// The phone of `group` was revoked: the relay pairings handed to it and
/// not used yet go with it.
pub fn drop_grants(relay: Option<&RelayRuntime>, group: &str) {
    if let Some(relay) = relay {
        relay.drop_group_grants(group);
    }
}

/// A fresh group id: 16 random bytes, base64url.
pub fn new_group_id() -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// The devices of one group, by kind.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Members {
    pub direct: Vec<i32>,
    pub relay: Vec<i32>,
}

pub async fn members(db: &DatabaseConnection, group: &str) -> Result<Members, DbError> {
    let direct = direct_device_service::direct_devices_in_group(db, group)
        .await?
        .into_iter()
        .map(|device| device.id)
        .collect();
    let relay = relay_service::relay_devices_in_group(db, group)
        .await?
        .into_iter()
        .map(|device| device.id)
        .collect();
    Ok(Members { direct, relay })
}

/// Removes these direct-access devices and closes their sockets in this
/// process. One already gone is no error.
pub async fn remove_direct(
    db: &DatabaseConnection,
    registry: &DirectDevices,
    ids: &[i32],
) -> Result<(), DbError> {
    for id in ids {
        direct_device_service::delete_direct_device(db, *id).await?;
        registry.device_removed(*id);
    }
    Ok(())
}

/// Removes these relay devices: through the relay runtime when there is one,
/// which also ends their tunnels; the rows alone otherwise (no tunnel can be
/// open without a runtime).
pub async fn remove_relay(
    db: &DatabaseConnection,
    relay: Option<&RelayRuntime>,
    ids: &[i32],
) -> Result<(), AppCommandError> {
    if ids.is_empty() {
        return Ok(());
    }
    match relay {
        Some(relay) => relay.remove_devices(ids).await,
        None => {
            for id in ids {
                relay_service::delete_relay_device(db, *id).await?;
            }
            Ok(())
        }
    }
}

/// The relay devices sharing a group with one of these direct-access
/// devices: what goes with them.
pub async fn relay_siblings(
    db: &DatabaseConnection,
    groups: &[String],
) -> Result<Vec<i32>, DbError> {
    let mut ids = Vec::new();
    for group in groups {
        for device in relay_service::relay_devices_in_group(db, group).await? {
            if !ids.contains(&device.id) {
                ids.push(device.id);
            }
        }
    }
    Ok(ids)
}

/// Whether a device let in at `created_at` is still within
/// [`FREE_ROUTE_WINDOW`] of it at `now`.
pub fn within_free_window(
    created_at: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let window = chrono::Duration::from_std(FREE_ROUTE_WINDOW).unwrap_or_default();
    created_at <= now && now - created_at <= window
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_ids_are_random_and_url_safe() {
        let a = new_group_id();
        let b = new_group_id();
        assert_ne!(a, b);
        assert_eq!(a.len(), 22);
        assert!(a
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    #[test]
    fn the_free_window_is_ten_minutes_after_the_approval() {
        let at = chrono::Utc::now();
        assert!(within_free_window(at, at));
        assert!(within_free_window(at, at + chrono::Duration::minutes(10)));
        assert!(!within_free_window(
            at,
            at + chrono::Duration::minutes(10) + chrono::Duration::seconds(1)
        ));
        // A clock gone backwards grants nothing.
        assert!(!within_free_window(at, at - chrono::Duration::seconds(5)));
    }
}
