//! What a scanned QR code (or a pasted link) asks the app to do.
//!
//! A computer's "Add device" dialog shows one of two codes:
//!
//! - relay access: the relay pairing link, `<shell origin>/#pair=…`
//!   (docs/relay-protocol.md §9.3), handed whole to `codeg-relay-client`;
//! - direct access only: `https://codeg.app/add#d=<b64u JSON>` with
//!   `{"v":1,"name","urls":[…],"code","exp"}` — the computer's addresses and
//!   a one-time code that `POST /api/direct/pair` exchanges for this phone's
//!   device token once the user clicks "Allow" on the computer
//!   ([`crate::direct::pair_with_code`]).
//!
//! The relay's page also hands its link to the app, whatever domain the
//! relay is under ("Open in the Codeg app", relay-shell): the system opens
//! the app only for the domains it was built with, so the page wraps the
//! link in an address the app does claim, `https://codeg.app/add#d=<b64u
//! JSON>` with `{"v":2,"link":"<relay pairing link>"}`.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::Deserialize;

/// At most this many addresses of one computer are tried.
const MAX_URLS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scanned {
    /// A relay pairing link, as scanned.
    Relay { link: String },
    /// A direct-access invitation.
    Direct(DirectInvite),
}

#[derive(Clone, PartialEq, Eq)]
pub struct DirectInvite {
    pub name: String,
    /// Normalized base URLs, best first.
    pub urls: Vec<String>,
    /// The one-time code (b64u of 32 bytes).
    pub code: String,
    /// Unix seconds.
    pub exp: i64,
}

impl std::fmt::Debug for DirectInvite {
    // The code admits a device (after "Allow"): never printed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectInvite")
            .field("name", &self.name)
            .field("urls", &self.urls)
            .field("exp", &self.exp)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ScanError {
    /// Not a Codeg code at all.
    #[error("not a Codeg pairing code")]
    Unrecognized,
    /// A Codeg code, but damaged or of a newer kind.
    #[error("the pairing code is damaged or from a newer Codeg")]
    Invalid,
    /// The code's time is up: the computer shows a fresh one.
    #[error("the pairing code has expired")]
    Expired,
}

impl ScanError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unrecognized => "scan_unrecognized",
            Self::Invalid => "scan_invalid",
            Self::Expired => "link_expired",
        }
    }
}

#[derive(Deserialize)]
struct InvitePayload {
    v: u32,
    name: String,
    urls: Vec<String>,
    code: String,
    exp: i64,
}

/// A relay pairing link handed over by the relay's page.
#[derive(Deserialize)]
struct WrappedLink {
    v: u32,
    link: String,
}

/// Reads a scanned or pasted text. `now` is Unix seconds.
pub fn parse(text: &str, now: i64) -> Result<Scanned, ScanError> {
    let text = text.trim();
    let url = url::Url::parse(text).map_err(|_| ScanError::Unrecognized)?;
    if !matches!(url.scheme(), "https" | "http") {
        return Err(ScanError::Unrecognized);
    }
    let fragment = url.fragment().unwrap_or_default();
    if fragment.starts_with("pair=") {
        return Ok(Scanned::Relay {
            link: text.to_string(),
        });
    }
    if let Some(data) = fragment.strip_prefix("d=") {
        let json = URL_SAFE_NO_PAD
            .decode(data.trim_end_matches('='))
            .map_err(|_| ScanError::Invalid)?;
        if let Some(link) = wrapped_link(&json) {
            return Ok(Scanned::Relay { link });
        }
        return parse_invite(&json, now).map(Scanned::Direct);
    }
    Err(ScanError::Unrecognized)
}

/// The relay pairing link in a wrapped one (`v` 2).
fn wrapped_link(json: &[u8]) -> Option<String> {
    let WrappedLink { v: 2, link } = serde_json::from_slice(json).ok()? else {
        return None;
    };
    let url = url::Url::parse(&link).ok()?;
    let pairs = matches!(url.scheme(), "https" | "http")
        && url.fragment().is_some_and(|f| f.starts_with("pair="));
    pairs.then_some(link)
}

