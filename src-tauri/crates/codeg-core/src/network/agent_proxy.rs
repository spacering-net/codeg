use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use http::header::{CONNECTION, HOST, PROXY_AUTHENTICATE, PROXY_AUTHORIZATION};
use http::uri::Authority;
use http::{HeaderMap, Method, Request, Response, StatusCode};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_socks::tcp::Socks5Stream;
use tokio_util::sync::CancellationToken;

use super::proxy::{add_no_proxy_to_launch_env, PROXY_ENV_KEYS};
use crate::app_error::AppCommandError;
use crate::db::service::app_metadata_service;
use crate::models::agent::AgentType;

const LAUNCH_KEY: &str = "CODEG_LAUNCH_AGENT_PROXY";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct AgentProxySettings {
    pub enabled: bool,
    pub proxy_url: Option<String>,
}

fn settings_key(agent: AgentType) -> Option<&'static str> {
    match agent {
        AgentType::Codex => Some("agent_proxy_codex"),
        AgentType::Gemini => Some("agent_proxy_gemini"),
        AgentType::Antigravity => Some("agent_proxy_antigravity"),
        _ => None,
    }
}

pub fn supports(agent: AgentType) -> bool {
    settings_key(agent).is_some()
}

#[codeg_macros::boxed_async]
pub async fn load(
    db: &DatabaseConnection,
    agent: AgentType,
) -> Result<Option<AgentProxySettings>, AppCommandError> {
    let Some(key) = settings_key(agent) else {
        return Ok(None);
    };
    let settings = app_metadata_service::get_value(db, key)
        .await?
        .map(|value| serde_json::from_str(&value))
        .transpose()
        .map_err(|_| {
            AppCommandError::configuration_invalid("Invalid stored agent proxy settings")
        })?;
    Ok(Some(settings.unwrap_or_default()))
}

pub async fn save(
    db: &DatabaseConnection,
    agent: AgentType,
    mut settings: AgentProxySettings,
) -> Result<AgentProxySettings, AppCommandError> {
    let key = settings_key(agent).ok_or_else(|| {
        AppCommandError::invalid_input("This agent does not support a SOCKS5 proxy")
    })?;
    settings.proxy_url = settings
        .proxy_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    if settings.enabled {
        upstream_for(&settings)?;
    }

    // Serialize settings writes with relay creation, so a launch that read the
    // old settings cannot point the relay back at the old upstream after the
    // save has finished.
    let mut relays = RELAYS.lock().await;
    let value = serde_json::to_string(&settings)
        .map_err(|_| AppCommandError::configuration_invalid("Invalid agent proxy settings"))?;
    app_metadata_service::upsert_value(db, key, &value).await?;
    // A new address takes effect at once, for running sessions too: they keep
    // the relay's address and its next connections dial the new upstream.
    // Turning the proxy off leaves the relay up — sessions started with it
    // keep working (and read as needing a restart) instead of losing the
    // network mid-turn; new launches just stop getting it.
    if settings.enabled {
        if let Some(relay) = relays.get_mut(&agent) {
            relay.point_at(&settings)?;
        }
    }
    Ok(settings)
}

struct Upstream {
    host: String,
    port: u16,
    credentials: Option<(String, String)>,
}

fn invalid_url() -> AppCommandError {
    AppCommandError::configuration_invalid(
        "Enter a SOCKS5 address such as socks5://proxy.example.com:1080",
    )
}

