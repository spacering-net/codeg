//! The SpaceRing account as the app keeps it: signing in and out, the
//! account's computers, and what one attempt to pair with a computer needs.
//!
//! The access token lives in the secure store ([`super::store::TOKEN_KEY`]).
//! Any answer that says it is no good (401, or a connection without
//! `relay:pair`) signs the phone out: the token is forgotten and the
//! launcher asks to sign in again.
//!
//! A computer is listed only once its own signatures check out
//! ([`verify_host`]): its hostId is the hash of its identity key, and its
//! Noise key is signed by that identity (`"codeg-relay/noise\n" ||
//! noise_pk`). SpaceRing cannot vouch for a computer it did not get those
//! from, so an entry that fails is left out rather than shown.

use std::collections::HashSet;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use codeg_relay_client::{AccountTarget, DeviceKey, RelayRoute};
use codeg_relay_proto::regions::hrw_node_order;
use codeg_relay_proto::{
    b64u_decode_array, host_id_from_pk, is_valid_host_id, parse_regions, verify_noise_binding,
    RegionRules, RegionsConfig,
};
use url::Url;

use super::api::{ListedHost, LoginRequest, SrnApi, SrnUser};
use super::login::LoginFlow;
use super::store::{SrnStore, TOKEN_KEY};
use super::{SrnConfig, SrnError};
use crate::secrets::SecretStore;

/// A computer whose relay token is older than this probably is not online
/// (a Host renews its six-hour token well before it ends).
pub const OFFLINE_AFTER_SECS: i64 = 7 * 3600;

/// Device relay ids of SpaceRing nodes, as the Host names them (§13.3).
const SRN_RELAY_ID_PREFIX: &str = "srn-";

/// One of the account's computers, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountHost {
    pub host_id: String,
    pub name: String,
    /// The region it chose on SpaceRing's relay, when it said.
    pub region: Option<String>,
    /// Its X25519 Noise key; `None` when its Codeg predates account pairing
    /// (it never told SpaceRing one).
    pub noise_pk: Option<[u8; 32]>,
    /// When it last got a relay token, Unix seconds.
    pub last_seen_at: Option<i64>,
}

impl AccountHost {
    /// Whether it was not seen for longer than [`OFFLINE_AFTER_SECS`] (or
    /// never), `now` in Unix seconds: a hint, not a verdict.
    pub fn looks_offline(&self, now: i64) -> bool {
        self.last_seen_at
            .is_none_or(|at| now.saturating_sub(at) > OFFLINE_AFTER_SECS)
    }
}

/// A region id as SpaceRing keeps one (`^[a-z0-9-]{1,32}$`).
fn is_region_id(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `listed` if its signatures check out: `hostId(host_pk) == host_id`, and
/// `noise_sig` verifies over `noise_pk` with `host_pk` (both present, or
/// both absent for a computer whose Codeg predates account pairing).
pub fn verify_host(listed: &ListedHost) -> Option<AccountHost> {
    if !is_valid_host_id(&listed.host_id) {
        return None;
    }
    let host_pk = b64u_decode_array::<32>(&listed.host_pk).ok()?;
    if host_id_from_pk(&host_pk) != listed.host_id {
        return None;
    }
    let noise_pk = match (&listed.noise_pk, &listed.noise_sig) {
        (None, None) => None,
        (Some(noise_pk), Some(sig)) => {
            let noise_pk = b64u_decode_array::<32>(noise_pk).ok()?;
            let sig = b64u_decode_array::<64>(sig).ok()?;
            if !verify_noise_binding(&host_pk, &noise_pk, &sig) {
                return None;
            }
            Some(noise_pk)
        }
        _ => return None,
    };
    Some(AccountHost {
        host_id: listed.host_id.clone(),
        name: crate::hosts::clean_name(&listed.name),
        region: listed.region.clone().filter(|id| is_region_id(id)),
        noise_pk,
        last_seen_at: listed
            .last_seen_at
            .as_deref()
            .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
            .map(|at| at.timestamp()),
    })
}

/// The computers of a listing whose signatures check out, in SpaceRing's
/// order, each once.
pub fn verify_hosts(listed: &[ListedHost]) -> Vec<AccountHost> {
    let mut seen = HashSet::new();
    let mut hosts = Vec::new();
    for entry in listed {
        match verify_host(entry) {
            Some(host) if seen.insert(host.host_id.clone()) => hosts.push(host),
            Some(_) => {}
            None => tracing::warn!(
                target: "codeg_mobile::srn",
                host_id = %entry.host_id,
                "left out a listed computer whose signatures do not check out"
            ),
        }
    }
    hosts
}

/// The nodes to dial for `host_id`: those of its region first, in the order
/// the computer itself tries them (`hrw_node_order`, protocol §13.2), then
/// every other region's in configuration order, each in that same order. A
/// computer that moved regions, or never said its region, is still found.
pub fn account_relays(
    config: &RegionsConfig,
    region: Option<&str>,
    host_id: &str,
) -> Vec<RelayRoute> {
    let own = region.and_then(|id| config.region(id));
    let others = config
        .regions
        .iter()
        .filter(|other| own.is_none_or(|own| own.id != other.id));
    let mut seen = HashSet::new();
    let mut relays = Vec::new();
    for region in own.into_iter().chain(others) {
        for node in hrw_node_order(host_id, &region.nodes) {
            if seen.insert(node.url.clone()) {
                relays.push(RelayRoute {
                    id: format!("{SRN_RELAY_ID_PREFIX}{}", node.id),
                    url: node.url.clone(),
                });
            }
        }
    }
    relays
}

/// The computer's page origin in its region (§13.1), which a resume falls
/// back to for the whole node catalog (§13.4).
pub fn page_origin(config: &RegionsConfig, region: Option<&str>, host_id: &str) -> Option<String> {
    let region = config.region(region?)?;
    Some(format!("https://{host_id}.{}", region.shell_domain))
}

/// A region's name in `locale` (a Codeg locale code), else its English name.
pub fn region_name(config: &RegionsConfig, id: &str, locale: &str) -> Option<String> {
    let region = config.region(id)?;
    Some(region.names.get(locale).unwrap_or(&region.name).to_string())
}

/// How the system browser's sign-in ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthOutcome {
    /// It came back to the callback address: the whole URL.
    Callback(String),
    /// The person closed it.
    Cancelled,
}

