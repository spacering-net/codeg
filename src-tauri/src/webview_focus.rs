//! Hand a window's keyboard focus to its page only once Windows has finished
//! activating the window.
//!
//! # Why this exists
//!
//! When a window is activated, Windows gives the keyboard to the window itself,
//! and somebody has to pass it on to the page. wry 0.57 does that from inside `WM_SETFOCUS`
//! (`parent_subclass_proc` in `wry/src/webview2/mod.rs`), which is while the
//! activation is still going on. WebView2 then points the text services
//! framework (TSF) at the page's text input too early: the framework's own
//! handling of the activation runs a few milliseconds later and points it at an
//! empty document instead. The caret still blinks in the input box, but an
//! input method has nothing to compose into — its candidates open at the
//! top-left corner of the screen and the page never sees a composition
//! (issue #1582). It takes going straight from one window to another of the same
//! WebView2 browser process, which all of codeg's own windows share: from
//! settings back to the workspace, say.
//!
//! Passing the focus on after the activation puts the two in the right order.
//! See <https://github.com/tauri-apps/wry/issues/1908> for the analysis and
//! <https://github.com/tauri-apps/wry/pull/1924> for the same change proposed
//! to wry; this module should go once the wry we build against does it.
//!
//! # How
//!
//! A window subclass of ours, installed after wry's and therefore called before
//! it, keeps `WM_SETFOCUS` from going any further and posts the window a
//! message instead. When that one is dispatched the activation is over, and the
//! focus moves to the page — if the window still has it. By then a click may
//! have put it in the page already, or in a browser tab, and it stays there.
//!
//! That does not help after WebView2's own find bar (Ctrl+F, Ctrl+G, F3). It is
//! a window of its own, and closed with Esc it is hidden but keeps the
//! keyboard. When the user then goes back to our window, straight away or by
//! way of another app, the candidates open at the corner again; giving the page
//! the focus later still, or moving it inside the page, made no difference
//! (issue #1613). So the find bar does not open in codeg's own windows: the
//! page alone gets those keys. A conversation has a search of its own on
//! Ctrl+F. This part does not depend on wry and stays when the rest goes.
//!
//! One thing gets later: while a native title bar is held down Windows
//! dispatches no posted messages, so the page has the keyboard when the button
//! is released rather than when it is pressed. codeg draws its own title bars,
//! inside the page.

use tauri::WebviewWindow;

