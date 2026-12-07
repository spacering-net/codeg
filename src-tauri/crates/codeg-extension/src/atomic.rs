//! Atomic file writes and directory moves (plan §10.3 "锁、原子写入沿用
//! v2.2").
//!
//! Every file the extension system writes goes through here: a temporary file
//! next to the target, written, flushed to disk, renamed over the target, and
//! the directory flushed (Unix). A reader sees the old file or the new one,
//! never half of one, and a crash leaves one or the other.
//!
//! These functions take no lock; the caller holds the one the data needs
//! (`extensions.lock` for records). They are blocking; call them from
//! `spawn_blocking` in async code.
//!
//! Files holding secrets use [`write_private_file`]: its temporary file is
//! created owner-only from the start through [`crate::platform`] (Unix 0600,
//! Windows a protected DACL for the current user alone), never created with
//! default permissions and tightened later.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::platform;

/// The temporary file used while writing `path`: a hidden sibling with a
/// random suffix.
fn temp_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    path.with_file_name(format!(
        ".{name}.codeg-{}.tmp",
        uuid::Uuid::new_v4().simple()
    ))
}

fn parent_of(path: &Path) -> io::Result<&Path> {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} has no parent directory", path.display()),
            )
        })
}

/// Writes `bytes` to a temporary sibling made by `create`, flushes it,
/// renames it over `path` and flushes the directory; removes the temporary
/// file when anything fails.
fn write_via_temp(
    path: &Path,
    bytes: &[u8],
    create: impl FnOnce(&Path) -> io::Result<fs::File>,
) -> io::Result<()> {
    let parent = parent_of(path)?;
    let temp = temp_path(path);
    let result = write_and_rename(&temp, path, parent, bytes, create);
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn write_and_rename(
    temp: &Path,
    path: &Path,
    parent: &Path,
    bytes: &[u8],
    create: impl FnOnce(&Path) -> io::Result<fs::File>,
) -> io::Result<()> {
    let mut file = create(temp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    rename(temp, path)?;
    sync_dir(parent)
}

/// Replaces `path` with `bytes` atomically. A new file gets the default
/// permissions; the parent directory must exist.
pub fn write_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_via_temp(path, bytes, |temp| {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(temp)
    })
}

/// Replaces `path` with `bytes` atomically, the file readable and writable
/// by the current user only from the moment it exists (the temporary file is
/// created through [`platform::create_private_file`]). The parent directory
/// must exist; create it with [`platform::create_private_dir_all`] when it
/// holds secrets too.
pub fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_via_temp(path, bytes, |temp| {
        platform::create_private_file(temp).map_err(io::Error::other)
    })
}

/// `value` as pretty JSON with a final newline, written with [`write_file`].
pub fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> io::Result<()> {
    write_file(path, &json_bytes(value)?)
}

/// `value` as pretty JSON with a final newline, written with
/// [`write_private_file`].
pub fn write_private_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> io::Result<()> {
    write_private_file(path, &json_bytes(value)?)
}

fn json_bytes<T: Serialize + ?Sized>(value: &T) -> io::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// The file's bytes, or `None` when it does not exist (never decide that
/// with a separate existence check: the file can appear or vanish in
/// between).
pub fn read_if_exists(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Flushes a directory's entries to disk (after a create, rename or remove
/// inside it). Unix only; elsewhere a no-op.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// Renames `from` to `to`, replacing a file at `to`. On Windows a rename can
/// fail for a moment while a virus scanner or indexer holds the file, so it
/// is retried a few times there.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        let mut delay_ms = 40u64;
        for _ in 0..4 {
            match fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                    delay_ms += 40;
                }
                Err(error) => return Err(error),
            }
        }
        fs::rename(from, to)
    }
    #[cfg(not(windows))]
    {
        fs::rename(from, to)
    }
}

/// Moves the directory `from` to `to` in one step and flushes both parents:
/// the staging-to-installed move of a revision. `to` must not exist and must
/// be on the same file system (stage inside the extensions root).
pub fn move_dir(from: &Path, to: &Path) -> io::Result<()> {
    if fs::symlink_metadata(to).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", to.display()),
        ));
    }
    rename(from, to)?;
    if let Some(parent) = to.parent() {
        sync_dir(parent)?;
    }
    if let Some(parent) = from.parent() {
        if from.parent() != to.parent() {
            sync_dir(parent)?;
        }
    }
    Ok(())
}

