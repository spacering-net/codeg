//! A push notification the person tapped: open its computer, and on it the
//! conversation it was about.
//!
//! The plugin hands the tap in (one that started the app is kept by the
//! plugin until the app listens, `crate::push::start`). When that
//! computer's page is on screen, the page is told at once
//! (`open-conversation` on its event stream). Otherwise the tap is kept
//! here and the launcher is brought up (or told, when on screen); the
//! launcher takes it ([`push_open_take`]) and opens the computer as a tap on
//! it would, and its page, once loaded, gets `open-conversation` from the
//! proxy (`codeg_mobile_core::proxy`, which keeps it until the page's
//! stream takes it).

use std::sync::Mutex;
use std::time::{Duration, Instant};

use codeg_mobile_core::proxy::NativeEvent;
use tauri::State;

use crate::state::MobileState;

/// A tap not taken by then is dropped: opening a computer the person no
/// longer expects would surprise them.
const OPEN_TTL: Duration = Duration::from_secs(10 * 60);

/// The launcher's nudge that a tap waits (no payload: [`push_open_take`]).
#[cfg(mobile)]
const OPEN_EVENT: &str = "push-open";

/// A tapped notification: the computer's record id, and the conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tap {
    pub host_id: String,
    pub conversation_id: Option<i64>,
}

/// The tap waiting for the launcher (the latest one).
#[derive(Default)]
pub(crate) struct Inbox(Mutex<Option<(Tap, Instant)>>);

impl Inbox {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<(Tap, Instant)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg_attr(not(mobile), allow(dead_code))]
    fn put(&self, tap: Tap) {
        *self.lock() = Some((tap, Instant::now()));
    }

    fn take(&self) -> Option<Tap> {
        let (tap, at) = self.lock().take()?;
        (at.elapsed() < OPEN_TTL).then_some(tap)
    }
}

/// Only an id the app gave a computer is taken (anything else is no tap of
/// a notification it showed).
#[cfg_attr(not(mobile), allow(dead_code))]
fn plausible_host_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The computer the waiting tap is for, if it is still listed; its page
/// opens the conversation once it loads. Each tap once.
#[tauri::command]
pub fn push_open_take(state: State<'_, MobileState>, inbox: State<'_, Inbox>) -> Option<String> {
    let tap = inbox.take()?;
    state.host(&tap.host_id).ok()?;
    if let Some(conversation_id) = tap.conversation_id {
        state.proxy().notify(NativeEvent::OpenConversation {
            host_id: tap.host_id.clone(),
            conversation_id,
        });
    }
    Some(tap.host_id)
}

/// A tap the plugin handed in.
#[cfg(mobile)]
pub(crate) fn receive(app: &tauri::AppHandle, host_id: String, conversation_id: Option<i64>) {
    use tauri::{Emitter, Manager};

    if !plausible_host_id(&host_id) {
        log::info!("ignored a tapped notification of no computer");
        return;
    }
    let conversation_id = conversation_id.filter(|id| *id > 0);
    let Some(state) = app.try_state::<MobileState>() else {
        return;
    };
    let state = state.inner().clone();
    let tap = Tap {
        host_id,
        conversation_id,
    };
    let app = app.clone();
    // Off the system's callback: asking the WebView for its address waits
    // for the event loop.
    tauri::async_runtime::spawn(async move {
        let on_screen = state.is_active(&tap.host_id) && !crate::native::launcher_on_screen(&app);
        if on_screen {
            if let Some(conversation_id) = tap.conversation_id {
                state.proxy().notify(NativeEvent::OpenConversation {
                    host_id: tap.host_id,
                    conversation_id,
                });
            }
            return;
        }
        let Some(inbox) = app.try_state::<Inbox>() else {
            return;
        };
        inbox.put(tap);
        if app.get_webview_window("main").is_none() {
            // Still starting: the launcher takes the tap when it starts.
            return;
        }
        if crate::native::launcher_on_screen(&app) {
            // A launcher still loading takes it when it starts instead.
            if let Err(err) = app.emit_to("main", OPEN_EVENT, ()) {
                log::warn!("could not tell the launcher about a tapped notification: {err}");
            }
        } else {
            // `from`: the launcher opens the tapped computer rather than the
            // one used last.
            let url = format!("{}?from=push", crate::LAUNCHER_URL);
            if let Err(err) = crate::state::navigate(&app, &url) {
                log::warn!(
                    "could not show the launcher for a notification: {}",
                    err.detail
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tap(host_id: &str) -> Tap {
        Tap {
            host_id: host_id.into(),
            conversation_id: Some(7),
        }
    }

    #[test]
    fn hands_out_the_latest_tap_once_while_fresh() {
        let inbox = Inbox::default();
        assert_eq!(inbox.take(), None);
        inbox.put(tap("a"));
        inbox.put(tap("b"));
        assert_eq!(inbox.take(), Some(tap("b")));
        assert_eq!(inbox.take(), None);
        let long_ago = Instant::now()
            .checked_sub(OPEN_TTL + Duration::from_secs(1))
            .unwrap();
        *inbox.lock() = Some((tap("old"), long_ago));
        assert_eq!(inbox.take(), None);
    }

    #[test]
    fn takes_only_the_ids_the_app_gives_computers() {
        assert!(plausible_host_id("0123456789abcdef"));
        for bad in ["", "../x", "a b", "a?b=c", &"a".repeat(65)] {
            assert!(!plausible_host_id(bad), "{bad}");
        }
    }
}
