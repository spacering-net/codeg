//! The HTTP surface: discovery, health, metrics, the Shell and its
//! fallback rules, security headers.

use reqwest::header::{
    ACCEPT, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, IF_NONE_MATCH,
    REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use reqwest::StatusCode;

use codeg_relay::LocalRelay;

use crate::common::*;

const CSP: &str = "default-src 'self'; connect-src 'self' wss: https:; frame-src 'self'; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; worker-src 'self'; frame-ancestors 'self'; base-uri 'none'; object-src 'none'";

/// A page address under `relay.codeg.app` (the host id is well-formed).
const PAGE_HOST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaa.kr.relay.codeg.app";

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

fn header(response: &reqwest::Response, name: reqwest::header::HeaderName) -> Option<&str> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
}

#[tokio::test]
async fn discovery_health_and_metrics() {
    let mut config = config();
    // Any address: the local relay picks a free 127.0.0.1 port for it.
    config.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
    let relay = start(config).await;
    let client = client();

    let response = client.get(relay.http_url("/v1")).send().await.expect("/v1");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header(&response, X_CONTENT_TYPE_OPTIONS), Some("nosniff"));
    let info: serde_json::Value = response.json().await.expect("json");
    assert_eq!(info["protocol"], 1);
    assert_eq!(info["auth"], "access-key");
    assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));
    let features: Vec<&str> = info["features"]
        .as_array()
        .expect("features")
        .iter()
        .filter_map(|f| f.as_str())
        .collect();
    assert!(features.contains(&"access-key"));
    assert!(!features.contains(&"srn-token"));
    assert!(features.contains(&"shell"));
    assert!(features.contains(&"drain"));

    let response = client
        .get(relay.http_url("/v1/ping"))
        .send()
        .await
        .expect("ping");
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let response = client
        .get(relay.http_url("/healthz"))
        .send()
        .await
        .expect("healthz");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.text().await.expect("body"), "ok");

    let mut host = login(&relay).await;
    host.sync().await;
    // Never on the public listener, whatever the request accepts.
    for accept in ["text/plain", "text/html"] {
        let response = client
            .get(relay.http_url("/metrics"))
            .header(ACCEPT, accept)
            .send()
            .await
            .expect("public metrics");
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{accept}");
    }
    let response = client
        .get(relay.metrics_url("/metrics").expect("metrics listener"))
        .send()
        .await
        .expect("metrics");
    assert_eq!(response.status(), StatusCode::OK);
    assert!(header(&response, CONTENT_TYPE).is_some_and(|ct| ct.starts_with("text/plain")));
    let text = response.text().await.expect("body");
    assert!(text.contains("codeg_relay_hosts_online 1\n"), "{text}");
    assert!(
        text.contains("codeg_relay_host_logins_total{result=\"ok\"} 1\n"),
        "{text}"
    );
    assert!(!text.contains(&host.host_id), "metrics leak the host id");
    // The control connection is one open socket, no longer pre-auth.
    assert!(text.contains("codeg_relay_sockets 1\n"), "{text}");
    assert!(text.contains("codeg_relay_preauth_sockets 0\n"), "{text}");
    assert!(text.contains("codeg_relay_sockets_max 4096\n"), "{text}");
}

