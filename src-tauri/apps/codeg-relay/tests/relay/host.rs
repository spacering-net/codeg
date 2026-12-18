//! Host control connection: login, frames after `ready`, replacement and
//! lifecycle.

use std::time::Duration;

use codeg_relay_proto::{
    close, AccessKey, Credential, DeviceEntry, HostIdentity, Limits, RelayToHost,
};
use futures_util::SinkExt;
use tokio_tungstenite::tungstenite::Message;

use crate::common::*;

fn identity() -> HostIdentity {
    HostIdentity::generate().expect("identity")
}

#[tokio::test]
async fn login_gets_ready_with_default_limits() {
    let relay = start(config()).await;
    let host = login(&relay).await;
    match host.ready {
        RelayToHost::Ready {
            host_id,
            limits,
            features,
            expires_at,
        } => {
            assert_eq!(host_id, host.identity.host_id());
            assert_eq!(limits, Limits::ACCESS_KEY_DEFAULT);
            assert!(features.iter().any(|f| f == "access-key"));
            assert!(features.iter().any(|f| f == "shell"));
            assert!(features.iter().any(|f| f == "drain"));
            assert_eq!(expires_at, None);
        }
        other => panic!("expected ready, got {other:?}"),
    }
}

#[tokio::test]
async fn configured_limits_are_announced() {
    let mut config = config();
    config.max_devices = 3;
    config.max_conns = 2;
    config.max_bps = 1000;
    let relay = start(config).await;
    let host = login(&relay).await;
    match host.ready {
        RelayToHost::Ready { limits, .. } => assert_eq!(
            limits,
            Limits {
                hosts: 0,
                devices: 3,
                conns: 2,
                bps: 1000
            }
        ),
        other => panic!("expected ready, got {other:?}"),
    }
}

#[tokio::test]
async fn proof_signed_by_another_key_is_rejected() {
    let relay = start(config()).await;
    let origin = relay.origin().to_owned();
    let mut ws = start_login(
        &relay,
        &identity(),
        &identity(),
        &origin,
        access_key_cred(&relay),
    )
    .await;
    expect_error(&mut ws, "bad_signature", close::BAD_CREDENTIAL).await;
}

#[tokio::test]
async fn proof_for_another_origin_is_rejected() {
    let relay = start(config()).await;
    let id = identity();
    let mut ws = start_login(
        &relay,
        &id,
        &id,
        "https://relay.example.com",
        access_key_cred(&relay),
    )
    .await;
    expect_error(&mut ws, "bad_signature", close::BAD_CREDENTIAL).await;
}

#[tokio::test]
async fn wrong_or_malformed_access_key_is_rejected() {
    let relay = start(config()).await;
    let origin = relay.origin().to_owned();
    for key in [
        AccessKey::generate().as_str().to_owned(),
        "crk_nope".to_owned(),
    ] {
        let id = identity();
        let mut ws = start_login(&relay, &id, &id, &origin, Credential::AccessKey { key }).await;
        expect_error(&mut ws, "bad_key", close::BAD_CREDENTIAL).await;
    }
    let id = identity();
    let mut ws = start_login(
        &relay,
        &id,
        &id,
        &origin,
        Credential::Srn {
            token: "a.b.c".into(),
        },
    )
    .await;
    expect_error(&mut ws, "bad_key", close::BAD_CREDENTIAL).await;
}

#[tokio::test]
async fn hello_must_arrive_in_time() {
    let mut config = config();
    config.tuning.host_first_frame = Duration::from_millis(300);
    let relay = start(config).await;
    let mut ws = connect(&relay, "/v1/host").await;
    expect_close(&mut ws, close::TIMEOUT).await;
}

#[tokio::test]
async fn bad_hello_is_a_protocol_error() {
    let relay = start(config()).await;
    let id = identity();
    let mut ws = connect(&relay, "/v1/host").await;
    send(
        &mut ws,
        &serde_json::json!({"t": "hello", "v": 2, "hostPk": codeg_relay_proto::b64u_encode(id.ed25519_pk()), "caps": []}),
    )
    .await;
    expect_error(&mut ws, "protocol", close::PROTOCOL).await;

    let mut ws = connect(&relay, "/v1/host").await;
    send(&mut ws, &serde_json::json!({"t": "pair.disarm"})).await;
    expect_error(&mut ws, "protocol", close::PROTOCOL).await;
}

