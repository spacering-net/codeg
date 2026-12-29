//! The Codeg mobile app's own native pieces, called from the app's Rust
//! (never from a computer's page, which has no IPC):
//!
//! - the system's share sheet and save dialog for a file in the app's cache
//!   ([`CodegNative::share`], [`CodegNative::save`]);
//! - the status bar's style for the page's theme ([`CodegNative::set_theme`]);
//! - the screen kept on while a page records
//!   ([`CodegNative::set_keep_awake`]), until it is turned off, another page
//!   loads or the app goes to the background;
//! - what the system's bars cover ([`CodegNative::insets`], Android: its
//!   WebView gives no `env(safe-area-inset-*)` under edge-to-edge bars);
//! - Android's back key: back in the computer's page while it can go back,
//!   then to the launcher; on the launcher, the app goes to the background
//!   rather than closing. The launcher takes the key itself while it has
//!   something to go back from (its `back` listener, `addPluginListener`);
//! - signing in to SpaceRing in the system browser, the answer coming back
//!   to `https://codeg.app/srn/callback` ([`CodegNative::authenticate`]):
//!   iOS's `ASWebAuthenticationSession` (sharing Safari's cookies), Android's
//!   Custom Tabs with a verified App Link; and Android's "Open by default"
//!   settings for when codeg.app links do not open the app
//!   ([`CodegNative::open_link_settings`]);
//! - the links the system opens the app with, which the app adds computers
//!   by ([`CodegNative::on_link`]): Android's App Links (`codeg.app/add`;
//!   the sign-in's answer stays with `authenticate`), and iOS's Universal
//!   Links that start a scene (those reaching a running scene come as
//!   `tauri::RunEvent::Opened`).
//! - push notifications: the system's permission ([`CodegNative::push_state`],
//!   [`CodegNative::request_push_permission`]), the phone's push address
//!   (the APNs device token, Firebase's installation ID) and its changes
//!   ([`CodegNative::on_push_token`]), the notifications tapped
//!   ([`CodegNative::on_push_open`]), and which computer is on screen
//!   ([`CodegNative::set_open_host`]: its notifications are not shown while
//!   it is, unless they wait for the person). The notifications themselves
//!   are decrypted and shown by the native side alone (iOS's notification
//!   service extension, Android's messaging service), from the keys the app
//!   keeps in the secure store.
//! - Android's local network permission ([`CodegNative::local_network`]; iOS
//!   asks by itself).
//!
//! The build script declares those links to the system: the app's
//! associated domains (iOS) and its activity's intent filters (Android);
//! and the app's push entitlements and keychain groups (iOS).

#![cfg(mobile)]

use std::path::Path;

use serde::{Deserialize, Serialize};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
use tauri::webview::PageLoadEvent;
use tauri::{Manager, Runtime};

pub use tauri::plugin::mobile::PluginInvokeError;

#[cfg(target_os = "android")]
const PLUGIN_IDENTIFIER: &str = "app.codeg.nativeshell";

#[cfg(target_os = "ios")]
tauri::ios_plugin_binding!(init_plugin_codeg_native);

pub struct CodegNative<R: Runtime>(PluginHandle<R>);

#[derive(Serialize)]
struct FileArgs<'a> {
    path: &'a str,
    name: &'a str,
    mime: &'a str,
}

#[derive(Deserialize)]
struct Done {
    done: bool,
}

#[derive(Serialize)]
struct ThemeArgs {
    dark: bool,
}

#[derive(Serialize)]
struct KeepAwakeArgs {
    on: bool,
}

#[derive(Serialize)]
struct UrlArgs<'a> {
    url: &'a str,
}

#[derive(Serialize)]
struct LinkHandlerArgs {
    handler: Channel,
}

/// What the native side sends the link handler.
#[derive(Deserialize)]
struct LinkEvent {
    url: String,
}

/// How a sign-in in the system browser ended.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum AuthResult {
    /// The browser came back to the callback address: the whole URL, which
    /// the caller checks.
    Callback { url: String },
    /// The person closed the browser, or came back to the app without an
    /// answer.
    Cancelled,
    /// Android does not open `codeg.app` links in this app (neither
    /// verified nor chosen in its settings): the answer could never come
    /// back, so the browser was not opened.
    LinksNotVerified,
}

#[derive(Serialize)]
struct HandlerArgs {
    handler: Channel,
}

