//! The push gateway's one call the phone makes: `POST /v1/register` with
//! its push address, answered with the `handle` computers send to.
//!
//! - `200 {"handle":"h1.…"}`
//! - `400 {"error":"bad_token"}`: not an address the gateway takes.
//! - `429` (with `Retry-After`): too many registrations from here.

use serde::Deserialize;
use url::Url;

use super::{PushError, PushToken};

/// Handles start with this (the sealing format's version).
pub const HANDLE_PREFIX: &str = "h1.";
/// The longest handle a computer takes.
pub const MAX_HANDLE_LEN: usize = 1024;

#[derive(Deserialize)]
struct Registered {
    handle: String,
}

/// Registers `token` with the gateway at `gateway` (its base URL): the
/// handle for it.
pub async fn register(
    client: &reqwest::Client,
    gateway: &Url,
    token: &PushToken,
) -> Result<String, PushError> {
    let url = gateway
        .join("/v1/register")
        .map_err(|err| PushError::Gateway(err.to_string()))?;
    let res = client
        .post(url)
        .json(token)
        .send()
        .await
        .map_err(|err| PushError::Gateway(err.to_string()))?;
    match res.status().as_u16() {
        200 => {}
        400 => return Err(PushError::BadToken),
        429 => return Err(PushError::RateLimited),
        status => {
            return Err(PushError::Gateway(format!(
                "/v1/register answered {status}"
            )))
        }
    }
    let registered: Registered = res
        .json()
        .await
        .map_err(|err| PushError::Gateway(format!("/v1/register: {err}")))?;
    let handle = registered.handle;
    if !handle.starts_with(HANDLE_PREFIX) || handle.len() > MAX_HANDLE_LEN {
        return Err(PushError::Gateway("/v1/register: not a handle".into()));
    }
    Ok(handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::push::ApnsEnv;
    use axum::http::StatusCode;
    use axum::{routing::post, Json, Router};

    async fn gateway(router: Router) -> Url {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Url::parse(&format!("http://{addr}")).unwrap()
    }

    #[tokio::test]
    async fn registers_the_address_as_the_gateway_takes_it() {
        let router = Router::new().route(
            "/v1/register",
            post(|Json(body): Json<serde_json::Value>| async move {
                match body["token"].as_str() {
                    Some("aabb") if body["platform"] == "apns" && body["env"] == "sandbox" => {
                        Ok(Json(serde_json::json!({ "handle": "h1.sealed" })))
                    }
                    Some("busy") => Err((StatusCode::TOO_MANY_REQUESTS, "slow down")),
                    Some("odd") => Ok(Json(serde_json::json!({ "handle": "x" }))),
                    _ => Err((StatusCode::BAD_REQUEST, r#"{"error":"bad_token"}"#)),
                }
            }),
        );
        let base = gateway(router).await;
        let client = crate::direct::api_client();
        let apns = |token: &str| PushToken::Apns {
            env: ApnsEnv::Sandbox,
            token: token.into(),
        };
        assert_eq!(
            register(&client, &base, &apns("aabb")).await.unwrap(),
            "h1.sealed"
        );
        assert!(matches!(
            register(&client, &base, &apns("zz")).await,
            Err(PushError::BadToken)
        ));
        assert!(matches!(
            register(&client, &base, &apns("busy")).await,
            Err(PushError::RateLimited)
        ));
        assert!(matches!(
            register(&client, &base, &apns("odd")).await,
            Err(PushError::Gateway(_))
        ));
        let nowhere = Url::parse("http://127.0.0.1:9").unwrap();
        assert!(matches!(
            register(&client, &nowhere, &apns("aabb")).await,
            Err(PushError::Gateway(_))
        ));
    }
}
