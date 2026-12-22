//! Device and Host data connections: gate, resume, tickets, splicing,
//! close-code forwarding and per-Host limits.

use std::time::{Duration, Instant};

use codeg_relay_proto::{b64u_encode, close, token_hash, ConnKind, DeviceEntry, PairingSecret};
use futures_util::SinkExt;
use tokio_tungstenite::tungstenite::Message;

use crate::common::*;

#[tokio::test]
async fn pairing_splices_and_forwards_bytes_both_ways() {
    let relay = start(config()).await;
    let mut host = login(&relay).await;
    let secret = PairingSecret::generate();
    host.arm(&secret, unix_now() + 60).await;

    let mut device = device_pair(&relay, &host.host_id, &secret).await;
    let open = host.expect_conn_open().await;
    assert_eq!(open.kind, ConnKind::Pair);
    assert_eq!(open.tag, None);
    assert_eq!(open.conn_id.len(), 22);
    let mut data = open_data(&relay, &open.conn_id, &open.ticket).await;
    expect_accepted(&mut device, &open.conn_id).await;

    send_binary(&mut device, b"msg1".to_vec()).await;
    assert_eq!(recv_binary(&mut data).await, b"msg1");
    let big = vec![7u8; 65_535];
    send_binary(&mut data, big.clone()).await;
    assert_eq!(recv_binary(&mut device).await, big);

    // An application close code passes through to the other side.
    close_client(&mut data, close::PAIR_SUPERSEDED).await;
    expect_close(&mut device, close::PAIR_SUPERSEDED).await;
}

#[tokio::test]
async fn device_close_maps_to_1001_and_tells_the_host() {
    let relay = start(config()).await;
    let mut host = login(&relay).await;
    let (mut device, mut data, conn_id) = splice_pairing(&relay, &mut host).await;
    close_client(&mut device, 1000).await;
    expect_close(&mut data, close::GOING_AWAY).await;
    host.expect_conn_gone(&conn_id).await;
}

#[tokio::test]
async fn the_gate_is_single_use() {
    let relay = start(config()).await;
    let mut host = login(&relay).await;
    let secret = PairingSecret::generate();
    host.arm(&secret, unix_now() + 60).await;
    let _first = device_pair(&relay, &host.host_id, &secret).await;
    host.expect_conn_open().await;
    let mut second = device_pair(&relay, &host.host_id, &secret).await;
    expect_close(&mut second, close::BAD_CREDENTIAL).await;
}

#[tokio::test]
async fn wrong_expired_or_disarmed_gates_are_refused() {
    let mut config = config();
    // More failures than the per-IP pairing limit allows.
    config.tuning.gate_failures_per_minute_per_ip = 0;
    let relay = start(config).await;
    let mut host = login(&relay).await;
    let secret = PairingSecret::generate();

    // Nothing armed.
    let mut device = device_pair(&relay, &host.host_id, &secret).await;
    expect_close(&mut device, close::BAD_CREDENTIAL).await;

    // Another secret.
    host.arm(&secret, unix_now() + 60).await;
    let mut device = device_pair(&relay, &host.host_id, &PairingSecret::generate()).await;
    expect_close(&mut device, close::BAD_CREDENTIAL).await;

    // Expired.
    host.arm(&secret, unix_now() - 1).await;
    let mut device = device_pair(&relay, &host.host_id, &secret).await;
    expect_close(&mut device, close::BAD_CREDENTIAL).await;

    // Disarmed.
    host.arm(&secret, unix_now() + 60).await;
    send(&mut host.ws, &serde_json::json!({"t": "pair.disarm"})).await;
    host.sync().await;
    let mut device = device_pair(&relay, &host.host_id, &secret).await;
    expect_close(&mut device, close::BAD_CREDENTIAL).await;

    // A malformed gate is just a wrong gate.
    let mut device = connect(&relay, &format!("/v1/connect/{}", host.host_id)).await;
    send(
        &mut device,
        &serde_json::json!({"t": "pair", "v": 1, "gate": "not base64!"}),
    )
    .await;
    expect_close(&mut device, close::BAD_CREDENTIAL).await;
}

#[tokio::test]
async fn gate_failures_are_rate_limited_per_ip() {
    let mut config = config();
    config.tuning.gate_failures_per_minute_per_ip = 5;
    let relay = start(config).await;
    let mut host = login(&relay).await;
    let secret = PairingSecret::generate();
    host.arm(&secret, unix_now() + 60).await;
    for _ in 0..5 {
        let mut device = device_pair(&relay, &host.host_id, &PairingSecret::generate()).await;
        expect_close(&mut device, close::BAD_CREDENTIAL).await;
    }
    // Even the right gate is refused now, and it stays armed.
    let mut device = device_pair(&relay, &host.host_id, &secret).await;
    expect_close(&mut device, close::RATE_LIMITED).await;
    // Resume is not affected by pairing failures.
    let mut device = device_resume(&relay, &host.host_id, "unknown", &[1u8; 32]).await;
    expect_close(&mut device, close::REFUSED).await;
}

