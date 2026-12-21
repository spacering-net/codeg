//! SpaceRing's client API (`/api/client/v1/*`), as the mobile client calls
//! it (the wire protocol: `api/clients/README.md` and
//! `api/relay/README.md` in SpaceRing's repository).
//!
//! The rules:
//!
//! - **One origin.** Every address is the configured SpaceRing origin plus a
//!   path written here.
//! - **No redirect is followed, nothing is sent twice.** A request carries a
//!   code, a verifier or a token; a 3xx is a failure. reqwest's own retry
//!   is off. The code exchange in particular is never repeated: a code
//!   presented again revokes the connection it opened, so a lost answer
//!   means signing in again.
//! - **Bounded.** A deadline per request and at most [`MAX_ANSWER_BYTES`]
//!   of any answer. No cookies (reqwest keeps none), `Cache-Control:
//!   no-store` on every request.
//! - **Nothing believed unchecked.** The authorization page must be on the
//!   origin, a token or a ticket must look like one, and only a snake_case
//!   error code is read from a refusal: no other text of an answer goes
//!   into an error, a log line or the screen.

use std::time::Duration;

use reqwest::header::{ACCEPT, CACHE_CONTROL, CONTENT_TYPE};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::json;
use url::Url;

use super::{SrnError, CLIENT_ID, REDIRECT_URI, SCOPE};

/// The longest answer read. SpaceRing's answers are a few hundred bytes; the
/// region configuration is at most 64 KiB.
pub const MAX_ANSWER_BYTES: usize = 64 * 1024;
/// A whole request, from sending it to the last byte of the answer.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

const LOGIN_REQUESTS: &str = "/api/client/v1/login-requests";
const TOKEN: &str = "/api/client/v1/token";
const ME: &str = "/api/client/v1/me";
const LOGOUT: &str = "/api/client/v1/logout";
const RELAY_HOSTS: &str = "/api/client/v1/relay/hosts";
const PAIR_TICKET: &str = "/api/client/v1/relay/pair-ticket";
const RELAY_REGIONS: &str = "/api/client/v1/relay/regions";

/// The account a token belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrnUser {
    /// The SRN number.
    pub srn: u64,
    /// The display name, control characters taken out; may be empty.
    pub name: String,
}

/// A login request, as `POST /api/client/v1/login-requests` takes it.
#[derive(Debug)]
pub struct LoginRequest<'a> {
    pub state: &'a str,
    /// The S256 challenge of the flow's verifier.
    pub code_challenge: &'a str,
    pub installation_id: &'a str,
    /// `ios` or `android`.
    pub platform: &'a str,
    /// The phone's name, shown on SpaceRing's authorization page and in the
    /// account's list of connections.
    pub device_name: &'a str,
}

/// One computer of the account, as `relay/hosts` lists it (unchecked:
/// [`super::account::verify_hosts`]).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ListedHost {
    pub host_id: String,
    pub host_pk: String,
    pub name: String,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub noise_pk: Option<String>,
    #[serde(default)]
    pub noise_sig: Option<String>,
    #[serde(default)]
    pub last_seen_at: Option<String>,
}

/// SpaceRing's client API at one origin.
#[derive(Debug, Clone)]
pub struct SrnApi {
    origin: Url,
    http: reqwest::Client,
}

/// An answer, read.
struct Answer {
    status: StatusCode,
    /// The media type, lowercase, without parameters.
    content_type: String,
    body: Vec<u8>,
}

