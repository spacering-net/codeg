//! TRAE CLI Max Mode selector tests.

use super::*;
use crate::acp::dialect::trae::TRAE_LISTED_MODELS;
use agent_client_protocol::schema::v1::SetSessionConfigOptionResponse;
use agent_client_protocol::Channel;

/// `session/set_model`, as the agent side of a test pipe receives it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonRpcRequest)]
#[request(method = "session/set_model", response = serde_json::Value)]
#[serde(transparent)]
struct FakeTraeSetModel(serde_json::Value);

/// TRAE CLI 0.223.0's `configOptions` (trimmed) on `model` / `effort`: bare
/// models, the ones with a max variant marked in `_meta.trae`, plus TRAE CLI
/// 0.225.0's own `context_window` select on `window` when there is one.
fn trae_options(model: &str, effort: &str, window: Option<&str>) -> Vec<SessionConfigOption> {
    let row = |value: &str, max: bool| {
        serde_json::json!({
            "value": value,
            "name": value,
            "_meta": {"trae": {
                "contextWindow": 200000,
                "maxContextWindow": if max { 1_000_000 } else { 200_000 },
                "supportsMaxMode": max,
                "isEnterpriseCustomModel": false,
                "isUserCustomModel": false
            }}
        })
    };
    let options = serde_json::from_value(serde_json::json!([
        {"id": "mode", "name": "Mode", "category": "mode", "type": "select",
         "currentValue": "default",
         "options": [{"value": "default", "name": "Workspace Edit"},
                     {"value": "plan", "name": "Plan"}]},
        {"id": "model", "name": "Model", "category": "model", "type": "select",
         "currentValue": model,
         "options": [row("DeepSeek-V4.1-Flash-1214", true), row("Doubao-Seed-3", false),
                     row("MiniMax-M4", true)]},
        {"id": "reasoning_effort", "name": "Reasoning effort",
         "category": "thought_level", "type": "select", "currentValue": effort,
         "options": [{"value": "high", "name": "High"},
                     {"value": "xhigh", "name": "Xhigh"}]}
    ]))
    .expect("TRAE config options");
    let mut options: Vec<SessionConfigOption> = options;
    if let Some(window) = window {
        options.push(
            serde_json::from_value(serde_json::json!({
                "id": "context_window", "name": "Context Window",
                "category": "model_config", "type": "select",
                "currentValue": window,
                "options": [{"value": "standard", "name": "200K"},
                            {"value": "max", "name": "1M"}]
            }))
            .expect("TRAE 0.225.0 context window option"),
        );
    }
    options
}

/// The reply's legacy `models`, with `current` in force.
fn trae_models(current: &str) -> serde_json::Value {
    let listed: Vec<_> = TRAE_LISTED_MODELS
        .iter()
        .map(|id| serde_json::json!({"modelId": id, "name": id}))
        .collect();
    serde_json::json!({"currentModelId": current, "availableModels": listed})
}

fn trae_state() -> Arc<RwLock<SessionState>> {
    Arc::new(RwLock::new(SessionState::new(
        "conn-trae".to_string(),
        AgentType::Trae,
        None,
        "trae".to_string(),
        None,
    )))
}

fn shown(state: &SessionState) -> BTreeMap<String, String> {
    current_config_option_values(state.config_options.as_deref().unwrap_or_default())
}

/// Establish a session over a pipe to a fake TRAE CLI that starts on
/// `model` / `effort` running `current_model_id`, replaying `prefs`; then
/// make each composer pick in `picks`. The fake answers
/// `set_config_option` with the list for the new value, and `set_model`
/// with `{}`, as 0.223.0 does. Returns what it was sent, in order
/// (`set_model:<id>` or `<configId>=<value>`).
async fn run_against_fake_trae(
    state: &Arc<RwLock<SessionState>>,
    start: (&str, &str, &str),
    prefs: BTreeMap<String, String>,
    picks: Vec<(&'static str, &'static str)>,
) -> Vec<String> {
    run_against_fake_trae_in(state, start, None, prefs, picks).await
}