#[tokio::test]
async fn resume_checks_tag_and_token() {
    let relay = start(config()).await;
    let mut host = login(&relay).await;
    let token = [9u8; 32];
    let synced = host
        .sync_devices(
            4,
            vec![DeviceEntry {
                tag: "tag-a".into(),
                token_hash: token_hash(&token),
            }],
        )
        .await;
    assert!(
        matches!(
            synced,
            codeg_relay_proto::RelayToHost::DevicesSynced { rev: 4 }
        ),
        "{synced:?}"
    );

    let mut device = device_resume(&relay, &host.host_id, "tag-a", &token).await;
    let open = host.expect_conn_open().await;
    assert_eq!(open.kind, ConnKind::Resume);
    assert_eq!(open.tag.as_deref(), Some("tag-a"));
    let mut data = open_data(&relay, &open.conn_id, &open.ticket).await;
    expect_accepted(&mut device, &open.conn_id).await;
    send_binary(&mut data, vec![1, 2, 3]).await;
    assert_eq!(recv_binary(&mut device).await, [1, 2, 3]);

    let mut wrong_token = device_resume(&relay, &host.host_id, "tag-a", &[8u8; 32]).await;
    expect_close(&mut wrong_token, close::REFUSED).await;
    let mut unknown_tag = device_resume(&relay, &host.host_id, "tag-b", &token).await;
    expect_close(&mut unknown_tag, close::REFUSED).await;

    // A new list replaces the old one entirely.
    host.sync_devices(5, vec![]).await;
    let mut removed = device_resume(&relay, &host.host_id, "tag-a", &token).await;
    expect_close(&mut removed, close::REFUSED).await;
}

#[tokio::test]
async fn offline_or_invalid_hosts_get_4404() {
    let relay = start(config()).await;
    let secret = PairingSecret::generate();
    let mut device = device_pair(&relay, "aaaaaaaaaaaaaaaaaaaaaaaaaa", &secret).await;
    expect_close(&mut device, close::HOST_OFFLINE).await;
    let mut device = device_pair(&relay, "not-a-host-id", &secret).await;
    expect_close(&mut device, close::HOST_OFFLINE).await;
}

#[tokio::test]
async fn device_first_frame_rules() {
    let mut config = config();
    config.tuning.device_first_frame = Duration::from_millis(300);
    let relay = start(config).await;
    let host = login(&relay).await;
    let path = format!("/v1/connect/{}", host.host_id);

    let mut silent = connect(&relay, &path).await;
    expect_close(&mut silent, close::TIMEOUT).await;

    let mut garbage = connect(&relay, &path).await;
    send(&mut garbage, &serde_json::json!({"t": "hello"})).await;
    expect_close(&mut garbage, close::PROTOCOL).await;

    let mut binary = connect(&relay, &path).await;
    send_binary(&mut binary, vec![0; 8]).await;
    expect_close(&mut binary, close::PROTOCOL).await;

    let mut version = connect(&relay, &path).await;
    send(
        &mut version,
        &serde_json::json!({"t": "resume", "v": 2, "tag": "a", "token": b64u_encode([0u8; 32])}),
    )
    .await;
    expect_close(&mut version, close::PROTOCOL).await;
}

#[tokio::test]
async fn host_that_never_opens_data_times_out() {
    let mut config = config();
    config.tuning.ticket_ttl = Duration::from_millis(400);
    let relay = start(config).await;
    let mut host = login(&relay).await;
    let secret = PairingSecret::generate();
    host.arm(&secret, unix_now() + 60).await;
    let mut device = device_pair(&relay, &host.host_id, &secret).await;
    let open = host.expect_conn_open().await;
    expect_close(&mut device, close::TIMEOUT).await;
    host.expect_conn_gone(&open.conn_id).await;
    // The expired ticket is void.
    let mut data = open_data(&relay, &open.conn_id, &open.ticket).await;
    expect_close(&mut data, close::BAD_CREDENTIAL).await;
}

#[tokio::test]
async fn device_leaving_before_the_splice_tells_the_host() {
    let relay = start(config()).await;
    let mut host = login(&relay).await;
    let secret = PairingSecret::generate();
    host.arm(&secret, unix_now() + 60).await;
    let mut device = device_pair(&relay, &host.host_id, &secret).await;
    let open = host.expect_conn_open().await;
    close_client(&mut device, 1000).await;
    host.expect_conn_gone(&open.conn_id).await;
    let mut data = open_data(&relay, &open.conn_id, &open.ticket).await;
    expect_close(&mut data, close::BAD_CREDENTIAL).await;
}

