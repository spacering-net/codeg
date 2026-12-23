//! The app's own port: where the pages' requests to the app itself go
//! (`/__codeg_native/v1/…`), beside every computer's listener.
//!
//! A WebView opens at most six connections to one port. While a computer does
//! not answer, its page's requests hold all six, and one to the app on the
//! same port ("show the other computers", "look for another way") would wait
//! behind them, unsent: the way out of a computer that does not answer would
//! hang on that computer. Another port has connections of its own.
//!
//! The pages need not know: [`PAGE_SCRIPT`], which the app runs in every page
//! before the page's own scripts, sends their `fetch`es of the app's paths
//! here, and to the page's own listener as before when this port does not
//! answer. The event stream and files stay there: they are not waited for
//! with a finger on the screen, and cannot be sent twice.
//!
//! To the WebView this port is another origin of the same site: it sends the
//! page's session cookie along, and asks first (CORS). Only the page of one
//! of the listeners is answered, about its own computer: its `Origin`, which
//! a page cannot choose, names the listener, whose session the request must
//! carry.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use http::header::{self, HeaderValue};
use http::{Method, StatusCode};
use hyper::body::Incoming;
use hyper::{Request, Response};

use super::guard::{self, Refusal};
use super::{full, lock, native, plain, Body, Inner, ListenerShared, Proxy};

/// Where the enter page notes the port for [`PAGE_SCRIPT`]: it can be another
/// the next time a page is entered (`Proxy::revive`). Empty without one.
pub(super) const STORAGE_KEY: &str = "codeg:native-app-port";

/// Sends the page's `fetch`es of the app's own paths to the app's port.
pub const PAGE_SCRIPT: &str = r#"(() => {
  const real = window.fetch;
  const own = /^\/__codeg_native\/v1\/(?!(?:events|share|save)\b)/;
  const appPort = () => {
    try {
      return Number(sessionStorage.getItem("codeg:native-app-port"));
    } catch {
      return 0;
    }
  };
  window.fetch = function (input, init) {
    const port = typeof input === "string" && own.test(input) ? appPort() : 0;
    if (!port) return real.apply(this, arguments);
    const app = `http://127.0.0.1:${port}`;
    return real(app + input, { ...init, credentials: "include" }).catch((err) => {
      if (init?.signal?.aborted) throw err;
      return real(input, init);
    });
  };
})();"#;

/// The listener whose page sent the request.
fn listener_of(inner: &Inner, req: &Request<Incoming>) -> Option<Arc<ListenerShared>> {
    let origin = req.headers().get(header::ORIGIN)?.to_str().ok()?;
    lock(&inner.listeners)
        .values()
        .map(|handle| &handle.shared)
        .find(|shared| guard::own_origin(shared.port) == origin)
        .filter(|shared| !shared.closed.load(Ordering::SeqCst))
        .cloned()
}

fn check(req: &Request<Incoming>, shared: &ListenerShared) -> Result<(), Refusal> {
    guard::check_session(req.headers(), shared.port, &shared.secret())?;
    // Older engines do not send it; the `Origin` was checked already.
    match req.headers().get("sec-fetch-site") {
        Some(site) if site != "same-site" => Err(Refusal::FetchSite),
        _ => Ok(()),
    }
}

pub(super) async fn handle(inner: Arc<Inner>, port: u16, req: Request<Incoming>) -> Response<Body> {
    if guard::check_host(req.headers(), port).is_err() {
        return plain(403, "Forbidden");
    }
    let Some(shared) = listener_of(&inner, &req) else {
        return plain(403, "Forbidden");
    };
    let mut res = if req.method() == Method::OPTIONS {
        // Asks for leave; comes without the cookie.
        Response::builder()
            .status(StatusCode::NO_CONTENT)
            .header(header::ACCESS_CONTROL_ALLOW_METHODS, "GET, POST")
            .header(header::ACCESS_CONTROL_ALLOW_HEADERS, "content-type")
            .header(header::ACCESS_CONTROL_MAX_AGE, "600")
            .body(full(""))
            .expect("static response")
    } else if let Err(refusal) = check(&req, &shared) {
        tracing::debug!(target: "codeg_mobile::proxy", "refused on the app's port: {refusal:?}");
        plain(403, "Forbidden")
    } else {
        let proxy = Proxy { inner };
        native::handle(&proxy, &shared.target(), &shared, req).await
    };
    let headers = res.headers_mut();
    if let Ok(origin) = HeaderValue::from_str(&guard::own_origin(shared.port)) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    }
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
        HeaderValue::from_static("true"),
    );
    headers.insert(header::VARY, HeaderValue::from_static("origin"));
    res
}
