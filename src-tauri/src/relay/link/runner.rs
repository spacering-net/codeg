//! The task behind a [`super::RelayLink`]: log in, stay online, reconnect.

use std::sync::Arc;
use std::time::Duration;

use codeg_relay_proto::{
    b64u_decode_array, close, Credential, HostIdentity, HostToRelay, Limits, RelayToHost,
    CONTROL_IDLE_TIMEOUT_SECS, CONTROL_PING_INTERVAL_SECS,
};
use futures_util::StreamExt;
use rand::Rng;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use super::backoff::{full_jitter, Backoff};
use super::control::{
    self, close_politely, CredKind, Fail, Retry, NORMAL_CLOSE, REPLACED_RETRY_MESSAGE,
};
use super::{
    error_code, DataSocket, DeviceList, LinkCredential, LinkError, LinkEvent, LinkState,
    PairingGate,
};
use crate::relay::srn::{server_now, BoxFuture, SrnToken};

const PING_INTERVAL: Duration = Duration::from_secs(CONTROL_PING_INTERVAL_SECS);
const IDLE_TIMEOUT: Duration = Duration::from_secs(CONTROL_IDLE_TIMEOUT_SECS);
/// First and largest reconnect delay (before jitter).
const BACKOFF_FIRST: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// A session that lasted this long starts the backoff over; a shorter one
/// (logged in, then dropped at once) keeps it growing.
const STABLE_SESSION: Duration = Duration::from_secs(60);
/// At most one immediate reconnect (after `drain`) per this long.
const IMMEDIATE_SPACING: Duration = Duration::from_secs(30);
/// At least this long between two `auth.refresh` of one session.
const MIN_REFRESH_SPACING: Duration = Duration::from_secs(10);
/// A failed token fetch for `auth.refresh` is tried again after a
/// full-jitter wait whose window starts here and doubles up to
/// [`REFRESH_RETRY_MAX`] (at least SpaceRing's `Retry-After`).
const REFRESH_RETRY_FIRST: Duration = Duration::from_secs(15);
const REFRESH_RETRY_MAX: Duration = Duration::from_secs(300);
/// A replaced session that had been online for less than this most likely
/// lost the relay to a late login of this Host's own previous connection
/// (its slot restarted while that one was logging in).
const YOUNG_SESSION: Duration = Duration::from_secs(30);
/// A link this young was just started: its slot restarted.
const YOUNG_LINK: Duration = Duration::from_secs(60);
/// A second replacement within this long is another process of this
/// identity, not a late login: the link stops.
const REPLACED_REPEAT: Duration = Duration::from_secs(600);
/// After a replacement the link tries again after a random wait in this
/// range, long enough for a late login to have ended.
#[cfg(not(test))]
const REPLACED_RETRY: (Duration, Duration) = (Duration::from_secs(30), Duration::from_secs(60));
#[cfg(test)]
const REPLACED_RETRY: (Duration, Duration) =
    (Duration::from_millis(200), Duration::from_millis(400));

pub(super) struct Runner {
    pub id: String,
    pub origin: String,
    /// `ws(s)://host[:port]`.
    pub ws_base: String,
    /// `LinkConfig::use_proxy`.
    pub use_proxy: bool,
    pub identity: Arc<HostIdentity>,
    pub credential: LinkCredential,
    /// This link's continuation key (b64u of 32 random bytes), sent in every
    /// `auth`; the same across reconnects.
    pub cont: String,
    pub events: mpsc::UnboundedSender<LinkEvent>,
    pub state: watch::Sender<LinkState>,
    pub gate: watch::Receiver<Option<PairingGate>>,
    pub devices: watch::Receiver<Option<DeviceList>>,
    pub cancel: CancellationToken,
}

/// How one session (one control connection, or one attempt at it) ended.
struct Ending {
    error: Option<LinkError>,
    retry: Retry,
    online_for: Option<Duration>,
    cancelled: bool,
}

impl Ending {
    fn cancelled() -> Self {
        Ending {
            error: None,
            retry: Retry::Stop,
            online_for: None,
            cancelled: true,
        }
    }

    fn failed(error: LinkError, retry: Retry) -> Self {
        Ending {
            error: Some(error),
            retry,
            online_for: None,
            cancelled: false,
        }
    }

