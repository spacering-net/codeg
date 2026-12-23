//! A computer's two routes: adding the one the phone lacks by itself after a
//! pairing (`codeg_mobile_core::routes`), and choosing between them when a
//! computer is opened or checked.
//!
//! Adding a route runs in the background and never fails the user's action:
//! what goes wrong is only logged, and the phone keeps the route it has. The
//! computer grants it at once right after the user allowed the phone, and
//! asks its user otherwise (a later open finding the computer's relay
//! identity asks once per identity: `HostRecord::relay_fill_tried`).

use std::time::Duration;

use codeg_mobile_core::direct;
use codeg_mobile_core::hosts::{DirectRoute, HostRecord, RelayRoute, RouteKind, RoutePlan};
use codeg_mobile_core::proxy::{NativeEvent, Target, Upstream};
use codeg_mobile_core::relay::RelayConnection;
use codeg_mobile_core::secrets::{direct_token_key, relay_credentials_key};
use codeg_relay_client::DeviceKey;

use crate::commands::CommandError;
use crate::local_network;
use crate::state::MobileState;

/// How a computer was reached.
pub(crate) struct Reached {
    pub kind: RouteKind,
    pub target: Target,
    /// The Codeg version it reported.
    pub version: Option<String>,
    /// Its relay identity, when reached directly and it has one.
    pub relay_host_id: Option<String>,
}

/// Reaches the computer by its plan: with both routes, directly if the
/// computer takes the connection at once, else through the relay.
/// `opening`: the user opens it, so the phone may ask for the local network,
/// and the computer's page has to speak this app's contract.
pub(crate) async fn reach(
    state: &MobileState,
    record: &HostRecord,
    opening: bool,
) -> Result<Reached, CommandError> {
    local_network::prepare(state.app(), &planned_urls(state, record), opening).await;
    match record.route_plan() {
        RoutePlan::Only(RouteKind::Direct) => reach_direct(state, record, false).await,
        RoutePlan::Only(RouteKind::Relay) => reach_relay(state, record, opening).await,
        RoutePlan::DirectThenRelay => match reach_direct(state, record, true).await {
            Ok(reached) => Ok(reached),
            Err(direct_err) => match reach_relay(state, record, opening).await {
                Ok(reached) => Ok(reached),
                // Away from home the LAN is out of reach as a matter of
                // course: then what the relay said is the news.
                Err(relay_err) if direct_err.code == "unreachable" => Err(relay_err),
                Err(_) => Err(direct_err),
            },
        },
        RoutePlan::NeedsConsent => Err(CommandError::new(
            "plaintext_not_accepted",
            "plain http needs the user's consent",
        )),
        RoutePlan::None => Err(CommandError::new(
            "no_route",
            "the computer has no way to reach it",
        )),
    }
}

/// How long the tunnel in use may take to answer before a new one is made
/// beside it: more than a slow relay's round trip.
const TUNNEL_PATIENCE: Duration = Duration::from_millis(800);

/// Checks the way the computer on screen is reached by, and finds another
/// when it does not work: a new tunnel, or the other route (the phone left
/// the computer's network, or its relay is out of reach). Its page hears of
/// it. Nothing changes when none works: the page asks again.
pub(crate) async fn reroute(state: &MobileState, id: &str) {
    match another_way(state, id).await {
        Ok(true) => state.proxy().notify(NativeEvent::TunnelReady {
            host_id: id.to_string(),
        }),
        Ok(false) => {}
        Err(err) => log::warn!("could not reach {id} again ({}): {}", err.code, err.detail),
    }
    // Left meanwhile: only the computer on screen keeps its tunnel.
    if !state.is_active(id) {
        if let Ok(record) = state.host(id) {
            if let (Some(_), Ok(connection)) = (&record.relay, state.relay_connection(&record)) {
                connection.close();
            }
        }
    }
}

/// `true` when the computer is reached another way than before.
async fn another_way(state: &MobileState, id: &str) -> Result<bool, CommandError> {
    let record = state.host(id)?;
    let both = record.route_plan() == RoutePlan::DirectThenRelay;
    let reached = match state.default_route(&record)? {
        RouteKind::Relay => {
            let connection = state.relay_connection(&record)?;
            if let Some(tunnel) = connection.current() {
                tunnel.set_presence(true);
            }
            match connection.verified(TUNNEL_PATIENCE).await {
                Ok((_, new)) => return Ok(new),
                Err(_) if both => reach_direct(state, &record, true).await?,
                Err(err) => return Err(err.into()),
            }
        }
        RouteKind::Direct if both => {
            if reach_direct(state, &record, true).await.is_ok() {
                return Ok(false);
            }
            reach_relay(state, &record, false).await?
        }
        // The page's own requests try the only address there is.
        RouteKind::Direct => return Ok(false),
    };
    log::info!("{id}: now reached by {}", reached.kind.as_str());
    state.note_route(id, reached.kind);
    state.serve_target(&record, reached.target).await?;
    Ok(true)
}

