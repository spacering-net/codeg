//! Conversations whose source stopped working: the card, the list of them and
//! the answer to one, over [`crate::sources::stops`] (which the web handlers
//! call themselves).

use codeg_protocol::agent::{ConversationStop, StopAction, StopAnswered, StopRef};

use crate::app_error::AppCommandError;
use crate::db::AppDatabase;
use crate::sources::stops;

#[tauri::command]
pub async fn conversation_stop_get(
    conversation_id: i32,
) -> Result<Option<ConversationStop>, AppCommandError> {
    stops::view(conversation_id).await
}

#[tauri::command]
pub async fn conversation_stops_list(
    db: tauri::State<'_, AppDatabase>,
) -> Result<Vec<ConversationStop>, AppCommandError> {
    stops::list(&db).await
}

#[tauri::command]
pub async fn source_stop_answer(
    conversation_id: i32,
    attempt_id: String,
    action: StopAction,
    remember: bool,
    others: Vec<StopRef>,
) -> Result<Vec<StopAnswered>, AppCommandError> {
    stops::answer(conversation_id, attempt_id, action, remember, others).await
}