    fn drained() -> Self {
        Ending {
            error: None,
            retry: Retry::Immediate,
            online_for: None,
            cancelled: false,
        }
    }
}

/// What `ready` (and later `auth.ok`) said, for the Online state.
struct Online {
    limits: Limits,
    features: Vec<String>,
    expires_at: Option<i64>,
}

impl Runner {
    pub(super) async fn run(mut self) {
        self.set_state(LinkState::Connecting { last_error: None });
        let started = Instant::now();
        let mut attempt: u32 = 0;
        let mut last_immediate: Option<Instant> = None;
        let mut last_replaced: Option<Instant> = None;
        loop {
            let mut ending = self.session().await;
            if ending.cancelled || self.cancel.is_cancelled() {
                return;
            }
            if ending
                .online_for
                .is_some_and(|lasted| lasted >= STABLE_SESSION)
            {
                attempt = 0;
            }
            if ending.retry == Retry::Replaced {
                let again = replaced_again(
                    ending.online_for,
                    started.elapsed(),
                    last_replaced.map(|at| at.elapsed()),
                );
                last_replaced = Some(Instant::now());
                if again {
                    if let Some(error) = ending.error.as_mut() {
                        error.message = REPLACED_RETRY_MESSAGE.to_string();
                    }
                    tracing::info!(link = %self.id, "[relay] replaced on the relay; trying again once");
                    self.set_state(LinkState::Connecting {
                        last_error: ending.error,
                    });
                    let delay = replaced_delay();
                    tokio::select! {
                        _ = self.cancel.cancelled() => return,
                        _ = tokio::time::sleep(delay) => {}
                    }
                    continue;
                }
                ending.retry = Retry::Stop;
            }
            let immediate = ending.retry == Retry::Immediate
                && last_immediate.is_none_or(|at| at.elapsed() >= IMMEDIATE_SPACING);
            if ending.retry == Retry::Stop {
                let error = ending
                    .error
                    .unwrap_or_else(|| LinkError::new(error_code::OTHER, "stopped"));
                tracing::warn!(link = %self.id, %error, "[relay] link stopped until the person acts");
                self.set_state(LinkState::Error(error));
                return;
            }
            let retry_after = ending.error.as_ref().and_then(|error| error.retry_after);
            let delay = if ending.retry == Retry::Draining {
                // Refused because it drains: SpaceRing's driver hears it as
                // a drain and moves on; a self-hosted relay is retried.
                if let Some(error) = &ending.error {
                    tracing::info!(link = %self.id, %error, attempt, "[relay] the relay drains; retrying later");
                }
                self.set_state(LinkState::Draining { grace_ms: 0 });
                let delay = reconnect_delay(attempt);
                attempt = attempt.saturating_add(1);
                delay
            } else if immediate {
                last_immediate = Some(Instant::now());
                attempt = 0;
                // A `drain` frame already reported its grace period; a bare
                // draining close announced none.
                if !matches!(*self.state.borrow(), LinkState::Draining { .. }) {
                    self.set_state(LinkState::Draining { grace_ms: 0 });
                }
                Duration::ZERO
            } else {
                if let Some(error) = &ending.error {
                    tracing::info!(link = %self.id, %error, attempt, "[relay] reconnecting");
                }
                self.set_state(LinkState::Connecting {
                    last_error: ending.error,
                });
                let delay = reconnect_delay(attempt);
                attempt = attempt.saturating_add(1);
                delay
            };
            // Never sooner than the server asked (`Retry-After` of a token
            // request).
            let delay = retry_after.map_or(delay, |floor| delay.max(floor));
            if !delay.is_zero() {
                tokio::select! {
                    _ = self.cancel.cancelled() => return,
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }
    }

    fn cred_kind(&self) -> CredKind {
        match self.credential {
            LinkCredential::AccessKey(_) => CredKind::AccessKey,
            LinkCredential::Srn(_) => CredKind::Srn,
        }
    }

    fn set_state(&self, state: LinkState) {
        if self.cancel.is_cancelled() {
            return;
        }
        self.state.send_replace(state.clone());
        self.emit(LinkEvent::State {
            link_id: self.id.clone(),
            state,
        });
    }

    fn emit(&self, event: LinkEvent) {
        if self.cancel.is_cancelled() {
            return;
        }
        let _ = self.events.send(event);
    }

    /// The login credential, and the SRN token it carries.
    async fn credential(&self) -> Result<(Credential, Option<SrnToken>), LinkError> {
        match &self.credential {
            LinkCredential::AccessKey(key) => {
                Ok((Credential::AccessKey { key: key.clone() }, None))
            }
            LinkCredential::Srn(source) => {
                // Checked before SpaceRing is even asked: a token never
                // travels in the clear.
                if !source.relay_allowed(&self.origin) {
                    return Err(not_https());
                }
                let token = source.token().await?;
                let credential = Credential::Srn {
                    token: token.token.clone(),
                };
                Ok((credential, Some(token)))
            }
        }
    }

    /// One control connection: login, then online until it ends.
    async fn session(&mut self) -> Ending {
        let credential = tokio::select! {
            _ = self.cancel.cancelled() => return Ending::cancelled(),
            credential = self.credential() => credential,
        };
        let (credential, token) = match credential {
            Ok(credential) => credential,
            Err(error) => {
                let retry = if error.is_terminal() {
                    Retry::Stop
                } else {
                    Retry::Backoff
                };
                return Ending::failed(error, retry);
            }
        };
        let url = format!("{}/v1/host", self.ws_base);
        let login = tokio::select! {
            _ = self.cancel.cancelled() => return Ending::cancelled(),
            login = control::login(
                &url,
                &self.origin,
                self.use_proxy,
                &self.identity,
                credential,
                Some(self.cont.clone()),
            ) => login,
        };
        let (mut socket, ok) = match login {
            Ok(login) => login,
            Err(fail) => {
                tracing::info!(link = %self.id, origin = %self.origin, ?fail, "[relay] login failed");
                return self.failed(fail, false);
            }
        };
        tracing::info!(link = %self.id, origin = %self.origin, "[relay] online");
        let started = Instant::now();
        let expires_at = match &token {
            Some(token) => ok.expires_at.or(Some(token.expires_at)),
            None => ok.expires_at,
        };
        let online = Online {
            limits: ok.limits,
            features: ok.features,
            expires_at,
        };
        let mut ending = self.online(&mut socket, online, token).await;
        ending.online_for = Some(started.elapsed());
        ending
    }

    fn failed(&self, fail: Fail, logged_in: bool) -> Ending {
        if fail.rejects_token() {
            if let LinkCredential::Srn(source) = &self.credential {
                source.invalidate();
            }
        }
        let (error, retry) = fail.for_link(self.cred_kind(), logged_in);
        Ending::failed(error, retry)
    }

    fn publish_online(&self, online: &Online) {
        self.set_state(LinkState::Online {
            limits: online.limits,
            expires_at: online.expires_at,
            features: online.features.clone(),
        });
    }

    /// `token`: the SRN token the login carried (none for an access key).
    async fn online(
        &mut self,
        socket: &mut DataSocket,
        mut online: Online,
        token: Option<SrnToken>,
    ) -> Ending {
        self.publish_online(&online);

        // The relay forgot the gate and the device list with the previous
        // connection: send the current ones.
        let gate = self.gate.borrow_and_update().clone();
        if let Some(gate) = gate {
            if gate.exp > server_now() {
                let frame = HostToRelay::PairArm {
                    gate_hash: gate.gate_hash,
                    exp: gate.exp,
                };
                if let Err(fail) = control::send(socket, &frame).await {
                    return self.failed(fail, true);
                }
            }
        }
        let devices = self.devices.borrow_and_update().clone();
        if let Some(list) = devices {
            let frame = HostToRelay::DevicesSync {
                rev: list.rev,
                devices: list.devices,
            };
            if let Err(fail) = control::send(socket, &frame).await {
                return self.failed(fail, true);
            }
        }

        let srn = match &self.credential {
            LinkCredential::Srn(source) => Some(source.clone()),
            LinkCredential::AccessKey(_) => None,
        };
        let mut relay_error: Option<(String, String)> = None;
        let mut ping_n: u64 = 0;
        let mut ping = tokio::time::interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut idle_deadline = Instant::now() + IDLE_TIMEOUT;
        let mut last_refresh: Option<Instant> = None;
        // The newest token sent to the relay: its own refresh time decides
        // when the login is refreshed next.
        let mut newest = token;
        let mut refresh_at = newest
            .as_ref()
            .map(|token| refresh_deadline(token.refresh_at(), None));
        let mut refresh: Option<BoxFuture<'static, Result<SrnToken, LinkError>>> = None;
        let mut refresh_retry = Backoff::new(REFRESH_RETRY_FIRST, REFRESH_RETRY_MAX);
        // The SpaceRing account this login is for: its token's, then that of
        // each `auth.refresh` the relay accepted (it refuses one naming
        // another account).
        let mut account = newest.as_ref().and_then(|token| token.account.clone());

        loop {
            tokio::select! {
                _ = self.cancel.cancelled() => {
                    close_politely(socket, NORMAL_CLOSE, "shutdown").await;
                    return Ending::cancelled();
                }
                message = socket.next() => {
                    idle_deadline = Instant::now() + IDLE_TIMEOUT;
                    let Some(message) = message else {
                        return self.failed(
                            Fail::Closed { code: None, reason: String::new(), relay_error },
                            true,
                        );
                    };
                    let frame = match control::parse_message(message, &relay_error) {
                        Ok(Some(frame)) => frame,
                        Ok(None) => continue,
                        Err(fail) => {
                            if matches!(fail, Fail::Protocol(_)) {
                                close_politely(socket, close::PROTOCOL, "protocol error").await;
                            }
                            return self.failed(fail, true);
                        }
                    };
                    match frame {
                        RelayToHost::Ping { n } => {
                            if let Err(fail) = control::send(socket, &HostToRelay::Pong { n }).await {
                                return self.failed(fail, true);
                            }
                        }
                        RelayToHost::Pong { .. } | RelayToHost::DevicesSynced { .. } => {}
                        RelayToHost::ConnOpen { conn_id, ticket, kind, tag } => {
                            if b64u_decode_array::<16>(&conn_id).is_err() {
                                tracing::warn!(link = %self.id, "[relay] ignored conn.open with an invalid connection id");
                                continue;
                            }
                            self.emit(LinkEvent::ConnOpen {
                                link_id: self.id.clone(),
                                conn_id,
                                ticket,
                                kind,
                                tag,
                                account: account.clone(),
                            });
                        }
                        RelayToHost::ConnGone { conn_id } => {
                            self.emit(LinkEvent::ConnGone { link_id: self.id.clone(), conn_id });
                        }
                        RelayToHost::DevicesRejected { rev, code, max } => {
                            tracing::info!(link = %self.id, rev, %code, max, "[relay] the relay rejected the device list");
                            self.emit(LinkEvent::DevicesRejected { link_id: self.id.clone(), rev, max });
                        }
                        RelayToHost::AuthOk { expires_at } => {
                            online.expires_at = Some(expires_at);
                            if let Some(token) = &newest {
                                refresh_at = Some(refresh_deadline(token.refresh_at(), last_refresh));
                                account = token.account.clone();
                            }
                            self.publish_online(&online);
                        }
                        RelayToHost::Drain { grace_ms } => {
                            tracing::info!(link = %self.id, grace_ms, "[relay] the relay is draining");
                            self.set_state(LinkState::Draining { grace_ms: u64::from(grace_ms) });
                            close_politely(socket, NORMAL_CLOSE, "drain").await;
                            return Ending::drained();
                        }
                        RelayToHost::Error { code, message } => {
                            tracing::warn!(link = %self.id, %code, %message, "[relay] the relay reported an error");
                            relay_error = Some((code, message));
                        }
                        other @ (RelayToHost::Challenge { .. } | RelayToHost::Ready { .. }) => {
                            close_politely(socket, close::PROTOCOL, "protocol error").await;
                            return self.failed(
                                Fail::Protocol(format!("unexpected {}", control::frame_name(&other))),
                                true,
                            );
                        }
                    }
                }
                _ = ping.tick() => {
                    ping_n = ping_n.wrapping_add(1);
                    if let Err(fail) = control::send(socket, &HostToRelay::Ping { n: ping_n }).await {
                        return self.failed(fail, true);
                    }
                }
                _ = tokio::time::sleep_until(idle_deadline) => {
                    close_politely(socket, close::TIMEOUT, "idle").await;
                    return Ending::failed(
                        LinkError::new(error_code::UNREACHABLE, "the relay stopped answering"),
                        Retry::Backoff,
                    );
                }
                Ok(()) = self.gate.changed() => {
                    let gate = self.gate.borrow_and_update().clone();
                    let frame = match gate {
                        Some(gate) if gate.exp > server_now() => HostToRelay::PairArm {
                            gate_hash: gate.gate_hash,
                            exp: gate.exp,
                        },
                        _ => HostToRelay::PairDisarm,
                    };
                    if let Err(fail) = control::send(socket, &frame).await {
                        return self.failed(fail, true);
                    }
                }
                Ok(()) = self.devices.changed() => {
                    let devices = self.devices.borrow_and_update().clone();
                    if let Some(list) = devices {
                        let frame = HostToRelay::DevicesSync { rev: list.rev, devices: list.devices };
                        if let Err(fail) = control::send(socket, &frame).await {
                            return self.failed(fail, true);
                        }
                    }
                }
                _ = sleep_until_some(refresh_at), if refresh_at.is_some() && refresh.is_none() => {
                    refresh_at = None;
                    if let Some(source) = &srn {
                        let source = source.clone();
                        let than = online.expires_at.unwrap_or(0);
                        refresh = Some(Box::pin(async move { source.token_newer(than).await }));
                    }
                }
                fetched = poll_some(&mut refresh) => {
                    refresh = None;
                    match fetched {
                        Ok(token) => {
                            refresh_retry.reset();
                            last_refresh = Some(Instant::now());
                            let frame = HostToRelay::AuthRefresh { token: token.token.clone() };
                            // `auth.ok` schedules the next refresh by it.
                            newest = Some(token);
                            if let Err(fail) = control::send(socket, &frame).await {
                                return self.failed(fail, true);
                            }
                        }
                        Err(error) if error.is_terminal() => {
                            tracing::warn!(link = %self.id, %error, "[relay] SpaceRing refused a new relay token");
                            close_politely(socket, NORMAL_CLOSE, "signed out").await;
                            return Ending::failed(error, Retry::Stop);
                        }
                        Err(error) => {
                            // The relay ends the login at expiry if this keeps
                            // failing; the reconnect then asks again.
                            tracing::info!(link = %self.id, %error, "[relay] could not get a new relay token yet");
                            let wait = refresh_retry.next(error.retry_after);
                            refresh_at = Some(Instant::now() + wait);
                        }
                    }
                }
            }
        }
    }
}

fn not_https() -> LinkError {
    LinkError::new(
        error_code::OTHER,
        "this SpaceRing relay is not reached over HTTPS; no token is sent to it",
    )
}

/// When to send `auth.refresh` for a login whose token is due for refresh at
/// `refresh_at` (unix seconds, `SrnToken::refresh_at`), and never sooner
/// than [`MIN_REFRESH_SPACING`] after the previous refresh.
fn refresh_deadline(refresh_at: i64, last_refresh: Option<Instant>) -> Instant {
    let wait = (refresh_at - server_now()).max(0);
    let at = Instant::now() + Duration::from_secs(u64::try_from(wait).unwrap_or(0));
    match last_refresh {
        Some(last) => at.max(last + MIN_REFRESH_SPACING),
        None => at,
    }
}

/// `1 s · 2^attempt`, at most 60 s, of which a random half is waited
/// (spreads reconnects of many hosts after a relay restart).
pub(crate) fn backoff_delay(attempt: u32) -> Duration {
    let base = BACKOFF_FIRST
        .saturating_mul(1u32 << attempt.min(6))
        .min(BACKOFF_MAX);
    let base_ms = u64::try_from(base.as_millis()).unwrap_or(u64::MAX);
    let half = base_ms / 2;
    let jitter = rand::thread_rng().gen_range(0..=half);
    Duration::from_millis(base_ms - half + jitter)
}

/// The wait before reconnect `attempt`: the first one anywhere in the first
/// second (full jitter: the many Hosts a relay restart dropped at once do
/// not come back in step), then [`backoff_delay`].
fn reconnect_delay(attempt: u32) -> Duration {
    if attempt == 0 {
        full_jitter(0, BACKOFF_FIRST, BACKOFF_FIRST, &mut rand::thread_rng())
    } else {
        backoff_delay(attempt)
    }
}

/// Whether a link the relay replaced tries again (B3.2): not when it was
/// replaced before within [`REPLACED_REPEAT`] (`since_last`); otherwise
/// when the session had just come online (`online_for`; `None`: replaced
/// while logging in) or the link itself was just started (`link_age`).
fn replaced_again(
    online_for: Option<Duration>,
    link_age: Duration,
    since_last: Option<Duration>,
) -> bool {
    if since_last.is_some_and(|since| since < REPLACED_REPEAT) {
        return false;
    }
    online_for.is_none_or(|lasted| lasted < YOUNG_SESSION) || link_age < YOUNG_LINK
}

/// A random wait in [`REPLACED_RETRY`].
fn replaced_delay() -> Duration {
    let (min, max) = REPLACED_RETRY;
    let min_ms = u64::try_from(min.as_millis()).unwrap_or(u64::MAX);
    let max_ms = u64::try_from(max.as_millis()).unwrap_or(u64::MAX);
    Duration::from_millis(rand::thread_rng().gen_range(min_ms..=max_ms.max(min_ms)))
}

async fn sleep_until_some(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

async fn poll_some<T>(future: &mut Option<BoxFuture<'static, T>>) -> T {
    match future.as_mut() {
        Some(future) => future.await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_to_a_minute_with_jitter() {
        for _ in 0..50 {
            let first = backoff_delay(0);
            assert!(first >= Duration::from_millis(500) && first <= Duration::from_secs(1));
            let third = backoff_delay(2);
            assert!(third >= Duration::from_secs(2) && third <= Duration::from_secs(4));
            for attempt in [6, 7, 30, u32::MAX] {
                let late = backoff_delay(attempt);
                assert!(late >= Duration::from_secs(30) && late <= BACKOFF_MAX);
            }
        }
    }

    #[test]
    fn the_first_reconnect_is_anywhere_in_the_first_second() {
        let draws: Vec<Duration> = (0..200).map(|_| reconnect_delay(0)).collect();
        assert!(draws.iter().all(|wait| *wait <= BACKOFF_FIRST));
        // Full jitter: not only the upper half.
        assert!(draws.iter().any(|wait| *wait < Duration::from_millis(500)));
        for _ in 0..50 {
            let third = reconnect_delay(2);
            assert!(third >= Duration::from_secs(2) && third <= Duration::from_secs(4));
        }
    }

    #[test]
    fn a_replacement_is_retried_only_when_it_looks_like_a_late_own_login() {
        let long = Duration::from_secs(3600);
        // Replaced while logging in, or right after coming online.
        assert!(replaced_again(None, long, None));
        assert!(replaced_again(Some(Duration::from_secs(5)), long, None));
        // A link just started (its slot restarted), even after a while
        // online.
        assert!(replaced_again(Some(Duration::from_secs(40)), Duration::from_secs(45), None));
        // Online for long on a link started long ago: another process.
        assert!(!replaced_again(Some(Duration::from_secs(600)), long, None));
        // A second time within ten minutes: stop, however young.
        assert!(!replaced_again(None, long, Some(Duration::from_secs(60))));
        assert!(!replaced_again(
            Some(Duration::from_secs(1)),
            Duration::from_secs(2),
            Some(Duration::from_secs(599))
        ));
        // Long after the last one it counts as a first time again.
        assert!(replaced_again(None, long, Some(Duration::from_secs(601))));
        for _ in 0..50 {
            let wait = replaced_delay();
            assert!(wait >= REPLACED_RETRY.0 && wait <= REPLACED_RETRY.1);
        }
    }

    #[tokio::test]
    async fn refresh_is_scheduled_at_the_tokens_refresh_time() {
        let now = Instant::now();
        let at = refresh_deadline(server_now() + 600, None);
        let wait = at - now;
        assert!(wait >= Duration::from_secs(598) && wait <= Duration::from_secs(601));
        // Already past it: at once.
        assert!(refresh_deadline(server_now() - 60, None) <= Instant::now());
        // But never right after the previous refresh.
        let last = Instant::now();
        assert!(refresh_deadline(server_now() - 60, Some(last)) >= last + MIN_REFRESH_SPACING);
    }
}
