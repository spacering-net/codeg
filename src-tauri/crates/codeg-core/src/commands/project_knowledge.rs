use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::db::service::folder_service;

pub use codeg_protocol::acp::delegation::transport::{
    KnowledgeKind as Kind, KnowledgeRequest as Request,
};

#[codeg_macros::boxed_async]
pub async fn run(
    db: &DatabaseConnection,
    data_dir: &Path,
    folder_id: i32,
    request: Request,
) -> Result<Value, String> {
    let folder = folder_service::get_folder_by_id(db, folder_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or("Project folder no longer exists")?;
    if folder.kind != crate::db::entities::folder::FolderKind::Regular {
        return Err("This conversation has no project folder".into());
    }
    let (project_id, project_path) = match folder.parent_id {
        Some(parent_id) => {
            let parent = folder_service::get_folder_by_id(db, parent_id)
                .await
                .map_err(|error| error.to_string())?
                .ok_or("Project folder no longer exists")?;
            (parent.id, parent.path)
        }
        None => (folder.id, folder.path),
    };
    let root = data_dir
        .join("project-knowledge")
        .join(project_id.to_string());
    let repo_root = Path::new(&project_path).join(".codeg").join("knowledge");
    tokio::task::spawn_blocking(move || execute(&root, &repo_root, request))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

/// One kind's entries live either in the local `root` or, once the kind is
/// listed in `<repo>/.sync`, in the project repository under `repo`. The
/// marker is committed, so every machine that pulls the repo reads the
/// repository copy while its own older local copy just sits there unused
/// until the entries land in it too — the list therefore merges both
/// directories instead of trusting the marker alone.
fn execute(local: &Path, repo: &Path, request: Request) -> std::io::Result<Value> {
    let kind = match &request {
        Request::List { kind, .. }
        | Request::Read { kind, .. }
        | Request::Save { kind, .. }
        | Request::Delete { kind, .. }
        | Request::SetRepoMode { kind, .. } => *kind,
    };
    let (name, extension) = kind.location();
    let file_in = |root: &Path, id: Uuid| root.join(name).join(format!("{id}.{extension}"));
    let invalid = |message| std::io::Error::new(std::io::ErrorKind::InvalidInput, message);
    let not_found = || std::io::Error::new(std::io::ErrorKind::NotFound, "entity not found");
    match request {
        Request::SetRepoMode { enabled, .. } => {
            let _guard = lock_project(local)?;
            if !enabled && !repo_lists(repo, name)? {
                return Ok(json!({ "repoMode": false, "moved": 0 }));
            }
            let _repo_guard = lock_project(repo)?;
            let mut kinds = read_sync(repo)?;
            let was_on = kinds.iter().any(|listed| listed == name);
            if !enabled && !was_on {
                return Ok(json!({ "repoMode": false, "moved": 0 }));
            }
            let (source, target) = if enabled {
                (local, repo)
            } else {
                (repo, local)
            };
            let sources = knowledge_files(&source.join(name), extension)?;
            let mut moved = 0;
            if enabled {
                write_repo_gitignore(repo)?;
            }
            for (id, path) in &sources {
                let target = file_in(target, *id);
                // A switch transfers authority from the current live store.
                // When already on, only collect entries still local-only.
                if enabled && was_on {
                    match fs::symlink_metadata(&target) {
                        Ok(meta) if meta.is_file() => continue,
                        Ok(_) => return Err(invalid("Repository knowledge entry is not a file")),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error),
                    }
                }
                let mut file = fs::File::open(path)?;
                let modified = file.metadata()?.modified()?;
                write_atomic(&target, |output| {
                    std::io::copy(&mut file, output)?;
                    output.set_times(fs::FileTimes::new().set_modified(modified))
                })?;
                moved += 1;
            }
            if enabled && !was_on {
                kinds.push(name.to_string());
            } else if !enabled {
                kinds.retain(|listed| listed != name);
            }
            if enabled != was_on {
                write_sync(repo, &kinds)?;
            }
            // Keep the source authoritative until all copies and the marker
            // have been written. If cleanup fails, any leftovers are shadows.
            if enabled {
                for (_, path) in sources {
                    remove_if_exists(&path)?;
                }
            }
            Ok(json!({ "repoMode": enabled, "moved": moved }))
        }
        Request::List { query, offset, .. } => {
            let query = query.unwrap_or_default().trim().to_lowercase();
            let on_repo = repo_lists(repo, name)?;
            let mut entries = Vec::new();
            let mut seen = HashSet::new();
            for (root, in_repo) in [
                (if on_repo { repo } else { local }, on_repo),
                (if on_repo { local } else { repo }, !on_repo),
            ] {
                for (id, path) in knowledge_files(&root.join(name), extension)? {
                    if seen.contains(&id) {
                        continue;
                    }
                    let (body, updated) = match read(&path) {
                        Ok(value) => value,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(error) => return Err(error),
                    };
                    seen.insert(id);
                    if query.is_empty() || body.to_lowercase().contains(&query) {
                        let title: String = title(&body, kind).chars().take(160).collect();
                        let (state, state_label) = plan_state(&body, kind);
                        entries.push((
                            id,
                            updated,
                            title,
                            in_repo,
                            state,
                            state_label.map(str::to_owned),
                        ));
                    }
                }
            }
            entries.sort_unstable_by_key(|(id, updated, ..)| (std::cmp::Reverse(*updated), *id));
            let offset = offset.unwrap_or_default();
            let next = offset.saturating_add(50);
            let next_offset = (next < entries.len()).then_some(next);
            let entries: Vec<_> = entries
                .into_iter()
                .skip(offset)
                .take(50)
                .map(|(id, updated, title, in_repo, state, state_label)| {
                    json!({
                        "id": id, "title": title, "updatedAt": updated, "inRepo": in_repo,
                        "state": state, "stateLabel": state_label
                    })
                })
                .collect();
            Ok(json!({ "entries": entries, "nextOffset": next_offset, "repoMode": on_repo }))
        }
        Request::Read { id, .. } => {
            let (path, _) = locate(local, Some(repo), kind, id, repo_lists(repo, name)?)?
                .ok_or_else(not_found)?;
            entry(&path, kind, id)
        }
        Request::Save {
            id,
            title: requested_title,
            body,
            expected,
            ..
        } => {
            let body = match requested_title {
                Some(requested_title) => {
                    let requested_title = requested_title.trim();
                    if requested_title.is_empty()
                        || requested_title.contains(['\r', '\n'])
                        || requested_title.chars().count() > 160
                    {
                        return Err(invalid(
                            "Title must be one non-empty line of at most 160 characters",
                        ));
                    }
                    body_with_title(kind, requested_title, &body, expected.as_deref())
                }
                None => body,
            };
            if body.trim().is_empty() || body.len() > 128 * 1024 {
                return Err(invalid("Content must be non-empty and at most 128 KiB"));
            }
            let _guard = lock_project(local)?;
            let repo_guard = lock_existing_repo(repo)?;
            let on_repo = repo_guard.is_some() && repo_lists(repo, name)?;
            let locked_repo = repo_guard.as_ref().map(|_| repo);
            let entry_id = id.unwrap_or_else(Uuid::new_v4);
            let path = match locate(local, locked_repo, kind, entry_id, on_repo)? {
                Some((path, _)) => path,
                None if id.is_some() => return Err(not_found()),
                // New entries follow the marker; the repository directory is
                // missing only when git has not brought it in yet, and this
                // machine writing it is how the copy arrives.
                None => file_in(if on_repo { repo } else { local }, entry_id),
            };
            if id.is_some() {
                check_expected(&path, expected.as_deref())?;
            }
            write_atomic(&path, |file| file.write_all(body.as_bytes()))?;
            entry(&path, kind, entry_id)
        }
        Request::Delete { id, expected, .. } => {
            let _guard = lock_project(local)?;
            let repo_guard = lock_existing_repo(repo)?;
            let on_repo = repo_guard.is_some() && repo_lists(repo, name)?;
            let locked_repo = repo_guard.as_ref().map(|_| repo);
            let (path, in_repo) =
                locate(local, locked_repo, kind, id, on_repo)?.ok_or_else(not_found)?;
            check_expected(&path, expected.as_deref())?;
            // If shadow cleanup fails, leave the live copy in place so a
            // retry still checks the same body.
            if let Some(shadow_root) = if in_repo { Some(local) } else { locked_repo } {
                remove_if_exists(&file_in(shadow_root, id))?;
            }
            fs::remove_file(&path)?;
            Ok(json!({ "deleted": true }))
        }
    }
}

/// Where an entry lives: the directory the marker lists wins; the copy in
/// the other one is a shadow from before this machine moved in (or synced).
fn locate(
    local: &Path,
    repo: Option<&Path>,
    kind: Kind,
    id: Uuid,
    on_repo: bool,
) -> std::io::Result<Option<(PathBuf, bool)>> {
    let (name, extension) = kind.location();
    let local = (Some(local), false);
    let repo = (repo, true);
    let roots = if on_repo {
        [repo, local]
    } else {
        [local, repo]
    };
    for (root, in_repo) in roots {
        if let Some(root) = root {
            let path = root.join(name).join(format!("{id}.{extension}"));
            if path.try_exists()? {
                return Ok(Some((path, in_repo)));
            }
        }
    }
    Ok(None)
}

fn knowledge_files(dir: &Path, extension: &str) -> std::io::Result<Vec<(Uuid, PathBuf)>> {
    let files = match fs::read_dir(dir) {
        Ok(files) => files,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut entries = Vec::new();
    for item in files {
        let item = item?;
        let path = item.path();
        if let Some(id) = id_of(&path, extension) {
            if item.file_type()?.is_file() {
                entries.push((id, path));
            }
        }
    }
    Ok(entries)
}

fn id_of(path: &Path, extension: &str) -> Option<Uuid> {
    (path.extension().and_then(|e| e.to_str()) == Some(extension))
        .then(|| path.file_stem())
        .flatten()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| Uuid::parse_str(stem).ok())
}

fn remove_if_exists(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Whether `name` ("notes" / "plans") is listed in the repository's marker.
fn repo_lists(repo: &Path, name: &str) -> std::io::Result<bool> {
    Ok(read_sync(repo)?.iter().any(|listed| listed == name))
}

fn read_sync(repo: &Path) -> std::io::Result<Vec<String>> {
    let text = match fs::read_to_string(repo.join(".sync")) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    // trim_end_matches('\r'): git checkout with core.autocrlf turns the file
    // into CRLF lines, and a marker row must still match the directory name.
    Ok(text
        .lines()
        .map(|line| line.trim_end_matches('\r').to_string())
        .collect())
}

fn write_sync(repo: &Path, kinds: &[String]) -> std::io::Result<()> {
    let path = repo.join(".sync");
    if kinds.is_empty() {
        return remove_if_exists(&path);
    }
    write_atomic(&path, |file| {
        file.write_all((kinds.join("\n") + "\n").as_bytes())
    })
}

/// Keep the lock file and atomic-write temporaries out of git status.
fn write_repo_gitignore(repo: &Path) -> std::io::Result<()> {
    let path = repo.join(".gitignore");
    let mut text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let mut changed = false;
    for rule in [".lock", ".tmp*"] {
        if !text.lines().any(|line| line.trim_end() == rule) {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(rule);
            text.push('\n');
            changed = true;
        }
    }
    if changed {
        write_atomic(&path, |file| file.write_all(text.as_bytes()))?;
    }
    Ok(())
}

fn write_atomic(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    write(temp.as_file_mut())?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// Mutations lock local first, then any repository they may write to.
fn lock_existing_repo(repo: &Path) -> std::io::Result<Option<fs::File>> {
    if repo.try_exists()? {
        return lock_project(repo).map(Some);
    }
    Ok(None)
}

fn lock_project(root: &Path) -> std::io::Result<fs::File> {
    fs::create_dir_all(root)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".lock"))?;
    lock.lock()?;
    Ok(lock)
}

fn read(path: &Path) -> std::io::Result<(String, DateTime<Utc>)> {
    use std::io::Read;
    let file = fs::File::open(path)?;
    let updated = file.metadata()?.modified()?.into();
    let mut body = String::new();
    file.take(128 * 1024 + 1).read_to_string(&mut body)?;
    if body.len() > 128 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Project knowledge is larger than 128 KiB",
        ));
    }
    Ok((body, updated))
}

