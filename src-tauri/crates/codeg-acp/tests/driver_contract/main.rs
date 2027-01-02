//! The driver contract suite (DESIGN §11 "Driver contract suite", §2.1,
//! §2.3, §2.4, §16.1, §16.8, §16.9): one set of scenarios every driver must
//! pass, run here against `FakeDriver`.
//!
//! - `scenarios`: the scenario list, as data.
//! - `harness`: the seam a driver plugs into ([`harness::DriverUnderTest`],
//!   [`harness::SessionUnderTest`]) and the runner of each scenario, which
//!   plays Codeg's side and asks the adapter for the agent's.
//! - `host`: [`host::RecordingHost`], the shell, TurnController and
//!   RequestBroker as a driver sees them, logging every handle call in
//!   order and doing the broker's own withdrawals.
//! - `checks`: the rules, judged on that log.
//! - `fake_adapter`: `FakeDriver` scripted to play each scenario, and with
//!   a `Flaw` to break each rule; `self_test` proves the rules catch them.
//! - `parity`: beside the scenarios, the recordings played to the native
//!   drivers against the transcripts the CLIs wrote in the same sessions.
//!
//! # Plugging in a native driver
//!
//! A native driver (D2 Claude, D4 Codex, D7 Pi) adds a replay adapter: a
//! `DriverUnderTest` whose `open` creates the driver through
//! `create_driver` on a transport that replays `tests/recordings/<agent>/
//! <version>/…` instead of starting a CLI, and whose `SessionUnderTest::beat`
//! releases the recorded frames for that beat. `prepare` is usually a no-op
//! for a replay; `modes` lists both process modes for Codex. Then one test
//! per driver runs every entry of [`scenarios::SCENARIOS`] through
//! [`harness::run`], with tokio's clock paused, the way
//! `the_fake_driver_keeps_the_contract_in_every_scenario` does below.

#![cfg(feature = "test-utils")]

mod checks;
mod claude;
mod codex;
mod fake_adapter;
mod harness;
mod host;
mod opencode;
mod parity;
mod pi;
mod scenarios;
mod self_test;
mod zcode;

use codeg_acp::driver::fake::FakeOptional;
use codeg_acp::driver::{create_driver, DriverError};
use codeg_protocol::agent::{RewindSupport, SessionCapabilities};

use crate::codex::CodexUnderTest;
use crate::fake_adapter::{every_capability, launch, FakeFactory, FakeUnderTest};
use crate::harness::{DriverUnderTest, ProcessMode, FENCE};
use crate::host::RecordingHost;
use crate::opencode::OpenCodeUnderTest;
use crate::scenarios::{Grade, Scenario, TurnEndPath, SCENARIOS};
use crate::zcode::ZCodeUnderTest;

/// Pooled first: the Codex default.
const BOTH_MODES: [ProcessMode; 2] = [ProcessMode::Pooled, ProcessMode::PerConversation];

/// Play `scenarios` against `fake` and fail with every violation found.
async fn assert_keeps_contract(fake: &FakeUnderTest, scenarios: &[Scenario]) {
    let mut found = Vec::new();
    for &scenario in scenarios {
        match harness::run(fake, scenario).await {
            Ok(violations) => found.extend(violations),
            Err(why) => found.push(format!("{scenario:?} was skipped: {why}")),
        }
    }
    assert!(found.is_empty(), "{}", found.join("\n\n"));
}

#[tokio::test(start_paused = true)]
async fn the_fake_driver_keeps_the_contract_in_every_scenario() {
    let fake = FakeUnderTest::new(every_capability(), &BOTH_MODES);
    assert_keeps_contract(&fake, SCENARIOS).await;
}

/// D4: every scenario the Pi driver can play; the rest wait for D5's
/// requests (`pi::PiUnderTest::supports` says which and why).
#[tokio::test(start_paused = true)]
async fn the_pi_driver_keeps_the_contract_in_every_scenario_it_plays() {
    let pi = pi::PiUnderTest;
    let playable: Vec<Scenario> = SCENARIOS
        .iter()
        .copied()
        .filter(|scenario| pi.supports(*scenario).is_ok())
        .collect();
    assert!(playable.contains(&Scenario::TurnEnd(TurnEndPath::ProcessExit)));
    for grade in Grade::ALL {
        assert!(playable.contains(&Scenario::Dispatch(grade)), "{grade:?}");
    }
    let mut found = Vec::new();
    for scenario in playable {
        match harness::run(&pi, scenario).await {
            Ok(violations) => found.extend(violations),
            Err(why) => found.push(format!("{scenario:?} was skipped: {why}")),
        }
    }
    assert!(found.is_empty(), "{}", found.join("\n\n"));
}

