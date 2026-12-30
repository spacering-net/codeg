//! The Device's last resort (§13.4): on a SpaceRing page origin, the relay
//! catalog `GET /__relay/regions` lists every node, so a Host that ended up
//! on a node outside the stored list can still be found.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use codeg_relay_proto::{is_valid_host_id, normalize_origin};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::Instant;

use crate::connect::tls_config;
use crate::types::RelayRoute;

/// The catalog holds at most this many nodes, so none is left out.
const MAX_NODES: usize = 64;
const MAX_BODY: usize = 65_536;
const MAX_HEAD: usize = 16_384;
/// Nodes tried at once.
pub(crate) const BATCH: usize = 4;

/// The first label of an origin's host name.
pub(crate) fn page_host_label(origin: &str) -> Option<String> {
    let url = url::Url::parse(origin).ok()?;
    let host = url.host_str()?;
    host.split('.').next().map(str::to_ascii_lowercase)
}

/// The page's host name when `origin` is a SpaceRing page origin
/// (`https://<hostId>.<shellDomain>`).
pub(crate) fn spacering_page_host(origin: &str) -> Option<String> {
    let url = url::Url::parse(origin).ok()?;
    if url.scheme() != "https" {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let first = host.split('.').next()?;
    is_valid_host_id(first).then_some(host)
}

/// At most one lookup per Host every `interval`.
pub(crate) fn may_look_up(host_id: &str, interval: Duration) -> bool {
    static LAST: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    let Ok(mut last) = LAST.get_or_init(Default::default).lock() else {
        return false;
    };
    let now = Instant::now();
    if let Some(at) = last.get(host_id) {
        if now.duration_since(*at) < interval {
            return false;
        }
    }
    last.insert(host_id.to_string(), now);
    true
}

/// The relays a catalog lists for the page `page_host`
/// (`<hostId>.<shellDomain>`): its https nodes, under whatever domain, at
/// most 64, the nodes of the page's own region first. The page's origin
/// serves the catalog, and whoever answers on a node still has to prove it
/// is the paired Host.
pub(crate) fn directory_relays(doc: &Value, page_host: &str) -> Vec<RelayRoute> {
    let Some(regions) = doc.get("regions").and_then(Value::as_array) else {
        return Vec::new();
    };
    let page_host = page_host.to_ascii_lowercase();
    let shell_domain = page_host.split_once('.').map(|(_, domain)| domain);
    let mut own = Vec::new();
    let mut others = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for region in regions {
        let Some(nodes) = region.get("nodes").and_then(Value::as_array) else {
            continue;
        };
        let is_own = shell_domain.is_some()
            && region.get("shellDomain").and_then(Value::as_str) == shell_domain;
        for node in nodes {
            if seen.len() >= MAX_NODES {
                break;
            }
            let Some(relay) = directory_node(node) else {
                continue;
            };
            if !seen.insert(relay.url.clone()) {
                continue;
            }
            if is_own {
                own.push(relay);
            } else {
                others.push(relay);
            }
        }
    }
    own.extend(others);
    own
}

fn directory_node(node: &Value) -> Option<RelayRoute> {
    let url = node.get("url")?.as_str()?;
    // A valid catalog lists canonical origins only: anything else is
    // skipped rather than repaired.
    if !url.starts_with("https://") || normalize_origin(url).ok()? != url {
        return None;
    }
    let host = url::Url::parse(url).ok()?.host_str()?.to_string();
    let id = node.get("id").and_then(Value::as_str).unwrap_or(&host);
    Some(RelayRoute {
        id: format!("srn-{id}"),
        url: url.to_string(),
    })
}

/// `GET <origin>/__relay/regions`: the parsed document, or `None` (404 on
/// self-hosted relays, any failure). No redirects, no credentials, at most
/// 64 KiB.
pub(crate) async fn fetch_regions(origin: &str, timeout: Duration) -> Option<Value> {
    match tokio::time::timeout(timeout, fetch(origin)).await {
        Ok(Ok(doc)) => Some(doc),
        Ok(Err(error)) => {
            tracing::debug!(target: "codeg_lib::relay_client::catalog", %error, "no relay catalog");
            None
        }
        Err(_) => None,
    }
}

async fn fetch(origin: &str) -> Result<Value, String> {
    let url = url::Url::parse(origin).map_err(|e| e.to_string())?;
    let host = url.host_str().ok_or("no host")?.to_string();
    let port = url.port_or_known_default().ok_or("no port")?;
    let authority = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.clone(),
    };
    let request = format!(
        "GET /__relay/regions HTTP/1.1\r\nHost: {authority}\r\nAccept: application/json\r\n\
         User-Agent: codeg-relay-client\r\nConnection: close\r\n\r\n"
    );
    let tcp = TcpStream::connect((host.as_str(), port))
        .await
        .map_err(|e| e.to_string())?;
    let response = match url.scheme() {
        "https" => {
            let name =
                rustls::pki_types::ServerName::try_from(host.clone()).map_err(|e| e.to_string())?;
            let tls = tokio_rustls::TlsConnector::from(tls_config())
                .connect(name, tcp)
                .await
                .map_err(|e| e.to_string())?;
            exchange(tls, &request).await?
        }
        "http" => exchange(tcp, &request).await?,
        other => return Err(format!("scheme {other}")),
    };
    let body = parse_response(&response)?;
    serde_json::from_slice(&body).map_err(|e| e.to_string())
}

