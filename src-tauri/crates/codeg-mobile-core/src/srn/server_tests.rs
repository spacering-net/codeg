//! The SpaceRing client against a fake SpaceRing on 127.0.0.1: what the
//! requests say, what the answers are taken for, and what a 401 does.

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use codeg_relay_proto::{b64u_encode, HostIdentity, RegionRules};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use url::Url;

use super::account::{AuthOutcome, SrnAccount};
use super::store::TOKEN_KEY;
use super::{SrnConfig, SrnError};
use crate::secrets::{FileSecretStore, SecretStore};

const TOKEN: &str = "tok_0123456789abcdef0123456789abcdef0123456";
const CODE: &str = "code_0123456789abcdef0123456789abcdef01234";
const REQUEST_ID: &str = "req_0123456789abcdef0123456789abcdef012345";
const TICKET: &str = "eyJhbGciOiJFZERTQSJ9.eyJoaWQiOiJ4In0.c2lnbmF0dXJl";

#[derive(Default)]
struct Fake {
    /// Its own origin, which its authorization page is on.
    origin: String,
    /// Every request: its name and JSON body (`null` without one).
    requests: Vec<(String, Value)>,
    /// The token `me`, `logout` and `relay/*` take.
    valid_token: Option<String>,
    hosts: Value,
    /// `logout` answers 500.
    logout_fails: bool,
    /// `pair-ticket` answers 409 `host_outdated`.
    ticket_outdated: bool,
}

type Shared = Arc<Mutex<Fake>>;

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn authorized(fake: &Fake, headers: &HeaderMap) -> bool {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    fake.valid_token
        .as_deref()
        .is_some_and(|token| auth == format!("Bearer {token}"))
}

fn unauthorized() -> Response {
    reply(
        StatusCode::UNAUTHORIZED,
        json!({ "error": "invalid_token" }),
    )
}

fn user() -> Value {
    json!({ "srn": 10001, "name": "Ada\u{7} Lovelace", "image": null })
}

fn regions() -> Value {
    json!({
        "v": 1, "rev": 3,
        "regions": [
            {"id": "jp", "name": "Japan",
             "api": "https://spacering.net", "shellDomain": "jp.relay.codeg.app",
             "nodes": [{"id": "jp-1", "url": "https://jp-1.relay.codeg.app"}]},
            {"id": "kr", "name": "South Korea", "names": {"zh-CN": "韩国"},
             "api": "https://spacering.net", "shellDomain": "kr.relay.codeg.app",
             "nodes": [{"id": "kr-1", "url": "https://kr-1.relay.codeg.app"},
                       {"id": "kr-2", "url": "https://kr-2.relay.codeg.app"}]}
        ]
    })
}

async fn login_requests(State(fake): State<Shared>, Json(body): Json<Value>) -> Response {
    let mut fake = fake.lock().unwrap();
    fake.requests.push(("login-requests".into(), body));
    let page = format!("{}/authorize/#request_id={REQUEST_ID}", fake.origin);
    reply(
        StatusCode::OK,
        json!({
            "request_id": REQUEST_ID,
            "authorization_url": page,
            "expires_at": "2026-12-20T10:10:00.000Z",
        }),
    )
}

async fn token(State(fake): State<Shared>, Json(body): Json<Value>) -> Response {
    let mut fake = fake.lock().unwrap();
    fake.requests.push(("token".into(), body.clone()));
    if body["code"] != CODE {
        return reply(StatusCode::BAD_REQUEST, json!({ "error": "invalid_grant" }));
    }
    fake.valid_token = Some(TOKEN.into());
    reply(
        StatusCode::OK,
        json!({
            "access_token": TOKEN,
            "token_type": "Bearer",
            "scope": "profile:read relay:pair",
            "expires_at": "2027-01-19T10:00:00.000Z",
            "connection_id": "00000000-0000-4000-8000-000000000000",
            "user": user(),
        }),
    )
}

