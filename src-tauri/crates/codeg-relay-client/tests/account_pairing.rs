//! Account pairing (protocol §5, §8.5, §9.2): the Device dials the
//! computer's relays with a SpaceRing pairing ticket, runs `Noise_IK`
//! against the computer's listed Noise key, and then pairs like a link
//! pairing. The relay in process does not admit account pairings, so a
//! stand-in relay does ([`FakeHost::account_relay`]); the device the Host
//! stores is then resumed through the relay in process, as the app does
//! afterwards.

mod support;

use std::time::Duration;

use codeg_relay_client::{
    begin_account_pairing, resume, AccountTarget, DeviceKey, Error, PairOptions, RelayRoute,
    Timings,
};
use codeg_relay_proto::{close, HostIdentity};
use support::*;

const TICKET: &str = "eyJhbGciOiJFZERTQSJ9.eyJzdWIiOiIxIn0.c2ln";

fn options() -> PairOptions {
    PairOptions {
        device_name: "Test Phone".into(),
        timings: Timings {
            stagger: Duration::from_millis(50),
            ..Timings::default()
        },
        ..PairOptions::default()
    }
}

fn route(id: &str, relay: &FakeAccountRelay) -> RelayRoute {
    RelayRoute {
        id: id.into(),
        url: relay.url.clone(),
    }
}

