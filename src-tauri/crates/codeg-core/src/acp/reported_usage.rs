//! The token usage an agent reports on its prompt response, and the one adapter
//! codeg still tells by its npm package.
//!
//! The standard way to report tokens is the `token_usage` session update
//! (`acp::connection`'s token ledger). [`prompt_response_usage`] is what is
//! read when an agent sends none: the unstable `usage` of the prompt response,
//! which the schema defines as the usage of that turn. The agents known to put
//! something else there are left out by product, never by package. One that
//! counts from the start of its process has [`process_total`].
//!
//! [`is_official_claude_adapter`] decides nothing about counting. A custom
//! agent that is claude-agent-acp runs Claude Code itself, so its sessions are
//! also Claude Code sessions (import de-duplication) and spend a Claude login's
//! limits (the usage page).

use agent_client_protocol::schema::v1::{Meta, Usage};

use crate::acp::registry::AgentDistribution;
use crate::models::agent::AgentType;

/// Whether `agent` is a custom agent (a user's or an extension's) that runs
/// the official claude-agent-acp from its npm package.
pub fn is_official_claude_adapter(agent: AgentType, distribution: &AgentDistribution) -> bool {
    if !matches!(agent, AgentType::Custom(_)) {
        return false;
    }
    let AgentDistribution::Npx {
        package,
        cmd,
        version,
        ..
    } = distribution
    else {
        return false;
    };
    const PACKAGE: &str = "@agentclientprotocol/claude-agent-acp";
    // Accept a version/tag of this package, never an npm alias, URL, fork,
    // or a different executable installed alongside it.
    let version_or_tag = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-+^~*".contains(&c))
    };
    let official = *package == PACKAGE
        || package
            .strip_prefix(PACKAGE)
            .and_then(|suffix| suffix.strip_prefix('@'))
            .is_some_and(version_or_tag);
    official && *cmd == "claude-agent-acp" && version_or_tag(version)
}

/// What a prompt response's `usage` says its turn spent, cache-exclusive as
/// the transcript keeps it; `None` where the field is not one turn's usage.
///
/// A built-in agent has its own source (its store), and so has a custom agent
/// running one of the products whose field is known to mean something else:
/// Command Code's was the open session's running total before 1.93.6, GitHub
/// Copilot's is its process's ([`process_total`]), and TRAE is measured from its
/// own records.
///
/// Adapters disagree on whether `inputTokens` includes the cached input.
/// `totalTokens` settles it: when input plus output already make the total,
/// the cached tokens are part of the input.
pub fn prompt_response_usage(agent: AgentType, usage: Option<&Usage>) -> Option<Usage> {
    use crate::acp::agent_family::builtin_family;
    if !matches!(agent, AgentType::Custom(_))
        || matches!(
            builtin_family(agent),
            AgentType::CommandCode | AgentType::Copilot | AgentType::Trae
        )
    {
        return None;
    }
    let mut usage = usage?.clone();
    let cached = usage
        .cached_read_tokens
        .unwrap_or(0)
        .saturating_add(usage.cached_write_tokens.unwrap_or(0));
    let includes_cache = cached > 0
        && cached <= usage.input_tokens
        && usage.total_tokens == usage.input_tokens.saturating_add(usage.output_tokens);
    if includes_cache {
        usage.input_tokens -= cached;
    }
    Some(usage)
}

/// A prompt response's `usage` from a custom agent whose product counts there
/// from the start of its process on, as GitHub Copilot does: a turn spent what
/// it grew by.
pub fn process_total(agent: AgentType, usage: Option<&Usage>) -> Option<&Usage> {
    let by_process = matches!(agent, AgentType::Custom(_))
        && crate::acp::agent_family::builtin_family(agent) == AgentType::Copilot;
    usage.filter(|_| by_process)
}