async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    request: &str,
) -> Result<Vec<u8>, String> {
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let mut response = Vec::new();
    let limit = (MAX_HEAD + MAX_BODY + 1) as u64;
    (&mut stream)
        .take(limit)
        .read_to_end(&mut response)
        .await
        .map_err(|e| e.to_string())?;
    if response.len() as u64 >= limit {
        return Err("the catalog is too large".into());
    }
    Ok(response)
}

/// The body of a `200` answer (plain or chunked).
fn parse_response(response: &[u8]) -> Result<Vec<u8>, String> {
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or("no response head")?;
    let head = std::str::from_utf8(&response[..split]).map_err(|_| "response head")?;
    let body = &response[split + 4..];
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .ok_or("no status")?;
    if status != "200" {
        return Err(format!("status {status}"));
    }
    let chunked = lines.any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
        })
    });
    let body = if chunked {
        dechunk(body)?
    } else {
        body.to_vec()
    };
    if body.len() > MAX_BODY {
        return Err("the catalog is too large".into());
    }
    Ok(body)
}

fn dechunk(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let line_end = data
            .windows(2)
            .position(|window| window == b"\r\n")
            .ok_or("bad chunk")?;
        let size_text = std::str::from_utf8(&data[..line_end]).map_err(|_| "bad chunk")?;
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16).map_err(|_| "bad chunk size")?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        // `size` comes from the network: bounded before any arithmetic.
        if size > MAX_BODY || data.len() < size + 2 || out.len() + size > MAX_BODY {
            return Err("bad chunk".into());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HOST_ID: &str = "abcdefghijklmnopqrstuvwxya";

    #[test]
    fn a_huge_chunk_size_is_refused_not_a_panic() {
        let body = format!("2\r\nab\r\n{:x}\r\nc\r\n0\r\n\r\n", usize::MAX - 1);
        assert!(dechunk(body.as_bytes()).is_err());
        assert_eq!(dechunk(b"2\r\nab\r\n0\r\n\r\n").unwrap(), b"ab");
    }

    #[test]
    fn spacering_pages_are_recognised() {
        assert!(is_valid_host_id(HOST_ID));
        let origin = format!("https://{HOST_ID}.kr.relay.codeg.app");
        assert_eq!(
            spacering_page_host(&origin).as_deref(),
            Some(format!("{HOST_ID}.kr.relay.codeg.app").as_str())
        );
        assert_eq!(spacering_page_host("https://relay.example.com"), None);
        assert_eq!(
            spacering_page_host(&format!("http://{HOST_ID}.x.y.z")),
            None
        );
    }

    #[test]
    fn the_catalog_lists_the_pages_region_first() {
        let doc = json!({
            "v": 1, "rev": 3,
            "regions": [
                {"id": "jp", "shellDomain": "jp.relay.codeg.app", "nodes": [
                    {"id": "jp-1", "url": "https://jp-1.relay.codeg.app"},
                    {"id": "jp-9", "url": "https://jp-9.example.org:8443"},
                    {"id": "jp-2", "url": "https://JP-2.relay.codeg.app"}
                ]},
                {"id": "kr", "shellDomain": "kr.relay.codeg.app", "nodes": [
                    {"id": "kr-1", "url": "https://kr-1.relay.codeg.app"},
                    {"id": "kr-1b", "url": "https://kr-1.relay.codeg.app"},
                    {"url": "https://kr-2.relay.codeg.app"},
                    {"id": "plain", "url": "http://kr-3.relay.codeg.app"}
                ]}
            ]
        });
        let relays = directory_relays(&doc, &format!("{HOST_ID}.kr.relay.codeg.app"));
        let ids: Vec<&str> = relays.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "srn-kr-1",
                "srn-kr-2.relay.codeg.app",
                "srn-jp-1",
                "srn-jp-9"
            ]
        );
        assert_eq!(relays[3].url, "https://jp-9.example.org:8443");
        // The region's page domain may be under any domain too.
        let mut moved = doc.clone();
        moved["regions"][1]["shellDomain"] = json!("relay.example");
        let relays = directory_relays(&moved, &format!("{HOST_ID}.relay.example"));
        assert_eq!(relays[0].id, "srn-kr-1");
        assert_eq!(relays.len(), 4);
        assert!(directory_relays(&json!(null), "a.b.c").is_empty());
    }

    #[test]
    fn responses_are_parsed() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
        assert_eq!(parse_response(plain).unwrap(), b"{}");
        let chunked =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{\"\r\n3\r\na\":\r\n2\r\n1}\r\n0\r\n\r\n";
        assert_eq!(parse_response(chunked).unwrap(), b"{\"a\":1}");
        assert!(parse_response(b"HTTP/1.1 404 Not Found\r\n\r\n").is_err());
    }

    #[test]
    fn lookups_are_rate_limited_per_host() {
        assert!(may_look_up("catalog-test-host", Duration::from_secs(60)));
        assert!(!may_look_up("catalog-test-host", Duration::from_secs(60)));
        assert!(may_look_up("catalog-test-other", Duration::from_secs(60)));
    }
}
