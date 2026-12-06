use serde::{Deserialize, Serialize};

/// The wire format a model provider's endpoint speaks. A provider holds one
/// base URL per format it serves; an agent binds to one of the formats it can
/// talk (see `acp::provider_binding`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderProtocol {
    /// Anthropic Messages (`POST {base}/v1/messages`).
    AnthropicMessages,
    /// OpenAI Chat Completions (`POST {base}/chat/completions`).
    OpenaiChat,
    /// OpenAI Responses (`POST {base}/responses`).
    OpenaiResponses,
    /// Gemini generateContent (`POST {base}/v1beta/models/{m}:generateContent`).
    Gemini,
}

impl ProviderProtocol {
    pub const ALL: [ProviderProtocol; 4] = [
        ProviderProtocol::AnthropicMessages,
        ProviderProtocol::OpenaiChat,
        ProviderProtocol::OpenaiResponses,
        ProviderProtocol::Gemini,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ProviderProtocol::AnthropicMessages => "anthropic_messages",
            ProviderProtocol::OpenaiChat => "openai_chat",
            ProviderProtocol::OpenaiResponses => "openai_responses",
            ProviderProtocol::Gemini => "gemini",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == raw.trim())
    }

    /// How this format lists its models.
    pub fn models_protocol(self) -> crate::acp::provider_models::ModelsProtocol {
        use crate::acp::provider_models::ModelsProtocol;
        match self {
            ProviderProtocol::AnthropicMessages => ModelsProtocol::Anthropic,
            ProviderProtocol::OpenaiChat | ProviderProtocol::OpenaiResponses => {
                ModelsProtocol::Openai
            }
            ProviderProtocol::Gemini => ModelsProtocol::Gemini,
        }
    }
}

impl std::fmt::Display for ProviderProtocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One format a provider serves, at its base URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderEndpoint {
    pub protocol: ProviderProtocol,
    pub base_url: String,
}

/// A model the provider serves — a suggestion for the agents bound to it, not
/// something codeg sends anywhere by itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelEntry {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
}

/// An agent bound to a provider, for the list page's "used by".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderBoundAgent {
    pub agent_type: crate::models::agent::AgentType,
    pub protocol: Option<ProviderProtocol>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelProviderInfo {
    pub id: i32,
    pub name: String,
    pub api_key: String,
    pub api_key_masked: String,
    pub endpoints: Vec<ProviderEndpoint>,
    pub models: Vec<ProviderModelEntry>,
    pub preset_id: Option<String>,
    pub bound_agents: Vec<ProviderBoundAgent>,
    pub created_at: String,
    pub updated_at: String,
}

fn mask_api_key(key: &str) -> String {
    // Operate on Unicode scalar values, not bytes: an API key may contain a
    // multibyte character (e.g. a full-width char typed with a CJK IME), and
    // byte-slicing `&key[..4]` would panic on a non-char-boundary. Such a panic
    // in `From` propagates out of every `list_model_providers` call once the
    // row is persisted, permanently breaking the provider list.
    let chars: Vec<char> = key.chars().collect();
    let len = chars.len();
    if len <= 8 {
        "\u{2022}".repeat(len)
    } else {
        let prefix: String = chars[..4].iter().collect();
        let suffix: String = chars[len - 4..].iter().collect();
        format!("{}{}{}", prefix, "\u{2022}".repeat(len.min(20) - 8), suffix)
    }
}

/// The endpoints stored on a row. A value that does not parse reads as none,
/// rather than failing every list call.
pub fn parse_endpoints(raw: &str) -> Vec<ProviderEndpoint> {
    serde_json::from_str(raw).unwrap_or_default()
}

pub fn parse_models(raw: Option<&str>) -> Vec<ProviderModelEntry> {
    raw.and_then(|r| serde_json::from_str(r).ok())
        .unwrap_or_default()
}