#[tokio::test(start_paused = true)]
async fn the_codex_driver_keeps_the_contract_in_every_scenario_it_plays() {
    let codex = CodexUnderTest::default();
    let mut found = Vec::new();
    let mut skipped = Vec::new();
    for &scenario in SCENARIOS {
        if codex.supports(scenario).is_err() {
            skipped.push(scenario);
            continue;
        }
        match harness::run(&codex, scenario).await {
            Ok(violations) => found.extend(violations),
            Err(why) => found.push(format!("{scenario:?} was skipped: {why}")),
        }
    }
    assert_eq!(skipped, [Scenario::Dispatch(Grade::Handled)]);
    assert!(found.is_empty(), "{}", found.join("\n\n"));
}

#[tokio::test(start_paused = true)]
async fn the_opencode_driver_keeps_the_contract_in_every_scenario_it_plays() {
    let mut found = Vec::new();
    let mut skipped = Vec::new();
    for &scenario in SCENARIOS {
        if OpenCodeUnderTest.supports(scenario).is_err() {
            skipped.push(scenario);
            continue;
        }
        match harness::run(&OpenCodeUnderTest, scenario).await {
            Ok(violations) => found.extend(violations),
            Err(why) => found.push(format!("{scenario:?} was skipped: {why}")),
        }
    }
    let unplayable = [
        Scenario::Dispatch(Grade::Handled),
        Scenario::UpsertWithoutStart,
    ];
    assert_eq!(skipped, unplayable);
    assert!(found.is_empty(), "{}", found.join("\n\n"));
}

#[tokio::test(start_paused = true)]
async fn the_zcode_driver_keeps_the_contract_in_every_scenario_it_plays() {
    let zcode = ZCodeUnderTest::default();
    let mut found = Vec::new();
    let mut skipped = Vec::new();
    for &scenario in SCENARIOS {
        if zcode.supports(scenario).is_err() {
            skipped.push(scenario);
            continue;
        }
        match harness::run(&zcode, scenario).await {
            Ok(violations) => found.extend(violations),
            Err(why) => found.push(format!("{scenario:?} was skipped: {why}")),
        }
    }
    let unplayable = [
        Scenario::Dispatch(Grade::Handled),
        Scenario::UpsertWithoutStart,
    ];
    assert_eq!(skipped, unplayable);
    assert!(found.is_empty(), "{}", found.join("\n\n"));
}

#[tokio::test(start_paused = true)]
async fn every_scenario_runs_in_every_process_mode() {
    let fake = FakeUnderTest::new(every_capability(), &BOTH_MODES);
    assert_keeps_contract(&fake, &[Scenario::SiblingSurvivesClose]).await;
    // Two sessions per mode, each mode in turn.
    assert_eq!(
        fake.opened_modes(),
        [
            ProcessMode::Pooled,
            ProcessMode::Pooled,
            ProcessMode::PerConversation,
            ProcessMode::PerConversation,
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn accessors_are_some_exactly_when_declared() {
    let partial = SessionCapabilities {
        rewind: RewindSupport::Conversation,
        compact: true,
        async_tasks: true,
        ..SessionCapabilities::default()
    };
    for declared in [SessionCapabilities::default(), partial, every_capability()] {
        let fake = FakeUnderTest::new(declared, &[ProcessMode::PerConversation]);
        assert_keeps_contract(
            &fake,
            &[Scenario::CapabilityHonesty, Scenario::StuckDispatch],
        )
        .await;
    }
}

#[tokio::test]
async fn create_driver_refuses_a_declared_capability_without_its_method() {
    let host = RecordingHost::new(FENCE);
    let factory = FakeFactory::new(
        every_capability(),
        FakeOptional {
            goals: false,
            ..FakeOptional::ALL
        },
    );
    match create_driver(&factory, FENCE, launch(), host.context()).await {
        Err(DriverError::Capability(error)) => assert_eq!(error.capability, "goal"),
        Err(other) => panic!("expected a capability error, got {other}"),
        Ok(_) => panic!("created a driver that declares `goal` without its method"),
    }
}

#[test]
fn the_list_covers_every_turn_end_and_dispatch_grade() {
    for path in TurnEndPath::ALL {
        assert!(
            SCENARIOS.contains(&Scenario::TurnEnd(path)),
            "{path:?} is missing"
        );
    }
    for grade in Grade::ALL {
        assert!(
            SCENARIOS.contains(&Scenario::Dispatch(grade)),
            "{grade:?} is missing"
        );
    }
    for (at, scenario) in SCENARIOS.iter().enumerate() {
        assert!(
            !SCENARIOS[..at].contains(scenario),
            "{scenario:?} is listed twice"
        );
    }
}