fn body_with_title(kind: Kind, title: &str, body: &str, expected: Option<&str>) -> String {
    let prefix = if kind == Kind::Plan { "# " } else { "" };
    let heading = format!("{prefix}{title}");
    let (first, rest) = body
        .trim_start()
        .split_once('\n')
        .unwrap_or((body.trim_start(), ""));
    let has_previous_heading = expected.is_some_and(|previous| {
        let previous_first = previous.trim_start().lines().next().unwrap_or("");
        previous_first.trim() == first.trim() && previous_first.trim().starts_with(prefix)
    });
    let content = if first.trim() == heading || has_previous_heading {
        rest.strip_prefix("\r\n")
            .or_else(|| rest.strip_prefix('\n'))
            .unwrap_or(rest)
    } else {
        body
    };
    if content.trim().is_empty() {
        heading
    } else {
        format!("{heading}\n\n{content}")
    }
}

fn title(body: &str, kind: Kind) -> &str {
    let first = body
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim();
    if kind == Kind::Plan {
        first.strip_prefix("# ").unwrap_or(first)
    } else {
        first
    }
}

fn entry(path: &Path, kind: Kind, id: Uuid) -> std::io::Result<Value> {
    let (body, updated) = read(path)?;
    let (state, state_label) = plan_state(&body, kind);
    Ok(json!({
        "id": id, "title": title(&body, kind), "body": body, "updatedAt": updated,
        "state": state, "stateLabel": state_label
    }))
}

