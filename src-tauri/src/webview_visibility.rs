//! Tell WebView2 when a window has left the screen on Windows.
//!
//! # Why this exists
//!
//! wry 0.57 handles `WM_SIZE` only while `wparam != SIZE_MINIMIZED`
//! (`wry/src/webview2/mod.rs:1297`) and touches
//! `ICoreWebView2Controller::SetIsVisible` only when a webview is created and
//! from `Webview::set_visible`. Neither a minimised window nor one hidden to
//! the tray takes either path, so WebView2 goes on believing it is on screen:
//! `document.visibilityState` stays `"visible"` and Chromium keeps rendering
//! and running timers behind a window nobody can see. Everything the frontend
//! hangs off visibility then never pauses — `useDocumentVisible`
//! (`src/lib/document-visibility.ts`) keeps transcript rendering and the live
//! elapsed timers going, the `animation-play-state` rules in
//! `src/app/globals.css` never fire, and the bot face's blink/glance timer and
//! requestAnimationFrame loop (`src/components/personal-agent/bot-face-motion.ts`)
//! keep ticking.
//!
//! Microsoft's hosting guidance is that the host calls `SetIsVisible(false)`
//! when it minimises or hides the window; that call is what lets the engine
//! stop producing frames and throttle the page. This module is that call, per
//! window.
//!
//! It is a workaround for wry, not a codeg feature: reporting it upstream is
//! out of scope for this change, and the whole module should go if the wry we
//! build against ever tracks minimise/hide itself.
//!
//! # What it deliberately does not do
//!
//! * It never shows, hides, minimises or resizes anything — only the
//!   webview's `IsVisible` flag is set. wry's own `set_visible` (which also
//!   shows or hides the webview's HWND) therefore never fights with it.
//! * It leaves browser surfaces alone, both kinds: an embedded tab's child
//!   webview has its own controller, built through wry directly
//!   (`browser::surface_child`), and an owned tab's window is built and shown
//!   by `browser::surface_window` rather than through `post_window_setup`, so
//!   it is never followed here.
//! * Each window is tracked under its own label. Minimising the workspace must
//!   not stop a second workspace window from drawing.
//!
//! # When the answer is recomputed
//!
//! `WindowEvent::Resized` covers a minimise — tao forwards
//! `WM_SIZE(SIZE_MINIMIZED)` as a zero-size resize — and the restore after it.
//! tauri has no shown/hidden window event, and the tray's hide/show sends no
//! resize at all, so the paths that hide or show a window (the close-to-tray
//! handlers and `commands::windows::show_and_focus_window`) call [`sync`]
//! themselves.

use tauri::WebviewWindow;

/// Whether a window's WebView2 should be told that it is visible.
///
/// Only a window that is both shown and not minimised is on screen. Both are
/// asked of the window rather than inferred from whatever action got us here:
/// they change independently, and tauri reports neither as an event of its
/// own.
// Only `tracked` (Windows) and the tests below call this, so on every other
// target the lib sees it as unused — and CI builds with `-D warnings`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn webview_should_be_visible(shown: bool, minimised: bool) -> bool {
    shown && !minimised
}

