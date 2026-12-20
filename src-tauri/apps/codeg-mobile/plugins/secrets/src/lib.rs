//! The Codeg mobile app's secure storage, and its window on what the
//! previous native apps (`codeg-ios`, `codeg-android`) stored.
//!
//! - iOS: Keychain generic passwords of a service of the app's own
//!   (`app.codeg.mobile.secrets`), readable after the first unlock, on this
//!   device only (never synced, never in a backup another phone restores).
//! - Android: values sealed with an AES-256-GCM key that lives in the
//!   Android Keystore and never leaves it; only the sealed values are kept,
//!   in an app-private preferences file. The same scheme as the previous
//!   Android app, under a key and file of this app's own.
//!
//! Only the app's Rust calls it: the WebView gets no command of this plugin
//! (no capability names one). Every call blocks until the platform answers
//! (a few milliseconds), so callers keep it off hot paths.
#![cfg(mobile)]

use serde::{Deserialize, Serialize};
use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
use tauri::{Manager, Runtime};

pub use tauri::plugin::mobile::PluginInvokeError as Error;

#[cfg(target_os = "android")]
const PLUGIN_IDENTIFIER: &str = "app.codeg.mobile.secrets";

#[cfg(target_os = "ios")]
tauri::ios_plugin_binding!(init_plugin_codeg_secrets);

/// The secure store and the previous app's data.
pub struct Secrets<R: Runtime>(PluginHandle<R>);

impl<R: Runtime> Clone for Secrets<R> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

#[derive(Serialize)]
struct KeyArgs<'a> {
    key: &'a str,
}

#[derive(Serialize)]
struct SetArgs<'a> {
    key: &'a str,
    value: &'a str,
}

#[derive(Serialize)]
struct IdArgs<'a> {
    id: &'a str,
}

/// A value that may be missing: the native side leaves `value` out then.
#[derive(Deserialize)]
struct MaybeValue {
    #[serde(default)]
    value: Option<String>,
}

/// What the previous app kept of its servers, as it stored it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyList {
    /// `ios-user-defaults` (the JSON of its `[ServerProfile]`) or
    /// `android-datastore` (its Preferences DataStore file).
    pub format: String,
    /// Base64; none when the previous app kept no server (or never ran).
    #[serde(default)]
    pub data: Option<String>,
}

impl<R: Runtime> Secrets<R> {
    pub fn get(&self, key: &str) -> Result<Option<String>, Error> {
        let answer: MaybeValue = self.0.run_mobile_plugin("getSecret", KeyArgs { key })?;
        Ok(answer.value)
    }

    pub fn set(&self, key: &str, value: &str) -> Result<(), Error> {
        self.0
            .run_mobile_plugin("setSecret", SetArgs { key, value })
    }

    pub fn remove(&self, key: &str) -> Result<(), Error> {
        self.0.run_mobile_plugin("removeSecret", KeyArgs { key })
    }

    /// The previous app's server list.
    pub fn legacy_list(&self) -> Result<LegacyList, Error> {
        self.0
            .run_mobile_plugin("legacyList", serde_json::json!({}))
    }

    /// The token the previous app kept for its server `id`.
    pub fn legacy_token(&self, id: &str) -> Result<Option<String>, Error> {
        let answer: MaybeValue = self.0.run_mobile_plugin("legacyToken", IdArgs { id })?;
        Ok(answer.value)
    }

    /// Deletes everything the previous app kept: its server list, tokens
    /// and settings.
    pub fn legacy_erase(&self) -> Result<(), Error> {
        self.0
            .run_mobile_plugin("legacyErase", serde_json::json!({}))
    }
}

/// [`Secrets`] from the app, a window or a webview.
pub trait SecretsExt<R: Runtime> {
    fn codeg_secrets(&self) -> &Secrets<R>;
}

impl<R: Runtime, T: Manager<R>> SecretsExt<R> for T {
    fn codeg_secrets(&self) -> &Secrets<R> {
        self.state::<Secrets<R>>().inner()
    }
}

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("codeg-secrets")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            let handle = api.register_android_plugin(PLUGIN_IDENTIFIER, "SecretsPlugin")?;
            #[cfg(target_os = "ios")]
            let handle = api.register_ios_plugin(init_plugin_codeg_secrets)?;
            app.manage(Secrets(handle));
            Ok(())
        })
        .build()
}
