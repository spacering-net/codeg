//! Tests of Grok's selectors ([`super::selectors`]), and the catalog and picker
//! fixtures the connection's own Grok tests share.

use std::collections::{BTreeMap, HashMap};

use super::selectors::*;
use crate::acp::dialect::selectors::testing::FakeHost;
use crate::acp::dialect::{SelectorSource, SessionEvents};
use crate::acp::provider_binding::LaunchProvider;
use crate::acp::types::{
    AcpEvent, GrokModelCatalog, GrokModelSpec, SessionConfigKindInfo, SessionConfigOptionInfo,
    SessionConfigSelectInfo, SessionConfigSelectOptionInfo,
};
use crate::models::agent::AgentType;

/// Unwrap a select selector: the synthesizers build nothing else.
fn expect_select(kind: &SessionConfigKindInfo) -> &SessionConfigSelectInfo {
    match kind {
        SessionConfigKindInfo::Select(sel) => sel,
        other => panic!("expected a select config option, got {other:?}"),
    }
}

fn select_values(option: &SessionConfigOptionInfo) -> Vec<String> {
    expect_select(&option.kind)
        .options
        .iter()
        .map(|o| o.value.clone())
        .collect()
}

/// One `availableModels[]` entry as grok 1.0.40 ships it.
pub(crate) fn grok_catalog_entry(
    id: &str,
    name: &str,
    effort_default: Option<&str>,
) -> serde_json::Value {
    let mut meta = serde_json::json!({
        "totalContextTokens": 256000,
        "agentType": "grok-build-plan",
        "supportsReasoningEffort": effort_default.is_some(),
    });
    if let Some(default) = effort_default {
        meta["reasoningEffort"] = default.into();
        meta["reasoningEfforts"] = serde_json::json!([
            {"id": "xhigh", "value": "xhigh", "label": "Extra High", "description": "Maximum reasoning for the hardest tasks.", "default": false},
            {"id": "high", "value": "high", "label": "High", "description": "Thorough reasoning and quality. Recommended.", "default": true},
            {"id": "medium", "value": "medium", "label": "Medium", "description": "Strong quality with a faster turnaround.", "default": false},
            {"id": "low", "value": "low", "label": "Low", "description": "Fastest responses. Best for simple tasks.", "default": false}
        ]);
    }
    serde_json::json!({
        "modelId": id,
        "name": name,
        "description": format!("{name} description"),
        "_meta": meta,
    })
}

/// The catalog the issue's session received once grok had refreshed it.
pub(crate) fn grok_remote_catalog() -> Vec<serde_json::Value> {
    vec![
        grok_catalog_entry("grok-4.7", "Grok 4.7", Some("high")),
        grok_catalog_entry("grok-4.7-build-fast", "Grok 4.7 Build Fast", None),
        grok_catalog_entry("grok-4.6", "Grok 4.6", Some("high")),
        grok_catalog_entry("grok-4.5", "Grok 4.5", Some("high")),
    ]
}

/// What `session/new` / `session/load` answers while grok still has only
/// its bundled catalog — Grok 4.6 (checked) and Grok 4.5 — as
/// `(_meta, models)`.
fn grok_bundled_handshake() -> (
    serde_json::Map<String, serde_json::Value>,
    serde_json::Value,
) {
    let meta = serde_json::from_value(serde_json::json!({
        "x.ai/sessionConfig": {"options": [
            {"id": "grok-4.6", "category": "model", "label": "Grok 4.6", "selected": true},
            {"id": "grok-4.5", "category": "model", "label": "Grok 4.5", "selected": false},
            {"id": "xhigh", "category": "mode", "label": "Extra High", "selected": false},
            {"id": "high", "category": "mode", "label": "High", "selected": true},
            {"id": "medium", "category": "mode", "label": "Medium", "selected": false},
            {"id": "low", "category": "mode", "label": "Low", "selected": false}
        ]}
    }))
    .unwrap();
    let models = serde_json::json!({
        "currentModelId": "grok-4.6",
        "availableModels": [
            grok_catalog_entry("grok-4.6", "Grok 4.6", Some("high")),
            grok_catalog_entry("grok-4.5", "Grok 4.5", Some("high")),
        ],
    });
    (meta, models)
}

/// The picker the bundled handshake built, with the user's own effort pick
/// applied the way `set_grok_config_option` leaves it.
pub(crate) fn grok_handshake_picker(
    effort: &str,
) -> (Vec<SessionConfigOptionInfo>, HashMap<String, GrokModelSpec>) {
    let (meta, models) = grok_bundled_handshake();
    let specs = parse_grok_model_specs(Some(&models));
    let mut opts = synthesize_grok_config_options(Some(&meta), &specs, None).expect("a picker");
    let effort_selector = opts
        .iter_mut()
        .find(|o| o.id == GROK_EFFORT_OPTION_ID)
        .expect("an effort selector");
    let SessionConfigKindInfo::Select(sel) = &mut effort_selector.kind else {
        panic!("effort is a select");
    };
    sel.current_value = effort.to_string();
    (opts, specs)
}

