//! Tests of the `selectors` area.

use super::*;
use crate::acp::dialect::grok::selectors::{GROK_EFFORT_OPTION_ID, GROK_MODEL_OPTION_ID};

/// A custom agent is `AgentType::Custom(_)`, which matched none of the
/// knob arms: its env row reached the CLI, but the variables codeg turns
/// into selector rules were ignored. Dispatch by the CLI the recipe
/// launches gives it the dialect of the built-in entry for that CLI,
/// without touching the identity (cache dir, scratch dir, settings row,
/// metadata) — which is how the built-in-only half of cline's rule stays
/// the built-in's. (Claude Code and Codex are driven natively now, so a
/// custom recipe running their retired adapters gets none of their knobs;
/// `acp::agent_family` and `acp::dialect` test that.)
#[test]
fn a_custom_agent_gets_the_knobs_of_the_cli_it_launches() {
    use crate::acp::custom_registry::{
        hydrate, hydrate_test_guard, CustomAgentDef, CustomAgentSpec, CustomDistributionKind,
        NpxSpec,
    };
    use crate::acp::dialect::cline::CLINE_PROVIDER_CONFIG_OPTION_ID;
    let _guard = hydrate_test_guard();
    let npx = |id: &str, package: &str, cmd: &str| CustomAgentDef {
        registry_id: id.to_string(),
        name: id.to_string(),
        description: String::new(),
        version: String::new(),
        distribution_kind: CustomDistributionKind::Npx,
        spec: CustomAgentSpec {
            npx: Some(NpxSpec {
                package: package.to_string(),
                cmd: Some(cmd.to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        icon_url: None,
        skills_shared_store: false,
        skills_dir: None,
        source: Default::default(),
        version_probe: None,
        supports_mcp: true,
        client_capabilities: Default::default(),
    };
    let errors = hydrate(&[npx("my-cline", "cline@3.0.76", "cline")]);
    assert!(errors.is_empty(), "{errors:?}");
    let custom_cline = AgentType::Custom("my-cline");

    // Cline's provider selector is frozen by the same launch env.
    let env_map = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    };
    assert_eq!(
        env_pinned_config_option_ids(custom_cline, &env_map(&[("CLINE_PROVIDER", "openai")])),
        vec![CLINE_PROVIDER_CONFIG_OPTION_ID.to_string()]
    );
    assert!(config_option_never_replayed(
        custom_cline,
        &[CLINE_PROVIDER_CONFIG_OPTION_ID.to_string()],
        CLINE_PROVIDER_CONFIG_OPTION_ID
    ));
    // Without a pin a custom cline's saved provider is replayed: there is
    // no settings panel that owns it, unlike the built-in's.
    assert!(!config_option_never_replayed(
        custom_cline,
        &[],
        CLINE_PROVIDER_CONFIG_OPTION_ID
    ));
    assert!(config_option_never_replayed(
        AgentType::Cline,
        &[],
        CLINE_PROVIDER_CONFIG_OPTION_ID
    ));
    // And it takes no MCP over the wire, like the built-in.
    assert!(!agent_delivers_wire_mcp(custom_cline));

    // ...while an agent codeg cannot identify keeps every knob off.
    let anonymous = AgentType::Custom("no-such-agent");
    assert!(
        env_pinned_config_option_ids(anonymous, &env_map(&[("CLINE_PROVIDER", "openai")]))
            .is_empty()
    );
    assert!(!config_option_never_replayed(
        anonymous,
        &[],
        CLINE_PROVIDER_CONFIG_OPTION_ID
    ));
    assert!(agent_delivers_wire_mcp(anonymous));

    hydrate(&[]);
}

#[test]
fn the_model_selector_is_the_model_recorded_on_a_turn() {
    let select = |id: &str, category: &str, current: &str| SessionConfigOptionInfo {
        id: id.to_string(),
        name: id.to_string(),
        description: None,
        category: Some(category.to_string()),
        kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
            current_value: current.to_string(),
            options: Vec::new(),
            groups: Vec::new(),
        }),
        recommended_value: None,
    };

    // The model comes from the `model` selector, not from whichever
    // selector happens to be first — agents publish several.
    assert_eq!(
        current_model_id_from_opts(&[
            select("effort", "mode", "high"),
            select("model", "model", "grok-4"),
        ]),
        Some("grok-4".to_string())
    );
    // No model selector (the common case for custom agents) and an empty
    // current value both mean "unknown", never a placeholder.
    assert_eq!(
        current_model_id_from_opts(&[select("effort", "mode", "high")]),
        None
    );
    assert_eq!(current_model_id_from_opts(&[select("m", "model", "")]), None);
    assert_eq!(current_model_id_from_opts(&[]), None);
}

/// A fork continues the conversation, so it must continue the conversation's
/// selectors: `handle_fork_or_exit` reads the parent session's options and
/// replays them onto the forked one as preferred values. That only works if
/// the extraction speaks the shape `apply_preferred_session_options` (and
/// `config_option_already_holds`) consume — a select's value id, and a
/// boolean as "true"/"false".
#[test]
fn current_config_option_values_round_trips_what_the_preference_replay_expects() {
    let opts = vec![
        SessionConfigOptionInfo {
            id: "model".to_string(),
            name: "Model".to_string(),
            description: None,
            category: Some("model".to_string()),
            kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
                current_value: "opus".to_string(),
                options: Vec::new(),
                groups: Vec::new(),
            }),
            recommended_value: None,
        },
        SessionConfigOptionInfo {
            id: "auto_approve".to_string(),
            name: "Auto-approve".to_string(),
            description: None,
            category: None,
            kind: SessionConfigKindInfo::Boolean(SessionConfigBooleanInfo {
                current_value: true,
            }),
            recommended_value: None,
        },
    ];

    let values = current_config_option_values(&opts);
    assert_eq!(values.get("model").map(String::as_str), Some("opus"));
    assert_eq!(values.get("auto_approve").map(String::as_str), Some("true"));

    // Each extracted value must satisfy the same equality the replay uses to
    // skip a round trip, or restoring a selector would re-set every option.
    for opt in &opts {
        let schema = SessionConfigOption::new(
            opt.id.clone(),
            opt.name.clone(),
            match &opt.kind {
                SessionConfigKindInfo::Select(sel) => {
                    SessionConfigKind::Select(agent_client_protocol::schema::v1::SessionConfigSelect::new(
                        sel.current_value.clone(),
                        agent_client_protocol::schema::v1::SessionConfigSelectOptions::Ungrouped(Vec::new()),
                    ))
                }
                SessionConfigKindInfo::Boolean(b) => {
                    SessionConfigKind::Boolean(agent_client_protocol::schema::v1::SessionConfigBoolean::new(b.current_value))
                }
            },
        );
        let extracted = values.get(&opt.id).expect("every option is extracted");
        assert!(
            config_option_already_holds(&schema, extracted),
            "option {} must read back as already holding {extracted}",
            opt.id
        );
    }

    assert!(current_config_option_values(&[]).is_empty());
}