/// [`run_against_fake_trae`] against a TRAE CLI 0.225.0 that carries its
/// own `context_window` select, starting on `window` (`None`: 0.223.0).
async fn run_against_fake_trae_in(
    state: &Arc<RwLock<SessionState>>,
    (model, effort, current_model_id): (&str, &str, &str),
    window: Option<&str>,
    prefs: BTreeMap<String, String>,
    picks: Vec<(&'static str, &'static str)>,
) -> Vec<String> {
    let sent: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let selection = Arc::new(std::sync::Mutex::new((
        model.to_string(),
        effort.to_string(),
        window.map(str::to_string),
    )));
    let (client_end, agent_end) = Channel::duplex();
    let agent = tokio::spawn({
        let model_log = Arc::clone(&sent);
        let option_log = Arc::clone(&sent);
        Agent
            .builder()
            .on_receive_request(
                async move |req: FakeTraeSetModel,
                            responder: Responder<serde_json::Value>,
                            _cx: ConnectionTo<Client>| {
                    let id = req.0["modelId"].as_str().unwrap_or_default();
                    model_log.lock().unwrap().push(format!("set_model:{id}"));
                    responder.respond(serde_json::json!({}))
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async move |req: SetSessionConfigOptionRequest,
                            responder: Responder<SetSessionConfigOptionResponse>,
                            _cx: ConnectionTo<Client>| {
                    let wire = serde_json::to_value(&req).expect("serializes");
                    let id = wire["configId"].as_str().unwrap_or_default().to_string();
                    let value = wire["value"].as_str().unwrap_or_default().to_string();
                    option_log.lock().unwrap().push(format!("{id}={value}"));
                    let options = {
                        let mut selection = selection.lock().unwrap();
                        match id.as_str() {
                            "model" => selection.0 = value,
                            "reasoning_effort" => selection.1 = value,
                            "context_window" => selection.2 = Some(value),
                            _ => {}
                        }
                        trae_options(&selection.0, &selection.1, selection.2.as_deref())
                    };
                    responder.respond(SetSessionConfigOptionResponse::new(options))
                },
                on_receive_request!(),
            )
            .connect_with(agent_end, async |_cx: ConnectionTo<Client>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            })
    });
    let initial = trae_options(model, effort, window);
    let models = trae_models(current_model_id);
    let state = Arc::clone(state);
    Client
        .builder()
        .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
            let response =
                NewSessionResponse::new(SessionId::new("s1")).config_options(initial.clone());
            let session = AgentSession::attach(&cx, response)?;
            apply_and_emit_session_config_options(
                &cx,
                &session,
                &state,
                &EventEmitter::Noop,
                AgentType::Trae,
                None,
                Some(&models),
                None,
                &prefs,
                initial,
            )
            .await?;
            for (config_id, value_id) in picks {
                set_config_option_for_agent(
                    AgentType::Trae,
                    &cx,
                    &SessionId::new("s1"),
                    &state,
                    &EventEmitter::Noop,
                    config_id.to_string(),
                    value_id.to_string(),
                )
                .await?;
            }
            Ok(())
        })
        .await
        .expect("the session runs");
    agent.abort();
    let sent = sent.lock().unwrap().clone();
    sent
}

// The pure Max Mode helpers are tested next to them, in `acp::dialect::trae`.

// `traecli.toml` asks for the max variant, which `session/new` honours:
// the switch shows it, and nothing is sent.
#[tokio::test]
async fn the_variant_trae_starts_in_is_shown_and_kept() {
    let state = trae_state();
    let sent = run_against_fake_trae(
        &state,
        ("DeepSeek-V4.1-Flash-1214", "xhigh", "DeepSeek-V4.1-Flash-1214/max/xhigh"),
        BTreeMap::new(),
        Vec::new(),
    )
    .await;
    assert!(sent.is_empty(), "{sent:?}");
    let state = state.read().await;
    assert!(state.trae_max_mode);
    assert_eq!(shown(&state).get("max_mode").map(String::as_str), Some("on"));
    assert_eq!(
        state.agent_chosen_config_values.get("max_mode").map(String::as_str),
        Some("on")
    );
}