#[test]
fn grok_incompatible_agent_switch_detects_stable_code() {
    // Exact shape Grok returns when switching to a model whose agentType
    // differs from the established conversation's (captured from a live
    // `session/set_model` probe against grok 0.2.94).
    let err = agent_client_protocol::Error::new(-32600, "Cannot switch to model ...").data(serde_json::json!({
        "code": "MODEL_SWITCH_INCOMPATIBLE_AGENT",
        "activeAgentType": "grok-build-plan",
        "requiredAgentType": "cursor",
        "modelId": "grok-composer-2.5-fast",
        "suggestion": "start_new_session"
    }));
    assert!(is_grok_incompatible_agent_switch(&err));

    // A different data.code, or no data at all, must NOT be swallowed —
    // those fall through to the generic error path.
    let other = agent_client_protocol::Error::new(-32603, "boom")
        .data(serde_json::json!({ "code": "SOMETHING_ELSE" }));
    assert!(!is_grok_incompatible_agent_switch(&other));
    assert!(!is_grok_incompatible_agent_switch(&agent_client_protocol::Error::internal_error()));
}

#[test]
fn synthesize_grok_config_options_yields_model_and_effort_selectors() {
    // `_meta["x.ai/sessionConfig"].options` as delivered by `session/new`
    // (captured live): both model choices and the "mode" effort choices.
    let meta: serde_json::Map<String, serde_json::Value> = serde_json::from_value(
        serde_json::json!({
            "x.ai/sessionConfig": {
                "options": [
                    {"id": "grok-4.5", "category": "model", "label": "Grok 4.5", "selected": true},
                    {"id": "grok-composer-2.5-fast", "category": "model", "label": "Composer 2.5", "selected": false},
                    {"id": "high", "category": "mode", "label": "High Effort", "selected": true},
                    {"id": "low", "category": "mode", "label": "Low Effort", "selected": false}
                ]
            }
        }),
    )
    .unwrap();

    // Empty specs → the effort selector comes from the flat `x.ai/sessionConfig`
    // "mode" list (the no-`models` fallback path).
    let opts =
        synthesize_grok_config_options(Some(&meta), &HashMap::new(), None).expect("should synthesize");
    assert_eq!(opts.len(), 2, "model + effort selectors");

    let model = &opts[0];
    assert_eq!(model.id, GROK_MODEL_OPTION_ID);
    assert_eq!(model.category.as_deref(), Some("model"));
    let model_sel = expect_select(&model.kind);
    // Both models appear (agent-type filtering is deliberately NOT applied —
    // cross-type switches are handled gracefully at set time instead).
    assert_eq!(model_sel.options.len(), 2);
    assert_eq!(model_sel.current_value, "grok-4.5", "the `selected` model is current");
    assert!(model_sel.options.iter().any(|o| o.value == "grok-composer-2.5-fast"));

    let effort = &opts[1];
    assert_eq!(effort.id, GROK_EFFORT_OPTION_ID);
    assert_eq!(effort.category.as_deref(), Some("mode"));
    let effort_sel = expect_select(&effort.kind);
    assert_eq!(effort_sel.options.len(), 2);
    assert_eq!(effort_sel.current_value, "high", "the `selected` effort is current");
    assert!(effort_sel.options.iter().any(|o| o.value == "low"));
}

#[test]
fn synthesize_grok_config_options_model_only_when_no_effort_offered() {
    // A model that doesn't advertise `supportsReasoningEffort` yields no
    // `category:"mode"` entries → only the model selector is surfaced.
    let meta: serde_json::Map<String, serde_json::Value> = serde_json::from_value(
        serde_json::json!({
            "x.ai/sessionConfig": {
                "options": [
                    {"id": "grok-composer-2.5-fast", "category": "model", "label": "Composer 2.5", "selected": true}
                ]
            }
        }),
    )
    .unwrap();
    // Empty specs → the effort selector comes from the flat `x.ai/sessionConfig`
    // "mode" list (the no-`models` fallback path).
    let opts =
        synthesize_grok_config_options(Some(&meta), &HashMap::new(), None).expect("should synthesize");
    assert_eq!(opts.len(), 1);
    assert_eq!(opts[0].id, GROK_MODEL_OPTION_ID);
}

#[test]
fn grok_set_model_params_carry_effort_override() {
    // Pure model switch → no `_meta`, so grok keeps the current effort.
    let p = build_grok_set_model_params("s1", "grok-4.5", None);
    assert_eq!(p["sessionId"], "s1");
    assert_eq!(p["modelId"], "grok-4.5");
    assert!(p.get("_meta").is_none());
    // Effort override rides in `_meta.reasoningEffort` (the key grok parses).
    let p = build_grok_set_model_params("s1", "grok-4.5", Some("high"));
    assert_eq!(p["modelId"], "grok-4.5");
    assert_eq!(p["_meta"]["reasoningEffort"], "high");
}

#[test]
fn synthesize_grok_config_options_none_without_sessionconfig() {
    let empty: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    assert!(synthesize_grok_config_options(Some(&empty), &HashMap::new(), None).is_none());
    assert!(synthesize_grok_config_options(None, &HashMap::new(), None).is_none());
}

