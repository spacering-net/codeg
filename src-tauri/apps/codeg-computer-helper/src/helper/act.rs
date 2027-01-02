//! The ops that change a window, as fixed driver calls.
//!
//! Every action codeg sends is a closed [`WindowAction`]; this module builds
//! the driver's arguments from its fields — the tool (`click`, `scroll`,
//! `type_text`, `press_key`, `set_value`), the window, the element or the
//! point, the `delivery_mode` codeg asked for where the tool takes one
//! (macOS's `set_value` does not) — and nothing else: the driver refuses an
//! argument its tool does not name.
//! That is `"background"` unless codeg asked for the front, which it does
//! only where the person allows it: the driver then brings the window forward
//! for the one call, sends real input and switches back afterwards — on
//! Linux where the desktop lets it, and not from a menu the input opened.
//! What the driver would also accept (a desktop scope, a file to write a
//! debug image to, a zoom's coordinates) is never asked for.
//!
//! One action is the helper's own on macOS and Windows: putting a window back
//! on the screen ([`WindowAction::Restore`]), which the driver has no call
//! for that leaves it in the background. On macOS it goes through
//! Accessibility — the application shown again if it is hidden, the window
//! out of the Dock if it is minimized (see [`super::axwin`]); on Windows the
//! window is shown again without being made active (see `super::hwnd`).
//! Either way to that one window of that one process, bringing nothing to the
//! front. On Linux the driver's `bring_to_front` is the only way, and it
//! brings the window to the front: done only when codeg sent the restore
//! for the front. The driver is asked afterwards whether the window is on
//! the screen again.
//!
//! Before a call goes out, what only the helper knows is checked:
//!
//! * **The element.** The driver keeps the latest snapshot of each window and
//!   addresses an element by a token naming that snapshot and the element
//!   (`<snapshot id>:<index>`); the helper keeps the same snapshot
//!   ([`SnapshotBook`]), with what the tree said of each element. A ref from
//!   any other snapshot is stale, and text never goes into an element the tree
//!   judged secret (see [`super::tree`]).
//! * **The point.** A point is in the window's own pixels, read off a
//!   full-size capture of it at a certain size. The window is measured again
//!   now; at another size its contents are laid out elsewhere, and the point
//!   would land on something the agent never saw. The driver aims a point
//!   only for a window whose latest snapshot holds a capture of it: every
//!   snapshot the helper takes captures one (and keeps nothing of it), and
//!   where the driver has none ([`needs_capture`]) the helper gives it a
//!   capture and sends the action once more — nothing went out the first
//!   time.
//!
//! The rest of "is this input still going where it was meant to" is the
//! driver's own background gate on macOS, which re-reads the window's owner,
//! the element's window and the application's other windows at the moment of
//! delivery, and refuses by code; each code comes back to codeg as one of the
//! helper's, in words written here rather than the driver's.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use serde_json::{json, Value};

use super::driver_proc::DriverProc;
use super::keystate::held_modifiers;
use super::mcp::ToolCallResult;
use super::Delivery;
use codeg_protocol::computer::keys::{Modifiers, Platform};
use codeg_protocol::computer::protocol::{
    DriverTarget, ElementRef, HelperError, HelperErrorCode, OsPermission, RawAct, WindowAction,
    WindowPoint,
};
use codeg_protocol::computer::types::{
    ActDelivery, ActEffect, ActRoute, PointerButton, Rect, ScrollDirection, ScrollUnit,
};

/// Everything but typing: one click, one key, one value — with the driver's
/// own waits before it on macOS: up to 8 s for the person to stop typing, 12
/// for other input to the window, 5 for a slow application.
const ACT_TIMEOUT: Duration = Duration::from_secs(45);
/// Typing: the driver budgets up to 100 s of synthesized keystrokes for one
/// call and refuses more before sending any.
const TYPE_TIMEOUT: Duration = Duration::from_secs(130);
/// Measuring a window before a point is clicked in it.
const MEASURE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a restored window has to be seen on the screen again: the Dock's
/// or the taskbar's animation, and an application slow to draw.
const RESTORE_WAIT: Duration = Duration::from_secs(3);
const RESTORE_POLL: Duration = Duration::from_millis(100);

/// The driver's intermediate pointer moves along a drag: one every 25 ms of
/// its path, within the driver's own bounds.
const DRAG_STEP_MS: u32 = 25;
const MAX_DRAG_STEPS: u32 = 200;

/// How many windows' latest snapshots the helper remembers. The driver keeps
/// eight per process; this bounds the helper's memory, not the driver's.
const BOOK_WINDOWS: usize = 64;

/// What the tree said of one element that can be acted on.
#[derive(Debug, Clone, PartialEq)]
pub struct ElementFacts {
    pub role: String,
    pub secret: bool,
    /// A menu command or a button named for pasting (`ops::element_refs`).
    pub paste: bool,
    /// Inside web content — a page, or an application built on Chromium or
    /// Electron — as the driver judged it: what such an element's value reads
    /// back is not what the page holds (see [`unread_keys`]).
    pub web: bool,
    /// Where the element was on the screen when the snapshot was taken, in
    /// the platform's desktop units — for the marker, not for aiming (the
    /// driver aims by the element itself).
    pub frame: Option<Rect>,
    /// Whether it offers a menu of its own (macOS; `None` elsewhere).
    pub shows_menu: Option<bool>,
}

/// The latest snapshot of one window: the driver's id for it, and its
/// elements.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotFacts {
    pub snapshot_id: String,
    pub elements: HashMap<u32, ElementFacts>,
}

/// What a read that captured a window did to the driver's snapshot of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureMark {
    /// Nothing: the read leaves the snapshot alone (`verify_state`).
    Untouched,
    /// The driver names this snapshot as the window's now: the one it held,
    /// its picture refreshed in place — or, where the window had none with
    /// elements, one holding the capture alone. `None`: it named none, or
    /// the read was refused.
    Now(Option<String>),
}

/// The latest snapshot the helper took of each window, as the driver keeps
/// them: a new snapshot of a window replaces the one before.
#[derive(Default)]
pub struct SnapshotBook {
    windows: HashMap<(u32, u64), SnapshotFacts>,
    /// Oldest first, for letting go once there are too many.
    order: VecDeque<(u32, u64)>,
}

impl SnapshotBook {
    /// Remember a snapshot just taken of `(pid, window_id)` — or, with
    /// `None`, that the driver kept none, so nothing from before is current.
    pub fn record(&mut self, pid: u32, window_id: u64, facts: Option<SnapshotFacts>) {
        let key = (pid, window_id);
        // The driver mints ids from one counter: an answer that arrives after
        // a later snapshot's was recorded is not the current one.
        if let (Some(new), Some(held)) = (
            facts.as_ref().and_then(|f| snapshot_number(&f.snapshot_id)),
            self.windows
                .get(&key)
                .and_then(|f| snapshot_number(&f.snapshot_id)),
        ) {
            if new < held {
                return;
            }
        }
        self.order.retain(|k| *k != key);
        match facts {
            Some(facts) => {
                self.windows.insert(key, facts);
                self.order.push_back(key);
                while self.order.len() > BOOK_WINDOWS {
                    if let Some(oldest) = self.order.pop_front() {
                        self.windows.remove(&oldest);
                    }
                }
            }
            None => {
                self.windows.remove(&key);
            }
        }
    }

    /// A capture of the window was read (`mark` says what it did to the
    /// driver's snapshot of it): the refs of the snapshot remembered here
    /// stand only while the driver still names that snapshot as the window's.
    /// A capture that refreshed its picture in place keeps them; one that
    /// took its place — or that did not say — leaves nothing current.
    pub fn captured(&mut self, pid: u32, window_id: u64, mark: &CaptureMark) {
        let kept = match mark {
            CaptureMark::Untouched => true,
            CaptureMark::Now(now) => self
                .windows
                .get(&(pid, window_id))
                .is_some_and(|held| now.as_deref() == Some(held.snapshot_id.as_str())),
        };
        if !kept {
            self.record(pid, window_id, None);
        }
    }

    /// Forget everything — the driver that took these snapshots is gone.
    pub fn clear(&mut self) {
        self.windows.clear();
        self.order.clear();
    }

    /// Where `element` was on the screen when its snapshot was taken, if that
    /// is still the window's latest snapshot and it said.
    pub fn frame(&self, pid: u32, window_id: u64, element: &ElementRef) -> Option<Rect> {
        self.facts(pid, window_id, element)?.frame
    }

    /// Whether `element` is in web content, as its snapshot said — while that
    /// is still the window's latest.
    pub fn in_web_content(&self, pid: u32, window_id: u64, element: &ElementRef) -> bool {
        self.facts(pid, window_id, element).is_some_and(|e| e.web)
    }

    fn facts(&self, pid: u32, window_id: u64, element: &ElementRef) -> Option<&ElementFacts> {
        self.windows
            .get(&(pid, window_id))
            .filter(|f| f.snapshot_id == element.snapshot_id)?
            .elements
            .get(&element.index)
    }

    /// Check `action`'s element against the latest snapshot of the window:
    /// it is from that snapshot, the snapshot has such an element, and the
    /// element may take what the action does to it.
    /// `paste_ok`: the clipboard is still what the agent put there, and a
    /// control that pastes may be pressed.
    pub fn check(
        &self,
        pid: u32,
        window_id: u64,
        action: &WindowAction,
        app_key: Option<&str>,
        paste_ok: bool,
    ) -> Result<(), HelperError> {
        let Some(element) = action.element() else {
            return Ok(());
        };
        let stale = || {
            HelperError::new(
                HelperErrorCode::StaleRef,
                "That ref is from a snapshot this window has moved past. Take a new \
                 computer_snapshot and use a ref from it.",
            )
        };
        let facts = self
            .windows
            .get(&(pid, window_id))
            .filter(|f| f.snapshot_id == element.snapshot_id)
            .ok_or_else(stale)?;
        let found = facts.elements.get(&element.index).ok_or_else(stale)?;
        // Pressing it pastes: the person's clipboard would land in the
        // window, unless it holds what the agent put there. Scrolling over
        // it does not.
        if found.paste && !paste_ok && !matches!(action, WindowAction::Scroll { .. }) {
            return Err(paste_refused());
        }
        if found.secret && action.writes_text() {
            return Err(HelperError::new(
                HelperErrorCode::SecretField,
                "That is a password or other secret field: typing into it, or setting it, is \
                 left to the user. Ask them to fill it in themselves.",
            ));
        }
        // On macOS the driver right-clicks an element by showing its menu,
        // and double-clicks one that offers to open (which it may have come
        // to since the snapshot) by opening it: neither holds a key down.
        if let (
            Some(shows_menu),
            WindowAction::Click {
                button,
                count,
                modifiers,
                ..
            },
        ) = (found.shows_menu, action)
        {
            let right = *button == PointerButton::Right;
            let refused = if right && !shows_menu {
                Some(NO_MENU_THERE)
            } else if !modifiers.is_empty() && (right || *count == 2) {
                Some(KEYS_NOT_HELD)
            } else {
                None
            };
            if let Some(why) = refused {
                return Err(HelperError::new(HelperErrorCode::ActionFailed, why));
            }
        }
        // Safari's pop-up menus with no accessible options are set by the
        // driver through AppleScript against Safari's *front* document — any
        // window of it, not necessarily this one — and in the helper's name.
        // With no key to tell the application by, it could be Safari.
        if matches!(action, WindowAction::SetValue { .. })
            && found.role == "AXPopUpButton"
            && app_key.is_none_or(is_safari)
        {
            return Err(HelperError::new(
                HelperErrorCode::ActionFailed,
                "Choosing from a pop-up menu in Safari cannot be done by setting its value. \
                 Click the menu to open it, then click the option.",
            ));
        }
        // A file's name in the Finder the driver sets by having the Finder
        // rename the file through AppleScript — a request macOS puts to the
        // user, in the helper's name, to let it control the Finder. Which
        // text fields are names the tree does not say.
        if matches!(action, WindowAction::SetValue { .. })
            && found.role == "AXTextField"
            && app_key.is_none_or(is_finder)
        {
            return Err(HelperError::new(
                HelperErrorCode::ActionFailed,
                "A text field's value is not set in the Finder: on a file's name it would rename \
                 the file by scripting the Finder, which macOS would ask the user to allow. Type \
                 into the field with computer_type instead — to rename a file, select it and \
                 press return, then type the new name into the field that opens and press \
                 return.",
            ));
        }
        Ok(())
    }
}

/// A right-click by ref on an element that offers no menu (macOS).
const NO_MENU_THERE: &str = "That element offers no menu by its ref, so nothing was sent. \
     Right-click a point on it from a computer_screenshot, or an element inside or around it.";

/// Keys held over a click by ref that may go without the pointer (macOS).
const KEYS_NOT_HELD: &str =
    "Clicked by its ref, that element is opened, or its menu shown, with no \
     keys held down, so nothing was sent. Click a point on it from a computer_screenshot instead, with \
     the same `modifiers`.";

/// The number in a driver snapshot id (`s` and eight hex digits).
fn snapshot_number(id: &str) -> Option<u64> {
    u64::from_str_radix(id.strip_prefix('s')?, 16).ok()
}

fn is_safari(app_key: &str) -> bool {
    let key = app_key.to_ascii_lowercase();
    key.starts_with("com.apple.safari") || key.ends_with("/safari.app")
}

fn is_finder(app_key: &str) -> bool {
    let key = app_key.to_ascii_lowercase();
    key == "com.apple.finder" || key.ends_with("/finder.app")
}

/// Check that the points of an action are still where they were read: the
/// window is the size it was when the capture they came from was taken —
/// measured once for all of them. Returns where the window is now, when the
/// driver said — for the marker, not for aiming. Nothing to check, nothing
/// measured.
pub async fn check_points(
    driver: &DriverProc,
    pid: u32,
    window_id: u64,
    points: &[&WindowPoint],
) -> Result<Option<Rect>, HelperError> {
    if points.is_empty() {
        return Ok(None);
    }
    if !driver.full_size_captures() {
        return Err(HelperError::new(
            HelperErrorCode::ActionFailed,
            "Pointing by coordinates is not available right now. Use a ref from \
             computer_snapshot instead.",
        ));
    }
    let window = listed(driver, pid, window_id).await?;
    let bounds = window
        .get("bounds")
        .ok_or_else(|| HelperError::new(HelperErrorCode::NoSuchWindow, "the window is gone"))?;
    let number = |key: &str| bounds.get(key).and_then(Value::as_f64);
    let (width, height) = (
        number("width").unwrap_or(0.0),
        number("height").unwrap_or(0.0),
    );
    let resized = |point: &&WindowPoint| {
        (width - point.window_width).abs() > 1.0 || (height - point.window_height).abs() > 1.0
    };
    if points.iter().any(resized) {
        return Err(HelperError::new(
            HelperErrorCode::StaleRef,
            "The window has changed size since that screenshot, so its contents are not where \
             they were. Take a new computer_screenshot and use a point from it.",
        ));
    }
    // Where the window is, for the marker: only when the driver said.
    Ok(match (number("x"), number("y")) {
        (Some(x), Some(y)) => Some(Rect {
            x,
            y,
            width,
            height,
        }),
        _ => None,
    })
}

/// The driver's listing of one window now, as it gave it.
pub(super) async fn listed(
    driver: &DriverProc,
    pid: u32,
    window_id: u64,
) -> Result<Value, HelperError> {
    let result = driver
        .call(
            "list_windows",
            json!({ "pid": pid, "on_screen_only": false }),
            MEASURE_TIMEOUT,
        )
        .await?;
    if result.is_error {
        return Err(super::ops::tool_error("list_windows", &result));
    }
    result
        .structured
        .as_ref()
        .and_then(|s| s.get("windows"))
        .and_then(Value::as_array)
        .and_then(|windows| {
            windows
                .iter()
                .find(|w| w.get("window_id").and_then(super::ops::window_id) == Some(window_id))
        })
        .cloned()
        .ok_or_else(|| HelperError::new(HelperErrorCode::NoSuchWindow, "the window is gone"))
}

/// Put the window back on the screen, then watch for it there: confirmed
/// once the driver lists it on screen, unverifiable if it has not by the time
/// [`RESTORE_WAIT`] has passed (a look already asked is answered first,
/// however long the driver takes). A window already on the screen is as the
/// action would leave it. `deliverable` is asked again just before each
/// change: reading the application's windows first can take long enough for
/// the person to press Stop.
async fn restore(
    driver: &DriverProc,
    pid: u32,
    window_id: u64,
    mode: ActDelivery,
    deliverable: &Delivery,
) -> Result<RawAct, HelperError> {
    let effect = |effect| RawAct {
        effect,
        route: None,
        submitted: None,
        submit_note: None,
        element_frame: None,
        window_frame: None,
        clipboard: None,
    };
    if !ask_back(driver, pid, window_id, mode, deliverable).await? {
        return Ok(effect(ActEffect::Confirmed));
    }
    let deadline = tokio::time::Instant::now() + RESTORE_WAIT;
    loop {
        let window = listed(driver, pid, window_id).await?;
        if window.get("is_on_screen").and_then(Value::as_bool) == Some(true) {
            return Ok(effect(ActEffect::Confirmed));
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(effect(ActEffect::Unverifiable));
        }
        tokio::time::sleep(RESTORE_POLL).await;
    }
}

