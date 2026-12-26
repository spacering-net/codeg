//! Reaching a relay through the person's proxy — unless they chose to reach
//! relays directly (`LinkConfig::use_proxy`) — the one the app's HTTP
//! clients use (`harness::client::account_api_client`, and so the region
//! latency probes): reqwest's system proxy, which is `hyper_util`'s matcher
//! over `HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY` and `NO_PROXY` (and, on
//! macOS and Windows, the system settings when those are unset).
//!
//! An `http://` proxy is asked for a `CONNECT` tunnel, a `socks5://` or
//! `socks5h://` one for a SOCKS5 connection (with its user name and
//! password, when it names them); the WebSocket's TLS then runs inside the
//! tunnel, end to end with the relay. Other kinds of proxy (`https://`,
//! SOCKS4) are not spoken here: the relay is dialed directly then, as it
//! was before proxies were followed. A loopback relay is never reached
//! through a proxy.

use std::io;
use std::net::IpAddr;

use hyper_util::client::proxy::matcher::{Intercept, Matcher};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// The most a proxy's answer to `CONNECT` (status line and headers) may
/// take up.
const MAX_CONNECT_ANSWER: usize = 8 * 1024;
const HTTP_PROXY_PORT: u16 = 80;
const SOCKS_PROXY_PORT: u16 = 1080;

/// How a relay is reached.
#[derive(Debug)]
pub(super) enum Route {
    Direct,
    /// A `CONNECT` tunnel through an HTTP proxy.
    Http(Intercept),
    /// A SOCKS5 connection; `remote_dns` (`socks5h`): the proxy resolves
    /// the relay's name.
    Socks5 {
        proxy: Intercept,
        remote_dns: bool,
    },
}

/// The proxy settings relays are dialed under now: the person's, or none at
/// all when they chose to reach relays directly.
pub(super) fn matcher_for(use_proxy: bool) -> Matcher {
    if use_proxy {
        Matcher::from_system()
    } else {
        Matcher::builder().build()
    }
}

/// How to reach `host:port` (`host` as a URI has it: an IPv6 literal in
/// brackets) under `matcher`; `tls`: a `wss://` relay.
pub(super) fn route(matcher: &Matcher, host: &str, port: u16, tls: bool) -> Route {
    if is_loopback_host(host) {
        return Route::Direct;
    }
    let scheme = if tls { "https" } else { "http" };
    let Ok(destination) = format!("{scheme}://{host}:{port}").parse::<http::Uri>() else {
        return Route::Direct;
    };
    let Some(proxy) = matcher.intercept(&destination) else {
        return Route::Direct;
    };
    match proxy.uri().scheme_str() {
        Some("http") => Route::Http(proxy),
        Some("socks5") => Route::Socks5 {
            proxy,
            remote_dns: false,
        },
        Some("socks5h") => Route::Socks5 {
            proxy,
            remote_dns: true,
        },
        other => {
            tracing::warn!(
                scheme = other.unwrap_or(""),
                "[relay] relay connections cannot use this kind of proxy; dialing directly"
            );
            Route::Direct
        }
    }
}

/// A TCP connection to `host:port` through the proxy `route` names; the
/// caller runs TLS and the WebSocket upgrade over it. Not for
/// [`Route::Direct`].
pub(super) async fn tunnel(route: &Route, host: &str, port: u16) -> io::Result<TcpStream> {
    match route {
        Route::Direct => Err(io::Error::other("no proxy to tunnel through")),
        Route::Http(proxy) => http_connect(proxy, host, port).await,
        Route::Socks5 { proxy, remote_dns } => socks5_connect(proxy, host, port, *remote_dns).await,
    }
}

