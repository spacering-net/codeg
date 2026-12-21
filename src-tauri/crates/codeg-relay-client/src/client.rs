//! Pairing and resuming (§9.3, §9.4): race the Host's relays, run the Noise
//! handshake on each accepted connection, keep the first one that
//! completes and wait for the Host's `ready`. The port of the Shell's
//! `client.ts`, plus the account pairing only the app does (§8.5: a
//! SpaceRing pairing ticket instead of a pairing link).

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use codeg_relay_proto::{
    b64u_decode_array, b64u_encode, close, generate_x25519_private_key, host_id_from_pk,
    is_valid_host_id, normalize_origin, prologue, sas_code, token_hash, verify_noise_binding, Ctrl,
    DeviceHello, Msg1Account, Msg1Pair, Msg1Resume, Msg2, NoiseInitiator, NoiseTransport,
    PairingError, PairingLink, PROTOCOL_VERSION,
};
use futures_util::stream::FuturesUnordered;
use futures_util::StreamExt;
use tokio::sync::mpsc;

use crate::catalog;
use crate::connect::{abandon, connect_relay, next_binary, send_binary, Attempt, Kind, Socket};
use crate::error::{CloseReason, Error};
use crate::tunnel::{self, Mode, Tunnel};
use crate::types::{
    AccountTarget, Credentials, HostInfo, PairOptions, RelayRoute, ResumeOptions, Timings,
};

// ─── Racing the relays ──────────────────────────────────────────────────

/// Lets an attempt say that its relay sent `accepted`: further attempts
/// wait while it is in its handshake.
pub(crate) struct Accepted {
    tx: mpsc::UnboundedSender<usize>,
    index: usize,
}

impl Accepted {
    fn signal(&self) {
        let _ = self.tx.send(self.index);
    }
}

/// Runs `attempt` on the relays in order: the first at once, each further
/// one `stagger` later, none while an accepted attempt is still in its
/// handshake (and the next one right away once nothing is running). The
/// first attempt to succeed wins and the others are dropped (which closes
/// their sockets); `Err` holds every failure when none did.
pub(crate) async fn race<T, F, Fut>(
    relays: &[RelayRoute],
    stagger: Duration,
    attempt: F,
) -> Result<T, Vec<Attempt>>
where
    F: Fn(RelayRoute, Accepted) -> Fut,
    Fut: Future<Output = Result<T, Attempt>>,
{
    let (accepted_tx, mut accepted_rx) = mpsc::unbounded_channel();
    let mut running = FuturesUnordered::new();
    let mut live: HashSet<usize> = HashSet::new();
    let mut accepted: HashSet<usize> = HashSet::new();
    let mut errors = Vec::new();
    let mut next = 0usize;
    let mut timer: Option<Pin<Box<tokio::time::Sleep>>> = None;
    let start = |index: usize| {
        let fut = attempt(
            relays[index].clone(),
            Accepted {
                tx: accepted_tx.clone(),
                index,
            },
        );
        async move { (index, fut.await) }
    };
    loop {
        if timer.is_none() && accepted.is_empty() {
            if next >= relays.len() {
                if running.is_empty() {
                    return Err(errors);
                }
            } else if running.is_empty() {
                live.insert(next);
                running.push(start(next));
                next += 1;
                continue;
            } else {
                timer = Some(Box::pin(tokio::time::sleep(stagger)));
            }
        }
        tokio::select! {
            Some((index, result)) = running.next(), if !running.is_empty() => {
                live.remove(&index);
                accepted.remove(&index);
                match result {
                    Ok(value) => return Ok(value),
                    Err(error) => errors.push(error),
                }
            }
            Some(index) = accepted_rx.recv() => {
                if live.contains(&index) {
                    accepted.insert(index);
                    timer = None;
                }
            }
            _ = async { if let Some(timer) = timer.as_mut() { timer.await } }, if timer.is_some() => {
                timer = None;
                if accepted.is_empty() && next < relays.len() {
                    live.insert(next);
                    running.push(start(next));
                    next += 1;
                }
            }
        }
    }
}

// ─── One relay: connect, handshake ──────────────────────────────────────

struct HandshakeParams {
    host_id: String,
    hello: DeviceHello,
    psk: Option<[u8; 32]>,
    device_key: [u8; 32],
    host_noise_pk: [u8; 32],
    msg1: Vec<u8>,
    timings: Timings,
}

struct Handshaken {
    socket: Socket,
    transport: NoiseTransport,
    msg2: Msg2,
    handshake_hash: [u8; 32],
}

