//! The terminal sign-in (DESIGN §8A "Use a terminal"): the kind's own login
//! command from the catalog, under the instance's [`ResolvedLaunch`], in
//! Codeg's terminal. The client never sends command text: the command is
//! built here from the catalog and the resolver, and only shown to the user
//! ([`SignInCommand::display`]).

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use codeg_protocol::agent::{AgentInstanceId, ResolvedLaunch};

use crate::agents::catalog::AgentRecord;
use crate::driver::process::LaunchSpec;
use crate::terminal::manager::{SpawnOptions, TerminalManager};
use crate::web::event_bridge::EventEmitter;

/// A sign-in terminal's id: this prefix and the instance id.
pub const TERMINAL_ID_PREFIX: &str = "agent-sign-in-";

/// The terminal a sign-in of `instance` runs in.
pub fn terminal_id(instance: &AgentInstanceId) -> String {
    format!("{TERMINAL_ID_PREFIX}{instance}")
}

/// A terminal sign-in to run: program, arguments and environment, never a
/// shell line. Its `Debug` shows env names only.
#[derive(Clone, PartialEq, Eq)]
pub struct SignInCommand {
    pub terminal_id: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Set on top of the inherited environment.
    pub env_set: BTreeMap<String, String>,
    /// Removed from the inherited environment (before `env_set`).
    pub env_remove: Vec<String>,
    pub cwd: PathBuf,
    /// The `env_set` names [`Self::display`] shows: the instance's home
    /// variables, whose values are paths, never credentials.
    pub shown_env: Vec<String>,
    /// The arguments [`Self::display`] shows: the catalog's login arguments,
    /// then each kept `-c` override as its key only (`key=…`): a value such
    /// as a provider's `base_url` may carry a token, and the display goes out
    /// to every client.
    pub shown_args: Vec<String>,
}

impl fmt::Debug for SignInCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignInCommand")
            .field("terminal_id", &self.terminal_id)
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env_set", &self.env_set.keys().collect::<Vec<_>>())
            .field("env_remove", &self.env_remove)
            .field("cwd", &self.cwd)
            .finish()
    }
}

impl SignInCommand {
    /// The kind's terminal sign-in for `launch`: the instance's executable,
    /// the catalog's login arguments (no provider: the agent asks for
    /// it; `remote_args` for a remote client, e.g. Pi's `--no-browser`), then
    /// the instance's own arguments the login needs ([`login_instance_args`]:
    /// a Codex shadow home's credential store), with the launch's env. A command
    /// that doesn't read the home variable is given an added source's folder in
    /// its arguments, and not the variable. `None` when the kind has no terminal
    /// sign-in.
    pub fn for_launch(
        record: &AgentRecord,
        launch: &ResolvedLaunch,
        remote: bool,
        cwd: PathBuf,
    ) -> Option<Self> {
        let folder = record
            .instance_home_var()
            .filter(|_| !launch.instance.is_default())
            .and_then(|var| launch.env_set.get_key_value(var))
            .and_then(|(var, dir)| Some((var, record.folder_login_args(dir)?)));
        let mut env_set = launch.env_set.clone();
        let mut env_remove = launch.env_remove.clone();
        let mut args = match folder {
            Some((var, args)) => {
                env_set.remove(var);
                env_remove.push(var.clone());
                args
            }
            None => record.login_args(None, remote)?,
        };
        let overrides = login_instance_args(record, &launch.args);
        let mut shown_args = args.clone();
        shown_args.extend(overrides.iter().map(|arg| match arg.split_once('=') {
            Some((key, _)) => format!("{key}=…"),
            None => arg.clone(),
        }));
        args.extend(overrides);
        let shown_env = launch
            .home
            .keys()
            .filter(|name| env_set.contains_key(*name))
            .cloned()
            .collect();
        Some(Self {
            terminal_id: terminal_id(&launch.instance),
            program: launch.program.clone(),
            args,
            env_set,
            env_remove,
            cwd,
            shown_env,
            shown_args,
        })
    }

    /// The same command of an agent whose command line is run by `spec`
    /// ([`DriverFactory::command_line`](crate::driver::DriverFactory::command_line)).
    pub fn run_by(mut self, spec: &LaunchSpec) -> Self {
        self.program = spec.program.clone();
        for args in [&mut self.args, &mut self.shown_args] {
            args.splice(..0, spec.args.iter().cloned());
        }
        self.env_set.clear();
        self.env_remove.clear();
        for (name, value) in &spec.env {
            if value.is_empty() {
                self.env_set.remove(name);
                self.env_remove.push(name.clone());
            } else {
                self.env_set.insert(name.clone(), value.clone());
            }
        }
        self
    }