/// Take over passing the keyboard focus on to `window`'s page.
///
/// Idempotent, since `commands::windows::post_window_setup` also runs on a
/// window that is only being brought back to the front. A no-op away from
/// Windows.
pub(crate) fn defer(window: &WebviewWindow) {
    #[cfg(target_os = "windows")]
    {
        let label = window.label().to_string();
        let hwnd = match window.hwnd() {
            Ok(hwnd) => hwnd.0 as isize,
            Err(err) => {
                tracing::warn!("[window] {label}: no handle to defer its focus with: {err}");
                return;
            }
        };
        let asked = window.with_webview(move |platform| {
            let hwnd = windows::Win32::Foundation::HWND(hwnd as _);
            // SAFETY: `with_webview` runs this on the UI thread, which owns
            // both the window and its controller, while the webview is alive.
            if !unsafe { hook::install(hwnd, platform.controller()) } {
                tracing::warn!(
                    "[window] {label}: focus not deferred; an input method may lose the caret \
                     after switching windows"
                );
            }
        });
        if let Err(err) = asked {
            tracing::warn!(
                "[window] {}: cannot reach its webview to defer its focus: {err}",
                window.label()
            );
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

#[cfg(target_os = "windows")]
mod hook {
    use std::sync::LazyLock;

    use webview2_com::AcceleratorKeyPressedEventHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2AcceleratorKeyPressedEventArgs2, ICoreWebView2Controller,
        COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC,
    };
    use windows::core::{w, Interface};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, VIRTUAL_KEY, VK_F, VK_F3, VK_G};
    use windows::Win32::UI::Shell::{
        DefSubclassProc, GetWindowSubclass, RemoveWindowSubclass, SetWindowSubclass,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, GetClassLongPtrW, GetForegroundWindow, PostMessageW,
        RegisterWindowMessageW, GCLP_WNDPROC, WM_KILLFOCUS, WM_NCDESTROY, WM_SETFOCUS, WNDPROC,
    };

    /// A subclass is named by (procedure, id) and the procedure is this file's
    /// alone, so the number only has to stay put.
    const HOOK_ID: usize = 0xF0C5;

    /// Posted by the hook to its own window. Registered, so that it can collide
    /// with nobody else's; 0 if Windows would not register it.
    static PASS_FOCUS_ON: LazyLock<u32> =
        LazyLock::new(|| unsafe { RegisterWindowMessageW(w!("Codeg::PassFocusOn")) });

    /// Whether the hook is in place, this call's or an earlier one's.
    ///
    /// # Safety
    ///
    /// On the thread that owns `hwnd`, whose webview `controller` is.
    pub(super) unsafe fn install(hwnd: HWND, controller: ICoreWebView2Controller) -> bool {
        if GetWindowSubclass(hwnd, Some(hook_proc), HOOK_ID, None).as_bool() {
            return true;
        }
        if *PASS_FOCUS_ON == 0 {
            return false;
        }
        if let Err(err) = keep_find_bar_shut(&controller) {
            tracing::warn!("[window] WebView2's find bar stays available: {err}");
        }
        // Held by the window from here on, and let go of when it is destroyed.
        let held = Box::into_raw(Box::new(controller));
        if SetWindowSubclass(hwnd, Some(hook_proc), HOOK_ID, held as usize).as_bool() {
            return true;
        }
        drop(Box::from_raw(held));
        false
    }

    /// Leave the keys that open WebView2's find bar to the page. The event comes
    /// for combinations with Ctrl or Alt and for function keys, not for typing.
    unsafe fn keep_find_bar_shut(
        controller: &ICoreWebView2Controller,
    ) -> windows::core::Result<()> {
        let mut token = 0;
        controller.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(|_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut key = 0;
                args.VirtualKey(&mut key)?;
                if matches!(VIRTUAL_KEY(key as u16), VK_F | VK_G | VK_F3) {
                    args.cast::<ICoreWebView2AcceleratorKeyPressedEventArgs2>()?
                        .SetIsBrowserAcceleratorKeyEnabled(false)?;
                }
                Ok(())
            })),
            &mut token,
        )
    }

    unsafe extern "system" fn hook_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        held: usize,
    ) -> LRESULT {
        match msg {
            WM_SETFOCUS => {
                if PostMessageW(Some(hwnd), *PASS_FOCUS_ON, wparam, lparam).is_ok() {
                    return LRESULT(0);
                }
                // The queue is full. A page with the keyboard and a confused
                // input method beats one with no keyboard, so wry gets it.
            }
            _ if msg == *PASS_FOCUS_ON => {
                if GetFocus() == hwnd {
                    let controller = held as *const ICoreWebView2Controller;
                    let _ = (*controller).MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
                }
                // tao still has to hear of the focus, or `is_focused` says no
                // for a window the user is typing in. Straight to its own
                // procedure, the window class's, because on the way there wry
                // would take the focus back from wherever a click has put it.
                let tao: WNDPROC = std::mem::transmute(GetClassLongPtrW(hwnd, GCLP_WNDPROC));
                return CallWindowProcW(tao, hwnd, WM_SETFOCUS, wparam, lparam);
            }
            // The keyboard moving on to the page is a loss to tao, and must not
            // be the last it hears while the window is the one in use. (With
            // the window in the background tao says no whatever it hears.)
            WM_KILLFOCUS => {
                let answer = DefSubclassProc(hwnd, msg, wparam, lparam);
                if GetForegroundWindow() == hwnd {
                    let _ = PostMessageW(Some(hwnd), *PASS_FOCUS_ON, WPARAM(0), LPARAM(0));
                }
                return answer;
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(hook_proc), HOOK_ID);
                drop(Box::from_raw(held as *mut ICoreWebView2Controller));
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}