impl SrnApi {
    pub fn new(origin: Url, user_agent: &str) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(user_agent)
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .referer(false)
            .https_only(origin.scheme() == "https")
            // Phones have no proxy environment; a developer machine running
            // the tests often does, and it must not swallow loopback calls.
            .no_proxy()
            .build()
            .expect("a reqwest client with static settings builds");
        Self { origin, http }
    }

    pub fn origin(&self) -> &Url {
        &self.origin
    }

    /// `POST /api/client/v1/login-requests`: the authorization page to open.
    pub async fn create_login_request(&self, request: &LoginRequest<'_>) -> Result<Url, SrnError> {
        let body = json!({
            "client_id": CLIENT_ID,
            "redirect_uri": REDIRECT_URI,
            "response_type": "code",
            "scope": SCOPE,
            "state": request.state,
            "code_challenge": request.code_challenge,
            "code_challenge_method": "S256",
            "installation_id": request.installation_id,
            "platform": request.platform,
            "device_name": request.device_name,
        });
        let answer = self
            .call(Method::POST, LOGIN_REQUESTS, None, Some(&body))
            .await?;
        #[derive(Deserialize)]
        struct Wire {
            request_id: String,
            authorization_url: String,
        }
        let wire: Wire = success(answer, false)?;
        self.authorization_page(&wire.authorization_url, &wire.request_id)
            .ok_or_else(|| unexpected("the authorization page is not on SpaceRing"))
    }

    /// `POST /api/client/v1/token`: the access token and its account. Made
    /// once per code, never again.
    pub async fn exchange_code(
        &self,
        code: &str,
        verifier: &str,
    ) -> Result<(String, SrnUser), SrnError> {
        let body = json!({
            "grant_type": "authorization_code",
            "client_id": CLIENT_ID,
            "redirect_uri": REDIRECT_URI,
            "code": code,
            "code_verifier": verifier,
        });
        let answer = self.call(Method::POST, TOKEN, None, Some(&body)).await?;
        #[derive(Deserialize)]
        struct Wire {
            access_token: String,
            token_type: String,
            user: UserWire,
        }
        let wire: Wire = success(answer, false)?;
        if !wire.token_type.eq_ignore_ascii_case("bearer") {
            return Err(unexpected("the token is not a Bearer token"));
        }
        if !is_opaque_token(&wire.access_token) {
            return Err(unexpected("the token is not one"));
        }
        Ok((wire.access_token, wire.user.into_user()?))
    }

    /// `GET /api/client/v1/me`. A 401 is [`SrnError::SignedOut`].
    pub async fn me(&self, token: &str) -> Result<SrnUser, SrnError> {
        let answer = self.call(Method::GET, ME, Some(token), None).await?;
        #[derive(Deserialize)]
        struct Wire {
            user: UserWire,
        }
        let wire: Wire = success(answer, true)?;
        wire.user.into_user()
    }

    /// `POST /api/client/v1/logout`: ends the connection (idempotent).
    pub async fn logout(&self, token: &str) -> Result<(), SrnError> {
        let answer = self.call(Method::POST, LOGOUT, Some(token), None).await?;
        #[derive(Deserialize)]
        struct Wire {
            ok: bool,
        }
        let wire: Wire = success(answer, true)?;
        if wire.ok {
            Ok(())
        } else {
            Err(unexpected("the sign-out was not confirmed"))
        }
    }

    /// `GET /api/client/v1/relay/hosts`: the account's computers, unchecked.
    pub async fn relay_hosts(&self, token: &str) -> Result<Vec<ListedHost>, SrnError> {
        let answer = self
            .call(Method::GET, RELAY_HOSTS, Some(token), None)
            .await?;
        #[derive(Deserialize)]
        struct Wire {
            hosts: Vec<ListedHost>,
        }
        let wire: Wire = success(answer, true)?;
        Ok(wire.hosts)
    }

    /// `POST /api/client/v1/relay/pair-ticket`: a pairing ticket for
    /// `host_id`, bound to `device_pk` (b64u of the device's X25519 key).
    /// Good once, for five minutes.
    pub async fn pair_ticket(
        &self,
        token: &str,
        host_id: &str,
        device_pk: &str,
    ) -> Result<String, SrnError> {
        let body = json!({ "host_id": host_id, "device_pk": device_pk });
        let answer = self
            .call(Method::POST, PAIR_TICKET, Some(token), Some(&body))
            .await?;
        match (answer.status, error_code(&answer).as_deref()) {
            (StatusCode::NOT_FOUND, _) => return Err(SrnError::HostNotFound),
            (StatusCode::CONFLICT, Some("host_outdated")) => return Err(SrnError::HostOutdated),
            _ => {}
        }
        #[derive(Deserialize)]
        struct Wire {
            ticket: String,
        }
        let wire: Wire = success(answer, true)?;
        if !is_compact_jws(&wire.ticket) {
            return Err(unexpected("the ticket is not one"));
        }
        Ok(wire.ticket)
    }

    /// `GET /api/client/v1/relay/regions` (no credentials): the region
    /// configuration's JSON, unread (the caller validates it).
    pub async fn relay_regions(&self) -> Result<Vec<u8>, SrnError> {
        let answer = self.call(Method::GET, RELAY_REGIONS, None, None).await?;
        success_body(answer, false)
    }

    /// The authorization page SpaceRing named, if it is one the app opens:
    /// on the origin, no credentials, no query, and a fragment that is the
    /// request ID and nothing else.
    fn authorization_page(&self, raw: &str, request_id: &str) -> Option<Url> {
        let url = Url::parse(raw).ok()?;
        let fragment = format!("request_id={request_id}");
        let id_ok = (16..=256).contains(&request_id.len())
            && request_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        (id_ok
            && url.origin() == self.origin.origin()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment() == Some(fragment.as_str()))
        .then_some(url)
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        bearer: Option<&str>,
        body: Option<&serde_json::Value>,
    ) -> Result<Answer, SrnError> {
        let url = self
            .origin
            .join(path)
            .map_err(|_| unexpected("not an address on the origin"))?;
        let mut builder = self
            .http
            .request(method, url)
            .header(ACCEPT, "application/json")
            .header(CACHE_CONTROL, "no-store");
        if let Some(token) = bearer {
            // Marks the header sensitive: kept out of reqwest's own logs.
            builder = builder.bearer_auth(token);
        }
        if let Some(body) = body {
            builder = builder.json(body);
        }
        let mut response = builder
            .send()
            .await
            .map_err(|err| SrnError::Network(describe(&err)))?;
        let status = response.status();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(|value| value.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len() + chunk.len() > MAX_ANSWER_BYTES {
                        return Err(unexpected("the answer is too large"));
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(err) => return Err(SrnError::Network(describe(&err))),
            }
        }
        Ok(Answer {
            status,
            content_type,
            body,
        })
    }
}