/// Raw top-level `models` mirroring grok 0.2.99's `session/new`: grok-4.5
/// supports effort (default `xhigh`, switchable high/medium/low),
/// grok-composer-2.5-fast supports none.
fn grok_models_fixture() -> serde_json::Value {
    serde_json::json!({
        "currentModelId": "grok-4.5",
        "availableModels": [
            {
                "modelId": "grok-4.5",
                "name": "Grok 4.5",
                "_meta": {
                    "totalContextTokens": 500000,
                    "supportsReasoningEffort": true,
                    "reasoningEffort": "xhigh",
                    "reasoningEfforts": [
                        {"id": "high", "label": "High Effort", "description": "Highest quality", "default": true},
                        {"id": "medium", "label": "Medium Effort", "description": "Balanced"},
                        {"id": "low", "label": "Low Effort", "description": "Fast"}
                    ]
                }
            },
            {
                "modelId": "grok-composer-2.5-fast",
                "name": "Composer 2.5",
                "_meta": {"supportsReasoningEffort": false}
            }
        ]
    })
}

#[test]
fn parse_grok_model_specs_reads_per_model_meta() {
    let specs = parse_grok_model_specs(Some(&grok_models_fixture()));
    let g45 = specs.get("grok-4.5").expect("grok-4.5 present");
    assert!(g45.supports);
    assert_eq!(g45.default.as_deref(), Some("xhigh"));
    assert_eq!(g45.options.len(), 3);
    assert_eq!(g45.options[0].0, "high");
    // Grok's own window rides the same per-model `_meta` — the number the
    // context ring uses instead of inferring one from the model id.
    assert_eq!(g45.context_window, Some(500_000));
    let fast = specs
        .get("grok-composer-2.5-fast")
        .expect("composer present");
    assert!(!fast.supports);
    assert!(fast.default.is_none());
    assert!(fast.options.is_empty());
    // No `totalContextTokens` → no opinion (the id heuristic decides).
    assert_eq!(fast.context_window, None);
    // …and a zero window is "no opinion" too, never a ring divided by zero.
    let zeroed = parse_grok_model_specs(Some(&serde_json::json!({
        "availableModels": [{"modelId": "z", "_meta": {"totalContextTokens": 0}}]
    })));
    assert_eq!(zeroed["z"].context_window, None);
}

#[test]
fn parse_grok_model_specs_absent_models_is_empty() {
    assert!(parse_grok_model_specs(None).is_empty());
    assert!(parse_grok_model_specs(Some(&serde_json::json!({}))).is_empty());
    // Missing `_meta` degrades to supports=false / default=None / options=[].
    let bare = serde_json::json!({ "availableModels": [{"modelId": "m1", "name": "M1"}] });
    let specs = parse_grok_model_specs(Some(&bare));
    let m1 = specs.get("m1").expect("m1 present");
    assert!(!m1.supports);
    assert!(m1.default.is_none());
    assert!(m1.options.is_empty());
}

#[test]
fn build_grok_effort_option_injects_default_and_gates_supports() {
    let specs = parse_grok_model_specs(Some(&grok_models_fixture()));
    // grok-4.5: `xhigh` default is injected at the FRONT (not in the
    // switchable list), current = xhigh, with canonical labels.
    let effort = build_grok_effort_option("grok-4.5", &specs).expect("has effort");
    assert_eq!(effort.id, GROK_EFFORT_OPTION_ID);
    let sel = expect_select(&effort.kind);
    assert_eq!(sel.current_value, "xhigh");
    assert_eq!(sel.options.len(), 4, "high/medium/low + injected xhigh");
    assert_eq!(sel.options[0].value, "xhigh");
    assert_eq!(sel.options[0].name, "Max");
    // The injected default has no grok description, so it gets our canonical
    // one — every tier must have sub-text, not just high/medium/low.
    assert_eq!(
        sel.options[0].description.as_deref(),
        Some("Maximum reasoning for the most complex tasks")
    );
    assert!(sel.options.iter().all(|o| o.description.is_some()));
    // Grok's own per-tier text is preserved for the switchable tiers.
    assert!(sel
        .options
        .iter()
        .any(|o| o.value == "high" && o.name == "High" && o.description.as_deref() == Some("Highest quality")));
    // Unsupported model → no selector; unknown model → None.
    assert!(build_grok_effort_option("grok-composer-2.5-fast", &specs).is_none());
    assert!(build_grok_effort_option("nope", &specs).is_none());
}

