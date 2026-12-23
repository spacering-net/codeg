//! The Device client against an in-process relay and a fake Host.

mod support;

use std::time::Duration;

use bytes::Bytes;
use codeg_relay_client::{
    begin_pairing, resume, resume_with, BodyStream, CloseReason, Credentials, DeviceKey, Error,
    HttpRequest, HttpResponse, PairOptions, RelayRoute, ResumeOptions, Timings, Tunnel, WsMessage,
};
use codeg_relay_proto::{reason, Ctrl, LinkRelay};
use futures_util::StreamExt;
use support::*;

fn get(path: &str, query: &str) -> HttpRequest {
    HttpRequest {
        method: "GET".into(),
        path: path.into(),
        query: query.into(),
        headers: vec![],
    }
}

fn post(path: &str) -> HttpRequest {
    HttpRequest {
        method: "POST".into(),
        path: path.into(),
        query: String::new(),
        headers: vec![("content-type".into(), "application/octet-stream".into())],
    }
}

async fn read_all(response: HttpResponse) -> Vec<u8> {
    let mut body = response.body;
    let mut out = Vec::new();
    while let Some(chunk) = within("a body chunk", body.next()).await {
        out.extend_from_slice(&chunk.expect("body chunk"));
    }
    out
}

fn body_of(bytes: Vec<u8>, chunk: usize) -> BodyStream {
    let chunks: Vec<Result<Bytes, std::io::Error>> = bytes
        .chunks(chunk)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    Box::pin(futures_util::stream::iter(chunks))
}

fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i % 251) as u8).collect()
}

fn options(timings: Timings) -> PairOptions {
    PairOptions {
        device_name: "Test Phone".into(),
        timings,
        ..PairOptions::default()
    }
}

/// Pairs through `link`, the person at the Host allowing it.
async fn pair_with(host: &mut FakeHost, link: &str, timings: Timings) -> (Credentials, Tunnel) {
    let pairing = within("the handshake", begin_pairing(link, options(timings)))
        .await
        .expect("pairing starts");
    let approval = host.approval().await;
    assert_eq!(approval.sas, pairing.sas, "both sides show the same code");
    assert_eq!(approval.device_name, "Test Phone");
    approval.allow();
    within("the approval", pairing.wait_approval())
        .await
        .expect("approved")
}

async fn paired(timings: Timings) -> (codeg_relay::LocalRelay, FakeHost, Credentials, Tunnel) {
    let relay = start_relay().await;
    let mut host = FakeHost::start(&[&relay]).await;
    let link = host.pairing_link().await;
    let (creds, tunnel) = pair_with(&mut host, &link, timings).await;
    (relay, host, creds, tunnel)
}