async fn connect_proxy(proxy: &Intercept, default_port: u16) -> io::Result<TcpStream> {
    let uri = proxy.uri();
    let host = uri
        .host()
        .ok_or_else(|| io::Error::other("the proxy address names no host"))?;
    let port = uri.port_u16().unwrap_or(default_port);
    let stream = TcpStream::connect((strip_brackets(host), port)).await?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

/// `CONNECT host:port` through an HTTP proxy.
async fn http_connect(proxy: &Intercept, host: &str, port: u16) -> io::Result<TcpStream> {
    let mut stream = connect_proxy(proxy, HTTP_PROXY_PORT).await?;
    let authority = format!("{host}:{port}");
    let mut request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(auth) = proxy.basic_auth() {
        let value = auth
            .to_str()
            .map_err(|_| io::Error::other("the proxy credentials cannot be sent"))?;
        request.push_str("Proxy-Authorization: ");
        request.push_str(value);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await?;

    // Up to the end of the answer's headers and not a byte further: what
    // follows is the relay's.
    let mut answer = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while !answer.ends_with(b"\r\n\r\n") {
        if answer.len() >= MAX_CONNECT_ANSWER {
            return Err(io::Error::other("the proxy's answer is too long"));
        }
        if stream.read(&mut byte).await? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the proxy closed the connection",
            ));
        }
        answer.push(byte[0]);
    }
    match connect_status(&answer) {
        Some(status) if (200..300).contains(&status) => Ok(stream),
        Some(status) => Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("the proxy refused the tunnel: HTTP {status}"),
        )),
        None => Err(io::Error::other("the proxy's answer is not HTTP")),
    }
}

/// The status of an HTTP answer's first line (`HTTP/1.1 200 …`).
fn connect_status(answer: &[u8]) -> Option<u16> {
    let line = answer.split(|byte| *byte == b'\n').next()?;
    let line = std::str::from_utf8(line).ok()?;
    let mut parts = line.split_whitespace();
    if !parts.next()?.starts_with("HTTP/") {
        return None;
    }
    parts.next()?.parse().ok()
}

/// A SOCKS5 `CONNECT` (RFC 1928), with user name and password (RFC 1929)
/// when the proxy address names them.
async fn socks5_connect(
    proxy: &Intercept,
    host: &str,
    port: u16,
    remote_dns: bool,
) -> io::Result<TcpStream> {
    let mut stream = connect_proxy(proxy, SOCKS_PROXY_PORT).await?;
    let auth = proxy.raw_auth();
    let methods: &[u8] = if auth.is_some() { &[0x00, 0x02] } else { &[0x00] };
    let mut greeting = vec![0x05, methods.len() as u8];
    greeting.extend_from_slice(methods);
    stream.write_all(&greeting).await?;
    let mut choice = [0u8; 2];
    stream.read_exact(&mut choice).await?;
    if choice[0] != 0x05 {
        return Err(io::Error::other("the proxy does not speak SOCKS5"));
    }
    match (choice[1], auth) {
        (0x00, _) => {}
        (0x02, Some((user, password))) => {
            if user.len() > 255 || password.len() > 255 {
                return Err(io::Error::other("the proxy credentials are too long"));
            }
            let mut login = vec![0x01, user.len() as u8];
            login.extend_from_slice(user.as_bytes());
            login.push(password.len() as u8);
            login.extend_from_slice(password.as_bytes());
            stream.write_all(&login).await?;
            let mut status = [0u8; 2];
            stream.read_exact(&mut status).await?;
            if status[1] != 0x00 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "the proxy refused the credentials",
                ));
            }
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the proxy accepts none of the offered ways to log in",
            ))
        }
    }

    let bare = strip_brackets(host);
    let mut request = vec![0x05, 0x01, 0x00];
    let address = match bare.parse::<IpAddr>() {
        Ok(address) => Some(address),
        Err(_) if remote_dns => None,
        Err(_) => Some(
            tokio::net::lookup_host((bare, port))
                .await?
                .next()
                .ok_or_else(|| io::Error::other("the relay's name did not resolve"))?
                .ip(),
        ),
    };
    match address {
        Some(IpAddr::V4(v4)) => {
            request.push(0x01);
            request.extend_from_slice(&v4.octets());
        }
        Some(IpAddr::V6(v6)) => {
            request.push(0x04);
            request.extend_from_slice(&v6.octets());
        }
        None => {
            if bare.len() > 255 {
                return Err(io::Error::other("the relay's name is too long"));
            }
            request.push(0x03);
            request.push(bare.len() as u8);
            request.extend_from_slice(bare.as_bytes());
        }
    }
    request.extend_from_slice(&port.to_be_bytes());
    stream.write_all(&request).await?;

    let mut reply = [0u8; 4];
    stream.read_exact(&mut reply).await?;
    if reply[0] != 0x05 {
        return Err(io::Error::other("the proxy does not speak SOCKS5"));
    }
    if reply[1] != 0x00 {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("the proxy could not connect (SOCKS5 reply {})", reply[1]),
        ));
    }
    // The bound address, which says nothing the tunnel needs.
    let skip = match reply[3] {
        0x01 => 4,
        0x04 => 16,
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await?;
            usize::from(len[0])
        }
        _ => return Err(io::Error::other("the proxy's answer is not SOCKS5")),
    };
    let mut bound = vec![0u8; skip + 2];
    stream.read_exact(&mut bound).await?;
    Ok(stream)
}

