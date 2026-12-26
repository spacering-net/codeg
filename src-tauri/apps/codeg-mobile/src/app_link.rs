//! Pairing links the system opens the app with: a computer's "Add device"
//! code scanned with the phone's own camera app, or such a link tapped in
//! another app (iOS Universal Links, Android App Links).
//!
//! The app claims (`gen/apple/…/codeg-mobile_iOS.entitlements`,
//! `gen/android/…/AndroidManifest.xml`, both kept by the build script of
//! `plugins/codeg-native`):
//!
//! - `https://codeg.app/add#d=…`, a direct-access invitation, or the
//!   pairing link of a relay under any domain, handed over by the button on
//!   the relay's page (iOS and Android);
//! - `https://<hostId>.<region>.relay.codeg.app/#pair=…`, a relay pairing
//!   link (iOS only: an Android App Link cannot tell by the fragment, and
//!   would take every visit of the relay's page away from the browser).
//!
//! A link received is kept here and the launcher takes it
//! ([`app_link_take`]), then adds the computer exactly as it adds a scanned
//! code. The launcher is brought up first when a computer's page is on
//! screen. Only the system hands links in (`RunEvent::Opened` on iOS, the
//! plugin's link handler for the rest): a computer's page has no IPC, and
//! the app does not open its own links for it ([`claimed_by_app`]).

use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::State;

/// A link not taken by then is dropped: the codes it carries have expired
/// long before, and adding a computer the person no longer expects would
/// surprise them.
const LINK_TTL: Duration = Duration::from_secs(10 * 60);

/// The same link again within this is the same opening, handed in twice
/// (iOS has two ways in: `RunEvent::Opened` and the plugin): adding twice
/// would spend a one-time pairing code on the first attempt it cancels.
const REPEAT_WINDOW: Duration = Duration::from_secs(2);

/// The launcher's nudge that a link waits (no payload: the link is only
/// handed out by [`app_link_take`]).
#[cfg(mobile)]
const LINK_EVENT: &str = "app-link";

/// The host of the direct invitations' links.
const CODEG_HOST: &str = "codeg.app";
/// The relay nodes' domain: `<hostId>.<region>.relay.codeg.app`.
const RELAY_DOMAIN: &str = ".relay.codeg.app";

/// The link waiting for the launcher (the latest one), and the last one
/// received.
#[derive(Default)]
pub(crate) struct Inbox(Mutex<Links>);

#[derive(Default)]
struct Links {
    waiting: Option<(String, Instant)>,
    last: Option<(String, Instant)>,
}

impl Inbox {
    fn lock(&self) -> std::sync::MutexGuard<'_, Links> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keeps `link` for the launcher; `false` when it repeats the last one.
    #[cfg_attr(not(mobile), allow(dead_code))]
    fn put(&self, link: String) -> bool {
        let mut links = self.lock();
        let repeated = links
            .last
            .as_ref()
            .is_some_and(|(last, at)| *last == link && at.elapsed() < REPEAT_WINDOW);
        if repeated {
            return false;
        }
        let now = Instant::now();
        links.last = Some((link.clone(), now));
        links.waiting = Some((link, now));
        true
    }

    fn take(&self) -> Option<String> {
        let (link, at) = self.lock().waiting.take()?;
        (at.elapsed() < LINK_TTL).then_some(link)
    }
}

/// `text` when it is a link the app adds computers by, with the shape the
/// app claims (anything else the system hands in is ignored). Its content
/// is read by the add flow, which says what is wrong with a damaged one.
#[cfg_attr(not(mobile), allow(dead_code))]
pub(crate) fn pairing_link(text: &str) -> Option<String> {
    let url = url::Url::parse(text.trim()).ok()?;
    is_pairing_link(&url).then(|| text.trim().to_string())
}

fn is_pairing_link(url: &url::Url) -> bool {
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let fragment = url.fragment().unwrap_or_default();
    if host == CODEG_HOST {
        return url.path() == "/add" && fragment.starts_with("d=");
    }
    is_relay_node_subdomain(host) && url.path() == "/" && fragment.starts_with("pair=")
}

/// `<hostId>.<region>.relay.codeg.app`: two labels before the domain.
fn is_relay_node_subdomain(host: &str) -> bool {
    let Some(labels) = host.strip_suffix(RELAY_DOMAIN) else {
        return false;
    };
    let labels: Vec<&str> = labels.split('.').collect();
    labels.len() == 2 && labels.iter().all(|label| !label.is_empty())
}

/// Whether the system would hand `url` back to this app (its pairing links,
/// and `codeg.app`'s addresses it claims). The app never opens such a link
/// "outside" for a computer's page: it would come straight back in, and the
/// page must not start adding a computer, or answer a sign-in, by itself.
pub(crate) fn claimed_by_app(url: &url::Url) -> bool {
    if is_pairing_link(url) {
        return true;
    }
    url.host_str() == Some(CODEG_HOST) && matches!(url.path(), "/add" | "/srn/callback")
}

/// The pairing link waiting for the launcher, if any (each link once).
#[tauri::command]
pub fn app_link_take(inbox: State<'_, Inbox>) -> Option<String> {
    inbox.take()
}

