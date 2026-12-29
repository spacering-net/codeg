//! The app's own paths on every listener (`/__codeg_native/…`): answered by
//! the app, never forwarded to the computer. This is how the computer's page
//! reaches the app; it gets no Tauri IPC. Its requests to `v1/` arrive on
//! the app's own port ([`super::app_port`]), or here from where that is shut.
//!
//! - `GET /__codeg_native/enter?k=<code>&to=<path>`: sets the session cookie
//!   and moves on to `to` (the only path taken without the cookie).
//! - `GET /__codeg_native/forget?k=<code>`: clears what this computer's
//!   pages kept in the WebView and goes back to the launcher (the app opens
//!   it when the computer is removed; also taken without the cookie).
//! - `GET /__codeg_native/v1/info`: the app, the computer this page is for,
//!   and what the app offers (`features`). Nothing about other computers.
//! - `POST /__codeg_native/v1/switcher`: shows the app's computer switcher;
//!   with `?reason=revoked`, saying that this computer removed the phone.
//! - `GET /__codeg_native/v1/events`: what happens to the app ([`events`]).
//!
//! And, each only when `features` lists it (the build of the app and the
//! phone decide, [`NativeHooks::features`]):
//!
//! - `POST …/v1/reconnect` (`reconnect`): checks the way to the computer and
//!   finds another when it does not work (a new tunnel, the relay instead of
//!   a network the phone left); answers once that is done, whatever came of
//!   it. The page's next requests go by the way found.
//! - `POST …/v1/open-external` `{"url"}` (`open-external`): an `http`,
//!   `https` or `mailto` address in the system's browser or mail app.
//! - `POST …/v1/share?name=<file>&type=<mime>` (`share-file`) and
//!   `POST …/v1/save?…` (`save-file`), the file as the body: the system's
//!   share sheet or save dialog. Answers `{"done"}`: whether the person
//!   went through with it; 413 for a file larger than the app has room
//!   for, 409 for a save while another's dialog is open.
//! - `POST …/v1/haptic` `{"kind": "light" | "success" | "warning"}`
//!   (`haptics`).
//! - `POST …/v1/theme` `{"dark"}` (`theme`): the system's bars follow the
//!   page's theme.
//! - `POST …/v1/keep-awake` `{"on"}` (`keep-awake`): the screen stays on (while
//!   the page records). Answered once it is so; the app lets the screen go by
//!   itself when the page is left or the app goes to the background.
//! - `GET …/v1/insets` (`insets`): what the system's bars cover, in CSS
//!   pixels, where the WebView gives no `env(safe-area-inset-*)`.
//! - `GET …/v1/push` (`push`): `{"permission": "granted" | "denied" |
//!   "prompt" | "unsupported", "enabled"}`, this computer's push switch.
//!   `POST …/v1/push` `{"enabled"}` turns it (asking for the system's
//!   permission first) and answers the computer's `PushStatus`; a refusal is
//!   `{"error": <code>}` (`permission_denied`, `unsupported`, `no_token`,
//!   `unreachable`, …). Only the switch: the keys and the phone's push
//!   address never reach the page.
//!
//! `microphone` in `features` has no path of its own: this build may use the
//! phone's microphone, so the page's `getUserMedia` works.
//!
//! [`events`]: super::events

use std::path::{Path, PathBuf};

use http::{header, Method, StatusCode};
use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;
use hyper::{Request, Response};
use serde::Deserialize;

use super::{
    app_port, cookies, events, full, guard, plain, share, AppInfo, Body, FileAction, Haptic, ListenerShared,
    Proxy, SharedFile, Target,
};