// ─── Pairing ────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pairing_is_approved_with_the_same_code_on_both_sides() {
    let relay = start_relay().await;
    let mut host = FakeHost::start(&[&relay]).await;
    let link = host.pairing_link().await;
    let pairing = begin_pairing(&link, options(Timings::default()))
        .await
        .expect("pairing starts");
    assert_eq!(pairing.host_id, host.host_id());
    assert_eq!(pairing.host_name, HOST_NAME);
    assert_eq!(pairing.sas.len(), 6);
    let approval = host.approval().await;
    assert_eq!(approval.sas, pairing.sas);
    approval.allow();
    let (creds, tunnel) = pairing.wait_approval().await.expect("approved");

    assert_eq!(creds.host_id, host.host_id());
    assert_eq!(creds.host_name, HOST_NAME);
    assert!(!creds.tag.is_empty());
    assert_eq!(
        creds.relays,
        vec![RelayRoute {
            id: "own-0".into(),
            url: relay.origin().to_string()
        }]
    );
    assert_eq!(creds.shell_origin.as_deref(), Some(relay.origin()));
    let debug = format!("{creds:?}");
    assert!(!debug.contains(&creds.token), "{debug}");
    // Credentials round-trip through serde.
    let stored = serde_json::to_string(&creds).expect("serialize");
    let back: Credentials = serde_json::from_str(&stored).expect("deserialize");
    assert_eq!(back, creds);

    let info = tunnel.host_info();
    assert_eq!(info.host_name, HOST_NAME);
    assert_eq!(info.host_version, HOST_VERSION);
    assert_eq!(info.build_id, BUILD_ID);
    assert_eq!(*tunnel.relays().borrow(), creds.relays);
    // `presence` right after `ready`.
    host.event(|e| matches!(e, HostEvent::Presence(true)).then_some(()))
        .await;

    let response = tunnel
        .http(get("/echo", ""), None)
        .await
        .expect("a response");
    assert_eq!(response.status, 200);

    tunnel.close();
    assert_eq!(tunnel.closed().await, CloseReason::Local);
    assert!(tunnel.is_closed());
    host.event(|e| matches!(e, HostEvent::Bye(r) if r == "shutdown").then_some(()))
        .await;
    tunnel.close();
    assert!(matches!(
        tunnel.http(get("/echo", ""), None).await,
        Err(Error::TunnelClosed(_))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pairing_can_use_a_key_made_beforehand() {
    let relay = start_relay().await;
    let mut host = FakeHost::start(&[&relay]).await;
    let link = host.pairing_link().await;
    let key = DeviceKey::generate();
    assert!(!format!("{key:?}").contains(&key.public_b64u()));
    let options = PairOptions {
        device_key: Some(key.clone()),
        ..options(Timings::default())
    };
    let pairing = within("the handshake", begin_pairing(&link, options))
        .await
        .expect("pairing starts");
    host.approval().await.allow();
    let (creds, _tunnel) = within("the approval", pairing.wait_approval())
        .await
        .expect("approved");
    let public = codeg_relay_proto::x25519_public_key(&creds.device_private_key).expect("key");
    assert_eq!(codeg_relay_proto::b64u_encode(public), key.public_b64u());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_denied_pairing_says_so() {
    let relay = start_relay().await;
    let mut host = FakeHost::start(&[&relay]).await;
    let link = host.pairing_link().await;
    let pairing = begin_pairing(&link, options(Timings::default()))
        .await
        .expect("pairing starts");
    host.approval().await.deny();
    let error = pairing.wait_approval().await.expect_err("denied");
    assert_eq!(
        error,
        Error::Denied {
            reason: reason::DENIED.into()
        }
    );
    assert_eq!(error.code(), "denied");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn credentials_from_pair_ok_survive_a_hang_up_before_ready() {
    let relay = start_relay().await;
    let mut host = FakeHost::start(&[&relay]).await;
    host.drop_before_ready();
    let link = host.pairing_link().await;
    // The Host stored the device with pair.ok: the credentials come back
    // with a closed tunnel, and resume with them.
    let (creds, tunnel) = pair_with(&mut host, &link, Timings::default()).await;
    within("the close", tunnel.closed()).await;
    let tunnel = within("the resume", resume(&creds)).await.expect("resumed");
    assert_eq!(tunnel.host_info().host_name, HOST_NAME);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_device_on_a_spent_secret_gets_pairing_used() {
    let relay_a = start_relay().await;
    let relay_b = start_relay().await;
    let mut host = FakeHost::start(&[&relay_a, &relay_b]).await;
    let (_, each) = host.pairing_links(unix_now() + 300).await;
    // The first device spends S on relay A.
    let first = begin_pairing(&each[0], options(Timings::default()))
        .await
        .expect("the first device pairs");
    let _approval = host.approval().await;
    // The second passes relay B's gate, but the Host refuses it with 4410.
    let error = begin_pairing(&each[1], options(Timings::default()))
        .await
        .expect_err("the secret is spent");
    assert_eq!(error, Error::PairingUsed);
    assert_eq!(error.code(), "pairing_used");
    drop(first);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bad_and_expired_links_fail_before_any_relay() {
    let relay = start_relay().await;
    let host = FakeHost::start(&[&relay]).await;
    let (expired, _) = host.pairing_links(unix_now() - 1).await;
    assert_eq!(
        begin_pairing(&expired, PairOptions::default())
            .await
            .unwrap_err(),
        Error::LinkExpired
    );
    let error = begin_pairing("https://example.com/#pair=@@", PairOptions::default())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "invalid_link");
    // A SpaceRing page origin names its Host: a link for another one is
    // refused.
    let link = host.pairing_link().await;
    let fragment = link.split_once('#').unwrap().1;
    let other = "abcdefghijklmnopqrstuvwxya";
    let error = begin_pairing(
        &format!("https://{other}.kr.relay.codeg.app/?hl=en#{fragment}"),
        PairOptions::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), "invalid_link");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gate_that_never_arrives_reads_as_an_expired_link() {
    let relay = start_relay().await;
    let host = FakeHost::start(&[&relay]).await;
    let link = host.pairing_link().await;
    // Another pairing secret replaces the armed gate: the link's gate is
    // refused with 4401 until the knocking gives up.
    let _newer = host.pairing_link().await;
    let timings = Timings {
        gate_retry_window: Duration::from_millis(800),
        gate_retry_pause: Duration::from_millis(100),
        ..Timings::default()
    };
    let error = begin_pairing(&link, options(timings)).await.unwrap_err();
    assert_eq!(error, Error::LinkExpired);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replaced_code_reads_as_expired_and_leaves_room_to_pair() {
    // The relay's own limit: 5 refused gates a minute per address.
    let relay = start_limited_relay().await;
    let host = FakeHost::start(&[&relay]).await;
    let stale = host.pairing_link().await;
    let fresh = host.pairing_link().await;
    // The default knocking, against a gate replaced for good (a QR code
    // scanned as it turned over).
    let error = begin_pairing(&stale, PairOptions::default())
        .await
        .unwrap_err();
    assert_eq!(error, Error::LinkExpired);
    // Scanning the new code right after still pairs from this address.
    let pairing = begin_pairing(&fresh, PairOptions::default())
        .await
        .expect("the fresh code is let in");
    assert!(!pairing.sas.is_empty());
}

// ─── HTTP ───────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bodies_larger_than_the_windows_flow_both_ways() {
    let (_relay, mut host, _creds, tunnel) = paired(Timings::default()).await;
    // 5 MiB is more than the connection window (4 MiB).
    let upload = pattern(5 * 1024 * 1024 + 123);
    let response = within(
        "the echo",
        tunnel.http(post("/echo"), Some(body_of(upload.clone(), 100_000))),
    )
    .await
    .expect("a response");
    assert_eq!(response.status, 200);
    assert!(response
        .headers
        .contains(&("x-len".to_string(), upload.len().to_string())));
    let echoed = read_all(response).await;
    assert_eq!(echoed.len(), upload.len());
    assert!(echoed == upload);

    // A download read slowly: the Host waits for credit.
    let n = 6 * 1024 * 1024;
    let response = tunnel
        .http(get("/big", &format!("?n={n}")), None)
        .await
        .expect("a response");
    let mut body = response.body;
    let mut got = Vec::new();
    let mut chunks = 0;
    while let Some(chunk) = within("a chunk", body.next()).await {
        got.extend_from_slice(&chunk.expect("chunk"));
        chunks += 1;
        if chunks % 32 == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    assert!(got == pattern(n));
    // Several at once share the connection window.
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let tunnel = tunnel.clone();
        tasks.push(tokio::spawn(async move {
            let body = pattern(2 * 1024 * 1024);
            let response = tunnel
                .http(post("/echo"), Some(body_of(body.clone(), 61_440)))
                .await
                .expect("a response");
            assert!(read_all(response).await == body);
        }));
    }
    for task in tasks {
        within("the parallel echoes", task).await.expect("task");
    }
    host.drain_events();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn headers_and_query_go_through_untouched() {
    let (_relay, _host, _creds, tunnel) = paired(Timings::default()).await;
    let mut request = get("/headers", "?a=1&b=2");
    request.headers = vec![
        ("accept-encoding".into(), "gzip".into()),
        ("x-codeg-test".into(), "yes".into()),
    ];
    let response = tunnel.http(request, None).await.expect("a response");
    // content-encoding is passed through: the caller decodes.
    assert!(response
        .headers
        .contains(&("content-encoding".to_string(), "gzip".to_string())));
    let doc: serde_json::Value = serde_json::from_slice(&read_all(response).await).unwrap();
    assert_eq!(doc["query"], "a=1&b=2");
    assert_eq!(doc["method"], "GET");
    assert_eq!(
        doc["headers"],
        serde_json::json!([["accept-encoding", "gzip"], ["x-codeg-test", "yes"]])
    );
    let missing = tunnel.http(get("/nothing", ""), None).await.unwrap();
    assert_eq!(missing.status, 404);
    assert!(read_all(missing).await.is_empty());
    assert_eq!(
        tunnel
            .http(get("relative", ""), None)
            .await
            .unwrap_err()
            .code(),
        "invalid_request"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_streaming_response_arrives_as_it_is_sent() {
    let (_relay, host, _creds, tunnel) = paired(Timings::default()).await;
    let response = tunnel
        .http(get("/stream", ""), None)
        .await
        .expect("a response");
    let mut body = response.body;
    let first = within("the first chunk", body.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&first[..], b"chunk-0");
    host.tunnel_cmd(TunnelCmd::Continue);
    let second = within("the second chunk", body.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&second[..], b"chunk-1");
    assert!(within("the end", body.next()).await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropping_a_request_or_its_body_resets_the_stream() {
    let (_relay, mut host, _creds, tunnel) = paired(Timings::default()).await;
    // Before the head.
    let pending = tunnel.http(get("/hang", ""), None);
    let waited = tokio::time::timeout(Duration::from_millis(300), pending).await;
    assert!(waited.is_err(), "the host never answers /hang");
    let hung = host
        .event(|e| match e {
            HostEvent::StreamOpened { id, path } if path == "/hang" => Some(*id),
            _ => None,
        })
        .await;
    host.event(|e| (*e == HostEvent::Reset(hung)).then_some(()))
        .await;

    // Mid-body.
    let response = tunnel
        .http(get("/big", "n=20000000"), None)
        .await
        .expect("a response");
    let mut body = response.body;
    within("a chunk", body.next()).await.unwrap().unwrap();
    drop(body);
    let big = host
        .event(|e| match e {
            HostEvent::StreamOpened { id, path } if path == "/big" => Some(*id),
            _ => None,
        })
        .await;
    host.event(|e| (*e == HostEvent::Reset(big)).then_some(()))
        .await;

    // The tunnel is fine afterwards.
    let response = tunnel.http(get("/big", "n=1000"), None).await.unwrap();
    assert_eq!(read_all(response).await, pattern(1000));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn more_than_128_requests_queue_for_a_stream_slot() {
    let (_relay, mut host, _creds, tunnel) = paired(Timings::default()).await;
    let total = 130;
    let mut tasks = Vec::new();
    for _ in 0..total {
        let tunnel = tunnel.clone();
        tasks.push(tokio::spawn(async move {
            let response = tunnel.http(get("/hold", ""), None).await.expect("held");
            assert_eq!(read_all(response).await, b"held");
        }));
    }
    for task in tasks {
        within("held requests", task).await.expect("task");
    }
    assert_eq!(host.streams_seen(), total);
    assert!(host.max_open() <= 128, "{}", host.max_open());
    assert_eq!(host.max_open(), 128);
    host.drain_events();
}

// ─── WebSockets ─────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn websockets_carry_text_binary_and_closes() {
    let (_relay, mut host, _creds, tunnel) = paired(Timings::default()).await;
    let mut socket = tunnel
        .websocket("/ws/events", "?x=1", vec!["codeg-events".into()])
        .await
        .expect("accepted");
    assert_eq!(socket.protocol.as_deref(), Some("codeg-events"));
    socket
        .sender
        .send(WsMessage::Text("hello".into()))
        .await
        .unwrap();
    assert_eq!(
        within("the echo", socket.receiver.recv()).await,
        Some(WsMessage::Text("hello".into()))
    );
    // A message larger than a stream window, both ways.
    let big = Bytes::from(pattern(1024 * 1024 + 7));
    socket
        .sender
        .send(WsMessage::Binary(big.clone()))
        .await
        .unwrap();
    assert_eq!(
        within("the binary echo", socket.receiver.recv()).await,
        Some(WsMessage::Binary(big))
    );
    socket
        .sender
        .send(WsMessage::Text(String::new()))
        .await
        .unwrap();
    assert_eq!(
        within("the empty echo", socket.receiver.recv()).await,
        Some(WsMessage::Text(String::new()))
    );
    // Closed here: the Host answers with the same code.
    socket
        .sender
        .send(WsMessage::Close {
            code: 1000,
            reason: "bye".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        within("the close", socket.receiver.recv()).await,
        Some(WsMessage::Close {
            code: 1000,
            reason: "bye".into()
        })
    );
    assert_eq!(socket.receiver.recv().await, None);
    host.event(|e| (*e == HostEvent::WsCloseReceived(1000)).then_some(()))
        .await;
    assert!(socket
        .sender
        .send(WsMessage::Text("late".into()))
        .await
        .is_err());

    // Closed by the Host: answered with the same code.
    let mut socket = tunnel
        .websocket("/ws/events", "", vec![])
        .await
        .expect("accepted");
    assert_eq!(socket.protocol, None);
    socket
        .sender
        .send(WsMessage::Text("close-me".into()))
        .await
        .unwrap();
    assert_eq!(
        within("the host's close", socket.receiver.recv()).await,
        Some(WsMessage::Close {
            code: 4000,
            reason: "done".into()
        })
    );
    assert_eq!(socket.receiver.recv().await, None);
    host.event(|e| (*e == HostEvent::WsCloseReceived(4000)).then_some(()))
        .await;

    // Dropping both halves closes with 1001.
    let socket = tunnel
        .websocket("/ws/events", "", vec![])
        .await
        .expect("accepted");
    drop(socket);
    host.event(|e| (*e == HostEvent::WsCloseReceived(1001)).then_some(()))
        .await;

    // Rejected.
    assert_eq!(
        tunnel
            .websocket("/ws/browser-tunnel", "", vec![])
            .await
            .unwrap_err(),
        Error::WsRejected { status: 403 }
    );
    assert_eq!(
        tunnel.websocket("/ws/other", "", vec![]).await.unwrap_err(),
        Error::WsRejected { status: 404 }
    );
    host.drain_events();
}

// ─── Liveness, resume, CTRL ─────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_tunnel_resumes_and_gets_the_relay_list() {
    let (relay, host, creds, tunnel) = paired(Timings::default()).await;
    host.tunnel_cmd(TunnelCmd::Close(4000));
    let reason = within("the drop", tunnel.closed()).await;
    assert!(matches!(reason, CloseReason::Network { .. }), "{reason:?}");
    assert!(matches!(
        tunnel.http(get("/echo", ""), None).await,
        Err(Error::TunnelClosed(_))
    ));

    // The Host pushes another list on resume.
    let pushed = vec![
        LinkRelay {
            id: "own-0".into(),
            url: relay.origin().to_string(),
        },
        LinkRelay {
            id: "srn-x".into(),
            url: "https://x.relay.codeg.app".into(),
        },
    ];
    host.set_advertised(pushed.clone());
    let tunnel = within("the resume", resume(&creds)).await.expect("resumed");
    assert_eq!(tunnel.host_info().host_name, HOST_NAME);
    let mut relays = tunnel.relays();
    within("relays.update", relays.wait_for(|list| list.len() == 2))
        .await
        .expect("relays");
    let expected: Vec<RelayRoute> = pushed.into_iter().map(RelayRoute::from).collect();
    assert_eq!(*tunnel.relays().borrow(), expected);
    let response = tunnel
        .http(post("/echo"), Some(body_of(b"again".to_vec(), 2)))
        .await
        .unwrap();
    assert_eq!(read_all(response).await, b"again");

    // A later relays.update.
    let later = vec![LinkRelay {
        id: "own-1".into(),
        url: "https://later.example".into(),
    }];
    host.tunnel_cmd(TunnelCmd::Ctrl(Ctrl::RelaysUpdate {
        relays: later.clone(),
    }));
    within("the second update", relays.wait_for(|list| list.len() == 1))
        .await
        .expect("relays");
    assert_eq!(relays.borrow()[0].id, "own-1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_device_is_revoked() {
    let (_relay, host, creds, tunnel) = paired(Timings::default()).await;
    // bye{revoked} on the live tunnel.
    host.tunnel_cmd(TunnelCmd::Ctrl(Ctrl::Bye {
        reason: reason::REVOKED.into(),
    }));
    host.tunnel_cmd(TunnelCmd::Close(1000));
    assert_eq!(
        within("the revocation", tunnel.closed()).await,
        CloseReason::Revoked {
            reason: reason::REVOKED.into()
        }
    );
    // The Host forgot the device but the relay still lets it through: the
    // Host's own auth.fail.
    host.forget_devices_locally();
    let error = resume(&creds).await.expect_err("revoked");
    assert_eq!(
        error,
        Error::Revoked {
            reason: reason::UNKNOWN_DEVICE.into()
        }
    );
    // The relay itself refuses the device (4403).
    host.remove_devices().await;
    let error = resume(&creds).await.expect_err("revoked");
    assert_eq!(error.code(), "revoked");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_offline_host_is_reported() {
    let (_relay, _host, mut creds, _tunnel) = paired(Timings::default()).await;
    // A relay without the Host's session answers 4404.
    let fresh = start_relay().await;
    creds.relays = vec![RelayRoute {
        id: "fresh".into(),
        url: fresh.origin().to_string(),
    }];
    let options = ResumeOptions {
        catalog: false,
        ..ResumeOptions::default()
    };
    assert_eq!(
        resume_with(&creds, options.clone()).await.unwrap_err(),
        Error::HostOffline
    );
    creds.relays = vec![RelayRoute {
        id: "nowhere".into(),
        url: "http://127.0.0.1:9".into(),
    }];
    assert_eq!(
        resume_with(&creds, options).await.unwrap_err().code(),
        "unreachable"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_host_trips_the_idle_limit() {
    let timings = Timings {
        visible_ping: Duration::from_millis(100),
        visible_idle: Duration::from_millis(600),
        ..Timings::default()
    };
    let (_relay, mut host, _creds, tunnel) = paired(timings).await;
    // Every PING is answered, so the tunnel stays up past the limit.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(!tunnel.is_closed());
    host.tunnel_cmd(TunnelCmd::Ping);
    host.event(|e| (*e == HostEvent::Pong).then_some(())).await;
    host.tunnel_cmd(TunnelCmd::Silence);
    assert_eq!(
        within("the idle close", tunnel.closed()).await,
        CloseReason::Idle
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unanswered_probe_closes_the_tunnel() {
    let timings = Timings {
        probe_timeout: Duration::from_millis(300),
        ..Timings::default()
    };
    let (_relay, mut host, _creds, tunnel) = paired(timings).await;
    tunnel.set_presence(false);
    host.event(|e| (*e == HostEvent::Presence(false)).then_some(()))
        .await;
    tunnel.set_presence(true);
    host.event(|e| (*e == HostEvent::Presence(true)).then_some(()))
        .await;
    // Answered.
    tunnel.ping_now();
    assert!(within("the answer", tunnel.answers()).await);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!tunnel.is_closed());
    // Not answered.
    host.tunnel_cmd(TunnelCmd::Silence);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!within("no answer", tunnel.answers()).await);
    assert_eq!(
        within("the probe", tunnel.closed()).await,
        CloseReason::Idle
    );
    // One asked after the end hears nothing either.
    assert!(!within("a closed tunnel", tunnel.answers()).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_directions_rekey() {
    let timings = Timings {
        rekey_after_bytes: 16 * 1024,
        ..Timings::default()
    };
    let (_relay, mut host, _creds, tunnel) = paired(timings).await;
    let upload = pattern(1024 * 1024);
    let response = tunnel
        .http(post("/echo"), Some(body_of(upload.clone(), 50_000)))
        .await
        .unwrap();
    assert!(read_all(response).await == upload);
    let rekeys = host
        .drain_events()
        .into_iter()
        .filter(|e| *e == HostEvent::Rekey)
        .count();
    assert!(rekeys >= 10, "{rekeys} rekeys");
    // The Host rekeys its own direction.
    host.tunnel_cmd(TunnelCmd::Rekey);
    let response = tunnel
        .http(post("/echo"), Some(body_of(upload.clone(), 50_000)))
        .await
        .unwrap();
    assert!(read_all(response).await == upload);
    assert!(!tunnel.is_closed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropping_the_last_tunnel_handle_closes_it() {
    let (_relay, mut host, _creds, tunnel) = paired(Timings::default()).await;
    let clone = tunnel.clone();
    drop(tunnel);
    assert!(!clone.is_closed());
    drop(clone);
    host.event(|e| matches!(e, HostEvent::Bye(r) if r == "shutdown").then_some(()))
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_blocked_too_long_closes_the_tunnel() {
    let timings = Timings {
        credit_stall: Duration::from_millis(400),
        ..Timings::default()
    };
    let (_relay, host, _creds, tunnel) = paired(timings).await;
    // The Host stops crediting (and reading): one stream window goes out,
    // then the upload waits.
    host.tunnel_cmd(TunnelCmd::Silence);
    let result = within(
        "the stalled upload",
        tunnel.http(post("/echo"), Some(body_of(pattern(1024 * 1024), 61_440))),
    )
    .await;
    assert_eq!(result.unwrap_err().code(), "tunnel_closed");
    assert_eq!(
        tunnel.closed().await,
        CloseReason::Network { code: Some(4408) }
    );
}
