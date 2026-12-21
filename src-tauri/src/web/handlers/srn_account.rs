//! Axum handlers for this Codeg's own SpaceRing account (`srn_*`): the
//! account a codeg-server — or a desktop app, through its embedded web
//! service — signs in with for instance-wide features such as SpaceRing's
//! relay. Not Codeg Web's per-browser sign-in (`srn::web`), which has routes
//! of its own and is independent of this one.
//!
//! The same commands as the desktop's (`commands::srn`), minus what opens a
//! browser on the server's side, plus the sign-in that returns to the web
//! page that started it:
//!
//! - `srn_instance_begin_login {origin, locale?}` → `{authorizeUrl}`: the
//!   page passes its own `window.location.origin`, which must be the
//!   request's own origin; SpaceRing sends the browser back to
//!   `<origin>/srn-callback/` with the code in the fragment.
//! - `srn_instance_complete {code, state}` → the account: that page hands
//!   the code and state over, with this browser's normal credential.
//!
//! - `srn_account_summary` → who is signed in, and where the caller may
//!   manage the account (`manage`): the one route here a relay lets through,
//!   for the phone UI's read-only account card. No authorization page, no
//!   scopes, no problem.
//!
//! Every route here sits behind the instance's authentication like any other
//! API route, and the relay forbids all of them but the summary (an account
//! is managed on a direct connection only). What changes the account —
//! signing in, out, or ending a sign-in under way — is not for a
//! direct-access device's own token (`refuse_device`): the shared access
//! token confirms it. No answer carries a token.

use std::sync::Arc;

use axum::http::{header, HeaderMap};
use axum::{extract::Extension, Json};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::models::system::AppLocale;
use crate::srn::account::{AccountService, ReturnMode, WebSignIn};
use crate::srn::error::Problem;
use crate::srn::page::PageLanguage;
use crate::srn::types::{
    CheckTrigger, SrnAccountState, SrnAccountSummary, SrnManage, SrnSignOutResult,
};
use crate::web::auth::{refuse_device, AuthKind};
use crate::web::relay_guard::RequestChannel;

/// The process's account; every runtime makes one at startup.
fn service() -> Result<Arc<AccountService>, AppCommandError> {
    crate::srn::account_service().ok_or_else(|| {
        Problem::Internal {
            detail: "the SpaceRing account is not available in this process".into(),
        }
        .into()
    })
}

