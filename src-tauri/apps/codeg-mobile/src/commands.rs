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
use codeg_mobile_core::hosts::{
    DirectRoute, HostRecord, HostStoreError, RouteKind, RoutePlan, RoutePref,
};
use codeg_mobile_core::ops::Op;
use codeg_mobile_core::pair_link::{self, Scanned};
use codeg_mobile_core::secrets::{direct_token_key, host_keys, relay_credentials_key, SecretError};
use serde::Serialize;
use tauri::{Emitter, State};

use crate::local_network;
use crate::routes;
use crate::state::{navigate, show_launcher, MobileState, PendingScan};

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
            HostStoreError::Changed(_) => "busy",
        };
        Self::new(code, err.to_string())
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostView {
    pub id: String,
    pub name: String,
    /// `direct`, `relay`, or `both`.
    pub route: &'static str,
    /// Which route opens it when it has both: `auto`, `direct`, `relay`.
    pub preferred: &'static str,
    /// The direct address, for the list's second line.
    pub address: Option<String>,
    /// The direct route is plain `http://`.
    pub plaintext: bool,
    /// The user agreed to that plain `http://` (false for one the app added
    /// by itself until the user chooses it).
    pub plaintext_accepted: bool,
    pub last_opened_at: Option<i64>,
    pub created_at: i64,
    pub host_version: Option<String>,
}

impl From<&HostRecord> for HostView {
    fn from(record: &HostRecord) -> Self {
        let plaintext = record
            .direct
            .as_ref()
            .is_some_and(DirectRoute::is_plaintext);
        Self {
            id: record.id.clone(),
            name: record.name.clone(),
            route: match (record.direct.is_some(), record.relay.is_some()) {
                (true, true) => "both",
                (true, false) => "direct",
                _ => "relay",
            },
            preferred: record.route_pref.as_str(),
            address: record.direct.as_ref().map(|d| d.base_url.clone()),
            plaintext,
            plaintext_accepted: plaintext
                && record.direct.as_ref().is_some_and(|d| !d.consent_pending),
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
    /// The computer to open at a cold start (the last one, if its page
    /// loaded then: `HostStore::auto_open`).
    pub auto_open: Option<String>,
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
            auto_open: hosts.auto_open().map(|h| h.id.clone()),
            version: env!("CARGO_PKG_VERSION").to_string(),
            platform: crate::platform().to_string(),
        }
    })
}

/// A name for a computer the user did not name: its address's host.
pub(crate) fn default_name(base: &str) -> String {
    url::Url::parse(base)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| "Codeg".to_string())
}

