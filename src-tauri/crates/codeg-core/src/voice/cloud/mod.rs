//! Recognition by an OpenAI-compatible `/audio/transcriptions`.
//!
//! What services take differs, and some refuse a request over one field they
//! do not know. So only the model and the audio always go; the language and
//! the terms go where the model is known to take them, and are left out of a
//! second try when the first is refused. The fields and that second try follow
//! orca's `openai-transcription-client.ts` (MIT).

use std::collections::HashSet;
use std::error::Error as _;
use std::time::Duration;

use futures::StreamExt;
use reqwest::multipart::{Form, Part};
use reqwest::{header, Client, Response};
use sea_orm::DatabaseConnection;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::types::{
    CloudSettings, CloudStatus, Transcript, VoiceError, VoiceErrorCode, SAMPLE_RATE,
};
use crate::acp::provider_models::{error_snippet, parse_http_url, scrub, with_path_suffix};
use crate::db::service::model_provider_service;
use crate::models::model_provider::{endpoint_url, ProviderProtocol};

const TRANSCRIPTIONS_PATH: &str = "/audio/transcriptions";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Of an answer; ten minutes of speech is some tens of KB.
const MAX_ANSWER_BYTES: usize = 4 * 1024 * 1024;
/// Of a refusal, for the log.
const MAX_REFUSAL_BYTES: usize = 64 * 1024;
const MAX_KEYWORDS: usize = 100;

const WAV_HEAD_LEN: usize = 44;
/// "Testing, one, two, three."
const TEST_WAV: &[u8] = include_bytes!("test.wav");

/// Where to send audio: a model provider's OpenAI address and key.
#[derive(Clone)]
pub struct CloudTarget {
    pub status: CloudStatus,
    /// Without a trailing slash; `/audio/transcriptions` goes after it.
    pub base_url: String,
    pub api_key: Option<String>,
}

/// The target the settings name. `NotConfigured` when the provider is gone,
/// has no OpenAI address, or no model is named.
pub async fn target(
    conn: &DatabaseConnection,
    settings: &CloudSettings,
) -> Result<CloudTarget, VoiceError> {
    let missing = |message: &str| VoiceError::new(VoiceErrorCode::NotConfigured, message);

    let model = settings.model.trim();
    if model.is_empty() {
        return Err(missing("no cloud transcription model is named"));
    }
    let id = settings
        .provider_id
        .ok_or_else(|| missing("no cloud provider is chosen"))?;
    let provider = model_provider_service::get_by_id(conn, id)
        .await
        .map_err(|e| VoiceError::new(VoiceErrorCode::Internal, e.to_string()))?
        .ok_or_else(|| missing("the cloud provider no longer exists"))?;
    let base = [
        ProviderProtocol::OpenaiChat,
        ProviderProtocol::OpenaiResponses,
    ]
    .into_iter()
    .filter_map(|protocol| endpoint_url(&provider, protocol))
    .find(|url| !url.trim().is_empty())
    .ok_or_else(|| missing("the cloud provider has no OpenAI address"))?;
    let base = parse_base(&base)
        .ok_or_else(|| missing("the cloud provider's OpenAI address is not an http(s) URL"))?;

    let key = provider.api_key.trim();
    Ok(CloudTarget {
        status: CloudStatus {
            provider_name: provider.name.clone(),
            host: host_of(&base),
            model: model.to_string(),
        },
        base_url: base.as_str().trim_end_matches('/').to_string(),
        api_key: (!key.is_empty()).then(|| key.to_string()),
    })
}

/// Recognize a whole recording. `terms`: words to prefer, sent only to models
/// that take them.
pub async fn transcribe(
    target: &CloudTarget,
    samples: &[i16],
    language: Option<&str>,
    terms: &[String],
    cancel: &CancellationToken,
) -> Result<Transcript, VoiceError> {
    let timeout = request_timeout(samples.len());
    tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            Err(VoiceError::new(VoiceErrorCode::Cancelled, "cancelled"))
        }
        result = recognize(target, samples, language, terms, timeout) => result,
    }
}

/// Recognize a short built-in recording ("Testing, one, two, three."), to try
/// the settings.
pub async fn test(target: &CloudTarget) -> Result<Transcript, VoiceError> {
    let samples = test_samples();
    transcribe(target, &samples, Some("en"), &[], &CancellationToken::new()).await
}

