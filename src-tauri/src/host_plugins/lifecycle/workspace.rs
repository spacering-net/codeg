use std::path::Path;
use std::sync::Arc;

use serde_json::json;

use super::{invalid, Event, HostPlugins, PathReplacement};
use crate::app_error::AppCommandError;
use crate::db::entities::folder::FolderKind;
use crate::models::FolderDetail;
use crate::web::event_bridge::EventEmitter;

impl HostPlugins {
    pub async fn workspace_open_path(
        self: &Arc<Self>,
        path: String,
    ) -> Result<String, AppCommandError> {
        self.open_path_with_events(path, &EventEmitter::Noop).await
    }

    pub(crate) async fn open_path_with_events(
        self: &Arc<Self>,
        path: String,
        emitter: &EventEmitter,
    ) -> Result<String, AppCommandError> {
        self.transform_workspace_path(Event::OpenBefore, "open the workspace", path, emitter)
            .await
    }

    pub(crate) async fn workspace_create_path(
        self: &Arc<Self>,
        path: String,
        emitter: &EventEmitter,
    ) -> Result<String, AppCommandError> {
        self.transform_workspace_path(
            Event::WorkspaceCreateBefore,
            "create the workspace",
            path,
            emitter,
        )
        .await
    }

    async fn transform_workspace_path(
        self: &Arc<Self>,
        event: Event,
        operation: &str,
        path: String,
        emitter: &EventEmitter,
    ) -> Result<String, AppCommandError> {
        self.transform(
            event,
            operation,
            emitter,
            path,
            |path| json!({ "path": path }),
            |path, source, result| {
                let updated: PathReplacement = serde_json::from_value(result).map_err(|_| {
                    invalid(format!(
                        "Plugin {source} returned an invalid workspace path"
                    ))
                })?;
                if !Path::new(&updated.path).is_absolute() || updated.path.contains('\0') {
                    return Err(invalid(format!(
                        "Plugin {source} must return an absolute workspace path"
                    )));
                }
                *path = updated.path;
                Ok(())
            },
        )
        .await
    }

    pub(crate) fn observe_workspace(
        self: &Arc<Self>,
        emitter: &EventEmitter,
        event: Event,
        folder: &FolderDetail,
    ) {
        if folder.kind == FolderKind::Regular {
            self.observe(
                emitter,
                event,
                json!({
                    "folderId": folder.id,
                    "path": folder.path,
                    "name": folder.name,
                    "parentId": folder.parent_id
                }),
            );
        }
    }
}
