//! The revocation gate's contract (plan §7.1, §7.7, §10.3, §11.4.1), through
//! the public API only.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use codeg_extension::error::ExtError;
use codeg_extension::gate::{
    Committed, ExpectedActivation, InFlightKind, PublishError, RevocationGate, RevokeError,
};
use codeg_extension::ids::{ActivationId, ActivationRef, InstanceId};
use codeg_extension::runtime::{LifecycleError, SwitchToken};

fn instance(id: &str) -> InstanceId {
    id.parse().expect("valid instance id")
}

fn activation_id(id: &str) -> ActivationId {
    ActivationId::new(id).expect("valid activation id")
}

fn activation(instance_id: &str, activation: &str) -> ActivationRef {
    ActivationRef::new(instance(instance_id), activation_id(activation))
}

fn publish(gate: &RevocationGate, reference: &ActivationRef) {
    gate.publish(reference.clone(), || Ok::<(), ExtError>(()))
        .expect("publish");
}

fn noop_commit(
    gate: &RevocationGate,
    deps: &[ActivationRef],
) -> Result<Committed<()>, codeg_extension::gate::CommitError<ExtError>> {
    gate.commit(deps, InFlightKind::HookResult, |_| Ok::<(), ExtError>(()))
}

#[test]
fn gate_commit_refuses_when_any_dependency_is_revoked() {
    let gate = RevocationGate::new();
    let a = activation("acme.a", "1");
    let b = activation("acme.b", "1");
    publish(&gate, &a);
    publish(&gate, &b);

    let revocation = gate
        .revoke(&b.instance, &ExpectedActivation::Current)
        .expect("revoke b");
    assert_eq!(revocation.activation(), Some(&b));

    let mut ran = false;
    let error = gate
        .commit(&[a.clone(), b.clone()], InFlightKind::HookResult, |_| {
            ran = true;
            Ok::<(), ExtError>(())
        })
        .expect_err("b is no longer current");
    assert!(!ran, "the effect must not run when a dependency is revoked");
    assert!(error.is_revoked());
    assert_eq!(error.revoked_activation(), Some(&b));
    assert_eq!(gate.in_flight(&a), 0);

    // Never published: refused the same way.
    assert!(noop_commit(&gate, &[activation("acme.c", "1")]).is_err());

    // Replaced: a new activation of the same instance does not revive the
    // old one.
    publish(&gate, &activation("acme.b", "2"));
    assert!(noop_commit(&gate, std::slice::from_ref(&b)).is_err());
    assert!(noop_commit(&gate, &[a, activation("acme.b", "2")]).is_ok());
}

