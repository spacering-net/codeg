//! The requests of a hosted agent that another agent started: nobody may be
//! there to answer them (`acp::collab::stand_in`).
//!
//! Each is looked after from its open to its end. The clock is that one open's
//! ([`Claim`]): an answer, a withdrawal or another generation ends what it was
//! for, and it finds nothing when it goes off. It is written down nowhere, as
//! the request doesn't outlive the process either.

use std::convert::Infallible;
use std::sync::{Arc, OnceLock, Weak};

use codeg_extension::gate::{InFlight, InFlightKind};
use codeg_extension::hooks::{AskReason, HookDeps};
use codeg_extension::ActivationRef;
use codeg_protocol::agent::{
    AnswerOrigin, CancelCause, Item, Request, RequestAnswer, RequestPayload,
};
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::RwLock;
use tokio::time::Instant;

use super::feed::asked_call;
use super::{contract_permission_origin, native_request, ConnectionShell, Published, SettleOnDrop};
use crate::acp::collab::stand_in::{
    allowance, governed, in_words, once, StandIn, ANSWER_WITHIN, REFUSED,
};
use crate::acp::connection::hosted::permission_option;
use crate::acp::emit::emit_with_state;
use crate::acp::ext_bridge::ExtensionBridge;
use crate::acp::ext_permission::{
    announce_deciding, answered_notice, ask_notice, chain_outcome, hook_chain_for, hook_input,
    input_cannot_allow, installed_bridge, refused_answer, refused_notice, ChainOutcome,
    QueuedRequestState,
};
use crate::acp::session_state::SessionState;
use crate::acp::types::{AcpEvent, PermissionAnswerOrigin, PermissionOptionInfo};
use crate::driver::broker::{AnswerRoute, Answered, Claim, Delivery, RequestBroker};
use crate::driver::AgentDriver;
use crate::web::event_bridge::EventEmitter;

/// Looks after the requests of one driver. Keeps none of the connection alive.
#[derive(Clone)]
pub(super) struct Lookout {
    stand_in: Arc<StandIn>,
    requests: Weak<RequestBroker>,
    published: Weak<Published>,
    state: Weak<RwLock<SessionState>>,
    /// Set once it is created.
    driver: Arc<OnceLock<Weak<dyn AgentDriver>>>,
    /// The connection's: a driver may open a request off a task that others
    /// share, or off no runtime at all.
    runtime: Handle,
}

/// Who answers a request that may be allowed in the user's place.
enum Decision {
    /// Codeg, or an extension.
    Answer {
        option_id: String,
        /// An extension's words for a rejection.
        reason: Option<String>,
        origin: PermissionAnswerOrigin,
        /// The extensions it rests on: good while they are all active.
        deps: HookDeps,
    },
    /// The user.
    Ask,
}

/// What came of an answer on its way to the broker.
enum Claimed {
    Taken(Box<Answered>),
    /// The request is over, or has its answer.
    Over,
    /// An extension it rests on is gone.
    Stale,
}

impl Lookout {
    /// For the next driver of `shell`; `None` when someone started the
    /// conversation themselves.
    pub(super) async fn of(
        shell: &ConnectionShell,
        state: &Arc<RwLock<SessionState>>,
    ) -> Option<Self> {
        let stand_in = state.read().await.stand_in.clone()?;
        Some(Self {
            stand_in,
            requests: Arc::downgrade(&shell.requests),
            published: Arc::downgrade(&shell.published),
            state: Arc::downgrade(state),
            driver: Arc::default(),
            runtime: Handle::current(),
        })
    }

    pub(super) fn answers_to(&self, driver: &Arc<dyn AgentDriver>) {
        let _ = self.driver.set(Arc::downgrade(driver));
    }

    /// Whether `request` may get its answer without the user: it is to be
    /// opened unseen, until that is decided.
    pub(super) fn may_answer(&self, request: &Request) -> bool {
        self.stand_in.allows_tools() && once(request).is_some()
    }

