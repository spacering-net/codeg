//! What a client asks about a conversation's source, and changes of it
//! (`commands::conversation_source`).

use codeg_protocol::agent::{
    CancelCause, ConversationSettings, ConversationSource, NextPick, RequestId, SwitchOption,
    SwitchStart, SwitchWhen,
};
use serde_json::{json, Value};

use super::*;
use crate::app_error::AppCommandError;
use crate::commands::conversation_source::{
    conversation_set_stays_core, conversation_source_get_core, source_switch_core,
    source_switch_options_core,
};
use crate::db::entities::conversation::ConversationKind;
use crate::db::service::agent_setting_service::ProviderBindingColumns;
use crate::db::service::model_provider_service;
use crate::driver::shell::testing::trust_card;
use crate::models::model_provider::ProviderProtocol;
use crate::sources::before::{before_message, Finds, SourceError};

/// What it runs on, without the settings it ran with: `on` says nothing of
/// those.
fn bare(source: ConversationSource) -> ConversationSource {
    ConversationSource {
        settings: None,
        ..source
    }
}

async fn get(rig: &Rig, id: i32) -> ConversationSource {
    conversation_source_get_core(&rig.manager, &rig.db, id)
        .await
        .map(bare)
        .expect("its source")
}

async fn change(
    rig: &Rig,
    id: i32,
    to: &AgentInstanceId,
    model: Option<&str>,
    when: SwitchWhen,
) -> Result<ConversationSource, AppCommandError> {
    let (to, model) = (to.clone(), model.map(str::to_owned));
    let (emitter, start) = (EventEmitter::Noop, SwitchStart::default());
    source_switch_core(&rig.manager, &rig.db, &emitter, id, to, model, when, false, start)
        .await
        .map(bare)
}

async fn options(rig: &Rig, id: i32) -> Vec<SwitchOption> {
    source_switch_options_core(&rig.manager, &rig.db, id)
        .await
        .expect("the menu")
}

/// Conversation `id` goes on with `instance`, for `reason`.
fn on(id: i32, instance: &AgentInstanceId, reason: Option<PickReason>) -> ConversationSource {
    ConversationSource {
        conversation_id: id,
        instance: instance.clone(),
        next: None,
        reason,
        stays: false,
        gone: None,
        settings: None,
        unsettled: None,
    }
}

fn next(to: &AgentInstanceId, model: Option<&str>) -> Option<NextPick> {
    Some(NextPick {
        instance: to.clone(),
        model: model.map(str::to_owned),
        start: SwitchStart::default(),
    })
}

/// The code of a refusal, and what comes with it.
fn refused(asked: Result<ConversationSource, AppCommandError>) -> (Value, Value) {
    let refused = asked.expect_err("it is refused");
    let params = refused.params.map(|params| *params);
    (json!(refused.code), params.unwrap_or_default())
}

/// The model `to` uses for one that it lacks.
async fn uses_instead(rig: &Rig, to: &AgentInstanceId) -> Option<String> {
    let row = agent_instance_service::get_row(&rig.db.conn, to).await;
    row.unwrap().expect("its row").fallback_model
}

// ── Changing it ─────────────────────────────────────────────────────────

#[tokio::test]
async fn a_pick_takes_effect_at_once_between_turns() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    assert_eq!(get(&rig, id).await, on(id, &rig.here(), None));
    let there = on(id, &rig.there(), Some(PickReason::ByHand));
    let shown = change(&rig, id, &rig.there(), None, SwitchWhen::Now).await;
    assert_eq!(shown.unwrap(), there);
    assert_eq!(get(&rig, id).await, there);
    rig.agrees(&live, id, &rig.there(), SESSION).await;
}

#[tokio::test]
async fn a_pick_for_the_next_message_can_be_taken_back() {
    let rig = Rig::new().await;
    let (here, there) = (rig.here(), rig.there());
    let (_live, id) = rig.open(SESSION).await;
    let picked = ConversationSource {
        next: next(&there, Some(SMALL)),
        ..on(id, &here, None)
    };
    let shown = change(&rig, id, &there, Some(SMALL), SwitchWhen::NextMessage).await;
    assert_eq!(shown.unwrap(), picked);
    assert_eq!(get(&rig, id).await, picked);
    // It has the conversation's own model: that isn't asked again.
    assert_eq!(uses_instead(&rig, &there).await, None);

    let shown = change(&rig, id, &here, None, SwitchWhen::NextMessage).await;
    assert_eq!(shown.unwrap(), on(id, &here, None));
    assert_eq!(rig.moves.next(id).await, None);
    assert_eq!(rig.factory.created(), 1);
}