/// codex-acp 1.11.0's `recommendedValue` has to survive the trip from the
/// wire to `SessionConfigOptionInfo`, and a malformed envelope has to be
/// dropped rather than half-read. The JSON below is the SHAPE captured off a
/// live 1.11.0 `session/new` with the capability advertised — verbatim
/// `_meta`, one option trimmed to two values.
#[test]
fn a_select_carries_the_agents_recommended_value_only_from_a_valid_air_envelope() {
    let option = |meta: Option<serde_json::Value>| -> SessionConfigOption {
        let mut raw = serde_json::json!({
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": "gpt-5.5",
            "options": [
                {"value": "gpt-6-astra", "name": "6 Astra"},
                {"value": "gpt-5.5", "name": "5.5"},
            ],
        });
        if let Some(meta) = meta {
            raw["_meta"] = meta;
        }
        serde_json::from_value(raw).expect("config option fixture")
    };
    let recommended = |meta: Option<serde_json::Value>| -> Option<String> {
        map_session_config_option(&option(meta))
            .expect("a select always maps")
            .recommended_value
    };

    // The real envelope. Note it names a value OTHER than `currentValue` —
    // that is the whole point: "recommended" and "selected" are different
    // claims, and the hint must not be collapsed into the selection.
    assert_eq!(
        recommended(Some(serde_json::json!({
            "jetbrains": {"air": {"version": 1, "recommendedValue": "gpt-6-astra"}}
        }))),
        Some("gpt-6-astra".to_string())
    );

    // Everything malformed reads as "no recommendation", never as a
    // half-understood one.
    for bad in [
        // No `_meta` at all — every agent but codex 1.11.0+, and codex
        // itself without the advertisement.
        None,
        // Version missing / below the floor / not an integer: the same
        // gate `air_session_failure` applies, mirroring what the adapters
        // run on codeg's own advertisement.
        Some(serde_json::json!({
            "jetbrains": {"air": {"recommendedValue": "gpt-6-astra"}}
        })),
        Some(serde_json::json!({
            "jetbrains": {"air": {"version": 0, "recommendedValue": "gpt-6-astra"}}
        })),
        Some(serde_json::json!({
            "jetbrains": {"air": {"version": "1", "recommendedValue": "gpt-6-astra"}}
        })),
        // Right key, wrong envelope (no `air` wrapper).
        Some(serde_json::json!({
            "jetbrains": {"recommendedValue": "gpt-6-astra"}
        })),
        // Non-string and blank payloads: nothing a select's values match.
        Some(serde_json::json!({
            "jetbrains": {"air": {"version": 1, "recommendedValue": ["gpt-6-astra"]}}
        })),
        Some(serde_json::json!({
            "jetbrains": {"air": {"version": 1, "recommendedValue": "   "}}
        })),
    ] {
        assert_eq!(recommended(bad.clone()), None, "unexpected read from {bad:?}");
    }

    // A toggle has no value list to recommend into, so the hint is dropped
    // even when the envelope is valid.
    let toggle: SessionConfigOption = serde_json::from_value(serde_json::json!({
        "id": "auto_approve",
        "name": "Auto-approve",
        "type": "boolean",
        "currentValue": true,
        "_meta": {"jetbrains": {"air": {"version": 1, "recommendedValue": "true"}}},
    }))
    .expect("boolean option fixture");
    assert_eq!(
        map_session_config_option(&toggle)
            .expect("a boolean always maps")
            .recommended_value,
        None
    );
}

/// claude-agent-acp 0.110.0 (#1692) and codex-acp 2.10.0 (#789) name each
/// model's reasoning efforts on its entry of the `model` option. The model
/// entries below are the shapes captured live off both (codex-acp 2.10.0's
/// GPT-6.2 Sol, which recommends low, and GPT-5.5; claude's entries always
/// carry `recommended`). They must reach `SessionConfigSelectOptionInfo`
/// intact, in grouped lists too — and only on the model option.
#[test]
fn a_model_entry_carries_its_reasoning_efforts_from_a_valid_air_envelope() {
    let efforts_meta = |values: serde_json::Value, recommended: Option<&str>| {
        let mut efforts = serde_json::json!({ "values": values });
        if let Some(level) = recommended {
            efforts["recommended"] = serde_json::json!(level);
        }
        serde_json::json!({"jetbrains": {"air": {"version": 1, "reasoningEfforts": efforts}}})
    };
    let model_option = |id: &str, category: &str, entries: serde_json::Value| {
        serde_json::from_value::<SessionConfigOption>(serde_json::json!({
            "id": id,
            "name": "Model",
            "category": category,
            "type": "select",
            "currentValue": "gpt-5.5",
            "options": entries,
        }))
        .expect("config option fixture")
    };
    let entries = serde_json::json!([
        {"value": "gpt-6.2-sol", "name": "6.2 Sol", "_meta": efforts_meta(
            serde_json::json!(["low", "medium", "high", "xhigh", "max", "ultra"]),
            Some("low"),
        )},
        {"value": "gpt-5.5", "name": "5.5", "_meta": efforts_meta(
            serde_json::json!(["low", "medium", "high", "xhigh"]),
            Some("medium"),
        )},
        // A model without efforts gets no `_meta` from either adapter.
        {"value": "plain", "name": "Plain"},
    ]);
    let efforts_of = |info: &SessionConfigOptionInfo| -> Vec<Option<ModelReasoningEffortsInfo>> {
        match &info.kind {
            SessionConfigKindInfo::Select(select) => select
                .options
                .iter()
                .map(|entry| entry.reasoning_efforts.clone())
                .collect(),
            SessionConfigKindInfo::Boolean(_) => unreachable!("a select"),
        }
    };
    let read = efforts_of(
        &map_session_config_option(&model_option("model", "model", entries.clone()))
            .expect("a select always maps"),
    );
    assert_eq!(
        read,
        vec![
            Some(ModelReasoningEffortsInfo {
                values: ["low", "medium", "high", "xhigh", "max", "ultra"]
                    .map(String::from)
                    .to_vec(),
                recommended: Some("low".into()),
            }),
            Some(ModelReasoningEffortsInfo {
                values: ["low", "medium", "high", "xhigh"].map(String::from).to_vec(),
                recommended: Some("medium".into()),
            }),
            None,
        ]
    );
    // The model selector is known by either signal, as everywhere else.
    assert_eq!(
        efforts_of(
            &map_session_config_option(&model_option("model", "other", entries.clone()))
                .unwrap()
        ),
        read
    );
    assert_eq!(
        efforts_of(
            &map_session_config_option(&model_option("llm", "model", entries.clone()))
                .unwrap()
        ),
        read
    );
    // Grouped lists carry it in both the flat list and the groups.
    let grouped = map_session_config_option(&model_option(
        "model",
        "model",
        serde_json::json!([{ "group": "gw", "name": "Gateway", "options": entries.clone() }]),
    ))
    .unwrap();
    assert_eq!(efforts_of(&grouped), read);
    let SessionConfigKindInfo::Select(select) = &grouped.kind else {
        unreachable!("a select")
    };
    assert_eq!(
        select.groups[0]
            .options
            .iter()
            .map(|entry| entry.reasoning_efforts.clone())
            .collect::<Vec<_>>(),
        read
    );
    // Another select's entries are not models: the key is not read there.
    assert_eq!(
        efforts_of(
            &map_session_config_option(&model_option(
                "reasoning_effort",
                "thought_level",
                entries
            ))
            .unwrap()
        ),
        vec![None, None, None]
    );

    let one = |meta: serde_json::Value| {
        air_model_reasoning_efforts(meta.as_object())
    };
    // `recommended` is optional (codex-acp leaves it out when the model's
    // default is not in its list), and kept only when it names a level.
    assert_eq!(
        one(efforts_meta(serde_json::json!(["low", "high"]), None)),
        Some(ModelReasoningEffortsInfo {
            values: vec!["low".into(), "high".into()],
            recommended: None,
        })
    );
    assert_eq!(
        one(efforts_meta(serde_json::json!(["low", "high"]), Some("max")))
            .and_then(|efforts| efforts.recommended),
        None
    );
    // A repeated level is dropped; the order is the agent's.
    assert_eq!(
        one(efforts_meta(serde_json::json!(["high", "low", "high"]), Some("low")))
            .map(|efforts| efforts.values),
        Some(vec!["high".into(), "low".into()])
    );
    // Everything malformed reads as "nothing named", never half-read.
    for bad in [
        serde_json::json!({}),
        serde_json::json!({"jetbrains": {"air": {"reasoningEfforts": {"values": ["low"]}}}}),
        serde_json::json!({"jetbrains": {"air": {"version": 0, "reasoningEfforts": {"values": ["low"]}}}}),
        serde_json::json!({"jetbrains": {"air": {"version": "1", "reasoningEfforts": {"values": ["low"]}}}}),
        serde_json::json!({"jetbrains": {"reasoningEfforts": {"values": ["low"]}}}),
        efforts_meta(serde_json::json!([]), None),
        efforts_meta(serde_json::json!("low"), None),
        efforts_meta(serde_json::json!(["low", 2]), None),
        efforts_meta(serde_json::json!(["low", "  "]), None),
        serde_json::json!({"jetbrains": {"air": {"version": 1, "reasoningEfforts": ["low"]}}}),
    ] {
        assert_eq!(one(bad.clone()), None, "unexpected read from {bad}");
    }

    // On the wire to the frontend the field is left off when absent (every
    // other agent's entries keep their shape), and a snapshot written
    // before it existed still reads.
    let plain = SessionConfigSelectOptionInfo {
        value: "opus".into(),
        name: "Opus".into(),
        description: None,
        reasoning_efforts: None,
    };
    assert_eq!(
        serde_json::to_value(&plain).unwrap(),
        serde_json::json!({"value": "opus", "name": "Opus", "description": null})
    );
    assert_eq!(
        serde_json::from_value::<SessionConfigSelectOptionInfo>(serde_json::json!({
            "value": "opus", "name": "Opus", "description": null
        }))
        .unwrap(),
        plain
    );
    let named = SessionConfigSelectOptionInfo {
        reasoning_efforts: Some(ModelReasoningEffortsInfo {
            values: vec!["low".into(), "max".into()],
            recommended: Some("low".into()),
        }),
        ..plain
    };
    assert_eq!(
        serde_json::to_value(&named).unwrap()["reasoning_efforts"],
        serde_json::json!({"values": ["low", "max"], "recommended": "low"})
    );
}

