//! What a computer's page may ask of the app (`/__codeg_native/v1/*` on its
//! own origin, answered by the proxy: `codeg_mobile_core::proxy::native`),
//! done with the phone's own pieces: the opener plugin, the haptics plugin
//! and the app's own plugin (`plugins/codeg-native`); the push switch with
//! `crate::push`.

use std::path::PathBuf;

#[cfg(target_os = "android")]
use codeg_mobile_core::proxy::Insets;
#[cfg(mobile)]
use codeg_mobile_core::proxy::{FileAction, Haptic, SharedFile};
use codeg_mobile_core::proxy::{HookFuture, NativeHooks, PushRefusal, PushSwitch};
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

pub(crate) struct Hooks {
    app: AppHandle,
    share_dir: Option<PathBuf>,
}

impl Hooks {
    pub(crate) fn new(app: &AppHandle) -> Self {
        let share_dir = app.path().app_cache_dir().ok().map(|dir| dir.join("share"));
        // What earlier launches shared: no share sheet is open any more.
        if let Some(dir) = &share_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
        Self {
            app: app.clone(),
            share_dir,
        }
    }
}

/// What this build offers the pages on top of the proxy's own.
fn features() -> Vec<&'static str> {
    let mut features = vec!["reconnect", "open-external"];
    if cfg!(mobile) {
        features.extend([
            "share-file",
            "save-file",
            "haptics",
            "theme",
            "push",
            // Declared to the system by this build (`Info.ios.plist`, the
            // plugin's `AndroidManifest.xml`).
            "microphone",
            "keep-awake",
        ]);
    }
    // iOS gives the page `env(safe-area-inset-*)`; Android's WebView, under
    // edge-to-edge bars, not always.
    if cfg!(target_os = "android") {
        features.push("insets");
    }
    features
}

impl NativeHooks for Hooks {
    fn open_switcher(&self, host_id: &str, removed: bool) {
        crate::state::show_launcher(&self.app, host_id, removed.then_some("revoked"));
    }

    fn reconnect(&self, host_id: &str) -> HookFuture<()> {
        let state = self.app.state::<crate::state::MobileState>().inner().clone();
        let host_id = host_id.to_string();
        Box::pin(async move { state.reroute(&host_id).await })
    }

    fn page_ready(&self, host_id: &str) {
        let state = self.app.state::<crate::state::MobileState>();
        if let Err(err) = state.with_hosts(|hosts| hosts.confirm_opened(host_id)) {
            log::warn!("could not note that {host_id}'s page loaded: {err}");
        }
    }

    fn features(&self) -> Vec<&'static str> {
        features()
    }

    fn open_external(&self, url: &url::Url) {
        open_outside(&self.app, url.as_str());
    }

    fn share_dir(&self) -> Option<PathBuf> {
        self.share_dir.clone()
    }

    #[cfg(mobile)]
    fn share_file(&self, action: FileAction, file: SharedFile) -> HookFuture<Result<bool, String>> {
        use tauri_plugin_codeg_native::CodegNativeExt;
        let app = self.app.clone();
        Box::pin(async move {
            let plugin = app.codeg_native();
            let done = match action {
                FileAction::Share => plugin.share(&file.path, &file.name, &file.mime).await,
                FileAction::Save => plugin.save(&file.path, &file.name, &file.mime).await,
            };
            done.map_err(|err| err.to_string())
        })
    }

    #[cfg(mobile)]
    fn haptic(&self, kind: Haptic) {
        use tauri_plugin_haptics::{HapticsExt, ImpactFeedbackStyle, NotificationFeedbackType};
        let app = self.app.clone();
        // The plugin call waits for the phone's answer.
        tauri::async_runtime::spawn_blocking(move || {
            let haptics = app.haptics();
            let played = match kind {
                Haptic::Light => haptics.impact_feedback(ImpactFeedbackStyle::Light),
                Haptic::Success => haptics.notification_feedback(NotificationFeedbackType::Success),
                Haptic::Warning => haptics.notification_feedback(NotificationFeedbackType::Warning),
            };
            if let Err(err) = played {
                log::debug!("no haptic: {err}");
            }
        });
    }

    #[cfg(mobile)]
    fn set_theme(&self, dark: bool) {
        use tauri_plugin_codeg_native::CodegNativeExt;
        let app = self.app.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(err) = app.codeg_native().set_theme(dark).await {
                log::warn!("could not style the status bar: {err}");
            }
        });
    }

    #[cfg(mobile)]
    fn keep_awake(&self, on: bool) -> HookFuture<()> {
        use tauri_plugin_codeg_native::CodegNativeExt;
        let app = self.app.clone();
        Box::pin(async move {
            if let Err(err) = app.codeg_native().set_keep_awake(on).await {
                log::warn!("could not keep the screen on (or let it go): {err}");
            }
        })
    }

    fn push_state(&self, host_id: &str) -> HookFuture<Option<PushSwitch>> {
        let app = self.app.clone();
        let host_id = host_id.to_string();
        Box::pin(async move { crate::push::switch(&app, &host_id).await })
    }

    fn set_push(
        &self,
        host_id: &str,
        enabled: bool,
    ) -> HookFuture<Result<serde_json::Value, PushRefusal>> {
        let app = self.app.clone();
        let host_id = host_id.to_string();
        Box::pin(async move { crate::push::set_switch(&app, &host_id, enabled).await })
    }

    #[cfg(target_os = "android")]
    fn insets(&self) -> HookFuture<Option<Insets>> {
        use tauri_plugin_codeg_native::CodegNativeExt;
        let app = self.app.clone();
        Box::pin(async move {
            match app.codeg_native().insets().await {
                Ok(insets) => Some(Insets {
                    top: insets.top,
                    right: insets.right,
                    bottom: insets.bottom,
                    left: insets.left,
                }),
                Err(err) => {
                    log::warn!("could not read the system bars' insets: {err}");
                    None
                }
            }
        })
    }
}