#[test]
fn grok_resumed_session_shows_its_unlisted_saved_model() {
    // Grok 1.0.89 resuming a session whose saved `[model.fake]` is gone
    // (captured live): `currentModelId` keeps "fake", no sessionConfig row
    // is `selected` and no effort rows come with it.
    let meta: serde_json::Map<String, serde_json::Value> = serde_json::from_value(
        serde_json::json!({"x.ai/sessionConfig": {"options": [
            {"id": "grok-4.6", "category": "model", "label": "Grok 4.6", "selected": false},
            {"id": "grok-4.5", "category": "model", "label": "Grok 4.5", "selected": false}
        ]}}),
    )
    .unwrap();
    let models = serde_json::json!({
        "currentModelId": "fake",
        "availableModels": [{
            "modelId": "grok-4.6",
            "name": "Grok 4.6",
            "_meta": {
                "supportsReasoningEffort": true,
                "reasoningEffort": "high",
                "reasoningEfforts": [{"id": "high", "value": "high", "label": "High"}]
            }
        }]
    });
    let specs = parse_grok_model_specs(Some(&models));
    let opts = synthesize_grok_config_options(Some(&meta), &specs, Some("fake"))
        .expect("synthesize");
    let model = opts
        .iter()
        .find(|o| o.id == GROK_MODEL_OPTION_ID)
        .expect("model selector");
    let model_sel = expect_select(&model.kind);
    assert_eq!(model_sel.current_value, "fake", "not the first row");
    assert_eq!(
        model_sel.options.iter().map(|o| o.value.as_str()).collect::<Vec<_>>(),
        ["grok-4.6", "grok-4.5", "fake"],
        "the saved model is listed after Grok's own"
    );
    assert!(
        opts.iter().all(|o| o.id != GROK_EFFORT_OPTION_ID),
        "no effort selector borrowed from grok-4.6"
    );

    // A `selected` row still wins over the reported id, and a listed
    // reported id is not added twice.
    let selected: serde_json::Map<String, serde_json::Value> = serde_json::from_value(
        serde_json::json!({"x.ai/sessionConfig": {"options": [
            {"id": "grok-4.6", "category": "model", "label": "Grok 4.6", "selected": true},
            {"id": "grok-4.5", "category": "model", "label": "Grok 4.5", "selected": false}
        ]}}),
    )
    .unwrap();
    for reported in [Some("fake"), Some("grok-4.5"), None] {
        let opts = synthesize_grok_config_options(Some(&selected), &HashMap::new(), reported)
            .expect("synthesize");
        let sel = expect_select(&opts[0].kind);
        assert_eq!(sel.current_value, "grok-4.6", "{reported:?}");
        assert_eq!(sel.options.len(), 2, "{reported:?}");
    }
}

#[test]
fn grok_custom_model_effort_selector_follows_its_declared_levels() {
    // #993, both `session/new` replies captured from grok 1.0.62 for a
    // custom `[model."grok-4.7"]` whose endpoint lists no levels: before and
    // after the settings panel wrote `reasoning_efforts = ["low", "medium",
    // "high", "xhigh"]` (with `[models].default_reasoning_effort = "high"`).
    let session = |custom_meta: serde_json::Value, effort_rows: serde_json::Value| {
        let mut rows = vec![
            serde_json::json!({"id": "grok-4.5", "category": "model", "label": "Grok 4.5", "selected": false}),
            serde_json::json!({"id": "grok-4.7", "category": "model", "label": "Grok 4.7 (custom endpoint)", "selected": true}),
        ];
        rows.extend(effort_rows.as_array().cloned().unwrap_or_default());
        let meta: serde_json::Map<String, serde_json::Value> = serde_json::from_value(
            serde_json::json!({"x.ai/sessionConfig": {"options": rows}}),
        )
        .unwrap();
        let models = serde_json::json!({
            "currentModelId": "grok-4.7",
            "availableModels": [{
                "modelId": "grok-4.7",
                "name": "Grok 4.7 (custom endpoint)",
                "_meta": custom_meta
            }]
        });
        synthesize_grok_config_options(Some(&meta), &parse_grok_model_specs(Some(&models)), None)
            .expect("synthesize")
    };

    let before = session(
        serde_json::json!({"totalContextTokens": 500000, "agentType": "grok-build-plan"}),
        serde_json::json!([]),
    );
    assert!(
        before.iter().all(|o| o.id != GROK_EFFORT_OPTION_ID),
        "no declared levels ⇒ no effort selector"
    );

    let level = |id: &str, label: &str| -> serde_json::Value {
        serde_json::json!({"id": id, "value": id, "label": label, "description": null})
    };
    let after = session(
        serde_json::json!({
            "totalContextTokens": 500000,
            "agentType": "grok-build-plan",
            "supportsReasoningEffort": true,
            "reasoningEffort": "high",
            "reasoningEfforts": [
                level("low", "Low"),
                level("medium", "Medium"),
                level("high", "High"),
                level("xhigh", "X-High")
            ]
        }),
        serde_json::json!([
            {"id": "low", "category": "mode", "label": "Low", "selected": false},
            {"id": "medium", "category": "mode", "label": "Medium", "selected": false},
            {"id": "high", "category": "mode", "label": "High", "selected": true},
            {"id": "xhigh", "category": "mode", "label": "X-High", "selected": false}
        ]),
    );
    let effort = after
        .iter()
        .find(|o| o.id == GROK_EFFORT_OPTION_ID)
        .expect("declared levels ⇒ an effort selector");
    let sel = expect_select(&effort.kind);
    assert_eq!(sel.current_value, "high");
    let rows: Vec<(&str, &str)> = sel
        .options
        .iter()
        .map(|o| (o.value.as_str(), o.name.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            ("low", "Low"),
            ("medium", "Medium"),
            ("high", "High"),
            ("xhigh", "Max")
        ]
    );
    // Grok sends `description: null` for declared levels; every row still
    // gets the canonical sub-text.
    assert!(sel.options.iter().all(|o| o.description.is_some()));
}

