//! The launcher's SpaceRing commands: signing in to the person's SpaceRing
//! account, listing the computers signed in to SpaceRing's relay with it,
//! and asking one to let this phone in (`codeg_mobile_core::srn`).
//!
//! Adding a computer from the account takes the same two steps as adding
//! one by its code: [`srn_pair`] gets in touch with the computer (a fresh
//! ticket and device key for every attempt), then the launcher's
//! `host_pair` waits until the person allows this phone there and keeps the
//! computer, as a relay QR pairing does.

use codeg_mobile_core::srn::account::{region_name, AccountHost, AuthOutcome};
use codeg_mobile_core::srn::api::SrnUser;
use codeg_mobile_core::srn::SrnError;
use codeg_relay_proto::RegionsConfig;
use serde::Serialize;
use tauri::{AppHandle, State};

use crate::commands::CommandError;
use crate::state::{MobileState, PendingScan};

impl From<SrnError> for CommandError {
    fn from(err: SrnError) -> Self {
        Self::new(err.code(), err.to_string())
    }
}

/// The signed-in account, as the launcher's header shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SrnUserView {
    /// The SRN number, as text (it may not fit a JavaScript number).
    pub srn: String,
    /// May be empty.
    pub name: String,
}

impl From<SrnUser> for SrnUserView {
    fn from(user: SrnUser) -> Self {
        Self {
            srn: user.srn.to_string(),
            name: user.name,
        }
    }
}

/// One of the account's computers, as the launcher lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SrnHostView {
    pub host_id: String,
    pub name: String,
    /// Its relay region's name in the launcher's language, when known.
    pub region: Option<String>,
    /// Not seen on the relay for a while: probably off (a hint only).
    pub offline: bool,
    /// The phone's own record of this computer, when it has one: tapping
    /// the row opens it.
    pub added: Option<String>,
    /// `false`: Codeg on the computer predates adding from SpaceRing, and
    /// has to be updated first.
    pub can_pair: bool,
}

pub(crate) fn host_view(
    host: &AccountHost,
    regions: Option<&RegionsConfig>,
    locale: &str,
    now: i64,
    added: Option<String>,
) -> SrnHostView {
    SrnHostView {
        host_id: host.host_id.clone(),
        name: host.name.clone(),
        region: host
            .region
            .as_deref()
            .zip(regions)
            .and_then(|(id, config)| region_name(config, id, locale)),
        offline: host.looks_offline(now),
        added,
        can_pair: host.noise_pk.is_some(),
    }
}

/// The signed-in account; `null` when signed out.
#[tauri::command]
pub async fn srn_account(
    state: State<'_, MobileState>,
) -> Result<Option<SrnUserView>, CommandError> {
    let state = state.inner().clone();
    Ok(state.srn().user().await?.map(SrnUserView::from))
}

/// Signs in to SpaceRing in the system browser.
#[tauri::command]
pub async fn srn_sign_in(state: State<'_, MobileState>) -> Result<SrnUserView, CommandError> {
    if !cfg!(mobile) {
        return Err(SrnError::Unsupported.into());
    }
    let state = state.inner().clone();
    let app = state.app().clone();
    let user = state
        .srn()
        .sign_in(crate::platform(), state.device_name(), move |url| {
            authenticate(app, url)
        })
        .await?;
    Ok(user.into())
}

/// Opens SpaceRing's authorization page in the system browser and waits
/// for it to come back to the app.
#[cfg(mobile)]
async fn authenticate(app: AppHandle, url: url::Url) -> Result<AuthOutcome, SrnError> {
    use tauri_plugin_codeg_native::{AuthResult, CodegNativeExt};
    match app.codeg_native().authenticate(url.as_str()).await {
        Ok(AuthResult::Callback { url }) => Ok(AuthOutcome::Callback(url)),
        Ok(AuthResult::Cancelled) => Ok(AuthOutcome::Cancelled),
        Ok(AuthResult::LinksNotVerified) => Err(SrnError::LinksNotVerified),
        Err(err) => Err(SrnError::Unexpected(format!("the sign-in browser: {err}"))),
    }
}

/// The desktop build has no browser that comes back to the app.
#[cfg(not(mobile))]
async fn authenticate(_app: AppHandle, _url: url::Url) -> Result<AuthOutcome, SrnError> {
    Err(SrnError::Unsupported)
}

/// Signs out: SpaceRing ends the connection if it can be reached, and the
/// phone forgets it either way.
#[tauri::command]
pub async fn srn_sign_out(state: State<'_, MobileState>) -> Result<(), CommandError> {
    let state = state.inner().clone();
    state.srn().sign_out().await?;
    Ok(())
}

/// The account's computers whose signatures check out, region names in
/// `locale` (the launcher's language).
#[tauri::command]
pub async fn srn_hosts(
    state: State<'_, MobileState>,
    locale: String,
) -> Result<Vec<SrnHostView>, CommandError> {
    let state = state.inner().clone();
    let hosts = state.srn().computers().await?;
    let regions = state.srn().regions();
    let now = codeg_mobile_core::now_ms() / 1000;
    Ok(hosts
        .iter()
        .map(|host| {
            let added = state.with_hosts(|records| {
                records
                    .find_by_computer(&host.host_id)
                    .map(|record| record.id.clone())
            });
            host_view(host, regions.as_ref(), &locale, now, added)
        })
        .collect())
}

