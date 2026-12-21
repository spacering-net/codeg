//! Which requests the loopback proxy takes.
//!
//! The proxy listens on `127.0.0.1`, where every app on the phone can reach
//! it, and every computer's page runs on a port of the same loopback address.
//! Three checks keep both kinds of stranger out:
//!
//! - **Session cookie.** The app sets `codeg_native_<port>` (HttpOnly,
//!   random each launch) when it opens the page; a request without it is
//!   not from the app's WebView.
//! - **`Host`.** Must be this listener's own `127.0.0.1:<port>`, which a
//!   page reached under another name (DNS rebinding) does not send.
//! - **Fetch metadata.** Cookies are not kept per port, so the WebView
//!   sends this port's cookie with requests that another computer's page
//!   makes to it, and `SameSite` cannot stop that either: ports of one host
//!   are the same site. Only the page's own requests are taken:
//!   `Sec-Fetch-Site: same-origin`, or `none` for a navigation the app or
//!   the user started. A request without the header (older engines; not
//!   every WebKit sends it on a WebSocket handshake) must carry this port's
//!   own `Origin`. A WebSocket handshake or a request that can change
//!   something (anything but GET and HEAD) must carry this port's own
//!   `Origin` whenever it carries one.

use http::{header, HeaderMap, Method};
use subtle::ConstantTimeEq;

/// The name of the session cookie of the listener on `port`. Every cookie
/// of the proxy's own starts with [`NATIVE_COOKIE_PREFIX`]: none of them is
/// ever forwarded to a computer.
pub fn session_cookie_name(port: u16) -> String {
    format!("{NATIVE_COOKIE_PREFIX}{port}")
}

pub const NATIVE_COOKIE_PREFIX: &str = "codeg_native_";

/// This listener's origin, as the WebView names it.
pub fn own_origin(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

/// Why a request was refused (logged, never shown to the page).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Host,
    Session,
    FetchSite,
    Origin,
}

pub fn check_host(headers: &HeaderMap, port: u16) -> Result<(), Refusal> {
    let expected = format!("127.0.0.1:{port}");
    match headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        Some(host) if host.eq_ignore_ascii_case(&expected) => Ok(()),
        _ => Err(Refusal::Host),
    }
}

/// The value of cookie `name` in the request's `Cookie` headers.
pub fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(n, _)| *n == name)
        .map(|(_, v)| v)
}

pub fn check_session(headers: &HeaderMap, port: u16, secret: &str) -> Result<(), Refusal> {
    let presented = cookie_value(headers, &session_cookie_name(port)).unwrap_or_default();
    if !secret.is_empty() && bool::from(presented.as_bytes().ct_eq(secret.as_bytes())) {
        Ok(())
    } else {
        Err(Refusal::Session)
    }
}

pub fn is_websocket_upgrade(headers: &HeaderMap) -> bool {
    headers
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
}

