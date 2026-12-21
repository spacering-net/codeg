//! SpaceRing's hosted relay: registering this Host with the signed-in
//! SpaceRing account and getting the relay tokens its relay logins carry
//! (protocol §8.2, §8.3).
//!
//! A token only ever goes to a relay whose host ends with SpaceRing's relay
//! suffix (`codeg_relay_proto::SRN_RELAY_HOST_SUFFIX`, `.relay.codeg.app`;
//! [`srn_relay_allowed`]; a debug build may change the suffix with
//! `CODEG_SRN_RELAY_SUFFIX`) and that the relay region config lists
//! (`srn_regions`): the link checks the first, the runtime only dials nodes
//! of the second.
//!
//! The two SpaceRing requests go through the selected region's entry first
//! ([`SrnTokenSource::set_region`]) and to the main site when that entry
//! does not answer or answers 5xx (`srn::client`). A token request also
//! tells SpaceRing this Host's Noise key with its binding to the identity,
//! and the selected region: what the account's mobile apps need to pair
//! with this Host from SpaceRing's list (protocol §8.5).
//!
//! Every token tells SpaceRing's time (its `iat`): this computer's clock
//! is read against it ([`server_now`]), so a clock that is off neither
//! refreshes tokens at the wrong moment nor arms pairing gates that a relay
//! already finds expired, and the status says when it is far off
//! ([`clock_skew`]).

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use codeg_relay_proto::{b64u_decode, b64u_encode, HostIdentity, Limits, AUTH_REFRESH_JITTER_SECS};
use rand::Rng;
use tokio::sync::watch;

use super::link::{error_code, is_loopback_origin, LinkError};
use super::srn_regions::{RefreshTrigger, SrnRegions};
use crate::harness::origin::Origin;
use crate::srn::account::AccountService;
use crate::srn::{
    RelayApiError, RelayRegisterRequest, RelayRegisterResponse, RelayTokenRequest,
    RelayTokenResponse,
};

/// How long before a token expires its login is refreshed (`auth.refresh`),
/// at the most: a random `0..=AUTH_REFRESH_JITTER_SECS` is added per token,
/// and a short-lived token refreshes halfway instead
/// ([`SrnToken::refresh_at`]).
pub const TOKEN_REFRESH_LEAD_SECS: i64 = codeg_relay_proto::AUTH_REFRESH_LEAD_SECS;

/// Overrides the relay host suffix in debug builds (local relays).
pub const RELAY_SUFFIX_ENV: &str = "CODEG_SRN_RELAY_SUFFIX";

/// A clock this far from SpaceRing's (either way) is flagged in the status.
pub const CLOCK_SKEW_WARN_SECS: i64 = 300;
/// Differences this small are the request's own latency, not the clock.
const CLOCK_SKEW_IGNORED_SECS: i64 = 5;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One sign-in: the account's SRN number and the account generation it is
/// signed in under. Signing out and back in to the same account is another
/// sign-in, whose tokens and requests are its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignIn {
    pub srn: u64,
    pub generation: u64,
}

/// What the token source needs of the SpaceRing account; implemented by
/// [`AccountService`], and by stand-ins in tests. `region` is the selected
/// relay region's entry, asked before the main site.
pub trait RelayAccount: Send + Sync + 'static {
    /// Resolves once the stored sign-in has been read.
    fn wait_loaded(&self) -> BoxFuture<'_, ()>;
    fn current_sign_in(&self) -> Option<SignIn>;
    fn relay_scope_granted(&self) -> bool;
    fn relay_register<'a>(
        &'a self,
        request: RelayRegisterRequest,
        region: Option<&'a Origin>,
    ) -> BoxFuture<'a, Result<RelayRegisterResponse, RelayApiError>>;
    fn relay_token<'a>(
        &'a self,
        request: RelayTokenRequest,
        region: Option<&'a Origin>,
    ) -> BoxFuture<'a, Result<RelayTokenResponse, RelayApiError>>;
}

/// The selected relay region: its id, and its `api` origin, asked first
/// for SpaceRing's relay requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedRegion {
    pub id: String,
    pub api: String,
}

impl SelectedRegion {
    pub fn new(id: impl Into<String>, api: impl Into<String>) -> Self {
        SelectedRegion {
            id: id.into(),
            api: api.into(),
        }
    }
}

impl RelayAccount for AccountService {
    fn wait_loaded(&self) -> BoxFuture<'_, ()> {
        Box::pin(AccountService::wait_loaded(self))
    }

    fn current_sign_in(&self) -> Option<SignIn> {
        AccountService::current_sign_in(self).map(|(srn, generation)| SignIn { srn, generation })
    }

    fn relay_scope_granted(&self) -> bool {
        AccountService::relay_scope_granted(self)
    }

    fn relay_register<'a>(
        &'a self,
        request: RelayRegisterRequest,
        region: Option<&'a Origin>,
    ) -> BoxFuture<'a, Result<RelayRegisterResponse, RelayApiError>> {
        Box::pin(AccountService::relay_register(self, request, region))
    }

    fn relay_token<'a>(
        &'a self,
        request: RelayTokenRequest,
        region: Option<&'a Origin>,
    ) -> BoxFuture<'a, Result<RelayTokenResponse, RelayApiError>> {
        Box::pin(AccountService::relay_token(self, request, region))
    }
}

/// A relay token and what came with it.
#[derive(Clone, PartialEq, Eq)]
pub struct SrnToken {
    /// Compact JWS; secret.
    pub token: String,
    /// Unix seconds.
    pub expires_at: i64,
    pub limits: Limits,
    /// `free` or `paid`.
    pub tier: String,
    /// The relay region config revision SpaceRing serves now, when it said.
    pub regions_rev: Option<u64>,
    /// The SpaceRing account the token is for: its `sub` claim, read
    /// without checking the signature (the relay checks it, and refuses a
    /// login whose token is not this account's). `None` when the token
    /// names none.
    pub account: Option<String>,
    /// Unix seconds this Host got it.
    received_at: i64,
    /// Added to the refresh lead; chosen once per token so the many Hosts
    /// that got a token at the same moment do not all refresh at once.
    jitter: i64,
}

impl std::fmt::Debug for SrnToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SrnToken")
            .field("token", &"[redacted]")
            .field("expires_at", &self.expires_at)
            .field("limits", &self.limits)
            .field("tier", &self.tier)
            .field("regions_rev", &self.regions_rev)
            .field("account", &self.account)
            .field("received_at", &self.received_at)
            .field("jitter", &self.jitter)
            .finish()
    }
}