#[tokio::test]
async fn unknown_frame_after_ready_closes_4400() {
    let relay = start(config()).await;
    let mut host = login(&relay).await;
    send(&mut host.ws, &serde_json::json!({"t": "nope"})).await;
    expect_error(&mut host.ws, "protocol", close::PROTOCOL).await;
}

#[tokio::test]
async fn binary_on_control_closes_4400() {
    let relay = start(config()).await;
    let mut host = login(&relay).await;
    send_binary(&mut host.ws, vec![1, 2, 3]).await;
    expect_error(&mut host.ws, "protocol", close::PROTOCOL).await;
}

#[tokio::test]
async fn oversized_control_frame_closes_4400() {
    let relay = start(config()).await;
    let mut host = login(&relay).await;
    let padding = "x".repeat(17 * 1024);
    send(
        &mut host.ws,
        &serde_json::json!({"t": "ping", "n": 1, "pad": padding}),
    )
    .await;
    expect_error(&mut host.ws, "protocol", close::PROTOCOL).await;
}

#[tokio::test]
async fn ping_gets_pong_and_relay_pings() {
    let mut config = config();
    config.tuning.control_ping_interval = Duration::from_millis(200);
    let relay = start(config).await;
    let mut host = login(&relay).await;
    host.sync().await;
    let value = recv_value(&mut host.ws).await;
    assert_eq!(value["t"], "ping", "{value}");
    assert!(value["n"].as_u64().is_some_and(|n| n >= 1), "{value}");
}

#[tokio::test]
async fn silent_control_connection_times_out() {
    let mut config = config();
    config.tuning.control_idle_timeout = Duration::from_millis(400);
    let relay = start(config).await;
    let mut host = login(&relay).await;
    expect_close(&mut host.ws, close::TIMEOUT).await;
}

#[tokio::test]
async fn device_list_over_the_limit_is_rejected() {
    let mut config = config();
    config.max_devices = 2;
    let relay = start(config).await;
    let mut host = login(&relay).await;
    let entry = |n: u8| DeviceEntry {
        tag: format!("tag{n}"),
        token_hash: codeg_relay_proto::token_hash(&[n; 32]),
    };
    match host
        .sync_devices(1, vec![entry(1), entry(2), entry(3)])
        .await
    {
        RelayToHost::DevicesRejected { rev, code, max } => {
            assert_eq!((rev, code.as_str(), max), (1, "device_limit", 2));
        }
        other => panic!("expected devices.rejected, got {other:?}"),
    }
    match host.sync_devices(2, vec![entry(1), entry(2)]).await {
        RelayToHost::DevicesSynced { rev } => assert_eq!(rev, 2),
        other => panic!("expected devices.synced, got {other:?}"),
    }
}

#[tokio::test]
async fn malformed_device_list_closes_4400() {
    let relay = start(config()).await;
    let mut host = login(&relay).await;
    send(
        &mut host.ws,
        &serde_json::json!({"t": "devices.sync", "rev": 1, "devices": [{"tag": "a", "tokenHash": "short"}]}),
    )
    .await;
    expect_error(&mut host.ws, "protocol", close::PROTOCOL).await;
}

#[tokio::test]
async fn auth_refresh_needs_an_srn_login() {
    let relay = start(config()).await;
    let mut host = login(&relay).await;
    send(
        &mut host.ws,
        &serde_json::json!({"t": "auth.refresh", "token": "a.b.c"}),
    )
    .await;
    expect_error(&mut host.ws, "protocol", close::PROTOCOL).await;
}

#[tokio::test]
async fn replacement_closes_the_old_control_and_its_connections() {
    let relay = start(config()).await;
    let mut old = login(&relay).await;
    let (mut device, mut data, _conn_id) = splice_pairing(&relay, &mut old).await;

    let cred = access_key_cred(&relay);
    let mut new = login_as(&relay, old.identity.clone(), cred).await;
    assert_eq!(new.host_id, old.host_id);

    expect_error(&mut old.ws, "replaced", close::REPLACED).await;
    expect_close(&mut device, close::GOING_AWAY).await;
    expect_close(&mut data, close::GOING_AWAY).await;

    // The new connection works and the old gate is gone with the old session.
    new.sync().await;
}

