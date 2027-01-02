//! Tests of Factory Droid (`droid`), an ACP registry agent added as a custom one,
//! and of the client capabilities a custom agent's settings declare (#1627).

use super::*;
use crate::acp::client_capability::ClientCapability;
use crate::acp::custom_registry::{
    hydrate, hydrate_test_guard, CustomAgentDef, CustomAgentSpec, CustomDistributionKind, NpxSpec,
};

struct ResetRegistry;

impl Drop for ResetRegistry {
    fn drop(&mut self) {
        hydrate(&[]);
    }
}

fn npx_agent(
    registry_id: &str,
    package: &str,
    declared: &[(ClientCapability, bool)],
) -> CustomAgentDef {
    CustomAgentDef {
        registry_id: registry_id.into(),
        name: registry_id.into(),
        description: String::new(),
        version: "1.0.0".into(),
        distribution_kind: CustomDistributionKind::Npx,
        spec: CustomAgentSpec {
            npx: Some(NpxSpec {
                package: package.into(),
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
        client_capabilities: declared
            .iter()
            .map(|(capability, on)| (capability.key().to_string(), *on))
            .collect(),
    }
}

/// The `clientCapabilities` a custom agent is sent, as they go out for a
/// connection somebody types into.
fn sent_capabilities(id: &'static str) -> serde_json::Value {
    let agent_type = AgentType::Custom(id);
    let request = build_initialize_request(agent_type, HostToolsPolicy::Default);
    initialize_params(&request, agent_type, true).unwrap()["clientCapabilities"].clone()
}

/// Automatic follows what codeg knows about the CLI the recipe launches; the
/// user's own answer goes before it, either way.
#[test]
fn a_custom_agent_is_told_of_form_questions_by_its_setting_then_by_its_cli() {
    const FORM: ClientCapability = ClientCapability::FormQuestions;
    let _guard = hydrate_test_guard();
    let _reset = ResetRegistry;
    assert!(hydrate(&[
        npx_agent("factory-droid", "droid@1.42.0", &[]),
        npx_agent("droid-off", "droid@1.42.0", &[(FORM, false)]),
        npx_agent("glm", "glm-acp-agent@1.21.1", &[]),
        npx_agent("dirac", "dirac-cli@0.6.9", &[]),
        npx_agent("unknown", "mystery-acp@1.0.0", &[]),
        npx_agent("unknown-on", "mystery-acp@1.0.0", &[(FORM, true)]),
        npx_agent("my-qoder", "qodercli@1.2.7", &[]),
        npx_agent("my-qoder-off", "qodercli@1.2.7", &[(FORM, false)]),
    ])
    .is_empty());

    for (id, claimed) in [
        ("factory-droid", true),
        ("droid-off", false),
        ("glm", true),
        ("dirac", true),
        ("unknown", false),
        ("unknown-on", true),
        ("my-qoder", true),
        ("my-qoder-off", false),
    ] {
        assert_eq!(
            sent_capabilities(id).get("elicitation").cloned(),
            claimed.then(|| serde_json::json!({"form": {}})),
            "{id}"
        );
    }
}

/// Every capability the settings list reaches the wire, both ways round.
#[test]
fn each_client_capability_can_be_turned_on_and_off() {
    let _guard = hydrate_test_guard();
    let _reset = ResetRegistry;
    let all = |on| ClientCapability::ALL.map(|capability| (capability, on));
    assert!(hydrate(&[
        npx_agent("auto", "mystery-acp@1.0.0", &[]),
        npx_agent("all-on", "mystery-acp@1.0.0", &all(true)),
        npx_agent("all-off", "mystery-acp@1.0.0", &all(false)),
    ])
    .is_empty());

    assert_eq!(
        sent_capabilities("auto")["session"],
        serde_json::json!({"notices": {}, "tokenUsage": {}, "promptSuggestions": {}})
    );
    let on = sent_capabilities("all-on");
    let off = sent_capabilities("all-off");
    for capability in ClientCapability::ALL {
        let pointer = format!("/{}", capability.key().replace('.', "/"));
        assert_eq!(
            on.pointer(&pointer),
            Some(&serde_json::json!({})),
            "{pointer} in {on}"
        );
        assert_eq!(off.pointer(&pointer), None, "{pointer} in {off}");
    }
}

/// The answer goes back the way Droid reads it, and no card is added: Droid
/// has announced the call under the form's own id and completes it itself.
#[test]
fn a_droid_question_is_answered_and_left_to_its_own_call() {
    let _guard = hydrate_test_guard();
    let _reset = ResetRegistry;
    assert!(hydrate(&[npx_agent("factory-droid", "droid@1.42.0", &[])]).is_empty());

    // Sync test, so that the registry guard is not held across an `.await`.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (reply, events, _state) = rt.block_on(answer_form_elicitation(
        AgentType::Custom("factory-droid"),
        serde_json::json!({
            "mode": "form",
            "sessionId": "ses-droid",
            "toolCallId": "call_ask",
            "message": "Droid needs your answers to continue.",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "question_1": {
                        "type": "string",
                        "title": "Plan",
                        "description": "Which plan should new users start on?",
                        "oneOf": [
                            {"const": "option_0", "title": "Free trial", "description": "14 days."},
                            {"const": "option_1", "title": "Paid plan"},
                            {"const": "other", "title": "Other answer"}
                        ]
                    },
                    "question_1_other": {
                        "type": "string",
                        "title": "Plan: Other answer",
                        "description": "Enter your answer here if you select Other answer."
                    }
                },
                "required": ["question_1"]
            }
        }),
    ));
    assert_eq!(
        reply,
        serde_json::json!({"action": "accept", "content": {"question_1": "option_0"}})
    );
    assert!(
        !events.iter().any(|event| matches!(
            event,
            AcpEvent::ToolCall { .. } | AcpEvent::ToolCallUpdate { .. }
        )),
        "{events:?}"
    );
}