/// `accepted`, then Noise msg1/msg2 under the relay's `connId`, and the
/// Host identity check (§9.2).
async fn handshake_on_relay(
    relay: &RelayRoute,
    accepted: &Accepted,
    p: &HandshakeParams,
) -> Result<Handshaken, Attempt> {
    let (mut socket, conn_id) =
        match connect_relay(relay, &p.host_id, &p.hello, p.timings.accept_timeout).await {
            Ok(connected) => connected,
            // A relay that predates account pairings cannot read the hello
            // and closes as on any protocol error (§5), before `accepted`.
            Err(Attempt::Closed(close::PROTOCOL))
                if matches!(p.hello, DeviceHello::Account { .. }) =>
            {
                return Err(Attempt::RelayOutdated)
            }
            Err(error) => return Err(error),
        };
    accepted.signal();
    let prologue = prologue(&p.host_id, &conn_id);
    let initiator = match p.psk {
        Some(psk) => NoiseInitiator::pairing(&p.device_key, &p.host_noise_pk, &psk, &prologue),
        None => NoiseInitiator::resume(&p.device_key, &p.host_noise_pk, &prologue),
    };
    let mut initiator = match initiator {
        Ok(initiator) => initiator,
        Err(error) => {
            abandon(&mut socket, close::PROTOCOL).await;
            return Err(Attempt::Protocol(format!("noise: {error}")));
        }
    };
    let msg1 = match initiator.write_msg1(&p.msg1) {
        Ok(msg1) => msg1,
        Err(error) => {
            abandon(&mut socket, close::PROTOCOL).await;
            return Err(Attempt::Protocol(format!("noise: {error}")));
        }
    };
    send_binary(&mut socket, msg1).await?;
    let reply = next_binary(&mut socket, p.timings.msg2_timeout).await?;
    // Decrypting msg2 proves the peer holds the expected Host key (and,
    // when pairing, the PSK from the link).
    let payload = match initiator.read_msg2(&reply) {
        Ok(payload) => payload,
        Err(error) => {
            abandon(&mut socket, close::PROTOCOL).await;
            return Err(Attempt::Protocol(format!("msg2: {error}")));
        }
    };
    let msg2: Msg2 = match serde_json::from_slice(&payload) {
        Ok(msg2) => msg2,
        Err(_) => {
            abandon(&mut socket, close::PROTOCOL).await;
            return Err(Attempt::Protocol("msg2 payload".into()));
        }
    };
    if msg2.proto != PROTOCOL_VERSION || !host_identity_ok(&p.host_id, &p.host_noise_pk, &msg2) {
        abandon(&mut socket, close::PROTOCOL).await;
        return Err(if msg2.proto != PROTOCOL_VERSION {
            Attempt::Protocol(format!("tunnel version {}", msg2.proto))
        } else {
            Attempt::HostIdentity
        });
    }
    let Some(handshake_hash) = initiator.handshake_hash() else {
        abandon(&mut socket, close::PROTOCOL).await;
        return Err(Attempt::Protocol("handshake incomplete".into()));
    };
    let transport = match initiator.into_transport() {
        Ok(transport) => transport,
        Err(error) => {
            abandon(&mut socket, close::PROTOCOL).await;
            return Err(Attempt::Protocol(format!("noise: {error}")));
        }
    };
    Ok(Handshaken {
        socket,
        transport,
        msg2,
        handshake_hash,
    })
}

/// The hostId names the Host's Ed25519 identity; msg2 must carry that
/// identity and its signature over the Noise key the handshake ran against.
fn host_identity_ok(host_id: &str, host_noise_pk: &[u8; 32], msg2: &Msg2) -> bool {
    let (Ok(host_pk), Ok(sig)) = (
        b64u_decode_array::<32>(&msg2.host_pk),
        b64u_decode_array::<64>(&msg2.noise_sig),
    ) else {
        return false;
    };
    host_id_from_pk(&host_pk) == host_id && verify_noise_binding(&host_pk, host_noise_pk, &sig)
}

fn host_info(msg2: &Msg2) -> HostInfo {
    HostInfo {
        host_version: msg2.host_version.clone(),
        build_id: msg2.build_id.clone(),
        host_name: msg2.host_name.clone(),
    }
}