fn test_samples() -> Vec<i16> {
    TEST_WAV[WAV_HEAD_LEN..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect()
}

/// `timeout` is for each request: a second one uploads everything again.
async fn recognize(
    target: &CloudTarget,
    samples: &[i16],
    language: Option<&str>,
    terms: &[String],
    timeout: Duration,
) -> Result<Transcript, VoiceError> {
    let base = parse_base(&target.base_url).ok_or_else(|| {
        VoiceError::new(
            VoiceErrorCode::NotConfigured,
            "the cloud address is not an http(s) URL",
        )
    })?;
    let key = target.api_key.as_deref().unwrap_or_default();
    let client = http_client(&base).map_err(|e| request_error(key, e))?;
    let mut hints = hint_fields(&target.status.model, language, terms);
    let (mut url, mut fallback) = endpoints(&base);

    loop {
        let audio = Part::bytes(encode_wav(samples))
            .file_name("speech.wav")
            .mime_str("audio/wav")
            .map_err(|e| request_error(key, e))?;
        // Unencoded names: some servers do not read `name*=`. The file goes
        // last, since some ignore the fields after it.
        let mut form = Form::new()
            .percent_encode_noop()
            .text("model", target.status.model.clone());
        for (name, value) in &hints {
            form = form.text(*name, value.clone());
        }
        let mut request = client
            .post(url.clone())
            .timeout(timeout)
            .multipart(form.part("file", audio));
        if !key.is_empty() {
            request = request.bearer_auth(key);
        }

        let response = request.send().await.map_err(|e| request_error(key, e))?;
        let status = response.status().as_u16();
        let not_here = if response.status().is_success() {
            let body = read_body(response, MAX_ANSWER_BYTES)
                .await
                .map_err(|e| request_error(key, e))?;
            // Relays serve their website, with a 200, at paths they do not
            // know.
            if !is_web_page(&body) {
                return transcript(&body, language);
            }
            true
        } else {
            log_refusal(response, key).await;
            matches!(status, 404 | 405)
        };
        let elsewhere = if not_here { fallback.take() } else { None };
        if let Some(next) = elsewhere {
            url = next;
        } else if matches!(status, 400 | 422) && !hints.is_empty() {
            // Which field was wrong is not said in any common way.
            hints.clear();
        } else {
            return Err(refusal(status, not_here));
        }
    }
}

// ── the address ─────────────────────────────────────────────────────────────

/// A provider's address as the base the API paths go after. An address given
/// with one of those paths loses it.
fn parse_base(raw: &str) -> Option<Url> {
    let mut url = parse_http_url(raw).ok()?;
    let path = url.path().trim_end_matches('/');
    let path = [TRANSCRIPTIONS_PATH, "/chat/completions", "/responses"]
        .iter()
        .find_map(|suffix| path.strip_suffix(suffix))
        .unwrap_or(path)
        .to_string();
    url.set_path(&path);
    Some(url)
}

/// Where to post, and where to post instead when that is not there: under
/// `/v1`, for a base that names no version. The same places, in the same
/// order, as the model list is asked for (`acp::provider_models`).
fn endpoints(base: &Url) -> (Url, Option<Url>) {
    let last = base.path().trim_end_matches('/').rsplit('/').next();
    let versioned = last
        .and_then(|segment| segment.strip_prefix('v'))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()));
    let fallback =
        (!versioned).then(|| with_path_suffix(base, &format!("/v1{TRANSCRIPTIONS_PATH}")));
    (with_path_suffix(base, TRANSCRIPTIONS_PATH), fallback)
}

fn host_of(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    }
}

// ── the request ─────────────────────────────────────────────────────────────

/// A fresh client per recording, so the proxy settings codeg keeps in its own
/// environment apply as they are now. A service on this machine skips the
/// proxy, which would dial its own loopback.
fn http_client(base: &Url) -> reqwest::Result<Client> {
    let mut builder = Client::builder()
        // A redirect would take the audio and the key elsewhere.
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent(concat!("codeg/", env!("CARGO_PKG_VERSION")));
    let loopback = match base.host() {
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if loopback {
        builder = builder.no_proxy();
    }
    builder.build()
}

/// 30 seconds, and the time the upload takes at 1 Mbit/s.
fn request_timeout(samples: usize) -> Duration {
    let bits = (WAV_HEAD_LEN + samples * 2) as u64 * 8;
    Duration::from_secs(30) + Duration::from_millis(bits / 1000)
}

/// The fields a service may refuse. `gpt-transcribe` takes a list of languages
/// and words to expect; every other model takes one language, and learns the
/// terms by rewriting afterwards.
fn hint_fields(
    model: &str,
    language: Option<&str>,
    terms: &[String],
) -> Vec<(&'static str, String)> {
    let language = language.filter(|l| is_language_code(l));
    // A relay names it `openai/gpt-transcribe`.
    let name = model.rsplit('/').next().unwrap_or(model);
    if !name.starts_with("gpt-transcribe") {
        // Only `gpt-transcribe` is documented to know Cantonese by a code of
        // its own.
        let language = language.map(|l| if l == "yue" { "zh" } else { l });
        return language
            .map(|l| ("language", l.to_string()))
            .into_iter()
            .collect();
    }
    let mut fields: Vec<_> = language
        .map(|l| ("languages[]", l.to_string()))
        .into_iter()
        .collect();
    let mut seen = HashSet::new();
    fields.extend(
        terms
            .iter()
            .map(|term| term.trim())
            // One of these characters gets the whole request refused.
            .filter(|term| !term.is_empty() && !term.contains(['<', '>', '\r', '\n']))
            .filter(|term| seen.insert(*term))
            .take(MAX_KEYWORDS)
            .map(|term| ("keywords[]", term.to_string())),
    );
    fields
}

/// The codes the voice feature uses: ISO 639-1, and `yue`.
fn is_language_code(code: &str) -> bool {
    code == "yue" || (code.len() == 2 && code.bytes().all(|b| b.is_ascii_lowercase()))
}

/// 16-bit mono PCM in a WAV file.
fn encode_wav(samples: &[i16]) -> Vec<u8> {
    let rate = SAMPLE_RATE as u32;
    let data_len = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(WAV_HEAD_LEN + samples.len() * 2);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // channels
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes()); // bytes per second
    wav.extend_from_slice(&2u16.to_le_bytes()); // bytes per sample
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

// ── the answer ──────────────────────────────────────────────────────────────

/// Told by the body: some services label a bare text as `text/html`.
fn is_web_page(body: &[u8]) -> bool {
    let start = String::from_utf8_lossy(&body[..body.len().min(64)]).to_ascii_lowercase();
    let start = start.trim_start();
    start.starts_with("<!doctype") || start.starts_with("<html")
}

async fn read_body(response: Response, max: usize) -> reqwest::Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        body.extend_from_slice(&chunk?);
        if body.len() >= max {
            body.truncate(max);
            break;
        }
    }
    Ok(body)
}