/// Ask for the window back, through Accessibility: its application shown
/// again if hidden, then the window out of the Dock if minimized. `false`
/// when it was neither — nothing was asked. The window is looked for in the
/// driver's listing first: showing a hidden application again shows all its
/// windows, which is done only for a window of it that is still there.
#[cfg(target_os = "macos")]
async fn ask_back(
    driver: &DriverProc,
    pid: u32,
    window_id: u64,
    _mode: ActDelivery,
    deliverable: &Delivery,
) -> Result<bool, HelperError> {
    use super::axwin::Restore;
    let window = listed(driver, pid, window_id).await?;
    if window.get("is_on_screen").and_then(Value::as_bool) == Some(true) {
        return Ok(false);
    }
    let ready = deliverable.clone();
    match super::axwin::restore(pid, window_id, move || ready.check()).await? {
        Restore::Asked => Ok(true),
        Restore::AlreadyShown => Ok(false),
        Restore::Unlisted => Err(HelperError::new(
            HelperErrorCode::Occluded,
            "The window cannot be reached to restore it: it may be on another desktop \
             (Space). Ask the user to bring it back.",
        )),
        Restore::Failed(code) => Err(HelperError::new(
            HelperErrorCode::ActionFailed,
            format!(
                "The window's application did not restore it (Accessibility error {code}). \
                 Ask the user to restore it."
            ),
        )),
    }
}

/// Ask for the window back: shown again where it was if it is minimized,
/// without being made the active window. `false` when it was not minimized.
#[cfg(windows)]
async fn ask_back(
    _driver: &DriverProc,
    pid: u32,
    window_id: u64,
    _mode: ActDelivery,
    deliverable: &Delivery,
) -> Result<bool, HelperError> {
    use super::hwnd::Restore;
    let ready = deliverable.clone();
    let asked = tokio::task::spawn_blocking(move || {
        super::hwnd::restore(window_id, pid, move || ready.check())
    })
    .await
    .map_err(|e| HelperError::failed(format!("restore: {e}")))??;
    match asked {
        Restore::Asked => Ok(true),
        Restore::AlreadyShown => Ok(false),
        Restore::NotTheWindow => Err(HelperError::new(
            HelperErrorCode::NoSuchWindow,
            "the window is gone",
        )),
    }
}

/// Ask for the window back through the driver, which on Linux can only do it
/// by bringing it to the front — which codeg asked for only where the person
/// allows it. `false` when it is on the screen already. Where the window
/// manager says the window is not minimized — on another desktop — it is not
/// brought over, as on the other platforms; where nothing says (Wayland), an
/// off-screen window is brought back.
#[cfg(not(any(target_os = "macos", windows)))]
async fn ask_back(
    driver: &DriverProc,
    pid: u32,
    window_id: u64,
    mode: ActDelivery,
    deliverable: &Delivery,
) -> Result<bool, HelperError> {
    let window = listed(driver, pid, window_id).await?;
    if window.get("is_on_screen").and_then(Value::as_bool) == Some(true) {
        return Ok(false);
    }
    if minimized_on_x11(window_id).await == Some(false) {
        return Err(HelperError::new(
            HelperErrorCode::Occluded,
            "The window is not minimized: it is on another desktop, or otherwise out of reach. \
             Ask the user to bring it back.",
        ));
    }
    if mode != ActDelivery::Foreground {
        return Err(HelperError::new(
            HelperErrorCode::BackgroundUnavailable,
            "On Linux a window comes back on the screen only by being brought to the front.",
        ));
    }
    deliverable.check()?;
    let result = driver
        .call(
            "bring_to_front",
            json!({ "pid": pid, "window_id": window_id }),
            ACT_TIMEOUT,
        )
        .await?;
    if result.is_error {
        return Err(HelperError::new(
            HelperErrorCode::ActionFailed,
            format!(
                "The window could not be brought back: {}. Ask the user to restore it.",
                super::ops::tool_error("bring_to_front", &result).message
            ),
        ));
    }
    Ok(true)
}

/// Whether the X11 window manager has window `window_id` minimized; `None`
/// where it cannot be asked.
#[cfg(not(any(target_os = "macos", windows)))]
async fn minimized_on_x11(window_id: u64) -> Option<bool> {
    #[cfg(all(target_os = "linux", feature = "exec"))]
    {
        tokio::task::spawn_blocking(move || {
            super::x11win::window_states(&[window_id])
                .get(&window_id)
                .map(|state| state.minimized)
        })
        .await
        .ok()
        .flatten()
    }
    #[cfg(not(all(target_os = "linux", feature = "exec")))]
    {
        let _ = window_id;
        None
    }
}

/// The permissions an action needs of the OS: every action reaches the
/// window through Accessibility, and a point is placed by capturing the
/// window again to measure it.
pub fn permissions_for(action: &WindowAction) -> &'static [OsPermission] {
    if action.point().is_some() {
        &[OsPermission::Accessibility, OsPermission::ScreenRecording]
    } else {
        &[OsPermission::Accessibility]
    }
}

/// Carry out `action` on the window, delivered as `mode` says: one driver
/// call, or two for typing that ends with return, both delivered alike.
/// `deliverable` is asked just before each call goes out — whatever must
/// still hold at the moment of delivery (nothing stopped, the same process,
/// an unlocked session) — and a call it refuses is not made; so is a key or
/// typing at the front while the person holds a modifier ([`keys_free`]).
/// `web`: the action's element is in web content, where typing cannot be
/// read back ([`type_text`]).
#[allow(clippy::too_many_arguments)]
pub async fn act(
    driver: &DriverProc,
    pid: u32,
    window_id: u64,
    action: &WindowAction,
    mode: ActDelivery,
    deliverable: &Delivery,
    paste_ok: bool,
    web: bool,
) -> Result<RawAct, HelperError> {
    // Only macOS checks a menu command's own shortcut for a paste.
    #[cfg(not(target_os = "macos"))]
    let _ = paste_ok;
    let platform = Platform::current();
    let mut args = json!({
        "pid": pid,
        "window_id": window_id,
    });
    if takes_delivery(action, platform) {
        args["delivery_mode"] = json!(mode.as_str());
    }
    match action {
        WindowAction::Click {
            at,
            button,
            count,
            modifiers,
        } => {
            put_press(&mut args, *button, *count)?;
            put_modifiers(&mut args, *modifiers, platform);
            put_target(&mut args, at);
            deliverable.check()?;
            one(driver, "click", args, mode, ACT_TIMEOUT).await
        }
        WindowAction::Drag {
            from,
            to,
            button,
            modifiers,
            duration_ms,
        } => {
            if platform == Platform::Linux
                && mode == ActDelivery::Background
                && !modifiers.is_empty()
            {
                // The driver would drag without them and say it dragged: a
                // move where a copy was meant.
                return Err(HelperError::new(
                    HelperErrorCode::BackgroundUnavailable,
                    MODIFIERS_NEED_THE_FRONT,
                ));
            }
            #[cfg(target_os = "macos")]
            if mode == ActDelivery::Background && crate::appident::runs_electron(pid) != Some(false)
            {
                // The driver would open the application's own debugger and
                // send the drag by a script run inside it.
                return Err(HelperError::new(
                    HelperErrorCode::BackgroundUnavailable,
                    ELECTRON_DRAG,
                ));
            }
            // Whole pixels: Linux's driver rounds a drag's points where it
            // truncates a click's, and rounding up could put a point in the
            // image's last half pixel just past its edge.
            args["from_x"] = json!(from.x.floor());
            args["from_y"] = json!(from.y.floor());
            args["to_x"] = json!(to.x.floor());
            args["to_y"] = json!(to.y.floor());
            args["button"] = json!(match button {
                PointerButton::Left => "left",
                PointerButton::Right => "right",
                PointerButton::Middle => "middle",
            });
            args["duration_ms"] = json!(duration_ms);
            args["steps"] = json!((duration_ms / DRAG_STEP_MS).clamp(1, MAX_DRAG_STEPS));
            put_modifiers(&mut args, *modifiers, platform);
            #[cfg(target_os = "macos")]
            if mode == ActDelivery::Foreground {
                deliverable.check()?;
                front_of_its_app(driver, pid, window_id).await?;
            }
            deliverable.check()?;
            let timeout = ACT_TIMEOUT + Duration::from_millis(u64::from(*duration_ms));
            one(driver, "drag", args, mode, timeout).await
        }
        WindowAction::Scroll {
            at,
            direction,
            amount,
            unit,
        } => {
            args["direction"] = json!(match direction {
                ScrollDirection::Up => "up",
                ScrollDirection::Down => "down",
                ScrollDirection::Left => "left",
                ScrollDirection::Right => "right",
            });
            args["amount"] = json!((*amount).clamp(1, codeg_protocol::computer::types::MAX_SCROLL_AMOUNT));
            args["by"] = json!(match unit {
                ScrollUnit::Line => "line",
                ScrollUnit::Page => "page",
            });
            if let Some(at) = at {
                put_target(&mut args, at);
            }
            deliverable.check()?;
            one(driver, "scroll", args, mode, ACT_TIMEOUT).await
        }
        WindowAction::Type {
            element,
            text,
            submit,
        } => {
            put_element(&mut args, element);
            let mut key = args.clone();
            deliverable.check()?;
            keys_free(mode, held_modifiers)?;
            let typed = if breaks_go_as_keys(platform, mode) && text.contains(BREAKS) {
                type_in_pieces(driver, &args, text, mode, deliverable, web).await?
            } else {
                put_text(&mut args, text);
                type_text(driver, args, mode, web).await?
            };
            if !*submit {
                return Ok(typed);
            }
            key["key"] = json!("return");
            // Typing can take a while: the second call is held to the same
            // conditions as the first, at its own moment.
            let pressed = match deliverable
                .check()
                .and_then(|()| keys_free(mode, held_modifiers))
            {
                Ok(()) => one(driver, "press_key", key, mode, ACT_TIMEOUT).await,
                Err(e) => Err(e),
            };
            Ok(match pressed {
                // Both went out: the whole is as sure as its less sure half.
                Ok(pressed) => RawAct {
                    effect: weaker(typed.effect, pressed.effect),
                    submitted: Some(true),
                    ..typed
                },
                // The text went in; return did not. Said as such, and why.
                Err(e) => RawAct {
                    submitted: Some(false),
                    submit_note: Some(e.message),
                    ..typed
                },
            })
        }
        WindowAction::Key { element, chord } => {
            args["key"] = json!(chord.key.driver_name(platform));
            let modifiers = chord.modifiers.driver_names(platform);
            if !modifiers.is_empty() {
                args["modifiers"] = json!(modifiers);
            }
            if let Some(element) = element {
                put_element(&mut args, element);
            }
            #[cfg(target_os = "macos")]
            if mode == ActDelivery::Background && saves(chord) {
                use super::axwin::SaveCommand;
                let command = super::axwin::save_command(pid).await;
                let its_own = menus_are_of(pid, window_id).await;
                let why = match command {
                    SaveCommand::On if !its_own => Some(SAVE_OF_ANOTHER_WINDOW),
                    SaveCommand::On | SaveCommand::Absent => None,
                    SaveCommand::Off => Some(SAVE_TURNED_OFF),
                    SaveCommand::Unread => Some(SAVE_UNREAD),
                };
                if let Some(why) = why {
                    return Err(HelperError::new(
                        HelperErrorCode::BackgroundUnavailable,
                        why,
                    ));
                }
            }
            deliverable.check()?;
            keys_free(mode, held_modifiers)?;
            one(driver, "press_key", args, mode, ACT_TIMEOUT).await
        }
        WindowAction::SetValue { element, value } => {
            put_element(&mut args, element);
            args["value"] = json!(value);
            deliverable.check()?;
            one(driver, "set_value", args, mode, ACT_TIMEOUT).await
        }
        WindowAction::InvokeMenu { path } => {
            // On macOS the driver reads nothing but these three, leaves an
            // application that is not in front in the background, and brings
            // the window forward within one that is. On Linux it brings the
            // window forward only if told to, which a command in a menu that
            // must be opened needs.
            if platform == Platform::Windows {
                return Err(HelperError::new(
                    HelperErrorCode::ActionFailed,
                    "Menus cannot be chosen by title on Windows: click the menu by its ref \
                     instead.",
                ));
            }
            #[cfg(target_os = "macos")]
            menu_in_reach(pid, window_id, path, paste_ok).await?;
            let mut args = json!({ "pid": pid, "window_id": window_id, "path": path });
            if platform == Platform::Linux {
                args["delivery_mode"] = json!(mode.as_str());
            }
            deliverable.check()?;
            one(driver, "invoke_menu", args, mode, ACT_TIMEOUT).await
        }
        WindowAction::SetFrame {
            x,
            y,
            width,
            height,
        } => {
            // What is not given stays as the window is now — read just
            // before, not taken from a listing an earlier move or the person
            // has overtaken.
            let now = listed(driver, pid, window_id)
                .await?
                .get("bounds")
                .and_then(super::ops::rect)
                .ok_or_else(|| {
                    HelperError::new(
                        HelperErrorCode::ActionFailed,
                        "The window's frame could not be read, so it was not moved.",
                    )
                })?;
            let frame = Rect {
                x: x.unwrap_or(now.x),
                y: y.unwrap_or(now.y),
                width: width.unwrap_or(now.width),
                height: height.unwrap_or(now.height),
            };
            // The driver takes the frame alone: no delivery mode — moving a
            // window does not bring it forward.
            let args = json!({
                "pid": pid,
                "window_id": window_id,
                "x": frame.x,
                "y": frame.y,
                "width": frame.width,
                "height": frame.height,
            });
            deliverable.check()?;
            one(driver, "set_window_frame", args, mode, ACT_TIMEOUT).await
        }
        WindowAction::Restore => {
            deliverable.check()?;
            restore(driver, pid, window_id, mode, deliverable).await
        }
    }
}

/// A drag at the front on macOS goes in as real pointer input once the
/// driver has brought the application forward — the application, not the
/// window: the windows the application names as its focused and main ones
/// come forward with it, and the drag lands on whatever is then under the
/// pointer. So it is sent only for the window that is already its
/// application's front one ([`leads_its_app`]). Asked just before the drag.
#[cfg(target_os = "macos")]
async fn front_of_its_app(
    driver: &DriverProc,
    pid: u32,
    window_id: u64,
) -> Result<(), HelperError> {
    let result = driver
        .call(
            "list_windows",
            json!({ "pid": pid, "on_screen_only": false }),
            MEASURE_TIMEOUT,
        )
        .await?;
    if result.is_error {
        return Err(super::ops::tool_error("list_windows", &result));
    }
    let windows = super::ops::parse_windows(super::ops::structured("list_windows", &result)?)?;
    let Some(target) = windows
        .iter()
        .find(|w| w.pid == pid && w.window_id == window_id)
    else {
        return Err(HelperError::new(
            HelperErrorCode::NoSuchWindow,
            "the window is gone",
        ));
    };
    if !target.on_screen {
        return Err(HelperError::new(
            HelperErrorCode::Occluded,
            "The window is not on the screen — minimized, hidden or on another desktop (Space) — \
             and a drag at the front goes wherever the pointer is. computer_restore brings back a \
             minimized window or a hidden application; otherwise ask the user to bring it back.",
        ));
    }
    let (focused, main) = super::axwin::focused_and_main(pid).await;
    if !leads_its_app(&windows, target, [focused, main]) {
        return Err(HelperError::new(
            HelperErrorCode::Occluded,
            "Another window of this application is in front of this one, or is the one the \
             application brings forward, and a drag at the front would land on it — so nothing \
             was sent. Once this window is the application's front one, drag again: ask the user \
             to click it, or bring it forward with a computer_click on it at the front.",
        ));
    }
    Ok(())
}

/// Whether `target`, on the screen, is the window its application brings
/// forward: ahead, in the window server's order, of every other window of
/// the application on the screen; and not behind another the application
/// names as focused or main (`named`). A window on another desktop has no
/// place in that order, and one of those would take the desktop with it: with
/// one there, the application has to name this window.
#[cfg(any(test, target_os = "macos"))]
fn leads_its_app(
    windows: &[codeg_protocol::computer::protocol::RawWindow],
    target: &codeg_protocol::computer::protocol::RawWindow,
    named: [Option<u64>; 2],
) -> bool {
    let others = || {
        windows
            .iter()
            .filter(|w| w.pid == target.pid && w.window_id != target.window_id)
    };
    let behind = others().filter(|w| w.on_screen).any(|w| {
        match (w.z_index, target.z_index) {
            (Some(other), Some(this)) => other > this,
            // Where the order cannot be told, it cannot be ruled out.
            _ => true,
        }
    });
    let elsewhere = others().any(|w| !w.on_screen && w.on_current_space == Some(false));
    let named_this = named.contains(&Some(target.window_id));
    let named_other = named.iter().flatten().any(|id| *id != target.window_id);
    !(behind || named_other || (elsewhere && !named_this))
}