/// Keeps a computer reached directly (a new entry, or the one already at
/// that address or of the same computer, whose token is replaced; the
/// computer is then told to forget the device this phone was before). The
/// token is stored first; on failure the computer is told to forget the new
/// device again. Then asks the computer for a relay route, in the
/// background, when it has relay access and the phone none.
pub(crate) async fn keep_direct(
    state: &MobileState,
    paired: direct::Paired,
    name: String,
) -> Result<HostRecord, CommandError> {
    let base = direct::base_string(&paired.base);
    let relay_host_id = paired.relay_host_id().map(str::to_string);
    let route = DirectRoute {
        base_url: base.clone(),
        device_id: paired.device_id,
        relay_host_id: relay_host_id.clone(),
        consent_pending: false,
    };
    let version = Some(paired.health.version.clone());
    let (by_address, by_computer) = state.with_hosts(|hosts| {
        let by_computer = relay_host_id
            .as_deref()
            .and_then(|id| hosts.find_by_computer(id).cloned());
        (hosts.find_by_direct(&base).cloned(), by_computer)
    });
    let existing = by_address.clone().or_else(|| by_computer.clone());
    // The device this phone was on that computer, with its token.
    let replaced = existing.as_ref().and_then(|record| {
        let id = record.direct.as_ref()?.device_id?;
        let token = state
            .secrets()
            .get(&direct_token_key(&record.id))
            .ok()
            .flatten()?;
        let base = direct::normalize_base_url(&record.direct.as_ref()?.base_url).ok()?;
        (Some(id) != paired.device_id).then_some((base, id, token))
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
    if replaced.is_some() {
        // Forgetting the replaced device below takes its whole group on the
        // computer: the new device must not join it first. The relay route
        // is asked for again afterwards, grouped with the new device.
        for id in [Some(&record), by_address.as_ref(), by_computer.as_ref()]
            .into_iter()
            .flatten()
        {
            state.begin_group(&id.id);
        }
    }
    // The computer's other record, found by its address and by its relay
    // identity: one.
    let record = match (&by_address, &by_computer) {
        (Some(a), Some(b)) if a.id != b.id => state.merge_hosts(&a.id, &b.id).await?,
        _ => record,
    };
    // A relay route is asked for once per relay identity.
    let fill_relay = match relay_host_id.as_deref() {
        Some(relay_host_id) if record.relay_fill_tried.as_deref() != Some(relay_host_id) => {
            state.with_hosts(|hosts| hosts.set_relay_fill_tried(&record.id, relay_host_id))?;
            true
        }
        _ => false,
    };
    if let Some((old_base, old_id, old_token)) = replaced {
        // Best effort, in the background: the computer may be busy.
        // Forgetting the old device also takes the relay device it was
        // grouped with: the relay route is asked for again, for the new one.
        let state = state.clone();
        let id = record.id.clone();
        let had_relay = record.relay.is_some();
        let refill = relay_host_id.is_some();
        tauri::async_runtime::spawn(async move {
            let forgotten = match tokio::time::timeout(
                UNREGISTER_TIMEOUT,
                direct::unregister(state.api(), &old_base, &old_token, old_id),
            )
            .await
            {
                Ok(Ok(())) => true,
                Ok(Err(err)) => {
                    log::warn!("the computer kept the replaced device: {err}");
                    false
                }
                Err(_) => {
                    log::warn!("the computer did not answer removing the replaced device");
                    false
                }
            };
            if forgotten && had_relay {
                drop_relay_route(&state, &id);
            }
            if refill && (forgotten || !had_relay) {
                routes::spawn_relay_fill(&state, &id);
            }
        });
    } else if fill_relay && record.relay.is_none() {
        routes::spawn_relay_fill(state, &record.id);
    } else {
        // Paired with the direct code onto a computer reached through a
        // relay: the computer does not know yet that they are one phone.
        routes::spawn_group(state, &record);
    }
    state.serve(&record).await?;
    Ok(record)
}

/// Forgets a computer's relay route, which the computer revoked.
fn drop_relay_route(state: &MobileState, id: &str) {
    state.forget_relay(id);
    let _ = state.secrets().remove(&relay_credentials_key(id));
    if let Err(err) = state.with_hosts(|hosts| hosts.set_relay(id, None)) {
        log::warn!("could not drop the relay route of {id}: {err}");
    }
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
            // Not before plain http is agreed to: nothing is contacted then.
            match direct::normalize_base_url(&address) {
                Ok(base) if accept_plaintext || base.scheme() == "https" => {
                    local_network::prepare(state.app(), &[base.into()], true).await;
                }
                _ => {}
            }
            direct::pair(
                state.api(),
                &address,
                &token,
                state.device_name(),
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
                local_network::prepare_link(state.app(), &link).await;
                let pairing =
                    codeg_relay_client::begin_pairing(&link, state.pair_options(None)).await?;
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
                local_network::prepare(state.app(), &invite.urls, true).await;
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
                        state.device_name(),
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
/// already known as the same computer, whose credentials are replaced), then
/// asks it for direct access, in the background, when the phone has none.
async fn keep_relay(
    state: &MobileState,
    credentials: codeg_relay_client::Credentials,
    tunnel: codeg_relay_client::Tunnel,
) -> Result<HostRecord, CommandError> {
    let record = routes::store_relay(state, None, credentials, tunnel, false).await?;
    if record.direct.is_none() {
        routes::spawn_direct_fill(state, &record.id);
    } else {
        // Paired with the relay's own code: the computer does not know yet
        // that this phone's direct device is the same phone.
        routes::spawn_group(state, &record);
    }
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
    /// The route that answered: `direct` or `relay`.
    pub via: Option<&'static str>,
    /// Why not, when not (an error code).
    pub code: Option<String>,
}

/// Checks a computer without opening it, by the route an open would take.
/// A relay tunnel opened for the check is closed again unless the computer
/// is the one on screen.
#[tauri::command]
pub async fn host_status(
    state: State<'_, MobileState>,
    id: String,
) -> Result<HostStatus, CommandError> {
    let state = state.inner().clone();
    let record = state.host(&id)?;
    let tunnel_was_open = record.relay.is_some()
        && state
            .relay_connection(&record)
            .ok()
            .and_then(|connection| connection.current())
            .is_some();
    Ok(match routes::reach(&state, &record, false).await {
        Ok(reached) => {
            if reached.kind == RouteKind::Relay && !tunnel_was_open && !state.is_active(&id) {
                if let Ok(connection) = state.relay_connection(&record) {
                    connection.close();
                }
            }
            let id = match reached.kind {
                RouteKind::Direct => {
                    routes::learn_identity(&state, &id, reached.relay_host_id).await
                }
                RouteKind::Relay => id,
            };
            if let Ok(record) = state.host(&id) {
                routes::spawn_group(&state, &record);
            }
            HostStatus {
                online: true,
                via: Some(reached.kind.as_str()),
                code: None,
            }
        }
        Err(err) => HostStatus {
            online: false,
            via: None,
            code: Some(err.code),
        },
    })
}

/// How far the first download of a computer's page is ([`host_open`]).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenProgress<'a> {
    id: &'a str,
    done: usize,
    total: usize,
}

/// The launcher hears of a download's progress by this event.
const PROGRESS_EVENT: &str = "open-progress";
/// The download of a computer's page may take this long before the page is
/// shown anyway and loads the rest itself.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(45);

/// Opens a computer: takes the WebView to its `/mobile` page. With that page
/// on the phone, at once ([`open_kept`]); else it is reached first by its
/// route plan (with both routes, directly when it answers there at once,
/// else through the relay), checked to still know this phone, and its page
/// downloaded, the launcher showing how far that is. Cancelled by
/// [`operation_cancel`] or by opening another computer.
#[tauri::command]
pub async fn host_open(state: State<'_, MobileState>, id: String) -> Result<(), CommandError> {
    let state = state.inner().clone();
    let op = state.start_op();
    state.note_opening(op, &id);
    if state.proxy().cache().has_page(&id) && open_kept(&state, &id, op).await? {
        return Ok(());
    }
    let work = async {
        let record = state.host(&id)?;
        let reached = routes::reach(&state, &record, true).await?;
        state.note_route(&record.id, reached.kind);
        state.serve_target(&record, reached.target.clone()).await?;
        Ok(reached)
    };
    let reached = match state.run_op(op, work).await {
        Ok(reached) => reached,
        Err(err) => {
            if !state.is_current(op) {
                state.abandon(op, &id);
            }
            return Err(err);
        }
    };
    // What it said of its relay identity may make two records one.
    let id = match reached.kind {
        RouteKind::Direct => routes::learn_identity(&state, &id, reached.relay_host_id).await,
        RouteKind::Relay => id,
    };
    if !state.is_current(op) {
        state.abandon(op, &id);
        return Err(CommandError::new("cancelled", ""));
    }
    state.set_active(&id);
    let download = async {
        let progress = |done, total| {
            let progress = OpenProgress {
                id: &id,
                done,
                total,
            };
            if let Err(err) = state.app().emit_to("main", PROGRESS_EVENT, progress) {
                log::debug!("the launcher did not hear of the download: {err}");
            }
        };
        let _ = tokio::time::timeout(DOWNLOAD_TIMEOUT, state.proxy().download(&id, progress)).await;
        Ok(())
    };
    if let Err(cancelled) = state.run_op(op, download).await {
        state.abandon(op, &id);
        return Err(cancelled);
    }
    state.with_hosts(|hosts| hosts.mark_opened(&id, reached.version))?;
    if let Ok(record) = state.host(&id) {
        routes::spawn_group(&state, &record);
    }
    show_page(&state, &id, PAGE_PATH)
}

/// Shows the page the phone keeps of `id`, and looks for the way to the
/// computer behind it: what the page asks of the computer waits for that
/// ([`codeg_mobile_core::proxy::Proxy::settle`]), and says itself when there
/// is none. `Ok(false)` when the computer's listener could not start: the
/// ordinary way says why.
async fn open_kept(state: &MobileState, id: &str, op: Op) -> Result<bool, CommandError> {
    let record = state.host(id)?;
    if state.serve(&record).await.is_err() {
        return Ok(false);
    }
    if !state.is_current(op) {
        return Err(CommandError::new("cancelled", ""));
    }
    let Some(settling) = state.proxy().settle(id) else {
        return Ok(false);
    };
    state.with_hosts(|hosts| hosts.mark_opened(id, None))?;
    state.set_active(id);
    show_page(state, id, PAGE_PATH)?;
    let state = state.clone();
    tauri::async_runtime::spawn(async move {
        find_way(&state, &record).await;
        drop(settling);
    });
    Ok(true)
}

/// The rest of [`open_kept`]: as [`host_open`] reaches a computer, with its
/// page on screen already.
async fn find_way(state: &MobileState, record: &HostRecord) {
    let id = record.id.as_str();
    let reached = match routes::reach(state, record, true).await {
        Ok(reached) => reached,
        Err(err) => {
            log::warn!("could not reach {id} ({}): {}", err.code, err.detail);
            // What the launcher has words and a way out for; the page says
            // the rest.
            let only_direct = record.route_plan() == RoutePlan::Only(RouteKind::Direct);
            let settings = only_direct && matches!(&*err.code, "certificate" | "local_network");
            if (err.code == "host_too_old" || settings) && shows_page_of(state, id) {
                show_launcher(state.app(), id, Some(&err.code));
            }
            return;
        }
    };
    if !state.is_active(id) {
        // Left meanwhile: only the computer on screen keeps its tunnel.
        if let (RouteKind::Relay, Ok(connection)) = (reached.kind, state.relay_connection(record)) {
            connection.close();
        }
        return;
    }
    state.note_route(id, reached.kind);
    if let Err(err) = state.serve_target(record, reached.target).await {
        log::warn!("could not serve {id}: {}", err.detail);
        return;
    }
    if let Some(version) = &reached.version {
        if let Err(err) = state.with_hosts(|hosts| hosts.note_version(id, version)) {
            log::warn!("could not note the version of {id}: {err}");
        }
    }
    let kept = match reached.kind {
        RouteKind::Direct => routes::learn_identity(state, id, reached.relay_host_id).await,
        RouteKind::Relay => id.to_string(),
    };
    // Two records became one: the page's own listener stopped.
    if kept != id && state.is_active(&kept) {
        if let Err(err) = show_page(state, &kept, PAGE_PATH) {
            log::warn!("could not show {kept}: {}", err.detail);
        }
    }
    if let Ok(record) = state.host(&kept) {
        routes::spawn_group(state, &record);
    }
    // The page on screen may be of a build the computer no longer runs.
    state.proxy().prewarm(&kept);
}

/// Opens the page on screen again, where it was: its session is over, or its
/// computer's port is another now ([`MobileState::revive`]). Also one that is
/// just being opened, the launcher still showing: once it shows for good, no
/// computer is the active one. A page that cannot be opened again leaves for
/// the list, which can.
pub(crate) fn reopen_page(state: &MobileState, id: &str) {
    use tauri::Manager;
    let shown = state
        .app()
        .get_webview_window("main")
        .and_then(|window| window.url().ok());
    let path = shown.as_ref().map_or(PAGE_PATH.to_string(), page_path);
    let reopened = state
        .with_hosts(|hosts| hosts.mark_opened(id, None))
        .map_err(CommandError::from)
        .and_then(|()| show_page(state, id, &path));
    if let Err(err) = reopened {
        log::warn!("could not open {id}'s page again: {}", err.detail);
        show_launcher(state.app(), id, Some("unreachable"));
    }
}

/// Where in the computer's phone UI `url` is: the conversation it shows, say.
/// Its start for anything else (the enter page, the launcher).
fn page_path(url: &url::Url) -> String {
    let in_page = url
        .path()
        .strip_prefix(PAGE_PATH)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
    match url.query() {
        Some(query) if in_page => format!("{}?{query}", url.path()),
        None if in_page => url.path().to_string(),
        _ => PAGE_PATH.to_string(),
    }
}

/// The computers' phone UI.
const PAGE_PATH: &str = "/mobile";

/// Takes the WebView to the computer's page, at `path`.
fn show_page(state: &MobileState, id: &str, path: &str) -> Result<(), CommandError> {
    // This opening's mark: a later one of the same computer has its own.
    let opened_at = state.host(id).ok().and_then(|record| record.last_opened_at);
    let url = state
        .proxy()
        .enter_url(id, path)
        .ok_or_else(|| CommandError::internal("the computer's listener is not running"))?;
    navigate(state.app(), &url)?;
    watch_page(state.clone(), id.to_string(), opened_at);
    Ok(())
}

/// How long a computer's page may take to load (to ask the app what it is,
/// `/__codeg_native/v1/info`) before the app gives up on it. Generous: a
/// first visit through a relay brings megabytes of scripts.
const PAGE_READY_TIMEOUT: Duration = Duration::from_secs(45);

/// Back to the list, the error on the computer's row, when its page has not
/// loaded by [`PAGE_READY_TIMEOUT`] and is still the one on screen: a page
/// may hang on a blank screen (one too old for the app), a script may fail,
/// a network may stall. Nothing else would take the person out of it.
///
/// Whether that page is on screen is read off the WebView, not from the
/// operation: a cancel that came after the check in `host_open` still lets
/// the navigation through.
fn watch_page(state: MobileState, id: String, opened_at: Option<i64>) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(PAGE_READY_TIMEOUT).await;
        // Still this opening's page, not loaded (not a later opening's).
        let waiting = state.with_hosts(|hosts| {
            hosts.awaiting_confirmation() == Some(id.as_str())
                && hosts.get(&id).map(|record| record.last_opened_at) == Some(opened_at)
        });
        if !waiting || !shows_page_of(&state, &id) {
            return;
        }
        log::warn!("the page of {id} did not load in {PAGE_READY_TIMEOUT:?}");
        // The kept page may be what does not load.
        state.proxy().cache().forget_page(&id);
        show_launcher(state.app(), &id, Some("page_timeout"));
    });
}

