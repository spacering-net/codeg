//! Hermes selector tests.

use super::*;
use crate::acp::dialect::hermes::selectors::{hermes_mode_option, synthesize_hermes_model_option};
use crate::acp::dialect::hermes::{fold_hermes_config_options, hermes_choice_provider};
use crate::acp::dialect::selectors::set_select_current;
use agent_client_protocol::Channel;

// Shape of `session/new`'s `models` from Hermes 0.21.6: an inventory
// provider's rows, then codeg's named endpoint's, then an Ollama tag.
fn hermes_models() -> serde_json::Value {
    serde_json::json!({
        "currentModelId": "custom:codeg:glm-5.2",
        "availableModels": [
            {"modelId": "openrouter:anthropic/claude-opus-5.5",
             "name": "OpenRouter · anthropic/claude-opus-5.5",
             "description": "Provider: OpenRouter"},
            {"modelId": "custom:codeg:glm-5.2", "name": "glm-5.2",
             "description": "Provider: codeg • current"},
            {"modelId": "custom:codeg:kimi-k3", "name": "kimi-k3",
             "description": "Provider: codeg"},
            {"modelId": "openrouter:openai/gpt-6",
             "name": "OpenRouter · openai/gpt-6",
             "description": "Provider: OpenRouter"},
            {"modelId": "custom:ollama:llama3:8b", "name": "llama3:8b",
             "description": "Provider: Ollama • 8k context"}
        ]
    })
}

fn hermes_modes() -> SessionModeState {
    serde_json::from_value(serde_json::json!({
        "currentModeId": "default",
        "availableModes": [
            {"id": "default", "name": "Default", "description": "Ask before edits."},
            {"id": "accept_edits", "name": "Accept Edits"},
            {"id": "dont_ask", "name": "Don't Ask"}
        ]
    }))
    .expect("modes")
}

fn select(option: &SessionConfigOptionInfo) -> &SessionConfigSelectInfo {
    match &option.kind {
        SessionConfigKindInfo::Select(sel) => sel,
        other => panic!("select expected, got {other:?}"),
    }
}

#[test]
fn hermes_models_become_a_model_selector_grouped_by_provider() {
    let option = synthesize_hermes_model_option(Some(&hermes_models())).expect("selector");
    assert_eq!(option.id, "model");
    assert_eq!(option.category.as_deref(), Some("model"));
    let sel = select(&option);
    assert_eq!(sel.current_value, "custom:codeg:glm-5.2");
    let groups: Vec<(&str, &str, Vec<&str>)> = sel
        .groups
        .iter()
        .map(|g| {
            (
                g.group.as_str(),
                g.name.as_str(),
                g.options.iter().map(|o| o.name.as_str()).collect(),
            )
        })
        .collect();
    assert_eq!(
        groups,
        [
            (
                "OpenRouter",
                "OpenRouter",
                vec!["anthropic/claude-opus-5.5", "openai/gpt-6"]
            ),
            ("codeg", "codeg", vec!["glm-5.2", "kimi-k3"]),
            ("Ollama", "Ollama", vec!["llama3:8b"]),
        ]
    );
    // The flat list is the same rows, in Hermes' order, values untouched.
    let values: Vec<_> = sel.options.iter().map(|o| o.value.as_str()).collect();
    assert_eq!(
        values,
        [
            "openrouter:anthropic/claude-opus-5.5",
            "custom:codeg:glm-5.2",
            "custom:codeg:kimi-k3",
            "openrouter:openai/gpt-6",
            "custom:ollama:llama3:8b",
        ]
    );
    assert_eq!(sel.options[0].name, "anthropic/claude-opus-5.5");
    // The provider and the stale `current` mark leave the descriptions;
    // any other note stays.
    let notes: Vec<_> = sel
        .options
        .iter()
        .map(|o| o.description.as_deref())
        .collect();
    assert_eq!(notes, [None, None, None, None, Some("8k context")]);
}

