//! Which limits a launch draws on: the agent's own subscription, the balance
//! of the model provider it runs on, or none codeg can read.
//!
//! The rule is to show a subscription only when the traffic is known to go
//! through the subscription login. Anything that may route it elsewhere — an
//! API key, a gateway, a non-default provider — makes the agent "not
//! applicable": showing nothing beats showing the wrong account.

use std::collections::{BTreeMap, HashMap};

use crate::acp::connection::AntigravityCachedAuth;
use crate::agents::resolver::{CLAUDE_KEY_VARS, CLAUDE_PROVIDER_SWITCH_VARS, CODEX_KEY_VARS};
use crate::models::agent::AgentType;

use super::model::{NotApplicable, UsageSource};
use super::sources;

/// What the agent process would see: codeg's own env, then the agent's
/// overrides on top, an empty override meaning "removed" (the spawn layer's
/// `env_remove` convention, `acp::agent_process`).
#[derive(Clone)]
pub struct EffectiveEnv {
    overrides: BTreeMap<String, String>,
    parent: HashMap<String, String>,
}

impl EffectiveEnv {
    pub fn new(overrides: BTreeMap<String, String>) -> Self {
        Self {
            overrides,
            parent: std::env::vars().collect(),
        }
    }

    #[cfg(test)]
    pub fn with_parent(
        overrides: BTreeMap<String, String>,
        parent: HashMap<String, String>,
    ) -> Self {
        Self { overrides, parent }
    }

    /// The value the child gets, untrimmed; `None` when unset or empty.
    pub fn get(&self, key: &str) -> Option<&str> {
        match self.overrides.get(key) {
            Some(value) if value.is_empty() => None,
            Some(value) => Some(value.as_str()),
            None => self
                .parent
                .get(key)
                .map(String::as_str)
                .filter(|value| !value.is_empty()),
        }
    }

    /// Like [`Self::get`], but an inherited empty value is reported as set —
    /// for the variables whose empty value means something to the agent.
    pub fn raw(&self, key: &str) -> Option<&str> {
        match self.overrides.get(key) {
            Some(value) if value.is_empty() => None,
            Some(value) => Some(value.as_str()),
            None => self.parent.get(key).map(String::as_str),
        }
    }

    pub fn non_blank(&self, key: &str) -> bool {
        self.get(key).is_some_and(|value| !value.trim().is_empty())
    }

    pub fn overrides(&self) -> &BTreeMap<String, String> {
        &self.overrides
    }
}

/// The model provider a launch runs on, its address the one the agent is
/// given (`acp::provider_binding`).
#[derive(Clone)]
pub struct BindingView {
    pub provider_id: i32,
    pub provider_name: String,
    pub base_url: String,
    /// The provider's own key, empty when it has none: never the placeholder
    /// the agent is given then.
    pub api_key: String,
}