impl SrnToken {
    fn new(answer: RelayTokenResponse, received_at: i64, jitter: i64) -> Self {
        SrnToken {
            account: token_subject(&answer.token),
            token: answer.token,
            expires_at: answer.expires_at,
            limits: Limits {
                hosts: answer.limits.hosts,
                devices: answer.limits.devices,
                conns: answer.limits.conns,
                bps: answer.limits.bps,
            },
            tier: answer.tier,
            regions_rev: answer.regions_rev,
            received_at,
            jitter,
        }
    }

    /// When the link refreshes its login (`auth.refresh`), in Unix seconds
    /// of SpaceRing's clock ([`server_now`]):
    /// [`TOKEN_REFRESH_LEAD_SECS`] plus this token's jitter before it
    /// expires, or halfway through its life when that comes later — a
    /// short-lived token would otherwise be due for refresh the moment it
    /// arrives, and be refreshed in a loop. Until then the token source
    /// hands this token out again.
    pub fn refresh_at(&self) -> i64 {
        let half_life = (self.expires_at - self.received_at).max(0) / 2;
        let lead = (TOKEN_REFRESH_LEAD_SECS + self.jitter).min(half_life);
        self.expires_at - lead
    }

    fn usable(&self, now: i64) -> bool {
        now < self.refresh_at()
    }
}

/// A token, the sign-in it was given to and the region it named.
struct CachedToken {
    sign_in: SignIn,
    /// The region id the request named: SpaceRing records it, and the
    /// mobile app dials that region's nodes first, so a token asked for
    /// before the owner chose another region is asked for again.
    region: Option<String>,
    token: SrnToken,
}

/// What a request in flight ends with; `None` until it has.
type Answer = Option<Result<SrnToken, LinkError>>;

/// The SpaceRing request in flight, which every caller of the same sign-in
/// waits for.
struct Inflight {
    id: u64,
    sign_in: SignIn,
    answer: watch::Receiver<Answer>,
}

/// SpaceRing relay tokens for one Host identity.
pub struct SrnTokenSource {
    inner: Arc<Inner>,
    relay_suffix: String,
}

/// What a request in flight works with: shared with the task that makes it,
/// which outlives any one caller.
struct Inner {
    account: Arc<dyn RelayAccount>,
    identity: Arc<HostIdentity>,
    host_name: Mutex<String>,
    register_allowed: AtomicBool,
    /// The selected relay region: its entry, asked first, and its id, sent
    /// with token requests.
    region: Mutex<Option<(String, Option<Origin>)>>,
    /// Told when a token names a newer region config.
    regions: Mutex<Option<Arc<SrnRegions>>>,
    /// Used only during the same sign-in.
    cache: Mutex<Option<CachedToken>>,
    inflight: Mutex<Option<Inflight>>,
    next_request: AtomicU64,
}

impl SrnTokenSource {
    /// `register_allowed`: the person turned SpaceRing's relay on, so a host
    /// SpaceRing does not know (a new or reset identity) is registered under
    /// `host_name` instead of failing.
    pub fn new(
        account: Arc<AccountService>,
        identity: Arc<HostIdentity>,
        host_name: impl Into<String>,
        register_allowed: bool,
    ) -> Self {
        Self::with_account(account, identity, host_name, register_allowed)
    }

    /// [`SrnTokenSource::new`] over any [`RelayAccount`].
    pub fn with_account(
        account: Arc<dyn RelayAccount>,
        identity: Arc<HostIdentity>,
        host_name: impl Into<String>,
        register_allowed: bool,
    ) -> Self {
        SrnTokenSource {
            inner: Arc::new(Inner {
                account,
                identity,
                host_name: Mutex::new(host_name.into()),
                register_allowed: AtomicBool::new(register_allowed),
                region: Mutex::new(None),
                regions: Mutex::new(None),
                cache: Mutex::new(None),
                inflight: Mutex::new(None),
                next_request: AtomicU64::new(0),
            }),
            relay_suffix: configured_relay_suffix(),
        }
    }

    /// Accept relays under `suffix` instead (tests run relays on loopback).
    #[cfg(any(test, feature = "test-utils"))]
    pub fn with_relay_suffix(mut self, suffix: &str) -> Self {
        self.relay_suffix = suffix.to_string();
        self
    }

    /// Wires the region store: a token naming a `regionsRev` newer than the
    /// config in effect makes the store fetch it.
    pub fn with_regions(self, regions: Arc<SrnRegions>) -> Self {
        *lock(&self.inner.regions) = Some(regions);
        self
    }

    pub fn identity(&self) -> &Arc<HostIdentity> {
        &self.inner.identity
    }

    pub fn set_host_name(&self, name: impl Into<String>) {
        *lock(&self.inner.host_name) = name.into();
    }

    pub fn set_register_allowed(&self, allowed: bool) {
        self.inner.register_allowed.store(allowed, Ordering::SeqCst);
    }

    /// The selected relay region. Its `api` origin is asked first for
    /// `relay/hosts` and `relay/token` (the main site after it when it does
    /// not answer or answers 5xx; an origin that is not one is not used),
    /// and its id goes with every token request. `None`: the main site
    /// only, and no region named.
    pub fn set_region(&self, region: Option<SelectedRegion>) {
        let region = region.map(|SelectedRegion { id, api }| {
            let origin = match Origin::parse(&api) {
                Ok(origin) => Some(origin),
                Err(reason) => {
                    tracing::warn!("[relay] region entry {api} is not used: {reason}");
                    None
                }
            };
            (id, origin)
        });
        *lock(&self.inner.region) = region;
    }

    /// Whether a token may go to the relay at `origin` (normalized), by this
    /// source's suffix ([`srn_relay_allowed`]).
    pub fn relay_allowed(&self, origin: &str) -> bool {
        srn_relay_allowed(origin, &self.relay_suffix)
    }

    /// The last token SpaceRing gave the sign-in in effect now (it may have
    /// expired since): tier and limits for the status.
    pub fn current(&self) -> Option<SrnToken> {
        let sign_in = self.inner.account.current_sign_in();
        let mut cache = lock(&self.inner.cache);
        if cache
            .as_ref()
            .is_some_and(|cached| Some(cached.sign_in) != sign_in)
        {
            *cache = None;
        }
        cache.as_ref().map(|cached| cached.token.clone())
    }

    /// Forget the cached token (a relay refused it).
    pub fn invalidate(&self) {
        self.inner.invalidate();
    }

    /// A token not yet due for refresh ([`SrnToken::refresh_at`]): the
    /// cached one, or a new one from SpaceRing.
    pub async fn token(&self) -> Result<SrnToken, LinkError> {
        self.token_where(None).await
    }

    /// A token that expires later than `than` (the one a relay login runs on
    /// now): what `auth.refresh` sends.
    pub async fn token_newer(&self, than: i64) -> Result<SrnToken, LinkError> {
        self.token_where(Some(than)).await
    }

