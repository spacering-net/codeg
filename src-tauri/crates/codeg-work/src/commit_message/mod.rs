//! Writing a commit message with an agent: the ✨ button by the commit box.
//!
//! One click is one run: read exactly what the commit would contain
//! ([`scope`]), turn it into a request ([`prompt`]), and have the chosen agent
//! answer it on a hidden throwaway session ([`crate::acp::one_shot`]) — no
//! conversation row, no tools, nothing for anyone to approve. The answer goes
//! back to the box it was asked from, with whether the settings want it
//! committed right away; the commit is the box's own, as if the user had
//! pressed it.
//!
//! Which settings: the folder's own, else its repository's (for a worktree
//! folder), else the global ones ([`effective_settings`]). Which agent: the
//! one picked there, else the agent of the session the user is looking at
//! (the caller's `fallback_agent`), else the folder's default agent.

pub mod prompt;
pub mod scope;

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::acp::manager::ConnectionManager;
use crate::acp::one_shot::{self, OneShotAgent, OneShotRequest};
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::models::{AgentPick, AssistantAgentConfig};
use crate::text_generation::{
    self as textgen, localized, Inflight, ERR_EMPTY_ANSWER, ERR_NO_AGENT, ERR_NO_CHANGES,
};

/// `app_metadata` key of the global settings. A project folder's own settings
/// are kept under `<this>:folder:<id>`.
const SETTINGS_KEY: &str = "commit_message_generation";

/// How the generator runs, saved globally and, if the user wants, for a
/// project folder — whose own settings then replace the global ones whole.
/// Everything optional: with nothing set it follows the session in front of
/// the user (see the module docs).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommitMessageSettings {
    /// The agent that writes messages with every option it offers picked —
    /// an assistant's kind of selection, checked the same way. `None` follows
    /// the active session. One that no longer reads (its agent is gone) reads
    /// back as `None`, without taking the rest of the settings with it.
    #[serde(deserialize_with = "textgen::lenient_agent_config")]
    pub agent: Option<AssistantAgentConfig>,
    /// The user's standing instructions, e.g. "write in Chinese".
    pub instructions: String,
    /// Commit as soon as the message is written.
    pub auto_commit: bool,
}

/// The settings saved for a project folder, or with `None` the global ones;
/// `None` when there are none — a folder that follows the global settings.
#[codeg_macros::boxed_async]
pub async fn load_settings(
    conn: &sea_orm::DatabaseConnection,
    folder_id: Option<i32>,
) -> Option<CommitMessageSettings> {
    textgen::load_settings(conn, SETTINGS_KEY, folder_id).await
}

/// What a generation in `folder_id` runs with: the folder's own settings,
/// else its repository's (a worktree folder's parent), else the global ones,
/// else the defaults.
pub async fn effective_settings(
    conn: &sea_orm::DatabaseConnection,
    folder_id: Option<i32>,
) -> CommitMessageSettings {
    textgen::effective_settings(conn, SETTINGS_KEY, folder_id).await
}

/// Save a project folder's own settings, or with `None` the global ones.
pub async fn save_settings(
    conn: &sea_orm::DatabaseConnection,
    folder_id: Option<i32>,
    settings: &CommitMessageSettings,
) -> Result<(), AppCommandError> {
    textgen::save_settings(
        conn,
        SETTINGS_KEY,
        folder_id,
        settings.agent.as_ref(),
        settings,
    )
    .await
}