// ── config-option verdicts ──────────────────────────────────────────────
//
// `session/set_config_option` is advisory: the agent answers with the option
// list it adopted, and codeg renders that verbatim — so a refused pick reads
// in the composer as the selector springing back for no reason. Only this
// side can tell a request's answer from an unsolicited update, so the
// comparison has to be exactly right here.

fn rejection_fixture(current: &str) -> Vec<SessionConfigOptionInfo> {
    vec![SessionConfigOptionInfo {
        id: "thought_level".to_string(),
        name: "Thinking".to_string(),
        description: None,
        category: Some("thought_level".to_string()),
        kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
            current_value: current.to_string(),
            options: vec![
                SessionConfigSelectOptionInfo {
                    value: "off".to_string(),
                    name: "Thinking: off".to_string(),
                    description: None,
                    reasoning_efforts: None,
                },
                SessionConfigSelectOptionInfo {
                    value: "high".to_string(),
                    name: "Thinking: high".to_string(),
                    description: None,
                    reasoning_efforts: None,
                },
            ],
            groups: vec![],
        }),
        recommended_value: None,
    }]
}

#[test]
fn config_option_rejection_reports_a_clamped_pick_with_labels() {
    // pi clamps every level to `off` for a model that never declared
    // `reasoning` — the bug that made the picker look broken.
    let event = config_option_rejection(&rejection_fixture("off"), "thought_level", "high")
        .expect("a clamped pick is a rejection");
    match event {
        AcpEvent::ConfigOptionRejected {
            config_id,
            option_name,
            requested,
            actual,
            requested_value,
            actual_value,
        } => {
            assert_eq!(config_id, "thought_level");
            assert_eq!(option_name, "Thinking");
            // Labels, not ids: the dropdown showed these strings.
            assert_eq!(requested, "Thinking: high");
            assert_eq!(actual, "Thinking: off");
            // And the raw ids beside them, so a client that localises an
            // agent's own vocabulary has something stable to key on — the
            // labels above have already been resolved away from it.
            assert_eq!(requested_value, "high");
            assert_eq!(actual_value, "off");
        }
        other => panic!("expected ConfigOptionRejected, got {other:?}"),
    }
}

#[test]
fn config_option_rejection_is_silent_when_the_pick_landed() {
    assert!(config_option_rejection(&rejection_fixture("high"), "thought_level", "high").is_none());
}

#[test]
fn config_option_rejection_falls_back_to_the_raw_id_without_a_label() {
    // An agent may settle on a value it never advertised; naming the raw id
    // beats naming nothing.
    let event = config_option_rejection(&rejection_fixture("medium"), "thought_level", "high")
        .expect("still a rejection");
    match event {
        AcpEvent::ConfigOptionRejected { actual, .. } => assert_eq!(actual, "medium"),
        other => panic!("expected ConfigOptionRejected, got {other:?}"),
    }
}

#[test]
fn config_option_rejection_stays_silent_when_there_is_nothing_to_compare() {
    let options = rejection_fixture("off");
    // Option absent from the answer → nothing to compare against.
    assert!(config_option_rejection(&options, "model", "grok-4.5").is_none());
    // A kind with no comparable id → leave it to the agent. A false "your
    // pick was changed" notice is worse than none.
    let toggle = vec![SessionConfigOptionInfo {
        id: "auto_approve".to_string(),
        name: "Auto-approve tools".to_string(),
        description: None,
        category: None,
        kind: SessionConfigKindInfo::Boolean(SessionConfigBooleanInfo {
            current_value: false,
        }),
        recommended_value: None,
    }];
    assert!(config_option_rejection(&toggle, "auto_approve", "true").is_none());
}

#[test]
fn config_option_rejection_reads_a_grouped_select() {
    // Grouped options are flattened by `map_session_config_options` before the
    // comparison, so a grouped model picker resolves its labels too.
    let raw = serde_json::json!([{
        "id": "model",
        "name": "Model",
        "type": "select",
        "currentValue": "openai/gpt-5",
        "options": [{
            "group": "openai",
            "name": "OpenAI",
            "options": [
                {"value": "openai/gpt-5", "name": "GPT-5"},
                {"value": "openai/gpt-5-mini", "name": "GPT-5 Mini"}
            ]
        }]
    }]);
    let parsed: Vec<SessionConfigOption> = serde_json::from_value(raw).expect("parses");
    let mapped = map_session_config_options(&parsed);

    let event = config_option_rejection(&mapped, "model", "openai/gpt-5-mini")
        .expect("the agent kept a different model");
    match event {
        AcpEvent::ConfigOptionRejected {
            requested, actual, ..
        } => {
            assert_eq!(requested, "GPT-5 Mini");
            assert_eq!(actual, "GPT-5");
        }
        other => panic!("expected ConfigOptionRejected, got {other:?}"),
    }
}

/// The claude model selector, as a live adapter advertises it with and
/// without codeg's AIR `recommendedValue` opt-in: 0.76.0+ removes the
/// `default` row for a client that asks, every older build keeps it.
fn claude_model_option(offers_default: bool) -> SessionConfigOption {
    let mut options = vec![serde_json::json!({"value": "opus[1m]", "name": "Opus 5"})];
    if offers_default {
        options.insert(
            0,
            serde_json::json!({"value": "default", "name": "Default (recommended)"}),
        );
    }
    serde_json::from_value(serde_json::json!({
        "id": "model",
        "name": "Model",
        "type": "select",
        "currentValue": "opus[1m]",
        "options": options,
    }))
    .expect("parses")
}

