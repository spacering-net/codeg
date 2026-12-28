//! claude driver: `trust` (task D9).
//!
//! What a session's launch does with the folder's trust questions (DESIGN
//! §6, §16.2). The cards and the answers' native files are
//! [`ClaudeTrustStore`]'s: ConnectionShell shows its `pending_card` and hands
//! each answer to `record` before the session opens, so the driver only has
//! to keep the CLI from starting what nobody approved. A stream-json CLI
//! starts every `.mcp.json` server it finds without asking; the ones not
//! approved are named in the launch's `--settings` file
//! (`disabledMcpjsonServers`).
//!
//! An unattended run asks nothing: an undecided folder runs as `claude -p`
//! does natively, undecided servers stay disabled, and nothing is written,
//! so the next attended session is asked.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use codeg_protocol::agent::ResolvedLaunch;

use crate::driver::{DriverError, TrustDecision};
use crate::trust::claude::{ClaudeTrustHost, ClaudeTrustStore};

/// The trust store over the real CLI's files. The version only decides which
/// cards are shown, which this driver never asks for.
pub fn process_store(data_dir: &Path) -> ClaudeTrustStore {
    ClaudeTrustStore::new(ClaudeTrustHost::from_process(data_dir, Arc::new(|_| None)))
}

/// The folder's `.mcp.json` servers a session in `cwd` starts without: each
/// one neither the user's settings nor an answer of this session approve.
pub async fn servers_to_disable(
    store: &ClaudeTrustStore,
    launch: &ResolvedLaunch,
    cwd: &Path,
    decision: &TrustDecision,
) -> Result<Vec<String>, DriverError> {
    let answered = match decision {
        TrustDecision::Answered(answers) => answers.as_slice(),
        // What is on disk decides; an undecided server is not approved.
        TrustDecision::NotAsked | TrustDecision::Unattended => &[],
    };
    store
        .mcpjson_servers_to_disable(launch, &from_process_dir(cwd), answered)
        .await
}

/// `cwd` as the process would resolve it: a relative one is taken from
/// Codeg's own folder.
fn from_process_dir(cwd: &Path) -> PathBuf {
    std::path::absolute(cwd).unwrap_or_else(|_| cwd.to_path_buf())
}

/// A store over fixture folders under `root` (its home is `root/home`):
/// nothing outside is read.
#[cfg(any(test, feature = "test-utils"))]
pub fn fixture_store(root: &Path) -> ClaudeTrustStore {
    ClaudeTrustStore::new(ClaudeTrustHost {
        home_dir: Some(root.join("home")),
        inherited_env: Default::default(),
        chat_sessions_dir: Some(root.join("data").join("chat-sessions")),
        managed_settings_file: None,
        answer_folders_file: Some(root.join("data").join("answer-folders.json")),
        scan_boundary: Some(root.to_path_buf()),
        owner_check: Some(Arc::new(|path: &Path| {
            std::fs::symlink_metadata(path).map(|_| true)
        })),
        cli_version: Arc::new(|_| None),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use codeg_protocol::agent::{
        AgentInstanceId, ApprovalSubject, CredentialBinding, RequestAnswer,
    };
    use codeg_protocol::models::agent::AgentType;

    use super::*;
    use crate::driver::TrustAnswer;
    use crate::drivers::claude::launch::CONFIG_DIR_VAR;
    use crate::trust::claude::OPTION_YES;

    fn launch(config_dir: PathBuf) -> ResolvedLaunch {
        ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::ClaudeCode),
            program: PathBuf::from("claude-fixture"),
            args: Vec::new(),
            env_set: BTreeMap::new(),
            env_remove: Vec::new(),
            home: BTreeMap::from([(CONFIG_DIR_VAR.to_string(), config_dir)]),
            credential_binding: CredentialBinding::new("claude_code:fixture"),
            provider_binding: None,
        }
    }

    #[tokio::test]
    async fn only_an_answered_server_starts() {
        let dirs = tempfile::tempdir().unwrap();
        let folder = dirs.path().join("project");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(".mcp.json"), r#"{"mcpServers":{"team-db":{}}}"#).unwrap();
        let store = fixture_store(dirs.path());
        let launch = launch(dirs.path().join("config"));

        // Never asked, or nobody there to ask: nothing is approved silently.
        for undecided in [TrustDecision::NotAsked, TrustDecision::Unattended] {
            assert_eq!(
                servers_to_disable(&store, &launch, &folder, &undecided)
                    .await
                    .unwrap(),
                ["team-db"],
                "{undecided:?}"
            );
        }
        let yes = TrustDecision::Answered(vec![TrustAnswer {
            subject: ApprovalSubject::McpServers,
            answer: RequestAnswer::Option {
                option_id: OPTION_YES.to_string(),
                feedback: None,
            },
        }]);
        assert!(servers_to_disable(&store, &launch, &folder, &yes)
            .await
            .unwrap()
            .is_empty());
        // Nothing was written on the way.
        assert!(!folder.join(".claude").exists());
        assert!(!dirs.path().join("home").exists());
    }

    #[tokio::test]
    async fn a_relative_folder_is_the_process_s_own() {
        let dirs = tempfile::tempdir().unwrap();
        let store = fixture_store(dirs.path());
        let launch = launch(dirs.path().join("config"));
        assert!(servers_to_disable(
            &store,
            &launch,
            Path::new("driver-contract-fixture"),
            &TrustDecision::NotAsked
        )
        .await
        .unwrap()
        .is_empty());
    }
}
