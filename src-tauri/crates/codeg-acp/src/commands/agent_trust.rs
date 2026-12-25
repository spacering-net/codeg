//! Saved workspace trust, per agent instance (DESIGN §6; task B9b): what the
//! instance's CLI has on file, and clearing one entry of it. Codeg keeps no
//! list of its own; the entries live in the CLI's files (`crate::trust`). The
//! frontend calls them through `src/lib/api/agent-trust.ts`; the web handlers
//! are `web::handlers::agent_trust`.

use std::path::Path;

use codeg_protocol::agent::{AgentInstanceId, ResolvedLaunch, TrustRecord};

use crate::agents::resolver::LaunchCommand;
use crate::app_error::AppCommandError;
use crate::commands::acp::resolve_launch_for_instance;
use crate::db::service::agent_instance_service;
use crate::db::AppDatabase;
use crate::driver::DriverError;
use crate::trust::TrustStores;

/// The trust entries `instance`'s CLI has saved; none for a kind without
/// native trust. Works for a disabled agent too.
#[codeg_macros::boxed_async]
pub async fn agent_trust_list_core(
    stores: &TrustStores,
    db: &AppDatabase,
    data_dir: &Path,
    instance: AgentInstanceId,
) -> Result<Vec<TrustRecord>, AppCommandError> {
    let Some(store) = stores.store_for(instance.kind()) else {
        return Ok(Vec::new());
    };
    let launch = instance_launch(db, data_dir, &instance).await?;
    store.list(&launch).await.map_err(command_error)
}

/// Clear one saved entry, as [`agent_trust_list_core`] listed it. Codex
/// clears its own, through an app-server this may have to start: never for a
/// deleted account.
#[codeg_macros::boxed_async]
pub async fn agent_trust_revoke_core(
    stores: &TrustStores,
    db: &AppDatabase,
    data_dir: &Path,
    instance: AgentInstanceId,
    record: TrustRecord,
) -> Result<(), AppCommandError> {
    let Some(store) = stores.store_for(instance.kind()) else {
        return Err(command_error(DriverError::Unsupported { op: "revoke_trust" }));
    };
    let row = agent_instance_service::get_row(&db.conn, &instance)
        .await
        .map_err(AppCommandError::db)?;
    if row.is_some_and(|row| row.removed_at.is_some()) {
        return Err(AppCommandError::invalid_input(format!(
            "agent instance {instance} was deleted"
        )));
    }
    let launch = instance_launch(db, data_dir, &instance).await?;
    store.revoke(&launch, &record).await.map_err(command_error)
}

/// The instance's homes and environment. No program: a store that runs the
/// CLI finds it itself.
async fn instance_launch(
    db: &AppDatabase,
    data_dir: &Path,
    instance: &AgentInstanceId,
) -> Result<ResolvedLaunch, AppCommandError> {
    let command = LaunchCommand::default();
    resolve_launch_for_instance(db, instance, command, None, data_dir, true)
        .await
        .map_err(|error| AppCommandError::configuration_invalid(error.to_string()))
}

fn command_error(error: DriverError) -> AppCommandError {
    let message = error.to_string();
    match error {
        DriverError::Unsupported { .. } => AppCommandError::invalid_input(message),
        _ => AppCommandError::task_execution_failed(message),
    }
}