#[test]
fn config_option_rejects_a_value_the_select_no_longer_offers() {
    // The `default` pick a user saved before codeg advertised
    // `recommendedValue`. Replaying it can only error, and it would do so
    // on every connect for good: the row that would let the user overwrite
    // the preference is exactly the one that went away.
    let retired = claude_model_option(false);
    assert!(config_option_rejects_value(&retired, "default"));
    assert!(!config_option_rejects_value(&retired, "opus[1m]"));
}

#[test]
fn config_option_keeps_a_value_an_older_adapter_still_offers() {
    // The registry pin only governs what codeg INSTALLS —
    // `resolve_npx_command` launches whatever `claude-agent-acp` is on
    // PATH. So the same built-in agent id may be speaking to a pre-0.76
    // adapter, where `default` is still a real row and dropping the
    // preference would silently change the user's model.
    assert!(!config_option_rejects_value(
        &claude_model_option(true),
        "default"
    ));
}

#[test]
fn config_option_rejects_nothing_without_a_value_list_to_judge_by() {
    // An agent that announces an empty `SessionConfigOptions` first and
    // pushes the real one later (see `AcpManager::probe_agent_options`)
    // has proven nothing, and a boolean takes both values by construction.
    // Both must fall through to "send it and let the agent decide".
    let empty: SessionConfigOption = serde_json::from_value(serde_json::json!({
        "id": "model",
        "name": "Model",
        "type": "select",
        "currentValue": "",
        "options": [],
    }))
    .expect("parses");
    assert!(!config_option_rejects_value(&empty, "opus[1m]"));

    let toggle: SessionConfigOption = serde_json::from_value(serde_json::json!({
        "id": "auto_approve",
        "name": "Auto-approve tools",
        "type": "boolean",
        "currentValue": false,
    }))
    .expect("parses");
    assert!(!config_option_rejects_value(&toggle, "true"));
}

/// The `availableModes` claude-agent-acp 0.81.1 answered `session/new`
/// with, live, from a cwd whose `.claude/settings.json` sets
/// `permissions.disableBypassPermissionsMode: "disable"` — and, with
/// `bypass`, from the control run without it.
fn claude_modes(bypass: bool) -> SessionModeState {
    let mut modes = vec![
        serde_json::json!({"id": "default", "name": "Manual"}),
        serde_json::json!({"id": "acceptEdits", "name": "Accept edits"}),
        serde_json::json!({"id": "plan", "name": "Plan"}),
        serde_json::json!({"id": "auto", "name": "Auto"}),
    ];
    if bypass {
        modes
            .push(serde_json::json!({"id": "bypassPermissions", "name": "Bypass permissions"}));
    }
    serde_json::from_value(serde_json::json!({
        "currentModeId": "default",
        "availableModes": modes,
    }))
    .expect("parses")
}

#[test]
fn a_saved_mode_the_session_withdrew_is_not_replayed() {
    assert!(session_modes_reject_id(
        &claude_modes(false),
        "bypassPermissions"
    ));
    // Every mode still on offer replays as before — including on an
    // adapter that never withdrew bypass.
    for mode in ["default", "acceptEdits", "plan", "auto"] {
        assert!(
            !session_modes_reject_id(&claude_modes(false), mode),
            "{mode}"
        );
    }
    assert!(!session_modes_reject_id(
        &claude_modes(true),
        "bypassPermissions"
    ));
}

#[test]
fn an_empty_mode_list_rejects_nothing() {
    let empty: SessionModeState = serde_json::from_value(serde_json::json!({
        "currentModeId": "",
        "availableModes": [],
    }))
    .expect("parses");
    assert!(!session_modes_reject_id(&empty, "bypassPermissions"));
}

#[test]
fn config_option_rejects_value_reads_a_grouped_select() {
    // Groups are one flat value namespace, the same way
    // `config_option_rejection` reads them.
    let grouped: SessionConfigOption = serde_json::from_value(serde_json::json!({
        "id": "model",
        "name": "Model",
        "type": "select",
        "currentValue": "openai/gpt-5",
        "options": [{
            "group": "openai",
            "name": "OpenAI",
            "options": [{"value": "openai/gpt-5", "name": "GPT-5"}]
        }],
    }))
    .expect("parses");
    assert!(!config_option_rejects_value(&grouped, "openai/gpt-5"));
    assert!(config_option_rejects_value(&grouped, "openai/gpt-5-mini"));
}

#[test]
fn a_pinned_cline_provider_is_read_off_the_variable_that_pins_it() {
    let env = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };

    // The BYO case: codeg exports the provider, so cline refuses every
    // choice the selector offers.
    assert_eq!(
        env_pinned_config_option_ids(
            AgentType::Cline,
            &env(&[("CLINE_PROVIDER", "openai-compatible")])
        ),
        vec!["provider".to_string()]
    );
    // Sign-in: nothing is exported, the selector works, keep it.
    assert!(
        env_pinned_config_option_ids(AgentType::Cline, &env(&[("CLINE_MODEL", "gpt-4o")]))
            .is_empty()
    );
    // Emptiness follows the agent's own test, a bare `if (env.CLINE_PROVIDER)`:
    // the empty string is falsy and leaves the selector usable…
    assert!(
        env_pinned_config_option_ids(AgentType::Cline, &env(&[("CLINE_PROVIDER", "")]))
            .is_empty()
    );
    // …but whitespace is TRUTHY in JS, so cline refuses every choice and
    // `buildConfig` uses "  " verbatim as the provider id. Trimming here
    // would leave a dead dropdown on screen.
    assert_eq!(
        env_pinned_config_option_ids(AgentType::Cline, &env(&[("CLINE_PROVIDER", "  ")])),
        vec!["provider".to_string()]
    );
    // No other agent freezes a selector this way.
    assert!(env_pinned_config_option_ids(
        AgentType::Codex,
        &env(&[("CLINE_PROVIDER", "openai-compatible")])
    )
    .is_empty());
}

#[test]
fn a_pinned_option_is_withheld_from_the_composer() {
    let options = || {
        vec![
            SessionConfigOption::boolean(
                SessionConfigId::new("auto_approve"),
                "Auto-approve tools",
                false,
            ),
            SessionConfigOption::boolean(SessionConfigId::new("provider"), "Provider", false),
        ]
    };
    let ids = |opts: Vec<SessionConfigOption>| -> Vec<String> {
        opts.iter().map(|o| o.id.to_string()).collect()
    };

    assert_eq!(
        ids(visible_config_options(
            &["provider".to_string()],
            options()
        )),
        vec!["auto_approve".to_string()],
        "a dropdown whose every choice errors must not reach the composer"
    );
    // Nothing pinned → the agent's list travels untouched, which is every
    // agent but cline-with-a-BYO-provider.
    assert_eq!(
        ids(visible_config_options(&[], options())),
        vec!["auto_approve".to_string(), "provider".to_string()]
    );
}

#[test]
fn cline_boolean_config_option_maps_to_a_toggle() {
    let option: SessionConfigOption =
        serde_json::from_value(cline_auto_approve_json()).expect("boolean kind must parse");

    let mapped = map_session_config_option(&option).expect("boolean options are surfaced");
    assert_eq!(mapped.id, "auto_approve");
    assert_eq!(mapped.name, "Auto-approve tools");
    match mapped.kind {
        SessionConfigKindInfo::Boolean(toggle) => assert!(!toggle.current_value),
        other => panic!("expected a boolean kind, got {other:?}"),
    }
}

