//! Removing a session of `agy acp` that nothing was ever said in.
//!
//! `agy conversations clean <id>` does it, and takes the conversation off the
//! list `agy --hub` shows as well. It has no `--gemini-dir`, so in a tree
//! `GEMINI_HOME` moved the files are removed here: the CLI's own list can't be
//! opened on such a tree either.
//!
//! Every `agy` lists a saved session and can go on in it, so what its database
//! holds decides whether it goes, not what the connection that opened it saw.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::launch::{antigravity_gemini_dir_arg, resolve_antigravity_launch_gemini_home};
use crate::acp::antigravity_login::{cli_command, resolve_cli};
use crate::agents::history_group::normalized_real_path;
use crate::parsers::antigravity::{open_trajectory, CLI_SUBDIR, SESSIONS_DIR_NAME};
use crate::usage_limits::http::redact_token_like;

/// It takes a fraction of a second.
const CLEAN_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) async fn discard_session(session_id: &str, runtime_env: &BTreeMap<String, String>) {
    // `clean` takes the first part of an id for the whole of it, so anything
    // less than one could name a conversation of the user's.
    if !is_whole_id(session_id) {
        tracing::warn!(target: "codeg_lib::acp::connection",
            "[ACP][Antigravity] session {session_id:?} is left: that is no conversation id");
        return;
    }
    match remove_unused(session_id, runtime_env).await {
        Ok(true) => tracing::info!(target: "codeg_lib::acp::connection",
            "[ACP][Antigravity] removed session {session_id}, which nothing was said in"),
        Ok(false) => {}
        Err(error) => tracing::warn!(target: "codeg_lib::acp::connection",
            "[ACP][Antigravity] session {session_id} is left: {error}"),
    }
}

fn is_whole_id(session_id: &str) -> bool {
    session_id.len() == uuid::fmt::Hyphenated::LENGTH && uuid::Uuid::try_parse(session_id).is_ok()
}

/// Whether there was such a session to remove.
async fn remove_unused(
    session_id: &str,
    runtime_env: &BTreeMap<String, String>,
) -> Result<bool, String> {
    let home = resolve_antigravity_launch_gemini_home(runtime_env)
        .ok_or_else(|| "there is no home folder".to_owned())?;
    let dir = home.join(CLI_SUBDIR).join(SESSIONS_DIR_NAME);
    let database = dir.join(format!("{session_id}.db"));
    let unused = tokio::task::spawn_blocking(move || is_unused(&database))
        .await
        .map_err(|error| error.to_string())??;
    if !unused {
        return Ok(false);
    }
    if is_moved(runtime_env) {
        remove_files(dir, session_id).await?;
    } else {
        clean(session_id, runtime_env).await?;
    }
    Ok(true)
}

/// Whether a session is saved at `database` and nothing was said in it. A
/// database that can't be read may hold a conversation.
fn is_unused(database: &Path) -> Result<bool, String> {
    if !database.try_exists().map_err(|error| error.to_string())? {
        return Ok(false);
    }
    let saved = open_trajectory(database).ok_or("its database can't be read")?;
    let count = "SELECT count(*) FROM steps";
    let steps = saved.query_row(count, [], |row| row.get::<_, i64>(0));
    steps
        .map(|steps| steps == 0)
        .map_err(|error| error.to_string())
}

/// Whether the sessions of a launch with `runtime_env` are in another folder
/// than the one the CLI itself opens.
fn is_moved(runtime_env: &BTreeMap<String, String>) -> bool {
    let Some(named) = antigravity_gemini_dir_arg(runtime_env) else {
        return false;
    };
    let mut unmoved = runtime_env.clone();
    unmoved.insert("GEMINI_HOME".to_owned(), String::new());
    let usual = resolve_antigravity_launch_gemini_home(&unmoved);
    usual.map(|usual| normalized_real_path(&usual)) != Some(normalized_real_path(Path::new(&named)))
}