#[test]
fn synthesize_grok_config_options_model_reactive_effort_for_4_5() {
    // Flat sessionConfig marks grok-4.5 current; per-model specs drive effort.
    let meta: serde_json::Map<String, serde_json::Value> = serde_json::from_value(
        serde_json::json!({
            "x.ai/sessionConfig": {
                "options": [
                    {"id": "grok-4.5", "category": "model", "label": "Grok 4.5", "selected": true},
                    {"id": "grok-composer-2.5-fast", "category": "model", "label": "Composer 2.5", "selected": false}
                ]
            }
        }),
    )
    .unwrap();
    let specs = parse_grok_model_specs(Some(&grok_models_fixture()));
    let opts = synthesize_grok_config_options(Some(&meta), &specs, None).expect("synthesize");
    assert_eq!(opts.len(), 2, "model + effort");
    let effort = opts
        .iter()
        .find(|o| o.id == GROK_EFFORT_OPTION_ID)
        .expect("effort selector");
    let sel = expect_select(&effort.kind);
    assert_eq!(sel.current_value, "xhigh", "grok-4.5's real default");
    assert!(sel.options.iter().any(|o| o.value == "xhigh" && o.name == "Max"));
}

#[test]
fn synthesize_grok_config_options_no_effort_for_composer_fast() {
    // Current model is the no-effort composer model → only the model selector.
    let meta: serde_json::Map<String, serde_json::Value> = serde_json::from_value(
        serde_json::json!({
            "x.ai/sessionConfig": {
                "options": [
                    {"id": "grok-4.5", "category": "model", "label": "Grok 4.5", "selected": false},
                    {"id": "grok-composer-2.5-fast", "category": "model", "label": "Composer 2.5", "selected": true}
                ]
            }
        }),
    )
    .unwrap();
    let specs = parse_grok_model_specs(Some(&grok_models_fixture()));
    let opts = synthesize_grok_config_options(Some(&meta), &specs, None).expect("synthesize");
    assert_eq!(opts.len(), 1);
    assert_eq!(opts[0].id, GROK_MODEL_OPTION_ID);
}

#[test]
fn set_grok_effort_selector_for_model_drops_and_adds() {
    let specs = parse_grok_model_specs(Some(&grok_models_fixture()));
    // Model + grok-4.5 effort → switching to the no-effort model DROPS effort.
    let mut opts = grok_model_options("grok-4.5");
    opts.push(build_grok_effort_option("grok-4.5", &specs).unwrap());
    assert_eq!(opts.len(), 2);
    set_grok_effort_selector_for_model(&mut opts, "grok-composer-2.5-fast", &specs);
    assert_eq!(opts.len(), 1);
    assert!(opts.iter().all(|o| o.id != GROK_EFFORT_OPTION_ID));
    // Switching back to grok-4.5 RE-ADDS it, current = xhigh.
    set_grok_effort_selector_for_model(&mut opts, "grok-4.5", &specs);
    let effort = opts
        .iter()
        .find(|o| o.id == GROK_EFFORT_OPTION_ID)
        .expect("re-added");
    let sel = expect_select(&effort.kind);
    assert_eq!(sel.current_value, "xhigh");
}

fn grok_model_options(current: &str) -> Vec<SessionConfigOptionInfo> {
    vec![SessionConfigOptionInfo {
        id: GROK_MODEL_OPTION_ID.to_string(),
        name: "Model".to_string(),
        description: None,
        category: Some("model".to_string()),
        kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
            current_value: current.to_string(),
            options: vec![
                SessionConfigSelectOptionInfo {
                    value: "grok-4.5".to_string(),
                    name: "Grok 4.5".to_string(),
                    description: None,
                    reasoning_efforts: None,
                },
                SessionConfigSelectOptionInfo {
                    value: "grok-composer-2.5-fast".to_string(),
                    name: "Composer 2.5".to_string(),
                    description: None,
                    reasoning_efforts: None,
                },
            ],
            groups: Vec::new(),
        }),
        recommended_value: None,
    }]
}