    /// Callers asking at once share one SpaceRing request, which runs in a
    /// task of its own: a caller that stops waiting (a link moving to
    /// another node) does not cancel it, and the next caller gets its
    /// answer.
    async fn token_where(&self, newer_than: Option<i64>) -> Result<SrnToken, LinkError> {
        let inner = &self.inner;
        inner.account.wait_loaded().await;
        let Some(sign_in) = inner.account.current_sign_in() else {
            self.invalidate();
            return Err(relay_api_error(&RelayApiError::SignedOut));
        };
        let region = inner.region_id();
        let cached = lock(&inner.cache)
            .as_ref()
            .filter(|cached| cached.sign_in == sign_in && cached.region == region)
            .map(|cached| cached.token.clone());
        if let Some(cached) = cached {
            if cached.usable(server_now())
                && newer_than.is_none_or(|than| cached.expires_at > than)
            {
                return Ok(cached);
            }
        }
        let mut request = Inner::request(inner, sign_in);
        let answer = match request.wait_for(Option::is_some).await {
            Ok(answer) => (*answer).clone(),
            Err(_) => None,
        };
        answer.unwrap_or_else(|| {
            Err(LinkError::new(
                error_code::OTHER,
                "the relay token request stopped",
            ))
        })
    }

    /// Registers this Host with the signed-in account under `name` (when the
    /// person turns SpaceRing's relay on). Registering a Host the account
    /// already has is a success.
    pub async fn ensure_registered(&self, name: &str) -> Result<(), LinkError> {
        self.set_host_name(name);
        self.inner.register(name, None).await?;
        self.invalidate();
        Ok(())
    }
}

impl Inner {
    fn invalidate(&self) {
        *lock(&self.cache) = None;
    }

    fn register_allowed(&self) -> bool {
        self.register_allowed.load(Ordering::SeqCst)
    }

    fn region_id(&self) -> Option<String> {
        lock(&self.region).as_ref().map(|(id, _)| id.clone())
    }

    fn region_api(&self) -> Option<Origin> {
        lock(&self.region).as_ref().and_then(|(_, api)| api.clone())
    }

    /// `relay/token`'s body: this Host, its Noise key bound to its identity
    /// (the same binding every msg2 carries), and the selected region.
    fn token_request(&self) -> RelayTokenRequest {
        let noise_pk = self.identity.noise_pk();
        RelayTokenRequest {
            host_id: self.identity.host_id(),
            noise_pk: b64u_encode(noise_pk),
            noise_sig: b64u_encode(self.identity.sign_noise_binding(&noise_pk)),
            region: self.region_id(),
        }
    }

    /// The request in flight for `sign_in`, or a new one. A request of an
    /// earlier sign-in is not joined: its answer is that sign-in's.
    fn request(self: &Arc<Self>, sign_in: SignIn) -> watch::Receiver<Answer> {
        let mut inflight = lock(&self.inflight);
        if let Some(running) = inflight
            .as_ref()
            .filter(|running| running.sign_in == sign_in)
        {
            return running.answer.clone();
        }
        let id = self.next_request.fetch_add(1, Ordering::SeqCst);
        let (sender, answer) = watch::channel(None);
        *inflight = Some(Inflight {
            id,
            sign_in,
            answer: answer.clone(),
        });
        drop(inflight);
        let inner = Arc::clone(self);
        tokio::spawn(async move {
            // Clears the slot however the task ends, a panic included, so a
            // later caller never waits on a request that is gone.
            let _done = DoneRequest {
                inner: Arc::clone(&inner),
                id,
            };
            let result = inner.fetch(sign_in).await;
            let _ = sender.send(Some(result));
        });
        answer
    }

    /// Asks SpaceRing for a token for `sign_in` and caches it under it.
    async fn fetch(&self, sign_in: SignIn) -> Result<SrnToken, LinkError> {
        let request = self.token_request();
        let named = request.region.clone();
        let region = self.region_api();
        let answer = match self
            .account
            .relay_token(request.clone(), region.as_ref())
            .await
        {
            Err(RelayApiError::HostNotRegistered) if self.register_allowed() => {
                let name = lock(&self.host_name).clone();
                self.register(&name, Some(sign_in)).await?;
                self.account.relay_token(request, region.as_ref()).await
            }
            other => other,
        };
        let answer = answer.map_err(|error| relay_api_error(&error))?;
        if self.account.current_sign_in() != Some(sign_in) {
            // Signed out (or in again) while asking: the answer is not the
            // sign-in now in effect's (nor is its clock reading taken).
            return Err(account_changed());
        }
        let jitter = rand::thread_rng().gen_range(0..=AUTH_REFRESH_JITTER_SECS);
        note_server_time(token_issued_at(&answer.token), unix_now());
        let token = SrnToken::new(answer, server_now(), jitter);
        *lock(&self.cache) = Some(CachedToken {
            sign_in,
            region: named,
            token: token.clone(),
        });
        self.note_regions_rev(token.regions_rev);
        Ok(token)
    }

    /// A token naming a newer region config makes the store fetch it. The
    /// fetch asks the selected region's entry first: the region whose `api`
    /// is the entry this source uses (any such region gives the same order).
    fn note_regions_rev(&self, rev: Option<u64>) {
        let Some(rev) = rev else {
            return;
        };
        let Some(regions) = lock(&self.regions).clone() else {
            return;
        };
        let config = regions.current();
        if rev <= config.rev {
            return;
        }
        let api = self.region_api();
        let selected = api.and_then(|api| {
            config
                .regions
                .iter()
                .find(|region| region.api == api.as_str())
                .map(|region| region.id.clone())
        });
        tokio::spawn(async move {
            regions
                .refresh(RefreshTrigger::RegionsRev(rev), selected.as_deref())
                .await;
        });
    }

    /// Registers this Host with the account signed in now; `expected`: only
    /// while that sign-in is still the one in effect (a token request
    /// registering on the way).
    async fn register(&self, name: &str, expected: Option<SignIn>) -> Result<(), LinkError> {
        self.account.wait_loaded().await;
        let sign_in = self
            .account
            .current_sign_in()
            .ok_or_else(|| relay_api_error(&RelayApiError::SignedOut))?;
        if expected.is_some_and(|expected| expected != sign_in) {
            return Err(account_changed());
        }
        let srn = sign_in.srn;
        if !self.account.relay_scope_granted() {
            return Err(relay_api_error(&RelayApiError::InsufficientScope));
        }
        // SpaceRing accepts five minutes either way of its own clock.
        let request = register_request(&self.identity, srn, name, server_now());
        let region = self.region_api();
        let response = self
            .account
            .relay_register(request, region.as_ref())
            .await
            .map_err(|error| relay_api_error(&error))?;
        tracing::info!(
            host_id = %response.host_id,
            status = ?response.status,
            "[relay] registered this computer with SpaceRing"
        );
        Ok(())
    }
}