pub(super) const PREFIX: &str = "/__codeg_native/";
pub(super) const ENTER_PATH: &str = "/__codeg_native/enter";
pub(super) const FORGET_PATH: &str = "/__codeg_native/forget";
pub(super) const DEFAULT_PATH: &str = "/mobile";
/// The computer's desktop UI, which the app never shows.
const DESKTOP_UI_PATH: &str = "/workspace";
const MAX_PATH_LEN: usize = 512;
/// The JSON bodies of the app's own paths are a few words.
const MAX_JSON_BODY: usize = 16 * 1024;
/// How long the page that clears a computer's storage waits for it before
/// going back to the launcher anyway (IndexedDB waits for open connections).
const FORGET_TIMEOUT_MS: u32 = 3000;

/// What the proxy itself offers every page (`/__codeg_native/v1/info`); the
/// app adds what its build and the phone can do. The page uses a capability
/// only when it is listed.
pub const FEATURES: &[&str] = &["switcher", "events"];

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

/// Whether `path` is the desktop UI (`/workspace`, or under it).
pub(super) fn is_desktop_ui(path: &str) -> bool {
    path.strip_prefix(DESKTOP_UI_PATH)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn query_param<'a>(query: &'a str, name: &str) -> Option<std::borrow::Cow<'a, str>> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == name)
        .map(|(_, v)| v)
}

fn html(body: String, set_cookies: impl IntoIterator<Item = String>) -> Response<Body> {
    let mut builder = Response::builder()
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header("referrer-policy", "no-referrer");
    for cookie in set_cookies {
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
    replace_showing(url, before, "")
}

/// `replace_after`, with the fixed markup `shown` on screen meanwhile.
fn replace_showing(url: &str, before: &str, shown: &str) -> String {
    let literal = script_string(url);
    format!(
        "<!doctype html><meta charset=\"utf-8\"><meta name=\"color-scheme\" content=\"light dark\">{shown}<script>{before}location.replace({literal})</script>"
    )
}

/// What the enter page shows: the computer's page keeps it on screen until it
/// paints something itself (WebKit and Chromium both hold the last frame
/// across a navigation), which on a first visit, the page's styles and
/// scripts coming over the relay, takes seconds. Codeg's icon and name where
/// the launcher (`relay-shell/static/native`) and the page itself
/// (`AppBootLoading`) have them, so the three read as one screen.
const LOADING: &str = concat!(
    "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\">",
    "<style>",
    "body{margin:0;background:#fff;-webkit-text-size-adjust:100%}",
    "p{position:fixed;top:calc(38% + 90px);left:0;right:0;margin:0;color:#0a0a0a;text-align:center;",
    "font:600 20px/28px ui-sans-serif,-apple-system,BlinkMacSystemFont,\"Segoe UI\",Roboto,sans-serif}",
    "@media(prefers-color-scheme:dark){body{background:#0a0a0a}p{color:#fafafa}}",
    "svg{position:fixed;top:38%;left:50%;width:76px;height:76px;margin-left:-38px}",
    "</style>",
    "<svg viewBox=\"0 0 512 512\" aria-hidden=\"true\"><defs>",
    "<linearGradient id=\"k\" x2=\"100%\" y2=\"100%\"><stop stop-color=\"#dcdfe9\"/>",
    "<stop offset=\"1\" stop-color=\"#cdd1e2\"/></linearGradient>",
    "<linearGradient id=\"a\" x2=\"100%\" y2=\"100%\"><stop stop-color=\"#ff4081\"/>",
    "<stop offset=\"1\" stop-color=\"#e91e63\"/></linearGradient>",
    "<linearGradient id=\"b\" x2=\"100%\" y2=\"100%\"><stop stop-color=\"#ffeb3b\"/>",
    "<stop offset=\"1\" stop-color=\"#fdd835\"/></linearGradient>",
    "<linearGradient id=\"c\" x2=\"100%\" y2=\"100%\"><stop stop-color=\"#29b6f6\"/>",
    "<stop offset=\"1\" stop-color=\"#03a9f4\"/></linearGradient></defs>",
    "<rect width=\"512\" height=\"512\" rx=\"90\" fill=\"#1a1a2e\"/>",
    "<path d=\"M180 186 100 256l80 70M332 186l80 70-80 70\" fill=\"none\" stroke=\"url(#k)\" ",
    "stroke-width=\"32\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>",
    "<g opacity=\".95\"><circle cx=\"206\" cy=\"256\" r=\"30\" fill=\"url(#a)\"/>",
    "<circle cx=\"306\" cy=\"256\" r=\"30\" fill=\"url(#c)\"/>",
    "<circle cx=\"256\" cy=\"256\" r=\"36\" fill=\"url(#b)\"/></g></svg><p>Codeg</p>",
);

/// `text` as a string literal in a script. `text` is a path from
/// `safe_path` or an address the app made; JSON-encoded, `<` escaped, it
/// cannot leave the string or the script.
fn script_string(text: &str) -> String {
    serde_json::to_string(text)
        .unwrap_or_else(|_| "\"/\"".into())
        .replace('<', "\\u003c")
}

fn route_name(target: &Target) -> &'static str {
    match target.upstream {
        super::Upstream::Direct { .. } => "direct",
        super::Upstream::Relay { .. } => "relay",
    }
}