/// What the subscription check needs from disk, read by the caller.
#[derive(Debug, Clone, Default)]
pub struct DiskFacts {
    /// `$CODEX_HOME/config.toml`, when there is one.
    pub codex_config_toml: Option<String>,
    /// Antigravity's cached auth method.
    pub antigravity_cache: Option<AntigravityCachedAuth>,
    /// The launch moves Antigravity's tree (`GEMINI_HOME` → `--gemini-dir`),
    /// which `agy usage` has no flag for.
    pub antigravity_relocated: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Ownership {
    Subscription(UsageSource),
    Provider(ProviderTarget),
    NotApplicable(NotApplicable),
}

#[derive(Clone, PartialEq)]
pub struct ProviderTarget {
    pub source: UsageSource,
    pub provider_id: i32,
    pub provider_name: String,
    /// The bound endpoint's host, which keys the card (one provider record may
    /// point its formats at different services).
    pub host: String,
    pub api_key: String,
}

// Hand-written so a key never reaches a log line or a panic message.
impl std::fmt::Debug for ProviderTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderTarget")
            .field("source", &self.source)
            .field("provider_id", &self.provider_id)
            .field("provider_name", &self.provider_name)
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

/// The provider whose balance endpoint serves `host`, if codeg knows one.
pub fn provider_source_for_host(host: &str) -> Option<UsageSource> {
    match host.to_ascii_lowercase().as_str() {
        "api.deepseek.com" => Some(UsageSource::DeepSeek),
        "open.bigmodel.cn" | "api.z.ai" => Some(UsageSource::Zhipu),
        "api.minimax.io" | "api.minimax.cn" | "api.minimaxi.com" => Some(UsageSource::MiniMax),
        "openrouter.ai" => Some(UsageSource::OpenRouter),
        _ => None,
    }
}

pub fn decide(
    agent: AgentType,
    env: &EffectiveEnv,
    binding: Option<&BindingView>,
    disk: &DiskFacts,
) -> Ownership {
    if let Some(binding) = binding {
        return provider_ownership(binding);
    }
    match agent {
        AgentType::ClaudeCode => claude_ownership(env),
        AgentType::Codex => codex_ownership(env, disk.codex_config_toml.as_deref()),
        AgentType::Antigravity if disk.antigravity_relocated => {
            Ownership::NotApplicable(NotApplicable::CustomHome {
                var: "GEMINI_HOME".to_string(),
            })
        }
        AgentType::Antigravity => antigravity_ownership(env, disk.antigravity_cache.as_ref()),
        // Phase 2 (§6.2): the env rules here; what needs the agent's own
        // files (Kimi's config, Gemini's settings, a login at all) is checked
        // where the location is read (`service::account_of`).
        AgentType::KimiCode => unless(sources::kimi::not_subscription(env), UsageSource::Kimi),
        AgentType::Grok => unless(sources::grok::not_subscription(env), UsageSource::Grok),
        AgentType::Cursor => unless(sources::cursor::not_subscription(env), UsageSource::Cursor),
        AgentType::Gemini => Ownership::Subscription(UsageSource::Gemini),
        AgentType::OpenCode => unless(
            sources::opencode::not_subscription(env),
            UsageSource::OpenCode,
        ),
        AgentType::Pi => unless(sources::pi::not_subscription(env), UsageSource::Pi),
        _ => Ownership::NotApplicable(NotApplicable::NoSource),
    }
}

fn unless(reason: Option<NotApplicable>, source: UsageSource) -> Ownership {
    match reason {
        Some(reason) => Ownership::NotApplicable(reason),
        None => Ownership::Subscription(source),
    }
}

fn provider_ownership(binding: &BindingView) -> Ownership {
    let name = binding.provider_name.clone();
    let Ok(url) = url::Url::parse(binding.base_url.trim()) else {
        return Ownership::NotApplicable(NotApplicable::ProviderWithoutBalance {
            provider_name: name,
        });
    };
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return Ownership::NotApplicable(NotApplicable::ProviderWithoutBalance {
            provider_name: name,
        });
    };
    let Some(source) = provider_source_for_host(&host) else {
        return Ownership::NotApplicable(NotApplicable::ProviderWithoutBalance {
            provider_name: name,
        });
    };
    if binding.api_key.trim().is_empty() {
        return Ownership::NotApplicable(NotApplicable::ProviderWithoutKey {
            provider_name: name,
        });
    }
    // The key goes only where it may (§10): a provider configured over plain
    // HTTP or on another port gets no request at all.
    if url.scheme() != "https" || url.port().is_some() {
        return Ownership::NotApplicable(NotApplicable::ProviderEndpointRefused {
            provider_name: name,
        });
    }
    Ownership::Provider(ProviderTarget {
        source,
        provider_id: binding.provider_id,
        provider_name: name,
        host,
        api_key: binding.api_key.clone(),
    })
}

fn switched_on(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        let value = value.trim();
        value == "1" || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes")
    })
}

fn api_key(var: &str) -> Ownership {
    Ownership::NotApplicable(NotApplicable::ApiKey {
        var: var.to_string(),
    })
}

