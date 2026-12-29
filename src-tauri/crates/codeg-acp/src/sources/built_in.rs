//! The providers a CLI keeps itself (OpenCode, Pi), for the user to make one
//! of them a source of its own.
//!
//! Only the CLI can say which it could run on: a login, a variable and a
//! config file all count, each in the CLI's own way. So the CLI is started and
//! asked, without a session or a model call, as in a terminal: a source of one
//! provider may run on a key of the login shell's that the agent's own settings
//! don't take.

use std::collections::HashSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::acp::error::AcpError;
use crate::acp::opencode_credentials;
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::commands::acp::{
    as_in_terminal, build_runtime_env_for_agent, pi_models_in_terminal, PiCatalogStatus,
    PiModelCatalog,
};
use crate::db::AppDatabase;
use crate::models::agent::AgentType;

/// A provider the CLI has models of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltInProvider {
    /// The CLI's id of it.
    pub id: String,
    /// The CLI's name of it; its id where the CLI says none (Pi).
    pub label: String,
    /// Whose login it is, when the CLI says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

/// The providers the CLI of `kind` could run a session on now. Gives up after a
/// minute and a half.
#[codeg_macros::boxed_async]
pub async fn providers(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
) -> Result<Vec<BuiltInProvider>, AppCommandError> {
    match kind {
        AgentType::OpenCode => {
            let env = build_runtime_env_for_agent(db, kind, None, data_dir, true)
                .await
                .map_err(opencode_failed)?;
            let env = as_in_terminal(kind, env);
            let listed = opencode_credentials::providers(&env, data_dir)
                .await
                .map_err(opencode_failed)?;
            Ok(listed
                .into_iter()
                .map(|provider| BuiltInProvider {
                    id: provider.id,
                    label: provider.name,
                    account: provider.account,
                })
                .collect())
        }
        AgentType::Pi => of_pi_catalog(pi_models_in_terminal(db, data_dir).await),
        other => Err(AppCommandError::invalid_input(format!(
            "{} keeps no providers of its own",
            other.as_wire()
        ))),
    }
}

fn opencode_failed(error: AcpError) -> AppCommandError {
    match error {
        AcpError::SdkNotInstalled(why) => AppCommandError::dependency_missing(why),
        other => AppCommandError::external_command(
            "OpenCode could not list its providers",
            other.to_string(),
        ),
    }
}

/// Pi lists the models it has a key or a login for.
fn of_pi_catalog(catalog: PiModelCatalog) -> Result<Vec<BuiltInProvider>, AppCommandError> {
    let failed = |message: &str| AppCommandError::new(AppErrorCode::ExternalCommandFailed, message);
    match catalog.status {
        PiCatalogStatus::Ok => {}
        PiCatalogStatus::NotFound => {
            return Err(AppCommandError::dependency_missing("Pi is not installed"))
        }
        PiCatalogStatus::RelativePath => {
            return Err(AppCommandError::configuration_invalid(
                "Pi's folder (PI_CODING_AGENT_DIR) is a relative path, so it is another one in \
                 every workspace",
            ))
        }
        PiCatalogStatus::Failed => return Err(failed("Pi could not list its models")),
        PiCatalogStatus::TimedOut => return Err(failed("Pi did not list its models in time")),
    }
    let mut seen = HashSet::new();
    Ok(catalog
        .models
        .into_iter()
        .map(|model| model.provider)
        .filter(|provider| seen.insert(provider.clone()))
        .map(|provider| BuiltInProvider {
            label: provider.clone(),
            id: provider,
            account: None,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn catalog(status: PiCatalogStatus, models: serde_json::Value) -> PiModelCatalog {
        PiModelCatalog {
            status,
            models: serde_json::from_value(models).expect("models"),
        }
    }

    #[test]
    fn each_provider_pi_has_models_of_is_listed_once() {
        let models = json!([
            {"provider": "zai", "id": "glm-5"},
            {"provider": "anthropic", "id": "claude-opus-5"},
            {"provider": "zai", "id": "glm-5-turbo"},
        ]);
        let listed = of_pi_catalog(catalog(PiCatalogStatus::Ok, models)).expect("a list");
        assert_eq!(
            serde_json::to_value(listed).unwrap(),
            json!([
                {"id": "zai", "label": "zai"},
                {"id": "anthropic", "label": "anthropic"},
            ])
        );
        assert_eq!(
            of_pi_catalog(catalog(PiCatalogStatus::Ok, json!([]))).expect("none"),
            []
        );
    }

    /// "It has none" is only true when Pi answered.
    #[test]
    fn a_pi_that_did_not_answer_is_an_error() {
        for (status, code) in [
            (PiCatalogStatus::NotFound, "DependencyMissing"),
            (PiCatalogStatus::RelativePath, "ConfigurationInvalid"),
            (PiCatalogStatus::Failed, "ExternalCommandFailed"),
            (PiCatalogStatus::TimedOut, "ExternalCommandFailed"),
        ] {
            let error = of_pi_catalog(catalog(status, json!([]))).expect_err("no answer");
            assert_eq!(format!("{:?}", error.code), code, "{status:?}");
        }
    }

    #[tokio::test]
    async fn an_agent_with_one_provider_has_none_to_choose() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let dir = tempfile::tempdir().expect("a temp dir");
        let error = providers(&db, dir.path(), AgentType::ClaudeCode)
            .await
            .expect_err("Claude Code has one");
        assert!(matches!(error.code, AppErrorCode::InvalidInput));
    }
}