/// Whether the WebView is on `id`'s listener (its page, or the enter page
/// before it), not the launcher or another computer.
fn shows_page_of(state: &MobileState, id: &str) -> bool {
    use tauri::Manager;
    let Some(port) = state.proxy().port_of(id) else {
        return false;
    };
    state
        .app()
        .get_webview_window("main")
        .and_then(|window| window.url().ok())
        .is_some_and(|url| url.origin().ascii_serialization() == proxy_origin(port))
}

fn proxy_origin(port: u16) -> String {
    codeg_mobile_core::proxy::guard::own_origin(port)
}

/// Sets which route opens a computer that has both: `auto`, `direct` or
/// `relay`. Choosing a plain `http://` direct route the app added by itself
/// takes the user's consent (`accept_plaintext`).
#[tauri::command]
pub async fn host_set_route(
    state: State<'_, MobileState>,
    id: String,
    route: String,
    accept_plaintext: bool,
) -> Result<HostView, CommandError> {
    let pref = RoutePref::parse(&route)
        .ok_or_else(|| CommandError::new("invalid", format!("no route {route}")))?;
    let record = state.host(&id)?;
    match pref {
        RoutePref::Direct => {
            let direct = record
                .direct
                .clone()
                .ok_or_else(|| CommandError::new("no_route", "no direct route"))?;
            if direct.consent_pending {
                if !accept_plaintext {
                    return Err(DirectError::PlaintextNotAccepted.into());
                }
                let direct = DirectRoute {
                    consent_pending: false,
                    ..direct
                };
                state.with_hosts(|hosts| hosts.set_direct(&id, Some(direct)))?;
            }
        }
        RoutePref::Relay if record.relay.is_none() => {
            return Err(CommandError::new("no_route", "no relay route"));
        }
        RoutePref::Relay | RoutePref::Auto => {}
    }
    let record = state.with_hosts(|hosts| hosts.set_route_pref(&id, pref))?;
    Ok(HostView::from(&record))
}