fn plan_state(body: &str, kind: Kind) -> (Option<&'static str>, Option<&str>) {
    if kind != Kind::Plan {
        return (None, None);
    }
    let mut lines = body.lines().map(str::trim).filter(|line| !line.is_empty());
    let label = lines.nth(1).and_then(|line| {
        let (key, label) = line.split_once([':', '：'])?;
        let label = label.trim();
        ((key.trim() == "状态" || key.trim().eq_ignore_ascii_case("status")) && !label.is_empty())
            .then_some(label)
    });
    let state = match label.map(str::to_ascii_lowercase).as_deref() {
        None | Some("todo" | "待办" | "待执行" | "pending") => "todo",
        Some("doing" | "进行" | "执行中" | "in progress" | "active") => "doing",
        Some("done" | "完成" | "已完成" | "completed") => "done",
        Some("dropped" | "废弃" | "已废弃" | "暂停" | "cancelled" | "wontfix") => "dropped",
        Some(_) => "unknown",
    };
    (Some(state), label)
}

fn check_expected(path: &Path, expected: Option<&str>) -> std::io::Result<()> {
    let (body, _) = read(path)?;
    if expected.is_some_and(|expected| expected != body) {
        return Err(std::io::Error::other(
            "This entry changed. Read the latest version before editing.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_state_uses_only_the_first_nonempty_line_after_the_title() {
        for (state, labels) in [
            ("todo", &["todo", "待办", "待执行", "pending"][..]),
            (
                "doing",
                &["doing", "进行", "执行中", "in progress", "active"],
            ),
            ("done", &["done", "完成", "已完成", "completed"]),
            (
                "dropped",
                &["dropped", "废弃", "已废弃", "暂停", "cancelled", "wontfix"],
            ),
            ("unknown", &["等待评审", "Blocked: review"]),
        ] {
            for label in labels {
                for prefix in ["状态：", "状态:", "Status：", "Status:"] {
                    let body = format!("# Release plan\r\n \r\n{prefix} {label} \r\n");
                    assert_eq!(
                        plan_state(&body, Kind::Plan),
                        (Some(state), Some(*label)),
                        "{body:?}"
                    );
                }
            }
        }
        for body in [
            "# Release plan",
            "# Release plan\nStatus: ",
            "# Release plan\n## Steps\n状态：已完成",
        ] {
            assert_eq!(
                plan_state(body, Kind::Plan),
                (Some("todo"), None),
                "{body:?}"
            );
        }
        assert_eq!(
            plan_state("# Release plan\nStatus: DONE", Kind::Plan),
            (Some("done"), Some("DONE"))
        );
        assert_eq!(plan_state("Note\nStatus: done", Kind::Note), (None, None));
    }

    /// A repository root no kind was ever moved into, so every request below
    /// keeps behaving exactly as the local-only storage it was before.
    fn quiet_repo() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn explicit_titles_are_shared_by_save_read_and_list() {
        let directory = tempfile::tempdir().unwrap();
        let repo = quiet_repo();
        for (kind, content, initial_body, renamed_body, state) in [
            (
                "note",
                "Keep the existing draft.",
                "Recovery\n\nKeep the existing draft.",
                "Recovery checks\n\nKeep the existing draft.",
                None,
            ),
            (
                "plan",
                "Status: active\n\nKeep the existing draft.",
                "# Recovery\n\nStatus: active\n\nKeep the existing draft.",
                "# Recovery checks\n\nStatus: active\n\nKeep the existing draft.",
                Some("doing"),
            ),
        ] {
            let save = |arguments| {
                execute(
                    directory.path(),
                    repo.path(),
                    serde_json::from_value(arguments).unwrap(),
                )
                .unwrap()
            };
            let entry = save(json!({
                "action": "save", "kind": kind, "title": "Recovery",
                "body": content
            }));
            assert_eq!(entry["title"], "Recovery");
            assert_eq!(entry["body"], initial_body);

            let entry = save(json!({
                "action": "save", "kind": kind, "id": entry["id"],
                "title": "Recovery checks", "body": entry["body"], "expected": entry["body"]
            }));
            let read = save(json!({ "action": "read", "kind": kind, "id": entry["id"] }));
            assert_eq!(read["title"], "Recovery checks");
            assert_eq!(read["body"], renamed_body);

            let list = save(json!({ "action": "list", "kind": kind, "query": "Recovery checks" }));
            assert_eq!(list["entries"][0]["title"], "Recovery checks");
            assert_eq!(list["entries"][0]["inRepo"], false);
            assert_eq!(list["repoMode"], false);
            for result in [&entry, &read, &list["entries"][0]] {
                assert_eq!(result["state"], json!(state));
                assert_eq!(result["stateLabel"], json!(state.map(|_| "active")));
            }
        }
    }

    #[test]
    fn plan_is_a_markdown_file_and_stale_edits_are_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let repo = quiet_repo();
        let other_repo = quiet_repo();
        let body = "# Release plan\n\n- [ ] Verify offline recovery";
        let saved = execute(
            directory.path(),
            repo.path(),
            Request::Save {
                kind: Kind::Plan,
                id: None,
                title: None,
                body: body.into(),
                expected: None,
            },
        )
        .unwrap();
        let id = saved["id"].as_str().unwrap().parse().unwrap();
        let file = directory.path().join("plans").join(format!("{id}.md"));
        assert_eq!(fs::read_to_string(&file).unwrap(), body);
        assert!(execute(
            other.path(),
            other_repo.path(),
            Request::Read {
                kind: Kind::Plan,
                id
            }
        )
        .is_err());
        assert!(execute(
            directory.path(),
            repo.path(),
            Request::Delete {
                kind: Kind::Plan,
                id,
                expected: Some("stale".into()),
            }
        )
        .is_err());
        execute(
            directory.path(),
            repo.path(),
            Request::Delete {
                kind: Kind::Plan,
                id,
                expected: Some(body.into()),
            },
        )
        .unwrap();
        assert!(!file.exists());
    }

    #[test]
    fn repo_mode_moves_entries_in_and_copies_them_back() {
        let local = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let relist = |root: &Path, repo: &Path| {
            execute(
                root,
                repo,
                Request::List {
                    kind: Kind::Note,
                    query: None,
                    offset: None,
                },
            )
            .unwrap()
        };
        let saved = execute(
            local.path(),
            repo.path(),
            Request::Save {
                kind: Kind::Note,
                id: None,
                title: None,
                body: "Shared decision".into(),
                expected: None,
            },
        )
        .unwrap();
        let id: Uuid = saved["id"].as_str().unwrap().parse().unwrap();
        let local_file = local.path().join("notes").join(format!("{id}.txt"));
        let repo_file = repo.path().join("notes").join(format!("{id}.txt"));

        let moved = execute(
            local.path(),
            repo.path(),
            Request::SetRepoMode {
                kind: Kind::Note,
                enabled: true,
            },
        )
        .unwrap();
        assert_eq!(moved["moved"], 1);
        assert!(repo_file.exists());
        assert!(!local_file.exists());
        assert!(fs::read_to_string(repo.path().join(".gitignore"))
            .unwrap()
            .contains(".lock"));
        let listed = relist(local.path(), repo.path());
        assert_eq!(listed["repoMode"], true);
        assert_eq!(listed["entries"][0]["inRepo"], true);

        // An edit of a repository-mode entry writes the repository file.
        execute(
            local.path(),
            repo.path(),
            Request::Save {
                kind: Kind::Note,
                id: Some(id),
                title: None,
                body: "Shared decision v2".into(),
                expected: Some("Shared decision".into()),
            },
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&repo_file).unwrap(),
            "Shared decision v2"
        );

        // Switching off copies back and leaves the repository copy for the
        // next `git add`.
        execute(
            local.path(),
            repo.path(),
            Request::SetRepoMode {
                kind: Kind::Note,
                enabled: false,
            },
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&local_file).unwrap(),
            "Shared decision v2"
        );
        assert!(repo_file.exists());
        let listed = relist(local.path(), repo.path());
        assert_eq!(listed["entries"][0]["inRepo"], false);

        // Deleting removes both the live entry and the shadow copy, or the
        // entry would resurface on the next merge.
        execute(
            local.path(),
            repo.path(),
            Request::Delete {
                kind: Kind::Note,
                id,
                expected: Some("Shared decision v2".into()),
            },
        )
        .unwrap();
        assert!(!local_file.exists());
        assert!(!repo_file.exists());
    }

    #[test]
    fn a_machine_that_never_switched_reads_the_committed_repository_copy() {
        let local = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        fs::create_dir_all(repo.path().join("notes")).unwrap();
        fs::write(
            repo.path().join("notes").join(format!("{id}.txt")),
            "From a teammate",
        )
        .unwrap();
        fs::write(repo.path().join(".sync"), "notes\n").unwrap();
        // The same machine still has its older local copy of the entry.
        fs::create_dir_all(local.path().join("notes")).unwrap();
        fs::write(
            local.path().join("notes").join(format!("{id}.txt")),
            "Mine first",
        )
        .unwrap();

        let list = execute(
            local.path(),
            repo.path(),
            Request::List {
                kind: Kind::Note,
                query: None,
                offset: None,
            },
        )
        .unwrap();
        assert_eq!(list["repoMode"], true);
        assert_eq!(list["entries"][0]["inRepo"], true);
        let read = execute(
            local.path(),
            repo.path(),
            Request::Read {
                kind: Kind::Note,
                id,
            },
        )
        .unwrap();
        assert_eq!(read["body"], "From a teammate");
    }

    #[test]
    fn switching_stores_uses_the_live_body_regardless_of_mtime() {
        let local = quiet_repo();
        let repo = quiet_repo();
        let id = Uuid::new_v4();
        let local_file = local.path().join("notes").join(format!("{id}.txt"));
        let repo_file = repo.path().join("notes").join(format!("{id}.txt"));
        let write =
            |path: &Path, body: &str, mtime: u64| {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, body).unwrap();
                fs::File::options()
                    .write(true)
                    .open(path)
                    .unwrap()
                    .set_times(fs::FileTimes::new().set_modified(
                        std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime),
                    ))
                    .unwrap();
            };
        let request = |request| execute(local.path(), repo.path(), request);
        let toggle = |enabled| {
            request(Request::SetRepoMode {
                kind: Kind::Note,
                enabled,
            })
            .unwrap()
        };
        write(&local_file, "stale local", 1_700_000_100);
        write(&repo_file, "active repo", 1_700_000_000);
        fs::write(repo.path().join(".sync"), "notes\n").unwrap();
        let listed = request(Request::List {
            kind: Kind::Note,
            query: Some("stale".into()),
            offset: None,
        })
        .unwrap();
        assert_eq!(listed["entries"], json!([]));

        toggle(false);
        assert_eq!(fs::read_to_string(&local_file).unwrap(), "active repo");
        assert_eq!(fs::read_to_string(&repo_file).unwrap(), "active repo");
        write(&local_file, "active local", 1_699_999_900);
        toggle(true);
        assert_eq!(fs::read_to_string(&repo_file).unwrap(), "active local");
        assert!(!local_file.exists());
    }

    #[test]
    fn failed_shadow_cleanup_leaves_the_live_entry() {
        let local = quiet_repo();
        let repo = quiet_repo();
        let id = Uuid::new_v4();
        let local_file = local.path().join("notes").join(format!("{id}.txt"));
        fs::create_dir_all(local_file.parent().unwrap()).unwrap();
        fs::write(&local_file, "live body").unwrap();
        fs::create_dir_all(repo.path().join("notes").join(format!("{id}.txt"))).unwrap();

        assert!(execute(
            local.path(),
            repo.path(),
            Request::Delete {
                kind: Kind::Note,
                id,
                expected: Some("live body".into()),
            }
        )
        .is_err());
        assert_eq!(fs::read_to_string(&local_file).unwrap(), "live body");
    }

    #[test]
    fn switching_off_a_kind_that_never_moved_in_is_a_no_op() {
        let local = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let done = execute(
            local.path(),
            repo.path(),
            Request::SetRepoMode {
                kind: Kind::Note,
                enabled: false,
            },
        )
        .unwrap();
        assert_eq!(done["moved"], 0);
        assert_eq!(fs::read_dir(repo.path()).unwrap().count(), 0);
    }
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn project_knowledge(
    app: tauri::AppHandle,
    db: tauri::State<'_, crate::db::AppDatabase>,
    folder_id: i32,
    request: Request,
) -> Result<Value, crate::app_error::AppCommandError> {
    use tauri::Manager;
    let fallback = app
        .path()
        .app_data_dir()
        .map_err(|error| crate::app_error::AppCommandError::invalid_input(error.to_string()))?;
    run(
        &db.conn,
        &crate::paths::resolve_effective_data_dir(&fallback),
        folder_id,
        request,
    )
    .await
    .map_err(crate::app_error::AppCommandError::invalid_input)
}
