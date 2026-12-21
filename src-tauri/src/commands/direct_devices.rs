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
//!
//! A device can also be added by scanning the "Add device" dialog's code
//! (`web::direct_pairing`): the Codeg app presents it at `POST
//! /api/direct/pair` ([`direct_pair_core`]) and is added once the person at
//! this computer allows it (`direct_devices_decide_approval`).

use std::net::IpAddr;

#[cfg(feature = "tauri-runtime")]
use tauri::State;

use sea_orm::DatabaseConnection;
use serde::Serialize;

use crate::app_error::{AppCommandError, AppErrorCode};
use crate::db::service::direct_device_service::{self, NewDirectDevice, DIRECT_DEVICES_MAX};
#[cfg(feature = "tauri-runtime")]
use crate::db::AppDatabase;
use crate::relay::runtime::RelayRuntime;
use crate::web::auth::{AuthKind, SHARED_TOKEN_REQUIRED_DETAIL};
use crate::web::device_groups;
use crate::web::direct_devices::{new_device_token, token_hash, DirectDevices};
use crate::web::direct_pairing::{
    CodeRejection, Decision, DirectApprovalRequest, DirectPairing, DirectPairingLease,
};
use crate::web::event_bridge::EventEmitter;
use crate::web::relay_guard::RELAY_FORBIDDEN_DETAIL;
use crate::web::shutdown::ShutdownSignal;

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
    /// The phone's device group: its relay device has the same one
    /// (`web::device_groups`). Null when it is the only one of its phone.
    pub group: Option<String>,
}

/// What registering hands the browser: its token, shown this once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredDirectDevice {
    pub id: i32,
    pub token: String,
    /// This computer's relay identity, when it has one: what lets the Codeg
    /// app tell that this computer is one it also reaches through a relay
    /// (`web::device_groups`). Filled in by the web routes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay_host_id: Option<String>,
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

