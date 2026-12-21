//! GET requests the proxy makes to a computer itself, for a static file or
//! for the computer's `/mobile` document: with this phone's credentials only
//! (no cookies of the page), and asking for gzip, which the cache decodes
//! (the tunnel is slow; the files are text).

use std::pin::Pin;

use bytes::Bytes;
use codeg_relay_client::HttpRequest;
use futures_util::{Stream, TryStreamExt};
use http::header::{self, HeaderMap, HeaderValue};
use http::StatusCode;

use super::super::forward::downstream_headers;
use super::super::tunnel::{relay_error_code, response_headers};
use super::super::{BoxError, Clients, Target, Upstream};
use crate::direct::base_string;

pub(super) type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, BoxError>> + Send>>;

/// Everything needed to ask a computer for something.
#[derive(Clone)]
pub(crate) struct Fetcher {
    pub clients: Clients,
    pub target: Target,
    /// The listener's port: redirects and cookies are confined to it.
    pub port: u16,
}

pub(super) struct Fetched {
    pub status: StatusCode,
    /// As the WebView may get them (cookies renamed, site-wide headers
    /// dropped).
    pub headers: HeaderMap,
    pub body: ByteStream,
}

/// The computer could not be asked: the code the launcher shows.
#[derive(Debug)]
pub(super) struct FetchError {
    pub code: &'static str,
}

impl Fetcher {
    pub(super) async fn get(
        &self,
        path_and_query: &str,
        accept: &str,
    ) -> Result<Fetched, FetchError> {
        match &self.target.upstream {
            Upstream::Direct { base, token } => {
                let url = format!("{}{path_and_query}", base_string(base));
                let mut headers = HeaderMap::new();
                headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
                if let Ok(value) = HeaderValue::from_str(accept) {
                    headers.insert(header::ACCEPT, value);
                }
                if let Ok(value) = HeaderValue::from_str(&format!("Bearer {token}")) {
                    headers.insert(header::AUTHORIZATION, value);
                }
                let res = self
                    .clients
                    .http
                    .get(&url)
                    .headers(headers)
                    .send()
                    .await
                    .map_err(|err| {
                        tracing::warn!(
                            target: "codeg_mobile::proxy::cache",
                            "the computer did not answer: {err}"
                        );
                        FetchError {
                            code: "unreachable",
                        }
                    })?;
                let headers =
                    downstream_headers(res.headers(), &self.target.host_id, base, self.port);
                Ok(Fetched {
                    status: res.status(),
                    headers,
                    body: Box::pin(
                        res.bytes_stream()
                            .map_err(|err| -> BoxError { Box::new(err) }),
                    ),
                })
            }
            Upstream::Relay { connection } => {
                let failed = |err: codeg_relay_client::Error| {
                    tracing::warn!(
                        target: "codeg_mobile::proxy::cache",
                        "tunnel request failed: {err}"
                    );
                    FetchError {
                        code: relay_error_code(err.code()),
                    }
                };
                let tunnel = connection.tunnel().await.map_err(failed)?;
                let (path, query) = path_and_query
                    .split_once('?')
                    .unwrap_or((path_and_query, ""));
                let request = HttpRequest {
                    method: "GET".into(),
                    path: path.to_string(),
                    query: query.to_string(),
                    headers: vec![
                        ("accept-encoding".into(), "gzip".into()),
                        ("accept".into(), accept.to_string()),
                    ],
                };
                let res = tunnel.http(request, None).await.map_err(failed)?;
                Ok(Fetched {
                    status: StatusCode::from_u16(res.status).unwrap_or(StatusCode::BAD_GATEWAY),
                    headers: response_headers(&res.headers),
                    body: Box::pin(res.body.map_err(|err| -> BoxError { Box::new(err) })),
                })
            }
        }
    }
}