    /// The command as the sign-in dialog shows it
    /// (`SignInInteraction::Terminal`): the home variables, the program and
    /// [`Self::shown_args`], quoted for reading. Display only; nothing runs
    /// it.
    pub fn display(&self) -> String {
        let mut parts = Vec::new();
        for name in &self.shown_env {
            if let Some(value) = self.env_set.get(name) {
                parts.push(format!("{name}={}", display_quote(value)));
            }
        }
        parts.push(display_quote(&self.program.to_string_lossy()));
        parts.extend(self.shown_args.iter().map(|arg| display_quote(arg.as_str())));
        parts.join(" ")
    }
}

/// The instance's own arguments (`launch.args`) a terminal sign-in keeps:
/// only the `-c <key>=<value>` config overrides the kind's catalog record
/// allows (`config_override_keys`), which change where and how the CLI keeps
/// the credential (Codex: a shadow home's `cli_auth_credentials_store`).
/// Everything else is about sessions, not sign-in, and is left out: a kind
/// without override keys (Pi, whose agent dir travels in the env and whose
/// `--session-dir` has nothing to do with auth) gets none.
// D5: Pi's in-app login helpers register through `SignInService::register`
// and take the launch as it is; this rule only shapes the terminal fallback.
pub fn login_instance_args(record: &AgentRecord, instance_args: &[String]) -> Vec<String> {
    let mut kept = Vec::new();
    let mut args = instance_args.iter();
    while let Some(arg) = args.next() {
        if arg != "-c" {
            continue;
        }
        let Some(pair) = args.next() else {
            break;
        };
        let allowed = pair
            .split_once('=')
            .is_some_and(|(key, _)| record.allows_config_override(key));
        if allowed {
            kept.push(arg.clone());
            kept.push(pair.clone());
        }
    }
    kept
}

