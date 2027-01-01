//! The stops end to end on fake conversations: what the user, or whoever waits
//! on the turn, gets to see.

use std::sync::Arc;

use chrono::Duration;
use codeg_protocol::agent::{
    AgentInstanceId, Carried, ConversationStop, Failure, FailureClass, LimitKind, OutReason,
    PickReason, SourceOut, StopAction, StopOwner, StopPhase, StopReason, StopRef, SwitchStart,
    WhenOut,
};
use futures::future::FutureExt;
use sea_orm::Set;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::TryRecvError;

use super::continuation::text;
use super::engine::SPACING;
use super::testing::{
    calm, down, id, in_hours, limit, switch, until, FakeLive, Play, Stage, KIND, MODEL, ONE, THREE,
    TWO,
};
use super::{MenuPick, CONTINUATION_MESSAGE, RESET_MESSAGE};
use crate::acp::prompt_admission::PromptSource;
use crate::db::service::agent_instance_service::{self, InstancePatch, NewInstance};
use crate::db::service::agent_setting_service::{self, ProviderBindingColumns};
use crate::db::service::conversation_source_service::{self, NextSource};
use crate::db::service::model_provider_service;
use crate::models::agent::AgentType;
use crate::models::model_provider::ProviderProtocol;
use crate::sources::switch::SwitchError;
use crate::sources::{list, out, route, testing as sources};
use crate::usage_limits::Exhaustion;

fn refused(sent: bool) -> SwitchError {
    SwitchError::Failed {
        message: "it didn't start".to_owned(),
        failure: None,
        sent,
    }
}

fn went_well(attempt: u32) -> (u32, StopReason, Option<Failure>) {
    (attempt, StopReason::EndTurn, None)
}

/// Why `slug` is passed over, as everyone else sees it.
async fn why_out(stage: &Stage, slug: &str) -> Option<OutReason> {
    let route = route::route_of(&stage.db, stage.dir.path(), &id(slug)).await;
    out::find(&id(slug), route.as_ref(), |_| false).map(|out| out.reason)
}

fn waiting_for_answer(live: &FakeLive) -> bool {
    live.turns.status().waits_for_answer()
}

// ── By the rules ────────────────────────────────────────────────────────

#[tokio::test]
async fn a_used_up_source_is_left_within_the_same_turn() {
    let mut stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(Some(in_hours(2))))]);
    let turn = live.say("fix it");

    // One turn, which took longer.
    assert_eq!(live.end().await, went_well(2));
    // The history holds the message: it isn't sent again.
    assert_eq!(
        live.said(),
        [
            (id(ONE), "fix it".to_owned()),
            (id(TWO), CONTINUATION_MESSAGE.to_owned()),
        ]
    );
    assert_eq!(stage.on(&live).await, id(TWO));
    stage.is_over(&live).await;
    {
        let script = stage.script();
        let [request] = script.switches.as_slice() else {
            panic!("{:?}", script.switches);
        };
        assert_eq!(request.to, id(TWO));
        assert_eq!(request.model.as_deref(), Some(MODEL));
        assert_eq!(request.expected_turn, Some(turn));
        assert!(!request.stop_background);
        assert_eq!(
            request.reason,
            PickReason::Switched {
                from: id(ONE),
                because: OutReason::UsageLimit,
            }
        );
    }
    let told = stage.told();
    assert!(told.contains(&i64::from(live.conversation_id)), "{told:?}");
}

/// Nothing but the stop's end tells it from one that never stopped: it stays
/// until the attempt that goes on says something.
#[tokio::test]
async fn a_stop_stays_until_something_comes_of_going_on() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None)), Play::Silent]);
    live.say("fix it");
    until("it goes on", || live.said().len() == 2).await;
    calm().await;
    let stop = stage.stop_of(live.conversation_id).await.expect("still there");
    assert_eq!(stop.phase, StopPhase::Taken);
    assert_eq!(stop.error, None);
    live.speaks();
    stage.is_over(&live).await;
    assert!(live.completed().is_empty(), "it works on");
}

#[tokio::test]
async fn a_message_that_was_not_taken_goes_word_for_word() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Rejects(limit(Some(in_hours(2))))]);
    live.say("fix it");
    assert_eq!(live.end().await, went_well(2));
    let sent = live.sent();
    assert_eq!(sent[1].text, "fix it");
    assert_eq!(sent[1].on, id(TWO));
    // The same message still, not another one.
    assert_eq!(sent[1].op_id, sent[0].op_id);
}

/// A new session is given the history without the message it stopped at. One
/// that was answered is in there.
#[tokio::test]
async fn a_new_session_is_told_the_message() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    stage.script().carried = Some(Carried::Recent);
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(live.said()[1], (id(TWO), "fix it".to_owned()));
    assert_eq!(live.sent().len(), 2);

    let live = stage.open(ONE).await;
    live.plays([Play::WorksThenFails(limit(None))]);
    live.say("fix it");
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(live.said()[1], (id(TWO), CONTINUATION_MESSAGE.to_owned()));
}

#[tokio::test]
async fn what_may_have_got_lost_is_never_sent_without_the_user() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    let live = stage.open(ONE).await;
    live.plays([Play::FailsUnsure(limit(Some(in_hours(2))))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    calm().await;
    assert_eq!(live.sent().len(), 1);
    assert!(stage.answer(&stop, switch(TWO)).await.done);
    assert_eq!(live.end().await, went_well(2));
}

#[tokio::test]
async fn the_next_one_is_tried_when_one_does_not_start() {
    let stage = Stage::new(&[ONE, TWO, THREE]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    let signed_out = SwitchError::Gone(OutReason::SignedOut);
    stage.script().refusals.extend([signed_out]);
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    assert_eq!(live.end().await, went_well(2));
    let tried: Vec<_> = stage.script().switches.iter().map(|to| to.to.clone()).collect();
    assert_eq!(tried, [id(TWO), id(THREE)]);
}

#[tokio::test]
async fn one_that_is_used_up_too_is_left_in_turn() {
    let stage = Stage::new(&[ONE, TWO, THREE]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None)), Play::Fails(limit(None))]);
    live.say("fix it");
    assert_eq!(live.end().await, went_well(3));
    assert_eq!(stage.on(&live).await, id(THREE));

    // One that did some work has nothing to do with the stop before.
    let live = stage.open(TWO).await;
    let failures = [limit(None), limit(None), limit(None)];
    live.plays(failures.map(Play::WorksThenFails));
    live.say("fix it");
    assert_eq!(live.end().await, went_well(4));
    let on: Vec<_> = live.said().into_iter().map(|(on, _)| on).collect();
    assert_eq!(on, [id(TWO), id(ONE), id(TWO), id(ONE)]);
}

/// Each source once: then it asks, and says why the last one didn't work.
#[tokio::test]
async fn once_all_were_tried_it_asks() {
    let stage = Stage::new(&[ONE, TWO, THREE]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    let live = stage.open(ONE).await;
    stage.script().refusals.extend([refused(false), refused(false)]);
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert_eq!(stop.instance, id(ONE));
    assert_eq!(stop.error.as_deref(), Some("it didn't start"));
    assert_eq!(stage.script().switches.len(), 2);
    assert!(live.completed().is_empty());
}

#[tokio::test]
async fn one_that_may_have_got_the_message_is_the_last_one_tried() {
    let stage = Stage::new(&[ONE, TWO, THREE]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    stage.script().refusals.extend([refused(true)]);
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert_eq!(stage.script().switches.len(), 1);
    // The one it was tried on is offered after the others.
    let offers: Vec<_> = stop.offers.into_iter().map(|offer| offer.instance).collect();
    assert_eq!(offers, [id(THREE), id(TWO)]);

    // Nobody is there to ask: it ends, and doesn't wait to send it again.
    stage.script().refusals.extend([refused(true)]);
    let failure = limit(Some(in_hours(2)));
    let work = stage.open_as(ONE, true).await;
    work.plays([Play::Fails(failure.clone())]);
    work.say("fix it");
    work.ends_with(&failure).await;
}

#[tokio::test]
async fn one_that_is_to_stay_asks() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    let live = stage.open(ONE).await;
    stage.change(&live, |row| row.instance_pinned = Set(true)).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert_eq!(stop.offers.len(), 1);
    assert!(stage.script().switches.is_empty());
}

/// What started it names its source: it waits where a time is known, and ends
/// where none is.
#[tokio::test]
async fn work_fixed_to_one_source_is_never_switched() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    let waits = stage.open_as(ONE, true).await;
    stage.is_there_for(&waits, PickReason::Fixed).await;
    waits.plays([Play::Fails(limit(Some(in_hours(2))))]);
    waits.say("fix it");
    stage.waits(&waits).await;

    let failure = limit(None);
    let ends = stage.open_as(ONE, true).await;
    stage.is_there_for(&ends, PickReason::Fixed).await;
    ends.plays([Play::Fails(failure.clone())]);
    ends.say("fix it");
    ends.ends_with(&failure).await;
    assert!(stage.script().switches.is_empty());

    // What a person picked isn't fixed.
    let live = stage.open(ONE).await;
    stage.is_there_for(&live, PickReason::ByHand).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    assert_eq!(live.end().await, went_well(2));
}

