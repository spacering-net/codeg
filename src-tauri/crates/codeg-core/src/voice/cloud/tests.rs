use std::time::Instant;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use super::*;
use crate::db::service::model_provider_service::{create, create_single, ProviderFields};
use crate::db::test_helpers::fresh_in_memory_db;
use crate::models::model_provider::ProviderEndpoint;

const KEY: &str = "sk-very-secret";

fn target_at(base_url: &str, model: &str) -> CloudTarget {
    CloudTarget {
        status: CloudStatus {
            provider_name: "Test".into(),
            host: "127.0.0.1".into(),
            model: model.into(),
        },
        base_url: base_url.into(),
        api_key: Some(KEY.into()),
    }
}

fn words(list: &[&str]) -> Vec<String> {
    list.iter().map(|w| w.to_string()).collect()
}

fn http(status: &str, content_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn json(status: &str, body: &str) -> String {
    http(status, "application/json", body)
}

/// A whole request: its head, and as many bytes of body as that announces.
async fn read_request(sock: &mut TcpStream) -> Vec<u8> {
    let mut seen = Vec::new();
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let n = sock.read(&mut buf).await.unwrap();
        assert!(n > 0, "the request ended early");
        seen.extend_from_slice(&buf[..n]);
        let Some(end) = seen.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&seen[..end]).to_ascii_lowercase();
        let body_len: usize = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .expect("a content length")
            .trim()
            .parse()
            .unwrap();
        if seen.len() >= end + 4 + body_len {
            return seen;
        }
    }
}

/// Answers one connection after another, and hands back what each sent.
async fn serve(answers: Vec<String>) -> (String, JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = tokio::spawn(async move {
        let mut seen = Vec::new();
        for answer in answers {
            let (mut sock, _) = listener.accept().await.unwrap();
            seen.push(Request::parse(&read_request(&mut sock).await));
            sock.write_all(answer.as_bytes()).await.unwrap();
            let _ = sock.shutdown().await;
        }
        seen
    });
    (base, served)
}

/// Takes a request and never answers it.
async fn serve_silence() -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let served = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        read_request(&mut sock).await;
        std::future::pending::<()>().await;
    });
    (base, served)
}

struct Request {
    line: String,
    authorization: Option<String>,
    /// Names and values, the file's as its length.
    fields: Vec<(String, String)>,
    file: Vec<u8>,
}

impl Request {
    fn parse(raw: &[u8]) -> Self {
        let at = |bytes: &[u8], what: &[u8]| bytes.windows(what.len()).position(|w| w == what);
        let end = at(raw, b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&raw[..end]).into_owned();
        let header = |name: &str| {
            head.lines().find_map(|line| {
                let (n, v) = line.split_once(':')?;
                n.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
            })
        };
        let content_type = header("content-type").unwrap();
        let boundary = content_type.split_once("boundary=").unwrap().1;
        let open = format!("--{boundary}\r\n");
        let close = format!("\r\n--{boundary}");

        let mut fields = Vec::new();
        let mut file = Vec::new();
        let mut rest = &raw[end + 4..];
        while rest.starts_with(open.as_bytes()) {
            rest = &rest[open.len()..];
            let head_end = at(rest, b"\r\n\r\n").unwrap();
            let part_head = String::from_utf8_lossy(&rest[..head_end]).into_owned();
            rest = &rest[head_end + 4..];
            let value_end = at(rest, close.as_bytes()).unwrap();
            let value = &rest[..value_end];
            rest = &rest[value_end + 2..];

            let name = part_head.split("name=\"").nth(1).unwrap();
            let name = name.split('"').next().unwrap().to_string();
            if part_head.contains("filename=\"") {
                assert!(part_head.contains("filename=\"speech.wav\""), "{part_head}");
                assert!(part_head.contains("audio/wav"), "{part_head}");
                file = value.to_vec();
                fields.push((name, value.len().to_string()));
            } else {
                fields.push((name, String::from_utf8_lossy(value).into_owned()));
            }
        }
        Self {
            line: head.lines().next().unwrap().to_string(),
            authorization: header("authorization"),
            fields,
            file,
        }
    }

