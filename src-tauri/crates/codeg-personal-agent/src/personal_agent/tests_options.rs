//! The brain's options, changed while its session is open: the next message
//! goes out on them, whenever the agent takes such a change.

use codeg_acp::driver::fake::{FakeCall, FakeCommand, FakeStep};
use codeg_acp::driver::shell::on_fake::HostedOnFake;
use codeg_protocol::agent::{
    AgentEvent, ConfigOption, OptionApply, OptionCategory, OptionKind, OptionValue, SessionPatch,
    SetterOutcome, StopReason, ValueSource,
};

use super::limit_tests::hear;
use super::*;

/// The assistant's connection on `seg`, run by a fake agent with a model that
/// it takes between turns only (as Codex does).
async fn connected(
    engine: &PersonalAgentEngine,
    home: &tempfile::TempDir,
    seg: i32,
) -> HostedOnFake {
    let hosted = HostedOnFake::spawn(&engine.manager, AgentType::ClaudeCode, home.path()).await;
    let model = ConfigOption {
        id: "model".into(),
        name: "Model".into(),
        description: None,
        category: OptionCategory::Model,
        kind: OptionKind::Select {
            value: Some("old".into()),
            choices: Vec::new(),
        },
        apply: OptionApply::IdleOnly,
        recommended: None,
        pending: None,
        value_source: ValueSource::Applied,
        disabled_reason: None,
        model_levels: BTreeMap::new(),
    };
    let patch = SessionPatch {
        options: Some(vec![model]),
        ..SessionPatch::default()
    };
    hosted
        .driver
        .play(vec![FakeStep::Emit(AgentEvent::SessionPatch {
            patch: Box::new(patch),
        })])
        .await;
    hosted.told().await;
    let id = hosted.connection_id().to_string();
    let mut st = engine.state.lock().await;
    st.connection_options = Some((id.clone(), Default::default()));
    st.connection_id = Some(id);
    st.connection_segment = Some(seg);
    drop(st);
    hosted
}

/// The owner saves the brain on `model`.
async fn pick_model(engine: &PersonalAgentEngine, model: &str) {
    let mut config = brain(AgentType::ClaudeCode);
    config
        .agent_options
        .config_values
        .insert("model".into(), model.into());
    config.label_snapshot.options = vec![crate::models::AssistantOptionLabel {
        id: "model".into(),
        kind: crate::models::AssistantOptionKind::Select,
        name: "Model".into(),
        value_label: model.into(),
    }];
    engine
        .save(PersonalAgentDraft {
            agent_config: Some(config),
            ..Default::default()
        })
        .await
        .unwrap();
}

/// What the agent was asked, in order: its prompts and the models set.
fn asked(hosted: &HostedOnFake) -> Vec<String> {
    let said = |command| match command {
        FakeCommand::Prompt(_) => Some("prompt".to_string()),
        FakeCommand::SetOption {
            id,
            value: OptionValue::String(value),
        } => Some(format!("{id}={value}")),
        _ => None,
    };
    hosted
        .driver
        .commands()
        .into_iter()
        .filter_map(said)
        .collect()
}