#[tokio::test]
async fn told_to_stop_it_ends_with_its_failure() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::Stop).await;
    let failure = limit(Some(in_hours(2)));
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(failure.clone())]);
    live.say("fix it");
    live.ends_with(&failure).await;
    assert_eq!(stage.stop_of(live.conversation_id).await, None);
    assert_eq!(live.sent().len(), 1);
}

/// What was picked for the next message goes before the rules, and is not
/// replaced by them.
#[tokio::test]
async fn the_one_picked_for_the_next_message_takes_over() {
    let stage = Stage::new(&[ONE, TWO, THREE]).await;
    let live = stage.open(ONE).await;
    stage.pick_next(&live, THREE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(stage.on(&live).await, id(THREE));
    assert!(!stage.has_next(&live).await);
    assert_eq!(stage.script().switches[0].reason, PickReason::ByHand);

    stage.when_out(WhenOut::SwitchInOrder).await;
    let live = stage.open(ONE).await;
    stage.script().switches.clear();
    stage.script().refusals.extend([refused(false)]);
    stage.pick_next(&live, THREE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert_eq!(stop.error.as_deref(), Some("it didn't start"));
    assert_eq!(stage.script().switches.len(), 1);
}

#[tokio::test]
async fn a_history_it_cannot_read_goes_on_with_less() {
    let unreadable = Failure {
        history_incompatible: true,
        ..Failure::new(FailureClass::Request, "invalid_encrypted_content")
    };
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.script().less = Some(Carried::Recent);
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(unreadable.clone())]);
    live.say("fix it");
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(live.said()[1], (id(ONE), "fix it".to_owned()));

    // Nothing lower is left.
    stage.script().less = None;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(unreadable.clone())]);
    live.say("fix it");
    live.ends_with(&unreadable).await;

    // It did something already, which it might do again.
    stage.script().less = Some(Carried::Recent);
    let live = stage.open(ONE).await;
    live.plays([Play::WorksThenFails(unreadable.clone())]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert_eq!(live.sent().len(), 1);
    assert!(stage.answer(&stop, StopAction::Retry).await.done);
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(live.said()[1], (id(ONE), RESET_MESSAGE.to_owned()));

    // What runs in the background doesn't hold it up for ever either.
    let live = stage.open(ONE).await;
    let dev = vec!["dev server".to_owned()];
    stage.script().tasks.insert(live.conversation_id, dev);
    live.plays([Play::Fails(unreadable)]);
    live.say("fix it");
    stage.waits_for_tasks(&live).await;
    stage.later(Duration::minutes(11));
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(live.told_stopped(), ["dev server"]);
}

// ── Why ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn throttling_is_a_limit_only_when_one_read_says_so() {
    let throttled = Failure {
        class: FailureClass::RateLimited,
        ..limit(None)
    };
    let binding = throttled.limit.as_ref().unwrap().credential_binding.clone();
    let stage = Stage::new(&[ONE, TWO]).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(throttled.clone())]);
    live.say("fix it");
    live.ends_with(&throttled).await;
    assert_eq!(stage.script().reads, std::slice::from_ref(&binding));

    let reset = in_hours(3);
    let known = Exhaustion::Exhausted { until: Some(reset) };
    stage.script().usage.insert(binding, known);
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(throttled)]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert_eq!(stop.reason, OutReason::UsageLimit);
    assert_eq!(stop.until, Some(reset));
    assert!(stage.answer(&stop, StopAction::Cancel).await.done);
    let (_, _, failure) = live.end().await;
    assert_eq!(failure.map(|failure| failure.class), Some(FailureClass::UsageLimit));
}

/// One service, whatever key goes there: the next one is with somebody else.
#[tokio::test]
async fn a_service_that_is_down_is_passed_over_with_all_its_sources() {
    let stage = Stage::new(&[ONE]).await;
    let same_host = "stops-same-host";
    let route = route::route_of(&stage.db, stage.dir.path(), &id(ONE)).await;
    let host = route.and_then(|route| route.base_url).expect("its address");
    let conn = &stage.db.conn;
    let protocol = ProviderProtocol::AnthropicMessages;
    let provider =
        model_provider_service::create_single(conn, same_host, protocol, &host, "sk-another").await;
    let binding = ProviderBindingColumns {
        provider_id: Some(provider.id),
        protocol: Some(protocol.as_str().to_owned()),
        model: None,
    };
    let source = NewInstance::provider(KIND, same_host, binding);
    agent_instance_service::create(conn, source).await.unwrap();
    sources::add(&stage.db, KIND, TWO).await;

    stage.when_out(WhenOut::SwitchInOrder).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(down())]);
    live.say("fix it");
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(stage.on(&live).await, id(TWO));
    assert_eq!(why_out(&stage, same_host).await, Some(OutReason::ServiceDown));
    assert_eq!(why_out(&stage, TWO).await, None);

    // A turn there that goes through says that it is back.
    let live = stage.open(same_host).await;
    live.say("are you there");
    live.end().await;
    assert_eq!(why_out(&stage, ONE).await, None);
}

#[tokio::test]
async fn an_empty_balance_is_kept_and_has_no_reset() {
    let mut empty = limit(Some(in_hours(1)));
    if let Some(hit) = &mut empty.limit {
        hit.kind = LimitKind::Credits;
    }
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::WaitForReset).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(empty)]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert_eq!(stop.reason, OutReason::NoBalance);
    assert_eq!(stop.until, None);
    assert_eq!(why_out(&stage, ONE).await, Some(OutReason::NoBalance));
    // "Try again" is the user's word that there is money.
    assert!(stage.answer(&stop, StopAction::Retry).await.done);
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(live.said()[1], (id(ONE), RESET_MESSAGE.to_owned()));
    assert_eq!(why_out(&stage, ONE).await, None);
}

/// A list on screen shows what is passed over; a turn like any other is no news.
#[tokio::test]
async fn open_lists_hear_when_a_source_goes_out_and_comes_back() {
    let mut stage = Stage::new(&[ONE, TWO]).await;
    let live = stage.open(ONE).await;
    stage.lists_told();
    live.plays([Play::Fails(down())]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert_eq!(stage.lists_told(), 1);
    assert!(stage.answer(&stop, StopAction::Retry).await.done);
    assert_eq!(live.end().await, went_well(2));
    stage.is_over(&live).await;
    calm().await;
    assert_eq!(stage.lists_told(), 1);

    let live = stage.open(ONE).await;
    live.say("and this");
    live.end().await;
    calm().await;
    assert_eq!(stage.lists_told(), 0);
}

/// How the list of its agent has `id`.
async fn listed_out(stage: &Stage, id: &AgentInstanceId) -> Option<SourceOut> {
    let lists = list::kind_sources(&stage.db, stage.dir.path(), Some(id.kind())).await;
    let list = lists.unwrap().remove(0);
    let source = list.sources.into_iter().find(|source| source.id == *id);
    source.expect("it is listed").out
}

/// Nothing else happens when the time is up. A service is down for every agent
/// that goes there, and back for them, too.
#[tokio::test]
async fn every_list_with_a_service_that_was_down_has_it_back() {
    for shared in [true, false] {
        let mut stage = Stage::new(&[ONE]).await;
        let (one, codex) = (id(ONE), AgentType::Codex);
        let elsewhere = sources::add(&stage.db, codex, "elsewhere").await;
        let conn = &stage.db.conn;
        for (kind, home) in [(KIND, "CLAUDE_CONFIG_DIR"), (codex, "CODEX_HOME")] {
            let env = serde_json::json!({ home: stage.dir.path().join(home) }).to_string();
            agent_setting_service::update_preferences(conn, kind, true, Some(env))
                .await
                .unwrap();
        }
        let route = route::route_of(&stage.db, stage.dir.path(), &one).await;
        let host = route.as_ref().and_then(|route| route.base_url.clone());
        let mut lists = vec!["claude_code"];
        let mut on_it = vec![one.clone()];
        if shared {
            let url = format!("{}/v1", host.expect("its address"));
            let (slug, protocol) = ("same", ProviderProtocol::OpenaiResponses);
            let provider =
                model_provider_service::create_single(conn, slug, protocol, &url, "sk-same").await;
            let binding = ProviderBindingColumns {
                provider_id: Some(provider.id),
                protocol: Some(protocol.as_str().to_owned()),
                model: None,
            };
            let source = NewInstance::provider(codex, slug, binding);
            on_it.push(agent_instance_service::create(conn, source).await.unwrap().id);
            lists.push("codex");
        }

        let live = stage.open(ONE).await;
        stage.kinds_told();
        live.plays([Play::Fails(down())]);
        live.say("fix it");
        stage.asks(&live).await;
        assert_eq!(stage.kinds_told(), lists);
        for id in &on_it {
            assert_eq!(listed_out(&stage, id).await, Some(SourceOut::ServiceDown), "{id}");
        }
        calm().await;
        assert_eq!(stage.lists_told(), 0);

        out::end_pause(&one, route.as_ref());
        let mut told = Vec::new();
        until("they hear of the end", || {
            told.extend(stage.kinds_told());
            told.len() >= lists.len()
        })
        .await;
        assert_eq!(told, lists);
        on_it.push(elsewhere);
        for id in &on_it {
            assert_eq!(listed_out(&stage, id).await, None, "{id}");
        }
        calm().await;
        assert_eq!(stage.lists_told(), 0, "once is enough");
    }
}

/// The conversation says where it is only once the first message there got
/// through: what fails before that is still that source's.
#[tokio::test]
async fn a_failure_is_of_the_source_it_happened_on() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let live = stage.open(ONE).await;
    live.runs_on(TWO);
    live.plays([Play::Fails(down())]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert_eq!(stage.on(&live).await, id(ONE));
    assert_eq!(stop.instance, id(TWO));
    assert_eq!(why_out(&stage, TWO).await, Some(OutReason::ServiceDown));
    assert_eq!(why_out(&stage, ONE).await, None);
    assert!(stage.answer(&stop, StopAction::Retry).await.done);
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(live.said()[1].0, id(TWO));
}

/// The session there is has the key that was refused.
#[tokio::test]
async fn after_a_refused_key_the_same_source_is_opened_again() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(Failure::new(FailureClass::Auth, "invalid key"))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert_eq!(stop.reason, OutReason::KeyRefused);
    assert!(stage.answer(&stop, StopAction::Retry).await.done);
    assert_eq!(live.end().await, went_well(2));
    let script = stage.script();
    assert_eq!(script.switches.len(), 1);
    assert_eq!(script.switches[0].to, id(ONE));
}