#[tokio::test]
async fn tickets_are_single_use_and_bound() {
    let relay = start(config()).await;
    let mut host = login(&relay).await;

    // A wrong ticket, then a ticket for another connection.
    let secret = PairingSecret::generate();
    host.arm(&secret, unix_now() + 60).await;
    let mut device = device_pair(&relay, &host.host_id, &secret).await;
    let open = host.expect_conn_open().await;
    let mut wrong = open_data(&relay, &open.conn_id, &b64u_encode([0u8; 32])).await;
    expect_close(&mut wrong, close::BAD_CREDENTIAL).await;
    let mut elsewhere = open_data(&relay, "AAAAAAAAAAAAAAAAAAAAAA", &open.ticket).await;
    expect_close(&mut elsewhere, close::BAD_CREDENTIAL).await;
    let mut no_ticket = connect(&relay, &format!("/v1/host/data/{}", open.conn_id)).await;
    send(&mut no_ticket, &serde_json::json!({"t": "nope"})).await;
    expect_close(&mut no_ticket, close::PROTOCOL).await;

    // The right one still works (failed attempts do not burn it) …
    let _data = open_data(&relay, &open.conn_id, &open.ticket).await;
    expect_accepted(&mut device, &open.conn_id).await;
    // … once.
    let mut again = open_data(&relay, &open.conn_id, &open.ticket).await;
    expect_close(&mut again, close::BAD_CREDENTIAL).await;
}

#[tokio::test]
async fn tickets_die_with_the_control_connection() {
    let relay = start(config()).await;
    let mut host = login(&relay).await;
    let secret = PairingSecret::generate();
    host.arm(&secret, unix_now() + 60).await;
    let mut device = device_pair(&relay, &host.host_id, &secret).await;
    let open = host.expect_conn_open().await;

    let cred = access_key_cred(&relay);
    let _new = login_as(&relay, host.identity.clone(), cred).await;
    expect_close(&mut device, close::GOING_AWAY).await;
    let mut data = open_data(&relay, &open.conn_id, &open.ticket).await;
    expect_close(&mut data, close::BAD_CREDENTIAL).await;
}

#[tokio::test]
async fn concurrent_connections_are_limited() {
    let mut config = config();
    config.max_conns = 1;
    let relay = start(config).await;
    let mut host = login(&relay).await;
    let token = [3u8; 32];
    host.sync_devices(
        1,
        vec![DeviceEntry {
            tag: "t".into(),
            token_hash: token_hash(&token),
        }],
    )
    .await;
    let (_device, _data, _conn_id) = splice_pairing(&relay, &mut host).await;
    let mut over = device_resume(&relay, &host.host_id, "t", &token).await;
    expect_close(&mut over, close::OVER_LIMIT).await;

    // A pairing over the limit leaves the gate armed.
    let secret = PairingSecret::generate();
    host.arm(&secret, unix_now() + 60).await;
    let mut over = device_pair(&relay, &host.host_id, &secret).await;
    expect_close(&mut over, close::OVER_LIMIT).await;
}

#[tokio::test]
async fn a_host_s_last_words_reach_a_device_that_was_still_sending() {
    // Paced, so the order below is fixed: the Device's second frame is
    // written to the Host after 0.5 s, the Host's last frame is due at
    // 0.75 s.
    let mut config = config();
    config.max_bps = 20_000;
    let relay = start(config).await;
    let mut host = login(&relay).await;
    let (mut device, mut data, _conn_id) = splice_pairing(&relay, &mut host).await;
    send_binary(&mut device, vec![1u8; 20_000]).await;
    send_binary(&mut device, vec![2u8; 10_000]).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    // The Host says its last words and, once the relay has read them, drops
    // the socket with the Device's first frame unread, which resets the
    // connection: writing the second one fails while the last words are
    // still on their way. Without the wait the reset can come before the
    // relay reads, and Windows then throws away what had arrived.
    let last_words = vec![3u8; 5_000];
    data.feed(Message::binary(last_words.clone()))
        .await
        .expect("feed");
    close_client(&mut data, 1000).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(data);

    assert_eq!(recv_binary(&mut device).await, last_words);
    recv_close(&mut device).await;
}

#[tokio::test]
async fn text_after_the_splice_is_a_protocol_error() {
    let relay = start(config()).await;
    let mut host = login(&relay).await;
    let (mut device, mut data, conn_id) = splice_pairing(&relay, &mut host).await;
    send(&mut device, &serde_json::json!({"t": "pair"})).await;
    expect_close(&mut device, close::PROTOCOL).await;
    expect_close(&mut data, close::PROTOCOL).await;
    host.expect_conn_gone(&conn_id).await;
}

#[tokio::test]
async fn frames_over_one_noise_message_end_the_connection() {
    let relay = start(config()).await;
    let mut host = login(&relay).await;
    let (mut device, mut data, _conn_id) = splice_pairing(&relay, &mut host).await;
    send_binary(&mut device, vec![0u8; 65_536]).await;
    expect_close(&mut data, close::GOING_AWAY).await;
    expect_end(&mut device).await;
}

#[tokio::test]
async fn bandwidth_is_paced_per_host() {
    let mut config = config();
    config.max_bps = 20_000;
    let relay = start(config).await;
    let mut host = login(&relay).await;
    let (mut device, mut data, _conn_id) = splice_pairing(&relay, &mut host).await;
    let started = Instant::now();
    // The bucket holds one second (20 000 bytes); the next 20 000 take a
    // second more.
    for _ in 0..4 {
        send_binary(&mut device, vec![1u8; 10_000]).await;
    }
    for _ in 0..4 {
        assert_eq!(recv_binary(&mut data).await.len(), 10_000);
    }
    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "{:?}",
        started.elapsed()
    );
}
