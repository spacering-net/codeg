//! What codeg's text generators share: a commit message (`commit_message`)
//! and a pull request's title and description (`work_task::pr_text`).
//!
//! Each one is a single prompt answered on a hidden throwaway session
//! ([`crate::acp::one_shot`]), started from a button and stoppable from it.
//! They share:
//!
//! - the run registry ([`Inflight`], [`cancel`]): one entry per request id the
//!   client chose, so a stop can reach a run — even one it overtook;
//! - settings saved globally and per project folder under one `app_metadata`
//!   key each ([`load_settings`] and friends), a folder's own replacing the
//!   global ones whole, a worktree folder following its repository's;
//! - the lenient read of a saved agent selection, and the folder default
//!   agent as the last place an agent comes from;
//! - the errors a client words itself (keys under `errors.*` in each
//!   generator's own i18n namespace).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};

use codeg_protocol::agent::AgentInstanceId;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use tokio_util::sync::CancellationToken;

use crate::acp::one_shot::OneShotError;
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::db::service::{app_metadata_service, folder_service};
use crate::models::AssistantAgentConfig;

/// i18n keys of the errors both generators word themselves, each in its own
/// namespace (`CommitMessageGeneration`, `PrTextGeneration`).
pub const ERR_NO_CHANGES: &str = "errors.noChanges";
pub const ERR_NO_AGENT: &str = "errors.noAgent";
pub const ERR_EMPTY_ANSWER: &str = "errors.emptyAnswer";
pub const ERR_CANCELLED: &str = "errors.cancelled";

pub fn localized(code: AppErrorCode, key: &str, message: &str) -> AppCommandError {
    AppCommandError::new(code, message).with_i18n(key, BTreeMap::new())
}

/// A one-shot run's failure as the command reports it.
pub fn one_shot_error(e: OneShotError) -> AppCommandError {
    match e {
        OneShotError::Unavailable(message) => {
            AppCommandError::new(AppErrorCode::DependencyMissing, message)
        }
        OneShotError::Failed(message) => AppCommandError::task_execution_failed(message),
        OneShotError::Cancelled => localized(
            AppErrorCode::TaskExecutionFailed,
            ERR_CANCELLED,
            "Generation was stopped",
        ),
    }
}

// ── settings ────────────────────────────────────────────────────────────────

/// `app_metadata` key of a generator's settings: `base` for the global ones,
/// `<base>:folder:<id>` for a project folder's own.
pub fn settings_key(base: &str, folder_id: Option<i32>) -> String {
    match folder_id {
        Some(id) => format!("{base}:folder:{id}"),
        None => base.to_string(),
    }
}

/// The settings saved for a project folder, or with `None` the global ones;
/// `None` when there are none — a folder that follows the global settings.
/// An unreadable value is skipped (and logged), never an error.
pub async fn load_settings<T: DeserializeOwned>(
    conn: &sea_orm::DatabaseConnection,
    base: &str,
    folder_id: Option<i32>,
) -> Option<T> {
    let key = settings_key(base, folder_id);
    match app_metadata_service::get_value(conn, &key).await {
        Ok(Some(raw)) => serde_json::from_str(&raw)
            .map_err(|e| {
                tracing::warn!(target: "codeg_lib::text_generation", "[text-generation] unreadable settings {key}, skipped: {e}")
            })
            .ok(),
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(target: "codeg_lib::text_generation", "[text-generation] could not read settings {key}: {e}");
            None
        }
    }
}

/// What a generation in `folder_id` runs with: the folder's own settings,
/// else its repository's (a worktree folder's parent), else the global ones,
/// else the defaults.
pub async fn effective_settings<T: DeserializeOwned + Default>(
    conn: &sea_orm::DatabaseConnection,
    base: &str,
    folder_id: Option<i32>,
) -> T {
    let mut next = folder_id;
    for _ in 0..2 {
        let Some(id) = next else { break };
        if let Some(own) = load_settings(conn, base, Some(id)).await {
            return own;
        }
        next = match folder_service::get_folder_by_id(conn, id).await {
            Ok(Some(folder)) => folder.parent_id,
            _ => None,
        };
    }
    load_settings(conn, base, None).await.unwrap_or_default()
}

/// Save a project folder's own settings, or with `None` the global ones. The
/// agent selection, when there is one, must name every option its agent
/// requires.
pub async fn save_settings<T: Serialize>(
    conn: &sea_orm::DatabaseConnection,
    base: &str,
    folder_id: Option<i32>,
    agent: Option<&AssistantAgentConfig>,
    settings: &T,
) -> Result<(), AppCommandError> {
    if let Some(agent) = agent {
        agent.validate().map_err(|e| {
            AppCommandError::invalid_input("Invalid agent selection").with_detail(e)
        })?;
    }
    let raw = serde_json::to_string(settings).map_err(|e| {
        AppCommandError::invalid_input("Invalid settings").with_detail(e.to_string())
    })?;
    app_metadata_service::upsert_value(conn, &settings_key(base, folder_id), &raw)
        .await
        .map_err(AppCommandError::from)
}