#[tokio::test]
async fn while_a_turn_runs_a_pick_is_for_the_next_message() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    rig.prompt(&live, "fix it").await;
    let first = rig.factory.driver(0).await;
    let turn = prompted(&first).await.turn;
    let shown = change(&rig, id, &rig.there(), None, SwitchWhen::Now).await;
    let picked = ConversationSource {
        next: next(&rig.there(), None),
        ..on(id, &rig.here(), None)
    };
    assert_eq!(shown.unwrap(), picked);
    let open = live.host.shell().turn_status().open;
    assert_eq!(open.map(|open| open.turn), Some(turn));
    assert_eq!(rig.factory.created(), 1);
}

/// The connection asks whether the folder is trusted before it opens anything.
#[tokio::test]
async fn a_pick_does_not_wait_for_an_answer_before_the_session_opens() {
    let rig = Rig::new().await;
    let id = rig.saved(&rig.here(), SESSION).await;
    let asks = vec![FakeStep::OpenRequest(trust_card("trust-1"))];
    rig.factory
        .prepare_next(move |driver| driver.script(FakeCall::Initialize, asks));
    let live = rig.start(&rig.here(), None, Some(id)).await;
    eventually("it asks", || live.host.asks_first()).await;

    let (there, limit) = (rig.there(), Duration::from_secs(10));
    let asked = change(&rig, id, &there, None, SwitchWhen::Now);
    let shown = tokio::time::timeout(limit, asked).await.expect("an answer");
    let picked = ConversationSource {
        next: next(&there, None),
        ..on(id, &rig.here(), None)
    };
    assert_eq!(shown.unwrap(), picked);

    let answered = FakeStep::Withdraw(RequestId::new("trust-1"), CancelCause::AgentWithdrew);
    rig.factory.driver(0).await.play(vec![answered]).await;
    eventually("the session is open", || live.host.is_open()).await;
    assert_eq!(get(&rig, id).await, picked);
}

/// The next message is said on what a new session waits on.
#[tokio::test]
async fn a_conversation_is_on_the_source_its_new_session_waits_on() {
    let rig = Rig::new().await;
    let (there, spare) = (rig.there(), rig.add("spare").await);
    let (_live, id) = waiting(&rig).await;
    let waits = on(id, &there, Some(PickReason::ByHand));
    assert_eq!(get(&rig, id).await, waits);

    let shown = change(&rig, id, &spare, None, SwitchWhen::NextMessage).await;
    let picked = ConversationSource {
        next: next(&spare, None),
        ..waits.clone()
    };
    assert_eq!(shown.unwrap(), picked);
    let shown = change(&rig, id, &there, None, SwitchWhen::Now).await;
    assert_eq!(shown.unwrap(), waits);
    // Its connection may go before the message comes.
    let kept = NextSource::new(there, None);
    assert_eq!(rig.moves.next(id).await, Some(kept));
    assert_eq!(rig.factory.created(), 2);
}

/// The rules had a draft opened there, and mustn't use it any more: "use it
/// this time" picks what it is on.
#[tokio::test]
async fn a_conversation_begins_on_the_source_it_is_on_once_that_is_picked() {
    let rig = Rig::new().await;
    let there = rig.there();
    rig.by_hand_only(&there).await;
    // A draft whose message is refused is no connection of the conversation
    // that was made for it.
    for (linked, when) in [
        (true, SwitchWhen::Now),
        (true, SwitchWhen::NextMessage),
        (false, SwitchWhen::Now),
        (false, SwitchWhen::NextMessage),
    ] {
        let id = seed_conversation(&rig.db, rig.folder, rig.kind).await;
        let live = rig.connect(&there, None, linked.then_some(id)).await;
        rig.manager.note_picked(&live.connection_id, PickReason::Only);
        let begins = || before_message(&rig.manager, &live.connection_id, Some(id), None);
        match begins().await {
            Err(SourceError::Ask { candidates, .. }) => {
                assert_eq!(candidates, std::slice::from_ref(&there))
            }
            other => panic!("{other:?}"),
        }
        change(&rig, id, &there, None, when).await.unwrap();
        assert_eq!(begins().await, Ok(Finds::Nothing), "{linked} {when:?}");
        assert_eq!(rig.reason(id).await, Some(PickReason::ByHand));
        assert_eq!(rig.moves.next(id).await, None, "it was for one message");
        assert_eq!(source_of(&rig.row(id).await), Ok(there.clone()));
    }
    assert_eq!(rig.factory.created(), 4, "each on the session it had");
}

