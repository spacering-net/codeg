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
//!   page passes its own `window.location.origin`; SpaceRing sends the
//!   browser back to `<origin>/srn-callback/` with the code in the fragment.
//! - `srn_instance_complete {code, state}` → the account: that page hands
//!   the code and state over, with this browser's normal credential.
//!
//! Every route here sits behind the instance's authentication like any other
//! API route, and the relay forbids all of them (an account is managed on a
//! direct connection only). No answer carries a token.

use std::sync::Arc;

use axum::{extract::Extension, Json};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::models::system::AppLocale;
use crate::srn::account::{AccountService, WebSignIn};
use crate::srn::error::Problem;
use crate::srn::page::PageLanguage;
use crate::srn::types::{CheckTrigger, SrnAccountState, SrnSignOutResult};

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

/// Checks the account with SpaceRing, if `trigger` makes a check due.
pub async fn srn_check_online(
    Json(params): Json<CheckOnlineParams>,
) -> Result<Json<SrnAccountState>, AppCommandError> {
    Ok(Json(
        service()?.check(params.trigger.unwrap_or_default()).await?,
    ))
}

/// Ends the sign-in waiting for a page, if any.
pub async fn srn_cancel_sign_in() -> Result<Json<SrnAccountState>, AppCommandError> {
    Ok(Json(service()?.cancel()))
}

/// Signs out: the token store first, then SpaceRing.
pub async fn srn_sign_out(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SignOutParams>,
) -> Result<Json<SrnSignOutResult>, AppCommandError> {
    let language = page_language(&state, params.locale).await;
    Ok(Json(
        service()?.sign_out(params.expected_srn, language).await?,
    ))
}

/// Starts a sign-in that returns to the page at `origin`. codeg-server only:
/// the desktop app signs in on the computer it runs on
/// (`signInOnComputer`).
pub async fn srn_instance_begin_login(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<BeginLoginParams>,
) -> Result<Json<WebSignIn>, AppCommandError> {
    let language = page_language(&state, params.locale).await;
    Ok(Json(
        service()?
            .begin_web_sign_in(&params.origin, language)
            .await?,
    ))
}

/// The page SpaceRing sent the browser back to hands over the code and the
/// state from its fragment.
pub async fn srn_instance_complete(
    Json(params): Json<CompleteParams>,
) -> Result<Json<SrnAccountState>, AppCommandError> {
    Ok(Json(
        service()?
            .complete_web_sign_in(&params.code, &params.state)
            .await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
}