/// A link the system opened the app with: kept for the launcher, which is
/// told (when on screen) or brought up (over a computer's page).
#[cfg(mobile)]
pub(crate) fn receive(app: &tauri::AppHandle, text: &str) {
    use tauri::{Emitter, Manager};

    // Never logged: the link carries the computer's pairing secret.
    let Some(link) = pairing_link(text) else {
        log::info!("ignored a link that adds no computer");
        return;
    };
    let Some(inbox) = app.try_state::<Inbox>() else {
        return;
    };
    if !inbox.put(link) {
        return;
    }
    let app = app.clone();
    // Off the system's callback: asking the WebView for its address waits
    // for the event loop.
    tauri::async_runtime::spawn(async move {
        if app.get_webview_window("main").is_none() {
            // Still starting: the launcher takes the link when it starts.
            return;
        }
        if crate::native::launcher_on_screen(&app) {
            // A launcher still loading takes it when it starts instead.
            if let Err(err) = app.emit_to("main", LINK_EVENT, ()) {
                log::warn!("could not tell the launcher about a link: {err}");
            }
        } else {
            // `from`: the launcher adds the computer rather than opening
            // the one used last.
            let url = format!("{}?from=link", crate::LAUNCHER_URL);
            if let Err(err) = crate::state::navigate(&app, &url) {
                log::warn!("could not show the launcher for a link: {}", err.detail);
            }
        }
    });
}

/// Asks the app's plugin for the links Android hands the app, and those iOS
/// hands a scene starting up (the rest of iOS's come as `RunEvent::Opened`).
#[cfg(mobile)]
pub(crate) fn listen(app: &tauri::AppHandle) {
    use tauri_plugin_codeg_native::CodegNativeExt;

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let receiver = app.clone();
        let listening = app
            .codeg_native()
            .on_link(move |url| receive(&receiver, &url))
            .await;
        if let Err(err) = listening {
            log::warn!("links opening the app will not be received: {err}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_links_the_app_claims() {
        for link in [
            "https://codeg.app/add#d=eyJ2IjoxfQ",
            "https://abc123.kr.relay.codeg.app/?hl=zh-CN#pair=eyJ2IjoxfQ",
            "https://abc123.us.relay.codeg.app/#pair=x",
            " https://codeg.app/add?x=1#d=y ",
        ] {
            assert_eq!(pairing_link(link).as_deref(), Some(link.trim()), "{link}");
        }
    }

    #[test]
    fn ignores_every_other_link() {
        for link in [
            "https://codeg.app/add",
            "https://codeg.app/add#",
            "https://codeg.app/add#pair=x",
            "https://codeg.app/srn/callback#code=x",
            "https://codeg.app/#d=x",
            "https://codeg.app/add/#d=x",
            "http://codeg.app/add#d=x",
            "https://codeg.app:8443/add#d=x",
            "https://user@codeg.app/add#d=x",
            "https://evil.example/add#d=x",
            "https://codeg.app.evil.example/add#d=x",
            "https://kr.relay.codeg.app/#pair=x",
            "https://a.b.kr.relay.codeg.app/#pair=x",
            "https://abc.kr.relay.codeg.app/x#pair=x",
            "https://abc.kr.relay.codeg.app/#d=x",
            "https://abc.kr.relay.codeg.app.evil.example/#pair=x",
            "https://abc.kr.evilrelay.codeg.app/#pair=x",
            "codeg://add#d=x",
            "not a link",
            "",
        ] {
            assert_eq!(pairing_link(link), None, "{link}");
        }
    }

    #[test]
    fn knows_what_would_come_back_into_the_app() {
        let claimed = |text: &str| claimed_by_app(&url::Url::parse(text).unwrap());
        assert!(claimed("https://codeg.app/add#d=x"));
        assert!(claimed("https://codeg.app/add"));
        assert!(claimed("https://codeg.app/srn/callback?code=x"));
        assert!(claimed("https://abc.jp.relay.codeg.app/#pair=x"));
        assert!(!claimed("https://codeg.app/"));
        assert!(!claimed("https://docs.codeg.app/add"));
        // The relay's page itself, in the browser.
        assert!(!claimed("https://abc.jp.relay.codeg.app/"));
        assert!(!claimed("https://github.com/spacering-net/codeg"));
    }

    fn ago(elapsed: Duration) -> Instant {
        Instant::now().checked_sub(elapsed).unwrap()
    }

    #[test]
    fn hands_out_a_link_once_while_fresh() {
        let inbox = Inbox::default();
        assert_eq!(inbox.take(), None);
        assert!(inbox.put("a".into()));
        assert!(inbox.put("b".into()));
        assert_eq!(inbox.take().as_deref(), Some("b"));
        assert_eq!(inbox.take(), None);
        inbox.lock().waiting = Some(("old".into(), ago(LINK_TTL + Duration::from_secs(1))));
        assert_eq!(inbox.take(), None);
    }

    #[test]
    fn takes_one_opening_handed_in_twice_once() {
        let inbox = Inbox::default();
        assert!(inbox.put("a".into()));
        assert!(!inbox.put("a".into()));
        assert_eq!(inbox.take().as_deref(), Some("a"));
        assert!(!inbox.put("a".into()));
        assert_eq!(inbox.take(), None);
        // The same code scanned again later is a new attempt.
        inbox.lock().last = Some(("a".into(), ago(REPEAT_WINDOW)));
        assert!(inbox.put("a".into()));
        assert_eq!(inbox.take().as_deref(), Some("a"));
    }
}