#[derive(Serialize)]
struct OpenHostArgs<'a> {
    host: Option<&'a str>,
}

/// What the system says about this app's notifications.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushState {
    /// `granted`, `denied`, `prompt` (not asked yet) or `unsupported` (no
    /// push service: an Android phone without Google Play services).
    pub permission: String,
    /// `apns` or `fcm`.
    pub platform: String,
    /// The phone's push address once the system gave it: the APNs device
    /// token (hex) or Firebase's installation ID.
    #[serde(default)]
    pub token: Option<String>,
    /// APNs: `production` or `sandbox`, by how the app was signed.
    #[serde(default)]
    pub env: Option<String>,
}

/// A notification the person tapped: the computer (its record id) and the
/// conversation it was about.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushOpen {
    pub host: String,
    #[serde(default)]
    pub conversation_id: Option<i64>,
}

/// What the system's bars and cutouts cover, in CSS pixels.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
pub struct Insets {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

impl<R: Runtime> CodegNative<R> {
    /// The system's share sheet for the file at `path`. Whether the person
    /// shared it (Android cannot tell: `true` once the sheet is up).
    pub async fn share(
        &self,
        path: &Path,
        name: &str,
        mime: &str,
    ) -> Result<bool, PluginInvokeError> {
        self.file_command("share", path, name, mime).await
    }

    /// The system's dialog for saving the file at `path` where the person
    /// chooses. `false` when they cancelled.
    pub async fn save(
        &self,
        path: &Path,
        name: &str,
        mime: &str,
    ) -> Result<bool, PluginInvokeError> {
        self.file_command("save", path, name, mime).await
    }

    async fn file_command(
        &self,
        command: &str,
        path: &Path,
        name: &str,
        mime: &str,
    ) -> Result<bool, PluginInvokeError> {
        let path = path.to_string_lossy();
        let done: Done = self
            .0
            .run_mobile_plugin_async(
                command,
                FileArgs {
                    path: &path,
                    name,
                    mime,
                },
            )
            .await?;
        Ok(done.done)
    }

    /// Light status bar content on a dark page, dark on a light one.
    pub async fn set_theme(&self, dark: bool) -> Result<(), PluginInvokeError> {
        // Answers nothing worth reading.
        let _: serde::de::IgnoredAny = self
            .0
            .run_mobile_plugin_async("setTheme", ThemeArgs { dark })
            .await?;
        Ok(())
    }

    /// Keeps the screen on, or lets it go off by itself again.
    pub async fn set_keep_awake(&self, on: bool) -> Result<(), PluginInvokeError> {
        let _: serde::de::IgnoredAny = self
            .0
            .run_mobile_plugin_async("setKeepAwake", KeepAwakeArgs { on })
            .await?;
        Ok(())
    }

    pub async fn insets(&self) -> Result<Insets, PluginInvokeError> {
        self.0.run_mobile_plugin_async("insets", ()).await
    }

    /// Opens `url` (SpaceRing's authorization page) in the system browser
    /// and waits for it to come back to `https://codeg.app/srn/callback`.
    pub async fn authenticate(&self, url: &str) -> Result<AuthResult, PluginInvokeError> {
        self.0
            .run_mobile_plugin_async("authenticate", UrlArgs { url })
            .await
    }

    /// Android: the app's "Open by default" settings, where the person lets
    /// it open `codeg.app` links. Nothing on iOS.
    pub async fn open_link_settings(&self) -> Result<(), PluginInvokeError> {
        let _: serde::de::IgnoredAny = self
            .0
            .run_mobile_plugin_async("openLinkSettings", ())
            .await?;
        Ok(())
    }

    /// Hands `on_link` the links the system opens the app with that reach
    /// the plugin (see above) from now on, and one that came before (the
    /// app's launch's, kept until then). The caller checks what a link is:
    /// nothing here tells a pairing link from any other address.
    pub async fn on_link<F>(&self, on_link: F) -> Result<(), PluginInvokeError>
    where
        F: Fn(String) + Send + Sync + 'static,
    {
        let handler = Channel::new(move |body| {
            // The native side sends `{url}` only.
            if let InvokeResponseBody::Json(json) = body {
                if let Ok(event) = serde_json::from_str::<LinkEvent>(&json) {
                    on_link(event.url);
                }
            }
            Ok(())
        });
        let _: serde::de::IgnoredAny = self
            .0
            .run_mobile_plugin_async("setLinkHandler", LinkHandlerArgs { handler })
            .await?;
        Ok(())
    }
}

impl<R: Runtime> CodegNative<R> {
    /// The notification permission and the phone's push address as they
    /// are now.
    pub async fn push_state(&self) -> Result<PushState, PluginInvokeError> {
        self.0.run_mobile_plugin_async("pushState", ()).await
    }

