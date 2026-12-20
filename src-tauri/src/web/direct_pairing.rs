//! Pairing a device over direct access by scanning a code: the Codeg app on
//! a phone scans the "Add device" dialog's QR code, which names this
//! computer's direct-access addresses and a one-time pairing code, presents
//! the code at `POST /api/direct/pair`, and waits there while the person at
//! this computer allows or denies it. Allowed, it gets a device token of its
//! own (`web::direct_devices`); the shared access token never leaves the
//! computer.
//!
//! The code follows the relay pairing's lease design (`relay::runtime`):
//! every open dialog holds pairing open under an id of its own and renews
//! that lease; one code is armed while any lease runs, shared by every
//! dialog, good for five minutes and for one device. The first request that
//! presents it spends it (even if that request is later denied), and a fresh
//! one is armed and announced ([`DIRECT_PAIRING_CODE_EVENT`]) while a dialog
//! still holds pairing open. Only a hash of the code is kept here; the event
//! hands the code itself to the dialogs, the only place it is shown.
//!
//! One registry per process ([`DirectPairing::global`]), like the device
//! registry: the desktop's web service and codeg-server each have one
//! direct-access listener.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::RngCore;
use serde::Serialize;
use tokio::sync::oneshot;

use crate::app_error::AppCommandError;
use crate::web::event_bridge::{emit_event, EventEmitter};

/// How long a pairing code is good for, and a dialog's lease on pairing.
pub const CODE_TTL_SECS: i64 = 5 * 60;
/// How long a device waits for the person's answer.
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Failed attempts (unknown, spent or expired codes) a client address may
/// make within [`FAILURE_WINDOW`] before it is turned away.
pub const MAX_FAILURES: usize = 10;
pub const FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// Addresses whose failures are remembered at once; a backstop.
const FAILURE_KEEP: usize = 4096;
/// How long allowing waits for the device's registration to finish.
const REGISTER_WAIT: Duration = Duration::from_secs(30);

/// A fresh code was armed. Payload [`DirectPairingCode`]: the code itself,
/// for the open dialogs' QR codes. Kept from sockets that came in through a
/// relay (`web::ws`).
pub const DIRECT_PAIRING_CODE_EVENT: &str = "direct-pairing://code";
/// Payload [`DirectApprovalRequest`].
pub const DIRECT_APPROVAL_REQUESTED_EVENT: &str = "direct-pairing://approval-requested";
/// Payload [`DirectApprovalResolved`]: decided, timed out or the device left.
pub const DIRECT_APPROVAL_RESOLVED_EVENT: &str = "direct-pairing://approval-resolved";

/// The code armed for the open dialogs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectPairingCode {
    /// Rises with every code armed in this process.
    pub generation: u64,
    /// base64url (no padding) of 32 random bytes.
    pub code: String,
    /// Unix ms.
    pub expires_at: i64,
}

/// What starting or renewing a dialog's hold on pairing answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectPairingLease {
    /// The armed code's generation.
    pub generation: u64,
    /// The code, when this call armed it: the caller did not know the armed
    /// one (only its hash is kept, so it cannot be handed out again). `None`
    /// when the caller already shows it.
    pub code: Option<String>,
    /// Unix ms.
    pub expires_at: i64,
    /// What the phone is to call this computer.
    pub name: String,
}

/// A device that presented a valid code, waiting for the person's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectApprovalRequest {
    pub id: String,
    pub device_name: String,
    pub user_agent: String,
    /// The address the request came from; empty when unknown.
    pub client_ip: String,
    /// Unix ms: denied on its own then.
    pub expires_at: i64,
    /// Set when a device already let in asks to add another way in for its
    /// phone (`web::handlers::native_routes`) rather than a new device
    /// asking to come in: which one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adds: Option<AddedRoute>,
}

/// The way in a device asks to add for its phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AddedRoute {
    /// Direct access, on the LAN or at this computer's own address.
    Lan,
    /// Through a relay.
    Relay,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DirectApprovalResolved {
    pub id: String,
}

/// Why a presented code was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CodeRejection {
    #[error("too many failed attempts")]
    RateLimited,
    #[error("unknown, used or expired pairing code")]
    Expired,
}

