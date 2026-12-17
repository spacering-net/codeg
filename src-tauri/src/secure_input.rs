//! Guard against macOS `WKWebView` leaking Carbon Secure Event Input and
//! Roman-only input-source restrictions (`EnableSecureEventInput` /
//! `NSTextInputContext.allowedInputSourceLocales`).
//!
//! # Why this exists
//!
//! On macOS, `WebKit::WebViewImpl::updateSecureInputState()` calls Carbon's
//! process-refcounted `EnableSecureEventInput()` and sets
//! `[inputContext setAllowedInputSourceLocales:@[NSAllRomanInputSourcesLocaleIdentifier]]`
//! whenever a focused `WKWebView` inside the key window reports
//! `editorState().isInPasswordField == true`.
//!
//! Several lifecycle paths in WebKit leave that state stranded:
//!
//! * `WebViewImpl::viewDidHide()` and `WebViewImpl::viewWillMoveToWindow(nil)`
//!   do not call `resetSecureInputState()` (`~WebViewImpl()` only checks
//!   `ASSERT(!m_inSecureInputState)` in debug builds). Removing an embedded
//!   browser child `WKWebView` (`browser::surface_child`; wry's drop calls
//!   `removeFromSuperview`) while a password field holds focus leaks a `+1`
//!   on the process's Carbon secure event input count for the rest of the
//!   app's lifetime — reproduced with a standalone AppKit probe. (Hiding the
//!   view did not leak there: AppKit moves first responder off a hidden view,
//!   which runs `resignFirstResponder()`. It is guarded anyway.)
//! * Neither `WebViewImpl::resetSecureInputState()` nor the inactive early
//!   return in `updateSecureInputState()` resets `allowedInputSourceLocales`
//!   back to `nil`, which can leave macOS Text Services Manager locked to
//!   ASCII/Roman layouts (preventing CJK IME switching).
//!
//! Window hide (`orderOut:`) and close are covered by WebKit itself
//! (`windowDidResignKey` / `windowWillClose`); resigning first responder on
//! those paths below is defensive.
//!
//! Once a process leaks `EnableSecureEventInput()`, macOS keeps
//! `kCGSSessionSecureInputPID` pinned to that process, breaking CJK input
//! methods and system-wide keyboard event taps until the app quits.
//!
//! # What this module does
//!
//! 1. **Resign first responder before hiding or closing**: Before a child
//!    browser `WKWebView` is hidden/removed or a Tauri window is hidden/closed,
//!    explicitly clear `firstResponder` (via `-[NSWindow makeFirstResponder:nil]`)
//!    so WebKit runs `WebViewImpl::resignFirstResponder()` →
//!    `resetSecureInputState()` synchronously while the window and view are
//!    still attached, and clear `allowedInputSourceLocales` on the view's
//!    `NSTextInputContext`.
//! 2. **Drain leaked Carbon counts when no window is key**:
//!    `DisableSecureEventInput()` decrements only the calling process's own
//!    reference count (`CarbonEventsCore.h`: "If your application crashes,
//!    secure event input will automatically be disabled if no other
//!    application has enabled it"). The header does not document the status at
//!    a zero count; observed on current macOS it returns `paramErr` (`-50`)
//!    without going negative (a later `EnableSecureEventInput()` still turns
//!    secure input on), which is what ends the drain loop.
//!    After a window loses focus, is hidden/destroyed, or the application
//!    resigns active (`NSApplicationDidResignActiveNotification`), once
//!    `NSApp` is inactive or has no key window, no `WKWebView` in this process
//!    can legitimately hold secure input; any remaining process-local hold is
//!    drained back to `0`.

#[cfg(target_os = "macos")]
use objc2_app_kit::NSView;
#[cfg(target_os = "macos")]
use tauri::Manager;
use tauri::{AppHandle, WebviewWindow, Window, WindowEvent};

/// Carbon `noErr` return value from `DisableSecureEventInput()`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const CARBON_NO_ERR: i32 = 0;

/// Upper bound on consecutive `DisableSecureEventInput()` calls in one drain,
/// preventing an infinite loop if the OS ever stopped returning `paramErr`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MAX_DRAIN_CALLS: usize = 64;

/// Whether it is safe to drain process-owned Carbon secure event input holds.
///
/// WebKit's `WebViewImpl::updateSecureInputState()` only enables secure event
/// input while a `WKWebView` is first responder inside a key window of the
/// active application. Whenever the application is inactive or owns no key
/// window, any remaining hold owned by this process is provably leaked.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn should_drain_secure_input(app_active: bool, has_key_window: bool) -> bool {
    !app_active || !has_key_window
}

