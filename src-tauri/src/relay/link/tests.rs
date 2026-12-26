use std::sync::Arc;
use std::time::{Duration, Instant};

use codeg_relay_proto::{
    b64u_decode_array, b64u_encode, AccessKey, ConnKind, Credential, DeviceEntry, HostIdentity,
    HostToRelay, Limits, RelayToHost,
};
use hyper_util::client::proxy::matcher::Matcher;
use tokio::sync::mpsc;

use super::control::{
    control_config, dial_with, hello_caps, parse_retry_after, CredKind, DialFailure, Fail, Retry,
    HOST_CAPS, REPLACED_MESSAGE, REPLACED_RETRY_MESSAGE,
};
use super::fake_relay::{closed_origin, not_found_server, v1_body, Auth, FakeRelay, Seen};
use super::probe::parse_info;
use super::*;
use crate::relay::srn::testing::{token_answer, FakeAccount};
use crate::relay::srn::{unix_now, SrnTokenSource};
use crate::srn::RelayApiError;

const WAIT: Duration = Duration::from_secs(10);

fn new_identity() -> Arc<HostIdentity> {
    Arc::new(HostIdentity::generate().unwrap())
}

fn new_key() -> String {
    AccessKey::generate().as_str().to_string()
}

fn spawn_link(
    origin: &str,
    credential: LinkCredential,
) -> (RelayLink, mpsc::UnboundedReceiver<LinkEvent>) {
    let (events_tx, events) = mpsc::unbounded_channel();
    let link = RelayLink::spawn(
        LinkConfig {
            id: "own-1".into(),
            origin: origin.to_string(),
            credential,
            use_proxy: true,
        },
        new_identity(),
        events_tx,
    );
    (link, events)
}

async fn next_event(events: &mut mpsc::UnboundedReceiver<LinkEvent>) -> LinkEvent {
    tokio::time::timeout(WAIT, events.recv())
        .await
        .expect("an event in time")
        .expect("the link is running")
}

/// The next state the link reports.
async fn next_state(events: &mut mpsc::UnboundedReceiver<LinkEvent>) -> LinkState {
    loop {
        if let LinkEvent::State { link_id, state } = next_event(events).await {
            assert_eq!(link_id, "own-1");
            return state;
        }
    }
}

/// The first reported state `wanted` accepts.
async fn wait_state(
    events: &mut mpsc::UnboundedReceiver<LinkEvent>,
    wanted: impl Fn(&LinkState) -> bool,
) -> LinkState {
    loop {
        let state = next_state(events).await;
        if wanted(&state) {
            return state;
        }
    }
}

fn is_online(state: &LinkState) -> bool {
    matches!(state, LinkState::Online { .. })
}

fn connecting_error(state: &LinkState) -> Option<&LinkError> {
    match state {
        LinkState::Connecting {
            last_error: Some(error),
        } => Some(error),
        _ => None,
    }
}

#[tokio::test]
async fn logs_in_with_an_access_key() {
    let key = new_key();
    let mut relay = FakeRelay::start(Auth::AccessKey(key.clone())).await;
    let (link, mut events) = spawn_link(&relay.origin, LinkCredential::AccessKey(key.clone()));
    assert_eq!(
        next_state(&mut events).await,
        LinkState::Connecting { last_error: None }
    );
    let state = wait_state(&mut events, is_online).await;
    let LinkState::Online {
        limits,
        expires_at,
        features,
    } = state
    else {
        unreachable!()
    };
    assert_eq!(limits, Limits::ACCESS_KEY_DEFAULT);
    assert_eq!(expires_at, None);
    assert!(features.iter().any(|feature| feature == "shell"));
    assert_eq!(
        relay.next_seen().await,
        Seen::Login(Credential::AccessKey { key })
    );
    assert!(is_online(&link.state()));
    assert_eq!(link.origin(), relay.origin);
    assert_eq!(link.id(), "own-1");
    assert!(!link.is_srn());
}

#[tokio::test]
async fn a_rejected_key_stops_the_link() {
    let relay = FakeRelay::start(Auth::AccessKey(new_key())).await;
    let (link, mut events) = spawn_link(&relay.origin, LinkCredential::AccessKey(new_key()));
    let state = wait_state(&mut events, |state| matches!(state, LinkState::Error(_))).await;
    let LinkState::Error(error) = state else {
        unreachable!()
    };
    assert_eq!(error.code, error_code::KEY_REJECTED);
    assert_eq!(error.status, Some(codeg_relay_proto::close::BAD_CREDENTIAL));
    assert!(error.is_terminal());
    // Longer than the first backoff: no second attempt.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(relay.logins(), 1);
    assert_eq!(link.state(), LinkState::Error(error));
}

#[tokio::test]
async fn reconnects_after_the_relay_closes() {
    let key = new_key();
    let mut relay = FakeRelay::start(Auth::AccessKey(key.clone())).await;
    let (_link, mut events) = spawn_link(&relay.origin, LinkCredential::AccessKey(key));
    wait_state(&mut events, is_online).await;
    relay.close(1001);
    let state = next_state(&mut events).await;
    let error = connecting_error(&state).expect("connecting with the reason");
    assert_eq!(error.code, error_code::UNREACHABLE);
    assert_eq!(error.status, Some(1001));
    assert!(is_online(&next_state(&mut events).await));
    assert_eq!(relay.logins(), 2);
    assert_eq!(
        relay.wait_seen(|seen| *seen == Seen::Closed).await,
        Seen::Closed
    );
}