fn account_changed() -> LinkError {
    LinkError::new(
        error_code::OTHER,
        "the SpaceRing account changed while getting a relay token",
    )
}

/// Empties the in-flight slot when its request ends.
struct DoneRequest {
    inner: Arc<Inner>,
    id: u64,
}

impl Drop for DoneRequest {
    fn drop(&mut self) {
        let mut inflight = lock(&self.inner.inflight);
        if inflight
            .as_ref()
            .is_some_and(|running| running.id == self.id)
        {
            *inflight = None;
        }
    }
}

/// `POST /relay/hosts`'s body (protocol §8.3).
pub fn register_request(
    identity: &HostIdentity,
    srn: u64,
    name: &str,
    ts: i64,
) -> RelayRegisterRequest {
    RelayRegisterRequest {
        host_id: identity.host_id(),
        host_pk: b64u_encode(identity.ed25519_pk()),
        name: name.to_string(),
        ts,
        sig: b64u_encode(identity.sign_register(srn, ts)),
    }
}

/// What a SpaceRing relay request's failure means for the link. The `srn_*`
/// codes stop the link until the person acts.
pub fn relay_api_error(error: &RelayApiError) -> LinkError {
    let code = match error {
        RelayApiError::SignedOut => error_code::SRN_SIGNED_OUT,
        RelayApiError::InsufficientScope => error_code::SRN_NEEDS_SCOPE,
        RelayApiError::HostRemoved => error_code::SRN_HOST_REMOVED,
        RelayApiError::HostLimit => error_code::SRN_HOST_LIMIT,
        RelayApiError::HostTaken => error_code::SRN_HOST_TAKEN,
        RelayApiError::Network(_) => error_code::UNREACHABLE,
        RelayApiError::HostNotRegistered
        | RelayApiError::RateLimited { .. }
        | RelayApiError::Other(_) => error_code::OTHER,
    };
    let link_error = LinkError::new(code, error.to_string());
    match error {
        RelayApiError::RateLimited { seconds } => {
            link_error.with_retry_after(std::time::Duration::from_secs(*seconds))
        }
        _ => link_error,
    }
}

/// Whether an SRN token may go to the relay at `origin` (normalized): HTTPS
/// and a host ending with `suffix`. Plain HTTP only for a loopback relay,
/// which the production suffix never matches.
pub fn srn_relay_allowed(origin: &str, suffix: &str) -> bool {
    let Some((scheme, authority)) = origin.split_once("://") else {
        return false;
    };
    let host = host_of(authority);
    if host.is_empty() || suffix.is_empty() || !host.ends_with(suffix) {
        return false;
    }
    // A suffix with a leading dot names subdomains only; without one (a
    // debug override such as `127.0.0.1`) it must match the whole host or a
    // whole label.
    if !suffix.starts_with('.') && host != suffix && !host.ends_with(&format!(".{suffix}")) {
        return false;
    }
    match scheme {
        "https" => true,
        "http" => is_loopback_origin(origin),
        _ => false,
    }
}

/// The host of a normalized origin's authority (IPv6 keeps its brackets).
fn host_of(authority: &str) -> &str {
    if authority.starts_with('[') {
        return match authority.find(']') {
            Some(end) => &authority[..=end],
            None => authority,
        };
    }
    match authority.rsplit_once(':') {
        Some((host, _port)) => host,
        None => authority,
    }
}

