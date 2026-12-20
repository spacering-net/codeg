//! The launcher's commands. Only the launcher (the app's own origin) can
//! call them: no capability gives a computer's page any IPC.
//!
//! Adding a computer by its code (scanned, or a pasted link) takes two
//! steps, so the launcher can show something in between:
//!
//! 1. [`host_scan`] reads the code. A relay pairing link is connected right
//!    away and answers the verification code to compare with the computer's;
//!    a direct invitation answers the address it reached (plain `http://`
//!    needs the user's consent before step 2).
//! 2. [`host_pair`] waits until the user allows this phone on the computer,
//!    and keeps the computer.
//!
//! [`operation_cancel`] stops whichever of these, or [`host_open`], runs.

use std::time::Duration;

use codeg_mobile_core::direct::{self, DirectError};
use codeg_mobile_core::hosts::{DirectRoute, HostRecord, HostStoreError, RelayRoute};
use codeg_mobile_core::pair_link::{self, Scanned};
use codeg_mobile_core::relay::RelayConnection;
use codeg_mobile_core::secrets::{
    direct_token_key, host_keys, relay_credentials_key, SecretError,
};
use serde::Serialize;
use tauri::State;

use crate::state::{navigate, MobileState, PendingScan};

/// Removing a computer tells it to forget this phone, but waits no longer
/// than this: the computer may be off.
const UNREGISTER_TIMEOUT: Duration = Duration::from_secs(5);

/// What the launcher gets when a command fails: `code` picks the message,
/// `detail` goes under it.
#[derive(Debug, Clone, Serialize)]
pub struct CommandError {
    pub code: String,
    pub detail: String,
}

impl CommandError {
    pub fn new(code: &str, detail: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            detail: detail.into(),
        }
    }

    pub fn internal(detail: impl Into<String>) -> Self {
        Self::new("internal", detail)
    }

    pub fn storage(err: SecretError) -> Self {
        Self::new("storage", err.to_string())
    }
}

impl From<DirectError> for CommandError {
    fn from(err: DirectError) -> Self {
        Self::new(err.code(), err.to_string())
    }
}

impl From<codeg_relay_client::Error> for CommandError {
    fn from(err: codeg_relay_client::Error) -> Self {
        // A tunnel that ended under a request reads, to the user, like a
        // computer out of reach.
        let code = match err.code() {
            "tunnel_closed" | "stream_closed" => "unreachable",
            code => code,
        };
        Self::new(code, err.to_string())
    }
}

impl From<codeg_mobile_core::ops::Cancelled> for CommandError {
    fn from(_: codeg_mobile_core::ops::Cancelled) -> Self {
        Self::new("cancelled", "")
    }
}

impl From<pair_link::ScanError> for CommandError {
    fn from(err: pair_link::ScanError) -> Self {
        Self::new(err.code(), err.to_string())
    }
}