/// The one model a response's counters were spent on, when the adapter
/// names it. Without it a turn records the model selector's value, which
/// for claude-agent-acp is an alias (`opus`, `default`) that neither a price
/// list nor the by-model breakdown can resolve.
///
/// Since 0.71.0 its response's `_meta.quota.model_usage` splits the
/// prompt's own tally by model id: the prompt's sub-agents are included,
/// work the agent started on its own is not, and a model with nothing to
/// report is left out. A single model there is the one every recorded
/// counter was spent on. Several cannot say which one the main loop used.
pub fn reported_model(meta: Option<&Meta>) -> Option<String> {
    let mut spent = meta?
        .get("quota")?
        .get("model_usage")?
        .as_array()?
        .iter()
        .filter(|row| {
            row.pointer("/token_count/totalTokens")
                .and_then(serde_json::Value::as_u64)
                .is_some_and(|total| total > 0)
        })
        .map(|row| row.get("model").and_then(serde_json::Value::as_str));
    let model = spent.next()??.trim();
    if model.is_empty() || !spent.all(|other| other.map(str::trim) == Some(model)) {
        return None;
    }
    Some(model.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn npx(package: &'static str, cmd: &'static str, version: &'static str) -> AgentDistribution {
        AgentDistribution::Npx {
            package,
            cmd,
            version,
            args: &[],
            env: &[],
            node_required: None,
        }
    }

    #[test]
    fn recognizes_the_producer_not_the_custom_id_or_display_name() {
        let source = npx(
            "@agentclientprotocol/claude-agent-acp",
            "claude-agent-acp",
            "0.97.0",
        );
        assert!(is_official_claude_adapter(
            AgentType::Custom("review-seat"),
            &source
        ));
        for source in [
            npx("command-code", "command-code", "1.86.3"),
            npx("trae-cli", "trae", "0.209.1"),
            npx("@example/claude-agent-acp", "claude-agent-acp", "1.0.0"),
            npx(
                "@agentclientprotocol/claude-agent-acp-extra",
                "claude-agent-acp",
                "1.0.0",
            ),
            npx(
                "@agentclientprotocol/claude-agent-acp@npm:other",
                "claude-agent-acp",
                "latest",
            ),
            npx(
                "@agentclientprotocol/claude-agent-acp",
                "other-command",
                "0.97.0",
            ),
            npx(
                "@agentclientprotocol/claude-agent-acp",
                "claude-agent-acp",
                "npm:other",
            ),
        ] {
            assert!(!is_official_claude_adapter(
                AgentType::Custom("claude-code-2"),
                &source
            ));
        }
    }

    #[test]
    fn official_versions_keep_native_store_agents_on_their_existing_paths() {
        let source = npx(
            "@agentclientprotocol/claude-agent-acp@0.97.0",
            "claude-agent-acp",
            "latest",
        );
        assert!(is_official_claude_adapter(
            AgentType::Custom("work"),
            &source
        ));
        for agent in crate::models::agent::BUILTIN_AGENT_TYPES {
            assert!(!is_official_claude_adapter(*agent, &source), "{agent:?}");
        }
    }

    /// What the manual add form saves: the package spec alone, so the launch
    /// command is derived from it and the version label falls back to
    /// `custom`. That definition must still read as the adapter.
    #[test]
    fn a_manually_added_official_adapter_is_recognized_from_its_saved_definition() {
        use crate::acp::custom_registry::{
            build_meta, CustomAgentDef, CustomAgentSpec, CustomDistributionKind, NpxSpec,
        };
        let official = |package: &str| {
            let meta = build_meta(&CustomAgentDef {
                registry_id: "work-claude".into(),
                name: "Work Claude".into(),
                description: String::new(),
                version: String::new(),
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
                client_capabilities: Default::default(),
            })
            .unwrap();
            is_official_claude_adapter(meta.agent_type, &meta.distribution)
        };
        for package in [
            "@agentclientprotocol/claude-agent-acp",
            "@agentclientprotocol/claude-agent-acp@0.97.0",
            "@agentclientprotocol/claude-agent-acp@latest",
        ] {
            assert!(official(package), "{package}");
        }
        assert!(!official("@zed-industries/claude-code-acp@0.16.0"));
    }

    #[test]
    fn a_response_names_its_model_only_when_one_model_did_the_work() {
        let meta = |rows: serde_json::Value| -> agent_client_protocol::schema::v1::Meta {
            serde_json::from_value(serde_json::json!({"quota": {"model_usage": rows}})).unwrap()
        };
        let row = |model: &str, total: u64| serde_json::json!({"model": model, "token_count": {"totalTokens": total}});
        let one = meta(serde_json::json!([row("claude-opus-5-5", 4010)]));
        assert_eq!(
            reported_model(Some(&one)).as_deref(),
            Some("claude-opus-5-5")
        );
        // A model with nothing to report does not make the answer ambiguous.
        let idle = meta(serde_json::json!([
            row("claude-opus-5-5", 4010),
            row("claude-haiku-5-5", 0)
        ]));
        assert_eq!(
            reported_model(Some(&idle)).as_deref(),
            Some("claude-opus-5-5")
        );
        // A sub-agent on another model: which one the main loop used is unknown.
        let two = meta(serde_json::json!([
            row("claude-opus-5-5", 4010),
            row("claude-haiku-5-5", 2005)
        ]));
        assert_eq!(reported_model(Some(&two)), None);
        assert_eq!(
            reported_model(Some(&meta(serde_json::json!([])))),
            None
        );
        assert_eq!(reported_model(None), None);
    }

    fn usage(value: serde_json::Value) -> Usage {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_prompt_responses_usage_is_its_turns_whatever_the_package() {
        let agent = AgentType::Custom("some-agent");
        // Cache-exclusive, as claude-agent-acp reports it: kept as it is.
        let exclusive = usage(serde_json::json!({
            "inputTokens": 234, "outputTokens": 56, "cachedReadTokens": 1000, "totalTokens": 1290,
        }));
        assert_eq!(
            prompt_response_usage(agent, Some(&exclusive)),
            Some(exclusive.clone())
        );
        // Cache-inclusive: the cached tokens leave the input, the total stays.
        let inclusive = usage(serde_json::json!({
            "inputTokens": 1234, "outputTokens": 56, "cachedReadTokens": 1000, "totalTokens": 1290,
        }));
        assert_eq!(
            prompt_response_usage(agent, Some(&inclusive)),
            Some(exclusive)
        );
        assert_eq!(prompt_response_usage(agent, None), None);
    }

    #[test]
    fn agents_with_their_own_token_source_are_not_read_from_the_response() {
        let spent = usage(serde_json::json!({
            "inputTokens": 10, "outputTokens": 5, "totalTokens": 15,
        }));
        for agent in crate::models::agent::BUILTIN_AGENT_TYPES {
            assert_eq!(prompt_response_usage(*agent, Some(&spent)), None, "{agent:?}");
        }
    }

    #[test]
    fn a_running_total_is_no_turns_usage() {
        use crate::acp::custom_registry::{
            hydrate, hydrate_test_guard, CustomAgentDef, CustomAgentSpec, CustomDistributionKind,
            NpxSpec,
        };
        let _guard = hydrate_test_guard();
        let errors = hydrate(&[CustomAgentDef {
            registry_id: "my-copilot".to_string(),
            name: "my-copilot".to_string(),
            description: String::new(),
            version: String::new(),
            distribution_kind: CustomDistributionKind::Npx,
            spec: CustomAgentSpec {
                npx: Some(NpxSpec {
                    package: "@github/copilot@1.0.129".to_string(),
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
        }]);
        assert!(errors.is_empty(), "{errors:?}");
        // The second prompt of a process that spent as much on the first.
        let total = usage(serde_json::json!({
            "inputTokens": 20, "outputTokens": 10, "totalTokens": 30,
        }));
        let agent = AgentType::custom("my-copilot").unwrap();
        assert_eq!(prompt_response_usage(agent, Some(&total)), None);
        assert_eq!(process_total(agent, Some(&total)), Some(&total));
        // The built-in one's log has every call; another's is its turn's.
        for agent in [AgentType::Copilot, AgentType::Custom("some-agent")] {
            assert_eq!(process_total(agent, Some(&total)), None, "{agent:?}");
        }
        hydrate(&[]);
    }
}
