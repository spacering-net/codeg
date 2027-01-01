//! Ask-user-question settings persistence — the web/Tauri-shared surface for
//! the `ask_user_question` feature toggle.
//!
//! One knob survives across restarts:
//!   * `question.enabled` — feature kill switch (**default true**). When on,
//!     `codeg-mcp` exposes the `ask_user_question` tool so an agent can block on
//!     a multiple-choice question rendered above the conversation input box.
//!
//! Default-ON deliberately diverges from delegation (default OFF). That adds a
//! tool the agent fans out unprompted, so it is opt-in; `ask_user_question`
//! only surfaces when the agent *explicitly* pauses on a decision that is
//! genuinely the user's, so it is far less intrusive and ships enabled. A user who never wants the agent to ask can turn
//! it off in settings.
//!
//! On startup `apply_persisted_question_config` reads this key from
//! `app_metadata` and pushes it into the shared [`QuestionRuntimeConfig`] that
//! MCP injection reads. On UI save, `set_question_settings_core` writes the key
//! and immediately re-applies — mirroring the feedback settings flow exactly
//! (`crate::commands::feedback`).
//!
//! And [`list_pending_questions_core`]: what was asked with it and still waits
//! for the user.

use codeg_protocol::agent::Request;
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};

use crate::acp::kept_questions::request_of;
use crate::acp::question::{QuestionConfig, QuestionRuntimeConfig};
use crate::app_error::AppCommandError;
use crate::db::service::{app_metadata_service, pending_question_service};
use crate::web::event_bridge::{emit_event, EventEmitter, QUESTION_SETTINGS_CHANGED_EVENT};

pub const KEY_QUESTION_ENABLED: &str = "question.enabled";

/// On by default (`enabled: true`) — see the module docs for why this diverges
/// from the opt-in delegation feature.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuestionSettings {
    pub enabled: bool,
}