/// Back to the app's launcher.
pub(super) fn to_launcher(app: &AppInfo) -> Response<Body> {
    html(replace_with(&app.launcher_url), None::<String>)
}

/// The launcher's address for coming back from `host_id`: it shows the list
/// rather than opening a computer by itself.
fn launcher_from(app: &AppInfo, host_id: &str) -> String {
    let query: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("from", host_id)
        .finish();
    format!("{}?{query}", app.launcher_url)
}

/// Back to the app's launcher, which shows that `host_id` could not be
/// reached (`code`: a fixed word such as `unreachable`).
pub(super) fn to_launcher_with_error(app: &AppInfo, host_id: &str, code: &str) -> Response<Body> {
    let query: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("from", host_id)
        .append_pair("error", code)
        .finish();
    html(replace_with(&format!("{}?{query}", app.launcher_url)), None::<String>)
}

pub(super) fn enter(
    proxy: &Proxy,
    target: &Target,
    shared: &ListenerShared,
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
    shared
        .opened
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let cookie = format!(
        "{}={}; Path=/; HttpOnly; SameSite=Strict",
        guard::session_cookie_name(shared.port),
        shared.secret()
    );
    // Storage can be refused (it is not needed to show the page).
    let note = format!(
        "try{{sessionStorage.setItem(\"{ROUTE_STORAGE_KEY}\",\"{}\");\
sessionStorage.setItem(\"{}\",\"{}\")}}catch(e){{}}",
        route_name(target),
        app_port::STORAGE_KEY,
        proxy.app_port().map_or_else(String::new, |port| port.to_string()),
    );
    html(replace_showing(to, &note, LOADING), Some(cookie))
}

/// The script of the forget page: clears the origin's storage (each part on
/// its own, as far as the WebView allows), then goes to `to` (also when the
/// clearing takes too long).
fn forget_script(to: &str) -> String {
    format!(
        "(async()=>{{\
try{{localStorage.clear()}}catch(e){{}}\
try{{sessionStorage.clear()}}catch(e){{}}\
const w=[];\
try{{for(const d of await indexedDB.databases())if(d.name)w.push(new Promise(r=>{{const q=indexedDB.deleteDatabase(d.name);q.onsuccess=q.onerror=q.onblocked=()=>r()}}))}}catch(e){{}}\
try{{for(const k of await caches.keys())w.push(caches.delete(k))}}catch(e){{}}\
try{{for(const g of await navigator.serviceWorker.getRegistrations())w.push(g.unregister())}}catch(e){{}}\
await Promise.race([Promise.allSettled(w),new Promise(r=>setTimeout(r,{FORGET_TIMEOUT_MS}))])\
}})().finally(()=>location.replace({}))",
        script_string(to)
    )
}