#[test]
fn hermes_rows_without_a_label_group_by_their_provider_id() {
    let models = serde_json::json!({
        "currentModelId": "custom:ollama:llama3:8b",
        "availableModels": [
            {"modelId": "custom:ollama:llama3:8b", "name": "llama3:8b"},
            {"modelId": "custom:ollama:qwen:7b", "name": "qwen:7b"},
            {"modelId": "custom:glm-5.2", "name": "glm-5.2"},
            {"modelId": "anthropic:claude-opus-5.5", "name": "claude-opus-5.5"}
        ]
    });
    let option = synthesize_hermes_model_option(Some(&models)).unwrap();
    let keys: Vec<_> = select(&option)
        .groups
        .iter()
        .map(|g| (g.group.as_str(), g.options.len()))
        .collect();
    assert_eq!(
        keys,
        [("custom:ollama", 2), ("custom", 1), ("anthropic", 1)]
    );
}

#[test]
fn a_hermes_row_naming_no_provider_leaves_the_list_flat() {
    let models = serde_json::json!({
        "currentModelId": "glm-5.2",
        "availableModels": [
            {"modelId": "custom:codeg:kimi-k3", "name": "kimi-k3",
             "description": "Provider: codeg"},
            {"modelId": "glm-5.2", "name": "glm-5.2"}
        ]
    });
    let option = synthesize_hermes_model_option(Some(&models)).unwrap();
    let sel = select(&option);
    assert!(sel.groups.is_empty());
    assert_eq!(sel.options.len(), 2);
    assert_eq!(sel.current_value, "glm-5.2");
    assert_eq!(sel.options[0].description, None);
}

#[test]
fn hermes_lists_without_models_make_no_selector() {
    assert!(synthesize_hermes_model_option(None).is_none());
    let empty = serde_json::json!({"currentModelId": "", "availableModels": []});
    assert!(synthesize_hermes_model_option(Some(&empty)).is_none());
}

#[test]
fn a_hermes_model_id_names_its_provider() {
    assert_eq!(
        hermes_choice_provider("custom:codeg:glm-5.2"),
        Some("custom:codeg")
    );
    assert_eq!(
        hermes_choice_provider("custom:ollama:llama3:8b"),
        Some("custom:ollama")
    );
    assert_eq!(hermes_choice_provider("custom:glm-5.2"), Some("custom"));
    assert_eq!(
        hermes_choice_provider("openrouter:anthropic/claude-opus-5.5"),
        Some("openrouter")
    );
    assert_eq!(hermes_choice_provider("glm-5.2"), None);
    assert_eq!(hermes_choice_provider(":glm"), None);
    assert_eq!(hermes_choice_provider("openrouter:"), None);
}

#[test]
fn hermes_modes_become_the_mode_selector() {
    let option = hermes_mode_option(&hermes_modes()).expect("selector");
    assert_eq!(option.id, "mode");
    assert_eq!(option.name, "Mode");
    assert_eq!(option.category.as_deref(), Some("mode"));
    let sel = select(&option);
    assert_eq!(sel.current_value, "default");
    let values: Vec<_> = sel.options.iter().map(|o| o.value.as_str()).collect();
    assert_eq!(values, ["default", "accept_edits", "dont_ask"]);
}

/// The two requests Hermes' selectors go out on, as the agent side of a
/// test pipe receives them.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonRpcRequest)]
#[request(method = "session/set_model", response = serde_json::Value)]
#[serde(transparent)]
struct FakeHermesSetModel(serde_json::Value);

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonRpcRequest)]
#[request(method = "session/set_mode", response = serde_json::Value)]
#[serde(transparent)]
struct FakeHermesSetMode(serde_json::Value);

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonRpcRequest)]
#[request(method = "session/set_config_option", response = serde_json::Value)]
#[serde(transparent)]
struct FakeHermesSetConfigOption(serde_json::Value);

