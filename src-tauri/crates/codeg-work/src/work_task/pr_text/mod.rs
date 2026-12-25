//! Writing a pull request's title and description with an agent: the ✨
//! button in a task's delivery dialog.
//!
//! The same shape as the commit message generator (`crate::commit_message`),
//! and built on the same parts ([`crate::text_generation`]): one click is one
//! run on a hidden throwaway session ([`crate::acp::one_shot`]) — no
//! conversation row, no tools — answering one request built from everything
//! codeg holds about the task ([`context`]): its work order, the issues it came
//! from with their latest comments and which of them it closes, how its rounds
//! went, its commits and diff, and the repository's own conventions.
//!
//! The answer goes back to the dialog and nowhere else: nothing is stored, and
//! the delivery publishes only what the dialog sends when the user delivers
//! (see `engine::PrText`). The description is cleaned as agent text on the way
//! out ([`crate::forge::thread_reply::clean_agent_text`], plus the closing
//! lines codeg writes itself), so the user approves exactly what would be
//! posted.
//!
//! Settings are global, or a project folder's own — whose own replace the
//! global ones whole, a worktree folder following its repository's. Which
//! agent: the one picked there, else the agent and options the task itself
//! ran with, else the folder's default agent.

pub mod context;
pub mod prompt;

use std::collections::BTreeMap;
use std::path::Path;

use codeg_protocol::agent::AgentInstanceId;
use sea_orm::EntityTrait;
use serde::{Deserialize, Serialize};

use crate::acp::manager::ConnectionManager;
use crate::acp::one_shot::{self, OneShotRequest};
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::commands::folders::get_folder_core;
use crate::db::entities::work_task::WorkTaskStatus;
use crate::db::service::work_task_service;
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::models::{AssistantAgentConfig, WorkTaskConfig};
use crate::text_generation::{
    self as textgen, localized, Inflight, ERR_EMPTY_ANSWER, ERR_NO_AGENT, ERR_NO_CHANGES,
};

pub use context::Note;

/// `app_metadata` key of the global settings. A project folder's own settings
/// are kept under `<this>:folder:<id>`.
const SETTINGS_KEY: &str = "pr_text_generation";

const HINT_TITLE_CAP: usize = 500;
const HINT_BODY_CAP: usize = 6_000;
const INSTRUCTIONS_CAP: usize = 4_000;

const ERR_NOT_IN_REVIEW: &str = "errors.notInReview";
const ERR_RAN_AGAIN: &str = "errors.ranAgain";
const ERR_WORKTREE_GONE: &str = "errors.worktreeGone";

/// How the generator runs. Everything optional: with nothing set it writes
/// with the task's own agent and reads the issues' comments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrTextSettings {
    /// The agent that writes, with every option it offers picked. `None`
    /// follows the agent the task ran with. One that no longer reads reads
    /// back as `None`, without taking the rest of the settings with it.
    #[serde(deserialize_with = "textgen::lenient_agent_config")]
    pub agent: Option<AssistantAgentConfig>,
    /// The user's standing instructions, e.g. "write in Chinese", "put the
    /// ticket number in the title".
    pub instructions: String,
    /// Read the latest comments of the issues a task came from (one request
    /// to the forge per issue, as the task's account).
    pub include_issue_comments: bool,
    /// Write one as soon as a delivery dialog that opens a pull request
    /// opens with an empty description.
    pub auto_generate: bool,
}

impl Default for PrTextSettings {
    fn default() -> Self {
        Self {
            agent: None,
            instructions: String::new(),
            include_issue_comments: true,
            auto_generate: false,
        }
    }
}

/// The settings saved for a project folder, or with `None` the global ones;
/// `None` when there are none — a folder that follows the global settings.
#[codeg_macros::boxed_async]
pub async fn load_settings(
    conn: &sea_orm::DatabaseConnection,
    folder_id: Option<i32>,
) -> Option<PrTextSettings> {
    textgen::load_settings(conn, SETTINGS_KEY, folder_id).await
}

