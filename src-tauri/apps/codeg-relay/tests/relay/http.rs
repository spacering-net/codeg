//! The HTTP surface: discovery, health, metrics, the Shell and its
//! fallback rules, security headers.

use reqwest::header::{
    ACCEPT, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, IF_NONE_MATCH,
    REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use reqwest::StatusCode;

use crate::common::*;

const CSP: &str = "default-src 'self'; connect-src 'self' wss: https:; frame-src 'self'; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; worker-src 'self'";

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
    let relay = start(config()).await;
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
    let response = client
        .get(relay.http_url("/metrics"))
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