// ── Asking ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn it_asks_and_goes_on_with_the_answer() {
    let stage = Stage::new(&[ONE, TWO, THREE]).await;
    let reset = in_hours(2);
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(Some(reset)))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert_eq!(stop.instance, id(ONE));
    assert_eq!(stop.reason, OutReason::UsageLimit);
    assert_eq!(stop.until, Some(reset));
    assert_eq!(stop.owner, None);
    let offers: Vec<_> = stop.offers.iter().map(|offer| offer.instance.clone()).collect();
    assert_eq!(offers, [id(TWO), id(THREE)]);
    assert_eq!(stop.offers[0].carried, Carried::Native);
    assert_eq!(stop.offers[0].model, None);
    // Nobody hears that the turn ended, and nothing is sent.
    until("it rests", || waiting_for_answer(&live)).await;
    assert!(live.completed().is_empty());
    assert_eq!(live.sent().len(), 1);

    let answer = stage.answer(&stop, switch(THREE)).await;
    assert!(answer.done);
    assert_eq!(answer.conversation_id, live.conversation_id);
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(stage.on(&live).await, id(THREE));
    assert_eq!(stage.script().switches[0].reason, PickReason::ByHand);
    stage.is_over(&live).await;
    // The card on another device is late.
    assert!(!stage.answer(&stop, switch(TWO)).await.done);
}

#[tokio::test]
async fn with_one_source_it_can_only_try_again_or_wait() {
    let stage = Stage::new(&[ONE]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert!(stop.offers.is_empty());
    // It isn't known until when.
    let answer = stage.answer(&stop, StopAction::Wait).await;
    assert!(!answer.done);
    assert!(answer.error.is_some());
    assert_eq!(stage.asks(&live).await.attempt_id, stop.attempt_id);
    assert!(stage.answer(&stop, StopAction::Retry).await.done);
    assert_eq!(live.end().await, went_well(2));
}

#[tokio::test]
async fn of_two_answers_at_once_one_counts() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    let (phone, desktop) = tokio::join!(
        stage.answer(&stop, switch(TWO)),
        stage.answer(&stop, StopAction::Cancel)
    );
    assert!(phone.done != desktop.done, "{phone:?} {desktop:?}");
    let (attempt, _, failure) = live.end().await;
    assert_eq!(attempt, if phone.done { 2 } else { 1 });
    assert_eq!(failure.is_none(), phone.done);
}

#[tokio::test]
async fn cancelled_it_ends_with_its_failure() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let failure = limit(Some(in_hours(2)));
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(failure.clone())]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert!(stage.answer(&stop, StopAction::Cancel).await.done);
    live.ends_with(&failure).await;
    assert_eq!(stage.stop_of(live.conversation_id).await, None);
}

#[tokio::test]
async fn an_answer_that_does_not_work_asks_again_with_the_reason() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    stage.script().refusals.extend([refused(false)]);
    let answer = stage.answer(&stop, switch(TWO)).await;
    assert!(!answer.done);
    assert_eq!(answer.error.as_deref(), Some("it didn't start"));
    let again = stage.asks(&live).await;
    assert_eq!(again.attempt_id, stop.attempt_id);
    assert_eq!(again.error, answer.error);
    assert_eq!(again.answer, None);
    assert!(stage.answer(&again, switch(TWO)).await.done);
    assert_eq!(live.end().await, went_well(2));
}

/// The user's word was for that one try.
#[tokio::test]
async fn an_answer_that_may_have_arrived_is_not_carried_out_again() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let failure = limit(Some(in_hours(2)));
    let live = stage.open_as(ONE, true).await;
    live.plays([Play::Fails(failure.clone())]);
    live.say("fix it");
    let stop = stage.waits(&live).await;
    stage.script().refusals.extend([refused(true)]);
    let answer = stage.answer(&stop, switch(TWO)).await;
    assert!(!answer.done);
    assert_eq!(answer.error.as_deref(), Some("it didn't start"));
    live.ends_with(&failure).await;
}

/// It got as far as the agent: that the source is down is no longer what is
/// known of it.
#[tokio::test]
async fn a_source_that_may_have_got_the_message_is_not_passed_over() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let goes_down = |sent| SwitchError::Failed {
        message: "it broke off".to_owned(),
        failure: Some(Box::new(down())),
        sent,
    };
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    stage.script().refusals.extend([goes_down(true)]);
    assert!(!stage.answer(&stop, switch(TWO)).await.done);
    assert_eq!(why_out(&stage, TWO).await, None);

    let again = stage.asks(&live).await;
    stage.script().refusals.extend([goes_down(false)]);
    assert!(!stage.answer(&again, switch(TWO)).await.done);
    assert_eq!(why_out(&stage, TWO).await, Some(OutReason::ServiceDown));
}

#[tokio::test]
async fn an_answer_that_breaks_off_can_be_given_again() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    stage.script().breaks = true;
    assert!(!stage.answer(&stop, switch(TWO)).await.done);
    stage.script().breaks = false;
    let stop = stage.asks(&live).await;
    assert!(stage.answer(&stop, switch(TWO)).await.done);
    assert_eq!(live.end().await, went_well(2));
}

#[tokio::test]
async fn an_answer_can_be_what_happens_from_now_on() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let conn = &stage.db.conn;
    let by_hand = InstancePatch {
        auto_use: Some(false),
        ..InstancePatch::default()
    };
    agent_instance_service::update(conn, &id(TWO), by_hand)
        .await
        .unwrap();
    let when_out = || async {
        let policy = agent_instance_service::policy_of(conn, KIND).await;
        policy.unwrap().when_out
    };
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert!(stage.answer_all(&stop, switch(TWO), true, Vec::new()).await[0].done);
    live.end().await;
    assert_eq!(when_out().await, WhenOut::SwitchInOrder);
    let row = agent_instance_service::get_row(conn, &id(TWO)).await.unwrap();
    assert!(row.unwrap().auto_use);

    // Which of the switches it is stays as it was set.
    stage.when_out(WhenOut::SwitchMostLeft).await;
    let pinned = stage.open(ONE).await;
    stage.change(&pinned, |row| row.instance_pinned = Set(true)).await;
    pinned.plays([Play::Fails(limit(Some(in_hours(2))))]);
    pinned.say("fix it");
    let stop = stage.asks(&pinned).await;
    stage.answer_all(&stop, switch(TWO), true, Vec::new()).await;
    assert_eq!(when_out().await, WhenOut::SwitchMostLeft);

    let live = stage.open(ONE).await;
    stage.change(&live, |row| row.instance_pinned = Set(true)).await;
    live.plays([Play::Fails(limit(Some(in_hours(2))))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert!(stage.answer_all(&stop, StopAction::Wait, true, Vec::new()).await[0].done);
    stage.waits(&live).await;
    assert_eq!(when_out().await, WhenOut::WaitForReset);
}

/// What didn't work is no rule for the next time, and what still waits may be
/// thought over.
#[tokio::test]
async fn only_an_answer_that_was_carried_out_is_remembered() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let when_out = || async {
        let policy = agent_instance_service::policy_of(&stage.db.conn, KIND).await;
        policy.unwrap().when_out
    };
    let before = when_out().await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    stage.script().refusals.extend([refused(false)]);
    assert!(!stage.answer_all(&stop, switch(TWO), true, Vec::new()).await[0].done);
    assert_eq!(when_out().await, before);

    let dev = vec!["dev server".to_owned()];
    stage.script().tasks.insert(live.conversation_id, dev);
    assert!(stage.answer_all(&stop, switch(TWO), true, Vec::new()).await[0].done);
    stage.waits_for_tasks(&live).await;
    assert_eq!(when_out().await, before);
    stage.script().tasks.clear();
    assert_eq!(live.end().await, went_well(2));
    stage.is_over(&live).await;
    assert_eq!(when_out().await, WhenOut::SwitchInOrder);
}