#[tokio::test]
async fn a_young_link_replaced_once_tries_again_and_stops_the_second_time() {
    let key = new_key();
    let relay = FakeRelay::start(Auth::AccessKey(key.clone())).await;
    let (link, mut events) = spawn_link(&relay.origin, LinkCredential::AccessKey(key));
    wait_state(&mut events, is_online).await;

    // Just online: most likely a late login of this Host's own previous
    // connection. It waits a while, then takes the relay back.
    relay.close(codeg_relay_proto::close::REPLACED);
    let state = next_state(&mut events).await;
    let error = connecting_error(&state).expect("trying again");
    assert_eq!(error.code, error_code::OTHER);
    assert_eq!(error.message, REPLACED_RETRY_MESSAGE);
    assert_eq!(error.status, Some(codeg_relay_proto::close::REPLACED));
    assert!(is_online(&next_state(&mut events).await));
    assert_eq!(relay.logins(), 2);

    // Replaced again soon after: another process of this identity. No
    // fight over the relay's one control connection.
    relay.close(codeg_relay_proto::close::REPLACED);
    let state = next_state(&mut events).await;
    let LinkState::Error(error) = state else {
        panic!("expected an error state, got {state:?}");
    };
    assert_eq!(error.code, error_code::OTHER);
    assert_eq!(error.message, REPLACED_MESSAGE);
    assert_eq!(error.status, Some(codeg_relay_proto::close::REPLACED));
    // Longer than any retry: no third login.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(relay.logins(), 2);
    assert_eq!(link.state(), LinkState::Error(error));
}

#[tokio::test]
async fn gate_and_devices_are_sent_again_after_a_reconnect() {
    let key = new_key();
    let mut relay = FakeRelay::start(Auth::AccessKey(key.clone())).await;
    let (link, mut events) = spawn_link(&relay.origin, LinkCredential::AccessKey(key));
    let exp = unix_now() + 120;
    let devices = vec![DeviceEntry {
        tag: "tag-1".into(),
        token_hash: "hash-1".into(),
    }];
    link.arm_pairing("gate-hash".into(), exp);
    link.sync_devices(7, devices.clone());
    wait_state(&mut events, is_online).await;
    let arm = HostToRelay::PairArm {
        gate_hash: "gate-hash".into(),
        exp,
    };
    let sync = HostToRelay::DevicesSync {
        rev: 7,
        devices: devices.clone(),
    };
    assert_eq!(relay.next_frame().await, arm);
    assert_eq!(relay.next_frame().await, sync);

    relay.close(1001);
    wait_state(&mut events, is_online).await;
    assert_eq!(relay.next_frame().await, arm);
    assert_eq!(relay.next_frame().await, sync);

    // An expired gate is disarmed, and not armed again after a reconnect.
    link.arm_pairing("old-gate".into(), unix_now() - 1);
    assert_eq!(relay.next_frame().await, HostToRelay::PairDisarm);
    relay.close(1001);
    wait_state(&mut events, is_online).await;
    assert_eq!(relay.next_frame().await, sync);
    assert_eq!(relay.logins(), 3);
}

#[tokio::test]
async fn live_changes_and_relay_frames() {
    let key = new_key();
    let mut relay = FakeRelay::start(Auth::AccessKey(key.clone())).await;
    let (link, mut events) = spawn_link(&relay.origin, LinkCredential::AccessKey(key));
    wait_state(&mut events, is_online).await;

    link.disarm_pairing();
    assert_eq!(relay.next_frame().await, HostToRelay::PairDisarm);
    let exp = unix_now() + 60;
    link.arm_pairing("g2".into(), exp);
    assert_eq!(
        relay.next_frame().await,
        HostToRelay::PairArm {
            gate_hash: "g2".into(),
            exp
        }
    );
    link.sync_devices(2, Vec::new());
    assert_eq!(
        relay.next_frame().await,
        HostToRelay::DevicesSync {
            rev: 2,
            devices: Vec::new()
        }
    );

    let conn_id = b64u_encode([7u8; 16]);
    let ticket = b64u_encode([9u8; 32]);
    relay.send(&RelayToHost::ConnOpen {
        conn_id: conn_id.clone(),
        ticket: ticket.clone(),
        kind: ConnKind::Resume,
        tag: Some("tag-1".into()),
    });
    match next_event(&mut events).await {
        LinkEvent::ConnOpen {
            link_id,
            conn_id: got_conn,
            ticket: got_ticket,
            kind,
            tag,
            account,
        } => {
            assert_eq!(link_id, "own-1");
            assert_eq!(got_conn, conn_id);
            assert_eq!(got_ticket, ticket);
            assert_eq!(kind, ConnKind::Resume);
            assert_eq!(tag.as_deref(), Some("tag-1"));
            // A self-hosted relay's login is no SpaceRing account's.
            assert_eq!(account, None);
        }
        other => panic!("expected conn.open, got {other:?}"),
    }

    // A connection id that could not be a relay's is dropped.
    relay.send(&RelayToHost::ConnOpen {
        conn_id: "../../etc".into(),
        ticket: ticket.clone(),
        kind: ConnKind::Pair,
        tag: None,
    });
    relay.send(&RelayToHost::ConnGone {
        conn_id: conn_id.clone(),
    });
    match next_event(&mut events).await {
        LinkEvent::ConnGone { conn_id: gone, .. } => assert_eq!(gone, conn_id),
        other => panic!("expected conn.gone, got {other:?}"),
    }

    relay.send(&RelayToHost::DevicesRejected {
        rev: 2,
        code: "device_limit".into(),
        max: 4,
    });
    match next_event(&mut events).await {
        LinkEvent::DevicesRejected { rev, max, .. } => assert_eq!((rev, max), (2, 4)),
        other => panic!("expected devices.rejected, got {other:?}"),
    }

    relay.send(&RelayToHost::AuthOk { expires_at: 123 });
    match next_state(&mut events).await {
        LinkState::Online { expires_at, .. } => assert_eq!(expires_at, Some(123)),
        other => panic!("expected online, got {other:?}"),
    }

    relay.send(&RelayToHost::Ping { n: 5 });
    assert_eq!(relay.next_frame().await, HostToRelay::Pong { n: 5 });
    // Informational errors do not end the session.
    relay.send(&RelayToHost::Error {
        code: "rate_limited".into(),
        message: "slow down".into(),
    });
    relay.send(&RelayToHost::Ping { n: 6 });
    assert_eq!(relay.next_frame().await, HostToRelay::Pong { n: 6 });
    assert!(is_online(&link.state()));
}

