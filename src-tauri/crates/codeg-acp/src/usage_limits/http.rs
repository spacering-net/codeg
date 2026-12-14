//! The one way a credential leaves this process over HTTP (plan §10): HTTPS
//! only, to a host on the source's list, on the default port, and never
//! followed through a redirect. A request that does not meet all four is not
//! sent.

use std::time::Duration;

use super::model::UsageProblem;

/// Answer of a credentialed GET.
#[derive(Debug, Clone)]
pub struct HttpAnswer {
    pub status: u16,
    /// `Retry-After`, as sent.
    pub retry_after: Option<String>,
    pub body: String,
}

/// Why a URL may not carry a credential. Carries no part of the credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    NotHttps,
    HostNotAllowed(String),
    NonDefaultPort(u16),
    Unparsable,
}

/// Whether `url` may carry a credential to one of `allowed_hosts`.
pub fn check_url(url: &str, allowed_hosts: &[&str]) -> Result<url::Url, Refusal> {
    let parsed = url::Url::parse(url).map_err(|_| Refusal::Unparsable)?;
    if parsed.scheme() != "https" {
        return Err(Refusal::NotHttps);
    }
    let host = parsed
        .host_str()
        .ok_or(Refusal::Unparsable)?
        .to_ascii_lowercase();
    if !allowed_hosts
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(&host))
    {
        return Err(Refusal::HostNotAllowed(host));
    }
    // `port()` is `None` for the scheme's default, also when written out.
    if let Some(port) = parsed.port() {
        return Err(Refusal::NonDefaultPort(port));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(Refusal::Unparsable);
    }
    Ok(parsed)
}

fn client(timeout: Duration, proxy: Option<&str>) -> Result<reqwest::Client, UsageProblem> {
    let failed = |error: reqwest::Error| UsageProblem::Failed {
        message: error.to_string(),
    };
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout);
    // Without one, the proxy comes from the process env, which codeg's proxy
    // settings write (`network::proxy`), the same way every other request here
    // gets it. With one — the agent's own proxy
    // (`network::agent_proxy::launch_proxy`) — only that.
    if let Some(proxy) = proxy {
        builder = builder
            .no_proxy()
            .proxy(reqwest::Proxy::all(proxy).map_err(|error| failed(error.without_url()))?);
    }
    builder.build().map_err(failed)
}

/// GET `url` with `headers`, after [`check_url`]. `secret` is scrubbed from
/// any error text.
pub async fn get(
    url: &str,
    allowed_hosts: &[&str],
    headers: &[(&str, String)],
    secret: &str,
    timeout: Duration,
) -> Result<HttpAnswer, UsageProblem> {
    send(
        reqwest::Method::GET,
        url,
        allowed_hosts,
        headers,
        None,
        secret,
        timeout,
    )
    .await
}

/// [`get`] through `proxy` (the agent's own, see [`client`]) when there is one.
pub async fn get_via(
    proxy: Option<&str>,
    url: &str,
    allowed_hosts: &[&str],
    headers: &[(&str, String)],
    secret: &str,
    timeout: Duration,
) -> Result<HttpAnswer, UsageProblem> {
    send_via(
        proxy,
        reqwest::Method::GET,
        url,
        allowed_hosts,
        headers,
        None,
        secret,
        timeout,
    )
    .await
}

pub async fn send(
    method: reqwest::Method,
    url: &str,
    allowed_hosts: &[&str],
    headers: &[(&str, String)],
    body: Option<String>,
    secret: &str,
    timeout: Duration,
) -> Result<HttpAnswer, UsageProblem> {
    send_via(
        None,
        method,
        url,
        allowed_hosts,
        headers,
        body,
        secret,
        timeout,
    )
    .await
}

/// [`send`] through `proxy` (the agent's own, see [`client`]) when there is
/// one.
#[allow(clippy::too_many_arguments)]
pub async fn send_via(
    proxy: Option<&str>,
    method: reqwest::Method,
    url: &str,
    allowed_hosts: &[&str],
    headers: &[(&str, String)],
    body: Option<String>,
    secret: &str,
    timeout: Duration,
) -> Result<HttpAnswer, UsageProblem> {
    let parsed = check_url(url, allowed_hosts).map_err(|refusal| UsageProblem::Failed {
        message: format!("refused to send credentials: {refusal:?}"),
    })?;
    let mut request = client(timeout, proxy)?.request(method, parsed);
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    if let Some(body) = body {
        request = request.body(body);
    }
    let response = request.send().await.map_err(|error| UsageProblem::Failed {
        message: redact(&error.without_url().to_string(), secret),
    })?;
    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    // A redirect is never followed, and its body is not the answer.
    if (300..400).contains(&status) {
        return Err(UsageProblem::Failed {
            message: format!("unexpected redirect ({status})"),
        });
    }
    let body = response
        .text()
        .await
        .map_err(|error| UsageProblem::Failed {
            message: redact(&error.without_url().to_string(), secret),
        })?;
    Ok(HttpAnswer {
        status,
        retry_after,
        body,
    })
}

/// `text` with every occurrence of `secret` (and of anything that looks like
/// a bearer token) replaced.
pub fn redact(text: &str, secret: &str) -> String {
    let mut out = text.to_string();
    if secret.len() >= 6 {
        out = out.replace(secret, "[redacted]");
    }
    redact_token_like(&out)
}