// ── Another agent ───────────────────────────────────────────────────────

/// A source of an agent the conversations aren't with.
async fn elsewhere(stage: &Stage) -> AgentInstanceId {
    sources::add(&stage.db, AgentType::Codex, "stops-elsewhere").await
}

/// The user's next message takes the conversation there, not the one that
/// stopped.
#[tokio::test]
async fn an_agent_picked_for_the_next_message_does_not_take_over() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let next = NextSource::new(elsewhere(&stage).await, None);
    let live = stage.open(ONE).await;
    conversation_source_service::set_next(&stage.db.conn, live.conversation_id, Some(&next))
        .await
        .unwrap();
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    stage.asks(&live).await;
    assert!(stage.script().switches.is_empty());
    assert!(stage.has_next(&live).await);

    // The rules stay with the agent it is with.
    stage.when_out(WhenOut::SwitchInOrder).await;
    let live = stage.open(ONE).await;
    conversation_source_service::set_next(&stage.db.conn, live.conversation_id, Some(&next))
        .await
        .unwrap();
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(stage.on(&live).await, id(TWO));
    assert!(stage.has_next(&live).await);
    assert!(stage.script().sent_away.is_empty());
}

/// The turn that stopped ends as it did, and its message goes there, once.
/// That is no rule for the next time.
#[tokio::test]
async fn an_answer_can_take_it_to_another_agent() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let when_out = || async {
        let policy = agent_instance_service::policy_of(&stage.db.conn, KIND).await;
        policy.unwrap().when_out
    };
    let before = when_out().await;
    let to = NextSource {
        start: SwitchStart {
            mode: Some("read-only".to_owned()),
            ..SwitchStart::default()
        },
        ..NextSource::new(elsewhere(&stage).await, Some("gpt".to_owned()))
    };
    let failure = limit(None);
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(failure.clone())]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    let action = StopAction::Switch {
        to: to.instance.clone(),
        model: to.model.clone(),
        stop_background_work: false,
        keep_all: false,
        start: to.start.clone(),
    };
    assert!(stage.answer_all(&stop, action, true, Vec::new()).await[0].done);
    live.ends_with(&failure).await;
    stage.is_over(&live).await;
    assert_eq!(live.sent().len(), 1);
    let there = stage.live(live.conversation_id).expect("it is open");
    assert_eq!(there.end().await, went_well(1));
    assert_eq!(there.said(), [(to.instance.clone(), "fix it".to_owned())]);
    assert_eq!(stage.script().sent_away, [(to, None, "fix it".to_owned())]);
    assert!(stage.script().switches.is_empty());
    assert_eq!(when_out().await, before);
}

/// It waits for what runs in the background, and a pick made meanwhile is newer.
#[tokio::test]
async fn an_answer_goes_by_what_was_picked_when_it_was_given() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let pick = |id: i32, next: Option<NextSource>| {
        let conn = stage.db.conn.clone();
        async move {
            conversation_source_service::set_next(&conn, id, next.as_ref())
                .await
                .unwrap()
        }
    };
    let to = NextSource::new(elsewhere(&stage).await, None);
    let action = StopAction::Switch {
        to: to.instance.clone(),
        model: None,
        stop_background_work: false,
        keep_all: false,
        start: SwitchStart::default(),
    };
    for before in [None, Some(NextSource::new(to.instance.clone(), Some("gpt".to_owned())))] {
        let live = stage.open(ONE).await;
        let id = live.conversation_id;
        pick(id, before.clone()).await;
        stage.script().tasks.insert(id, vec!["dev server".to_owned()]);
        live.plays([Play::Fails(limit(None))]);
        live.say("fix it");
        let stop = stage.asks(&live).await;
        assert!(stage.answer(&stop, action.clone()).await.done);
        stage.waits_for_tasks(&live).await;
        let since = NextSource::new(to.instance.clone(), Some("newer".to_owned()));
        pick(id, Some(since)).await;
        assert!(stage.script().sent_away.is_empty());
        stage.script().tasks.clear();
        stage.is_over(&live).await;
        let sent = std::mem::take(&mut stage.script().sent_away);
        assert_eq!(sent, [(to.clone(), before, "fix it".to_owned())]);
    }
}

#[tokio::test]
async fn an_agent_that_cannot_take_it_leaves_the_card_with_the_reason() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let action = StopAction::Switch {
        to: elsewhere(&stage).await,
        model: None,
        stop_background_work: false,
        keep_all: false,
        start: SwitchStart::default(),
    };
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    stage.script().cannot_open = Some("it isn't installed".to_owned());
    let answer = stage.answer(&stop, action).await;
    assert!(!answer.done);
    assert_eq!(answer.error.as_deref(), Some("it isn't installed"));
    let again = stage.asks(&live).await;
    assert_eq!(again.error, answer.error);
    assert!(live.completed().is_empty());

    // Nothing was sent: it goes on here all the same.
    assert!(stage.answer(&again, switch(TWO)).await.done);
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(stage.on(&live).await, id(TWO));
}

// ── The menu ────────────────────────────────────────────────────────────

/// The user picks `slug` in the conversation's menu.
async fn picks(stage: &Stage, live: &FakeLive, slug: &str) -> MenuPick {
    let to = id(slug);
    let picked = stage.stops.picked(live.conversation_id, &to, None, false, false);
    picked.await.expect("picked")
}

#[tokio::test]
async fn a_pick_in_the_menu_answers_the_card() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let live = stage.open(ONE).await;
    assert_eq!(picks(&stage, &live, TWO).await, MenuPick::NoStop);
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    stage.asks(&live).await;
    // The one it is on: that changes nothing.
    assert_eq!(picks(&stage, &live, ONE).await, MenuPick::NoStop);
    stage.asks(&live).await;
    assert!(live.completed().is_empty());

    assert_eq!(picks(&stage, &live, TWO).await, MenuPick::GoesOn);
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(stage.on(&live).await, id(TWO));
    assert_eq!(stage.script().switches[0].reason, PickReason::ByHand);
    stage.is_over(&live).await;
}

#[tokio::test]
async fn a_pick_that_does_not_work_leaves_the_stop_as_it_was() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let reset = in_hours(2);
    let (asks, waits) = (stage.open(ONE).await, stage.open(ONE).await);
    for live in [&asks, &waits] {
        live.plays([Play::Fails(limit(Some(reset)))]);
        live.say("fix it");
        stage.asks(live).await;
    }
    let stop = stage.asks(&waits).await;
    assert!(stage.answer(&stop, StopAction::Wait).await.done);
    for live in [&asks, &waits] {
        stage.script().refusals.extend([refused(false)]);
        let failed = MenuPick::Failed("it didn't start".to_owned());
        assert_eq!(picks(&stage, live, TWO).await, failed);
        assert!(live.completed().is_empty(), "its turn is held still");
    }
    stage.asks(&asks).await;
    assert_eq!(stage.waits(&waits).await.until, Some(reset));
    stage.later(Duration::hours(3));
    stage.stops.resume_due().await;
    assert_eq!(waits.end().await, went_well(2));
    assert_eq!(stage.on(&waits).await, id(ONE));
}

/// The time has come, and the moment it is given before it goes on hasn't
/// passed: the wait ends as it would have.
#[tokio::test]
async fn a_failed_pick_as_the_time_comes_does_not_end_the_wait() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let reset = in_hours(2);
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(Some(reset)))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert!(stage.answer(&stop, StopAction::Wait).await.done);
    stage.waits(&live).await;
    stage.later(Duration::hours(2));
    stage.script().refusals.extend([refused(false)]);
    let failed = MenuPick::Failed("it didn't start".to_owned());
    assert_eq!(picks(&stage, &live, TWO).await, failed);
    assert_eq!(stage.waits(&live).await.until, Some(reset));

    stage.later(Duration::minutes(1));
    stage.stops.resume_due().await;
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(stage.on(&live).await, id(ONE));
}