/// Whether a menu command an application shared as a whole may be chosen
/// (macOS): not in the Apple menu or the application menu, which reach past
/// the application — restarting, logging out, Services, hiding every other
/// application — and not one whose shortcut is ⌘V, a paste by another name.
/// A command the walk through the menus as they stand cannot reach — a title
/// missing or met twice, a menu that fills itself only once opened — is
/// refused: what it is cannot be told before it is chosen.
#[cfg(target_os = "macos")]
async fn menu_in_reach(
    pid: u32,
    window_id: u64,
    path: &[String],
    paste_ok: bool,
) -> Result<(), HelperError> {
    use super::axwin::{menu_target, MENU_NO_COMMAND};
    let target = menu_target(pid, path.to_vec()).await;
    let its_own = menus_are_of(pid, window_id).await;
    match target.bar_index {
        None if target.titles.is_empty() => Err(HelperError::new(
            HelperErrorCode::ActionFailed,
            "The application's menu bar could not be read just now, so nothing was chosen. Try \
             again in a moment.",
        )),
        None => Err(HelperError::new(
            HelperErrorCode::ActionFailed,
            format!(
                "The menu bar has no single menu titled \"{}\". {}",
                path.first().map(String::as_str).unwrap_or_default(),
                titles_there(&target.titles)
            ),
        )),
        Some(0 | 1) => Err(HelperError::new(
            HelperErrorCode::BeyondApp,
            "The Apple menu and the application menu reach past the application — restarting, \
             logging out, Services, hiding the others — so nothing in them is chosen for an agent. \
             The application's own shortcuts do what it needs of them (⌘, for its settings, ⌘Q to \
             quit it).",
        )),
        Some(_) if !target.reached => Err(HelperError::new(
            HelperErrorCode::ActionFailed,
            format!(
                "That command cannot be found in the application's menus as they stand: a title \
                 is missing or appears twice, or the menu fills itself only when opened. {}",
                titles_there(&target.titles)
            ),
        )),
        Some(_) => match target.shortcut {
            Some((key, mask))
                if !paste_ok && key.eq_ignore_ascii_case("v") && mask & MENU_NO_COMMAND == 0 =>
            {
                Err(HelperError::new(
                    HelperErrorCode::PasteRefused,
                    "That command pastes (⌘V), and the clipboard is the user's own: what is on it \
                     may not come from any window you may read. Type the text with computer_type \
                     instead.",
                ))
            }
            Some((key, mask)) if saves_by_script(&key, mask, target.enabled) => Err(
                HelperError::new(HelperErrorCode::BackgroundUnavailable, SAVE_TURNED_OFF),
            ),
            Some((key, mask)) if is_save(&key, mask) && !its_own => Err(HelperError::new(
                HelperErrorCode::BackgroundUnavailable,
                SAVE_OF_ANOTHER_WINDOW,
            )),
            _ => Ok(()),
        },
    }
}

/// Whether `pid`'s menus, as they stand, are those of `window_id`: the
/// application names it as both its focused and its main window. With another
/// one there, the driver turns to this one first, and the application then
/// turns its commands on or off anew.
#[cfg(target_os = "macos")]
async fn menus_are_of(pid: u32, window_id: u64) -> bool {
    let (focused, main) = super::axwin::focused_and_main(pid).await;
    names_only(window_id, [focused, main])
}

/// Whether every one of `named` is `window_id`.
#[cfg(any(test, target_os = "macos"))]
fn names_only(window_id: u64, named: [Option<u64>; 2]) -> bool {
    named == [Some(window_id); 2]
}

/// The titles a menu has where one asked for was not found, for the agent to
/// use: a closed menu is not in a snapshot. A menu without any fills itself
/// only when opened.
#[cfg(any(test, target_os = "macos"))]
fn titles_there(titles: &[String]) -> String {
    if titles.is_empty() {
        return "Its items cannot be read while it is closed: click it open, take a new \
                computer_snapshot and choose the item by ref."
            .to_string();
    }
    format!(
        "The titles there: {}. Use one of them exactly.",
        quoted(titles.iter().map(String::as_str), MAX_TITLES)
    )
}

/// The most titles of a menu told at once.
#[cfg(any(test, target_os = "macos"))]
const MAX_TITLES: usize = 40;

/// Whether `chord` is ⌘S alone: in the background the driver chooses the menu
/// command that has it.
#[cfg(any(test, target_os = "macos"))]
fn saves(chord: &codeg_protocol::computer::keys::Chord) -> bool {
    let just_meta = Modifiers {
        meta: true,
        ..Modifiers::default()
    };
    chord.modifiers == just_meta
        && matches!(chord.key, codeg_protocol::computer::keys::Key::Char(c) if c.eq_ignore_ascii_case(&'s'))
}

/// ⌘S, by its keys or as a menu command, with the command turned off
/// ([`saves_by_script`]).
#[cfg(target_os = "macos")]
const SAVE_TURNED_OFF: &str = "Saving (⌘S) is turned off in the application's menu just now — \
     nothing to save, or turned off while the application is in the background — and doing it \
     anyway could have codeg save the document by scripting the application, which macOS would ask \
     the user to allow; so nothing was done. Press ⌘S with computer_press_key and `delivery: \
     \"foreground\"`, where the user allows bringing windows to the front, or ask the user to save.";

/// ⌘S in the background, with no telling whether the command is on.
#[cfg(target_os = "macos")]
const SAVE_UNREAD: &str =
    "Whether saving (⌘S) is turned on in the application's menu could not be \
     read just now, and if it is off, sending it could have codeg save the document by scripting \
     the application; so nothing was done. Try again in a moment, press ⌘S with `delivery: \
     \"foreground\"` where the user allows bringing windows to the front, or ask the user to save.";

/// ⌘S, by its keys or as a menu command, for a window that is not the one the
/// application's menus are of ([`menus_are_of`]).
#[cfg(target_os = "macos")]
const SAVE_OF_ANOTHER_WINDOW: &str =
    "The application has another of its windows in use (or does not say which), so whether saving \
     (⌘S) is turned on for this one cannot be told, and if it is off, sending it could have codeg \
     save the document by scripting the application; so nothing was done. Press ⌘S with \
     computer_press_key and `delivery: \"foreground\"`, where the user allows bringing windows to \
     the front, or ask the user to save.";

/// A drag in the background in an application built on Electron.
#[cfg(target_os = "macos")]
const ELECTRON_DRAG: &str = "This application is built on Electron (or codeg cannot tell that it \
     is not), and in the background a drag reaches one only by a script run inside it, so nothing \
     was sent.";

/// Whether choosing a menu command would have the driver save its document
/// through AppleScript: a command saved by ⌘S alone that is turned off — as
/// an application in the background turns some off. In the background the
/// driver then saves the window's document by scripting the application,
/// which macOS asks the user to allow for the helper. Read just before the
/// command goes: an application the person sends behind in the moment
/// between, and that turns the command off as it goes, is still one the
/// driver may save by script — a request the person can turn down.
#[cfg(any(test, target_os = "macos"))]
fn saves_by_script(key: &str, mask: i64, enabled: Option<bool>) -> bool {
    is_save(key, mask) && enabled == Some(false)
}

/// Whether a menu command's shortcut is ⌘S alone.
#[cfg(any(test, target_os = "macos"))]
fn is_save(key: &str, mask: i64) -> bool {
    key.eq_ignore_ascii_case("s") && mask == 0
}

/// Whether `action` pastes by its key: ⌘V / Ctrl+V and the rest of its
/// kind (`keys::classify`).
pub fn pastes(action: &WindowAction) -> bool {
    match action {
        WindowAction::Key { chord, .. } => {
            codeg_protocol::computer::keys::classify(chord, Platform::current())
                == codeg_protocol::computer::keys::ChordClass::Paste
        }
        // A menu command named for pasting, on every platform; the one
        // whose shortcut is ⌘V is caught on macOS by `menu_in_reach`.
        WindowAction::InvokeMenu { path } => path
            .iter()
            .any(|title| codeg_protocol::computer::keys::names_paste(title)),
        _ => false,
    }
}

/// A paste refused: the clipboard is not what the agent put there.
pub fn paste_refused() -> HelperError {
    HelperError::new(
        HelperErrorCode::PasteRefused,
        "That pastes, and the clipboard holds what the user put there, not what you copied from \
         a window you may read or wrote with computer_clipboard_write. Type the text with \
         computer_type instead, or copy it from a shared window first.",
    )
}

/// The modifiers held over a pointer action, as `platform`'s driver spells
/// them; none, nothing said.
fn put_modifiers(args: &mut Value, modifiers: Modifiers, platform: Platform) {
    let names = modifiers.driver_names(platform);
    if !names.is_empty() {
        args["modifier"] = json!(names);
    }
}

/// Keys and typing sent with the window brought to the front go in as real
/// input, and combine with whatever modifier is held at that moment (see
/// `keystate`): while the person holds one — or where that cannot be told —
/// none is sent. In the background they reach the window alone, and go as
/// asked.
fn keys_free(
    mode: ActDelivery,
    held: impl FnOnce() -> Option<Vec<&'static str>>,
) -> Result<(), HelperError> {
    if mode != ActDelivery::Foreground {
        return Ok(());
    }
    match held() {
        Some(held) if held.is_empty() => Ok(()),
        Some(held) => Err(HelperError::new(
            HelperErrorCode::ActionFailed,
            modifiers_held(&held),
        )),
        None => Err(HelperError::new(
            HelperErrorCode::ActionFailed,
            MODIFIERS_UNKNOWN,
        )),
    }
}

/// What the agent is told where the held modifiers cannot be told.
const MODIFIERS_UNKNOWN: &str = "On this desktop codeg cannot tell whether the user is holding \
     down a modifier key, and keys sent with the window brought to the front would combine with \
     one — so nothing was sent, and retrying will not change that. Leave `delivery` out to send \
     it in the background, or use computer_set_value or a click on an element by ref.";

/// What the agent is told when the person is holding `held` down.
fn modifiers_held(held: &[&str]) -> String {
    let names = match held {
        [] => String::new(),
        [one] => (*one).to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    format!(
        "The user is holding down {names} right now. Keys sent with the window brought to the \
         front go in as real input and would have combined with what they hold, so nothing was \
         sent. Try again in a moment; if this keeps happening, ask the user to let go of {names}."
    )
}

/// The less certain of two effects: confirmed, then unverifiable, then
/// partial, then suspected no-op.
fn weaker(a: ActEffect, b: ActEffect) -> ActEffect {
    let rank = |e: ActEffect| match e {
        ActEffect::Confirmed => 3,
        ActEffect::Unverifiable => 2,
        ActEffect::Partial => 1,
        ActEffect::SuspectedNoop => 0,
    };
    if rank(a) <= rank(b) {
        a
    } else {
        b
    }
}

/// Whether the driver's tool for `action` on `platform` takes a delivery
/// mode: all but macOS's `set_value`, which sets a value through
/// Accessibility alone.
fn takes_delivery(action: &WindowAction, platform: Platform) -> bool {
    !(platform == Platform::Mac && matches!(action, WindowAction::SetValue { .. }))
}

/// Text to type, every character of it (`literal`): the driver otherwise
/// drops closing tags at the end of a text that it takes for an agent's own
/// markup, and a text may well end in some.
fn put_text(args: &mut Value, text: &str) {
    args["text"] = json!(text);
    args["literal"] = json!(true);
}

/// What the driver's `click` presses: one press of the left button said with
/// nothing, a double-click by its count, another button by its name.
fn put_press(args: &mut Value, button: PointerButton, count: u8) -> Result<(), HelperError> {
    match (button, count) {
        (PointerButton::Left, 1) => {}
        (PointerButton::Left, 2) => args["count"] = json!(2),
        (PointerButton::Middle, 1) => args["button"] = json!("middle"),
        (PointerButton::Right, 1) => args["button"] = json!("right"),
        _ => {
            return Err(HelperError::new(
                HelperErrorCode::BadRequest,
                "a click is one or two presses of the left button, or one of another",
            ))
        }
    }
    Ok(())
}

fn put_element(args: &mut Value, element: &ElementRef) {
    args["element_token"] = json!(element_token(element));
}

/// The driver's name for an element: its snapshot's id and its index in that
/// snapshot, as the driver writes them (`s0000002a:7`).
fn element_token(element: &ElementRef) -> String {
    format!("{}:{}", element.snapshot_id, element.index)
}

fn put_target(args: &mut Value, at: &DriverTarget) {
    match at {
        DriverTarget::Element(element) => put_element(args, element),
        DriverTarget::Point(point) => {
            args["x"] = json!(point.x);
            args["y"] = json!(point.y);
        }
    }
}

/// One driver call, delivered as `mode` says (and as `args` already asks),
/// and what it did.
async fn one(
    driver: &DriverProc,
    tool: &str,
    args: Value,
    mode: ActDelivery,
    timeout: Duration,
) -> Result<RawAct, HelperError> {
    let result = driver.call(tool, args, timeout).await?;
    if result.is_error {
        return Err(act_error(tool, mode, &result));
    }
    action_result(tool, mode, &result)
}

/// Typing, and how far it can be vouched for. The driver checks typing by
/// reading the field's value back after the keys; in web content (`web`) —
/// a page, or an application built on Chromium or Electron — that value is
/// not what the page holds: a terminal built on xterm.js empties its input as
/// it takes each key, and an editor's hidden input never shows the text at
/// all. So a read-back there that found none of the text after every key had
/// gone out ([`unread_keys`]) proves nothing either way: the typing is
/// unverifiable, as the driver calls all typing into web content — not a
/// failure, which would hold back the return after it and have the agent
/// type the whole text a second time.
async fn type_text(
    driver: &DriverProc,
    args: Value,
    mode: ActDelivery,
    web: bool,
) -> Result<RawAct, HelperError> {
    let result = driver.call("type_text", args, TYPE_TIMEOUT).await?;
    typed(&result, mode, web)
}

/// The characters that are keys, not text: a line break and a tab.
const BREAKS: [char; 3] = ['\n', '\r', '\t'];

/// The most pieces one text is typed in ([`type_in_pieces`]): each is a call
/// of its own, and one request to the helper must end in a few minutes.
const MAX_PIECES: usize = 256;

/// How long typing a text in pieces goes on before what is left is not sent:
/// under the bound codeg holds a request to, with a piece's own time to spare.
const PIECES_DEADLINE: Duration = Duration::from_secs(120);

/// Whether line breaks and tabs in a text go as the return and tab keys
/// between runs of text without them, rather than inside the text: on macOS
/// in the background. There the driver first inserts the text through
/// Accessibility, and when the field's value then does not hold it word for
/// word — as no single-line field holds a line break — it types the whole
/// text again as keys, line breaks pressed as return: the text twice, and a
/// submit in between. Its keys, at the front and on the other platforms,
/// press a line break as return already.
fn breaks_go_as_keys(platform: Platform, mode: ActDelivery) -> bool {
    platform == Platform::Mac && mode == ActDelivery::Background
}

/// One part of a text typed in pieces: a run of text, or a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Piece<'a> {
    Text(&'a str),
    Key(&'static str),
}

/// `text` cut at its line breaks and tabs: the runs between them, and each
/// one as its key — a CR LF pair is one line break.
fn pieces(text: &str) -> Vec<Piece<'_>> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let key = match bytes[i] {
            b'\n' | b'\r' => Some("return"),
            b'\t' => Some("tab"),
            _ => None,
        };
        if let Some(key) = key {
            if start < i {
                out.push(Piece::Text(&text[start..i]));
            }
            out.push(Piece::Key(key));
            if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                i += 1;
            }
            start = i + 1;
        }
        i += 1;
    }
    if start < bytes.len() {
        out.push(Piece::Text(&text[start..]));
    }
    out
}

/// `text`'s [`pieces`], when there are at most [`MAX_PIECES`] of them.
fn pieces_in_reach(text: &str) -> Result<Vec<Piece<'_>>, HelperError> {
    let pieces = pieces(text);
    if pieces.len() > MAX_PIECES {
        return Err(HelperError::new(
            HelperErrorCode::ActionFailed,
            format!(
                "That text has too many line breaks and tabs to type in one call here: each goes \
                 as a key of its own, and at most {MAX_PIECES} runs of text and keys go in one \
                 call. Nothing was typed; send it in parts of fewer lines."
            ),
        ));
    }
    Ok(pieces)
}

/// Type `text` as its [`pieces`], into the element `base` names: each run
/// with `type_text`, each line break or tab with `press_key`, one after the
/// other and each held to what must still hold at its own moment. What
/// they did is as sure as the least sure of them; one that fails after
/// others went in says so — what came before it is in the field. A text of
/// more than [`MAX_PIECES`] is refused before any of it goes, and one still
/// going after [`PIECES_DEADLINE`] stops there.
async fn type_in_pieces(
    driver: &DriverProc,
    base: &Value,
    text: &str,
    mode: ActDelivery,
    deliverable: &Delivery,
    web: bool,
) -> Result<RawAct, HelperError> {
    let pieces = pieces_in_reach(text)?;
    let started = tokio::time::Instant::now();
    let mut sent: Option<RawAct> = None;
    for piece in pieces {
        let ready = match &sent {
            // The first piece goes as the action was checked to.
            None => Ok(()),
            Some(_) if started.elapsed() > PIECES_DEADLINE => Err(HelperError::new(
                HelperErrorCode::ActionFailed,
                "Typing it a line at a time took longer than two minutes, so the rest was not \
                 sent.",
            )),
            Some(_) => deliverable.check(),
        };
        let step = match ready {
            Err(e) => Err(e),
            Ok(()) => match piece {
                Piece::Text(run) => {
                    let mut args = base.clone();
                    put_text(&mut args, run);
                    type_text(driver, args, mode, web).await
                }
                Piece::Key(key) => {
                    let mut args = base.clone();
                    args["key"] = json!(key);
                    one(driver, "press_key", args, mode, ACT_TIMEOUT).await
                }
            },
        };
        sent = Some(match (sent, step) {
            (None, Ok(now)) => now,
            (Some(before), Ok(now)) => RawAct {
                effect: weaker(before.effect, now.effect),
                ..before
            },
            (None, Err(e)) => return Err(e),
            (Some(_), Err(e)) => {
                return Err(HelperError {
                    message: format!(
                        "Only part of the text was typed: what came before this went in. {} \
                         Take a new computer_snapshot to see what arrived before typing the \
                         rest.",
                        e.message
                    ),
                    ..e
                })
            }
        });
    }
    sent.ok_or_else(|| HelperError::new(HelperErrorCode::BadRequest, "there is no text to type"))
}