    fn fields(&self) -> Vec<(&str, &str)> {
        self.fields
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_str()))
            .collect()
    }
}

async fn run(
    target: &CloudTarget,
    language: Option<&str>,
    terms: &[&str],
) -> Result<Transcript, VoiceError> {
    transcribe(
        target,
        &[1, -2, 3],
        language,
        &words(terms),
        &CancellationToken::new(),
    )
    .await
}

// ── the address ─────────────────────────────────────────────────────────────

#[test]
fn an_address_is_completed_however_it_is_written() {
    let urls = |raw: &str| {
        let (first, fallback) = endpoints(&parse_base(raw).unwrap());
        (first.to_string(), fallback.map(|u| u.to_string()))
    };
    for raw in [
        "https://api.openai.com/v1",
        " https://api.openai.com/v1/ ",
        "https://api.openai.com/v1/audio/transcriptions",
        "https://api.openai.com/v1/audio/transcriptions/",
        "https://api.openai.com/v1/chat/completions",
        "https://api.openai.com/v1/responses",
    ] {
        assert_eq!(
            urls(raw),
            (
                "https://api.openai.com/v1/audio/transcriptions".to_string(),
                None
            ),
            "{raw}"
        );
    }
    assert_eq!(
        urls("https://relay.example"),
        (
            "https://relay.example/audio/transcriptions".to_string(),
            Some("https://relay.example/v1/audio/transcriptions".to_string())
        )
    );
    // The version may be any number, and the query stays.
    assert_eq!(
        urls("https://open.bigmodel.cn/api/paas/v4?x=1"),
        (
            "https://open.bigmodel.cn/api/paas/v4/audio/transcriptions?x=1".to_string(),
            None
        )
    );
    assert!(parse_base("ftp://h/v1").is_none());
    assert!(parse_base("h/v1").is_none());
}