/// The next CTRL message before `ready`; the tunnel's end as an error.
async fn next_setup(
    tunnel: &Tunnel,
    setup: &mut mpsc::UnboundedReceiver<Ctrl>,
    timeout: Duration,
) -> Result<Option<Ctrl>, CloseReason> {
    match tokio::time::timeout(timeout, setup.recv()).await {
        Err(_) => Ok(None),
        Ok(Some(ctrl)) => Ok(Some(ctrl)),
        Ok(None) => Err(tunnel.closed().await),
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ─── Pairing ────────────────────────────────────────────────────────────

/// A pairing whose handshake is done: show [`Pairing::sas`] (link pairing)
/// and wait for the Host user's decision. Dropping it closes the connection.
pub struct Pairing {
    /// The six-digit code both sides show. An account pairing has one too,
    /// but the Host shows none (the ticket vouches for the account), so the
    /// app does not either.
    pub sas: String,
    pub host_name: String,
    pub host_id: String,
    tunnel: Tunnel,
    setup: mpsc::UnboundedReceiver<Ctrl>,
    host_noise_pk: [u8; 32],
    device_key: [u8; 32],
    token: [u8; 32],
    link_relays: Vec<RelayRoute>,
    shell_origin: Option<String>,
    timings: Timings,
}

impl std::fmt::Debug for Pairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pairing")
            .field("sas", &self.sas)
            .field("host_name", &self.host_name)
            .field("host_id", &self.host_id)
            .finish_non_exhaustive()
    }
}

/// A pairing link: the payload and the page origin it was opened from.
fn parse_link(link: &str) -> Result<(PairingLink, Option<String>), Error> {
    let link = link.trim();
    let parsed = PairingLink::decode(link).map_err(|error| {
        // Never the payload's text: it carries the pairing secret.
        Error::InvalidLink(
            match error {
                PairingError::NotPairingLink => "not a pairing link",
                PairingError::Encoding => "the link is not valid base64url",
                PairingError::Version(_) => "unsupported pairing link version",
                _ => "the link's payload is not valid",
            }
            .to_string(),
        )
    })?;
    let page = link.split_once('#').map_or("", |(page, _)| page);
    let shell_origin = if page.is_empty() {
        None
    } else {
        url::Url::parse(page)
            .ok()
            .and_then(|url| normalize_origin(&url.origin().ascii_serialization()).ok())
    };
    // Page binding (§9.3): a SpaceRing page origin names its Host.
    if let Some(label) = shell_origin.as_deref().and_then(catalog::page_host_label) {
        if is_valid_host_id(&label) && label != parsed.host_id {
            return Err(Error::InvalidLink(
                "the link names another computer than its page".into(),
            ));
        }
    }
    Ok((parsed, shell_origin))
}

/// Rounds of knocking again on a refused gate: with the first, three
/// failures of the relay's five a minute per address (`PAIR_GATE_FAILURES_PER_MINUTE`).
const GATE_REFUSED_RETRIES: u32 = 2;

const PAIR_ERROR_ORDER: [Kind; 8] = [
    // Every relay reaches the same Host: one wrong identity means the link
    // itself is bad, whatever the other relays answered.
    Kind::HostIdentity,
    Kind::Superseded,
    Kind::Credential,
    // A limit says more than another relay's "not here".
    Kind::OverLimit,
    Kind::RateLimited,
    Kind::HostOffline,
    Kind::Protocol,
    Kind::Unreachable,
];

fn pick_pairing_kind(errors: &[Attempt]) -> (Kind, String) {
    for kind in PAIR_ERROR_ORDER {
        if let Some(hit) = errors.iter().find(|e| e.kind() == kind) {
            return (kind, hit.describe());
        }
    }
    match errors.first() {
        Some(first) => (Kind::Unreachable, first.describe()),
        None => (Kind::Unreachable, "no relay".into()),
    }
}