    /// The driver opened `request`, as `claim`; `unseen`: see
    /// [`Self::may_answer`].
    pub(super) fn opened(&self, claim: Claim, request: Request, unseen: bool) {
        let this = self.clone();
        let mut until = Instant::now() + ANSWER_WITHIN;
        self.runtime.spawn(async move {
            if unseen {
                if this.answered(claim, &request).await {
                    return;
                }
                let Some(requests) = this.requests.upgrade() else {
                    return;
                };
                requests.show(claim);
                until = Instant::now() + ANSWER_WITHIN;
            }
            tokio::time::sleep_until(until).await;
            this.refuse(claim).await;
        });
    }

    /// Have the open `claim` answered by an extension, or by Codeg. `false`:
    /// the user is to answer it.
    async fn answered(&self, claim: Claim, request: &Request) -> bool {
        let (Some(state), Some(published)) = (self.state.upgrade(), self.published.upgrade())
        else {
            return true;
        };
        let call = asked_call(request, self.item(request).as_ref());
        let emitter = published
            .emitter
            .get()
            .cloned()
            .unwrap_or(EventEmitter::Noop);
        let bridge = installed_bridge();
        let decision = decide(bridge, &state, &emitter, request, &call).await;
        let Decision::Answer {
            option_id,
            reason,
            origin,
            deps,
        } = decision
        else {
            return false;
        };
        let answer = RequestAnswer::Option {
            option_id: option_id.clone(),
            feedback: reason.clone(),
        };
        let by = contract_permission_origin(&origin);
        let taken = match self.claim(bridge, claim, answer, by, deps.as_slice()) {
            Claimed::Taken(taken) => taken,
            Claimed::Over => return true,
            Claimed::Stale => return false,
        };
        if !self.deliver(*taken, false).await {
            // The agent may ask again right away, which is the user's to
            // answer then.
            self.stand_in.allow_tools(false);
            return true;
        }
        if let PermissionAnswerOrigin::Extension { instance } = &origin {
            let RequestPayload::Approval { options, .. } = &request.payload else {
                return true;
            };
            let picked = options.iter().find(|option| option.option_id == option_id);
            let picked = picked.map(permission_option);
            let notice = answered_notice(instance, picked.as_ref(), reason.as_deref());
            emit_with_state(&state, &emitter, AcpEvent::SessionNotice { notice }).await;
        }
        true
    }

    /// Nobody answered the open `claim` in time.
    async fn refuse(&self, claim: Claim) {
        let answer = RequestAnswer::Decline { feedback: None };
        let claimed = self.claim(None, claim, answer, AnswerOrigin::Unattended, &[]);
        if let Claimed::Taken(taken) = claimed {
            self.stand_in.refused(self.what(&taken.request)).await;
            self.deliver(*taken, true).await;
        }
    }

    fn claim(
        &self,
        bridge: Option<&ExtensionBridge>,
        claim: Claim,
        answer: RequestAnswer,
        origin: AnswerOrigin,
        deps: &[ActivationRef],
    ) -> Claimed {
        let Some(requests) = self.requests.upgrade() else {
            return Claimed::Over;
        };
        let take = || requests.answer_open(claim, answer, origin);
        let taken = match bridge.filter(|_| !deps.is_empty()) {
            // In one step with the look at whether they are still active.
            Some(bridge) => {
                let take = |_: &InFlight| Ok::<_, Infallible>(take());
                match bridge.gate.commit(deps, InFlightKind::HookResult, take) {
                    Ok(committed) => committed.into_value(),
                    Err(_) => return Claimed::Stale,
                }
            }
            None => take(),
        };
        taken.map_or(Claimed::Over, |taken| Claimed::Taken(Box::new(taken)))
    }

