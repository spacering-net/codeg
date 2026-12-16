//! The desktop account in the running app: the one [`AccountService`], and
//! what it does through Tauri — the event to every desktop window and the
//! embedded web service's clients, the system browser, the main window
//! brought forward.
//!
//! The service is the process's (`srn::instance`): made here on first use,
//! then reached by anything else through `srn::account_service()`.

use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager};

use super::account::{AccountService, Config, Host, SystemClock};
use super::client::SrnApi;
use super::environment::Environment;
use super::instance::install_account_service;
use super::page::PageLanguage;
use super::store::Keychain;
use super::types::{CheckTrigger, SrnAccountChanged, ACCOUNT_CHANGED_EVENT};
use crate::models::system::AppLocale;
use crate::web::event_bridge::WebEventBroadcaster;

/// The app's account. Made on first use — from a command, the startup task
/// or a window's focus, whichever comes first — with this build's
/// environment and the OS keychain.
pub(crate) fn service(app: &AppHandle) -> Arc<AccountService> {
    install_account_service(|| {
        let env = Environment::current();
        let api = SrnApi::new(env.origin.clone());
        AccountService::new(
            env,
            api,
            Arc::new(Keychain),
            Arc::new(Desktop(app.clone())),
            Arc::new(SystemClock),
            Config::default(),
        )
    })
}

/// At startup: reads the keychain, then checks online. In the background.
pub(crate) fn start(app: &AppHandle) {
    let account = service(app);
    tauri::async_runtime::spawn(async move { account.startup().await });
}

/// A window came to the front — the app returning to the foreground among
/// the ways that happens: the online check, if one is due.
pub(crate) fn window_focused(app: &AppHandle) {
    let account = service(app);
    tauri::async_runtime::spawn(async move {
        let _ = account.check(CheckTrigger::Foreground).await;
    });
}

/// The interface language a command named, or else the saved one.
pub(crate) async fn page_language(app: &AppHandle, locale: Option<AppLocale>) -> PageLanguage {
    if let Some(locale) = locale {
        return PageLanguage::of(locale);
    }
    let Some(conn) = app
        .try_state::<crate::db::AppDatabase>()
        .map(|db| db.conn.clone())
    else {
        return PageLanguage::English;
    };
    crate::commands::system_settings::load_system_language_settings(&conn)
        .await
        .map(|settings| PageLanguage::of(settings.language))
        .unwrap_or(PageLanguage::English)
}

struct Desktop(AppHandle);

impl Host for Desktop {
    fn announce(&self, event: &SrnAccountChanged) {
        // Every desktop window, and the embedded web service's clients: the
        // account is this Codeg's, which a browser on it manages too (relay
        // access). The event carries the status and who, nothing secret; a
        // browser's own Codeg Web sign-in does not listen to it.
        if let Err(error) = self.0.emit(ACCOUNT_CHANGED_EVENT, event) {
            tracing::warn!("[srn] the account event was not sent: {error}");
        }
        if let Some(web) = self.0.try_state::<Arc<WebEventBroadcaster>>() {
            let _ = web.send(ACCOUNT_CHANGED_EVENT, event);
        }
    }

    fn open_url(&self, url: &str) -> Result<(), ()> {
        use tauri_plugin_opener::OpenerExt;
        // The opener's error can quote the address; it is not kept.
        self.0.opener().open_url(url, None::<&str>).map_err(|_| ())
    }

    fn bring_to_front(&self) {
        // As a deep link does (`deep_link::handle_raw_urls`).
        crate::commands::windows::show_main_window(&self.0);
    }
}