pub fn check_fetch_metadata(
    method: &Method,
    headers: &HeaderMap,
    port: u16,
) -> Result<(), Refusal> {
    let origin = headers
        .get(header::ORIGIN)
        .map(|v| v.to_str().unwrap_or_default());
    let own = own_origin(port);
    let origin_is_own = origin.is_some_and(|o| o == own);

    match headers
        .get("sec-fetch-site")
        .map(|v| v.to_str().unwrap_or_default())
    {
        Some("same-origin") => {}
        Some("none") => {
            let navigates = headers
                .get("sec-fetch-mode")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|mode| mode == "navigate");
            if !navigates {
                return Err(Refusal::FetchSite);
            }
        }
        Some(_) => return Err(Refusal::FetchSite),
        None => {
            if !origin_is_own {
                return Err(Refusal::Origin);
            }
        }
    }

    let changes = !matches!(*method, Method::GET | Method::HEAD);
    if (changes || is_websocket_upgrade(headers)) && origin.is_some() && !origin_is_own {
        return Err(Refusal::Origin);
    }
    // A WebSocket handshake always carries an Origin from a browser.
    if is_websocket_upgrade(headers) && origin.is_none() {
        return Err(Refusal::Origin);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    const PORT: u16 = 41234;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    #[test]
    fn host_must_be_this_listener() {
        assert!(check_host(&headers(&[("host", "127.0.0.1:41234")]), PORT).is_ok());
        for host in ["localhost:41234", "127.0.0.1:41235", "evil.example:41234"] {
            assert_eq!(
                check_host(&headers(&[("host", host)]), PORT),
                Err(Refusal::Host)
            );
        }
        assert_eq!(check_host(&HeaderMap::new(), PORT), Err(Refusal::Host));
    }

    #[test]
    fn the_session_cookie_must_match() {
        let ok = headers(&[("cookie", "a=1; codeg_native_41234=s3cret; b=2")]);
        assert!(check_session(&ok, PORT, "s3cret").is_ok());
        // Another port's cookie, a wrong value, none at all.
        for cookie in [
            "codeg_native_41235=s3cret",
            "codeg_native_41234=nope",
            "a=1",
        ] {
            let h = headers(&[("cookie", cookie)]);
            assert_eq!(check_session(&h, PORT, "s3cret"), Err(Refusal::Session));
        }
        // Several Cookie headers (HTTP/2 style) are all read.
        let split = headers(&[("cookie", "a=1"), ("cookie", "codeg_native_41234=s3cret")]);
        assert!(check_session(&split, PORT, "s3cret").is_ok());
        // An empty secret admits nothing.
        let empty = headers(&[("cookie", "codeg_native_41234=")]);
        assert_eq!(check_session(&empty, PORT, ""), Err(Refusal::Session));
    }

    #[test]
    fn takes_the_pages_own_requests() {
        let own = own_origin(PORT);
        let cases: [(&Method, Vec<(&'static str, &str)>); 5] = [
            (&Method::GET, vec![("sec-fetch-site", "same-origin")]),
            (
                &Method::POST,
                vec![("sec-fetch-site", "same-origin"), ("origin", &own)],
            ),
            (
                &Method::GET,
                vec![("sec-fetch-site", "none"), ("sec-fetch-mode", "navigate")],
            ),
            // No fetch metadata, but this port's own Origin.
            (&Method::POST, vec![("origin", &own)]),
            (
                &Method::GET,
                vec![
                    ("upgrade", "websocket"),
                    ("origin", &own),
                    ("sec-fetch-site", "same-origin"),
                ],
            ),
        ];
        for (method, pairs) in cases {
            assert!(
                check_fetch_metadata(method, &headers(&pairs), PORT).is_ok(),
                "{pairs:?}"
            );
        }
    }

    /// A request (method and headers) and the refusal it gets.
    type Case<'a> = (&'a Method, Vec<(&'static str, &'a str)>, Refusal);

    #[test]
    fn refuses_other_pages_and_strangers() {
        let other = own_origin(PORT + 1);
        let cases: [Case<'_>; 7] = [
            // Another computer's page on another port: same site.
            (
                &Method::GET,
                vec![("sec-fetch-site", "same-site")],
                Refusal::FetchSite,
            ),
            (
                &Method::GET,
                vec![("sec-fetch-site", "cross-site")],
                Refusal::FetchSite,
            ),
            // `none` that is not a navigation.
            (
                &Method::GET,
                vec![("sec-fetch-site", "none")],
                Refusal::FetchSite,
            ),
            // Neither fetch metadata nor an Origin.
            (&Method::GET, vec![], Refusal::Origin),
            (&Method::POST, vec![("origin", &other)], Refusal::Origin),
            (
                &Method::POST,
                vec![("sec-fetch-site", "same-origin"), ("origin", &other)],
                Refusal::Origin,
            ),
            (
                &Method::GET,
                vec![("upgrade", "websocket"), ("sec-fetch-site", "same-origin")],
                Refusal::Origin,
            ),
        ];
        for (method, pairs, refusal) in cases {
            assert_eq!(
                check_fetch_metadata(method, &headers(&pairs), PORT),
                Err(refusal),
                "{pairs:?}"
            );
        }
    }
}