/// It is for the next message then, as while any turn runs.
#[tokio::test]
async fn a_pick_does_not_get_in_the_way_of_what_is_under_way() {
    let stage = Stage::new(&[ONE, TWO, THREE]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    stage.script().hangs = true;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    until("it switches", || !stage.script().switches.is_empty()).await;
    assert_eq!(picks(&stage, &live, THREE).await, MenuPick::NoStop);
    assert_eq!(stage.script().switches.len(), 1);
}

/// How often `conversation` began to ask since the last look.
fn heard(asks: &mut broadcast::Receiver<i32>, conversation: &FakeLive) -> usize {
    let mut heard = 0;
    loop {
        match asks.try_recv() {
            Ok(id) if id == conversation.conversation_id => heard += 1,
            Ok(_) | Err(TryRecvError::Lagged(_)) => {}
            Err(_) => return heard,
        }
    }
}

#[tokio::test]
async fn the_phone_hears_of_it_as_it_begins_to_ask() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let mut asks = super::asks();
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    until("it rests", || waiting_for_answer(&live)).await;
    assert_eq!(heard(&mut asks, &live), 1);
    // Whoever answered knows that it didn't work.
    stage.script().refusals.extend([refused(false)]);
    assert!(!stage.answer(&stop, switch(TWO)).await.done);
    calm().await;
    assert_eq!(heard(&mut asks, &live), 0);

    let work = stage.open_as(ONE, true).await;
    work.plays([Play::Fails(limit(Some(in_hours(2))))]);
    work.say("fix it");
    stage.waits(&work).await;
    calm().await;
    assert_eq!(heard(&mut asks, &work), 0);
}

// ── Several at once ─────────────────────────────────────────────────────

#[tokio::test]
async fn six_conversations_on_one_account_go_on_with_one_answer() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let mut lives = Vec::new();
    for _ in 0..6 {
        let live = stage.open(ONE).await;
        live.plays([Play::Fails(limit(Some(in_hours(2))))]);
        live.say("fix it");
        stage.asks(&live).await;
        lives.push(live);
    }
    // These decide for themselves: one is to stay, one may have lost its
    // message, one stopped for another reason.
    let stays = stage.open(ONE).await;
    stage.change(&stays, |row| row.instance_pinned = Set(true)).await;
    stays.plays([Play::Fails(limit(None))]);
    let unsure = stage.open(ONE).await;
    unsure.plays([Play::FailsUnsure(limit(None))]);
    let refused = stage.open(ONE).await;
    refused.plays([Play::Fails(Failure::new(FailureClass::Auth, "invalid key"))]);
    for live in [&stays, &unsure, &refused] {
        live.say("fix it");
        stage.asks(live).await;
    }

    let stop = stage.asks(&lives[0]).await;
    let ids = stop.offers[0].others.iter().map(|other| other.conversation_id);
    let others: Vec<i32> = ids.collect();
    let expected: Vec<i32> = lives[1..].iter().map(|live| live.conversation_id).collect();
    assert_eq!(others.len(), 5);
    assert!(expected.iter().all(|id| others.contains(id)), "{others:?}");

    // One more, which is over by now.
    let mut ticked = stop.offers[0].others.clone();
    ticked.push(StopRef {
        conversation_id: lives[0].conversation_id,
        attempt_id: "another/1".to_owned(),
    });
    let answers = stage.answer_all(&stop, switch(TWO), false, ticked).await;
    assert_eq!(answers[0].conversation_id, lives[0].conversation_id);
    let done: Vec<bool> = answers.iter().map(|answer| answer.done).collect();
    assert_eq!(done, [true, true, true, true, true, true, false]);
    for live in &lives {
        assert_eq!(live.end().await, went_well(2));
        assert_eq!(stage.on(live).await, id(TWO));
    }
    assert_eq!(stage.script().switches.len(), 6);
    for live in [&stays, &unsure, &refused] {
        assert_eq!(stage.asks(live).await.instance, id(ONE));
    }
}

/// `count` conversations on [`ONE`] that ask, and the card of the first.
async fn that_ask(stage: &Stage, count: usize) -> (Vec<Arc<FakeLive>>, ConversationStop) {
    let mut lives = Vec::new();
    for _ in 0..count {
        let live = stage.open(ONE).await;
        live.plays([Play::Fails(limit(None))]);
        live.say("fix it");
        stage.asks(&live).await;
        lives.push(live);
    }
    let stop = stage.asks(&lives[0]).await;
    assert_eq!(stop.offers[0].others.len(), count - 1);
    (lives, stop)
}

/// The card was read a while ago.
#[tokio::test]
async fn one_that_was_ticked_is_looked_at_again() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let (lives, stop) = that_ask(&stage, 3).await;
    stage.change(&lives[1], |row| row.instance_pinned = Set(true)).await;
    let ticked = stop.offers[0].others.clone();
    let answers = stage.answer_all(&stop, switch(TWO), false, ticked).await;
    let done: Vec<bool> = answers.iter().map(|answer| answer.done).collect();
    assert_eq!(done, [true, false, true]);
    assert_eq!(lives[2].end().await, went_well(2));
    assert_eq!(stage.asks(&lives[1]).await.instance, id(ONE));
    assert_eq!(lives[1].sent().len(), 1);
}

#[tokio::test]
async fn all_go_on_though_whoever_answered_is_gone() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let (lives, stop) = that_ask(&stage, 3).await;
    let asked = StopRef {
        conversation_id: stop.conversation_id,
        attempt_id: stop.attempt_id.clone(),
    };
    let ticked = stop.offers[0].others.clone();
    let answer = stage.stops.answer(asked, switch(TWO), false, ticked);
    assert!(answer.now_or_never().is_none(), "nothing was taken yet");
    for live in &lives {
        assert_eq!(live.end().await, went_well(2));
    }
}

/// Each lists the others.
#[tokio::test]
async fn the_cards_of_one_source_hear_of_each_other() {
    let mut stage = Stage::new(&[ONE, TWO]).await;
    let (lives, _) = that_ask(&stage, 1).await;
    let first = i64::from(lives[0].conversation_id);
    calm().await;
    stage.told();
    let another = stage.open(ONE).await;
    another.plays([Play::Fails(limit(None))]);
    another.say("fix it");
    stage.asks(&another).await;
    calm().await;
    assert!(stage.told().contains(&first));
    stage.stops.moved_on(another.conversation_id).await;
    assert!(stage.told().contains(&first));
    assert!(stage.asks(&lives[0]).await.offers[0].others.is_empty());
}

#[tokio::test]
async fn conversations_go_on_with_one_account_one_after_the_other() {
    let stage = Stage::new(&[ONE]).await;
    let one = id(ONE);
    let slots: Vec<_> = (0..6).map(|_| stage.stops.slot(&one)).collect();
    for pair in slots.windows(2) {
        assert!(pair[1] - pair[0] >= SPACING, "{slots:?}");
    }
}

/// The computer's clock was hours ahead, and is put right.
#[tokio::test]
async fn a_clock_that_is_set_back_holds_no_conversation_up() {
    let stage = Stage::new(&[ONE]).await;
    let one = id(ONE);
    stage.stops.take_turn_on(&one).await;
    stage.later(-Duration::hours(8));
    let soon = std::time::Duration::from_secs(5);
    let next = tokio::time::timeout(soon, stage.stops.take_turn_on(&one)).await;
    assert!(next.is_ok(), "it waits for the clock to get there again");
}

// ── Background work ─────────────────────────────────────────────────────

#[tokio::test]
async fn a_switch_waits_for_what_runs_in_the_background() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    let live = stage.open(ONE).await;
    let dev = vec!["dev server".to_owned()];
    stage.script().tasks.insert(live.conversation_id, dev.clone());
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    let stop = stage.waits_for_tasks(&live).await;
    assert_eq!(stop.running_tasks, dev);
    let StopAction::Switch { to, .. } = stop.answer.expect("what happens then") else {
        panic!("it switches");
    };
    assert_eq!(to, id(TWO));
    assert!(stage.script().switches.is_empty());
    // They are done.
    stage.script().tasks.clear();
    assert_eq!(live.end().await, went_well(2));
    assert!(!stage.script().switches[0].stop_background);
    assert!(live.told_stopped().is_empty());
}