fn unexpected(what: &str) -> SrnError {
    SrnError::Unexpected(what.to_string())
}

/// A reqwest error without the URL (it is ours, and long).
fn describe(err: &reqwest::Error) -> String {
    let kind = if err.is_timeout() {
        "timed out"
    } else if err.is_connect() {
        "could not connect"
    } else if err.is_redirect() {
        "redirected"
    } else {
        "request failed"
    };
    let mut text = kind.to_string();
    let mut source = std::error::Error::source(err);
    while let Some(inner) = source {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    text
}

/// The JSON body of a success, or why the answer is not one. `bearer`: the
/// request carried a token, which makes a 401 [`SrnError::SignedOut`].
fn success<T: serde::de::DeserializeOwned>(answer: Answer, bearer: bool) -> Result<T, SrnError> {
    let body = success_body(answer, bearer)?;
    // The parser's own message can quote the answer, which holds a token
    // for some of these requests: only a fixed description leaves here.
    serde_json::from_slice(&body).map_err(|_| unexpected("the answer is not the JSON expected"))
}

fn success_body(answer: Answer, bearer: bool) -> Result<Vec<u8>, SrnError> {
    let status = answer.status;
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err(SrnError::RateLimited);
    }
    if bearer && status == StatusCode::UNAUTHORIZED {
        return Err(SrnError::SignedOut);
    }
    // A connection without `relay:pair` cannot do anything here: signing in
    // again asks for it.
    if bearer
        && status == StatusCode::FORBIDDEN
        && error_code(&answer).as_deref() == Some("insufficient_scope")
    {
        return Err(SrnError::SignedOut);
    }
    if !status.is_success() {
        let code = error_code(&answer).unwrap_or_else(|| "no error code".to_string());
        return Err(SrnError::Unexpected(format!(
            "HTTP {} ({code})",
            status.as_u16()
        )));
    }
    if answer.content_type != "application/json" {
        return Err(unexpected("the answer is not JSON"));
    }
    Ok(answer.body)
}

/// `{ "error": "<snake_case>" }`, kept only when it is such a code.
fn error_code(answer: &Answer) -> Option<String> {
    if answer.content_type != "application/json" {
        return None;
    }
    #[derive(Deserialize)]
    struct Wire {
        error: String,
    }
    let wire: Wire = serde_json::from_slice(&answer.body).ok()?;
    let plain = (1..=64).contains(&wire.error.len())
        && wire
            .error
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'_');
    plain.then_some(wire.error)
}

/// An opaque value as SpaceRing makes them: URL-safe base64, of a sane
/// length.
fn is_opaque_token(value: &str) -> bool {
    (16..=512).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A compact JWS: three non-empty base64url parts joined by dots, of a sane
/// length. The relay and the computer check the rest.
fn is_compact_jws(token: &str) -> bool {
    let parts: Vec<&str> = token.split('.').collect();
    token.len() <= 8 * 1024
        && parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

/// `user` as the exchange and `/me` answer it. Unknown fields are ignored.
#[derive(Deserialize)]
struct UserWire {
    srn: u64,
    #[serde(default)]
    name: String,
}

impl UserWire {
    fn into_user(self) -> Result<SrnUser, SrnError> {
        if self.srn == 0 {
            return Err(unexpected("the SRN number is not one"));
        }
        Ok(SrnUser {
            srn: self.srn,
            name: clean_user_name(&self.name),
        })
    }
}

/// A display name as the launcher shows it: control characters out, runs
/// of white space made one space, trimmed, at most 64 characters.
fn clean_user_name(raw: &str) -> String {
    let words: Vec<&str> = raw
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect();
    words.join(" ").chars().take(64).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jws_and_tokens_are_recognised() {
        assert!(is_compact_jws("a.b.c"));
        assert!(!is_compact_jws("a.b"));
        assert!(!is_compact_jws("a..c"));
        assert!(!is_compact_jws("a.b.c d"));
        assert!(is_opaque_token(&"A".repeat(43)));
        assert!(!is_opaque_token("short"));
        assert!(!is_opaque_token(&format!("{}=", "A".repeat(43))));
    }

    #[test]
    fn user_names_are_shown_as_text() {
        assert_eq!(clean_user_name("  Ada\u{7}\n Lovelace "), "Ada Lovelace");
        assert_eq!(clean_user_name(""), "");
        assert_eq!(clean_user_name(&"x".repeat(100)).len(), 64);
    }
}