/// Parses a pairing link (`<origin>/?hl=..#pair=<b64u json>`), races the
/// listed relays (§9.3), runs the `IKpsk1` handshake and returns once msg2
/// is valid and CTRL `pair.pending` arrived.
pub async fn begin_pairing(link: &str, opts: PairOptions) -> Result<Pairing, Error> {
    let (link, shell_origin) = parse_link(link)?;
    if unix_now() >= link.exp {
        return Err(Error::LinkExpired);
    }
    let host_noise_pk = link
        .host_noise_pk_bytes()
        .map_err(|_| Error::InvalidLink("hostNoisePk".into()))?;
    let secret = link
        .secret()
        .map_err(|_| Error::InvalidLink("secret".into()))?;
    let device_key = match &opts.device_key {
        Some(key) => key.private_bytes(),
        None => generate_x25519_private_key(),
    };
    // One token per pairing; the Host stores only its hash.
    let token: [u8; 32] = rand::random();
    let msg1 = serde_json::to_vec(&Msg1Pair {
        proto: vec![PROTOCOL_VERSION],
        name: opts.device_name.clone(),
        ua: opts.user_agent.clone(),
        token_hash: token_hash(&token),
    })
    .map_err(|e| Error::Protocol(e.to_string()))?;
    let params = HandshakeParams {
        host_id: link.host_id.clone(),
        hello: DeviceHello::Pair {
            v: PROTOCOL_VERSION,
            gate: b64u_encode(secret.gate()),
        },
        psk: Some(secret.psk()),
        device_key,
        host_noise_pk,
        msg1,
        timings: opts.timings.clone(),
    };
    drop(secret);
    let relays: Vec<RelayRoute> = link.relays.iter().cloned().map(RelayRoute::from).collect();

    let started = tokio::time::Instant::now();
    // Rounds in which every relay refused the gate: each counts against the
    // relay's pairing failures per address (§7, 5 a minute, then 4429).
    let mut refused_rounds = 0u32;
    let won = loop {
        let outcome = race(&relays, params.timings.stagger, |relay, accepted| {
            let params = &params;
            async move { handshake_on_relay(&relay, &accepted, params).await }
        })
        .await;
        let errors = match outcome {
            Ok(won) => break won,
            Err(errors) => errors,
        };
        let (mut kind, detail) = pick_pairing_kind(&errors);
        if kind == Kind::Credential {
            refused_rounds += 1;
        } else if kind == Kind::RateLimited && refused_rounds > 0 {
            // Limited for the refusals before: the link is what is wrong.
            kind = Kind::Credential;
        }
        // The relay learns of a freshly armed gate (and of the Host's first
        // device list) asynchronously: knock again for a few seconds, but
        // knock on a refused gate only a couple of times, well under the
        // relay's limit, which would keep this network from pairing for a
        // minute (a link whose code was replaced is refused every time).
        let retry = match kind {
            Kind::Credential => refused_rounds <= GATE_REFUSED_RETRIES,
            Kind::HostOffline => true,
            _ => false,
        } && started.elapsed() + params.timings.gate_retry_pause
            < params.timings.gate_retry_window
            && unix_now() < link.exp;
        if retry {
            tokio::time::sleep(params.timings.gate_retry_pause).await;
            continue;
        }
        tracing::debug!(target: "codeg_lib::relay_client::client", %detail, "pairing found no relay");
        return Err(match kind {
            Kind::HostIdentity => Error::HostIdentity,
            Kind::Superseded => Error::PairingUsed,
            Kind::Credential => Error::LinkExpired,
            Kind::OverLimit => Error::OverLimit,
            Kind::RateLimited => Error::RateLimited,
            Kind::HostOffline => Error::HostOffline,
            Kind::Protocol => Error::Protocol(detail),
            _ => Error::Unreachable(detail),
        });
    };

    await_pending(
        won,
        PairingSetup {
            host_id: link.host_id.clone(),
            host_name: link.name.clone(),
            host_noise_pk,
            device_key,
            token,
            relays,
            shell_origin,
        },
        opts,
    )
    .await
}

/// What a pairing whose handshake won needs to become a [`Pairing`].
struct PairingSetup {
    host_id: String,
    /// The name to show until the Host names itself.
    host_name: String,
    host_noise_pk: [u8; 32],
    device_key: [u8; 32],
    token: [u8; 32],
    /// The relays raced, kept when `pair.ok` lists none.
    relays: Vec<RelayRoute>,
    shell_origin: Option<String>,
}

/// Starts the tunnel on the handshake that won and waits for the Host's
/// `pair.pending` (§9.3 step 5): from then on its user decides.
async fn await_pending(
    won: Handshaken,
    setup_info: PairingSetup,
    opts: PairOptions,
) -> Result<Pairing, Error> {
    let sas = sas_code(&won.handshake_hash);
    let info = host_info(&won.msg2);
    let (tunnel, mut setup) = tunnel::spawn(
        won.socket,
        won.transport,
        Mode::Pair,
        info.clone(),
        setup_info.relays.clone(),
        opts.visible,
        opts.timings.clone(),
    );
    match next_setup(&tunnel, &mut setup, opts.timings.pending_timeout).await {
        Ok(Some(Ctrl::PairPending)) => {}
        Ok(Some(Ctrl::PairDenied { reason })) => return Err(Error::Denied { reason }),
        Ok(Some(_)) => {
            return Err(Error::Protocol(
                "unexpected CTRL before pair.pending".into(),
            ))
        }
        Ok(None) => return Err(Error::Unreachable("no pair.pending from the host".into())),
        Err(reason) => return Err(setup_error(reason)),
    }
    let host_name = if info.host_name.is_empty() {
        setup_info.host_name
    } else {
        info.host_name
    };
    Ok(Pairing {
        sas,
        host_name,
        host_id: setup_info.host_id,
        tunnel,
        setup,
        host_noise_pk: setup_info.host_noise_pk,
        device_key: setup_info.device_key,
        token: setup_info.token,
        link_relays: setup_info.relays,
        shell_origin: setup_info.shell_origin,
        timings: opts.timings,
    })
}

// ─── Account pairing ────────────────────────────────────────────────────