    /// Asks the system's question about notifications (only when it was
    /// not asked yet), then [`Self::push_state`].
    pub async fn request_push_permission(&self) -> Result<PushState, PluginInvokeError> {
        self.0
            .run_mobile_plugin_async("requestPushPermission", ())
            .await
    }

    /// Calls `on_change` whenever the phone's push address changes, or the
    /// system gives one (it carries nothing: [`Self::push_state`] says
    /// what it is now).
    pub async fn on_push_token<F>(&self, on_change: F) -> Result<(), PluginInvokeError>
    where
        F: Fn() + Send + Sync + 'static,
    {
        let handler = Channel::new(move |_| {
            on_change();
            Ok(())
        });
        let _: serde::de::IgnoredAny = self
            .0
            .run_mobile_plugin_async("setPushTokenHandler", HandlerArgs { handler })
            .await?;
        Ok(())
    }

    /// Hands `on_open` the notifications the person taps from now on, and
    /// one tapped before (the one the app was started by, kept until then).
    pub async fn on_push_open<F>(&self, on_open: F) -> Result<(), PluginInvokeError>
    where
        F: Fn(PushOpen) + Send + Sync + 'static,
    {
        let handler = Channel::new(move |body| {
            if let InvokeResponseBody::Json(json) = body {
                if let Ok(open) = serde_json::from_str::<PushOpen>(&json) {
                    on_open(open);
                }
            }
            Ok(())
        });
        let _: serde::de::IgnoredAny = self
            .0
            .run_mobile_plugin_async("setPushOpenHandler", HandlerArgs { handler })
            .await?;
        Ok(())
    }

    /// The computer whose page is on screen (`None`: the launcher): its
    /// notifications that do not wait for the person are not shown while
    /// the app is in the foreground.
    pub async fn set_open_host(&self, host: Option<&str>) -> Result<(), PluginInvokeError> {
        let _: serde::de::IgnoredAny = self
            .0
            .run_mobile_plugin_async("setOpenHost", OpenHostArgs { host })
            .await?;
        Ok(())
    }
}

#[cfg(target_os = "android")]
#[derive(Serialize)]
struct LocalNetworkArgs {
    ask: bool,
}

#[cfg(target_os = "android")]
#[derive(Deserialize)]
struct LocalNetwork {
    allowed: bool,
}

#[cfg(target_os = "android")]
impl<R: Runtime> CodegNative<R> {
    /// Whether the app may reach devices on the local network, which Android
    /// 17 and later leave to the user; `ask` asks them first when it may not
    /// (the system stops showing the question after two refusals).
    pub async fn local_network(&self, ask: bool) -> Result<bool, PluginInvokeError> {
        let state: LocalNetwork = self
            .0
            .run_mobile_plugin_async("localNetwork", LocalNetworkArgs { ask })
            .await?;
        Ok(state.allowed)
    }
}

pub trait CodegNativeExt<R: Runtime> {
    fn codeg_native(&self) -> &CodegNative<R>;
}

impl<R: Runtime, T: Manager<R>> CodegNativeExt<R> for T {
    fn codeg_native(&self) -> &CodegNative<R> {
        self.state::<CodegNative<R>>().inner()
    }
}

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("codeg-native")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            let handle = api.register_android_plugin(PLUGIN_IDENTIFIER, "CodegNativePlugin")?;
            #[cfg(target_os = "ios")]
            let handle = api.register_ios_plugin(init_plugin_codeg_native)?;
            app.manage(CodegNative(handle));
            Ok(())
        })
        // The page that kept the screen on is gone (another computer, the
        // launcher, a reload), and cannot let it go any more.
        .on_page_load(|webview, payload| {
            if matches!(payload.event(), PageLoadEvent::Started) {
                let app = webview.app_handle().clone();
                tauri::async_runtime::spawn(async move {
                    let _ = app.codeg_native().set_keep_awake(false).await;
                });
            }
        })
        .build()
}
