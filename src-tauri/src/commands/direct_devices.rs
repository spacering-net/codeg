//! Direct-access devices (`direct_devices_*`): the browsers that reach the
//! web service directly, each with a token of its own. The `_core`
//! functions serve both the Tauri commands below (the desktop app itself)
//! and the web routes (`web::handlers::direct_devices`), which a request
//! that came in through a relay never reaches (`web::relay_guard`).
//!
//! The shared access token only adds devices: a browser holding it exchanges
//! it for a device token right away. Listing and removing are open to a
//! device too, so a phone can tidy up; removing every device while holding
//! one removes that one as well.

#[cfg(feature = "tauri-runtime")]
use tauri::State;

use sea_orm::DatabaseConnection;
use serde::Serialize;

use crate::app_error::AppCommandError;
use crate::db::service::direct_device_service::{self, NewDirectDevice, DIRECT_DEVICES_MAX};
#[cfg(feature = "tauri-runtime")]
use crate::db::AppDatabase;
use crate::web::auth::{AuthKind, SHARED_TOKEN_REQUIRED_DETAIL};
use crate::web::direct_devices::{new_device_token, token_hash, DirectDevices};
use crate::web::relay_guard::RELAY_FORBIDDEN_DETAIL;

/// The detail of the 409 when [`DIRECT_DEVICES_MAX`] devices are there.
pub const DIRECT_DEVICES_FULL_DETAIL: &str = "direct_devices_full";
/// Names longer than this are cut.
const MAX_NAME_CHARS: usize = 64;
/// User agents longer than this are cut.
const MAX_USER_AGENT_CHARS: usize = 512;
/// The name of a browser that sent none.
const DEFAULT_NAME: &str = "Browser";

/// One direct-access device as the settings page lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectDevice {
    pub id: i32,
    pub name: String,
    pub user_agent: String,
    /// Unix ms.
    pub created_at: i64,
    /// Unix ms; none if never since registering.
    pub last_seen_at: Option<i64>,
    /// An event socket of the device is open in this process.
    pub online: bool,
    /// The device making the request.
    pub current: bool,
}

/// What registering hands the browser: its token, shown this once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredDirectDevice {
    pub id: i32,
    pub token: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemovedAllDirectDevices {
    /// The caller was one of the devices removed: it has to enter the
    /// access token again.
    pub removed_self: bool,
}

/// Control characters dropped, cut to `max` characters, trimmed.
fn label(text: &str, max: usize, fallback: &str) -> String {
    let cleaned: String = text.chars().filter(|c| !c.is_control()).take(max).collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned.to_string()
    }
}

/// The relay guard refuses these routes first; this keeps it so should a
/// relayed caller ever get here another way.
fn refuse_relay(caller: AuthKind) -> Result<(), AppCommandError> {
    if caller == AuthKind::RelayInternal {
        return Err(
            AppCommandError::permission_denied("Not available through a relay")
                .with_detail(RELAY_FORBIDDEN_DETAIL),
        );
    }
    Ok(())
}

// ─── Shared ─────────────────────────────────────────────────────────────

pub async fn direct_devices_list_core(
    db: &DatabaseConnection,
    registry: &DirectDevices,
    caller: AuthKind,
) -> Result<Vec<DirectDevice>, AppCommandError> {
    refuse_relay(caller)?;
    let devices = direct_device_service::list_direct_devices(db).await?;
    Ok(devices
        .into_iter()
        .map(|device| DirectDevice {
            online: registry.is_online(device.id),
            current: caller.device_id() == Some(device.id),
            id: device.id,
            name: device.name,
            user_agent: device.user_agent,
            created_at: device.created_at.timestamp_millis(),
            last_seen_at: device.last_seen_at.map(|at| at.timestamp_millis()),
        })
        .collect())
}

/// Adds a device for a browser holding the shared access token, and hands
/// it the device's token. Only the shared token may: a device adding more
/// devices would keep a way in after its own removal.
pub async fn direct_devices_register_core(
    db: &DatabaseConnection,
    registry: &DirectDevices,
    caller: AuthKind,
    name: Option<&str>,
    user_agent: &str,
) -> Result<RegisteredDirectDevice, AppCommandError> {
    if caller != AuthKind::SharedToken {
        return Err(AppCommandError::permission_denied(
            "Only the access token can add a direct-access device",
        )
        .with_detail(SHARED_TOKEN_REQUIRED_DETAIL));
    }
    let name = label(name.unwrap_or_default(), MAX_NAME_CHARS, DEFAULT_NAME);
    let user_agent = label(user_agent, MAX_USER_AGENT_CHARS, "");

    let _registering = registry.registering().await;
    if direct_device_service::count_direct_devices(db).await? >= DIRECT_DEVICES_MAX {
        return Err(AppCommandError::already_exists(format!(
            "At most {DIRECT_DEVICES_MAX} direct-access devices; remove some first"
        ))
        .with_detail(DIRECT_DEVICES_FULL_DETAIL));
    }
    let token = new_device_token();
    let device = direct_device_service::insert_direct_device(
        db,
        NewDirectDevice {
            name,
            user_agent,
            token_hash: token_hash(&token),
        },
    )
    .await?;
    Ok(RegisteredDirectDevice {
        id: device.id,
        token,
    })
}

