//! The two request bodies and their checks (design §3.3, §3.4).

use serde::Deserialize;

use crate::b64::{b64u_decode, hex_decode, is_b64u};
use crate::handle::Target;
use crate::upstream::Message;

/// Decoded ciphertext sizes accepted. The computers pad every payload to
/// the same size (about 1.1 KB); 2048 still leaves the upstream request
/// under the 4 KB APNs and FCM take.
pub const BODY_MIN: usize = 87;
pub const BODY_MAX: usize = 2048;
/// Longest `ttl`, in seconds (a day; computers use 6 h and 1 h).
pub const TTL_MAX: u64 = 86_400;
/// Longest `topic`, in base64url characters.
pub const TOPIC_MAX: usize = 32;

/// aes128gcm (RFC 8188 §2.1): `salt[16] ‖ rs[4] ‖ idlen[1] ‖ keyid[idlen]`,
/// the key id being the sender's uncompressed P-256 point (RFC 8291).
const SALT_LEN: usize = 16;
const IDLEN_AT: usize = SALT_LEN + 4;
const P256_POINT_LEN: usize = 65;
const RS_MIN: u32 = 18;

/// A register request that passed its checks.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Registration {
    pub target: Target,
    pub token: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RegisterError {
    /// 400 `bad_request`: not the JSON the endpoint takes.
    BadRequest,
    /// 400 `bad_token`: a token this platform cannot have.
    BadToken,
}

#[derive(Deserialize)]
struct RawRegister {
    platform: String,
    #[serde(default)]
    env: Option<String>,
    token: String,
}

/// `{"platform":"apns","env":"production","token":"<hex>"}` or
/// `{"platform":"fcm","token":"<FID>"}`. The platform label for metrics comes
/// back with an error once the platform is known.
pub(crate) fn parse_register(body: &[u8]) -> Result<Registration, (RegisterError, &'static str)> {
    let raw: RawRegister =
        serde_json::from_slice(body).map_err(|_| (RegisterError::BadRequest, "unknown"))?;
    let (target, token) = match raw.platform.as_str() {
        "apns" => {
            let target = match raw.env.as_deref() {
                Some("production") => Target::ApnsProduction,
                // `development` is the `aps-environment` entitlement's name
                // for the sandbox.
                Some("sandbox" | "development") => Target::ApnsSandbox,
                _ => return Err((RegisterError::BadRequest, "apns")),
            };
            let token = hex_decode(raw.token.trim()).ok_or((RegisterError::BadToken, "apns"))?;
            (target, token)
        }
        "fcm" => (Target::Fcm, raw.token.into_bytes()),
        _ => return Err((RegisterError::BadRequest, "unknown")),
    };
    if !target.accepts(&token) {
        return Err((RegisterError::BadToken, target.platform()));
    }
    Ok(Registration { target, token })
}