/// Masks `Bearer …`, `sk-…`-style keys and JWTs in free text from a CLI or
/// a vendor, which may echo what it was given.
pub fn redact_token_like(text: &str) -> String {
    static PATTERN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)(bearer\s+)[A-Za-z0-9._~+/=-]{8,}|\b(sk|rk|pk)-[A-Za-z0-9_-]{8,}|\beyJ[A-Za-z0-9_-]{4,}\.[A-Za-z0-9._-]+",
        )
        .expect("valid token pattern")
    });
    PATTERN
        .replace_all(text, |caps: &regex::Captures<'_>| match caps.get(1) {
            Some(prefix) => format!("{}[redacted]", prefix.as_str()),
            None => "[redacted]".to_string(),
        })
        .into_owned()
}

/// The common status mapping: 401/403 are a refusal of the credential, 429 the
/// endpoint's own limit (the caller decides the wait), anything else non-2xx a
/// failure with a bounded excerpt.
pub fn status_problem(answer: &HttpAnswer, secret: &str) -> Option<UsageProblem> {
    match answer.status {
        200..=299 => None,
        401 | 403 => Some(UsageProblem::Rejected {
            status: answer.status,
        }),
        status => Some(UsageProblem::Failed {
            message: format!(
                "HTTP {status}{}",
                excerpt(&redact(&answer.body, secret))
                    .map(|text| format!(": {text}"))
                    .unwrap_or_default()
            ),
        }),
    }
}

/// The first 200 characters of a body worth showing (not HTML).
pub fn excerpt(body: &str) -> Option<String> {
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed.starts_with('<') {
        return None;
    }
    Some(trimmed.chars().take(200).collect())
}

/// `Retry-After` in seconds or as an HTTP date, from `now`; zero when absent
/// or past.
pub fn retry_after_secs(header: Option<&str>, now: chrono::DateTime<chrono::Utc>) -> u64 {
    let Some(header) = header.map(str::trim).filter(|value| !value.is_empty()) else {
        return 0;
    };
    if let Ok(seconds) = header.parse::<f64>() {
        return if seconds.is_finite() && seconds > 0.0 {
            seconds.ceil() as u64
        } else {
            0
        };
    }
    chrono::DateTime::parse_from_rfc2822(header)
        .map(|at| (at.with_timezone(&chrono::Utc) - now).num_seconds().max(0) as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_to_a_listed_host_on_the_default_port_passes() {
        let hosts = ["api.deepseek.com"];
        assert!(check_url("https://api.deepseek.com/user/balance", &hosts).is_ok());
        assert!(check_url("https://API.DeepSeek.com:443/user/balance", &hosts).is_ok());
        assert_eq!(
            check_url("http://api.deepseek.com/user/balance", &hosts).unwrap_err(),
            Refusal::NotHttps
        );
        assert_eq!(
            check_url("https://api.deepseek.com:8443/x", &hosts).unwrap_err(),
            Refusal::NonDefaultPort(8443)
        );
        assert!(matches!(
            check_url("https://evil.example/x", &hosts).unwrap_err(),
            Refusal::HostNotAllowed(_)
        ));
        assert!(matches!(
            check_url("https://api.deepseek.com.evil.example/x", &hosts).unwrap_err(),
            Refusal::HostNotAllowed(_)
        ));
        assert_eq!(
            check_url("https://user:pw@api.deepseek.com/x", &hosts).unwrap_err(),
            Refusal::Unparsable
        );
    }

    #[test]
    fn secrets_and_token_shapes_are_scrubbed() {
        let text =
            "failed for sk-abcdefghijkl with Bearer abc.def.ghijklmnop and eyJhbGciOi.payload.sig";
        let out = redact(text, "sk-abcdefghijkl");
        assert!(!out.contains("sk-abcdefghijkl"), "{out}");
        assert!(!out.contains("abc.def.ghijklmnop"), "{out}");
        assert!(!out.contains("eyJhbGciOi"), "{out}");
        assert!(out.contains("Bearer [redacted]"), "{out}");
    }

    #[test]
    fn retry_after_reads_seconds_and_dates() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-06T10:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(retry_after_secs(Some("120"), now), 120);
        assert_eq!(retry_after_secs(Some("0"), now), 0);
        assert_eq!(retry_after_secs(None, now), 0);
        assert_eq!(
            retry_after_secs(Some("Sun, 06 Dec 2026 10:05:00 GMT"), now),
            300
        );
        assert_eq!(retry_after_secs(Some("garbage"), now), 0);
    }

    #[test]
    fn statuses_map_to_problems() {
        let answer = |status: u16, body: &str| HttpAnswer {
            status,
            retry_after: None,
            body: body.to_string(),
        };
        assert_eq!(status_problem(&answer(200, "{}"), "k"), None);
        assert_eq!(
            status_problem(&answer(403, ""), "k"),
            Some(UsageProblem::Rejected { status: 403 })
        );
        assert_eq!(
            status_problem(&answer(500, "<html>oops</html>"), "k"),
            Some(UsageProblem::Failed {
                message: "HTTP 500".into()
            })
        );
    }
}