/// Refuses a direct-access device's own token: only the shared token (or
/// the person at this computer) adds devices.
fn refuse_device(caller: AuthKind) -> Result<(), AppCommandError> {
    if caller.is_device() {
        return Err(AppCommandError::permission_denied(
            "Only the access token can add a direct-access device",
        )
        .with_detail(SHARED_TOKEN_REQUIRED_DETAIL));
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
            group: device.device_group,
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
    add_device(db, registry, name, user_agent, None).await
}

fn devices_full() -> AppCommandError {
    AppCommandError::already_exists(format!(
        "At most {DIRECT_DEVICES_MAX} direct-access devices; remove some first"
    ))
    .with_detail(DIRECT_DEVICES_FULL_DETAIL)
}

/// Adds a device and hands back its token: what registering with the shared
/// token, an allowed pairing and a phone adding its direct route
/// (`web::handlers::native_routes`, into its device `group`) all come to.
pub(crate) async fn add_device(
    db: &DatabaseConnection,
    registry: &DirectDevices,
    name: Option<&str>,
    user_agent: &str,
    group: Option<String>,
) -> Result<RegisteredDirectDevice, AppCommandError> {
    let name = label(name.unwrap_or_default(), MAX_NAME_CHARS, DEFAULT_NAME);
    let user_agent = label(user_agent, MAX_USER_AGENT_CHARS, "");

    let _registering = registry.registering().await;
    if direct_device_service::count_direct_devices(db).await? >= DIRECT_DEVICES_MAX {
        return Err(devices_full());
    }
    let token = new_device_token();
    let device = direct_device_service::insert_direct_device(
        db,
        NewDirectDevice {
            name,
            user_agent,
            token_hash: token_hash(&token),
            device_group: group,
        },
    )
    .await?;
    Ok(RegisteredDirectDevice {
        id: device.id,
        token,
        relay_host_id: None,
    })
}

/// Removes a device and closes its sockets in this process (other processes
/// on the same data directory notice within about 30 s), along with the
/// other ways in of its phone (its device group, `web::device_groups`):
/// `relay` ends the tunnels of those that came through a relay. Removing one
/// that is already gone is not an error: the cleanup or another window may
/// have been first.
pub async fn direct_devices_remove_core(
    db: &DatabaseConnection,
    registry: &DirectDevices,
    relay: Option<&RelayRuntime>,
    caller: AuthKind,
    id: i32,
) -> Result<(), AppCommandError> {
    refuse_relay(caller)?;
    // With the relay pairings handed to its phone: under the group lock, as
    // a pairing's final write (`RelayRuntime::admit_bound_device`).
    let _writing = device_groups::writing().await;
    let group = direct_device_service::get_direct_device(db, id)
        .await?
        .and_then(|device| device.device_group);
    match group {
        Some(group) => {
            device_groups::revoke_group(db, registry, relay, &group).await?;
        }
        None => {
            direct_device_service::delete_direct_device(db, id).await?;
            registry.device_removed(id);
        }
    }
    Ok(())
}

pub async fn direct_devices_remove_all_core(
    db: &DatabaseConnection,
    registry: &DirectDevices,
    relay: Option<&RelayRuntime>,
    caller: AuthKind,
) -> Result<RemovedAllDirectDevices, AppCommandError> {
    refuse_relay(caller)?;
    let _writing = device_groups::writing().await;
    // Their phones' relay devices go with them.
    let mut groups: Vec<String> = direct_device_service::list_direct_devices(db)
        .await?
        .into_iter()
        .filter_map(|device| device.device_group)
        .collect();
    groups.sort();
    groups.dedup();
    let mut removed = Vec::new();
    for group in &groups {
        removed.extend(device_groups::revoke_group(db, registry, relay, group).await?);
    }
    let rest = direct_device_service::delete_all_direct_devices(db).await?;
    for id in &rest {
        registry.device_removed(*id);
    }
    removed.extend(rest);
    Ok(RemovedAllDirectDevices {
        removed_self: caller.device_id().is_some_and(|id| removed.contains(&id)),
    })
}

// ─── Pairing by scanning a code ─────────────────────────────────────────

/// Holds pairing open for `holder` (one per open "Add device" dialog) or
/// renews its lease; `known` is the generation of the code the dialog shows.
/// See [`DirectPairing::start`].
pub fn direct_devices_pairing_start_core(
    pairing: &DirectPairing,
    emitter: &EventEmitter,
    caller: AuthKind,
    holder: &str,
    known: Option<u64>,
) -> Result<DirectPairingLease, AppCommandError> {
    refuse_relay(caller)?;
    // Its code lets a device in: a device does not add devices (else it
    // could also keep the code turning over and the approvals queue full).
    refuse_device(caller)?;
    pairing.set_emitter(emitter);
    pairing.start(holder, known, &crate::relay::host_name())
}

pub fn direct_devices_pairing_cancel_core(
    pairing: &DirectPairing,
    caller: AuthKind,
    holder: &str,
) -> Result<(), AppCommandError> {
    refuse_relay(caller)?;
    pairing.cancel(holder);
    Ok(())
}

pub fn direct_devices_list_approvals_core(
    pairing: &DirectPairing,
    caller: AuthKind,
) -> Result<Vec<DirectApprovalRequest>, AppCommandError> {
    refuse_relay(caller)?;
    Ok(pairing.list_approvals())
}

/// The person's answer to a device that scanned the code. Like registering,
/// only the shared token (or the person at this computer) may: a device
/// letting another one in would keep a way in after its own removal.
/// Allowing answers once the device is added: `direct_devices_full` when
/// there is no room for it, `not_found` when it no longer waits.
pub async fn direct_devices_decide_approval_core(
    pairing: &DirectPairing,
    emitter: &EventEmitter,
    caller: AuthKind,
    id: &str,
    allow: bool,
) -> Result<(), AppCommandError> {
    refuse_relay(caller)?;
    refuse_device(caller)?;
    pairing.set_emitter(emitter);
    pairing.decide(id, allow).await
}

/// How a pairing request ended without a device; each is an HTTP answer of
/// `POST /api/direct/pair` (`web::handlers::direct_devices`).
#[derive(Debug, thiserror::Error)]
pub enum DirectPairError {
    #[error("too many failed attempts")]
    RateLimited,
    #[error("unknown, used or expired pairing code")]
    Expired,
    #[error("no room for another direct-access device")]
    DevicesFull,
    #[error("denied")]
    Denied,
    #[error("not answered in time")]
    Timeout,
    #[error("direct access is off")]
    Off,
    #[error(transparent)]
    Failed(AppCommandError),
}

impl From<CodeRejection> for DirectPairError {
    fn from(rejection: CodeRejection) -> Self {
        match rejection {
            CodeRejection::RateLimited => Self::RateLimited,
            CodeRejection::Expired => Self::Expired,
        }
    }
}

impl From<AppCommandError> for DirectPairError {
    fn from(err: AppCommandError) -> Self {
        if matches!(err.code, AppErrorCode::AlreadyExists)
            && err.detail.as_deref() == Some(DIRECT_DEVICES_FULL_DETAIL)
        {
            Self::DevicesFull
        } else {
            Self::Failed(err)
        }
    }
}

/// What a device sends to pair.
pub struct PairRequest<'a> {
    /// Where the request came from, when known.
    pub client_ip: Option<IpAddr>,
    pub code: &'a str,
    /// What to call the device (`Codeg iOS`).
    pub name: Option<&'a str>,
    pub user_agent: &'a str,
}

