//! Agent readiness: the snapshots, their fixes, the install plan, the
//! diagnostics panel, "Choose an installed binary…" and "Update mine" → "Run
//! in terminal".
//!
//! Each command is a `_core` fn over the [`ReadinessService`], shared by its
//! Tauri command and its web handler (`web::handlers::agent_readiness`); the
//! frontend calls them through `src/lib/api/agent-readiness.ts` and listens
//! to `agent-readiness-changed`.

use std::collections::BTreeMap;

use codeg_protocol::agent::{AgentInstanceId, AuthState, ReadinessFix, ReadinessSnapshot};
use serde::Serialize;

use crate::agent_auth::SignInService;
use crate::app_error::AppCommandError;
use crate::commands::sources::found_signed_in;
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::readiness::{
    InstanceDiagnostics, InstanceInstallPlan, ReadinessError, ReadinessService,
};
use crate::web::event_bridge::EventEmitter;

/// `runAgentUpdateInTerminal`'s answer: the terminal to render.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunUpdateResult {
    pub terminal_id: String,
}

impl From<ReadinessError> for AppCommandError {
    fn from(err: ReadinessError) -> Self {
        match err {
            ReadinessError::UnknownInstance(id) => {
                AppCommandError::not_found(format!("there is no agent instance {id}"))
            }
            // The page opens `url`, its detail.
            ReadinessError::RuntimeInstallUnsupported { ref url, .. } => {
                AppCommandError::dependency_missing(err.to_string()).with_detail(url)
            }
            ReadinessError::Unsupported(_) => AppCommandError::invalid_input(err.to_string()),
            ReadinessError::NotExecutable(ref path) => {
                let params = BTreeMap::from([("path".to_owned(), path.display().to_string())]);
                AppCommandError::invalid_input(err.to_string())
                    .with_i18n("AgentInstall.choose.notExecutable", params)
            }
            ReadinessError::Cancelled => {
                AppCommandError::task_execution_failed(err.to_string())
            }
            ReadinessError::Failed(message) => AppCommandError::task_execution_failed(message),
            ReadinessError::Db(db) => AppCommandError::db(db),
        }
    }
}

/// Every instance's snapshot, enabled and disabled.
#[codeg_macros::boxed_async]
pub async fn agent_readiness_list_core(
    service: &ReadinessService,
) -> Result<Vec<ReadinessSnapshot>, AppCommandError> {
    Ok(service.list().await?)
}

/// Detect and probe again: `instance`, or every one. One found signed in is a
/// source from here on, if it was being signed in to: some sign-ins end in
/// the agent's own terminal, and this is how the user says it is done.
#[codeg_macros::boxed_async]
pub async fn agent_readiness_refresh_core(
    service: &ReadinessService,
    sign_in: &SignInService,
    db: &AppDatabase,
    emitter: &EventEmitter,
    instance: Option<AgentInstanceId>,
) -> Result<Vec<ReadinessSnapshot>, AppCommandError> {
    // Before the look: the dialog may close, and cancel, while it lasts.
    let signing_in = instance.as_ref().is_some_and(|id| sign_in.under_way(id));
    let snapshots = service.refresh(instance.as_ref()).await?;
    if let Some(id) = &instance {
        let found = snapshots
            .iter()
            .any(|snapshot| snapshot.instance == *id && snapshot.auth == AuthState::SignedIn);
        if found {
            found_signed_in(db, emitter, id, signing_in).await?;
        }
    }
    Ok(snapshots)
}

#[codeg_macros::boxed_async]
pub async fn agent_readiness_apply_fix_core(
    service: &ReadinessService,
    instance: AgentInstanceId,
    fix: ReadinessFix,
) -> Result<ReadinessSnapshot, AppCommandError> {
    Ok(service.apply_fix(&instance, fix).await?)
}

/// Upgrade these agents one after another; answers once they wait for it.
#[codeg_macros::boxed_async]
pub async fn agent_readiness_upgrade_core(
    service: &ReadinessService,
    agents: Vec<AgentType>,
) -> Result<(), AppCommandError> {
    Ok(service.upgrade(&agents).await?)
}

/// Stop the agent's running install, whichever window started it.
#[codeg_macros::boxed_async]
pub async fn agent_readiness_cancel_install_core(
    service: &ReadinessService,
    instance: AgentInstanceId,
) -> Result<ReadinessSnapshot, AppCommandError> {
    Ok(service.cancel_install(&instance).await?)
}