/// The addresses the computer's plan may connect to.
fn planned_urls(state: &MobileState, record: &HostRecord) -> Vec<String> {
    let plan = record.route_plan();
    let mut urls = Vec::new();
    if matches!(
        plan,
        RoutePlan::Only(RouteKind::Direct) | RoutePlan::DirectThenRelay
    ) {
        urls.extend(record.direct.as_ref().map(|d| d.base_url.clone()));
    }
    if matches!(
        plan,
        RoutePlan::Only(RouteKind::Relay) | RoutePlan::DirectThenRelay
    ) {
        // Without its credentials, reaching it says so.
        if let Ok(connection) = state.relay_connection(record) {
            urls.extend(connection.credentials().relays.into_iter().map(|r| r.url));
        }
    }
    urls
}

async fn reach_direct(
    state: &MobileState,
    record: &HostRecord,
    quick: bool,
) -> Result<Reached, CommandError> {
    let target = state.target_via(record, RouteKind::Direct)?;
    let Upstream::Direct { base, token } = &target.upstream else {
        return Err(CommandError::internal(
            "a direct target without its address",
        ));
    };
    let client = if quick { state.quick() } else { state.api() };
    let health = direct::probe(client, base, token).await?;
    Ok(Reached {
        kind: RouteKind::Direct,
        version: Some(health.version),
        relay_host_id: health.relay_host_id,
        target,
    })
}

async fn reach_relay(
    state: &MobileState,
    record: &HostRecord,
    check_contract: bool,
) -> Result<Reached, CommandError> {
    let tunnel = state.relay_connection(record)?.tunnel().await?;
    let version = tunnel.host_info().host_version;
    // A computer new to this phone, or updated since: its page must speak
    // this app's contract (the relay hello does not say).
    if check_contract && record.host_version.as_deref() != Some(version.as_str()) {
        codeg_mobile_core::relay::health(&tunnel).await?;
    }
    Ok(Reached {
        kind: RouteKind::Relay,
        target: state.target_via(record, RouteKind::Relay)?,
        version: Some(version),
        relay_host_id: None,
    })
}

/// What a direct check told of the computer's relay identity: kept on the
/// route, the computer's other record (if the phone has one) merged into
/// this one, and a relay route asked for once when it has none. Returns the
/// computer's id afterwards (a merge keeps the older record).
pub(crate) async fn learn_identity(
    state: &MobileState,
    id: &str,
    relay_host_id: Option<String>,
) -> String {
    let Some(relay_host_id) = relay_host_id else {
        return id.to_string();
    };
    match learn(state, id, &relay_host_id).await {
        Ok(id) => id,
        Err(err) => {
            log::warn!("could not note the relay identity of {id}: {}", err.detail);
            id.to_string()
        }
    }
}

async fn learn(state: &MobileState, id: &str, relay_host_id: &str) -> Result<String, CommandError> {
    let mut record = state.host(id)?;
    if let Some(route) = record.direct.as_ref() {
        if route.relay_host_id.as_deref() != Some(relay_host_id) {
            let route = DirectRoute {
                relay_host_id: Some(relay_host_id.to_string()),
                ..route.clone()
            };
            record = state.with_hosts(|hosts| hosts.set_direct(id, Some(route)))?;
        }
    }
    let other = state.with_hosts(|hosts| {
        hosts
            .hosts()
            .iter()
            .find(|h| h.id != record.id && h.is_computer(relay_host_id))
            .map(|h| h.id.clone())
    });
    if let Some(other) = other {
        record = state.merge_hosts(&record.id, &other).await?;
    }
    if record.relay.is_none() && record.relay_fill_tried.as_deref() != Some(relay_host_id) {
        record = state.with_hosts(|hosts| hosts.set_relay_fill_tried(&record.id, relay_host_id))?;
        spawn_relay_fill(state, &record.id);
    }
    Ok(record.id)
}