/// paseo `claude-usage-source` `shouldSuppressLocalClaudeAuth`.
fn claude_ownership(env: &EffectiveEnv) -> Ownership {
    for &var in CLAUDE_KEY_VARS {
        if env.non_blank(var) {
            return api_key(var);
        }
    }
    if let Some(base) = env.get("ANTHROPIC_BASE_URL").map(str::trim) {
        let normalized = base.trim_end_matches('/').to_ascii_lowercase();
        if !normalized.is_empty() && normalized != "https://api.anthropic.com" {
            return api_key("ANTHROPIC_BASE_URL");
        }
    }
    for &var in CLAUDE_PROVIDER_SWITCH_VARS {
        if switched_on(env.get(var)) {
            return api_key(var);
        }
    }
    Ownership::Subscription(UsageSource::Claude)
}

/// paseo `codex-usage-source` 187-225 and t3code `CodexProvider.ts:132-137`;
/// the provider is chosen the way codex-acp chooses it at launch: env
/// `MODEL_PROVIDER`, then `CODEX_CONFIG`'s `model_provider`, then the
/// config file's. A lone `OPENAI_API_KEY` does not count (codex ignores it for
/// a ChatGPT login).
fn codex_ownership(env: &EffectiveEnv, config_toml: Option<&str>) -> Ownership {
    for &var in CODEX_KEY_VARS {
        if env.non_blank(var) {
            return api_key(var);
        }
    }
    let is_openai = |provider: &str| provider.trim().eq_ignore_ascii_case("openai");
    if let Some(provider) = env.get("MODEL_PROVIDER").filter(|v| !v.trim().is_empty()) {
        return if is_openai(provider) {
            codex_config_base_url(env, config_toml)
        } else {
            api_key("MODEL_PROVIDER")
        };
    }
    if let Some(raw) = env.get("CODEX_CONFIG").filter(|v| !v.trim().is_empty()) {
        match serde_json::from_str::<serde_json::Value>(raw) {
            Ok(config) => {
                if let Some(provider) = config.get("model_provider").and_then(|v| v.as_str()) {
                    return if is_openai(provider) {
                        codex_config_base_url(env, config_toml)
                    } else {
                        api_key("CODEX_CONFIG")
                    };
                }
            }
            // Unreadable: codex-acp would not get its provider from it either,
            // but we cannot tell what it does instead.
            Err(_) => return api_key("CODEX_CONFIG"),
        }
    }
    if let Some(toml) = config_toml {
        match toml.parse::<toml::Table>() {
            Ok(table) => {
                if let Some(provider) = table.get("model_provider").and_then(|v| v.as_str()) {
                    if !is_openai(provider) {
                        return api_key("config.toml");
                    }
                }
            }
            Err(_) => return api_key("config.toml"),
        }
    }
    codex_config_base_url(env, config_toml)
}

/// The openai provider pointed elsewhere by `openai_base_url`.
fn codex_config_base_url(env: &EffectiveEnv, config_toml: Option<&str>) -> Ownership {
    let codex_config = env
        .get("CODEX_CONFIG")
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
    let table = config_toml.and_then(|toml| toml.parse::<toml::Table>().ok());
    // `openai_base_url` moves the model traffic; `chatgpt_base_url` moves the
    // ChatGPT backend the app-server sends the login's token to when it reads
    // the limits — another destination than the plan allows (§10).
    for key in ["openai_base_url", "chatgpt_base_url"] {
        let in_codex_config = codex_config
            .as_ref()
            .and_then(|config| config.get(key))
            .and_then(|v| v.as_str())
            .is_some_and(|v| !v.trim().is_empty());
        let in_toml = table
            .as_ref()
            .and_then(|table| table.get(key))
            .and_then(|v| v.as_str())
            .is_some_and(|v| !v.trim().is_empty());
        if in_codex_config || in_toml {
            return api_key(key);
        }
    }
    Ownership::Subscription(UsageSource::Codex)
}