impl From<HostStoreError> for CommandError {
    fn from(err: HostStoreError) -> Self {
        let code = match err {
            HostStoreError::NotFound(_) => "not_found",
            HostStoreError::NoFreePort | HostStoreError::Io(_) => "storage",
        };
        Self::new(code, err.to_string())
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostView {
    pub id: String,
    pub name: String,
    /// `direct` or `relay`.
    pub route: &'static str,
    /// The direct address, for the list's second line.
    pub address: Option<String>,
    pub plaintext: bool,
    pub last_opened_at: Option<i64>,
    pub created_at: i64,
    pub host_version: Option<String>,
}

impl From<&HostRecord> for HostView {
    fn from(record: &HostRecord) -> Self {
        Self {
            id: record.id.clone(),
            name: record.name.clone(),
            route: if record.direct.is_some() {
                "direct"
            } else {
                "relay"
            },
            address: record.direct.as_ref().map(|d| d.base_url.clone()),
            plaintext: record
                .direct
                .as_ref()
                .is_some_and(DirectRoute::is_plaintext),
            last_opened_at: record.last_opened_at,
            created_at: record.created_at,
            host_version: record.host_version.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LauncherState {
    /// Most recently used first.
    pub hosts: Vec<HostView>,
    pub last_opened: Option<String>,
    pub version: String,
    pub platform: String,
}

#[tauri::command]
pub fn launcher_state(state: State<'_, MobileState>) -> LauncherState {
    // The launcher is on screen: no computer is.
    state.leave_active();
    state.with_hosts(|hosts| {
        let mut views: Vec<HostView> = hosts.hosts().iter().map(HostView::from).collect();
        views.sort_by_key(|h| {
            std::cmp::Reverse((h.last_opened_at.unwrap_or(0), h.created_at))
        });
        LauncherState {
            hosts: views,
            last_opened: hosts.last_opened().map(|h| h.id.clone()),
            version: env!("CARGO_PKG_VERSION").to_string(),
            platform: crate::platform().to_string(),
        }
    })
}

/// How this phone is listed among the computer's devices.
pub(crate) fn device_name() -> String {
    match crate::platform() {
        "ios" => "Codeg iOS".to_string(),
        "android" => "Codeg Android".to_string(),
        other => format!("Codeg mobile ({other})"),
    }
}

/// A name for a computer the user did not name: its address's host.
pub(crate) fn default_name(base: &str) -> String {
    url::Url::parse(base)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| "Codeg".to_string())
}

/// Keeps a computer reached directly (a new entry, or the one already at
/// that address, whose token is replaced; the computer is then told to
/// forget the device this phone was before). The token is stored first; on
/// failure the computer is told to forget the new device again.
pub(crate) async fn keep_direct(
    state: &MobileState,
    paired: direct::Paired,
    name: String,
) -> Result<HostRecord, CommandError> {
    let base = direct::base_string(&paired.base);
    let route = DirectRoute {
        base_url: base.clone(),
        device_id: paired.device_id,
    };
    let version = Some(paired.health.version.clone());
    let existing = state.with_hosts(|hosts| hosts.find_by_direct(&base).cloned());
    // The device this phone was on that computer, with its token.
    let replaced = existing.as_ref().and_then(|record| {
        let id = record.direct.as_ref()?.device_id?;
        let token = state
            .secrets()
            .get(&direct_token_key(&record.id))
            .ok()
            .flatten()?;
        (Some(id) != paired.device_id).then_some((id, token))
    });
    let kept = match &existing {
        Some(record) => state.with_hosts(|hosts| hosts.set_direct(&record.id, Some(route))),
        None => state.with_hosts(|hosts| hosts.add(&name, Some(route), None, version)),
    };
    let record = match kept {
        Ok(record) => record,
        Err(err) => {
            // Not kept: the computer forgets the device it just made.
            forget_new_device(state, &paired).await;
            return Err(err.into());
        }
    };
    if let Err(err) = state
        .secrets()
        .set(&direct_token_key(&record.id), &paired.device_token)
    {
        // Without its token the new device is of no use: back to what the
        // phone had (the old entry keeps its old token), and the computer
        // forgets the new device.
        let _ = match &existing {
            Some(old) => state
                .with_hosts(|hosts| hosts.set_direct(&old.id, old.direct.clone()))
                .map(|_| ()),
            None => state.with_hosts(|hosts| hosts.remove(&record.id)).map(|_| ()),
        };
        forget_new_device(state, &paired).await;
        return Err(CommandError::storage(err));
    }
    if let Some((old_id, old_token)) = replaced {
        // Best effort, in the background: the computer may be busy.
        let api = state.api().clone();
        let base = paired.base.clone();
        tauri::async_runtime::spawn(async move {
            match tokio::time::timeout(
                UNREGISTER_TIMEOUT,
                direct::unregister(&api, &base, &old_token, old_id),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => log::warn!("the computer kept the replaced device: {err}"),
                Err(_) => log::warn!("the computer did not answer removing the replaced device"),
            }
        });
    }
    state.serve(&record).await?;
    Ok(record)
}

/// Asks the computer to forget the device it just made for this phone, when
/// the phone could not keep it (best effort).
async fn forget_new_device(state: &MobileState, paired: &direct::Paired) {
    if let Some(id) = paired.device_id {
        let _ = tokio::time::timeout(
            UNREGISTER_TIMEOUT,
            direct::unregister(state.api(), &paired.base, &paired.device_token, id),
        )
        .await;
    }
}

/// Adds a computer reached directly. `token` is its access token (exchanged
/// here for a device token of this phone's own) or a device token. Plain
/// `http://` only with `accept_plaintext`.
#[tauri::command]
pub async fn host_add_direct(
    state: State<'_, MobileState>,
    address: String,
    token: String,
    name: Option<String>,
    accept_plaintext: bool,
) -> Result<HostView, CommandError> {
    let state = state.inner().clone();
    // Only reaching the computer is cancelled: once it made a device for
    // this phone, the phone keeps it (else the computer lists a device
    // nobody holds).
    let paired = state
        .run(async {
            direct::pair(
                state.api(),
                &address,
                &token,
                &device_name(),
                accept_plaintext,
            )
            .await
            .map_err(CommandError::from)
        })
        .await?;
    let name = name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| default_name(&direct::base_string(&paired.base)));
    let record = keep_direct(&state, paired, name).await?;
    Ok(HostView::from(&record))
}

/// What a scanned code turned out to be ([`host_scan`]).
#[derive(Debug, Clone, Serialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind"
)]
pub enum ScanView {
    /// Connected to the computer through its relay: compare `sas` with the
    /// code the computer shows, then allow there.
    Relay { host_name: String, sas: String },
    /// The computer answered at `address`; allow this phone there.
    /// `plaintext`: the user has to consent before going on.
    Direct {
        host_name: String,
        address: String,
        plaintext: bool,
    },
}

/// Step 1 of adding a computer by its code: reads `text` (a scanned QR code
/// or a pasted link) and gets in touch with the computer.
#[tauri::command]
pub async fn host_scan(state: State<'_, MobileState>, text: String) -> Result<ScanView, CommandError> {
    let state = state.inner().clone();
    state.cancel();
    let op = state.start_op();
    let work = async {
        match pair_link::parse(&text, codeg_mobile_core::now_ms() / 1000)? {
            Scanned::Relay { link } => {
                let pairing =
                    codeg_relay_client::begin_pairing(&link, Default::default()).await?;
                let view = ScanView::Relay {
                    host_name: pairing.host_name.clone(),
                    sas: pairing.sas.clone(),
                };
                if !state.set_pending(op, PendingScan::Relay(Box::new(pairing))) {
                    return Err(CommandError::new("cancelled", ""));
                }
                Ok(view)
            }
            Scanned::Direct(invite) => {
                let base = direct::reachable_address(state.api(), &invite.urls).await?;
                let address = direct::base_string(&base);
                let view = ScanView::Direct {
                    host_name: invite.name.clone(),
                    address: address.clone(),
                    plaintext: base.scheme() == "http",
                };
                if !state.set_pending(
                    op,
                    PendingScan::Direct {
                        invite,
                        base: address,
                    },
                ) {
                    return Err(CommandError::new("cancelled", ""));
                }
                Ok(view)
            }
        }
    };
    state.run_op(op, work).await
}

/// Step 2: waits until the user allows this phone on the computer, then
/// keeps the computer. `accept_plaintext`: the user consented to plain
/// `http://` (direct invitations only).
#[tauri::command]
pub async fn host_pair(
    state: State<'_, MobileState>,
    accept_plaintext: bool,
) -> Result<HostView, CommandError> {
    let state = state.inner().clone();
    let pending = state
        .take_pending()
        .ok_or_else(|| CommandError::new("cancelled", "nothing to pair with"))?;
    // Only the wait is cancelled: once the computer has let this phone in,
    // the phone keeps it (else the computer lists a device nobody holds).
    match pending {
        PendingScan::Relay(pairing) => {
            let (credentials, tunnel) = state
                .run(async { pairing.wait_approval().await.map_err(CommandError::from) })
                .await?;
            let record = keep_relay(&state, credentials, tunnel).await?;
            Ok(HostView::from(&record))
        }
        PendingScan::Direct { invite, base } => {
            let paired = state
                .run(async {
                    direct::pair_with_code(
                        state.api(),
                        std::slice::from_ref(&base),
                        &invite.code,
                        &device_name(),
                        accept_plaintext,
                    )
                    .await
                    .map_err(CommandError::from)
                })
                .await?;
            let record = keep_direct(&state, paired, invite.name.clone()).await?;
            Ok(HostView::from(&record))
        }
    }
}

/// Keeps a computer paired through its relay (a new entry, or the one
/// already paired with the same computer, whose credentials are replaced).
async fn keep_relay(
    state: &MobileState,
    credentials: codeg_relay_client::Credentials,
    tunnel: codeg_relay_client::Tunnel,
) -> Result<HostRecord, CommandError> {
    let relay_host_id = credentials.host_id.clone();
    let name = tunnel.host_info().host_name;
    let name = if name.trim().is_empty() {
        credentials.host_name.clone()
    } else {
        name
    };
    let route = RelayRoute {
        host_id: relay_host_id.clone(),
    };
    let existing = state.with_hosts(|hosts| hosts.find_by_relay(&relay_host_id).cloned());
    // No version yet: the first open checks the computer's page speaks this
    // app's contract (`host_open`).
    let record = match &existing {
        Some(record) => state.with_hosts(|hosts| hosts.set_relay(&record.id, Some(route)))?,
        None => state.with_hosts(|hosts| hosts.add(&name, None, Some(route), None))?,
    };
    let json = serde_json::to_string(&credentials)
        .map_err(|err| CommandError::internal(err.to_string()))?;
    if let Err(err) = state.secrets().set(&relay_credentials_key(&record.id), &json) {
        tunnel.close();
        if existing.is_none() {
            let _ = state.with_hosts(|hosts| hosts.remove(&record.id));
        }
        return Err(CommandError::storage(err));
    }
    let connection = RelayConnection::with_tunnel(credentials, tunnel, state.saver(&record.id));
    state.adopt_relay(&record.id, connection);
    state.serve(&record).await?;
    Ok(record)
}

/// Stops the running operation (opening a computer, or waiting for one to
/// allow this phone) and drops a scanned code.
#[tauri::command]
pub fn operation_cancel(state: State<'_, MobileState>) {
    state.cancel();
}

/// Whether a computer answers, for the dot next to it in the list.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostStatus {
    pub online: bool,
    /// Why not, when not (an error code).
    pub code: Option<String>,
}

