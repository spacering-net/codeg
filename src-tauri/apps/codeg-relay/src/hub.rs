//! In-memory routing state: one slot per online Host (its control
//! connection, pairing gate, device list and connections) and the pending
//! Device connections waiting for the Host's data connection.
//!
//! It also holds the ids of the SpaceRing pairing tickets that opened an
//! account pairing, so each ticket is used once on this relay.
//!
//! Nothing here survives a restart. Ending a session drops its gate, device
//! list and tickets (protocol §3.2). Its spliced connections close at once,
//! with two exceptions: a drain keeps them until the drain finishes, and an
//! unexpected end keeps them for a short grace period in which a new login
//! of the same physical link (same continuation key) adopts them.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::ws::WebSocket;
use codeg_relay_proto::{
    close, ct_eq, gate_matches, token_matches, ConnKind, DeviceEntry, DeviceHello, Limits,
    PairTicketClaims, RelayToHost, TOKEN_CLOCK_SKEW_SECS,
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::config::ACCOUNT_TICKETS_MAX;
use crate::jti::JtiLedger;
use crate::limits::{Slot, TokenBucket};
use crate::metrics::{host_tag, Gauges};
use crate::{random_b64u, unix_now};

/// A command for a control connection's task.
#[derive(Debug)]
pub(crate) enum CtlCmd {
    Send(RelayToHost),
    /// Send `error{code, message}` (when given), then close with `code`.
    Close {
        code: u16,
        error: Option<(&'static str, String)>,
    },
}

/// Fires (with the close code) when a session's Device connections must
/// close; the sender being dropped means the same with 1001.
pub(crate) type KillRx = watch::Receiver<Option<u16>>;
type KillTx = watch::Sender<Option<u16>>;

/// Resolves to the close code once `kill` fires.
pub(crate) async fn killed(kill: &mut KillRx) -> u16 {
    match kill.wait_for(Option::is_some).await {
        Ok(code) => {
            let code: Option<u16> = *code;
            code.unwrap_or(close::GOING_AWAY)
        }
        Err(_) => close::GOING_AWAY,
    }
}

/// Two continuation key hashes match only when both logins sent one.
fn same_cont(a: Option<&[u8; 32]>, b: Option<&[u8; 32]>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if ct_eq(a, b))
}

struct ArmedGate {
    /// b64u SHA-256 of the gate, validated as 32 bytes when armed.
    hash: String,
    exp: i64,
}

struct HostSlot {
    session: u64,
    ctl: mpsc::UnboundedSender<CtlCmd>,
    /// Carried over from the earlier session when this one adopted its
    /// spliced connections, so they end with this session.
    kill: KillTx,
    limits: Limits,
    /// SRN: the account of the session's token. An `auth.refresh` must keep
    /// it, so it is the account of the current token too.
    sub: Option<String>,
    /// SRN: the JWKS key id that signed the session's current token.
    kid: Option<String>,
    /// SHA-256 of the login's continuation key.
    cont: Option<[u8; 32]>,
    /// The Host's `hello` carried the `account` cap.
    account: bool,
    gate: Option<ArmedGate>,
    /// tag → b64u tokenHash.
    devices: HashMap<String, String>,
    /// A `devices.sync` was accepted in this session. Until then the empty
    /// device list means "not known yet", so Devices are told the Host is
    /// offline (retry) rather than that they were removed.
    synced: bool,
    pending: HashSet<String>,
    active: HashSet<String>,
    bucket: Arc<TokenBucket>,
}

/// Spliced connections of a session that ended unexpectedly, waiting for a
/// login carrying the same continuation key.
struct Kept {
    /// The session that ended; names this grace period for its timer.
    session: u64,
    cont: [u8; 32],
    /// The key id of the ended session's token.
    kid: Option<String>,
    active: HashSet<String>,
    kill: KillTx,
    bucket: Arc<TokenBucket>,
    until: Instant,
}

/// What a new session takes over from an earlier one of the same link.
struct Adopted {
    active: HashSet<String>,
    kill: KillTx,
    bucket: Arc<TokenBucket>,
}

struct PendingConn {
    host_id: String,
    session: u64,
    ticket: String,
    expires_at: Instant,
    deliver: oneshot::Sender<HostData>,
}

/// A Host data socket on its way to the waiting Device, with its place
/// among the relay's open sockets (`--max-sockets`): the place is given
/// back when the splice drops both, not when the data socket's own task
/// ends at the hand-over.
pub(crate) struct HostData {
    pub ws: WebSocket,
    pub socket: Slot,
}

struct HubInner {
    hosts: HashMap<String, HostSlot>,
    /// By host id. Never present while the same Host has a slot: a login
    /// either adopts or closes what was kept.
    kept: HashMap<String, Kept>,
    pending: HashMap<String, PendingConn>,
    /// Every spliced connection, including those whose session ended
    /// during a drain or a grace period.
    spliced: HashSet<String>,
    next_session: u64,
    /// Kill switches of sessions that ended while draining with spliced
    /// connections still running; fired when the drain finishes.
    lingering: Vec<KillTx>,
    /// `jti`s of the pairing tickets that opened account pairings.
    jtis: JtiLedger,
}

pub(crate) struct Hub {
    inner: Mutex<HubInner>,
}

impl Default for Hub {
    fn default() -> Self {
        Hub::new(ACCOUNT_TICKETS_MAX)
    }
}

/// A freshly authenticated control connection.
pub(crate) struct NewSession {
    pub limits: Limits,
    pub sub: Option<String>,
    /// SRN: the key id that signed the login's token.
    pub kid: Option<String>,
    /// SHA-256 of the continuation key the login carried.
    pub cont: Option<[u8; 32]>,
    /// The `hello` carried the `account` cap.
    pub account: bool,
    pub ctl: mpsc::UnboundedSender<CtlCmd>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Registered {
    pub session: u64,
    /// A live control connection of the same Host was replaced (4409).
    pub replaced: bool,
    /// Spliced connections taken over from the previous session.
    pub adopted: usize,
}

/// How a control session ended, which decides what happens to its spliced
/// connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionEnd {
    /// Close them now: the Host closed normally, or its credential or
    /// limits ended the session.
    Close,
    /// The relay is draining: they stay until the drain finishes.
    Drain,
    /// Unexpected end: they stay until `until` for a login with the same
    /// continuation key.
    Grace { until: Instant },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RegisterError {
    HostLimit,
    Draining,
}

/// Refreshed limits below what a session already uses.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LimitsError {
    HostLimit,
    DeviceLimit { max: u32 },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AdmitError {
    Offline,
    BadGate,
    UnknownDevice,
    OverLimit,
    /// Account pairing with a Host not logged in with an SRN token.
    NotSrn,
    /// Account pairing with a Host that did not send the `account` cap.
    HostOutdated,
    /// Account pairing ticket that does not verify, is for another Host or
    /// account, or was used before.
    BadTicket,
    /// The relay has no JWKS it can verify a pairing ticket with (none
    /// fetched, empty, or too old).
    TicketsUnavailable,
    /// As many account pairing tickets held against replay as allowed.
    TicketsFull,
}

/// Whether a Host can take an account pairing at all (protocol §5, steps
/// before the ticket): online with its device list, logged in with an SRN
/// token and announcing the `account` cap. Returns the session's account.
fn account_host(slot: Option<&HostSlot>) -> Result<&str, AdmitError> {
    let slot = slot.filter(|slot| slot.synced).ok_or(AdmitError::Offline)?;
    let sub = slot.sub.as_deref().ok_or(AdmitError::NotSrn)?;
    if !slot.account {
        return Err(AdmitError::HostOutdated);
    }
    Ok(sub)
}

/// The end of every admission: the connection limit, `conn.open` to the
/// Host, and a pending connection waiting for its data connection.
fn open_conn(
    pending: &mut HashMap<String, PendingConn>,
    host_id: &str,
    slot: &mut HostSlot,
    kind: ConnKind,
    tag: Option<String>,
    ticket_ttl: Duration,
) -> Result<Admitted, AdmitError> {
    if slot.pending.len() + slot.active.len() >= slot.limits.conns as usize {
        return Err(AdmitError::OverLimit);
    }
    let conn_id = random_b64u(16);
    let ticket = random_b64u(32);
    let open = RelayToHost::ConnOpen {
        conn_id: conn_id.clone(),
        ticket: ticket.clone(),
        kind,
        tag,
    };
    if slot.ctl.send(CtlCmd::Send(open)).is_err() {
        return Err(AdmitError::Offline);
    }
    let (deliver, data_rx) = oneshot::channel();
    slot.pending.insert(conn_id.clone());
    let admitted = Admitted {
        conn_id: conn_id.clone(),
        session: slot.session,
        data_rx,
        kill: slot.kill.subscribe(),
        ctl: slot.ctl.clone(),
        bucket: Arc::clone(&slot.bucket),
    };
    pending.insert(
        conn_id,
        PendingConn {
            host_id: host_id.to_owned(),
            session: slot.session,
            ticket,
            expires_at: Instant::now() + ticket_ttl,
            deliver,
        },
    );
    Ok(admitted)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SyncOutcome {
    Synced,
    Rejected {
        max: u32,
    },
    /// The session is gone (replaced in the meantime).
    Stale,
}

/// A Device admitted at the gate: its connection id, the channel the Host's
/// data socket arrives on, and what the splice needs.
pub(crate) struct Admitted {
    pub conn_id: String,
    pub session: u64,
    pub data_rx: oneshot::Receiver<HostData>,
    pub kill: KillRx,
    pub ctl: mpsc::UnboundedSender<CtlCmd>,
    pub bucket: Arc<TokenBucket>,
}

impl HubInner {
    /// Drops a slot's tickets and decides what happens to its spliced
    /// connections. Returns the deadline when they are kept for a re-login.
    fn retire(&mut self, host_id: &str, slot: HostSlot, end: SessionEnd) -> Option<Instant> {
        let HostSlot {
            session,
            kill,
            kid,
            cont,
            pending,
            active,
            bucket,
            ..
        } = slot;
        for conn_id in &pending {
            // Dropping the sender wakes the waiting Device, which closes.
            self.pending.remove(conn_id);
        }
        if !active.is_empty() {
            match end {
                SessionEnd::Drain => {
                    self.lingering.push(kill);
                    return None;
                }
                // Without a continuation key no login could adopt them.
                SessionEnd::Grace { until } => {
                    if let Some(cont) = cont.filter(|_| until > Instant::now()) {
                        let kept = Kept {
                            session,
                            cont,
                            kid,
                            active,
                            kill,
                            bucket,
                            until,
                        };
                        if let Some(old) = self.kept.insert(host_id.to_owned(), kept) {
                            old.kill.send_replace(Some(close::GOING_AWAY));
                        }
                        return Some(until);
                    }
                }
                SessionEnd::Close => {}
            }
        }
        kill.send_replace(Some(close::GOING_AWAY));
        None
    }

    /// A live session replaced by a login of the same link: its tickets go,
    /// its spliced connections move to the new session.
    fn take_over(&mut self, slot: HostSlot) -> Adopted {
        for conn_id in &slot.pending {
            self.pending.remove(conn_id);
        }
        Adopted {
            active: slot.active,
            kill: slot.kill,
            bucket: slot.bucket,
        }
    }
}

impl Hub {
    /// `max_tickets`: [`crate::Tuning::account_tickets_max`].
    pub fn new(max_tickets: usize) -> Hub {
        Hub {
            inner: Mutex::new(HubInner {
                hosts: HashMap::new(),
                kept: HashMap::new(),
                pending: HashMap::new(),
                spliced: HashSet::new(),
                next_session: 0,
                lingering: Vec::new(),
                jtis: JtiLedger::new(max_tickets),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HubInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Installs a freshly authenticated control connection, replacing (4409)
    /// any previous one of the same Host. Connections of the previous
    /// session, live or kept after an unexpected end, are adopted when both
    /// logins carry the same continuation key and closed (1001) otherwise.
    pub fn register(
        &self,
        host_id: &str,
        new: NewSession,
        draining: bool,
    ) -> Result<Registered, RegisterError> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        if draining {
            return Err(RegisterError::Draining);
        }
        // SRN: at most `limits.hosts` Hosts of one account at a time (the
        // same Host replacing itself does not count).
        if let Some(sub) = new.sub.as_deref().filter(|_| new.limits.hosts > 0) {
            let others = inner
                .hosts
                .iter()
                .filter(|(id, slot)| id.as_str() != host_id && slot.sub.as_deref() == Some(sub))
                .count();
            if others >= new.limits.hosts as usize {
                return Err(RegisterError::HostLimit);
            }
        }
        inner.next_session += 1;
        let session = inner.next_session;
        let now = Instant::now();
        let mut adopted = None;
        let replaced = match inner.hosts.remove(host_id) {
            Some(old) => {
                let _ = old.ctl.send(CtlCmd::Close {
                    code: close::REPLACED,
                    error: Some((
                        codeg_relay_proto::code::REPLACED,
                        "replaced by a newer connection of the same host".into(),
                    )),
                });
                if same_cont(old.cont.as_ref(), new.cont.as_ref()) {
                    adopted = Some(inner.take_over(old));
                } else {
                    inner.retire(host_id, old, SessionEnd::Close);
                }
                true
            }
            None => false,
        };
        if let Some(kept) = inner.kept.remove(host_id) {
            let same_link = same_cont(Some(&kept.cont), new.cont.as_ref());
            if adopted.is_none() && now < kept.until && same_link {
                adopted = Some(Adopted {
                    active: kept.active,
                    kill: kept.kill,
                    bucket: kept.bucket,
                });
            } else {
                kept.kill.send_replace(Some(close::GOING_AWAY));
            }
        }
        // Adopted connections count against the new session's limits, keep
        // pacing through the bucket their splices already hold and keep
        // listening on the kill switch they already subscribed to.
        let (active, kill, bucket) = match adopted {
            Some(adopted) => {
                adopted.bucket.set_rate(new.limits.bps);
                (adopted.active, adopted.kill, adopted.bucket)
            }
            None => (
                HashSet::new(),
                watch::channel(None).0,
                Arc::new(TokenBucket::new(new.limits.bps, now)),
            ),
        };
        let adopted_count = active.len();
        inner.hosts.insert(
            host_id.to_owned(),
            HostSlot {
                session,
                ctl: new.ctl,
                kill,
                limits: new.limits,
                sub: new.sub,
                kid: new.kid,
                cont: new.cont,
                account: new.account,
                gate: None,
                devices: HashMap::new(),
                synced: false,
                pending: HashSet::new(),
                active,
                bucket,
            },
        );
        Ok(Registered {
            session,
            replaced,
            adopted: adopted_count,
        })
    }

    /// The control connection of `session` ended. Returns the deadline when
    /// its spliced connections are kept for a re-login; the caller then
    /// calls [`Hub::expire_kept`] at that time.
    pub fn end_session(&self, host_id: &str, session: u64, end: SessionEnd) -> Option<Instant> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        if !inner
            .hosts
            .get(host_id)
            .is_some_and(|slot| slot.session == session)
        {
            return None;
        }
        let slot = inner.hosts.remove(host_id)?;
        inner.retire(host_id, slot, end)
    }

    /// The grace period that began when `session` ended is over: whatever
    /// no login adopted closes (1001).
    pub fn expire_kept(&self, host_id: &str, session: u64) {
        let mut guard = self.lock();
        let inner = &mut *guard;
        if inner
            .kept
            .get(host_id)
            .is_some_and(|kept| kept.session == session)
        {
            if let Some(kept) = inner.kept.remove(host_id) {
                kept.kill.send_replace(Some(close::GOING_AWAY));
            }
        }
    }

    fn with_slot<R>(
        &self,
        host_id: &str,
        session: u64,
        f: impl FnOnce(&mut HostSlot) -> R,
    ) -> Option<R> {
        let mut guard = self.lock();
        guard
            .hosts
            .get_mut(host_id)
            .filter(|slot| slot.session == session)
            .map(f)
    }

    /// `pair.arm`: one gate per Host, replacing any previous one. `exp` is
    /// already clamped by the caller.
    pub fn arm(&self, host_id: &str, session: u64, gate_hash: String, exp: i64) {
        self.with_slot(host_id, session, |slot| {
            slot.gate = Some(ArmedGate {
                hash: gate_hash,
                exp,
            });
        });
    }

    pub fn disarm(&self, host_id: &str, session: u64) {
        self.with_slot(host_id, session, |slot| slot.gate = None);
    }

    /// `devices.sync`: full replacement unless the list is longer than
    /// `limits.devices`, in which case the previous list stays.
    pub fn sync_devices(
        &self,
        host_id: &str,
        session: u64,
        devices: Vec<DeviceEntry>,
    ) -> SyncOutcome {
        self.with_slot(host_id, session, |slot| {
            if devices.len() > slot.limits.devices as usize {
                return SyncOutcome::Rejected {
                    max: slot.limits.devices,
                };
            }
            slot.devices = devices
                .into_iter()
                .map(|entry| (entry.tag, entry.token_hash))
                .collect();
            slot.synced = true;
            SyncOutcome::Synced
        })
        .unwrap_or(SyncOutcome::Stale)
    }

    /// `auth.refresh` was signed with `kid`: the session now depends on that
    /// key.
    pub fn set_kid(&self, host_id: &str, session: u64, kid: Option<String>) {
        self.with_slot(host_id, session, |slot| slot.kid = kid);
    }

    /// The JWKS was refreshed: sessions whose token was signed by a key no
    /// longer in it (a withdrawn, possibly leaked key) are closed (4401), and
    /// connections kept from such a session close too. Returns how many
    /// control connections were told to close.
    pub fn close_unsigned(&self, kids: &HashSet<&str>) -> usize {
        let withdrawn =
            |kid: &Option<String>| kid.as_deref().is_some_and(|kid| !kids.contains(kid));
        let mut guard = self.lock();
        let inner = &mut *guard;
        let mut closed = 0;
        for slot in inner.hosts.values().filter(|slot| withdrawn(&slot.kid)) {
            let _ = slot.ctl.send(CtlCmd::Close {
                code: close::BAD_CREDENTIAL,
                error: Some((
                    codeg_relay_proto::code::BAD_TOKEN,
                    "the key that signed this host's token was withdrawn".into(),
                )),
            });
            closed += 1;
        }
        inner.kept.retain(|_, kept| {
            if withdrawn(&kept.kid) {
                kept.kill.send_replace(Some(close::GOING_AWAY));
                false
            } else {
                true
            }
        });
        closed
    }

    /// Whether a Device connection `conn_id` is waiting for its Host data
    /// connection (only such data connections are worth upgrading).
    pub fn has_pending(&self, conn_id: &str) -> bool {
        self.lock().pending.contains_key(conn_id)
    }

    /// New limits after `auth.refresh`. Refused, with nothing changed, when
    /// the account already has more Hosts online or this Host more synced
    /// devices than the new limits allow (connections above a lower `conns`
    /// just finish).
    pub fn update_limits(
        &self,
        host_id: &str,
        session: u64,
        limits: Limits,
    ) -> Result<(), LimitsError> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let Some(slot) = inner
            .hosts
            .get(host_id)
            .filter(|slot| slot.session == session)
        else {
            return Ok(());
        };
        if let Some(sub) = slot.sub.as_deref().filter(|_| limits.hosts > 0) {
            let online = inner
                .hosts
                .values()
                .filter(|other| other.sub.as_deref() == Some(sub))
                .count();
            if online > limits.hosts as usize {
                return Err(LimitsError::HostLimit);
            }
        }
        if slot.devices.len() > limits.devices as usize {
            return Err(LimitsError::DeviceLimit {
                max: limits.devices,
            });
        }
        if let Some(slot) = inner.hosts.get_mut(host_id) {
            slot.limits = limits;
            slot.bucket.set_rate(limits.bps);
        }
        Ok(())
    }

    /// Checks a Device's first frame against the Host's gate or device list
    /// and the connection limit; on success consumes the gate (pairing),
    /// registers a pending connection and sends the Host `conn.open`.
    /// Account pairings go through [`Hub::admit_account`] instead, once
    /// their ticket verified.
    pub fn admit(
        &self,
        host_id: &str,
        hello: &DeviceHello,
        now_unix: i64,
        ticket_ttl: Duration,
    ) -> Result<Admitted, AdmitError> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let slot = inner
            .hosts
            .get_mut(host_id)
            .filter(|slot| slot.synced)
            .ok_or(AdmitError::Offline)?;
        let (kind, tag) = match hello {
            DeviceHello::Pair { gate, .. } => {
                let valid = slot
                    .gate
                    .as_ref()
                    .is_some_and(|armed| now_unix < armed.exp && gate_matches(gate, &armed.hash));
                if !valid {
                    return Err(AdmitError::BadGate);
                }
                (ConnKind::Pair, None)
            }
            DeviceHello::Resume { tag, token, .. } => {
                let valid = slot
                    .devices
                    .get(tag)
                    .is_some_and(|hash| token_matches(token, hash));
                if !valid {
                    return Err(AdmitError::UnknownDevice);
                }
                (ConnKind::Resume, Some(tag.clone()))
            }
            DeviceHello::Account { .. } => return Err(AdmitError::BadTicket),
        };
        let admitted = open_conn(&mut inner.pending, host_id, slot, kind, tag, ticket_ttl)?;
        if kind == ConnKind::Pair {
            // A match consumes the gate on this relay.
            slot.gate = None;
        }
        Ok(admitted)
    }

    /// The checks of an account pairing that come before its ticket: the
    /// Host is online with its device list, logged in with an SRN token,
    /// announced the `account` cap, and the relay has room for one more
    /// ticket id. Cheap, so a Device that would be refused anyway costs no
    /// signature check.
    pub fn account_ready(&self, host_id: &str) -> Result<(), AdmitError> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        account_host(inner.hosts.get(host_id))?;
        if inner.jtis.is_full(unix_now()) {
            return Err(AdmitError::TicketsFull);
        }
        Ok(())
    }

    /// Admits an account pairing whose ticket verified (protocol §5): the
    /// Host checks of [`Hub::account_ready`] again (it may have changed
    /// while the ticket was checked), the ticket names this Host and the
    /// account of its session's current token, and its `jti` is unused.
    /// Then, as for a pairing, the connection limit and `conn.open`
    /// (without `tag`). The `jti` is recorded in the same step, and only
    /// when `conn.open` went out.
    pub fn admit_account(
        &self,
        host_id: &str,
        claims: &PairTicketClaims,
        now_unix: i64,
        ticket_ttl: Duration,
    ) -> Result<Admitted, AdmitError> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let sub = account_host(inner.hosts.get(host_id))?;
        if claims.hid != host_id || claims.sub != sub {
            return Err(AdmitError::BadTicket);
        }
        if inner.jtis.contains(&claims.jti, now_unix) {
            return Err(AdmitError::BadTicket);
        }
        if inner.jtis.is_full(now_unix) {
            return Err(AdmitError::TicketsFull);
        }
        let slot = inner.hosts.get_mut(host_id).ok_or(AdmitError::Offline)?;
        let admitted = open_conn(
            &mut inner.pending,
            host_id,
            slot,
            ConnKind::Account,
            None,
            ticket_ttl,
        )?;
        // Kept as long as the ticket could still verify somewhere.
        let until = claims.exp.saturating_add(TOKEN_CLOCK_SKEW_SECS);
        inner.jtis.insert(&claims.jti, until);
        Ok(admitted)
    }

    /// A Host data connection presented `ticket` for `conn_id`. Single use:
    /// on success the pending entry is consumed and the connection counts as
    /// spliced. The ticket must belong to the Host's current session and be
    /// unexpired.
    pub fn claim(
        &self,
        conn_id: &str,
        ticket: &str,
        now: Instant,
    ) -> Option<oneshot::Sender<HostData>> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let (host_id, session) = {
            let pending = inner.pending.get(conn_id)?;
            if !ct_eq(pending.ticket.as_bytes(), ticket.as_bytes()) || now >= pending.expires_at {
                return None;
            }
            (pending.host_id.clone(), pending.session)
        };
        let slot = inner
            .hosts
            .get_mut(&host_id)
            .filter(|slot| slot.session == session)?;
        slot.pending.remove(conn_id);
        slot.active.insert(conn_id.to_owned());
        inner.spliced.insert(conn_id.to_owned());
        inner.pending.remove(conn_id).map(|pending| pending.deliver)
    }

    /// The Device gave up waiting. `true` when the connection was still
    /// pending (and is now gone); `false` when a data connection claimed it
    /// in the meantime.
    pub fn cancel_pending(&self, host_id: &str, session: u64, conn_id: &str) -> bool {
        let mut guard = self.lock();
        let inner = &mut *guard;
        if inner.pending.remove(conn_id).is_none() {
            return false;
        }
        if let Some(slot) = inner
            .hosts
            .get_mut(host_id)
            .filter(|slot| slot.session == session)
        {
            slot.pending.remove(conn_id);
        }
        true
    }

    /// A Device connection ended (at any stage). Its quota is released from
    /// whichever session holds it now, which after an adoption is not the
    /// one that admitted it; that session's control channel is returned so
    /// the caller can tell the right Host connection (`None` while the
    /// connection was kept without a session, or already released).
    pub fn conn_finished(
        &self,
        host_id: &str,
        conn_id: &str,
    ) -> Option<mpsc::UnboundedSender<CtlCmd>> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        inner.pending.remove(conn_id);
        inner.spliced.remove(conn_id);
        let kept_empty = inner
            .kept
            .get_mut(host_id)
            .is_some_and(|kept| kept.active.remove(conn_id) && kept.active.is_empty());
        if kept_empty {
            // Nothing left to adopt; no live connection holds its kill
            // switch any more.
            inner.kept.remove(host_id);
        }
        // Connection ids are random and unique, so whichever slot holds the
        // id owns it.
        let slot = inner.hosts.get_mut(host_id)?;
        let pending = slot.pending.remove(conn_id);
        let active = slot.active.remove(conn_id);
        (pending || active).then(|| slot.ctl.clone())
    }

    /// Pending plus spliced connections.
    pub fn conn_count(&self) -> usize {
        let inner = self.lock();
        inner.pending.len() + inner.spliced.len()
    }

    /// Sends `drain` to every Host.
    pub fn begin_drain(&self, grace_ms: u32) {
        let inner = self.lock();
        for slot in inner.hosts.values() {
            let _ = slot.ctl.send(CtlCmd::Send(RelayToHost::Drain { grace_ms }));
        }
    }

    /// The drain is over: close every control and Device connection (4503).
    pub fn finish_drain(&self) {
        let mut guard = self.lock();
        let inner = &mut *guard;
        for slot in inner.hosts.values() {
            let _ = slot.ctl.send(CtlCmd::Close {
                code: close::DRAINING,
                error: Some((
                    codeg_relay_proto::code::DRAINING,
                    "the relay is shutting down".into(),
                )),
            });
            slot.kill.send_replace(Some(close::DRAINING));
        }
        for kill in inner.lingering.drain(..) {
            kill.send_replace(Some(close::DRAINING));
        }
        for (_, kept) in inner.kept.drain() {
            kept.kill.send_replace(Some(close::DRAINING));
        }
    }

    /// Closes every control connection and every connection kept for a
    /// re-login (access key rotated): nothing that logged in with the old
    /// key survives, and no grace period starts.
    pub fn close_all_hosts(&self, code: u16, error: (&'static str, &str)) {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let hosts = std::mem::take(&mut inner.hosts);
        for (host_id, slot) in hosts {
            let _ = slot.ctl.send(CtlCmd::Close {
                code,
                error: Some((error.0, error.1.to_owned())),
            });
            inner.retire(&host_id, slot, SessionEnd::Close);
        }
        for (_, kept) in inner.kept.drain() {
            kept.kill.send_replace(Some(close::GOING_AWAY));
        }
    }

    pub fn gauges(&self) -> Gauges {
        let mut inner = self.lock();
        inner.jtis.prune(unix_now());
        let mut per_host: Vec<(String, usize)> = inner
            .hosts
            .iter()
            .map(|(host_id, slot)| (host_tag(host_id), slot.pending.len() + slot.active.len()))
            .collect();
        per_host.sort();
        Gauges {
            hosts_online: inner.hosts.len(),
            conns_pending: inner.pending.len(),
            conns_spliced: inner.spliced.len(),
            account_tickets: inner.jtis.held(),
            per_host,
            ..Gauges::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_relay_proto::{b64u_encode, token_hash, PairingSecret};

    const HOST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaa";
    const TTL: Duration = Duration::from_secs(10);
    const GRACE: Duration = Duration::from_secs(30);

    fn limits(conns: u32, devices: u32) -> Limits {
        Limits {
            hosts: 0,
            devices,
            conns,
            bps: 0,
        }
    }

    fn new_session(
        limits: Limits,
        sub: Option<&str>,
        cont: Option<[u8; 32]>,
    ) -> (NewSession, mpsc::UnboundedReceiver<CtlCmd>) {
        let (ctl, rx) = mpsc::unbounded_channel();
        let new = NewSession {
            limits,
            sub: sub.map(str::to_owned),
            kid: None,
            cont,
            account: false,
            ctl,
        };
        (new, rx)
    }

    /// Registers without a first `devices.sync`.
    fn register_unsynced(
        hub: &Hub,
        limits: Limits,
        cont: Option<[u8; 32]>,
    ) -> (Registered, mpsc::UnboundedReceiver<CtlCmd>) {
        let (new, rx) = new_session(limits, None, cont);
        (hub.register(HOST, new, false).unwrap(), rx)
    }

    /// Registers and syncs an empty device list.
    fn register_cont(
        hub: &Hub,
        limits: Limits,
        cont: Option<[u8; 32]>,
    ) -> (Registered, mpsc::UnboundedReceiver<CtlCmd>) {
        let (registered, rx) = register_unsynced(hub, limits, cont);
        assert_eq!(
            hub.sync_devices(HOST, registered.session, Vec::new()),
            SyncOutcome::Synced
        );
        (registered, rx)
    }

    fn register(hub: &Hub, limits: Limits) -> (u64, mpsc::UnboundedReceiver<CtlCmd>) {
        let (registered, rx) = register_cont(hub, limits, None);
        (registered.session, rx)
    }

    fn pair_hello(secret: &PairingSecret) -> DeviceHello {
        DeviceHello::Pair {
            v: 1,
            gate: b64u_encode(secret.gate()),
        }
    }

    fn ticket_of(rx: &mut mpsc::UnboundedReceiver<CtlCmd>) -> String {
        match rx.try_recv().unwrap() {
            CtlCmd::Send(RelayToHost::ConnOpen { ticket, .. }) => ticket,
            other => panic!("unexpected {other:?}"),
        }
    }

    /// Pairs a Device and claims its ticket: one spliced connection.
    fn splice_one(hub: &Hub, session: u64, rx: &mut mpsc::UnboundedReceiver<CtlCmd>) -> Admitted {
        let secret = PairingSecret::generate();
        hub.arm(HOST, session, secret.gate_hash_b64u(), i64::MAX);
        let admitted = hub.admit(HOST, &pair_hello(&secret), 0, TTL).unwrap();
        let ticket = ticket_of(rx);
        assert!(hub
            .claim(&admitted.conn_id, &ticket, Instant::now())
            .is_some());
        admitted
    }

    fn fired(admitted: &Admitted) -> Option<u16> {
        *admitted.kill.borrow()
    }

    fn grace() -> SessionEnd {
        SessionEnd::Grace {
            until: Instant::now() + GRACE,
        }
    }

    #[test]
    fn gate_is_single_use_and_expires() {
        let hub = Hub::default();
        let (session, mut rx) = register(&hub, limits(4, 4));
        let secret = PairingSecret::generate();
        hub.arm(HOST, session, secret.gate_hash_b64u(), 1000);
        assert_eq!(
            hub.admit(HOST, &pair_hello(&PairingSecret::generate()), 10, TTL)
                .err(),
            Some(AdmitError::BadGate)
        );
        let admitted = hub.admit(HOST, &pair_hello(&secret), 10, TTL).unwrap();
        match rx.try_recv().unwrap() {
            CtlCmd::Send(RelayToHost::ConnOpen {
                conn_id, kind, tag, ..
            }) => {
                assert_eq!(conn_id, admitted.conn_id);
                assert_eq!(kind, ConnKind::Pair);
                assert_eq!(tag, None);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            hub.admit(HOST, &pair_hello(&secret), 10, TTL).err(),
            Some(AdmitError::BadGate)
        );
        hub.arm(HOST, session, secret.gate_hash_b64u(), 1000);
        assert_eq!(
            hub.admit(HOST, &pair_hello(&secret), 1000, TTL).err(),
            Some(AdmitError::BadGate)
        );
        assert_eq!(
            hub.admit("bbbbbbbbbbbbbbbbbbbbbbbbbb", &pair_hello(&secret), 10, TTL)
                .err(),
            Some(AdmitError::Offline)
        );
    }

    #[test]
    fn resume_checks_the_synced_token() {
        let hub = Hub::default();
        let (session, _rx) = register(&hub, limits(4, 2));
        let token = [7u8; 32];
        let outcome = hub.sync_devices(
            HOST,
            session,
            vec![DeviceEntry {
                tag: "t1".into(),
                token_hash: token_hash(&token),
            }],
        );
        assert_eq!(outcome, SyncOutcome::Synced);
        let good = DeviceHello::Resume {
            v: 1,
            tag: "t1".into(),
            token: b64u_encode(token),
        };
        assert!(hub.admit(HOST, &good, 0, TTL).is_ok());
        let bad = DeviceHello::Resume {
            v: 1,
            tag: "t1".into(),
            token: b64u_encode([8u8; 32]),
        };
        assert_eq!(
            hub.admit(HOST, &bad, 0, TTL).err(),
            Some(AdmitError::UnknownDevice)
        );
        let unknown = DeviceHello::Resume {
            v: 1,
            tag: "t2".into(),
            token: b64u_encode(token),
        };
        assert_eq!(
            hub.admit(HOST, &unknown, 0, TTL).err(),
            Some(AdmitError::UnknownDevice)
        );
        let three = (0..3)
            .map(|n| DeviceEntry {
                tag: format!("t{n}"),
                token_hash: token_hash(&token),
            })
            .collect();
        assert_eq!(
            hub.sync_devices(HOST, session, three),
            SyncOutcome::Rejected { max: 2 }
        );
        // The previous list is kept.
        assert!(hub.admit(HOST, &good, 0, TTL).is_ok());
    }

    #[test]
    fn before_the_first_sync_the_host_counts_as_offline() {
        let hub = Hub::default();
        let (registered, _rx) = register_unsynced(&hub, limits(4, 1), None);
        let session = registered.session;
        let secret = PairingSecret::generate();
        hub.arm(HOST, session, secret.gate_hash_b64u(), i64::MAX);
        let resume = DeviceHello::Resume {
            v: 1,
            tag: "t".into(),
            token: b64u_encode([1u8; 32]),
        };
        assert_eq!(
            hub.admit(HOST, &resume, 0, TTL).err(),
            Some(AdmitError::Offline)
        );
        assert_eq!(
            hub.admit(HOST, &pair_hello(&secret), 0, TTL).err(),
            Some(AdmitError::Offline)
        );
        // A rejected list is not a first sync.
        let two = (0..2)
            .map(|n| DeviceEntry {
                tag: format!("t{n}"),
                token_hash: token_hash(&[1u8; 32]),
            })
            .collect();
        assert_eq!(
            hub.sync_devices(HOST, session, two),
            SyncOutcome::Rejected { max: 1 }
        );
        assert_eq!(
            hub.admit(HOST, &resume, 0, TTL).err(),
            Some(AdmitError::Offline)
        );
        // An empty list is: unknown devices are refused from now on.
        assert_eq!(
            hub.sync_devices(HOST, session, Vec::new()),
            SyncOutcome::Synced
        );
        assert_eq!(
            hub.admit(HOST, &resume, 0, TTL).err(),
            Some(AdmitError::UnknownDevice)
        );
        assert!(hub.admit(HOST, &pair_hello(&secret), 0, TTL).is_ok());
    }

    #[test]
    fn tickets_are_single_use_and_bound_to_the_session() {
        let hub = Hub::default();
        let (session, mut rx) = register(&hub, limits(4, 4));
        let secret = PairingSecret::generate();
        hub.arm(HOST, session, secret.gate_hash_b64u(), i64::MAX);
        let admitted = hub.admit(HOST, &pair_hello(&secret), 0, TTL).unwrap();
        let ticket = ticket_of(&mut rx);
        let now = Instant::now();
        assert!(hub.claim(&admitted.conn_id, "wrong", now).is_none());
        assert!(hub.claim(&admitted.conn_id, &ticket, now + TTL).is_none());
        assert!(hub.claim(&admitted.conn_id, &ticket, now).is_some());
        assert!(hub.claim(&admitted.conn_id, &ticket, now).is_none());
        assert_eq!(hub.conn_count(), 1);
        assert!(hub.conn_finished(HOST, &admitted.conn_id).is_some());
        assert_eq!(hub.conn_count(), 0);
        assert!(hub.conn_finished(HOST, &admitted.conn_id).is_none());

        // A ticket of a replaced session is void.
        hub.arm(HOST, session, secret.gate_hash_b64u(), i64::MAX);
        let admitted = hub.admit(HOST, &pair_hello(&secret), 0, TTL).unwrap();
        let ticket = ticket_of(&mut rx);
        let (_session2, _rx2) = register(&hub, limits(4, 4));
        assert!(hub
            .claim(&admitted.conn_id, &ticket, Instant::now())
            .is_none());
        assert!(matches!(
            rx.try_recv().unwrap(),
            CtlCmd::Close {
                code: close::REPLACED,
                ..
            }
        ));
    }

    #[test]
    fn conn_limit_counts_pending_and_spliced() {
        let hub = Hub::default();
        let (session, _rx) = register(&hub, limits(1, 4));
        let token = [1u8; 32];
        hub.sync_devices(
            HOST,
            session,
            vec![DeviceEntry {
                tag: "t".into(),
                token_hash: token_hash(&token),
            }],
        );
        let hello = DeviceHello::Resume {
            v: 1,
            tag: "t".into(),
            token: b64u_encode(token),
        };
        let first = hub.admit(HOST, &hello, 0, TTL).unwrap();
        assert_eq!(
            hub.admit(HOST, &hello, 0, TTL).err(),
            Some(AdmitError::OverLimit)
        );
        assert!(hub.cancel_pending(HOST, session, &first.conn_id));
        assert!(!hub.cancel_pending(HOST, session, &first.conn_id));
        assert!(hub.admit(HOST, &hello, 0, TTL).is_ok());
    }

    #[test]
    fn host_limit_per_sub() {
        let hub = Hub::default();
        let lim = Limits {
            hosts: 1,
            devices: 4,
            conns: 4,
            bps: 0,
        };
        let (new, _rx) = new_session(lim, Some("7"), None);
        hub.register(HOST, new, false).unwrap();
        let (new, _rx2) = new_session(lim, Some("7"), None);
        assert_eq!(
            hub.register("bbbbbbbbbbbbbbbbbbbbbbbbbb", new, false),
            Err(RegisterError::HostLimit)
        );
        // The same host may replace itself.
        let (new, _rx3) = new_session(lim, Some("7"), None);
        assert!(hub.register(HOST, new, false).is_ok());
        let (new, _rx4) = new_session(lim, Some("8"), None);
        assert!(hub
            .register("cccccccccccccccccccccccccc", new, false)
            .is_ok());
    }

    #[test]
    fn lower_limits_are_refused_above_current_use() {
        let hub = Hub::default();
        let lim = Limits {
            hosts: 2,
            devices: 4,
            conns: 4,
            bps: 0,
        };
        let other = "bbbbbbbbbbbbbbbbbbbbbbbbbb";
        let (new, _rx) = new_session(lim, Some("7"), None);
        let first = hub.register(HOST, new, false).unwrap().session;
        let (new, _rx2) = new_session(lim, Some("7"), None);
        let second = hub.register(other, new, false).unwrap().session;
        let one_host = Limits { hosts: 1, ..lim };
        assert_eq!(
            hub.update_limits(HOST, first, one_host),
            Err(LimitsError::HostLimit)
        );
        hub.end_session(HOST, first, SessionEnd::Close);
        assert_eq!(hub.update_limits(other, second, one_host), Ok(()));

        let token = [1u8; 32];
        let two = (0..2)
            .map(|n| DeviceEntry {
                tag: format!("t{n}"),
                token_hash: token_hash(&token),
            })
            .collect();
        assert_eq!(hub.sync_devices(other, second, two), SyncOutcome::Synced);
        let one_device = Limits {
            devices: 1,
            ..one_host
        };
        assert_eq!(
            hub.update_limits(other, second, one_device),
            Err(LimitsError::DeviceLimit { max: 1 })
        );
        let two_devices = Limits {
            devices: 2,
            ..one_host
        };
        assert_eq!(hub.update_limits(other, second, two_devices), Ok(()));
    }

    #[tokio::test]
    async fn ending_a_session_kills_its_connections() {
        let hub = Hub::default();
        let (session, _rx) = register(&hub, limits(4, 4));
        let secret = PairingSecret::generate();
        hub.arm(HOST, session, secret.gate_hash_b64u(), i64::MAX);
        let mut admitted = hub.admit(HOST, &pair_hello(&secret), 0, TTL).unwrap();
        hub.end_session(HOST, session, SessionEnd::Close);
        assert_eq!(killed(&mut admitted.kill).await, close::GOING_AWAY);
        assert!((&mut admitted.data_rx).await.is_err());
        assert_eq!(hub.gauges().hosts_online, 0);
        assert_eq!(hub.conn_count(), 0);
    }

    #[test]
    fn grace_keeps_spliced_connections_for_the_same_link() {
        let hub = Hub::default();
        let cont = Some([5u8; 32]);
        let (first, mut rx) = register_cont(&hub, limits(1, 4), cont);
        let kept = splice_one(&hub, first.session, &mut rx);
        let token = [2u8; 32];
        let entry = DeviceEntry {
            tag: "t".into(),
            token_hash: token_hash(&token),
        };
        hub.sync_devices(HOST, first.session, vec![entry.clone()]);

        assert!(hub.end_session(HOST, first.session, grace()).is_some());
        assert_eq!(fired(&kept), None);
        assert_eq!(hub.gauges().hosts_online, 0);
        assert_eq!(hub.conn_count(), 1);
        // Nobody is logged in: new Devices hear "offline".
        let resume = DeviceHello::Resume {
            v: 1,
            tag: "t".into(),
            token: b64u_encode(token),
        };
        assert_eq!(
            hub.admit(HOST, &resume, 0, TTL).err(),
            Some(AdmitError::Offline)
        );

        // The same link logs in again and adopts the connection.
        let (second, mut rx2) = register_cont(&hub, limits(1, 4), cont);
        assert_eq!(second.adopted, 1);
        assert!(!second.replaced);
        assert_eq!(fired(&kept), None);
        hub.sync_devices(HOST, second.session, vec![entry]);
        // It counts against the new session's `conns` …
        assert_eq!(
            hub.admit(HOST, &resume, 0, TTL).err(),
            Some(AdmitError::OverLimit)
        );
        // … and is released from it, telling the new session.
        assert!(hub.conn_finished(HOST, &kept.conn_id).is_some());
        assert!(hub.admit(HOST, &resume, 0, TTL).is_ok());
        assert!(matches!(
            rx2.try_recv().unwrap(),
            CtlCmd::Send(RelayToHost::ConnOpen { .. })
        ));
    }

    #[test]
    fn adopted_connections_end_with_the_adopting_session() {
        let hub = Hub::default();
        let cont = Some([5u8; 32]);
        let (first, mut rx) = register_cont(&hub, limits(4, 4), cont);
        let kept = splice_one(&hub, first.session, &mut rx);
        hub.end_session(HOST, first.session, grace());
        let (second, _rx2) = register_cont(&hub, limits(4, 4), cont);
        assert_eq!(second.adopted, 1);
        // An unexpected end again keeps them once more …
        assert!(hub.end_session(HOST, second.session, grace()).is_some());
        assert_eq!(fired(&kept), None);
        let (third, _rx3) = register_cont(&hub, limits(4, 4), cont);
        assert_eq!(third.adopted, 1);
        // … and a clean end closes them.
        assert_eq!(
            hub.end_session(HOST, third.session, SessionEnd::Close),
            None
        );
        assert_eq!(fired(&kept), Some(close::GOING_AWAY));
    }

    #[test]
    fn another_link_closes_kept_connections() {
        let hub = Hub::default();
        let (first, mut rx) = register_cont(&hub, limits(4, 4), Some([5u8; 32]));
        let kept = splice_one(&hub, first.session, &mut rx);
        hub.end_session(HOST, first.session, grace());
        let (second, _rx2) = register_cont(&hub, limits(4, 4), Some([6u8; 32]));
        assert_eq!(second.adopted, 0);
        assert_eq!(fired(&kept), Some(close::GOING_AWAY));

        // A login without a key never adopts.
        let (third, mut rx3) = register_cont(&hub, limits(4, 4), Some([7u8; 32]));
        let kept = splice_one(&hub, third.session, &mut rx3);
        hub.end_session(HOST, third.session, grace());
        let (fourth, _rx4) = register_cont(&hub, limits(4, 4), None);
        assert_eq!(fourth.adopted, 0);
        assert_eq!(fired(&kept), Some(close::GOING_AWAY));
    }

    #[test]
    fn grace_expiry_closes_with_1001() {
        let hub = Hub::default();
        let cont = Some([5u8; 32]);
        let (first, mut rx) = register_cont(&hub, limits(4, 4), cont);
        let kept = splice_one(&hub, first.session, &mut rx);
        hub.end_session(HOST, first.session, grace());
        // A timer of another grace period changes nothing.
        hub.expire_kept(HOST, first.session + 100);
        assert_eq!(fired(&kept), None);
        hub.expire_kept(HOST, first.session);
        assert_eq!(fired(&kept), Some(close::GOING_AWAY));
        // Nothing is left to adopt.
        let (second, mut rx2) = register_cont(&hub, limits(4, 4), cont);
        assert_eq!(second.adopted, 0);

        // A deadline already past (the token expired) keeps nothing.
        let kept = splice_one(&hub, second.session, &mut rx2);
        let past = SessionEnd::Grace {
            until: Instant::now() - Duration::from_millis(1),
        };
        assert_eq!(hub.end_session(HOST, second.session, past), None);
        assert_eq!(fired(&kept), Some(close::GOING_AWAY));
    }

    #[test]
    fn replacement_by_the_same_link_adopts_at_once() {
        let hub = Hub::default();
        let cont = Some([5u8; 32]);
        let (first, mut rx) = register_cont(&hub, limits(4, 4), cont);
        let kept = splice_one(&hub, first.session, &mut rx);
        let secret = PairingSecret::generate();
        hub.arm(HOST, first.session, secret.gate_hash_b64u(), i64::MAX);
        let mut waiting = hub.admit(HOST, &pair_hello(&secret), 0, TTL).unwrap();
        let (second, _rx2) = register_cont(&hub, limits(4, 4), cont);
        assert!(second.replaced);
        assert_eq!(second.adopted, 1);
        assert_eq!(fired(&kept), None);
        // Tickets do not move to the new session.
        assert!(matches!(
            waiting.data_rx.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        assert_eq!(hub.conn_count(), 1);
        // The old control connection's late end changes nothing.
        assert_eq!(hub.end_session(HOST, first.session, grace()), None);
        assert_eq!(fired(&kept), None);

        // Replacement by another link closes them.
        let (third, _rx3) = register_cont(&hub, limits(4, 4), Some([6u8; 32]));
        assert!(third.replaced);
        assert_eq!(third.adopted, 0);
        assert_eq!(fired(&kept), Some(close::GOING_AWAY));
    }

    #[test]
    fn repeated_takeovers_reuse_one_kill_switch() {
        let hub = Hub::default();
        let cont = Some([5u8; 32]);
        let (first, mut rx) = register_cont(&hub, limits(4, 4), cont);
        let kept = splice_one(&hub, first.session, &mut rx);
        let mut session = first.session;
        // Alternate grace re-logins and live replacements.
        for round in 0..20 {
            if round % 2 == 0 {
                hub.end_session(HOST, session, grace());
            }
            let (next, _rx) = register_cont(&hub, limits(4, 4), cont);
            assert_eq!(next.adopted, 1);
            session = next.session;
            // The adopting session holds the very channel the connection
            // listens on, not one more switch per reconnect.
            let inner = hub.lock();
            assert!(inner.hosts[HOST].kill.subscribe().same_channel(&kept.kill));
        }
        assert_eq!(fired(&kept), None);
        hub.end_session(HOST, session, SessionEnd::Close);
        assert_eq!(fired(&kept), Some(close::GOING_AWAY));
    }

    #[test]
    fn key_rotation_and_drain_end_kept_connections() {
        let hub = Hub::default();
        let cont = Some([5u8; 32]);
        let (first, mut rx) = register_cont(&hub, limits(4, 4), cont);
        let kept = splice_one(&hub, first.session, &mut rx);
        hub.end_session(HOST, first.session, grace());
        hub.close_all_hosts(close::BAD_CREDENTIAL, ("bad_key", "rotated"));
        assert_eq!(fired(&kept), Some(close::GOING_AWAY));
        let (second, _rx2) = register_cont(&hub, limits(4, 4), cont);
        assert_eq!(second.adopted, 0);

        let hub = Hub::default();
        let (first, mut rx) = register_cont(&hub, limits(4, 4), cont);
        let kept = splice_one(&hub, first.session, &mut rx);
        hub.end_session(HOST, first.session, grace());
        hub.finish_drain();
        assert_eq!(fired(&kept), Some(close::DRAINING));
    }

    #[test]
    fn withdrawn_keys_close_their_sessions() {
        let hub = Hub::default();
        let lim = limits(4, 4);
        let signed = |kid: Option<&str>, cont: Option<[u8; 32]>| {
            let (mut new, rx) = new_session(lim, Some("7"), cont);
            new.kid = kid.map(str::to_owned);
            (new, rx)
        };
        let (new, mut old_rx) = signed(Some("k1"), None);
        let host_session = hub.register(HOST, new, false).unwrap().session;
        let other = "bbbbbbbbbbbbbbbbbbbbbbbbbb";
        let (new, mut new_rx) = signed(Some("k2"), None);
        let other_session = hub.register(other, new, false).unwrap().session;
        let third = "cccccccccccccccccccccccccc";
        let (new, mut third_rx) = signed(Some("k1"), None);
        let third_session = hub.register(third, new, false).unwrap().session;
        // A refresh moved this one to the new key.
        hub.set_kid(third, third_session, Some("k2".into()));

        let kids: HashSet<&str> = ["k2"].into_iter().collect();
        assert_eq!(hub.close_unsigned(&kids), 1);
        assert!(matches!(
            old_rx.try_recv().unwrap(),
            CtlCmd::Close {
                code: close::BAD_CREDENTIAL,
                ..
            }
        ));
        assert!(new_rx.try_recv().is_err());
        assert!(third_rx.try_recv().is_err());
        // The control task ends the session once it closed the socket.
        hub.end_session(HOST, host_session, SessionEnd::Close);

        // Connections kept from a session signed by the withdrawn key go too.
        let cont = Some([5u8; 32]);
        let (new, mut rx) = signed(Some("k3"), cont);
        hub.end_session(other, other_session, SessionEnd::Close);
        let session = hub.register(other, new, false).unwrap().session;
        hub.sync_devices(other, session, Vec::new());
        let secret = PairingSecret::generate();
        hub.arm(other, session, secret.gate_hash_b64u(), i64::MAX);
        let admitted = hub.admit(other, &pair_hello(&secret), 0, TTL).unwrap();
        let ticket = ticket_of(&mut rx);
        assert!(hub
            .claim(&admitted.conn_id, &ticket, Instant::now())
            .is_some());
        assert!(hub.end_session(other, session, grace()).is_some());
        assert_eq!(fired(&admitted), None);
        assert_eq!(hub.close_unsigned(&kids), 0);
        assert_eq!(fired(&admitted), Some(close::GOING_AWAY));
    }

    #[test]
    fn pending_connections_are_known_until_claimed() {
        let hub = Hub::default();
        let (session, mut rx) = register(&hub, limits(4, 4));
        let secret = PairingSecret::generate();
        hub.arm(HOST, session, secret.gate_hash_b64u(), i64::MAX);
        let admitted = hub.admit(HOST, &pair_hello(&secret), 0, TTL).unwrap();
        assert!(hub.has_pending(&admitted.conn_id));
        assert!(!hub.has_pending("AAAAAAAAAAAAAAAAAAAAAA"));
        let ticket = ticket_of(&mut rx);
        assert!(hub
            .claim(&admitted.conn_id, &ticket, Instant::now())
            .is_some());
        assert!(!hub.has_pending(&admitted.conn_id));
    }

    #[test]
    fn a_draining_end_lingers_instead_of_grace() {
        let hub = Hub::default();
        let (first, mut rx) = register_cont(&hub, limits(4, 4), Some([5u8; 32]));
        let kept = splice_one(&hub, first.session, &mut rx);
        assert_eq!(
            hub.end_session(HOST, first.session, SessionEnd::Drain),
            None
        );
        assert_eq!(fired(&kept), None);
        hub.finish_drain();
        assert_eq!(fired(&kept), Some(close::DRAINING));
    }

    const SUB: &str = "4242";

    /// Registers and syncs a Host logged in with an SRN token of [`SUB`],
    /// with or without the `account` cap.
    fn register_srn(
        hub: &Hub,
        limits: Limits,
        account: bool,
    ) -> (u64, mpsc::UnboundedReceiver<CtlCmd>) {
        let (mut new, rx) = new_session(limits, Some(SUB), None);
        new.account = account;
        let session = hub.register(HOST, new, false).unwrap().session;
        assert_eq!(
            hub.sync_devices(HOST, session, Vec::new()),
            SyncOutcome::Synced
        );
        (session, rx)
    }

    /// Verified ticket claims (the hub never sees the signature).
    fn ticket(jti: &str, exp: i64) -> PairTicketClaims {
        PairTicketClaims {
            iss: "https://spacering.net".into(),
            aud: codeg_relay_proto::Audience::One("codeg-relay-pair".into()),
            sub: SUB.into(),
            hid: HOST.into(),
            dpk: b64u_encode([9u8; 32]),
            iat: exp - 300,
            exp,
            jti: jti.into(),
        }
    }

    #[test]
    fn account_pairing_opens_without_a_tag() {
        let hub = Hub::default();
        let (session, mut rx) = register_srn(&hub, limits(4, 4), true);
        assert_eq!(hub.account_ready(HOST), Ok(()));
        let admitted = hub
            .admit_account(HOST, &ticket("j1", 1000), 900, TTL)
            .unwrap();
        assert_eq!(admitted.session, session);
        match rx.try_recv().unwrap() {
            CtlCmd::Send(RelayToHost::ConnOpen {
                conn_id, kind, tag, ..
            }) => {
                assert_eq!(conn_id, admitted.conn_id);
                assert_eq!(kind, ConnKind::Account);
                assert_eq!(tag, None);
            }
            other => panic!("unexpected {other:?}"),
        }
        // An account hello never passes the gate path.
        let hello = DeviceHello::Account {
            v: 1,
            ticket: "x".into(),
        };
        assert_eq!(
            hub.admit(HOST, &hello, 0, TTL).err(),
            Some(AdmitError::BadTicket)
        );
    }

    #[test]
    fn account_pairing_needs_an_srn_host_with_the_cap() {
        let hub = Hub::default();
        let claims = ticket("j1", 1000);
        // Nobody online, then online without a device list.
        assert_eq!(hub.account_ready(HOST), Err(AdmitError::Offline));
        let (mut new, _rx) = new_session(limits(4, 4), Some(SUB), None);
        new.account = true;
        let session = hub.register(HOST, new, false).unwrap().session;
        assert_eq!(hub.account_ready(HOST), Err(AdmitError::Offline));
        assert_eq!(
            hub.admit_account(HOST, &claims, 900, TTL).err(),
            Some(AdmitError::Offline)
        );
        hub.sync_devices(HOST, session, Vec::new());
        assert_eq!(hub.account_ready(HOST), Ok(()));

        // Logged in with the access key.
        let (session, _rx) = register(&hub, limits(4, 4));
        assert_eq!(hub.account_ready(HOST), Err(AdmitError::NotSrn));
        assert_eq!(
            hub.admit_account(HOST, &claims, 900, TTL).err(),
            Some(AdmitError::NotSrn)
        );
        hub.end_session(HOST, session, SessionEnd::Close);

        // An SRN login without the cap.
        let (_session, _rx) = register_srn(&hub, limits(4, 4), false);
        assert_eq!(hub.account_ready(HOST), Err(AdmitError::HostOutdated));
        assert_eq!(
            hub.admit_account(HOST, &claims, 900, TTL).err(),
            Some(AdmitError::HostOutdated)
        );
    }

    #[test]
    fn account_tickets_must_name_this_host_and_account_once() {
        let hub = Hub::default();
        let (_session, mut rx) = register_srn(&hub, limits(8, 4), true);
        let mut other_host = ticket("j1", 1000);
        other_host.hid = "bbbbbbbbbbbbbbbbbbbbbbbbbb".into();
        assert_eq!(
            hub.admit_account(HOST, &other_host, 900, TTL).err(),
            Some(AdmitError::BadTicket)
        );
        let mut other_account = ticket("j1", 1000);
        other_account.sub = "4243".into();
        assert_eq!(
            hub.admit_account(HOST, &other_account, 900, TTL).err(),
            Some(AdmitError::BadTicket)
        );
        assert!(rx.try_recv().is_err());
        // Refusals spent nothing: the id is still good, once.
        assert!(hub
            .admit_account(HOST, &ticket("j1", 1000), 900, TTL)
            .is_ok());
        assert_eq!(
            hub.admit_account(HOST, &ticket("j1", 1000), 900, TTL).err(),
            Some(AdmitError::BadTicket)
        );
        // Held until the ticket expires past the clock skew allowance.
        assert_eq!(
            hub.admit_account(HOST, &ticket("j1", 1000), 1059, TTL)
                .err(),
            Some(AdmitError::BadTicket)
        );
        assert!(hub
            .admit_account(HOST, &ticket("j1", 1000), 1060, TTL)
            .is_ok());
    }

    #[test]
    fn refused_account_pairings_keep_their_ticket_unspent() {
        let hub = Hub::default();
        let (session, _rx) = register_srn(&hub, limits(1, 4), true);
        let first = hub
            .admit_account(HOST, &ticket("j1", 1000), 900, TTL)
            .unwrap();
        // Account connections count toward `limits.conns` …
        assert_eq!(
            hub.admit_account(HOST, &ticket("j2", 1000), 900, TTL).err(),
            Some(AdmitError::OverLimit)
        );
        assert!(hub.cancel_pending(HOST, session, &first.conn_id));
        // … and the refused ticket was not recorded.
        assert!(hub
            .admit_account(HOST, &ticket("j2", 1000), 900, TTL)
            .is_ok());

        // `conn.open` that cannot reach the Host spends nothing either.
        let hub = Hub::default();
        let (_session, rx) = register_srn(&hub, limits(4, 4), true);
        drop(rx);
        assert_eq!(
            hub.admit_account(HOST, &ticket("j1", 1000), 900, TTL).err(),
            Some(AdmitError::Offline)
        );
        assert_eq!(hub.lock().jtis.held(), 0);
    }

    #[test]
    fn a_full_ticket_ledger_refuses_until_entries_expire() {
        let hub = Hub::new(2);
        let (_session, _rx) = register_srn(&hub, limits(8, 4), true);
        let far = unix_now() + 3600;
        let now = unix_now();
        assert!(hub
            .admit_account(HOST, &ticket("j1", far), now, TTL)
            .is_ok());
        assert!(hub
            .admit_account(HOST, &ticket("j2", far + 10), now, TTL)
            .is_ok());
        assert_eq!(hub.account_ready(HOST), Err(AdmitError::TicketsFull));
        assert_eq!(
            hub.admit_account(HOST, &ticket("j3", far), now, TTL).err(),
            Some(AdmitError::TicketsFull)
        );
        // A replay is still a bad ticket, not just "full".
        assert_eq!(
            hub.admit_account(HOST, &ticket("j1", far), now, TTL).err(),
            Some(AdmitError::BadTicket)
        );
        assert_eq!(hub.gauges().account_tickets, 2);
        // Once the first ticket can no longer verify, its place frees up.
        let later = far + TOKEN_CLOCK_SKEW_SECS;
        assert!(hub
            .admit_account(HOST, &ticket("j3", far + 3600), later, TTL)
            .is_ok());
        assert_eq!(
            hub.admit_account(HOST, &ticket("j4", far + 3600), later, TTL)
                .err(),
            Some(AdmitError::TicketsFull)
        );
    }
}