#[tokio::test]
async fn grok_incompatible_agent_switch_reverts_and_reports_without_deadlock() {
    use std::time::Duration;

    let host = FakeHost::new(AgentType::Grok);
    // The conversation is on grok-4.5; the user optimistically picked the
    // cross-agent-type Composer model, which Grok rejected mid-conversation.
    host.state().write().await.config_options = Some(grok_model_options("grok-4.5"));

    // Regression guard: the recovery previously read `config_options` inline
    // in an `if let`, holding the read guard across `emit_*` (which take the
    // write lock) → deadlock. A timeout turns that hang into a failure.
    tokio::time::timeout(
        Duration::from_secs(5),
        emit_grok_incompatible_agent_switch(&host),
    )
    .await
    .expect("recovery must complete, not deadlock on the state lock");

    let guard = host.state().read().await;

    // The optimistic pick is reverted: the authoritative model is unchanged.
    let opts = guard.config_options.as_ref().expect("options preserved");
    let sel = expect_select(&opts[0].kind);
    assert_eq!(sel.current_value, "grok-4.5");

    // Event ordering: the authoritative options (revert) precede the coded
    // error so the composer snaps back before the toast appears.
    let events = host.take_events();
    let cfg_idx = events
        .iter()
        .position(|e| matches!(e, AcpEvent::SessionConfigOptions { .. }))
        .expect("a session_config_options revert is emitted");
    let err_idx = events
        .iter()
        .position(|e| matches!(e, AcpEvent::Error { .. }))
        .expect("a coded error is emitted");
    assert!(cfg_idx < err_idx, "revert must precede the error");

    // The reverted options carry the original model.
    if let AcpEvent::SessionConfigOptions { config_options } = &events[cfg_idx] {
        let sel = expect_select(&config_options[0].kind);
        assert_eq!(sel.current_value, "grok-4.5");
    }

    // Exactly one error, carrying the localizable code (not a raw message)
    // and recoverable — no generic double-emit.
    let errors: Vec<(Option<String>, bool)> = events
        .iter()
        .filter_map(|e| match e {
            AcpEvent::Error {
                code, terminal, ..
            } => Some((code.clone(), *terminal)),
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 1, "no double error emit");
    assert_eq!(
        errors[0].0.as_deref(),
        Some(GROK_INCOMPATIBLE_AGENT_ERROR_CODE)
    );
    assert!(!errors[0].1, "recoverable, not terminal");
}

#[test]
fn a_grok_catalog_broadcast_reads_as_picker_rows_and_specs() {
    let mut models = grok_remote_catalog();
    // A repeated id keeps its first row; an entry without one is skipped;
    // a blank name falls back to the id.
    models.push(grok_catalog_entry("grok-4.7", "Grok 4.7 again", None));
    models.push(serde_json::json!({"name": "no id"}));
    models.push(serde_json::json!({"modelId": "byo-model", "name": " "}));
    let catalog = parse_grok_model_catalog(&serde_json::json!({
        "currentModelId": "grok-4.6",
        "availableModels": models,
    }))
    .expect("a usable catalog");
    let rows: Vec<(&str, &str)> = catalog
        .models
        .iter()
        .map(|row| (row.value.as_str(), row.name.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            ("grok-4.7", "Grok 4.7"),
            ("grok-4.7-build-fast", "Grok 4.7 Build Fast"),
            ("grok-4.6", "Grok 4.6"),
            ("grok-4.5", "Grok 4.5"),
            ("byo-model", "byo-model"),
        ]
    );
    // Rows read like the handshake's `x.ai/sessionConfig` ones: no
    // description, though the broadcast carries one.
    assert!(catalog.models.iter().all(|row| row.description.is_none()));
    let g47 = &catalog.specs["grok-4.7-build-fast"];
    assert!(!g47.supports);
    assert_eq!(catalog.specs["grok-4.6"].default.as_deref(), Some("high"));
    assert_eq!(catalog.specs["grok-4.6"].context_window, Some(256_000));
}

/// An empty or unusable list can never wipe the picker: nothing parses.
#[test]
fn a_grok_catalog_broadcast_without_a_usable_model_is_ignored() {
    for params in [
        serde_json::json!({}),
        serde_json::json!({"currentModelId": "grok-4.6"}),
        serde_json::json!({"availableModels": null}),
        serde_json::json!({"availableModels": {"modelId": "grok-4.6"}}),
        serde_json::json!({"availableModels": []}),
        serde_json::json!({"availableModels": [{"name": "Grok 4.6"}, {"modelId": ""}, {"modelId": 7}]}),
    ] {
        assert!(parse_grok_model_catalog(&params).is_none(), "{params}");
    }
}

#[tokio::test]
async fn an_unusable_grok_catalog_broadcast_leaves_the_picker_alone() {
    let (opts, specs) = grok_handshake_picker("medium");
    let host = FakeHost::new(AgentType::Grok);
    {
        let mut st = host.state().write().await;
        st.config_options = Some(opts.clone());
        st.grok_model_specs = Some(specs);
    }

    apply_grok_model_catalog(
        &host,
        &serde_json::json!({"currentModelId": "grok-4.6", "availableModels": []}),
    )
    .await;

    let st = host.state().read().await;
    assert_eq!(st.config_options.as_ref(), Some(&opts));
    assert!(st.grok_catalog_broadcast.is_none());
    assert!(host.take_events().is_empty(), "nothing emitted");
}

fn grok_catalog(models: Vec<serde_json::Value>) -> GrokModelCatalog {
    parse_grok_model_catalog(&serde_json::json!({ "availableModels": models }))
        .expect("a usable catalog")
}

/// A session whose model the catalog dropped is still running on it: the
/// row stays (first) and so does everything about its effort.
#[test]
fn a_grok_catalog_that_drops_the_session_model_keeps_it_on_the_picker() {
    let (mut opts, mut specs) = grok_handshake_picker("medium");
    let before_effort = opts[1].clone();
    let catalog = grok_catalog(vec![grok_catalog_entry(
        "grok-4.7",
        "Grok 4.7",
        Some("high"),
    )]);
    fold_grok_catalog_specs(&mut specs, &catalog.specs);
    fold_grok_catalog_into_picker(&mut opts, &catalog, &specs);

    assert_eq!(select_values(&opts[0]), ["grok-4.6", "grok-4.7"]);
    let model = expect_select(&opts[0].kind);
    assert_eq!(model.current_value, "grok-4.6");
    assert_eq!(model.options[0].name, "Grok 4.6", "the row it had is kept");
    assert_eq!(opts[1], before_effort);
}

#[test]
fn a_grok_catalog_refresh_keeps_the_session_effort_and_follows_the_model_capabilities() {
    // The user's effort is kept even where the refreshed list drops it,
    // shown with the row it had.
    let (mut opts, mut specs) = grok_handshake_picker("medium");
    let mut narrower = grok_catalog_entry("grok-4.6", "Grok 4.6", Some("high"));
    narrower["_meta"]["reasoningEfforts"] = serde_json::json!([
        {"id": "high", "label": "High", "description": "Thorough."},
        {"id": "low", "label": "Low", "description": "Fast."}
    ]);
    let catalog = grok_catalog(vec![narrower]);
    fold_grok_catalog_specs(&mut specs, &catalog.specs);
    fold_grok_catalog_into_picker(&mut opts, &catalog, &specs);
    assert_eq!(opts[1].id, GROK_EFFORT_OPTION_ID);
    assert_eq!(select_values(&opts[1]), ["medium", "high", "low"]);
    let effort = expect_select(&opts[1].kind);
    assert_eq!(effort.current_value, "medium");
    assert_eq!(
        effort.options[0].description.as_deref(),
        Some("Strong quality with a faster turnaround.")
    );

    // A model the catalog says takes no effort loses the selector.
    let (mut opts, mut specs) = grok_handshake_picker("medium");
    let catalog = grok_catalog(vec![grok_catalog_entry("grok-4.6", "Grok 4.6", None)]);
    fold_grok_catalog_specs(&mut specs, &catalog.specs);
    fold_grok_catalog_into_picker(&mut opts, &catalog, &specs);
    assert_eq!(opts.len(), 1, "no effort selector: {opts:#?}");

    // With no effort selector to keep a value from, the model's default
    // fills in.
    let (mut opts, mut specs) = grok_handshake_picker("medium");
    opts.retain(|o| o.id != GROK_EFFORT_OPTION_ID);
    let catalog = grok_catalog(grok_remote_catalog());
    fold_grok_catalog_specs(&mut specs, &catalog.specs);
    fold_grok_catalog_into_picker(&mut opts, &catalog, &specs);
    assert_eq!(expect_select(&opts[1].kind).current_value, "high");
}

/// The catalog refreshes what each model offers, but a default the session
/// already had stays — the handshake's folds in the session's own effort.
#[test]
fn grok_catalog_specs_refresh_capabilities_and_keep_known_defaults() {
    let mut specs = parse_grok_model_specs(Some(&serde_json::json!({
        "availableModels": [
            {"modelId": "grok-4.6", "_meta": {
                "totalContextTokens": 131072, "supportsReasoningEffort": true,
                "reasoningEffort": "xhigh",
                "reasoningEfforts": [{"id": "high"}, {"id": "low"}]
            }},
            {"modelId": "retired", "_meta": {"totalContextTokens": 8192}}
        ]
    })));
    let catalog = grok_catalog(grok_remote_catalog());
    fold_grok_catalog_specs(&mut specs, &catalog.specs);

    let g46 = &specs["grok-4.6"];
    assert_eq!(
        g46.default.as_deref(),
        Some("xhigh"),
        "the session's own default stays"
    );
    assert_eq!(
        g46.options.len(),
        4,
        "what it offers comes from the catalog"
    );
    assert_eq!(g46.context_window, Some(256_000));
    assert_eq!(
        specs["grok-4.7"].default.as_deref(),
        Some("high"),
        "a new model takes the catalog's"
    );
    assert!(!specs["grok-4.7-build-fast"].supports);
    assert_eq!(
        specs["retired"].context_window,
        Some(8192),
        "a dropped model keeps its spec"
    );
}

#[test]
fn a_picker_without_a_model_selector_is_left_alone_by_a_grok_catalog() {
    let (mut opts, mut specs) = grok_handshake_picker("medium");
    opts.retain(|o| o.id != GROK_MODEL_OPTION_ID);
    let before = opts.clone();
    let catalog = grok_catalog(grok_remote_catalog());
    fold_grok_catalog_specs(&mut specs, &catalog.specs);
    fold_grok_catalog_into_picker(&mut opts, &catalog, &specs);
    assert_eq!(opts, before);
}

/// Establish a session on `current` where there are `m1` and `m2`, on a provider
/// whose launch names `m1` or on Grok's own settings, with the model `saved`:
/// the models it is set to, and the menu with the one it is shown on.
async fn established(
    host: &FakeHost,
    on_provider: bool,
    current: &str,
    saved: Option<&str>,
) -> (Vec<String>, Vec<String>, String) {
    host.state().write().await.launch_provider = on_provider.then(|| LaunchProvider {
        name: "My gateway".to_string(),
        model: "m1".to_string(),
    });
    let listed = ["m1", "m2"].map(|id| {
        let on = id == current;
        serde_json::json!({"id": id, "category": "model", "label": id, "selected": on})
    });
    let meta: serde_json::Map<String, serde_json::Value> =
        serde_json::from_value(serde_json::json!({"x.ai/sessionConfig": {"options": listed}}))
            .unwrap();
    let models = serde_json::json!({
        "currentModelId": current,
        "availableModels": [
            {"modelId": "m1", "name": "m1", "_meta": {"totalContextTokens": 123000}},
            {"modelId": "m2", "name": "m2", "_meta": {"totalContextTokens": 123000}},
        ],
    });
    let saved: BTreeMap<String, String> = saved
        .map(|model| (GROK_MODEL_OPTION_ID.to_string(), model.to_string()))
        .into_iter()
        .collect();
    let source = SelectorSource {
        session_id: "s1",
        meta: Some(&meta),
        models: Some(&models),
        modes: None,
        preferred_mode_id: None,
        preferred_config_values: &saved,
        initial_config_options: &[],
    };
    let picker = GrokPicker::from_answer(&source).expect("a picker");
    establish_grok_selectors(host, source, picker).await;

    let asked = host
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|(_, params)| params["modelId"].as_str().unwrap_or_default().to_string())
        .collect();
    let state = host.state().read().await;
    let shown = &state.config_options.as_ref().expect("selectors")[0];
    let on = expect_select(&shown.kind).current_value.clone();
    (asked, select_values(shown), on)
}

