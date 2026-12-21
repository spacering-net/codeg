//! SpaceRing pairing tickets, as this Host checks them (protocol §8.5 and
//! the account pairing of §9.3): a Device of the account this Host's
//! SpaceRing relay login is for asks to pair with a ticket SpaceRing signed,
//! instead of a QR code's secret. The relay checked the ticket already; the
//! Host checks it again itself before it answers the handshake, against
//! SpaceRing's own keys, and lets each ticket in once.
//!
//! - The keys: SpaceRing's JWKS, fetched when a ticket first needs it (no
//!   request at startup), kept in memory, fetched again when ten minutes
//!   old and at most once a minute for a key id it does not list. A failed
//!   fetch keeps the last copy, but a copy whose last successful fetch is
//!   more than seven days old, or a JWKS without keys, checks no ticket —
//!   the relay's rules for new logins.
//! - The ticket: signed by one of those keys, for this Host, for the
//!   account of the relay login the Device came through (never the account
//!   signed in now: the login is what the relay matched), for the Noise key
//!   the Device runs the handshake with, issued since this process started
//!   (the tickets seen before a restart are forgotten), and never seen
//!   before. Its `jti` is taken in one table for the whole process, kept
//!   until the ticket can no longer pass (`exp` plus the clock allowance).

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use codeg_relay_proto::{
    verify_pair_ticket, Jwks, PairTicketClaims, TokenError, TOKEN_CLOCK_SKEW_SECS,
};

use super::srn::{clock_offset, unix_now};

/// A JWKS this old is fetched again before it is used.
pub const JWKS_REFRESH_SECS: i64 = 600;
/// At most one fetch this often for a key id the JWKS does not list (or
/// while there is no JWKS at all).
pub const JWKS_REFETCH_MIN_SECS: i64 = 60;
/// A JWKS whose last successful fetch is older than this checks no ticket.
pub const JWKS_MAX_STALE_SECS: i64 = 7 * 24 * 3600;
/// Tickets taken at once, at most: a ticket lives five minutes, so this is
/// far beyond any real use, and bounds what a flood can hold.
const MAX_TICKETS: usize = 10_000;

/// The `iss` tickets must carry: the SpaceRing origin this build talks to,
/// whose JWKS signs them — `https://spacering.net`
/// (`codeg_relay_proto::SRN_ISSUER`) in every release build; a development
/// build pointed at another site (`CODEG_SRN_ORIGIN`) expects that site's.
pub(crate) fn ticket_issuer() -> String {
    crate::harness::origin::current().as_str().to_string()
}

/// Why a pairing ticket is refused. Every one closes the connection with
/// 4401 `bad_ticket` before msg2; the reason stays in this Host's log.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum TicketRefusal {
    #[error("SpaceRing's signing keys could not be fetched")]
    NoKeys,
    #[error("SpaceRing's signing keys were last fetched more than seven days ago")]
    StaleKeys,
    #[error("invalid ticket: {0}")]
    Invalid(#[from] TokenError),
    #[error("the ticket is for another computer")]
    OtherHost,
    #[error("the relay login it came through is not a SpaceRing account's")]
    NoAccount,
    #[error("the ticket is for another SpaceRing account than the relay login's")]
    OtherAccount,
    #[error("the ticket is for another device key than the handshake's")]
    OtherDevice,
    #[error("the ticket was issued before Codeg started")]
    BeforeStart,
    #[error("the ticket was used before")]
    Replayed,
    #[error("too many tickets in use")]
    Full,
}

/// This computer's clock and how far SpaceRing's is off it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Clock {
    /// Unix seconds by this computer's clock.
    pub local: i64,
    /// SpaceRing's clock minus this computer's (`srn::clock_offset`).
    pub offset: i64,
}

impl Clock {
    pub fn now() -> Clock {
        Clock {
            local: unix_now(),
            offset: clock_offset(),
        }
    }

    /// Unix seconds by SpaceRing's clock, which tickets are written in.
    fn server(&self) -> i64 {
        self.local.saturating_add(self.offset)
    }
}

/// What a ticket must match.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Expected<'a> {
    /// This Host's `hostId`.
    pub host_id: &'a str,
    /// The `sub` of the relay login the Device came through; `None` on a
    /// link that is not SpaceRing's.
    pub account: Option<&'a str>,
    /// The Device's static key, from the handshake.
    pub device_key: &'a [u8; 32],
}

