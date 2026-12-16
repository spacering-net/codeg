//! Grace period after a control connection ends unexpectedly: spliced
//! connections stay for a login of the same link (same continuation key),
//! which adopts them; anything else closes them.

use std::time::{Duration, Instant};

use codeg_relay::LocalRelay;
use codeg_relay_proto::{close, token_hash, AccessKey, Credential, DeviceEntry, HostIdentity};
use futures_util::SinkExt;
use tokio_tungstenite::tungstenite::Message;

use crate::common::*;

fn identity() -> HostIdentity {
    HostIdentity::generate().expect("identity")
}

/// A Host logged in with continuation key `cont`, plus one spliced pairing
/// connection `(device, data, conn_id)`.
async fn linked_host(
    relay: &LocalRelay,
    identity: HostIdentity,
    cont: u8,
) -> (Host, Ws, Ws, String) {
    let cred = access_key_cred(relay);
    let mut host = login_cont(relay, identity, cred, Some(cont_key(cont))).await;
    let (device, data, conn_id) = splice_pairing(relay, &mut host).await;
    (host, device, data, conn_id)
}

/// Bytes still flow both ways between `device` and `data`.
async fn still_spliced(device: &mut Ws, data: &mut Ws, n: u8) {
    send_binary(device, vec![n; 16]).await;
    assert_eq!(recv_binary(data).await, [n; 16]);
    send_binary(data, vec![n + 1; 16]).await;
    assert_eq!(recv_binary(device).await, [n + 1; 16]);
}

#[tokio::test]
async fn a_relogin_of_the_same_link_adopts_kept_connections() {
    let mut config = config();
    config.max_conns = 1;
    let relay = start(config).await;
    let id = identity();
    let (host, mut device, mut data, conn_id) = linked_host(&relay, id.clone(), 1).await;
    let token = [4u8; 32];
    let entry = DeviceEntry {
        tag: "tag".into(),
        token_hash: token_hash(&token),
    };

    // The control connection drops without a close frame.
    drop(host.ws);
    wait_hosts_online(&relay, 0).await;
    still_spliced(&mut device, &mut data, 1).await;

    // Nobody is logged in: new Devices are told to retry, not refused.
    let mut late = device_resume(&relay, &id.host_id(), "tag", &token).await;
    expect_close(&mut late, close::HOST_OFFLINE).await;
    let secret = codeg_relay_proto::PairingSecret::generate();
    let mut late = device_pair(&relay, &id.host_id(), &secret).await;
    expect_close(&mut late, close::HOST_OFFLINE).await;

    // The same link logs in again and takes the connection over.
    let cred = access_key_cred(&relay);
    let mut host = login_cont(&relay, id, cred, Some(cont_key(1))).await;
    match host.sync_devices(1, vec![entry]).await {
        codeg_relay_proto::RelayToHost::DevicesSynced { rev: 1 } => {}
        other => panic!("expected devices.synced, got {other:?}"),
    }
    still_spliced(&mut device, &mut data, 3).await;

    // It counts against the new session's connection limit …
    let mut over = device_resume(&relay, &host.host_id, "tag", &token).await;
    expect_close(&mut over, close::OVER_LIMIT).await;

    // … and its end is reported to, and released from, the new session.
    close_client(&mut device, 1000).await;
    expect_close(&mut data, close::GOING_AWAY).await;
    host.expect_conn_gone(&conn_id).await;
    let _resumed = device_resume(&relay, &host.host_id, "tag", &token).await;
    let open = host.expect_conn_open().await;
    assert_eq!(open.tag.as_deref(), Some("tag"));
}

#[tokio::test]
async fn a_heartbeat_timeout_keeps_connections_for_the_link() {
    let mut config = config();
    config.tuning.control_idle_timeout = Duration::from_millis(800);
    let relay = start(config).await;
    let id = identity();
    let (mut host, mut device, mut data, _conn_id) = linked_host(&relay, id.clone(), 1).await;

    // The Host goes silent: the relay closes the control connection 4408 …
    expect_close(&mut host.ws, close::TIMEOUT).await;
    // … but keeps the tunnel for the link to come back.
    still_spliced(&mut device, &mut data, 1).await;
    let cred = access_key_cred(&relay);
    let mut host = login_cont(&relay, id, cred, Some(cont_key(1))).await;
    still_spliced(&mut device, &mut data, 3).await;
    host.sync().await;
}

#[tokio::test]
async fn another_link_closes_kept_connections() {
    let relay = start(config()).await;
    let id = identity();
    let (host, mut device, mut data, _conn_id) = linked_host(&relay, id.clone(), 1).await;
    drop(host.ws);
    wait_hosts_online(&relay, 0).await;

    // Another runtime with the same identity logs in with its own key.
    let cred = access_key_cred(&relay);
    let _other = login_cont(&relay, id, cred, Some(cont_key(2))).await;
    expect_close(&mut device, close::GOING_AWAY).await;
    expect_close(&mut data, close::GOING_AWAY).await;
}

