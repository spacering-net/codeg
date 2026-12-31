//! Golden fixtures of the agent contract (`codeg_protocol::agent`, task P3).
//!
//! Every `tests/fixtures/agent-contract/<contract>.<case>.json` reads into its
//! contract type and writes back value-equal; a case named `unknown…` holds a
//! variant this build doesn't know and must read into the catch-all; and every
//! event kind, item type, request payload, failure class, readiness state and
//! move plan has at least one fixture. The TS mirror's
//! `src/lib/agent-contract/fixtures.test.ts` reads the same files.

use std::collections::BTreeSet;
use std::path::PathBuf;

use codeg_protocol::agent::*;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agent-contract")
}

/// Every fixture as `(name without ".json", JSON)`, sorted by name.
fn fixtures() -> Vec<(String, Value)> {
    let mut out: Vec<(String, Value)> = std::fs::read_dir(fixture_dir())
        .expect("the fixture directory exists")
        .map(|entry| entry.expect("a readable directory entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| {
            let name = path
                .file_stem()
                .expect("a file name")
                .to_string_lossy()
                .into_owned();
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
            (name, value)
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(!out.is_empty(), "no fixtures in {}", fixture_dir().display());
    out
}

/// `("event", "item_upsert")` for `event.item_upsert`.
fn contract_and_case(name: &str) -> (&str, &str) {
    name.split_once('.')
        .unwrap_or_else(|| panic!("{name}: expected <contract>.<case>.json"))
}

fn is_unknown_case(name: &str) -> bool {
    contract_and_case(name).1.starts_with("unknown")
}

fn read<T: DeserializeOwned>(name: &str, value: &Value) -> T {
    serde_json::from_value(value.clone()).unwrap_or_else(|e| panic!("{name} doesn't read: {e}"))
}

fn round_trip<T: Serialize + DeserializeOwned>(name: &str, value: &Value) {
    let typed: T = read(name, value);
    let written =
        serde_json::to_value(&typed).unwrap_or_else(|e| panic!("{name} doesn't write: {e}"));
    assert_eq!(&written, value, "{name} changed on a round trip");
}

#[test]
fn every_known_fixture_round_trips() {
    for (name, value) in fixtures() {
        if is_unknown_case(&name) {
            continue;
        }
        let (contract, _) = contract_and_case(&name);
        match contract {
            "event" => round_trip::<EventEnvelope>(&name, &value),
            "item" => round_trip::<Item>(&name, &value),
            "request" => round_trip::<Request>(&name, &value),
            "answer" => round_trip::<RequestAnswer>(&name, &value),
            "failure" => round_trip::<Failure>(&name, &value),
            "readiness" => round_trip::<ReadinessSnapshot>(&name, &value),
            "sign_in" => round_trip::<SignInFlow>(&name, &value),
            "onboarding" => round_trip::<OnboardingState>(&name, &value),
            "trust_record" => round_trip::<TrustRecord>(&name, &value),
            "move_plan" => round_trip::<MovePlan>(&name, &value),
            "move_facts" => round_trip::<MoveFacts>(&name, &value),
            "move_outcome" => round_trip::<MoveOutcome>(&name, &value),
            "move_error" => round_trip::<MoveError>(&name, &value),
            "source" => round_trip::<SourceSummary>(&name, &value),
            "source_policy" => round_trip::<SourcePolicy>(&name, &value),
            "pick" => round_trip::<PickOutcome>(&name, &value),
            "stop" => round_trip::<ConversationStop>(&name, &value),
            "conversation_source" => round_trip::<ConversationSource>(&name, &value),
            "switch_option" => round_trip::<SwitchOption>(&name, &value),
            "agent_switch_options" => round_trip::<AgentSwitchOptions>(&name, &value),
            "option" => round_trip::<ConfigOption>(&name, &value),
            "setter" => round_trip::<SetterOutcome>(&name, &value),
            "initial_option" => round_trip::<InitialOption>(&name, &value),
            "initial_option_result" => round_trip::<InitialOptionResult>(&name, &value),
            "capabilities" => round_trip::<SessionCapabilities>(&name, &value),
            "dispatch" => round_trip::<DispatchOutcome>(&name, &value),
            "transcript_snapshot" => round_trip::<TranscriptSnapshot>(&name, &value),
            "transcript_page" => round_trip::<TranscriptPage>(&name, &value),
            "transcript_items" => round_trip::<TranscriptItems>(&name, &value),
            "snapshot_since" => round_trip::<SnapshotSince>(&name, &value),
            other => panic!("{name}: no contract type for {other:?}"),
        }
    }
}

#[test]
fn unknown_variants_read_into_the_catch_all() {
    for (name, value) in fixtures() {
        if !is_unknown_case(&name) {
            continue;
        }
        match name.as_str() {
            "event.unknown" => {
                let envelope: EventEnvelope = read(&name, &value);
                assert_eq!(envelope.seq, 14);
                assert_eq!(envelope.connection_id, "conn-1");
                assert!(matches!(envelope.event, AgentEvent::Unknown));
            }
            "item.unknown" => {
                let item: Item = read(&name, &value);
                assert_eq!(item.id.as_str(), "seg0:x:1");
                assert_eq!(item.status, ItemStatus::Completed);
                assert!(matches!(item.body, ItemBody::Unknown));
            }
            "item.unknown_canonical" => {
                let item: Item = read(&name, &value);
                match item.body {
                    ItemBody::ToolCall(call) => {
                        assert_eq!(call.name, "Teleport");
                        assert_eq!(call.canonical, ToolCanonical::Other);
                    }
                    other => panic!("{name}: expected a tool call, got {other:?}"),
                }
            }
            "request.unknown" => {
                let request: Request = read(&name, &value);
                assert_eq!(request.request_id.as_str(), "future:1");
                assert!(matches!(request.payload, RequestPayload::Unknown));
            }
            "request.unknown_subject" => {
                let request: Request = read(&name, &value);
                match request.payload {
                    RequestPayload::Approval { subject, .. } => {
                        assert_eq!(subject, ApprovalSubject::Unknown)
                    }
                    other => panic!("{name}: expected an approval, got {other:?}"),
                }
            }
            "failure.unknown" => {
                let failure: Failure = read(&name, &value);
                assert_eq!(failure.class, FailureClass::Other);
                assert_eq!(failure.message, "A class this build doesn't know");
            }
            "readiness.unknown_reason" => {
                let snapshot: ReadinessSnapshot = read(&name, &value);
                assert_eq!(
                    snapshot.launch,
                    LaunchState::Blocked {
                        reason: BlockReason::Unknown
                    }
                );
                assert_eq!(snapshot.advisories, vec![Advisory::Unknown]);
                assert_eq!(snapshot.fix, Some(ReadinessFix::Unknown));
            }
            "sign_in.unknown_failure" => {
                let flow: SignInFlow = read(&name, &value);
                assert_eq!(flow.failure, Some(SignInFailure::Unknown));
                assert_eq!(flow.error.as_deref(), Some("the moon was in the way"));
            }
            "move_plan.unknown" => {
                assert_eq!(read::<MovePlan>(&name, &value), MovePlan::Unknown);
            }
            "pick.unknown" => {
                assert_eq!(read::<PickOutcome>(&name, &value), PickOutcome::Unknown);
            }
            "dispatch.unknown" => {
                assert_eq!(
                    read::<DispatchOutcome>(&name, &value),
                    DispatchOutcome::Unknown
                );
            }
            other => panic!("{other}: an unknown-variant fixture with no expectation here"),
        }
    }
}

/// What builds before the sources wrote of a move: its rows and the items
/// saved with a conversation.
#[test]
fn a_boundary_of_an_earlier_build_still_reads() {
    let (name, value) = fixtures()
        .into_iter()
        .find(|(name, _)| name == "item.segment_boundary")
        .expect("the boundary's fixture");
    for (written, expected) in [
        ("manual", MoveReason::Manual),
        ("usage_limit_auto", MoveReason::Switched),
        ("instance_removed", MoveReason::Switched),
        ("usage_limit_manual", MoveReason::Answered),
    ] {
        let mut old = value.clone();
        let fields = old.as_object_mut().expect("an object");
        fields.retain(|field, _| !["because", "window", "model"].contains(&field.as_str()));
        fields.insert("reason".to_owned(), written.into());
        let item: Item = read(&name, &old);
        assert!(
            matches!(item.body, ItemBody::SegmentBoundary { reason, because: None, .. }
                if reason == expected),
            "{written}: {item:?}"
        );
    }
}

#[test]
fn every_variant_has_a_fixture() {
    let all = fixtures();
    let tags = |contract: &str, pointer: &str| -> BTreeSet<String> {
        all.iter()
            .filter(|(name, _)| contract_and_case(name).0 == contract && !is_unknown_case(name))
            .filter_map(|(_, value)| value.pointer(pointer)?.as_str().map(str::to_owned))
            .collect()
    };
    let expect = |contract: &str, pointer: &str, wanted: &[&str]| {
        let found = tags(contract, pointer);
        for tag in wanted {
            assert!(
                found.contains(*tag),
                "no {contract} fixture with {pointer} = {tag:?}"
            );
        }
    };

    expect(
        "event",
        "/type",
        &[
            "item.upsert",
            "item.append_text",
            "item.append_output",
            "item.close",
            "item.rebind",
            "turn.started",
            "turn.completed",
            "session.patch",
            "thread.reset",
            "thread.truncate",
            "request.open",
            "request.resolved",
            "request.withdrawn",
        ],
    );
    expect(
        "item",
        "/type",
        &[
            "user_message",
            "assistant_text",
            "reasoning",
            "tool_call",
            "plan",
            "todo",
            "image_generation",
            "subagent",
            "background_task",
            "delegation",
            "notice",
            "error",
            "segment_boundary",
            "unmodelled",
        ],
    );
    expect("request", "/type", &["approval", "question", "form", "url"]);
    expect(
        "request",
        "/subject",
        &["tool", "plan", "workspace_trust", "hooks"],
    );
    expect(
        "answer",
        "/type",
        &["option", "answers", "form", "accept", "decline"],
    );
    expect(
        "failure",
        "/class",
        &[
            "usage_limit",
            "rate_limited",
            "overloaded",
            "auth",
            "context",
            "transport",
            "request",
            "policy",
            "other",
        ],
    );
    expect("readiness", "/launch/type", &["ready", "checking", "blocked"]);
    expect(
        "readiness",
        "/install/type",
        &["idle", "queued", "installing", "failed"],
    );
    expect("readiness", "/auth", &["signed_in", "signed_out", "unknown"]);
    expect(
        "move_plan",
        "/type",
        &[
            "refuse",
            "resume_in_group",
            "copy_then_resume",
            "fresh_with_handoff",
            "resume_with_handoff",
        ],
    );
    expect(
        "source",
        "/source_type",
        &["own", "login", "provider", "built_in"],
    );
    expect("pick", "/type", &["picked", "ask_user", "no_source"]);
    expect("stop", "/phase", &["asking", "waiting"]);
    expect(
        "dispatch",
        "/type",
        &["rejected", "accepted", "admitted", "handled"],
    );

    for contract in [
        "event",
        "item",
        "request",
        "failure",
        "readiness",
        "move_plan",
        "pick",
        "dispatch",
    ] {
        assert!(
            all.iter()
                .any(|(name, _)| contract_and_case(name).0 == contract && is_unknown_case(name)),
            "no unknown-variant fixture for {contract}"
        );
    }
}