/// The base URL a provider row serves `protocol` at.
pub fn endpoint_url(
    row: &crate::db::entities::model_provider::Model,
    protocol: ProviderProtocol,
) -> Option<String> {
    parse_endpoints(&row.endpoints_json)
        .into_iter()
        .find(|e| e.protocol == protocol)
        .map(|e| e.base_url)
}

impl ModelProviderInfo {
    pub fn from_row(
        m: crate::db::entities::model_provider::Model,
        bound_agents: Vec<ProviderBoundAgent>,
    ) -> Self {
        Self {
            id: m.id,
            name: m.name,
            api_key_masked: mask_api_key(&m.api_key),
            api_key: m.api_key,
            endpoints: parse_endpoints(&m.endpoints_json),
            models: parse_models(m.models_json.as_deref()),
            preset_id: m.preset_id,
            bound_agents,
            created_at: m.created_at.to_rfc3339(),
            updated_at: m.updated_at.to_rfc3339(),
        }
    }
}

/// Reading a provider row written before providers were keyed by protocol,
/// when each one belonged to a single agent type and kept that agent's model
/// settings. Config sync still has to read snapshots taken before the
/// migration that converted the rows; that migration keeps a frozen copy of
/// this (`codeg_db_schema::db::migration::frozen::legacy`), and
/// `db::frozen_migration_tests` checks the two agree.
pub mod legacy {
    use super::{ProviderEndpoint, ProviderModelEntry, ProviderProtocol};

    /// The agent type a legacy row was for: `agent_type`, else the first of
    /// `agent_types_json` (rows from before the single-type migration).
    pub fn agent_type(agent_type: &str, agent_types_json: Option<&str>) -> String {
        if !agent_type.trim().is_empty() {
            return agent_type.trim().to_string();
        }
        agent_types_json
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .and_then(|list| list.into_iter().next())
            .unwrap_or_default()
    }

    /// The format the agent a legacy row was for spoke to it. Only Claude
    /// Code, Codex and Gemini could have a provider.
    pub fn protocol(agent_type: &str) -> Option<ProviderProtocol> {
        match agent_type {
            "claude_code" => Some(ProviderProtocol::AnthropicMessages),
            "codex" => Some(ProviderProtocol::OpenaiResponses),
            "gemini" => Some(ProviderProtocol::Gemini),
            _ => None,
        }
    }

    pub fn endpoints(agent_type: &str, api_url: &str) -> Vec<ProviderEndpoint> {
        match protocol(agent_type) {
            Some(protocol) if !api_url.trim().is_empty() => vec![ProviderEndpoint {
                protocol,
                base_url: api_url.trim().to_string(),
            }],
            _ => Vec::new(),
        }
    }