/// Follow one window's shown/minimised state and mirror it into WebView2.
///
/// Called once per window from `commands::windows::post_window_setup`.
/// Idempotent, because that also runs on a window that is only being brought
/// back to the front: a window already followed is left alone. A no-op away
/// from Windows, where the platform webview looks after this itself.
pub(crate) fn watch(window: &WebviewWindow) {
    #[cfg(target_os = "windows")]
    tracked::watch(window);
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

/// Re-read a window's state, and tell its WebView2 only if the answer changed.
///
/// For the show/hide paths tauri reports no event for (see the module docs).
/// Cheap to call when nothing changed: it costs one lock and no webview call.
/// A no-op away from Windows.
pub(crate) fn sync(window: &WebviewWindow) {
    #[cfg(target_os = "windows")]
    tracked::sync(window);
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

#[cfg(target_os = "windows")]
mod tracked {
    use std::collections::{HashMap, HashSet};
    use std::sync::{LazyLock, Mutex};

    use tauri::{WebviewWindow, WindowEvent};

    use super::webview_should_be_visible;

    /// The windows being followed, and the value last handed to each one's
    /// WebView2, both keyed by window label.
    ///
    /// The remembered value is what keeps a drag-resize (one `Resized` per
    /// frame) from queueing a `with_webview` message per frame: only a change
    /// is dispatched.
    #[derive(Default)]
    struct Followed {
        watched: HashSet<String>,
        told: HashMap<String, bool>,
    }

    static FOLLOWED: LazyLock<Mutex<Followed>> = LazyLock::new(Default::default);

    pub(super) fn watch(window: &WebviewWindow) {
        let label = window.label().to_string();
        {
            let Ok(mut followed) = FOLLOWED.lock() else {
                return;
            };
            if !followed.watched.insert(label.clone()) {
                return;
            }
        }

        let window_for_events = window.clone();
        window.on_window_event(move |event| match event {
            // A minimise reaches tauri as `WM_SIZE(SIZE_MINIMIZED)`, i.e. a
            // zero-size `Resized`, and the restore as the `Resized` after it.
            // Asking the window instead of reading the size keeps an
            // incidentally zero-sized window from being mistaken for one.
            WindowEvent::Resized(_) => sync(&window_for_events),
            // Second chance for a show that did not go through
            // `show_and_focus_window` (the window-state plugin's restore, a
            // page's own `show()`): the window takes focus when it comes back,
            // and a focus change that did not change the answer costs a lock.
            WindowEvent::Focused(true) => sync(&window_for_events),
            // The label is free to be reused by a window built later.
            WindowEvent::Destroyed => forget(&label),
            _ => {}
        });

        // tauri hands the window's `visible` to tao, not to wry, which creates
        // every webview visible — so a window built hidden has to be corrected
        // here rather than by its creation.
        sync(window);
    }

    pub(super) fn sync(window: &WebviewWindow) {
        let label = window.label();
        // Keep the webview visible when the window cannot answer: a wrong
        // `true` only costs frames, a wrong `false` would leave the page
        // blank.
        let shown = window.is_visible().unwrap_or(true);
        let minimised = window.is_minimized().unwrap_or(false);
        let visible = webview_should_be_visible(shown, minimised);

        {
            let Ok(mut followed) = FOLLOWED.lock() else {
                return;
            };
            if followed.told.get(label) == Some(&visible) {
                return;
            }
            followed.told.insert(label.to_string(), visible);
        }

        tracing::debug!(
            "[window] {label}: webview visibility -> {visible} (shown {shown}, minimised {minimised})"
        );

        let told = label.to_string();
        let asked = window.with_webview(move |platform| {
            // SAFETY: `with_webview` hands over this window's live WebView2
            // controller on the UI thread, where its COM methods belong.
            if let Err(err) = unsafe { platform.controller().SetIsVisible(visible) } {
                // WebView2 did not take it, so it was never told: the next
                // sync must try again rather than find the answer recorded.
                untell(&told, visible);
                tracing::warn!(
                    "[window] {told}: cannot set its webview's visibility to {visible}: {err}"
                );
            }
        });
        if let Err(err) = asked {
            // The window or its webview went away between the check and the
            // message. Forget the answer, so a window built later under this
            // label starts from a clean slate.
            forget(label);
            tracing::warn!("[window] {label}: cannot reach its webview to set visibility: {err}");
        }
    }

    /// Drop a recorded answer that never reached WebView2 — unless a later
    /// sync has already recorded a different one, which stands.
    fn untell(label: &str, visible: bool) {
        let Ok(mut followed) = FOLLOWED.lock() else {
            return;
        };
        if followed.told.get(label) == Some(&visible) {
            followed.told.remove(label);
        }
    }

    fn forget(label: &str) {
        let Ok(mut followed) = FOLLOWED.lock() else {
            return;
        };
        followed.watched.remove(label);
        followed.told.remove(label);
    }
}

#[cfg(test)]
mod tests {
    use super::webview_should_be_visible;

    #[test]
    fn webview_visible_follows_shown_and_minimised() {
        assert!(webview_should_be_visible(true, false));
        assert!(!webview_should_be_visible(true, true));
        assert!(!webview_should_be_visible(false, false));
        assert!(!webview_should_be_visible(false, true));
    }
}