#[test]
fn gate_effect_and_registration_share_one_critical_section() {
    let gate = Arc::new(RevocationGate::new());
    let a = activation("acme.a", "1");
    publish(&gate, &a);

    let (inside_tx, inside_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let committer = {
        let gate = Arc::clone(&gate);
        let a = a.clone();
        thread::spawn(move || {
            gate.commit(&[a], InFlightKind::ToolCall, |_| {
                inside_tx.send(()).expect("signal: effect running");
                release_rx.recv().expect("wait for release");
                Ok::<(), ExtError>(())
            })
            .map(Committed::into_parts)
        })
    };

    inside_rx.recv().expect("the effect started");
    // The effect is running under the read lock. A revocation started now
    // has to wait for the whole critical section, and must then find the
    // item that the same critical section registered.
    let revoker = {
        let gate = Arc::clone(&gate);
        let instance = a.instance.clone();
        thread::spawn(move || gate.revoke(&instance, &ExpectedActivation::Current))
    };
    release_tx.send(()).expect("release the effect");

    let (_, guard) = committer
        .join()
        .expect("committer thread")
        .expect("commit succeeded before the revocation");
    let revocation = revoker.join().expect("revoker thread").expect("revocation");
    assert_eq!(revocation.activation(), Some(&a));
    assert_eq!(
        revocation.len(),
        1,
        "the revocation must see the registered item"
    );
    assert_eq!(revocation.kinds(), [InFlightKind::ToolCall]);
    assert!(guard.is_cancelled());
    assert!(!gate.is_valid(&a));
}

#[tokio::test]
async fn gate_revoke_cancels_in_flight_items_and_waits_for_them() {
    let gate = Arc::new(RevocationGate::new());
    let a = activation("acme.a", "1");
    publish(&gate, &a);

    let (effect_token, guard) = gate
        .commit(std::slice::from_ref(&a), InFlightKind::ToolCall, |ticket| {
            Ok::<_, ExtError>(ticket.cancellation().clone())
        })
        .expect("commit")
        .into_parts();
    assert_eq!(gate.in_flight(&a), 1);

    let finished = Arc::new(AtomicBool::new(false));
    let worker = {
        let finished = Arc::clone(&finished);
        tokio::spawn(async move {
            guard.cancelled().await;
            // Wind the work down, then end the item.
            finished.store(true, Ordering::SeqCst);
            drop(guard);
        })
    };

    let report = gate
        .revoke_and_drain(
            &a.instance,
            &ExpectedActivation::Exactly(a.activation.clone()),
        )
        .await
        .expect("revoke");
    assert!(
        finished.load(Ordering::SeqCst),
        "drain returned before the in-flight item ended"
    );
    assert!(effect_token.is_cancelled());
    assert_eq!(report.revoked, Some(a.clone()));
    assert_eq!(report.drained, 1);
    assert_eq!(report.kinds, [InFlightKind::ToolCall]);
    worker.await.expect("worker");
    assert!(!gate.is_valid(&a));
    assert_eq!(gate.in_flight(&a), 0);
}

#[test]
fn gate_revoke_with_mismatched_expected_activation_revokes_nothing() {
    let gate = RevocationGate::new();
    let a1 = activation("acme.a", "1");
    publish(&gate, &a1);
    let committed = noop_commit(&gate, std::slice::from_ref(&a1)).expect("commit");

    let error = gate
        .revoke(
            &a1.instance,
            &ExpectedActivation::Exactly(activation_id("2")),
        )
        .expect_err("expected another activation");
    assert_eq!(
        error,
        RevokeError::NotCurrent {
            instance: a1.instance.clone(),
            expected: activation_id("2"),
            current: Some(a1.activation.clone()),
        }
    );
    assert!(gate.is_valid(&a1));
    assert!(!committed.guard.is_cancelled());
    assert_eq!(gate.in_flight(&a1), 1);

    // Nothing current: an exact expectation fails, `Current` is a no-op.
    let idle = instance("acme.b");
    let error = gate
        .revoke(&idle, &ExpectedActivation::Exactly(activation_id("1")))
        .expect_err("nothing is current");
    assert!(matches!(
        error,
        RevokeError::NotCurrent { current: None, .. }
    ));
    let nothing = gate
        .revoke(&idle, &ExpectedActivation::Current)
        .expect("no-op");
    assert!(nothing.activation().is_none());
    assert!(nothing.is_empty());
}

#[test]
fn gate_revoke_and_concurrent_commits_do_not_deadlock() {
    const COMMITTERS: usize = 4;
    const COMMITS: usize = 500;
    const ROUNDS: usize = 200;

    let gate = Arc::new(RevocationGate::new());
    let target = instance("acme.a");
    publish(
        &gate,
        &ActivationRef::new(target.clone(), activation_id("g0")),
    );

    let (done_tx, done_rx) = mpsc::channel::<&'static str>();
    let mut workers = Vec::new();
    for _ in 0..COMMITTERS {
        let gate = Arc::clone(&gate);
        let target = target.clone();
        let done = done_tx.clone();
        workers.push(thread::spawn(move || {
            for _ in 0..COMMITS {
                let Some(current) = gate.current(&target) else {
                    continue;
                };
                let reference = ActivationRef::new(target.clone(), current);
                // A commit racing a revocation may fail; it must never hang.
                if let Ok(committed) = noop_commit(&gate, std::slice::from_ref(&reference)) {
                    drop(committed);
                }
            }
            done.send("committer").expect("report");
        }));
    }
    {
        let gate = Arc::clone(&gate);
        let target = target.clone();
        let done = done_tx.clone();
        workers.push(thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("runtime");
            for round in 1..=ROUNDS {
                runtime
                    .block_on(gate.revoke_and_drain(&target, &ExpectedActivation::Current))
                    .expect("revoke");
                let next = ActivationRef::new(target.clone(), activation_id(&format!("g{round}")));
                gate.publish(next, || Ok::<(), ExtError>(()))
                    .expect("publish");
            }
            done.send("revoker").expect("report");
        }));
    }
    drop(done_tx);

    for _ in 0..=COMMITTERS {
        done_rx
            .recv_timeout(Duration::from_secs(60))
            .expect("a worker did not finish: the gate deadlocked");
    }
    for worker in workers {
        worker.join().expect("worker panicked");
    }
    let last = activation_id(&format!("g{ROUNDS}"));
    assert_eq!(gate.current(&target), Some(last));
}