async fn me(State(fake): State<Shared>, headers: HeaderMap) -> Response {
    let mut fake = fake.lock().unwrap();
    fake.requests.push(("me".into(), Value::Null));
    if !authorized(&fake, &headers) {
        return unauthorized();
    }
    reply(
        StatusCode::OK,
        json!({ "scope": "profile:read relay:pair", "user": user() }),
    )
}

async fn logout(State(fake): State<Shared>, headers: HeaderMap) -> Response {
    let mut fake = fake.lock().unwrap();
    fake.requests.push(("logout".into(), Value::Null));
    if fake.logout_fails {
        return reply(StatusCode::INTERNAL_SERVER_ERROR, json!({}));
    }
    if !authorized(&fake, &headers) {
        return unauthorized();
    }
    fake.valid_token = None;
    reply(StatusCode::OK, json!({ "ok": true }))
}

async fn relay_hosts(State(fake): State<Shared>, headers: HeaderMap) -> Response {
    let mut fake = fake.lock().unwrap();
    fake.requests.push(("relay/hosts".into(), Value::Null));
    if !authorized(&fake, &headers) {
        return unauthorized();
    }
    reply(StatusCode::OK, json!({ "hosts": fake.hosts.clone() }))
}

async fn pair_ticket(
    State(fake): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut fake = fake.lock().unwrap();
    fake.requests.push(("relay/pair-ticket".into(), body));
    if !authorized(&fake, &headers) {
        return unauthorized();
    }
    if fake.ticket_outdated {
        return reply(StatusCode::CONFLICT, json!({ "error": "host_outdated" }));
    }
    reply(
        StatusCode::OK,
        json!({ "ticket": TICKET, "expires_at": "2026-12-20T10:05:00.000Z" }),
    )
}

async fn relay_regions(State(fake): State<Shared>, headers: HeaderMap) -> Response {
    let mut fake = fake.lock().unwrap();
    // No credentials of any kind.
    let carried = headers.contains_key("authorization").to_string();
    fake.requests.push(("relay/regions".into(), json!(carried)));
    reply(StatusCode::OK, regions())
}

async fn serve(fake: Shared) -> Url {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    fake.lock().unwrap().origin = origin.clone();
    let router = Router::new()
        .route("/api/client/v1/login-requests", post(login_requests))
        .route("/api/client/v1/token", post(token))
        .route("/api/client/v1/me", get(me))
        .route("/api/client/v1/logout", post(logout))
        .route("/api/client/v1/relay/hosts", get(relay_hosts))
        .route("/api/client/v1/relay/pair-ticket", post(pair_ticket))
        .route("/api/client/v1/relay/regions", get(relay_regions))
        .with_state(fake);
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Url::parse(&origin).unwrap()
}

struct Setup {
    fake: Shared,
    secrets: Arc<FileSecretStore>,
    account: SrnAccount,
    _dir: tempfile::TempDir,
}

async fn setup() -> Setup {
    let fake: Shared = Arc::default();
    let origin = serve(fake.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(FileSecretStore::new(dir.path().join("secrets.json")));
    let account = SrnAccount::new(
        SrnConfig {
            origin,
            rules: RegionRules::production(),
        },
        "CodegMobile/2.0.0 (iOS 18.2; iPhone17,3)",
        dir.path().join("srn.json"),
        secrets.clone(),
    );
    Setup {
        fake,
        secrets,
        account,
        _dir: dir,
    }
}

impl Setup {
    fn requests(&self, name: &str) -> Vec<Value> {
        self.fake
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, body)| body.clone())
            .collect()
    }

    fn signed_in(&self) {
        self.secrets.set(TOKEN_KEY, TOKEN).unwrap();
        self.fake.lock().unwrap().valid_token = Some(TOKEN.into());
    }

    fn token(&self) -> Option<String> {
        self.secrets.get(TOKEN_KEY).unwrap()
    }

    /// Signs in, the browser coming back with `fragment(state)`.
    async fn sign_in_with(
        &self,
        fragment: impl FnOnce(&str) -> String,
    ) -> Result<super::api::SrnUser, SrnError> {
        let fake = self.fake.clone();
        self.account
            .sign_in("ios", "Codeg iOS · iPhone 16", |page| async move {
                let state = {
                    let fake = fake.lock().unwrap();
                    assert_eq!(
                        page.as_str(),
                        format!("{}/authorize/#request_id={REQUEST_ID}", fake.origin)
                    );
                    let body = &fake.requests.last().unwrap().1;
                    body["state"].as_str().unwrap().to_string()
                };
                Ok(AuthOutcome::Callback(format!(
                    "https://codeg.app/srn/callback#{}",
                    fragment(&state)
                )))
            })
            .await
    }
}

