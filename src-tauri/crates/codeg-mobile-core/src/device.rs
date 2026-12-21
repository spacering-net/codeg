//! How this phone names itself to a computer: the device name it is listed
//! under (`Codeg iOS · iPhone 16`) and its user agent
//! (`CodegMobile/2.0.0 (iOS 18.2; iPhone17,3)`), which the computer's device
//! lists read to show the right icon.
//!
//! The app reads the raw facts from the system (`apps/codeg-mobile`,
//! `device.rs`): the model identifier (`hw.machine`, `iPhone17,3`) or the
//! Android model's name, and the OS version. What they read as is here.

/// What the system says about this phone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceFacts {
    /// `ios`, `android`, or the desktop OS the app is developed on.
    pub platform: String,
    /// iOS: the model identifier (`iPhone17,3`). Android: the model's
    /// marketing name, else its model (`Pixel 10`).
    pub model: Option<String>,
    /// `18.2`, `16`.
    pub os_version: Option<String>,
}

/// The marketing name of an iPhone or iPad model identifier. Covers the
/// models current iOS runs on; others read as their identifier.
pub fn apple_marketing_name(identifier: &str) -> Option<&'static str> {
    let name = match identifier {
        // iPhone
        "iPhone11,2" => "iPhone XS",
        "iPhone11,4" | "iPhone11,6" => "iPhone XS Max",
        "iPhone11,8" => "iPhone XR",
        "iPhone12,1" => "iPhone 11",
        "iPhone12,3" => "iPhone 11 Pro",
        "iPhone12,5" => "iPhone 11 Pro Max",
        "iPhone12,8" => "iPhone SE (2nd generation)",
        "iPhone13,1" => "iPhone 12 mini",
        "iPhone13,2" => "iPhone 12",
        "iPhone13,3" => "iPhone 12 Pro",
        "iPhone13,4" => "iPhone 12 Pro Max",
        "iPhone14,4" => "iPhone 13 mini",
        "iPhone14,5" => "iPhone 13",
        "iPhone14,2" => "iPhone 13 Pro",
        "iPhone14,3" => "iPhone 13 Pro Max",
        "iPhone14,6" => "iPhone SE (3rd generation)",
        "iPhone14,7" => "iPhone 14",
        "iPhone14,8" => "iPhone 14 Plus",
        "iPhone15,2" => "iPhone 14 Pro",
        "iPhone15,3" => "iPhone 14 Pro Max",
        "iPhone15,4" => "iPhone 15",
        "iPhone15,5" => "iPhone 15 Plus",
        "iPhone16,1" => "iPhone 15 Pro",
        "iPhone16,2" => "iPhone 15 Pro Max",
        "iPhone17,3" => "iPhone 16",
        "iPhone17,4" => "iPhone 16 Plus",
        "iPhone17,1" => "iPhone 16 Pro",
        "iPhone17,2" => "iPhone 16 Pro Max",
        "iPhone17,5" => "iPhone 16e",
        "iPhone18,3" => "iPhone 17",
        "iPhone18,1" => "iPhone 17 Pro",
        "iPhone18,2" => "iPhone 17 Pro Max",
        "iPhone18,4" => "iPhone Air",
        // iPad
        "iPad7,11" | "iPad7,12" => "iPad (7th generation)",
        "iPad11,6" | "iPad11,7" => "iPad (8th generation)",
        "iPad12,1" | "iPad12,2" => "iPad (9th generation)",
        "iPad13,18" | "iPad13,19" => "iPad (10th generation)",
        "iPad15,7" | "iPad15,8" => "iPad (A16)",
        "iPad11,3" | "iPad11,4" => "iPad Air (3rd generation)",
        "iPad13,1" | "iPad13,2" => "iPad Air (4th generation)",
        "iPad13,16" | "iPad13,17" => "iPad Air (5th generation)",
        "iPad14,8" | "iPad14,9" => "iPad Air 11-inch (M2)",
        "iPad14,10" | "iPad14,11" => "iPad Air 13-inch (M2)",
        "iPad15,3" | "iPad15,4" => "iPad Air 11-inch (M3)",
        "iPad15,5" | "iPad15,6" => "iPad Air 13-inch (M3)",
        "iPad11,1" | "iPad11,2" => "iPad mini (5th generation)",
        "iPad14,1" | "iPad14,2" => "iPad mini (6th generation)",
        "iPad16,1" | "iPad16,2" => "iPad mini (A17 Pro)",
        "iPad8,9" | "iPad8,10" => "iPad Pro 11-inch (2nd generation)",
        "iPad8,11" | "iPad8,12" => "iPad Pro 12.9-inch (4th generation)",
        "iPad13,4" | "iPad13,5" | "iPad13,6" | "iPad13,7" => "iPad Pro 11-inch (3rd generation)",
        "iPad13,8" | "iPad13,9" | "iPad13,10" | "iPad13,11" => {
            "iPad Pro 12.9-inch (5th generation)"
        }
        "iPad14,3" | "iPad14,4" => "iPad Pro 11-inch (4th generation)",
        "iPad14,5" | "iPad14,6" => "iPad Pro 12.9-inch (6th generation)",
        "iPad16,3" | "iPad16,4" => "iPad Pro 11-inch (M4)",
        "iPad16,5" | "iPad16,6" => "iPad Pro 13-inch (M4)",
        _ => return None,
    };
    Some(name)
}

