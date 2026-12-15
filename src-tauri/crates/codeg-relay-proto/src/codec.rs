//! Encodings and small primitives shared by every module: base64url, the
//! base32 `hostId`, SHA-256, HKDF-SHA256 and relay origin normalization.

use std::fmt::Write as _;
use std::net::{Ipv4Addr, Ipv6Addr};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use data_encoding::BASE32_NOPAD;
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::consts::HOST_ID_LEN;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CodecError {
    #[error("invalid base64url (padding and non-alphabet characters are rejected)")]
    Base64,
    #[error("expected {expected} bytes, got {actual}")]
    Length { expected: usize, actual: usize },
}

/// Base64url without padding (RFC 4648 §5).
pub fn b64u_encode(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Strict base64url decoding: padding, the standard alphabet's `+`/`/`,
/// whitespace and non-canonical trailing bits are all rejected, so every
/// value has exactly one accepted spelling.
pub fn b64u_decode(text: &str) -> Result<Vec<u8>, CodecError> {
    URL_SAFE_NO_PAD.decode(text).map_err(|_| CodecError::Base64)
}

/// [`b64u_decode`] into a fixed-size array.
pub fn b64u_decode_array<const N: usize>(text: &str) -> Result<[u8; N], CodecError> {
    let bytes = b64u_decode(text)?;
    <[u8; N]>::try_from(bytes.as_slice()).map_err(|_| CodecError::Length {
        expected: N,
        actual: bytes.len(),
    })
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// Constant-time equality. Slices of different lengths compare unequal
/// (the length itself is not secret).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    bool::from(a.ct_eq(b))
}

/// `HKDF(ikm, info, len)`: HKDF-SHA256 with an empty salt. `None` only when
/// `len` exceeds what HKDF-SHA256 can produce (255 × 32 bytes).
pub fn hkdf_sha256(ikm: &[u8], info: &str, len: usize) -> Option<Vec<u8>> {
    let hk = Hkdf::<Sha256>::new(None, ikm);
    let mut okm = vec![0u8; len];
    hk.expand(info.as_bytes(), &mut okm).ok()?;
    Some(okm)
}

/// 32-byte HKDF output, which can never exceed HKDF-SHA256's limit.
pub(crate) fn hkdf32(ikm: &[u8], info: &str) -> [u8; 32] {
    let hk = Hkdf::<Sha256>::new(None, ikm);
    let mut okm = [0u8; 32];
    hk.expand(info.as_bytes(), &mut okm)
        .expect("32 bytes is within HKDF-SHA256's output limit");
    okm
}

/// `base32lower(SHA-256(pk)[0..16])`, 26 characters.
pub fn host_id_from_pk(ed25519_pk: &[u8; 32]) -> String {
    let digest = sha256(ed25519_pk);
    BASE32_NOPAD.encode(&digest[..16]).to_ascii_lowercase()
}

/// Whether `text` is a well-formed `hostId`: 26 lowercase base32 characters
/// encoding exactly 16 bytes (canonical trailing bits).
pub fn is_valid_host_id(text: &str) -> bool {
    if text.len() != HOST_ID_LEN
        || !text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
    {
        return false;
    }
    let upper = text.to_ascii_uppercase();
    matches!(BASE32_NOPAD.decode(upper.as_bytes()), Ok(bytes) if bytes.len() == 16)
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OriginError {
    #[error("empty relay address")]
    Empty,
    #[error("relay address must start with https://, http://, wss:// or ws://")]
    Scheme,
    #[error("relay address must not contain a user name or password")]
    UserInfo,
    #[error("relay address must not contain a path")]
    Path,
    #[error("relay address must not contain a query")]
    Query,
    #[error("relay address must not contain a fragment")]
    Fragment,
    #[error("invalid host in relay address")]
    Host,
    #[error("invalid port in relay address")]
    Port,
}

/// Normalizes a relay address to its origin: `scheme://host[:port]` with a
/// lowercase scheme and host, IDN converted to punycode, `wss`→`https`,
/// `ws`→`http`, the default port removed and no trailing slash. IPv6
/// literals keep their brackets and use the WHATWG serialization.
///
/// Anything that would make two spellings of one relay compare unequal in a
/// surprising way is rejected rather than guessed at: user info, a query, a
/// fragment, any path other than `/`, percent signs, numeric host forms that
/// are not a plain dotted quad, and a trailing dot.
pub fn normalize_origin(input: &str) -> Result<String, OriginError> {
    // Not trimmed: surrounding whitespace is refused like any other stray
    // character (callers taking user input trim it first).
    let text = input;
    if text.is_empty() {
        return Err(OriginError::Empty);
    }
    let (scheme_raw, rest) = text.split_once("://").ok_or(OriginError::Scheme)?;
    let scheme = match scheme_raw.to_ascii_lowercase().as_str() {
        "https" | "wss" => "https",
        "http" | "ws" => "http",
        _ => return Err(OriginError::Scheme),
    };
    if rest.contains('#') {
        return Err(OriginError::Fragment);
    }
    if rest.contains('?') {
        return Err(OriginError::Query);
    }
    if rest.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(OriginError::Host);
    }
    if rest.contains('\\') {
        return Err(OriginError::Path);
    }
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if !(path.is_empty() || path == "/") {
        return Err(OriginError::Path);
    }
    if authority.contains('@') {
        return Err(OriginError::UserInfo);
    }
    if authority.is_empty() {
        return Err(OriginError::Host);
    }

    let (host, port_text) = if let Some(after) = authority.strip_prefix('[') {
        let end = after.find(']').ok_or(OriginError::Host)?;
        let addr: Ipv6Addr = after[..end].parse().map_err(|_| OriginError::Host)?;
        let tail = &after[end + 1..];
        let port = if tail.is_empty() {
            None
        } else {
            Some(tail.strip_prefix(':').ok_or(OriginError::Host)?)
        };
        // Only literals already in the canonical form (up to case) are
        // accepted: other spellings are not reproduced by every parser.
        let canonical = format_ipv6(&addr);
        if canonical != after[..end].to_ascii_lowercase() {
            return Err(OriginError::Host);
        }
        (format!("[{canonical}]"), port)
    } else {
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        };
        (normalize_hostname(host)?, port)
    };

    let port = match port_text {
        Some(text) => Some(parse_port(text)?),
        None => None,
    };
    let default_port = if scheme == "https" { 443 } else { 80 };
    Ok(match port {
        Some(port) if port != default_port => format!("{scheme}://{host}:{port}"),
        _ => format!("{scheme}://{host}"),
    })
}