fn challenge_of(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

// ─── Signing in and out ─────────────────────────────────────────────────

#[tokio::test]
async fn signing_in_names_the_mobile_client_and_keeps_the_token() {
    let s = setup().await;
    let user = s
        .sign_in_with(|state| format!("code={CODE}&state={state}"))
        .await
        .unwrap();
    assert_eq!(user.srn, 10001);
    assert_eq!(user.name, "Ada Lovelace");
    assert_eq!(s.token().as_deref(), Some(TOKEN));

    let login = &s.requests("login-requests")[0];
    assert_eq!(login["client_id"], "codeg-mobile");
    assert_eq!(login["redirect_uri"], "https://codeg.app/srn/callback");
    assert_eq!(login["response_type"], "code");
    assert_eq!(login["scope"], "profile:read relay:pair");
    assert_eq!(login["code_challenge_method"], "S256");
    assert_eq!(login["platform"], "ios");
    assert_eq!(login["device_name"], "Codeg iOS · iPhone 16");
    assert_eq!(login["state"].as_str().unwrap().len(), 43);
    let installation = login["installation_id"].as_str().unwrap();
    assert!(installation.len() >= 16);

    let exchange = &s.requests("token")[0];
    assert_eq!(exchange["grant_type"], "authorization_code");
    assert_eq!(exchange["client_id"], "codeg-mobile");
    assert_eq!(exchange["redirect_uri"], "https://codeg.app/srn/callback");
    assert_eq!(exchange["code"], CODE);
    // The verifier is the one the challenge was made from.
    let verifier = exchange["code_verifier"].as_str().unwrap();
    assert_eq!(login["code_challenge"], challenge_of(verifier));

    // The next sign-in: the same installation, a new state.
    let _ = s
        .account
        .sign_in("ios", "x", |_| async { Ok(AuthOutcome::Cancelled) })
        .await;
    let again = &s.requests("login-requests")[1];
    assert_eq!(again["installation_id"], installation);
    assert_ne!(again["state"], login["state"]);
}

#[tokio::test]
async fn an_answer_to_another_sign_in_is_never_exchanged() {
    let s = setup().await;
    let error = s
        .sign_in_with(|_| format!("code={CODE}&state=someone-elses-state"))
        .await
        .unwrap_err();
    assert!(matches!(error, SrnError::BadCallback(_)), "{error:?}");
    assert!(s.requests("token").is_empty());
    assert_eq!(s.token(), None);
}

#[tokio::test]
async fn a_declined_or_closed_sign_in_keeps_nothing() {
    let s = setup().await;
    let declined = s
        .sign_in_with(|state| format!("error=access_denied&state={state}"))
        .await
        .unwrap_err();
    assert_eq!(declined, SrnError::Denied);
    let closed = s
        .account
        .sign_in("ios", "x", |_| async { Ok(AuthOutcome::Cancelled) })
        .await
        .unwrap_err();
    assert_eq!(closed, SrnError::Cancelled);
    let refused = s
        .account
        .sign_in("android", "x", |_| async {
            Err(SrnError::LinksNotVerified)
        })
        .await
        .unwrap_err();
    assert_eq!(refused.code(), "srn_links_not_verified");
    assert!(s.requests("token").is_empty());
    assert_eq!(s.token(), None);
}

#[tokio::test]
async fn a_refused_exchange_is_not_tried_again() {
    let s = setup().await;
    let error = s
        .sign_in_with(|state| format!("code=another_code_0123456789abcdef&state={state}"))
        .await
        .unwrap_err();
    assert_eq!(error.code(), "srn_unexpected");
    assert_eq!(s.requests("token").len(), 1, "one exchange, never two");
    assert_eq!(s.token(), None);
}

#[tokio::test]
async fn a_401_anywhere_signs_the_phone_out() {
    let s = setup().await;
    s.signed_in();
    assert_eq!(s.account.user().await.unwrap().unwrap().srn, 10001);
    // Revoked on SpaceRing.
    s.fake.lock().unwrap().valid_token = None;
    assert_eq!(s.account.user().await.unwrap(), None);
    assert_eq!(s.token(), None, "the token is forgotten");

    s.signed_in();
    s.fake.lock().unwrap().valid_token = None;
    assert_eq!(
        s.account.computers().await.unwrap_err(),
        SrnError::SignedOut
    );
    assert_eq!(s.token(), None);
    assert_eq!(
        s.account.computers().await.unwrap_err(),
        SrnError::SignedOut,
        "without a token nothing is asked"
    );
}

#[tokio::test]
async fn signing_out_forgets_the_token_even_when_spacering_is_down() {
    let s = setup().await;
    s.signed_in();
    s.account.sign_out().await.unwrap();
    assert_eq!(s.requests("logout").len(), 1);
    assert_eq!(s.token(), None);
    assert!(s.fake.lock().unwrap().valid_token.is_none());

    s.signed_in();
    s.fake.lock().unwrap().logout_fails = true;
    s.account.sign_out().await.unwrap();
    assert_eq!(s.token(), None);
}

// ─── The account's computers ────────────────────────────────────────────

struct Listed {
    id: HostIdentity,
}

impl Listed {
    fn new() -> Self {
        Self {
            id: HostIdentity::generate().unwrap(),
        }
    }

    /// As a current Codeg registers itself.
    fn entry(&self, name: &str, region: Option<&str>) -> Value {
        let noise_pk = self.id.noise_pk();
        json!({
            "host_id": self.id.host_id(),
            "host_pk": b64u_encode(self.id.ed25519_pk()),
            "name": name,
            "region": region,
            "noise_pk": b64u_encode(noise_pk),
            "noise_sig": b64u_encode(self.id.sign_noise_binding(&noise_pk)),
            "last_seen_at": "2026-12-20T09:00:00.000Z",
        })
    }
}

#[tokio::test]
async fn only_computers_whose_signatures_check_out_are_listed() {
    let s = setup().await;
    s.signed_in();
    let good = Listed::new();
    let old = Listed::new();
    let forged = Listed::new();
    let swapped = Listed::new();
    let half = Listed::new();
    let other = Listed::new();
    let mut old_entry = old.entry("Old", None);
    old_entry["noise_pk"] = Value::Null;
    old_entry["noise_sig"] = Value::Null;
    old_entry["last_seen_at"] = Value::Null;
    // A Noise key signed by another identity.
    let mut forged_entry = forged.entry("Forged", Some("kr"));
    forged_entry["noise_sig"] = json!(b64u_encode(
        other.id.sign_noise_binding(&forged.id.noise_pk())
    ));
    // Another computer's identity under this hostId.
    let mut swapped_entry = swapped.entry("Swapped", Some("kr"));
    swapped_entry["host_pk"] = json!(b64u_encode(other.id.ed25519_pk()));
    let mut half_entry = half.entry("Half", Some("kr"));
    half_entry["noise_sig"] = Value::Null;
    let mut odd_region = good.entry("Studio\u{7}", Some("Not A Region!"));
    odd_region["region"] = json!("Not A Region!");
    s.fake.lock().unwrap().hosts = json!([
        good.entry("Studio", Some("kr")),
        old_entry,
        forged_entry,
        swapped_entry,
        half_entry,
        // The same computer twice: listed once.
        odd_region,
    ]);
    let hosts = s.account.computers().await.unwrap();
    let ids: Vec<&str> = hosts.iter().map(|h| h.host_id.as_str()).collect();
    assert_eq!(ids, [good.id.host_id(), old.id.host_id()]);
    assert_eq!(hosts[0].name, "Studio");
    assert_eq!(hosts[0].region.as_deref(), Some("kr"));
    assert_eq!(hosts[0].noise_pk, Some(good.id.noise_pk()));
    assert_eq!(hosts[0].last_seen_at, Some(1_797_757_200));
    assert!(!hosts[0].looks_offline(1_797_757_200 + 3600));
    assert!(hosts[0].looks_offline(1_797_757_200 + 8 * 3600));
    assert_eq!(hosts[1].noise_pk, None, "too old to pair with");
    assert!(hosts[1].looks_offline(0));
    // The region configuration came along, unauthenticated, and is kept.
    assert_eq!(s.requests("relay/regions"), [json!("false")]);
    assert_eq!(s.account.regions().unwrap().rev, 3);
}

#[tokio::test]
async fn each_pairing_attempt_gets_a_ticket_for_a_new_key_and_the_nodes_in_order() {
    let s = setup().await;
    s.signed_in();
    let good = Listed::new();
    let old = Listed::new();
    let mut old_entry = old.entry("Old", None);
    old_entry["noise_pk"] = Value::Null;
    old_entry["noise_sig"] = Value::Null;
    s.fake.lock().unwrap().hosts = json!([good.entry("Studio", Some("kr")), old_entry]);
    s.account.computers().await.unwrap();

    let host_id = good.id.host_id();
    let first = s.account.pairing_target(&host_id).await.unwrap();
    assert_eq!(first.ticket, TICKET);
    assert_eq!(first.host_noise_pk, good.id.noise_pk());
    assert_eq!(first.host_name, "Studio");
    assert_eq!(
        first.shell_origin.as_deref(),
        Some(format!("https://{host_id}.kr.relay.codeg.app").as_str())
    );
    // The computer's region first (in its own order), then the others.
    let ids: Vec<&str> = first.relays.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids.len(), 3);
    assert!(ids[..2].contains(&"srn-kr-1") && ids[..2].contains(&"srn-kr-2"));
    assert_eq!(ids[2], "srn-jp-1");
    let second = s.account.pairing_target(&host_id).await.unwrap();
    let asked = s.requests("relay/pair-ticket");
    assert_eq!(asked.len(), 2, "a ticket per attempt");
    assert_eq!(asked[0]["host_id"], host_id.as_str());
    assert_eq!(asked[0]["device_pk"], first.device_key.public_b64u());
    assert_eq!(asked[1]["device_pk"], second.device_key.public_b64u());
    assert_ne!(asked[0]["device_pk"], asked[1]["device_pk"]);

    // A computer too old is not asked a ticket for; an unknown one is not
    // in the account.
    let outdated = s.account.pairing_target(&old.id.host_id()).await;
    assert_eq!(outdated.unwrap_err(), SrnError::HostOutdated);
    let unknown = s.account.pairing_target(&Listed::new().id.host_id()).await;
    assert_eq!(unknown.unwrap_err(), SrnError::HostNotFound);
    assert_eq!(s.requests("relay/pair-ticket").len(), 2);

    // SpaceRing's own word on an outdated computer.
    s.fake.lock().unwrap().ticket_outdated = true;
    let refused = s.account.pairing_target(&host_id).await.unwrap_err();
    assert_eq!(refused.code(), "host_outdated");
}