#[tokio::test]
async fn an_unknown_frame_reconnects() {
    let key = new_key();
    let mut relay = FakeRelay::start(Auth::AccessKey(key.clone())).await;
    let (_link, mut events) = spawn_link(&relay.origin, LinkCredential::AccessKey(key));
    wait_state(&mut events, is_online).await;
    relay.send_raw(r#"{"t":"something.new"}"#.to_string());
    let state = next_state(&mut events).await;
    assert_eq!(
        connecting_error(&state).expect("reconnecting").code,
        error_code::OTHER
    );
    wait_state(&mut events, is_online).await;
    relay.wait_seen(|seen| *seen == Seen::Closed).await;
}

#[tokio::test]
async fn open_data_sends_the_ticket() {
    let key = new_key();
    let mut relay = FakeRelay::start(Auth::AccessKey(key.clone())).await;
    let (link, mut events) = spawn_link(&relay.origin, LinkCredential::AccessKey(key));
    wait_state(&mut events, is_online).await;
    let conn_id = b64u_encode([3u8; 16]);
    let ticket = b64u_encode([4u8; 32]);
    let socket = link.open_data(&conn_id, &ticket).await.unwrap();
    assert_eq!(
        relay
            .wait_seen(|seen| matches!(seen, Seen::Data { .. }))
            .await,
        Seen::Data {
            conn_id: conn_id.clone(),
            ticket: ticket.clone()
        }
    );
    drop(socket);
    let error = link.open_data("a/b", &ticket).await.unwrap_err();
    assert_eq!(error.code, error_code::OTHER);
}

#[tokio::test]
async fn drain_reconnects_at_once() {
    let key = new_key();
    let mut relay = FakeRelay::start(Auth::AccessKey(key.clone())).await;
    let (_link, mut events) = spawn_link(&relay.origin, LinkCredential::AccessKey(key));
    wait_state(&mut events, is_online).await;
    relay.send(&RelayToHost::Drain { grace_ms: 30_000 });
    assert_eq!(
        next_state(&mut events).await,
        LinkState::Draining { grace_ms: 30_000 }
    );
    // No backoff in between: straight back online.
    assert!(is_online(&next_state(&mut events).await));
    assert_eq!(relay.logins(), 2);
    relay.wait_seen(|seen| *seen == Seen::Closed).await;
}

#[tokio::test]
async fn shutdown_closes_politely_and_goes_quiet() {
    let key = new_key();
    let mut relay = FakeRelay::start(Auth::AccessKey(key.clone())).await;
    let (link, mut events) = spawn_link(&relay.origin, LinkCredential::AccessKey(key));
    wait_state(&mut events, is_online).await;
    link.shutdown();
    relay.wait_seen(|seen| *seen == Seen::Closed).await;
    // The task ended without another event.
    let after = tokio::time::timeout(WAIT, events.recv()).await.unwrap();
    assert!(after.is_none(), "unexpected {after:?}");
}

#[tokio::test]
async fn a_server_that_is_no_relay_keeps_retrying() {
    let (origin, _server) = not_found_server().await;
    let (link, mut events) = spawn_link(&origin, LinkCredential::AccessKey(new_key()));
    let state = wait_state(&mut events, |state| connecting_error(state).is_some()).await;
    let error = connecting_error(&state).unwrap();
    assert_eq!(error.code, error_code::NOT_A_RELAY);
    // The refused upgrade's HTTP status.
    assert_eq!(error.status, Some(404));
    drop(link);
}

#[tokio::test]
async fn an_unreachable_relay_keeps_retrying() {
    let origin = closed_origin().await;
    let (_link, mut events) = spawn_link(&origin, LinkCredential::AccessKey(new_key()));
    let state = wait_state(&mut events, |state| connecting_error(state).is_some()).await;
    let error = connecting_error(&state).unwrap();
    assert_eq!(error.code, error_code::UNREACHABLE);
    // Nothing answered: no relay status.
    assert_eq!(error.status, None);
    // Still trying: a second failure follows.
    let state = wait_state(&mut events, |state| connecting_error(state).is_some()).await;
    assert_eq!(
        connecting_error(&state).unwrap().code,
        error_code::UNREACHABLE
    );
}

#[tokio::test]
async fn plain_http_is_refused_for_a_remote_relay() {
    let (link, mut events) = spawn_link(
        "http://relay.example.com",
        LinkCredential::AccessKey(new_key()),
    );
    let state = next_state(&mut events).await;
    assert!(matches!(state, LinkState::Error(_)), "{state:?}");
    assert!(matches!(link.state(), LinkState::Error(_)));
    assert!(link
        .open_data(&b64u_encode([1u8; 16]), "ticket")
        .await
        .is_err());
}

#[tokio::test]
async fn a_draining_close_reconnects_without_a_grace_period() {
    let key = new_key();
    let relay = FakeRelay::start(Auth::AccessKey(key.clone())).await;
    let (_link, mut events) = spawn_link(&relay.origin, LinkCredential::AccessKey(key));
    wait_state(&mut events, is_online).await;
    relay.close(codeg_relay_proto::close::DRAINING);
    assert_eq!(
        next_state(&mut events).await,
        LinkState::Draining { grace_ms: 0 }
    );
    assert!(is_online(&next_state(&mut events).await));
}

#[tokio::test]
async fn a_relay_refusing_before_the_challenge_because_it_drains_is_a_drain() {
    let key = new_key();
    let relay = FakeRelay::start(Auth::AccessKey(key.clone())).await;
    relay.set_draining(true);
    let (_link, mut events) = spawn_link(&relay.origin, LinkCredential::AccessKey(key));
    let state = wait_state(&mut events, |state| {
        !matches!(state, LinkState::Connecting { last_error: None })
    })
    .await;
    assert_eq!(state, LinkState::Draining { grace_ms: 0 });
    assert_eq!(relay.logins(), 0);

    relay.set_draining(false);
    wait_state(&mut events, is_online).await;
}

#[tokio::test]
async fn a_rate_limited_close_keeps_its_status() {
    let key = new_key();
    let relay = FakeRelay::start(Auth::AccessKey(key.clone())).await;
    let (_link, mut events) = spawn_link(&relay.origin, LinkCredential::AccessKey(key));
    wait_state(&mut events, is_online).await;
    relay.close(codeg_relay_proto::close::RATE_LIMITED);
    let state = next_state(&mut events).await;
    let error = connecting_error(&state).expect("reconnecting");
    // Folded into `other` for the person, told apart for the scheduler.
    assert_eq!(error.code, error_code::OTHER);
    assert_eq!(error.status, Some(codeg_relay_proto::close::RATE_LIMITED));
    assert!(is_online(&next_state(&mut events).await));
}

#[tokio::test]
async fn finished_turns_true_once_the_task_returns() {
    // Cancelled.
    let key = new_key();
    let relay = FakeRelay::start(Auth::AccessKey(key.clone())).await;
    let (link, mut events) = spawn_link(&relay.origin, LinkCredential::AccessKey(key));
    wait_state(&mut events, is_online).await;
    let mut finished = link.finished();
    assert!(!*finished.borrow());
    link.shutdown();
    tokio::time::timeout(WAIT, finished.wait_for(|done| *done))
        .await
        .expect("finished in time")
        .expect("finished is reported");

    // Stopped on its own.
    let relay = FakeRelay::start(Auth::AccessKey(new_key())).await;
    let (link, mut events) = spawn_link(&relay.origin, LinkCredential::AccessKey(new_key()));
    wait_state(&mut events, |state| matches!(state, LinkState::Error(_))).await;
    let mut finished = link.finished();
    tokio::time::timeout(WAIT, finished.wait_for(|done| *done))
        .await
        .expect("finished in time")
        .expect("finished is reported");

    // Never started.
    let (link, _events) = spawn_link(
        "http://relay.example.com",
        LinkCredential::AccessKey(new_key()),
    );
    assert!(*link.finished().borrow());
}

#[tokio::test]
async fn the_continuation_key_is_kept_across_reconnects_and_differs_between_links() {
    let key = new_key();
    let relay = FakeRelay::start(Auth::AccessKey(key.clone())).await;
    let (link, mut events) = spawn_link(&relay.origin, LinkCredential::AccessKey(key.clone()));
    wait_state(&mut events, is_online).await;
    relay.close(1001);
    wait_state(&mut events, is_online).await;
    let (other, mut other_events) = spawn_link(&relay.origin, LinkCredential::AccessKey(key));
    wait_state(&mut other_events, is_online).await;

    let conts = relay.conts();
    assert_eq!(conts.len(), 3);
    let first = conts[0].clone().expect("a continuation key");
    assert!(b64u_decode_array::<32>(&first).is_ok(), "{first}");
    assert_eq!(conts[1].as_deref(), Some(first.as_str()));
    let second = conts[2].clone().expect("a continuation key");
    assert!(b64u_decode_array::<32>(&second).is_ok(), "{second}");
    assert_ne!(second, first);
    drop(other);
    drop(link);
}

fn srn_link(
    relay: &FakeRelay,
    account: Arc<FakeAccount>,
) -> (
    RelayLink,
    mpsc::UnboundedReceiver<LinkEvent>,
    Arc<SrnTokenSource>,
) {
    let source = Arc::new(
        SrnTokenSource::with_account(account, new_identity(), "Mac", false).with_loopback_relays(),
    );
    let (link, events) = spawn_link(&relay.origin, LinkCredential::Srn(source.clone()));
    (link, events, source)
}

#[tokio::test]
async fn an_srn_login_is_refreshed_at_the_tokens_refresh_time() {
    let mut relay = FakeRelay::start(Auth::Srn).await;
    let account = Arc::new(FakeAccount::signed_in(1234));
    // A token living 4 s is due for refresh halfway through (about 2 s from
    // now); an hour before its expiry would have been at once.
    let exp = unix_now() + 4;
    account.push_token(Ok(token_answer("tok-1", exp)));
    account.set_fallback(token_answer("tok-2", unix_now() + 900));
    relay.set_expires_at(Some(exp));
    let (link, mut events, source) = srn_link(&relay, account.clone());
    assert!(link.is_srn());

    let state = wait_state(&mut events, is_online).await;
    let LinkState::Online { expires_at, .. } = state else {
        unreachable!()
    };
    assert_eq!(expires_at, Some(exp));
    let online_at = Instant::now();
    assert_eq!(
        relay.next_seen().await,
        Seen::Login(Credential::Srn {
            token: "tok-1".into()
        })
    );
    assert_eq!(
        relay.next_frame().await,
        HostToRelay::AuthRefresh {
            token: "tok-2".into()
        }
    );
    let waited = online_at.elapsed();
    assert!(waited >= Duration::from_millis(500), "{waited:?}");
    assert_eq!(account.token_calls(), 2);
    assert_eq!(source.current().unwrap().token, "tok-2");

    // Confirmed: the next refresh follows tok-2's own schedule (minutes
    // away), not one from the confirmed expiry.
    let later = unix_now() + 900;
    relay.send(&RelayToHost::AuthOk { expires_at: later });
    match next_state(&mut events).await {
        LinkState::Online { expires_at, .. } => assert_eq!(expires_at, Some(later)),
        other => panic!("expected online, got {other:?}"),
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(account.token_calls(), 2);
}

/// A compact JWS whose claims are `claims` (unsigned: the fake relay takes
/// any token).
fn token_with_claims(claims: serde_json::Value) -> String {
    format!("e30.{}.c2ln", b64u_encode(claims.to_string()))
}

#[tokio::test]
async fn a_device_on_an_srn_link_comes_with_the_account_of_its_login() {
    let mut relay = FakeRelay::start(Auth::Srn).await;
    let account = Arc::new(FakeAccount::signed_in(1234));
    let issued = token_with_claims(serde_json::json!({ "sub": "1234", "iat": unix_now() }));
    account.set_fallback(token_answer(&issued, unix_now() + 900));
    let (_link, mut events, _source) = srn_link(&relay, account);
    wait_state(&mut events, is_online).await;
    relay.wait_seen(|seen| matches!(seen, Seen::Login(_))).await;

    let conn_id = b64u_encode([3u8; 16]);
    relay.send(&RelayToHost::ConnOpen {
        conn_id: conn_id.clone(),
        ticket: b64u_encode([4u8; 32]),
        kind: ConnKind::Account,
        tag: None,
    });
    loop {
        if let LinkEvent::ConnOpen {
            conn_id: got,
            kind,
            account,
            ..
        } = next_event(&mut events).await
        {
            assert_eq!(got, conn_id);
            assert_eq!(kind, ConnKind::Account);
            assert_eq!(account.as_deref(), Some("1234"));
            break;
        }
    }
}

#[tokio::test]
async fn an_srn_sign_out_stops_before_dialing() {
    let relay = FakeRelay::start(Auth::Srn).await;
    let account = Arc::new(FakeAccount::signed_in(1234));
    account.push_token(Err(RelayApiError::SignedOut));
    let (_link, mut events, _source) = srn_link(&relay, account);
    let state = wait_state(&mut events, |state| matches!(state, LinkState::Error(_))).await;
    assert_eq!(
        state,
        LinkState::Error(LinkError::new(
            error_code::SRN_SIGNED_OUT,
            RelayApiError::SignedOut.to_string()
        ))
    );
    assert_eq!(relay.logins(), 0);
}

#[tokio::test]
async fn an_srn_token_never_goes_out_in_the_clear() {
    let relay = FakeRelay::start(Auth::Srn).await;
    let account = Arc::new(FakeAccount::signed_in(1234));
    account.set_fallback(token_answer("tok-1", unix_now() + 900));
    // The link's relay is a plain HTTP one, which this source does not allow.
    let source = Arc::new(SrnTokenSource::with_account(
        account.clone(),
        new_identity(),
        "Mac",
        false,
    ));
    let (link, mut events) = spawn_link(&relay.origin, LinkCredential::Srn(source));
    let state = wait_state(&mut events, |state| connecting_error(state).is_some()).await;
    let error = connecting_error(&state).unwrap();
    assert_eq!(error.code, error_code::OTHER);
    assert_eq!(error.status, None);
    // Neither SpaceRing was asked nor the relay dialed.
    assert_eq!(account.token_calls(), 0);
    assert_eq!(relay.logins(), 0);
    link.shutdown();
}

#[tokio::test]
async fn a_refused_srn_token_is_fetched_again() {
    let mut relay = FakeRelay::start(Auth::AccessKey(new_key())).await;
    let account = Arc::new(FakeAccount::signed_in(1234));
    account.set_fallback(token_answer("tok", unix_now() + 900));
    let (_link, mut events, _source) = srn_link(&relay, account.clone());
    // This relay wants access keys: it refuses the token with bad_token.
    let state = wait_state(&mut events, |state| connecting_error(state).is_some()).await;
    let error = connecting_error(&state).unwrap();
    assert_eq!(error.code, error_code::OTHER);
    assert_eq!(error.status, Some(codeg_relay_proto::close::BAD_CREDENTIAL));
    relay.wait_seen(|seen| matches!(seen, Seen::Login(_))).await;
    relay.wait_seen(|seen| matches!(seen, Seen::Login(_))).await;
    assert!(account.token_calls() >= 2);
}

// ── the self-hosted relay check ──

#[tokio::test]
async fn probe_accepts_a_working_relay() {
    let key = new_key();
    let relay = FakeRelay::start(Auth::AccessKey(key.clone())).await;
    let ok = probe_own_relay(&relay.origin, &key, true).await.unwrap();
    assert_eq!(ok.origin, relay.origin);
    assert_eq!(ok.limits, Limits::ACCESS_KEY_DEFAULT);
    assert!(ok.shell);
    assert_eq!(ok.version, "0.1.0-test");
    assert_eq!(relay.logins(), 1);
    // A throw-away login has nothing to take over later.
    assert_eq!(relay.conts(), vec![None]);
}

#[tokio::test]
async fn probe_reports_each_problem() {
    let key = new_key();
    let relay = FakeRelay::start(Auth::AccessKey(key.clone())).await;
    assert_eq!(
        probe_own_relay(&relay.origin, &new_key(), true)
            .await
            .unwrap_err(),
        OwnRelayProblem::KeyRejected
    );
    assert_eq!(
        probe_own_relay("ftp://relay.example.com", &key, true)
            .await
            .unwrap_err(),
        OwnRelayProblem::InvalidLink
    );
    assert_eq!(
        probe_own_relay(&relay.origin, "not-a-key", true)
            .await
            .unwrap_err(),
        OwnRelayProblem::InvalidLink
    );
    assert_eq!(
        probe_own_relay("http://relay.example.com", &key, true)
            .await
            .unwrap_err(),
        OwnRelayProblem::NotHttps
    );
    assert_eq!(
        probe_own_relay(&closed_origin().await, &key, true)
            .await
            .unwrap_err(),
        OwnRelayProblem::Unreachable
    );

    relay.set_v1(404, "");
    assert_eq!(
        probe_own_relay(&relay.origin, &key, true)
            .await
            .unwrap_err(),
        OwnRelayProblem::NotARelay
    );
    relay.set_v1(302, "");
    assert_eq!(
        probe_own_relay(&relay.origin, &key, true)
            .await
            .unwrap_err(),
        OwnRelayProblem::NotARelay
    );
    relay.set_v1(200, "<html></html>");
    assert_eq!(
        probe_own_relay(&relay.origin, &key, true)
            .await
            .unwrap_err(),
        OwnRelayProblem::NotARelay
    );
    relay.set_v1(503, "");
    assert_eq!(
        probe_own_relay(&relay.origin, &key, true)
            .await
            .unwrap_err(),
        OwnRelayProblem::Unreachable
    );
    relay.set_v1(200, &v1_body(2, &["access-key"], "access-key"));
    assert_eq!(
        probe_own_relay(&relay.origin, &key, true)
            .await
            .unwrap_err(),
        OwnRelayProblem::UnsupportedVersion
    );
    relay.set_v1(200, &v1_body(1, &["srn-token", "shell"], "srn"));
    assert_eq!(
        probe_own_relay(&relay.origin, &key, true)
            .await
            .unwrap_err(),
        OwnRelayProblem::NoAccessKeyMode
    );

    let (origin, _server) = not_found_server().await;
    assert_eq!(
        probe_own_relay(&origin, &key, true).await.unwrap_err(),
        OwnRelayProblem::NotARelay
    );
}

#[test]
fn v1_documents() {
    assert!(parse_info(v1_body(1, &["access-key"], "access-key").as_bytes()).is_ok());
    assert_eq!(
        parse_info(br#"{"protocol":2}"#).unwrap_err(),
        OwnRelayProblem::UnsupportedVersion
    );
    assert_eq!(
        parse_info(br#"{"protocol":1}"#).unwrap_err(),
        OwnRelayProblem::NotARelay
    );
    assert_eq!(
        parse_info(br#"{"hello":"world"}"#).unwrap_err(),
        OwnRelayProblem::NotARelay
    );
    assert_eq!(
        parse_info(b"not json").unwrap_err(),
        OwnRelayProblem::NotARelay
    );
}

#[test]
fn problems_serialize_as_the_frontend_strings() {
    for (problem, text) in [
        (OwnRelayProblem::InvalidLink, "invalid_link"),
        (OwnRelayProblem::NotHttps, "not_https"),
        (OwnRelayProblem::Unreachable, "unreachable"),
        (OwnRelayProblem::Certificate, "certificate"),
        (OwnRelayProblem::NotARelay, "not_a_relay"),
        (OwnRelayProblem::UnsupportedVersion, "unsupported_version"),
        (OwnRelayProblem::NoAccessKeyMode, "no_access_key_mode"),
        (OwnRelayProblem::KeyRejected, "key_rejected"),
        (OwnRelayProblem::Duplicate, "duplicate"),
        (OwnRelayProblem::TooMany, "too_many"),
    ] {
        assert_eq!(problem.as_str(), text);
        assert_eq!(
            serde_json::to_value(problem).unwrap(),
            serde_json::Value::String(text.into())
        );
    }
}

// ── failure readings ──

fn closed(code: Option<u16>, relay_error: Option<&str>) -> Fail {
    Fail::Closed {
        code,
        reason: String::new(),
        relay_error: relay_error.map(|code| (code.to_string(), String::new())),
    }
}

#[test]
fn closes_read_as_link_errors() {
    let (error, retry) = closed(Some(4401), Some("bad_key")).for_link(CredKind::AccessKey, false);
    assert_eq!((error.code, retry), (error_code::KEY_REJECTED, Retry::Stop));
    assert_eq!(error.status, Some(4401));
    let (error, retry) = closed(Some(4401), None).for_link(CredKind::AccessKey, false);
    assert_eq!((error.code, retry), (error_code::KEY_REJECTED, Retry::Stop));

    let refused_token = closed(Some(4401), Some("token_expired"));
    assert!(refused_token.rejects_token());
    let (error, retry) = refused_token.for_link(CredKind::Srn, true);
    assert_eq!((error.code, retry), (error_code::OTHER, Retry::Backoff));
    assert_eq!(error.status, Some(4401));
    assert!(closed(Some(4401), None).rejects_token());
    assert!(!closed(Some(4401), Some("bad_signature")).rejects_token());
    assert!(!closed(Some(4409), None).rejects_token());

    let (error, retry) = closed(Some(4413), Some("host_limit")).for_link(CredKind::Srn, false);
    assert_eq!(
        (error.code, retry),
        (error_code::SRN_HOST_LIMIT, Retry::Backoff)
    );
    let (error, retry) = closed(Some(4413), None).for_link(CredKind::AccessKey, true);
    assert_eq!((error.code, retry), (error_code::OTHER, Retry::Backoff));
    // Draining: an online session straight back, a refused login backs off.
    let (_, retry) = closed(Some(4503), None).for_link(CredKind::AccessKey, true);
    assert_eq!(retry, Retry::Immediate);
    let (_, retry) = closed(Some(4503), None).for_link(CredKind::AccessKey, false);
    assert_eq!(retry, Retry::Draining);
    let (_, retry) = closed(Some(1000), Some("draining")).for_link(CredKind::Srn, false);
    assert_eq!(retry, Retry::Draining);
    let (_, retry) = closed(Some(1000), Some("draining")).for_link(CredKind::Srn, true);
    assert_eq!(retry, Retry::Immediate);
    // Replaced by another login of the same identity: the runner decides.
    let (error, retry) = closed(Some(4409), None).for_link(CredKind::AccessKey, true);
    assert_eq!((error.code, retry), (error_code::OTHER, Retry::Replaced));
    assert_eq!(error.message, REPLACED_MESSAGE);
    assert_eq!(error.status, Some(4409));
    let (error, retry) = closed(Some(1000), Some("replaced")).for_link(CredKind::Srn, true);
    assert_eq!((error.code, retry), (error_code::OTHER, Retry::Replaced));
    let (_, retry) = closed(Some(4400), Some("rate_limited")).for_link(CredKind::Srn, true);
    assert_eq!(retry, Retry::Backoff);
    let (error, retry) = closed(Some(4429), None).for_link(CredKind::Srn, true);
    assert_eq!((error.code, retry), (error_code::OTHER, Retry::Backoff));
    assert_eq!(error.status, Some(4429));
    let (error, _) = closed(None, None).for_link(CredKind::AccessKey, true);
    assert_eq!(error.code, error_code::UNREACHABLE);
    assert_eq!(error.status, None);
}

#[test]
fn dial_failures_read_as_link_errors_and_probe_problems() {
    let dial = |failure| Fail::Dial {
        failure,
        detail: String::new(),
        retry_after: None,
    };
    let cases = [
        (
            dial(DialFailure::Tls),
            error_code::UNREACHABLE,
            OwnRelayProblem::Certificate,
        ),
        (
            dial(DialFailure::Network),
            error_code::UNREACHABLE,
            OwnRelayProblem::Unreachable,
        ),
        (
            dial(DialFailure::HttpStatus(404)),
            error_code::NOT_A_RELAY,
            OwnRelayProblem::NotARelay,
        ),
        (
            dial(DialFailure::HttpStatus(502)),
            error_code::UNREACHABLE,
            OwnRelayProblem::Unreachable,
        ),
        // A relay over its admission limits: busy, not "no relay".
        (
            dial(DialFailure::HttpStatus(429)),
            error_code::OTHER,
            OwnRelayProblem::Unreachable,
        ),
        (
            dial(DialFailure::HttpStatus(503)),
            error_code::UNREACHABLE,
            OwnRelayProblem::Unreachable,
        ),
        (
            dial(DialFailure::NotWebSocket),
            error_code::NOT_A_RELAY,
            OwnRelayProblem::NotARelay,
        ),
        (
            Fail::Protocol("x".into()),
            error_code::NOT_A_RELAY,
            OwnRelayProblem::NotARelay,
        ),
        (
            Fail::Timeout("x"),
            error_code::UNREACHABLE,
            OwnRelayProblem::Unreachable,
        ),
    ];
    for (fail, code, problem) in cases {
        let (error, retry) = fail.for_link(CredKind::AccessKey, false);
        assert_eq!(error.code, code, "{fail:?}");
        let status = match &fail {
            Fail::Dial {
                failure: DialFailure::HttpStatus(status),
                ..
            } => Some(*status),
            _ => None,
        };
        assert_eq!(error.status, status, "{fail:?}");
        assert_eq!(retry, Retry::Backoff, "{fail:?}");
        assert_eq!(fail.for_probe(), problem, "{fail:?}");
    }
    assert_eq!(
        closed(Some(4400), None).for_probe(),
        OwnRelayProblem::UnsupportedVersion
    );
    assert_eq!(
        closed(Some(4401), Some("bad_key")).for_probe(),
        OwnRelayProblem::KeyRejected
    );
}

#[test]
fn a_refused_upgrade_keeps_its_retry_after() {
    let fail = Fail::Dial {
        failure: DialFailure::HttpStatus(429),
        detail: "HTTP 429".into(),
        retry_after: Some(Duration::from_secs(5)),
    };
    let (error, retry) = fail.for_link(CredKind::AccessKey, false);
    assert_eq!(retry, Retry::Backoff);
    assert_eq!(error.status, Some(429));
    assert_eq!(error.retry_after, Some(Duration::from_secs(5)));

    assert_eq!(parse_retry_after("5"), Some(Duration::from_secs(5)));
    assert_eq!(parse_retry_after(" 12 "), Some(Duration::from_secs(12)));
    assert_eq!(parse_retry_after("86400"), Some(Duration::from_secs(300)));
    assert_eq!(parse_retry_after("Wed, 21 Oct 2026 07:28:00 GMT"), None);
    assert_eq!(parse_retry_after("-1"), None);
}

#[tokio::test]
async fn a_relay_refusing_the_upgrade_with_429_is_waited_for() {
    // A relay over its per-IP limits answers before the upgrade.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut buf).await;
        let answer = "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 5\r\n\
                      Cache-Control: no-store\r\nContent-Length: 0\r\n\r\n";
        let _ = tokio::io::AsyncWriteExt::write_all(&mut socket, answer.as_bytes()).await;
    });
    let Err(fail) = dial_with(
        &format!("ws://{addr}/v1/host"),
        control_config(),
        &Matcher::builder().build(),
    )
    .await
    else {
        panic!("the dial should be refused");
    };
    let (error, _) = fail.for_link(CredKind::AccessKey, false);
    assert_eq!(error.status, Some(429));
    assert_eq!(error.retry_after, Some(Duration::from_secs(5)));
    assert_eq!(fail.for_probe(), OwnRelayProblem::Unreachable);
}

#[test]
fn websocket_urls_and_loopback() {
    assert_eq!(
        ws_url("https://relay.example.com", "/v1/host").unwrap(),
        "wss://relay.example.com/v1/host"
    );
    assert_eq!(
        ws_url("https://relay.example.com:8443", "").unwrap(),
        "wss://relay.example.com:8443"
    );
    assert_eq!(
        ws_url("http://127.0.0.1:9000", "/v1/host").unwrap(),
        "ws://127.0.0.1:9000/v1/host"
    );
    assert!(ws_url("http://relay.example.com", "").is_err());
    assert!(ws_url("ftp://relay.example.com", "").is_err());

    assert!(is_loopback_origin("http://127.0.0.1:9000"));
    assert!(is_loopback_origin("http://127.5.0.1"));
    assert!(is_loopback_origin("http://localhost:3000"));
    assert!(is_loopback_origin("http://[::1]:3000"));
    assert!(!is_loopback_origin("http://10.0.0.1:3000"));
    assert!(!is_loopback_origin("http://localhost.example.com"));
    assert!(!is_loopback_origin("https://relay.example.com"));
    assert!(!is_loopback_origin("nonsense"));
}

#[test]
fn link_errors_and_credentials_do_not_print_secrets() {
    let credential = LinkCredential::AccessKey("crk_secret".into());
    assert!(!format!("{credential:?}").contains("crk_secret"));
    let error = LinkError::new(error_code::OTHER, "detail");
    assert_eq!(error.status, None);
    assert_eq!(error.with_status(4429).status, Some(4429));
    let error = LinkError::new(error_code::OTHER, "detail");
    assert_eq!(error.retry_after, None);
    let wait = Duration::from_secs(30);
    assert_eq!(error.clone().with_retry_after(wait).retry_after, Some(wait));
    assert_eq!(error.to_string(), "other: detail");
    assert_eq!(LinkError::new(error_code::OTHER, "").to_string(), "other");
}

#[test]
fn only_spacering_logins_offer_account_pairing() {
    let srn = hello_caps(&Credential::Srn {
        token: "t".into(),
    });
    let own = hello_caps(&Credential::AccessKey {
        key: "crk_x".into(),
    });
    // The four of every login, in their order, then `account`.
    assert_eq!(own, HOST_CAPS.map(str::to_string).to_vec());
    assert_eq!(&srn[..HOST_CAPS.len()], own.as_slice());
    assert_eq!(srn.len(), HOST_CAPS.len() + 1);
    assert_eq!(srn.last().map(String::as_str), Some("account"));
}

#[test]
fn hello_reports_what_this_host_understands() {
    assert!(HOST_CAPS.contains(&codeg_relay_proto::feature::DRAIN));
    assert!(HOST_CAPS.contains(&"auth-refresh"));
    let hello = serde_json::to_value(HostToRelay::Hello {
        v: codeg_relay_proto::PROTOCOL_VERSION,
        host_pk: "pk".into(),
        caps: HOST_CAPS.iter().map(|cap| cap.to_string()).collect(),
    })
    .unwrap();
    assert_eq!(hello["caps"].as_array().map(Vec::len), Some(HOST_CAPS.len()));
}

#[test]
fn a_login_attempt_fits_in_the_node_ready_time() {
    assert_eq!(LOGIN_ATTEMPT_TIMEOUT, Duration::from_secs(30));
    assert!(crate::relay::runtime::srn_nodes::NODE_READY_TIMEOUT > LOGIN_ATTEMPT_TIMEOUT);
}
