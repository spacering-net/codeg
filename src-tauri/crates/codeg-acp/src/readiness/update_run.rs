//! "Update mine" → "Run in terminal": the update command as a program and
//! its arguments, and how Codeg's terminal is asked to run it.
//!
//! The commands come from B6's reminders and the catalog (`claude update`,
//! `brew upgrade --cask claude-code`, `npm install -g @openai/codex@latest`,
//! `pi update`, …): fixed words without quoting, so they split on
//! whitespace. Nothing typed by a client ever reaches here.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use codeg_protocol::agent::{AgentInstanceId, BinaryOrigin, ResolvedLaunch};

use crate::terminal::manager::{SpawnOptions, TerminalManager};
use crate::web::event_bridge::EventEmitter;

use super::seams::{UpdateRun, UpdateTerminal, UsedCopy};

/// The terminal "Run in terminal" opens for `instance`.
pub fn update_terminal_id(instance: &AgentInstanceId) -> String {
    format!("agent-update-{instance}")
}

/// `command` as a program and its arguments. When the program is the CLI
/// itself (`command_name`) and the copy in use is the user's own, that copy
/// is run by its path, so the update reaches the copy readiness reports.
pub(crate) fn split_command(
    command: &str,
    command_name: &str,
    used: Option<&UsedCopy>,
) -> Option<(String, Vec<String>)> {
    let mut words = command.split_whitespace().map(str::to_owned);
    let first = words.next()?;
    let args: Vec<String> = words.collect();
    let own_copy = used
        .filter(|used| used.source.origin == BinaryOrigin::Mine)
        .map(|used| used.program.as_path())
        .filter(|program| usable_program_path(program));
    let program = match own_copy {
        Some(path) if first == command_name => path.to_string_lossy().into_owned(),
        _ => first,
    };
    Some((program, args))
}

/// A path the terminal can be given as the program. On Windows a path with
/// whitespace would need quoting that differs between cmd and PowerShell,
/// so the bare command name (found on PATH) is used instead.
fn usable_program_path(path: &Path) -> bool {
    !cfg!(windows) || !path.to_string_lossy().chars().any(char::is_whitespace)
}

/// The run for `instance`: `program` + `args` under the resolver's env.
pub(crate) fn build_run(
    instance: &AgentInstanceId,
    program: String,
    args: Vec<String>,
    launch: &ResolvedLaunch,
    working_dir: PathBuf,
) -> UpdateRun {
    UpdateRun {
        terminal_id: update_terminal_id(instance),
        program,
        args,
        env_set: launch.env_set.clone(),
        env_remove: launch.env_remove.clone(),
        working_dir,
    }
}

/// POSIX single-quoting: `'…'`, with `'` written as `'\''`.
fn sh_quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "@%+=:,./_-".contains(c))
    {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// The line Codeg's terminal shell runs for `run`. On Unix the removed
/// variables go through `env -u`; their values are never in the line (the
/// set ones travel in the terminal's environment). Windows shells can't
/// unset a variable for one command, so there the removed ones are set
/// empty instead ([`terminal_env`]).
pub(crate) fn command_line(run: &UpdateRun) -> String {
    let mut words: Vec<String> = Vec::new();
    if cfg!(windows) {
        words.push(run.program.clone());
        words.extend(run.args.iter().cloned());
        return words.join(" ");
    }
    if !run.env_remove.is_empty() {
        words.push("env".to_owned());
        for name in &run.env_remove {
            words.push("-u".to_owned());
            words.push(sh_quote(name));
        }
    }
    words.push(sh_quote(&run.program));
    words.extend(run.args.iter().map(|arg| sh_quote(arg)));
    words.join(" ")
}

/// The terminal's extra environment for `run`.
pub(crate) fn terminal_env(run: &UpdateRun) -> HashMap<String, String> {
    let mut env: HashMap<String, String> = HashMap::new();
    if cfg!(windows) {
        for name in &run.env_remove {
            env.insert(name.clone(), String::new());
        }
    }
    env.extend(
        run.env_set
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    env
}

/// Codeg's PTY terminals.
pub struct PtyUpdateTerminal {
    manager: TerminalManager,
    emitter: EventEmitter,
}

impl PtyUpdateTerminal {
    pub fn new(manager: TerminalManager, emitter: EventEmitter) -> Self {
        Self { manager, emitter }
    }
}

/// Not a window's: closing one doesn't end an update in progress.
const OWNER_LABEL: &str = "agent-readiness";

impl UpdateTerminal for PtyUpdateTerminal {
    fn is_running(&self, terminal_id: &str) -> bool {
        self.manager.snapshot(terminal_id).alive
    }

    fn spawn(&self, run: &UpdateRun) -> Result<(), String> {
        self.manager
            .spawn_with_id(
                SpawnOptions {
                    terminal_id: run.terminal_id.clone(),
                    working_dir: run.working_dir.to_string_lossy().into_owned(),
                    owner_window_label: OWNER_LABEL.to_owned(),
                    shell: None,
                    initial_command: Some(command_line(run)),
                    extra_env: Some(terminal_env(run)),
                    temp_files: Vec::new(),
                },
                self.emitter.clone(),
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}