/// A send request that passed its checks.
#[derive(Debug)]
pub(crate) struct SendRequest {
    pub handle: String,
    pub message: Message,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SendError {
    /// 400 `bad_request`.
    BadRequest,
    /// 413 `too_large`: the ciphertext is over [`BODY_MAX`].
    TooLarge,
}

#[derive(Deserialize)]
struct RawSend {
    handle: String,
    body: String,
    ttl: u64,
    #[serde(default)]
    urgent: bool,
    #[serde(default)]
    topic: Option<String>,
}

/// `{"handle":"h1.…","body":"<base64url aes128gcm>","ttl":3600,"urgent":true,"topic":"…"}`.
/// The handle itself is checked by opening it.
pub(crate) fn parse_send(body: &[u8]) -> Result<SendRequest, SendError> {
    let raw: RawSend = serde_json::from_slice(body).map_err(|_| SendError::BadRequest)?;
    // Anything that would decode to more than BODY_MAX is too large before
    // decoding it.
    if raw.body.len() > BODY_MAX.div_ceil(3) * 4 {
        return Err(SendError::TooLarge);
    }
    let ciphertext = b64u_decode(&raw.body).ok_or(SendError::BadRequest)?;
    if ciphertext.len() > BODY_MAX {
        return Err(SendError::TooLarge);
    }
    if ciphertext.len() < BODY_MIN || !aes128gcm_header_ok(&ciphertext) {
        return Err(SendError::BadRequest);
    }
    let ttl = u32::try_from(raw.ttl)
        .ok()
        .filter(|ttl| u64::from(*ttl) <= TTL_MAX)
        .ok_or(SendError::BadRequest)?;
    if let Some(topic) = &raw.topic {
        if topic.is_empty() || topic.len() > TOPIC_MAX || !is_b64u(topic) {
            return Err(SendError::BadRequest);
        }
    }
    Ok(SendRequest {
        handle: raw.handle,
        message: Message {
            body: ciphertext,
            ttl,
            urgent: raw.urgent,
            topic: raw.topic,
        },
    })
}

/// The aes128gcm header a computer's `ece::encrypt` writes: a 65-byte key
/// id that is an uncompressed point, and a record size that fits a tag.
fn aes128gcm_header_ok(body: &[u8]) -> bool {
    if body.len() <= IDLEN_AT + P256_POINT_LEN {
        return false;
    }
    let rs = u32::from_be_bytes([body[16], body[17], body[18], body[19]]);
    let idlen = usize::from(body[IDLEN_AT]);
    idlen == P256_POINT_LEN && body[IDLEN_AT + 1] == 0x04 && rs >= RS_MIN
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::b64::b64u_encode;

    /// A body with a valid aes128gcm header: `len` bytes in all.
    pub fn ciphertext(len: usize) -> Vec<u8> {
        let mut body = vec![0u8; len];
        body[..16].copy_from_slice(&[9u8; 16]);
        body[16..20].copy_from_slice(&4096u32.to_be_bytes());
        body[20] = 65;
        body[21] = 0x04;
        body
    }

    fn send_json(body: &[u8], ttl: i64, topic: Option<&str>) -> String {
        let mut value = serde_json::json!({
            "handle": "h1.x",
            "body": b64u_encode(body),
            "ttl": ttl,
            "urgent": true,
        });
        if let Some(topic) = topic {
            value["topic"] = serde_json::json!(topic);
        }
        value.to_string()
    }

    #[test]
    fn register_takes_apns_and_fcm() {
        let apns =
            parse_register(br#"{"platform":"apns","env":"production","token":"00ABcdef00112233"}"#)
                .unwrap();
        assert_eq!(apns.target, Target::ApnsProduction);
        assert_eq!(
            apns.token,
            vec![0x00, 0xab, 0xcd, 0xef, 0x00, 0x11, 0x22, 0x33]
        );
        for env in ["sandbox", "development"] {
            let body = format!(
                r#"{{"platform":"apns","env":"{env}","token":"{}"}}"#,
                "ab".repeat(32)
            );
            assert_eq!(
                parse_register(body.as_bytes()).unwrap().target,
                Target::ApnsSandbox
            );
        }
        let fcm = parse_register(br#"{"platform":"fcm","token":"fid-123"}"#).unwrap();
        assert_eq!(fcm.target, Target::Fcm);
        assert_eq!(fcm.token, b"fid-123");
    }

    #[test]
    fn register_refuses_bad_tokens_and_requests() {
        let long_hex = "ab".repeat(129);
        let long_fid = "f".repeat(513);
        for (body, expected) in [
            (
                r#"{"platform":"apns","env":"production","token":"abc"}"#.to_owned(),
                (RegisterError::BadToken, "apns"),
            ),
            (
                r#"{"platform":"apns","env":"production","token":"zz00zz00zz00zz00"}"#.to_owned(),
                (RegisterError::BadToken, "apns"),
            ),
            (
                r#"{"platform":"apns","env":"production","token":"00112233445566"}"#.to_owned(),
                (RegisterError::BadToken, "apns"),
            ),
            (
                format!(r#"{{"platform":"apns","env":"production","token":"{long_hex}"}}"#),
                (RegisterError::BadToken, "apns"),
            ),
            (
                r#"{"platform":"fcm","token":""}"#.to_owned(),
                (RegisterError::BadToken, "fcm"),
            ),
            (
                format!(r#"{{"platform":"fcm","token":"{long_fid}"}}"#),
                (RegisterError::BadToken, "fcm"),
            ),
            (
                r#"{"platform":"apns","token":"0011223344556677"}"#.to_owned(),
                (RegisterError::BadRequest, "apns"),
            ),
            (
                r#"{"platform":"apns","env":"staging","token":"0011223344556677"}"#.to_owned(),
                (RegisterError::BadRequest, "apns"),
            ),
            (
                r#"{"platform":"hms","token":"x"}"#.to_owned(),
                (RegisterError::BadRequest, "unknown"),
            ),
            (
                r#"{"platform":"fcm"}"#.to_owned(),
                (RegisterError::BadRequest, "unknown"),
            ),
            (
                r#"{"platform":"fcm","token":5}"#.to_owned(),
                (RegisterError::BadRequest, "unknown"),
            ),
            (
                "not json".to_owned(),
                (RegisterError::BadRequest, "unknown"),
            ),
        ] {
            assert_eq!(
                parse_register(body.as_bytes()).err(),
                Some(expected),
                "{body}"
            );
        }
    }

    #[test]
    fn send_takes_a_well_formed_request() {
        let body = ciphertext(1100);
        let request = parse_send(send_json(&body, 3600, Some("AbC-_9")).as_bytes()).unwrap();
        assert_eq!(request.handle, "h1.x");
        assert_eq!(request.message.body, body);
        assert_eq!(request.message.ttl, 3600);
        assert!(request.message.urgent);
        assert_eq!(request.message.topic.as_deref(), Some("AbC-_9"));
        // Padding is fine; urgent and topic may be left out.
        let padded = serde_json::json!({
            "handle": "h1.x",
            "body": format!("{}=", b64u_encode(&ciphertext(BODY_MIN + 1))),
            "ttl": 0,
        });
        let request = parse_send(padded.to_string().as_bytes()).unwrap();
        assert!(!request.message.urgent);
        assert_eq!(request.message.topic, None);
    }

    #[test]
    fn send_checks_sizes() {
        assert!(parse_send(send_json(&ciphertext(BODY_MIN), 60, None).as_bytes()).is_ok());
        assert!(parse_send(send_json(&ciphertext(BODY_MAX), 60, None).as_bytes()).is_ok());
        assert_eq!(
            parse_send(send_json(&ciphertext(BODY_MIN - 1), 60, None).as_bytes()).err(),
            Some(SendError::BadRequest)
        );
        assert_eq!(
            parse_send(send_json(&ciphertext(BODY_MAX + 1), 60, None).as_bytes()).err(),
            Some(SendError::TooLarge)
        );
        assert_eq!(
            parse_send(send_json(&ciphertext(BODY_MAX * 2), 60, None).as_bytes()).err(),
            Some(SendError::TooLarge)
        );
    }

    #[test]
    fn send_checks_the_aes128gcm_header() {
        let mut bad_idlen = ciphertext(200);
        bad_idlen[20] = 64;
        let mut compressed = ciphertext(200);
        compressed[21] = 0x02;
        let mut small_rs = ciphertext(200);
        small_rs[16..20].copy_from_slice(&17u32.to_be_bytes());
        let mut rs_18 = ciphertext(200);
        rs_18[16..20].copy_from_slice(&18u32.to_be_bytes());
        for (body, ok) in [
            (bad_idlen, false),
            (compressed, false),
            (small_rs, false),
            (rs_18, true),
        ] {
            assert_eq!(
                parse_send(send_json(&body, 60, None).as_bytes()).is_ok(),
                ok
            );
        }
    }

    #[test]
    fn send_checks_ttl_topic_and_encoding() {
        let body = ciphertext(200);
        for (json, ok) in [
            (send_json(&body, 86_400, None), true),
            (send_json(&body, 86_401, None), false),
            (send_json(&body, -1, None), false),
            (send_json(&body, 60, Some(&"a".repeat(32))), true),
            (send_json(&body, 60, Some(&"a".repeat(33))), false),
            (send_json(&body, 60, Some("")), false),
            (send_json(&body, 60, Some("a+b")), false),
            (send_json(&body, 60, Some("a=")), false),
            (
                r#"{"handle":"h1.x","body":"!!!","ttl":1}"#.to_owned(),
                false,
            ),
            (r#"{"handle":"h1.x","ttl":1}"#.to_owned(), false),
            (r#"{"body":"AAAA","ttl":1}"#.to_owned(), false),
            ("[]".to_owned(), false),
        ] {
            assert_eq!(parse_send(json.as_bytes()).is_ok(), ok, "{json}");
        }
        // Standard base64 is not base64url.
        let standard = serde_json::json!({
            "handle": "h1.x",
            "body": crate::b64::b64_encode(&[0xfb; 120]),
            "ttl": 1,
        });
        assert_eq!(
            parse_send(standard.to_string().as_bytes()).err(),
            Some(SendError::BadRequest)
        );
    }
}