/// Judged the way the launch handshake judges it (`connection.rs`,
/// `antigravity_handshake_auth_method_for_env`): `AGY_AUTH_METHOD` only from
/// the agent's own overrides, else the CLI's cached method. Only a Google
/// sign-in has a quota to read; a cache file that is there but unreadable is
/// not taken for one.
fn antigravity_ownership(env: &EffectiveEnv, cache: Option<&AntigravityCachedAuth>) -> Ownership {
    let overrides = env.overrides();
    if overrides
        .get("AGY_LLM_GATEWAY_URL")
        .is_some_and(|url| !url.trim().is_empty())
    {
        return api_key("AGY_LLM_GATEWAY_URL");
    }
    // `oauth-business` (Gemini Enterprise until agy 1.5.29 made it a plan of
    // the one Google sign-in) and `terminal-login` are Google sign-in: the CLI
    // reads either, cached, as `oauth-personal`, and the launch reads a saved
    // `oauth-business` the same way.
    let from_method = |method: &str| match method.trim() {
        "oauth-personal" | "oauth-business" | "terminal-login" => {
            Ownership::Subscription(UsageSource::Antigravity)
        }
        "gemini-api-key" => api_key("GEMINI_API_KEY"),
        "agent-platform" | "vertex-ai" => api_key("GOOGLE_API_KEY"),
        _ => Ownership::NotApplicable(NotApplicable::UnknownAuth),
    };
    if let Some(method) = overrides
        .get("AGY_AUTH_METHOD")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        return from_method(method);
    }
    match cache {
        Some(AntigravityCachedAuth::Missing) => Ownership::Subscription(UsageSource::Antigravity),
        Some(AntigravityCachedAuth::Method(method)) if method.trim().is_empty() => {
            Ownership::Subscription(UsageSource::Antigravity)
        }
        Some(AntigravityCachedAuth::Method(method)) => from_method(method),
        Some(AntigravityCachedAuth::Unreadable) | None => {
            Ownership::NotApplicable(NotApplicable::UnknownAuth)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(overrides: &[(&str, &str)], parent: &[(&str, &str)]) -> EffectiveEnv {
        EffectiveEnv::with_parent(
            overrides
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            parent
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    fn sub(agent: AgentType, env: &EffectiveEnv, disk: &DiskFacts) -> Ownership {
        decide(agent, env, None, disk)
    }

    #[test]
    fn claude_is_a_subscription_only_without_keys_or_gateways() {
        let disk = DiskFacts::default();
        assert_eq!(
            sub(AgentType::ClaudeCode, &env(&[], &[]), &disk),
            Ownership::Subscription(UsageSource::Claude)
        );
        for (key, value) in [
            ("ANTHROPIC_API_KEY", "sk-ant"),
            ("ANTHROPIC_AUTH_TOKEN", "t"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "t"),
            ("ANTHROPIC_BASE_URL", "https://gw.example/anthropic"),
            ("CLAUDE_CODE_USE_BEDROCK", "1"),
            ("CLAUDE_CODE_USE_VERTEX", "true"),
            ("CLAUDE_CODE_USE_FOUNDRY", "yes"),
        ] {
            assert_eq!(
                sub(AgentType::ClaudeCode, &env(&[], &[(key, value)]), &disk),
                api_key(key),
                "{key}"
            );
        }
        // The official URL, with a trailing slash, is still the subscription.
        assert_eq!(
            sub(
                AgentType::ClaudeCode,
                &env(&[("ANTHROPIC_BASE_URL", "https://api.anthropic.com/")], &[]),
                &disk
            ),
            Ownership::Subscription(UsageSource::Claude)
        );
        // An override that removes an inherited key restores the subscription.
        assert_eq!(
            sub(
                AgentType::ClaudeCode,
                &env(&[("ANTHROPIC_API_KEY", "")], &[("ANTHROPIC_API_KEY", "sk")]),
                &disk
            ),
            Ownership::Subscription(UsageSource::Claude)
        );
    }

    #[test]
    fn codex_follows_the_provider_codex_acp_would_pick() {
        let none = DiskFacts::default();
        assert_eq!(
            sub(AgentType::Codex, &env(&[], &[]), &none),
            Ownership::Subscription(UsageSource::Codex)
        );
        // A lone OPENAI_API_KEY does not reroute a ChatGPT login.
        assert_eq!(
            sub(
                AgentType::Codex,
                &env(&[], &[("OPENAI_API_KEY", "sk")]),
                &none
            ),
            Ownership::Subscription(UsageSource::Codex)
        );
        for key in ["CODEX_API_KEY", "CODEX_ACCESS_TOKEN", "OPENAI_BASE_URL"] {
            assert_eq!(
                sub(AgentType::Codex, &env(&[(key, "x")], &[]), &none),
                api_key(key)
            );
        }
        assert_eq!(
            sub(
                AgentType::Codex,
                &env(&[("MODEL_PROVIDER", "azure")], &[]),
                &none
            ),
            api_key("MODEL_PROVIDER")
        );
        assert_eq!(
            sub(
                AgentType::Codex,
                &env(&[("CODEX_CONFIG", r#"{"model_provider":"ollama"}"#)], &[]),
                &none
            ),
            api_key("CODEX_CONFIG")
        );
        let toml = |text: &str| DiskFacts {
            codex_config_toml: Some(text.to_string()),
            ..DiskFacts::default()
        };
        assert_eq!(
            sub(
                AgentType::Codex,
                &env(&[], &[]),
                &toml("model_provider = \"gw\"\n")
            ),
            api_key("config.toml")
        );
        assert_eq!(
            sub(
                AgentType::Codex,
                &env(&[], &[]),
                &toml("model_provider = \"openai\"\nopenai_base_url = \"https://gw\"\n")
            ),
            api_key("openai_base_url")
        );
        assert_eq!(
            sub(
                AgentType::Codex,
                &env(&[], &[]),
                &toml("chatgpt_base_url = \"http://127.0.0.1:9/backend-api\"\n")
            ),
            api_key("chatgpt_base_url")
        );
        assert_eq!(
            sub(
                AgentType::Codex,
                &env(
                    &[("CODEX_CONFIG", r#"{"chatgpt_base_url":"https://x"}"#)],
                    &[]
                ),
                &none
            ),
            api_key("chatgpt_base_url")
        );
        // The env's provider wins over the file's.
        assert_eq!(
            sub(
                AgentType::Codex,
                &env(&[("MODEL_PROVIDER", "openai")], &[]),
                &toml("model_provider = \"gw\"\n")
            ),
            Ownership::Subscription(UsageSource::Codex)
        );
    }

    #[test]
    fn antigravity_reads_only_a_google_sign_in() {
        let cache = |state: AntigravityCachedAuth| DiskFacts {
            antigravity_cache: Some(state),
            ..DiskFacts::default()
        };
        let sub_ag = |e: &EffectiveEnv, d: &DiskFacts| sub(AgentType::Antigravity, e, d);
        assert_eq!(
            sub_ag(&env(&[], &[]), &cache(AntigravityCachedAuth::Missing)),
            Ownership::Subscription(UsageSource::Antigravity)
        );
        for google in ["oauth-business", "terminal-login"] {
            assert_eq!(
                sub_ag(&env(&[], &[]), &cache(AntigravityCachedAuth::Method(google.into()))),
                Ownership::Subscription(UsageSource::Antigravity),
                "{google}"
            );
        }
        assert_eq!(
            sub_ag(&env(&[], &[]), &cache(AntigravityCachedAuth::Unreadable)),
            Ownership::NotApplicable(NotApplicable::UnknownAuth)
        );
        assert_eq!(
            sub_ag(
                &env(&[], &[]),
                &cache(AntigravityCachedAuth::Method("gemini-api-key".into()))
            ),
            api_key("GEMINI_API_KEY")
        );
        // The panel's choice wins over the cache, and only the agent's own
        // override counts — not codeg's inherited env.
        assert_eq!(
            sub_ag(
                &env(&[("AGY_AUTH_METHOD", "oauth-personal")], &[]),
                &cache(AntigravityCachedAuth::Method("gemini-api-key".into()))
            ),
            Ownership::Subscription(UsageSource::Antigravity)
        );
        assert_eq!(
            sub_ag(
                &env(&[], &[("AGY_AUTH_METHOD", "gemini-api-key")]),
                &cache(AntigravityCachedAuth::Missing)
            ),
            Ownership::Subscription(UsageSource::Antigravity)
        );
        assert_eq!(
            sub_ag(
                &env(&[("AGY_LLM_GATEWAY_URL", "https://gw")], &[]),
                &cache(AntigravityCachedAuth::Missing)
            ),
            api_key("AGY_LLM_GATEWAY_URL")
        );
        // `agy usage` cannot be pointed at a moved tree.
        assert_eq!(
            sub_ag(
                &env(&[], &[]),
                &DiskFacts {
                    antigravity_cache: Some(AntigravityCachedAuth::Missing),
                    antigravity_relocated: true,
                    ..DiskFacts::default()
                }
            ),
            Ownership::NotApplicable(NotApplicable::CustomHome {
                var: "GEMINI_HOME".into()
            })
        );
    }

    #[test]
    fn a_binding_decides_by_its_endpoint() {
        let binding = |url: &str, key: &str| BindingView {
            provider_id: 3,
            provider_name: "P".into(),
            base_url: url.into(),
            api_key: key.into(),
        };
        let decide_with = |b: &BindingView| {
            decide(
                AgentType::ClaudeCode,
                &env(&[], &[]),
                Some(b),
                &DiskFacts::default(),
            )
        };
        match decide_with(&binding("https://open.bigmodel.cn/api/anthropic", "k")) {
            Ownership::Provider(target) => {
                assert_eq!(target.source, UsageSource::Zhipu);
                assert_eq!(target.host, "open.bigmodel.cn");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            decide_with(&binding("https://open.bigmodel.cn/api/anthropic", " ")),
            Ownership::NotApplicable(NotApplicable::ProviderWithoutKey {
                provider_name: "P".into()
            })
        );
        assert_eq!(
            decide_with(&binding("http://open.bigmodel.cn/api/anthropic", "k")),
            Ownership::NotApplicable(NotApplicable::ProviderEndpointRefused {
                provider_name: "P".into()
            })
        );
        // One with no balance to read has none, key or no key.
        for key in ["k", ""] {
            assert_eq!(
                decide_with(&binding("https://dashscope.aliyuncs.com/x", key)),
                Ownership::NotApplicable(NotApplicable::ProviderWithoutBalance {
                    provider_name: "P".into()
                })
            );
        }
    }

    #[test]
    fn phase_two_agents_take_their_own_env_rules() {
        let disk = DiskFacts::default();
        for (agent, source) in [
            (AgentType::KimiCode, UsageSource::Kimi),
            (AgentType::Gemini, UsageSource::Gemini),
            (AgentType::OpenCode, UsageSource::OpenCode),
            (AgentType::Pi, UsageSource::Pi),
        ] {
            assert_eq!(
                sub(agent, &env(&[], &[]), &disk),
                Ownership::Subscription(source)
            );
        }
        assert_eq!(
            sub(
                AgentType::KimiCode,
                &env(&[("KIMI_MODEL_NAME", "kimi-k2")], &[]),
                &disk
            ),
            Ownership::NotApplicable(NotApplicable::ApiKey {
                var: "KIMI_MODEL_NAME".into()
            })
        );
        // A bound provider wins over the agent's own login.
        let deepseek = BindingView {
            provider_id: 3,
            provider_name: "P".into(),
            base_url: "https://api.deepseek.com".into(),
            api_key: "k".into(),
        };
        assert!(matches!(
            decide(AgentType::Pi, &env(&[], &[]), Some(&deepseek), &disk),
            Ownership::Provider(ProviderTarget {
                source: UsageSource::DeepSeek,
                ..
            })
        ));
    }

    #[test]
    fn agents_without_a_source_are_not_applicable() {
        assert_eq!(
            sub(AgentType::Qoder, &env(&[], &[]), &DiskFacts::default()),
            Ownership::NotApplicable(NotApplicable::NoSource)
        );
    }
}
