//! SpaceRing's hosted relay: registering this Host with the signed-in
//! SpaceRing account and getting the short-lived relay tokens its relay
//! logins carry (protocol §8.2, §8.3).
//!
//! A token only ever goes to a relay that is both in the list SpaceRing
//! answered with and whose host ends with `.spacering.net` (a debug build may
//! change the suffix with `CODEG_SRN_RELAY_SUFFIX`). Relays outside that rule
//! are dropped from the answer before anyone sees it.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use codeg_relay_proto::{b64u_encode, normalize_origin, HostIdentity, Limits};

use super::link::{error_code, is_loopback_origin, LinkError};
use crate::srn::account::AccountService;
use crate::srn::{RelayApiError, RelayRegisterRequest, RelayRegisterResponse, RelayTokenResponse};

/// A token is used until this long before it expires; the link refreshes
/// its login at the same point (`auth.refresh`).
pub const TOKEN_REFRESH_LEAD_SECS: i64 = codeg_relay_proto::AUTH_REFRESH_LEAD_SECS;

/// Overrides the relay host suffix in debug builds (local relays).
pub const RELAY_SUFFIX_ENV: &str = "CODEG_SRN_RELAY_SUFFIX";

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the token source needs of the SpaceRing account; implemented by
/// [`AccountService`], and by stand-ins in tests.
pub trait RelayAccount: Send + Sync + 'static {
    /// Resolves once the stored sign-in has been read.
    fn wait_loaded(&self) -> BoxFuture<'_, ()>;
    fn current_srn(&self) -> Option<u64>;
    fn relay_scope_granted(&self) -> bool;
    fn relay_register(
        &self,
        request: RelayRegisterRequest,
    ) -> BoxFuture<'_, Result<RelayRegisterResponse, RelayApiError>>;
    fn relay_token<'a>(
        &'a self,
        host_id: &'a str,
    ) -> BoxFuture<'a, Result<RelayTokenResponse, RelayApiError>>;
}

impl RelayAccount for AccountService {
    fn wait_loaded(&self) -> BoxFuture<'_, ()> {
        Box::pin(AccountService::wait_loaded(self))
    }

    fn current_srn(&self) -> Option<u64> {
        AccountService::current_srn(self)
    }

    fn relay_scope_granted(&self) -> bool {
        AccountService::relay_scope_granted(self)
    }

    fn relay_register(
        &self,
        request: RelayRegisterRequest,
    ) -> BoxFuture<'_, Result<RelayRegisterResponse, RelayApiError>> {
        Box::pin(AccountService::relay_register(self, request))
    }

    fn relay_token<'a>(
        &'a self,
        host_id: &'a str,
    ) -> BoxFuture<'a, Result<RelayTokenResponse, RelayApiError>> {
        Box::pin(AccountService::relay_token(self, host_id))
    }
}

/// One of SpaceRing's relays this Host may send tokens to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrnRelayEntry {
    pub id: String,
    /// Normalized origin (`https://relay-1.spacering.net`).
    pub url: String,
    pub name: String,
    pub region: Option<String>,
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
    /// Only the relays this Host may use, in SpaceRing's order; never empty.
    pub relays: Vec<SrnRelayEntry>,
}

impl std::fmt::Debug for SrnToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SrnToken")
            .field("token", &"[redacted]")
            .field("expires_at", &self.expires_at)
            .field("limits", &self.limits)
            .field("tier", &self.tier)
            .field("relays", &self.relays)
            .finish()
    }
}

impl SrnToken {
    /// The relay the SpaceRing link connects to: the first usable one.
    pub fn primary(&self) -> Option<&SrnRelayEntry> {
        self.relays.first()
    }

    /// Whether the token may be sent to the relay at `origin` (normalized).
    pub fn allows(&self, origin: &str) -> bool {
        self.relays.iter().any(|relay| relay.url == origin)
    }

    /// The listed relay at `origin`.
    pub fn relay(&self, origin: &str) -> Option<&SrnRelayEntry> {
        self.relays.iter().find(|relay| relay.url == origin)
    }