/// Creates `dir` and its missing parents, flushing each new entry.
pub fn create_dir_all_durable(dir: &Path) -> io::Result<()> {
    let mut missing = Vec::new();
    let mut current = Some(dir);
    while let Some(path) = current {
        if fs::symlink_metadata(path).is_ok() {
            break;
        }
        missing.push(path.to_path_buf());
        current = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty());
    }
    for path in missing.iter().rev() {
        match fs::create_dir(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        if let Some(parent) = path.parent() {
            sync_dir(parent)?;
        }
    }
    Ok(())
}

/// Removes the directory `dir` by first renaming it into `trash` (one atomic
/// step that takes it out of sight), then deleting it. If the delete fails,
/// it stays in `trash` for the next cleanup. A missing `dir` is not an error.
pub fn discard_dir(dir: &Path, trash: &Path) -> io::Result<()> {
    if fs::symlink_metadata(dir).is_err() {
        return Ok(());
    }
    create_dir_all_durable(trash)?;
    let name = dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "dir".to_owned());
    let aside = trash.join(format!("{name}-{}", uuid::Uuid::new_v4().simple()));
    rename(dir, &aside)?;
    if let Some(parent) = dir.parent() {
        sync_dir(parent)?;
    }
    remove_dir_all_if_exists(&aside)
}

/// Removes `path` and everything below it; missing is not an error.
pub fn remove_dir_all_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_file_replaces_and_leaves_no_temp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("records.json");
        write_file(&path, b"one").expect("write");
        write_file(&path, b"two").expect("rewrite");
        assert_eq!(fs::read(&path).expect("read"), b"two");
        let names: Vec<String> = fs::read_dir(dir.path())
            .expect("list")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, ["records.json"]);
        assert!(write_file(&dir.path().join("missing/x.json"), b"x").is_err());
        let names_after: usize = fs::read_dir(dir.path()).expect("list").count();
        assert_eq!(names_after, 1);
    }

    #[test]
    fn atomic_write_json_and_read_if_exists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("a.json");
        assert_eq!(read_if_exists(&path).expect("read"), None);
        write_json(&path, &serde_json::json!({ "format": 1 })).expect("write");
        let bytes = read_if_exists(&path).expect("read").expect("present");
        assert!(bytes.ends_with(b"\n"));
        let back: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(back, serde_json::json!({ "format": 1 }));
    }

    #[test]
    fn atomic_move_dir_refuses_an_existing_target() {
        let dir = tempfile::tempdir().expect("tempdir");
        let from = dir.path().join(".staging/op/pkg");
        create_dir_all_durable(&from).expect("mkdir");
        fs::write(from.join("codeg-extension.json"), b"{}").expect("write");
        let to = dir.path().join("installs/acme.board/abc");
        create_dir_all_durable(to.parent().expect("parent")).expect("mkdir");
        move_dir(&from, &to).expect("move");
        assert!(to.join("codeg-extension.json").is_file());
        assert!(!from.exists());
        let again = dir.path().join("other");
        create_dir_all_durable(&again).expect("mkdir");
        let error = move_dir(&again, &to).expect_err("target exists");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn atomic_discard_dir_moves_through_trash() {
        let dir = tempfile::tempdir().expect("tempdir");
        let victim = dir.path().join("installs/acme.board/old");
        create_dir_all_durable(&victim).expect("mkdir");
        fs::write(victim.join("f"), b"x").expect("write");
        let trash = dir.path().join(".trash");
        discard_dir(&victim, &trash).expect("discard");
        assert!(!victim.exists());
        assert_eq!(fs::read_dir(&trash).expect("list").count(), 0);
        discard_dir(&victim, &trash).expect("missing is fine");
        remove_dir_all_if_exists(&dir.path().join("nothing")).expect("missing is fine");
    }

    #[test]
    fn atomic_write_private_file_is_owner_only_from_creation() {
        // With the platform primitives implemented: write_private_file creates
        // a file the current user alone can read and write (Unix mode 0600;
        // Windows protected DACL with the current user's SID as the only
        // grantee), and a rewrite keeps it so.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings-secrets.json");
        write_private_file(&path, b"{}").expect("write");
        platform::verify_private(&path).expect("owner-only");
        write_private_file(&path, b"{\"k\":1}").expect("rewrite");
        platform::verify_private(&path).expect("still owner-only");
        assert_eq!(fs::read(&path).expect("read"), b"{\"k\":1}");
        let names: Vec<String> = fs::read_dir(dir.path())
            .expect("list")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, ["settings-secrets.json"]);
    }
}
