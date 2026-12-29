//! The system's microphone permission, asked for before the page records:
//! without it, a webview may hand out a silent recording and no error.
//! Desktop only.

use serde::Serialize;

use crate::app_error::AppCommandError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MicPermission {
    Granted,
    Denied,
    /// Not asked yet.
    Prompt,
    /// This system has none for codeg to ask about; the webview decides.
    Unsupported,
}

/// The permission as it stands, or with `request` after asking for it if it
/// was never asked (returns when the person has answered).
#[tauri::command]
pub async fn voice_mic_permission(request: bool) -> Result<MicPermission, AppCommandError> {
    #[cfg(target_os = "macos")]
    let permission = macos::permission(request).await;
    #[cfg(not(target_os = "macos"))]
    let permission = {
        let _ = request;
        MicPermission::Unsupported
    };
    Ok(permission)
}

/// Open the system's settings where microphone access is given.
#[tauri::command]
pub async fn voice_open_mic_settings() -> Result<(), AppCommandError> {
    let Some(url) = mic_settings_url() else {
        return Ok(());
    };
    tauri_plugin_opener::open_url(url, None::<&str>).map_err(|e| {
        AppCommandError::external_command("Failed to open the microphone settings", e.to_string())
    })
}

/// Linux has no such page: access there is the sound server's, not a switch.
fn mic_settings_url() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        Some("x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone")
    } else if cfg!(target_os = "windows") {
        Some("ms-settings:privacy-microphone")
    } else {
        None
    }
}

/// `AVAuthorizationStatus` as codeg reports it. Restricted (a managed or
/// parental-control Mac) is a no like any other: nothing can be recorded.
#[cfg(any(target_os = "macos", test))]
fn from_authorization_status(status: isize) -> MicPermission {
    match status {
        0 => MicPermission::Prompt,
        3 => MicPermission::Granted,
        _ => MicPermission::Denied,
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;
    use std::sync::Mutex;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;
    use tokio::sync::oneshot;

    use super::{from_authorization_status, MicPermission};

    // Two calls, so AVFoundation is messaged directly rather than through a
    // binding crate of its own. Linking it is what registers the class.
    #[link(name = "AVFoundation", kind = "framework")]
    extern "C" {
        /// An `NSString *` constant.
        static AVMediaTypeAudio: *const c_void;
    }

    fn audio() -> &'static NSString {
        // SAFETY: the framework is linked, so its constant is set before any
        // code of ours runs, and it is never released.
        unsafe { &*AVMediaTypeAudio.cast::<NSString>() }
    }

    pub(super) async fn permission(request: bool) -> MicPermission {
        // macOS kills a process that asks for the microphone without saying
        // what for, and a binary run on its own (no bundle, not `tauri dev`)
        // has no Info.plist to say it in.
        if !has_usage_description() {
            return MicPermission::Unsupported;
        }
        let current = status();
        if !request || current != MicPermission::Prompt {
            return current;
        }
        match ask().await {
            Ok(true) => MicPermission::Granted,
            _ => status(),
        }
    }

    fn has_usage_description() -> bool {
        let key = NSString::from_str("NSMicrophoneUsageDescription");
        // SAFETY: NSBundle reads its Info.plist from any thread; both methods
        // are messaged with their documented argument and return types.
        let value: Option<Retained<AnyObject>> = unsafe {
            let bundle: Retained<AnyObject> = msg_send![class!(NSBundle), mainBundle];
            msg_send![&*bundle, objectForInfoDictionaryKey: &*key]
        };
        value.is_some()
    }

    fn status() -> MicPermission {
        // SAFETY: a class method callable from any thread; it takes an
        // AVMediaType (a string) and returns an NSInteger enum.
        let status: isize =
            unsafe { msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: audio()] };
        from_authorization_status(status)
    }

    /// Raise the system's dialog. Answers when the person has.
    fn ask() -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        // Called once, on a queue of the system's choosing.
        let tx = Mutex::new(Some(tx));
        let answered = RcBlock::new(move |granted: Bool| {
            if let Some(tx) = tx.lock().ok().and_then(|mut tx| tx.take()) {
                let _ = tx.send(granted.as_bool());
            }
        });
        // SAFETY: a class method callable from any thread. It copies the block,
        // which therefore outlives this function's own reference, and what the
        // block captured is safe to use from the thread it is called on.
        unsafe {
            let _: () = msg_send![
                class!(AVCaptureDevice),
                requestAccessForMediaType: audio(),
                completionHandler: &*answered
            ];
        }
        rx
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_authorized_status_is_granted() {
        assert_eq!(from_authorization_status(0), MicPermission::Prompt);
        assert_eq!(from_authorization_status(1), MicPermission::Denied);
        assert_eq!(from_authorization_status(2), MicPermission::Denied);
        assert_eq!(from_authorization_status(3), MicPermission::Granted);
        // One added by a later system: not known to be a yes.
        assert_eq!(from_authorization_status(4), MicPermission::Denied);
    }

    #[test]
    fn permission_is_spelled_as_the_page_expects() {
        let spelled = |permission| serde_json::to_value(permission).unwrap();
        assert_eq!(spelled(MicPermission::Granted), "granted");
        assert_eq!(spelled(MicPermission::Denied), "denied");
        assert_eq!(spelled(MicPermission::Prompt), "prompt");
        assert_eq!(spelled(MicPermission::Unsupported), "unsupported");
    }

    #[test]
    fn settings_page_exists_where_the_system_has_a_switch() {
        assert_eq!(
            mic_settings_url().is_some(),
            cfg!(any(target_os = "macos", target_os = "windows"))
        );
    }
}
