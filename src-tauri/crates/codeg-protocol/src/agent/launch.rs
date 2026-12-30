//! `ResolvedLaunch` (DESIGN §5): the single resolution of how an instance's
//! CLI runs. Sign-in, usage reads, the settings page, option probes and
//! session launch all consume the same value.
//!
//! **It never reaches a client.** The env values carry credentials, so the
//! type implements neither `Serialize` nor `Deserialize` (nothing can put it
//! on the wire or in the database by accident), and its `Debug` prints env
//! *names* only, so logging it doesn't leak them either.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use super::ids::CredentialBinding;
use super::instance::AgentInstanceId;

#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedLaunch {
    pub instance: AgentInstanceId,
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Variables set for the child on top of the inherited environment.
    pub env_set: BTreeMap<String, String>,
    /// Inherited variables removed from the child (an OAuth instance's
    /// credential and routing variables, `CLAUDE_SECURESTORAGE_CONFIG_DIR`, …).
    /// Removal runs before `env_set`.
    pub env_remove: Vec<String>,
    /// The effective directory of each of the kind's home variables
    /// (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `PI_CODING_AGENT_DIR`, …), whether
    /// or not `env_set` sets it: the default Claude instance leaves
    /// `CLAUDE_CONFIG_DIR` unset, and its entry here is still the directory
    /// the CLI uses. Paths are literal (the keychain entry name hashes them).
    pub home: BTreeMap<String, PathBuf>,
    pub credential_binding: CredentialBinding,
    /// The model provider the instance is bound to, when it is bound to one;
    /// startup checks the effective endpoint against it.
    pub provider_binding: Option<ProviderBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderBinding {
    pub provider: String,
    pub base_url: Option<String>,
}

impl fmt::Debug for ResolvedLaunch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedLaunch")
            .field("instance", &self.instance)
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env_set", &self.env_set.keys().collect::<Vec<_>>())
            .field("env_remove", &self.env_remove)
            .field("home", &self.home)
            .field("credential_binding", &self.credential_binding)
            .field("provider_binding", &self.provider_binding)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::agent::AgentType;

    #[test]
    fn debug_prints_env_names_not_values() {
        let launch = ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::Codex),
            program: PathBuf::from("/usr/local/bin/codex"),
            args: vec!["app-server".to_string()],
            env_set: BTreeMap::from([(
                "OPENAI_API_KEY".to_string(),
                "sk-secret-value".to_string(),
            )]),
            env_remove: vec!["CODEX_API_KEY".to_string()],
            home: BTreeMap::from([("CODEX_HOME".to_string(), PathBuf::from("/h/.codex"))]),
            credential_binding: CredentialBinding::new("codex:abc"),
            provider_binding: None,
        };
        let printed = format!("{launch:?}");
        assert!(printed.contains("OPENAI_API_KEY"));
        assert!(!printed.contains("sk-secret-value"));
    }
}