/// Checks a computer without opening it. A relay computer's tunnel is closed
/// again afterwards unless it is the one on screen.
#[tauri::command]
pub async fn host_status(
    state: State<'_, MobileState>,
    id: String,
) -> Result<HostStatus, CommandError> {
    let record = state.host(&id)?;
    let result: Result<(), CommandError> = async {
        if record.direct.is_some() {
            let target = state.target(&record)?;
            if let codeg_mobile_core::proxy::Upstream::Direct { base, token } = &target.upstream {
                direct::probe(state.api(), base, token).await?;
            }
            Ok(())
        } else {
            let connection = state.relay_connection(&record)?;
            if connection.current().is_none() {
                connection.tunnel().await?;
                if !state.is_active(&id) {
                    connection.close();
                }
            }
            Ok(())
        }
    }
    .await;
    Ok(match result {
        Ok(()) => HostStatus {
            online: true,
            code: None,
        },
        Err(err) => HostStatus {
            online: false,
            code: Some(err.code),
        },
    })
}

/// Opens a computer: checks it answers and still knows this phone, then
/// takes the WebView to its `/mobile` page. Cancelled by
/// [`operation_cancel`] or by opening another computer.
#[tauri::command]
pub async fn host_open(state: State<'_, MobileState>, id: String) -> Result<(), CommandError> {
    let state = state.inner().clone();
    let work = async {
        let record = state.host(&id)?;
        let version = if record.direct.is_some() {
            let target = state.target(&record)?;
            match &target.upstream {
                codeg_mobile_core::proxy::Upstream::Direct { base, token } => {
                    Some(direct::probe(state.api(), base, token).await?.version)
                }
                codeg_mobile_core::proxy::Upstream::Relay { .. } => None,
            }
        } else {
            let tunnel = state.relay_connection(&record)?.tunnel().await?;
            let version = tunnel.host_info().host_version;
            // A computer new to this phone, or updated since: its page must
            // speak this app's contract (the relay hello does not say).
            if record.host_version.as_deref() != Some(version.as_str()) {
                codeg_mobile_core::relay::health(&tunnel).await?;
            }
            Some(version)
        };
        state.serve(&record).await?;
        Ok(version)
    };
    let op = state.start_op();
    let version = state.run_op(op, work).await?;
    state.with_hosts(|hosts| hosts.mark_opened(&id, version))?;
    if !state.is_current(op) {
        return Err(CommandError::new("cancelled", ""));
    }
    state.set_active(&id);
    let url = state
        .proxy()
        .enter_url(&id, "/mobile")
        .ok_or_else(|| CommandError::internal("the computer's listener is not running"))?;
    navigate(state.app(), &url)
}