/// SpaceRing's JWKS, cached. Times are this computer's clock.
#[derive(Default)]
pub(crate) struct JwksCache {
    state: Mutex<JwksState>,
    /// One fetch at a time: the pairings that need one at once share it.
    fetching: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct JwksState {
    /// The last JWKS fetched (possibly without keys).
    jwks: Option<Arc<Jwks>>,
    /// When it was fetched.
    fetched_at: Option<i64>,
    /// When a fetch was last started, whatever came of it.
    attempted_at: Option<i64>,
}

impl JwksCache {
    fn lock(&self) -> MutexGuard<'_, JwksState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a ticket checked at `now` waits for a fetch first. `unknown_kid`:
    /// the copy lacks the ticket's key.
    fn wants_fetch(&self, now: i64, unknown_kid: bool) -> bool {
        let state = self.lock();
        let Some(attempted) = state.attempted_at else {
            return true;
        };
        let since = now.saturating_sub(attempted);
        if state.jwks.is_none() || unknown_kid {
            since >= JWKS_REFETCH_MIN_SECS
        } else {
            since >= JWKS_REFRESH_SECS
        }
    }

    /// The keys to check a ticket with at `now`, fetched with `fetch` first
    /// when due. `unknown_kid`: the last copy did not list the ticket's key.
    pub async fn keys<F, Fut>(
        &self,
        now: i64,
        unknown_kid: bool,
        fetch: F,
    ) -> Result<Arc<Jwks>, TicketRefusal>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Jwks, String>>,
    {
        if self.wants_fetch(now, unknown_kid) {
            let _fetching = self.fetching.lock().await;
            // Another pairing may have fetched while this one waited.
            if self.wants_fetch(now, unknown_kid) {
                self.lock().attempted_at = Some(now);
                match fetch().await {
                    Ok(jwks) => {
                        tracing::info!(
                            target: "codeg_lib::relay",
                            "[RELAY] fetched SpaceRing's signing keys ({})",
                            jwks.keys.len()
                        );
                        let mut state = self.lock();
                        state.jwks = Some(Arc::new(jwks));
                        state.fetched_at = Some(now);
                    }
                    Err(error) => tracing::warn!(
                        target: "codeg_lib::relay",
                        "[RELAY] SpaceRing's signing keys could not be fetched; keeping the last ones: {error}"
                    ),
                }
            }
        }
        self.usable(now)
    }

    fn usable(&self, now: i64) -> Result<Arc<Jwks>, TicketRefusal> {
        let state = self.lock();
        let jwks = state
            .jwks
            .clone()
            .filter(|jwks| !jwks.keys.is_empty())
            .ok_or(TicketRefusal::NoKeys)?;
        let age = now.saturating_sub(state.fetched_at.unwrap_or(i64::MIN));
        if age > JWKS_MAX_STALE_SECS {
            return Err(TicketRefusal::StaleKeys);
        }
        Ok(jwks)
    }
}

/// The tickets taken, by `jti`, each until it can no longer pass.
#[derive(Default)]
struct TakenTickets {
    until: HashMap<String, i64>,
}

impl TakenTickets {
    /// Takes `jti` until `until` (SpaceRing's clock); refused when it is
    /// taken already, or when the table is full.
    fn take(&mut self, jti: &str, until: i64, now: i64) -> Result<(), TicketRefusal> {
        self.until.retain(|_, kept| *kept >= now);
        if self.until.contains_key(jti) {
            return Err(TicketRefusal::Replayed);
        }
        if self.until.len() >= MAX_TICKETS {
            return Err(TicketRefusal::Full);
        }
        self.until.insert(jti.to_string(), until);
        Ok(())
    }
}

/// The pairing tickets of one process: SpaceRing's keys and the tickets
/// already let in.
pub(crate) struct PairTickets {
    issuer: String,
    /// Unix seconds (this computer's clock) the process started at.
    started_at: i64,
    jwks: JwksCache,
    taken: Mutex<TakenTickets>,
}

impl PairTickets {
    /// `issuer`: the `iss` tickets must carry; `started_at`: when this
    /// process started (this computer's clock).
    pub fn new(issuer: impl Into<String>, started_at: i64) -> PairTickets {
        PairTickets {
            issuer: issuer.into(),
            started_at,
            jwks: JwksCache::default(),
            taken: Mutex::new(TakenTickets::default()),
        }
    }