#[test]
fn select_values_keep_their_pre_boolean_wire_shape() {
    // Regression guard for every agent that is NOT cline: boolean options
    // (then behind `unstable_boolean_config`, stable in the 1.x schema)
    // changed `SetSessionConfigOptionRequest.value` from a plain
    // `SessionConfigValueId` to a flattened enum. The untagged
    // `ValueId` variant must still serialize to a bare `"value"` string, or
    // codex / claude / opencode model switching silently breaks.
    let req = SetSessionConfigOptionRequest::new(
        SessionId::new("sess-1"),
        SessionConfigId::new("model"),
        encode_config_option_value(false, "anthropic/claude-sonnet-5"),
    );
    assert_eq!(
        serde_json::to_value(&req).unwrap(),
        serde_json::json!({
            "sessionId": "sess-1",
            "configId": "model",
            "value": "anthropic/claude-sonnet-5"
        })
    );
}

#[test]
fn boolean_values_carry_a_type_discriminator() {
    let on = SetSessionConfigOptionRequest::new(
        SessionId::new("sess-1"),
        SessionConfigId::new("auto_approve"),
        encode_config_option_value(true, "true"),
    );
    assert_eq!(
        serde_json::to_value(&on).unwrap(),
        serde_json::json!({
            "sessionId": "sess-1",
            "configId": "auto_approve",
            "type": "boolean",
            "value": true
        })
    );
    // The selector only ever emits "true"/"false"; the others were saved while
    // the agent offered the same option as a select.
    for (value, on) in [("false", false), ("on", true), ("On", true), ("off", false)] {
        assert_eq!(
            encode_config_option_value(true, value).as_bool(),
            Some(on),
            "{value}"
        );
    }
}

/// Turning `ClientCapability::BooleanOptions` on or off changes how an agent
/// offers the same option; the choice saved before the change still holds.
#[test]
fn a_saved_switch_value_is_respelled_as_the_option_is_offered_now() {
    let select = |values: &[&str]| -> SessionConfigOption {
        let options: Vec<_> = values
            .iter()
            .map(|value| serde_json::json!({"value": value, "name": value}))
            .collect();
        serde_json::from_value(serde_json::json!({
            "id": "auto_approve",
            "name": "Auto-approve tools",
            "type": "select",
            "currentValue": values[0],
            "options": options,
        }))
        .expect("parses")
    };
    let boolean: SessionConfigOption =
        serde_json::from_value(cline_auto_approve_json()).expect("parses");
    for (option, saved, expected) in [
        (boolean.clone(), "on", "true"),
        (boolean.clone(), "On", "true"),
        (boolean.clone(), "Off", "false"),
        (boolean, "true", "true"),
        (select(&["on", "off"]), "true", "on"),
        (select(&["Off", "On"]), "false", "Off"),
        // Offered as saved, whatever else is offered.
        (select(&["on", "true"]), "true", "true"),
        // Not a switch, or not a switch's value: what was saved stands.
        (select(&["low", "high"]), "true", "true"),
        (select(&["on", "off"]), "auto", "auto"),
    ] {
        assert_eq!(
            respell_switch_value(Some(&option), saved),
            expected,
            "{saved}: {option:?}"
        );
        // Only one spelled as it is offered goes out with the request that
        // opens the session; the rest are left to the replay.
        let preferred = BTreeMap::from([("auto_approve".to_string(), saved.to_string())]);
        let initial =
            initial_config_options(AgentType::Cline, &[], std::slice::from_ref(&option), &preferred);
        assert_eq!(initial.len(), usize::from(saved == expected), "{saved}: {option:?}");
    }
    // An option the agent doesn't list is left alone.
    assert_eq!(respell_switch_value(None, "On"), "On");

    // The model waits for a switch listed ahead of it, which can reset it, and
    // not for one that comes after it.
    let toggle: SessionConfigOption =
        serde_json::from_value(cline_auto_approve_json()).expect("parses");
    let preferred = BTreeMap::from([
        ("auto_approve".to_string(), "on".to_string()),
        ("model".to_string(), "opus[1m]".to_string()),
    ]);
    for (options, sent) in [
        ([toggle.clone(), claude_model_option(false)], vec![]),
        ([claude_model_option(false), toggle], vec!["model"]),
    ] {
        let initial = initial_config_options(AgentType::Cline, &[], &options, &preferred);
        let ids: Vec<&str> = initial.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, sent);
    }
}

/// The saved-preference replay must set the model BEFORE anything scoped to
/// it. Cursor's parameterized picker (unlocked by
/// `_meta.parameterizedModelPicker`) ships `fast` / thinking options that
/// belong to the CURRENT model: setting `model` reloads that model's own
/// parameter values, and setting a parameter the model in effect does not
/// define is rejected outright. Raw key order is alphabetical, which puts
/// `fast` first — exactly backwards.
#[test]
fn preferred_config_values_apply_the_model_first() {
    let options: Vec<SessionConfigOption> = serde_json::from_value(serde_json::json!([
        {
            "type": "select",
            "id": "mode",
            "name": "Mode",
            "category": "mode",
            "currentValue": "agent",
            "options": [{"value": "agent", "name": "Agent"}]
        },
        {
            "type": "select",
            "id": "model",
            "name": "Model",
            "category": "model",
            "currentValue": "composer-2.5",
            "options": [{"value": "composer-2.5", "name": "Composer 2.5"}]
        },
        {
            "type": "select",
            "id": "fast",
            "name": "Fast",
            "category": "model_config",
            "currentValue": "true",
            "options": [{"value": "true", "name": "On"}, {"value": "false", "name": "Off"}]
        },
    ]))
    .expect("parses");

    let preferred = BTreeMap::from([
        ("fast".to_string(), "false".to_string()),
        ("mode".to_string(), "plan".to_string()),
        ("model".to_string(), "composer-2.5".to_string()),
    ]);
    let ordered: Vec<&str> = order_preferred_config_values(&options, &preferred)
        .into_iter()
        .map(|(id, _)| id.as_str())
        .collect();
    assert_eq!(
        ordered,
        vec!["model", "fast", "mode"],
        "model leads; the rest keep their sorted order"
    );

    // An agent that labels its model selector only by category still leads.
    let by_category: Vec<SessionConfigOption> = serde_json::from_value(serde_json::json!([
        {
            "type": "select",
            "id": "llm",
            "name": "Model",
            "category": "model",
            "currentValue": "a",
            "options": [{"value": "a", "name": "A"}]
        },
    ]))
    .expect("parses");
    let preferred = BTreeMap::from([
        ("effort".to_string(), "high".to_string()),
        ("llm".to_string(), "b".to_string()),
    ]);
    let ordered: Vec<&str> = order_preferred_config_values(&by_category, &preferred)
        .into_iter()
        .map(|(id, _)| id.as_str())
        .collect();
    assert_eq!(ordered, vec!["llm", "effort"]);

    // Nothing model-shaped: the order is untouched, and an id the agent
    // never advertised is still replayed (it is not codeg's call to drop).
    let preferred = BTreeMap::from([
        ("a_thing".to_string(), "1".to_string()),
        ("z_thing".to_string(), "2".to_string()),
    ]);
    let ordered: Vec<&str> = order_preferred_config_values(&[], &preferred)
        .into_iter()
        .map(|(id, _)| id.as_str())
        .collect();
    assert_eq!(ordered, vec!["a_thing", "z_thing"]);
}