/// Drop a project folder's own settings: it follows the global ones again.
pub async fn delete_settings(
    conn: &sea_orm::DatabaseConnection,
    base: &str,
    folder_id: i32,
) -> Result<(), AppCommandError> {
    app_metadata_service::delete_value(conn, &settings_key(base, Some(folder_id)))
        .await
        .map_err(AppCommandError::from)
}

/// A saved agent selection, leniently: one that no longer reads (its agent is
/// gone) reads back as `None`, without taking the rest of the settings along.
pub fn lenient_agent_config<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<AssistantAgentConfig>, D::Error> {
    let raw = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(raw.and_then(|value| serde_json::from_value(value).ok()))
}

/// An agent named on the wire — on one of its accounts (`kind@slug`), or as
/// the bare kind on its default one — leniently: an unknown one is `None`.
pub fn lenient_agent<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<AgentInstanceId>, D::Error> {
    let raw = Option::<String>::deserialize(deserializer)?;
    Ok(raw.as_deref().and_then(|raw| raw.parse().ok()))
}

/// The folder's default agent, on the account picked for it there, or its
/// repository's for a worktree folder.
pub async fn folder_default_agent(
    conn: &sea_orm::DatabaseConnection,
    folder_id: Option<i32>,
) -> Option<AgentInstanceId> {
    let mut next = folder_id;
    for _ in 0..2 {
        let id = next?;
        let Ok(Some(folder)) = folder_service::get_folder_by_id(conn, id).await else {
            return None;
        };
        if let Some(agent) = folder.default_agent_instance {
            return Some(agent);
        }
        next = folder.parent_id;
    }
    None
}

// ── runs ────────────────────────────────────────────────────────────────────

/// Stop the run started under `request_id`. Also works when the cancel
/// overtakes its own request: the run then stops as soon as it starts.
pub fn cancel(request_id: &str) {
    let mut runs = inflight().lock().unwrap_or_else(|e| e.into_inner());
    match runs.get(request_id) {
        Some(token) => token.cancel(),
        None => {
            // A tombstone for a request still on its way; consumed when it
            // registers. Ones that never arrive are cleared out before the
            // map grows past a handful of them.
            if runs.len() >= MAX_TOMBSTONES {
                runs.retain(|_, token| !token.is_cancelled());
            }
            let token = CancellationToken::new();
            token.cancel();
            runs.insert(request_id.to_string(), token);
        }
    }
}

const MAX_TOMBSTONES: usize = 64;

fn inflight() -> &'static Mutex<HashMap<String, CancellationToken>> {
    static RUNS: OnceLock<Mutex<HashMap<String, CancellationToken>>> = OnceLock::new();
    RUNS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A run's entry in the in-flight map, removed however the run ends.
pub struct Inflight {
    request_id: String,
    pub token: CancellationToken,
}

impl Inflight {
    pub fn register(request_id: &str) -> Result<Self, AppCommandError> {
        if request_id.trim().is_empty() {
            return Err(AppCommandError::invalid_input("A request id is required"));
        }
        let mut runs = inflight().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = runs.get(request_id) {
            if existing.is_cancelled() {
                runs.remove(request_id);
                return Err(localized(
                    AppErrorCode::TaskExecutionFailed,
                    ERR_CANCELLED,
                    "Generation was stopped",
                ));
            }
            return Err(AppCommandError::already_exists(
                "A generation with this request id is already running",
            ));
        }
        let token = CancellationToken::new();
        runs.insert(request_id.to_string(), token.clone());
        Ok(Self {
            request_id: request_id.to_string(),
            token,
        })
    }
}

impl Drop for Inflight {
    fn drop(&mut self) {
        let mut runs = inflight().lock().unwrap_or_else(|e| e.into_inner());
        runs.remove(&self.request_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancel_that_overtakes_its_request_stops_it_at_registration() {
        let id = format!("test-{}", uuid::Uuid::new_v4());
        cancel(&id);
        let err = Inflight::register(&id)
            .err()
            .expect("cancelled before it started");
        assert_eq!(err.i18n_key.as_deref(), Some(ERR_CANCELLED));
        // The tombstone is consumed: the id is free again.
        let run = Inflight::register(&id).expect("registers");
        drop(run);
        assert!(!inflight().lock().unwrap().contains_key(&id));
    }

    #[test]
    fn a_cancel_reaches_a_running_request() {
        let id = format!("test-{}", uuid::Uuid::new_v4());
        let run = Inflight::register(&id).expect("registers");
        assert!(Inflight::register(&id).is_err(), "one run per id");
        cancel(&id);
        assert!(run.token.is_cancelled());
    }
}