fn parse_invite(json: &[u8], now: i64) -> Result<DirectInvite, ScanError> {
    let payload: InvitePayload = serde_json::from_slice(json).map_err(|_| ScanError::Invalid)?;
    if payload.v != 1 {
        return Err(ScanError::Invalid);
    }
    let code_ok = URL_SAFE_NO_PAD
        .decode(&payload.code)
        .is_ok_and(|code| code.len() == 32);
    if !code_ok {
        return Err(ScanError::Invalid);
    }
    let mut urls = Vec::new();
    for url in payload.urls.iter().take(MAX_URLS) {
        if let Ok(base) = crate::direct::normalize_base_url(url) {
            let base = crate::direct::base_string(&base);
            if !urls.contains(&base) {
                urls.push(base);
            }
        }
    }
    if urls.is_empty() {
        return Err(ScanError::Invalid);
    }
    if payload.exp < now {
        return Err(ScanError::Expired);
    }
    Ok(DirectInvite {
        name: crate::hosts::clean_name(&payload.name),
        urls,
        code: payload.code,
        exp: payload.exp,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invite(json: &serde_json::Value) -> String {
        format!(
            "https://codeg.app/add#d={}",
            URL_SAFE_NO_PAD.encode(json.to_string())
        )
    }

    fn code() -> String {
        URL_SAFE_NO_PAD.encode([7u8; 32])
    }

    #[test]
    fn reads_a_direct_invitation() {
        let text = invite(&serde_json::json!({
            "v": 1, "name": "Mac\u{7}", "exp": 2000,
            "urls": ["http://192.168.1.5:3080/", "192.168.1.5:3080", "https://mac.example.com", "ftp://x"],
            "code": code(),
        }));
        let Scanned::Direct(invite) = parse(&text, 1000).unwrap() else {
            panic!("not direct")
        };
        assert_eq!(invite.name, "Mac");
        assert_eq!(
            invite.urls,
            ["http://192.168.1.5:3080", "https://mac.example.com"]
        );
        assert_eq!(invite.code, code());
        assert!(!format!("{invite:?}").contains(&code()));
    }

    #[test]
    fn relay_links_are_passed_on_whole() {
        let text = "https://abc.kr.relay.codeg.app/?hl=zh-CN#pair=eyJ2IjoxfQ";
        assert_eq!(
            parse(text, 0).unwrap(),
            Scanned::Relay { link: text.into() }
        );
    }

    #[test]
    fn unwraps_a_relay_link_its_page_hands_over() {
        let wrap = |v: u32, link: &str| invite(&serde_json::json!({ "v": v, "link": link }));
        for link in [
            "https://relay.example.com:8443/?hl=ja#pair=eyJ2IjoxfQ",
            "https://abc.cn.relay.example/#pair=eyJ2IjoxfQ",
        ] {
            assert_eq!(
                parse(&wrap(2, link), 0).unwrap(),
                Scanned::Relay { link: link.into() }
            );
        }
        let link = "https://relay.example.com/#pair=eyJ2IjoxfQ";
        assert_eq!(parse(&wrap(3, link), 0), Err(ScanError::Invalid));
        // Only a relay pairing link is unwrapped, and only once.
        for other in [
            "javascript:x#pair=y",
            "https://relay.example.com/",
            "x",
            &wrap(2, link),
        ] {
            assert_eq!(
                parse(&wrap(2, other), 0),
                Err(ScanError::Invalid),
                "{other}"
            );
        }
    }

    #[test]
    fn refuses_what_it_cannot_use() {
        assert_eq!(parse("hello", 0), Err(ScanError::Unrecognized));
        assert_eq!(parse("https://example.com/", 0), Err(ScanError::Unrecognized));
        assert_eq!(parse("https://codeg.app/add#d=%%%", 0), Err(ScanError::Invalid));
        let newer = invite(&serde_json::json!({"v": 2, "name": "M", "urls": ["https://m"], "code": code(), "exp": 9}));
        assert_eq!(parse(&newer, 0), Err(ScanError::Invalid));
        let short = invite(&serde_json::json!({"v": 1, "name": "M", "urls": ["https://m"], "code": "abc", "exp": 9}));
        assert_eq!(parse(&short, 0), Err(ScanError::Invalid));
        let nowhere = invite(&serde_json::json!({"v": 1, "name": "M", "urls": ["ftp://m"], "code": code(), "exp": 9}));
        assert_eq!(parse(&nowhere, 0), Err(ScanError::Invalid));
        let old = invite(&serde_json::json!({"v": 1, "name": "M", "urls": ["https://m"], "code": code(), "exp": 9}));
        assert_eq!(parse(&old, 10), Err(ScanError::Expired));
    }
}