fn strip_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host)
}

fn is_loopback_host(host: &str) -> bool {
    let bare = strip_brackets(host);
    bare.eq_ignore_ascii_case("localhost")
        || bare
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::net::TcpListener;

    use super::super::control::{control_config, dial_with};
    use super::super::fake_relay::{Auth, FakeRelay};
    use super::*;

    fn matcher(proxy: &str, no_proxy: &str) -> Matcher {
        Matcher::builder()
            .all(proxy.to_string())
            .no(no_proxy.to_string())
            .build()
    }

    /// The proxy `matcher` names for any remote host.
    fn intercept(matcher: &Matcher) -> Intercept {
        matcher
            .intercept(&"https://relay.example:443".parse::<http::Uri>().unwrap())
            .expect("a proxy")
    }

    /// A server answering every byte with the same byte.
    async fn echo_server() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (mut read, mut write) = socket.split();
                    let _ = tokio::io::copy(&mut read, &mut write).await;
                });
            }
        });
        port
    }

    /// An HTTP proxy that answers `CONNECT` with `status` and, on 200, pipes
    /// the connection to `127.0.0.1:target`; it records each request head.
    async fn http_proxy(status: u16, target: u16) -> (u16, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let heads = Arc::new(Mutex::new(Vec::new()));
        let seen = heads.clone();
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let seen = seen.clone();
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        if client.read(&mut byte).await.unwrap_or(0) == 0 {
                            return;
                        }
                        head.push(byte[0]);
                    }
                    seen.lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&head).into_owned());
                    let answer = format!("HTTP/1.1 {status} Whatever\r\nX-Proxy: yes\r\n\r\n");
                    if client.write_all(answer.as_bytes()).await.is_err() || status != 200 {
                        return;
                    }
                    let Ok(mut upstream) = TcpStream::connect(("127.0.0.1", target)).await else {
                        return;
                    };
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                });
            }
        });
        (port, heads)
    }

    /// A SOCKS5 proxy that wants `credentials` (if any), records the
    /// address each connection asked for, and pipes it to
    /// `127.0.0.1:target`.
    async fn socks_proxy(
        credentials: Option<(&'static str, &'static str)>,
        target: u16,
    ) -> (u16, Arc<Mutex<Vec<Vec<u8>>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let seen = seen.clone();
                tokio::spawn(async move {
                    let mut head = [0u8; 2];
                    client.read_exact(&mut head).await.unwrap();
                    let mut methods = vec![0u8; usize::from(head[1])];
                    client.read_exact(&mut methods).await.unwrap();
                    match credentials {
                        None => client.write_all(&[5, 0]).await.unwrap(),
                        Some((user, password)) => {
                            assert!(methods.contains(&2));
                            client.write_all(&[5, 2]).await.unwrap();
                            let mut version_len = [0u8; 2];
                            client.read_exact(&mut version_len).await.unwrap();
                            let mut got_user = vec![0u8; usize::from(version_len[1])];
                            client.read_exact(&mut got_user).await.unwrap();
                            let mut len = [0u8; 1];
                            client.read_exact(&mut len).await.unwrap();
                            let mut got_password = vec![0u8; usize::from(len[0])];
                            client.read_exact(&mut got_password).await.unwrap();
                            let ok = got_user == user.as_bytes()
                                && got_password == password.as_bytes();
                            client.write_all(&[1, u8::from(!ok)]).await.unwrap();
                            if !ok {
                                return;
                            }
                        }
                    }
                    let mut request = [0u8; 4];
                    client.read_exact(&mut request).await.unwrap();
                    let address_len = match request[3] {
                        1 => 4,
                        4 => 16,
                        _ => {
                            let mut len = [0u8; 1];
                            client.read_exact(&mut len).await.unwrap();
                            usize::from(len[0])
                        }
                    };
                    let mut address = vec![0u8; address_len + 2];
                    client.read_exact(&mut address).await.unwrap();
                    let mut record = vec![request[3]];
                    record.extend_from_slice(&address);
                    seen.lock().unwrap().push(record);
                    client
                        .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 80])
                        .await
                        .unwrap();
                    let Ok(mut upstream) = TcpStream::connect(("127.0.0.1", target)).await else {
                        return;
                    };
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                });
            }
        });
        (port, asked)
    }

    async fn round_trip(stream: &mut TcpStream) {
        stream.write_all(b"ping").await.unwrap();
        let mut back = [0u8; 4];
        stream.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"ping");
    }

    #[test]
    fn routes_follow_the_proxy_settings() {
        let http = matcher("http://proxy.example:3128", "internal.example, 10.0.0.0/8");
        assert!(matches!(
            route(&http, "relay.example", 443, true),
            Route::Http(_)
        ));
        assert!(matches!(
            route(&http, "relay.example", 80, false),
            Route::Http(_)
        ));
        // NO_PROXY, by name (subdomains too) and by network.
        assert!(matches!(
            route(&http, "a.internal.example", 443, true),
            Route::Direct
        ));
        assert!(matches!(
            route(&http, "10.1.2.3", 443, true),
            Route::Direct
        ));
        // Never for a relay on this computer.
        for host in ["127.0.0.1", "localhost", "[::1]"] {
            assert!(matches!(route(&http, host, 9000, false), Route::Direct));
        }

        let socks = matcher("socks5h://user:pw@proxy.example:1080", "");
        let Route::Socks5 { proxy, remote_dns } = route(&socks, "relay.example", 443, true) else {
            panic!("a SOCKS5 route");
        };
        assert!(remote_dns);
        assert_eq!(proxy.raw_auth(), Some(("user", "pw")));
        let socks = matcher("socks5://proxy.example:1080", "");
        assert!(matches!(
            route(&socks, "relay.example", 443, true),
            Route::Socks5 {
                remote_dns: false,
                ..
            }
        ));

        // Kinds not spoken here: directly, as before.
        let tls_proxy = matcher("https://proxy.example:3128", "");
        assert!(matches!(
            route(&tls_proxy, "relay.example", 443, true),
            Route::Direct
        ));
        let none = Matcher::builder().build();
        assert!(matches!(
            route(&none, "relay.example", 443, true),
            Route::Direct
        ));
    }

    #[test]
    fn connect_answers_are_read_by_their_status() {
        assert_eq!(
            connect_status(b"HTTP/1.1 200 Connection established\r\n\r\n"),
            Some(200)
        );
        assert_eq!(connect_status(b"HTTP/1.0 407 Auth\r\n\r\n"), Some(407));
        assert_eq!(connect_status(b"SSH-2.0-OpenSSH\r\n\r\n"), None);
        assert_eq!(connect_status(b"\r\n\r\n"), None);
    }

    #[tokio::test]
    async fn an_http_proxy_tunnels_with_its_credentials() {
        let target = echo_server().await;
        let (port, heads) = http_proxy(200, target).await;
        let proxies = matcher(&format!("http://ada:s%40cret@127.0.0.1:{port}"), "");
        let route = Route::Http(intercept(&proxies));
        let mut stream = tunnel(&route, "relay.example", 443).await.unwrap();
        round_trip(&mut stream).await;
        let head = heads.lock().unwrap()[0].clone();
        assert!(
            head.starts_with("CONNECT relay.example:443 HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(head.contains("Host: relay.example:443\r\n"), "{head}");
        // `ada:s@cret`, base64.
        assert!(
            head.contains("Proxy-Authorization: Basic YWRhOnNAY3JldA==\r\n"),
            "{head}"
        );
    }

    #[tokio::test]
    async fn a_refused_tunnel_is_an_error() {
        let target = echo_server().await;
        let (port, _) = http_proxy(407, target).await;
        let proxies = matcher(&format!("http://127.0.0.1:{port}"), "");
        let route = Route::Http(intercept(&proxies));
        let error = tunnel(&route, "relay.example", 443).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
        assert!(error.to_string().contains("407"), "{error}");
    }

    #[tokio::test]
    async fn a_socks5_proxy_tunnels_by_name_or_address() {
        let target = echo_server().await;
        let (port, asked) = socks_proxy(None, target).await;
        let proxies = matcher(&format!("socks5h://127.0.0.1:{port}"), "");
        let route = Route::Socks5 {
            proxy: intercept(&proxies),
            remote_dns: true,
        };
        let mut stream = tunnel(&route, "relay.example", 443).await.unwrap();
        round_trip(&mut stream).await;
        // An address literal goes as one, a name as a name.
        let mut stream = tunnel(&route, "[::1]", 8443).await.unwrap();
        round_trip(&mut stream).await;
        let mut stream = tunnel(&route, "192.0.2.7", 443).await.unwrap();
        round_trip(&mut stream).await;

        let asked = asked.lock().unwrap().clone();
        let mut name = vec![3, 13];
        name.extend_from_slice(b"relay.example");
        name.extend_from_slice(&443u16.to_be_bytes());
        assert_eq!(asked[0][0], 3);
        assert_eq!(asked[0][1..], name[2..]);
        assert_eq!(asked[1][0], 4);
        assert_eq!(asked[1][1..17], std::net::Ipv6Addr::LOCALHOST.octets());
        assert_eq!(asked[1][17..], 8443u16.to_be_bytes());
        assert_eq!(asked[2], vec![1, 192, 0, 2, 7, 1, 187]);
    }

    #[tokio::test]
    async fn a_socks5_proxy_gets_its_user_name_and_password() {
        let target = echo_server().await;
        let (port, _) = socks_proxy(Some(("ada", "pw")), target).await;
        let good = matcher(&format!("socks5h://ada:pw@127.0.0.1:{port}"), "");
        let route = Route::Socks5 {
            proxy: intercept(&good),
            remote_dns: true,
        };
        let mut stream = tunnel(&route, "relay.example", 443).await.unwrap();
        round_trip(&mut stream).await;

        let bad = matcher(&format!("socks5h://ada:nope@127.0.0.1:{port}"), "");
        let route = Route::Socks5 {
            proxy: intercept(&bad),
            remote_dns: true,
        };
        let error = tunnel(&route, "relay.example", 443).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn the_relay_websocket_opens_through_the_proxy() {
        let relay = FakeRelay::start(Auth::Srn).await;
        let relay_port: u16 = relay.origin.rsplit(':').next().unwrap().parse().unwrap();
        let (port, heads) = http_proxy(200, relay_port).await;
        let proxies = matcher(&format!("http://127.0.0.1:{port}"), "");
        // A name the proxy reaches; this computer need not resolve it.
        let socket = dial_with("ws://relay.invalid/v1/host", control_config(), &proxies)
            .await
            .expect("the WebSocket through the proxy");
        drop(socket);
        assert!(heads.lock().unwrap()[0].starts_with("CONNECT relay.invalid:80 HTTP/1.1\r\n"));
    }

    #[test]
    fn reaching_relays_directly_ignores_every_proxy_setting() {
        let direct = matcher_for(false);
        assert!(matches!(
            route(&direct, "relay.example", 443, true),
            Route::Direct
        ));
    }

    #[tokio::test]
    async fn the_relay_check_reads_v1_through_a_socks5_proxy() {
        let relay = FakeRelay::start(Auth::Srn).await;
        let relay_port: u16 = relay.origin.rsplit(':').next().unwrap().parse().unwrap();
        let (port, asked) = socks_proxy(None, relay_port).await;
        // `socks5h`: the proxy resolves the name, which this computer need
        // not know.
        let proxy = reqwest::Proxy::all(format!("socks5h://127.0.0.1:{port}")).unwrap();
        let info = super::super::probe::fetch_info_with(
            "http://relay.invalid",
            reqwest::Client::builder().proxy(proxy),
        )
        .await
        .expect("GET /v1 through the proxy");
        assert_eq!((info.protocol, info.auth.as_str()), (1, "srn"));
        let mut expected = vec![3];
        expected.extend_from_slice(b"relay.invalid");
        expected.extend_from_slice(&80u16.to_be_bytes());
        assert_eq!(asked.lock().unwrap()[0], expected);
    }
}