/// The relay host suffix `CODEG_SRN_RELAY_SUFFIX` names, in a debug build
/// that sets it; never in a release build. The region config's rules follow
/// it too (`srn_regions::configured_rules`).
pub(crate) fn relay_suffix_override() -> Option<String> {
    #[cfg(debug_assertions)]
    {
        if let Ok(value) = std::env::var(RELAY_SUFFIX_ENV) {
            let value = value.trim().to_ascii_lowercase();
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

fn configured_relay_suffix() -> String {
    relay_suffix_override().unwrap_or_else(|| codeg_relay_proto::SRN_RELAY_HOST_SUFFIX.to_string())
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// SpaceRing's clock minus this computer's, in seconds, as the last token
/// told; 0 until one did, or while the two agree within the latency of a
/// request.
static CLOCK_OFFSET_SECS: AtomicI64 = AtomicI64::new(0);

/// The offset [`server_now`] adds to this computer's clock.
pub fn clock_offset() -> i64 {
    CLOCK_OFFSET_SECS.load(Ordering::Relaxed)
}

/// Unix seconds by SpaceRing's clock (which the relays keep too): what token
/// expiries and pairing gate expiries are compared with.
pub(crate) fn server_now() -> i64 {
    unix_now().saturating_add(clock_offset())
}

/// How far this computer's clock is off SpaceRing's (SpaceRing's minus
/// this one's, seconds), when it is off by more than
/// [`CLOCK_SKEW_WARN_SECS`].
pub fn clock_skew() -> Option<i64> {
    let offset = clock_offset();
    (offset.abs() > CLOCK_SKEW_WARN_SECS).then_some(offset)
}

/// Takes SpaceRing's time `server` (a token's `iat`) read at `local`.
fn note_server_time(server: Option<i64>, local: i64) {
    let Some(server) = server else {
        return;
    };
    let offset = skew_of(server, local);
    let before = CLOCK_OFFSET_SECS.swap(offset, Ordering::Relaxed);
    if (before.abs() > CLOCK_SKEW_WARN_SECS) != (offset.abs() > CLOCK_SKEW_WARN_SECS) {
        tracing::warn!(
            offset,
            "[relay] this computer's clock differs from SpaceRing's by {offset} s"
        );
    }
}

/// The clock offset `server - local`, with the latency of a request
/// ([`CLOCK_SKEW_IGNORED_SECS`]) taken as none.
fn skew_of(server: i64, local: i64) -> i64 {
    let offset = server.saturating_sub(local);
    if offset.abs() <= CLOCK_SKEW_IGNORED_SECS {
        0
    } else {
        offset
    }
}

/// The claims of a compact JWS (protocol §8.2), unverified.
fn token_claims(token: &str) -> Option<serde_json::Value> {
    let mut parts = token.split('.');
    let (_header, payload) = (parts.next()?, parts.next()?);
    parts.next()?;
    let bytes = b64u_decode(payload).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// The `iat` claim of a token, unverified: only used to read SpaceRing's
/// clock.
fn token_issued_at(token: &str) -> Option<i64> {
    token_claims(token)?.get("iat")?.as_i64()
}

/// The `sub` claim of a token (the SpaceRing account, a decimal number),
/// unverified.
fn token_subject(token: &str) -> Option<String> {
    let claims = token_claims(token)?;
    let sub = claims.get("sub")?.as_str()?;
    (!sub.is_empty() && sub.len() <= 20 && sub.bytes().all(|b| b.is_ascii_digit()))
        .then(|| sub.to_string())
}

/// A scripted SpaceRing account for the relay runtime's tests.
#[cfg(any(test, feature = "test-utils"))]
pub mod testing {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    use crate::harness::origin::Origin;
    use crate::srn::{
        RelayApiError, RelayLimits, RelayRegisterRequest, RelayRegisterResponse,
        RelayRegisterStatus, RelayTokenRequest, RelayTokenResponse,
    };

    use super::{BoxFuture, RelayAccount, SignIn};

    /// Answers `relay_token` from a queue (then from `fallback`), records
    /// registrations and the region entry each request named.
    pub struct FakeAccount {
        /// The SRN number signed in, and the sign-in's generation.
        sign_in: Mutex<(Option<u64>, u64)>,
        pub scope_granted: bool,
        tokens: Mutex<VecDeque<Result<RelayTokenResponse, RelayApiError>>>,
        fallback: Mutex<Option<RelayTokenResponse>>,
        register_answer: Mutex<Result<RelayRegisterStatus, RelayApiError>>,
        registered: Mutex<Vec<RelayRegisterRequest>>,
        token_calls: AtomicUsize,
        token_delay: Mutex<Option<Duration>>,
        regions_named: Mutex<Vec<Option<String>>>,
        token_requests: Mutex<Vec<RelayTokenRequest>>,
    }

    impl FakeAccount {
        pub fn signed_in(srn: u64) -> Self {
            FakeAccount {
                sign_in: Mutex::new((Some(srn), 0)),
                scope_granted: true,
                tokens: Mutex::new(VecDeque::new()),
                fallback: Mutex::new(None),
                register_answer: Mutex::new(Ok(RelayRegisterStatus::Created)),
                registered: Mutex::new(Vec::new()),
                token_calls: AtomicUsize::new(0),
                token_delay: Mutex::new(None),
                regions_named: Mutex::new(Vec::new()),
                token_requests: Mutex::new(Vec::new()),
            }
        }

        /// Signs in as `srn` (`None`: signs out); each call is a new
        /// sign-in, even to the same account.
        pub fn set_srn(&self, srn: Option<u64>) {
            let mut sign_in = self.sign_in.lock().unwrap();
            *sign_in = (srn, sign_in.1 + 1);
        }

        /// The next `relay_token` answer.
        pub fn push_token(&self, answer: Result<RelayTokenResponse, RelayApiError>) {
            self.tokens.lock().unwrap().push_back(answer);
        }

        /// What `relay_token` answers once the queue is empty.
        pub fn set_fallback(&self, answer: RelayTokenResponse) {
            *self.fallback.lock().unwrap() = Some(answer);
        }

        /// Every `relay_token` answers only after this long.
        pub fn set_token_delay(&self, delay: Duration) {
            *self.token_delay.lock().unwrap() = Some(delay);
        }

        pub fn set_register_answer(&self, answer: Result<RelayRegisterStatus, RelayApiError>) {
            *self.register_answer.lock().unwrap() = answer;
        }

        pub fn registered(&self) -> Vec<RelayRegisterRequest> {
            self.registered.lock().unwrap().clone()
        }

        pub fn token_calls(&self) -> usize {
            self.token_calls.load(Ordering::SeqCst)
        }

        /// The region entry each request named, in order.
        pub fn regions_named(&self) -> Vec<Option<String>> {
            self.regions_named.lock().unwrap().clone()
        }

        /// The body of every `relay_token` request, in order.
        pub fn token_requests(&self) -> Vec<RelayTokenRequest> {
            self.token_requests.lock().unwrap().clone()
        }
    }

    /// A token answer, with no region config revision.
    pub fn token_answer(token: &str, expires_at: i64) -> RelayTokenResponse {
        RelayTokenResponse {
            token: token.to_string(),
            expires_at,
            tier: "free".into(),
            limits: RelayLimits {
                hosts: 2,
                devices: 4,
                conns: 4,
                bps: 2_097_152,
            },
            regions_rev: None,
        }
    }

    impl RelayAccount for FakeAccount {
        fn wait_loaded(&self) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }

        fn current_sign_in(&self) -> Option<SignIn> {
            let (srn, generation) = *self.sign_in.lock().unwrap();
            srn.map(|srn| SignIn { srn, generation })
        }

        fn relay_scope_granted(&self) -> bool {
            self.scope_granted
        }

        fn relay_register<'a>(
            &'a self,
            request: RelayRegisterRequest,
            region: Option<&'a Origin>,
        ) -> BoxFuture<'a, Result<RelayRegisterResponse, RelayApiError>> {
            self.regions_named
                .lock()
                .unwrap()
                .push(region.map(|origin| origin.as_str().to_string()));
            let host_id = request.host_id.clone();
            self.registered.lock().unwrap().push(request);
            let answer = self.register_answer.lock().unwrap().clone();
            Box::pin(async move { answer.map(|status| RelayRegisterResponse { host_id, status }) })
        }

        fn relay_token<'a>(
            &'a self,
            request: RelayTokenRequest,
            region: Option<&'a Origin>,
        ) -> BoxFuture<'a, Result<RelayTokenResponse, RelayApiError>> {
            self.token_calls.fetch_add(1, Ordering::SeqCst);
            self.token_requests.lock().unwrap().push(request);
            self.regions_named
                .lock()
                .unwrap()
                .push(region.map(|origin| origin.as_str().to_string()));
            let next = self.tokens.lock().unwrap().pop_front();
            let answer = match next {
                Some(answer) => answer,
                None => match self.fallback.lock().unwrap().clone() {
                    Some(answer) => Ok(answer),
                    None => Err(RelayApiError::Other("no scripted token".into())),
                },
            };
            let delay = *self.token_delay.lock().unwrap();
            Box::pin(async move {
                if let Some(delay) = delay {
                    tokio::time::sleep(delay).await;
                }
                answer
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use codeg_relay_proto::{verify_register, HostIdentity, RegionRules};

    use super::testing::{token_answer, FakeAccount};
    use super::*;
    use crate::relay::srn_regions::testing::FakeRegionsBackend;
    use crate::srn::RelayRegisterStatus;

    const SRN: u64 = 1234;

    fn source(account: Arc<FakeAccount>, register_allowed: bool) -> SrnTokenSource {
        let identity = Arc::new(HostIdentity::generate().unwrap());
        SrnTokenSource::with_account(account, identity, "My Mac", register_allowed)
            .with_relay_suffix(".relay.codeg.app")
    }

    fn token_at(expires_at: i64, received_at: i64, jitter: i64) -> SrnToken {
        SrnToken::new(token_answer("t", expires_at), received_at, jitter)
    }

    #[test]
    fn tokens_go_only_to_spacering_relays() {
        let suffix = ".relay.codeg.app";
        assert!(srn_relay_allowed("https://kr-1.relay.codeg.app", suffix));
        assert!(srn_relay_allowed("https://ap-1.relay.codeg.app", suffix));
        assert!(srn_relay_allowed("https://kr-1.relay.codeg.app:8443", suffix));
        assert!(!srn_relay_allowed("https://relay.codeg.app", suffix));
        assert!(!srn_relay_allowed("https://codeg.app", suffix));
        assert!(!srn_relay_allowed("https://evilrelay.codeg.app", suffix));
        assert!(!srn_relay_allowed(
            "https://kr-1.relay.codeg.app.evil.com",
            suffix
        ));
        assert!(!srn_relay_allowed("http://kr-1.relay.codeg.app", suffix));
        // The API's domain is not a relay's.
        assert!(!srn_relay_allowed("https://cn.spacering.net", suffix));
        assert!(!srn_relay_allowed("https://relay.example.com", suffix));
        assert!(!srn_relay_allowed("https://relay.example.com", ""));
        // A debug override naming a loopback relay.
        assert!(srn_relay_allowed("http://127.0.0.1:9000", "127.0.0.1"));
        assert!(srn_relay_allowed("http://localhost:9000", "localhost"));
        assert!(!srn_relay_allowed("http://notlocalhost:9000", "localhost"));
        assert!(!srn_relay_allowed("http://relay.test:9000", "relay.test"));
        assert!(srn_relay_allowed("https://relay.test", "relay.test"));

        let account = Arc::new(FakeAccount::signed_in(SRN));
        let source = source(account, false);
        assert!(source.relay_allowed("https://jp-1.relay.codeg.app"));
        assert!(!source.relay_allowed("https://relay.example.com"));
    }

    #[test]
    fn the_production_suffix_is_spacerings_relay_domain() {
        assert_eq!(codeg_relay_proto::SRN_RELAY_HOST_SUFFIX, ".relay.codeg.app");
    }

    #[test]
    fn a_rate_limit_keeps_its_retry_after() {
        let error = relay_api_error(&RelayApiError::RateLimited { seconds: 90 });
        assert_eq!(error.code, error_code::OTHER);
        assert_eq!(error.retry_after, Some(Duration::from_secs(90)));
        assert!(!error.is_terminal());
        assert_eq!(
            relay_api_error(&RelayApiError::Network("x".into())).retry_after,
            None
        );
    }

    #[test]
    fn spacerings_clock_is_read_from_the_tokens_issue_time() {
        let claims = |json: &str| b64u_encode(json.as_bytes());
        let token = format!(
            "{}.{}.sig",
            claims(r#"{"alg":"EdDSA"}"#),
            claims(r#"{"iat":1700000000,"exp":1700021600}"#)
        );
        assert_eq!(token_issued_at(&token), Some(1_700_000_000));
        assert_eq!(token_issued_at("t"), None);
        assert_eq!(token_issued_at("a.b"), None);
        let no_iat = format!("x.{}.y", claims(r#"{"exp":1}"#));
        assert_eq!(token_issued_at(&no_iat), None);
        let not_json = format!("x.{}.y", claims("nope"));
        assert_eq!(token_issued_at(&not_json), None);

        // A request's latency is no skew; ten minutes either way is.
        assert_eq!(skew_of(1_000, 998), 0);
        assert_eq!(skew_of(1_000, 1_005), 0);
        assert_eq!(skew_of(1_600, 1_000), 600);
        assert_eq!(skew_of(1_000, 1_600), -600);
    }

    #[test]
    fn a_token_is_refreshed_an_hour_and_its_jitter_before_it_expires() {
        let now = 1_700_000_000;
        // a six-hour token: an hour plus its jitter before expiry
        let token = token_at(now + 21_600, now, 0);
        assert_eq!(token.refresh_at(), now + 21_600 - 3600);
        let token = token_at(now + 21_600, now, AUTH_REFRESH_JITTER_SECS);
        assert_eq!(
            token.refresh_at(),
            now + 21_600 - 3600 - AUTH_REFRESH_JITTER_SECS
        );
        // a short-lived one halfway through, never at once
        let token = token_at(now + 900, now, 300);
        assert_eq!(token.refresh_at(), now + 450);
        let token = token_at(now + 4, now, 0);
        assert_eq!(token.refresh_at(), now + 2);
        // one already expired when it came
        let token = token_at(now - 10, now, 0);
        assert_eq!(token.refresh_at(), now - 10);
        // usable until then
        let token = token_at(now + 900, now, 0);
        assert!(token.usable(now + 449));
        assert!(!token.usable(now + 450));
    }

    #[tokio::test]
    async fn each_token_gets_its_own_jitter_within_bounds() {
        let account = Arc::new(FakeAccount::signed_in(SRN));
        let source = source(account.clone(), false);
        let mut jitters = std::collections::HashSet::new();
        for n in 0..20 {
            account.push_token(Ok(token_answer(&format!("t{n}"), unix_now() + 21_600)));
            source.invalidate();
            let token = source.token().await.unwrap();
            assert!((0..=AUTH_REFRESH_JITTER_SECS).contains(&token.jitter));
            let lead = token.expires_at - token.refresh_at();
            assert!(
                (TOKEN_REFRESH_LEAD_SECS..=TOKEN_REFRESH_LEAD_SECS + AUTH_REFRESH_JITTER_SECS)
                    .contains(&lead),
                "{lead}"
            );
            jitters.insert(token.jitter);
        }
        assert!(jitters.len() > 1, "the jitter is not random: {jitters:?}");
    }

    #[tokio::test]
    async fn a_token_is_cached_until_it_is_due_for_refresh() {
        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.push_token(Ok(token_answer("t1", unix_now() + 21_600)));
        account.push_token(Ok(token_answer("t2", unix_now() + 21_600)));
        let source = source(account.clone(), false);
        let first = source.token().await.unwrap();
        assert_eq!(first.token, "t1");
        assert_eq!(source.token().await.unwrap().token, "t1");
        assert_eq!(account.token_calls(), 1);
        // A refresh wants one that outlives the current login.
        assert_eq!(
            source.token_newer(first.expires_at).await.unwrap().token,
            "t2"
        );
        assert_eq!(account.token_calls(), 2);

        // Past its refresh time the cached token is not used.
        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.push_token(Ok(token_answer("near", unix_now())));
        account.push_token(Ok(token_answer("fresh", unix_now() + 900)));
        let source = super::tests::source(account.clone(), false);
        assert_eq!(source.token().await.unwrap().token, "near");
        assert_eq!(source.token().await.unwrap().token, "fresh");
        source.invalidate();
        assert!(source.current().is_none());
    }

    #[test]
    fn a_token_is_not_printed() {
        let token = token_at(1_700_000_900, 1_700_000_000, 0);
        let token = SrnToken {
            token: "aaa.bbb.ccc".into(),
            ..token
        };
        assert!(!format!("{token:?}").contains("aaa.bbb.ccc"));
    }

    #[tokio::test]
    async fn callers_asking_at_once_share_one_request() {
        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.set_token_delay(Duration::from_millis(200));
        account.push_token(Ok(token_answer("shared", unix_now() + 21_600)));
        account.push_token(Ok(token_answer("second", unix_now() + 21_600)));
        let source = source(account.clone(), false);
        let (a, b, c) = tokio::join!(source.token(), source.token_newer(0), source.token());
        assert_eq!(a.unwrap().token, "shared");
        assert_eq!(b.unwrap().token, "shared");
        assert_eq!(c.unwrap().token, "shared");
        assert_eq!(account.token_calls(), 1);
    }

    #[tokio::test]
    async fn a_caller_that_stops_waiting_does_not_cancel_the_request() {
        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.set_token_delay(Duration::from_millis(300));
        account.push_token(Ok(token_answer("kept", unix_now() + 21_600)));
        let source = source(account.clone(), false);
        // the caller gives up (a link moving to another node)
        assert!(
            tokio::time::timeout(Duration::from_millis(20), source.token())
                .await
                .is_err()
        );
        // the next one waits for the same request
        assert_eq!(source.token().await.unwrap().token, "kept");
        assert_eq!(account.token_calls(), 1);

        // and nobody waiting at all: it still finishes and is cached
        source.invalidate();
        account.push_token(Ok(token_answer("background", unix_now() + 21_600)));
        assert!(
            tokio::time::timeout(Duration::from_millis(20), source.token())
                .await
                .is_err()
        );
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(source.current().unwrap().token, "background");
        assert_eq!(source.token().await.unwrap().token, "background");
        assert_eq!(account.token_calls(), 2);
    }

    #[tokio::test]
    async fn a_request_of_an_earlier_sign_in_is_not_joined() {
        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.set_token_delay(Duration::from_millis(200));
        account.push_token(Ok(token_answer("before", unix_now() + 21_600)));
        account.push_token(Ok(token_answer("after", unix_now() + 21_600)));
        let source = Arc::new(source(account.clone(), false));
        let early = tokio::spawn({
            let source = source.clone();
            async move { source.token().await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;

        // Signed out and back in to the same account while it is asked.
        account.set_srn(None);
        account.set_srn(Some(SRN));
        assert_eq!(source.token().await.unwrap().token, "after");
        assert_eq!(account.token_calls(), 2);
        // The earlier sign-in's answer is neither handed out nor cached.
        assert_eq!(early.await.unwrap().unwrap_err().code, error_code::OTHER);
        assert_eq!(source.current().unwrap().token, "after");
    }

    #[tokio::test]
    async fn a_failed_request_is_not_reused() {
        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.push_token(Err(RelayApiError::Network("offline".into())));
        account.push_token(Ok(token_answer("t1", unix_now() + 21_600)));
        let source = source(account.clone(), false);
        assert_eq!(
            source.token().await.unwrap_err().code,
            error_code::UNREACHABLE
        );
        assert_eq!(source.token().await.unwrap().token, "t1");
        assert_eq!(account.token_calls(), 2);
    }

    #[tokio::test]
    async fn requests_name_the_selected_region_entry() {
        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.set_fallback(token_answer("t", unix_now() + 21_600));
        let source = source(account.clone(), true);
        source.token().await.unwrap();
        source.set_region(Some(SelectedRegion::new("cn", "https://cn.spacering.net")));
        source.invalidate();
        source.token().await.unwrap();
        source.ensure_registered("Mac").await.unwrap();
        // not an origin: the main site only
        source.set_region(Some(SelectedRegion::new("cn", "cn.spacering.net/x")));
        source.invalidate();
        source.token().await.unwrap();
        source.set_region(None);
        source.invalidate();
        source.token().await.unwrap();
        assert_eq!(
            account.regions_named(),
            vec![
                None,
                Some("https://cn.spacering.net".to_string()),
                Some("https://cn.spacering.net".to_string()),
                None,
                None,
            ]
        );
    }

    #[tokio::test]
    async fn choosing_another_region_asks_for_a_token_naming_it() {
        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.set_fallback(token_answer("t", unix_now() + 21_600));
        let source = source(account.clone(), false);
        source.set_region(Some(SelectedRegion::new("kr", "https://kr.spacering.net")));
        source.token().await.unwrap();
        source.token().await.unwrap();
        assert_eq!(account.token_calls(), 1, "the same region reuses the token");
        source.set_region(Some(SelectedRegion::new("jp", "https://jp.spacering.net")));
        source.token().await.unwrap();
        let named: Vec<_> = account
            .token_requests()
            .into_iter()
            .map(|request| request.region)
            .collect();
        assert_eq!(named, vec![Some("kr".to_string()), Some("jp".to_string())]);
    }

    #[tokio::test]
    async fn a_token_request_binds_the_noise_key_and_names_the_region() {
        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.set_fallback(token_answer("t", unix_now() + 21_600));
        let source = source(account.clone(), false);
        source.token().await.unwrap();
        source.set_region(Some(SelectedRegion::new("kr", "https://kr.spacering.net")));
        source.invalidate();
        source.token().await.unwrap();

        let identity = source.identity().clone();
        let requests = account.token_requests();
        assert_eq!(requests.len(), 2);
        for request in &requests {
            assert_eq!(request.host_id, identity.host_id());
            assert_eq!(request.noise_pk, b64u_encode(identity.noise_pk()));
            // The binding msg2 carries, which SpaceRing checks against the
            // registered identity key.
            let sig = codeg_relay_proto::b64u_decode_array::<64>(&request.noise_sig).unwrap();
            assert!(codeg_relay_proto::verify_noise_binding(
                &identity.ed25519_pk(),
                &identity.noise_pk(),
                &sig
            ));
        }
        assert_eq!(requests[0].region, None);
        assert_eq!(requests[1].region.as_deref(), Some("kr"));
    }

    #[test]
    fn a_token_tells_the_account_it_is_for() {
        let claims = |json: &str| format!("e30.{}.c2ln", b64u_encode(json));
        let token = |json: &str| SrnToken::new(token_answer(&claims(json), 1), 0, 0);
        assert_eq!(
            token(r#"{"sub":"1234","iat":1}"#).account.as_deref(),
            Some("1234")
        );
        assert_eq!(token(r#"{"iat":1}"#).account, None);
        assert_eq!(token(r#"{"sub":"12a"}"#).account, None);
        assert_eq!(token(r#"{"sub":1234}"#).account, None);
        assert_eq!(token_at(1, 0, 0).account, None);
    }

    #[tokio::test]
    async fn a_token_naming_a_newer_region_config_refreshes_it() {
        let config = serde_json::json!({
            "v": 1,
            "rev": 7,
            "regions": [{
                "id": "cn",
                "name": "Mainland China",
                "api": "https://cn.spacering.net",
                "shellDomain": "cn.relay.codeg.app",
                "nodes": [{ "id": "cn-1", "url": "https://cn-1.relay.codeg.app" }],
            }],
        })
        .to_string();
        let backend = Arc::new(FakeRegionsBackend::default());
        backend.push_answer(Ok(config.into_bytes()));
        let regions = SrnRegions::load_with(
            backend.clone(),
            RegionRules::production(),
            "https://spacering.net".into(),
        )
        .await;
        let mut changes = regions.subscribe();
        let account = Arc::new(FakeAccount::signed_in(SRN));
        let source = source(account.clone(), false).with_regions(regions.clone());

        // the revision in effect: nothing to fetch
        let mut answer = token_answer("t1", unix_now() + 21_600);
        answer.regions_rev = Some(regions.current().rev);
        account.push_token(Ok(answer));
        source.token().await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(backend.fetches().is_empty());

        // a newer one: fetched, from the selected region's entry first
        source.set_region(Some(SelectedRegion::new("main", "https://spacering.net")));
        let mut answer = token_answer("t2", unix_now() + 21_600);
        answer.regions_rev = Some(7);
        account.push_token(Ok(answer));
        source.invalidate();
        assert_eq!(source.token().await.unwrap().regions_rev, Some(7));
        tokio::time::timeout(Duration::from_secs(5), changes.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(regions.current().rev, 7);
        assert_eq!(backend.fetches().len(), 1);
        assert_eq!(backend.fetches()[0][0], "https://spacering.net");
    }

    #[tokio::test]
    async fn a_cached_token_belongs_to_the_account_it_was_given_to() {
        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.push_token(Ok(token_answer("for-a", unix_now() + 21_600)));
        account.push_token(Ok(token_answer("for-b", unix_now() + 21_600)));
        let source = source(account.clone(), false);
        assert_eq!(source.token().await.unwrap().token, "for-a");

        // Another account signs in: the first one's token is not used.
        account.set_srn(Some(SRN + 1));
        assert!(source.current().is_none());
        assert_eq!(source.token().await.unwrap().token, "for-b");
        assert_eq!(account.token_calls(), 2);

        // Signed out: nothing cached is used and SpaceRing is not asked.
        account.set_srn(None);
        let error = source.token().await.unwrap_err();
        assert_eq!(error.code, error_code::SRN_SIGNED_OUT);
        assert_eq!(account.token_calls(), 2);
        assert!(source.current().is_none());

        // Signing back in as the first account does not bring its old
        // token back either.
        account.set_srn(Some(SRN));
        assert!(source.current().is_none());
    }

    #[tokio::test]
    async fn an_unknown_host_is_registered_only_with_permission() {
        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.push_token(Err(RelayApiError::HostNotRegistered));
        let error = source(account.clone(), false).token().await.unwrap_err();
        assert_eq!(error.code, error_code::OTHER);
        assert!(account.registered().is_empty());

        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.push_token(Err(RelayApiError::HostNotRegistered));
        account.push_token(Ok(token_answer("t1", unix_now() + 21_600)));
        let source = source(account.clone(), true);
        assert_eq!(source.token().await.unwrap().token, "t1");
        let registered = account.registered();
        assert_eq!(registered.len(), 1);
        let request = &registered[0];
        let identity = source.identity();
        assert_eq!(request.host_id, identity.host_id());
        assert_eq!(request.name, "My Mac");
        assert!((request.ts - unix_now()).abs() <= 5);
        let sig = codeg_relay_proto::b64u_decode(&request.sig).unwrap();
        assert!(verify_register(
            &identity.ed25519_pk(),
            SRN,
            &request.host_id,
            request.ts,
            &sig
        ));
        assert_eq!(
            codeg_relay_proto::b64u_decode(&request.host_pk).unwrap(),
            identity.ed25519_pk().to_vec()
        );
    }

    #[tokio::test]
    async fn registration_failures_map_to_their_codes() {
        let cases = [
            (RelayApiError::HostLimit, error_code::SRN_HOST_LIMIT),
            (RelayApiError::HostRemoved, error_code::SRN_HOST_REMOVED),
            (
                RelayApiError::InsufficientScope,
                error_code::SRN_NEEDS_SCOPE,
            ),
            (RelayApiError::SignedOut, error_code::SRN_SIGNED_OUT),
            (
                RelayApiError::Network("offline".into()),
                error_code::UNREACHABLE,
            ),
            (RelayApiError::HostTaken, error_code::SRN_HOST_TAKEN),
        ];
        for (failure, code) in cases {
            let account = Arc::new(FakeAccount::signed_in(SRN));
            account.set_register_answer(Err(failure));
            let error = source(account, true)
                .ensure_registered("Mac")
                .await
                .unwrap_err();
            assert_eq!(error.code, code);
        }

        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.set_register_answer(Ok(RelayRegisterStatus::Existing));
        source(account.clone(), false)
            .ensure_registered("Renamed")
            .await
            .unwrap();
        assert_eq!(account.registered()[0].name, "Renamed");

        let signed_out = Arc::new(FakeAccount::signed_in(SRN));
        signed_out.set_srn(None);
        let error = source(signed_out.clone(), true)
            .ensure_registered("Mac")
            .await
            .unwrap_err();
        assert_eq!(error.code, error_code::SRN_SIGNED_OUT);
        assert!(signed_out.registered().is_empty());

        let mut no_scope = FakeAccount::signed_in(SRN);
        no_scope.scope_granted = false;
        let error = source(Arc::new(no_scope), true)
            .ensure_registered("Mac")
            .await
            .unwrap_err();
        assert_eq!(error.code, error_code::SRN_NEEDS_SCOPE);
    }

    #[test]
    fn terminal_codes_stop_the_link() {
        for error in [
            RelayApiError::SignedOut,
            RelayApiError::InsufficientScope,
            RelayApiError::HostRemoved,
            RelayApiError::HostLimit,
            RelayApiError::HostTaken,
        ] {
            assert!(relay_api_error(&error).is_terminal(), "{error:?}");
        }
        for error in [
            RelayApiError::Network("x".into()),
            RelayApiError::Other("x".into()),
        ] {
            assert!(!relay_api_error(&error).is_terminal(), "{error:?}");
        }
    }
}