/// The person's answer, handed to the waiting request. `done` hears back
/// whether the device could be added.
pub struct Decision {
    pub allow: bool,
    pub done: oneshot::Sender<Result<(), AppCommandError>>,
}

struct Armed {
    generation: u64,
    hash: [u8; 32],
    /// Unix seconds.
    exp: i64,
}

struct Pending {
    request: DirectApprovalRequest,
    decide: oneshot::Sender<Decision>,
}

#[derive(Default)]
struct Inner {
    /// Who holds pairing open (one per open dialog) and until when (Unix
    /// seconds) unless renewed.
    holders: HashMap<String, i64>,
    armed: Option<Armed>,
    next_generation: u64,
    approvals: HashMap<String, Pending>,
    failures: HashMap<IpAddr, VecDeque<Instant>>,
    /// Where announcements go: the last emitter any caller brought.
    emitter: Option<EventEmitter>,
}

/// The process's direct-access pairing; see the module docs.
pub struct DirectPairing {
    inner: Mutex<Inner>,
    me: Weak<DirectPairing>,
    approval_timeout: Duration,
}

static GLOBAL: LazyLock<Arc<DirectPairing>> = LazyLock::new(DirectPairing::new);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn random_b64u(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn code_hash(code: &str) -> [u8; 32] {
    codeg_relay_proto::sha256(code.as_bytes())
}

/// A dialog's id: what the relay pairing takes too.
fn valid_holder(holder: &str) -> bool {
    !holder.is_empty()
        && holder.len() <= 64
        && holder
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Leases that ran out by `now` no longer hold pairing open.
fn prune_holders(holders: &mut HashMap<String, i64>, now: i64) {
    holders.retain(|_, until| *until > now);
}

/// An IPv4 address seen through an IPv6 socket counts as itself.
pub fn canonical_ip(ip: IpAddr) -> IpAddr {
    ip.to_canonical()
}

impl DirectPairing {
    pub fn new() -> Arc<Self> {
        Self::with_approval_timeout(APPROVAL_TIMEOUT)
    }

    /// A registry whose devices wait `timeout` for an answer (tests).
    pub fn with_approval_timeout(timeout: Duration) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            inner: Mutex::new(Inner::default()),
            me: me.clone(),
            approval_timeout: timeout,
        })
    }

    /// How long a device waits for the person's answer.
    pub fn approval_timeout(&self) -> Duration {
        self.approval_timeout
    }

    /// The registry of this process.
    pub fn global() -> &'static Arc<DirectPairing> {
        &GLOBAL
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
    }

    /// Announcements go to `emitter` from now on (both runtimes' emitters
    /// reach every window and browser; whichever came last is as good).
    pub fn set_emitter(&self, emitter: &EventEmitter) {
        self.inner().emitter = Some(emitter.clone());
    }

    fn emit<T: Serialize>(&self, emitter: Option<EventEmitter>, event: &str, payload: &T) {
        if let Some(emitter) = emitter {
            emit_event(&emitter, event, payload);
        }
    }

    // ─── The code ───────────────────────────────────────────────────────

    /// Holds pairing open for `holder` (one per "Add device" dialog) or
    /// renews its lease. `known` is the generation of the code the dialog
    /// shows, if any. A code is armed anew when none is, or when the caller
    /// does not show the armed one (a dialog just opened, or one that missed
    /// an announcement): only the new code can be handed out, and every
    /// other dialog hears of it. Otherwise the lease is just renewed.
    pub fn start(
        &self,
        holder: &str,
        known: Option<u64>,
        host_name: &str,
    ) -> Result<DirectPairingLease, AppCommandError> {
        self.start_at(holder, known, host_name, now_secs())
    }

    fn start_at(
        &self,
        holder: &str,
        known: Option<u64>,
        host_name: &str,
        now: i64,
    ) -> Result<DirectPairingLease, AppCommandError> {
        if !valid_holder(holder) {
            return Err(AppCommandError::invalid_input("Invalid pairing holder"));
        }
        let mut inner = self.inner();
        prune_holders(&mut inner.holders, now);
        inner
            .holders
            .insert(holder.to_string(), now + CODE_TTL_SECS);
        let current = inner
            .armed
            .as_ref()
            .filter(|armed| armed.exp > now)
            .map(|armed| (armed.generation, armed.exp));
        let lease = match current {
            Some((generation, exp)) if known == Some(generation) => DirectPairingLease {
                generation,
                code: None,
                expires_at: exp * 1000,
                name: host_name.to_string(),
            },
            _ => {
                let fresh = self.arm_new(&mut inner, now);
                let emitter = inner.emitter.clone();
                drop(inner);
                self.emit(emitter, DIRECT_PAIRING_CODE_EVENT, &fresh);
                DirectPairingLease {
                    generation: fresh.generation,
                    code: Some(fresh.code),
                    expires_at: fresh.expires_at,
                    name: host_name.to_string(),
                }
            }
        };
        Ok(lease)
    }

    /// `holder` no longer needs pairing; the code goes once no holder is
    /// left.
    pub fn cancel(&self, holder: &str) {
        self.cancel_at(holder, now_secs());
    }

    fn cancel_at(&self, holder: &str, now: i64) {
        let mut inner = self.inner();
        inner.holders.remove(holder);
        // A holder that left without cancelling does not keep it open.
        prune_holders(&mut inner.holders, now);
        if inner.holders.is_empty() {
            inner.armed = None;
        }
    }

    /// A new code, replacing the armed one, and its expiry timer.
    fn arm_new(&self, inner: &mut Inner, now: i64) -> DirectPairingCode {
        inner.next_generation += 1;
        let generation = inner.next_generation;
        let code = random_b64u(32);
        let exp = now + CODE_TTL_SECS;
        inner.armed = Some(Armed {
            generation,
            hash: code_hash(&code),
            exp,
        });
        // Outside a runtime (a synchronous test) nothing can run the timer;
        // an expired code is refused all the same.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let me = self.me.clone();
            runtime.spawn(async move {
                tokio::time::sleep(Duration::from_secs(CODE_TTL_SECS as u64)).await;
                if let Some(pairing) = me.upgrade() {
                    pairing.expired(generation, now_secs());
                }
            });
        }
        DirectPairingCode {
            generation,
            code,
            expires_at: exp * 1000,
        }
    }

    /// The code of `generation` ran out at `now`: a new one while a dialog
    /// still holds pairing open, none otherwise.
    fn expired(&self, generation: u64, now: i64) {
        let inner = self.inner();
        if inner.armed.as_ref().map(|armed| armed.generation) != Some(generation) {
            return;
        }
        self.replace_spent(inner, now);
    }

    /// The armed code is spent or expired: arms the next one while a lease
    /// runs (and announces it), disarms otherwise.
    fn replace_spent(&self, mut inner: MutexGuard<'_, Inner>, now: i64) {
        prune_holders(&mut inner.holders, now);
        if inner.holders.is_empty() {
            inner.armed = None;
            return;
        }
        let fresh = self.arm_new(&mut inner, now);
        let emitter = inner.emitter.clone();
        drop(inner);
        self.emit(emitter, DIRECT_PAIRING_CODE_EVENT, &fresh);
    }

    /// The generation of the armed code, if one is.
    pub fn armed_generation(&self) -> Option<u64> {
        self.inner().armed.as_ref().map(|armed| armed.generation)
    }

    /// A device presents `code` from `ip`: spends the armed code when it is
    /// that one (the first request to present it wins), and counts a failed
    /// attempt otherwise. A client with too many failed attempts lately is
    /// turned away before its code is looked at.
    pub fn consume(&self, ip: IpAddr, code: &str) -> Result<u64, CodeRejection> {
        self.consume_at(ip, code, now_secs(), Instant::now())
    }

    fn consume_at(
        &self,
        ip: IpAddr,
        code: &str,
        now: i64,
        instant: Instant,
    ) -> Result<u64, CodeRejection> {
        let ip = canonical_ip(ip);
        let mut inner = self.inner();
        if Self::recent_failures(&mut inner, ip, instant) >= MAX_FAILURES {
            return Err(CodeRejection::RateLimited);
        }
        let presented = code_hash(code);
        let matched = inner.armed.as_ref().is_some_and(|armed| {
            // Compared in full before the expiry is looked at, so the time
            // taken says nothing about the code.
            codeg_relay_proto::ct_eq(&presented, &armed.hash) && armed.exp > now
        });
        if !matched {
            Self::record_failure(&mut inner, ip, instant);
            return Err(CodeRejection::Expired);
        }
        let generation = inner
            .armed
            .take()
            .map(|armed| armed.generation)
            .unwrap_or_default();
        self.replace_spent(inner, now);
        Ok(generation)
    }

    fn recent_failures(inner: &mut Inner, ip: IpAddr, now: Instant) -> usize {
        let Some(times) = inner.failures.get_mut(&ip) else {
            return 0;
        };
        while times
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= FAILURE_WINDOW)
        {
            times.pop_front();
        }
        let count = times.len();
        if count == 0 {
            inner.failures.remove(&ip);
        }
        count
    }

    fn record_failure(inner: &mut Inner, ip: IpAddr, now: Instant) {
        if inner.failures.len() >= FAILURE_KEEP && !inner.failures.contains_key(&ip) {
            inner.failures.retain(|_, times| {
                times
                    .back()
                    .is_some_and(|at| now.saturating_duration_since(*at) < FAILURE_WINDOW)
            });
            if inner.failures.len() >= FAILURE_KEEP {
                inner.failures.clear();
            }
        }
        let times = inner.failures.entry(ip).or_default();
        times.push_back(now);
        while times.len() > MAX_FAILURES {
            times.pop_front();
        }
    }

    // ─── Approvals ──────────────────────────────────────────────────────

    /// Asks the person at this computer whether a device may come in. The
    /// receiver yields the answer; the request is withdrawn (and announced
    /// resolved) when the returned guard drops without one.
    pub fn raise(
        &self,
        device_name: &str,
        user_agent: &str,
        client_ip: Option<IpAddr>,
    ) -> (PendingApproval<'_>, oneshot::Receiver<Decision>) {
        self.raise_for(device_name, user_agent, client_ip, None)
    }

    /// [`DirectPairing::raise`], for a device that `adds` a way in for its
    /// phone when set.
    pub fn raise_for(
        &self,
        device_name: &str,
        user_agent: &str,
        client_ip: Option<IpAddr>,
        adds: Option<AddedRoute>,
    ) -> (PendingApproval<'_>, oneshot::Receiver<Decision>) {
        let (decide, decision) = oneshot::channel();
        let request = DirectApprovalRequest {
            id: random_b64u(16),
            device_name: device_name.to_string(),
            user_agent: user_agent.to_string(),
            client_ip: client_ip
                .map(|ip| canonical_ip(ip).to_string())
                .unwrap_or_default(),
            expires_at: now_ms() + self.approval_timeout.as_millis() as i64,
            adds,
        };
        let emitter = {
            let mut inner = self.inner();
            inner.approvals.insert(
                request.id.clone(),
                Pending {
                    request: request.clone(),
                    decide,
                },
            );
            inner.emitter.clone()
        };
        tracing::info!(
            "[WEB] direct access: \"{}\" from {} asks {}",
            request.device_name,
            if request.client_ip.is_empty() {
                "an unknown address"
            } else {
                request.client_ip.as_str()
            },
            match adds {
                None => "to be added",
                Some(AddedRoute::Lan) => "to add direct access",
                Some(AddedRoute::Relay) => "to add relay access",
            }
        );
        self.emit(emitter, DIRECT_APPROVAL_REQUESTED_EVENT, &request);
        (
            PendingApproval {
                pairing: self,
                id: request.id,
            },
            decision,
        )
    }

    /// The requests waiting for an answer, the oldest first.
    pub fn list_approvals(&self) -> Vec<DirectApprovalRequest> {
        let mut list: Vec<DirectApprovalRequest> = self
            .inner()
            .approvals
            .values()
            .map(|pending| pending.request.clone())
            .collect();
        list.sort_by_key(|request| request.expires_at);
        list
    }

    /// The person's answer. Allowing waits until the device is added, so
    /// that a failure (no room for another device) is told here; a device
    /// that left meanwhile is `not_found`, as is a request already answered
    /// or withdrawn.
    pub async fn decide(&self, id: &str, allow: bool) -> Result<(), AppCommandError> {
        let (pending, emitter) = {
            let mut inner = self.inner();
            let pending = inner.approvals.remove(id);
            (pending, inner.emitter.clone())
        };
        let Some(pending) = pending else {
            return Err(AppCommandError::not_found("No such approval request"));
        };
        self.emit(
            emitter,
            DIRECT_APPROVAL_RESOLVED_EVENT,
            &DirectApprovalResolved { id: id.to_string() },
        );
        let (done, result) = oneshot::channel();
        if pending.decide.send(Decision { allow, done }).is_err() {
            return Err(Self::device_left());
        }
        match tokio::time::timeout(REGISTER_WAIT, result).await {
            Ok(Ok(outcome)) => outcome,
            // The request ended before it took the answer in.
            Ok(Err(_)) => Err(Self::device_left()),
            Err(_) => Err(AppCommandError::io_error(
                "Adding the device is taking too long",
            )),
        }
    }

    fn device_left() -> AppCommandError {
        AppCommandError::not_found("The device is no longer waiting")
    }

    /// Withdraws a request that ended without an answer.
    fn withdraw(&self, id: &str) {
        let (removed, emitter) = {
            let mut inner = self.inner();
            (inner.approvals.remove(id).is_some(), inner.emitter.clone())
        };
        if removed {
            self.emit(
                emitter,
                DIRECT_APPROVAL_RESOLVED_EVENT,
                &DirectApprovalResolved { id: id.to_string() },
            );
        }
    }
}

