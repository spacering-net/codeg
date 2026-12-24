pub use crate::db::service::project_todo_service::*;

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn project_todo(
    db: tauri::State<'_, crate::db::AppDatabase>,
    folder_id: i32,
    request: Request,
) -> Result<serde_json::Value, crate::app_error::AppCommandError> {
    run(&db.conn, folder_id, request)
        .await
        .map_err(crate::app_error::AppCommandError::invalid_input)
}
