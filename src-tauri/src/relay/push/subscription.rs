//! What a device may subscribe with. Anything else is refused before it is
//! stored: the Host would otherwise post to any URL a device names. A native
//! subscription names no URL at all: its pushes go to Codeg's gateway, for
//! the gateway's handle of the phone.

use codeg_relay_proto::{b64u_decode, b64u_encode};

use super::ece::{is_valid_p256_point, AUTH_SECRET_LEN, P256_POINT_LEN};
use super::PushKind;

/// Longest endpoint accepted, in bytes.
pub const ENDPOINT_MAX_BYTES: usize = 1024;
/// Longest gateway handle accepted, in bytes.
pub const HANDLE_MAX_BYTES: usize = 1024;
/// What every gateway handle starts with (its format's version).
const HANDLE_PREFIX: &str = "h1.";
/// The push platforms of the Codeg app.
const PLATFORMS: &[&str] = &["apns", "fcm"];

/// Push services' hosts. An endpoint elsewhere is refused.
const EXACT_HOSTS: &[&str] = &["fcm.googleapis.com"];
const HOST_SUFFIXES: &[&str] = &[
    ".push.services.mozilla.com",
    ".push.apple.com",
    ".notify.windows.com",
];

/// A subscription that passed every check, its keys decoded and the stored
/// spelling made canonical (base64url without padding).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidSubscription {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    pub events: Vec<String>,
}

/// A native subscription that passed every check, keys canonical as for
/// Web Push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidNativeSubscription {
    pub handle: String,
    pub platform: String,
    pub p256dh: String,
    pub auth: String,
    pub events: Vec<String>,
}

/// Why a subscription was refused (answered as 400).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubscriptionError {
    EndpointTooLong,
    EndpointNotHttps,
    EndpointHostNotAllowed,
    BadHandle,
    BadPlatform,
    BadP256dh,
    BadAuth,
    UnknownEvent(String),
}

impl std::fmt::Display for SubscriptionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EndpointTooLong => write!(f, "the endpoint is over {ENDPOINT_MAX_BYTES} bytes"),
            Self::EndpointNotHttps => f.write_str("the endpoint is not an https URL"),
            Self::EndpointHostNotAllowed => f.write_str("the endpoint is not a push service"),
            Self::BadHandle => write!(
                f,
                "the handle is not a push gateway handle of at most {HANDLE_MAX_BYTES} bytes"
            ),
            Self::BadPlatform => f.write_str("the platform is neither apns nor fcm"),
            Self::BadP256dh => f.write_str("p256dh is not a P-256 public key"),
            Self::BadAuth => write!(f, "auth is not {AUTH_SECRET_LEN} bytes"),
            Self::UnknownEvent(name) => write!(f, "unknown push event: {name}"),
        }
    }
}

impl SubscriptionError {
    /// A stable code for the error's `detail`.
    pub fn code(&self) -> &'static str {
        match self {
            Self::EndpointTooLong => "endpoint_too_long",
            Self::EndpointNotHttps => "endpoint_not_https",
            Self::EndpointHostNotAllowed => "endpoint_not_allowed",
            Self::BadHandle => "bad_handle",
            Self::BadPlatform => "bad_platform",
            Self::BadP256dh => "bad_p256dh",
            Self::BadAuth => "bad_auth",
            Self::UnknownEvent(_) => "unknown_event",
        }
    }
}

/// Checks a subscription as a device sent it.
pub fn validate(
    endpoint: &str,
    p256dh: &str,
    auth: &str,
    events: &[String],
) -> Result<ValidSubscription, SubscriptionError> {
    validate_endpoint(endpoint)?;
    let (p256dh, auth) = validate_keys(p256dh, auth)?;
    Ok(ValidSubscription {
        endpoint: endpoint.to_string(),
        p256dh,
        auth,
        events: validate_events(events)?,
    })
}

/// Checks a native subscription as the Codeg app sent it: a gateway handle
/// (`h1.` and base64url, at most [`HANDLE_MAX_BYTES`]), a known platform,
/// and the same keys and events as Web Push.
pub fn validate_native(
    handle: &str,
    platform: &str,
    p256dh: &str,
    auth: &str,
    events: &[String],
) -> Result<ValidNativeSubscription, SubscriptionError> {
    let sealed = handle
        .strip_prefix(HANDLE_PREFIX)
        .filter(|_| handle.len() <= HANDLE_MAX_BYTES)
        .ok_or(SubscriptionError::BadHandle)?;
    if sealed.is_empty()
        || !sealed
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(SubscriptionError::BadHandle);
    }
    if !PLATFORMS.contains(&platform) {
        return Err(SubscriptionError::BadPlatform);
    }
    let (p256dh, auth) = validate_keys(p256dh, auth)?;
    Ok(ValidNativeSubscription {
        handle: handle.to_string(),
        platform: platform.to_string(),
        p256dh,
        auth,
        events: validate_events(events)?,
    })
}