#[tokio::test]
async fn a_pick_that_cannot_be_says_why_and_changes_nothing() {
    let rig = Rig::new().await;
    let (here, there, off) = (rig.here(), rig.there(), rig.add("off").await);
    let (live, id) = rig.open(SESSION).await;
    sources::turn_off(&rig.db, &off).await;
    for when in [SwitchWhen::Now, SwitchWhen::NextMessage] {
        let (code, params) = refused(change(&rig, id, &off, None, when).await);
        assert_eq!(code, json!("source_not_switched"));
        assert_eq!(params["to"], json!(off));
        let codex = AgentInstanceId::default_for(AgentType::Codex);
        let (code, _) = refused(change(&rig, id, &codex, None, when).await);
        assert_eq!(code, json!("invalid_input"));
        let (code, _) = refused(change(&rig, id + 1, &there, None, when).await);
        assert_eq!(code, json!("not_found"));
    }

    rig.factory.prepare_next(|driver| {
        let failure = Failure::new(FailureClass::Transport, "it didn't start");
        driver.fail_next(FakeCall::ResumeSession, DriverError::failed(failure));
    });
    let (code, params) = refused(change(&rig, id, &there, None, SwitchWhen::Now).await);
    assert_eq!(code, json!("source_not_switched"));
    let why = params["message"].as_str().expect("why");
    assert!(why.contains("it didn't start"), "{why}");
    assert_eq!(get(&rig, id).await, on(id, &here, None));
    rig.agrees(&live, id, &here, SESSION).await;
}

/// A subagent's conversation has no menu: it goes with its parent.
#[tokio::test]
async fn the_conversation_of_a_subagent_is_not_switched_by_hand() {
    let rig = Rig::new().await;
    let id = rig.saved(&rig.here(), SESSION).await;
    let mut row = rig.row(id).await.into_active_model();
    row.kind = Set(ConversationKind::Delegate);
    row.update(&rig.db.conn).await.unwrap();
    for when in [SwitchWhen::Now, SwitchWhen::NextMessage] {
        let (code, _) = refused(change(&rig, id, &rig.there(), None, when).await);
        assert_eq!(code, json!("invalid_input"));
    }
    assert_eq!(rig.moves.next(id).await, None);
}

#[tokio::test]
async fn background_work_is_asked_about_before_it_is_stopped() {
    let rig = Rig::new().await;
    let (live, id) = rig.open(SESSION).await;
    let task = works_beside(&rig, &live).await;
    let asked = refused(change(&rig, id, &rig.there(), None, SwitchWhen::Now).await);
    assert_eq!(asked, (json!("source_busy"), json!({ "tasks": [task] })));
    rig.agrees(&live, id, &rig.here(), SESSION).await;

    let (emitter, now) = (EventEmitter::Noop, SwitchWhen::Now);
    let start = SwitchStart::default();
    source_switch_core(&rig.manager, &rig.db, &emitter, id, rig.there(), None, now, true, start)
        .await
        .expect("it switches");
    rig.agrees(&live, id, &rig.there(), SESSION).await;
}

/// It is what the source uses from then on.
#[tokio::test]
async fn a_model_picked_for_one_that_is_lacking_is_kept() {
    let rig = Rig::new().await;
    let id = rig.saved(&rig.here(), SESSION).await;
    let conn = &rig.db.conn;
    let saved = crate::models::ConversationSelection {
        config_values: BTreeMap::from([(MODEL_OPTION.to_owned(), "only-here".to_owned())]),
        ..Default::default()
    };
    conversation_service::set_selector_state(conn, id, &saved)
        .await
        .unwrap();
    let shown = change(&rig, id, &rig.there(), Some(SMALL), SwitchWhen::Now).await;
    assert_eq!(shown.unwrap().instance, rig.there());
    assert_eq!(uses_instead(&rig, &rig.there()).await.as_deref(), Some(SMALL));
    let after = conversation_service::get_selector_state(conn, id).await.unwrap();
    let model = after.and_then(|mut after| after.config_values.remove(MODEL_OPTION));
    assert_eq!(model.as_deref(), Some(SMALL));
}

// ── What is shown ───────────────────────────────────────────────────────