/// What the driver's answer to typing says came of it (see [`type_text`]).
fn typed(result: &ToolCallResult, mode: ActDelivery, web: bool) -> Result<RawAct, HelperError> {
    if !result.is_error {
        return action_result("type_text", mode, result);
    }
    match unread_keys(result) {
        Some(route) if web => Ok(RawAct {
            effect: ActEffect::Unverifiable,
            route: Some(route),
            submitted: None,
            submit_note: None,
            element_frame: None,
            window_frame: None,
            clipboard: None,
        }),
        _ => Err(act_error("type_text", mode, result)),
    }
}

/// The route of keys the driver sent in full and then found none of in the
/// field's value: its "type_text incomplete" with nothing delivered, from a
/// path that sends every key before it reads back — as input at the front, or
/// posted to the application. `None` for any other answer, and above all for
/// part of the text found: a field whose value showed that much is one that
/// can be read, and the rest did not reach it in time.
fn unread_keys(result: &ToolCallResult) -> Option<ActRoute> {
    if result.code() != Some("type_text_incomplete") {
        return None;
    }
    let said = result.structured.as_ref()?;
    if said.get("delivered_chars").and_then(Value::as_u64) != Some(0) {
        return None;
    }
    match said.get("path").and_then(Value::as_str)? {
        "key_events_fg" => Some(ActRoute::GlobalInput),
        "key_events" => Some(ActRoute::SyntheticEvents),
        _ => None,
    }
}

/// Read the driver's closed action result: how far it can vouch for the
/// action, and the route it took. One it refused without calling it an
/// error says why by code (`error.code`), read as any refusal is.
fn action_result(
    tool: &str,
    mode: ActDelivery,
    result: &ToolCallResult,
) -> Result<RawAct, HelperError> {
    let structured = result.structured.as_ref();
    let effect = structured
        .and_then(|s| s.get("effect"))
        .and_then(Value::as_str);
    // macOS: a value read back as set, which the application then undid as
    // the edit ended, or may not have taken as an edit at all.
    let kept = !matches!(
        structured
            .and_then(|s| s.get("committed"))
            .and_then(Value::as_str),
        Some("not_committed" | "unproven")
    );
    let effect = match effect {
        Some("confirmed") if kept => ActEffect::Confirmed,
        Some("partial") => ActEffect::Partial,
        Some("suspected_noop") => ActEffect::SuspectedNoop,
        Some("refused") => {
            return Err(match result.code() {
                Some(_) => act_error(tool, mode, result),
                None => HelperError::new(
                    HelperErrorCode::ActionFailed,
                    format!("The application refused the {tool}."),
                ),
            })
        }
        // Delivered, and nothing said what came of it.
        _ => ActEffect::Unverifiable,
    };
    let route = structured
        .and_then(|s| s.get("route"))
        .cloned()
        .and_then(|r| serde_json::from_value::<ActRoute>(r).ok());
    Ok(RawAct {
        effect,
        route,
        submitted: None,
        submit_note: None,
        element_frame: None,
        window_frame: None,
        clipboard: None,
    })
}

/// The window class Chromium gives its windows on Windows
/// (`Chrome_WidgetWin_1`), as the driver names a refused target's.
const CHROMIUM_WINDOW_CLASS: &str = "Chrome_WidgetWin_";

/// Typing by ref refused in the background by an application built on
/// Chromium or Electron (macOS): the driver cannot hand such a field the
/// page's own focus from its accessibility element, and refuses before
/// typing anywhere else (`escalation.recommended: "px"`). Its keys are not
/// refused with it — they go in the background to what has focus — and words
/// that said otherwise had agents give up on pressing return.
const WEB_TYPING_REFUSED: &str = "This application is built on Chromium or Electron: typing into \
     its fields does not go in the background, so nothing was typed, and trying again in the \
     background will not change that. Keys are another matter: computer_press_key presses \
     return, tab and the others here in the background, on an element by ref or on whatever has \
     focus. computer_set_value may fill a plain field as it is.";

/// The way the driver recommends going on after a refusal.
fn recommended(result: &ToolCallResult) -> Option<&str> {
    result
        .structured
        .as_ref()?
        .pointer("/escalation/recommended")?
        .as_str()
}

/// What the agent is told when the driver would not send the input in the
/// background. A key or text is refused for the application as a whole —
/// aimed at an element by ref as much as at the window, and every time — so
/// the words say what still reaches it in the background, rather than
/// suggest a ref. On Windows the commonest such application is one built on
/// Chromium, which drops every key that does not come from the front; the
/// driver names it by its window class. On macOS such an application refuses
/// typing alone ([`WEB_TYPING_REFUSED`]). Two refusals are of another kind: on
/// Windows an application's accessibility interface that did not finish a
/// click it may already have acted on (`effect: "unverifiable"`), and on
/// Linux background input that goes through `/dev/uinput`, which the
/// session cannot write. On macOS the driver names some refusals by their
/// reason — a window server that will not let it act in the background, a
/// drag that turned out to be a drag-and-drop, an application that reads
/// the real pointer — and a drag or a menu command has words of its own.
/// Whether the front is to be had is the person's setting, which codeg
/// knows and adds to these words.
fn background_refusal(tool: &str, result: &ToolCallResult) -> String {
    let said = |key: &str| {
        result
            .structured
            .as_ref()
            .and_then(|s| s.get(key))
            .and_then(Value::as_str)
    };
    if said("effect") == Some("unverifiable") {
        return "The application's accessibility interface did not finish that action, and it \
                may have gone through even so. Read the window (computer_snapshot or \
                computer_screenshot) before trying it again."
            .to_string();
    }
    if result.code() == Some("uinput_unavailable") || said("cause") == Some("uinput_unavailable") {
        return "This Linux desktop takes such input in the background only through \
                /dev/uinput, which codeg cannot use here, so nothing was sent."
            .to_string();
    }
    // macOS: what the driver says of the refusal itself, by name.
    match said("reason") {
        Some("windowserver_connection_invalid") => return WINDOW_SERVER_REFUSED.to_string(),
        Some("drag_and_drop_session") => return DRAG_AND_DROP.to_string(),
        Some("pointer_reading_toolkit") => return POINTER_READING_TOOLKIT.to_string(),
        Some("popup_menu_would_raise_window") if tool != "set_value" => {
            return POPUP_WOULD_RAISE.to_string()
        }
        Some("popup_menu_would_raise_window") => return OPTION_WOULD_RAISE.to_string(),
        Some("context_menu_would_raise_window") => return CONTEXT_MENU_WOULD_RAISE.to_string(),
        _ => {}
    }
    let why = result
        .structured
        .as_ref()
        .and_then(|s| s.pointer("/escalation/reason"))
        .and_then(Value::as_str)
        .unwrap_or("");
    // macOS: a shortcut goes to the menu command that has it, which is off.
    if tool == "press_key" && why.contains("keeps this menu item disabled") {
        return SHORTCUT_OFF_IN_BACKGROUND.to_string();
    }
    if matches!(tool, "click" | "drag") && why.contains("modifier") {
        return MODIFIERS_NEED_THE_FRONT.to_string();
    }
    match tool {
        "drag" => {
            return "This application does not take a drag in the background, so nothing was \
                    sent."
                .to_string()
        }
        "invoke_menu" => return MENU_OFF_IN_BACKGROUND.to_string(),
        "set_value" => {
            return "This application does not take that value in the background, so nothing was \
                    changed. Type into the element with computer_type, or choose with clicks."
                .to_string()
        }
        _ => {}
    }
    if !matches!(tool, "press_key" | "type_text") {
        return "This application does not take that kind of input in the background. Try an \
                element by ref, or computer_set_value."
            .to_string();
    }
    if tool == "type_text" && recommended(result) == Some("px") {
        return WEB_TYPING_REFUSED.to_string();
    }
    let mut words = "This application takes no key presses or typing while it is in the \
                     background, so nothing was sent — and trying again in the background, by \
                     ref or not, will not change that. Fill a field with computer_set_value \
                     instead, and click by ref what the key would have done (a search or submit \
                     button, in place of return), or ask the user to press it."
        .to_string();
    let chromium = result
        .structured
        .as_ref()
        .and_then(|s| s.get("target_class"))
        .and_then(Value::as_str)
        .is_some_and(|class| class.starts_with(CHROMIUM_WINDOW_CLASS));
    if chromium {
        words.push_str(
            " On Windows no application built on Chromium takes keys in the background: Edge, \
             Chrome, VS Code and other Electron apps. For a web page, codeg's own browser (the \
             browser_* tools) does.",
        );
    }
    words
}

/// macOS: the window server refused the driver the connection it acts on a
/// window in the background through — for the life of that driver.
const WINDOW_SERVER_REFUSED: &str = "macOS's window server refused codeg's driver the connection \
     it needs to act on a window in the background, so nothing was sent — and no click, drag or \
     key will go in the background until the driver starts again (switching computer use off and \
     on starts it again). A click on an element by ref, or computer_set_value, may still work.";

/// macOS: a drag the driver let go of at once, having found it began a
/// drag-and-drop — after the press and part of the path went out.
const DRAG_AND_DROP: &str = "That drag began a drag-and-drop — moving a file, reordering a list, \
     dragging content — which macOS completes only with the real pointer, so it was let go at \
     once and nothing was dropped; what it was pressed on may have reacted. Look at the window \
     before trying again.";

/// macOS: an application that reads where the real pointer is (one built on
/// Tk, or LibreOffice's toolkit), which a click or drag at a point in the
/// background does not move.
const POINTER_READING_TOOLKIT: &str = "This application reads where the real pointer is, so a \
     click or drag at a point does not reach it in the background; nothing was sent. A click on \
     an element by ref may.";

/// macOS: a menu command the application has turned off while it is in the
/// background. The front is not codeg's to offer here — a menu command
/// never comes forward — so the words say what is left.
const MENU_OFF_IN_BACKGROUND: &str = "That menu command is turned off while its application is \
     in the background, so it was not chosen. Its keyboard shortcut may do it — computer_press_key, \
     with `delivery: \"foreground\"` where the user allows bringing windows to the front — or ask \
     the user to choose it.";

/// Keys held over a click or a drag, which only real input carries.
const MODIFIERS_NEED_THE_FRONT: &str = "Keys can be held down over a click or a drag only with \
     the window at the front, so nothing was sent.";

/// macOS: a shortcut whose menu command the application has turned off.
const SHORTCUT_OFF_IN_BACKGROUND: &str = "The application's menu has the command for that \
     shortcut turned off while it is in the background, so nothing was sent: it may be turned off \
     anyway (nothing selected, nothing to undo), or only until the application is in front.";

/// macOS: a pop-up menu that, opened, brings its window over the user's.
const POPUP_WOULD_RAISE: &str = "Opening that pop-up menu would bring its window over the one the \
     user is in, so nothing was sent. Choose the option without opening it: computer_set_value on \
     the element, with the option's text.";

/// macOS: an option that is chosen only by opening its menu, which would.
const OPTION_WOULD_RAISE: &str = "That option can be chosen here only by opening the pop-up menu, \
     which would bring its window over the one the user is in, so nothing was changed.";

/// macOS: a context menu that, opened, brings its window over the user's.
const CONTEXT_MENU_WOULD_RAISE: &str = "Opening a context menu there would bring its window over \
     the one the user is in, so nothing was sent. The same command may be in the application's \
     menus (computer_invoke_menu) or have a keyboard shortcut (computer_press_key).";

/// The keys could not be sent to this window in the background: its
/// application would not confirm it as the window they go to (macOS).
const KEY_WINDOW_UNCONFIRMED: &str = "Its application would not confirm this window as the one \
     its keys go to, and in the background they could have reached another of its windows — or a \
     sheet or panel it has open — instead, so nothing was sent.";

/// Said when the driver holds no capture of the window to aim a point by:
/// its latest snapshot of the window has none. The helper then takes a
/// snapshot, which captures the window, and tries once more
/// ([`needs_capture`]); these words reach the agent only if that fails too.
const NO_CAPTURE: &str = "The window has no capture to aim a point by just now, so nothing was \
     sent. Take a new computer_screenshot and use a point from it.";

/// Whether `error` is the driver holding no capture of the window to aim a
/// point by: nothing was sent, and a snapshot gives it one.
pub fn needs_capture(error: &HelperError) -> bool {
    error.code == HelperErrorCode::StaleRef && error.message == NO_CAPTURE
}

/// A window whose application runs with more rights than the driver: no
/// input reaches it, whichever way it is sent.
const HIGHER_RIGHTS: &str = "That window's application runs with more rights than codeg (as \
     administrator), and Windows lets no input from codeg reach it, in the background or at the \
     front. Nothing was sent; ask the user to do this step.";

/// A call with the window brought to the front that failed before any input
/// went out.
const FRONT_NOT_HAD: &str = "The window could not be brought to the front just now, so nothing \
     was sent. Try again in a moment; if it keeps failing, ask the user to do this step.";

/// A call with the window brought to the front that failed with its input
/// sent, or perhaps sent.
const FRONT_LOST: &str = "This action, with the window brought to the front, did not finish \
     cleanly, so whether it went through cannot be told — it may have. Read the window \
     (computer_snapshot or computer_screenshot) before doing it again: repeating it blindly could \
     do it twice.";

/// Typing with the window brought to the front that stopped partway.
const FRONT_TYPED_PART: &str = "The window lost the front, or stopped taking the keys, partway \
     through the typing: part of the text may have gone in — the last key perhaps into the window \
     the user was in — and the rest was not sent. Take a new computer_snapshot to see what \
     arrived before typing the rest: typing it all again could type part of it twice.";

/// How the driver begins, on Windows, a failure at the front that came after
/// some of the input went out: the window gave up the front, stopped reading
/// the keys, or Windows took only some of the events. (`input interrupted` is
/// macOS's as well.)
const FRONT_PARTWAY: [&str; 7] = [
    "foreground_lost",
    "text_delivery_stalled",
    "SendInput inserted",
    "input_delivery_stalled",
    "input interrupted",
    "foreign window holds the foreground",
    "SendInput did not insert",
];

/// What the driver says, word for word, only of a front it failed to have
/// before any input went out: on Windows its `foreground_unavailable: …`
/// texts that say so in one way or another; on macOS the activation that came
/// before the keys or the click. A failure said any other way may have come
/// after.
const NOTHING_SENT: [&str; 13] = [
    "no input was sent",
    "nothing was sent",
    "nothing was focused",
    "no mouse input was sent",
    "no mouse buttons or modifiers were sent",
    "no keyboard input was sent",
    "before pointer input",
    "desktop target not active",
    "target lost foreground before element focus",
    "foreground HID delivery is unavailable",
    "could not resolve target window for foreground HID delivery",
    "rejected foreground HID activation",
    "did not become focused for foreground HID delivery",
];

/// What to say of a call with the window brought to the front that the
/// driver could not deliver; `None` for any other failure. On Windows the
/// driver says it in words, not codes (`foreground_unavailable: …` when the
/// window was not, or did not stay, at the front; `UIPI: …` for an
/// application running with more rights than it); on macOS by the code
/// `delivery_failed`, or `foreground_unavailable` for a click at a point; on
/// Linux by `foreground_unavailable` or, for a window manager that did not
/// answer in time, `foreground_timeout`. Only a failure the driver says came
/// before any input went out — in words, or by the effect `refused` — is one
/// to simply try again: a click it found the
/// window gone from the front *after* may well have landed — and on Windows
/// it says of some ([`FRONT_PARTWAY`]) that part of the input went out.
fn front_failure(tool: &str, result: &ToolCallResult) -> Option<&'static str> {
    let (code, text) = (result.code().unwrap_or(""), result.text());
    let refused = result
        .structured
        .as_ref()
        .and_then(|s| s.get("effect"))
        .and_then(Value::as_str)
        == Some("refused");
    let text = text.trim_start();
    // By its code, input the driver stopped before it began.
    if code == "input_interrupted" {
        None
    } else if text.starts_with("UIPI") {
        Some(HIGHER_RIGHTS)
    } else if FRONT_PARTWAY.iter().any(|said| text.starts_with(said)) {
        Some(if tool == "type_text" {
            FRONT_TYPED_PART
        } else {
            FRONT_LOST
        })
    } else if matches!(
        code,
        "delivery_failed" | "foreground_unavailable" | "foreground_timeout"
    ) || text.starts_with("foreground_unavailable")
        || text.starts_with("foreground_timeout")
    {
        if refused || NOTHING_SENT.iter().any(|said| text.contains(said)) {
            Some(FRONT_NOT_HAD)
        } else {
            Some(FRONT_LOST)
        }
    } else {
        None
    }
}