/// Asks the computer reached directly for a relay route, in the background.
pub(crate) fn spawn_relay_fill(state: &MobileState, id: &str) {
    if !state.begin_fill(id, RouteKind::Relay) {
        return;
    }
    let state = state.clone();
    let id = id.to_string();
    tauri::async_runtime::spawn(async move {
        match fill_relay(&state, &id).await {
            Ok(()) => log::info!("{id}: added its relay route"),
            Err(err) => log::info!("{id}: no relay route ({}): {}", err.code, err.detail),
        }
        state.end_fill(&id, RouteKind::Relay);
    });
}

/// Asks the computer reached through a relay for direct access, in the
/// background.
pub(crate) fn spawn_direct_fill(state: &MobileState, id: &str) {
    if !state.begin_fill(id, RouteKind::Direct) {
        return;
    }
    let state = state.clone();
    let id = id.to_string();
    tauri::async_runtime::spawn(async move {
        match fill_direct(&state, &id).await {
            Ok(()) => log::info!("{id}: added its direct route"),
            Err(err) => log::info!("{id}: no direct route ({}): {}", err.code, err.detail),
        }
        state.end_fill(&id, RouteKind::Direct);
    });
}

async fn fill_relay(state: &MobileState, id: &str) -> Result<(), CommandError> {
    let record = state.host(id)?;
    if record.relay.is_some() {
        return Ok(());
    }
    let route = record
        .direct
        .as_ref()
        .ok_or_else(|| CommandError::new("no_route", "no direct route to ask over"))?;
    let token = state
        .secrets()
        .get(&direct_token_key(id))
        .map_err(CommandError::storage)?
        .ok_or_else(|| CommandError::new("unauthorized", "no token for the computer"))?;
    let base = direct::normalize_base_url(&route.base_url)?;
    // The computer lets in only the key it is told: made before asking.
    let key = DeviceKey::generate();
    let grant =
        codeg_mobile_core::routes::relay_route(state.api(), &base, &token, &key.public_b64u())
            .await?;
    local_network::prepare_link(state.app(), &grant.link).await;
    let pairing =
        codeg_relay_client::begin_pairing(&grant.link, state.pair_options(Some(key))).await?;
    let (credentials, tunnel) = pairing.wait_approval().await?;
    // Paired through the direct device's own request: the computer put the
    // two into one group.
    let record = store_relay(state, Some(id), credentials, tunnel, true).await?;
    if !state.is_active(&record.id) {
        // Opened for the pairing only: the next open resumes.
        state.relay_connection(&record)?.close();
    }
    Ok(())
}

/// Keeps relay credentials for a computer: on record `into`, else on the
/// record of the same computer (its relay identity), else a new one. A
/// second record of the same computer is merged in. `grouped`: the computer
/// put the new relay device into the group of the record's direct device.
pub(crate) async fn store_relay(
    state: &MobileState,
    into: Option<&str>,
    credentials: codeg_relay_client::Credentials,
    tunnel: codeg_relay_client::Tunnel,
    grouped: bool,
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
    let existing = match into {
        Some(id) => Some(state.host(id)?),
        None => state.with_hosts(|hosts| hosts.find_by_computer(&relay_host_id).cloned()),
    };
    // No version yet: the first open checks the computer's page speaks this
    // app's contract (`host_open`).
    let record = match &existing {
        Some(record) => state.with_hosts(|hosts| hosts.set_relay(&record.id, Some(route)))?,
        None => state.with_hosts(|hosts| hosts.add(&name, None, Some(route), None))?,
    };
    let json = serde_json::to_string(&credentials)
        .map_err(|err| CommandError::internal(err.to_string()))?;
    if let Err(err) = state
        .secrets()
        .set(&relay_credentials_key(&record.id), &json)
    {
        tunnel.close();
        let _ = match &existing {
            Some(old) => state
                .with_hosts(|hosts| hosts.set_relay(&old.id, old.relay.clone()))
                .map(|_| ()),
            None => state
                .with_hosts(|hosts| hosts.remove(&record.id))
                .map(|_| ()),
        };
        return Err(CommandError::storage(err));
    }
    let connection = RelayConnection::with_tunnel(credentials, tunnel, state.saver(&record.id));
    state.adopt_relay(&record.id, connection);
    let record = if grouped && record.direct.is_some() {
        state.with_hosts(|hosts| hosts.set_routes_grouped(&record.id, true))?
    } else {
        record
    };
    let other = state.with_hosts(|hosts| {
        hosts
            .hosts()
            .iter()
            .find(|h| h.id != record.id && h.is_computer(&relay_host_id))
            .map(|h| h.id.clone())
    });
    let record = match other {
        Some(other) => state.merge_hosts(&record.id, &other).await?,
        None => record,
    };
    state.serve(&record).await?;
    Ok(record)
}