async fn until_asked(hosted: &HostedOnFake, what: &[&str]) {
    for _ in 0..1000 {
        if asked(hosted) == what {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("asked {:?}, not {what:?}", asked(hosted));
}

/// The model picked while a reply is written was let go, though it showed as
/// changed: every message after went to the old one.
#[tokio::test]
async fn a_model_picked_during_a_turn_is_the_next_turns() {
    let (engine, tmp) = configured().await;
    let seg = open_segment(&engine).await;
    let hosted = connected(&engine, &tmp, seg).await;
    let mut seen = 0;
    engine
        .send_owner_message("first".into(), Vec::new(), None)
        .await
        .unwrap();
    engine.pump().await;
    hosted.turn().await;

    pick_model(&engine, "new").await;
    assert_eq!(asked(&hosted), ["prompt"], "not while the turn runs");
    let told = markers_named(&engine, "options_changed").await;
    assert_eq!(told.len(), 1);
    assert_eq!(told[0]["after_turn"], true);

    hosted.finish_turn("Done.", StopReason::EndTurn, None).await;
    hear(&engine, &hosted, &mut seen).await;
    engine
        .send_owner_message("second".into(), Vec::new(), None)
        .await
        .unwrap();
    engine.pump().await;
    until_asked(&hosted, &["prompt", "model=new", "prompt"]).await;

    // Set once: the message after goes out as it is.
    hosted.finish_turn("Done.", StopReason::EndTurn, None).await;
    hear(&engine, &hosted, &mut seen).await;
    engine
        .send_owner_message("third".into(), Vec::new(), None)
        .await
        .unwrap();
    engine.pump().await;
    until_asked(&hosted, &["prompt", "model=new", "prompt", "prompt"]).await;

    // Between turns it is set at once.
    hosted.finish_turn("Done.", StopReason::EndTurn, None).await;
    hear(&engine, &hosted, &mut seen).await;
    pick_model(&engine, "newer").await;
    assert_eq!(asked(&hosted).last().unwrap(), "model=newer");
    let told = markers_named(&engine, "options_changed").await;
    assert_eq!(told.len(), 2);
    assert!(told.iter().any(|m| m["after_turn"] == false));
}

/// A message doesn't go out on the old model where the agent runs a turn of
/// its own: it waits for that turn, as the model does.
#[tokio::test]
async fn a_message_waits_with_the_model_for_the_agents_own_turn() {
    let (engine, tmp) = configured().await;
    let seg = open_segment(&engine).await;
    let hosted = connected(&engine, &tmp, seg).await;
    let turn = hosted.starts_own_turn().await;
    pick_model(&engine, "new").await;
    let row = engine
        .send_owner_message("hello".into(), Vec::new(), None)
        .await
        .unwrap();

    engine.pump().await;
    assert!(asked(&hosted).is_empty());
    let kept = svc::get_row(&engine.db.conn, row.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.status, Some(OwnerStatus::Queued));
    assert_eq!(engine.state.lock().await.last_error, None, "nothing failed");

    hosted.ends_own_turn(turn).await;
    engine.pump().await;
    until_asked(&hosted, &["model=new", "prompt"]).await;
}

/// Refused, a change is told, and the turn that runs by the time it is heard
/// of has not failed. The agent isn't asked again with every message.
#[tokio::test]
async fn a_refused_model_is_told_and_fails_no_turn() {
    let (engine, tmp) = configured().await;
    let seg = open_segment(&engine).await;
    let hosted = connected(&engine, &tmp, seg).await;
    let mut seen = 0;
    hosted.driver.push_setter_outcome(SetterOutcome::Refused {
        message: "no such model".into(),
    });
    pick_model(&engine, "gone").await;
    let row = engine
        .send_owner_message("hello".into(), Vec::new(), None)
        .await
        .unwrap();
    engine.pump().await;
    until_asked(&hosted, &["model=gone", "prompt"]).await;

    hosted.finish_turn("Hi.", StopReason::EndTurn, None).await;
    hear(&engine, &hosted, &mut seen).await;
    let told = markers_named(&engine, "options_refused").await;
    assert_eq!(told.len(), 1);
    assert!(told[0]["error"].as_str().unwrap().contains("no such model"));
    let row = svc::get_row(&engine.db.conn, row.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, Some(OwnerStatus::Answered));
    assert_eq!(
        data_of(&reply_of(&engine, row.batch_id.unwrap()).await)["state"],
        "done"
    );
}

/// Saved while the session was being opened on the options before, with no
/// connection to set them on yet.
#[tokio::test]
async fn a_model_picked_while_the_session_opens_is_set_before_the_message() {
    let (engine, tmp) = configured().await;
    let seg = open_segment(&engine).await;
    pick_model(&engine, "new").await;
    let hosted = connected(&engine, &tmp, seg).await;
    engine
        .send_owner_message("hello".into(), Vec::new(), None)
        .await
        .unwrap();
    engine.pump().await;
    until_asked(&hosted, &["model=new", "prompt"]).await;
}

/// An agent that is long in answering may have set the option all the same:
/// going back to the one before is asked for too.
#[tokio::test]
async fn a_model_the_agent_was_long_in_taking_is_taken_back() {
    let (engine, tmp) = configured().await;
    let seg = open_segment(&engine).await;
    let hosted = connected(&engine, &tmp, seg).await;
    pick_model(&engine, "first").await;

    let answers = Arc::new(tokio::sync::Notify::new());
    let steps = vec![FakeStep::Wait(Arc::clone(&answers))];
    hosted.driver.script(FakeCall::SetOption, steps);
    pick_model(&engine, "slow").await;
    answers.notify_one();
    pick_model(&engine, "first").await;
    until_asked(&hosted, &["model=first", "model=slow", "model=first"]).await;
}
