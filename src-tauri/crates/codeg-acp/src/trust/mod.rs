//! Workspace trust per agent (DESIGN §6): the registry of native trust stores
//! (task B9b). Codeg keeps no trust list of its own; each store asks what its
//! CLI would ask and reads and writes the CLI's own file:
//!
//! - Claude Code: [`claude`] (`.claude.json`, `settings.local.json`);
//! - Codex: [`codex`] (`config.toml`, written by its app-server);
//! - Pi: `drivers::pi::trust` (`trust.json`).
//!
//! The other kinds have none ([`store_for`] is `None`): they ask inside a
//! session, or not at all.
//!
//! ConnectionShell gets a store through `driver::registry::trust_store_for`,
//! which answers with [`store_for`] once startup calls [`install`]. The
//! settings page's commands (`commands::agent_trust`) take [`stores`], which
//! works without it.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use codeg_protocol::models::agent::AgentType;

use crate::driver::registry::install_trust_stores;
use crate::driver::TrustStore;
use crate::drivers::codex::pool::{CodexPool, PoolConfig, PoolMode};

pub mod claude;
pub mod codex;

use claude::{ClaudeTrustHost, ClaudeTrustStore, CliVersionLookup, CHAT_SESSIONS_DIR};
use codex::CodexTrustStore;

/// The native trust store of each kind that has one.
pub struct TrustStores {
    claude: Arc<dyn TrustStore>,
    codex: Arc<dyn TrustStore>,
    pi: Arc<dyn TrustStore>,
}

impl TrustStores {
    /// The stores over the real CLIs. `claude_version` is the version of the
    /// Claude Code a launch runs (some of its cards depend on it), `codex_pool`
    /// the pool the Codex driver takes its app-servers from.
    pub fn new(data_dir: &Path, claude_version: CliVersionLookup, codex_pool: CodexPool) -> Self {
        let claude = ClaudeTrustHost::from_process(data_dir, claude_version);
        Self {
            claude: Arc::new(ClaudeTrustStore::new(claude)),
            codex: Arc::new(
                CodexTrustStore::new(codex_pool)
                    .with_chat_sessions_dir(data_dir.join(CHAT_SESSIONS_DIR)),
            ),
            pi: crate::drivers::pi::trust::trust_store(),
        }
    }

    /// The same stores with Codex's replaced.
    #[cfg(test)]
    pub(crate) fn with_codex(mut self, codex: CodexTrustStore) -> Self {
        self.codex = Arc::new(codex);
        self
    }

    /// The store of `kind`; `None` for a kind without native trust.
    pub fn store_for(&self, kind: AgentType) -> Option<Arc<dyn TrustStore>> {
        match kind {
            AgentType::ClaudeCode => Some(self.claude.clone()),
            AgentType::Codex => Some(self.codex.clone()),
            AgentType::Pi => Some(self.pi.clone()),
            _ => None,
        }
    }
}

static STORES: OnceLock<TrustStores> = OnceLock::new();

/// Use `stores` for the whole process, and answer ConnectionShell's lookup
/// from them. Startup calls it once, before anything asks for a store.
/// `false` when stores were in use already: those stay.
pub fn install(stores: TrustStores) -> bool {
    let first = STORES.set(stores).is_ok();
    install_trust_stores(store_for);
    first
}

/// The process's stores. When none were installed, ones that list and revoke
/// like the installed ones: the Claude version, which only its cards need, is
/// unknown, and Codex gets an app-server of its own per call, closed after it.
pub fn stores(data_dir: &Path) -> &'static TrustStores {
    STORES.get_or_init(|| {
        let pool = CodexPool::new(PoolConfig {
            mode: PoolMode::PerConnection,
            ..PoolConfig::default()
        });
        TrustStores::new(data_dir, Arc::new(|_| None), pool)
    })
}

/// The native trust store of `kind`: `None` for a kind without one, and for
/// every kind until the process has its stores ([`install`]).
pub fn store_for(kind: AgentType) -> Option<Arc<dyn TrustStore>> {
    STORES.get()?.store_for(kind)
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{ApprovalSubject, RequestAnswer};
    use codeg_protocol::models::agent::BUILTIN_AGENT_TYPES;

    use super::*;
    use crate::driver::TrustAnswer;

    #[test]
    fn only_the_native_kinds_have_a_trust_store() {
        let data = tempfile::tempdir().unwrap();
        let stores = TrustStores::new(
            data.path(),
            Arc::new(|_| None),
            CodexPool::new(PoolConfig::default()),
        );
        let with_store: Vec<AgentType> = BUILTIN_AGENT_TYPES
            .iter()
            .copied()
            .filter(|kind| stores.store_for(*kind).is_some())
            .collect();
        assert_eq!(
            with_store,
            [AgentType::ClaudeCode, AgentType::Codex, AgentType::Pi]
        );
        assert!(stores.store_for(AgentType::Custom("my-agent")).is_none());
    }

    /// The other two run on without the folder's own config.
    #[test]
    fn only_claude_s_refusal_ends_the_start() {
        let data = tempfile::tempdir().unwrap();
        let stores = TrustStores::new(
            data.path(),
            Arc::new(|_| None),
            CodexPool::new(PoolConfig::default()),
        );
        let ends = |kind: AgentType, subject: ApprovalSubject, option: &str| {
            let answer = RequestAnswer::Option {
                option_id: option.to_owned(),
                feedback: None,
            };
            let store = stores.store_for(kind).unwrap();
            store.ends_start(&TrustAnswer { subject, answer })
        };
        let folder = ApprovalSubject::WorkspaceTrust;
        assert!(ends(AgentType::ClaudeCode, folder, claude::OPTION_NO));
        assert!(!ends(AgentType::ClaudeCode, folder, claude::OPTION_YES));
        for later in [ApprovalSubject::McpServers, ApprovalSubject::ExternalImports] {
            assert!(!ends(AgentType::ClaudeCode, later, claude::OPTION_NO));
        }
        assert!(!ends(AgentType::Codex, folder, crate::drivers::codex::trust::UNTRUSTED));
        assert!(!ends(AgentType::Pi, folder, crate::drivers::pi::trust::DENY));
    }
}