#[tokio::test]
async fn a_conversation_says_that_its_source_is_gone_and_that_it_stays() {
    let rig = Rig::new().await;
    let there = rig.there();
    let id = rig.saved(&there, SESSION).await;
    let before = rig.row(id).await.updated_at;
    let emitter = EventEmitter::Noop;
    let stays = |id, stays| conversation_set_stays_core(&rig.db, &emitter, id, stays);
    stays(id, true).await.unwrap();
    sources::turn_off(&rig.db, &there).await;
    let shown = ConversationSource {
        stays: true,
        gone: Some(OutReason::TurnedOff),
        ..on(id, &there, None)
    };
    assert_eq!(get(&rig, id).await, shown);
    stays(id, false).await.unwrap();
    assert!(!get(&rig, id).await.stays);
    // Nothing happened in the conversation.
    assert_eq!(rig.row(id).await.updated_at, before);

    let nobodys = stays(id + 1, true).await.unwrap_err();
    assert_eq!(json!(nobodys.code), json!("not_found"));
}

/// Known before its session is up, so the composer can show them.
#[tokio::test]
async fn a_conversation_says_what_it_last_ran_with() {
    let rig = Rig::new().await;
    let id = rig.saved(&rig.here(), SESSION).await;
    let settings = || async {
        conversation_source_get_core(&rig.manager, &rig.db, id)
            .await
            .expect("its source")
            .settings
    };
    assert_eq!(settings().await, None, "never recorded");

    let options = BTreeMap::from([(MODEL_OPTION.to_owned(), SMALL.to_owned())]);
    let saved = crate::models::ConversationSelection {
        mode_id: Some("plan".to_owned()),
        composer_mode_id: Some("default".to_owned()),
        config_values: options.clone(),
    };
    conversation_service::set_selector_state(&rig.db.conn, id, &saved)
        .await
        .unwrap();
    let ran_with = ConversationSettings {
        mode: Some("plan".to_owned()),
        next_mode: Some("default".to_owned()),
        options,
    };
    assert_eq!(settings().await, Some(ran_with));
}

#[tokio::test]
async fn the_menu_has_every_other_source_that_is_on() {
    let rig = Rig::new().await;
    let (off, away) = (rig.add("off").await, rig.add("away").await);
    sources::turn_off(&rig.db, &off).await;
    let allowed = [rig.there(), off];
    folder_service::set_source_limits(&rig.db.conn, rig.folder, rig.kind, &allowed)
        .await
        .unwrap();
    let (_live, id) = rig.open(SESSION).await;
    let there = SwitchOption {
        instance: rig.there(),
        carried: Some(Carried::Native),
        model: None,
        same_model: true,
        blocked: None,
        until: None,
    };
    let away = SwitchOption {
        instance: away,
        carried: None,
        same_model: false,
        blocked: Some(OutReason::NotInThisFolder),
        ..there.clone()
    };
    assert_eq!(options(&rig, id).await, [there, away]);
}

/// The agent's own settings and the source they use are one to the user.
#[tokio::test]
async fn the_menu_has_what_the_agents_own_settings_use_once() {
    let rig = Rig::new().await;
    let (url, key) = ("https://gw.example.com", "sk-test-own");
    let env = json!({ "ANTHROPIC_BASE_URL": url, "ANTHROPIC_AUTH_TOKEN": key });
    let settings = json!({ "env": env }).to_string();
    write(&rig.dir("home").join("settings.json"), &settings);
    sources::own(&rig.db, rig.kind).await;
    let protocol = ProviderProtocol::AnthropicMessages;
    let conn = &rig.db.conn;
    let provider = model_provider_service::create_single(conn, "same", protocol, url, key).await;
    let binding = ProviderBindingColumns {
        provider_id: Some(provider.id),
        protocol: Some(protocol.as_str().to_owned()),
        model: None,
    };
    let same = NewInstance::provider(rig.kind, "same", binding);
    let same = agent_instance_service::create(conn, same).await.unwrap().id;
    rig.accounts.add(&same);
    rig.keep_sessions_in(&same, "home");

    let (here, there) = (rig.here(), rig.there());
    let menus = [(&here, &there), (&there, &same), (&same, &there)];
    for (nth, (on, other)) in menus.into_iter().enumerate() {
        let session = format!("5d0f4c1e-0000-4000-8000-0000000000c{nth}");
        let id = rig.saved(on, &session).await;
        let shown: Vec<_> = options(&rig, id)
            .await
            .into_iter()
            .map(|option| option.instance)
            .collect();
        assert_eq!(shown, std::slice::from_ref(other), "on {on}");
    }
}