    /// Checks `ticket` against `expected` and takes it: once this returns
    /// `Ok`, no other connection can use the same ticket. `fetch` gets
    /// SpaceRing's JWKS when the cached one is due (at most twice: once
    /// more for a key it does not list).
    pub async fn check<F, Fut>(
        &self,
        ticket: &str,
        expected: Expected<'_>,
        clock: Clock,
        fetch: F,
    ) -> Result<PairTicketClaims, TicketRefusal>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<Jwks, String>>,
    {
        let now = clock.server();
        let jwks = self.jwks.keys(clock.local, false, &fetch).await?;
        let claims = match verify_pair_ticket(ticket, &jwks, &self.issuer, now) {
            Err(TokenError::UnknownKid) => {
                // A key SpaceRing added since the last fetch.
                let jwks = self.jwks.keys(clock.local, true, &fetch).await?;
                verify_pair_ticket(ticket, &jwks, &self.issuer, now)?
            }
            other => other?,
        };
        if claims.hid != expected.host_id {
            return Err(TicketRefusal::OtherHost);
        }
        match expected.account {
            None => return Err(TicketRefusal::NoAccount),
            Some(account) if account != claims.sub => return Err(TicketRefusal::OtherAccount),
            Some(_) => {}
        }
        if claims.device_key() != *expected.device_key {
            return Err(TicketRefusal::OtherDevice);
        }
        // The start in SpaceRing's time, by the offset known now.
        if claims.iat < self.started_at.saturating_add(clock.offset) {
            return Err(TicketRefusal::BeforeStart);
        }
        // Kept for as long as the ticket could pass a check.
        let until = claims.exp.saturating_add(TOKEN_CLOCK_SKEW_SECS);
        self.taken
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(&claims.jti, until, now)?;
        Ok(claims)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use codeg_relay_proto::{
        b64u_encode, generate_x25519_private_key, host_id_from_pk, sign_compact, x25519_public_key,
        Jwk,
    };
    use ed25519_dalek::SigningKey;
    use serde_json::{json, Value};

    use super::*;

    const ISSUER: &str = "https://spacering.net";
    const ACCOUNT: &str = "1234";
    /// SpaceRing's clock at the first check; this computer's runs 5 s
    /// behind it.
    const NOW: i64 = 1_800_000_000;
    const OFFSET: i64 = 5;

    fn key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    fn jwks(kids: &[(&str, u8)]) -> Jwks {
        Jwks {
            keys: kids
                .iter()
                .map(|(kid, seed)| Jwk::ed25519(kid, &key(*seed).verifying_key()))
                .collect(),
        }
    }

    /// `secs` after the first check.
    fn at(secs: i64) -> Clock {
        Clock {
            local: NOW - OFFSET + secs,
            offset: OFFSET,
        }
    }

    /// One Host's tickets, the keys SpaceRing serves (counting the
    /// fetches), and a Device's key.
    struct Rig {
        tickets: PairTickets,
        host_id: String,
        device: [u8; 32],
        served: Mutex<Result<Jwks, String>>,
        fetches: AtomicUsize,
    }

    impl Rig {
        /// Started ten minutes before the first check.
        fn new() -> Rig {
            Rig::started(NOW - OFFSET - 600)
        }

        fn started(started_at: i64) -> Rig {
            Rig {
                tickets: PairTickets::new(ISSUER, started_at),
                host_id: host_id_from_pk(&[7; 32]),
                device: x25519_public_key(&generate_x25519_private_key()).unwrap(),
                served: Mutex::new(Ok(jwks(&[("k1", 1)]))),
                fetches: AtomicUsize::new(0),
            }
        }

        fn serve(&self, jwks: Result<Jwks, String>) {
            *self.served.lock().unwrap() = jwks;
        }

        fn fetches(&self) -> usize {
            self.fetches.load(Ordering::SeqCst)
        }

        /// Ticket claims for this Host, account and Device, issued at
        /// `secs` after the first check.
        fn claims(&self, secs: i64, jti: &str) -> Value {
            json!({
                "iss": ISSUER,
                "aud": "codeg-relay-pair",
                "sub": ACCOUNT,
                "hid": self.host_id,
                "dpk": b64u_encode(self.device),
                "iat": NOW + secs - 10,
                "exp": NOW + secs + 290,
                "jti": jti,
            })
        }

        /// Checks `ticket` from a Device holding `device` on a link of
        /// `account`.
        async fn check_as(
            &self,
            ticket: &str,
            account: Option<&str>,
            device: &[u8; 32],
            clock: Clock,
        ) -> Result<PairTicketClaims, TicketRefusal> {
            let expected = Expected {
                host_id: &self.host_id,
                account,
                device_key: device,
            };
            let fetch = || {
                self.fetches.fetch_add(1, Ordering::SeqCst);
                std::future::ready(self.served.lock().unwrap().clone())
            };
            self.tickets.check(ticket, expected, clock, fetch).await
        }

        /// The Device of this rig on a link of [`ACCOUNT`].
        async fn check(
            &self,
            ticket: &str,
            clock: Clock,
        ) -> Result<PairTicketClaims, TicketRefusal> {
            self.check_as(ticket, Some(ACCOUNT), &self.device, clock)
                .await
        }
    }

    fn sign(claims: &Value, kid: &str, seed: u8) -> String {
        let header = json!({ "alg": "EdDSA", "kid": kid, "typ": "JWT" });
        sign_compact(&header, claims.to_string().as_bytes(), &key(seed))
    }

    #[tokio::test]
    async fn a_ticket_for_this_host_account_and_device_is_let_in_once() {
        let rig = Rig::new();
        let ticket = sign(&rig.claims(0, "a"), "k1", 1);
        let claims = rig.check(&ticket, at(0)).await.unwrap();
        assert_eq!(claims.device_key(), rig.device);
        // Fetched once, when first needed.
        assert_eq!(rig.fetches(), 1);
        // The same ticket again, from anywhere: refused.
        assert_eq!(
            rig.check(&ticket, at(1)).await,
            Err(TicketRefusal::Replayed)
        );
        // Another ticket (another `jti`) still goes.
        let other = sign(&rig.claims(1, "b"), "k1", 1);
        assert!(rig.check(&other, at(1)).await.is_ok());
    }

    #[tokio::test]
    async fn a_ticket_not_signed_by_spacering_is_refused() {
        let rig = Rig::new();
        // It names k1, but another key signed it.
        let forged = sign(&rig.claims(0, "a"), "k1", 2);
        assert_eq!(
            rig.check(&forged, at(0)).await,
            Err(TicketRefusal::Invalid(TokenError::BadSignature))
        );
        // A relay token is no pairing ticket.
        let mut relay_token = rig.claims(0, "a");
        relay_token["aud"] = json!("codeg-relay");
        assert_eq!(
            rig.check(&sign(&relay_token, "k1", 1), at(0)).await,
            Err(TicketRefusal::Invalid(TokenError::BadAudience))
        );
    }

    #[tokio::test]
    async fn a_ticket_must_name_this_host_the_links_account_and_the_handshakes_key() {
        let rig = Rig::new();
        let ticket = sign(&rig.claims(0, "a"), "k1", 1);
        // The link logged in as another account (whoever is signed in now).
        assert_eq!(
            rig.check_as(&ticket, Some("1235"), &rig.device, at(0))
                .await,
            Err(TicketRefusal::OtherAccount)
        );
        // A link with no SpaceRing account at all.
        assert_eq!(
            rig.check_as(&ticket, None, &rig.device, at(0)).await,
            Err(TicketRefusal::NoAccount)
        );
        // The handshake ran with another key than the one SpaceRing named.
        let stranger = x25519_public_key(&generate_x25519_private_key()).unwrap();
        assert_eq!(
            rig.check_as(&ticket, Some(ACCOUNT), &stranger, at(0)).await,
            Err(TicketRefusal::OtherDevice)
        );
        // Another computer's ticket.
        let mut elsewhere = rig.claims(0, "a");
        elsewhere["hid"] = json!(host_id_from_pk(&[8; 32]));
        assert_eq!(
            rig.check(&sign(&elsewhere, "k1", 1), at(0)).await,
            Err(TicketRefusal::OtherHost)
        );
        // None of these refusals used the ticket up.
        assert!(rig.check(&ticket, at(0)).await.is_ok());
    }

    #[tokio::test]
    async fn a_ticket_issued_before_this_process_started_is_refused() {
        // Started a minute before the check by this computer's clock: 60 s
        // before NOW by SpaceRing's.
        let rig = Rig::started(NOW - OFFSET - 60);
        let mut early = rig.claims(0, "a");
        early["iat"] = json!(NOW - 61);
        early["exp"] = json!(NOW + 200);
        assert_eq!(
            rig.check(&sign(&early, "k1", 1), at(0)).await,
            Err(TicketRefusal::BeforeStart)
        );
        let mut since = rig.claims(0, "a");
        since["iat"] = json!(NOW - 60);
        since["exp"] = json!(NOW + 200);
        assert!(rig.check(&sign(&since, "k1", 1), at(0)).await.is_ok());
    }

    #[tokio::test]
    async fn keys_older_than_a_week_check_no_ticket() {
        let rig = Rig::started(NOW - OFFSET - JWKS_MAX_STALE_SECS - 600);
        let ticket = |secs: i64, jti: &str| sign(&rig.claims(secs, jti), "k1", 1);
        assert!(rig.check(&ticket(0, "a"), at(0)).await.is_ok());

        // SpaceRing unreachable since: the last keys keep working…
        rig.serve(Err("offline".into()));
        assert!(rig.check(&ticket(3600, "b"), at(3600)).await.is_ok());
        let week = JWKS_MAX_STALE_SECS;
        assert!(rig.check(&ticket(week, "c"), at(week)).await.is_ok());
        // …for seven days, not longer.
        assert_eq!(
            rig.check(&ticket(week + 1, "d"), at(week + 1)).await,
            Err(TicketRefusal::StaleKeys)
        );
        // Back online: fresh keys, tickets pass again.
        rig.serve(Ok(jwks(&[("k1", 1)])));
        let later = week + JWKS_REFRESH_SECS;
        assert!(rig.check(&ticket(later, "e"), at(later)).await.is_ok());
    }

    #[tokio::test]
    async fn no_keys_no_tickets() {
        let rig = Rig::new();
        rig.serve(Err("offline".into()));
        let ticket = sign(&rig.claims(0, "a"), "k1", 1);
        assert_eq!(rig.check(&ticket, at(0)).await, Err(TicketRefusal::NoKeys));
        // A JWKS without keys checks nothing either.
        rig.serve(Ok(Jwks::default()));
        let later = JWKS_REFETCH_MIN_SECS;
        let ticket = sign(&rig.claims(later, "b"), "k1", 1);
        assert_eq!(
            rig.check(&ticket, at(later)).await,
            Err(TicketRefusal::NoKeys)
        );
        assert_eq!(rig.fetches(), 2);
    }

    #[tokio::test]
    async fn keys_are_fetched_every_ten_minutes_and_for_a_new_key_once_a_minute() {
        let rig = Rig::new();
        let ticket =
            |kid: &str, seed: u8, secs: i64, jti: &str| sign(&rig.claims(secs, jti), kid, seed);
        assert!(rig.check(&ticket("k1", 1, 0, "a"), at(0)).await.is_ok());
        assert!(rig.check(&ticket("k1", 1, 30, "b"), at(30)).await.is_ok());
        assert_eq!(rig.fetches(), 1);

        // SpaceRing adds k2. A ticket signed with it gets a fetch of its
        // own, but not within a minute of the last one.
        rig.serve(Ok(jwks(&[("k1", 1), ("k2", 2)])));
        assert_eq!(
            rig.check(&ticket("k2", 2, 40, "c"), at(40)).await,
            Err(TicketRefusal::Invalid(TokenError::UnknownKid))
        );
        assert_eq!(rig.fetches(), 1);
        assert!(rig.check(&ticket("k2", 2, 61, "d"), at(61)).await.is_ok());
        assert_eq!(rig.fetches(), 2);

        // Known keys: no fetch until the copy is ten minutes old.
        assert!(rig.check(&ticket("k1", 1, 600, "e"), at(600)).await.is_ok());
        assert_eq!(rig.fetches(), 2);
        // k1 withdrawn: the ten-minute refresh drops it.
        rig.serve(Ok(jwks(&[("k2", 2)])));
        assert_eq!(
            rig.check(&ticket("k1", 1, 661, "f"), at(661)).await,
            Err(TicketRefusal::Invalid(TokenError::UnknownKid))
        );
        assert_eq!(rig.fetches(), 3);
    }

    #[test]
    fn a_release_build_checks_spacerings_own_tickets_and_keys() {
        use crate::harness::origin::Origin;
        assert_eq!(Origin::release().as_str(), codeg_relay_proto::SRN_ISSUER);
        assert_eq!(
            crate::srn::client::RELAY_JWKS_PATH,
            codeg_relay_proto::SRN_JWKS_PATH
        );
    }

    #[test]
    fn taken_tickets_are_kept_until_they_could_no_longer_pass() {
        let mut taken = TakenTickets::default();
        taken.take("a", 100, 0).unwrap();
        assert_eq!(taken.take("a", 100, 100), Err(TicketRefusal::Replayed));
        // Past its time it is forgotten (it would fail its own check now).
        assert!(taken.take("a", 300, 101).is_ok());
        // Full: refused, rather than forgetting one that could still pass.
        let mut full = TakenTickets::default();
        for n in 0..MAX_TICKETS {
            full.take(&n.to_string(), 1_000, 0).unwrap();
        }
        assert_eq!(full.take("x", 1_000, 0), Err(TicketRefusal::Full));
        assert!(full.take("x", 1_000, 1_001).is_ok());
    }
}
