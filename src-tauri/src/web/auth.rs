use axum::{
    extract::Request,
    http::{header, HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use std::sync::Arc;

use super::direct_devices::{is_device_token, DirectDevices};
use super::proxy_auth::{ProxyJwtAuth, Rejection};
use super::relay_guard::RequestChannel;
use super::shutdown::ShutdownSignal;
use crate::app_error::AppCommandError;
use crate::app_state::AppState;

pub const WS_EVENT_PROTOCOL: &str = "codeg-events";
const WS_TOKEN_PROTOCOL_PREFIX: &str = "codeg-token.";
// Sent with every 401 this middleware returns. The web client reads it to
// tell Codeg's own rejection (re-enter the token) from a 401 sent by an
// identity-aware proxy in front of Codeg whose session expired (reload, so the
// proxy can run its login flow); see `src/lib/transport/web-auth.ts`.
const CODEG_CHALLENGE: &str = r#"Bearer realm="codeg""#;

/// The detail of the 403 a device token gets where only the shared access
/// token (or the person at this computer) may act: registering a device,
/// changing the access token.
pub const SHARED_TOKEN_REQUIRED_DETAIL: &str = "shared_token_required";

/// How a request got in. [`require_auth`] puts it into every request it
/// admits; the desktop's own commands pass [`AuthKind::DesktopApp`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthKind {
    /// The shared access token: CLI, scripts, and a browser exchanging it
    /// for a device token of its own.
    SharedToken,
    /// A direct-access browser's own token; the id of its `direct_device`.
    DeviceToken(i32),
    /// A proxy in front of codeg-server vouched for the user
    /// (`CODEG_AUTH=proxy-jwt`).
    Proxy,
    /// The relay bridge's internal token: a device paired through a relay.
    RelayInternal,
    /// The desktop app itself (Tauri commands).
    DesktopApp,
}

impl AuthKind {
    /// The direct-access device the caller is, if it is one.
    pub fn device_id(self) -> Option<i32> {
        match self {
            Self::DeviceToken(id) => Some(id),
            _ => None,
        }
    }

    pub fn is_device(self) -> bool {
        self.device_id().is_some()
    }
}

pub(crate) fn unauthorized(message: &'static str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, CODEG_CHALLENGE)],
        message,
    )
        .into_response()
}

/// Whether a presented token is the expected one, in a time that tells a
/// guesser nothing: the SHA-256 digests are compared in constant time, so
/// neither where they first differ nor the lengths show.
pub(crate) fn token_eq(presented: &str, expected: &str) -> bool {
    codeg_relay_proto::ct_eq(
        &codeg_relay_proto::sha256(presented.as_bytes()),
        &codeg_relay_proto::sha256(expected.as_bytes()),
    )
}

/// Refuses a direct-access device (`cdt_`) where only the shared access
/// token, or the person at this computer, may act: anything that would let
/// the device keep a way in after its own removal (pairing or approving
/// relay devices, the relays and SpaceRing account this computer uses, a
/// fresh host identity, command-line access). Every other caller passes; a
/// request through a relay never gets this far (`relay_guard`).
pub fn refuse_device(auth: &Option<axum::Extension<AuthKind>>) -> Result<(), AppCommandError> {
    if auth
        .as_ref()
        .is_some_and(|axum::Extension(kind)| kind.is_device())
    {
        return Err(AppCommandError::permission_denied(
            "Only the access token can manage who may come in",
        )
        .with_detail(SHARED_TOKEN_REQUIRED_DETAIL));
    }
    Ok(())
}

fn token_from_ws_protocols(value: &str) -> Option<String> {
    value
        .split(',')
        .map(str::trim)
        .find_map(|protocol| protocol.strip_prefix(WS_TOKEN_PROTOCOL_PREFIX))
        .and_then(|encoded| URL_SAFE_NO_PAD.decode(encoded).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok())
}

fn carries_token(request: &Request, token: &str) -> bool {
    if let Some(auth_header) = request.headers().get("authorization") {
        if let Ok(auth_str) = auth_header.to_str() {
            if auth_str
                .strip_prefix("Bearer ")
                .is_some_and(|t| token_eq(t, token))
            {
                return true;
            }
        }
    }

    if let Some(protocol_header) = request.headers().get("sec-websocket-protocol") {
        if let Ok(protocols) = protocol_header.to_str() {
            if token_from_ws_protocols(protocols)
                .is_some_and(|t| token_eq(&t, token))
            {
                return true;
            }
        }
    }

    false
}