/// A session of a provider's that goes on with a model of somewhere else is set
/// to the one saved, where the provider has that, else to the provider's; one
/// on a model of the provider's is left on it. The other isn't offered.
#[tokio::test]
async fn a_session_that_comes_to_a_provider_runs_on_its_model() {
    for (current, saved, set) in [
        ("grok-4.6", Some("grok-4.6"), Some("m1")),
        ("grok-4.6", Some("m2"), Some("m2")),
        ("grok-4.6", None, Some("m1")),
        ("m2", None, None),
    ] {
        let host = FakeHost::new(AgentType::Grok);
        let (asked, offered, on) = established(&host, true, current, saved).await;
        assert_eq!(asked, Vec::from_iter(set), "{current} {saved:?}");
        assert_eq!(offered, ["m1", "m2"], "{current} {saved:?}");
        assert_eq!(on, set.unwrap_or(current), "{saved:?}");
    }
}

/// Back on Grok's own settings, a model only the provider has makes room for the
/// one saved, where that is there, else for the first. One that was there before
/// without being listed stays.
#[tokio::test]
async fn a_session_that_comes_back_from_a_provider_runs_on_a_model_that_is_there() {
    for (from_elsewhere, current, saved, set) in [
        (true, "theirs", Some("m2"), Some("m2")),
        (true, "theirs", Some("theirs"), Some("m1")),
        (true, "theirs", None, Some("m1")),
        (true, "m2", None, None),
        (false, "retired", None, None),
        (false, "retired", Some("retired"), None),
    ] {
        let host = FakeHost::new(AgentType::Grok);
        host.state().write().await.from_elsewhere = from_elsewhere;
        let (asked, offered, on) = established(&host, false, current, saved).await;
        assert_eq!(asked, Vec::from_iter(set), "{current} {saved:?}");
        let mut menu = vec!["m1", "m2"];
        menu.extend((!from_elsewhere).then_some(current));
        assert_eq!(offered, menu, "{current} {saved:?}");
        assert_eq!(on, set.unwrap_or(current), "{saved:?}");
    }

    // The menu has the model it is still on.
    let host = FakeHost::answering(AgentType::Grok, |_, _| {
        Err(agent_client_protocol::Error::internal_error())
    });
    host.state().write().await.from_elsewhere = true;
    let (asked, offered, on) = established(&host, false, "theirs", None).await;
    assert_eq!(asked, ["m1"]);
    assert_eq!(offered, ["m1", "m2", "theirs"]);
    assert_eq!(on, "theirs");
}