async fn clean(session_id: &str, runtime_env: &BTreeMap<String, String>) -> Result<(), String> {
    let binary = resolve_cli().map_err(|error| error.to_string())?;
    let output = clean_command(&binary, session_id, runtime_env).output();
    let output = tokio::time::timeout(CLEAN_TIMEOUT, output)
        .await
        .map_err(|_| "agy conversations clean did not finish in time".to_owned())?
        .map_err(|error| format!("could not run agy: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let said: String = redact_token_like(said.trim()).chars().take(300).collect();
    Err(format!("agy conversations clean failed: {said}"))
}

fn clean_command(
    binary: &Path,
    session_id: &str,
    runtime_env: &BTreeMap<String, String>,
) -> tokio::process::Command {
    let mut command = cli_command(binary, runtime_env);
    command.args(["conversations", "clean", "--yes", session_id]);
    command
}

/// The database of a session and what SQLite keeps beside it.
async fn remove_files(dir: PathBuf, session_id: &str) -> Result<(), String> {
    for suffix in ["", "-wal", "-shm"] {
        match tokio::fs::remove_file(dir.join(format!("{session_id}.db{suffix}"))).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "a71b8707-ee99-47c8-a9d4-cb5a7ebdac3f";

    fn env(pairs: &[(&str, &Path)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.to_string_lossy().into_owned()))
            .collect()
    }

    /// A session saved at `path` with `steps` steps in it.
    fn save(path: &Path, steps: i64) {
        let saved = rusqlite::Connection::open(path).unwrap();
        saved
            .execute_batch("CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_payload BLOB)")
            .unwrap();
        for idx in 0..steps {
            saved
                .execute("INSERT INTO steps VALUES (?1, x'00')", [idx])
                .unwrap();
        }
    }

    /// A tree `GEMINI_HOME` moved, and where its sessions are.
    fn moved_tree() -> (tempfile::TempDir, BTreeMap<String, String>, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let moved = env(&[("GEMINI_HOME", home.path())]);
        let dir = home.path().join(CLI_SUBDIR).join(SESSIONS_DIR_NAME);
        std::fs::create_dir_all(&dir).unwrap();
        (home, moved, dir)
    }

    /// #1636: a part of an id, which `agy` would take for the whole, and
    /// anything that is no id remove nothing.
    #[tokio::test]
    async fn only_the_named_session_goes() {
        let (_home, moved, dir) = moved_tree();
        let others = [
            "",
            "a71b8707",
            "--hidden",
            "a71b8707-0000-47c8-a9d4-cb5a7ebdac3f",
        ];
        for id in others.iter().chain([&SESSION]) {
            save(&dir.join(format!("{id}.db")), 0);
        }
        for no_id in &others[..3] {
            discard_session(no_id, &moved).await;
        }
        assert!(dir.join(format!("{SESSION}.db")).exists());
        discard_session(SESSION, &moved).await;
        assert!(!dir.join(format!("{SESSION}.db")).exists());
        for id in others {
            assert!(dir.join(format!("{id}.db")).exists(), "{id:?}");
        }
        // Not there any more: nothing to do.
        assert_eq!(remove_unused(SESSION, &moved).await, Ok(false));
    }

    /// Another `agy` may have gone on in it meanwhile.
    #[tokio::test]
    async fn a_session_something_was_said_in_stays() {
        let (_home, moved, dir) = moved_tree();
        let database = dir.join(format!("{SESSION}.db"));
        save(&database, 1);
        assert_eq!(remove_unused(SESSION, &moved).await, Ok(false));
        assert!(database.exists());

        // Nor does one go that may hold something.
        for unreadable in ["", "no database"] {
            std::fs::write(&database, unreadable).unwrap();
            assert!(remove_unused(SESSION, &moved).await.is_err());
            assert!(database.exists());
        }
    }

    #[tokio::test]
    async fn what_sqlite_keeps_beside_a_session_goes_with_it() {
        let dir = tempfile::tempdir().unwrap();
        for suffix in ["", "-wal", "-shm"] {
            std::fs::write(dir.path().join(format!("{SESSION}.db{suffix}")), "x").unwrap();
        }
        assert_eq!(remove_files(dir.path().to_owned(), SESSION).await, Ok(()));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_cli_cleans_the_folder_it_opens_itself() {
        #[cfg(windows)]
        const HOME: &str = "USERPROFILE";
        #[cfg(not(windows))]
        const HOME: &str = "HOME";
        let home = tempfile::tempdir().unwrap();
        let usual = home.path().join(".gemini");
        // Named outright, it is the usual folder all the same.
        let named = env(&[(HOME, home.path()), ("GEMINI_HOME", &usual)]);
        assert!(!is_moved(&named));
        let unset = env(&[(HOME, home.path()), ("GEMINI_HOME", Path::new(""))]);
        assert!(!is_moved(&unset));

        let command = clean_command(Path::new("/opt/agy"), SESSION, &named);
        let command = command.as_std();
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["conversations", "clean", "--yes", SESSION]);
        let var = |name: &str| command.get_envs().find(|(key, _)| *key == name);
        assert_eq!(var(HOME).unwrap().1, Some(home.path().as_os_str()));
        // `agy` refuses to run with it.
        assert_eq!(var("GEMINI_HOME").unwrap().1, None);
    }
}