/// Drop a project folder's own settings: it follows the global ones again.
pub async fn delete_settings(
    conn: &sea_orm::DatabaseConnection,
    folder_id: i32,
) -> Result<(), AppCommandError> {
    textgen::delete_settings(conn, SETTINGS_KEY, folder_id).await
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerateRequest {
    /// Chosen by the caller, so it can cancel the run while waiting for it.
    pub request_id: String,
    /// The repository folder, as `git_commit` takes it.
    pub path: String,
    pub folder_id: Option<i32>,
    /// The files the commit would stage (see `git_commit_core`).
    pub files: Vec<String>,
    /// What the user had already typed, if anything: the run's hint.
    #[serde(default)]
    pub draft: Option<String>,
    /// The agent of the session the user is looking at, on the source it runs
    /// on (`kind@slug`, `kind@own` for the agent's own settings; the bare kind
    /// is by the rules), used when the settings name none.
    #[serde(default, deserialize_with = "textgen::lenient_agent")]
    pub fallback_agent: Option<AgentPick>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GeneratedCommitMessage {
    pub message: String,
    pub agent_type: AgentType,
    /// The settings the run used want the message committed right away.
    pub auto_commit: bool,
}

/// Write a message for `request`. See the module docs.
#[codeg_macros::boxed_async]
pub async fn generate(
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    request: GenerateRequest,
) -> Result<GeneratedCommitMessage, AppCommandError> {
    let GenerateRequest {
        request_id,
        path,
        folder_id,
        files,
        draft,
        fallback_agent,
    } = request;
    // First, so a cancel for this id is honoured however early it came.
    let registration = Inflight::register(&request_id)?;

    let settings = effective_settings(&db.conn, folder_id).await;
    let (agent, mode_id, config_values) =
        resolve_agent(&db.conn, &settings, fallback_agent, folder_id).await?;
    let agent_type = agent.agent;
    let scope = scope::read(&path, &files).await?;
    if scope.files.is_empty() {
        return Err(localized(
            AppErrorCode::InvalidInput,
            ERR_NO_CHANGES,
            "There are no changes to describe",
        ));
    }
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let prompt = prompt::build(&prompt::PromptInput {
        scope: &scope,
        draft: draft.as_deref(),
        instructions: Some(settings.instructions.as_str()),
        nonce: &nonce[..12],
    });

    let answer = one_shot::run(
        manager,
        db,
        data_dir,
        OneShotRequest {
            agent: OneShotAgent {
                agent,
                folder_id,
                mode_id,
                config_values,
            },
            prompt,
        },
        &registration.token,
    )
    .await
    .map_err(textgen::one_shot_error)?;
    let message = prompt::clean(&answer);
    if message.is_empty() {
        return Err(localized(
            AppErrorCode::TaskExecutionFailed,
            ERR_EMPTY_ANSWER,
            "The agent's answer had no commit message in it",
        ));
    }
    Ok(GeneratedCommitMessage {
        message,
        agent_type,
        auto_commit: settings.auto_commit,
    })
}

/// Stop the run started under `request_id`. Also works when the cancel
/// overtakes its own request: the run then stops as soon as it starts.
pub fn cancel(request_id: &str) {
    textgen::cancel(request_id);
}

/// The agent to run, on the source fixed for it where it was picked if any,
/// with the selections to start it with. A fixed source that is gone is
/// refused when the run starts, by its name; no other one stands in for it.
async fn resolve_agent(
    conn: &sea_orm::DatabaseConnection,
    settings: &CommitMessageSettings,
    fallback_agent: Option<AgentPick>,
    folder_id: Option<i32>,
) -> Result<(AgentPick, Option<String>, BTreeMap<String, String>), AppCommandError> {
    if let Some(agent) = &settings.agent {
        return Ok((
            agent.pick(),
            agent.agent_options.mode_id.clone(),
            agent.agent_options.config_values.clone(),
        ));
    }
    if let Some(agent) = fallback_agent {
        return Ok((agent, None, BTreeMap::new()));
    }
    if let Some(agent) = textgen::folder_default_agent(conn, folder_id).await {
        return Ok((AgentPick::by_rules(agent), None, BTreeMap::new()));
    }
    Err(localized(
        AppErrorCode::ConfigurationMissing,
        ERR_NO_AGENT,
        "No agent to write the commit message: pick one in the commit message settings",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::delegation::types::AgentDelegationDefaults;
    use crate::db::service::folder_service;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_folder};
    use crate::models::{AssistantLabelSnapshot, AssistantOptionKind, AssistantOptionLabel};

    fn claude_on_haiku() -> AssistantAgentConfig {
        AssistantAgentConfig {
            agent_type: AgentType::ClaudeCode,
            agent_instance: None,
            agent_options: AgentDelegationDefaults {
                mode_id: None,
                config_values: BTreeMap::from([("model".to_string(), "haiku".to_string())]),
            },
            label_snapshot: AssistantLabelSnapshot {
                agent: "Claude Code".to_string(),
                mode: None,
                options: vec![AssistantOptionLabel {
                    id: "model".to_string(),
                    kind: AssistantOptionKind::Select,
                    name: "Model".to_string(),
                    value_label: "Haiku".to_string(),
                }],
            },
        }
    }

    #[test]
    fn settings_round_trip_and_tolerate_a_vanished_agent() {
        let settings = CommitMessageSettings {
            agent: Some(claude_on_haiku()),
            instructions: "Write in Chinese.".to_string(),
            auto_commit: true,
        };
        let raw = serde_json::to_string(&settings).unwrap();
        assert_eq!(
            serde_json::from_str::<CommitMessageSettings>(&raw).unwrap(),
            settings
        );

        // An agent that is gone takes its selection along, not the rest.
        let mut stale: serde_json::Value = serde_json::from_str(&raw).unwrap();
        stale["agent"]["agent_type"] = "no_such_agent".into();
        let stale: CommitMessageSettings = serde_json::from_value(stale).unwrap();
        assert_eq!(stale.agent, None);
        assert_eq!(stale.instructions, "Write in Chinese.");
        assert!(stale.auto_commit);

        let empty: CommitMessageSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, CommitMessageSettings::default());
    }

    #[tokio::test]
    async fn a_folder_runs_with_its_own_settings_else_its_repositorys_else_the_global_ones() {
        let db = fresh_in_memory_db().await;
        let repo = seed_folder(&db, "/tmp/cm-repo").await;
        let worktree =
            folder_service::add_folder_with_parent(&db.conn, "/tmp/cm-repo-wt", Some(repo))
                .await
                .unwrap()
                .id;
        let other = seed_folder(&db, "/tmp/cm-other").await;
        assert_eq!(
            effective_settings(&db.conn, Some(worktree)).await,
            CommitMessageSettings::default()
        );

        let global = CommitMessageSettings {
            instructions: "Write in Chinese.".to_string(),
            ..Default::default()
        };
        save_settings(&db.conn, None, &global).await.unwrap();
        let own = CommitMessageSettings {
            agent: Some(claude_on_haiku()),
            auto_commit: true,
            ..Default::default()
        };
        save_settings(&db.conn, Some(repo), &own).await.unwrap();

        // Whole settings: the repository's own don't pick up the global
        // instructions.
        assert_eq!(effective_settings(&db.conn, Some(repo)).await, own);
        assert_eq!(effective_settings(&db.conn, Some(worktree)).await, own);
        assert_eq!(effective_settings(&db.conn, Some(other)).await, global);
        assert_eq!(effective_settings(&db.conn, None).await, global);
        assert_eq!(load_settings(&db.conn, Some(other)).await, None);

        delete_settings(&db.conn, repo).await.unwrap();
        assert_eq!(load_settings(&db.conn, Some(repo)).await, None);
        assert_eq!(effective_settings(&db.conn, Some(worktree)).await, global);
    }

    /// The settings' agent and the session's bring the source fixed for them;
    /// the folder's default agent (a worktree's repository's) is by the rules.
    #[tokio::test]
    async fn the_agent_runs_on_the_source_it_was_picked_with() {
        let db = fresh_in_memory_db().await;
        let repo = seed_folder(&db, "/tmp/cm-account").await;
        let worktree =
            folder_service::add_folder_with_parent(&db.conn, "/tmp/cm-account-wt", Some(repo))
                .await
                .unwrap()
                .id;
        folder_service::update_folder_default_agent(&db.conn, repo, Some(AgentType::Codex))
            .await
            .unwrap();
        let mut agent = claude_on_haiku();
        agent.agent_instance = Some("claude_code@writer".parse().unwrap());
        let picked = CommitMessageSettings {
            agent: Some(agent),
            ..Default::default()
        };
        let none = CommitMessageSettings::default();
        let session: AgentPick = "gemini@team".parse().unwrap();

        for (settings, fallback, expected) in [
            (&picked, Some(session.clone()), "claude_code@writer"),
            (&none, Some(session), "gemini@team"),
            (&none, None, "codex"),
        ] {
            let (agent, _, _) = resolve_agent(&db.conn, settings, fallback, Some(worktree))
                .await
                .unwrap();
            assert_eq!(agent.to_string(), expected);
        }
    }

    /// The session's agent as clients send it: with its source, as the bare
    /// kind (by the rules), or one codeg does not know.
    #[test]
    fn the_fallback_agent_reads_with_or_without_a_source() {
        let read = |agent: serde_json::Value| {
            serde_json::from_value::<GenerateRequest>(serde_json::json!({
                "requestId": "r",
                "path": "/repo",
                "folderId": null,
                "files": [],
                "fallbackAgent": agent,
            }))
            .unwrap()
            .fallback_agent
            .map(|pick| pick.to_string())
        };
        assert_eq!(read("codex@work".into()).as_deref(), Some("codex@work"));
        assert_eq!(read("codex@own".into()).as_deref(), Some("codex@own"));
        assert_eq!(read("codex".into()).as_deref(), Some("codex"));
        assert_eq!(read("no_such_agent".into()), None);
        assert_eq!(read(serde_json::Value::Null), None);
    }

    #[tokio::test]
    async fn an_agent_with_an_option_left_unpicked_is_not_saved() {
        let db = fresh_in_memory_db().await;
        let mut agent = claude_on_haiku();
        agent.agent_options.config_values.clear();
        let settings = CommitMessageSettings {
            agent: Some(agent),
            ..Default::default()
        };
        assert!(save_settings(&db.conn, None, &settings).await.is_err());
        assert_eq!(load_settings(&db.conn, None).await, None);
    }
}