    /// Hand the agent the answer that won; `refuses`: what refuses it this once,
    /// whatever that is. Whether the agent has it.
    async fn deliver(&self, taken: Answered, refuses: bool) -> bool {
        let AnswerRoute::Driver { fence, claim } = taken.route else {
            return true;
        };
        let (Some(requests), Some(published)) = (self.requests.upgrade(), self.published.upgrade())
        else {
            return false;
        };
        let mut settle = SettleOnDrop {
            requests,
            claim: Some(claim),
        };
        let driver = self.driver.get().and_then(Weak::upgrade);
        let native = native_request(&taken.request.request_id);
        let (Some(driver), Some((_, native))) = (driver, native) else {
            settle.settle(Delivery::Failed(CancelCause::SessionEnded));
            return false;
        };
        let result = match refuses {
            true => driver.refuse_once(fence, &native, REFUSED).await,
            false => driver.respond(fence, &native, taken.answer).await,
        };
        match &result {
            // Before its open goes out, with its end.
            Ok(()) if !refuses => {
                if let Some(feed) = published.feed.get() {
                    feed.unasked(taken.request.request_id.clone());
                }
            }
            Ok(()) => {}
            Err(error) => tracing::warn!(target: "codeg_lib::driver::shell::unanswered",
                %error, "[shell] a request of an agent's agent was not answered"),
        }
        settle.settle(Delivery::of(&result));
        result.is_ok()
    }

    /// The item `request` is about.
    fn item(&self, request: &Request) -> Option<Item> {
        let published = self.published.upgrade()?;
        let id = request.item_id.as_ref()?;
        published.read(|transcript| transcript.item(id).cloned())
    }

    /// `request` in a line of the agent's report.
    fn what(&self, request: &Request) -> String {
        in_words(request, self.item(request).as_ref())
    }
}