/// The cookies of the request that belong to this computer or this
/// listener, expired: the computer's own (renamed, HttpOnly: the page
/// cannot clear them; all `Path=/`, so this page gets every one) and the
/// session.
fn expired_cookies(req: &Request<Incoming>, host_id: &str, port: u16) -> Vec<String> {
    let own = cookies::host_cookie_prefix(host_id);
    let session = guard::session_cookie_name(port);
    let mut names: Vec<String> = req
        .headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.split_once('=').map(|(name, _)| name.trim().to_string()))
        .filter(|name| name.starts_with(&own))
        .collect();
    names.push(session);
    names.sort();
    names.dedup();
    names
        .into_iter()
        .map(|name| format!("{name}=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict"))
        .collect()
}

pub(super) fn forget(
    proxy: &Proxy,
    target: &Target,
    port: u16,
    req: &Request<Incoming>,
) -> Response<Body> {
    if req.method() != Method::GET {
        return plain(405, "Method Not Allowed");
    }
    let query = req.uri().query().unwrap_or_default();
    let code = query_param(query, "k").unwrap_or_default();
    let Some(served) = proxy.take_forget_code(&code, &target.host_id) else {
        return to_launcher(&proxy.inner.app);
    };
    let to = launcher_from(&proxy.inner.app, &target.host_id);
    let page = format!(
        "<!doctype html><meta charset=\"utf-8\"><meta name=\"color-scheme\" content=\"light dark\"><script>{}</script>",
        forget_script(&to)
    );
    let response = html(page, expired_cookies(req, &target.host_id, port));
    // The app may stop the listener now: the page needs nothing more of it.
    let _ = served.send(());
    response
}

fn json(status: u16, value: serde_json::Value) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(full(value.to_string()))
        .expect("static response")
}

fn no_content() -> Response<Body> {
    Response::builder()
        .status(204)
        .body(full(""))
        .expect("static response")
}

/// The request's JSON body, or the answer to give instead.
async fn read_json<T: serde::de::DeserializeOwned>(
    req: Request<Incoming>,
) -> Result<T, Response<Body>> {
    let bytes = Limited::new(req.into_body(), MAX_JSON_BODY)
        .collect()
        .await
        .map_err(|_| plain(413, "Payload Too Large"))?
        .to_bytes();
    serde_json::from_slice(&bytes).map_err(|_| plain(400, "Bad Request"))
}

#[derive(Deserialize)]
struct OpenExternal {
    url: String,
}

#[derive(Deserialize)]
struct HapticRequest {
    kind: String,
}

#[derive(Deserialize)]
struct ThemeRequest {
    dark: bool,
}

#[derive(Deserialize)]
struct KeepAwakeRequest {
    on: bool,
}

#[derive(Deserialize)]
struct PushRequest {
    enabled: bool,
}

/// An address the page may open outside the app.
fn external_url(raw: &str) -> Option<url::Url> {
    let url = url::Url::parse(raw.trim()).ok()?;
    match url.scheme() {
        "http" | "https" if url.host_str().is_some() => Some(url),
        "mailto" => Some(url),
        _ => None,
    }
}

fn haptic_kind(kind: &str) -> Option<Haptic> {
    match kind {
        "light" => Some(Haptic::Light),
        "success" => Some(Haptic::Success),
        "warning" => Some(Haptic::Warning),
        _ => None,
    }
}