#[tokio::test]
async fn a_target_is_a_providers_openai_address_and_key() {
    let db = fresh_in_memory_db().await;
    let provider = create(
        &db.conn,
        ProviderFields {
            name: "Relay".into(),
            api_key: format!(" {KEY} "),
            endpoints: vec![
                ProviderEndpoint {
                    protocol: ProviderProtocol::AnthropicMessages,
                    base_url: "https://relay.example/anthropic".into(),
                },
                ProviderEndpoint {
                    protocol: ProviderProtocol::OpenaiChat,
                    base_url: "https://user:pass@relay.example:8443/v1/".into(),
                },
            ],
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let settings = |id: i32, model: &str| CloudSettings {
        provider_id: Some(id),
        model: model.into(),
    };

    let found = target(&db.conn, &settings(provider.id, " whisper-1 "))
        .await
        .unwrap();
    assert_eq!(
        found.status,
        CloudStatus {
            provider_name: "Relay".into(),
            host: "relay.example:8443".into(),
            model: "whisper-1".into(),
        }
    );
    assert_eq!(found.base_url, "https://user:pass@relay.example:8443/v1");
    assert_eq!(found.api_key.as_deref(), Some(KEY));

    // Codex's format is OpenAI's too, and a local service needs no key.
    let local = create_single(
        &db.conn,
        "Local",
        ProviderProtocol::OpenaiResponses,
        "http://127.0.0.1:8000",
        "",
    )
    .await;
    let found = target(&db.conn, &settings(local.id, "whisper-1"))
        .await
        .unwrap();
    assert_eq!(found.base_url, "http://127.0.0.1:8000");
    assert_eq!(found.api_key, None);

    let claude = create_single(
        &db.conn,
        "Claude",
        ProviderProtocol::AnthropicMessages,
        "https://api.anthropic.com",
        KEY,
    )
    .await;
    let nothing_chosen = CloudSettings {
        provider_id: None,
        model: "whisper-1".into(),
    };
    for incomplete in [
        settings(provider.id, " "),
        settings(9999, "whisper-1"),
        settings(claude.id, "whisper-1"),
        nothing_chosen,
    ] {
        let error = target(&db.conn, &incomplete).await.err().unwrap();
        assert_eq!(error.code, VoiceErrorCode::NotConfigured, "{incomplete:?}");
    }
}

// ── the request ─────────────────────────────────────────────────────────────

#[test]
fn the_built_in_recording_is_what_encode_wav_writes() {
    let samples = test_samples();
    assert!((1..5).contains(&(samples.len() / SAMPLE_RATE)));
    assert!(encode_wav(&samples) == TEST_WAV);
}

#[test]
fn a_request_waits_for_the_upload() {
    assert_eq!(request_timeout(0).as_secs(), 30);
    // Ten minutes: 19.2 MB.
    assert_eq!(request_timeout(600 * SAMPLE_RATE).as_secs(), 30 + 153);
}

#[test]
fn each_model_gets_the_hints_it_takes() {
    let terms = words(&["Codeg", " pnpm ", "", "a<b", "a>b", "two\nlines", "Codeg"]);
    assert_eq!(
        hint_fields("gpt-transcribe", Some("yue"), &terms),
        [
            ("languages[]", "yue".to_string()),
            ("keywords[]", "Codeg".to_string()),
            ("keywords[]", "pnpm".to_string()),
        ]
    );
    assert_eq!(
        hint_fields("openai/gpt-transcribe-2026-08-01", None, &terms).len(),
        2
    );
    let many: Vec<String> = (0..150).map(|i| format!("w{i}")).collect();
    assert_eq!(
        hint_fields("gpt-transcribe", None, &many).len(),
        MAX_KEYWORDS
    );

    for model in ["whisper-1", "gpt-4o-mini-transcribe", "whisper-large-v3"] {
        assert_eq!(
            hint_fields(model, Some("en"), &terms),
            [("language", "en".to_string())]
        );
        assert_eq!(
            hint_fields(model, Some("yue"), &terms),
            [("language", "zh".to_string())]
        );
        assert!(hint_fields(model, None, &terms).is_empty());
        assert!(hint_fields(model, Some("auto"), &terms).is_empty());
    }
}

#[tokio::test]
async fn a_recording_goes_as_a_wav_file_after_the_fields() {
    let (base, served) = serve(vec![json("200 OK", r#"{"text":" Hello. "}"#)]).await;
    let target = target_at(&format!("{base}/v1"), "gpt-transcribe");
    let transcript = run(&target, Some("en"), &["Codeg"]).await.unwrap();
    assert_eq!(
        transcript,
        Transcript {
            text: "Hello.".into(),
            language: Some("en".into()),
            cut_short: false,
        }
    );

    let seen = &served.await.unwrap()[0];
    assert_eq!(seen.line, "POST /v1/audio/transcriptions HTTP/1.1");
    assert_eq!(seen.authorization, Some(format!("Bearer {KEY}")));
    assert_eq!(
        seen.fields(),
        [
            ("model", "gpt-transcribe"),
            ("languages[]", "en"),
            ("keywords[]", "Codeg"),
            ("file", "50"),
        ]
    );
    assert_eq!(seen.file, encode_wav(&[1, -2, 3]));
}

#[tokio::test]
async fn without_a_key_none_is_sent() {
    let (base, served) = serve(vec![json("200 OK", r#"{"text":"hi"}"#)]).await;
    let target = CloudTarget {
        api_key: None,
        ..target_at(&format!("{base}/v1"), "whisper-1")
    };
    run(&target, None, &[]).await.unwrap();
    assert_eq!(served.await.unwrap()[0].authorization, None);
}

#[tokio::test]
async fn the_test_sends_the_built_in_recording() {
    let (base, served) = serve(vec![json("200 OK", r#"{"text":"Testing"}"#)]).await;
    let target = target_at(&format!("{base}/v1"), "whisper-1");
    assert_eq!(test(&target).await.unwrap().text, "Testing");
    assert!(served.await.unwrap()[0].file == TEST_WAV);
}

// ── tries ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_bad_request_is_sent_once_more_without_the_hints() {
    let (base, served) = serve(vec![
        json("400 Bad Request", r#"{"error":"unknown field"}"#),
        json("200 OK", r#"{"text":"hi"}"#),
    ])
    .await;
    let target = target_at(&format!("{base}/v1"), "gpt-transcribe");
    let transcript = run(&target, Some("en"), &["Codeg"]).await.unwrap();
    assert_eq!(transcript.text, "hi");
    let seen = served.await.unwrap();
    assert_eq!(seen[0].fields().len(), 4);
    assert_eq!(
        seen[1].fields(),
        [("model", "gpt-transcribe"), ("file", "50")]
    );
}

#[tokio::test]
async fn a_bad_request_without_hints_is_final() {
    let bad = || json("400 Bad Request", r#"{"error":"too short"}"#);

    // Nothing to leave out: one request, and a second would fail to connect.
    let (base, served) = serve(vec![bad()]).await;
    let target = target_at(&format!("{base}/v1"), "whisper-1");
    let error = run(&target, None, &["Codeg"]).await.unwrap_err();
    assert_eq!(error.code, VoiceErrorCode::CloudRejected);
    assert_eq!(served.await.unwrap().len(), 1);

    // Left out, and still refused: no third request.
    let (base, served) = serve(vec![bad(), bad()]).await;
    let target = target_at(&format!("{base}/v1"), "whisper-1");
    let error = run(&target, Some("en"), &[]).await.unwrap_err();
    assert_eq!(error.code, VoiceErrorCode::CloudRejected);
    assert_eq!(served.await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_base_without_a_version_is_tried_under_v1_too() {
    for elsewhere in [
        json("404 Not Found", "{}"),
        // The website of a relay.
        http("200 OK", "text/html; charset=utf-8", "<!doctype html>"),
    ] {
        let (base, served) = serve(vec![elsewhere, json("200 OK", r#"{"text":"hi"}"#)]).await;
        let transcript = run(&target_at(&base, "whisper-1"), Some("en"), &[])
            .await
            .unwrap();
        assert_eq!(transcript.text, "hi");
        let seen = served.await.unwrap();
        assert_eq!(seen[0].line, "POST /audio/transcriptions HTTP/1.1");
        assert_eq!(seen[1].line, "POST /v1/audio/transcriptions HTTP/1.1");
        assert_eq!(seen[1].fields()[1], ("language", "en"));
    }
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    for status in ["302 Found", "307 Temporary Redirect"] {
        let (base, _served) = serve(vec![format!(
            "HTTP/1.1 {status}\r\nLocation: http://{}/{KEY}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            other.local_addr().unwrap()
        )])
        .await;
        let target = target_at(&format!("{base}/v1"), "whisper-1");
        let error = run(&target, None, &[]).await.unwrap_err();
        assert_eq!(error.code, VoiceErrorCode::CloudRejected);
        assert!(error.message.contains("redirect"), "{}", error.message);
        assert!(!error.message.contains(KEY), "{}", error.message);
    }
    let followed = tokio::time::timeout(Duration::from_millis(100), other.accept()).await;
    assert!(followed.is_err());
}

// ── failures ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn each_refusal_has_its_code_and_never_shows_the_key() {
    use VoiceErrorCode::*;
    for (status, code) in [
        ("401 Unauthorized", Unauthorized),
        ("402 Payment Required", Forbidden),
        ("403 Forbidden", Forbidden),
        ("404 Not Found", CloudNotFound),
        ("405 Method Not Allowed", CloudNotFound),
        ("413 Payload Too Large", AudioTooLarge),
        ("429 Too Many Requests", RateLimited),
        ("500 Internal Server Error", CloudRejected),
    ] {
        // Also as a proxy's web page, which is only taken for "not here" when
        // it comes with a 200.
        for body in [
            format!(r#"{{"error":{{"message":"bad key {KEY}"}}}}"#),
            format!("<html>bad key {KEY}</html>"),
        ] {
            let (base, _served) = serve(vec![http(status, "text/html", &body)]).await;
            let target = target_at(&format!("{base}/v1"), "whisper-1");
            let error = run(&target, None, &[]).await.unwrap_err();
            assert_eq!(error.code, code, "{status}");
            assert!(error.message.contains(&status[..3]), "{}", error.message);
            assert!(!error.message.contains(KEY), "{}", error.message);
        }
    }
}

#[tokio::test]
async fn a_service_that_is_not_there_is_a_network_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    drop(listener);
    let error = run(&target_at(&base, "whisper-1"), None, &[])
        .await
        .unwrap_err();
    assert_eq!(error.code, VoiceErrorCode::Network);
}

#[tokio::test]
async fn silence_times_out() {
    let (base, served) = serve_silence().await;
    let target = target_at(&base, "whisper-1");
    let error = recognize(&target, &[0; 16], None, &[], Duration::from_millis(300))
        .await
        .unwrap_err();
    assert_eq!(error.code, VoiceErrorCode::TimedOut);
    served.abort();
}

#[tokio::test]
async fn a_cancelled_recording_stops_waiting() {
    let (base, served) = serve_silence().await;
    let cancel = CancellationToken::new();
    let later = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        later.cancel();
    });
    let started = Instant::now();
    let error = transcribe(&target_at(&base, "whisper-1"), &[0; 16], None, &[], &cancel)
        .await
        .unwrap_err();
    assert_eq!(error.code, VoiceErrorCode::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(10));
    served.abort();
}

// ── answers ─────────────────────────────────────────────────────────────────

#[test]
fn reads_every_shape_an_answer_comes_in() {
    let read = |body: &str| parse_answer(body.as_bytes());
    let text = |text: &str| Some((text.to_string(), None));
    assert_eq!(read(r#"{"text":" hi ","usage":{}}"#), text("hi"));
    assert_eq!(
        read(r#"{"text":"hi","languages":[{"code":"yue"}]}"#),
        Some(("hi".to_string(), Some("yue".to_string())))
    );
    assert_eq!(
        read(r#"{"text":"hi","language":"en"}"#),
        Some(("hi".to_string(), Some("en".to_string())))
    );
    // `whisper-1`'s verbose answer, and a list without a sure language.
    assert_eq!(read(r#"{"text":"hi","language":"english"}"#), text("hi"));
    assert_eq!(read(r#"{"text":"hi","languages":[]}"#), text("hi"));
    // Bare text, also when it reads as JSON of another kind.
    assert_eq!(read("hello there\n"), text("hello there"));
    assert_eq!(read("42"), text("42"));
    assert_eq!(read(r#""hello""#), text("hello"));
    // Nothing was said.
    assert_eq!(read(r#"{"text":""}"#), text(""));

    assert_eq!(read(r#"{"error":"no such model"}"#), None);
    assert_eq!(read(r#"{"text":"cut o"#), None);
}

#[tokio::test]
async fn a_plain_text_answer_is_read() {
    // Flask labels a bare string `text/html`.
    for content_type in ["text/plain", "text/html; charset=utf-8"] {
        let (base, _served) = serve(vec![http("200 OK", content_type, "你好。\n")]).await;
        let target = target_at(&format!("{base}/v1"), "whisper-1");
        let transcript = run(&target, Some("yue"), &[]).await.unwrap();
        assert_eq!(transcript.text, "你好。");
        assert_eq!(transcript.language.as_deref(), Some("yue"));
    }
}

#[tokio::test]
async fn an_answer_without_a_text_is_an_error() {
    let (base, _served) = serve(vec![json("200 OK", r#"{"error":"nope"}"#)]).await;
    let target = target_at(&format!("{base}/v1"), "whisper-1");
    let error = run(&target, None, &[]).await.unwrap_err();
    assert_eq!(error.code, VoiceErrorCode::CloudRejected);
}