const ACCOUNT_ERROR_ORDER: [Kind; 10] = [
    // The relay the Host is on, or the Host itself, said what is wrong:
    // that goes before every other relay's "not here".
    Kind::HostIdentity,
    Kind::HostOutdated,
    Kind::Credential,
    Kind::OverLimit,
    Kind::UnknownDevice,
    Kind::RateLimited,
    // An old relay cannot tell whether it has the Host: with every other
    // relay saying "not here", the Host is most likely on it.
    Kind::RelayOutdated,
    Kind::HostOffline,
    Kind::Protocol,
    Kind::Unreachable,
];

fn pick_account_error(errors: &[Attempt]) -> Error {
    for kind in ACCOUNT_ERROR_ORDER {
        let Some(hit) = errors.iter().find(|e| e.kind() == kind) else {
            continue;
        };
        return match kind {
            Kind::HostIdentity => Error::HostIdentity,
            Kind::HostOutdated => Error::HostOutdated,
            Kind::Credential => Error::TicketRefused,
            // 4403 here is a limit of the Host's plan, not a removed device.
            Kind::OverLimit | Kind::UnknownDevice => Error::OverLimit,
            Kind::RateLimited => Error::RateLimited,
            Kind::RelayOutdated => Error::RelayOutdated,
            Kind::HostOffline => Error::HostOffline,
            Kind::Protocol => Error::Protocol(hit.describe()),
            _ => Error::Unreachable(hit.describe()),
        };
    }
    match errors.first() {
        Some(first) => Error::Unreachable(first.describe()),
        None => Error::Unreachable("no relay".into()),
    }
}

/// Pairs with a computer of the person's SpaceRing account (§5, §8.5,
/// §9.2): dials `target.relays` in order with the `account` hello and the
/// ticket, runs `Noise_IK` against the computer's listed Noise key with the
/// ticket in msg1, checks msg2's identity like a link pairing, and returns
/// once the Host sent `pair.pending`. The rest is a link pairing's
/// ([`Pairing::wait_approval`]).
///
/// No round is repeated: the ticket is good once (the Host spends it before
/// msg2), so trying again means a new ticket, which is the caller's to ask
/// for. [`Error::TicketRefused`] says exactly that.
pub async fn begin_account_pairing(
    target: AccountTarget,
    opts: PairOptions,
) -> Result<Pairing, Error> {
    if !is_valid_host_id(&target.host_id) {
        return Err(Error::InvalidRequest("not a computer's hostId".into()));
    }
    if target.relays.is_empty() {
        return Err(Error::Unreachable("no relay to dial".into()));
    }
    let device_key = target.device_key.private_bytes();
    // One token per pairing; the Host stores only its hash.
    let token: [u8; 32] = rand::random();
    let msg1 = serde_json::to_vec(&Msg1Account {
        proto: vec![PROTOCOL_VERSION],
        name: opts.device_name.clone(),
        ua: opts.user_agent.clone(),
        token_hash: token_hash(&token),
        ticket: target.ticket.clone(),
    })
    .map_err(|e| Error::Protocol(e.to_string()))?;
    let params = HandshakeParams {
        host_id: target.host_id.clone(),
        hello: DeviceHello::Account {
            v: PROTOCOL_VERSION,
            ticket: target.ticket.clone(),
        },
        psk: None,
        device_key,
        host_noise_pk: target.host_noise_pk,
        msg1,
        timings: opts.timings.clone(),
    };
    let outcome = race(&target.relays, params.timings.stagger, |relay, accepted| {
        let params = &params;
        async move { handshake_on_relay(&relay, &accepted, params).await }
    })
    .await;
    let won = match outcome {
        Ok(won) => won,
        Err(errors) => {
            let error = pick_account_error(&errors);
            tracing::debug!(
                target: "codeg_lib::relay_client::client",
                code = error.code(),
                "account pairing found no relay"
            );
            return Err(error);
        }
    };
    await_pending(
        won,
        PairingSetup {
            host_id: target.host_id,
            host_name: target.host_name,
            host_noise_pk: target.host_noise_pk,
            device_key,
            token,
            relays: target.relays,
            shell_origin: target.shell_origin,
        },
        opts,
    )
    .await
}

/// A tunnel that ended before `ready`.
fn setup_error(reason: CloseReason) -> Error {
    match reason {
        CloseReason::Revoked { reason } => Error::Revoked { reason },
        CloseReason::Protocol { detail } => Error::Protocol(detail),
        other => Error::TunnelClosed(other.describe()),
    }
}