/// Removes a device and closes its sockets in this process (other processes
/// on the same data directory notice within about 30 s). Removing one that
/// is already gone is not an error: the cleanup or another window may have
/// been first.
pub async fn direct_devices_remove_core(
    db: &DatabaseConnection,
    registry: &DirectDevices,
    caller: AuthKind,
    id: i32,
) -> Result<(), AppCommandError> {
    refuse_relay(caller)?;
    direct_device_service::delete_direct_device(db, id).await?;
    registry.device_removed(id);
    Ok(())
}

pub async fn direct_devices_remove_all_core(
    db: &DatabaseConnection,
    registry: &DirectDevices,
    caller: AuthKind,
) -> Result<RemovedAllDirectDevices, AppCommandError> {
    refuse_relay(caller)?;
    let removed = direct_device_service::delete_all_direct_devices(db).await?;
    for id in &removed {
        registry.device_removed(*id);
    }
    Ok(RemovedAllDirectDevices {
        removed_self: caller.device_id().is_some_and(|id| removed.contains(&id)),
    })
}

// ─── Tauri commands (argument names as in api.ts) ───────────────────────

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn direct_devices_list(
    db: State<'_, AppDatabase>,
) -> Result<Vec<DirectDevice>, AppCommandError> {
    direct_devices_list_core(&db.conn, DirectDevices::global(), AuthKind::DesktopApp).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn direct_devices_remove(
    db: State<'_, AppDatabase>,
    id: i32,
) -> Result<(), AppCommandError> {
    direct_devices_remove_core(&db.conn, DirectDevices::global(), AuthKind::DesktopApp, id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn direct_devices_remove_all(
    db: State<'_, AppDatabase>,
) -> Result<RemovedAllDirectDevices, AppCommandError> {
    direct_devices_remove_all_core(&db.conn, DirectDevices::global(), AuthKind::DesktopApp).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_error::AppErrorCode;
    use crate::db::test_helpers::fresh_in_memory_db;

    async fn register(
        db: &DatabaseConnection,
        registry: &DirectDevices,
        name: &str,
    ) -> RegisteredDirectDevice {
        direct_devices_register_core(db, registry, AuthKind::SharedToken, Some(name), "UA")
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn only_the_shared_token_registers() {
        let db = fresh_in_memory_db().await;
        let registry = DirectDevices::new();
        let device = register(&db.conn, &registry, "Phone").await;
        assert!(crate::web::direct_devices::is_device_token(&device.token));
        assert_eq!(
            registry
                .authenticate(&db.conn, &device.token)
                .await
                .unwrap(),
            Some(device.id)
        );

        for caller in [
            AuthKind::DeviceToken(device.id),
            AuthKind::Proxy,
            AuthKind::RelayInternal,
            AuthKind::DesktopApp,
        ] {
            let err = direct_devices_register_core(&db.conn, &registry, caller, None, "UA")
                .await
                .unwrap_err();
            assert!(
                matches!(err.code, AppErrorCode::PermissionDenied),
                "{caller:?}"
            );
        }
    }

    #[tokio::test]
    async fn the_65th_device_is_refused_with_409() {
        let db = fresh_in_memory_db().await;
        let registry = DirectDevices::new();
        for n in 0..DIRECT_DEVICES_MAX {
            register(&db.conn, &registry, &format!("Device {n}")).await;
        }
        let err = direct_devices_register_core(
            &db.conn,
            &registry,
            AuthKind::SharedToken,
            Some("One more"),
            "UA",
        )
        .await
        .unwrap_err();
        assert!(matches!(err.code, AppErrorCode::AlreadyExists));
        assert_eq!(err.detail.as_deref(), Some(DIRECT_DEVICES_FULL_DETAIL));
    }

    #[tokio::test]
    async fn names_and_user_agents_are_cleaned() {
        let db = fresh_in_memory_db().await;
        let registry = DirectDevices::new();
        direct_devices_register_core(
            &db.conn,
            &registry,
            AuthKind::SharedToken,
            Some(" \u{7}  "),
            &"x".repeat(2000),
        )
        .await
        .unwrap();
        let long_name = "n".repeat(200);
        direct_devices_register_core(
            &db.conn,
            &registry,
            AuthKind::SharedToken,
            Some(&long_name),
            "UA",
        )
        .await
        .unwrap();
        let listed = direct_devices_list_core(&db.conn, &registry, AuthKind::DesktopApp)
            .await
            .unwrap();
        assert_eq!(listed[0].name, DEFAULT_NAME);
        assert_eq!(listed[0].user_agent.len(), MAX_USER_AGENT_CHARS);
        assert_eq!(listed[1].name.chars().count(), MAX_NAME_CHARS);
    }

    #[tokio::test]
    async fn the_list_marks_the_caller_and_the_connected() {
        let db = fresh_in_memory_db().await;
        let registry = DirectDevices::new();
        let phone = register(&db.conn, &registry, "Phone").await;
        let laptop = register(&db.conn, &registry, "Laptop").await;
        let _socket = registry.open_connection(laptop.id);

        let listed = direct_devices_list_core(&db.conn, &registry, AuthKind::DeviceToken(phone.id))
            .await
            .unwrap();
        assert_eq!(listed.len(), 2);
        let mine = listed.iter().find(|d| d.id == phone.id).unwrap();
        let other = listed.iter().find(|d| d.id == laptop.id).unwrap();
        assert!(mine.current && !mine.online);
        assert!(!other.current && other.online);
        assert_eq!(mine.name, "Phone");
        assert_eq!(mine.user_agent, "UA");
        assert!(mine.created_at > 0);

        let wire = serde_json::to_value(mine).unwrap();
        for key in [
            "id",
            "name",
            "userAgent",
            "createdAt",
            "lastSeenAt",
            "online",
            "current",
        ] {
            assert!(wire.get(key).is_some(), "{key} missing from {wire}");
        }

        let from_desktop = direct_devices_list_core(&db.conn, &registry, AuthKind::DesktopApp)
            .await
            .unwrap();
        assert!(from_desktop.iter().all(|d| !d.current));
    }

    #[tokio::test]
    async fn removing_revokes_the_token_and_closes_the_sockets() {
        let db = fresh_in_memory_db().await;
        let registry = DirectDevices::new();
        let phone = register(&db.conn, &registry, "Phone").await;
        let socket = registry.open_connection(phone.id);
        direct_devices_remove_core(&db.conn, &registry, AuthKind::DesktopApp, phone.id)
            .await
            .unwrap();
        assert!(socket.closed().is_cancelled());
        assert_eq!(
            registry.authenticate(&db.conn, &phone.token).await.unwrap(),
            None
        );
        // Already gone: still fine.
        direct_devices_remove_core(&db.conn, &registry, AuthKind::DesktopApp, phone.id)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn removing_all_says_whether_the_caller_went_too() {
        let db = fresh_in_memory_db().await;
        let registry = DirectDevices::new();
        let phone = register(&db.conn, &registry, "Phone").await;
        let laptop = register(&db.conn, &registry, "Laptop").await;
        let socket = registry.open_connection(laptop.id);

        let result =
            direct_devices_remove_all_core(&db.conn, &registry, AuthKind::DeviceToken(phone.id))
                .await
                .unwrap();
        assert!(result.removed_self);
        assert!(socket.closed().is_cancelled());
        for token in [&phone.token, &laptop.token] {
            assert_eq!(registry.authenticate(&db.conn, token).await.unwrap(), None);
        }
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            serde_json::json!({ "removedSelf": true })
        );

        register(&db.conn, &registry, "Tablet").await;
        let result = direct_devices_remove_all_core(&db.conn, &registry, AuthKind::SharedToken)
            .await
            .unwrap();
        assert!(!result.removed_self);
    }

    #[tokio::test]
    async fn a_relayed_caller_is_refused() {
        let db = fresh_in_memory_db().await;
        let registry = DirectDevices::new();
        let caller = AuthKind::RelayInternal;
        assert!(direct_devices_list_core(&db.conn, &registry, caller)
            .await
            .is_err());
        assert!(direct_devices_remove_core(&db.conn, &registry, caller, 1)
            .await
            .is_err());
        assert!(direct_devices_remove_all_core(&db.conn, &registry, caller)
            .await
            .is_err());
    }
}