fn parse_port(text: &str) -> Result<u16, OriginError> {
    // Canonical digits only: `0443` is refused, not read as 443.
    if text.is_empty()
        || text.len() > 5
        || text.starts_with('0')
        || !text.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(OriginError::Port);
    }
    match text.parse::<u16>() {
        Ok(0) | Err(_) => Err(OriginError::Port),
        Ok(port) => Ok(port),
    }
}

fn normalize_hostname(host: &str) -> Result<String, OriginError> {
    if host.is_empty() || host.contains('%') {
        return Err(OriginError::Host);
    }
    let ascii = idna::domain_to_ascii(host).map_err(|_| OriginError::Host)?;
    if ascii.is_empty()
        || ascii.starts_with('.')
        || ascii.ends_with('.')
        || ascii.contains("..")
        || !ascii
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
    {
        return Err(OriginError::Host);
    }
    // A host whose last label is numeric is an IPv4 address to a URL parser,
    // which also accepts forms like `127.1` or `0x7f.1`. Only the plain
    // dotted quad is accepted so every implementation agrees on the result.
    let last = ascii.rsplit('.').next().unwrap_or_default();
    let numeric_label = !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit());
    let hex_label = last.len() >= 2
        && last.starts_with("0x")
        && last[2..].bytes().all(|b| b.is_ascii_hexdigit());
    if numeric_label || hex_label {
        let addr: Ipv4Addr = ascii.parse().map_err(|_| OriginError::Host)?;
        if addr.to_string() != ascii {
            return Err(OriginError::Host);
        }
    }
    Ok(ascii)
}