impl Pairing {
    /// Waits for the Host user's decision: `pair.ok` (then `ready`) gives the
    /// credentials to store and the tunnel — ready, or already closed when
    /// the connection ended between `pair.ok` and `ready` (resume it with
    /// the credentials); `pair.denied` is [`Error::Denied`]. Dropping the
    /// future closes the connection.
    pub async fn wait_approval(mut self) -> Result<(Credentials, Tunnel), Error> {
        let decision =
            match next_setup(&self.tunnel, &mut self.setup, self.timings.approval_timeout).await {
                Ok(Some(decision)) => decision,
                Ok(None) => {
                    return Err(Error::Denied {
                        reason: codeg_relay_proto::reason::TIMEOUT.to_string(),
                    })
                }
                Err(reason) => return Err(setup_error(reason)),
            };
        let (tag, relays) = match decision {
            Ctrl::PairOk { tag, relays } => (tag, relays),
            Ctrl::PairDenied { reason } => return Err(Error::Denied { reason }),
            _ => {
                return Err(Error::Protocol(
                    "unexpected CTRL instead of a decision".into(),
                ))
            }
        };
        // The Host has stored this device with `pair.ok`: from here on the
        // credentials are good even if `ready` never comes (as the Shell
        // keeps its record at `pair.ok`), so a tunnel that ends now is
        // handed over closed and the caller resumes it. Only a revocation
        // in between makes them worthless.
        match next_setup(&self.tunnel, &mut self.setup, self.timings.ready_timeout).await {
            Ok(Some(Ctrl::Ready { .. })) => {}
            Err(CloseReason::Revoked { reason }) => return Err(Error::Revoked { reason }),
            Ok(Some(_)) => {
                tracing::warn!(
                    target: "codeg_lib::relay_client::client",
                    "unexpected CTRL instead of ready after pair.ok; resuming later"
                );
                self.tunnel.close();
            }
            Ok(None) | Err(_) => {
                tracing::warn!(
                    target: "codeg_lib::relay_client::client",
                    "no ready after pair.ok; resuming later"
                );
                self.tunnel.close();
            }
        }
        let ready_name = self.tunnel.host_info().host_name;
        let relays: Vec<RelayRoute> = if relays.is_empty() {
            self.link_relays.clone()
        } else {
            relays.into_iter().map(RelayRoute::from).collect()
        };
        let credentials = Credentials {
            host_id: self.host_id.clone(),
            host_noise_pk: self.host_noise_pk,
            device_private_key: self.device_key,
            tag,
            token: b64u_encode(self.token),
            relays,
            host_name: if ready_name.is_empty() {
                self.host_name.clone()
            } else {
                ready_name
            },
            shell_origin: self.shell_origin.clone(),
        };
        Ok((credentials, self.tunnel.clone()))
    }
}

// ─── Resume ─────────────────────────────────────────────────────────────

/// Reconnects to a paired Host (§9.4) over the stored relays (raced like
/// pairing), with the §13.4 catalog fallback on a SpaceRing page origin.
/// The Host's `auth.fail`, or 4403 from every relay, is [`Error::Revoked`].
pub async fn resume(creds: &Credentials) -> Result<Tunnel, Error> {
    resume_with(creds, ResumeOptions::default()).await
}

/// [`resume`] with options.
pub async fn resume_with(creds: &Credentials, opts: ResumeOptions) -> Result<Tunnel, Error> {
    let token = b64u_decode_array::<32>(&creds.token)
        .map_err(|_| Error::Protocol("the stored device token is unreadable".into()))?;
    if creds.relays.is_empty() {
        return Err(Error::Unreachable("no relay stored".into()));
    }
    let msg1 = serde_json::to_vec(&Msg1Resume {
        proto: vec![PROTOCOL_VERSION],
        tag: creds.tag.clone(),
    })
    .map_err(|e| Error::Protocol(e.to_string()))?;
    let params = ResumeParams {
        handshake: HandshakeParams {
            host_id: creds.host_id.clone(),
            hello: DeviceHello::Resume {
                v: PROTOCOL_VERSION,
                tag: creds.tag.clone(),
                token: b64u_encode(token),
            },
            psk: None,
            device_key: creds.device_private_key,
            host_noise_pk: creds.host_noise_pk,
            msg1,
            timings: opts.timings.clone(),
        },
        relays: creds.relays.clone(),
        visible: opts.visible,
    };
    let errors = match resume_round(&creds.relays, &params).await {
        Ok(tunnel) => return Ok(tunnel),
        Err(errors) => errors,
    };
    if let Some(Attempt::AuthFail(reason)) = errors.iter().find(|e| e.kind() == Kind::FromHost) {
        return Err(Error::Revoked {
            reason: reason.clone(),
        });
    }
    let elsewhere = errors
        .iter()
        .any(|e| matches!(e.kind(), Kind::HostOffline | Kind::Unreachable));
    if elsewhere && opts.catalog {
        if let Some(origin) = creds.shell_origin.as_deref() {
            match resume_via_catalog(origin, creds, &params).await {
                CatalogOutcome::Found(tunnel) => return Ok(tunnel),
                CatalogOutcome::Revoked(reason) => return Err(Error::Revoked { reason }),
                CatalogOutcome::Nothing => {}
            }
        }
    }
    Err(pick_resume_error(&errors))
}