#[tokio::test]
async fn no_metrics_without_a_metrics_listener() {
    let relay = start(config()).await;
    assert!(relay.metrics_url("/metrics").is_none());
    let response = client()
        .get(relay.http_url("/metrics"))
        .send()
        .await
        .expect("metrics");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

/// `GET path` with `Host: host` and a browser's `Accept`.
async fn get_as(relay: &LocalRelay, path: &str, host: &str) -> reqwest::Response {
    client()
        .get(relay.http_url(path))
        .header(reqwest::header::HOST, host)
        .header(ACCEPT, "text/html,*/*;q=0.8")
        .send()
        .await
        .expect("request")
}

#[tokio::test]
async fn page_domain_serves_shell_documents_on_page_addresses_only() {
    let mut config = config();
    config.page_domain = Some("relay.codeg.app".into());
    let relay = start(config).await;
    let documents = [
        "/",
        "/some/deep/path",
        "/__relay/sw.js",
        "/__relay/manifest.webmanifest?name=Work",
    ];
    for path in documents {
        for host in [PAGE_HOST, "AAAAAAAAAAAAAAAAAAAAAAAAAA.KR.relay.codeg.app:443"] {
            let response = get_as(&relay, path, host).await;
            assert_eq!(response.status(), StatusCode::OK, "{path} on {host}");
        }
        for host in [
            "kr-1.relay.codeg.app",
            "kr.relay.codeg.app",
            "relay.codeg.app",
            "203.0.113.7",
            "127.0.0.1:8080",
            "aaaaaaaaaaaaaaaaaaaaaaaaaa.kr.relay.spacering.net",
            "aaaaaaaaaaaaaaaaaaaaaaaaaa.a.kr.relay.codeg.app",
        ] {
            let response = get_as(&relay, path, host).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path} on {host}");
            assert_eq!(header(&response, X_CONTENT_TYPE_OPTIONS), Some("nosniff"));
        }
    }
    // Everything else is the same on every name.
    for host in ["kr-1.relay.codeg.app", PAGE_HOST] {
        let response = get_as(&relay, "/__relay/shell.js", host).await;
        assert_eq!(response.status(), StatusCode::OK, "shell.js on {host}");
        let response = get_as(&relay, "/v1", host).await;
        assert_eq!(response.status(), StatusCode::OK, "/v1 on {host}");
        let response = get_as(&relay, "/healthz", host).await;
        assert_eq!(response.status(), StatusCode::OK, "/healthz on {host}");
        let response = get_as(&relay, "/v1/ping", host).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT, "/v1/ping on {host}");
    }
    // WebSocket endpoints answer on any name.
    let mut host = login(&relay).await;
    host.sync().await;
}

#[tokio::test]
async fn without_a_page_domain_every_name_gets_the_shell() {
    let relay = start(config()).await;
    for host in ["kr-1.relay.codeg.app", "relay.example.com", PAGE_HOST] {
        for path in ["/", "/__relay/sw.js", "/__relay/manifest.webmanifest"] {
            let response = get_as(&relay, path, host).await;
            assert_eq!(response.status(), StatusCode::OK, "{path} on {host}");
        }
    }
}

#[tokio::test]
async fn shell_index_for_html_navigations_only() {
    let relay = start(config()).await;
    let client = client();
    for path in ["/", "/some/deep/path", "/v1/unknown"] {
        let response = client
            .get(relay.http_url(path))
            .header(ACCEPT, "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8")
            .send()
            .await
            .expect("navigation");
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert!(header(&response, CONTENT_TYPE).is_some_and(|ct| ct.starts_with("text/html")));
        assert_eq!(header(&response, CONTENT_SECURITY_POLICY), Some(CSP));
        assert_eq!(header(&response, REFERRER_POLICY), Some("no-referrer"));
        assert_eq!(header(&response, X_CONTENT_TYPE_OPTIONS), Some("nosniff"));
        assert_eq!(header(&response, CACHE_CONTROL), Some("no-cache"));
        assert!(!response.bytes().await.expect("body").is_empty());
    }
    for (path, accept) in [
        ("/", "application/json"),
        ("/some/path", "*/*"),
        ("/sw.js", "text/html"),
        ("/sw.js", "*/*"),
        ("/__relay/missing.js", "text/html"),
    ] {
        let response = client
            .get(relay.http_url(path))
            .header(ACCEPT, accept)
            .send()
            .await
            .expect("request");
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path} {accept}");
        assert_eq!(header(&response, X_CONTENT_TYPE_OPTIONS), Some("nosniff"));
    }
    let response = client
        .post(relay.http_url("/"))
        .header(ACCEPT, "text/html")
        .send()
        .await
        .expect("post");
    assert!(response.status().is_client_error());
}