/// Removes a computer: asks it to forget this phone (best effort: it may be
/// off), deletes what the phone kept, and clears what its pages kept in the
/// WebView before its listener stops (the WebView goes through a page of the
/// listener, and back to the launcher). The computer forgets every way in
/// of the phone at once (its device group): asked directly when the phone
/// knows its direct device, else through the relay tunnel. A computer that
/// does not hear it is asked again later (`codeg_mobile_core::revoke`), as
/// its push notifications would otherwise go on coming. The computer's push
/// key goes at once: what it still sends cannot be read here. When either
/// cannot be kept or done, the removal is refused and the computer stays
/// listed with its credentials, for the user to try again.
#[tauri::command]
pub async fn host_remove(state: State<'_, MobileState>, id: String) -> Result<(), CommandError> {
    let record = state.host(&id)?;
    let forget = state.proxy().forget_page(&id);
    let mut told = false;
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
                Ok(Ok(())) => told = true,
                Ok(Err(err)) => log::warn!("the computer did not remove this phone: {err}"),
                Err(_) => log::warn!("the computer did not answer the removal in time"),
            }
        }
    }
    if !told && record.relay.is_some() {
        if let Ok(connection) = state.relay_connection(&record) {
            let forget = async {
                let tunnel = connection.tunnel().await.map_err(CommandError::from)?;
                codeg_mobile_core::routes::forget(&tunnel)
                    .await
                    .map_err(CommandError::from)
            };
            match tokio::time::timeout(UNREGISTER_TIMEOUT, forget).await {
                Ok(Ok(())) => told = true,
                Ok(Err(err)) => {
                    log::warn!("the computer did not forget this phone: {}", err.detail)
                }
                Err(_) => log::warn!("the computer did not answer the removal in time"),
            }
        }
    }
    state
        .revocations()
        .prepare_removal(&record, told, state.push())
        .map_err(CommandError::storage)?;
    state.forget_relay(&id);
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
    // Its notifications are titled by its name.
    if let Err(err) = state.push().rename_key(&record.id, &record.name) {
        log::warn!("could not rename the computer's push key: {err}");
    }
    Ok(HostView::from(&record))
}

#[cfg(test)]
mod tests {
    use super::{page_path, ScanView};

    #[test]
    fn a_page_is_opened_again_where_it_was() {
        let path = |url: &str| page_path(&url.parse().unwrap());
        assert_eq!(path("http://127.0.0.1:41001/mobile?c=7"), "/mobile?c=7");
        assert_eq!(path("http://127.0.0.1:41001/mobile/x"), "/mobile/x");
        for start in [
            "http://127.0.0.1:41001/mobile",
            "http://127.0.0.1:41001/mobiles?c=7",
            "http://127.0.0.1:41001/__codeg_native/enter?k=1&to=%2Fmobile",
            "about:blank",
            "tauri://localhost/?from=mobile",
        ] {
            assert_eq!(path(start), "/mobile", "{start}");
        }
    }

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