/// The subscriber's key and auth secret, decoded and spelled canonically.
fn validate_keys(p256dh: &str, auth: &str) -> Result<(String, String), SubscriptionError> {
    let p256dh = decode_key(p256dh)
        .filter(|key| key.len() == P256_POINT_LEN && is_valid_p256_point(key))
        .ok_or(SubscriptionError::BadP256dh)?;
    let auth = decode_key(auth)
        .filter(|secret| secret.len() == AUTH_SECRET_LEN)
        .ok_or(SubscriptionError::BadAuth)?;
    Ok((b64u_encode(p256dh), b64u_encode(auth)))
}

/// The event names, known ones only, each once, in the order given.
pub fn validate_events(events: &[String]) -> Result<Vec<String>, SubscriptionError> {
    let mut out: Vec<String> = Vec::with_capacity(events.len());
    for name in events {
        let Some(kind) = PushKind::from_event_name(name) else {
            return Err(SubscriptionError::UnknownEvent(
                name.chars().take(64).collect(),
            ));
        };
        let name = kind.as_str().to_string();
        if !out.contains(&name) {
            out.push(name);
        }
    }
    Ok(out)
}

fn validate_endpoint(endpoint: &str) -> Result<(), SubscriptionError> {
    if endpoint.len() > ENDPOINT_MAX_BYTES {
        return Err(SubscriptionError::EndpointTooLong);
    }
    let url = url::Url::parse(endpoint).map_err(|_| SubscriptionError::EndpointNotHttps)?;
    if url.scheme() != "https" {
        return Err(SubscriptionError::EndpointNotHttps);
    }
    // Credentials, another port or a fragment are nothing a push service
    // hands out.
    if !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.fragment().is_some()
    {
        return Err(SubscriptionError::EndpointHostNotAllowed);
    }
    let Some(url::Host::Domain(host)) = url.host() else {
        return Err(SubscriptionError::EndpointHostNotAllowed);
    };
    if host_allowed(host) {
        Ok(())
    } else {
        Err(SubscriptionError::EndpointHostNotAllowed)
    }
}

/// `host` (already lowercased by the URL parser) is a push service's.
fn host_allowed(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    EXACT_HOSTS.contains(&host)
        || HOST_SUFFIXES.iter().any(|suffix| {
            host.strip_suffix(suffix)
                .is_some_and(|label| !label.is_empty() && !label.ends_with('.'))
        })
}