impl Default for QuestionSettings {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl QuestionSettings {
    fn into_runtime_config(self) -> QuestionConfig {
        QuestionConfig {
            enabled: self.enabled,
        }
    }
}

/// Read the persisted key from `app_metadata`, falling back to the default
/// (enabled) for a missing or malformed value. Never errors hard — corrupt
/// persistence is treated as "no preference yet".
pub async fn load_question_settings(conn: &DatabaseConnection) -> QuestionSettings {
    let mut settings = QuestionSettings::default();
    if let Ok(Some(raw)) = app_metadata_service::get_value(conn, KEY_QUESTION_ENABLED).await {
        if let Ok(v) = raw.parse::<bool>() {
            settings.enabled = v;
        }
    }
    settings
}

/// Pull settings from the DB and push the resulting `QuestionConfig` onto the
/// shared runtime handle. Idempotent — safe on startup, after settings save, or
/// after any external write to `app_metadata`.
pub async fn apply_persisted_question_config(
    conn: &DatabaseConnection,
    config: &QuestionRuntimeConfig,
) {
    let settings = load_question_settings(conn).await;
    config.set(settings.into_runtime_config()).await;
}

/// Persist + apply + broadcast. Used by both the Tauri command and the HTTP
/// handler so the write + re-apply + notify chain lives in exactly one place.
/// The broadcast lets a conversation view (in another window / WS client)
/// converge on the new flag — a frontend-only signal would never cross windows.
pub async fn set_question_settings_core(
    conn: &DatabaseConnection,
    config: &QuestionRuntimeConfig,
    emitter: &EventEmitter,
    desired: QuestionSettings,
) -> Result<QuestionSettings, AppCommandError> {
    app_metadata_service::upsert_value(conn, KEY_QUESTION_ENABLED, &desired.enabled.to_string())
        .await
        .map_err(AppCommandError::from)?;
    config.set(desired.clone().into_runtime_config()).await;
    emit_event(emitter, QUESTION_SETTINGS_CHANGED_EVENT, &desired);
    Ok(desired)
}

/// The questions `conversation_id` asked that the user hasn't answered, the
/// oldest first, as its connection would show them: for a conversation that
/// has none. They are answered as a connection's are
/// (`conversation_request_respond`).
pub async fn list_pending_questions_core(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Vec<Request>, AppCommandError> {
    let open = pending_question_service::open_in(conn, conversation_id).await?;
    Ok(open.iter().map(request_of).collect())
}

// -------- Tauri commands -----------------------------------------------------

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn get_question_settings(
    #[cfg(feature = "tauri-runtime")] db: tauri::State<'_, crate::db::AppDatabase>,
) -> Result<QuestionSettings, AppCommandError> {
    #[cfg(feature = "tauri-runtime")]
    {
        Ok(load_question_settings(&db.conn).await)
    }
    #[cfg(not(feature = "tauri-runtime"))]
    {
        Err(AppCommandError::configuration_invalid("tauri-only command"))
    }
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn set_question_settings(
    #[cfg(feature = "tauri-runtime")] app: tauri::AppHandle,
    #[cfg(feature = "tauri-runtime")] db: tauri::State<'_, crate::db::AppDatabase>,
    #[cfg(feature = "tauri-runtime")] config: tauri::State<'_, QuestionRuntimeConfig>,
    settings: QuestionSettings,
) -> Result<QuestionSettings, AppCommandError> {
    #[cfg(feature = "tauri-runtime")]
    {
        let emitter = EventEmitter::from_app(&app);
        set_question_settings_core(&db.conn, &config, &emitter, settings).await
    }
    #[cfg(not(feature = "tauri-runtime"))]
    {
        let _ = settings;
        Err(AppCommandError::configuration_invalid("tauri-only command"))
    }
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn list_pending_questions(
    db: tauri::State<'_, crate::db::AppDatabase>,
    conversation_id: i32,
) -> Result<Vec<Request>, AppCommandError> {
    list_pending_questions_core(&db.conn, conversation_id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the page draws the card, with no connection to ask.
    #[tokio::test]
    async fn an_open_question_is_listed_as_a_request_until_it_is_settled() {
        use crate::acp::question::{QuestionOption, QuestionSpec};
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
        use codeg_protocol::agent::{RequestPayload, ResponseRoute};

        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/asks").await;
        let id = seed_conversation(&db, folder, crate::models::AgentType::Codex).await;
        let option = |label: &str| QuestionOption {
            label: label.to_owned(),
            description: String::new(),
        };
        let questions = vec![QuestionSpec {
            id: "one".to_owned(),
            question: "Which?".to_owned(),
            header: "Pick".to_owned(),
            multi_select: false,
            options: vec![option("A"), option("B")],
            is_secret: false,
            allow_other: true,
        }];
        let asked = serde_json::to_string(&questions).unwrap();
        let question = pending_question_service::new_id();
        pending_question_service::ask(&db.conn, &question, id, asked, None)
            .await
            .unwrap();
        pending_question_service::detach(&db.conn, &question).await.unwrap();

        let listed = list_pending_questions_core(&db.conn, id).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].request_id.as_str(), question);
        assert_eq!(listed[0].response_route, ResponseRoute::Message);
        assert!(listed[0].outlives_turn);
        let RequestPayload::Question { questions: shown } = &listed[0].payload else {
            panic!("{listed:?}");
        };
        assert_eq!(shown, &questions);

        pending_question_service::close(&db.conn, &question).await.unwrap();
        assert!(list_pending_questions_core(&db.conn, id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn load_returns_default_enabled_when_unset() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let settings = load_question_settings(&db.conn).await;
        assert!(settings.enabled, "ask_user_question defaults ON");
    }

    #[tokio::test]
    async fn set_then_load_round_trip_and_runtime_applied() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let config = QuestionRuntimeConfig::new();
        let saved = set_question_settings_core(
            &db.conn,
            &config,
            &EventEmitter::Noop,
            QuestionSettings { enabled: false },
        )
        .await
        .unwrap();
        assert!(!saved.enabled);

        let loaded = load_question_settings(&db.conn).await;
        assert!(!loaded.enabled);
        assert!(!config.is_enabled().await);
    }

    #[tokio::test]
    async fn apply_persisted_pushes_db_value_onto_runtime() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        app_metadata_service::upsert_value(&db.conn, KEY_QUESTION_ENABLED, "false")
            .await
            .unwrap();
        let config = QuestionRuntimeConfig::new();
        // Default runtime is disabled; applying the persisted "false" keeps it off.
        apply_persisted_question_config(&db.conn, &config).await;
        assert!(!config.is_enabled().await);
    }
}
