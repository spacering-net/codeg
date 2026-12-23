//! A computer's relay connection (`relay::RelayConnection`) against an
//! in-process relay and a fake Host: what coming back to the app does with
//! the tunnel that was open.

#[path = "../../codeg-relay-client/tests/support/mod.rs"]
mod support;

use std::sync::Arc;
use std::time::Duration;

use codeg_mobile_core::relay::RelayConnection;
use codeg_relay_client::{begin_pairing, PairOptions};
use support::*;

const PATIENCE: Duration = Duration::from_millis(200);

async fn connected() -> (codeg_relay::LocalRelay, FakeHost, Arc<RelayConnection>) {
    let relay = start_relay().await;
    let mut host = FakeHost::start(&[&relay]).await;
    let link = host.pairing_link().await;
    let pairing = within("the handshake", begin_pairing(&link, PairOptions::default()))
        .await
        .expect("pairing starts");
    host.approval().await.allow();
    let (credentials, tunnel) = within("the approval", pairing.wait_approval())
        .await
        .expect("approved");
    // The Host says it is ready just before it takes a test's commands.
    within("the Host's end", async {
        while host.live_tunnels() == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
    let connection = RelayConnection::with_tunnel(credentials, tunnel, Arc::new(|_| {}));
    (relay, host, connection)
}

/// The Host stops answering on the tunnels open now.
async fn silence(host: &FakeHost) {
    host.tunnel_cmd(TunnelCmd::Silence);
    // It takes the command in turn with the tunnel's frames.
    tokio::time::sleep(Duration::from_millis(100)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tunnel_that_answers_stays() {
    let (_relay, _host, connection) = connected().await;
    let before = connection.current().expect("open");
    let (tunnel, new) = within("the check", connection.verified(PATIENCE))
        .await
        .expect("verified");
    assert!(!new);
    assert!(tunnel.same_as(&before));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_tunnel_is_replaced_before_it_times_out() {
    let (_relay, host, connection) = connected().await;
    let before = connection.current().expect("open");
    silence(&host).await;
    // An unanswered probe closes a tunnel after 5 s.
    let checked = tokio::time::timeout(Duration::from_secs(4), connection.verified(PATIENCE));
    let (tunnel, new) = checked.await.expect("in time").expect("verified");
    assert!(new);
    assert!(!tunnel.same_as(&before));
    within("the old tunnel's end", before.closed()).await;
    // Requests go by the new one.
    assert!(connection.current().expect("open").same_as(&tunnel));
    assert!(connection.tunnel().await.expect("open").same_as(&tunnel));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_tunnel_is_made_again_once_for_everyone() {
    let (_relay, host, connection) = connected().await;
    let before = connection.current().expect("open");
    host.tunnel_cmd(TunnelCmd::Close(1011));
    within("the end", before.closed()).await;
    let (a, b, c) = within("the resumes", async {
        tokio::join!(
            connection.verified(PATIENCE),
            connection.tunnel(),
            connection.tunnel()
        )
    })
    .await;
    let (a, b, c) = (a.expect("open").0, b.expect("open"), c.expect("open"));
    assert!(a.same_as(&b) && b.same_as(&c));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_s_resume_goes_on_when_its_request_is_given_up() {
    let (_relay, host, connection) = connected().await;
    let before = connection.current().expect("open");
    host.tunnel_cmd(TunnelCmd::Close(1011));
    within("the end", before.closed()).await;
    // Given up on right after it began.
    tokio::select! {
        biased;
        opened = connection.tunnel_for_page() => assert!(opened.is_ok()),
        () = tokio::time::sleep(Duration::from_millis(1)) => {}
    }
    within("the tunnel", async {
        while connection.current().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_computer_left_during_the_check_keeps_no_tunnel() {
    let (_relay, host, connection) = connected().await;
    silence(&host).await;
    let check = tokio::spawn({
        let connection = connection.clone();
        async move { connection.verified(PATIENCE).await }
    });
    // Past the patience: the new tunnel is being made, or just was.
    tokio::time::sleep(PATIENCE + Duration::from_millis(5)).await;
    connection.close();
    let _ = within("the check", check).await.expect("no panic");
    assert!(connection.current().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_computer_left_before_its_tunnel_answered_keeps_none() {
    let (_relay, host, connection) = connected().await;
    silence(&host).await;
    let check = tokio::spawn({
        let connection = connection.clone();
        async move { connection.verified(Duration::from_secs(5)).await }
    });
    // Within the patience: the check hears its tunnel end.
    tokio::time::sleep(Duration::from_millis(20)).await;
    connection.close();
    assert!(within("the check", check).await.expect("no panic").is_err());
    assert!(connection.current().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_opening_given_up_makes_no_tunnel() {
    let (_relay, host, connection) = connected().await;
    let before = connection.current().expect("open");
    host.tunnel_cmd(TunnelCmd::Close(1011));
    within("the end", before.closed()).await;
    let gave_up = tokio::time::timeout(Duration::from_micros(50), connection.tunnel()).await;
    assert!(gave_up.is_err());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(connection.current().is_none());
}

#[tokio::test]
async fn a_page_left_right_after_it_asked_gets_no_tunnel() {
    let (_relay, host, connection) = connected().await;
    let before = connection.current().expect("open");
    host.tunnel_cmd(TunnelCmd::Close(1011));
    within("the end", before.closed()).await;
    // One thread: polled once, the request has asked and its resume has not
    // begun.
    let mut asked = Box::pin(connection.tunnel_for_page());
    assert!(futures_util::poll!(&mut asked).is_pending());
    connection.close();
    assert!(within("the answer", asked).await.is_err());
    assert!(connection.current().is_none());
    // Opened again after that: that failure is not its own.
    assert!(within("the next", connection.tunnel()).await.is_ok());
}