fn upstream_for(settings: &AgentProxySettings) -> Result<Upstream, AppCommandError> {
    let address = settings.proxy_url.as_deref().ok_or_else(invalid_url)?;
    let url = url::Url::parse(address).map_err(|_| invalid_url())?;
    let host = url.host().map(|host| match host {
        url::Host::Ipv6(ip) => ip.to_string(),
        other => other.to_string(),
    });
    if url.scheme() != "socks5"
        || !matches!(url.path(), "" | "/")
        || url.query().is_some()
        || url.fragment().is_some()
        || host.as_ref().is_none_or(String::is_empty)
        || url.port() == Some(0)
        || (url.username().is_empty() && url.password().is_some())
    {
        return Err(invalid_url());
    }
    let credentials = if url.username().is_empty() {
        None
    } else {
        let decode = |value: &str| {
            percent_encoding::percent_decode_str(value)
                .decode_utf8()
                .ok()
                .filter(|value| (1..=255).contains(&value.len()))
                .map(|value| value.into_owned())
                .ok_or_else(invalid_url)
        };
        Some((
            decode(url.username())?,
            decode(url.password().unwrap_or_default())?,
        ))
    };
    Ok(Upstream {
        host: host.ok_or_else(invalid_url)?,
        port: url.port().unwrap_or(1080),
        credentials,
    })
}

impl Upstream {
    async fn connect(&self, target: &Authority, port: u16) -> std::io::Result<TcpStream> {
        let proxy = (self.host.as_str(), self.port);
        let host = target.host().trim_start_matches('[').trim_end_matches(']');
        let destination = (host, port);
        let stream = timeout(HANDSHAKE_TIMEOUT, async {
            match &self.credentials {
                Some((username, password)) => {
                    Socks5Stream::connect_with_password(proxy, destination, username, password)
                        .await
                }
                None => Socks5Stream::connect(proxy, destination).await,
            }
        })
        .await?
        .map_err(std::io::Error::other)?;
        Ok(stream.into_inner())
    }
}

struct Relay {
    upstream_url: String,
    /// Read per proxied connection, so a retarget reaches running sessions.
    upstream: SharedUpstream,
    address: String,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl Relay {
    fn point_at(&mut self, settings: &AgentProxySettings) -> Result<(), AppCommandError> {
        if settings.proxy_url.as_deref() == Some(self.upstream_url.as_str()) {
            return Ok(());
        }
        let upstream = Arc::new(upstream_for(settings)?);
        *self
            .upstream
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = upstream;
        self.upstream_url = settings.proxy_url.clone().ok_or_else(invalid_url)?;
        Ok(())
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stop.cancel();
        self.task.abort();
    }
}

static RELAYS: std::sync::LazyLock<Mutex<HashMap<AgentType, Relay>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

async fn relay_address(
    db: &DatabaseConnection,
    agent: AgentType,
) -> Result<Option<String>, AppCommandError> {
    if !supports(agent) {
        return Ok(None);
    }
    let mut relays = RELAYS.lock().await;
    // A disabled proxy keeps its relay: see `save`.
    let Some(settings) = load(db, agent).await?.filter(|settings| settings.enabled) else {
        return Ok(None);
    };
    if let Some(relay) = relays.get_mut(&agent) {
        if !relay.task.is_finished() {
            relay.point_at(&settings)?;
            return Ok(Some(relay.address.clone()));
        }
    }
    let upstream_url = settings.proxy_url.clone().ok_or_else(invalid_url)?;
    let upstream: SharedUpstream =
        Arc::new(std::sync::RwLock::new(Arc::new(upstream_for(&settings)?)));
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|_| AppCommandError::task_execution_failed("Could not start the agent proxy"))?;
    let local_addr = listener.local_addr().map_err(|_| {
        AppCommandError::task_execution_failed("Could not resolve the agent proxy address")
    })?;
    // Loopback ports are accessible to other local processes. A fresh
    // capability keeps them from using the user's authenticated SOCKS route.
    let password = uuid::Uuid::new_v4().simple().to_string();
    let address = format!("http://codeg:{password}@{local_addr}");
    let authorization = format!("Basic {}", STANDARD.encode(format!("codeg:{password}")));
    let stop = CancellationToken::new();
    let task = tokio::spawn(listen(
        listener,
        upstream.clone(),
        authorization.into(),
        stop.clone(),
    ));
    relays.insert(
        agent,
        Relay {
            upstream_url,
            upstream,
            address: address.clone(),
            stop,
            task,
        },
    );
    Ok(Some(address))
}