#[tokio::test]
async fn the_rules_wait_ten_minutes_and_say_what_they_stopped() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    let live = stage.open(ONE).await;
    let tasks = vec!["dev server".to_owned(), "watcher".to_owned()];
    stage.script().tasks.insert(live.conversation_id, tasks);
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    stage.waits_for_tasks(&live).await;
    stage.later(Duration::minutes(9));
    calm().await;
    assert!(stage.script().switches.is_empty());
    stage.later(Duration::minutes(2));
    assert_eq!(live.end().await, went_well(2));
    assert!(stage.script().switches[0].stop_background);
    assert_eq!(live.told_stopped(), ["dev server\nwatcher"]);
}

#[tokio::test]
async fn the_user_can_say_now_or_think_again() {
    let stage = Stage::new(&[ONE, TWO, THREE]).await;
    let live = stage.open(ONE).await;
    let dev = vec!["dev server".to_owned()];
    stage.script().tasks.insert(live.conversation_id, dev);
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert_eq!(stop.running_tasks, ["dev server"]);
    assert!(stage.answer(&stop, switch(TWO)).await.done);
    stage.waits_for_tasks(&live).await;
    // For as long as it takes: they see it.
    stage.later(Duration::hours(5));
    calm().await;
    assert!(stage.script().switches.is_empty());
    assert!(stage.answer(&stop, switch(THREE)).await.done);
    let other = |stop: &ConversationStop| {
        stop.answer == Some(switch(THREE)) && !stop.running_tasks.is_empty()
    };
    stage.stop_that(&live, other).await;
    let now = StopAction::Switch {
        to: id(THREE),
        model: None,
        stop_background_work: true,
        keep_all: false,
        start: SwitchStart::default(),
    };
    assert!(stage.answer(&stop, now).await.done);
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(stage.on(&live).await, id(THREE));
    assert!(live.told_stopped().is_empty(), "they said so themselves");
}

// ── Waiting ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn it_waits_for_the_reset_and_goes_on_there() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::WaitForReset).await;
    let reset = in_hours(2);
    let failure = limit(Some(reset));
    let binding = failure.limit.as_ref().unwrap().credential_binding.clone();
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(failure)]);
    live.say("fix it");
    assert_eq!(stage.waits(&live).await.until, Some(reset));
    assert!(!waiting_for_answer(&live), "its connection isn't idle");
    // Not before, however often it is looked at, and soon enough again.
    let next = stage.stops.resume_due().await;
    assert!(next <= std::time::Duration::from_secs(30));
    calm().await;
    assert_eq!(live.sent().len(), 1);
    assert!(stage.script().reads.is_empty());

    // The computer slept over it.
    stage.later(Duration::hours(3));
    stage.stops.resume_due().await;
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(live.said()[1], (id(ONE), RESET_MESSAGE.to_owned()));
    assert_eq!(stage.script().reads, [binding]);
    assert!(stage.script().switches.is_empty());
    stage.is_over(&live).await;
}

/// Another process on the same database runs its agents.
#[tokio::test]
async fn what_another_process_runs_goes_on_there() {
    let stage = Stage::new(&[ONE]).await;
    stage.when_out(WhenOut::WaitForReset).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(Some(in_hours(2))))]);
    live.say("fix it");
    stage.waits(&live).await;
    stage.script().elsewhere.push(live.conversation_id);
    stage.later(Duration::hours(3));
    stage.stops.resume_due().await;
    calm().await;
    assert_eq!(live.sent().len(), 1);
    stage.waits(&live).await;

    stage.script().elsewhere.clear();
    stage.stops.resume_due().await;
    assert_eq!(live.end().await, went_well(2));
}

/// Codex names no reset; its usage does.
#[tokio::test]
async fn a_reset_the_agent_did_not_name_is_read_once() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::WaitForReset).await;
    let failure = limit(None);
    let binding = failure.limit.as_ref().unwrap().credential_binding.clone();
    let reset = in_hours(2);
    let known = Exhaustion::Exhausted { until: Some(reset) };
    stage.script().usage.insert(binding, known);
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(failure)]);
    live.say("fix it");
    assert_eq!(stage.waits(&live).await.until, Some(reset));
    assert_eq!(stage.script().reads.len(), 1);

    // Nothing says when: it can't be waited for.
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    assert_eq!(stage.asks(&live).await.until, None);
}

#[tokio::test]
async fn a_source_that_is_still_used_up_is_waited_for_twice_more() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::WaitForReset).await;
    let failure = limit(Some(in_hours(2)));
    let binding = failure.limit.as_ref().unwrap().credential_binding.clone();
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(failure)]);
    live.say("fix it");
    stage.waits(&live).await;
    for hours in [10, 20, 30] {
        let reset = in_hours(hours);
        let known = Exhaustion::Exhausted { until: Some(reset) };
        stage.script().usage.insert(binding.clone(), known);
        // Past the time before, and before the new one.
        stage.later(Duration::hours(9));
        stage.stops.resume_due().await;
        let phase = match hours {
            30 => StopPhase::Asking,
            _ => StopPhase::Waiting,
        };
        let renewed = stage
            .stop_that(&live, |stop| stop.until == Some(reset) && stop.phase == phase)
            .await;
        assert_eq!(renewed.reason, OutReason::UsageLimit);
    }
    assert_eq!(live.sent().len(), 1);
    assert!(live.completed().is_empty());
}

#[tokio::test]
async fn a_source_that_is_gone_is_not_waited_for() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(Some(in_hours(2))))]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    assert!(stage.answer(&stop, StopAction::Wait).await.done);
    stage.waits(&live).await;
    sources::remove(&stage.db, &id(ONE)).await;
    stage.later(Duration::hours(3));
    stage.stops.resume_due().await;
    let stop = stage.asks(&live).await;
    assert_eq!(stop.reason, OutReason::Removed);
    assert_eq!(stop.until, None);
    assert_eq!(stop.offers.len(), 1);
}

#[tokio::test]
async fn a_source_that_may_not_be_used_any_more_is_not_gone_on_with() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::WaitForReset).await;
    let failure = limit(Some(in_hours(2)));
    let live = stage.open(ONE).await;
    let work = stage.open_as(ONE, true).await;
    for live in [&live, &work] {
        live.plays([Play::Fails(failure.clone())]);
        live.say("fix it");
        stage.waits(live).await;
    }
    stage.allow(&[TWO]).await;
    stage.later(Duration::hours(3));
    stage.stops.resume_due().await;
    let stop = stage.asks(&live).await;
    assert_eq!(stop.reason, OutReason::NotInThisFolder);
    assert_eq!(stop.until, None);
    work.ends_with(&failure).await;

    // Nor when the user says that it works again.
    stage.allow(&[]).await;
    sources::turn_off(&stage.db, &id(ONE)).await;
    let answer = stage.answer(&stop, StopAction::Retry).await;
    assert!(!answer.done);
    assert_eq!(answer.error.as_deref(), Some("the connection is turned off"));
    assert_eq!(stage.asks(&live).await.reason, OutReason::TurnedOff);
    assert_eq!(live.sent().len(), 1);
    assert_eq!(work.sent().len(), 1);
}

/// Claude waits by itself, in a process that would have to live as long.
#[tokio::test]
async fn a_turn_the_agent_parks_is_waited_for_by_codeg() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::WaitForReset).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Parks(limit(Some(in_hours(2))))]);
    live.say("fix it");
    stage.waits(&live).await;
    assert_eq!(stage.script().interrupted, [live.conversation_id]);
    assert!(live.completed().is_empty());
    stage.later(Duration::hours(3));
    stage.stops.resume_due().await;
    assert_eq!(live.end().await, went_well(2));
    assert_eq!(live.said()[1], (id(ONE), RESET_MESSAGE.to_owned()));
}

// ── The user moves on ───────────────────────────────────────────────────

#[tokio::test]
async fn moving_on_ends_the_turn_with_its_failure_at_once() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let failure = limit(Some(in_hours(2)));
    // While it asks, waits, and waits for background work.
    let asks = stage.open(ONE).await;
    let waits = stage.open(ONE).await;
    let works = stage.open(ONE).await;
    let dev = vec!["dev server".to_owned()];
    stage.script().tasks.insert(works.conversation_id, dev);
    for live in [&asks, &waits, &works] {
        live.plays([Play::Fails(failure.clone())]);
        live.say("fix it");
        stage.asks(live).await;
    }
    let stop = stage.asks(&waits).await;
    assert!(stage.answer(&stop, StopAction::Wait).await.done);
    stage.waits(&waits).await;
    let stop = stage.asks(&works).await;
    assert!(stage.answer(&stop, switch(TWO)).await.done);
    stage.waits_for_tasks(&works).await;

    for live in [&asks, &waits, &works] {
        stage.stops.moved_on(live.conversation_id).await;
        assert_eq!(live.completed().len(), 1, "before the next message goes");
        live.ends_with(&failure).await;
        assert_eq!(stage.stop_of(live.conversation_id).await, None);
        assert_eq!(live.sent().len(), 1);
    }
    assert!(stage.script().switches.is_empty());
}