#[cfg(feature = "tauri-runtime")]
fn app_data_dir(app_handle: &tauri::AppHandle) -> std::path::PathBuf {
    use tauri::Manager;
    app_handle
        .path()
        .app_data_dir()
        .map(|dir| crate::paths::resolve_effective_data_dir(&dir))
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_trust_list(
    db: tauri::State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
    instance: AgentInstanceId,
) -> Result<Vec<TrustRecord>, AppCommandError> {
    let data_dir = app_data_dir(&app_handle);
    agent_trust_list_core(crate::trust::stores(&data_dir), &db, &data_dir, instance).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_trust_revoke(
    db: tauri::State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
    instance: AgentInstanceId,
    record: TrustRecord,
) -> Result<(), AppCommandError> {
    let data_dir = app_data_dir(&app_handle);
    let stores = crate::trust::stores(&data_dir);
    agent_trust_revoke_core(stores, &db, &data_dir, instance, record).await
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::sync::Arc;

    use codeg_protocol::agent::{AccountMode, ApprovalSubject};
    use codeg_protocol::models::agent::AgentType;
    use serde_json::json;

    use super::*;
    use crate::app_error::AppErrorCode;
    use crate::db::service::agent_instance_service::NewInstance;
    use crate::db::service::agent_setting_service::{self, AgentDefaultInput};
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::drivers::codex::pool::{CodexPool, PoolConfig, CODEX_HOME_ENV};
    use crate::trust::codex::testing::FakeCodex;

    /// The stores with a Codex answered in memory. Only Codex is resolved
    /// here, always in a fixture home.
    fn stores(data_dir: &Path, codex: &Arc<FakeCodex>) -> TrustStores {
        let unused = CodexPool::new(PoolConfig::default());
        TrustStores::new(data_dir, Arc::new(|_| None), unused).with_codex(codex.store(true))
    }

    /// Codex's settings row, its home at `home` and the agent switched off.
    async fn add_codex(db: &AppDatabase, home: &Path) {
        let kind = AgentType::Codex;
        agent_setting_service::ensure_defaults(
            &db.conn,
            &[AgentDefaultInput {
                agent_type: kind,
                registry_id: kind.as_wire().into_owned(),
                default_sort_order: 0,
            }],
        )
        .await
        .unwrap();
        let env = BTreeMap::from([(CODEX_HOME_ENV, home.to_string_lossy())]);
        let env = serde_json::to_string(&env).unwrap();
        agent_setting_service::update_preferences(&db.conn, kind, false, Some(env))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn an_instances_entries_are_listed_and_cleared_in_its_own_home() {
        let db = fresh_in_memory_db().await;
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        fs::write(
            home.path().join("config.toml"),
            "[projects.\"/fixture/ws\"]\ntrust_level = \"trusted\"\n",
        )
        .unwrap();
        add_codex(&db, home.path()).await;
        let codex = Arc::new(FakeCodex::default());
        let stores = stores(data.path(), &codex);
        let instance = AgentInstanceId::default_for(AgentType::Codex);

        let records = agent_trust_list_core(&stores, &db, data.path(), instance.clone())
            .await
            .unwrap();
        let folder = TrustRecord {
            path: "/fixture/ws".to_owned(),
            subject: ApprovalSubject::WorkspaceTrust,
            value: "trusted".to_owned(),
            detail: None,
        };
        assert_eq!(records, std::slice::from_ref(&folder));

        agent_trust_revoke_core(&stores, &db, data.path(), instance, folder)
            .await
            .unwrap();
        assert_eq!(
            codex.writes(),
            [json!({
                "keyPath": r#"projects."/fixture/ws".trust_level"#,
                "value": null,
                "mergeStrategy": "replace"
            })]
        );
        let started = codex.specs();
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].current_dir.as_deref(), Some(home.path()));
    }

    #[tokio::test]
    async fn nothing_is_cleared_for_a_deleted_account() {
        let db = fresh_in_memory_db().await;
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        add_codex(&db, home.path()).await;
        let new = NewInstance {
            kind: AgentType::Codex,
            slug: "work".to_owned(),
            name: "Work".to_owned(),
            color: None,
            account_mode: AccountMode::SeparateFolder,
            home_dir: Some(home.path().join("work").to_string_lossy().into_owned()),
            share_with: None,
            env: BTreeMap::new(),
        };
        let account = agent_instance_service::create(&db.conn, new).await.unwrap();
        agent_instance_service::tombstone(&db.conn, &account.id)
            .await
            .unwrap();
        let codex = Arc::new(FakeCodex::default());
        let stores = stores(data.path(), &codex);

        let record = TrustRecord {
            path: "/fixture/ws".to_owned(),
            subject: ApprovalSubject::WorkspaceTrust,
            value: "trusted".to_owned(),
            detail: None,
        };
        let error = agent_trust_revoke_core(&stores, &db, data.path(), account.id, record)
            .await
            .unwrap_err();
        assert!(matches!(error.code, AppErrorCode::InvalidInput), "{error:?}");
        assert!(codex.specs().is_empty(), "no Codex was started");
    }

    /// Answered before anything is resolved: the kind has no settings row.
    #[tokio::test]
    async fn a_kind_without_native_trust_has_no_entries_to_clear() {
        let db = fresh_in_memory_db().await;
        let data = tempfile::tempdir().unwrap();
        let stores = stores(data.path(), &Arc::new(FakeCodex::default()));
        let instance = AgentInstanceId::default_for(AgentType::Gemini);

        let records = agent_trust_list_core(&stores, &db, data.path(), instance.clone())
            .await
            .unwrap();
        assert!(records.is_empty());

        let record = TrustRecord {
            path: "/fixture/ws".to_owned(),
            subject: ApprovalSubject::WorkspaceTrust,
            value: "trusted".to_owned(),
            detail: None,
        };
        let error = agent_trust_revoke_core(&stores, &db, data.path(), instance, record)
            .await
            .unwrap_err();
        assert!(matches!(error.code, AppErrorCode::InvalidInput), "{error:?}");
    }
}