pub async fn configure_launch(
    db: &DatabaseConnection,
    agent: AgentType,
    runtime_env: &mut BTreeMap<String, String>,
) -> Result<(), AppCommandError> {
    runtime_env.remove(LAUNCH_KEY);
    if let Some(address) = relay_address(db, agent).await? {
        runtime_env.insert(LAUNCH_KEY.into(), address);
    }
    Ok(())
}

/// A configured agent gets its own proxy and only the built-in loopback bypass.
/// In particular it must not inherit a global NO_PROXY=*.
pub fn apply_launch_proxy(
    runtime_env: &BTreeMap<String, String>,
    child_env: &mut BTreeMap<String, String>,
) -> bool {
    let Some(address) = runtime_env.get(LAUNCH_KEY) else {
        return false;
    };
    for key in PROXY_ENV_KEYS {
        child_env.insert(key.into(), address.clone());
    }
    child_env.remove("NO_PROXY");
    child_env.remove("no_proxy");
    add_no_proxy_to_launch_env(child_env, &[]);
    true
}

/// The proxy a launch env routes the agent through, if it has its own: for
/// requests codeg makes on the agent's behalf with that env (its usage
/// figures), so they take the agent's route rather than the global proxy.
pub fn launch_proxy(runtime_env: &BTreeMap<String, String>) -> Option<&str> {
    runtime_env.get(LAUNCH_KEY).map(String::as_str)
}

pub async fn http_client(
    db: &DatabaseConnection,
    agent: AgentType,
) -> Result<reqwest::Client, AppCommandError> {
    let Some(address) = relay_address(db, agent).await? else {
        return Ok(reqwest::Client::new());
    };
    reqwest::Client::builder()
        .no_proxy()
        .proxy(reqwest::Proxy::all(address).map_err(|_| invalid_url())?)
        .build()
        .map_err(|_| {
            AppCommandError::task_execution_failed("Could not start the agent HTTP client")
        })
}

type SharedUpstream = Arc<std::sync::RwLock<Arc<Upstream>>>;

async fn listen(
    listener: TcpListener,
    upstream: SharedUpstream,
    authorization: Arc<str>,
    stop: CancellationToken,
) {
    loop {
        // Running sessions hold this address, so a failed accept (out of file
        // descriptors, say) must not end the listener for good.
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let upstream = upstream.clone();
        let authorization = authorization.clone();
        let stop = stop.clone();
        tokio::spawn(async move {
            let service = service_fn(|request| {
                let upstream = upstream
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                forward(request, upstream, authorization.clone(), stop.clone())
            });
            let connection = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(HANDSHAKE_TIMEOUT)
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades();
            tokio::select! {
                _ = stop.cancelled() => {}
                _ = connection => {}
            }
        });
    }
}

fn status(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    response
}

