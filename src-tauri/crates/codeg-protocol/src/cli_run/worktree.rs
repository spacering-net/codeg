//! What `codeg-cli` checks of `--worktree=NAME` before it sends a run.
//! Making the worktree is the app's `cli_run::worktree`.

/// The longest NAME `--worktree=NAME` takes.
pub const MAX_NAME: usize = 64;

/// Whether `name` can follow `cli/` in a branch name and a directory name
/// alike: letters, digits, `.`, `_` and `-`, not starting with `.` or `-`.
pub fn check_name(name: &str) -> Result<(), String> {
    let well_formed = !name.is_empty()
        && name.len() <= MAX_NAME
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !name.starts_with(['.', '-'])
        && !name.ends_with('.')
        && !name.ends_with(".lock")
        && !name.contains("..");
    if well_formed {
        Ok(())
    } else {
        Err(format!(
            "--worktree={name:?}: a name is up to {MAX_NAME} letters, digits, `.`, `_` and `-`, \
             not starting with `.` or `-`"
        ))
    }
}