/// What [`srn_pair`] answers: the computer to allow this phone on.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SrnPairView {
    pub host_name: String,
}

/// Step 1 of adding one of the account's computers: a fresh ticket from
/// SpaceRing, then the computer through its relay nodes. Step 2 is
/// `host_pair` (the person allows this phone on the computer).
#[tauri::command]
pub async fn srn_pair(
    state: State<'_, MobileState>,
    host_id: String,
) -> Result<SrnPairView, CommandError> {
    let state = state.inner().clone();
    state.cancel();
    let op = state.start_op();
    let work = async {
        let target = state.srn().pairing_target(&host_id).await?;
        let pairing =
            codeg_relay_client::begin_account_pairing(target, state.pair_options(None)).await?;
        let view = SrnPairView {
            host_name: pairing.host_name.clone(),
        };
        if !state.set_pending(op, PendingScan::Relay(Box::new(pairing))) {
            return Err(CommandError::new("cancelled", ""));
        }
        Ok(view)
    };
    state.run_op(op, work).await
}

/// Android: the app's "Open by default" settings, where codeg.app links are
/// let into the app. Nothing elsewhere.
#[tauri::command]
pub async fn srn_open_link_settings(state: State<'_, MobileState>) -> Result<(), CommandError> {
    #[cfg(mobile)]
    {
        use tauri_plugin_codeg_native::CodegNativeExt;
        state
            .app()
            .codeg_native()
            .open_link_settings()
            .await
            .map_err(|err| CommandError::internal(err.to_string()))?;
    }
    #[cfg(not(mobile))]
    let _ = state;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn regions() -> RegionsConfig {
        serde_json::from_value(serde_json::json!({
            "v": 1,
            "rev": 1,
            "regions": [{
                "id": "cn",
                "name": "Mainland China",
                "names": {"zh-CN": "中国大陆"},
                "api": "https://cn.spacering.net",
                "shellDomain": "cn.relay.codeg.app",
                "nodes": [{"id": "cn-1", "url": "https://cn-1.relay.codeg.app"}]
            }]
        }))
        .expect("a configuration")
    }

    fn host(region: Option<&str>, noise: bool, last_seen_at: Option<i64>) -> AccountHost {
        AccountHost {
            host_id: "h".repeat(26),
            name: "Mac".into(),
            region: region.map(str::to_string),
            noise_pk: noise.then_some([7; 32]),
            last_seen_at,
        }
    }

    /// The launcher reads these names (`relay-shell/src/native/ipc.ts`).
    #[test]
    fn a_listed_computer_names_its_fields_as_the_launcher_reads_them() {
        let view = host_view(
            &host(Some("cn"), true, Some(1_000)),
            Some(&regions()),
            "zh-CN",
            1_000 + 60,
            Some("rec-1".into()),
        );
        assert_eq!(
            serde_json::to_value(view).unwrap(),
            serde_json::json!({
                "hostId": "h".repeat(26),
                "name": "Mac",
                "region": "中国大陆",
                "offline": false,
                "added": "rec-1",
                "canPair": true
            })
        );
    }

    #[test]
    fn region_names_fall_back_to_english_and_unknown_regions_to_none() {
        let config = regions();
        let english = host_view(&host(Some("cn"), true, None), Some(&config), "ja", 0, None);
        assert_eq!(english.region.as_deref(), Some("Mainland China"));
        let unknown = host_view(&host(Some("eu"), true, None), Some(&config), "en", 0, None);
        assert_eq!(unknown.region, None);
        let no_config = host_view(&host(Some("cn"), true, None), None, "en", 0, None);
        assert_eq!(no_config.region, None);
    }

    #[test]
    fn an_old_codeg_cannot_pair_and_a_long_silence_reads_offline() {
        let now = 100_000;
        let old = host_view(&host(None, false, Some(now)), None, "en", now, None);
        assert!(!old.can_pair);
        assert!(!old.offline);
        let quiet = host_view(
            &host(None, true, Some(now - 7 * 3600 - 1)),
            None,
            "en",
            now,
            None,
        );
        assert!(quiet.can_pair);
        assert!(quiet.offline);
        let never = host_view(&host(None, true, None), None, "en", now, None);
        assert!(never.offline);
    }

    #[test]
    fn the_account_names_its_number_as_text() {
        let view = SrnUserView::from(SrnUser {
            srn: 9_007_199_254_740_993,
            name: "Ada".into(),
        });
        assert_eq!(
            serde_json::to_value(view).unwrap(),
            serde_json::json!({ "srn": "9007199254740993", "name": "Ada" })
        );
    }

    #[test]
    fn spacering_errors_keep_their_codes() {
        let err = CommandError::from(SrnError::SignedOut);
        assert_eq!(err.code, "srn_signed_out");
        let err = CommandError::from(SrnError::HostOutdated);
        assert_eq!(err.code, "host_outdated");
    }
}