/// Repeatedly call `disable` while it reports `CARBON_NO_ERR` (`0`), stopping
/// immediately on the first non-zero status (e.g. Carbon `paramErr = -50`,
/// which indicates this process's own secure-input refcount is already `0`) or
/// at [`MAX_DRAIN_CALLS`]. Returns the number of holds released.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn drain_with(mut disable: impl FnMut() -> i32) -> usize {
    let mut drained = 0;
    while drained < MAX_DRAIN_CALLS && disable() == CARBON_NO_ERR {
        drained += 1;
    }
    drained
}

/// Install the process-wide `NSApplicationDidResignActiveNotification` observer
/// on macOS. Call once from Tauri's `setup` hook on the main thread.
pub(crate) fn install_app_observer(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    imp::install_app_observer(app);
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

/// Handle window lifecycle events from Tauri's global `on_window_event`.
///
/// `CloseRequested` is intentionally not stripped here because `main` can
/// intercept close via `api.prevent_close()` (e.g. to show the in-window
/// `CloseRequestDialog`); callers invoke [`release_window_focus`] only on
/// paths that actually close or hide the window.
pub(crate) fn on_window_event(window: &Window, event: &WindowEvent) {
    #[cfg(target_os = "macos")]
    if matches!(event, WindowEvent::Focused(false) | WindowEvent::Destroyed) {
        imp::schedule_drain_if_no_key_window(window.app_handle());
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, event);
    }
}

/// Resign first responder on `window` before hiding (`orderOut:`) or closing
/// it so any hosted `WKWebView` runs `resignFirstResponder()` cleanly.
pub(crate) fn release_window_focus(window: &Window) {
    #[cfg(target_os = "macos")]
    imp::release_window_focus(window);
    #[cfg(not(target_os = "macos"))]
    let _ = window;
}

/// Same as [`release_window_focus`], for callers holding a `WebviewWindow`.
pub(crate) fn release_webview_window_focus(window: &WebviewWindow) {
    #[cfg(target_os = "macos")]
    imp::release_webview_window_focus(window);
    #[cfg(not(target_os = "macos"))]
    let _ = window;
}

/// Restore the window's host `WKWebView` as `firstResponder` after showing a
/// previously hidden window, only when no `NSView` currently holds focus (for
/// example after [`release_window_focus`] called `makeFirstResponder(None)`
/// prior to `window.hide()`).
///
/// `WebviewWindow::set_focus()` only calls `makeKeyAndOrderFront:` on macOS
/// and does not restore `firstResponder` to the `WKWebView`; leaving it on
/// `NSWindow` would drop keyboard shortcuts and input until the user clicks.
pub(crate) fn restore_webview_focus_if_empty(window: &WebviewWindow) {
    #[cfg(target_os = "macos")]
    imp::restore_webview_focus_if_empty(window);
    #[cfg(not(target_os = "macos"))]
    let _ = window;
}