/// The signed-in SpaceRing account (or none).
pub struct SrnAccount {
    api: SrnApi,
    rules: RegionRules,
    store: SrnStore,
    secrets: Arc<dyn SecretStore>,
    /// The last checked listing, which a pairing picks its computer from.
    listed: Mutex<Vec<AccountHost>>,
}

impl std::fmt::Debug for SrnAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SrnAccount")
            .field("origin", &self.api.origin().as_str())
            .finish_non_exhaustive()
    }
}

impl SrnAccount {
    /// `store_path`: the app's `srn.json`.
    pub fn new(
        config: SrnConfig,
        user_agent: &str,
        store_path: PathBuf,
        secrets: Arc<dyn SecretStore>,
    ) -> Self {
        let store = SrnStore::load(store_path, &config.rules);
        Self {
            api: SrnApi::new(config.origin, user_agent),
            rules: config.rules,
            store,
            secrets,
            listed: Mutex::new(Vec::new()),
        }
    }

    fn token(&self) -> Result<Option<String>, SrnError> {
        Ok(self.secrets.get(TOKEN_KEY)?)
    }

    fn listed(&self) -> std::sync::MutexGuard<'_, Vec<AccountHost>> {
        self.listed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Forgets the token SpaceRing no longer takes.
    fn forget_token(&self) {
        if let Err(err) = self.secrets.remove(TOKEN_KEY) {
            tracing::warn!(target: "codeg_mobile::srn", "could not forget the token: {err}");
        }
        self.listed().clear();
    }

    /// `result`, after signing out when it says the token is no good.
    fn checked<T>(&self, result: Result<T, SrnError>) -> Result<T, SrnError> {
        if matches!(result, Err(SrnError::SignedOut)) {
            self.forget_token();
        }
        result
    }

    /// Whether a token is kept (not whether SpaceRing still takes it).
    pub fn has_token(&self) -> Result<bool, SrnError> {
        Ok(self.token()?.is_some())
    }

    /// Signs in: a login request, the authorization page in the system
    /// browser (`authenticate` opens it and returns how it ended), the
    /// answer checked against this sign-in, then the one code exchange.
    pub async fn sign_in<F, Fut>(
        &self,
        platform: &str,
        device_name: &str,
        authenticate: F,
    ) -> Result<SrnUser, SrnError>
    where
        F: FnOnce(Url) -> Fut,
        Fut: Future<Output = Result<AuthOutcome, SrnError>>,
    {
        let flow = LoginFlow::new();
        let installation_id = self.store.installation_id()?;
        let page = self
            .api
            .create_login_request(&LoginRequest {
                state: flow.state(),
                code_challenge: &flow.challenge(),
                installation_id: &installation_id,
                platform,
                device_name,
            })
            .await?;
        let url = match authenticate(page).await? {
            AuthOutcome::Callback(url) => url,
            AuthOutcome::Cancelled => return Err(SrnError::Cancelled),
        };
        let code = flow.read_callback(&url)?;
        // Once: a code presented again revokes what it opened, so an answer
        // lost on the way means signing in again, never a second try.
        let (token, user) = self.api.exchange_code(&code, flow.verifier()).await?;
        let previous = self.token()?;
        self.secrets.set(TOKEN_KEY, &token)?;
        self.listed().clear();
        if let Some(previous) = previous.filter(|previous| *previous != token) {
            // A connection this phone no longer uses: ended on SpaceRing,
            // without holding up the sign-in.
            let api = self.api.clone();
            tokio::spawn(async move {
                let _ = api.logout(&previous).await;
            });
        }
        Ok(user)
    }