    /// The model ids a legacy row's agent-specific model value names, each
    /// once, in order: Claude's slots and picker ids, Codex's custom slugs and
    /// picked list ids, Gemini's model.
    pub fn model_ids(agent_type: &str, model: Option<&str>) -> Vec<ProviderModelEntry> {
        let Some(raw) = model.map(str::trim).filter(|s| !s.is_empty()) else {
            return Vec::new();
        };
        let mut ids: Vec<String> = Vec::new();
        match agent_type {
            "claude_code" => {
                if let Ok(serde_json::Value::Object(obj)) = serde_json::from_str(raw) {
                    for key in [
                        "main",
                        "reasoning",
                        "haiku",
                        "sonnet",
                        "opus",
                        "fable",
                        "customOption",
                    ] {
                        if let Some(id) = obj.get(key).and_then(|v| v.as_str()) {
                            ids.push(id.to_string());
                        }
                    }
                    if let Some(list) = obj.get("pickerModels").and_then(|v| v.as_array()) {
                        ids.extend(list.iter().filter_map(|v| v.as_str()).map(str::to_string));
                    }
                }
            }
            "codex" => {
                let config = crate::acp::codex_model_catalog::parse_model_config(Some(raw));
                ids.extend(config.customs.iter().map(|c| c.slug.clone()));
                if let Some(catalog) = &config.catalog {
                    ids.extend(catalog.selected.iter().cloned());
                }
                if let Some(default) = &config.default {
                    ids.push(default.clone());
                }
            }
            _ => ids.push(raw.to_string()),
        }
        let mut seen = std::collections::HashSet::new();
        ids.into_iter()
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty() && seen.insert(id.clone()))
            .map(|id| ProviderModelEntry {
                id,
                name: None,
                context_window: None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_short_ascii_key() {
        assert_eq!(mask_api_key("abc123"), "\u{2022}".repeat(6));
    }

    #[test]
    fn masks_long_ascii_key_keeping_edges() {
        assert_eq!(mask_api_key("sk-test-1234567890"), "sk-t\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}7890");
    }

    #[test]
    fn does_not_panic_on_multibyte_key() {
        // Byte index 4 falls inside '密' (bytes 3..6); a byte slice would panic.
        let masked = mask_api_key("sk-密钥abcd1234");
        assert!(masked.starts_with("sk-密"));
        assert!(masked.ends_with("1234"));
    }

    #[test]
    fn masks_short_multibyte_key_without_panic() {
        assert_eq!(mask_api_key("密钥abc"), "\u{2022}".repeat(5));
    }

    #[test]
    fn protocols_round_trip_their_wire_names() {
        for protocol in ProviderProtocol::ALL {
            let json = serde_json::to_string(&protocol).unwrap();
            assert_eq!(json, format!("\"{}\"", protocol.as_str()));
            assert_eq!(ProviderProtocol::parse(protocol.as_str()), Some(protocol));
        }
        assert_eq!(ProviderProtocol::parse("openai"), None);
    }

    #[test]
    fn a_legacy_row_reads_as_the_endpoint_its_agent_spoke() {
        assert_eq!(
            legacy::endpoints("claude_code", " https://gw/anthropic "),
            vec![ProviderEndpoint {
                protocol: ProviderProtocol::AnthropicMessages,
                base_url: "https://gw/anthropic".to_string(),
            }]
        );
        assert_eq!(
            legacy::endpoints("codex", "https://gw/v1")[0].protocol,
            ProviderProtocol::OpenaiResponses
        );
        assert_eq!(
            legacy::endpoints("gemini", "https://g")[0].protocol,
            ProviderProtocol::Gemini
        );
        assert!(legacy::endpoints("cline", "https://x").is_empty());
        assert!(legacy::endpoints("codex", "  ").is_empty());
        assert_eq!(
            legacy::agent_type("", Some(r#"["codex","gemini"]"#)),
            "codex"
        );
        assert_eq!(legacy::agent_type("gemini", Some(r#"["codex"]"#)), "gemini");
        assert_eq!(legacy::agent_type("", None), "");
    }

    #[test]
    fn a_legacy_rows_model_ids_come_from_its_agents_model_value() {
        let ids = |agent: &str, raw: &str| -> Vec<String> {
            legacy::model_ids(agent, Some(raw))
                .into_iter()
                .map(|m| m.id)
                .collect()
        };
        assert_eq!(
            ids(
                "claude_code",
                r#"{"main":"glm-5.2","haiku":"glm-5.2-air","opus":"glm-5.2","pickerModels":["kimi-k3"]}"#
            ),
            vec!["glm-5.2", "glm-5.2-air", "kimi-k3"]
        );
        assert_eq!(
            ids(
                "codex",
                r#"{"customs":[{"slug":"gw/opus","base":"gpt-5.4"}],"catalog":{"selected":["glm-5.2"]},"default":"gw/opus"}"#
            ),
            vec!["gw/opus", "glm-5.2"]
        );
        assert_eq!(ids("codex", "gpt-5.5"), vec!["gpt-5.5"]);
        assert_eq!(ids("gemini", " gemini-3-pro "), vec!["gemini-3-pro"]);
        assert!(legacy::model_ids("claude_code", Some("not json")).is_empty());
        assert!(legacy::model_ids("gemini", None).is_empty());
    }
}