pub async fn require_token(request: Request, next: Next, token: String) -> Response {
    // Fail closed on a misconfigured empty token: otherwise `Bearer ` (an empty
    // bearer value) would match it and silently disable authentication.
    if token.is_empty() {
        return unauthorized("Server token is not configured");
    }
    if carries_token(&request, &token) {
        return next.run(request).await;
    }
    unauthorized("Invalid or missing token")
}

/// How the web API authenticates a request: the access token always, and with
/// `CODEG_AUTH=proxy-jwt` also a proxy's verified assertion (see
/// `proxy_auth`). The token keeps working in that mode for clients that do
/// not pass through the proxy (`codeg-cli --url`, scripts).
#[derive(Clone)]
pub struct WebAuth {
    pub token: String,
    pub proxy: Option<Arc<ProxyJwtAuth>>,
}

/// Why a request the proxy's assertion would admit was not sent by Codeg's own
/// page, or `None` when it was.
///
/// The assertion rides on the proxy's session cookie, and the browser attaches
/// that cookie to requests that pages on other origins make as well:
/// Cloudflare sets its application cookie `SameSite=None` unless the operator
/// changes it, and even `Lax` or `Strict` lets a sibling subdomain's page send
/// it, because `SameSite` compares sites, not origins. Such a page could then
/// open the event or browser-tunnel WebSocket, or post a multipart upload
/// (neither needs a CORS preflight), as the signed-in user. The token cannot
/// travel that way, so only the assertion needs this check.
///
/// `Sec-Fetch-Site` is set by the browser and a page cannot change it:
/// `same-origin` is Codeg's own page and `none` an address the user typed;
/// `same-site` (a sibling subdomain) and `cross-site` are refused. A browser
/// that sends no Fetch Metadata still sends `Origin` on every WebSocket
/// handshake and every cross-origin POST, so when present it must name the host
/// the request was addressed to: `Host`, or a proxy's `X-Forwarded-Host` — a
/// page cannot set either on a request to another origin. A request with
/// neither header is not a WebSocket or POST from another origin's page: it
/// comes from a client that is not a browser, or is a cross-origin GET from an
/// old browser, whose answer that page cannot read (CORS) and which changes
/// nothing here.
fn cross_origin_initiator(headers: &HeaderMap) -> Option<String> {
    if let Some(site) = headers.get("sec-fetch-site") {
        let site = site.to_str().unwrap_or_default().trim();
        return (!matches!(site, "same-origin" | "none"))
            .then(|| format!("Sec-Fetch-Site: {site}"));
    }
    let origin = headers.get(header::ORIGIN)?;
    let origin = origin.to_str().unwrap_or_default().trim();
    let addressed = reqwest::Url::parse(origin)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .and_then(|url| {
            let host = url.host_str()?.to_ascii_lowercase();
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host,
            })
        });
    let hosts: Vec<String> = headers
        .get_all(header::HOST)
        .iter()
        .chain(headers.get_all("x-forwarded-host").iter())
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|host| host.trim().to_ascii_lowercase())
        .collect();
    if addressed.is_some_and(|addressed| hosts.contains(&addressed)) {
        return None;
    }
    // Both, so a proxy that rewrites `Host` without `X-Forwarded-Host` shows.
    Some(format!("Origin: {origin}; sent to: {}", hosts.join(", ")))
}

/// Every token the request presents: the bearer, and the one the event
/// socket carries in its subprotocols (a browser cannot set headers on a
/// WebSocket handshake).
fn presented_tokens(request: &Request) -> Vec<String> {
    let mut tokens = Vec::with_capacity(2);
    if let Some(token) = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    {
        tokens.push(token.to_string());
    }
    if let Some(token) = request
        .headers()
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|value| value.to_str().ok())
        .and_then(token_from_ws_protocols)
    {
        tokens.push(token);
    }
    tokens
}

async fn admit(mut request: Request, next: Next, kind: AuthKind) -> Response {
    request.extensions_mut().insert(kind);
    next.run(request).await
}

