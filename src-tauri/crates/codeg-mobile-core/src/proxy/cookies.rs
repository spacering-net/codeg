//! Keeping each computer's cookies to itself.
//!
//! The WebView keeps cookies per host, not per port: all computers' pages
//! share `127.0.0.1`, so a request to one computer's port carries the
//! cookies every computer set. The proxy therefore renames what a computer
//! sets (`Set-Cookie: sid=…` becomes `codeg_h<id>_sid`, with the computer's
//! never-reused record id) and on the way back forwards only that computer's
//! cookies, under their own names again. Cookies the proxy sets itself
//! ([`super::guard::NATIVE_COOKIE_PREFIX`]) are never forwarded.
//!
//! A computer's cookies are made HttpOnly: once renamed, the page could not
//! read them under the name it expects anyway, and no other computer's page
//! can read them at all. Cookies a page writes itself (`document.cookie`;
//! Codeg's language preference) are not renamed: the WebView shares them
//! between the computers, and the proxy forwards them as they are.

use super::guard::NATIVE_COOKIE_PREFIX;

/// Every computer's cookie names start with this, then its id and `_`.
const HOST_COOKIE_PREFIX: &str = "codeg_h";

pub fn host_cookie_prefix(host_id: &str) -> String {
    format!("{HOST_COOKIE_PREFIX}{host_id}_")
}

/// The `Cookie` header to send to the computer `host_id`, or `None` when
/// nothing is left. `values` are the request's `Cookie` headers.
pub fn outbound_cookie<'a>(values: impl Iterator<Item = &'a str>, host_id: &str) -> Option<String> {
    let own = host_cookie_prefix(host_id);
    let kept: Vec<String> = values
        .flat_map(|v| v.split(';'))
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| {
            let name = pair.split_once('=').map_or(pair, |(n, _)| n).trim();
            if name.starts_with(NATIVE_COOKIE_PREFIX) {
                None
            } else if let Some(original) = pair.strip_prefix(own.as_str()) {
                Some(original.to_string())
            } else if name.starts_with(HOST_COOKIE_PREFIX) {
                // Another computer's.
                None
            } else {
                Some(pair.to_string())
            }
        })
        .collect();
    (!kept.is_empty()).then(|| kept.join("; "))
}

/// A computer's `Set-Cookie` as the WebView gets it: renamed under the
/// computer's prefix, host-only (no `Domain`), HttpOnly, and for the whole
/// listener (`Path=/`: the origin is this computer's own port and the
/// prefix keeps the cookie to it, so a wider path reaches nothing else,
/// and the page that clears a removed computer's cookies sees every one).
/// `Secure` goes (the loopback origin is plain http, where WebKit would
/// drop the cookie) and with it `SameSite=None`, which requires it, and
/// `Partitioned`. `None` when the header has no cookie name.
pub fn inbound_set_cookie(value: &str, host_id: &str) -> Option<String> {
    let mut parts = value.split(';');
    let pair = parts.next()?.trim();
    let (name, cookie_value) = pair.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let mut out = format!(
        "{}{}={}; Path=/",
        host_cookie_prefix(host_id),
        name,
        cookie_value.trim()
    );
    for attr in parts.map(str::trim).filter(|a| !a.is_empty()) {
        let key = attr
            .split_once('=')
            .map_or(attr, |(k, _)| k)
            .trim()
            .to_ascii_lowercase();
        match key.as_str() {
            "domain" | "path" | "secure" | "httponly" | "partitioned" => {}
            "samesite" => {
                let level = attr
                    .split_once('=')
                    .map(|(_, v)| v.trim())
                    .unwrap_or_default();
                if !level.eq_ignore_ascii_case("none") {
                    out.push_str("; ");
                    out.push_str(attr);
                }
            }
            _ => {
                out.push_str("; ");
                out.push_str(attr);
            }
        }
    }
    out.push_str("; HttpOnly");
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0123456789abcdef";

    #[test]
    fn forwards_only_this_computers_and_the_pages_own_cookies() {
        let header = "lang=zh-CN; codeg_h0123456789abcdef_sid=abc; codeg_hfedcba9876543210_sid=other; codeg_native_41234=secret";
        assert_eq!(
            outbound_cookie([header].into_iter(), ID).as_deref(),
            Some("lang=zh-CN; sid=abc")
        );
    }

    #[test]
    fn nothing_left_is_no_header() {
        assert_eq!(outbound_cookie(["codeg_native_1=x"].into_iter(), ID), None);
        assert_eq!(outbound_cookie(std::iter::empty(), ID), None);
    }

    #[test]
    fn reads_every_cookie_header() {
        let headers = ["a=1", "codeg_h0123456789abcdef_b=2"];
        assert_eq!(
            outbound_cookie(headers.into_iter(), ID).as_deref(),
            Some("a=1; b=2")
        );
    }

    #[test]
    fn renames_and_confines_what_the_computer_sets() {
        assert_eq!(
            inbound_set_cookie(
                "sid=abc; Path=/; Domain=example.com; Secure; HttpOnly; SameSite=None; Max-Age=60",
                ID
            )
            .as_deref(),
            Some("codeg_h0123456789abcdef_sid=abc; Path=/; Max-Age=60; HttpOnly")
        );
        assert_eq!(
            inbound_set_cookie("pref=1; SameSite=Lax", ID).as_deref(),
            Some("codeg_h0123456789abcdef_pref=1; Path=/; SameSite=Lax; HttpOnly")
        );
        assert_eq!(inbound_set_cookie("=x", ID), None);
        assert_eq!(inbound_set_cookie("novalue", ID), None);
    }

    #[test]
    fn every_cookie_of_a_computer_is_for_its_whole_listener() {
        assert_eq!(
            inbound_set_cookie("tok=1; Path=/api/x; Max-Age=60", ID).as_deref(),
            Some("codeg_h0123456789abcdef_tok=1; Path=/; Max-Age=60; HttpOnly")
        );
        assert_eq!(
            inbound_set_cookie("tok=; path=/api; Max-Age=0", ID).as_deref(),
            Some("codeg_h0123456789abcdef_tok=; Path=/; Max-Age=0; HttpOnly")
        );
    }

    #[test]
    fn a_renamed_cookie_comes_back_under_its_own_name() {
        let set = inbound_set_cookie("sid=a=b; Path=/", ID).unwrap();
        let pair = set.split(';').next().unwrap();
        assert_eq!(
            outbound_cookie([pair].into_iter(), ID).as_deref(),
            Some("sid=a=b")
        );
    }
}