type Log = Arc<std::sync::Mutex<Vec<(&'static str, serde_json::Value)>>>;

/// Hermes 0.22.6's own `configOptions` (`acp_adapter/gateway_session_meta.py`
/// `config_options`): its edit policy, the `hermes_models()` rows plus
/// `extra_models` as `model`, and its reasoning effort, `default` offered
/// only while no level is set.
fn hermes_native_options_json(
    policy: &str,
    model: &str,
    effort: &str,
    extra_models: &[(&str, &str)],
) -> serde_json::Value {
    let mut models: Vec<serde_json::Value> = hermes_models()["availableModels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| serde_json::json!({"value": m["modelId"], "name": m["name"]}))
        .collect();
    models.extend(
        extra_models
            .iter()
            .map(|(value, name)| serde_json::json!({"value": value, "name": name})),
    );
    let levels = [
        "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
    ];
    let efforts: Vec<serde_json::Value> = (effort == "default")
        .then_some("default")
        .into_iter()
        .chain(levels)
        .map(|v| serde_json::json!({"value": v, "name": v}))
        .collect();
    serde_json::json!([
        {"type": "select", "id": "edit_approval_policy", "name": "Edits",
         "category": "mode", "currentValue": policy,
         "options": [
             {"value": "ask", "name": "Default"},
             {"value": "workspace_session", "name": "Accept Edits"},
             {"value": "session", "name": "Don't Ask"}
         ]},
        {"type": "select", "id": "model", "name": "Model", "category": "model",
         "currentValue": model, "options": models},
        {"type": "select", "id": "reasoning_effort", "name": "Reasoning effort",
         "category": "thought_level", "currentValue": effort, "options": efforts}
    ])
}

fn hermes_native_options(
    policy: &str,
    model: &str,
    effort: &str,
    extra_models: &[(&str, &str)],
) -> Vec<SessionConfigOption> {
    serde_json::from_value(hermes_native_options_json(
        policy,
        model,
        effort,
        extra_models,
    ))
    .expect("Hermes 0.22.6 options")
}

/// A fake Hermes on the agent end of `agent_end` that logs what it is
/// sent and answers `{}` — or, for a model switch while `busy`, Hermes'
/// own refusal. Its `session/set_config_option` answers as 0.22.2 does (an
/// empty list), or with `native` as 0.22.6 does: its whole list, the
/// option it was sent set (a session on `custom:codeg:glm-5.2` that asks
/// before edits otherwise).
fn fake_hermes(
    agent_end: Channel,
    log: &Log,
    busy: bool,
    native: bool,
) -> tokio::task::JoinHandle<Result<(), agent_client_protocol::Error>> {
    let (model_log, mode_log, option_log) = (Arc::clone(log), Arc::clone(log), Arc::clone(log));
    tokio::spawn(
        Agent
            .builder()
            .on_receive_request(
                async move |req: FakeHermesSetModel,
                            responder: Responder<serde_json::Value>,
                            _cx: ConnectionTo<Client>| {
                    model_log.lock().unwrap().push(("set_model", req.0));
                    if busy {
                        return responder.respond_with_error(
                            agent_client_protocol::util::internal_error(
                                "Session is busy; switch models while the session is idle",
                            ),
                        );
                    }
                    responder.respond(serde_json::json!({}))
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async move |req: FakeHermesSetMode,
                            responder: Responder<serde_json::Value>,
                            _cx: ConnectionTo<Client>| {
                    mode_log.lock().unwrap().push(("set_mode", req.0));
                    responder.respond(serde_json::json!({}))
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async move |req: FakeHermesSetConfigOption,
                            responder: Responder<serde_json::Value>,
                            _cx: ConnectionTo<Client>| {
                    let answer = if native {
                        let value = req.0["value"].as_str().unwrap_or_default();
                        let pick = |id: &str, default: &'static str| {
                            if req.0["configId"] == id {
                                value.to_string()
                            } else {
                                default.to_string()
                            }
                        };
                        hermes_native_options_json(
                            &pick("edit_approval_policy", "ask"),
                            &pick("model", "custom:codeg:glm-5.2"),
                            &pick("reasoning_effort", "default"),
                            &[],
                        )
                    } else {
                        serde_json::json!([])
                    };
                    option_log
                        .lock()
                        .unwrap()
                        .push(("set_config_option", req.0));
                    responder.respond(serde_json::json!({"configOptions": answer}))
                },
                on_receive_request!(),
            )
            .connect_with(agent_end, async |_cx: ConnectionTo<Client>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            }),
    )
}

fn hermes_state() -> Arc<RwLock<SessionState>> {
    Arc::new(RwLock::new(SessionState::new(
        "conn-hermes".to_string(),
        AgentType::Hermes,
        None,
        "win".to_string(),
        None,
    )))
}

/// Open a session on a fake Hermes with `prefs` saved (and `legacy_mode`
/// as the composer's saved legacy mode), and return what Hermes was sent
/// with the session state afterwards.
async fn establish(
    prefs: BTreeMap<String, String>,
    legacy_mode: Option<&str>,
) -> (
    Vec<(&'static str, serde_json::Value)>,
    Arc<RwLock<SessionState>>,
) {
    establish_with(prefs, legacy_mode, Vec::new()).await
}

/// [`establish`], on a Hermes whose session reply also carries `initial`
/// as its `configOptions` (0.22.6 does; 0.22.2 sends none).
async fn establish_with(
    prefs: BTreeMap<String, String>,
    legacy_mode: Option<&str>,
    initial: Vec<SessionConfigOption>,
) -> (
    Vec<(&'static str, serde_json::Value)>,
    Arc<RwLock<SessionState>>,
) {
    let log: Log = Arc::default();
    let (client_end, agent_end) = Channel::duplex();
    let agent = fake_hermes(agent_end, &log, false, !initial.is_empty());
    let state = hermes_state();
    let establishment_state = Arc::clone(&state);
    let legacy_mode = legacy_mode.map(str::to_string);
    Client
        .builder()
        .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
            let response = NewSessionResponse::new(SessionId::new("s1")).modes(hermes_modes());
            let session = AgentSession::attach(&cx, response)?;
            apply_and_emit_session_config_options(
                &cx,
                &session,
                &establishment_state,
                &EventEmitter::Noop,
                AgentType::Hermes,
                None,
                Some(&hermes_models()),
                legacy_mode.as_deref(),
                &prefs,
                initial.clone(),
            )
            .await?;
            Ok(())
        })
        .await
        .expect("the establishment runs");
    agent.abort();
    let sent = log.lock().unwrap().clone();
    (sent, state)
}

fn current(state: &SessionState) -> BTreeMap<String, String> {
    current_config_option_values(state.config_options.as_deref().unwrap_or_default())
}

#[tokio::test]
async fn a_hermes_session_restores_the_saved_model_and_mode_on_hermes_channels() {
    let (sent, state) = establish(
        BTreeMap::from([
            ("model".to_string(), "custom:codeg:kimi-k3".to_string()),
            ("mode".to_string(), "accept_edits".to_string()),
        ]),
        None,
    )
    .await;
    assert_eq!(
        sent,
        [
            (
                "set_model",
                serde_json::json!({"sessionId": "s1", "modelId": "custom:codeg:kimi-k3"})
            ),
            (
                "set_mode",
                serde_json::json!({"sessionId": "s1", "modeId": "accept_edits"})
            ),
        ],
        "never a session/set_config_option, which Hermes stores and ignores"
    );
    let state = state.read().await;
    let ids: Vec<_> = state
        .config_options
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|o| o.id.as_str())
        .collect();
    assert_eq!(ids, ["model", "mode"]);
    assert_eq!(
        current(&state),
        BTreeMap::from([
            ("mode".to_string(), "accept_edits".to_string()),
            ("model".to_string(), "custom:codeg:kimi-k3".to_string()),
        ])
    );
    assert_eq!(
        state.agent_chosen_config_values,
        BTreeMap::from([
            ("mode".to_string(), "default".to_string()),
            ("model".to_string(), "custom:codeg:glm-5.2".to_string()),
        ]),
        "Hermes' own picks, from before the replay"
    );
}

#[tokio::test]
async fn a_hermes_session_restores_nothing_it_already_runs_or_no_longer_offers() {
    let (sent, state) = establish(
        BTreeMap::from([
            ("model".to_string(), "custom:codeg:glm-5.2".to_string()),
            ("mode".to_string(), "retired_mode".to_string()),
        ]),
        None,
    )
    .await;
    assert!(sent.is_empty(), "{sent:?}");
    assert_eq!(
        current(&*state.read().await)
            .get("model")
            .map(String::as_str),
        Some("custom:codeg:glm-5.2")
    );
}

#[tokio::test]
async fn a_mode_saved_on_the_legacy_selector_is_restored() {
    let (sent, state) = establish(BTreeMap::new(), Some("dont_ask")).await;
    assert_eq!(
        sent,
        [(
            "set_mode",
            serde_json::json!({"sessionId": "s1", "modeId": "dont_ask"})
        )]
    );
    assert_eq!(
        current(&*state.read().await)
            .get("mode")
            .map(String::as_str),
        Some("dont_ask")
    );
}

/// Run `set_config_option_for_agent` for Hermes over a pipe, on a session
/// whose selectors were built from `hermes_models()`.
async fn pick(
    config_id: &str,
    value: &str,
    busy: bool,
) -> (
    Result<SetterOutcome, String>,
    Vec<(&'static str, serde_json::Value)>,
    BTreeMap<String, String>,
) {
    let (outcome, sent, state) = pick_with(config_id, value, busy, false).await;
    let current = current(&*state.read().await);
    (outcome, sent, current)
}

/// [`pick`] on a 0.22.6 Hermes (`native`), whose session also shows its
/// own `reasoning_effort`; returns the session's state.
async fn pick_with(
    config_id: &str,
    value: &str,
    busy: bool,
    native: bool,
) -> (
    Result<SetterOutcome, String>,
    Vec<(&'static str, serde_json::Value)>,
    Arc<RwLock<SessionState>>,
) {
    let log: Log = Arc::default();
    let (client_end, agent_end) = Channel::duplex();
    let agent = fake_hermes(agent_end, &log, busy, native);
    let state = hermes_state();
    let mut opts = vec![
        synthesize_hermes_model_option(Some(&hermes_models())).unwrap(),
        hermes_mode_option(&hermes_modes()).unwrap(),
    ];
    if native {
        opts.extend(
            map_session_config_options(&hermes_native_options(
                "ask",
                "custom:codeg:glm-5.2",
                "default",
                &[],
            ))
            .into_iter()
            .filter(|o| o.id == "reasoning_effort"),
        );
    }
    emit_with_state(
        &state,
        &EventEmitter::Noop,
        AcpEvent::SessionConfigOptions {
            config_options: opts,
        },
    )
    .await;
    let setter_state = Arc::clone(&state);
    let (config_id, value) = (config_id.to_string(), value.to_string());
    let outcome = Client
        .builder()
        .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
            Ok(set_config_option_for_agent(
                AgentType::Hermes,
                &cx,
                &SessionId::new("s1"),
                &setter_state,
                &EventEmitter::Noop,
                config_id,
                value,
            )
            .await
            .map_err(|e| e.to_string()))
        })
        .await
        .expect("client connection");
    agent.abort();
    let sent = log.lock().unwrap().clone();
    (outcome, sent, state)
}

#[tokio::test]
async fn picking_a_hermes_model_switches_it_with_set_model() {
    let (outcome, sent, current) = pick("model", "openrouter:openai/gpt-6", false).await;
    assert_eq!(outcome, Ok(SetterOutcome::Accepted));
    assert_eq!(
        sent,
        [(
            "set_model",
            serde_json::json!({"sessionId": "s1", "modelId": "openrouter:openai/gpt-6"})
        )]
    );
    assert_eq!(
        current.get("model").map(String::as_str),
        Some("openrouter:openai/gpt-6")
    );
}

#[tokio::test]
async fn a_model_switch_hermes_refuses_leaves_the_selector_as_it_was() {
    let (outcome, _, current) = pick("model", "openrouter:openai/gpt-6", true).await;
    assert!(
        outcome
            .as_ref()
            .is_err_and(|e| e.contains("Session is busy")),
        "{outcome:?}"
    );
    assert_eq!(
        current.get("model").map(String::as_str),
        Some("custom:codeg:glm-5.2")
    );
}

/// A plain `session/set_mode` (`codeg-cli run --mode`) or the agent's own
/// switch moves the selector codeg built from Hermes' modes; an agent's
/// own mode selector is left to report itself.
#[tokio::test]
async fn a_legacy_mode_switch_moves_the_synthesized_mode_selector() {
    let hermes = hermes_state();
    let mut claude = SessionState::new(
        "conn-claude".to_string(),
        AgentType::ClaudeCode,
        None,
        "win".to_string(),
        None,
    );
    claude.config_options = Some(vec![hermes_mode_option(&hermes_modes()).unwrap()]);
    let claude = Arc::new(RwLock::new(claude));
    emit_with_state(
        &hermes,
        &EventEmitter::Noop,
        AcpEvent::SessionConfigOptions {
            config_options: vec![hermes_mode_option(&hermes_modes()).unwrap()],
        },
    )
    .await;
    for state in [&hermes, &claude] {
        sync_synthesized_mode_option(state, &EventEmitter::Noop, "dont_ask").await;
    }
    assert_eq!(
        current(&*hermes.read().await)
            .get("mode")
            .map(String::as_str),
        Some("dont_ask")
    );
    assert_eq!(
        current(&*claude.read().await)
            .get("mode")
            .map(String::as_str),
        Some("default")
    );
}

#[tokio::test]
async fn picking_a_hermes_mode_switches_it_with_set_mode() {
    let (outcome, sent, current) = pick("mode", "accept_edits", false).await;
    assert_eq!(
        outcome,
        Ok(SetterOutcome::Confirmed {
            current: "accept_edits".to_string()
        })
    );
    assert_eq!(
        sent,
        [(
            "set_mode",
            serde_json::json!({"sessionId": "s1", "modeId": "accept_edits"})
        )]
    );
    assert_eq!(
        current.get("mode").map(String::as_str),
        Some("accept_edits")
    );
}

/// The selectors codeg built for a session on `hermes_models()` and
/// `hermes_modes()`.
fn codeg_hermes_selectors() -> Vec<SessionConfigOptionInfo> {
    vec![
        synthesize_hermes_model_option(Some(&hermes_models())).unwrap(),
        hermes_mode_option(&hermes_modes()).unwrap(),
    ]
}

fn ids(opts: &[SessionConfigOptionInfo]) -> Vec<&str> {
    opts.iter().map(|o| o.id.as_str()).collect()
}

#[test]
fn hermes_own_options_move_the_selectors_codeg_built() {
    let shown = codeg_hermes_selectors();
    let native = map_session_config_options(&hermes_native_options(
        "workspace_session",
        "custom:codeg:kimi-k3",
        "high",
        &[],
    ));
    let folded = fold_hermes_config_options(&shown, native);
    assert_eq!(
        ids(&folded),
        ["model", "mode", "reasoning_effort"],
        "one control per setting"
    );
    assert_eq!(
        current_config_option_values(&folded),
        BTreeMap::from([
            ("mode".to_string(), "accept_edits".to_string()),
            ("model".to_string(), "custom:codeg:kimi-k3".to_string()),
            ("reasoning_effort".to_string(), "high".to_string()),
        ])
    );
    // The model selector keeps codeg's groups, names and notes.
    let (before, after) = (select(&shown[0]), select(&folded[0]));
    assert_eq!(after.groups, before.groups);
    assert_eq!(after.options, before.options);
    assert_eq!(
        (folded[0].name.as_str(), folded[1].name.as_str()),
        (shown[0].name.as_str(), "Mode")
    );
}

#[test]
fn each_hermes_edit_policy_is_one_of_its_legacy_modes() {
    let shown = codeg_hermes_selectors();
    let mode_after = |policy: &str| {
        let native = map_session_config_options(&hermes_native_options(
            policy,
            "custom:codeg:glm-5.2",
            "default",
            &[],
        ));
        current_config_option_values(&fold_hermes_config_options(&shown, native))
            .get("mode")
            .cloned()
    };
    for (policy, mode) in [
        ("ask", "default"),
        ("workspace_session", "accept_edits"),
        ("session", "dont_ask"),
    ] {
        assert_eq!(mode_after(policy).as_deref(), Some(mode), "{policy}");
    }
    // A policy this build does not know leaves the mode where it was.
    let mut shown_on = shown.clone();
    set_select_current(&mut shown_on, "mode", "dont_ask");
    let native = map_session_config_options(&hermes_native_options(
        "never",
        "custom:codeg:glm-5.2",
        "default",
        &[],
    ));
    assert_eq!(
        current_config_option_values(&fold_hermes_config_options(&shown_on, native))
            .get("mode")
            .map(String::as_str),
        Some("dont_ask")
    );
}

#[test]
fn a_model_hermes_lists_only_after_a_switch_joins_its_providers_group() {
    let shown = codeg_hermes_selectors();
    let native = map_session_config_options(&hermes_native_options(
        "ask",
        "custom:codeg:nowhere:no-such-model",
        "default",
        &[
            // What a `/model nowhere:no-such-model` adds on 0.22.6.
            (
                "custom:codeg:nowhere:no-such-model",
                "custom:codeg · nowhere:no-such-model",
            ),
            ("deepseek:deepseek-v4", "DeepSeek · deepseek-v4"),
        ],
    ));
    let folded = fold_hermes_config_options(&shown, native);
    let sel = select(&folded[0]);
    assert_eq!(sel.current_value, "custom:codeg:nowhere:no-such-model");
    let groups: Vec<(&str, &str, Vec<&str>)> = sel
        .groups
        .iter()
        .map(|g| {
            (
                g.group.as_str(),
                g.name.as_str(),
                g.options.iter().map(|o| o.name.as_str()).collect(),
            )
        })
        .collect();
    assert_eq!(
        groups,
        [
            (
                "OpenRouter",
                "OpenRouter",
                vec!["anthropic/claude-opus-5.5", "openai/gpt-6"]
            ),
            (
                "codeg",
                "codeg",
                vec!["glm-5.2", "kimi-k3", "nowhere:no-such-model"]
            ),
            ("Ollama", "Ollama", vec!["llama3:8b"]),
            ("DeepSeek", "DeepSeek", vec!["deepseek-v4"]),
        ]
    );
    assert_eq!(sel.options.len(), 7);
}

#[test]
fn a_hermes_row_naming_no_provider_leaves_its_model_list_flat() {
    let shown = codeg_hermes_selectors();
    let native = map_session_config_options(&hermes_native_options(
        "ask",
        "glm-5.2",
        "default",
        &[("glm-5.2", "glm-5.2")],
    ));
    let sel = select(&fold_hermes_config_options(&shown, native)[0]).clone();
    assert!(sel.groups.is_empty());
    assert_eq!(sel.current_value, "glm-5.2");
    assert_eq!(sel.options.len(), 6);
    assert_eq!(sel.options[0].name, "anthropic/claude-opus-5.5");
}

#[test]
fn without_codegs_mode_selector_hermes_keeps_its_edit_policy() {
    let shown = vec![synthesize_hermes_model_option(Some(&hermes_models())).unwrap()];
    let native = map_session_config_options(&hermes_native_options(
        "session",
        "custom:codeg:glm-5.2",
        "default",
        &[],
    ));
    let folded = fold_hermes_config_options(&shown, native);
    assert_eq!(
        ids(&folded),
        ["model", "edit_approval_policy", "reasoning_effort"]
    );
}

#[test]
fn an_empty_hermes_answer_keeps_the_selectors_codeg_built() {
    // 0.22.2 answers `session/set_config_option` with an empty list.
    let shown = codeg_hermes_selectors();
    assert_eq!(fold_hermes_config_options(&shown, Vec::new()), shown);
}

#[tokio::test]
async fn a_hermes_0_22_6_session_shows_one_control_per_setting() {
    let (sent, state) = establish_with(
        BTreeMap::from([
            ("model".to_string(), "custom:codeg:kimi-k3".to_string()),
            ("mode".to_string(), "accept_edits".to_string()),
            ("reasoning_effort".to_string(), "high".to_string()),
        ]),
        None,
        hermes_native_options("ask", "custom:codeg:glm-5.2", "default", &[]),
    )
    .await;
    assert_eq!(
        sent,
        [
            (
                "set_config_option",
                serde_json::json!({
                    "sessionId": "s1", "configId": "reasoning_effort", "value": "high"
                })
            ),
            (
                "set_model",
                serde_json::json!({"sessionId": "s1", "modelId": "custom:codeg:kimi-k3"})
            ),
            (
                "set_mode",
                serde_json::json!({"sessionId": "s1", "modeId": "accept_edits"})
            ),
        ]
    );
    let state = state.read().await;
    let opts = state.config_options.as_deref().unwrap_or_default();
    assert_eq!(ids(opts), ["model", "mode", "reasoning_effort"]);
    assert_eq!(
        current(&state),
        BTreeMap::from([
            ("mode".to_string(), "accept_edits".to_string()),
            ("model".to_string(), "custom:codeg:kimi-k3".to_string()),
            ("reasoning_effort".to_string(), "high".to_string()),
        ])
    );
    assert_eq!(select(&opts[0]).groups.len(), 3, "codeg's grouped list");
}

/// What Hermes 0.22.6 pushes after a switch, from codeg or elsewhere,
/// moves codeg's selectors instead of replacing them.
#[tokio::test]
async fn a_hermes_push_moves_the_selectors_codeg_built() {
    let state = hermes_state();
    let mut shown = codeg_hermes_selectors();
    shown.extend(
        map_session_config_options(&hermes_native_options(
            "ask",
            "custom:codeg:glm-5.2",
            "default",
            &[],
        ))
        .into_iter()
        .filter(|o| o.id == "reasoning_effort"),
    );
    emit_with_state(
        &state,
        &EventEmitter::Noop,
        AcpEvent::SessionConfigOptions {
            config_options: shown.clone(),
        },
    )
    .await;
    // As the session's update handling receives it.
    let push: SessionUpdate = serde_json::from_value(serde_json::json!({
        "sessionUpdate": "config_option_update",
        "configOptions": hermes_native_options_json(
            "session",
            "openrouter:openai/gpt-6",
            "low",
            &[],
        ),
    }))
    .expect("a config_option_update");
    emit_conversation_update(
        &state,
        &EventEmitter::Noop,
        AgentType::Hermes,
        push,
        None,
        &mut ToolCallOutputCache::default(),
        &mut CodeBuddyLiveState::default(),
    )
    .await;
    let state = state.read().await;
    let opts = state.config_options.as_deref().unwrap_or_default();
    assert_eq!(ids(opts), ["model", "mode", "reasoning_effort"]);
    assert_eq!(
        current(&state),
        BTreeMap::from([
            ("mode".to_string(), "dont_ask".to_string()),
            ("model".to_string(), "openrouter:openai/gpt-6".to_string()),
            ("reasoning_effort".to_string(), "low".to_string()),
        ])
    );
    assert_eq!(select(&opts[0]).groups, select(&shown[0]).groups);
    // Once a level is set Hermes stops offering `default`: its list is
    // taken as it comes.
    assert!(!select(&opts[2])
        .options
        .iter()
        .any(|o| o.value == "default"));
}

/// An establishment's own list is the whole truth, whatever the session
/// showed before (a fork's or a load's parent, say).
#[tokio::test]
async fn a_hermes_establishment_list_replaces_what_was_shown() {
    let state = hermes_state();
    emit_with_state(
        &state,
        &EventEmitter::Noop,
        AcpEvent::SessionConfigOptions {
            config_options: codeg_hermes_selectors(),
        },
    )
    .await;
    emit_session_config_options_values(
        &state,
        &EventEmitter::Noop,
        hermes_native_options("ask", "custom:codeg:glm-5.2", "default", &[]),
    )
    .await;
    let state = state.read().await;
    assert_eq!(
        ids(state.config_options.as_deref().unwrap_or_default()),
        ["edit_approval_policy", "model", "reasoning_effort"]
    );
}

#[tokio::test]
async fn picking_hermes_reasoning_effort_keeps_codegs_other_selectors() {
    let (outcome, sent, state) = pick_with("reasoning_effort", "high", false, true).await;
    assert_eq!(
        outcome,
        Ok(SetterOutcome::Confirmed {
            current: "high".to_string()
        })
    );
    assert_eq!(
        sent,
        [(
            "set_config_option",
            serde_json::json!({
                "sessionId": "s1", "configId": "reasoning_effort", "value": "high"
            })
        )]
    );
    let state = state.read().await;
    let opts = state.config_options.as_deref().unwrap_or_default();
    assert_eq!(ids(opts), ["model", "mode", "reasoning_effort"]);
    assert_eq!(
        current(&state).get("reasoning_effort").map(String::as_str),
        Some("high")
    );
    assert_eq!(
        select(&opts[0]).groups,
        select(&codeg_hermes_selectors()[0]).groups
    );
}