fn target(host: &FakeHost, key: &DeviceKey, relays: Vec<RelayRoute>) -> AccountTarget {
    AccountTarget {
        host_id: host.host_id(),
        host_noise_pk: host.noise_pk(),
        host_name: "Listed Name".into(),
        relays,
        ticket: TICKET.into(),
        device_key: key.clone(),
        shell_origin: Some(format!("https://{}.kr.relay.codeg.app", host.host_id())),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_allowed_account_pairing_stores_a_device_that_resumes() {
    let relay = start_relay().await;
    let mut host = FakeHost::start(&[&relay]).await;
    let key = DeviceKey::generate();
    host.expect_ticket(TICKET, &key.public_b64u());
    // The first node does not have the Host; the second admits the pairing.
    let elsewhere = host
        .account_relay(AccountRelayMode::Refuse(close::HOST_OFFLINE))
        .await;
    let admitting = host.account_relay(AccountRelayMode::Admit).await;
    let relays = vec![route("srn-a", &elsewhere), route("srn-b", &admitting)];
    let pairing = within(
        "the handshake",
        begin_account_pairing(target(&host, &key, relays), options()),
    )
    .await
    .expect("pairing starts");
    assert_eq!(pairing.host_name, HOST_NAME, "the computer names itself");
    // Both relays saw the ticket in the hello, on the computer's path.
    assert_eq!(elsewhere.tickets(), [TICKET]);
    assert_eq!(admitting.tickets(), [TICKET]);
    let path = format!("/v1/connect/{}", host.host_id());
    assert_eq!(admitting.paths(), [path]);
    let approval = host.approval().await;
    assert_eq!(approval.device_name, "Test Phone");
    approval.allow();
    let (credentials, tunnel) = within("the approval", pairing.wait_approval())
        .await
        .expect("approved");
    assert_eq!(credentials.host_id, host.host_id());
    assert_eq!(credentials.host_noise_pk, host.noise_pk());
    assert_eq!(
        credentials.shell_origin.as_deref(),
        Some(format!("https://{}.kr.relay.codeg.app", host.host_id()).as_str())
    );
    // `pair.ok` hands over the Host's own relay list.
    let urls: Vec<&str> = credentials.relays.iter().map(|r| r.url.as_str()).collect();
    assert_eq!(urls, [relay.origin()]);
    tunnel.close();
    // The stored device (tag, token, the key the ticket named) is the one
    // the Host keeps and syncs to its relays.
    let resumed = within("the resume", resume(&credentials))
        .await
        .expect("resumes through the Host's relay");
    assert_eq!(resumed.host_info().host_name, HOST_NAME);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ticket_the_host_refuses_asks_for_a_new_one() {
    let relay = start_relay().await;
    let mut host = FakeHost::start(&[&relay]).await;
    let key = DeviceKey::generate();
    // Issued for another device key: the Host refuses it before msg2.
    host.expect_ticket(TICKET, &DeviceKey::generate().public_b64u());
    let admitting = host.account_relay(AccountRelayMode::Admit).await;
    let error = within(
        "the refusal",
        begin_account_pairing(
            target(&host, &key, vec![route("srn-a", &admitting)]),
            options(),
        ),
    )
    .await
    .expect_err("refused");
    assert_eq!(error, Error::TicketRefused);
    assert!(host.approvals.try_recv().is_err(), "nobody was asked");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_spent_ticket_is_refused_the_second_time() {
    let relay = start_relay().await;
    let mut host = FakeHost::start(&[&relay]).await;
    let key = DeviceKey::generate();
    host.expect_ticket(TICKET, &key.public_b64u());
    let admitting = host.account_relay(AccountRelayMode::Admit).await;
    let relays = vec![route("srn-a", &admitting)];
    let first = within(
        "the first attempt",
        begin_account_pairing(target(&host, &key, relays.clone()), options()),
    )
    .await
    .expect("pairing starts");
    host.approval().await.deny();
    let denied = within("the decision", first.wait_approval())
        .await
        .expect_err("denied");
    assert_eq!(denied.code(), "denied");
    let again = within(
        "the second attempt",
        begin_account_pairing(target(&host, &key, relays), options()),
    )
    .await
    .expect_err("spent");
    assert_eq!(again, Error::TicketRefused);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_the_relays_say_reaches_the_app() {
    let relay = start_relay().await;
    let host = FakeHost::start(&[&relay]).await;
    let key = DeviceKey::generate();
    let cases = [
        (
            vec![close::HOST_OFFLINE, close::HOST_OFFLINE],
            Error::HostOffline,
        ),
        (
            vec![close::HOST_OFFLINE, close::HOST_OUTDATED],
            Error::HostOutdated,
        ),
        (vec![close::BAD_CREDENTIAL], Error::TicketRefused),
        // A relay before 0.1.4 reads the `account` hello as a protocol error.
        (vec![close::PROTOCOL, close::PROTOCOL], Error::RelayOutdated),
    ];
    for (codes, expected) in cases {
        let mut relays = Vec::new();
        for (index, code) in codes.iter().enumerate() {
            let refusing = host.account_relay(AccountRelayMode::Refuse(*code)).await;
            relays.push(route(&format!("srn-{index}"), &refusing));
        }
        let error = within(
            "the relays' answers",
            begin_account_pairing(target(&host, &key, relays), options()),
        )
        .await
        .expect_err("refused");
        assert_eq!(error, expected, "{codes:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_computer_that_is_not_the_listed_one_is_refused() {
    let relay = start_relay().await;
    let host = FakeHost::start(&[&relay]).await;
    let key = DeviceKey::generate();
    host.expect_ticket(TICKET, &key.public_b64u());
    let admitting = host.account_relay(AccountRelayMode::Admit).await;
    // The listed hostId is another identity's: msg2's `hostPk` does not
    // hash to it, even though the Noise key matched.
    let other = HostIdentity::generate().expect("identity").host_id();
    let mut wrong = target(&host, &key, vec![route("srn-a", &admitting)]);
    wrong.host_id = other;
    let error = within("the handshake", begin_account_pairing(wrong, options()))
        .await
        .expect_err("refused");
    // The fake computer asks its user right after msg2, as a real one
    // does; the phone walks away before any answer counts.
    assert_eq!(error, Error::HostIdentity);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unusable_target_fails_before_any_relay() {
    let relay = start_relay().await;
    let host = FakeHost::start(&[&relay]).await;
    let key = DeviceKey::generate();
    let mut bad = target(&host, &key, Vec::new());
    assert_eq!(
        begin_account_pairing(bad.clone(), options())
            .await
            .expect_err("no relay")
            .code(),
        "unreachable"
    );
    bad.host_id = "not-a-host-id".into();
    assert_eq!(
        begin_account_pairing(bad, options())
            .await
            .expect_err("bad id")
            .code(),
        "invalid_request"
    );
}