/// How long removing a computer waits for the WebView to load the page that
/// clears the computer's storage.
const FORGET_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The last step of removing a computer: the WebView visits the page of its
/// listener that clears what its pages kept (`page`,
/// [`codeg_mobile_core::proxy::Proxy::forget_page`]) and comes back to the
/// launcher; then the listener stops. Only from the launcher: the person
/// may have opened another computer meanwhile.
pub(crate) async fn clear_page_storage(
    app: &AppHandle,
    proxy: &codeg_mobile_core::proxy::Proxy,
    host_id: &str,
    page: Option<codeg_mobile_core::proxy::ForgetPage>,
) {
    if let Some(page) = page.filter(|_| launcher_on_screen(app)) {
        match crate::state::navigate(app, &page.url) {
            Ok(()) => {
                if tokio::time::timeout(FORGET_WAIT, page.served)
                    .await
                    .is_err()
                {
                    log::warn!("the WebView did not clear {host_id}'s storage in time");
                }
            }
            Err(err) => log::warn!("could not clear {host_id}'s storage: {}", err.detail),
        }
    }
    proxy.stop(host_id);
}

pub(crate) fn launcher_on_screen(app: &AppHandle) -> bool {
    app.get_webview_window("main")
        .and_then(|window| window.url().ok())
        .is_some_and(|url| crate::is_launcher(&url))
}

/// Opens `url` in the system's browser (or mail app, dialer). Not a link
/// the system would hand straight back to this app (a pairing link, the
/// sign-in's answer): a computer's page must not start those by itself.
pub(crate) fn open_outside(app: &AppHandle, url: &str) {
    if url::Url::parse(url).is_ok_and(|url| crate::app_link::claimed_by_app(&url)) {
        log::warn!("did not open a link that would come back into the app");
        return;
    }
    let app = app.clone();
    let url = url.to_string();
    tauri::async_runtime::spawn(async move {
        if let Err(err) = app.opener().open_url(&url, None::<&str>) {
            log::warn!("could not open {url}: {err}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_only_what_this_build_can_do() {
        let offered = features();
        assert!(offered.contains(&"open-external"));
        assert_eq!(offered.contains(&"share-file"), cfg!(mobile));
        assert_eq!(offered.contains(&"push"), cfg!(mobile));
        assert_eq!(offered.contains(&"microphone"), cfg!(mobile));
        assert_eq!(offered.contains(&"keep-awake"), cfg!(mobile));
        assert_eq!(offered.contains(&"insets"), cfg!(target_os = "android"));
        for feature in &offered {
            assert!(
                !codeg_mobile_core::proxy::FEATURES.contains(feature),
                "{feature} is the proxy's own"
            );
        }
    }
}
