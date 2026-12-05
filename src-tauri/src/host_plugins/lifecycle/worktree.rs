use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use serde_json::json;

use super::{invalid, Event, PathReplacement};
use crate::app_error::AppCommandError;
use crate::web::event_bridge::EventEmitter;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum WorktreeOrigin {
    Workspace,
    Automation,
    Task,
    Cli,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Worktree<'a> {
    pub folder_id: Option<i32>,
    pub repository_path: &'a str,
    pub path: &'a str,
    pub branch: Option<&'a str>,
    pub origin: WorktreeOrigin,
}

impl Worktree<'_> {
    pub(crate) async fn destination(
        &self,
        emitter: &EventEmitter,
    ) -> Result<String, AppCommandError> {
        let Some(host) = emitter.host_plugins() else {
            return Ok(self.path.to_owned());
        };
        host.transform(
            Event::WorktreeCreateBefore,
            "prepare the worktree",
            emitter,
            self.path.to_owned(),
            |path| json!(Worktree { path, ..*self }),
            |path, source, result| {
                let updated: PathReplacement = serde_json::from_value(result).map_err(|_| {
                    invalid(format!("Plugin {source} returned an invalid worktree path"))
                })?;
                if updated.path != *path {
                    *path = validate_worktree_destination(&updated.path, self.repository_path)
                        .map_err(|error| {
                            invalid(format!(
                                "Plugin {source} returned an invalid worktree destination"
                            ))
                            .with_detail(error)
                        })?;
                }
                Ok(())
            },
        )
        .await
    }

    pub(crate) fn observe(self, emitter: &EventEmitter, event: Event) {
        if let Some(host) = emitter.host_plugins() {
            host.observe(emitter, event, json!(self));
        }
    }
}

pub(super) fn validate_worktree_destination(
    path: &str,
    repository: &str,
) -> Result<String, String> {
    let destination = Path::new(path);
    if !destination.is_absolute()
        || path.contains('\0')
        || destination
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("Use an absolute path without parent-directory segments".into());
    }
    let in_git_dir = |path: &Path| {
        path.components().any(|component| {
            matches!(component, Component::Normal(name) if
                name.to_str().is_some_and(|name| name.eq_ignore_ascii_case(".git")))
        })
    };
    if in_git_dir(destination) {
        return Err("The destination is inside a .git directory".into());
    }
    match destination.symlink_metadata() {
        Ok(_) => return Err("The destination already exists".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    // Canonicalize the first existing ancestor so a symlink can neither send
    // Git into its own metadata nor make an existing location appear unused.
    let mut parent = destination
        .parent()
        .ok_or("The destination needs a parent directory")?;
    let parent = loop {
        match parent.canonicalize() {
            Ok(resolved) if resolved.is_dir() => break (parent, resolved),
            Ok(_) => return Err("The destination parent must be a directory".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                parent = parent
                    .parent()
                    .ok_or("The destination needs an existing ancestor")?;
            }
            Err(error) => return Err(error.to_string()),
        }
    };
    let suffix = destination
        .strip_prefix(parent.0)
        .map_err(|error| error.to_string())?;
    let resolved: PathBuf = parent.1.join(suffix);
    let repository = Path::new(repository)
        .canonicalize()
        .map_err(|error| error.to_string())?;
    if repository.starts_with(&resolved) || in_git_dir(&resolved) {
        return Err(
            "Choose a destination outside Git metadata and away from the source checkout".into(),
        );
    }
    let resolved = crate::paths::simplify_verbatim_path(&resolved);
    resolved
        .into_os_string()
        .into_string()
        .map_err(|_| "The destination is not UTF-8".into())
}