/// IPv6 serialization of the WHATWG URL standard: lowercase hex, the first
/// longest run of two or more zero pieces compressed to `::`.
fn format_ipv6(addr: &Ipv6Addr) -> String {
    let pieces = addr.segments();
    let mut compress: Option<usize> = None;
    let mut best_len = 1;
    let mut idx = 0;
    while idx < pieces.len() {
        if pieces[idx] == 0 {
            let start = idx;
            while idx < pieces.len() && pieces[idx] == 0 {
                idx += 1;
            }
            if idx - start > best_len {
                best_len = idx - start;
                compress = Some(start);
            }
        } else {
            idx += 1;
        }
    }

    let mut out = String::new();
    let mut ignore_zero = false;
    for (idx, piece) in pieces.iter().enumerate() {
        if ignore_zero && *piece == 0 {
            continue;
        }
        ignore_zero = false;
        if compress == Some(idx) {
            out.push_str(if idx == 0 { "::" } else { ":" });
            ignore_zero = true;
            continue;
        }
        let _ = write!(out, "{piece:x}");
        if idx != pieces.len() - 1 {
            out.push(':');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64u_round_trip_and_strictness() {
        let data = [0xfbu8, 0xff, 0xfe, 0x00, 0x01];
        let text = b64u_encode(data);
        assert_eq!(text, "-__-AAE");
        assert_eq!(b64u_decode(&text).unwrap(), data);
        assert_eq!(b64u_decode("").unwrap(), Vec::<u8>::new());
        // Padding, the standard alphabet and junk are rejected.
        assert_eq!(b64u_decode("AQ=="), Err(CodecError::Base64));
        assert_eq!(b64u_decode("+/8"), Err(CodecError::Base64));
        assert_eq!(b64u_decode("AQ A"), Err(CodecError::Base64));
        // Non-canonical trailing bits ("AR" decodes to 0x01 with stray bits).
        assert_eq!(b64u_decode("AR"), Err(CodecError::Base64));
        assert_eq!(
            b64u_decode_array::<4>(&b64u_encode([1u8, 2, 3])),
            Err(CodecError::Length {
                expected: 4,
                actual: 3
            })
        );
        assert_eq!(
            b64u_decode_array::<3>(&b64u_encode([1u8, 2, 3])).unwrap(),
            [1, 2, 3]
        );
    }

    #[test]
    fn host_id_shape() {
        let id = host_id_from_pk(&[0u8; 32]);
        assert_eq!(id.len(), HOST_ID_LEN);
        assert!(is_valid_host_id(&id));
        assert!(!is_valid_host_id(&id.to_ascii_uppercase()));
        assert!(!is_valid_host_id(&id[..25]));
        assert!(!is_valid_host_id("0000000000000000000000000a"));
        // Same 16 bytes, so the prefix matches SHA-256 of the key.
        let digest = sha256(&[0u8; 32]);
        let decoded = BASE32_NOPAD
            .decode(id.to_ascii_uppercase().as_bytes())
            .unwrap();
        assert_eq!(decoded, digest[..16]);
    }

    #[test]
    fn hkdf_known_answer() {
        // RFC 5869 test case 3 (SHA-256, empty salt and info).
        let ikm = [0x0bu8; 22];
        let okm = hkdf_sha256(&ikm, "", 42).unwrap();
        let expected = [
            0x8d, 0xa4, 0xe7, 0x75, 0xa5, 0x63, 0xc1, 0x8f, 0x71, 0x5f, 0x80, 0x2a, 0x06, 0x3c,
            0x5a, 0x31, 0xb8, 0xa1, 0x1f, 0x5c, 0x5e, 0xe1, 0x87, 0x9e, 0xc3, 0x45, 0x4e, 0x5f,
            0x3c, 0x73, 0x8d, 0x2d, 0x9d, 0x20, 0x13, 0x95, 0xfa, 0xa4, 0xb6, 0x1a, 0x96, 0xc8,
        ];
        assert_eq!(okm, expected);
        assert_eq!(
            hkdf32(&ikm, "x").to_vec(),
            hkdf_sha256(&ikm, "x", 32).unwrap()
        );
        assert!(hkdf_sha256(&ikm, "", 255 * 32 + 1).is_none());
    }

    #[test]
    fn ct_eq_lengths() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"abcd"));
    }

    #[test]
    fn origin_normalization_table() {
        let ok = [
            ("https://relay.example.com", "https://relay.example.com"),
            ("WSS://Relay.Example.com:443/", "https://relay.example.com"),
            (
                "wss://relay.example.com:8443",
                "https://relay.example.com:8443",
            ),
            ("ws://relay.example.com:80", "http://relay.example.com"),
            (
                "http://relay.example.com:443",
                "http://relay.example.com:443",
            ),
            (
                "https://relay.example.com:80/",
                "https://relay.example.com:80",
            ),
            ("https://bücher.example", "https://xn--bcher-kva.example"),
            ("https://127.0.0.1:8080", "https://127.0.0.1:8080"),
            ("http://[::1]:80", "http://[::1]"),
            ("https://[1:0:0:2::3]", "https://[1:0:0:2::3]"),
            ("https://localhost:3000", "https://localhost:3000"),
        ];
        for (input, expected) in ok {
            assert_eq!(normalize_origin(input).as_deref(), Ok(expected), "{input}");
        }
        let bad = [
            ("", OriginError::Empty),
            ("relay.example.com", OriginError::Scheme),
            ("ftp://relay.example.com", OriginError::Scheme),
            ("https://user:pw@relay.example.com", OriginError::UserInfo),
            ("https://relay.example.com/path", OriginError::Path),
            ("https://relay.example.com//", OriginError::Path),
            ("https://relay.example.com/?a=1", OriginError::Query),
            ("https://relay.example.com/#key=x", OriginError::Fragment),
            ("https://", OriginError::Host),
            ("https://:443", OriginError::Host),
            ("https://relay.example.com.", OriginError::Host),
            ("https://relay..example.com", OriginError::Host),
            ("https://rel ay.example.com", OriginError::Host),
            ("https://rel%61y.example.com", OriginError::Host),
            ("https://127.1", OriginError::Host),
            ("https://0x7f.0.0.1", OriginError::Host),
            ("https://[::1", OriginError::Host),
            ("https://[::1]x", OriginError::Host),
            ("https://[fe80::1%25en0]", OriginError::Host),
            ("https://[0:0:0:0:0:0:0:1]", OriginError::Host),
            ("https://[2001:DB8:0:0:1:0:0:1]", OriginError::Host),
            ("https://[::ffff:1.2.3.4]", OriginError::Host),
            ("https://relay.example.com:", OriginError::Port),
            ("https://relay.example.com:0", OriginError::Port),
            ("https://relay.example.com:65536", OriginError::Port),
            ("https://relay.example.com:+80", OriginError::Port),
        ];
        for (input, expected) in bad {
            assert_eq!(normalize_origin(input), Err(expected), "{input}");
        }
    }
}