pub(super) async fn handle(
    proxy: &Proxy,
    target: &Target,
    shared: &ListenerShared,
    req: Request<Incoming>,
) -> Response<Body> {
    let app = &proxy.inner.app;
    let hooks = proxy.inner.hooks.as_ref();
    let offered = hooks.features();
    let offers = |feature: &str| offered.contains(&feature);
    match (req.method(), req.uri().path()) {
        (&Method::GET, "/__codeg_native/v1/info") => {
            hooks.page_ready(&target.host_id);
            let mut features: Vec<&str> = FEATURES.to_vec();
            features.extend(offered.iter().copied().filter(|f| !FEATURES.contains(f)));
            let info = serde_json::json!({
                "contract": crate::NATIVE_CONTRACT,
                "app": { "version": app.version, "platform": app.platform },
                "host": { "id": target.host_id, "name": target.host_name },
                "route": route_name(target),
                "features": features,
            });
            json(200, info)
        }
        (&Method::POST, "/__codeg_native/v1/switcher") => {
            let removed = query_param(req.uri().query().unwrap_or_default(), "reason")
                .is_some_and(|reason| reason == "revoked");
            hooks.open_switcher(&target.host_id, removed);
            no_content()
        }
        (&Method::POST, "/__codeg_native/v1/reconnect") if offers("reconnect") => {
            // Not beside the search the opening started.
            shared.settled_target().await;
            hooks.reconnect(&target.host_id).await;
            no_content()
        }
        (&Method::GET, "/__codeg_native/v1/events") => proxy
            .inner
            .events
            .stream(&target.host_id, events::last_event_id(req.headers())),
        (&Method::POST, "/__codeg_native/v1/open-external") if offers("open-external") => {
            let body: OpenExternal = match read_json(req).await {
                Ok(body) => body,
                Err(refusal) => return refusal,
            };
            match external_url(&body.url) {
                Some(url) => {
                    hooks.open_external(&url);
                    no_content()
                }
                None => plain(400, "Bad Request"),
            }
        }
        (&Method::POST, "/__codeg_native/v1/share") if offers("share-file") => {
            share_file(proxy, FileAction::Share, req).await
        }
        (&Method::POST, "/__codeg_native/v1/save") if offers("save-file") => {
            share_file(proxy, FileAction::Save, req).await
        }
        (&Method::POST, "/__codeg_native/v1/haptic") if offers("haptics") => {
            let body: HapticRequest = match read_json(req).await {
                Ok(body) => body,
                Err(refusal) => return refusal,
            };
            match haptic_kind(&body.kind) {
                Some(kind) => {
                    hooks.haptic(kind);
                    no_content()
                }
                None => plain(400, "Bad Request"),
            }
        }
        (&Method::POST, "/__codeg_native/v1/theme") if offers("theme") => {
            match read_json::<ThemeRequest>(req).await {
                Ok(body) => {
                    hooks.set_theme(body.dark);
                    no_content()
                }
                Err(refusal) => refusal,
            }
        }
        (&Method::POST, "/__codeg_native/v1/keep-awake") if offers("keep-awake") => {
            match read_json::<KeepAwakeRequest>(req).await {
                Ok(body) => {
                    hooks.keep_awake(body.on).await;
                    no_content()
                }
                Err(refusal) => refusal,
            }
        }
        (&Method::GET, "/__codeg_native/v1/insets") if offers("insets") => {
            match hooks.insets().await {
                Some(insets) => json(200, serde_json::json!(insets)),
                None => plain(503, "Service Unavailable"),
            }
        }
        (&Method::GET, "/__codeg_native/v1/push") if offers("push") => {
            match hooks.push_state(&target.host_id).await {
                Some(state) => json(200, serde_json::json!(state)),
                None => plain(404, "Not Found"),
            }
        }
        (&Method::POST, "/__codeg_native/v1/push") if offers("push") => {
            let body: PushRequest = match read_json(req).await {
                Ok(body) => body,
                Err(refusal) => return refusal,
            };
            match hooks.set_push(&target.host_id, body.enabled).await {
                Ok(status) => json(200, status),
                Err(refusal) => json(refusal.status, serde_json::json!({ "error": refusal.code })),
            }
        }
        _ => plain(404, "Not Found"),
    }
}

/// A file handed to a sheet or dialog, kept from the sweeps until it closes
/// (or the page stops waiting for it).
struct OpenFile<'a> {
    proxy: &'a Proxy,
    dir: Option<PathBuf>,
}

impl<'a> OpenFile<'a> {
    fn new(proxy: &'a Proxy, path: &Path) -> Self {
        let dir = path.parent().map(Path::to_path_buf);
        if let Some(dir) = &dir {
            super::lock(&proxy.inner.open_files).insert(dir.clone());
        }
        Self { proxy, dir }
    }
}