/// A broadcast that lands while a session is being established — before
/// the picker exists — is folded into the picker the establishment emits,
/// and taken, so a later establishment never re-applies it.
#[tokio::test]
async fn a_grok_catalog_broadcast_during_establishment_reaches_its_picker() {
    let host = FakeHost::new(AgentType::Grok);
    let state = host.state();
    let update = serde_json::json!({
        "currentModelId": "grok-4.6",
        "availableModels": grok_remote_catalog(),
    });
    apply_grok_model_catalog(&host, &update).await;
    assert!(
        host.take_events().is_empty(),
        "no picker yet, so nothing to emit"
    );
    assert!(state.read().await.grok_catalog_broadcast.is_some());

    // The establishment caches the handshake's specs, then emits — with an
    // effort that is not the catalog's default.
    let (opts, specs) = grok_handshake_picker("medium");
    state.write().await.grok_model_specs = Some(specs);
    emit_grok_established_picker(&host, opts).await;

    let st = state.read().await;
    let picker = st.config_options.as_ref().expect("emitted");
    assert_eq!(
        select_values(&picker[0]),
        ["grok-4.7", "grok-4.7-build-fast", "grok-4.6", "grok-4.5"]
    );
    assert_eq!(expect_select(&picker[0].kind).current_value, "grok-4.6");
    assert_eq!(expect_select(&picker[1].kind).current_value, "medium");
    assert!(
        st.grok_catalog_broadcast.is_none(),
        "taken by the establishment"
    );
    assert!(
        st.grok_model_specs
            .as_ref()
            .unwrap()
            .contains_key("grok-4.7"),
        "a later switch to a new model finds its spec"
    );
}