    fn usable(&self, now: i64) -> bool {
        now + TOKEN_REFRESH_LEAD_SECS < self.expires_at
    }
}

/// A token and the SRN number of the account it was given to.
struct CachedToken {
    srn: u64,
    token: SrnToken,
}

/// SpaceRing relay tokens for one Host identity.
pub struct SrnTokenSource {
    account: Arc<dyn RelayAccount>,
    identity: Arc<HostIdentity>,
    host_name: Mutex<String>,
    register_allowed: AtomicBool,
    relay_suffix: String,
    /// Used only while the same account is signed in.
    cache: Mutex<Option<CachedToken>>,
    /// One SpaceRing request at a time: a login and a refresh asking at
    /// once share the answer.
    fetch: tokio::sync::Mutex<()>,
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
            account,
            identity,
            host_name: Mutex::new(host_name.into()),
            register_allowed: AtomicBool::new(register_allowed),
            relay_suffix: configured_relay_suffix(),
            cache: Mutex::new(None),
            fetch: tokio::sync::Mutex::new(()),
        }
    }

    /// Accept relays under `suffix` instead (tests run relays on loopback).
    #[cfg(any(test, feature = "test-utils"))]
    pub fn with_relay_suffix(mut self, suffix: &str) -> Self {
        self.relay_suffix = suffix.to_string();
        self
    }

    pub fn identity(&self) -> &Arc<HostIdentity> {
        &self.identity
    }

    pub fn set_host_name(&self, name: impl Into<String>) {
        *lock(&self.host_name) = name.into();
    }

    pub fn set_register_allowed(&self, allowed: bool) {
        self.register_allowed.store(allowed, Ordering::SeqCst);
    }

    /// The last token SpaceRing gave the account signed in now (it may have
    /// expired since): tier, limits and relays for the status.
    pub fn current(&self) -> Option<SrnToken> {
        let srn = self.account.current_srn();
        let mut cache = lock(&self.cache);
        if cache.as_ref().is_some_and(|cached| Some(cached.srn) != srn) {
            *cache = None;
        }
        cache.as_ref().map(|cached| cached.token.clone())
    }

    /// Forget the cached token (a relay refused it).
    pub fn invalidate(&self) {
        *lock(&self.cache) = None;
    }

    /// A token valid for at least three more minutes: the cached one, or a
    /// new one from SpaceRing.
    pub async fn token(&self) -> Result<SrnToken, LinkError> {
        self.token_where(None).await
    }

    /// A token that expires later than `than` (the one a relay login runs on
    /// now): what `auth.refresh` sends.
    pub async fn token_newer(&self, than: i64) -> Result<SrnToken, LinkError> {
        self.token_where(Some(than)).await
    }

    async fn token_where(&self, newer_than: Option<i64>) -> Result<SrnToken, LinkError> {
        let _fetch = self.fetch.lock().await;
        self.account.wait_loaded().await;
        let Some(srn) = self.account.current_srn() else {
            self.invalidate();
            return Err(relay_api_error(&RelayApiError::SignedOut));
        };
        let now = unix_now();
        let cached = lock(&self.cache)
            .as_ref()
            .filter(|cached| cached.srn == srn)
            .map(|cached| cached.token.clone());
        if let Some(cached) = cached {
            if cached.usable(now) && newer_than.is_none_or(|than| cached.expires_at > than) {
                return Ok(cached);
            }
        }
        let host_id = self.identity.host_id();
        let answer = match self.account.relay_token(&host_id).await {
            Err(RelayApiError::HostNotRegistered) if self.register_allowed() => {
                let name = lock(&self.host_name).clone();
                self.register(&name).await?;
                self.account.relay_token(&host_id).await
            }
            other => other,
        };
        let answer = answer.map_err(|error| relay_api_error(&error))?;
        let token = accept_token(answer, &self.relay_suffix)?;
        if self.account.current_srn() != Some(srn) {
            // The account changed while asking: the answer may be the
            // previous account's.
            self.invalidate();
            return Err(LinkError::new(
                error_code::OTHER,
                "the SpaceRing account changed while getting a relay token",
            ));
        }
        *lock(&self.cache) = Some(CachedToken {
            srn,
            token: token.clone(),
        });
        Ok(token)
    }

    fn register_allowed(&self) -> bool {
        self.register_allowed.load(Ordering::SeqCst)
    }

    /// Registers this Host with the signed-in account under `name` (when the
    /// person turns SpaceRing's relay on). Registering a Host the account
    /// already has is a success.
    pub async fn ensure_registered(&self, name: &str) -> Result<(), LinkError> {
        self.set_host_name(name);
        self.register(name).await?;
        self.invalidate();
        Ok(())
    }

    async fn register(&self, name: &str) -> Result<(), LinkError> {
        self.account.wait_loaded().await;
        let srn = self
            .account
            .current_srn()
            .ok_or_else(|| relay_api_error(&RelayApiError::SignedOut))?;
        if !self.account.relay_scope_granted() {
            return Err(relay_api_error(&RelayApiError::InsufficientScope));
        }
        let request = register_request(&self.identity, srn, name, unix_now());
        let response = self
            .account
            .relay_register(request)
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
        RelayApiError::HostNotRegistered | RelayApiError::Other(_) => error_code::OTHER,
    };
    LinkError::new(code, error.to_string())
}