/// Browsers hand the keys out as base64url; some add padding.
fn decode_key(text: &str) -> Option<Vec<u8>> {
    b64u_decode(text.trim().trim_end_matches('=')).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const P256DH: &str =
        "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
    const AUTH: &str = "BTBZMqHH6r4Tts7J_aSIgg";

    fn events(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    fn check(endpoint: &str) -> Result<ValidSubscription, SubscriptionError> {
        validate(endpoint, P256DH, AUTH, &events(&["turn_complete"]))
    }

    #[test]
    fn known_push_services_are_accepted() {
        for endpoint in [
            "https://fcm.googleapis.com/fcm/send/abc:def",
            "https://updates.push.services.mozilla.com/wpush/v2/gAAAA",
            "https://web.push.apple.com/QOk9",
            "https://wns2-par02p.notify.windows.com/w/?token=BQYAAA",
        ] {
            let valid = check(endpoint).unwrap_or_else(|e| panic!("{endpoint}: {e}"));
            assert_eq!(valid.endpoint, endpoint);
            assert_eq!(valid.p256dh, P256DH);
            assert_eq!(valid.auth, AUTH);
        }
    }

    #[test]
    fn padded_keys_are_stored_unpadded() {
        let valid = validate(
            "https://fcm.googleapis.com/fcm/send/x",
            &format!("{P256DH}="),
            &format!("{AUTH}=="),
            &[],
        )
        .unwrap();
        assert_eq!(valid.p256dh, P256DH);
        assert_eq!(valid.auth, AUTH);
    }

    #[test]
    fn endpoints_off_the_list_are_refused() {
        use SubscriptionError::*;
        let long = format!(
            "https://fcm.googleapis.com/{}",
            "a".repeat(ENDPOINT_MAX_BYTES)
        );
        let cases = [
            (long.as_str(), EndpointTooLong),
            ("http://fcm.googleapis.com/fcm/send/x", EndpointNotHttps),
            ("wss://fcm.googleapis.com/x", EndpointNotHttps),
            ("not a url", EndpointNotHttps),
            ("https://example.com/push", EndpointHostNotAllowed),
            (
                "https://fcm.googleapis.com.evil.example/x",
                EndpointHostNotAllowed,
            ),
            ("https://evilfcm.googleapis.com/x", EndpointHostNotAllowed),
            ("https://push.apple.com/x", EndpointHostNotAllowed),
            ("https://evil-push.apple.com/x", EndpointHostNotAllowed),
            ("https://user@fcm.googleapis.com/x", EndpointHostNotAllowed),
            ("https://fcm.googleapis.com:8443/x", EndpointHostNotAllowed),
            ("https://fcm.googleapis.com/x#frag", EndpointHostNotAllowed),
            ("https://142.250.0.1/x", EndpointHostNotAllowed),
        ];
        for (endpoint, expected) in cases {
            assert_eq!(check(endpoint), Err(expected), "{endpoint}");
        }
    }

    #[test]
    fn bad_keys_are_refused() {
        let endpoint = "https://fcm.googleapis.com/fcm/send/x";
        let none: Vec<String> = Vec::new();
        let mut off_curve = b64u_decode(P256DH).unwrap();
        off_curve[64] ^= 1;
        let mut compressed = b64u_decode(P256DH).unwrap();
        compressed.truncate(33);
        compressed[0] = 0x02;
        let (off_curve, compressed) = (b64u_encode(off_curve), b64u_encode(compressed));
        let too_long = b64u_encode([4u8; 66]);
        for p256dh in [
            "",
            "not base64!",
            off_curve.as_str(),
            compressed.as_str(),
            too_long.as_str(),
        ] {
            assert_eq!(
                validate(endpoint, p256dh, AUTH, &none),
                Err(SubscriptionError::BadP256dh),
                "{p256dh}"
            );
        }
        let (short, long) = (b64u_encode([1u8; 15]), b64u_encode([1u8; 17]));
        for auth in ["", "*", short.as_str(), long.as_str()] {
            assert_eq!(
                validate(endpoint, P256DH, auth, &none),
                Err(SubscriptionError::BadAuth),
                "{auth}"
            );
        }
    }

    #[test]
    fn events_are_known_names_once_each() {
        assert_eq!(
            validate_events(&events(&["error", "turn_complete", "error"])).unwrap(),
            events(&["error", "turn_complete"])
        );
        assert_eq!(
            validate_events(&events(&["turn_complete", "test"])),
            Err(SubscriptionError::UnknownEvent("test".into()))
        );
        assert_eq!(
            validate_events(&events(&["background_task"])),
            Err(SubscriptionError::UnknownEvent("background_task".into()))
        );
        assert!(validate_events(&[]).unwrap().is_empty());
    }

    #[test]
    fn native_subscriptions_need_a_handle_a_platform_and_good_keys() {
        let ok = |handle: &str, platform: &str| {
            validate_native(handle, platform, P256DH, AUTH, &events(&["error"]))
        };
        let valid = ok("h1.AQID-_x", "apns").unwrap();
        assert_eq!(valid.handle, "h1.AQID-_x");
        assert_eq!(valid.platform, "apns");
        assert_eq!((valid.p256dh.as_str(), valid.auth.as_str()), (P256DH, AUTH));
        assert_eq!(valid.events, events(&["error"]));
        assert!(ok("h1.x", "fcm").is_ok());
        let longest = format!("h1.{}", "a".repeat(HANDLE_MAX_BYTES - 3));
        assert!(ok(&longest, "fcm").is_ok());

        let too_long = format!("h1.{}", "a".repeat(HANDLE_MAX_BYTES - 2));
        for handle in ["", "h1.", "h2.AQID", "AQID", "h1.AQ ID", "h1.AQ=", too_long.as_str()] {
            assert_eq!(
                ok(handle, "apns"),
                Err(SubscriptionError::BadHandle),
                "{handle}"
            );
        }
        for platform in ["", "APNS", "hms", "webpush"] {
            assert_eq!(ok("h1.x", platform), Err(SubscriptionError::BadPlatform));
        }
        assert_eq!(
            validate_native("h1.x", "fcm", "nope", AUTH, &[]),
            Err(SubscriptionError::BadP256dh)
        );
        assert_eq!(
            validate_native("h1.x", "fcm", P256DH, "", &[]),
            Err(SubscriptionError::BadAuth)
        );
        assert_eq!(
            validate_native("h1.x", "fcm", P256DH, AUTH, &events(&["test"])),
            Err(SubscriptionError::UnknownEvent("test".into()))
        );
    }
}
