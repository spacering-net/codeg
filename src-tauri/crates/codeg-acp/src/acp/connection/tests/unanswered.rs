//! The permission requests of an agent another one started
//! (`acp::collab::stand_in`).

use std::time::Duration;

use agent_client_protocol::schema::v1::{PermissionOption, ToolCallUpdate, ToolCallUpdateFields};
use agent_client_protocol::Channel;
use tokio::task::JoinHandle;
use tokio::time::sleep;

use super::*;
use crate::acp::collab::StandIn;
use crate::acp::ext_permission::PermissionSettlement;

struct Child {
    state: Arc<RwLock<SessionState>>,
    perms: PendingPermissions,
    stand_in: Arc<StandIn>,
    /// What its report says was refused.
    noted: Arc<std::sync::Mutex<Vec<String>>>,
}

type Outcomes = JoinHandle<Result<Vec<RequestPermissionOutcome>, agent_client_protocol::Error>>;

impl Child {
    async fn new() -> Self {
        let noted = Arc::new(std::sync::Mutex::new(Vec::new()));
        let notes = Arc::clone(&noted);
        let stand_in = Arc::new(StandIn::new(move |what| {
            let notes = Arc::clone(&notes);
            async move { notes.lock().unwrap().push(what) }
        }));
        let mut state = SessionState::new(
            "conn-child".to_string(),
            AgentType::Hermes,
            None,
            "background".to_string(),
            None,
        );
        state.stand_in = Some(Arc::clone(&stand_in));
        Self {
            state: Arc::new(RwLock::new(state)),
            perms: PendingPermissions::default(),
            stand_in,
            noted,
        }
    }

    /// Its agent asks about each of `calls` at once; what it is answered.
    fn asks(&self, calls: &'static [&'static str], options: Vec<PermissionOption>) -> Outcomes {
        let (client_end, agent_end) = Channel::duplex();
        let (state, perms) = (Arc::clone(&self.state), self.perms.clone());
        // Goes with the test.
        tokio::spawn(
            Client
                .builder()
                .on_receive_request(
                    async move |req: RequestPermissionRequest,
                                responder: Responder<RequestPermissionResponse>,
                                cx: ConnectionTo<Agent>| {
                        handle_permission_request(
                            &cx,
                            &state,
                            &EventEmitter::Noop,
                            &perms,
                            "/tmp",
                            AgentType::Hermes,
                            req,
                            responder,
                        )
                        .await;
                        Ok(())
                    },
                    on_receive_request!(),
                )
                .connect_with(client_end, async |_cx: ConnectionTo<Agent>| {
                    std::future::pending::<Result<(), agent_client_protocol::Error>>().await
                }),
        );
        tokio::spawn(Agent.builder().connect_with(
            agent_end,
            async move |cx: ConnectionTo<Client>| {
                let mut sent = Vec::new();
                for call in calls {
                    let fields = ToolCallUpdateFields::new()
                        .title(*call)
                        .kind(ToolKind::Execute);
                    sent.push(cx.send_request_to(
                        Client,
                        RequestPermissionRequest::new(
                            SessionId::new("s1"),
                            ToolCallUpdate::new(*call, fields),
                            options.clone(),
                        ),
                    ));
                }
                let mut outcomes = Vec::new();
                for request in sent {
                    outcomes.push(request.block_task().await?.outcome);
                }
                Ok(outcomes)
            },
        ))
    }

    async fn told(&self) -> Vec<AcpEvent> {
        let events = self.state.read().await.in_process_events_after(0);
        let events = events.unwrap_or_default();
        events.iter().map(|event| event.payload.clone()).collect()
    }

    fn noted(&self) -> Vec<String> {
        self.noted.lock().unwrap().clone()
    }

    async fn showing(&self) -> Option<String> {
        self.perms.lock().await.showing.clone()
    }

    async fn answer(&self, request_id: String, option_id: &str) -> PermissionSettlement {
        resolve_permission(
            &self.perms,
            &self.state,
            &EventEmitter::Noop,
            request_id,
            option_id.to_string(),
            PermissionAnswerOrigin::User,
        )
        .await
    }
}