fn display_quote(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,…".contains(c));
    if plain {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

/// How a sign-in terminal ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalExit {
    /// The program exited; its code, when the terminal got one.
    Exited(Option<u32>),
    /// The terminal is gone: someone closed it.
    Gone,
}

/// Codeg's terminal as the sign-in service uses it. Tests use a fake; no PTY.
#[async_trait]
pub trait TerminalSpawner: Send + Sync {
    /// Start `command` in the terminal `command.terminal_id`.
    fn spawn(&self, command: &SignInCommand) -> Result<(), String>;
    /// Wait for that terminal's program to end.
    async fn wait_exit(&self, terminal_id: &str) -> TerminalExit;
    /// End the terminal's program, if it still runs, and close it.
    fn close(&self, terminal_id: &str);
}

/// The owner label of sign-in terminals: no window owns them, so closing a
/// window doesn't end a sign-in; cancelling it does.
const OWNER: &str = "agent-sign-in";
/// How often [`PtyTerminal::wait_exit`] looks at the terminal.
const POLL: Duration = Duration::from_millis(500);
/// How many more looks an ended terminal gets for its exit code to arrive.
const EXIT_CODE_GRACE_POLLS: u32 = 4;

/// The variable carrying the program to the terminal's shell.
const PROGRAM_VAR: &str = "CODEG_SIGN_IN_PROGRAM";
/// The variables carrying the arguments: this prefix and the index from 1.
const ARG_VAR_PREFIX: &str = "CODEG_SIGN_IN_ARG_";
/// The variables carrying the values of the launch's variables: this prefix and
/// the index from 1.
const ENV_VAR_PREFIX: &str = "CODEG_SIGN_IN_ENV_";

/// The sign-in in Codeg's own terminal (`TerminalManager`), which viewers
/// show as the terminal `agent-sign-in-<instance>`.
pub struct PtyTerminal {
    manager: TerminalManager,
    emitter: EventEmitter,
}

impl PtyTerminal {
    pub fn new(manager: TerminalManager, emitter: EventEmitter) -> Self {
        Self { manager, emitter }
    }
}

#[async_trait]
impl TerminalSpawner for PtyTerminal {
    fn spawn(&self, command: &SignInCommand) -> Result<(), String> {
        let launch = shell_launch(command, cfg!(windows));
        self.manager
            .spawn_with_id(
                SpawnOptions {
                    terminal_id: command.terminal_id.clone(),
                    working_dir: command.cwd.to_string_lossy().into_owned(),
                    owner_window_label: OWNER.to_owned(),
                    shell: Some(launch.shell),
                    initial_command: Some(launch.line),
                    extra_env: Some(launch.env),
                    temp_files: Vec::new(),
                },
                self.emitter.clone(),
            )
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    async fn wait_exit(&self, terminal_id: &str) -> TerminalExit {
        let mut unreaped = 0;
        loop {
            let snapshot = self.manager.snapshot(terminal_id);
            if !snapshot.exists {
                return TerminalExit::Gone;
            }
            if !snapshot.alive {
                if snapshot.exit_code.is_some() || unreaped >= EXIT_CODE_GRACE_POLLS {
                    return TerminalExit::Exited(snapshot.exit_code);
                }
                unreaped += 1;
            }
            tokio::time::sleep(POLL).await;
        }
    }

    fn close(&self, terminal_id: &str) {
        let _ = self.manager.kill(terminal_id);
    }
}

/// What the terminal is started with for a [`SignInCommand`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShellLaunch {
    pub shell: String,
    pub line: String,
    pub env: HashMap<String, String>,
}

/// `TerminalManager` starts a shell with a line to run (CR-B8-1 asks for a
/// direct program + args + env-removal spawn, which drops this step). Until
/// then the line is a fixed template that only names variables: the program
/// and each argument travel as environment values (`CODEG_SIGN_IN_PROGRAM`,
/// `CODEG_SIGN_IN_ARG_<n>`), so no catalog, resolver or client text is ever
/// parsed by a shell. The shell is chosen here, not the user's: `/bin/sh` on
/// unix, `powershell.exe` on Windows (cmd can't expand a variable a second
/// time). The login shell's profile runs first and may export anything, another
/// folder than the source's among it: the launch's variables are set again in
/// the line (their values travel as `CODEG_SIGN_IN_ENV_<n>`) and the removed
/// ones unset. A removed name that isn't a plain identifier is set empty
/// instead.
pub(crate) fn shell_launch(command: &SignInCommand, windows: bool) -> ShellLaunch {
    let mut env: HashMap<String, String> = command
        .env_set
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let (removable, odd): (Vec<&String>, Vec<&String>) = command
        .env_remove
        .iter()
        .filter(|name| !command.env_set.contains_key(*name))
        .partition(|name| is_env_name(name));
    for name in odd {
        env.insert(name.clone(), String::new());
    }
    env.insert(
        PROGRAM_VAR.to_owned(),
        command.program.to_string_lossy().into_owned(),
    );
    for (index, arg) in command.args.iter().enumerate() {
        env.insert(format!("{ARG_VAR_PREFIX}{}", index + 1), arg.clone());
    }
    let mut kept = Vec::new();
    for (name, value) in command.env_set.iter().filter(|(name, _)| is_env_name(name)) {
        let carrier = format!("{ENV_VAR_PREFIX}{}", kept.len() + 1);
        env.insert(carrier.clone(), value.clone());
        kept.push((name, carrier));
    }
    let arg_count = command.args.len();
    let (shell, line) = if windows {
        let mut line: String = removable
            .iter()
            .map(|name| format!("Remove-Item Env:{name} -ErrorAction SilentlyContinue; "))
            .collect();
        for (name, carrier) in &kept {
            line.push_str(&format!("$env:{name} = $env:{carrier}; "));
        }
        line.push_str(&format!("& $env:{PROGRAM_VAR}"));
        for index in 1..=arg_count {
            line.push_str(&format!(" $env:{ARG_VAR_PREFIX}{index}"));
        }
        line.push_str("; exit $LASTEXITCODE");
        ("powershell.exe".to_owned(), line)
    } else {
        let mut line = String::new();
        if !removable.is_empty() {
            let names: Vec<&str> = removable.iter().map(|name| name.as_str()).collect();
            line.push_str(&format!("unset {}; ", names.join(" ")));
        }
        for (name, carrier) in &kept {
            line.push_str(&format!("export {name}=\"${carrier}\"; "));
        }
        line.push_str(&format!("\"${PROGRAM_VAR}\""));
        for index in 1..=arg_count {
            line.push_str(&format!(" \"${ARG_VAR_PREFIX}{index}\""));
        }
        ("/bin/sh".to_owned(), line)
    };
    ShellLaunch { shell, line, env }
}

/// A plain environment variable name: `[A-Za-z_][A-Za-z0-9_]*`.
fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}