// A saved effort replayed over a max session: the variant is re-sent with
// the new effort instead of trusting `set_config_option` to keep it.
#[tokio::test]
async fn a_replayed_effort_keeps_the_max_variant() {
    let state = trae_state();
    let prefs = BTreeMap::from([("reasoning_effort".to_string(), "high".to_string())]);
    let sent = run_against_fake_trae(
        &state,
        ("DeepSeek-V4.1-Flash-1214", "xhigh", "DeepSeek-V4.1-Flash-1214/max/xhigh"),
        prefs,
        Vec::new(),
    )
    .await;
    assert_eq!(
        sent,
        ["reasoning_effort=high", "set_model:DeepSeek-V4.1-Flash-1214/max/high"]
    );
    assert!(state.read().await.trae_max_mode);
}

// The saved pick wins over the variant TRAE started in, and goes out on
// `session/set_model`, never as a config option TRAE does not have.
#[tokio::test]
async fn a_saved_max_mode_is_replayed_as_a_session_model() {
    let state = trae_state();
    let prefs = BTreeMap::from([("max_mode".to_string(), "on".to_string())]);
    let sent = run_against_fake_trae(
        &state,
        ("DeepSeek-V4.1-Flash-1214", "xhigh", "DeepSeek-V4.1-Flash-1214/xhigh"),
        prefs,
        Vec::new(),
    )
    .await;
    assert_eq!(sent, ["set_model:DeepSeek-V4.1-Flash-1214/max/xhigh"]);
    let state = state.read().await;
    assert!(state.trae_max_mode);
    assert_eq!(shown(&state).get("max_mode").map(String::as_str), Some("on"));

    let state = trae_state();
    let prefs = BTreeMap::from([("max_mode".to_string(), "off".to_string())]);
    let sent = run_against_fake_trae(
        &state,
        ("DeepSeek-V4.1-Flash-1214", "xhigh", "DeepSeek-V4.1-Flash-1214/max/xhigh"),
        prefs,
        Vec::new(),
    )
    .await;
    assert_eq!(sent, ["set_model:DeepSeek-V4.1-Flash-1214/xhigh"]);
    assert!(!state.read().await.trae_max_mode);
}

// A model without the variant shows no switch, and a saved `on` for it is
// left alone.
#[tokio::test]
async fn a_model_without_max_mode_has_no_switch() {
    let state = trae_state();
    let prefs = BTreeMap::from([("max_mode".to_string(), "on".to_string())]);
    let sent = run_against_fake_trae(
        &state,
        ("Doubao-Seed-3", "high", "Doubao-Seed-3/high"),
        prefs,
        Vec::new(),
    )
    .await;
    assert!(sent.is_empty(), "{sent:?}");
    let state = state.read().await;
    assert!(!state.trae_max_mode);
    assert!(!shown(&state).contains_key("max_mode"));
}

// Composer picks: the switch goes out as `set_model`; while it is on, an
// effort change re-sends the variant; a model without it drops the switch,
// and coming back to one that has it does not turn max mode on by itself.
#[tokio::test]
async fn composer_picks_go_out_on_the_channel_trae_takes_them() {
    let state = trae_state();
    let sent = run_against_fake_trae(
        &state,
        ("DeepSeek-V4.1-Flash-1214", "xhigh", "DeepSeek-V4.1-Flash-1214/xhigh"),
        BTreeMap::new(),
        vec![
            ("max_mode", "on"),
            ("reasoning_effort", "high"),
            ("mode", "plan"),
            ("model", "Doubao-Seed-3"),
            ("model", "DeepSeek-V4.1-Flash-1214"),
        ],
    )
    .await;
    assert_eq!(
        sent,
        [
            "set_model:DeepSeek-V4.1-Flash-1214/max/xhigh",
            "reasoning_effort=high",
            "set_model:DeepSeek-V4.1-Flash-1214/max/high",
            "mode=plan",
            "model=Doubao-Seed-3",
            "model=DeepSeek-V4.1-Flash-1214",
        ]
    );
    let state = state.read().await;
    assert!(!state.trae_max_mode);
    assert_eq!(shown(&state).get("max_mode").map(String::as_str), Some("off"));
}