/// goose lists `provider` ahead of `model` and re-lists `model` for the
/// provider picked (#1504): the provider is replayed first, so the saved
/// model is sent against the list it was picked from. The mode and the
/// thought level it also lists keep their place after the model.
#[test]
fn preferred_config_values_apply_what_the_model_list_hangs_off_before_it() {
    let options: Vec<SessionConfigOption> = serde_json::from_value(serde_json::json!([
        {
            "type": "select",
            "id": "provider",
            "name": "Provider",
            "currentValue": "llama_swap",
            "options": [
                {"value": "llama_swap", "name": "llama_swap"},
                {"value": "custom_deepseek", "name": "custom_deepseek"}
            ]
        },
        {
            "type": "select",
            "id": "mode",
            "name": "Mode",
            "category": "mode",
            "currentValue": "auto",
            "options": [{"value": "auto", "name": "Auto"}]
        },
        {
            "type": "select",
            "id": "effort",
            "name": "Effort",
            "category": "thought_level",
            "currentValue": "off",
            "options": [{"value": "off", "name": "Off"}]
        },
        {
            "type": "select",
            "id": "model",
            "name": "Model",
            "category": "model",
            "currentValue": "qwen4",
            "options": [{"value": "qwen4", "name": "qwen4"}]
        },
        {
            "type": "select",
            "id": "thinking_effort",
            "name": "Thinking",
            "currentValue": "off",
            "options": [{"value": "off", "name": "Off"}]
        },
    ]))
    .expect("parses");
    let preferred = BTreeMap::from([
        ("effort".to_string(), "off".to_string()),
        ("mode".to_string(), "auto".to_string()),
        ("model".to_string(), "deepseek-flash".to_string()),
        ("provider".to_string(), "custom_deepseek".to_string()),
        ("thinking_effort".to_string(), "off".to_string()),
    ]);
    let ordered: Vec<&str> = order_preferred_config_values(&options, &preferred)
        .into_iter()
        .map(|(id, _)| id.as_str())
        .collect();
    assert_eq!(
        ordered,
        vec!["provider", "model", "effort", "mode", "thinking_effort"]
    );
}

/// Establishment keeps what the agent picked on its own, read BEFORE the
/// saved preferences replay over it. The options probe reports that for
/// each option it applied (`report_agent_chosen_values` in the manager), so
/// the delegation panel's "Default" names the agent's model rather than the
/// user's. Shaped like a live opencode 2.0.24: switching the model re-lists
/// `effort` for it.
#[tokio::test]
async fn establishment_keeps_the_agents_own_picks_from_before_the_preference_replay() {
    use agent_client_protocol::schema::v1::SetSessionConfigOptionResponse;

    fn options(model: &str, effort: &str, efforts: &[&str]) -> Vec<SessionConfigOption> {
        let efforts: Vec<serde_json::Value> = efforts
            .iter()
            .map(|value| serde_json::json!({"value": value, "name": value}))
            .collect();
        serde_json::from_value(serde_json::json!([
            {
                "type": "select",
                "id": "model",
                "name": "Model",
                "category": "model",
                "currentValue": model,
                "options": [
                    {"value": "opencode/exo-free", "name": "Exo"},
                    {"value": "opencode/step-5-preview-free", "name": "Step 5"}
                ]
            },
            {
                "type": "select",
                "id": "effort",
                "name": "Effort",
                "category": "thought_level",
                "currentValue": effort,
                "options": efforts
            },
        ]))
        .expect("parses")
    }

    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let agent = tokio::spawn(async move {
        let _ = Agent
            .builder()
            .on_receive_request(
                async |_req: NewSessionRequest,
                       responder: Responder<NewSessionResponse>,
                       _cx: ConnectionTo<Client>| {
                    let opened = options("opencode/exo-free", "high", &["high", "default"]);
                    responder.respond(
                        NewSessionResponse::new(SessionId::new("s1")).config_options(opened),
                    )
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async |_req: SetSessionConfigOptionRequest,
                       responder: Responder<SetSessionConfigOptionResponse>,
                       _cx: ConnectionTo<Client>| {
                    // Only the model is replayed: the answer re-lists effort.
                    let switched = options(
                        "opencode/step-5-preview-free",
                        "default",
                        &["low", "medium", "high", "default"],
                    );
                    responder.respond(SetSessionConfigOptionResponse::new(switched))
                },
                on_receive_request!(),
            )
            .connect_with(agent_end, async |_cx: ConnectionTo<Client>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            })
            .await;
    });

    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-probe".to_string(),
        AgentType::OpenCode,
        None,
        "delegation-probe".to_string(),
        None,
    )));
    let establishment_state = Arc::clone(&state);
    Client
        .builder()
        .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
            let raw = cx
                .send_request_to(
                    Agent,
                    UntypedMessage::new("session/new", NewSessionRequest::new("/tmp"))?,
                )
                .block_task()
                .await?;
            let response: NewSessionResponse = serde_json::from_value(raw)
                .map_err(agent_client_protocol::Error::into_internal_error)?;
            let initial = response.config_options.clone().unwrap_or_default();
            let session = AgentSession::attach(&cx, response)?;
            let preferred = BTreeMap::from([(
                "model".to_string(),
                "opencode/step-5-preview-free".to_string(),
            )]);
            apply_and_emit_session_config_options(
                &cx,
                &session,
                &establishment_state,
                &EventEmitter::Noop,
                AgentType::OpenCode,
                None,
                None,
                None,
                &preferred,
                initial,
            )
            .await?;
            Ok(())
        })
        .await
        .expect("the establishment runs");
    agent.abort();

    let state = state.read().await;
    assert_eq!(
        state.agent_chosen_config_values,
        BTreeMap::from([
            ("model".to_string(), "opencode/exo-free".to_string()),
            ("effort".to_string(), "high".to_string()),
        ]),
        "the agent's own picks, from before the replay"
    );
    // …while the session itself runs the preference, effort re-listed for it.
    let current =
        current_config_option_values(state.config_options.as_deref().unwrap_or_default());
    assert_eq!(
        current.get("model").map(String::as_str),
        Some("opencode/step-5-preview-free")
    );
    assert_eq!(current.get("effort").map(String::as_str), Some("default"));
}

/// A live `session/set_mode` (the selection composer's channel) that
/// Antigravity answers with `{}` leaves the row's two fields agreeing, so
/// the next connect restores that switch rather than the selector's old
/// value — whichever way it went (#1309 review).
#[tokio::test]
async fn a_live_set_mode_survives_the_reconnect_both_ways() {
    for (before, after) in [("default", "yolo"), ("yolo", "default")] {
        let (_, mode, option) =
            establish_antigravity_with_saved_mode(before, None, BTreeMap::new()).await;
        assert_eq!((mode.as_str(), option.as_deref()), (before, Some(before)));
        // What `set_session_mode` records once the agent acknowledged.
        let mut live = SessionState::new(
            "conn-live".to_string(),
            AgentType::Antigravity,
            None,
            "antigravity-live".to_string(),
            None,
        );
        live.modes = Some(SessionModeStateInfo {
            current_mode_id: before.to_string(),
            available_modes: ["default", "auto_edit", "yolo"]
                .map(|id| SessionModeInfo {
                    id: id.to_string(),
                    name: id.to_string(),
                    description: None,
                })
                .to_vec(),
        });
        live.apply_event(&AcpEvent::SessionConfigOptions {
            config_options: map_session_config_options(
                &serde_json::from_value::<Vec<SessionConfigOption>>(serde_json::json!([{
                    "type": "select", "id": "mode", "name": "Session Mode",
                    "category": "mode", "currentValue": before,
                    "options": [
                        {"value": "default", "name": "Default"},
                        {"value": "auto_edit", "name": "Auto Edit"},
                        {"value": "yolo", "name": "YOLO"},
                    ],
                }]))
                .expect("parses"),
            ),
        });
        live.apply_event(&AcpEvent::ModeChanged {
            mode_id: after.to_string(),
        });
        let row = crate::acp::selection::selection_snapshot(&live);
        assert_eq!(row.mode_id.as_deref(), Some(after));
        assert_eq!(
            row.config_values.get("mode").map(String::as_str),
            Some(after)
        );

        // The agent comes back in the mode it ran before the switch.
        let (received, mode, option) = establish_antigravity_with_saved_mode(
            before,
            row.mode_id.as_deref(),
            row.config_values,
        )
        .await;
        assert_eq!(received, [format!("mode:{after}")]);
        assert_eq!((mode.as_str(), option.as_deref()), (after, Some(after)));
    }
}

