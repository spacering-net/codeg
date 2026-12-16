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
//!   `ASSERT(!m_inSecureInputState)` in debug builds). Hiding or removing an
//!   embedded browser child `WKWebView` (`browser::surface_child`) while a
//!   password field holds focus can leak a `+1` on the process's Carbon secure
//!   event input count for the rest of the app's lifetime.
//! * Neither `WebViewImpl::resetSecureInputState()` nor the inactive early
//!   return in `updateSecureInputState()` resets `allowedInputSourceLocales`
//!   back to `nil`, which can leave macOS Text Services Manager locked to
//!   ASCII/Roman layouts (preventing CJK IME switching).
//! * Hiding a Tauri window (`orderOut:`) or tearing down a window while a
//!   password field is focused can race with WebKit's notification delivery.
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
//! 2. **Drain leaked Carbon counts when no window is key**: Per Apple's
//!    `CarbonEventsCore.h`, `DisableSecureEventInput()` decrements only the
//!    calling process's own reference count and returns `paramErr` (`-50`) as a
//!    no-op once that count reaches `0` (never affecting other processes).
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
pub(crate) fn install_app_observer() {
    #[cfg(target_os = "macos")]
    imp::install_app_observer();
}

/// Handle window lifecycle events from Tauri's global `on_window_event`.
pub(crate) fn on_window_event(window: &Window, event: &WindowEvent) {
    #[cfg(target_os = "macos")]
    match event {
        WindowEvent::Focused(false) | WindowEvent::Destroyed => {
            imp::schedule_drain_if_no_key_window(window.app_handle());
        }
        WindowEvent::CloseRequested { .. } => {
            imp::release_window_focus(window);
        }
        _ => {}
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

/// Schedule a main-thread check on the next run-loop turn to drain any leaked
/// Carbon secure-input count once no window of this app is key.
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

    pub(super) fn install_app_observer() {
        let Some(_mtm) = MainThreadMarker::new() else {
            return;
        };
        RESIGN_ACTIVE_OBSERVER.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.is_some() {
                return;
            }
            let block = RcBlock::new(|_note: *mut AnyObject| {
                drain_if_no_key_window();
            });
            let name = NSString::from_str("NSApplicationDidResignActiveNotification");
            let nil: *const AnyObject = std::ptr::null();
            // SAFETY: main thread, valid NSString and block; the observer token
            // stays retained for the process lifetime in RESIGN_ACTIVE_OBSERVER.
            let observer: Option<Retained<AnyObject>> = unsafe {
                let center: *mut AnyObject =
                    msg_send![class!(NSNotificationCenter), defaultCenter];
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

    pub(super) fn release_view_focus(view: &NSView) {
        if MainThreadMarker::new().is_none() {
            return;
        }
        let Some(window) = view.window() else {
            return;
        };
        if !view_contains_first_responder(&window, view) {
            return;
        }
        let _ = window.makeFirstResponder(None);
        // SAFETY: main thread, live `NSView`.
        unsafe {
            clear_view_input_context_locales(view);
        }
    }

    fn view_contains_first_responder(window: &NSWindow, target: &NSView) -> bool {
        let target_ptr = target as *const NSView as usize;
        let Some(Ok(mut current)) = window
            .firstResponder()
            .map(|responder| responder.downcast::<NSView>())
        else {
            return false;
        };
        loop {
            if Retained::as_ptr(&current) as usize == target_ptr {
                return true;
            }
            // SAFETY: main thread, retained `NSView`.
            match unsafe { current.superview() } {
                Some(parent) => current = parent,
                None => return false,
            }
        }
    }

    /// Dispatch `drain_if_no_key_window` onto the next turn of the main run
    /// loop.
    ///
    /// AppKit calls `-[NSWindowDelegate windowDidResignKey:]` (which Tauri
    /// surfaces as `WindowEvent::Focused(false)`) *before* posting
    /// `NSWindowDidResignKeyNotification` to `WKWebView`. Deferring to the next
    /// main-queue turn ensures WebKit's own normal `DisableSecureEventInput()`
    /// runs first, so we only drain counts that were genuinely leaked.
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
        let ctx: *mut AnyObject =
            msg_send![class!(NSTextInputContext), currentInputContext];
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