// #1541: MiniMax-M4's max variant does not take `xhigh`. Turning max mode
// on at `xhigh` — or moving to MiniMax-M4 with it on — sends the max id
// TRAE lists, at the nearest effort, and shows that effort; turning it off
// goes back to the standard variant at the effort shown.
#[tokio::test]
async fn an_effort_the_max_variant_lacks_moves_to_one_it_takes() {
    let state = trae_state();
    let sent = run_against_fake_trae(
        &state,
        ("MiniMax-M4", "xhigh", "MiniMax-M4/xhigh"),
        BTreeMap::new(),
        vec![("max_mode", "on")],
    )
    .await;
    assert_eq!(sent, ["set_model:MiniMax-M4/max/high"]);
    {
        let state = state.read().await;
        assert!(state.trae_max_mode);
        let shown = shown(&state);
        assert_eq!(shown.get("max_mode").map(String::as_str), Some("on"));
        assert_eq!(shown.get("reasoning_effort").map(String::as_str), Some("high"));
    }

    let state = trae_state();
    let sent = run_against_fake_trae(
        &state,
        ("DeepSeek-V4.1-Flash-1214", "xhigh", "DeepSeek-V4.1-Flash-1214/xhigh"),
        BTreeMap::new(),
        vec![("max_mode", "on"), ("model", "MiniMax-M4"), ("max_mode", "off")],
    )
    .await;
    assert_eq!(
        sent,
        [
            "set_model:DeepSeek-V4.1-Flash-1214/max/xhigh",
            "model=MiniMax-M4",
            "set_model:MiniMax-M4/max/high",
            "set_model:MiniMax-M4/high",
        ]
    );
    assert!(!state.read().await.trae_max_mode);
}

// On TRAE CLI 0.225.0 a Max Mode pick saved before goes to TRAE's own
// `context_window` select, unless a pick was saved for that one.
#[tokio::test]
async fn a_saved_max_mode_goes_to_trae_s_own_context_window() {
    let state = trae_state();
    let prefs = BTreeMap::from([("max_mode".to_string(), "on".to_string())]);
    let sent = run_against_fake_trae_in(
        &state,
        ("MiniMax-M4", "xhigh", "MiniMax-M4/xhigh"),
        Some("standard"),
        prefs,
        Vec::new(),
    )
    .await;
    assert_eq!(sent, ["context_window=max"]);
    {
        let state = state.read().await;
        assert!(!state.trae_max_mode);
        let shown = shown(&state);
        assert!(!shown.contains_key("max_mode"));
        assert_eq!(shown.get("context_window").map(String::as_str), Some("max"));
    }

    let state = trae_state();
    let prefs = BTreeMap::from([
        ("max_mode".to_string(), "on".to_string()),
        ("context_window".to_string(), "standard".to_string()),
    ]);
    let sent = run_against_fake_trae_in(
        &state,
        ("MiniMax-M4", "xhigh", "MiniMax-M4/xhigh"),
        Some("standard"),
        prefs,
        Vec::new(),
    )
    .await;
    assert!(sent.is_empty(), "{sent:?}");
}

// The same on connect: a saved `on` over MiniMax-M4 at `xhigh`.
#[tokio::test]
async fn a_saved_max_mode_lands_on_an_effort_the_variant_takes() {
    let state = trae_state();
    let prefs = BTreeMap::from([("max_mode".to_string(), "on".to_string())]);
    let sent = run_against_fake_trae(
        &state,
        ("MiniMax-M4", "xhigh", "MiniMax-M4/xhigh"),
        prefs,
        Vec::new(),
    )
    .await;
    assert_eq!(sent, ["set_model:MiniMax-M4/max/high"]);
    let state = state.read().await;
    assert!(state.trae_max_mode);
    let shown = shown(&state);
    assert_eq!(shown.get("max_mode").map(String::as_str), Some("on"));
    assert_eq!(shown.get("reasoning_effort").map(String::as_str), Some("high"));
}