    /// The signed-in account; `None` when signed out (also when SpaceRing
    /// no longer takes the token, which is then forgotten).
    pub async fn user(&self) -> Result<Option<SrnUser>, SrnError> {
        let Some(token) = self.token()? else {
            return Ok(None);
        };
        match self.checked(self.api.me(&token).await) {
            Ok(user) => Ok(Some(user)),
            Err(SrnError::SignedOut) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Ends the connection on SpaceRing, then forgets it here — whatever
    /// SpaceRing answered: offline, the phone is signed out all the same
    /// (and the person can revoke the connection on SpaceRing's site).
    pub async fn sign_out(&self) -> Result<(), SrnError> {
        if let Some(token) = self.token()? {
            if let Err(err) = self.api.logout(&token).await {
                tracing::info!(
                    target: "codeg_mobile::srn",
                    code = err.code(),
                    "SpaceRing did not confirm the sign-out"
                );
            }
        }
        self.secrets.remove(TOKEN_KEY)?;
        self.listed().clear();
        Ok(())
    }

    /// The account's computers whose signatures check out, and (alongside)
    /// a fresh region configuration.
    pub async fn computers(&self) -> Result<Vec<AccountHost>, SrnError> {
        let token = self.token()?.ok_or(SrnError::SignedOut)?;
        let (hosts, _) = tokio::join!(self.api.relay_hosts(&token), self.refresh_regions());
        let hosts = verify_hosts(&self.checked(hosts)?);
        *self.listed() = hosts.clone();
        Ok(hosts)
    }

    /// Fetches SpaceRing's region configuration and keeps it when it passes
    /// the rules (§8.4); the one kept when it cannot be had or does not.
    pub async fn refresh_regions(&self) -> Option<RegionsConfig> {
        let fetched = self.api.relay_regions().await.and_then(|bytes| {
            parse_regions(&bytes, &self.rules).map_err(|err| SrnError::Unexpected(err.to_string()))
        });
        match fetched {
            Ok(config) => Some(self.store.keep_regions(config)),
            Err(err) => {
                tracing::info!(
                    target: "codeg_mobile::srn",
                    "kept the region configuration in hand: {err}"
                );
                self.store.regions()
            }
        }
    }

    /// The region configuration in hand.
    pub fn regions(&self) -> Option<RegionsConfig> {
        self.store.regions()
    }

    /// Everything one attempt to pair with `host_id` needs: a fresh device
    /// key, a ticket SpaceRing issued for it (good once, so never reused),
    /// and the nodes to dial. The computer comes from the last listing (one
    /// is fetched when it is not in it).
    pub async fn pairing_target(&self, host_id: &str) -> Result<AccountTarget, SrnError> {
        let token = self.token()?.ok_or(SrnError::SignedOut)?;
        let listed = self.listed().iter().find(|h| h.host_id == host_id).cloned();
        let host = match listed {
            Some(host) => host,
            None => self
                .computers()
                .await?
                .into_iter()
                .find(|h| h.host_id == host_id)
                .ok_or(SrnError::HostNotFound)?,
        };
        let host_noise_pk = host.noise_pk.ok_or(SrnError::HostOutdated)?;
        let regions = match self.store.regions() {
            Some(config) => config,
            None => self.refresh_regions().await.ok_or_else(|| {
                SrnError::NoRegions("SpaceRing's region configuration could not be read".into())
            })?,
        };
        let relays = account_relays(&regions, host.region.as_deref(), &host.host_id);
        if relays.is_empty() {
            return Err(SrnError::NoRegions("no relay node".into()));
        }
        let device_key = DeviceKey::generate();
        let ticket = self.checked(
            self.api
                .pair_ticket(&token, &host.host_id, &device_key.public_b64u())
                .await,
        )?;
        Ok(AccountTarget {
            shell_origin: page_origin(&regions, host.region.as_deref(), &host.host_id),
            host_id: host.host_id,
            host_noise_pk,
            host_name: host.name,
            relays,
            ticket,
            device_key,
        })
    }
}