/// A saved mode with no saved selector value still goes out as
/// `session/set_mode`. Antigravity answers it with `{}`, so the selector
/// the session emits is pointed at the mode codeg switched to, and the
/// session's mode does not follow a stale selector back.
#[tokio::test]
async fn a_saved_legacy_mode_moves_antigravitys_mode_selector_too() {
    let (received, mode, option) =
        establish_antigravity_with_saved_mode("default", Some("auto_edit"), BTreeMap::new())
            .await;
    assert_eq!(received, ["set_mode:auto_edit"]);
    assert_eq!(mode, "auto_edit");
    assert_eq!(option.as_deref(), Some("auto_edit"));
}

/// The claude shape: a model select plus the effort option that hangs off it.
fn asserted_drift_options(model: &str, effort: &str) -> Vec<SessionConfigOption> {
    serde_json::from_value(serde_json::json!([
        {
            "type": "select",
            "id": "model",
            "name": "Model",
            "category": "model",
            "currentValue": model,
            "options": [
                {"value": "sonnet[1m]", "name": "Sonnet"},
                {"value": "claude-fable-5-1[1m]", "name": "Fable"},
            ],
        },
        {
            "type": "select",
            "id": "effort",
            "name": "Effort",
            "currentValue": effort,
            "options": [{"value": "high", "name": "High"}, {"value": "medium", "name": "Medium"}],
        },
    ]))
    .expect("parses")
}

fn asserted_drift_state(asserted: &[(&str, &str)]) -> Arc<RwLock<SessionState>> {
    let mut st = SessionState::new(
        "conn-drift".to_string(),
        AgentType::ClaudeCode,
        None,
        "win".to_string(),
        None,
    );
    st.asserted_config_values = asserted
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    Arc::new(RwLock::new(st))
}

/// The fork symptom in miniature: codeg applies the parent's `sonnet[1m]`,
/// claude answers OK, then ~2ms later pushes its own re-pin. Effort rides
/// along because a model switch re-scopes it — one push, two reverted
/// options, and BOTH have to come back.
///
/// Order is the load-bearing half: alphabetically `effort` precedes `model`,
/// and replaying it first lets the model switch re-scope effort straight
/// back — with both ledger entries already spent, so nothing defends it a
/// second time. Model must lead, exactly as in the establishment replay.
#[tokio::test]
async fn an_agent_push_that_reverts_an_asserted_value_is_reported_as_drift() {
    let state = asserted_drift_state(&[("model", "sonnet[1m]"), ("effort", "high")]);

    let drift = take_asserted_config_drift(
        &state,
        &asserted_drift_options("claude-fable-5-1[1m]", "medium"),
    )
    .await;

    assert_eq!(
        drift,
        vec![
            ("model".to_string(), "sonnet[1m]".to_string()),
            ("effort".to_string(), "high".to_string()),
        ],
        "both reverted options come back, at the values codeg applied, model first"
    );
}

/// Removing on read is the whole ping-pong bound: an agent that re-pins
/// unconditionally costs exactly one extra round-trip, then wins.
#[tokio::test]
async fn each_asserted_option_is_defended_at_most_once() {
    let state = asserted_drift_state(&[("model", "sonnet[1m]")]);
    let pushed = asserted_drift_options("claude-fable-5-1[1m]", "high");

    assert_eq!(take_asserted_config_drift(&state, &pushed).await.len(), 1);
    assert!(
        take_asserted_config_drift(&state, &pushed).await.is_empty(),
        "a second identical push must not start a set_config_option loop"
    );
    assert!(state.read().await.asserted_config_values.is_empty());
}

/// Silence in the two cases that must stay silent: a push that agrees, and
/// the post-prompt state where the agent owns the selectors outright.
#[tokio::test]
async fn an_agreeing_push_and_an_empty_ledger_produce_no_drift() {
    let agreeing = asserted_drift_state(&[("model", "sonnet[1m]"), ("effort", "high")]);
    assert!(
        take_asserted_config_drift(&agreeing, &asserted_drift_options("sonnet[1m]", "high"))
            .await
            .is_empty()
    );
    assert_eq!(
        agreeing.read().await.asserted_config_values.len(),
        2,
        "an agreeing push consumes nothing — the next one still gets defended"
    );

    let after_first_prompt = asserted_drift_state(&[]);
    assert!(take_asserted_config_drift(
        &after_first_prompt,
        &asserted_drift_options("claude-fable-5-1[1m]", "medium")
    )
    .await
    .is_empty());
}

/// An option the push doesn't mention at all is not drift — a partial list
/// is the agent narrowing what it reports, not reverting what it omits.
#[tokio::test]
async fn an_option_absent_from_the_push_is_not_drift() {
    let state = asserted_drift_state(&[("model", "sonnet[1m]"), ("sandbox", "read-only")]);

    let drift = take_asserted_config_drift(
        &state,
        &asserted_drift_options("claude-fable-5-1[1m]", "high"),
    )
    .await;

    assert_eq!(drift, vec![("model".to_string(), "sonnet[1m]".to_string())]);
    assert_eq!(
        state.read().await.asserted_config_values.keys().collect::<Vec<_>>(),
        vec!["sandbox"],
        "the unmentioned option stays defended"
    );
}

#[test]
fn saved_boolean_preference_skips_the_redundant_round_trip() {
    let off: SessionConfigOption =
        serde_json::from_value(cline_auto_approve_json()).expect("parses");
    assert!(config_option_already_holds(&off, "false"));
    assert!(!config_option_already_holds(&off, "true"));

    let mut on_json = cline_auto_approve_json();
    on_json["currentValue"] = serde_json::json!(true);
    let on: SessionConfigOption = serde_json::from_value(on_json).expect("parses");
    assert!(config_option_already_holds(&on, "true"));
    assert!(!config_option_already_holds(&on, "false"));
}