async fn forward(
    mut request: Request<Incoming>,
    upstream: Arc<Upstream>,
    authorization: Arc<str>,
    stop: CancellationToken,
) -> Result<Response<Body>, Infallible> {
    if request
        .headers()
        .get(PROXY_AUTHORIZATION)
        .map(|value| value.as_bytes())
        != Some(authorization.as_bytes())
    {
        let mut response = status(StatusCode::PROXY_AUTHENTICATION_REQUIRED);
        response.headers_mut().insert(
            PROXY_AUTHENTICATE,
            http::HeaderValue::from_static("Basic realm=\"Codeg\""),
        );
        return Ok(response);
    }
    let Some(target) = request.uri().authority().cloned() else {
        return Ok(status(StatusCode::BAD_REQUEST));
    };
    if request.method() == Method::CONNECT {
        let Some(port) = target.port_u16() else {
            return Ok(status(StatusCode::BAD_REQUEST));
        };
        let Ok(mut stream) = upstream.connect(&target, port).await else {
            return Ok(status(StatusCode::BAD_GATEWAY));
        };
        let upgrade = hyper::upgrade::on(request);
        tokio::spawn(async move {
            tokio::select! {
                _ = stop.cancelled() => {}
                _ = async {
                    if let Ok(upgraded) = upgrade.await {
                        let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(upgraded), &mut stream).await;
                    }
                } => {}
            }
        });
        return Ok(status(StatusCode::OK));
    }
    if request.uri().scheme_str() != Some("http") {
        return Ok(status(StatusCode::BAD_REQUEST));
    }

    let Ok(stream) = upstream
        .connect(&target, target.port_u16().unwrap_or(80))
        .await
    else {
        return Ok(status(StatusCode::BAD_GATEWAY));
    };
    let Ok((mut client, connection)) =
        hyper::client::conn::http1::handshake(TokioIo::new(stream)).await
    else {
        return Ok(status(StatusCode::BAD_GATEWAY));
    };
    tokio::spawn(async move {
        tokio::select! {
            _ = stop.cancelled() => {}
            _ = connection => {}
        }
    });
    let path = request.uri().path();
    let path = if path.is_empty() { "/" } else { path };
    let origin = match request.uri().query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_owned(),
    };
    let Ok(origin) = origin.parse() else {
        return Ok(status(StatusCode::BAD_REQUEST));
    };
    *request.uri_mut() = origin;
    strip_hop_headers(request.headers_mut());
    let Ok(host) = http::HeaderValue::from_str(target.as_str()) else {
        return Ok(status(StatusCode::BAD_REQUEST));
    };
    request.headers_mut().insert(HOST, host);
    let Ok(mut response) = client.send_request(request).await else {
        return Ok(status(StatusCode::BAD_GATEWAY));
    };
    strip_hop_headers(response.headers_mut());
    Ok(response.map(Body::new))
}