/// The user writes, and the message is refused: the held turn is over, and it
/// asks or waits on.
#[tokio::test]
async fn a_message_that_is_refused_leaves_the_stop() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let failure = limit(Some(in_hours(2)));
    let asks = stage.open(ONE).await;
    let waits = stage.open_as(ONE, true).await;
    for live in [&asks, &waits] {
        live.plays([Play::Fails(failure.clone())]);
        live.say("fix it");
    }
    let asked = stage.asks(&asks).await;
    let waited = stage.waits(&waits).await;
    for live in [&asks, &waits] {
        let stop = stage.stops.give_way(live.conversation_id).await;
        assert_eq!(live.completed().len(), 1, "before the message goes");
        drop(stop.expect("its stop"));
        live.ends_with(&failure).await;
    }
    assert_eq!(stage.asks(&asks).await.attempt_id, asked.attempt_id);
    assert_eq!(stage.waits(&waits).await.attempt_id, waited.attempt_id);
    stage.later(Duration::hours(3));
    stage.stops.resume_due().await;
    stage.is_over(&waits).await;
    let went_on = (waits.conversation_id, id(ONE), RESET_MESSAGE.to_owned());
    assert_eq!(stage.script().sent, [went_on]);
}

/// The message went: nothing goes on by itself any more, though its time came
/// while the message was on its way.
#[tokio::test]
async fn a_message_that_went_ends_the_stop() {
    let mut stage = Stage::new(&[ONE, TWO]).await;
    let waits = stage.open_as(ONE, true).await;
    waits.plays([Play::Fails(limit(Some(in_hours(2))))]);
    waits.say("fix it");
    stage.waits(&waits).await;
    let stop = stage.stops.give_way(waits.conversation_id).await;
    stage.later(Duration::hours(3));
    stage.stops.resume_due().await;
    calm().await;
    assert!(stage.script().sent.is_empty());
    stop.expect("its stop").went();
    stage.is_over(&waits).await;
    calm().await;
    assert!(stage.script().sent.is_empty());
    assert!(stage.stops.give_way(waits.conversation_id).await.is_none());

    // The card of another one there listed it.
    let asks = [stage.open(ONE).await, stage.open(ONE).await];
    for live in &asks {
        live.plays([Play::Fails(limit(None))]);
        live.say("fix it");
        stage.asks(live).await;
    }
    calm().await;
    stage.told();
    let stop = stage.stops.give_way(asks[0].conversation_id).await;
    stop.expect("its stop").went();
    stage.is_over(&asks[0]).await;
    calm().await;
    let told = stage.told();
    assert!(told.contains(&i64::from(asks[1].conversation_id)), "{told:?}");
}

#[tokio::test]
async fn stopped_by_the_user_it_is_over() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(Some(in_hours(2))))]);
    live.say("fix it");
    stage.asks(&live).await;
    live.stop();
    assert_eq!(live.end().await, (1, StopReason::Cancelled, None));
    stage.is_over(&live).await;
}

/// An idle connection may be closed while it asks: whoever answers opens the
/// conversation again.
#[tokio::test]
async fn the_answer_may_come_after_the_connection_closed() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let failure = limit(Some(in_hours(2)));
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(failure.clone())]);
    live.say("fix it");
    let stop = stage.asks(&live).await;
    stage.close(&live);
    live.ends_with(&failure).await;
    assert_eq!(stage.asks(&live).await.attempt_id, stop.attempt_id);

    assert!(stage.answer(&stop, switch(TWO)).await.done);
    stage.is_over(&live).await;
    let went_on = (live.conversation_id, id(TWO), CONTINUATION_MESSAGE.to_owned());
    assert_eq!(stage.script().sent, [went_on]);
    assert_eq!(stage.on(&live).await, id(TWO));
    let again = stage.live(live.conversation_id).expect("open again");
    assert_eq!(again.end().await, went_well(1));
}

/// The switch went through and the agent there was gone before it said
/// anything: the conversation is there, and what it stopped on is still what
/// it stopped on.
#[tokio::test]
async fn cut_off_before_it_said_anything_it_asks_again() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(Some(in_hours(2)))), Play::Silent]);
    live.say("fix it");
    until("it goes on", || live.said().len() == 2).await;
    calm().await;
    stage.close(&live);
    let stop = stage.asks(&live).await;
    assert_eq!(stop.instance, id(ONE));
    assert_eq!(stop.reason, OutReason::UsageLimit);
    assert!(stop.error.is_some());
    assert_eq!(live.end().await.0, 2);

    // Back to the one it stopped on is a switch by now.
    stage.script().switches.clear();
    assert!(stage.answer(&stop, StopAction::Retry).await.done);
    stage.is_over(&live).await;
    assert_eq!(stage.script().switches[0].to, id(ONE));
    assert_eq!(stage.on(&live).await, id(ONE));
    let went_on = (live.conversation_id, id(ONE), RESET_MESSAGE.to_owned());
    assert_eq!(stage.script().sent, [went_on]);
}

// ── A restart ───────────────────────────────────────────────────────────

#[tokio::test]
async fn a_wait_goes_on_after_a_restart() {
    for reset_is_over in [false, true] {
        let mut stage = Stage::new(&[ONE, TWO]).await;
        stage.when_out(WhenOut::WaitForReset).await;
        let live = stage.open(ONE).await;
        live.plays([Play::Fails(limit(Some(in_hours(2))))]);
        live.say("fix it");
        stage.waits(&live).await;
        if reset_is_over {
            stage.later(Duration::hours(3));
            stage.restart().await;
        } else {
            stage.restart().await;
            calm().await;
            assert!(stage.script().sent.is_empty());
            assert_eq!(stage.waits(&live).await.instance, id(ONE));
            stage.later(Duration::hours(3));
            stage.stops.waits.notify_one();
        }
        // It opens the conversation itself, as a new turn.
        stage.is_over(&live).await;
        let went_on = (live.conversation_id, id(ONE), RESET_MESSAGE.to_owned());
        assert_eq!(stage.script().sent, [went_on]);
        let again = stage.live(live.conversation_id).expect("open again");
        assert_eq!(again.end().await, went_well(1));
    }
}

#[tokio::test]
async fn a_message_that_never_went_is_sent_after_a_restart() {
    let mut stage = Stage::new(&[ONE, TWO]).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Rejects(limit(None))]);
    live.say("fix it");
    stage.asks(&live).await;
    stage.restart().await;
    let stop = stage.asks(&live).await;
    assert!(stage.answer(&stop, switch(TWO)).await.done);
    stage.is_over(&live).await;
    let went_on = (live.conversation_id, id(TWO), "fix it".to_owned());
    assert_eq!(stage.script().sent, [went_on]);
}

/// A new session is given the conversation without the message it gets next.
#[tokio::test]
async fn a_new_session_gets_the_message_once_after_a_restart() {
    let mut stage = Stage::new(&[ONE, TWO]).await;
    stage.script().carried = Some(Carried::Recent);
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    stage.asks(&live).await;
    stage.restart().await;
    let stop = stage.asks(&live).await;
    assert!(stage.answer(&stop, switch(TWO)).await.done);
    stage.is_over(&live).await;
    let script = stage.script();
    assert_eq!(script.switches[0].expected_turn, None);
    assert_eq!(script.switches[0].first_message, Some(text("fix it")));
    let went_on = (live.conversation_id, id(TWO), "fix it".to_owned());
    assert_eq!(script.sent, [went_on]);
}

/// Codeg ended while it went on: nobody can tell how far that got.
#[tokio::test]
async fn cut_off_in_the_middle_it_asks() {
    let mut stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::SwitchInOrder).await;
    stage.script().hangs = true;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(Some(in_hours(2))))]);
    live.say("fix it");
    until("it switches", || !stage.script().switches.is_empty()).await;
    stage.restart().await;
    let stop = stage.asks(&live).await;
    calm().await;
    assert!(stage.script().sent.is_empty());
    assert!(stage.answer(&stop, StopAction::Retry).await.done);
    stage.is_over(&live).await;
    let went_on = (live.conversation_id, id(ONE), RESET_MESSAGE.to_owned());
    assert_eq!(stage.script().sent, [went_on]);
}

#[tokio::test]
async fn one_that_cannot_be_opened_asks_with_the_reason() {
    let mut stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::WaitForReset).await;
    let live = stage.open(ONE).await;
    live.plays([Play::Fails(limit(Some(in_hours(2))))]);
    live.say("fix it");
    stage.waits(&live).await;
    stage.script().cannot_open = Some("the folder is gone".to_owned());
    stage.later(Duration::hours(3));
    stage.restart().await;
    let stop = stage.asks(&live).await;
    assert_eq!(stop.error.as_deref(), Some("the folder is gone"));
}

// ── Work nobody watches ─────────────────────────────────────────────────