#[tokio::test]
async fn replacement_adopts_only_for_the_same_link() {
    let relay = start(config()).await;
    let id = identity();
    let (mut first, mut device, mut data, _conn_id) = linked_host(&relay, id.clone(), 1).await;

    // The same link replaces its still open control connection.
    let cred = access_key_cred(&relay);
    let mut second = login_cont(&relay, id.clone(), cred, Some(cont_key(1))).await;
    expect_error(&mut first.ws, "replaced", close::REPLACED).await;
    still_spliced(&mut device, &mut data, 1).await;
    second.sync().await;

    // Another link replaces it: the connections close at once.
    let cred = access_key_cred(&relay);
    let _third = login_cont(&relay, id, cred, Some(cont_key(2))).await;
    expect_error(&mut second.ws, "replaced", close::REPLACED).await;
    expect_close(&mut device, close::GOING_AWAY).await;
    expect_close(&mut data, close::GOING_AWAY).await;
}

#[tokio::test]
async fn unadopted_connections_close_1001_when_the_grace_ends() {
    let mut config = config();
    config.tuning.host_grace = Duration::from_millis(600);
    let relay = start(config).await;
    let id = identity();
    let (host, mut device, mut data, _conn_id) = linked_host(&relay, id.clone(), 1).await;
    let started = Instant::now();
    drop(host.ws);
    expect_close(&mut device, close::GOING_AWAY).await;
    expect_close(&mut data, close::GOING_AWAY).await;
    assert!(
        started.elapsed() >= Duration::from_millis(300),
        "{:?}",
        started.elapsed()
    );
    // Nothing is left to adopt; the Host works as usual.
    let cred = access_key_cred(&relay);
    let mut host = login_cont(&relay, id, cred, Some(cont_key(1))).await;
    host.sync().await;
}

#[tokio::test]
async fn a_normal_close_ends_connections_at_once() {
    // The default grace (30 s) is longer than any wait below.
    let relay = start(config()).await;
    let (mut host, mut device, mut data, _conn_id) = linked_host(&relay, identity(), 1).await;
    close_client(&mut host.ws, 1000).await;
    expect_close(&mut device, close::GOING_AWAY).await;
    expect_close(&mut data, close::GOING_AWAY).await;
}

#[tokio::test]
async fn a_close_without_a_code_is_unexpected() {
    let mut config = config();
    config.tuning.host_grace = Duration::from_secs(60);
    let relay = start(config).await;
    let id = identity();
    let (mut host, mut device, mut data, _conn_id) = linked_host(&relay, id.clone(), 1).await;
    host.ws
        .send(Message::Close(None))
        .await
        .expect("close control");
    wait_hosts_online(&relay, 0).await;
    still_spliced(&mut device, &mut data, 1).await;
    let cred = access_key_cred(&relay);
    let _host = login_cont(&relay, id, cred, Some(cont_key(1))).await;
    still_spliced(&mut device, &mut data, 3).await;
}

#[tokio::test]
async fn key_rotation_closes_live_and_kept_connections() {
    let dir = tempfile::tempdir().expect("tempdir");
    let link = codeg_relay::rotate_access_key(dir.path(), Some("https://relay.example.com"))
        .expect("first key");
    let (_, key) = AccessKey::parse_relay_link(&link).expect("link");
    let mut config = config();
    config.data_dir = Some(dir.path().to_owned());
    config.tuning.key_file_poll = Duration::from_millis(100);
    let relay = start(config).await;
    let cred = Credential::AccessKey {
        key: key.as_str().to_owned(),
    };

    // One Host is in its grace period, another one online.
    let mut kept_host = login_cont(&relay, identity(), cred.clone(), Some(cont_key(1))).await;
    let (mut kept_device, mut kept_data, _) = splice_pairing(&relay, &mut kept_host).await;
    drop(kept_host.ws);
    let mut live_host = login_cont(&relay, identity(), cred, Some(cont_key(2))).await;
    let (mut live_device, mut live_data, _) = splice_pairing(&relay, &mut live_host).await;
    wait_hosts_online(&relay, 1).await;

    codeg_relay::rotate_access_key(dir.path(), None).expect("rotate");
    expect_error(&mut live_host.ws, "bad_key", close::BAD_CREDENTIAL).await;
    for ws in [
        &mut kept_device,
        &mut kept_data,
        &mut live_device,
        &mut live_data,
    ] {
        expect_close(ws, close::GOING_AWAY).await;
    }
}
