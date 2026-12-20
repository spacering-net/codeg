//! The app's own paths on every listener (`/__codeg_native/…`): answered by
//! the app, never forwarded to the computer. This is how the computer's page
//! reaches the app; it gets no Tauri IPC.
//!
//! - `GET /__codeg_native/enter?k=<code>&to=<path>`: sets the session cookie
//!   and moves on to `to` (the only path taken without the cookie).
//! - `GET /__codeg_native/v1/info`: the app, the computer this page is for,
//!   and what the app offers (`features`). Nothing about other computers.
//! - `POST /__codeg_native/v1/switcher`: shows the app's computer switcher.

use http::{header, Method};
use hyper::body::Incoming;
use hyper::{Request, Response};

use super::{full, guard, plain, AppInfo, Body, NativeHooks, Proxy, Target};

pub(super) const PREFIX: &str = "/__codeg_native/";
pub(super) const ENTER_PATH: &str = "/__codeg_native/enter";
pub(super) const DEFAULT_PATH: &str = "/mobile";
const MAX_PATH_LEN: usize = 512;

/// What the app offers the page (`/__codeg_native/v1/info`); the page uses
/// a capability only when it is listed.
pub const FEATURES: &[&str] = &["switcher"];

/// `path` if it is a same-origin path of plain characters: it ends up in a
/// script on the enter page.
pub(super) fn safe_path(path: &str) -> Option<&str> {
    let ok = path.starts_with('/')
        && !path.starts_with("//")
        && path.len() <= MAX_PATH_LEN
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~/?=&%+".contains(&b));
    ok.then_some(path)
}

fn query_param<'a>(query: &'a str, name: &str) -> Option<std::borrow::Cow<'a, str>> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == name)
        .map(|(_, v)| v)
}

fn html(body: String, set_cookie: Option<String>) -> Response<Body> {
    let mut builder = Response::builder()
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header("referrer-policy", "no-referrer");
    if let Some(cookie) = set_cookie {
        builder = builder.header(header::SET_COOKIE, cookie);
    }
    builder.body(full(body)).expect("static response")
}

/// Where the enter page notes how this computer is reached
/// (`"direct"` or `"relay"`), for the page to read synchronously at start
/// (`isReachedThroughRelay` in the frontend): session storage belongs to
/// the origin, and each computer has its own (its own port).
pub const ROUTE_STORAGE_KEY: &str = "codeg:native-route";

/// A page that replaces itself with `url` (so it leaves no history entry
/// the back button could return to).
fn replace_with(url: &str) -> String {
    replace_after(url, "")
}

/// `replace_with`, running the fixed script `before` first.
fn replace_after(url: &str, before: &str) -> String {
    // `url` is a path from `safe_path` or the launcher's fixed address;
    // JSON-encoded, `<` escaped, it cannot leave the string or the script.
    let literal = serde_json::to_string(url)
        .unwrap_or_else(|_| "\"/\"".into())
        .replace('<', "\\u003c");
    format!(
        "<!doctype html><meta charset=\"utf-8\"><meta name=\"color-scheme\" content=\"light dark\"><script>{before}location.replace({literal})</script>"
    )
}

fn route_name(target: &Target) -> &'static str {
    match target.upstream {
        super::Upstream::Direct { .. } => "direct",
        super::Upstream::Relay { .. } => "relay",
    }
}

/// Back to the app's launcher.
pub(super) fn to_launcher(app: &AppInfo) -> Response<Body> {
    html(replace_with(&app.launcher_url), None)
}

/// Back to the app's launcher, which shows that `host_id` could not be
/// reached (`code`: a fixed word such as `unreachable`).
pub(super) fn to_launcher_with_error(app: &AppInfo, host_id: &str, code: &str) -> Response<Body> {
    let query: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("from", host_id)
        .append_pair("error", code)
        .finish();
    html(replace_with(&format!("{}?{query}", app.launcher_url)), None)
}

pub(super) fn enter(
    proxy: &Proxy,
    target: &Target,
    port: u16,
    secret: &str,
    req: &Request<Incoming>,
) -> Response<Body> {
    if req.method() != Method::GET {
        return plain(405, "Method Not Allowed");
    }
    let query = req.uri().query().unwrap_or_default();
    let code = query_param(query, "k").unwrap_or_default();
    // A code used already (the back button), expired or for another
    // computer: the launcher opens the computer afresh.
    if !proxy.take_enter_code(&code, &target.host_id) {
        return to_launcher(&proxy.inner.app);
    }
    let to = query_param(query, "to");
    let to = to.as_deref().and_then(safe_path).unwrap_or(DEFAULT_PATH);
    let cookie = format!(
        "{}={secret}; Path=/; HttpOnly; SameSite=Strict",
        guard::session_cookie_name(port)
    );
    // Storage can be refused (it is not needed to show the page).
    let note = format!(
        "try{{sessionStorage.setItem(\"{ROUTE_STORAGE_KEY}\",\"{}\")}}catch(e){{}}",
        route_name(target)
    );
    html(replace_after(to, &note), Some(cookie))
}

pub(super) async fn handle(
    app: &AppInfo,
    hooks: &dyn NativeHooks,
    target: &Target,
    req: Request<Incoming>,
) -> Response<Body> {
    match (req.method(), req.uri().path()) {
        (&Method::GET, "/__codeg_native/v1/info") => {
            let info = serde_json::json!({
                "contract": crate::NATIVE_CONTRACT,
                "app": { "version": app.version, "platform": app.platform },
                "host": { "id": target.host_id, "name": target.host_name },
                "route": route_name(target),
                "features": FEATURES,
            });
            Response::builder()
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CACHE_CONTROL, "no-store")
                .body(full(info.to_string()))
                .expect("static response")
        }
        (&Method::POST, "/__codeg_native/v1/switcher") => {
            hooks.open_switcher(&target.host_id);
            Response::builder()
                .status(204)
                .body(full(""))
                .expect("static response")
        }
        _ => plain(404, "Not Found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_plain_same_origin_paths() {
        for ok in ["/mobile", "/mobile?c=12&h=a%20b", "/"] {
            assert_eq!(safe_path(ok), Some(ok));
        }
        for bad in [
            "",
            "mobile",
            "//evil.example",
            "/a\"b",
            "/a<b",
            "/a\\b",
            "/javascript:x'",
        ] {
            assert_eq!(safe_path(bad), None, "{bad}");
        }
        assert_eq!(safe_path(&format!("/{}", "a".repeat(MAX_PATH_LEN))), None);
    }

    #[test]
    fn the_replacement_script_cannot_be_escaped() {
        let page = replace_with("</script><script>alert(1)</script>");
        assert!(!page.contains("</script><script>alert"));
        assert!(page.contains("\\u003c/script>"));
    }
}