/// Removes a computer: asks it to forget this phone (best effort, direct
/// access only: it may be off; a relay computer lists the phone until it is
/// removed there), deletes what the phone kept, and clears what its pages
/// kept in the WebView before its listener stops (the WebView goes through
/// a page of the listener, and back to the launcher).
#[tauri::command]
pub async fn host_remove(state: State<'_, MobileState>, id: String) -> Result<(), CommandError> {
    let record = state.host(&id)?;
    let forget = state.proxy().forget_page(&id);
    state.forget_relay(&id);
    if let Some(route) = &record.direct {
        let token = state.secrets().get(&direct_token_key(&id)).ok().flatten();
        if let (Some(device_id), Some(token), Ok(base)) = (
            route.device_id,
            token,
            direct::normalize_base_url(&route.base_url),
        ) {
            match tokio::time::timeout(
                UNREGISTER_TIMEOUT,
                direct::unregister(state.api(), &base, &token, device_id),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => log::warn!("the computer did not remove this phone: {err}"),
                Err(_) => log::warn!("the computer did not answer the removal in time"),
            }
        }
    }
    for key in host_keys(&id) {
        state
            .secrets()
            .remove(&key)
            .map_err(CommandError::storage)?;
    }
    state.with_hosts(|hosts| hosts.remove(&id))?;
    crate::native::clear_page_storage(state.app(), state.proxy(), &id, forget).await;
    state.proxy().cache().remove_host(&id).await;
    Ok(())
}

#[tauri::command]
pub fn host_rename(
    state: State<'_, MobileState>,
    id: String,
    name: String,
) -> Result<HostView, CommandError> {
    let record = state.with_hosts(|hosts| hosts.rename(&id, &name))?;
    Ok(HostView::from(&record))
}

#[cfg(test)]
mod tests {
    use super::ScanView;

    /// The launcher reads `hostName` (`relay-shell/src/native/ipc.ts`).
    #[test]
    fn a_scan_view_names_its_fields_as_the_launcher_reads_them() {
        let relay = ScanView::Relay {
            host_name: "Mac".into(),
            sas: "123456".into(),
        };
        assert_eq!(
            serde_json::to_value(relay).unwrap(),
            serde_json::json!({ "kind": "relay", "hostName": "Mac", "sas": "123456" })
        );
        let direct = ScanView::Direct {
            host_name: "Mac".into(),
            address: "http://192.168.1.2:3080".into(),
            plaintext: true,
        };
        assert_eq!(
            serde_json::to_value(direct).unwrap(),
            serde_json::json!({
                "kind": "direct",
                "hostName": "Mac",
                "address": "http://192.168.1.2:3080",
                "plaintext": true
            })
        );
    }
}