impl Drop for OpenFile<'_> {
    fn drop(&mut self) {
        if let Some(dir) = &self.dir {
            super::lock(&self.proxy.inner.open_files).remove(dir);
        }
    }
}

/// `…/v1/share` and `…/v1/save`: the body to a file of the app's cache,
/// then the system's sheet for it.
async fn share_file(proxy: &Proxy, action: FileAction, req: Request<Incoming>) -> Response<Body> {
    let hooks = proxy.inner.hooks.clone();
    let Some(dir) = hooks.share_dir() else {
        return plain(404, "Not Found");
    };
    let declared = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|len| len > share::MAX_SHARE_BYTES) {
        return plain(413, "Payload Too Large");
    }
    // Until the dialog closes, even when the page stops waiting for it.
    let _saving = match action {
        FileAction::Save => match proxy.inner.saving.try_lock() {
            Ok(guard) => Some(guard),
            Err(_) => {
                return json(
                    409,
                    serde_json::json!({ "error": "another file is being saved" }),
                )
            }
        },
        FileAction::Share => None,
    };
    let query = req.uri().query().unwrap_or_default();
    let name = share::file_name(&query_param(query, "name").unwrap_or_default());
    let mime = share::mime_type(&query_param(query, "type").unwrap_or_default());
    let received = {
        let _receiving = proxy.inner.receiving.lock().await;
        share::receive(
            &dir,
            &name,
            req.into_body(),
            declared,
            share::MAX_SHARE_BYTES,
            share::MAX_SHARE_DIR_BYTES,
            &proxy.open_files(),
        )
        .await
    };
    let path = match received {
        Ok(path) => path,
        Err(share::ReceiveError::TooLarge) => return plain(413, "Payload Too Large"),
        Err(err) => {
            tracing::warn!(target: "codeg_mobile::proxy", "could not take a shared file: {err}");
            return plain(500, "Internal Server Error");
        }
    };
    let file = SharedFile {
        path: path.clone(),
        name,
        mime,
    };
    let outcome = {
        let _open = OpenFile::new(proxy, &path);
        hooks.share_file(action, file).await
    };
    // A saved file was copied where the person chose; a shared one may
    // still be read by the app it went to (cleared later, `share::receive`).
    if action == FileAction::Save || outcome.is_err() {
        share::discard(&path).await;
    }
    match outcome {
        Ok(done) => json(200, serde_json::json!({ "done": done })),
        Err(err) => {
            tracing::warn!(target: "codeg_mobile::proxy", "could not share a file: {err}");
            json(
                StatusCode::INTERNAL_SERVER_ERROR.as_u16(),
                serde_json::json!({ "error": err }),
            )
        }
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
    fn opens_only_web_and_mail_addresses_outside() {
        for ok in [
            "https://github.com/x",
            "http://example.com",
            " mailto:a@b.c ",
        ] {
            assert!(external_url(ok).is_some(), "{ok}");
        }
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "tauri://localhost/",
            "data:text/html,x",
            "/relative",
            "http://",
            "tel:123",
        ] {
            assert!(external_url(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn the_forget_script_goes_back_whatever_happens() {
        let script = forget_script("tauri://localhost/?from=a");
        assert!(script.contains("localStorage.clear()"));
        assert!(script.contains("indexedDB.deleteDatabase"));
        assert!(script.contains("caches.delete"));
        assert!(script.contains(".finally(()=>location.replace(\"tauri://localhost/?from=a\"))"));
        assert!(!forget_script("</script>").contains("</script>"));
    }

    #[test]
    fn the_replacement_script_cannot_be_escaped() {
        let page = replace_with("</script><script>alert(1)</script>");
        assert!(!page.contains("</script><script>alert"));
        assert!(page.contains("\\u003c/script>"));
    }
}