fn strip_hop_headers(headers: &mut HeaderMap) {
    let mut nominated = Vec::new();
    for value in headers.get_all(CONNECTION) {
        if let Ok(value) = value.to_str() {
            nominated.extend(
                value
                    .split(',')
                    .filter_map(|name| http::HeaderName::from_bytes(name.trim().as_bytes()).ok()),
            );
        }
    }
    for name in nominated {
        headers.remove(name);
    }
    headers.remove(CONNECTION);
    headers.remove(PROXY_AUTHORIZATION);
    headers.remove(PROXY_AUTHENTICATE);
    for name in [
        "proxy-connection",
        "keep-alive",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn enabled(proxy_url: String) -> AgentProxySettings {
        AgentProxySettings {
            enabled: true,
            proxy_url: Some(proxy_url),
        }
    }

    async fn socks_connection(
        listener: TcpListener,
        name: &str,
        auth: bool,
        port: u16,
    ) -> TcpStream {
        let (mut socket, _) = listener.accept().await.unwrap();
        assert_eq!(socket.read_u8().await.unwrap(), 5);
        let size = socket.read_u8().await.unwrap();
        let mut methods = vec![0; usize::from(size)];
        socket.read_exact(&mut methods).await.unwrap();
        let method = if auth { 2 } else { 0 };
        assert!(methods.contains(&method));
        socket.write_all(&[5, method]).await.unwrap();
        if auth {
            let mut packet = [0; 15];
            socket.read_exact(&mut packet).await.unwrap();
            assert_eq!(&packet, b"\x01\x04user\x08pass@key");
            socket.write_all(&[1, 0]).await.unwrap();
        }
        let mut header = [0; 4];
        socket.read_exact(&mut header).await.unwrap();
        assert_eq!(header, [5, 1, 0, 3], "SOCKS must receive the hostname");
        let size = socket.read_u8().await.unwrap();
        let mut domain = vec![0; usize::from(size)];
        socket.read_exact(&mut domain).await.unwrap();
        assert_eq!(domain, name.as_bytes());
        assert_eq!(socket.read_u16().await.unwrap(), port);
        socket
            .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
            .await
            .unwrap();
        socket
    }

    async fn read_headers(socket: &mut TcpStream) -> String {
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            bytes.push(socket.read_u8().await.unwrap());
            assert!(bytes.len() < 8 * 1024);
        }
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn validates_remote_socks5_urls_without_echoing_passwords() {
        let parsed =
            upstream_for(&enabled("socks5://user:pass%40key@[2001:db8::1]".into())).unwrap();
        assert_eq!(parsed.host, "2001:db8::1");
        assert_eq!(parsed.port, 1080);
        assert_eq!(
            parsed.credentials.unwrap(),
            ("user".into(), "pass@key".into())
        );
        for address in [
            "http://user:secret@proxy.example",
            "socks5://",
            "socks5://server:0",
            "socks5://server/path",
            "socks5://server?q=1",
            "socks5://:secret@server",
            "socks5://user@server",
        ] {
            let result = upstream_for(&enabled(address.into()));
            assert!(!result.err().unwrap().to_string().contains("secret"));
        }
    }

    #[tokio::test]
    async fn independent_proxies_route_http_and_connect_and_can_be_disabled() {
        timeout(Duration::from_secs(20), async {
            let db = crate::db::test_helpers::fresh_in_memory_db().await;
            assert!(load(&db.conn, AgentType::ClaudeCode).await.unwrap().is_none());
            assert!(!load(&db.conn, AgentType::Gemini).await.unwrap().unwrap().enabled);
            let cases = [
                (AgentType::Codex, "codex.invalid", false),
                (AgentType::Gemini, "gemini.invalid", true),
                (AgentType::Antigravity, "antigravity.invalid", false),
            ];
            let mut addresses = Vec::new();
            let mut fixtures = Vec::new();
            for (agent, target, auth) in cases {
                let socks = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let userinfo = if auth { "user:pass%40key@" } else { "" };
                let settings = enabled(format!("socks5://{userinfo}{}", socks.local_addr().unwrap()));
                save(&db.conn, agent, settings).await.unwrap();
                let mut runtime_env = BTreeMap::new();
                configure_launch(&db.conn, agent, &mut runtime_env).await.unwrap();
                let relay = &runtime_env[LAUNCH_KEY];
                assert!(!addresses.contains(relay));
                addresses.push(relay.clone());
                let mut child_env = BTreeMap::from([
                    ("HTTPS_PROXY".into(), "http://global.invalid".into()),
                    ("NO_PROXY".into(), "*".into()),
                    ("no_proxy".into(), "*".into()),
                ]);
                assert!(apply_launch_proxy(&runtime_env, &mut child_env));
                assert!(PROXY_ENV_KEYS.iter().all(|key| &child_env[*key] == relay));
                assert!(child_env["NO_PROXY"].contains("127.0.0.1"));
                assert!(!child_env["NO_PROXY"].contains('*'));
                fixtures.push(tokio::spawn(async move {
                    let port = if agent == AgentType::Codex { 443 } else { 80 };
                    let mut socket = socks_connection(socks, target, auth, port).await;
                    if agent == AgentType::Codex {
                        assert_eq!(socket.read_u8().await.unwrap(), 42);
                        socket.write_u8(43).await.unwrap();
                    } else {
                        let request = read_headers(&mut socket).await.to_ascii_lowercase();
                        assert!(request.starts_with("get /?fixture=1 http/1.1\r\n"));
                        assert!(!request.contains("proxy-authorization"));
                        let reply = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{target}", target.len());
                        socket.write_all(reply.as_bytes()).await.unwrap();
                    }
                }));
            }

            let first_relay = url::Url::parse(&addresses[0]).unwrap();
            let local_port = first_relay.port().unwrap();
            let mut anonymous = TcpStream::connect(("127.0.0.1", local_port)).await.unwrap();
            anonymous.write_all(b"CONNECT codex.invalid:443 HTTP/1.1\r\nHost: codex.invalid:443\r\n\r\n").await.unwrap();
            assert!(read_headers(&mut anonymous).await.starts_with("HTTP/1.1 407"));
            let mut tunnel = TcpStream::connect(("127.0.0.1", local_port)).await.unwrap();
            let auth = STANDARD.encode(format!("codeg:{}", first_relay.password().unwrap()));
            let request = format!("CONNECT codex.invalid:443 HTTP/1.1\r\nHost: codex.invalid:443\r\nProxy-Authorization: Basic {auth}\r\n\r\n");
            tunnel.write_all(request.as_bytes()).await.unwrap();
            assert!(read_headers(&mut tunnel).await.starts_with("HTTP/1.1 200"));
            tunnel.write_u8(42).await.unwrap();
            assert_eq!(tunnel.read_u8().await.unwrap(), 43);
            let fetch = |agent, url| {
                let db = &db.conn;
                async move {
                    http_client(db, agent).await.unwrap().get(url).send().await.unwrap()
                        .error_for_status().unwrap().text().await.unwrap()
                }
            };
            let (gemini, antigravity) = tokio::join!(
                fetch(AgentType::Gemini, "http://gemini.invalid?fixture=1"),
                fetch(AgentType::Antigravity, "http://antigravity.invalid?fixture=1"),
            );
            assert_eq!(gemini, "gemini.invalid");
            assert_eq!(antigravity, "antigravity.invalid");
            for fixture in fixtures {
                fixture.await.unwrap();
            }

            let unavailable = http_client(&db.conn, AgentType::Gemini).await.unwrap()
                .get("http://gemini.invalid/test").send().await.unwrap();
            assert_eq!(unavailable.status(), StatusCode::BAD_GATEWAY);
            for (agent, _, _) in cases {
                let mut settings = load(&db.conn, agent).await.unwrap().unwrap();
                settings.enabled = false;
                let saved = save(&db.conn, agent, settings).await.unwrap();
                assert!(saved.proxy_url.is_some());
                let mut runtime_env = BTreeMap::from([(LAUNCH_KEY.into(), "old relay".into())]);
                configure_launch(&db.conn, agent, &mut runtime_env).await.unwrap();
                let mut baseline = BTreeMap::new();
                assert!(!apply_launch_proxy(&runtime_env, &mut baseline));
                assert!(baseline.is_empty());
            }

            // Sessions started with a relay keep it after the proxy is turned
            // off: it still answers (its upstream is gone here, hence 502)
            // rather than refusing the connection mid-turn.
            let mut tunnel = TcpStream::connect(("127.0.0.1", local_port)).await.unwrap();
            tunnel.write_all(request.as_bytes()).await.unwrap();
            assert!(read_headers(&mut tunnel).await.starts_with("HTTP/1.1 502"));

            // A new address retargets the same relay: new launches get the
            // same address, and a running session's next request takes the
            // new upstream.
            let socks = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let moved = enabled(format!("socks5://user:pass%40key@{}", socks.local_addr().unwrap()));
            save(&db.conn, AgentType::Gemini, moved).await.unwrap();
            let fixture = tokio::spawn(async move {
                let mut socket = socks_connection(socks, "moved.invalid", true, 80).await;
                read_headers(&mut socket).await;
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nmoved")
                    .await
                    .unwrap();
            });
            let running = reqwest::Client::builder()
                .no_proxy()
                .proxy(reqwest::Proxy::all(&addresses[1]).unwrap())
                .build()
                .unwrap();
            let body = running.get("http://moved.invalid?fixture=1").send().await.unwrap()
                .text().await.unwrap();
            assert_eq!(body, "moved");
            fixture.await.unwrap();
            let mut runtime_env = BTreeMap::new();
            configure_launch(&db.conn, AgentType::Gemini, &mut runtime_env).await.unwrap();
            assert_eq!(runtime_env[LAUNCH_KEY], addresses[1]);
        }).await.unwrap();
    }
}