/// Who answers `request`, about the call `call`: as for an ACP agent
/// (`acp::ext_permission`), an explicit policy comes first, which hears of it as
/// the user does, then the extensions, and Codeg only where none of them has a
/// word to say.
async fn decide(
    bridge: Option<&ExtensionBridge>,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    request: &Request,
    call: &Value,
) -> Decision {
    let Some(option_id) = allowance(state, request).await else {
        return Decision::Ask;
    };
    let RequestPayload::Approval { options, .. } = &request.payload else {
        return Decision::Ask;
    };
    let options: Vec<PermissionOptionInfo> = options.iter().map(permission_option).collect();
    let id = request.request_id.as_str();
    let input = {
        let state = state.read().await;
        announce_deciding(&state.connection_id, id, call, &options);
        let (conversation, folder) = (state.conversation_id, state.folder_id);
        hook_input(conversation, folder, state.agent_type, id, call, &options)
    };
    let parents = |option_id, deps| Decision::Answer {
        option_id,
        reason: None,
        origin: PermissionAnswerOrigin::Parent,
        deps,
    };
    let chain = bridge.and_then(|bridge| hook_chain_for(bridge).map(|chain| (bridge, chain)));
    let Some((bridge, chain)) = chain else {
        return parents(option_id, HookDeps::new());
    };
    let cut = input_cannot_allow(&input);
    let result = chain.run(input).await;
    let (outcome, failed) = chain_outcome(&result);
    let cannot_allow = cut.is_some() || failed.is_some();
    if !result.deps.iter().all(|dep| bridge.gate.is_valid(dep)) {
        return Decision::Ask;
    }
    let notice = match outcome {
        ChainOutcome::Answer {
            option_id,
            origin,
            reason,
        } => {
            let asked = QueuedRequestState {
                offered: &options,
                chain_running: false,
                cannot_allow,
                under_explicit_policy: governed(&*state.read().await),
            };
            match refused_answer(Some(bridge), &origin, &option_id, Some(asked)) {
                None => {
                    return Decision::Answer {
                        option_id,
                        reason,
                        origin,
                        deps: result.deps,
                    }
                }
                Some(why) => match &origin {
                    PermissionAnswerOrigin::Extension { instance } => {
                        Some(refused_notice(instance, &why))
                    }
                    _ => None,
                },
            }
        }
        ChainOutcome::Ask {
            reason: AskReason::NoDecision,
        } if !cannot_allow => {
            // The user may have been given back their say meanwhile.
            return match allowance(state, request).await {
                Some(option_id) => parents(option_id, result.deps),
                None => Decision::Ask,
            };
        }
        ChainOutcome::Ask { reason } => ask_notice(&reason),
    };
    if let Some(notice) = notice {
        emit_with_state(state, emitter, AcpEvent::SessionNotice { notice }).await;
    }
    Decision::Ask
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::sync::Mutex;
    use std::time::Duration;

    use codeg_protocol::agent::{AgentEvent, RequestId, RespondOutcome};
    use tokio::sync::mpsc;
    use tokio::time::sleep;

    use super::super::testing::{
        approval, eventually, every_capability, host_launch, session_state, FakeFactory, Wire,
    };
    use super::super::{lock, request_id_for, Reconnect};
    use super::*;
    use crate::acp::connection::ConnectionCommand;
    use crate::acp::types::AcpEvent;
    use crate::driver::fake::{FakeCall, FakeCommand, FakeDriver, FakeStep};
    use crate::driver::DriverError;

    struct Rig {
        shell: ConnectionShell,
        factory: Arc<FakeFactory>,
        state: Arc<RwLock<SessionState>>,
        stand_in: Arc<StandIn>,
        /// What the report says was refused.
        noted: Arc<Mutex<Vec<String>>>,
        wire: Mutex<Wire>,
    }

    impl Rig {
        /// The driver opens a tool approval under `id`; its published id.
        async fn asks(&self, driver: &Arc<FakeDriver>, id: &str) -> RequestId {
            let (asking, request) = (Arc::clone(driver), approval(id, None));
            tokio::spawn(async move { asking.play(vec![FakeStep::OpenRequest(request)]).await });
            let published = request_id_for(self.shell.current(), &RequestId::new(id));
            eventually("the request is open", || {
                let open = self.shell.transcript_snapshot().open_requests;
                open.iter().any(|request| request.request_id == published)
            })
            .await;
            published
        }

        fn noted(&self) -> Vec<String> {
            lock(&self.noted).clone()
        }

        fn ended(&self) -> Vec<AgentEvent> {
            let mut events = lock(&self.wire).events();
            events.retain(|event| {
                matches!(
                    event,
                    AgentEvent::RequestResolved { .. } | AgentEvent::RequestWithdrawn { .. }
                )
            });
            events
        }

        async fn told(&self) -> Vec<AcpEvent> {
            let events = self.state.read().await.in_process_events_after(0);
            let events = events.unwrap_or_default();
            events.iter().map(|event| event.payload.clone()).collect()
        }
    }

    /// `test` on a hosted connection of an agent another one started.
    async fn on_child<F: Future<Output = ()>>(test: impl FnOnce(Arc<Rig>, Arc<FakeDriver>) -> F) {
        let (tx, rx) = mpsc::channel(16);
        let (emitter, wire) = Wire::new();
        let noted = Arc::new(Mutex::new(Vec::new()));
        let notes = Arc::clone(&noted);
        let stand_in = Arc::new(StandIn::new(move |what| {
            let notes = Arc::clone(&notes);
            async move { lock(&notes).push(what) }
        }));
        let state = session_state("conn-child");
        state.write().await.stand_in = Some(Arc::clone(&stand_in));
        let rig = Arc::new(Rig {
            shell: ConnectionShell::new("conn-child", rx),
            factory: FakeFactory::new(every_capability()),
            state,
            stand_in,
            noted,
            wire: Mutex::new(wire),
        });
        let launch = host_launch(Arc::clone(&rig.factory), Arc::clone(&rig.state), emitter);
        let testing = async {
            let driver = rig.factory.driver(0).await;
            eventually("the session is open", || {
                rig.shell.transcript_snapshot().session.session_id.is_some()
            })
            .await;
            test(Arc::clone(&rig), driver).await;
            tx.send(ConnectionCommand::Disconnect).await.unwrap();
        };
        let (result, ()) = tokio::join!(rig.shell.host(launch), testing);
        result.expect("a clean end");
    }

    fn allow() -> RequestAnswer {
        RequestAnswer::Option {
            option_id: "allow".to_owned(),
            feedback: None,
        }
    }

    /// What the agent was answered.
    fn answers(driver: &FakeDriver) -> Vec<RequestAnswer> {
        let commands = driver.commands().into_iter();
        commands
            .filter_map(|command| match command {
                FakeCommand::Respond { answer, .. } => Some(answer),
                _ => None,
            })
            .collect()
    }

    fn refused(id: RequestId) -> AgentEvent {
        AgentEvent::RequestResolved {
            request_id: id,
            answer: RequestAnswer::Decline { feedback: None },
            origin: Some(AnswerOrigin::Unattended),
        }
    }

    fn refusal() -> RequestAnswer {
        RequestAnswer::Decline {
            feedback: Some(REFUSED.to_owned()),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_in_the_tenth_minute_is_the_users() {
        on_child(|rig, driver| async move {
            let id = rig.asks(&driver, "r1").await;
            sleep(Duration::from_secs(599)).await;
            let given = rig.shell.respond(&id, allow(), AnswerOrigin::User).await;
            assert_eq!(given.unwrap(), RespondOutcome::Applied);
            sleep(Duration::from_secs(3600)).await;
            assert_eq!(answers(&driver), vec![allow()]);
            assert_eq!(rig.noted(), Vec::<String>::new());
            let resolved = AgentEvent::RequestResolved {
                request_id: id,
                answer: allow(),
                origin: Some(AnswerOrigin::User),
            };
            assert_eq!(rig.ended(), vec![resolved]);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn after_ten_minutes_it_is_refused_once_and_the_turn_goes_on() {
        on_child(|rig, driver| async move {
            let id = rig.asks(&driver, "r1").await;
            sleep(Duration::from_secs(601)).await;
            assert_eq!(answers(&driver), vec![refusal()]);
            assert_eq!(rig.noted(), vec!["Run `ls`?".to_owned()]);
            assert_eq!(rig.ended(), vec![refused(id.clone())]);
            assert!(!driver.commands().contains(&FakeCommand::Cancel));

            // Too late, and too late again.
            let late = rig.shell.respond(&id, allow(), AnswerOrigin::User).await;
            assert_eq!(late.unwrap(), RespondOutcome::AlreadyResolved);
            sleep(Duration::from_secs(3600)).await;
            assert_eq!(answers(&driver).len(), 1);
            assert_eq!(rig.noted().len(), 1);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn the_clock_is_the_requests_own_not_its_ids() {
        on_child(|rig, driver| async move {
            rig.asks(&driver, "r1").await;
            sleep(Duration::from_secs(300)).await;
            let gone = FakeStep::Withdraw(RequestId::new("r1"), CancelCause::AgentWithdrew);
            driver.play(vec![gone]).await;
            // Another request, under the id of the first.
            rig.asks(&driver, "r1").await;
            sleep(Duration::from_secs(400)).await;
            assert_eq!(answers(&driver), Vec::new());
            assert_eq!(rig.noted(), Vec::<String>::new());
            sleep(Duration::from_secs(300)).await;
            assert_eq!(answers(&driver), vec![refusal()]);
            assert_eq!(rig.noted().len(), 1);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_went_with_its_session_is_not_refused() {
        on_child(|rig, driver| async move {
            rig.asks(&driver, "r1").await;
            sleep(Duration::from_secs(300)).await;
            rig.shell.reconnect(Reconnect::default()).await.unwrap();
            let next = rig.factory.driver(1).await;
            sleep(Duration::from_secs(3600)).await;
            assert_eq!(answers(&driver), Vec::new());
            assert_eq!(answers(&next), Vec::new());
            assert_eq!(rig.noted(), Vec::<String>::new());

            // The next session's are looked after as well.
            rig.asks(&next, "r1").await;
            sleep(Duration::from_secs(601)).await;
            assert_eq!(answers(&next), vec![refusal()]);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn where_the_parent_may_do_all_a_tool_call_is_allowed_and_nobody_told_it_waits() {
        on_child(|rig, driver| async move {
            rig.stand_in.allow_tools(true);
            let asking = FakeStep::OpenRequest(approval("r1", None));
            // Goes on once it is answered.
            driver.play(vec![asking]).await;
            sleep(Duration::from_secs(1)).await;
            assert_eq!(answers(&driver), vec![allow()]);
            let resolved = AgentEvent::RequestResolved {
                request_id: request_id_for(rig.shell.current(), &RequestId::new("r1")),
                answer: allow(),
                origin: Some(AnswerOrigin::Parent),
            };
            assert_eq!(rig.ended(), vec![resolved]);
            let told = rig.told().await;
            let waits = |event: &AcpEvent| matches!(event, AcpEvent::PermissionRequest { .. });
            assert!(!told.iter().any(waits), "{told:?}");
            assert_eq!(rig.noted(), Vec::<String>::new());
        })
        .await;
    }

    /// A headless run's policy hears of what is asked, and answers it.
    #[tokio::test(start_paused = true)]
    async fn an_explicit_policy_comes_first() {
        on_child(|rig, driver| async move {
            rig.stand_in.allow_tools(true);
            rig.state.write().await.cli_run = Some(crate::cli_run::CliRunTag {
                run_id: "run-1".to_owned(),
                policy: crate::cli_run::PermissionPolicy::Deny,
                depth: 0,
            });
            rig.asks(&driver, "r1").await;
            sleep(Duration::from_secs(60)).await;
            assert_eq!(answers(&driver), Vec::new());
            let told = rig.told().await;
            let waits = |event: &AcpEvent| matches!(event, AcpEvent::PermissionRequest { .. });
            assert!(told.iter().any(waits), "{told:?}");
        })
        .await;
    }

    /// The extensions decide before Codeg does, and the user is only left out
    /// where one of the two answers.
    #[tokio::test]
    async fn an_extension_is_heard_before_codeg_allows() {
        use codeg_extension::hooks::{CannotAllowReason, PermissionHookResult};
        use codeg_extension::testing::hooks::permission_rejected;
        use codeg_extension::testing::{activation, FakeHooks};

        let state = session_state("conn-child");
        let stand_in = StandIn::new(|_| async {});
        stand_in.allow_tools(true);
        state.write().await.stand_in = Some(Arc::new(stand_in));
        let guard = activation("acme.guard", "g1");
        let failed = CannotAllowReason::ExtensionFailed {
            instance: guard.instance.clone(),
        };
        let request = approval("r1", None);
        let call = asked_call(&request, None);
        for (says, active, answer) in [
            (
                PermissionHookResult::default(),
                true,
                Some(("allow", "parent")),
            ),
            (
                permission_rejected(&guard, "deny", "Not here"),
                true,
                Some(("deny", "extension")),
            ),
            // It was switched off meanwhile: whatever it said, the user decides.
            (permission_rejected(&guard, "deny", "Not here"), false, None),
            (
                PermissionHookResult {
                    cannot_allow: Some(failed),
                    ..PermissionHookResult::default()
                },
                true,
                None,
            ),
        ] {
            let hooks = FakeHooks::new();
            hooks.on_permission(says);
            let bridge = ExtensionBridge {
                hooks: hooks.clone() as Arc<dyn codeg_extension::hooks::ExtensionHooks>,
                ..ExtensionBridge::noop()
            };
            if active {
                let published = bridge.gate.publish(guard.clone(), || Ok::<(), ()>(()));
                published.expect("publish");
            }
            let noop = EventEmitter::Noop;
            let decision = decide(Some(&bridge), &state, &noop, &request, &call).await;
            let given = match &decision {
                Decision::Answer {
                    option_id, origin, ..
                } => Some((option_id.as_str(), origin.kind())),
                Decision::Ask => None,
            };
            assert_eq!(given, answer);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_allowance_the_agent_never_got_leaves_the_next_to_the_user() {
        on_child(|rig, driver| async move {
            rig.stand_in.allow_tools(true);
            driver.fail_next(FakeCall::Respond, DriverError::Closed);
            let (asking, request) = (Arc::clone(&driver), approval("r1", None));
            tokio::spawn(async move { asking.play(vec![FakeStep::OpenRequest(request)]).await });
            eventually("it is given up", || !rig.stand_in.allows_tools()).await;
            rig.asks(&driver, "r2").await;
            sleep(Duration::from_secs(60)).await;
            assert_eq!(answers(&driver).len(), 1, "r2 waits for the user");
        })
        .await;
    }
}