fn transcript(body: &[u8], expected: Option<&str>) -> Result<Transcript, VoiceError> {
    let Some((text, heard)) = parse_answer(body) else {
        // The body is not logged: it may hold what was said.
        tracing::warn!(
            target: "codeg_lib::voice::cloud",
            bytes = body.len(),
            "the transcription answer has no text"
        );
        return Err(VoiceError::new(
            VoiceErrorCode::CloudRejected,
            "the cloud answered without a text",
        ));
    };
    Ok(Transcript {
        text,
        language: heard.or_else(|| expected.map(str::to_string)),
        cut_short: false,
    })
}

/// The text, and the language when it is named by its code. No format was
/// asked for, since some services refuse the field: most answer with JSON,
/// some with the bare text.
fn parse_answer(body: &[u8]) -> Option<(String, Option<String>)> {
    let body = String::from_utf8_lossy(body);
    let body = body.trim();
    let answer = match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(answer)) => answer,
        Ok(Value::String(text)) => return Some((text.trim().to_string(), None)),
        _ if body.starts_with('{') => return None,
        _ => return Some((body.to_string(), None)),
    };
    let text = answer.get("text")?.as_str()?.trim().to_string();
    // `gpt-transcribe`: `"languages": [{"code": "en"}]`.
    let language = answer
        .get("languages")
        .and_then(|list| list.get(0)?.get("code"))
        .or_else(|| answer.get("language"))
        .and_then(Value::as_str)
        // `whisper-1` spells it out, "english".
        .filter(|code| is_language_code(code))
        .map(str::to_string);
    Some((text, language))
}

// ── errors ──────────────────────────────────────────────────────────────────

fn refusal(status: u16, not_here: bool) -> VoiceError {
    let (code, what) = match status {
        _ if not_here => (
            VoiceErrorCode::CloudNotFound,
            "no such address or transcription model",
        ),
        401 => (VoiceErrorCode::Unauthorized, "the key was refused"),
        402 | 403 => (VoiceErrorCode::Forbidden, "out of quota, or not allowed"),
        413 => (VoiceErrorCode::AudioTooLarge, "the recording is too large"),
        429 => (VoiceErrorCode::RateLimited, "too many requests"),
        300..=399 => (
            VoiceErrorCode::CloudRejected,
            "the address redirects, and that is not followed",
        ),
        _ => (VoiceErrorCode::CloudRejected, "the request was refused"),
    };
    VoiceError::new(code, format!("cloud transcription: {what} (HTTP {status})"))
}

/// What the provider said goes to the log only: it is not worded for the user
/// and can repeat what was sent.
async fn log_refusal(response: Response, key: &str) {
    let status = response.status().as_u16();
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(|location| scrub(location, key));
    let body = read_body(response, MAX_REFUSAL_BYTES)
        .await
        .unwrap_or_default();
    tracing::warn!(
        target: "codeg_lib::voice::cloud",
        status,
        location,
        body = %error_snippet(key, &body),
        "cloud transcription refused"
    );
}

fn request_error(key: &str, e: reqwest::Error) -> VoiceError {
    // The URL may hold credentials.
    let e = e.without_url();
    let mut detail = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        detail = format!("{detail}: {cause}");
        source = cause.source();
    }
    tracing::warn!(
        target: "codeg_lib::voice::cloud",
        error = %scrub(&detail, key),
        "cloud transcription request failed"
    );
    if e.is_timeout() && !e.is_connect() {
        VoiceError::new(VoiceErrorCode::TimedOut, "the cloud did not answer in time")
    } else {
        VoiceError::new(VoiceErrorCode::Network, "could not reach the cloud")
    }
}

#[cfg(test)]
mod tests;
