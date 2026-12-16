//! What a device may subscribe with. Anything else is refused before it is
//! stored: the Host would otherwise post to any URL a device names.

use codeg_relay_proto::{b64u_decode, b64u_encode};

use super::ece::{is_valid_p256_point, AUTH_SECRET_LEN, P256_POINT_LEN};
use super::PushKind;

/// Longest endpoint accepted, in bytes.
pub const ENDPOINT_MAX_BYTES: usize = 1024;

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

/// Why a subscription was refused (answered as 400).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubscriptionError {
    EndpointTooLong,
    EndpointNotHttps,
    EndpointHostNotAllowed,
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
    let p256dh = decode_key(p256dh)
        .filter(|key| key.len() == P256_POINT_LEN && is_valid_p256_point(key))
        .ok_or(SubscriptionError::BadP256dh)?;
    let auth = decode_key(auth)
        .filter(|secret| secret.len() == AUTH_SECRET_LEN)
        .ok_or(SubscriptionError::BadAuth)?;
    Ok(ValidSubscription {
        endpoint: endpoint.to_string(),
        p256dh: b64u_encode(p256dh),
        auth: b64u_encode(auth),
        events: validate_events(events)?,
    })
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
}