#[tokio::test]
async fn work_nobody_watches_waits_or_ends_and_never_asks() {
    let stage = Stage::new(&[ONE, TWO]).await;
    let parent = stage.open(TWO).await;
    // The policy is to ask.
    let child = stage.open_as(ONE, true).await;
    stage.delegate(&child, &parent).await;
    child.plays([Play::Fails(limit(Some(in_hours(2))))]);
    child.say("fix it");
    let stop = stage.waits(&child).await;
    let owner = StopOwner::Delegation {
        parent: parent.conversation_id,
    };
    assert_eq!(stop.owner, Some(owner));
    assert!(child.completed().is_empty());

    // Nothing says when: whoever waits on it hears why.
    let failure = limit(None);
    let live = stage.open_as(ONE, true).await;
    live.plays([Play::Fails(failure.clone())]);
    live.say("fix it");
    live.ends_with(&failure).await;
    assert_eq!(stage.stop_of(live.conversation_id).await, None);

    stage.when_out(WhenOut::SwitchInOrder).await;
    let live = stage.open_as(ONE, true).await;
    live.plays([Play::Fails(limit(None))]);
    live.say("fix it");
    assert_eq!(live.end().await, went_well(2));
}

#[tokio::test]
async fn a_run_waits_no_longer_than_until_the_next_one() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::WaitForReset).await;
    let failure = limit(Some(in_hours(4)));
    let live = stage.open_as(ONE, true).await;
    stage.automate(&live, Some(in_hours(1))).await;
    live.plays([Play::Fails(failure.clone())]);
    live.say("fix it");
    live.ends_with(&failure).await;

    let live = stage.open_as(ONE, true).await;
    let next_at = Some(in_hours(24));
    let run_id = stage.automate(&live, next_at).await;
    live.plays([Play::Fails(failure)]);
    live.say("fix it");
    let stop = stage.waits(&live).await;
    assert_eq!(stop.owner, Some(StopOwner::AutomationRun { run_id, next_at }));
}

/// The computer slept past the next run. The scheduler ends one that waits, and
/// starts the next; for one that is going on it skips that.
#[tokio::test]
async fn a_run_that_is_late_is_left_to_the_next_one() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::WaitForReset).await;
    let failure = limit(Some(in_hours(2)));
    let live = stage.open_as(ONE, true).await;
    stage.automate(&live, Some(in_hours(3))).await;
    live.plays([Play::Fails(failure.clone())]);
    live.say("fix it");
    stage.waits(&live).await;
    stage.later(Duration::hours(3) + Duration::seconds(30));
    stage.stops.resume_due().await;
    calm().await;
    stage.waits(&live).await;
    assert!(stage.script().reads.is_empty());
    // None came: the automation is turned off by now.
    stage.later(Duration::minutes(2));
    stage.stops.resume_due().await;
    live.ends_with(&failure).await;
    assert_eq!(live.sent().len(), 1);
}

#[tokio::test]
async fn a_run_that_becomes_late_as_it_goes_on_does_not() {
    let stage = Stage::new(&[ONE, TWO]).await;
    stage.when_out(WhenOut::WaitForReset).await;
    let live = stage.open_as(ONE, true).await;
    stage.automate(&live, Some(in_hours(3))).await;
    live.plays([Play::Fails(limit(Some(in_hours(2))))]);
    live.say("fix it");
    stage.waits(&live).await;
    stage.script().read_takes = Duration::minutes(5).num_milliseconds();
    stage.later(Duration::minutes(2 * 60 + 58));
    stage.stops.resume_due().await;
    until("it reads", || !stage.script().reads.is_empty()).await;
    calm().await;
    stage.waits(&live).await;
    assert_eq!(live.sent().len(), 1);
}

#[tokio::test]
async fn a_run_goes_on_after_a_restart_through_its_automation() {
    let mut stage = Stage::new(&[ONE, TWO]).await;
    let mut lives = Vec::new();
    for _ in 0..2 {
        let live = stage.open_as(ONE, true).await;
        stage.automate(&live, None).await;
        live.plays([Play::Fails(limit(Some(in_hours(2))))]);
        live.say("fix it");
        stage.waits(&live).await;
        lives.push(live);
    }
    // One of them is cut off as it goes on.
    stage.script().hangs = true;
    let cut_off = &lives[1];
    let stop = stage.waits(cut_off).await;
    let answer = tokio::spawn({
        let stops = stage.stops.clone();
        let asked = StopRef {
            conversation_id: stop.conversation_id,
            attempt_id: stop.attempt_id,
        };
        async move { stops.answer(asked, switch(TWO), false, Vec::new()).await }
    });
    until("it switches", || !stage.script().switches.is_empty()).await;
    stage.restart().await;
    answer.abort();
    let gave_up = (cut_off.conversation_id, "You've hit your limit".to_owned());
    assert_eq!(*stage.owners.gave_up.lock().unwrap(), [gave_up]);
    assert_eq!(stage.stop_of(cut_off.conversation_id).await, None);

    stage.later(Duration::hours(3));
    stage.stops.waits.notify_one();
    stage.is_over(&lives[0]).await;
    let went_on = (lives[0].conversation_id, id(ONE), RESET_MESSAGE.to_owned());
    assert_eq!(*stage.owners.went_on.lock().unwrap(), [went_on]);
}

#[tokio::test]
async fn a_run_that_is_over_is_not_gone_on_with() {
    let mut stage = Stage::new(&[ONE, TWO]).await;
    let live = stage.open_as(ONE, true).await;
    stage.automate(&live, None).await;
    live.plays([Play::Fails(limit(Some(in_hours(2))))]);
    live.say("fix it");
    stage.waits(&live).await;
    *stage.owners.over.lock().unwrap() = true;
    stage.later(Duration::hours(3));
    stage.restart().await;
    stage.is_over(&live).await;
    assert!(stage.script().sent.is_empty());
    assert!(stage.owners.gave_up.lock().unwrap().is_empty());
}

/// The user writes into a run that waits, in a window of theirs or where it
/// runs: that is the run's next turn. What it sends itself it knows of.
#[tokio::test]
async fn a_run_hears_of_the_users_message() {
    let stage = Stage::new(&[ONE, TWO]).await;
    for unattended in [true, false] {
        let live = stage.open_as(ONE, unattended).await;
        let run_id = stage.automate(&live, None).await;
        live.plays([Play::Fails(limit(Some(in_hours(2))))]);
        live.say("fix it");
        let phase = match unattended {
            true => StopPhase::Waiting,
            false => StopPhase::Asking,
        };
        let stop = stage.stop_that(&live, |stop| stop.phase == phase).await;
        let next_at = None;
        assert_eq!(stop.owner, Some(StopOwner::AutomationRun { run_id, next_at }));

        let stop = stage.stops.give_way(live.conversation_id).await.expect("its stop");
        stop.goes_out_on("a-window", &PromptSource::automation()).await;
        assert!(stage.owners.written.lock().unwrap().is_empty());
        stop.goes_out_on("a-window", &PromptSource::user()).await;
        let written = std::mem::take(&mut *stage.owners.written.lock().unwrap());
        assert_eq!(written, [(live.conversation_id, "a-window".to_owned())]);
    }
}

/// Its parent went with the last Codeg: it finishes what it was told by itself.
#[tokio::test]
async fn a_child_whose_parent_is_gone_goes_on_by_itself() {
    let mut stage = Stage::new(&[ONE, TWO]).await;
    let parent = stage.open(TWO).await;
    let child = stage.open_as(ONE, true).await;
    stage.delegate(&child, &parent).await;
    child.plays([Play::Fails(limit(Some(in_hours(2))))]);
    child.say("fix it");
    stage.waits(&child).await;
    stage.later(Duration::hours(3));
    stage.restart().await;
    stage.is_over(&child).await;
    let went_on = (child.conversation_id, id(ONE), RESET_MESSAGE.to_owned());
    assert_eq!(stage.script().sent, [went_on]);
}

/// Its delegating agent takes the task back: nothing starts at the reset.
#[tokio::test]
async fn a_child_canceled_after_a_restart_does_not_go_on() {
    let mut stage = Stage::new(&[ONE, TWO]).await;
    let parent = stage.open(TWO).await;
    let child = stage.open_as(ONE, true).await;
    stage.delegate(&child, &parent).await;
    child.plays([Play::Fails(limit(Some(in_hours(2))))]);
    child.say("fix it");
    stage.waits(&child).await;
    stage.restart().await;
    stage.waits(&child).await;
    stage.stops.moved_on(child.conversation_id).await;
    assert!(stage.stop_of(child.conversation_id).await.is_none());
    stage.later(Duration::hours(3));
    stage.stops.waits.notify_one();
    calm().await;
    assert!(stage.script().sent.is_empty());
    assert!(stage.live(child.conversation_id).is_none());
}