/// The interface language a request named, or else the saved one.
async fn page_language(state: &AppState, locale: Option<AppLocale>) -> PageLanguage {
    if let Some(locale) = locale {
        return PageLanguage::of(locale);
    }
    crate::commands::system_settings::load_system_language_settings(&state.db.conn)
        .await
        .map(|settings| PageLanguage::of(settings.language))
        .unwrap_or(PageLanguage::English)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckOnlineParams {
    #[serde(default)]
    pub trigger: Option<CheckTrigger>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignOutParams {
    #[serde(default)]
    pub expected_srn: Option<u64>,
    #[serde(default)]
    pub locale: Option<AppLocale>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BeginLoginParams {
    /// The page's `window.location.origin`.
    pub origin: String,
    #[serde(default)]
    pub locale: Option<AppLocale>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteParams {
    pub code: String,
    pub state: String,
}

/// The account as it is (`loading` until the token store has been read).
pub async fn srn_account() -> Result<Json<SrnAccountState>, AppCommandError> {
    Ok(Json(service()?.state()))
}

/// Where a caller may manage the account. Through a relay, or where a web
/// page cannot sign in at all (the desktop app's web service signs in on the
/// computer; a process without an account), only on the computer; otherwise
/// as the caller's credential allows.
fn manage_for(
    channel: RequestChannel,
    return_mode: Option<ReturnMode>,
    auth: Option<AuthKind>,
) -> SrnManage {
    if channel == RequestChannel::Relay || return_mode != Some(ReturnMode::WebPage) {
        return SrnManage::OnComputer;
    }
    // No credential recorded: no route checked one, as `refuse_device`
    // takes it too.
    let Some(kind) = auth else {
        return SrnManage::Here;
    };
    // Every kind spelled out: a new one has to be decided here.
    match kind {
        AuthKind::SharedToken | AuthKind::Proxy => SrnManage::Here,
        // The account's commands refuse a device's own token; the dialog
        // asks for the access token instead.
        AuthKind::DeviceToken(_) => SrnManage::WithAccessToken,
        AuthKind::RelayInternal => SrnManage::OnComputer,
        // Only the Tauri commands carry it.
        AuthKind::DesktopApp => SrnManage::Here,
    }
}

/// Who is signed in, and where this caller may manage the account. The one
/// account route a relay lets through: it says nothing more than the
/// account's own event does, plus whether SpaceRing confirmed it.
pub async fn srn_account_summary(
    channel: Option<Extension<RequestChannel>>,
    auth: Option<Extension<AuthKind>>,
) -> Json<SrnAccountSummary> {
    let channel = channel.map_or(RequestChannel::Direct, |Extension(channel)| channel);
    let service = crate::srn::account_service();
    let manage = manage_for(
        channel,
        service.as_ref().map(|service| service.return_mode()),
        auth.map(|Extension(kind)| kind),
    );
    Json(match service {
        Some(service) => SrnAccountSummary::of(&service.state(), manage),
        None => SrnAccountSummary::without_account(manage),
    })
}

/// Checks the account with SpaceRing, if `trigger` makes a check due.
pub async fn srn_check_online(
    Json(params): Json<CheckOnlineParams>,
) -> Result<Json<SrnAccountState>, AppCommandError> {
    Ok(Json(
        service()?.check(params.trigger.unwrap_or_default()).await?,
    ))
}

/// Ends the sign-in waiting for a page, if any. Not for a direct-access
/// device: whoever started the sign-in confirmed it with the access token.
pub async fn srn_cancel_sign_in(
    auth: Option<Extension<AuthKind>>,
) -> Result<Json<SrnAccountState>, AppCommandError> {
    refuse_device(&auth)?;
    Ok(Json(service()?.cancel()))
}

/// Signs out: the token store first, then SpaceRing. Not for a
/// direct-access device: signing out ends SpaceRing's relay for this
/// computer, as signing in decides who may register it.
pub async fn srn_sign_out(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
    Json(params): Json<SignOutParams>,
) -> Result<Json<SrnSignOutResult>, AppCommandError> {
    refuse_device(&auth)?;
    let language = page_language(&state, params.locale).await;
    Ok(Json(
        service()?.sign_out(params.expected_srn, language).await?,
    ))
}

/// Whether `origin` is where this request came from: the browser's `Origin`
/// (a reverse proxy passes it on as the browser sent it), or — for a client
/// that sends none — this listener's scheme and `Host`. SpaceRing sends the
/// code to that origin, so it may not name any other.
fn origin_is_the_requests(headers: &HeaderMap, origin: &str) -> bool {
    if let Some(sent) = headers.get(header::ORIGIN) {
        return sent.to_str().is_ok_and(|sent| sent == origin);
    }
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    // The listener speaks plain HTTP; https only through a proxy that says so.
    let https = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .is_some_and(|proto| proto.trim().eq_ignore_ascii_case("https"));
    let scheme = if https { "https" } else { "http" };
    origin == format!("{scheme}://{}", host.trim().to_ascii_lowercase())
}

/// Starts a sign-in that returns to the page at `origin`, which must be the
/// origin the request came from. codeg-server only: the desktop app signs in
/// on the computer it runs on (`signInOnComputer`). Not for a direct-access
/// device: the account decides who may register this computer with
/// SpaceRing's relay.
pub async fn srn_instance_begin_login(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
    headers: HeaderMap,
    Json(params): Json<BeginLoginParams>,
) -> Result<Json<WebSignIn>, AppCommandError> {
    refuse_device(&auth)?;
    if !origin_is_the_requests(&headers, &params.origin) {
        return Err(Problem::OriginRefused.into());
    }
    let language = page_language(&state, params.locale).await;
    Ok(Json(
        service()?
            .begin_web_sign_in(&params.origin, language)
            .await?,
    ))
}

/// The page SpaceRing sent the browser back to hands over the code and the
/// state from its fragment. Not for a direct-access device, as above.
pub async fn srn_instance_complete(
    auth: Option<Extension<AuthKind>>,
    Json(params): Json<CompleteParams>,
) -> Result<Json<SrnAccountState>, AppCommandError> {
    refuse_device(&auth)?;
    Ok(Json(
        service()?
            .complete_web_sign_in(&params.code, &params.state)
            .await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_error::AppErrorCode;
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::web::auth::SHARED_TOKEN_REQUIRED_DETAIL;
    use serde_json::json;

    const ALL_KINDS: [AuthKind; 5] = [
        AuthKind::SharedToken,
        AuthKind::DeviceToken(7),
        AuthKind::Proxy,
        AuthKind::RelayInternal,
        AuthKind::DesktopApp,
    ];

    /// codeg-server, reached directly: as the caller's credential allows.
    #[test]
    fn a_direct_request_to_codeg_server_manages_as_its_credential_allows() {
        let server = Some(ReturnMode::WebPage);
        let manage = |kind: AuthKind| manage_for(RequestChannel::Direct, server, Some(kind));
        assert_eq!(manage(AuthKind::SharedToken), SrnManage::Here);
        assert_eq!(manage(AuthKind::Proxy), SrnManage::Here);
        assert_eq!(manage(AuthKind::DeviceToken(7)), SrnManage::WithAccessToken);
        assert_eq!(manage(AuthKind::RelayInternal), SrnManage::OnComputer);
        assert_eq!(manage(AuthKind::DesktopApp), SrnManage::Here);
        // No credential recorded: as `refuse_device` takes it.
        assert_eq!(
            manage_for(RequestChannel::Direct, server, None),
            SrnManage::Here
        );
    }

    /// Through a relay, on the desktop app's web service, or with no
    /// account in the process: only on the computer, whoever asks.
    #[test]
    fn a_relay_a_desktop_host_or_no_account_manages_on_the_computer() {
        for kind in ALL_KINDS.map(Some).into_iter().chain([None]) {
            assert_eq!(
                manage_for(RequestChannel::Relay, Some(ReturnMode::WebPage), kind),
                SrnManage::OnComputer,
                "relay, {kind:?}"
            );
            assert_eq!(
                manage_for(RequestChannel::Direct, Some(ReturnMode::Loopback), kind),
                SrnManage::OnComputer,
                "desktop host, {kind:?}"
            );
            assert_eq!(
                manage_for(RequestChannel::Direct, None, kind),
                SrnManage::OnComputer,
                "no account, {kind:?}"
            );
        }
    }

    /// The tests' process makes no account: the summary says nobody is
    /// signed in, to be managed on the computer.
    #[tokio::test]
    async fn the_summary_without_an_account_is_signed_out() {
        let Json(summary) = srn_account_summary(
            Some(Extension(RequestChannel::Direct)),
            Some(Extension(AuthKind::SharedToken)),
        )
        .await;
        assert_eq!(
            summary,
            SrnAccountSummary::without_account(SrnManage::OnComputer)
        );
    }

    async fn app_state() -> (Arc<AppState>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new_for_test(fresh_in_memory_db().await, dir.path().join("app"));
        (Arc::new(state), dir)
    }

    fn is_refused_for_device(error: &AppCommandError) -> bool {
        matches!(error.code, AppErrorCode::PermissionDenied)
            && error.detail.as_deref() == Some(SHARED_TOKEN_REQUIRED_DETAIL)
    }

    /// A direct-access device's own token may not sign this computer out of
    /// SpaceRing, nor end its sign-in: refused before the account is
    /// reached. Called directly — through a relay `relay_guard` refuses the
    /// routes before any handler runs.
    #[tokio::test]
    async fn a_device_token_may_not_sign_out_or_cancel_the_sign_in() {
        let (state, _dir) = app_state().await;
        let device = || Some(Extension(AuthKind::DeviceToken(3)));

        let refused = srn_sign_out(
            Extension(state.clone()),
            device(),
            Json(SignOutParams::default()),
        )
        .await
        .unwrap_err();
        assert!(is_refused_for_device(&refused), "{refused:?}");

        let refused = srn_cancel_sign_in(device()).await.unwrap_err();
        assert!(is_refused_for_device(&refused), "{refused:?}");
    }

    /// The access token, a proxy's user and the routes' other callers get
    /// past the check to the account (which the tests' process does not
    /// have).
    #[tokio::test]
    async fn the_access_token_still_signs_out_and_cancels() {
        let (state, _dir) = app_state().await;
        for kind in [
            None,
            Some(AuthKind::SharedToken),
            Some(AuthKind::Proxy),
            Some(AuthKind::DesktopApp),
        ] {
            let auth = || kind.map(Extension);
            let reached = srn_sign_out(
                Extension(state.clone()),
                auth(),
                Json(SignOutParams::default()),
            )
            .await
            .unwrap_err();
            assert!(!is_refused_for_device(&reached), "{kind:?}: {reached:?}");
            assert!(
                matches!(reached.code, AppErrorCode::TaskExecutionFailed),
                "{kind:?}: {reached:?}"
            );

            let reached = srn_cancel_sign_in(auth()).await.unwrap_err();
            assert!(!is_refused_for_device(&reached), "{kind:?}: {reached:?}");
            assert!(
                matches!(reached.code, AppErrorCode::TaskExecutionFailed),
                "{kind:?}: {reached:?}"
            );
        }
    }

    /// The frontend sends camelCase argument names, and `{}` where it has
    /// none.
    #[test]
    fn arguments_are_read_as_the_frontend_names_them() {
        let begin: BeginLoginParams =
            serde_json::from_value(json!({ "origin": "http://192.168.1.5:3080" })).unwrap();
        assert_eq!(begin.origin, "http://192.168.1.5:3080");
        assert!(begin.locale.is_none());
        let complete: CompleteParams =
            serde_json::from_value(json!({ "code": "c", "state": "s" })).unwrap();
        assert_eq!(
            (complete.code.as_str(), complete.state.as_str()),
            ("c", "s")
        );
        let out: SignOutParams = serde_json::from_value(json!({ "expectedSrn": 10000 })).unwrap();
        assert_eq!(out.expected_srn, Some(10000));
        let check: CheckOnlineParams =
            serde_json::from_value(json!({ "trigger": "user" })).unwrap();
        assert_eq!(check.trigger, Some(CheckTrigger::User));
        assert!(serde_json::from_value::<CheckOnlineParams>(json!({}))
            .unwrap()
            .trigger
            .is_none());
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for &(name, value) in pairs {
            headers.insert(name, axum::http::HeaderValue::from_static(value));
        }
        headers
    }

    /// A sign-in returns only to the origin the request came from.
    #[test]
    fn a_sign_in_returns_only_to_the_requests_own_origin() {
        let page = "http://192.168.1.5:3080";
        let browser = headers(&[("host", "192.168.1.5:3080"), ("origin", page)]);
        assert!(origin_is_the_requests(&browser, page));
        assert!(!origin_is_the_requests(&browser, "https://other.example"));
        // behind a proxy the browser's origin is what counts, not `Host`
        let proxied = headers(&[
            ("host", "127.0.0.1:3080"),
            ("origin", "https://codeg.example.com"),
        ]);
        assert!(origin_is_the_requests(
            &proxied,
            "https://codeg.example.com"
        ));
        assert!(!origin_is_the_requests(&proxied, "http://127.0.0.1:3080"));
        // no `Origin`: the listener's own scheme and `Host`
        let bare = headers(&[("host", "Codeg.Example.com:3080")]);
        assert!(origin_is_the_requests(
            &bare,
            "http://codeg.example.com:3080"
        ));
        assert!(!origin_is_the_requests(
            &bare,
            "https://codeg.example.com:3080"
        ));
        assert!(!origin_is_the_requests(&bare, "http://other.example"));
        let forwarded = headers(&[
            ("host", "codeg.example.com"),
            ("x-forwarded-proto", "https"),
        ]);
        assert!(origin_is_the_requests(
            &forwarded,
            "https://codeg.example.com"
        ));
        assert!(!origin_is_the_requests(&headers(&[]), page));
    }
}