struct ResumeParams {
    handshake: HandshakeParams,
    relays: Vec<RelayRoute>,
    visible: bool,
}

async fn resume_round(
    relays: &[RelayRoute],
    params: &ResumeParams,
) -> Result<Tunnel, Vec<Attempt>> {
    race(
        relays,
        params.handshake.timings.stagger,
        |relay, accepted| async move { resume_on_relay(&relay, &accepted, params).await },
    )
    .await
}

async fn resume_on_relay(
    relay: &RelayRoute,
    accepted: &Accepted,
    params: &ResumeParams,
) -> Result<Tunnel, Attempt> {
    let p = &params.handshake;
    let won = handshake_on_relay(relay, accepted, p).await?;
    let (tunnel, mut setup) = tunnel::spawn(
        won.socket,
        won.transport,
        Mode::Resume,
        host_info(&won.msg2),
        params.relays.clone(),
        params.visible,
        p.timings.clone(),
    );
    // The first transport message decides (§9.4).
    match next_setup(&tunnel, &mut setup, p.timings.ready_timeout).await {
        Ok(Some(Ctrl::Ready { .. })) => Ok(tunnel),
        Ok(Some(Ctrl::AuthFail { reason })) => Err(Attempt::AuthFail(reason)),
        Ok(Some(_)) => Err(Attempt::Protocol("unexpected CTRL instead of ready".into())),
        Ok(None) => Err(Attempt::Timeout("ready")),
        Err(CloseReason::Revoked { reason }) => Err(Attempt::AuthFail(reason)),
        Err(CloseReason::Protocol { detail }) => Err(Attempt::Protocol(detail)),
        Err(CloseReason::Network { code: Some(code) }) => Err(Attempt::Closed(code)),
        Err(other) => Err(Attempt::Network(other.describe())),
    }
}

/// A relay can refuse a device it does not list although the Host knows
/// it (each relay gets only the devices within its own quota), so only the
/// Host's own `auth.fail`, or every relay refusing, means "pair again".
/// Only a relay the Host is on can say more than "not here" (4404), so its
/// limits go before "host offline".
fn pick_resume_error(errors: &[Attempt]) -> Error {
    let refused = |e: &Attempt| matches!(e.kind(), Kind::UnknownDevice | Kind::Credential);
    if !errors.is_empty() && errors.iter().all(refused) {
        return Error::Revoked {
            reason: codeg_relay_proto::reason::UNKNOWN_DEVICE.to_string(),
        };
    }
    if errors.iter().any(|e| e.kind() == Kind::OverLimit) {
        return Error::OverLimit;
    }
    if errors.iter().any(|e| e.kind() == Kind::RateLimited) {
        return Error::RateLimited;
    }
    if errors.iter().any(refused) {
        // Not every relay refused, so the device is known; the relays that
        // have the Host leave it out of their own device list.
        return Error::OverLimit;
    }
    if errors.iter().any(|e| e.kind() == Kind::HostOffline) {
        return Error::HostOffline;
    }
    if let Some(e) = errors.iter().find(|e| e.kind() == Kind::Unreachable) {
        return Error::Unreachable(e.describe());
    }
    match errors
        .iter()
        .find(|e| matches!(e.kind(), Kind::Protocol | Kind::HostIdentity))
    {
        Some(e) => Error::Protocol(e.describe()),
        None => Error::Unreachable("no relay".into()),
    }
}

enum CatalogOutcome {
    Found(Tunnel),
    Revoked(String),
    Nothing,
}