/// An action that failed with the driver unable to say whether it went
/// through.
const MAY_HAVE_GONE: &str = "Whether that went through cannot be told — it may have. Read the \
     window (computer_snapshot or computer_screenshot) before doing it again: repeating it blindly \
     could do it twice.";

/// Whether the driver says of an action that failed that it may have gone
/// through even so: by its code, by the state or the effect it gives it, or
/// — on Windows, and for input whose clean-up failed — only in words.
pub(super) fn may_have_gone(result: &ToolCallResult) -> bool {
    const CODES: [&str; 5] = [
        "save_indeterminate",
        "action_outcome_mismatch",
        "typed_output_mismatch",
        "tool_output_invalid",
        "foreground_partial_unknown",
    ];
    const SAID: [&str; 18] = [
        "input_delivery_stalled",
        "input interrupted",
        "foreign window holds the foreground",
        "SendInput did not insert",
        "may still be held",
        "may have been ",
        "may have applied",
        "may have executed",
        "may already have ",
        "input may have started",
        "may have gone",
        "may have reached",
        "may have taken effect",
        "was sent, but",
        "outcome is unknown",
        "after button-down",
        "typing stopped",
        "type_text stopped",
    ];
    let code = result.code().unwrap_or("");
    let said = |key: &str| {
        result
            .structured
            .as_ref()
            .and_then(|s| s.get(key))
            .and_then(Value::as_str)
    };
    let text = result.text();
    code != "input_interrupted"
        && (CODES.contains(&code)
            || said("execution_state") == Some("unknown")
            || matches!(said("effect"), Some("indeterminate" | "unverifiable"))
            || SAID.iter().any(|s| text.contains(s)))
}

/// A refused action, by the driver's code, in words for the agent. Only where
/// the driver's own text is the useful part (an action that was tried and
/// failed) is it passed on, shortened. `mode` is how the call was delivered:
/// the front fails in ways of its own.
fn act_error(tool: &str, mode: ActDelivery, result: &ToolCallResult) -> HelperError {
    let code = result.code().unwrap_or("");
    let error = |code: HelperErrorCode, words: &str| HelperError::new(code, words);
    if mode == ActDelivery::Foreground {
        if let Some(words) = front_failure(tool, result) {
            return error(HelperErrorCode::ActionFailed, words);
        }
    }
    match code {
        "stale_element_token" | "invalid_element_token" | "conflicting_element_target" => error(
            HelperErrorCode::StaleRef,
            "That ref is from a snapshot this window has moved past. Take a new \
             computer_snapshot and use a ref from it.",
        ),
        "screenshot_context_missing" => error(HelperErrorCode::StaleRef, NO_CAPTURE),
        "px_frame_mismatch" => error(
            HelperErrorCode::StaleRef,
            "The window changed while the point was being placed. Take a new \
             computer_screenshot and use a point from it.",
        ),
        "window_not_found"
        | "window_target_not_found"
        | "window_id_not_found"
        | "owner_pid_mismatch"
        | "window_owner_pid_mismatch"
        | "window_target_mismatch"
        | "px_window_not_found" => error(HelperErrorCode::NoSuchWindow, "the window is gone"),
        "element_outside_target_window" => error(
            HelperErrorCode::OutOfTarget,
            "That element is not part of this window — a menu or panel of the application's \
             own, perhaps. Only what is inside the shared window can be acted on.",
        ),
        "point_outside_window" => error(
            HelperErrorCode::OutOfTarget,
            "That point is outside the window as it is now, so nothing was sent. Take a new \
             computer_screenshot and use a point from it.",
        ),
        // A menu or a list of its own, open over the point (macOS).
        "target_occluded" if covered_by_its_own(result) => error(
            HelperErrorCode::Occluded,
            "A menu or pop-up of the same application is open over that point, so nothing was \
             sent. Choose from it by ref (computer_snapshot), or close it with escape first.",
        ),
        "target_occluded" => error(
            HelperErrorCode::Occluded,
            "Another application's window is over that point, and the click would land on it \
             instead, so nothing was sent. Click an element by ref, or ask the user to move the \
             window that is in the way.",
        ),
        "off_space_or_ax_unresolved" => error(
            HelperErrorCode::Occluded,
            "The window is on another desktop (Space), or its contents cannot be reached right \
             now. Ask the user to bring it onto the current desktop.",
        ),
        "element_not_visible" => error(
            HelperErrorCode::Occluded,
            "That element is not in sight — scrolled out of view, covered, or changed since the \
             snapshot — so nothing was sent. Scroll to it or clear what is over it, take a new \
             computer_snapshot and use a ref from it.",
        ),
        "minimized_or_hidden_window" | "window_minimized" => error(
            HelperErrorCode::Occluded,
            "The window is minimized or its application is hidden, so pointer and key input \
             cannot reach it. Such a window (computer_list_windows marks it minimized or hidden) \
             comes back with computer_restore — the user will see it — and then this can be \
             tried again. A click on an element by ref, or computer_set_value, may work as it \
             is.",
        ),
        "same_pid_keyboard_ambiguity" => error(
            HelperErrorCode::Occluded,
            "Its application has other windows open that the keys could reach instead, so no \
             keys are sent in the background. Use computer_set_value on the field, or a click \
             on an element by ref — or ask the user to close the application's other windows.",
        ),
        "popup_keyboard_grab" => error(
            HelperErrorCode::ActionFailed,
            "A pop-up of the application — a menu or a list — holds the keyboard, so the keys \
             were not sent. Choose from it or close it first, then try again.",
        ),
        "wm_chord_unavailable" => error(
            HelperErrorCode::ActionFailed,
            "The desktop's window manager takes that key combination for itself, so it was not \
             sent to the window.",
        ),
        // Refused in the background, and not for want of rights: the front
        // may take it, where the person allows it.
        "background_unavailable"
        | "background_occluded"
        | "background_pointer_failed"
        | "uinput_unavailable"
        | "SCREEN_SHARING_REQUIRES_FOREGROUND_HID" => error(
            HelperErrorCode::BackgroundUnavailable,
            &background_refusal(tool, result),
        ),
        // The front would be refused as well.
        "background_uipi_blocked" => error(HelperErrorCode::ActionFailed, HIGHER_RIGHTS),
        "input_delivery_unavailable" => error(
            HelperErrorCode::ActionFailed,
            "This window takes no typing from codeg: Windows can accept it without it ever \
             reaching the prompt, so it is not sent, in the background or at the front. Ask the \
             user to type it, or run the command another way.",
        ),
        // Too long — or, once some of it was tried another way, unsure.
        "type_text_synthesis_budget_exceeded" if !may_have_gone(result) => {
            let chunk = result
                .structured
                .as_ref()
                .and_then(|s| s.get("max_chunk_chars"))
                .and_then(Value::as_u64);
            error(
                HelperErrorCode::ActionFailed,
                &match chunk {
                    Some(n) => format!(
                        "That is more text than can be typed in one call here; nothing was typed. \
                         Send at most {n} characters at a time."
                    ),
                    None => "That is more text than can be typed in one call here; nothing was \
                             typed. Send it in smaller pieces."
                        .to_string(),
                },
            )
        }
        "type_text_incomplete" => error(
            HelperErrorCode::ActionFailed,
            "Only part of the text was typed. Take a new computer_snapshot to see what \
             arrived before typing the rest.",
        ),
        "input_busy" => error(
            HelperErrorCode::ActionFailed,
            "The window is busy with other input. Try again in a moment.",
        ),
        "user_busy" => error(
            HelperErrorCode::ActionFailed,
            "The user is typing or dragging just now, and this would have come in between, so \
             nothing was sent. Try the same action again in a few seconds.",
        ),
        "input_interrupted" => error(
            HelperErrorCode::ActionFailed,
            "Something else changed on the desktop just as this was to go, so nothing was sent. \
             Try again in a moment.",
        ),
        "screen_locked" => error(
            HelperErrorCode::Paused,
            "The screen is locked, or its screen saver is on, so nothing was sent. Ask the user \
             to unlock it.",
        ),
        "security_prompt_protected" => error(
            HelperErrorCode::ActionFailed,
            "That is a security prompt of the system's — a password or a permission it asks the \
             user for — and answering it is left to them, so nothing was sent. Ask the user to.",
        ),
        "element_disabled" => error(
            // macOS: some are turned off only while the application is behind.
            match recommended(result) {
                Some("foreground") if mode == ActDelivery::Background => {
                    HelperErrorCode::BackgroundUnavailable
                }
                _ => HelperErrorCode::ActionFailed,
            },
            "That element, or its window, is disabled just now, so nothing was sent. A dialog \
             may be open over the window, or something has to be selected or filled in first: \
             take a new computer_snapshot to see.",
        ),
        "app_unresponsive" | "app_running_element_action" => error(
            HelperErrorCode::ActionFailed,
            "The application is not answering just now — still busy with the last action, \
             perhaps — so nothing was sent. Try again in a moment.",
        ),
        "window_scope_unproven" => error(
            HelperErrorCode::StaleRef,
            "Whether that element is still part of this window cannot be told, so nothing was \
             sent. Take a new computer_snapshot and use a ref from it.",
        ),
        "select_menu_would_raise_window" => {
            error(HelperErrorCode::BackgroundUnavailable, POPUP_WOULD_RAISE)
        }
        "set_value_unavailable" => error(
            HelperErrorCode::ActionFailed,
            "That element's value cannot be set directly here; nothing was changed. Type into it \
             with computer_type, or choose with clicks.",
        ),
        // Windows: the old text is gone, and part of the new may stand.
        "write_not_applied"
            if result
                .structured
                .as_ref()
                .and_then(|s| s.get("effect"))
                .and_then(serde_json::Value::as_str)
                == Some("mismatch") =>
        {
            error(
                HelperErrorCode::ActionFailed,
                "The element took the new value but does not hold it as given — it may hold only \
                 part of it, as where its length is limited — and what it held before is gone. \
                 Look at the window before doing anything more to it.",
            )
        }
        "write_not_applied" => error(
            HelperErrorCode::ActionFailed,
            "The application took the new value without keeping it: the element still holds \
             what it had, so nothing changed. Type into it with computer_type, or choose with \
             clicks.",
        ),
        "option_not_found" => error(HelperErrorCode::ActionFailed, &no_such_option(result)),
        "file_name_needs_rename" => error(HelperErrorCode::ActionFailed, &not_renamed(result)),
        "window_not_key" | "target_focus_unconfirmed" => error(
            HelperErrorCode::BackgroundUnavailable,
            KEY_WINDOW_UNCONFIRMED,
        ),
        "element_bounds_unavailable" => error(
            HelperErrorCode::ActionFailed,
            "Where that element is cannot be read, or something else is at that place, so it was \
             not clicked. Click a point on it from a computer_screenshot, or an element inside it.",
        ),
        "ax_timeout" => error(
            HelperErrorCode::ActionFailed,
            "The application did not finish the action in time, so whether it went through \
             cannot be told — it may have. Read the window (computer_snapshot or \
             computer_screenshot) before doing it again.",
        ),
        "modified_pointer_unavailable" => error(
            HelperErrorCode::ActionFailed,
            "Keys cannot be held down through that pointer action on this desktop, so nothing \
             was sent. Do it without modifiers.",
        ),
        // Arguments codeg built and the driver does not take: a fault here,
        // not in what the agent asked.
        "invalid_arguments" => {
            tracing::error!(
                target: "codeg_lib::computer::helper::act",
                "the driver refused the {tool} codeg built: {}",
                result.text()
            );
            error(
                HelperErrorCode::ActionFailed,
                &format!(
                    "The driver did not take the {tool} as codeg sent it, so nothing was sent. \
                     That is a fault in codeg, not in the request — trying again will not help. \
                     Tell the user."
                ),
            )
        }
        "screen_recording_permission_denied" => {
            HelperError::permission_missing(OsPermission::ScreenRecording)
        }
        "permission_denied" | "accessibility_permission_denied" | "tcc_permission_denied" => {
            HelperError::permission_missing(OsPermission::Accessibility)
        }
        _ => {
            let text = result.text();
            let text: String = text.chars().take(300).collect();
            // Linux: typing that stopped after some of the characters went
            // in, which the driver says only in words.
            if let Some((typed, of)) = typed_count(&text).filter(|(typed, _)| *typed > 0) {
                return error(
                    HelperErrorCode::ActionFailed,
                    &format!(
                        "Only part of the text was typed — {typed} of {of} characters — before \
                         the rest could not be: {} Take a new computer_snapshot to see what \
                         arrived before typing the rest.",
                        text.trim()
                    ),
                );
            }
            if may_have_gone(result) {
                let front = mode == ActDelivery::Foreground && tool == "type_text";
                let words = if front {
                    FRONT_TYPED_PART
                } else {
                    MAY_HAVE_GONE
                };
                return error(HelperErrorCode::ActionFailed, words);
            }
            // Not told as something that did not happen: the driver may have
            // done part of it before it failed (deleted the old text, moved a
            // slider some of the way) without saying so.
            const LOOK: &str = "Look at the window before doing it again.";
            error(
                HelperErrorCode::ActionFailed,
                &if text.trim().is_empty() {
                    format!("The {tool} failed. {LOOK}")
                } else {
                    format!("The {tool} failed: {}\n{LOOK}", text.trim())
                },
            )
        }
    }
}

/// Whether what the driver found over a point is of the target's own
/// application.
fn covered_by_its_own(result: &ToolCallResult) -> bool {
    let number = |key: &str| {
        result
            .structured
            .as_ref()
            .and_then(|s| s.get(key))
            .and_then(Value::as_u64)
    };
    number("covering_pid").is_some_and(|covering| number("pid") == Some(covering))
}

/// The `K` and `N` of the driver's "typed K of N characters", wherever in
/// its words it says it.
fn typed_count(text: &str) -> Option<(u64, u64)> {
    let number = |s: &str| -> Option<(u64, usize)> {
        let digits = s.bytes().take_while(u8::is_ascii_digit).count();
        Some((s[..digits].parse().ok()?, digits))
    };
    text.match_indices("typed ").find_map(|(at, said)| {
        let rest = &text[at + said.len()..];
        let (typed, used) = number(rest)?;
        let rest = rest[used..].strip_prefix(" of ")?;
        let (of, used) = number(rest)?;
        rest[used..]
            .starts_with(" characters")
            .then_some((typed, of))
    })
}

/// The options a pop-up menu or list has, as the driver listed them, for a
/// value it has none of: at most [`MAX_OPTIONS`] of them, each cut short.
fn no_such_option(result: &ToolCallResult) -> String {
    const MAX_OPTIONS: usize = 20;
    let options: Vec<&str> = result
        .structured
        .as_ref()
        .and_then(|s| s.get("options"))
        .and_then(Value::as_array)
        .map(|options| options.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let said = "That pop-up menu or list has no option by that name, so nothing was changed.";
    if options.is_empty() {
        return format!(
            "{said} Open it with a click to see its options (computer_snapshot), then use one of \
             them exactly."
        );
    }
    let listed = quoted(options.into_iter(), MAX_OPTIONS);
    format!("{said} Its options: {listed}. Use one of them exactly.")
}

/// `names` in quotes, one after the other: at most `most` of them, each cut
/// short, and how many more there are.
fn quoted<'a>(names: impl ExactSizeIterator<Item = &'a str>, most: usize) -> String {
    let more = names.len().saturating_sub(most);
    let mut listed = names
        .take(most)
        .map(|name| format!("\"{}\"", name.chars().take(60).collect::<String>()))
        .collect::<Vec<_>>()
        .join(", ");
    if more > 0 {
        listed.push_str(&format!(" and {more} more"));
    }
    listed
}