#[tokio::test]
async fn pings_keep_the_control_connection_alive() {
    let mut config = config();
    config.tuning.control_idle_timeout = Duration::from_millis(600);
    let relay = start(config).await;
    let mut host = login(&relay).await;
    // A ping well inside the idle timeout, many times over: never treated
    // as abuse, and every one is answered.
    for _ in 0..6 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        host.sync().await;
    }
    // Silence ends it.
    expect_close(&mut host.ws, close::TIMEOUT).await;
}

#[tokio::test]
async fn devices_wait_for_the_first_device_list() {
    let relay = start(config()).await;
    let cred = access_key_cred(&relay);
    let mut host = login_unsynced(&relay, identity(), cred, None).await;
    let secret = codeg_relay_proto::PairingSecret::generate();
    host.arm(&secret, unix_now() + 60).await;
    let token = [6u8; 32];

    // Before the first `devices.sync` nobody is refused for good.
    let mut resume = device_resume(&relay, &host.host_id, "tag", &token).await;
    expect_close(&mut resume, close::HOST_OFFLINE).await;
    let mut pair = device_pair(&relay, &host.host_id, &secret).await;
    expect_close(&mut pair, close::HOST_OFFLINE).await;

    // An empty list is still a list: unknown devices are refused now.
    host.first_sync().await;
    let mut resume = device_resume(&relay, &host.host_id, "tag", &token).await;
    expect_close(&mut resume, close::REFUSED).await;
    // The gate was not used up by the early attempt.
    let _pair = device_pair(&relay, &host.host_id, &secret).await;
    host.expect_conn_open().await;
}

/// Without a continuation key there is no grace period: nobody could take
/// the connections over.
#[tokio::test]
async fn host_close_ends_its_device_connections() {
    let relay = start(config()).await;
    let mut host = login(&relay).await;
    let (mut device, mut data, _conn_id) = splice_pairing(&relay, &mut host).await;
    host.ws
        .send(Message::Close(None))
        .await
        .expect("close control");
    expect_close(&mut device, close::GOING_AWAY).await;
    expect_close(&mut data, close::GOING_AWAY).await;
    // The Host is offline now.
    let secret = codeg_relay_proto::PairingSecret::generate();
    let mut late = device_pair(&relay, &host.host_id, &secret).await;
    expect_close(&mut late, close::HOST_OFFLINE).await;
}

#[tokio::test]
async fn rotated_key_disconnects_hosts_and_stops_working() {
    let dir = tempfile::tempdir().expect("tempdir");
    let link = codeg_relay::rotate_access_key(dir.path(), Some("https://relay.example.com"))
        .expect("first key");
    let (_, first_key) = AccessKey::parse_relay_link(&link).expect("link");

    let mut config = config();
    config.data_dir = Some(dir.path().to_owned());
    config.tuning.key_file_poll = Duration::from_millis(100);
    let relay = start(config).await;
    assert_eq!(relay.access_key(), None, "existing key is not known");

    let first = Credential::AccessKey {
        key: first_key.as_str().to_owned(),
    };
    let mut host = login_as(&relay, identity(), first.clone()).await;

    let link = codeg_relay::rotate_access_key(dir.path(), None).expect("rotate");
    assert!(link.starts_with("http://127.0.0.1:"), "{link}");
    let (_, second_key) = AccessKey::parse_relay_link(&link).expect("link");
    expect_error(&mut host.ws, "bad_key", close::BAD_CREDENTIAL).await;

    let origin = relay.origin().to_owned();
    let id = identity();
    let mut ws = start_login(&relay, &id, &id, &origin, first).await;
    expect_error(&mut ws, "bad_key", close::BAD_CREDENTIAL).await;
    let second = Credential::AccessKey {
        key: second_key.as_str().to_owned(),
    };
    login_as(&relay, identity(), second).await;
}

#[tokio::test]
async fn first_start_with_a_data_dir_creates_the_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = config();
    config.data_dir = Some(dir.path().to_owned());
    let relay = start(config).await;
    assert!(relay.access_key().is_some());
    assert!(dir.path().join(codeg_relay::KEY_FILE_NAME).exists());
    login(&relay).await;
}