fn accept_token(answer: RelayTokenResponse, suffix: &str) -> Result<SrnToken, LinkError> {
    let mut relays: Vec<SrnRelayEntry> = Vec::new();
    for relay in answer.relays {
        let Ok(origin) = normalize_origin(&relay.url) else {
            tracing::warn!(relay = %relay.id, "[relay] SpaceRing listed a relay with an unusable address");
            continue;
        };
        if !srn_relay_allowed(&origin, suffix) {
            tracing::warn!(relay = %relay.id, %origin, "[relay] SpaceRing listed a relay outside its own domain; ignored");
            continue;
        }
        if relays.iter().any(|known| known.url == origin) {
            continue;
        }
        relays.push(SrnRelayEntry {
            id: relay.id,
            url: origin,
            name: relay.name,
            region: relay.region,
        });
    }
    if relays.is_empty() {
        return Err(LinkError::new(
            error_code::OTHER,
            "SpaceRing listed no relay this computer may use",
        ));
    }
    Ok(SrnToken {
        token: answer.token,
        expires_at: answer.expires_at,
        limits: Limits {
            hosts: answer.limits.hosts,
            devices: answer.limits.devices,
            conns: answer.limits.conns,
            bps: answer.limits.bps,
        },
        tier: answer.tier,
        relays,
    })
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

fn configured_relay_suffix() -> String {
    #[cfg(debug_assertions)]
    {
        if let Ok(value) = std::env::var(RELAY_SUFFIX_ENV) {
            let value = value.trim().to_ascii_lowercase();
            if !value.is_empty() {
                return value;
            }
        }
    }
    codeg_relay_proto::SRN_RELAY_HOST_SUFFIX.to_string()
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

/// A scripted SpaceRing account for the relay runtime's tests.
#[cfg(any(test, feature = "test-utils"))]
pub mod testing {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    use crate::srn::{
        RelayApiError, RelayLimits, RelayRegisterRequest, RelayRegisterResponse,
        RelayRegisterStatus, RelayTokenResponse, SrnRelay,
    };

    use super::{BoxFuture, RelayAccount};

    /// Answers `relay_token` from a queue (then from `fallback`), records
    /// registrations.
    pub struct FakeAccount {
        srn: Mutex<Option<u64>>,
        pub scope_granted: bool,
        tokens: Mutex<VecDeque<Result<RelayTokenResponse, RelayApiError>>>,
        fallback: Mutex<Option<RelayTokenResponse>>,
        register_answer: Mutex<Result<RelayRegisterStatus, RelayApiError>>,
        registered: Mutex<Vec<RelayRegisterRequest>>,
        token_calls: AtomicUsize,
    }

    impl FakeAccount {
        pub fn signed_in(srn: u64) -> Self {
            FakeAccount {
                srn: Mutex::new(Some(srn)),
                scope_granted: true,
                tokens: Mutex::new(VecDeque::new()),
                fallback: Mutex::new(None),
                register_answer: Mutex::new(Ok(RelayRegisterStatus::Created)),
                registered: Mutex::new(Vec::new()),
                token_calls: AtomicUsize::new(0),
            }
        }

        /// Signs in as `srn` (`None`: signs out).
        pub fn set_srn(&self, srn: Option<u64>) {
            *self.srn.lock().unwrap() = srn;
        }

        /// The next `relay_token` answer.
        pub fn push_token(&self, answer: Result<RelayTokenResponse, RelayApiError>) {
            self.tokens.lock().unwrap().push_back(answer);
        }

        /// What `relay_token` answers once the queue is empty.
        pub fn set_fallback(&self, answer: RelayTokenResponse) {
            *self.fallback.lock().unwrap() = Some(answer);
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
    }

    /// A token answer listing one relay at `relay_url`.
    pub fn token_answer(token: &str, expires_at: i64, relay_url: &str) -> RelayTokenResponse {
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
            relays: vec![SrnRelay {
                id: "r1".into(),
                url: relay_url.to_string(),
                name: "Relay 1".into(),
                region: Some("ap".into()),
            }],
        }
    }

    impl RelayAccount for FakeAccount {
        fn wait_loaded(&self) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }

        fn current_srn(&self) -> Option<u64> {
            *self.srn.lock().unwrap()
        }

        fn relay_scope_granted(&self) -> bool {
            self.scope_granted
        }

        fn relay_register(
            &self,
            request: RelayRegisterRequest,
        ) -> BoxFuture<'_, Result<RelayRegisterResponse, RelayApiError>> {
            let host_id = request.host_id.clone();
            self.registered.lock().unwrap().push(request);
            let answer = self.register_answer.lock().unwrap().clone();
            Box::pin(async move { answer.map(|status| RelayRegisterResponse { host_id, status }) })
        }

        fn relay_token<'a>(
            &'a self,
            _host_id: &'a str,
        ) -> BoxFuture<'a, Result<RelayTokenResponse, RelayApiError>> {
            self.token_calls.fetch_add(1, Ordering::SeqCst);
            let next = self.tokens.lock().unwrap().pop_front();
            let answer = match next {
                Some(answer) => answer,
                None => match self.fallback.lock().unwrap().clone() {
                    Some(answer) => Ok(answer),
                    None => Err(RelayApiError::Other("no scripted token".into())),
                },
            };
            Box::pin(async move { answer })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use codeg_relay_proto::{verify_register, HostIdentity};

    use super::testing::{token_answer, FakeAccount};
    use super::*;
    use crate::srn::RelayRegisterStatus;

    const SRN: u64 = 1234;

    fn source(account: Arc<FakeAccount>, register_allowed: bool) -> SrnTokenSource {
        let identity = Arc::new(HostIdentity::generate().unwrap());
        SrnTokenSource::with_account(account, identity, "My Mac", register_allowed)
            .with_relay_suffix(".spacering.net")
    }

    #[test]
    fn tokens_go_only_to_spacering_relays() {
        let suffix = ".spacering.net";
        assert!(srn_relay_allowed("https://relay.spacering.net", suffix));
        assert!(srn_relay_allowed(
            "https://ap-1.relay.spacering.net",
            suffix
        ));
        assert!(srn_relay_allowed(
            "https://relay.spacering.net:8443",
            suffix
        ));
        assert!(!srn_relay_allowed("https://spacering.net", suffix));
        assert!(!srn_relay_allowed("https://evilspacering.net", suffix));
        assert!(!srn_relay_allowed(
            "https://relay.spacering.net.evil.com",
            suffix
        ));
        assert!(!srn_relay_allowed("http://relay.spacering.net", suffix));
        assert!(!srn_relay_allowed("https://relay.example.com", suffix));
        assert!(!srn_relay_allowed("https://relay.example.com", ""));
        // A debug override naming a loopback relay.
        assert!(srn_relay_allowed("http://127.0.0.1:9000", "127.0.0.1"));
        assert!(srn_relay_allowed("http://localhost:9000", "localhost"));
        assert!(!srn_relay_allowed("http://notlocalhost:9000", "localhost"));
        assert!(!srn_relay_allowed("http://relay.test:9000", "relay.test"));
        assert!(srn_relay_allowed("https://relay.test", "relay.test"));
    }

    #[test]
    fn the_production_suffix_is_spacering() {
        assert_eq!(codeg_relay_proto::SRN_RELAY_HOST_SUFFIX, ".spacering.net");
    }

    #[tokio::test]
    async fn foreign_relays_are_dropped_from_the_answer() {
        let account = Arc::new(FakeAccount::signed_in(SRN));
        let mut answer = token_answer(
            "secret-token-1",
            unix_now() + 900,
            "https://evil.example.com",
        );
        answer.relays.push(crate::srn::SrnRelay {
            id: "r2".into(),
            url: "WSS://Relay-2.SpaceRing.net:443/".into(),
            name: "Relay 2".into(),
            region: None,
        });
        account.push_token(Ok(answer));
        let source = source(account, false);
        let token = source.token().await.unwrap();
        assert_eq!(token.relays.len(), 1);
        assert_eq!(
            token.primary().unwrap().url,
            "https://relay-2.spacering.net"
        );
        assert!(token.allows("https://relay-2.spacering.net"));
        assert!(!token.allows("https://evil.example.com"));
        assert!(!format!("{token:?}").contains("secret-token-1"));
    }

    #[tokio::test]
    async fn an_answer_without_usable_relays_is_an_error() {
        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.push_token(Ok(token_answer(
            "t1",
            unix_now() + 900,
            "https://relay.example.com",
        )));
        let error = source(account, false).token().await.unwrap_err();
        assert_eq!(error.code, error_code::OTHER);
    }

    #[tokio::test]
    async fn a_token_is_cached_until_three_minutes_before_it_expires() {
        let account = Arc::new(FakeAccount::signed_in(SRN));
        let url = "https://relay.spacering.net";
        account.push_token(Ok(token_answer("t1", unix_now() + 900, url)));
        account.push_token(Ok(token_answer("t2", unix_now() + 900, url)));
        let source = source(account.clone(), false);
        assert_eq!(source.token().await.unwrap().token, "t1");
        assert_eq!(source.token().await.unwrap().token, "t1");
        assert_eq!(account.token_calls(), 1);
        // A refresh wants one that outlives the current login.
        let first = source.current().unwrap();
        assert_eq!(
            source.token_newer(first.expires_at).await.unwrap().token,
            "t2"
        );
        assert_eq!(account.token_calls(), 2);

        // Within the lead time the cached token is not used.
        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.push_token(Ok(token_answer("near", unix_now() + 100, url)));
        account.push_token(Ok(token_answer("fresh", unix_now() + 900, url)));
        let source = super::tests::source(account.clone(), false);
        assert_eq!(source.token().await.unwrap().token, "near");
        assert_eq!(source.token().await.unwrap().token, "fresh");
        source.invalidate();
        assert!(source.current().is_none());
    }

    #[tokio::test]
    async fn a_cached_token_belongs_to_the_account_it_was_given_to() {
        let account = Arc::new(FakeAccount::signed_in(SRN));
        let url = "https://relay.spacering.net";
        account.push_token(Ok(token_answer("for-a", unix_now() + 900, url)));
        account.push_token(Ok(token_answer("for-b", unix_now() + 900, url)));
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
        let url = "https://relay.spacering.net";
        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.push_token(Err(RelayApiError::HostNotRegistered));
        let error = source(account.clone(), false).token().await.unwrap_err();
        assert_eq!(error.code, error_code::OTHER);
        assert!(account.registered().is_empty());

        let account = Arc::new(FakeAccount::signed_in(SRN));
        account.push_token(Err(RelayApiError::HostNotRegistered));
        account.push_token(Ok(token_answer("t1", unix_now() + 900, url)));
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
