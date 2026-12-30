//! Tests of the `handshake` area.

use super::*;

#[test]
fn initialize_request_identifies_codeg_as_the_client() {
    // Agents such as doubao-cli reject `initialize` without a non-empty
    // `clientInfo.name`; every agent gets the same identity.
    for agent in [
        AgentType::DeepSeek,
        AgentType::Gemini,
        AgentType::OpenCode,
    ] {
        let request =
            serde_json::to_value(build_initialize_request(agent, HostToolsPolicy::Default))
                .unwrap();
        assert_eq!(
            request["clientInfo"],
            serde_json::json!({
                "name": "codeg",
                "title": "Codeg",
                "version": env!("CARGO_PKG_VERSION"),
            }),
            "{agent:?}"
        );
        assert_eq!(
            request.get("clientCapabilities"),
            Some(
                &serde_json::to_value(build_client_capabilities(
                    agent,
                    HostToolsPolicy::Default
                ))
                .unwrap()
            ),
            "{agent:?}"
        );
    }
}

/// Nobody is given the `jetbrains.air` block: its mere presence makes an
/// adapter treat codeg as JetBrains' own client. deepseek-acp gives every
/// client what it gave AIR clients since 0.15.0 (`dialect::deepseek`).
#[test]
fn client_capabilities_never_claim_to_be_air() {
    for agent in [
        AgentType::DeepSeek,
        AgentType::Gemini,
        AgentType::Grok,
        AgentType::OpenCode,
        AgentType::Qoder,
        AgentType::KimiCode,
    ] {
        let caps =
            serde_json::to_value(build_client_capabilities(agent, HostToolsPolicy::Default))
                .unwrap();
        assert!(caps
            .get("_meta")
            .and_then(|m| m.get("jetbrains"))
            .is_none());
    }
}

#[test]
fn version_at_least_is_strict_semver_and_fails_closed() {
    assert!(version_at_least("0.64.0", "0.64.0"));
    assert!(version_at_least("0.64.1", "0.64.0"));
    assert!(version_at_least("0.65.0", "0.64.0"));
    assert!(version_at_least("1.0.0", "0.64.0"));
    // SemVer precedence: a prerelease of the FLOOR release precedes it —
    // it may predate the commit that shipped the promptRequired
    // guarantee, so it must not open the native channel…
    assert!(!version_at_least("0.64.0-rc1", "0.64.0"));
    // …while a prerelease whose numeric core is above the floor is fine.
    assert!(version_at_least("0.64.1-beta.2", "0.64.0"));
    // Build metadata is precedence-ignored per spec.
    assert!(version_at_least("0.64.0+sha.deadbeef", "0.64.0"));
    // Below the floor.
    assert!(!version_at_least("0.63.9", "0.64.0"));
    assert!(!version_at_least("0.9.9", "0.64.0"));
    // Fail closed on anything semver can't parse.
    assert!(!version_at_least("", "0.64.0"));
    assert!(!version_at_least("beta", "0.64.0"));
    assert!(!version_at_least("v0.64.0", "0.64.0"));
    assert!(!version_at_least("0.64", "0.64.0"));
    assert!(!version_at_least("0..1", "0.64.0"));
    assert!(!version_at_least("0.64.1abc", "0.64.0"));
}