#[codeg_macros::boxed_async]
pub async fn agent_readiness_install_plan_core(
    service: &ReadinessService,
    instance: AgentInstanceId,
) -> Result<InstanceInstallPlan, AppCommandError> {
    Ok(service.install_plan(&instance).await?)
}

#[codeg_macros::boxed_async]
pub async fn agent_readiness_diagnostics_core(
    service: &ReadinessService,
    instance: AgentInstanceId,
) -> Result<InstanceDiagnostics, AppCommandError> {
    Ok(service.diagnostics(&instance).await?)
}

#[codeg_macros::boxed_async]
pub async fn agent_readiness_choose_binary_core(
    service: &ReadinessService,
    instance: AgentInstanceId,
    path: String,
) -> Result<ReadinessSnapshot, AppCommandError> {
    Ok(service.choose_binary(&instance, &path).await?)
}

#[codeg_macros::boxed_async]
pub async fn agent_readiness_run_update_core(
    service: &ReadinessService,
    instance: AgentInstanceId,
) -> Result<RunUpdateResult, AppCommandError> {
    let terminal_id = service.run_update(&instance).await?;
    Ok(RunUpdateResult { terminal_id })
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_readiness_list(
    service: tauri::State<'_, std::sync::Arc<ReadinessService>>,
) -> Result<Vec<ReadinessSnapshot>, AppCommandError> {
    agent_readiness_list_core(&service).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_readiness_refresh(
    app: tauri::AppHandle,
    service: tauri::State<'_, std::sync::Arc<ReadinessService>>,
    sign_in: tauri::State<'_, std::sync::Arc<SignInService>>,
    db: tauri::State<'_, AppDatabase>,
    instance: Option<AgentInstanceId>,
) -> Result<Vec<ReadinessSnapshot>, AppCommandError> {
    let emitter = EventEmitter::from_app(&app);
    agent_readiness_refresh_core(&service, &sign_in, &db, &emitter, instance).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_readiness_apply_fix(
    service: tauri::State<'_, std::sync::Arc<ReadinessService>>,
    instance: AgentInstanceId,
    fix: ReadinessFix,
) -> Result<ReadinessSnapshot, AppCommandError> {
    agent_readiness_apply_fix_core(&service, instance, fix).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_readiness_upgrade(
    service: tauri::State<'_, std::sync::Arc<ReadinessService>>,
    agents: Vec<AgentType>,
) -> Result<(), AppCommandError> {
    agent_readiness_upgrade_core(&service, agents).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_readiness_cancel_install(
    service: tauri::State<'_, std::sync::Arc<ReadinessService>>,
    instance: AgentInstanceId,
) -> Result<ReadinessSnapshot, AppCommandError> {
    agent_readiness_cancel_install_core(&service, instance).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_readiness_install_plan(
    service: tauri::State<'_, std::sync::Arc<ReadinessService>>,
    instance: AgentInstanceId,
) -> Result<InstanceInstallPlan, AppCommandError> {
    agent_readiness_install_plan_core(&service, instance).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_readiness_diagnostics(
    service: tauri::State<'_, std::sync::Arc<ReadinessService>>,
    instance: AgentInstanceId,
) -> Result<InstanceDiagnostics, AppCommandError> {
    agent_readiness_diagnostics_core(&service, instance).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_readiness_choose_binary(
    service: tauri::State<'_, std::sync::Arc<ReadinessService>>,
    instance: AgentInstanceId,
    path: String,
) -> Result<ReadinessSnapshot, AppCommandError> {
    agent_readiness_choose_binary_core(&service, instance, path).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_readiness_run_update(
    service: tauri::State<'_, std::sync::Arc<ReadinessService>>,
    instance: AgentInstanceId,
) -> Result<RunUpdateResult, AppCommandError> {
    agent_readiness_run_update_core(&service, instance).await
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::agents::manifest::{ManifestStore, PINNED_KEYS};
    use crate::app_error::AppErrorCode;
    use crate::db::service::agent_setting_service::{self, AgentDefaultInput};
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::models::agent::AgentType;
    use crate::terminal::manager::TerminalManager;
    use codeg_protocol::agent::{BlockReason, LaunchState};

    async fn inert_service(
        dir: &std::path::Path,
    ) -> (Arc<ReadinessService>, AppDatabase) {
        let db = fresh_in_memory_db().await;
        agent_setting_service::ensure_defaults(
            &db.conn,
            &[AgentDefaultInput {
                agent_type: AgentType::Gemini,
                registry_id: crate::acp::registry::registry_id_for(AgentType::Gemini)
                    .to_string(),
                default_sort_order: 0,
            }],
        )
        .await
        .unwrap();
        agent_setting_service::update_preferences(&db.conn, AgentType::Gemini, true, None)
            .await
            .unwrap();
        let manifest = ManifestStore::load(dir.join("agent-compat-manifest.json"), PINNED_KEYS);
        (ReadinessService::inert(&db, dir, &manifest), db)
    }

    #[tokio::test]
    async fn core_commands_on_an_in_memory_database() {
        let dir = tempfile::tempdir().unwrap();
        let (service, db) = inert_service(dir.path()).await;
        let sign_in = SignInService::new(
            AppDatabase {
                conn: db.conn.clone(),
            },
            dir.path().to_path_buf(),
            TerminalManager::new(),
            EventEmitter::Noop,
        );
        let gemini = AgentInstanceId::default_for(AgentType::Gemini);

        let listed = agent_readiness_list_core(&service).await.unwrap();
        assert!(listed.iter().any(|s| s.instance == gemini));

        let refreshed = agent_readiness_refresh_core(
            &service,
            &sign_in,
            &db,
            &EventEmitter::Noop,
            Some(gemini.clone()),
        )
        .await
        .unwrap();
        assert_eq!(refreshed.len(), 1);
        assert_eq!(
            refreshed[0].launch,
            LaunchState::Blocked {
                reason: BlockReason::NotInstalled
            }
        );

        let same = agent_readiness_apply_fix_core(&service, gemini.clone(), ReadinessFix::SignIn)
            .await
            .unwrap();
        assert_eq!(same.instance, gemini);

        let diagnostics = agent_readiness_diagnostics_core(&service, gemini.clone())
            .await
            .unwrap();
        let json = serde_json::to_value(&diagnostics).unwrap();
        assert_eq!(json["instance"], serde_json::json!(gemini.to_string()));
        assert!(json["candidates"].as_array().unwrap().is_empty());

        // The inert service has no install plan and no update command.
        assert!(agent_readiness_install_plan_core(&service, gemini.clone())
            .await
            .is_err());
        assert!(agent_readiness_run_update_core(&service, gemini.clone())
            .await
            .is_err());
    }

    #[tokio::test]
    async fn refusals_map_to_command_errors() {
        let dir = tempfile::tempdir().unwrap();
        let (service, _db) = inert_service(dir.path()).await;
        let stranger: AgentInstanceId = "codex@nobody".parse().unwrap();
        let error = agent_readiness_apply_fix_core(&service, stranger, ReadinessFix::Install)
            .await
            .unwrap_err();
        assert!(matches!(error.code, AppErrorCode::NotFound));
        assert_eq!(error.message, "there is no agent instance codex@nobody");

        // Claude Code's default instance is listed (the agent list's set).
        let claude = AgentInstanceId::default_for(AgentType::ClaudeCode);
        let error = agent_readiness_choose_binary_core(&service, claude, "relative/claude".into())
            .await
            .unwrap_err();
        assert!(matches!(error.code, AppErrorCode::InvalidInput));
        assert_eq!(error.message, "relative/claude is not an executable file");
        assert_eq!(
            error.i18n_key.as_deref(),
            Some("AgentInstall.choose.notExecutable")
        );
        assert_eq!(error.i18n_params.unwrap()["path"], "relative/claude");
    }

    #[test]
    fn a_runtime_to_install_yourself_names_its_page() {
        let error = AppCommandError::from(ReadinessError::RuntimeInstallUnsupported {
            runtime: "Node.js".to_owned(),
            url: "https://nodejs.org/en/download".to_owned(),
        });
        assert!(matches!(error.code, AppErrorCode::DependencyMissing));
        assert_eq!(error.detail.as_deref(), Some("https://nodejs.org/en/download"));
        assert!(error.message.contains("Node.js"));
    }

    #[test]
    fn run_update_answers_a_terminal_id_in_camel_case() {
        let json = serde_json::to_value(RunUpdateResult {
            terminal_id: "agent-update-codex".to_owned(),
        })
        .unwrap();
        assert_eq!(json, serde_json::json!({ "terminalId": "agent-update-codex" }));
    }
}