#[tokio::test]
async fn gate_item_shared_by_two_activations_is_drained_by_either() {
    let gate = RevocationGate::new();
    let a = activation("acme.a", "1");
    let b = activation("acme.b", "1");
    publish(&gate, &a);
    publish(&gate, &b);
    let committed = noop_commit(&gate, &[a.clone(), b.clone()]).expect("commit");

    let first = gate
        .revoke(&a.instance, &ExpectedActivation::Current)
        .expect("revoke a");
    let second = gate
        .revoke(&b.instance, &ExpectedActivation::Current)
        .expect("revoke b");
    assert_eq!(first.len(), 1);
    assert_eq!(second.len(), 1, "revoking b still finds the item");
    assert!(committed.guard.is_cancelled());

    drop(committed);
    assert_eq!(first.drain().await.drained, 1);
    assert_eq!(second.drain().await.drained, 1);
    assert_eq!(gate.in_flight(&a), 0);
    assert_eq!(gate.in_flight(&b), 0);
}

#[test]
fn gate_effect_error_registers_nothing_and_keeps_the_activation() {
    let gate = RevocationGate::new();
    let a = activation("acme.a", "1");
    publish(&gate, &a);
    let error = gate
        .commit(std::slice::from_ref(&a), InFlightKind::ToolCall, |_| {
            Err::<(), _>(ExtError::rate_limited("queue full"))
        })
        .expect_err("the effect failed");
    assert!(!error.is_revoked());
    assert_eq!(
        error.into_effect_error().map(|e| e.code),
        Some(codeg_extension::error::ExtErrorCode::RateLimited)
    );
    assert_eq!(gate.in_flight(&a), 0);
    assert!(gate.is_valid(&a));
}

#[test]
fn gate_publish_after_the_switch_token_was_revoked_publishes_nothing() {
    let gate = RevocationGate::new();
    let token = SwitchToken::new(instance("acme.a"));
    let a = activation("acme.a", "1");

    token.revoke();
    let error = gate
        .publish(a.clone(), || token.check())
        .expect_err("the switch lost ownership");
    assert!(matches!(
        error,
        PublishError::Rejected(LifecycleError::SwitchRevoked { .. })
    ));
    assert!(!gate.is_valid(&a));

    // With a valid token the same publication goes through, and a second one
    // for the instance is refused until the first is revoked.
    let fresh = SwitchToken::new(instance("acme.a"));
    gate.publish(a.clone(), || fresh.check())
        .expect("publish with a valid token");
    assert!(gate.is_valid(&a));
    let again = gate
        .publish(activation("acme.a", "2"), || fresh.check())
        .expect_err("already active");
    assert!(matches!(again, PublishError::AlreadyActive { .. }));
}

#[tokio::test]
async fn gate_drain_waits_only_for_items_of_the_revoked_activation() {
    let gate = RevocationGate::new();
    let a = activation("acme.a", "1");
    let b = activation("acme.b", "1");
    publish(&gate, &a);
    publish(&gate, &b);
    let of_a = noop_commit(&gate, std::slice::from_ref(&a)).expect("commit a");
    let of_b = noop_commit(&gate, std::slice::from_ref(&b)).expect("commit b");

    let revocation = gate
        .revoke(&a.instance, &ExpectedActivation::Current)
        .expect("revoke a");
    assert!(of_a.guard.is_cancelled());
    assert!(!of_b.guard.is_cancelled());
    drop(of_a);
    // Returns although b's item is still in flight.
    let report = revocation.drain().await;
    assert_eq!(report.drained, 1);
    assert!(gate.is_valid(&b));
    assert_eq!(gate.in_flight(&b), 1);
}