#[test]
fn client_capabilities_gate_per_agent() {
    // Serialize to inspect the wire shape — `_meta` is the serde rename
    // and the exact key path the adapters read.
    let caps_of = |agent: AgentType| {
        serde_json::to_value(build_client_capabilities(agent, HostToolsPolicy::Default))
            .expect("caps serialize")
    };

    // DeepSeek: form elicitation — deepseek-acp routes its
    // ask_user_question + plan review through `elicitation/create` forms
    // when the bit is advertised (button fallback otherwise). Its dialect
    // also advertises `session.notices`, for its retry hints, and nothing
    // else: no `_meta` (no AIR block since 0.15.0).
    let deepseek = caps_of(AgentType::DeepSeek);
    assert!(deepseek.get("elicitation").is_some());
    assert!(deepseek.get("_meta").is_none(), "{deepseek}");
    assert_eq!(
        deepseek.get("session"),
        Some(&serde_json::json!({"notices": {}})),
        "{deepseek}"
    );

    // Qoder: form elicitation since qodercli 1.1.67's native
    // `AskUserQuestion` rides `elicitation/create` (verified on the real
    // wire; MCP tool-call approvals stay on `session/request_permission`).
    // No `_meta` gates.
    let qoder = caps_of(AgentType::Qoder);
    assert!(qoder.get("elicitation").is_some());
    assert!(qoder.get("_meta").is_none());

    // OpenCode 2: form elicitation (its `question` tool asks only that
    // way), the sub-agent notifications (strict boolean, the way
    // `cli/src/acp/capabilities.ts` reads it), and `session.compaction`
    // alone — it implements no notices.
    let opencode = caps_of(AgentType::OpenCode);
    assert!(opencode["elicitation"]["form"].is_object(), "{opencode}");
    assert_eq!(
        opencode["_meta"]["opencode/child-session-updates"],
        serde_json::Value::Bool(true)
    );
    assert!(opencode["_meta"].get("jetbrains").is_none());
    assert!(opencode["session"]["compaction"].is_object(), "{opencode}");
    assert!(opencode["session"].get("notices").is_none(), "{opencode}");

    // Kimi Code: `session.notices` (2.9.0 reports retries there) and form
    // elicitation (its `AskUserQuestion`), no compaction, no `_meta`.
    let kimi = caps_of(AgentType::KimiCode);
    assert!(kimi["session"]["notices"].is_object(), "{kimi}");
    assert!(kimi["session"].get("compaction").is_none(), "{kimi}");
    assert!(kimi["elicitation"]["form"].is_object(), "{kimi}");
    assert!(kimi["elicitation"].get("url").is_none());
    assert!(kimi.get("_meta").is_none());

    // MiniMax: native ask_user questionnaires use the form bridge, not
    // the limited permission-button fallback. URL forms stay disabled.
    let minimax = caps_of(AgentType::MiniMaxCode);
    assert!(minimax["elicitation"]["form"].is_object(), "{minimax}");
    assert!(minimax["elicitation"].get("url").is_none());

    // GitHub Copilot: its own `_meta` alone, which asks for the events around
    // a reply.
    let copilot = caps_of(AgentType::Copilot);
    assert!(copilot["_meta"]["github.com/copilot"]["events"].is_array(), "{copilot}");
    assert!(copilot.get("elicitation").is_none());
    assert!(copilot.get("session").is_none());

    // Cursor: parameterized model picker only (no elicitation / AIR).
    let cursor = caps_of(AgentType::Cursor);
    assert_eq!(
        cursor["_meta"]["parameterizedModelPicker"],
        serde_json::Value::Bool(true)
    );
    assert!(cursor.get("elicitation").is_none());
    assert!(cursor["_meta"].get("jetbrains").is_none());

    // Everyone else: neither gate; fs + terminal always advertised.
    let other = caps_of(AgentType::Gemini);
    assert!(other.get("_meta").is_none());
    assert!(other.get("elicitation").is_none());
    assert_eq!(other["terminal"], serde_json::Value::Bool(true));
    assert_eq!(other["fs"]["readTextFile"], serde_json::Value::Bool(true));
}