/// Whether a device token admits the request: `Ok(Some(id))` when it is a
/// live device's. Direct access only — the relay bridge replaces whatever
/// authorization a tunnelled request carries, so a device token can only
/// have been put there by something else.
async fn device_of(
    state: Option<Arc<AppState>>,
    tokens: &[String],
) -> Result<Option<i32>, Response> {
    let Some(token) = tokens.iter().find(|token| is_device_token(token)) else {
        return Ok(None);
    };
    let Some(state) = state else {
        return Ok(None);
    };
    match DirectDevices::global()
        .authenticate(&state.db.conn, token)
        .await
    {
        Ok(device) => Ok(device),
        Err(err) => {
            // Not a 401: the browser would drop its token over a hiccup.
            tracing::warn!("[AUTH] could not look up a direct-access device token: {err}");
            Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "Authentication is temporarily unavailable",
            )
                .into_response())
        }
    }
}

/// The access check of every app route and WebSocket. What admitted the
/// request goes into its extensions as an [`AuthKind`].
pub async fn require_auth(request: Request, next: Next, auth: WebAuth) -> Response {
    let channel = request
        .extensions()
        .get::<RequestChannel>()
        .copied()
        .unwrap_or(RequestChannel::Direct);

    if channel == RequestChannel::Direct {
        // A direct-access request proves its listener is up: the timers that
        // keep the devices' sockets and the unused-device count going start
        // with it (`web::direct_devices`).
        let extensions = request.extensions();
        if let (Some(state), Some(signal)) = (
            extensions.get::<Arc<AppState>>(),
            extensions.get::<Arc<ShutdownSignal>>(),
        ) {
            DirectDevices::global().note_listener(&state.db.conn, signal);
        }
    }

    let tokens = presented_tokens(&request);
    // Fail closed on a misconfigured empty token: otherwise `Bearer ` (an
    // empty bearer value) would match it and silently disable authentication.
    if !auth.token.is_empty() {
        if tokens.iter().any(|token| token_eq(token, &auth.token)) {
            let kind = match channel {
                RequestChannel::Direct => AuthKind::SharedToken,
                RequestChannel::Relay => AuthKind::RelayInternal,
            };
            return admit(request, next, kind).await;
        }
        if channel == RequestChannel::Direct {
            // Owned before awaiting: the request's body is not `Sync`.
            let state = request.extensions().get::<Arc<AppState>>().cloned();
            match device_of(state, &tokens).await {
                Ok(Some(id)) => return admit(request, next, AuthKind::DeviceToken(id)).await,
                Ok(None) => {}
                Err(response) => return response,
            }
        }
    }

    let Some(proxy) = auth.proxy.as_ref() else {
        return if auth.token.is_empty() {
            unauthorized("Server token is not configured")
        } else {
            unauthorized("Invalid or missing token")
        };
    };
    match proxy.authenticate(request.headers()).await {
        Ok(()) => match cross_origin_initiator(request.headers()) {
            None => admit(request, next, AuthKind::Proxy).await,
            Some(initiator) => {
                tracing::warn!(
                    "[AUTH] proxy-jwt: refused a request sent by a page on another origin ({initiator})"
                );
                (StatusCode::FORBIDDEN, "Cross-origin request refused").into_response()
            }
        },
        Err(Rejection::Missing) => unauthorized("Invalid or missing token"),
        Err(reason) => {
            // The reason only: the assertion is a bearer credential.
            tracing::warn!("[AUTH] proxy-jwt assertion refused: {reason}");
            unauthorized("Invalid or missing token")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    #[test]
    fn parses_token_from_ws_protocols() {
        let token = "secret/token+value";
        let encoded = URL_SAFE_NO_PAD.encode(token);
        assert_eq!(
            token_from_ws_protocols(&format!("codeg-events, codeg-token.{encoded}")).as_deref(),
            Some(token)
        );
    }

    #[test]
    fn token_eq_matches_only_the_same_token() {
        assert!(token_eq("secret", "secret"));
        assert!(!token_eq("secret", "secreT"));
        assert!(!token_eq("secret", "secret2"));
        assert!(!token_eq("", "secret"));
        assert!(token_eq("", ""));
    }

    #[test]
    fn only_a_device_is_refused_by_refuse_device() {
        use axum::Extension;
        assert!(refuse_device(&None).is_ok());
        for kind in [
            AuthKind::SharedToken,
            AuthKind::Proxy,
            AuthKind::RelayInternal,
            AuthKind::DesktopApp,
        ] {
            assert!(refuse_device(&Some(Extension(kind))).is_ok(), "{kind:?}");
        }
        let err = refuse_device(&Some(Extension(AuthKind::DeviceToken(3)))).unwrap_err();
        assert_eq!(err.detail.as_deref(), Some(SHARED_TOKEN_REQUIRED_DETAIL));
    }

    #[test]
    fn ignores_invalid_ws_protocol_token() {
        assert!(token_from_ws_protocols("codeg-events, codeg-token.not-valid-@@@@").is_none());
    }

    fn guarded(server_token: &str) -> axum_test::TestServer {
        let server_token = server_token.to_string();
        let app = axum::Router::new()
            .route("/api/health", axum::routing::post(|| async { "ok" }))
            .layer(axum::middleware::from_fn(move |req, next| {
                require_token(req, next, server_token.clone())
            }));
        axum_test::TestServer::new(app).unwrap()
    }

    // The web client tells Codeg's own 401 from one sent by a proxy in front
    // of it (whose session expired) by this challenge; see `web-auth.ts`.
    #[tokio::test]
    async fn every_rejection_carries_the_codeg_challenge() {
        let server = guarded("tok");

        let missing = server.post("/api/health").await;
        missing.assert_status_unauthorized();
        assert_eq!(missing.header("www-authenticate"), CODEG_CHALLENGE);

        let wrong = server
            .post("/api/health")
            .authorization_bearer("nope")
            .await;
        wrong.assert_status_unauthorized();
        assert_eq!(wrong.header("www-authenticate"), CODEG_CHALLENGE);

        let unconfigured = guarded("").post("/api/health").await;
        unconfigured.assert_status_unauthorized();
        assert_eq!(unconfigured.header("www-authenticate"), CODEG_CHALLENGE);
    }

    fn guarded_with(auth: WebAuth) -> axum_test::TestServer {
        let app = axum::Router::new()
            .route("/api/health", axum::routing::post(|| async { "ok" }))
            .layer(axum::middleware::from_fn(move |req, next| {
                require_auth(req, next, auth.clone())
            }));
        axum_test::TestServer::new(app).unwrap()
    }

    use crate::web::proxy_auth::testing::{TestIssuer, HEADER};

    #[tokio::test]
    async fn proxy_mode_admits_a_verified_assertion_without_the_token() {
        let issuer = TestIssuer::new();
        let server = guarded_with(WebAuth {
            token: "tok".into(),
            proxy: Some(Arc::new(issuer.auth().await)),
        });
        server
            .post("/api/health")
            .add_header(HEADER, issuer.assertion())
            .await
            .assert_status_ok();
    }

    #[tokio::test]
    async fn proxy_mode_still_admits_the_token() {
        let issuer = TestIssuer::new();
        let server = guarded_with(WebAuth {
            token: "tok".into(),
            proxy: Some(Arc::new(issuer.auth().await)),
        });
        server
            .post("/api/health")
            .authorization_bearer("tok")
            .await
            .assert_status_ok();
    }

    #[tokio::test]
    async fn proxy_mode_refuses_a_missing_or_bad_assertion_with_the_codeg_challenge() {
        let issuer = TestIssuer::new();
        let server = guarded_with(WebAuth {
            token: "tok".into(),
            proxy: Some(Arc::new(issuer.auth().await)),
        });

        let missing = server.post("/api/health").await;
        missing.assert_status_unauthorized();
        assert_eq!(missing.header("www-authenticate"), CODEG_CHALLENGE);

        let other_app = server
            .post("/api/health")
            .add_header(HEADER, issuer.assertion_for("another-app"))
            .await;
        other_app.assert_status_unauthorized();
        assert_eq!(other_app.header("www-authenticate"), CODEG_CHALLENGE);

        let forged = server
            .post("/api/health")
            .add_header(HEADER, TestIssuer::new().assertion())
            .await;
        forged.assert_status_unauthorized();

        let wrong_token = server
            .post("/api/health")
            .authorization_bearer("nope")
            .await;
        wrong_token.assert_status_unauthorized();
    }

    // Token mode must not grow a second way in: an assertion that would pass
    // in proxy mode is ignored.
    #[tokio::test]
    async fn token_mode_ignores_a_valid_assertion() {
        let issuer = TestIssuer::new();
        let server = guarded_with(WebAuth {
            token: "tok".into(),
            proxy: None,
        });
        let res = server
            .post("/api/health")
            .add_header(HEADER, issuer.assertion())
            .await;
        res.assert_status_unauthorized();
        assert_eq!(res.header("www-authenticate"), CODEG_CHALLENGE);
    }

    #[tokio::test]
    async fn proxy_mode_with_an_empty_token_accepts_no_empty_bearer() {
        let issuer = TestIssuer::new();
        let server = guarded_with(WebAuth {
            token: String::new(),
            proxy: Some(Arc::new(issuer.auth().await)),
        });
        server
            .post("/api/health")
            .add_header("authorization", "Bearer ")
            .await
            .assert_status_unauthorized();
    }

    async fn proxy_server(issuer: &TestIssuer) -> axum_test::TestServer {
        let auth = WebAuth {
            token: "tok".into(),
            proxy: Some(Arc::new(issuer.auth().await)),
        };
        let app = axum::Router::new()
            .route("/api/health", axum::routing::post(|| async { "ok" }))
            .route("/ws/events", axum::routing::get(|| async { "upgraded" }))
            .layer(axum::middleware::from_fn(move |req, next| {
                require_auth(req, next, auth.clone())
            }));
        axum_test::TestServer::new(app).unwrap()
    }

    // The assertion rides on the proxy's session cookie, which the browser
    // also attaches to requests that pages on other origins make: Cloudflare's
    // application cookie is SameSite=None unless the operator changes it, and
    // a sibling subdomain's page (`same-site`) sends it even under Lax or Strict.
    #[tokio::test]
    async fn proxy_mode_refuses_an_assertion_carried_by_another_origins_request() {
        let issuer = TestIssuer::new();
        let server = proxy_server(&issuer).await;

        for site in ["cross-site", "same-site"] {
            server
                .post("/api/health")
                .add_header(HEADER, issuer.assertion())
                .add_header("sec-fetch-site", site)
                .await
                .assert_status(StatusCode::FORBIDDEN);
        }
        // Without Fetch Metadata the Origin decides; `null` is an opaque one.
        for origin in ["https://evil.example.test", "null"] {
            server
                .post("/api/health")
                .add_header(HEADER, issuer.assertion())
                .add_header("host", "codeg.example.test")
                .add_header("origin", origin)
                .await
                .assert_status(StatusCode::FORBIDDEN);
        }
    }

    // A WebSocket handshake is a GET, and the one a page on another origin
    // opens carries the proxy's cookie too.
    #[tokio::test]
    async fn proxy_mode_refuses_another_origins_websocket_handshake() {
        let issuer = TestIssuer::new();
        let server = proxy_server(&issuer).await;
        server
            .get("/ws/events")
            .add_header(HEADER, issuer.assertion())
            .add_header("sec-fetch-mode", "websocket")
            .add_header("sec-fetch-site", "cross-site")
            .add_header("origin", "https://evil.example.test")
            .await
            .assert_status(StatusCode::FORBIDDEN);
        server
            .get("/ws/events")
            .add_header(HEADER, issuer.assertion())
            .add_header("host", "codeg.example.test")
            .add_header("origin", "https://evil.example.test")
            .await
            .assert_status(StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn proxy_mode_admits_an_assertion_sent_by_codegs_own_page() {
        let issuer = TestIssuer::new();
        let server = proxy_server(&issuer).await;

        for site in ["same-origin", "none"] {
            server
                .post("/api/health")
                .add_header(HEADER, issuer.assertion())
                .add_header("sec-fetch-site", site)
                .await
                .assert_status_ok();
        }
        server
            .get("/ws/events")
            .add_header(HEADER, issuer.assertion())
            .add_header("sec-fetch-mode", "websocket")
            .add_header("sec-fetch-site", "same-origin")
            .add_header("origin", "https://codeg.example.test")
            .await
            .assert_status_ok();
        // Chrome sends no Fetch Metadata on a WebSocket handshake, so its Origin
        // decides: against the browser's Host, or, where cloudflared rewrites
        // Host (`httpHostHeader`), the X-Forwarded-Host it moves the original to.
        server
            .get("/ws/events")
            .add_header(HEADER, issuer.assertion())
            .add_header("host", "codeg.example.test")
            .add_header("origin", "https://codeg.example.test")
            .await
            .assert_status_ok();
        server
            .get("/ws/events")
            .add_header(HEADER, issuer.assertion())
            .add_header("host", "localhost:3080")
            .add_header("x-forwarded-host", "codeg.example.test")
            .add_header("origin", "https://codeg.example.test")
            .await
            .assert_status_ok();
        // A browser without Fetch Metadata: its Origin names the host it
        // addressed, as `Host` or, behind a proxy that rewrites it, as
        // `X-Forwarded-Host`.
        server
            .post("/api/health")
            .add_header(HEADER, issuer.assertion())
            .add_header("host", "codeg.example.test")
            .add_header("origin", "https://codeg.example.test")
            .await
            .assert_status_ok();
        server
            .post("/api/health")
            .add_header(HEADER, issuer.assertion())
            .add_header("host", "127.0.0.1:3080")
            .add_header("x-forwarded-host", "codeg.example.test")
            .add_header("origin", "https://codeg.example.test")
            .await
            .assert_status_ok();
        // Neither header: not a request a page made.
        server
            .post("/api/health")
            .add_header(HEADER, issuer.assertion())
            .await
            .assert_status_ok();
    }

    // A page on another origin cannot send the token, so the token needs no
    // proof of where the request came from, in either mode.
    #[tokio::test]
    async fn the_token_is_admitted_whoever_sent_the_request() {
        let issuer = TestIssuer::new();
        proxy_server(&issuer)
            .await
            .post("/api/health")
            .authorization_bearer("tok")
            .add_header("sec-fetch-site", "cross-site")
            .await
            .assert_status_ok();
        guarded("tok")
            .post("/api/health")
            .authorization_bearer("tok")
            .add_header("sec-fetch-site", "cross-site")
            .await
            .assert_status_ok();
    }

    #[tokio::test]
    async fn an_accepted_request_carries_no_challenge() {
        let ok = guarded("tok")
            .post("/api/health")
            .authorization_bearer("tok")
            .await;
        ok.assert_status_ok();
        assert!(ok.maybe_header("www-authenticate").is_none());
    }

    // ─── Auth kinds ─────────────────────────────────────────────────────

    use crate::db::service::direct_device_service::{self, NewDirectDevice};
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::web::direct_devices::{new_device_token, token_hash};

    struct KindServer {
        server: axum_test::TestServer,
        state: Arc<AppState>,
        _dir: tempfile::TempDir,
    }

    /// A router answering with the kind the middleware recorded, with the
    /// app state and the channel inserted the way `build_app_router` does.
    async fn kind_server(auth: WebAuth, channel: RequestChannel) -> KindServer {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::new_for_test(db, dir.path().join("app")));
        let echo =
            |axum::Extension(kind): axum::Extension<AuthKind>| async move { format!("{kind:?}") };
        let app = axum::Router::new()
            .route("/api/kind", axum::routing::post(echo))
            .route("/ws/kind", axum::routing::get(echo))
            .layer(axum::middleware::from_fn(move |req, next| {
                require_auth(req, next, auth.clone())
            }))
            .layer(axum::Extension(state.clone()))
            .layer(axum::Extension(Arc::new(ShutdownSignal::new())))
            .layer(axum::Extension(channel));
        KindServer {
            server: axum_test::TestServer::new(app).unwrap(),
            state,
            _dir: dir,
        }
    }

    fn token_only(token: &str) -> WebAuth {
        WebAuth {
            token: token.into(),
            proxy: None,
        }
    }

    async fn add_device(state: &AppState) -> (i32, String) {
        let token = new_device_token();
        let device = direct_device_service::insert_direct_device(
            &state.db.conn,
            NewDirectDevice {
                name: "Phone".into(),
                user_agent: "UA".into(),
                token_hash: token_hash(&token),
                device_group: None,
            },
        )
        .await
        .unwrap();
        (device.id, token)
    }

    #[tokio::test]
    async fn the_shared_token_is_recorded_as_such() {
        let kinds = kind_server(token_only("tok"), RequestChannel::Direct).await;
        let res = kinds
            .server
            .post("/api/kind")
            .authorization_bearer("tok")
            .await;
        res.assert_status_ok();
        assert_eq!(res.text(), "SharedToken");
    }

    #[tokio::test]
    async fn a_device_token_is_recorded_with_its_device() {
        let kinds = kind_server(token_only("tok"), RequestChannel::Direct).await;
        let (id, token) = add_device(&kinds.state).await;
        let res = kinds
            .server
            .post("/api/kind")
            .authorization_bearer(&token)
            .await;
        res.assert_status_ok();
        assert_eq!(res.text(), format!("DeviceToken({id})"));

        // The event socket carries it in its subprotocols.
        let protocols = format!(
            "codeg-events, codeg-token.{}",
            URL_SAFE_NO_PAD.encode(&token)
        );
        let res = kinds
            .server
            .get("/ws/kind")
            .add_header("sec-websocket-protocol", protocols)
            .await;
        res.assert_status_ok();
        assert_eq!(res.text(), format!("DeviceToken({id})"));
    }

    #[tokio::test]
    async fn an_unknown_or_removed_device_token_gets_codegs_401() {
        let kinds = kind_server(token_only("tok"), RequestChannel::Direct).await;
        let unknown = kinds
            .server
            .post("/api/kind")
            .authorization_bearer(new_device_token())
            .await;
        unknown.assert_status_unauthorized();
        assert_eq!(unknown.header("www-authenticate"), CODEG_CHALLENGE);

        let (id, token) = add_device(&kinds.state).await;
        kinds
            .server
            .post("/api/kind")
            .authorization_bearer(&token)
            .await
            .assert_status_ok();
        // Removed in this process. Only the lookup is forgotten here: closing
        // sockets of the process-wide registry would reach other tests'.
        assert!(
            direct_device_service::delete_direct_device(&kinds.state.db.conn, id)
                .await
                .unwrap()
        );
        DirectDevices::global().forget_device(id);
        let removed = kinds
            .server
            .post("/api/kind")
            .authorization_bearer(&token)
            .await;
        removed.assert_status_unauthorized();
        assert_eq!(removed.header("www-authenticate"), CODEG_CHALLENGE);
    }

    #[tokio::test]
    async fn through_a_relay_the_token_is_the_internal_one_and_devices_do_not_count() {
        let kinds = kind_server(token_only("internal"), RequestChannel::Relay).await;
        let res = kinds
            .server
            .post("/api/kind")
            .authorization_bearer("internal")
            .await;
        res.assert_status_ok();
        assert_eq!(res.text(), "RelayInternal");

        let (_, token) = add_device(&kinds.state).await;
        kinds
            .server
            .post("/api/kind")
            .authorization_bearer(&token)
            .await
            .assert_status_unauthorized();
    }

    #[tokio::test]
    async fn without_a_shared_token_no_device_token_gets_in_either() {
        let kinds = kind_server(token_only(""), RequestChannel::Direct).await;
        let (_, token) = add_device(&kinds.state).await;
        kinds
            .server
            .post("/api/kind")
            .authorization_bearer(&token)
            .await
            .assert_status_unauthorized();
    }

    #[tokio::test]
    async fn proxy_mode_records_the_proxy_and_still_takes_tokens() {
        let issuer = TestIssuer::new();
        let kinds = kind_server(
            WebAuth {
                token: "tok".into(),
                proxy: Some(Arc::new(issuer.auth().await)),
            },
            RequestChannel::Direct,
        )
        .await;
        let res = kinds
            .server
            .post("/api/kind")
            .add_header(HEADER, issuer.assertion())
            .await;
        res.assert_status_ok();
        assert_eq!(res.text(), "Proxy");

        let res = kinds
            .server
            .post("/api/kind")
            .authorization_bearer("tok")
            .await;
        assert_eq!(res.text(), "SharedToken");
    }

    #[test]
    fn only_a_device_token_carries_a_device() {
        assert_eq!(AuthKind::DeviceToken(3).device_id(), Some(3));
        for kind in [
            AuthKind::SharedToken,
            AuthKind::Proxy,
            AuthKind::RelayInternal,
            AuthKind::DesktopApp,
        ] {
            assert!(!kind.is_device());
        }
    }
}