/// The stored relays are a short list; on a SpaceRing page origin, ask it
/// for the whole catalog and try the nodes not tried yet, in batches, the
/// page's region first (§13.4).
async fn resume_via_catalog(
    origin: &str,
    creds: &Credentials,
    params: &ResumeParams,
) -> CatalogOutcome {
    let timings = &params.handshake.timings;
    let Some(page_host) = catalog::spacering_page_host(origin) else {
        return CatalogOutcome::Nothing;
    };
    if !catalog::may_look_up(&creds.host_id, timings.catalog_interval) {
        return CatalogOutcome::Nothing;
    }
    let Some(doc) = catalog::fetch_regions(origin, timings.catalog_timeout).await else {
        return CatalogOutcome::Nothing;
    };
    let tried: HashSet<String> = creds
        .relays
        .iter()
        .map(|relay| normalize_origin(&relay.url).unwrap_or_else(|_| relay.url.clone()))
        .collect();
    let relays: Vec<RelayRoute> = catalog::directory_relays(&doc, &page_host)
        .into_iter()
        .filter(|relay| !tried.contains(&relay.url))
        .collect();
    tracing::debug!(target: "codeg_lib::relay_client::client", nodes = relays.len(), "looking the host up in the relay catalog");
    for batch in relays.chunks(catalog::BATCH) {
        match resume_round(batch, params).await {
            Ok(tunnel) => return CatalogOutcome::Found(tunnel),
            Err(errors) => {
                if let Some(Attempt::AuthFail(reason)) =
                    errors.iter().find(|e| e.kind() == Kind::FromHost)
                {
                    return CatalogOutcome::Revoked(reason.clone());
                }
            }
        }
    }
    CatalogOutcome::Nothing
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(n: usize) -> RelayRoute {
        RelayRoute {
            id: format!("r{n}"),
            url: format!("https://r{n}.example"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_race_staggers_and_the_first_success_wins() {
        let relays: Vec<RelayRoute> = (0..3).map(route).collect();
        let started = tokio::time::Instant::now();
        let won = race(
            &relays,
            Duration::from_millis(300),
            |relay, _accepted| async move {
                match relay.id.as_str() {
                    // Slow failure, then a success that starts 300 ms later.
                    "r0" => {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        Err(Attempt::Closed(close::HOST_OFFLINE))
                    }
                    "r1" => {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        Ok((relay.id, tokio::time::Instant::now()))
                    }
                    _ => panic!("the third relay is never needed"),
                }
            },
        )
        .await
        .expect("a relay wins");
        assert_eq!(won.0, "r1");
        assert_eq!(won.1 - started, Duration::from_millis(400));
    }

    #[tokio::test(start_paused = true)]
    async fn an_accepted_attempt_holds_the_next_back_and_failures_launch_at_once() {
        let relays: Vec<RelayRoute> = (0..3).map(route).collect();
        let started = tokio::time::Instant::now();
        let errors = race(
            &relays,
            Duration::from_millis(300),
            |relay, accepted| async move {
                if relay.id == "r0" {
                    accepted.signal();
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                Err::<(), _>(Attempt::Network(format!(
                    "{} {:?}",
                    relay.id,
                    tokio::time::Instant::now() - started
                )))
            },
        )
        .await
        .expect_err("nothing wins");
        let described: Vec<String> = errors.iter().map(Attempt::describe).collect();
        // r1 waits for r0's handshake to end and starts at once when it
        // fails; r2 keeps to the stagger after r1.
        assert_eq!(described, vec!["r0 2s", "r1 2s", "r2 2.3s"]);
    }

    #[test]
    fn resume_errors_pick_the_most_telling() {
        let revoked = pick_resume_error(&[
            Attempt::Closed(close::REFUSED),
            Attempt::Closed(close::REFUSED),
        ]);
        assert_eq!(revoked.code(), "revoked");
        let over = pick_resume_error(&[
            Attempt::Closed(close::REFUSED),
            Attempt::Closed(close::HOST_OFFLINE),
        ]);
        assert_eq!(over.code(), "over_limit");
        let offline = pick_resume_error(&[
            Attempt::Closed(close::HOST_OFFLINE),
            Attempt::Network("x".into()),
        ]);
        assert_eq!(offline.code(), "host_offline");
        assert_eq!(
            pick_resume_error(&[Attempt::HttpStatus(429)]).code(),
            "rate_limited"
        );
    }

    #[test]
    fn account_errors_pick_what_the_hosts_relay_said() {
        let offline = pick_account_error(&[
            Attempt::Closed(close::HOST_OFFLINE),
            Attempt::Closed(close::HOST_OFFLINE),
        ]);
        assert_eq!(offline.code(), "host_offline");
        let outdated = pick_account_error(&[
            Attempt::Closed(close::HOST_OFFLINE),
            Attempt::Closed(close::HOST_OUTDATED),
        ]);
        assert_eq!(outdated.code(), "host_outdated");
        let refused = pick_account_error(&[
            Attempt::Network("x".into()),
            Attempt::Closed(close::BAD_CREDENTIAL),
        ]);
        assert_eq!(refused.code(), "ticket_refused");
        let old_relay =
            pick_account_error(&[Attempt::RelayOutdated, Attempt::Closed(close::HOST_OFFLINE)]);
        assert_eq!(old_relay.code(), "relay_outdated");
        assert_eq!(
            pick_account_error(&[Attempt::Closed(close::REFUSED)]).code(),
            "over_limit"
        );
        assert_eq!(pick_account_error(&[]).code(), "unreachable");
    }

    #[test]
    fn links_are_bound_to_their_page() {
        assert_eq!(
            parse_link("https://x.example/#nothing").unwrap_err().code(),
            "invalid_link"
        );
    }
}