#[tokio::test]
async fn service_worker_and_assets() {
    let relay = start(config()).await;
    let client = client();
    let response = client
        .get(relay.http_url("/__relay/sw.js"))
        .send()
        .await
        .expect("sw");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header(&response, "service-worker-allowed".parse().unwrap()),
        Some("/")
    );
    assert_eq!(header(&response, CACHE_CONTROL), Some("no-cache"));
    assert!(header(&response, CONTENT_TYPE).is_some_and(|ct| ct.starts_with("text/javascript")));
    assert_eq!(header(&response, X_CONTENT_TYPE_OPTIONS), Some("nosniff"));
    let etag = header(&response, ETAG).expect("etag").to_owned();

    let response = client
        .get(relay.http_url("/__relay/sw.js"))
        .header(IF_NONE_MATCH, etag)
        .send()
        .await
        .expect("revalidation");
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);

    let response = client
        .get(relay.http_url("/__relay/shell.js"))
        .send()
        .await
        .expect("shell.js");
    assert_eq!(response.status(), StatusCode::OK);
    assert!(header(&response, CONTENT_TYPE).is_some_and(|ct| ct.starts_with("text/javascript")));
    assert_eq!(
        header(&response, "service-worker-allowed".parse().unwrap()),
        None
    );

    let response = client
        .get(relay.http_url("/__relay/shell.css"))
        .send()
        .await
        .expect("shell.css");
    assert!(header(&response, CONTENT_TYPE).is_some_and(|ct| ct.starts_with("text/css")));

    let response = client
        .get(relay.http_url("/__relay/../index.html"))
        .send()
        .await
        .expect("traversal");
    assert_ne!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn web_manifest_with_and_without_a_name() {
    let relay = start(config()).await;
    let client = client();

    let response = client
        .get(relay.http_url("/__relay/manifest.webmanifest"))
        .send()
        .await
        .expect("manifest");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header(&response, CONTENT_TYPE),
        Some("application/manifest+json")
    );
    assert_eq!(header(&response, X_CONTENT_TYPE_OPTIONS), Some("nosniff"));
    assert_eq!(header(&response, REFERRER_POLICY), Some("no-referrer"));
    let manifest: serde_json::Value = response.json().await.expect("json");
    assert_eq!(manifest["id"], "/");
    assert_eq!(manifest["start_url"], "/");
    assert_eq!(manifest["scope"], "/");
    assert_eq!(manifest["display"], "standalone");
    assert_eq!(manifest["name"], "Codeg");
    assert_eq!(manifest["short_name"], "Codeg");
    assert_eq!(manifest["theme_color"], "#ffffff");
    assert_eq!(manifest["background_color"], "#ffffff");
    let icons: Vec<(String, String, String)> = manifest["icons"]
        .as_array()
        .expect("icons")
        .iter()
        .map(|icon| {
            assert_eq!(icon["type"], "image/png");
            (
                icon["src"].as_str().expect("src").to_owned(),
                icon["sizes"].as_str().expect("sizes").to_owned(),
                icon["purpose"].as_str().expect("purpose").to_owned(),
            )
        })
        .collect();
    let want = [
        ("/__relay/icon-192.png", "192x192", "any"),
        ("/__relay/icon-512.png", "512x512", "any"),
        ("/__relay/icon-maskable-192.png", "192x192", "maskable"),
        ("/__relay/icon-maskable-512.png", "512x512", "maskable"),
    ];
    assert_eq!(icons.len(), want.len());
    for (got, want) in icons.iter().zip(want) {
        assert_eq!((got.0.as_str(), got.1.as_str(), got.2.as_str()), want);
    }

    // Control characters go, quotes and markup stay inside the strings.
    // `%20Work%07%22station%3C%2Fscript%3E%0A` is ` Work\a"station</script>\n`.
    let response =
        client
            .get(relay.http_url(
                "/__relay/manifest.webmanifest?name=%20Work%07%22station%3C%2Fscript%3E%0A",
            ))
            .send()
            .await
            .expect("named manifest");
    assert_eq!(response.status(), StatusCode::OK);
    let manifest: serde_json::Value = response.json().await.expect("json");
    assert_eq!(manifest["name"], "Codeg · Work\"station</script>");
    assert_eq!(manifest["short_name"], "Work\"station");

    // At most 40 characters of the name.
    let long = "a".repeat(60);
    let response = client
        .get(relay.http_url(&format!("/__relay/manifest.webmanifest?name={long}")))
        .send()
        .await
        .expect("long name");
    let manifest: serde_json::Value = response.json().await.expect("json");
    assert_eq!(manifest["name"], format!("Codeg · {}", "a".repeat(40)));
    assert_eq!(manifest["short_name"], "a".repeat(12));

    // A blank name is no name.
    let response = client
        .get(relay.http_url("/__relay/manifest.webmanifest?name=%0A%20"))
        .send()
        .await
        .expect("blank name");
    let manifest: serde_json::Value = response.json().await.expect("json");
    assert_eq!(manifest["name"], "Codeg");
}

#[tokio::test]
async fn regions_are_not_found_on_self_hosted_relays() {
    let relay = start(config()).await;
    let response = client()
        .get(relay.http_url("/__relay/regions"))
        .send()
        .await
        .expect("regions");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(header(&response, CACHE_CONTROL), Some("no-store"));
}