/// What the platform is called in names and user agents.
fn platform_label(platform: &str) -> String {
    match platform {
        "ios" => "iOS".to_string(),
        "android" => "Android".to_string(),
        "macos" => "macOS".to_string(),
        "windows" => "Windows".to_string(),
        "linux" => "Linux".to_string(),
        other => other.to_string(),
    }
}

/// Control characters and the separators of the user agent's comment
/// dropped, trimmed; `None` when nothing is left.
fn clean(text: &str) -> Option<String> {
    let cleaned: String = text
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '(' | ')' | ';'))
        .take(64)
        .collect();
    let cleaned = cleaned.trim();
    (!cleaned.is_empty()).then(|| cleaned.to_string())
}

/// The model as people know it: an Apple identifier's marketing name, else
/// what the system said.
fn model_name(facts: &DeviceFacts) -> Option<String> {
    let model = clean(facts.model.as_deref()?)?;
    if facts.platform == "ios" {
        if let Some(name) = apple_marketing_name(&model) {
            return Some(name.to_string());
        }
    }
    Some(model)
}

/// The name a computer lists this phone under: `Codeg iOS · iPhone 16`,
/// `Codeg Android · Pixel 10`; `Codeg iOS` when the model is unknown.
pub fn device_label(facts: &DeviceFacts) -> String {
    let base = match facts.platform.as_str() {
        "ios" | "android" => format!("Codeg {}", platform_label(&facts.platform)),
        other => format!("Codeg mobile ({other})"),
    };
    match model_name(facts) {
        Some(model) => format!("{base} · {model}"),
        None => base,
    }
}

/// The user agent of every request this phone makes itself:
/// `CodegMobile/<app version> (<OS> <version>; <model identifier>)`. The
/// computer's device lists key their iOS / Android icon on it.
pub fn user_agent(facts: &DeviceFacts, app_version: &str) -> String {
    let mut os = platform_label(&facts.platform);
    if let Some(version) = facts.os_version.as_deref().and_then(clean) {
        os.push(' ');
        os.push_str(&version);
    }
    match facts.model.as_deref().and_then(clean) {
        Some(model) => format!("CodegMobile/{app_version} ({os}; {model})"),
        None => format!("CodegMobile/{app_version} ({os})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(platform: &str, model: Option<&str>, os: Option<&str>) -> DeviceFacts {
        DeviceFacts {
            platform: platform.into(),
            model: model.map(str::to_string),
            os_version: os.map(str::to_string),
        }
    }

    #[test]
    fn an_iphone_is_named_by_its_marketing_name() {
        let iphone = facts("ios", Some("iPhone17,3"), Some("18.2"));
        assert_eq!(device_label(&iphone), "Codeg iOS · iPhone 16");
        assert_eq!(
            user_agent(&iphone, "2.0.0"),
            "CodegMobile/2.0.0 (iOS 18.2; iPhone17,3)"
        );
        let ipad = facts("ios", Some("iPad16,3"), Some("18.1"));
        assert_eq!(device_label(&ipad), "Codeg iOS · iPad Pro 11-inch (M4)");
    }

    #[test]
    fn an_unknown_model_reads_as_its_identifier() {
        let future = facts("ios", Some("iPhone99,1"), Some("27.0"));
        assert_eq!(device_label(&future), "Codeg iOS · iPhone99,1");
    }

    #[test]
    fn an_android_phone_is_named_by_what_it_says() {
        let pixel = facts("android", Some("Pixel 10"), Some("16"));
        assert_eq!(device_label(&pixel), "Codeg Android · Pixel 10");
        assert_eq!(
            user_agent(&pixel, "2.0.0"),
            "CodegMobile/2.0.0 (Android 16; Pixel 10)"
        );
    }

    #[test]
    fn nothing_known_still_names_the_platform() {
        let bare = facts("android", None, None);
        assert_eq!(device_label(&bare), "Codeg Android");
        assert_eq!(user_agent(&bare, "2.0.0"), "CodegMobile/2.0.0 (Android)");
        assert_eq!(
            device_label(&facts("macos", None, None)),
            "Codeg mobile (macos)"
        );
    }

    #[test]
    fn what_the_system_says_cannot_break_the_user_agent() {
        let odd = facts("android", Some(" Phone (5); x\n"), Some("16)"));
        assert_eq!(
            user_agent(&odd, "2.0.0"),
            "CodegMobile/2.0.0 (Android 16; Phone 5 x)"
        );
        assert_eq!(
            device_label(&facts("android", Some("   "), None)),
            "Codeg Android"
        );
    }
}