/// A device presents a pairing `code` from `client_ip`: the code is spent,
/// the person at this computer is asked, and the request waits for the
/// answer (at most [`DirectPairing::approval_timeout`], five minutes, or
/// until the listener stops).
/// Allowed, the device is added as one registering with the shared token
/// would be. Dropping the returned future (the device hung up) withdraws the
/// question and adds nothing.
pub async fn direct_pair_core(
    db: &DatabaseConnection,
    registry: &DirectDevices,
    pairing: &DirectPairing,
    shutdown: &ShutdownSignal,
    request: PairRequest<'_>,
) -> Result<RegisteredDirectDevice, DirectPairError> {
    let PairRequest {
        client_ip,
        code,
        name,
        user_agent,
    } = request;
    if shutdown.is_triggered() {
        return Err(DirectPairError::Off);
    }
    let rate_key = client_ip.unwrap_or(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
    pairing.consume(rate_key, code)?;
    // Not worth the person's time when it could not be allowed anyway.
    if direct_device_service::count_direct_devices(db)
        .await
        .map_err(AppCommandError::from)?
        >= DIRECT_DEVICES_MAX
    {
        return Err(DirectPairError::DevicesFull);
    }
    let device_name = label(name.unwrap_or_default(), MAX_NAME_CHARS, DEFAULT_NAME);
    let user_agent = label(user_agent, MAX_USER_AGENT_CHARS, "");
    let (pending, decision) = pairing.raise(&device_name, &user_agent, client_ip);

    let Decision { allow, done } = tokio::select! {
        decision = decision => match decision {
            Ok(decision) => decision,
            // Dropped without an answer: only when the registry lets go of
            // every request, which it does not; read as a timeout.
            Err(_) => return Err(DirectPairError::Timeout),
        },
        _ = tokio::time::sleep(pairing.approval_timeout()) => return Err(DirectPairError::Timeout),
        _ = shutdown.wait() => return Err(DirectPairError::Off),
    };
    drop(pending);
    if !allow {
        let _ = done.send(Ok(()));
        tracing::info!("[WEB] direct access: \"{device_name}\" was denied");
        return Err(DirectPairError::Denied);
    }
    match add_device(db, registry, Some(&device_name), &user_agent, None).await {
        Ok(device) => {
            tracing::info!(
                "[WEB] direct access: added \"{device_name}\" (device {}) by pairing",
                device.id
            );
            let _ = done.send(Ok(()));
            Ok(device)
        }
        Err(err) => {
            let _ = done.send(Err(err.clone()));
            Err(err.into())
        }
    }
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
    direct_devices_remove_core(
        &db.conn,
        DirectDevices::global(),
        crate::relay::runtime().as_deref(),
        AuthKind::DesktopApp,
        id,
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn direct_devices_remove_all(
    db: State<'_, AppDatabase>,
) -> Result<RemovedAllDirectDevices, AppCommandError> {
    direct_devices_remove_all_core(
        &db.conn,
        DirectDevices::global(),
        crate::relay::runtime().as_deref(),
        AuthKind::DesktopApp,
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn direct_devices_pairing_start(
    app: tauri::AppHandle,
    holder: String,
    known: Option<u64>,
) -> Result<DirectPairingLease, AppCommandError> {
    direct_devices_pairing_start_core(
        DirectPairing::global(),
        &EventEmitter::from_app(&app),
        AuthKind::DesktopApp,
        &holder,
        known,
    )
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn direct_devices_pairing_cancel(holder: String) -> Result<(), AppCommandError> {
    direct_devices_pairing_cancel_core(DirectPairing::global(), AuthKind::DesktopApp, &holder)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn direct_devices_list_approvals() -> Result<Vec<DirectApprovalRequest>, AppCommandError>
{
    direct_devices_list_approvals_core(DirectPairing::global(), AuthKind::DesktopApp)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn direct_devices_decide_approval(
    app: tauri::AppHandle,
    id: String,
    allow: bool,
) -> Result<(), AppCommandError> {
    direct_devices_decide_approval_core(
        DirectPairing::global(),
        &EventEmitter::from_app(&app),
        AuthKind::DesktopApp,
        &id,
        allow,
    )
    .await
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
        direct_devices_remove_core(&db.conn, &registry, None, AuthKind::DesktopApp, phone.id)
            .await
            .unwrap();
        assert!(socket.closed().is_cancelled());
        assert_eq!(
            registry.authenticate(&db.conn, &phone.token).await.unwrap(),
            None
        );
        // Already gone: still fine.
        direct_devices_remove_core(&db.conn, &registry, None, AuthKind::DesktopApp, phone.id)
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

        let result = direct_devices_remove_all_core(
            &db.conn,
            &registry,
            None,
            AuthKind::DeviceToken(phone.id),
        )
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
        let result =
            direct_devices_remove_all_core(&db.conn, &registry, None, AuthKind::SharedToken)
                .await
                .unwrap();
        assert!(!result.removed_self);
    }

    async fn relay_device(db: &DatabaseConnection, name: &str, group: Option<&str>) -> i32 {
        use crate::db::service::relay_service::{insert_relay_device, NewRelayDevice};
        insert_relay_device(
            db,
            NewRelayDevice {
                name: name.into(),
                user_agent: "UA".into(),
                noise_pk: format!("pk-{name}"),
                tag: format!("tag-{name}"),
                token_hash: format!("hash-{name}"),
                device_group: group.map(str::to_string),
            },
        )
        .await
        .unwrap()
        .id
    }

    async fn relay_ids(db: &DatabaseConnection) -> Vec<i32> {
        crate::db::service::relay_service::list_relay_devices(db)
            .await
            .unwrap()
            .into_iter()
            .map(|device| device.id)
            .collect()
    }

    #[tokio::test]
    async fn removing_a_phone_s_direct_device_removes_its_relay_device_too() {
        let db = fresh_in_memory_db().await;
        let registry = DirectDevices::new();
        let phone = add_device(&db.conn, &registry, Some("Phone"), "UA", Some("g1".into()))
            .await
            .unwrap();
        let laptop = register(&db.conn, &registry, "Laptop").await;
        relay_device(&db.conn, "Phone", Some("g1")).await;
        let tablet_relay = relay_device(&db.conn, "Tablet", Some("g2")).await;

        let listed = direct_devices_list_core(&db.conn, &registry, AuthKind::DesktopApp)
            .await
            .unwrap();
        let mine = listed.iter().find(|d| d.id == phone.id).unwrap();
        assert_eq!(mine.group.as_deref(), Some("g1"));
        assert_eq!(serde_json::to_value(mine).unwrap()["group"], "g1");

        direct_devices_remove_core(&db.conn, &registry, None, AuthKind::DesktopApp, phone.id)
            .await
            .unwrap();
        assert_eq!(relay_ids(&db.conn).await, vec![tablet_relay]);
        let left = direct_devices_list_core(&db.conn, &registry, AuthKind::DesktopApp)
            .await
            .unwrap();
        assert_eq!(left.iter().map(|d| d.id).collect::<Vec<_>>(), [laptop.id]);
    }

    #[tokio::test]
    async fn removing_all_direct_devices_takes_their_phones_relay_devices() {
        let db = fresh_in_memory_db().await;
        let registry = DirectDevices::new();
        add_device(&db.conn, &registry, Some("Phone"), "UA", Some("g1".into()))
            .await
            .unwrap();
        relay_device(&db.conn, "Phone", Some("g1")).await;
        let alone = relay_device(&db.conn, "Tablet", None).await;
        direct_devices_remove_all_core(&db.conn, &registry, None, AuthKind::DesktopApp)
            .await
            .unwrap();
        assert_eq!(relay_ids(&db.conn).await, vec![alone]);
    }

    #[test]
    fn the_registration_answer_names_the_relay_identity_only_when_known() {
        let mut device = RegisteredDirectDevice {
            id: 3,
            token: "cdt_x".into(),
            relay_host_id: None,
        };
        assert_eq!(
            serde_json::to_value(&device).unwrap(),
            serde_json::json!({ "id": 3, "token": "cdt_x" })
        );
        device.relay_host_id = Some("host".into());
        assert_eq!(
            serde_json::to_value(&device).unwrap()["relayHostId"],
            "host"
        );
    }

    #[tokio::test]
    async fn a_relayed_caller_is_refused() {
        let db = fresh_in_memory_db().await;
        let registry = DirectDevices::new();
        let caller = AuthKind::RelayInternal;
        assert!(direct_devices_list_core(&db.conn, &registry, caller)
            .await
            .is_err());
        assert!(
            direct_devices_remove_core(&db.conn, &registry, None, caller, 1)
                .await
                .is_err()
        );
        assert!(
            direct_devices_remove_all_core(&db.conn, &registry, None, caller)
                .await
                .is_err()
        );
    }

    fn pair_request(code: &str) -> PairRequest<'_> {
        PairRequest {
            client_ip: Some("192.168.1.20".parse().unwrap()),
            code,
            name: Some("Codeg iOS"),
            user_agent: "CodegMobile/1.0",
        }
    }

    #[tokio::test]
    async fn a_pairing_dropped_while_waiting_is_withdrawn_and_adds_nothing() {
        let db = fresh_in_memory_db().await;
        let registry = DirectDevices::new();
        let pairing = DirectPairing::new();
        let shutdown = ShutdownSignal::new();
        let code = pairing
            .start("dialog", None, "studio")
            .unwrap()
            .code
            .unwrap();
        {
            let waiting = direct_pair_core(
                &db.conn,
                &registry,
                &pairing,
                &shutdown,
                pair_request(&code),
            );
            tokio::pin!(waiting);
            // Runs until it waits for the answer. The database work before
            // that runs on other threads, so wait by time, not by a count of
            // yields (a slow CI runner needs more of them).
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                assert!(futures::poll!(waiting.as_mut()).is_pending());
                if !pairing.list_approvals().is_empty() {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "the pairing never asked for approval"
                );
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            let listed = pairing.list_approvals();
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].client_ip, "192.168.1.20");
            assert_eq!(listed[0].device_name, "Codeg iOS");
        }
        // Dropped: the device hung up.
        assert!(pairing.list_approvals().is_empty());
        assert_eq!(
            direct_device_service::count_direct_devices(&db.conn)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn a_pairing_ends_when_direct_access_stops() {
        let db = fresh_in_memory_db().await;
        let registry = DirectDevices::new();
        let pairing = DirectPairing::new();
        let shutdown = ShutdownSignal::new();
        let code = pairing
            .start("dialog", None, "studio")
            .unwrap()
            .code
            .unwrap();
        let stop = async {
            while pairing.list_approvals().is_empty() {
                tokio::task::yield_now().await;
            }
            shutdown.trigger();
        };
        let (result, ()) = tokio::join!(
            direct_pair_core(
                &db.conn,
                &registry,
                &pairing,
                &shutdown,
                pair_request(&code)
            ),
            stop
        );
        assert!(matches!(result, Err(DirectPairError::Off)));
        assert!(pairing.list_approvals().is_empty());
        // Stopped: refused at once.
        let code = pairing
            .start("dialog", None, "studio")
            .unwrap()
            .code
            .unwrap();
        let result = direct_pair_core(
            &db.conn,
            &registry,
            &pairing,
            &shutdown,
            pair_request(&code),
        )
        .await;
        assert!(matches!(result, Err(DirectPairError::Off)));
    }

    #[tokio::test]
    async fn an_allowed_pairing_is_added_like_a_registration() {
        let db = fresh_in_memory_db().await;
        let registry = DirectDevices::new();
        let pairing = DirectPairing::new();
        let shutdown = ShutdownSignal::new();
        let code = pairing
            .start("dialog", None, "studio")
            .unwrap()
            .code
            .unwrap();
        let allow = async {
            let id = loop {
                if let Some(request) = pairing.list_approvals().into_iter().next() {
                    break request.id;
                }
                tokio::task::yield_now().await;
            };
            direct_devices_decide_approval_core(
                &pairing,
                &EventEmitter::Noop,
                AuthKind::DesktopApp,
                &id,
                true,
            )
            .await
        };
        let (paired, allowed) = tokio::join!(
            direct_pair_core(
                &db.conn,
                &registry,
                &pairing,
                &shutdown,
                pair_request(&code)
            ),
            allow
        );
        allowed.unwrap();
        let device = paired.unwrap();
        assert_eq!(
            registry
                .authenticate(&db.conn, &device.token)
                .await
                .unwrap(),
            Some(device.id)
        );
        let listed = direct_devices_list_core(&db.conn, &registry, AuthKind::DesktopApp)
            .await
            .unwrap();
        assert_eq!(listed[0].name, "Codeg iOS");
        assert_eq!(listed[0].user_agent, "CodegMobile/1.0");
    }

    #[tokio::test]
    async fn pairing_is_refused_to_a_relayed_caller() {
        let pairing = DirectPairing::new();
        let caller = AuthKind::RelayInternal;
        assert!(direct_devices_pairing_start_core(
            &pairing,
            &EventEmitter::Noop,
            caller,
            "dialog",
            None
        )
        .is_err());
        assert!(direct_devices_pairing_cancel_core(&pairing, caller, "dialog").is_err());
        assert!(direct_devices_list_approvals_core(&pairing, caller).is_err());
        assert!(direct_devices_decide_approval_core(
            &pairing,
            &EventEmitter::Noop,
            caller,
            "x",
            true
        )
        .await
        .is_err());
    }

    #[tokio::test]
    async fn a_device_cannot_hold_pairing_open() {
        let pairing = DirectPairing::new();
        let err = direct_devices_pairing_start_core(
            &pairing,
            &EventEmitter::Noop,
            AuthKind::DeviceToken(1),
            "dialog",
            None,
        )
        .unwrap_err();
        assert_eq!(err.detail.as_deref(), Some(SHARED_TOKEN_REQUIRED_DETAIL));
    }
}