/// A value set refused on a file's name: renaming a file is not what setting
/// it does here — except where the Finder was asked to rename it, and did
/// not say it had.
fn not_renamed(result: &ToolCallResult) -> String {
    let said = |key: &str| {
        result
            .structured
            .as_ref()
            .and_then(|s| s.get(key))
            .and_then(Value::as_str)
    };
    if said("path") == Some("apple_events") && said("cause") == Some("rename_unconfirmed") {
        return "The Finder was asked to rename the file and did not confirm it, so it may have \
                been renamed. Look at the window before trying again."
            .to_string();
    }
    "That field is a file's name, and setting it does not rename the file here, so nothing was \
     changed. To rename a file in the Finder, select it and press return, then type the new name \
     into the field that opens and press return."
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_protocol::computer::keys::{Chord, Key, Modifiers};

    fn facts(id: &str, elements: &[(u32, &str, bool)]) -> SnapshotFacts {
        SnapshotFacts {
            snapshot_id: id.into(),
            elements: elements
                .iter()
                .map(|(i, role, secret)| {
                    (
                        *i,
                        ElementFacts {
                            role: role.to_string(),
                            secret: *secret,
                            paste: false,
                            web: false,
                            frame: None,
                            shows_menu: None,
                        },
                    )
                })
                .collect(),
        }
    }

    /// A control named for pasting is not pressed — by a click or a key —
    /// whatever the grant: it would write the user's clipboard into the
    /// window. Scrolling over it is nothing of the kind.
    #[test]
    fn a_paste_control_is_not_pressed() {
        let mut book = SnapshotBook::default();
        let mut snapshot = facts("s00000001", &[(4, "AXMenuItem", false)]);
        if let Some(paste) = snapshot.elements.get_mut(&4) {
            paste.paste = true;
        }
        book.record(1, 10, Some(snapshot));
        let at = DriverTarget::Element(element("s00000001", 4));
        let click = WindowAction::Click {
            at: at.clone(),
            button: PointerButton::Left,
            count: 1,
            modifiers: Modifiers::default(),
        };
        let key = WindowAction::Key {
            element: Some(element("s00000001", 4)),
            chord: Chord {
                key: Key::Return,
                modifiers: Modifiers::default(),
            },
        };
        for pressed in [click, key] {
            assert_eq!(
                book.check(1, 10, &pressed, None, false).unwrap_err().code,
                HelperErrorCode::PasteRefused
            );
        }
        let scroll = WindowAction::Scroll {
            at: Some(at),
            direction: codeg_protocol::computer::types::ScrollDirection::Down,
            amount: 1,
            unit: codeg_protocol::computer::types::ScrollUnit::Line,
        };
        assert!(book.check(1, 10, &scroll, None, false).is_ok());
    }

    fn element(id: &str, index: u32) -> ElementRef {
        ElementRef {
            snapshot_id: id.into(),
            index,
        }
    }

    /// Whether an element is in web content is read off the snapshot the ref
    /// names, as its frame is — and from no other.
    #[test]
    fn web_content_is_told_by_the_refs_own_snapshot() {
        let mut book = SnapshotBook::default();
        let mut snapshot = facts(
            "s00000001",
            &[(3, "AXTextField", false), (4, "AXButton", false)],
        );
        snapshot.elements.get_mut(&3).unwrap().web = true;
        book.record(1, 10, Some(snapshot));
        assert!(book.in_web_content(1, 10, &element("s00000001", 3)));
        assert!(!book.in_web_content(1, 10, &element("s00000001", 4)));
        assert!(!book.in_web_content(1, 10, &element("s00000001", 5)));
        assert!(!book.in_web_content(1, 11, &element("s00000001", 3)));
        book.record(
            1,
            10,
            Some(facts("s00000002", &[(3, "AXTextField", false)])),
        );
        assert!(!book.in_web_content(1, 10, &element("s00000001", 3)));
    }

    /// An element's frame is told only from the snapshot the ref names, and
    /// only while that is still the window's latest.
    #[test]
    fn an_element_is_placed_by_its_own_snapshot() {
        let mut book = SnapshotBook::default();
        let mut first = facts("s00000001", &[(3, "AXButton", false)]);
        let frame = Rect {
            x: 10.0,
            y: 20.0,
            width: 30.0,
            height: 40.0,
        };
        first.elements.get_mut(&3).unwrap().frame = Some(frame);
        book.record(1, 10, Some(first));
        assert_eq!(book.frame(1, 10, &element("s00000001", 3)), Some(frame));
        assert_eq!(book.frame(1, 10, &element("s00000001", 4)), None);
        assert_eq!(book.frame(1, 11, &element("s00000001", 3)), None);
        book.record(1, 10, Some(facts("s00000002", &[(3, "AXButton", false)])));
        assert_eq!(book.frame(1, 10, &element("s00000001", 3)), None);
        assert_eq!(book.frame(1, 10, &element("s00000002", 3)), None);
    }

    /// A capture keeps a window's refs only where the driver still names the
    /// snapshot they are from: one read without touching the snapshot, or one
    /// that refreshed its picture in place. One that took its place, or said
    /// nothing of it, leaves nothing current — and other windows' refs are
    /// never touched.
    #[test]
    fn a_capture_keeps_refs_only_while_the_driver_keeps_their_snapshot() {
        let held = || facts("s00000007", &[(3, "AXButton", false)]);
        let click = WindowAction::Click {
            at: DriverTarget::Element(element("s00000007", 3)),
            button: PointerButton::Left,
            count: 1,
            modifiers: Modifiers::default(),
        };
        let kept = |mark: CaptureMark| {
            let mut book = SnapshotBook::default();
            book.record(1, 10, Some(held()));
            book.record(1, 11, Some(held()));
            book.captured(1, 10, &mark);
            assert!(book.check(1, 11, &click, None, false).is_ok());
            book.check(1, 10, &click, None, false).is_ok()
        };
        assert!(kept(CaptureMark::Untouched));
        assert!(kept(CaptureMark::Now(Some("s00000007".into()))));
        assert!(!kept(CaptureMark::Now(Some("s00000008".into()))));
        assert!(!kept(CaptureMark::Now(None)));
        // A window with nothing remembered stays so.
        let mut book = SnapshotBook::default();
        book.captured(2, 20, &CaptureMark::Now(Some("s00000001".into())));
        assert!(book
            .check(
                2,
                20,
                &WindowAction::Click {
                    at: DriverTarget::Element(element("s00000001", 0)),
                    button: PointerButton::Left,
                    count: 1,
                    modifiers: Modifiers::default(),
                },
                None,
                false
            )
            .is_err());
    }

    /// A ref is good only against the window's latest snapshot, and only for
    /// an element that snapshot has; a newer snapshot, or none at all,
    /// makes it stale.
    #[test]
    fn a_ref_is_good_only_against_the_latest_snapshot() {
        let mut book = SnapshotBook::default();
        book.record(1, 10, Some(facts("s00000001", &[(3, "AXButton", false)])));
        let click = |e| WindowAction::Click {
            at: DriverTarget::Element(e),
            button: PointerButton::Left,
            count: 1,
            modifiers: Modifiers::default(),
        };
        assert!(book
            .check(1, 10, &click(element("s00000001", 3)), None, false)
            .is_ok());
        let code = |r: Result<(), HelperError>| r.unwrap_err().code;
        assert_eq!(
            code(book.check(1, 10, &click(element("s00000001", 4)), None, false)),
            HelperErrorCode::StaleRef
        );
        // The same id on another window is not that window's snapshot.
        assert_eq!(
            code(book.check(1, 11, &click(element("s00000001", 3)), None, false)),
            HelperErrorCode::StaleRef
        );
        book.record(1, 10, Some(facts("s00000002", &[(3, "AXButton", false)])));
        assert_eq!(
            code(book.check(1, 10, &click(element("s00000001", 3)), None, false)),
            HelperErrorCode::StaleRef
        );
        book.record(1, 10, None);
        assert_eq!(
            code(book.check(1, 10, &click(element("s00000002", 3)), None, false)),
            HelperErrorCode::StaleRef
        );
    }

    /// Text never goes into a secret field — by typing, by setting its value
    /// or by a character key — though it may be clicked, and a key that types
    /// nothing may be pressed on it.
    #[test]
    fn nothing_is_typed_into_a_secret_field() {
        let mut book = SnapshotBook::default();
        book.record(1, 10, Some(facts("s00000001", &[(2, "AXTextField", true)])));
        let pw = || element("s00000001", 2);
        for writes in [
            WindowAction::Type {
                element: pw(),
                text: "hunter2".into(),
                submit: false,
            },
            WindowAction::SetValue {
                element: pw(),
                value: "hunter2".into(),
            },
            WindowAction::Key {
                element: Some(pw()),
                chord: Chord {
                    key: Key::Char('h'),
                    modifiers: Modifiers::default(),
                },
            },
        ] {
            assert_eq!(
                book.check(1, 10, &writes, None, false).unwrap_err().code,
                HelperErrorCode::SecretField,
                "{writes:?}"
            );
        }
        for fine in [
            WindowAction::Click {
                at: DriverTarget::Element(pw()),
                button: PointerButton::Left,
                count: 1,
                modifiers: Modifiers::default(),
            },
            WindowAction::Key {
                element: Some(pw()),
                chord: Chord {
                    key: Key::Tab,
                    modifiers: Modifiers::default(),
                },
            },
        ] {
            assert!(book.check(1, 10, &fine, None, false).is_ok(), "{fine:?}");
        }
    }

    /// Safari's pop-up menus are not set by value — that path acts on
    /// Safari's front document, whichever window that is.
    #[test]
    fn a_safari_pop_up_is_not_set_by_value() {
        let mut book = SnapshotBook::default();
        book.record(1, 10, Some(facts("s00000001", &[(5, "AXPopUpButton", false)])));
        let set = WindowAction::SetValue {
            element: element("s00000001", 5),
            value: "Large".into(),
        };
        assert_eq!(
            book.check(1, 10, &set, Some("com.apple.Safari"), false)
                .unwrap_err()
                .code,
            HelperErrorCode::ActionFailed
        );
        assert!(book
            .check(1, 10, &set, Some("com.apple.TextEdit"), false)
            .is_ok());
        // An application codeg cannot name could be Safari.
        assert_eq!(
            book.check(1, 10, &set, None, false).unwrap_err().code,
            HelperErrorCode::ActionFailed
        );
    }

    /// Two halves of one action are only as certain as the less certain.
    #[test]
    fn a_pair_of_calls_is_as_sure_as_its_weaker_half() {
        use ActEffect::*;
        assert_eq!(weaker(Confirmed, Unverifiable), Unverifiable);
        assert_eq!(weaker(Confirmed, Confirmed), Confirmed);
        assert_eq!(weaker(Partial, Confirmed), Partial);
        assert_eq!(weaker(Unverifiable, SuspectedNoop), SuspectedNoop);
    }

    /// The book lets go of the oldest windows past its bound.
    #[test]
    fn the_book_is_bounded() {
        let mut book = SnapshotBook::default();
        for w in 0..(BOOK_WINDOWS as u64 + 5) {
            book.record(1, w, Some(facts("s00000001", &[])));
        }
        assert_eq!(book.windows.len(), BOOK_WINDOWS);
        assert!(!book.windows.contains_key(&(1, 0)));
        assert!(book.windows.contains_key(&(1, BOOK_WINDOWS as u64 + 4)));
    }

    /// The driver's result is read into the closed effect and route; a
    /// result that says nothing is "unverifiable", never "confirmed".
    #[test]
    fn a_result_says_no_more_than_the_driver_can_vouch_for() {
        let ok = |structured: Value| ToolCallResult {
            is_error: false,
            content: Vec::new(),
            structured: Some(structured),
        };
        let back = ActDelivery::Background;
        let act = action_result(
            "click",
            back,
            &ok(json!({"effect": "confirmed", "route": "accessibility",
                        "delivery": {"mode": "background"}, "evidence": [{"kind": "value_readback"}]})),
        )
        .unwrap();
        assert_eq!(act.effect, ActEffect::Confirmed);
        assert_eq!(act.route, Some(ActRoute::Accessibility));
        // A value the application is not known to have kept is not confirmed.
        for (committed, effect) in [
            ("committed", ActEffect::Confirmed),
            ("not_committed", ActEffect::Unverifiable),
            ("unproven", ActEffect::Unverifiable),
        ] {
            let said = ok(json!({"effect": "confirmed", "committed": committed}));
            let set = action_result("set_value", back, &said).unwrap();
            assert_eq!(set.effect, effect, "{committed}");
        }
        let vague = action_result("click", back, &ToolCallResult::default()).unwrap();
        assert_eq!(vague.effect, ActEffect::Unverifiable);
        let novel = action_result(
            "click",
            back,
            &ok(json!({"effect": "unverifiable", "route": "telepathy"})),
        )
        .unwrap();
        assert_eq!(novel.route, Some(ActRoute::Other));
        assert!(action_result("click", back, &ok(json!({"effect": "refused"}))).is_err());
        // A refusal answered without an error says why by code, and is read
        // as any refusal is.
        let occluded = action_result(
            "click",
            back,
            &ok(json!({"effect": "refused", "error": {"code": "target_occluded", "hint": "x"}})),
        )
        .unwrap_err();
        assert_eq!(occluded.code, HelperErrorCode::Occluded);
    }

    /// Typing into web content that the driver sent in full and then read
    /// none of back — a terminal built on xterm.js empties its input as it
    /// takes each key — is unverifiable, not part-typed: its return still
    /// goes, and the text is not typed again. Outside web content the same
    /// answer is a failure, and so is part of the text found anywhere.
    #[test]
    fn typing_web_content_cannot_read_back_is_unverifiable() {
        let incomplete = |path: &str, delivered: u64| ToolCallResult {
            is_error: true,
            content: vec![json!({"type": "text", "text": "type_text incomplete"})],
            structured: Some(json!({
                "code": "type_text_incomplete", "path": path, "effect": "partial",
                "requested_chars": 23, "delivered_chars": delivered, "retryable": true,
                "retry_from_character": delivered,
            })),
        };
        let front = ActDelivery::Foreground;
        let back = ActDelivery::Background;
        let sent = typed(&incomplete("key_events_fg", 0), front, true).unwrap();
        assert_eq!(sent.effect, ActEffect::Unverifiable);
        assert_eq!(sent.route, Some(ActRoute::GlobalInput));
        assert_eq!(sent.submitted, None);
        let posted = typed(&incomplete("key_events", 0), back, true).unwrap();
        assert_eq!(posted.route, Some(ActRoute::SyntheticEvents));
        // A native field reads back what it holds: nothing there is nothing.
        let native = typed(&incomplete("key_events_fg", 0), front, false).unwrap_err();
        assert_eq!(native.code, HelperErrorCode::ActionFailed);
        assert!(native.message.contains("Only part"), "{}", native.message);
        // Part of the text found is a field that can be read, short of the
        // rest; an AX write found in part is no keys sent at all.
        for (path, delivered) in [("key_events_fg", 3), ("ax", 0), ("hid", 0)] {
            let e = typed(&incomplete(path, delivered), front, true).unwrap_err();
            assert_eq!(e.code, HelperErrorCode::ActionFailed, "{path} {delivered}");
        }
        // Any other refusal is read as it always is.
        let refused = ToolCallResult {
            is_error: true,
            content: Vec::new(),
            structured: Some(json!({"code": "background_unavailable"})),
        };
        assert_eq!(
            typed(&refused, back, true).unwrap_err().code,
            HelperErrorCode::BackgroundUnavailable
        );
        // And typing that went through is the driver's to vouch for.
        let done = ToolCallResult {
            is_error: false,
            content: Vec::new(),
            structured: Some(json!({"effect": "unverifiable", "path": "key_events_fg"})),
        };
        assert_eq!(
            typed(&done, front, true).unwrap().effect,
            ActEffect::Unverifiable
        );
    }

    /// An element goes to the driver by its token alone — the snapshot's id
    /// and the element's index, as the driver writes them — and a delivery
    /// mode goes with every action whose tool takes one: all but macOS's
    /// `set_value`.
    #[test]
    fn the_driver_gets_only_what_its_tools_take() {
        let mut args = json!({"pid": 1, "window_id": 2});
        put_element(&mut args, &element("s0000002a", 7));
        assert_eq!(
            args,
            json!({"pid": 1, "window_id": 2, "element_token": "s0000002a:7"})
        );
        let set = WindowAction::SetValue {
            element: element("s0000002a", 7),
            value: "x".into(),
        };
        let click = WindowAction::Click {
            at: DriverTarget::Element(element("s0000002a", 7)),
            button: PointerButton::Left,
            count: 1,
            modifiers: Modifiers::default(),
        };
        assert!(!takes_delivery(&set, Platform::Mac));
        assert!(takes_delivery(&set, Platform::Windows));
        assert!(takes_delivery(&set, Platform::Linux));
        assert!(takes_delivery(&click, Platform::Mac));
    }

    /// The driver's refusals come back as the helper's codes, in the
    /// helper's words.
    #[test]
    fn refusals_are_read_by_code() {
        let refused = |structured: Value, text: &str| ToolCallResult {
            is_error: true,
            content: vec![json!({"type": "text", "text": text})],
            structured: Some(structured),
        };
        let cases = [
            (
                json!({"status": "refused", "refusal": {"code": "stale_element_token"}}),
                HelperErrorCode::StaleRef,
            ),
            (
                json!({"code": "same_pid_keyboard_ambiguity", "effect": "refused"}),
                HelperErrorCode::Occluded,
            ),
            (
                json!({"code": "element_outside_target_window", "effect": "refused"}),
                HelperErrorCode::OutOfTarget,
            ),
            (
                json!({"code": "background_unavailable", "effect": "refused"}),
                HelperErrorCode::BackgroundUnavailable,
            ),
            (
                json!({"code": "owner_pid_mismatch", "effect": "refused"}),
                HelperErrorCode::NoSuchWindow,
            ),
        ];
        let back = ActDelivery::Background;
        for (structured, want) in cases {
            let e = act_error("click", back, &refused(structured.clone(), "driver words"));
            assert_eq!(e.code, want, "{structured}");
            assert!(!e.message.contains("driver words"), "{}", e.message);
        }
        // Keys and typing refused in the background: a ref would not help,
        // so what still reaches the application is named instead — and a
        // Chromium window, by its class, is said to be one. A click is still
        // pointed at a ref. Whether the front may be tried is not the
        // helper's to say.
        let background = |tool: &str, class: &str| {
            let refusal = json!({"code": "background_unavailable", "target_class": class});
            let e = act_error(tool, back, &refused(refusal, "driver words"));
            assert_eq!(e.code, HelperErrorCode::BackgroundUnavailable);
            assert!(!e.message.contains("driver words"), "{}", e.message);
            assert!(!e.message.contains("front"), "{}", e.message);
            e.message
        };
        for tool in ["press_key", "type_text"] {
            let edge = background(tool, "Chrome_WidgetWin_1");
            assert!(edge.contains("computer_set_value"), "{edge}");
            assert!(edge.contains("Chromium"), "{edge}");
            let other = background(tool, "HwndWrapper[App;;1]");
            assert!(other.contains("computer_set_value"), "{other}");
            assert!(!other.contains("Chromium"), "{other}");
        }
        let click = background("click", "Chrome_WidgetWin_1");
        assert!(click.contains("element by ref"), "{click}");
        assert!(!click.contains("Chromium"), "{click}");
        // What the front would not help either is no background refusal.
        for code in ["background_uipi_blocked", "input_delivery_unavailable"] {
            let e = act_error("type_text", back, &refused(json!({ "code": code }), ""));
            assert_eq!(e.code, HelperErrorCode::ActionFailed, "{code}");
            assert!(e.message.contains("at the front"), "{}", e.message);
        }
        // A minimized window points at the way back where there is one.
        let minimized = act_error(
            "type_text",
            back,
            &refused(
                json!({"code": "minimized_or_hidden_window", "effect": "refused"}),
                "",
            ),
        );
        assert_eq!(minimized.code, HelperErrorCode::Occluded);
        assert!(minimized.message.contains("computer_restore"));
        let budget = act_error(
            "type_text",
            back,
            &refused(
                json!({"code": "type_text_synthesis_budget_exceeded", "max_chunk_chars": 2578}),
                "",
            ),
        );
        assert_eq!(budget.code, HelperErrorCode::ActionFailed);
        assert!(budget.message.contains("2578"));
        let other = act_error(
            "set_value",
            back,
            &refused(json!({"code": "tool_invocation_failed"}), "element is disabled"),
        );
        assert_eq!(other.code, HelperErrorCode::ActionFailed);
        assert!(other.message.contains("element is disabled"));
        // The driver with no capture of the window to aim by: nothing went
        // out, and the helper knows to give it one.
        let uncaptured = act_error(
            "click",
            back,
            &refused(
                json!({"code": "screenshot_context_missing"}),
                "Call get_window_state",
            ),
        );
        assert!(needs_capture(&uncaptured));
        assert!(!uncaptured.message.contains("get_window_state"));
        assert!(!needs_capture(&act_error(
            "click",
            back,
            &refused(json!({"code": "stale_element_token"}), ""),
        )));
        for (code, want) in [
            ("point_outside_window", HelperErrorCode::OutOfTarget),
            ("target_occluded", HelperErrorCode::Occluded),
            (
                "background_pointer_failed",
                HelperErrorCode::BackgroundUnavailable,
            ),
            ("popup_keyboard_grab", HelperErrorCode::ActionFailed),
            ("wm_chord_unavailable", HelperErrorCode::ActionFailed),
            ("set_value_unavailable", HelperErrorCode::ActionFailed),
            ("element_bounds_unavailable", HelperErrorCode::ActionFailed),
            (
                "modified_pointer_unavailable",
                HelperErrorCode::ActionFailed,
            ),
        ] {
            let e = act_error(
                "click",
                back,
                &refused(json!({ "code": code }), "driver words"),
            );
            assert_eq!(e.code, want, "{code}");
            assert!(!e.message.contains("driver words"), "{code}: {}", e.message);
        }
        // What may have happened is said to have perhaps happened.
        let late = act_error("click", back, &refused(json!({"code": "ax_timeout"}), ""));
        assert!(late.message.contains("may have"), "{}", late.message);
        let unverified = act_error(
            "click",
            back,
            &refused(
                json!({"code": "background_unavailable", "uia_status": "busy",
                       "effect": "unverifiable"}),
                "",
            ),
        );
        assert_eq!(unverified.code, HelperErrorCode::BackgroundUnavailable);
        assert!(
            unverified.message.contains("may have"),
            "{}",
            unverified.message
        );
        // Linux input that needs /dev/uinput, by code or by cause.
        for structured in [
            json!({"code": "uinput_unavailable"}),
            json!({"code": "background_unavailable", "cause": "uinput_unavailable"}),
        ] {
            let e = act_error("click", back, &refused(structured, ""));
            assert_eq!(e.code, HelperErrorCode::BackgroundUnavailable);
            assert!(e.message.contains("/dev/uinput"), "{}", e.message);
        }
        // Arguments the driver does not take are codeg's fault, said so.
        let bad = act_error(
            "set_value",
            back,
            &refused(
                json!({"status": "refused", "refusal": {"code": "invalid_arguments"}}),
                "",
            ),
        );
        assert_eq!(bad.code, HelperErrorCode::ActionFailed);
        assert!(bad.message.contains("fault in codeg"), "{}", bad.message);
    }

    /// On macOS an application built on Chromium or Electron refuses typing
    /// by ref in the background — and only typing: its keys still go there,
    /// which the words say, rather than send the agent to a submit button or
    /// to the user for return. Whether the front may be tried is codeg's to
    /// add.
    #[test]
    fn web_typing_refused_in_the_background_leaves_keys_open() {
        let refusal = ToolCallResult {
            is_error: true,
            content: vec![json!({"type": "text", "text": "Background input refused"})],
            structured: Some(json!({
                "code": "background_unavailable", "effect": "refused", "pid": 1, "window_id": 2,
                "reason": "The Electron AX target cannot establish a safe exact background text \
                           route on macOS",
                "escalation": {"recommended": "px", "reason": "px"},
            })),
        };
        let e = act_error("type_text", ActDelivery::Background, &refusal);
        assert_eq!(e.code, HelperErrorCode::BackgroundUnavailable);
        assert!(e.message.contains("computer_press_key"), "{}", e.message);
        assert!(e.message.contains("return"), "{}", e.message);
        assert!(!e.message.contains("ask the user"), "{}", e.message);
        assert!(!e.message.contains("front"), "{}", e.message);
        assert!(!e.message.contains("Electron AX target"), "{}", e.message);
        // Only typing is told so: a key refused in the background is one.
        let key = act_error("press_key", ActDelivery::Background, &refusal);
        assert!(key.message.contains("no key presses"), "{}", key.message);
    }

    /// The front fails in words of its own — a window that would not come
    /// forward, an application with more rights than codeg — and they are
    /// read as such only when the front was asked for. Only a failure the
    /// driver says came before any input went out is one to try again; one
    /// it found after (the window gone from the front once the click was
    /// sent) or does not place may have done what was asked.
    #[test]
    fn the_front_fails_in_its_own_words() {
        let failed = |code: Option<&str>, text: &str| ToolCallResult {
            is_error: true,
            content: vec![json!({"type": "text", "text": text})],
            structured: code.map(|code| json!({ "code": code })),
        };
        let front = ActDelivery::Foreground;
        let not_had = |e: &HelperError| {
            assert_eq!(e.code, HelperErrorCode::ActionFailed);
            assert!(e.message.contains("nothing was sent"), "{}", e.message);
            assert!(!e.message.contains("HWND"), "{}", e.message);
        };
        let lost = |e: &HelperError| {
            assert_eq!(e.code, HelperErrorCode::ActionFailed);
            assert!(e.message.contains("may have"), "{}", e.message);
            assert!(!e.message.contains("nothing was sent"), "{}", e.message);
            assert!(!e.message.contains("HWND"), "{}", e.message);
        };
        // The pinned driver's own words, before and after the input.
        for before in [
            "foreground_unavailable: Windows did not confirm exact target HWND 0x1 for type_text \
             within 500 ms (actual foreground HWND 0x2). Route the request through the \
             UIAccess-manifested cua-driver-uia worker; no input was sent.",
            "foreground_unavailable: Windows did not activate exact target HWND 0x1 (actual \
             foreground HWND 0x2); no mouse input was sent",
            "foreground_unavailable: exact target HWND 0x1 disappeared before pointer input",
            "foreground_unavailable: target HWND 0x1 did not take the focus; nothing was sent",
        ] {
            not_had(&act_error("click", front, &failed(None, before)));
        }
        let after = failed(
            None,
            "foreground_unavailable: exact target HWND 0x1 or a verified same-process post-action \
             window was not foreground after the click (actual foreground HWND 0x2)",
        );
        lost(&act_error("click", front, &after));
        not_had(&act_error(
            "drag",
            front,
            &ToolCallResult {
                structured: Some(json!({"code": "foreground_unavailable", "effect": "refused"})),
                ..after.clone()
            },
        ));
        lost(&act_error(
            "press_key",
            front,
            &failed(None, "foreground_unavailable: something new"),
        ));
        let mac = failed(
            Some("delivery_failed"),
            "press_key delivery failed: WindowServer rejected foreground HID activation",
        );
        not_had(&act_error("press_key", front, &mac));
        lost(&act_error(
            "press_key",
            front,
            &failed(
                Some("delivery_failed"),
                "press_key delivery failed: post rejected",
            ),
        ));
        // macOS's click at a point, by its own code: before the click when
        // it says so, and otherwise perhaps after.
        not_had(&act_error(
            "click",
            front,
            &failed(
                Some("foreground_unavailable"),
                "click failed: foreground HID delivery to window 5 was not possible: window 5 \
                 did not become focused for foreground HID delivery",
            ),
        ));
        lost(&act_error(
            "click",
            front,
            &failed(
                Some("foreground_unavailable"),
                "click failed: foreground HID delivery to window 5 was not possible: post failed",
            ),
        ));
        // Linux's window manager that did not answer in time.
        lost(&act_error(
            "press_key",
            front,
            &failed(
                Some("foreground_timeout"),
                "foreground_timeout: the window manager did not confirm activation",
            ),
        ));
        let rights = failed(None, "UIPI: target hwnd 0x1 is at High integrity");
        let e = act_error("type_text", front, &rights);
        assert!(e.message.contains("administrator"), "{}", e.message);
        // In the background the same words are the driver's own.
        let e = act_error("press_key", ActDelivery::Background, &mac);
        assert!(e.message.contains("WindowServer"), "{}", e.message);
    }

    /// Windows says of some failures at the front that they came partway:
    /// the window gave up the front, stopped reading the keys, or took only
    /// some of the events. Typing so cut short went in in part — and so may
    /// anything else.
    #[test]
    fn a_front_that_failed_partway_may_have_done_part() {
        let failed = |text: &str| ToolCallResult {
            is_error: true,
            content: vec![json!({"type": "text", "text": text})],
            structured: None,
        };
        let front = ActDelivery::Foreground;
        for partway in [
            "foreground_lost: foreground moved to HWND 0x2 after 3 of 9 text units were read; \
             the remaining 6 were not sent. Nothing was retried; inspect the target before \
             sending the rest.",
            "text_delivery_stalled: the target did not read text unit 4 of 9 within 2000 ms; 3 \
             earlier units were read.",
            "SendInput inserted only 2 of 4 key events for text unit 4 of 9 (3 earlier units \
             were read). Windows blocked the rest: the target runs at a higher integrity level \
             than the Driver (UIPI)",
            "foreign window holds the foreground: Update (setup.exe); 3 of 9 text units were \
             read and the remaining 6 were not sent. Nothing was retried; the foreground owner \
             must be closed or dismissed before the rest can be sent.",
            "input_delivery_stalled: Windows did not confirm that the target read the text",
        ] {
            let e = act_error("type_text", front, &failed(partway));
            assert_eq!(e.code, HelperErrorCode::ActionFailed);
            assert_eq!(e.message, FRONT_TYPED_PART);
        }
        for tool in ["press_key", "click", "scroll"] {
            let e = act_error(
                tool,
                front,
                &failed("SendInput inserted only 1 of 4 events. Windows blocked the rest"),
            );
            assert_eq!(e.message, FRONT_LOST, "{tool}");
        }
    }

    /// Linux says only in words how far typing got before it stopped: some
    /// of the text went in, and that is told apart from none of it.
    #[test]
    fn linux_typing_cut_short_says_how_far_it_got() {
        assert_eq!(
            typed_count("typed 3 of 10 characters: no spare keycode"),
            Some((3, 10))
        );
        assert_eq!(
            typed_count(
                "virtual master keyboard delivery failed: typed 0 of 12 characters: the text \
                 needs 4 spare keycodes"
            ),
            Some((0, 12))
        );
        for unsaid in [
            "typed of 3 characters",
            "typed 3 of characters",
            "typed 3 of 4 keys",
            "",
        ] {
            assert_eq!(typed_count(unsaid), None, "{unsaid}");
        }
        let failed = |text: &str| ToolCallResult {
            is_error: true,
            content: vec![json!({"type": "text", "text": text})],
            structured: None,
        };
        for mode in [ActDelivery::Background, ActDelivery::Foreground] {
            let part = act_error("type_text", mode, &failed("typed 3 of 10 characters: gone"));
            assert_eq!(part.code, HelperErrorCode::ActionFailed);
            assert!(part
                .message
                .starts_with("Only part of the text was typed — 3 of 10"));
            let none = act_error("type_text", mode, &failed("typed 0 of 10 characters: gone"));
            assert!(none.message.starts_with("The type_text failed: typed 0"));
        }
    }

    /// The refusals 0.36 added are told in codeg's words: an unconfirmed key
    /// window, a value not kept, an option that is not there (listed), a
    /// file's name, and — by their reason — a window server that refuses the
    /// background, a drag-and-drop, an application that reads the real
    /// pointer, a drag or a menu command the background does not take.
    #[test]
    fn the_new_refusals_are_told_in_codegs_words() {
        let refused = |structured: Value| ToolCallResult {
            is_error: true,
            content: vec![json!({"type": "text", "text": "driver words"})],
            structured: Some(structured),
        };
        let back = ActDelivery::Background;
        let e = act_error(
            "press_key",
            back,
            &refused(json!({"code": "window_not_key", "effect": "refused"})),
        );
        assert_eq!(e.code, HelperErrorCode::BackgroundUnavailable);
        assert_eq!(e.message, KEY_WINDOW_UNCONFIRMED);
        let e = act_error(
            "set_value",
            back,
            &refused(json!({"code": "write_not_applied", "effect": "not_applied"})),
        );
        assert_eq!(e.code, HelperErrorCode::ActionFailed);
        assert!(e.message.contains("nothing changed"), "{}", e.message);
        let e = act_error(
            "set_value",
            back,
            &refused(json!({"code": "write_not_applied", "effect": "mismatch"})),
        );
        assert!(e.message.contains("before is gone"), "{}", e.message);

        let many: Vec<String> = (0..25).map(|i| format!("Option {i}")).collect();
        let e = act_error(
            "set_value",
            back,
            &refused(json!({"code": "option_not_found", "effect": "none", "options": many})),
        );
        assert!(
            e.message.contains("\"Option 0\", \"Option 1\""),
            "{}",
            e.message
        );
        assert!(
            e.message.contains("\"Option 19\" and 5 more"),
            "{}",
            e.message
        );
        assert!(!e.message.contains("Option 20"), "{}", e.message);
        let e = act_error(
            "set_value",
            back,
            &refused(json!({"code": "option_not_found", "detail": "no option \"x\""})),
        );
        assert!(e.message.contains("Open it with a click"), "{}", e.message);

        let e = act_error(
            "set_value",
            back,
            &refused(json!({"code": "file_name_needs_rename", "path": "ax"})),
        );
        assert!(e.message.contains("nothing was changed"), "{}", e.message);
        let e = act_error(
            "set_value",
            back,
            &refused(json!({
                "code": "file_name_needs_rename",
                "path": "apple_events",
                "cause": "rename_unconfirmed"
            })),
        );
        assert!(e.message.contains("may have been renamed"), "{}", e.message);

        let unavailable = |tool: &str, extra: Value| {
            let mut structured = json!({"code": "background_unavailable"});
            for (k, v) in extra.as_object().unwrap() {
                structured[k] = v.clone();
            }
            let e = act_error(tool, back, &refused(structured));
            assert_eq!(e.code, HelperErrorCode::BackgroundUnavailable, "{tool}");
            e.message
        };
        for tool in ["click", "drag", "press_key"] {
            assert_eq!(
                unavailable(
                    tool,
                    json!({"reason": "windowserver_connection_invalid", "status": 1002})
                ),
                WINDOW_SERVER_REFUSED
            );
        }
        assert_eq!(
            unavailable(
                "drag",
                json!({"reason": "drag_and_drop_session", "effect": "no_drop"})
            ),
            DRAG_AND_DROP
        );
        assert_eq!(
            unavailable(
                "click",
                json!({"reason": "pointer_reading_toolkit", "toolkit": "tk"})
            ),
            POINTER_READING_TOOLKIT
        );
        assert!(unavailable("drag", json!({"effect": "refused"})).contains("take a drag"));
        assert_eq!(
            unavailable(
                "invoke_menu",
                json!({"status": "refused", "refusal": {"code": "background_unavailable"}})
            ),
            MENU_OFF_IN_BACKGROUND
        );
        // A reason the driver writes as a sentence names none of them.
        assert!(!unavailable(
            "scroll",
            json!({"reason": "Electron windows drop wheel events"})
        )
        .contains("window server"));
    }

    /// The refusals 0.86 added: those that sent nothing say so, and why; one
    /// that would have brought its window over the user's says what does not;
    /// and a pop-up of the application's own is not another application.
    #[test]
    fn the_refusals_of_0_86_are_told_in_codegs_words() {
        let refused = |structured: Value| ToolCallResult {
            is_error: true,
            content: vec![json!({"type": "text", "text": "driver words"})],
            structured: Some(structured),
        };
        let back = ActDelivery::Background;
        for (code, told) in [
            ("user_busy", HelperErrorCode::ActionFailed),
            ("input_interrupted", HelperErrorCode::ActionFailed),
            ("element_disabled", HelperErrorCode::ActionFailed),
            ("app_unresponsive", HelperErrorCode::ActionFailed),
            ("app_running_element_action", HelperErrorCode::ActionFailed),
            ("security_prompt_protected", HelperErrorCode::ActionFailed),
            ("element_not_visible", HelperErrorCode::Occluded),
            ("screen_locked", HelperErrorCode::Paused),
            ("window_scope_unproven", HelperErrorCode::StaleRef),
            (
                "target_focus_unconfirmed",
                HelperErrorCode::BackgroundUnavailable,
            ),
            (
                "select_menu_would_raise_window",
                HelperErrorCode::BackgroundUnavailable,
            ),
        ] {
            for mode in [back, ActDelivery::Foreground] {
                let e = act_error("press_key", mode, &refused(json!({ "code": code })));
                assert_eq!(e.code, told, "{code}");
                assert!(
                    e.message.contains("nothing was sent"),
                    "{code}: {}",
                    e.message
                );
                assert!(!e.message.contains("driver words"), "{code}");
            }
        }
        // Turned off, perhaps, only for being behind: the front may be tried.
        let off = refused(json!({
            "code": "element_disabled", "escalation": {"recommended": "foreground"}
        }));
        assert_eq!(
            act_error("click", back, &off).code,
            HelperErrorCode::BackgroundUnavailable
        );
        assert_eq!(
            act_error("click", ActDelivery::Foreground, &off).code,
            HelperErrorCode::ActionFailed
        );

        let raises = |tool: &str, reason: &str| {
            let said = json!({"code": "background_unavailable", "reason": reason});
            act_error(tool, back, &refused(said)).message
        };
        let popup = "popup_menu_would_raise_window";
        assert_eq!(raises("click", popup), POPUP_WOULD_RAISE);
        assert_eq!(raises("press_key", popup), POPUP_WOULD_RAISE);
        assert!(!raises("set_value", popup).contains("computer_set_value"));
        assert_eq!(
            raises("click", "context_menu_would_raise_window"),
            CONTEXT_MENU_WOULD_RAISE
        );
        let shortcut = refused(json!({
            "code": "background_unavailable",
            "escalation": {
                "recommended": "foreground",
                "reason": "macOS keeps this menu item disabled while the app is in the background"
            }
        }));
        assert_eq!(
            act_error("press_key", back, &shortcut).message,
            SHORTCUT_OFF_IN_BACKGROUND
        );
        let covered = act_error(
            "set_value",
            back,
            &refused(json!({"code": "background_occluded"})),
        );
        assert!(
            !covered.message.contains("computer_set_value"),
            "{}",
            covered.message
        );

        let held = refused(json!({
            "code": "background_unavailable", "effect": "refused",
            "escalation": {
                "recommended": "foreground",
                "reason": "Windows modifier drags require SendInput"
            }
        }));
        for tool in ["click", "drag"] {
            assert_eq!(
                act_error(tool, back, &held).message,
                MODIFIERS_NEED_THE_FRONT
            );
        }

        let over = |covering: u32| {
            let said = json!({"code": "target_occluded", "pid": 5, "covering_pid": covering});
            act_error("click", back, &refused(said)).message
        };
        assert!(over(5).contains("of the same application"));
        assert!(over(6).contains("Another application's window"));
    }

    /// What the driver cannot vouch for either way is not told as something
    /// that did not happen, however it was sent — by its code, by the state
    /// or the effect it gives, or by its words.
    #[test]
    fn an_action_that_may_have_gone_through_is_said_to() {
        let failed = |structured: Value, text: &str| ToolCallResult {
            is_error: true,
            content: vec![json!({"type": "text", "text": text})],
            structured: Some(structured),
        };
        for result in [
            failed(
                json!({"code": "save_indeterminate", "effect": "indeterminate"}),
                "x",
            ),
            failed(json!({"code": "typed_output_mismatch"}), "x"),
            failed(json!({"code": "new", "execution_state": "unknown"}), "x"),
            failed(json!({"effect": "unverifiable"}), "x"),
            failed(
                json!({}),
                "click: input may have been sent, but restoring focus failed: x",
            ),
            failed(json!({}), "input interrupted: target closed"),
            // Windows, by UI Automation.
            failed(
                json!({}),
                "UIA write task failed. The text may have been applied. Take a fresh snapshot \
                 before retrying.",
            ),
            // Linux: what was sent is not undone by a focus that would not
            // come back.
            failed(
                json!({}),
                "the input was sent, but the prior focus could not be restored: timed out",
            ),
            failed(
                json!({"code": "type_text_synthesis_budget_exceeded",
                "effect": "indeterminate", "max_chunk_chars": 9}),
                "x",
            ),
        ] {
            for mode in [ActDelivery::Background, ActDelivery::Foreground] {
                let e = act_error("click", mode, &result);
                assert_eq!(e.code, HelperErrorCode::ActionFailed);
                assert!(e.message.contains("it may have"), "{}", e.message);
            }
        }
        // macOS: typing at the front cut short by another window of its own.
        let cut = failed(
            json!({}),
            "type_text failed: the focus moved during foreground keyboard delivery, so typing \
             stopped; check what arrived before retrying",
        );
        assert_eq!(
            act_error("type_text", ActDelivery::Foreground, &cut).message,
            FRONT_TYPED_PART
        );
        // Stopped before it began, by its code, whatever the words.
        let before = failed(json!({"code": "input_interrupted"}), "input interrupted: x");
        assert!(!may_have_gone(&before));
        let plain = failed(json!({}), "no such element");
        assert_eq!(
            act_error("click", ActDelivery::Background, &plain).message,
            "The click failed: no such element\nLook at the window before doing it again."
        );
        // Nor is one the driver gave up on after it had begun, by words of
        // its own: the old text may be gone.
        for begun in [
            "[4] AXTextField did not clear its old text after Delete, so nothing was typed",
            "the edit control did not answer EM_REPLACESEL",
        ] {
            let e = act_error(
                "set_value",
                ActDelivery::Background,
                &failed(json!({}), begun),
            );
            assert!(e.message.contains(begun), "{}", e.message);
            assert!(e.message.contains("Look at the window"), "{}", e.message);
            assert!(!e.message.contains("did not happen"), "{}", e.message);
        }
    }

    /// A drag at the front goes only to the window its application brings
    /// forward: windows on the screen are told apart by their order, one on
    /// another desktop — which has no place in it — by what the application
    /// names.
    #[test]
    fn the_front_window_of_an_application_is_told() {
        let listed = super::super::ops::parse_windows(&json!({"windows": [
            {"window_id": 1, "pid": 5, "bounds": {"x": 0, "y": 0, "width": 9, "height": 9},
             "is_on_screen": true, "on_current_space": true, "z_index": 7},
            {"window_id": 2, "pid": 5, "bounds": {"x": 0, "y": 0, "width": 9, "height": 9},
             "is_on_screen": true, "on_current_space": true, "z_index": 3},
            {"window_id": 3, "pid": 5, "bounds": {"x": 0, "y": 0, "width": 9, "height": 9},
             "is_on_screen": false, "on_current_space": false, "z_index": null},
            {"window_id": 4, "pid": 6, "bounds": {"x": 0, "y": 0, "width": 9, "height": 9},
             "is_on_screen": true, "on_current_space": true, "z_index": 9},
        ]}))
        .unwrap();
        let here = [listed[0].clone(), listed[1].clone(), listed[3].clone()];
        assert!(leads_its_app(&here, &here[0], [None, None]));
        assert!(leads_its_app(&here, &here[0], [Some(1), None]));
        assert!(!leads_its_app(&here, &here[1], [Some(2), None]));
        assert!(!leads_its_app(&here, &here[0], [Some(1), Some(2)]));
        // With one on another desktop, the application has to name it.
        assert!(!leads_its_app(&listed, &listed[0], [None, None]));
        assert!(leads_its_app(&listed, &listed[0], [None, Some(1)]));
        assert!(!leads_its_app(&listed, &listed[0], [Some(3), Some(1)]));
        // An order that cannot be told rules nothing out.
        let mut untold = here.clone();
        untold[1].z_index = None;
        assert!(!leads_its_app(&untold, &untold[0], [Some(1), None]));
    }

    /// ⌘S alone is a save; with another modifier, or on another key, it is
    /// not.
    #[test]
    fn a_save_is_the_plain_shortcut() {
        let chord = |key, shift| Chord {
            key,
            modifiers: Modifiers {
                meta: true,
                shift,
                ..Modifiers::default()
            },
        };
        assert!(saves(&chord(Key::Char('s'), false)));
        assert!(!saves(&chord(Key::Char('s'), true)));
        assert!(!saves(&chord(Key::Char('o'), false)));
        assert!(!saves(&Chord {
            key: Key::Char('s'),
            modifiers: Modifiers::default(),
        }));
    }

    /// A title that is not in the menus is answered with the ones there are,
    /// as many as can be told; a menu that has none until it is opened, with
    /// what to do instead.
    #[test]
    fn the_titles_of_a_menu_are_told() {
        let titles: Vec<String> = (0..MAX_TITLES + 2).map(|i| format!("Item {i}")).collect();
        let told = titles_there(&titles);
        assert!(told.contains("\"Item 0\", \"Item 1\""), "{told}");
        assert!(told.contains("\"Item 39\" and 2 more"), "{told}");
        assert!(titles_there(&[]).contains("click it open"));
    }

    /// On macOS a right-click by ref opens the menu its element offers, and
    /// a double-click may open the element: a menu it does not offer is not
    /// asked for, and neither goes with keys held, which would be dropped.
    #[test]
    fn clicks_by_ref_are_what_the_element_can_take() {
        let mut book = SnapshotBook::default();
        let mut snapshot = facts(
            "s00000001",
            &[
                (3, "AXRow", false),
                (4, "Edit", false),
                (5, "AXLink", false),
            ],
        );
        snapshot.elements.get_mut(&3).unwrap().shows_menu = Some(false);
        snapshot.elements.get_mut(&5).unwrap().shows_menu = Some(true);
        book.record(1, 10, Some(snapshot));
        let (left, right) = (PointerButton::Left, PointerButton::Right);
        for (index, button, count, shift, goes) in [
            (3, left, 2, false, true),
            (3, left, 1, true, true),
            (3, left, 2, true, false),
            (3, right, 1, false, false),
            (5, right, 1, false, true),
            (5, right, 1, true, false),
            // Elsewhere every click goes with the pointer.
            (4, left, 2, true, true),
            (4, right, 1, true, true),
        ] {
            let click = WindowAction::Click {
                at: DriverTarget::Element(element("s00000001", index)),
                button,
                count,
                modifiers: Modifiers {
                    shift,
                    ..Modifiers::default()
                },
            };
            match book.check(1, 10, &click, None, false) {
                Ok(()) => assert!(goes, "{click:?}"),
                Err(e) => {
                    assert!(!goes, "{click:?}");
                    assert_eq!(e.code, HelperErrorCode::ActionFailed);
                    assert!(e.message.contains("nothing was sent"), "{}", e.message);
                }
            }
        }
    }

    /// Line breaks and tabs go as keys between the runs of text around them
    /// — in the background on macOS, where typing them inside the text could
    /// type it twice — a CR LF pair as one return.
    #[test]
    fn breaks_in_a_text_are_its_keys() {
        use Piece::{Key, Text};
        assert!(breaks_go_as_keys(Platform::Mac, ActDelivery::Background));
        assert!(!breaks_go_as_keys(Platform::Mac, ActDelivery::Foreground));
        for platform in [Platform::Windows, Platform::Linux] {
            assert!(!breaks_go_as_keys(platform, ActDelivery::Background));
        }
        assert_eq!(
            pieces("first\nsecond"),
            vec![Text("first"), Key("return"), Text("second")]
        );
        assert_eq!(
            pieces("a\r\nb\rc\td\n"),
            vec![
                Text("a"),
                Key("return"),
                Text("b"),
                Key("return"),
                Text("c"),
                Key("tab"),
                Text("d"),
                Key("return")
            ]
        );
        assert_eq!(pieces("\n\n"), vec![Key("return"), Key("return")]);
        assert_eq!(
            pieces("中文\t—é"),
            vec![Text("中文"), Key("tab"), Text("—é")]
        );
        assert_eq!(pieces("plain"), vec![Text("plain")]);
        assert!(!"plain".contains(BREAKS));
        assert!("a\tb".contains(BREAKS));
        // As many as one call may hold, and no more: refused before any goes.
        let most = "x\n".repeat(MAX_PIECES / 2);
        assert_eq!(pieces_in_reach(&most).unwrap().len(), MAX_PIECES);
        let more = format!("{most}x");
        let e = pieces_in_reach(&more).unwrap_err();
        assert_eq!(e.code, HelperErrorCode::ActionFailed);
        assert!(e.message.contains("Nothing was typed"), "{}", e.message);
    }

    /// A text field's value is not set in the Finder — on a file's name the
    /// driver would rename it by scripting the Finder — while typing into one
    /// goes, and other applications' fields are set as before.
    #[test]
    fn a_finder_text_field_is_not_set() {
        let mut book = SnapshotBook::default();
        book.record(
            1,
            10,
            Some(facts("s00000001", &[(2, "AXTextField", false)])),
        );
        let set = WindowAction::SetValue {
            element: element("s00000001", 2),
            value: "new name".into(),
        };
        let e = book
            .check(1, 10, &set, Some("com.apple.finder"), false)
            .unwrap_err();
        assert_eq!(e.code, HelperErrorCode::ActionFailed);
        assert!(e.message.contains("computer_type"), "{}", e.message);
        assert!(book
            .check(
                1,
                10,
                &set,
                Some("/System/Library/CoreServices/Finder.app"),
                false
            )
            .is_err());
        assert!(book
            .check(1, 10, &set, Some("com.apple.TextEdit"), false)
            .is_ok());
        let typed = WindowAction::Type {
            element: element("s00000001", 2),
            text: "new name".into(),
            submit: true,
        };
        assert!(book
            .check(1, 10, &typed, Some("com.apple.finder"), false)
            .is_ok());
    }

    /// A menu command saved by ⌘S alone that is turned off would be saved by
    /// scripting the application; one turned on, one with another shortcut
    /// or other modifiers, or one that does not say, would not.
    #[test]
    fn a_turned_off_save_would_be_scripted() {
        assert!(saves_by_script("s", 0, Some(false)));
        assert!(saves_by_script("S", 0, Some(false)));
        assert!(!saves_by_script("s", 0, Some(true)));
        assert!(!saves_by_script("s", 0, None));
        // ⇧⌘S (Save As / Duplicate), and a key other than S.
        assert!(!saves_by_script("s", 1, Some(false)));
        assert!(!saves_by_script("o", 0, Some(false)));
        // One turned on is of the window the application is on, and no other.
        assert!(is_save("s", 0) && !is_save("s", 1));
        assert!(names_only(7, [Some(7), Some(7)]));
        for named in [
            [Some(8), Some(8)],
            [Some(8), Some(7)],
            [Some(7), None],
            [None, None],
        ] {
            assert!(!names_only(7, named), "{named:?}");
        }
    }

    /// At the front, keys and typing wait for the person's modifiers: none
    /// is sent while one is held, and the agent is told which. In the
    /// background the held keys do not matter, and are not even asked.
    #[test]
    fn keys_at_the_front_wait_for_held_modifiers() {
        let front = ActDelivery::Foreground;
        assert!(keys_free(front, || Some(Vec::new())).is_ok());
        let e = keys_free(front, || Some(vec!["Ctrl"])).unwrap_err();
        assert_eq!(e.code, HelperErrorCode::ActionFailed);
        assert!(
            e.message.contains("holding down Ctrl right now"),
            "{}",
            e.message
        );
        assert!(e.message.contains("nothing was sent"), "{}", e.message);
        let e = keys_free(front, || Some(vec!["Ctrl", "Shift", "the Windows key"])).unwrap_err();
        assert!(
            e.message.contains("Ctrl, Shift and the Windows key"),
            "{}",
            e.message
        );
        assert!(keys_free(ActDelivery::Background, || unreachable!("not asked")).is_ok());
        // Where the platform will not say, nothing goes at the front either.
        let e = keys_free(front, || None).unwrap_err();
        assert_eq!(e.code, HelperErrorCode::ActionFailed);
        assert!(e.message.contains("cannot tell"), "{}", e.message);
    }

    /// Only a point needs the window measured — and Screen Recording, to
    /// measure it by.
    #[test]
    fn a_point_needs_screen_recording_and_an_element_does_not() {
        let at_point = WindowAction::Click {
            at: DriverTarget::Point(WindowPoint {
                x: 1.0,
                y: 2.0,
                window_width: 100.0,
                window_height: 100.0,
            }),
            button: PointerButton::Left,
            count: 1,
            modifiers: Modifiers::default(),
        };
        assert!(permissions_for(&at_point).contains(&OsPermission::ScreenRecording));
        let at_element = WindowAction::SetValue {
            element: element("s00000001", 1),
            value: "x".into(),
        };
        assert_eq!(permissions_for(&at_element), &[OsPermission::Accessibility]);
    }
}