/// The models the broadcast added are real choices: switching to one goes
/// out as a plain `session/set_model`, lands with that model's effort
/// selector — known only from the broadcast — and the switch's own re-emit
/// keeps the refreshed list.
#[tokio::test]
async fn switching_to_a_model_only_the_catalog_broadcast_listed_keeps_the_refreshed_picker() {
    // grok-4.7's efforts differ from grok-4.6's, so the selector after the
    // switch can only have come from grok-4.7's own spec.
    let mut catalog = grok_remote_catalog();
    catalog[0]["_meta"]["reasoningEffort"] = "low".into();
    catalog[0]["_meta"]["reasoningEfforts"] = serde_json::json!([
        {"id": "high", "label": "High", "description": "Thorough."},
        {"id": "low", "label": "Low", "description": "Fast."}
    ]);
    let mut grok = GrokLoop::start(GrokScript {
        later: vec![
            grok_models_update_frame("grok-4.6", catalog),
            grok_barrier(),
        ],
        ..GrokScript::default()
    })
    .await;
    let (opts, specs) = grok_handshake_picker("medium");
    {
        let mut st = grok.state.write().await;
        st.config_options = Some(opts);
        st.grok_model_specs = Some(specs);
    }
    grok.release_later();
    grok.until_barrier().await;

    grok.send(ConnectionCommand::SetConfigOption {
        reply: None,
        config_id: GROK_MODEL_OPTION_ID.to_string(),
        value_id: "grok-4.7".to_string(),
    })
    .await;
    grok.until("the switch's re-emit", |e| {
        matches!(e, AcpEvent::SessionConfigOptions { config_options }
            if expect_select(&config_options[0].kind).current_value == "grok-4.7")
    })
    .await;

    let pickers = config_option_events(&grok.seen);
    let picker = pickers.last().expect("the switch re-emits");
    assert_eq!(
        select_values(&picker[0]),
        ["grok-4.7", "grok-4.7-build-fast", "grok-4.6", "grok-4.5"]
    );
    assert_eq!(picker[1].id, GROK_EFFORT_OPTION_ID);
    assert_eq!(select_values(&picker[1]), ["high", "low"]);
    assert_eq!(expect_select(&picker[1].kind).current_value, "low");
    assert_eq!(
        *grok.set_models.lock().unwrap(),
        [serde_json::json!({"sessionId": "s1", "modelId": "grok-4.7"})]
    );
    grok.shutdown().await;
}

/// A setter sent with a reply is answered from the agent's own response to
/// that request. Here the agent first re-sends its option list showing the
/// requested value — the unprompted echo that makes the broadcasts useless
/// for this — and then answers that it settled somewhere else. The reply
/// must report where it settled.
#[tokio::test]
async fn a_setter_reply_reports_the_agents_answer_not_an_echo() {
    use agent_client_protocol::schema::v1::{
        SetSessionConfigOptionResponse, SetSessionModeResponse,
    };

    fn effort_options(current: &str) -> serde_json::Value {
        serde_json::json!([{
            "type": "select",
            "id": "effort",
            "name": "Effort",
            "category": "thought_level",
            "currentValue": current,
            "options": [
                {"value": "low", "name": "Low"},
                {"value": "medium", "name": "Medium"},
                {"value": "high", "name": "High"}
            ]
        }])
    }

    let agent_type = AgentType::custom(IDLE_PROBE_AGENT).expect("a valid custom id");
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let agent = tokio::spawn(async move {
        let _ = Agent
            .builder()
            .on_receive_request(
                async |_req: NewSessionRequest,
                       responder: Responder<NewSessionResponse>,
                       _cx: ConnectionTo<Client>| {
                    responder.respond(NewSessionResponse::new(SessionId::new("s1")))
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async |_req: SetSessionConfigOptionRequest,
                       responder: Responder<SetSessionConfigOptionResponse>,
                       cx: ConnectionTo<Client>| {
                    send_grok_frames(
                        &cx,
                        &[custom_update(serde_json::json!({
                            "sessionUpdate": "config_option_update",
                            "configOptions": effort_options("high"),
                        }))],
                    )?;
                    let settled =
                        serde_json::from_value(effort_options("medium")).expect("parses");
                    responder.respond(SetSessionConfigOptionResponse::new(settled))
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async |req: SetSessionModeRequest,
                       responder: Responder<SetSessionModeResponse>,
                       _cx: ConnectionTo<Client>| {
                    if req.mode_id.to_string() == "plan" {
                        responder.respond(SetSessionModeResponse::new())
                    } else {
                        responder.respond_with_error(
                            agent_client_protocol::Error::invalid_params().data("no such mode"),
                        )
                    }
                },
                on_receive_request!(),
            )
            .connect_with(agent_end, async |_cx: ConnectionTo<Client>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            })
            .await;
    });

    let state = Arc::new(RwLock::new(SessionState::new(
        "conn-setter".to_string(),
        agent_type,
        None,
        "win".to_string(),
        None,
    )));
    let (cmd_tx, cmd_rx) = mpsc::channel(16);
    let shell = ConnectionShell::new("conn-setter", cmd_rx);
    let loop_state = Arc::clone(&state);
    let client = tokio::spawn(async move {
        let _ = Client
            .builder()
            .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
                let raw = cx
                    .send_request_to(
                        Agent,
                        UntypedMessage::new("session/new", NewSessionRequest::new("/tmp"))?,
                    )
                    .block_task()
                    .await?;
                let response: NewSessionResponse = serde_json::from_value(raw)
                    .map_err(agent_client_protocol::Error::into_internal_error)?;
                let mut session = AgentSession::attach(&cx, response)?;
                let perms = PendingPermissions::default();
                let stderr_tail = Arc::new(StderrTail::new());
                run_conversation_loop(
                    &mut session,
                    "conn-setter",
                    &EventEmitter::Noop,
                    &loop_state,
                    agent_type,
                    &perms,
                    &shell,
                    Arc::new(TerminalRuntime::with_base_env(BTreeMap::new())),
                    "/tmp",
                    false,
                    &[],
                    None,
                    &stderr_tail,
                )
                .await?;
                Ok(())
            })
            .await;
    });

    async fn answer(
        cmd_tx: &mpsc::Sender<ConnectionCommand>,
        command: impl FnOnce(SetterReply) -> ConnectionCommand,
    ) -> Result<SetterOutcome, String> {
        let (reply, outcome) = oneshot::channel();
        cmd_tx
            .send(command(reply))
            .await
            .expect("the loop is running");
        tokio::time::timeout(std::time::Duration::from_secs(10), outcome)
            .await
            .expect("the loop answers in time")
            .expect("the loop answers instead of dropping the reply")
    }

    assert_eq!(
        answer(&cmd_tx, |reply| ConnectionCommand::SetConfigOption {
            config_id: "effort".to_string(),
            value_id: "high".to_string(),
            reply: Some(reply),
        })
        .await,
        Ok(SetterOutcome::Confirmed {
            current: "medium".to_string()
        }),
        "the agent settled on medium; the echo of high was not its answer"
    );
    assert_eq!(
        answer(&cmd_tx, |reply| ConnectionCommand::SetMode {
            mode_id: "plan".to_string(),
            reply: Some(reply),
        })
        .await,
        Ok(SetterOutcome::Confirmed {
            current: "plan".to_string()
        })
    );
    assert!(
        answer(&cmd_tx, |reply| ConnectionCommand::SetMode {
            mode_id: "nope".to_string(),
            reply: Some(reply),
        })
        .await
        .is_err(),
        "a mode the agent refuses is an error, not a confirmation"
    );

    let _ = cmd_tx.send(ConnectionCommand::Disconnect).await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), client).await;
    agent.abort();
}

#[test]
fn a_standard_set_config_option_answer_reads_as_its_outcome() {
    let options: Vec<SessionConfigOption> = serde_json::from_value(serde_json::json!([
        {
            "type": "select", "id": "model", "name": "Model", "currentValue": "b",
            "options": [{"value": "a", "name": "A"}, {"value": "b", "name": "B"}]
        },
        {"type": "boolean", "id": "auto", "name": "Auto", "currentValue": true}
    ]))
    .expect("parses");
    let mapped = map_session_config_options(&options);
    assert_eq!(
        config_option_outcome(&mapped, "model"),
        SetterOutcome::Confirmed {
            current: "b".to_string()
        }
    );
    assert_eq!(
        config_option_outcome(&mapped, "auto"),
        SetterOutcome::Confirmed {
            current: "true".to_string()
        },
        "a boolean reads back in the selector transport's own encoding"
    );
    assert_eq!(
        config_option_outcome(&mapped, "effort"),
        SetterOutcome::Accepted,
        "an option the answer leaves out was taken, not confirmed"
    );
}