/// What a generation for a task of `folder_id` runs with.
pub async fn effective_settings(
    conn: &sea_orm::DatabaseConnection,
    folder_id: Option<i32>,
) -> PrTextSettings {
    textgen::effective_settings(conn, SETTINGS_KEY, folder_id).await
}

/// Save a project folder's own settings, or with `None` the global ones.
pub async fn save_settings(
    conn: &sea_orm::DatabaseConnection,
    folder_id: Option<i32>,
    settings: &PrTextSettings,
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
    pub task_id: i32,
    /// The run the dialog shows: a task sent back and run again since is
    /// refused, since its diff and history are no longer what is on screen.
    #[serde(default)]
    pub expect_run_seq: Option<i32>,
    /// The issues ticked in the dialog, for a task of several whose closing
    /// list its first delivery has not fixed yet.
    #[serde(default)]
    pub closes: Option<Vec<i64>>,
    /// The delivery will commit what the worktree holds uncommitted, so the
    /// description covers it too.
    #[serde(default)]
    pub include_uncommitted: bool,
    /// Whether the pull request opens as a draft.
    #[serde(default)]
    pub draft: bool,
    /// What the user had already typed, if anything: the run's hints.
    #[serde(default)]
    pub title_hint: Option<String>,
    #[serde(default)]
    pub body_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GeneratedPrText {
    pub title: String,
    pub body: String,
    pub agent_type: AgentType,
    /// What the context could not include in full.
    pub notes: Vec<Note>,
}

/// Write a title and description for `request`. See the module docs.
#[codeg_macros::boxed_async]
pub async fn generate(
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    request: GenerateRequest,
) -> Result<GeneratedPrText, AppCommandError> {
    let GenerateRequest {
        request_id,
        task_id,
        expect_run_seq,
        closes,
        include_uncommitted,
        draft,
        title_hint,
        body_hint,
    } = request;
    // First, so a cancel for this id is honoured however early it came.
    let registration = Inflight::register(&request_id)?;

    let task = work_task_service::get_model(&db.conn, task_id)
        .await
        .map_err(AppCommandError::from)?;
    if task.status != WorkTaskStatus::Review {
        return Err(localized(
            AppErrorCode::InvalidInput,
            ERR_NOT_IN_REVIEW,
            "The task is not in review",
        ));
    }
    if expect_run_seq.is_some_and(|seq| seq != task.run_seq) {
        return Err(localized(
            AppErrorCode::InvalidInput,
            ERR_RAN_AGAIN,
            "The task ran again since this dialog opened",
        ));
    }
    let worktree = match task.worktree_folder_id {
        Some(id) => get_folder_core(db, id).await.ok().map(|f| f.path),
        None => None,
    }
    .filter(|p| Path::new(p).is_dir());
    let Some(worktree) = worktree else {
        return Err(localized(
            AppErrorCode::InvalidInput,
            ERR_WORKTREE_GONE,
            "The task's worktree is gone",
        ));
    };
    let root = get_folder_core(db, task.folder_id)
        .await
        .map_err(AppCommandError::from)?
        .path;
    let base_branch = task.base_branch.clone().unwrap_or_default();
    let Some(base) = task
        .base_sha
        .clone()
        .or_else(|| task.base_branch.clone())
        .filter(|b| !b.trim().is_empty())
    else {
        return Err(no_changes());
    };

    let settings = effective_settings(&db.conn, Some(task.folder_id)).await;
    let (instance, mode_id, config_values) = resolve_agent(&db.conn, &settings, &task).await?;
    let agent_type = instance.kind();

    let ctx = context::gather(context::Gather {
        conn: &db.conn,
        task: &task,
        worktree: &worktree,
        root: &root,
        base: &base,
        base_branch: &base_branch,
        closes: closes.as_deref(),
        include_uncommitted,
        draft,
        include_comments: settings.include_issue_comments,
    })
    .await?;
    if ctx.scope.files.is_empty() {
        return Err(no_changes());
    }
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    // Bounded like every other piece of the prompt (see `context`).
    let title_hint = title_hint.map(|t| context::cap(&t, HINT_TITLE_CAP));
    let body_hint = body_hint.map(|b| context::cap(&b, HINT_BODY_CAP));
    let instructions = context::cap(&settings.instructions, INSTRUCTIONS_CAP);
    let prompt = prompt::build(&prompt::PromptInput {
        context: &ctx,
        title_hint: title_hint.as_deref(),
        body_hint: body_hint.as_deref(),
        instructions: Some(instructions.as_str()),
        nonce: &nonce[..12],
    });

    let answer = one_shot::run(
        manager,
        db,
        data_dir,
        OneShotRequest {
            instance,
            mode_id,
            config_values,
            prompt,
        },
        &registration.token,
    )
    .await
    .map_err(textgen::one_shot_error)?;

    let Some((title, body)) = prompt::parse(&answer) else {
        return Err(localized(
            AppErrorCode::TaskExecutionFailed,
            ERR_EMPTY_ANSWER,
            "The agent's answer had no title in it",
        ));
    };
    let home = dirs::home_dir().map(|h| h.to_string_lossy().into_owned());
    let roots = [worktree.as_str(), root.as_str()];
    let body = crate::forge::thread_reply::clean_agent_text(&body, &roots, home.as_deref());
    let body = prompt::strip_closing_lines(&body);
    let body = crate::forge::deliver::normalize_pr_body(&body).unwrap_or_default();
    Ok(GeneratedPrText {
        title,
        body,
        agent_type,
        notes: ctx.notes,
    })
}

/// Stop the run started under `request_id`.
pub fn cancel(request_id: &str) {
    textgen::cancel(request_id);
}

fn no_changes() -> AppCommandError {
    localized(
        AppErrorCode::InvalidInput,
        ERR_NO_CHANGES,
        "There are no changes to describe",
    )
}

/// The agent to run and the account it runs on, with the selections to
/// start it with: the settings' own (on the account picked with it), else
/// the task's (frozen at its launch, or layered from its folder's task
/// settings for a task that never launched under the freeze) on the account
/// the task's conversation ran on, else the one its pick names, else the
/// folder's default agent on the account picked for it there.
async fn resolve_agent(
    conn: &sea_orm::DatabaseConnection,
    settings: &PrTextSettings,
    task: &crate::db::entities::work_task::Model,
) -> Result<(AgentInstanceId, Option<String>, BTreeMap<String, String>), AppCommandError> {
    if let Some(agent) = &settings.agent {
        return Ok((
            agent.instance(),
            agent.agent_options.mode_id.clone(),
            agent.agent_options.config_values.clone(),
        ));
    }
    let folder_default = textgen::folder_default_agent(conn, Some(task.folder_id)).await;
    let cfg: WorkTaskConfig = serde_json::from_str(&task.config).unwrap_or_default();
    // The task's agent and options, but never its mode: a task runs
    // unattended, often with every permission granted for that job, while
    // this session reads text strangers wrote (issue comments). It runs in
    // the mode the user configured as the agent's own default — the same
    // contract as the commit message generator — where anything it asks
    // permission for is refused (see `acp::one_shot`).
    let (agent, _mode, config_values) = if cfg.agent_config_frozen {
        (
            cfg.agent_type.clone(),
            cfg.mode_id.clone(),
            cfg.config_values.clone(),
        )
    } else {
        let folder_settings = work_task_service::settings_get_effective(conn, task.folder_id)
            .await
            .unwrap_or_default();
        work_task_service::layer_agent_config(
            &cfg,
            &folder_settings,
            folder_default.as_ref().map(ToString::to_string),
        )
    };
    if let Some(picked) = agent
        .as_deref()
        .and_then(|raw| raw.parse::<AgentInstanceId>().ok())
    {
        // The account its session ran on: the task's conversation's, when
        // it is one of this agent.
        let instance = match task.conversation_id {
            Some(conversation_id) => {
                let kind = picked.kind();
                let row = crate::db::entities::conversation::Entity::find_by_id(conversation_id)
                    .one(conn)
                    .await
                    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
                match row.filter(|row| row.agent_type == kind.as_wire()) {
                    Some(row) => crate::acp::delegation::instances::conversation_instance(
                        kind,
                        row.agent_instance.as_deref(),
                    ),
                    None => picked,
                }
            }
            None => picked,
        };
        // A mode can ride in the options too (Codex keeps its preset there).
        let config_values = config_values
            .into_iter()
            .filter(|(id, _)| id != "mode")
            .collect();
        return Ok((instance, None, config_values));
    }
    if let Some(agent) = folder_default {
        return Ok((agent, None, BTreeMap::new()));
    }
    Err(localized(
        AppErrorCode::ConfigurationMissing,
        ERR_NO_AGENT,
        "No agent to write the pull request: pick one in its settings",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_folder};

    #[test]
    fn settings_default_to_reading_comments_and_not_generating_on_open() {
        let empty: PrTextSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, PrTextSettings::default());
        assert!(empty.include_issue_comments);
        assert!(!empty.auto_generate);

        let stale: PrTextSettings = serde_json::from_value(serde_json::json!({
            "agent": { "agent_type": "no_such_agent" },
            "instructions": "Write in Chinese.",
            "include_issue_comments": false,
        }))
        .unwrap();
        assert_eq!(
            stale.agent, None,
            "a vanished agent takes only itself along"
        );
        assert_eq!(stale.instructions, "Write in Chinese.");
        assert!(!stale.include_issue_comments);
    }

    #[tokio::test]
    async fn a_folder_runs_with_its_own_settings_else_the_global_ones() {
        let db = fresh_in_memory_db().await;
        let repo = seed_folder(&db, "/tmp/pr-text-repo").await;
        assert_eq!(
            effective_settings(&db.conn, Some(repo)).await,
            PrTextSettings::default()
        );
        let global = PrTextSettings {
            instructions: "Write in Chinese.".into(),
            ..Default::default()
        };
        save_settings(&db.conn, None, &global).await.unwrap();
        assert_eq!(effective_settings(&db.conn, Some(repo)).await, global);
        let own = PrTextSettings {
            auto_generate: true,
            ..Default::default()
        };
        save_settings(&db.conn, Some(repo), &own).await.unwrap();
        assert_eq!(effective_settings(&db.conn, Some(repo)).await, own);
        delete_settings(&db.conn, repo).await.unwrap();
        assert_eq!(effective_settings(&db.conn, Some(repo)).await, global);
        // Kept apart from the commit message generator's.
        assert_eq!(
            crate::commit_message::load_settings(&db.conn, None).await,
            None
        );
    }

    fn task_row(
        folder_id: i32,
        config: serde_json::Value,
    ) -> crate::db::entities::work_task::Model {
        let now = chrono::Utc::now();
        crate::db::entities::work_task::Model {
            id: 1,
            folder_id,
            title: "t".into(),
            config: config.to_string(),
            status: WorkTaskStatus::Review,
            failure_reason: None,
            last_error: None,
            run_seq: 1,
            sort_order: 0,
            worktree_folder_id: None,
            conversation_id: None,
            connection_id: None,
            base_branch: None,
            base_sha: None,
            work_branch: None,
            merge_state: None,
            pending_merge: None,
            cleanup_state: None,
            verdict: None,
            result_summary: None,
            files_changed: None,
            additions: None,
            deletions: None,
            merge_commit: None,
            completion_kind: None,
            preflight: None,
            archived_at: None,
            scheduled_at: None,
            deferred_at: None,
            source_kind: None,
            source_key: None,
            source_meta: None,
            delivery: None,
            personal_agent_dispatch_id: None,
            writeback_drafts: None,
            ext_instance: None,
            ext_source: None,
            created_at: now,
            updated_at: now,
            started_at: None,
            settled_at: None,
            finished_at: None,
            deleted_at: None,
        }
    }

    #[tokio::test]
    async fn the_agent_is_the_settings_one_else_the_tasks_own_else_the_folder_default() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/pr-text-agent").await;
        let frozen = task_row(
            folder,
            serde_json::json!({
                "agent_type": "codex",
                "mode_id": "auto",
                "config_values": { "model": "gpt-5", "mode": "full-access" },
                "agent_config_frozen": true,
            }),
        );
        let (agent, mode, values) = resolve_agent(&db.conn, &PrTextSettings::default(), &frozen)
            .await
            .unwrap();
        assert_eq!(agent, AgentInstanceId::default_for(AgentType::Codex));
        assert_eq!(mode, None, "never the task's own (unattended) mode");
        assert_eq!(values.get("model").map(String::as_str), Some("gpt-5"));
        assert_eq!(values.get("mode"), None, "nor a mode carried as an option");

        let none = task_row(folder, serde_json::json!({ "agent_config_frozen": true }));
        let err = resolve_agent(&db.conn, &PrTextSettings::default(), &none)
            .await
            .unwrap_err();
        assert_eq!(err.i18n_key.as_deref(), Some(ERR_NO_AGENT));
    }

    /// The task's agent runs on the account its conversation ran on, else on
    /// the one its pick names; the settings' agent on the account picked
    /// with it.
    #[tokio::test]
    async fn the_agent_runs_on_the_tasks_account_or_the_settings_one() {
        use crate::db::entities::conversation;
        use sea_orm::{ActiveModelTrait, Set};
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/pr-text-account").await;
        let picked = task_row(
            folder,
            serde_json::json!({ "agent_type": "codex@work", "agent_config_frozen": true }),
        );
        let (agent, _, _) = resolve_agent(&db.conn, &PrTextSettings::default(), &picked)
            .await
            .unwrap();
        assert_eq!(agent.to_string(), "codex@work");

        let conversation_id =
            crate::db::test_helpers::seed_conversation(&db, folder, AgentType::Codex).await;
        let mut row: conversation::ActiveModel = conversation::Entity::find_by_id(conversation_id)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap()
            .into();
        row.agent_instance = Set(Some("codex@team".to_owned()));
        row.update(&db.conn).await.unwrap();
        let ran = crate::db::entities::work_task::Model {
            conversation_id: Some(conversation_id),
            ..picked.clone()
        };
        let (agent, _, _) = resolve_agent(&db.conn, &PrTextSettings::default(), &ran)
            .await
            .unwrap();
        assert_eq!(agent.to_string(), "codex@team");

        let settings = PrTextSettings {
            agent: Some(AssistantAgentConfig {
                agent_type: AgentType::ClaudeCode,
                agent_instance: Some("claude_code@writer".parse().unwrap()),
                agent_options: Default::default(),
                label_snapshot: crate::models::AssistantLabelSnapshot {
                    agent: "Claude Code".into(),
                    mode: None,
                    options: Vec::new(),
                },
            }),
            ..Default::default()
        };
        let (agent, _, _) = resolve_agent(&db.conn, &settings, &ran).await.unwrap();
        assert_eq!(agent.to_string(), "claude_code@writer");

        // A task with no agent of its own, frozen or not: the folder's.
        crate::db::service::folder_service::update_folder_default_agent_instance(
            &db.conn,
            folder,
            Some("codex@home".parse().unwrap()),
        )
        .await
        .unwrap();
        for config in [
            serde_json::json!({ "agent_config_frozen": true }),
            serde_json::json!({}),
        ] {
            let task = task_row(folder, config);
            let (agent, _, _) = resolve_agent(&db.conn, &PrTextSettings::default(), &task)
                .await
                .unwrap();
            assert_eq!(agent.to_string(), "codex@home");
        }
    }
}