async fn fill_direct(state: &MobileState, id: &str) -> Result<(), CommandError> {
    let record = state.host(id)?;
    if record.direct.is_some() {
        return Ok(());
    }
    let tunnel = state.relay_connection(&record)?.tunnel().await?;
    let grant = codeg_mobile_core::routes::direct_route(&tunnel).await?;
    local_network::prepare(state.app(), &grant.urls, true).await;
    // The address it answers at now; the computer's first one when the
    // phone is not on its network at the moment.
    let base = match direct::reachable_address(state.api(), &grant.urls).await {
        Ok(base) => base,
        Err(err) => {
            log::info!("{id}: none of the direct addresses answers now: {err}");
            direct::normalize_base_url(&grant.urls[0])?
        }
    };
    let base_url = direct::base_string(&base);
    let route = DirectRoute {
        base_url: base_url.clone(),
        device_id: Some(grant.id),
        relay_host_id: grant
            .relay_host_id
            .clone()
            .or_else(|| record.relay.as_ref().map(|r| r.host_id.clone())),
        // The user agreed to no plain http here: asked before it is used.
        consent_pending: base.scheme() == "http",
    };
    // The token first: a route without it is of no use.
    let kept = state
        .secrets()
        .set(&direct_token_key(id), &grant.token)
        .map_err(CommandError::storage)
        .and_then(|()| {
            state
                .with_hosts(|hosts| hosts.set_direct(id, Some(route)))
                .map_err(CommandError::from)
        });
    let record = match kept {
        Ok(record) => record,
        Err(err) => {
            let _ = state.secrets().remove(&direct_token_key(id));
            // The device made for this phone is left to the computer's
            // cleanup of unused devices: removing it would remove its whole
            // device group, the relay route this phone has with it.
            return Err(err);
        }
    };
    // The computer made the direct device in the relay device's group.
    let record = state.with_hosts(|hosts| hosts.set_routes_grouped(&record.id, true))?;
    let other = state.with_hosts(|hosts| {
        hosts
            .find_by_direct(&base_url)
            .filter(|h| h.id != record.id)
            .map(|h| h.id.clone())
    });
    if let Some(other) = other {
        state.merge_hosts(&record.id, &other).await?;
    }
    Ok(())
}

/// Asks the computer, in the background, to group the two devices a record
/// holds when it is not known to have (they came from two pairings, or two
/// records merged): `/api/native/group`, through the relay tunnel, with the
/// direct device's token as the proof. Once a run per computer.
pub(crate) fn spawn_group(state: &MobileState, record: &HostRecord) {
    if record.direct.is_none() || record.relay.is_none() || record.routes_grouped {
        return;
    }
    if !state.begin_group(&record.id) {
        return;
    }
    let state = state.clone();
    let id = record.id.clone();
    tauri::async_runtime::spawn(async move {
        match group_routes(&state, &id).await {
            Ok(()) => log::info!("{id}: its two devices are one phone on the computer"),
            Err(err) => log::info!("{id}: devices not grouped ({}): {}", err.code, err.detail),
        }
    });
}

async fn group_routes(state: &MobileState, id: &str) -> Result<(), CommandError> {
    let record = state.host(id)?;
    if record.direct.is_none() || record.relay.is_none() || record.routes_grouped {
        return Ok(());
    }
    let token = state
        .secrets()
        .get(&direct_token_key(id))
        .map_err(CommandError::storage)?
        .ok_or_else(|| CommandError::new("unauthorized", "no token for the computer"))?;
    let connection = state.relay_connection(&record)?;
    let was_open = connection.current().is_some();
    let asked = async {
        let tunnel = connection.tunnel().await?;
        codeg_mobile_core::routes::group(&tunnel, &token).await?;
        Ok::<(), CommandError>(())
    }
    .await;
    if !was_open && !state.is_active(id) {
        // Opened for the request only.
        connection.close();
    }
    asked?;
    // Only for the devices it was asked about: a route replaced meanwhile
    // is another device.
    state.with_hosts(|hosts| {
        let unchanged = hosts
            .get(id)
            .is_some_and(|now| now.direct == record.direct && now.relay == record.relay);
        if unchanged {
            hosts.set_routes_grouped(id, true).map(|_| ())
        } else {
            Ok(())
        }
    })?;
    Ok(())
}