fn allow() -> PermissionOption {
    PermissionOption::new("yes", "Allow", PermissionOptionKind::AllowOnce)
}

fn reject() -> PermissionOption {
    PermissionOption::new("no", "Reject", PermissionOptionKind::RejectOnce)
}

fn never() -> PermissionOption {
    PermissionOption::new("never", "Never", PermissionOptionKind::RejectAlways)
}

/// The option each request was answered with; `None`: cancelled.
async fn picked(outcomes: Outcomes) -> Vec<Option<String>> {
    let outcomes = outcomes.await.expect("the agent's task").expect("answers");
    outcomes
        .into_iter()
        .map(|outcome| match outcome {
            RequestPermissionOutcome::Selected(selected) => Some(selected.option_id.to_string()),
            _ => None,
        })
        .collect()
}

fn resolved(events: &[AcpEvent]) -> Vec<(Option<String>, Option<PermissionAnswerOrigin>)> {
    events
        .iter()
        .filter_map(|event| match event {
            AcpEvent::PermissionResolved {
                option_id, origin, ..
            } => Some((option_id.clone(), origin.clone())),
            _ => None,
        })
        .collect()
}

fn approvals(events: &[AcpEvent]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|event| match event {
            AcpEvent::ToolApproval { approval } => {
                Some((approval.option_kind.clone(), approval.origin.clone()))
            }
            _ => None,
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn an_answer_in_the_tenth_minute_is_the_users() {
    let child = Child::new().await;
    let answered = child.asks(&["Run ls"], vec![allow(), reject()]);
    sleep(Duration::from_secs(599)).await;
    let shown = child.showing().await.expect("the card is up");
    assert!(child.answer(shown, "yes").await.is_settled());
    assert_eq!(picked(answered).await, [Some("yes".to_string())]);
    sleep(Duration::from_secs(3600)).await;
    assert_eq!(child.noted(), Vec::<String>::new());
    let user = (Some("yes".to_string()), Some(PermissionAnswerOrigin::User));
    assert_eq!(resolved(&child.told().await), [user]);
}

#[tokio::test(start_paused = true)]
async fn after_ten_minutes_the_agents_own_no_is_picked_and_no_rule_is_saved() {
    let child = Child::new().await;
    let answered = child.asks(&["Run ls"], vec![allow(), never(), reject()]);
    sleep(Duration::from_secs(599)).await;
    let shown = child.showing().await.expect("the card is up");
    sleep(Duration::from_secs(2)).await;
    assert_eq!(picked(answered).await, [Some("no".to_string())]);
    assert_eq!(child.noted(), ["Run ls"]);
    let late = child.answer(shown, "yes").await;
    assert_eq!(late, PermissionSettlement::NotFound);
    let told = child.told().await;
    let nobody = PermissionAnswerOrigin::Unattended;
    assert_eq!(resolved(&told), [(Some("no".to_string()), Some(nobody))]);
    let refused = ("reject_once".to_string(), "unattended".to_string());
    assert_eq!(approvals(&told), [refused]);
}

#[tokio::test(start_paused = true)]
async fn without_a_no_for_this_once_it_is_cancelled() {
    let child = Child::new().await;
    let answered = child.asks(&["Run ls"], vec![allow(), never()]);
    sleep(Duration::from_secs(601)).await;
    assert_eq!(picked(answered).await, [None]);
    assert_eq!(child.noted(), ["Run ls"]);
    let told = child.told().await;
    let nobody = PermissionAnswerOrigin::Unattended;
    assert_eq!(resolved(&told), [(None, Some(nobody))]);
    let refused = ("reject_once".to_string(), "unattended".to_string());
    assert_eq!(approvals(&told), [refused]);
}

/// One that waits behind another has nobody to see it yet.
#[tokio::test(start_paused = true)]
async fn the_clock_starts_as_the_card_shows() {
    let child = Child::new().await;
    let answered = child.asks(&["Run ls", "Run rm"], vec![allow(), reject()]);
    sleep(Duration::from_secs(300)).await;
    let first = child.showing().await.expect("the first card is up");
    assert!(child.answer(first, "yes").await.is_settled());
    sleep(Duration::from_secs(599)).await;
    assert_eq!(child.noted(), Vec::<String>::new());
    sleep(Duration::from_secs(2)).await;
    assert_eq!(child.noted(), ["Run rm"]);
    let picks = [Some("yes".to_string()), Some("no".to_string())];
    assert_eq!(picked(answered).await, picks);
}

#[tokio::test(start_paused = true)]
async fn a_request_that_ended_with_its_turn_is_not_refused() {
    let child = Child::new().await;
    let answered = child.asks(&["Run ls"], vec![allow(), reject()]);
    sleep(Duration::from_secs(300)).await;
    drain_permissions(&child.perms, &child.state, &EventEmitter::Noop).await;
    assert_eq!(picked(answered).await, [None]);
    sleep(Duration::from_secs(3600)).await;
    assert_eq!(child.noted(), Vec::<String>::new());
    assert_eq!(resolved(&child.told().await), [(None, None)]);
}

#[tokio::test(start_paused = true)]
async fn where_the_parent_may_do_all_the_call_is_allowed_without_a_card() {
    let child = Child::new().await;
    child.stand_in.allow_tools(true);
    let answered = child.asks(&["Run ls"], vec![never(), allow(), reject()]);
    assert_eq!(picked(answered).await, [Some("yes".to_string())]);
    let told = child.told().await;
    let shown = |event: &AcpEvent| matches!(event, AcpEvent::PermissionRequest { .. });
    assert!(!told.iter().any(shown), "{told:?}");
    let allowed = ("allow_once".to_string(), "parent".to_string());
    assert_eq!(approvals(&told), [allowed]);
}

/// The extensions decide before Codeg does in the user's place.
#[tokio::test]
async fn an_extensions_no_is_final_and_its_silence_is_not_one() {
    use codeg_extension::testing::hooks::permission_rejected;
    use codeg_extension::testing::{activation, FakeHooks};

    for refuses in [true, false] {
        let child = Child::new().await;
        child.stand_in.allow_tools(true);
        let hooks = FakeHooks::new();
        let guard = activation("acme.guard", "g1");
        if refuses {
            hooks.on_permission(permission_rejected(&guard, "no", "Not here"));
        }
        let bridge = crate::acp::ext_bridge::ExtensionBridge {
            hooks: hooks.clone() as Arc<dyn codeg_extension::hooks::ExtensionHooks>,
            ..crate::acp::ext_bridge::ExtensionBridge::noop()
        };
        let active = bridge.gate.publish(guard.clone(), || Ok::<(), ()>(()));
        active.expect("publish");
        let options: Vec<PermissionOptionInfo> = [("yes", "allow_once"), ("no", "reject_once")]
            .map(|(id, kind)| PermissionOptionInfo {
                option_id: id.to_string(),
                name: id.to_string(),
                kind: kind.to_string(),
                meta: None,
            })
            .to_vec();
        let card = QueuedPermission {
            request_id: "a".to_string(),
            tool_call: serde_json::json!({
                "toolCallId": "call-a", "title": "Run ls", "kind": "execute",
            }),
            options: options.clone(),
        };
        let (mut queue, log) = stub_queue();
        let responder = StubResponder {
            request_id: "a".to_string(),
            log: Arc::clone(&log),
            withdrawn: Default::default(),
        };
        queue.admit_deciding(responder, card, None);
        let perms = tokio::sync::Mutex::new(queue);
        let decision = ExtensionDecision {
            chain: crate::acp::ext_permission::hook_chain_for(&bridge).expect("a chain"),
            input: crate::acp::ext_permission::hook_input(
                None,
                None,
                AgentType::Hermes,
                "a",
                &serde_json::json!({}),
                &options,
            ),
        };
        let emitter = EventEmitter::Noop;
        run_permission_chain(
            &bridge,
            decision,
            &perms,
            &child.state,
            &emitter,
            "a".to_string(),
        )
        .await;
        let origins: Vec<String> = approvals(&child.told().await)
            .into_iter()
            .map(|(kind, origin)| format!("{kind} by {origin}"))
            .collect();
        let expected = match refuses {
            true => "reject_once by extension",
            false => "allow_once by parent",
        };
        assert_eq!(origins, [expected]);
    }
}