#[test]
fn host_tools_agent_withholds_both_execution_channels() {
    let caps_of = |agent: AgentType, host_tools: HostToolsPolicy| {
        serde_json::to_value(build_client_capabilities(agent, host_tools))
            .expect("caps serialize")
    };

    // #436: the whole point. An agent told codeg hosts neither channel
    // does its own reads and runs its own shell, so its OS sandbox — the
    // only control still working under `grok agent stdio` — covers them.
    // BOTH must go: leaving either advertised hands the agent a way back
    // into codeg's unsandboxed process for the same file.
    //
    // `ClientCapabilities` serializes its unset fields as explicit `false`
    // rather than omitting them, so assert THAT shape — not absence. The
    // two are equivalent on the wire, verified against grok 1.0.0 under a
    // kernel `deny`: sending `{fs:{readTextFile:false,…},terminal:false}`
    // produced the same outcome as omitting the keys entirely (local read →
    // `EPERM`, every shell fallback blocked, `FsViolation` audited).
    let withheld = caps_of(AgentType::Grok, HostToolsPolicy::Agent);
    assert_eq!(withheld["terminal"], serde_json::Value::Bool(false));
    assert_eq!(withheld["fs"]["readTextFile"], serde_json::Value::Bool(false));
    assert_eq!(
        withheld["fs"]["writeTextFile"],
        serde_json::Value::Bool(false)
    );

    // Default is untouched — this is opt-in, and a regression here would
    // silently break every agent's terminal.
    let hosted = caps_of(AgentType::Grok, HostToolsPolicy::Default);
    assert_eq!(hosted["terminal"], serde_json::Value::Bool(true));
    assert_eq!(hosted["fs"]["readTextFile"], serde_json::Value::Bool(true));
    assert_eq!(hosted["fs"]["writeTextFile"], serde_json::Value::Bool(true));

    // The per-agent gates are about a DIFFERENT axis (which optional
    // protocol surfaces each adapter understands) and must survive the
    // withholding — dropping OpenCode's elicitation would strand its
    // `question` tool, and dropping its `_meta` would silently turn its
    // sub-agents' updates back off.
    let opencode = caps_of(AgentType::OpenCode, HostToolsPolicy::Agent);
    assert!(opencode.get("elicitation").is_some());
    assert_eq!(
        opencode["_meta"]["opencode/child-session-updates"],
        serde_json::Value::Bool(true)
    );
    assert_eq!(opencode["terminal"], serde_json::Value::Bool(false));
    assert_eq!(opencode["fs"]["readTextFile"], serde_json::Value::Bool(false));
}

/// `session` reaches the agents that read it, each with the members it
/// implements, and NOBODY else. A member must serialize as an OBJECT: the
/// agents test for one, so an empty struct serializing to `null`, or being
/// skipped, would silently withhold the capability.
#[test]
fn the_session_capability_block_reaches_only_the_agents_that_read_it() {
    let session_of = |agent| {
        serde_json::to_value(build_client_capabilities(agent, HostToolsPolicy::Default))
            .unwrap()
            .get("session")
            .cloned()
    };
    // OpenCode 2 reads `session.compaction` (`cli/src/acp/capabilities.ts`,
    // 2.2.0) and sends its compaction frames once it is there; it has no
    // notices.
    assert_eq!(
        session_of(AgentType::OpenCode),
        Some(serde_json::json!({"compaction": {}}))
    );
    // deepseek-acp 0.15.0 sends a retry hint as a `notice` once it is there
    // (`clientSupportsNotices`), and as reply text otherwise.
    assert_eq!(
        session_of(AgentType::DeepSeek),
        Some(serde_json::json!({"notices": {}}))
    );
    for agent in [
        AgentType::Gemini,
        AgentType::Grok,
        // Codeg cannot know what binary is behind a custom agent.
        AgentType::Custom("my-agent"),
    ] {
        assert_eq!(
            session_of(agent),
            None,
            "{agent:?} never implemented these; advertising would be a lie"
        );
    }
}

/// The whole `initialize` request, as sent: DeepSeek's dialect adds form
/// elicitation and `session.notices`; an agent codeg cannot identify speaks
/// generic ACP and gets neither.
#[test]
fn the_deepseek_initialize_carries_its_dialects_capabilities_and_generic_acp_does_not() {
    let capabilities_of = |agent| {
        serde_json::to_value(build_initialize_request(agent, HostToolsPolicy::Default))
            .unwrap()
            .get("clientCapabilities")
            .cloned()
            .expect("clientCapabilities")
    };
    let deepseek = capabilities_of(AgentType::DeepSeek);
    assert_eq!(
        deepseek.pointer("/session/notices"),
        Some(&serde_json::json!({})),
        "{deepseek}"
    );
    assert!(deepseek.get("elicitation").is_some(), "{deepseek}");

    let generic_agent = AgentType::Custom("no-such-agent");
    assert_eq!(
        crate::acp::dialect::dialect_for(generic_agent).name(),
        std::any::type_name::<crate::acp::dialect::Generic>()
    );
    let generic = capabilities_of(generic_agent);
    assert!(generic.get("session").is_none(), "{generic}");
    assert!(generic.get("elicitation").is_none(), "{generic}");
}