/// A raised approval; withdrawn when dropped unanswered (the device gave up
/// or its request timed out).
pub struct PendingApproval<'a> {
    pairing: &'a DirectPairing,
    id: String,
}

impl PendingApproval<'_> {
    pub fn id(&self) -> &str {
        &self.id
    }
}

impl Drop for PendingApproval<'_> {
    fn drop(&mut self) {
        self.pairing.withdraw(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crate::web::event_bridge::WebEventBroadcaster;

    const HOST: &str = "studio";
    const NOW: i64 = 1_000_000;

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, last))
    }

    fn watched() -> (
        Arc<DirectPairing>,
        tokio::sync::broadcast::Receiver<crate::web::event_bridge::WebEvent>,
    ) {
        let pairing = DirectPairing::new();
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let events = broadcaster.subscribe();
        pairing.set_emitter(&EventEmitter::test_web_only(broadcaster));
        (pairing, events)
    }

    fn drain(
        events: &mut tokio::sync::broadcast::Receiver<crate::web::event_bridge::WebEvent>,
    ) -> Vec<(String, serde_json::Value)> {
        let mut seen = Vec::new();
        while let Ok(event) = events.try_recv() {
            seen.push((event.channel.clone(), (*event.payload).clone()));
        }
        seen
    }

    #[test]
    fn codes_are_32_random_bytes_and_only_their_hash_is_kept() {
        let pairing = DirectPairing::new();
        let lease = pairing.start_at("a", None, HOST, NOW).unwrap();
        let code = lease.code.clone().unwrap();
        assert_eq!(URL_SAFE_NO_PAD.decode(&code).unwrap().len(), 32);
        assert_eq!(lease.expires_at, (NOW + CODE_TTL_SECS) * 1000);
        assert_eq!(lease.name, HOST);
        let inner = pairing.inner();
        let armed = inner.armed.as_ref().unwrap();
        assert_eq!(armed.hash, code_hash(&code));
        assert_ne!(armed.hash.as_slice(), code.as_bytes());
    }

    #[test]
    fn one_code_is_shared_and_announced_to_every_dialog() {
        let (pairing, mut events) = watched();
        let first = pairing.start_at("a", None, HOST, NOW).unwrap();
        // A second dialog cannot be handed the armed code (only its hash is
        // kept): a fresh one is armed and announced to the first.
        let second = pairing.start_at("b", None, HOST, NOW).unwrap();
        assert_ne!(first.code, second.code);
        assert!(second.generation > first.generation);
        let announced = drain(&mut events);
        assert_eq!(announced.len(), 2);
        assert_eq!(announced[1].0, DIRECT_PAIRING_CODE_EVENT);
        assert_eq!(
            announced[1].1["code"].as_str(),
            second.code.as_deref(),
            "the event carries the code to the other dialogs"
        );
        assert_eq!(announced[1].1["generation"], second.generation);

        // Renewing with the code shown: nothing new.
        let renewed = pairing
            .start_at("a", Some(second.generation), HOST, NOW + 60)
            .unwrap();
        assert_eq!(renewed.generation, second.generation);
        assert_eq!(renewed.code, None);
        assert!(drain(&mut events).is_empty());

        // Renewing with an older one (an announcement was missed): a new one.
        let healed = pairing
            .start_at("a", Some(first.generation), HOST, NOW + 61)
            .unwrap();
        assert!(healed.code.is_some());
        assert!(healed.generation > second.generation);
    }

    #[test]
    fn a_code_is_good_for_one_device_and_the_next_is_armed() {
        let (pairing, mut events) = watched();
        let lease = pairing.start_at("a", None, HOST, NOW).unwrap();
        drain(&mut events);
        let code = lease.code.unwrap();
        let generation = pairing
            .consume_at(ip(2), &code, NOW + 10, Instant::now())
            .unwrap();
        assert_eq!(generation, lease.generation);
        // Spent: the same code again is refused.
        assert_eq!(
            pairing.consume_at(ip(3), &code, NOW + 11, Instant::now()),
            Err(CodeRejection::Expired)
        );
        // The dialog still holds pairing open: the next code is announced.
        let announced = drain(&mut events);
        assert_eq!(announced.len(), 1);
        assert_eq!(announced[0].0, DIRECT_PAIRING_CODE_EVENT);
        let next = announced[0].1["code"].as_str().unwrap().to_string();
        assert_ne!(next, code);
        assert!(pairing
            .consume_at(ip(3), &next, NOW + 12, Instant::now())
            .is_ok());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_requests_with_one_code_have_one_winner() {
        let pairing = DirectPairing::new();
        let code = pairing.start("a", None, HOST).unwrap().code.unwrap();
        let tasks: Vec<_> = (0..16u8)
            .map(|n| {
                let pairing = pairing.clone();
                let code = code.clone();
                tokio::spawn(async move {
                    tokio::task::yield_now().await;
                    pairing.consume(ip(n), &code)
                })
            })
            .collect();
        let mut won = 0;
        for task in tasks {
            if task.await.unwrap().is_ok() {
                won += 1;
            }
        }
        assert_eq!(won, 1);
    }

    #[test]
    fn an_expired_code_is_refused_and_replaced_while_a_dialog_holds_on() {
        let (pairing, mut events) = watched();
        let lease = pairing.start_at("a", None, HOST, NOW).unwrap();
        let code = lease.code.unwrap();
        drain(&mut events);
        let late = NOW + CODE_TTL_SECS;
        assert_eq!(
            pairing.consume_at(ip(2), &code, late, Instant::now()),
            Err(CodeRejection::Expired)
        );

        // The dialog renewed its lease meanwhile: the timer arms a new code.
        pairing
            .start_at("a", Some(lease.generation), HOST, NOW + 120)
            .unwrap();
        pairing.expired(lease.generation, late);
        let announced = drain(&mut events);
        assert_eq!(announced.len(), 1);
        assert!(pairing.armed_generation().unwrap() > lease.generation);

        // A timer of a code already replaced does nothing.
        let current = pairing.armed_generation();
        pairing.expired(lease.generation, late + 1);
        assert_eq!(pairing.armed_generation(), current);
    }

    #[test]
    fn the_code_goes_once_no_dialog_holds_pairing_open() {
        let pairing = DirectPairing::new();
        let a = pairing.start_at("a", None, HOST, NOW).unwrap();
        let b = pairing.start_at("b", None, HOST, NOW).unwrap();
        pairing.cancel_at("a", NOW + 1);
        assert_eq!(pairing.armed_generation(), Some(b.generation));
        pairing.cancel_at("b", NOW + 2);
        assert_eq!(pairing.armed_generation(), None);
        assert_eq!(
            pairing.consume_at(ip(2), &b.code.unwrap(), NOW + 3, Instant::now()),
            Err(CodeRejection::Expired)
        );
        drop(a);

        // A lease that lapsed holds nothing: its code is not replaced.
        let lease = pairing.start_at("c", None, HOST, NOW).unwrap();
        pairing.expired(lease.generation, NOW + CODE_TTL_SECS);
        assert_eq!(pairing.armed_generation(), None);

        // Nor is a spent one.
        let lease = pairing.start_at("d", None, HOST, NOW).unwrap();
        pairing.cancel_at("d", NOW + 1);
        assert!(pairing
            .consume_at(ip(2), &lease.code.unwrap(), NOW + 2, Instant::now())
            .is_err());
    }

    #[test]
    fn holders_are_checked() {
        let pairing = DirectPairing::new();
        for holder in ["", "has space", &"x".repeat(65), "a/b"] {
            assert!(
                pairing.start_at(holder, None, HOST, NOW).is_err(),
                "{holder:?}"
            );
        }
    }

    #[test]
    fn failed_attempts_are_limited_per_address() {
        let pairing = DirectPairing::new();
        let code = pairing
            .start_at("a", None, HOST, NOW)
            .unwrap()
            .code
            .unwrap();
        let start = Instant::now();
        for _ in 0..MAX_FAILURES {
            assert_eq!(
                pairing.consume_at(ip(9), "guess", NOW, start),
                Err(CodeRejection::Expired)
            );
        }
        // Even the right code is turned away now…
        assert_eq!(
            pairing.consume_at(ip(9), &code, NOW, start),
            Err(CodeRejection::RateLimited)
        );
        // … without spending it: another address still gets in with it.
        assert!(pairing.consume_at(ip(10), &code, NOW, start).is_ok());
        // A minute later the address may try again.
        let code = pairing
            .start_at("a", None, HOST, NOW)
            .unwrap()
            .code
            .unwrap();
        assert!(pairing
            .consume_at(ip(9), &code, NOW, start + FAILURE_WINDOW)
            .is_ok());
        // An IPv4 address through an IPv6 socket is the same address.
        let mapped = IpAddr::V6(Ipv4Addr::new(192, 168, 1, 11).to_ipv6_mapped());
        for _ in 0..MAX_FAILURES {
            let _ = pairing.consume_at(mapped, "guess", NOW, start);
        }
        assert_eq!(
            pairing.consume_at(ip(11), "guess", NOW, start),
            Err(CodeRejection::RateLimited)
        );
    }

    #[tokio::test]
    async fn an_answer_reaches_the_waiting_request_and_resolves_it() {
        let (pairing, mut events) = watched();
        let (guard, decision) = pairing.raise("Codeg iOS", "UA", Some(ip(5)));
        let listed = pairing.list_approvals();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].client_ip, "192.168.1.5");
        assert_eq!(listed[0].device_name, "Codeg iOS");
        let id = guard.id().to_string();

        let waiter = async move {
            let decision = decision.await.unwrap();
            assert!(decision.allow);
            decision.done.send(Ok(())).unwrap();
            drop(guard);
        };
        let (decided, ()) = tokio::join!(pairing.decide(&id, true), waiter);
        decided.unwrap();
        assert!(pairing.list_approvals().is_empty());
        let announced = drain(&mut events);
        let names: Vec<&str> = announced.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                DIRECT_APPROVAL_REQUESTED_EVENT,
                DIRECT_APPROVAL_RESOLVED_EVENT
            ]
        );
        assert_eq!(announced[1].1["id"], id);
        // Answered once only.
        assert!(pairing.decide(&id, false).await.is_err());
    }

    #[tokio::test]
    async fn a_request_that_ends_unanswered_is_withdrawn() {
        let (pairing, mut events) = watched();
        let (guard, _decision) = pairing.raise("Codeg iOS", "UA", None);
        let id = guard.id().to_string();
        drop(guard);
        assert!(pairing.list_approvals().is_empty());
        let announced = drain(&mut events);
        assert_eq!(announced.last().unwrap().0, DIRECT_APPROVAL_RESOLVED_EVENT);
        let err = pairing.decide(&id, true).await.unwrap_err();
        assert!(matches!(err.code, crate::app_error::AppErrorCode::NotFound));
    }

    #[tokio::test]
    async fn allowing_a_device_that_just_left_says_so() {
        let pairing = DirectPairing::new();
        let (guard, decision) = pairing.raise("Codeg iOS", "UA", None);
        let id = guard.id().to_string();
        // The request takes the answer, then ends before adding the device.
        let waiter = async move {
            let decision = decision.await.unwrap();
            drop(decision);
            drop(guard);
        };
        let (decided, ()) = tokio::join!(pairing.decide(&id, true), waiter);
        let err = decided.unwrap_err();
        assert!(matches!(err.code, crate::app_error::AppErrorCode::NotFound));
    }
}