/// Run a main-thread check that drains any leaked Carbon secure-input count
/// once no window of this app is key (inline when already on the main thread).
pub(crate) fn schedule_drain_if_no_key_window(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    imp::schedule_drain_if_no_key_window(app);
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

/// Main thread only (macOS): if `view` or any descendant is its window's
/// `firstResponder`, resign first responder via `makeFirstResponder(None)` and
/// clear `allowedInputSourceLocales` on `view`'s `NSTextInputContext`.
#[cfg(target_os = "macos")]
pub(crate) fn release_view_focus(view: &NSView) {
    imp::release_view_focus(view);
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::RefCell;
    use std::ffi::c_void;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send, sel, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSView, NSWindow};
    use objc2_foundation::NSString;
    use tauri::{AppHandle, Manager, WebviewWindow, Window};

    use super::{drain_with, should_drain_secure_input};

    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn DisableSecureEventInput() -> i32;
    }

    thread_local! {
        static RESIGN_ACTIVE_OBSERVER: RefCell<Option<Retained<AnyObject>>> =
            const { RefCell::new(None) };
    }

    pub(super) fn install_app_observer(app: &AppHandle) {
        let Some(_mtm) = MainThreadMarker::new() else {
            return;
        };
        RESIGN_ACTIVE_OBSERVER.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.is_some() {
                return;
            }
            let app = app.clone();
            let block = RcBlock::new(move |_note: *mut AnyObject| {
                // Runs inline (this block is on the main thread). With the
                // app inactive no WebKit view may hold secure input; if one
                // has not let go yet, its own `DisableSecureEventInput()`
                // later just returns `paramErr`.
                schedule_drain_if_no_key_window(&app);
            });
            let name = NSString::from_str("NSApplicationDidResignActiveNotification");
            let nil: *const AnyObject = std::ptr::null();
            // SAFETY: main thread, valid NSString and block; the observer token
            // stays retained for the process lifetime in RESIGN_ACTIVE_OBSERVER.
            let observer: Option<Retained<AnyObject>> = unsafe {
                let center: *mut AnyObject = msg_send![class!(NSNotificationCenter), defaultCenter];
                if center.is_null() {
                    None
                } else {
                    let raw: *mut AnyObject = msg_send![
                        center,
                        addObserverForName: &*name,
                        object: nil,
                        queue: nil,
                        usingBlock: &*block
                    ];
                    Retained::retain(raw)
                }
            };
            *slot = observer;
        });
    }

    pub(super) fn release_window_focus(window: &Window) {
        if MainThreadMarker::new().is_some() {
            if let Ok(ptr) = window.ns_window() {
                release_ns_window_focus(ptr);
            }
            return;
        }
        let app = window.app_handle().clone();
        let window = window.clone();
        let _ = app.run_on_main_thread(move || {
            if let Ok(ptr) = window.ns_window() {
                release_ns_window_focus(ptr);
            }
        });
    }

    pub(super) fn release_webview_window_focus(window: &WebviewWindow) {
        if MainThreadMarker::new().is_some() {
            if let Ok(ptr) = window.ns_window() {
                release_ns_window_focus(ptr);
            }
            return;
        }
        let app = window.app_handle().clone();
        let window = window.clone();
        let _ = app.run_on_main_thread(move || {
            if let Ok(ptr) = window.ns_window() {
                release_ns_window_focus(ptr);
            }
        });
    }

    /// Main thread only: resign first responder on an `NSWindow` if an `NSView`
    /// currently holds it, and clear any Roman-only input-source restriction on
    /// that view's `NSTextInputContext`.
    fn release_ns_window_focus(ptr: *mut c_void) {
        if ptr.is_null() || MainThreadMarker::new().is_none() {
            return;
        }
        // SAFETY: main thread, live `NSWindow` pointer handed out by Tauri.
        let ns_window = unsafe { &*(ptr as *const NSWindow) };
        let Some(Ok(view)) = ns_window
            .firstResponder()
            .map(|responder| responder.downcast::<NSView>())
        else {
            return;
        };
        // Passing `None` makes the window itself the first responder rather
        // than a superview `WKWebView`, avoiding WebKit's
        // `m_willBecomeFirstResponderAgain` fast-path that skips
        // `resetSecureInputState()`.
        let _ = ns_window.makeFirstResponder(None);
        // SAFETY: main thread, retained `NSView`.
        unsafe {
            clear_view_input_context_locales(&view);
        }
    }

    pub(super) fn restore_webview_focus_if_empty(window: &WebviewWindow) {
        let app = window.app_handle().clone();
        let window = window.clone();
        // Off the main thread this queues behind the preceding `show()` /
        // `set_focus()` messages; on it, those already ran inline.
        let _ = app.run_on_main_thread(move || {
            if MainThreadMarker::new().is_none() {
                return;
            }
            let Ok(ptr) = window.ns_window() else {
                return;
            };
            if ptr.is_null() {
                return;
            }
            // SAFETY: main thread, live `NSWindow` pointer handed out by Tauri.
            let ns_window = unsafe { &*(ptr as *const NSWindow) };
            if !ns_window.isVisible() {
                return;
            }
            let has_view_responder = ns_window
                .firstResponder()
                .is_some_and(|responder| responder.downcast::<NSView>().is_ok());
            if !has_view_responder {
                let webview: &tauri::Webview = window.as_ref();
                let _ = webview.set_focus();
            }
        });
    }

    pub(super) fn release_view_focus(view: &NSView) {
        if MainThreadMarker::new().is_none() {
            return;
        }
        let Some(window) = view.window() else {
            return;
        };
        let Some(responder_view) = first_responder_in_view(&window, view) else {
            return;
        };
        let _ = window.makeFirstResponder(None);
        // SAFETY: main thread, live `NSView` references (`responder_view` is retained).
        unsafe {
            clear_view_input_context_locales(&responder_view);
            if Retained::as_ptr(&responder_view) != view as *const NSView {
                clear_view_input_context_locales(view);
            }
        }
    }

    fn first_responder_in_view(window: &NSWindow, target: &NSView) -> Option<Retained<NSView>> {
        let target_ptr = target as *const NSView as usize;
        let first = window
            .firstResponder()
            .and_then(|responder| responder.downcast::<NSView>().ok())?;
        let mut current = first.clone();
        loop {
            if Retained::as_ptr(&current) as usize == target_ptr {
                return Some(first);
            }
            // SAFETY: main thread, retained `NSView`.
            match unsafe { current.superview() } {
                Some(parent) => current = parent,
                None => return None,
            }
        }
    }

    /// Run `drain_if_no_key_window` on the main thread: inline when already
    /// there (tauri-runtime-wry does not defer), queued otherwise.
    ///
    /// No ordering against WebKit is needed. The drain only runs once no window
    /// is key or the app is inactive, when no `WKWebView` may hold secure input;
    /// if WebKit's own `NSWindowDidResignKeyNotification` handling has not run
    /// yet, its `DisableSecureEventInput()` then returns `paramErr` and clears
    /// its flag, leaving the count at 0 either way. (Tao queues
    /// `WindowEvent::Focused(false)`, so that path usually runs after WebKit.)
    pub(super) fn schedule_drain_if_no_key_window(app: &AppHandle) {
        let _ = app.run_on_main_thread(drain_if_no_key_window);
    }

    fn drain_if_no_key_window() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let ns_app = NSApplication::sharedApplication(mtm);
        if !should_drain_secure_input(ns_app.isActive(), ns_app.keyWindow().is_some()) {
            return;
        }
        // SAFETY: main thread (`CarbonEventsCore.h` requires single-threaded
        // main-thread access). `DisableSecureEventInput` only decrements this
        // process's own refcount and returns `paramErr` (-50) once it is 0.
        let drained = drain_with(|| unsafe { DisableSecureEventInput() });
        if drained > 0 {
            tracing::warn!(
                "[secure-input] drained {drained} leaked macOS secure event input hold(s)"
            );
            // SAFETY: main thread, public AppKit class method.
            unsafe {
                clear_current_input_context_locales();
            }
        }
    }

    /// SAFETY: caller must be on the main thread with a valid `NSView`.
    unsafe fn clear_view_input_context_locales(view: &NSView) {
        let obj: &AnyObject = &*(view as *const NSView as *const AnyObject);
        let responds: bool = msg_send![obj, respondsToSelector: sel!(inputContext)];
        if !responds {
            return;
        }
        let ctx: *mut AnyObject = msg_send![obj, inputContext];
        clear_allowed_input_source_locales(ctx);
    }

    /// SAFETY: caller must be on the main thread.
    unsafe fn clear_current_input_context_locales() {
        let ctx: *mut AnyObject = msg_send![class!(NSTextInputContext), currentInputContext];
        clear_allowed_input_source_locales(ctx);
    }

    /// SAFETY: caller must be on the main thread; `context` must be null or a
    /// live `NSTextInputContext`.
    unsafe fn clear_allowed_input_source_locales(context: *mut AnyObject) {
        if context.is_null() {
            return;
        }
        let responds: bool =
            msg_send![context, respondsToSelector: sel!(setAllowedInputSourceLocales:)];
        if responds {
            let nil: *const AnyObject = std::ptr::null();
            let _: () = msg_send![context, setAllowedInputSourceLocales: nil];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{drain_with, should_drain_secure_input, CARBON_NO_ERR, MAX_DRAIN_CALLS};

    #[test]
    fn drains_only_when_inactive_or_without_key_window() {
        assert!(!should_drain_secure_input(true, true));
        assert!(should_drain_secure_input(true, false));
        assert!(should_drain_secure_input(false, true));
        assert!(should_drain_secure_input(false, false));
    }

    #[test]
    fn drain_with_stops_immediately_when_no_hold_exists() {
        let mut calls = 0;
        let drained = drain_with(|| {
            calls += 1;
            -50 // Carbon paramErr
        });
        assert_eq!(drained, 0);
        assert_eq!(calls, 1);
    }

    #[test]
    fn drain_with_releases_exact_leaked_count() {
        let mut remaining = 3;
        let drained = drain_with(|| {
            if remaining > 0 {
                remaining -= 1;
                CARBON_NO_ERR
            } else {
                -50
            }
        });
        assert_eq!(drained, 3);
        assert_eq!(remaining, 0);
    }

    #[test]
    fn drain_with_is_bounded_against_runaway_success() {
        let mut calls = 0;
        let drained = drain_with(|| {
            calls += 1;
            CARBON_NO_ERR
        });
        assert_eq!(drained, MAX_DRAIN_CALLS);
        assert_eq!(calls, MAX_DRAIN_CALLS);
    }
}
