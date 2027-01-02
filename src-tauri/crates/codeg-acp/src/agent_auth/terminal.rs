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

use crate::acp::file_system_runtime::agent_home_dir;
use crate::agents::catalog::AgentRecord;
use crate::agents::history_group::normalized_real_path;
use crate::commands::acp::launch_env_map;
use crate::driver::process::LaunchSpec;
use crate::terminal::manager::{SpawnOptions, TerminalManager};
use crate::web::event_bridge::EventEmitter;

/// A sign-in terminal's id: this prefix and the instance id.
pub const TERMINAL_ID_PREFIX: &str = "agent-sign-in-";

/// The terminal a sign-in of `instance` runs in, as `signInTerminalId` of the
/// page has it. Its events are named after it, and Tauri takes no `@` in an
/// event's name: neither end would hear of the terminal of an added source.
pub fn terminal_id(instance: &AgentInstanceId) -> String {
    format!("{TERMINAL_ID_PREFIX}{instance}").replace('@', ":")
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
    /// Where among `args` the provider goes that the terminal asks for first;
    /// `None` for a login that takes none.
    pub asks_provider: Option<usize>,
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
    /// the catalog's login arguments (a provider the login takes is asked for
    /// in the terminal, [`Self::asks_provider`]; `remote_args` for a remote client, e.g. Pi's `--no-browser`), then
    /// the instance's own arguments the login needs ([`login_instance_args`]:
    /// a Codex shadow home's credential store), with the launch's env. A command
    /// that doesn't read the home variable is given the folder it names in its
    /// arguments, and not the variable: it would sign in to the folder the
    /// agent has without it. `None` when the kind has no terminal
    /// sign-in.
    pub fn for_launch(
        record: &AgentRecord,
        launch: &ResolvedLaunch,
        remote: bool,
        cwd: PathBuf,
    ) -> Option<Self> {
        let folder = record
            .instance_home_var()
            .and_then(|var| {
                let dir = moved_home(launch, var)?;
                Some((var.to_owned(), record.folder_login_args(&dir)?))
            });
        let mut env_set = launch.env_set.clone();
        let mut env_remove = launch.env_remove.clone();
        let (mut args, asks_provider) = match folder {
            Some((var, args)) => {
                env_set.remove(&var);
                env_remove.push(var);
                (args, None)
            }
            None => (record.login_args(None, remote)?, record.login_provider_index()),
        };
        let overrides = login_instance_args(record, &launch.args);
        let mut shown_args = args.clone();
        if let Some(at) = asks_provider {
            shown_args.insert(at, "…".to_owned());
        }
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
            asks_provider,
        })
    }

    /// The same command of an agent whose command line is run by `spec`
    /// ([`DriverFactory::command_line`](crate::driver::DriverFactory::command_line)).
    pub fn run_by(mut self, spec: &LaunchSpec) -> Self {
        self.program = spec.program.clone();
        for args in [&mut self.args, &mut self.shown_args] {
            args.splice(..0, spec.args.iter().cloned());
        }
        self.asks_provider = self.asks_provider.map(|at| at + spec.args.len());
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

/// The folder `var`, the home variable of the agent of `launch`, moves it to:
/// what the launch sets, else what Codeg itself was started with. `None`: the
/// agent uses its usual one, whether or not `var` names that.
fn moved_home(launch: &ResolvedLaunch, var: &str) -> Option<String> {
    let set = match launch.env_set.get(var) {
        Some(dir) => Some(dir.clone()),
        None if launch.env_remove.iter().any(|name| name == var) => None,
        None => std::env::var(var).ok(),
    };
    let dir = set.filter(|dir| !dir.trim().is_empty())?;
    let real = |value: &str| {
        let mut env = launch_env_map(launch);
        env.insert(var.to_owned(), value.to_owned());
        agent_home_dir(launch.instance.kind(), &env).map(|home| normalized_real_path(&home))
    };
    // Without a value the agent has its usual one.
    (real(&dir) != real("")).then_some(dir)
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
    /// What it shows, control sequences and all, and how wide it is; `None`
    /// once it is gone.
    fn output(&self, terminal_id: &str) -> Option<(String, Option<u16>)>;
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
/// The variable carrying [`ASK_PROVIDER`] to the terminal's shell.
const ASK_VAR: &str = "CODEG_SIGN_IN_ASK";
/// What a login that takes a provider asks first, in English as the CLIs do.
/// Pi answers a name it doesn't know with the list of those it does.
const ASK_PROVIDER: &str =
    "Provider to sign in to, e.g. anthropic, openai-codex, github-copilot (? lists all)";

/// The sign-in in Codeg's own terminal (`TerminalManager`), which viewers
/// show as the terminal `agent-sign-in-<instance>` (`:` for its `@`).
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

    fn output(&self, terminal_id: &str) -> Option<(String, Option<u16>)> {
        let snapshot = self.manager.snapshot(terminal_id);
        snapshot.exists.then_some((snapshot.data, snapshot.cols))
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
/// instead. For a login that takes a provider the line asks for it, and again
/// until a login succeeded: a name that isn't known, or a login given up, is no
/// reason to start all over.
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
    let asks = command.asks_provider;
    if asks.is_some() {
        env.insert(ASK_VAR.to_owned(), ASK_PROVIDER.to_owned());
    }
    // The program and its arguments, each a variable, with `provider` in its
    // place among them.
    let run = |variable: &dyn Fn(&str) -> String, provider: &str| -> String {
        let mut words: Vec<String> = (1..=command.args.len())
            .map(|index| variable(&format!("{ARG_VAR_PREFIX}{index}")))
            .collect();
        if let Some(at) = asks {
            words.insert(at.min(words.len()), provider.to_owned());
        }
        words.insert(0, variable(PROGRAM_VAR));
        words.join(" ")
    };
    let (shell, line) = if windows {
        let mut line: String = removable
            .iter()
            .map(|name| format!("Remove-Item Env:{name} -ErrorAction SilentlyContinue; "))
            .collect();
        for (name, carrier) in &kept {
            line.push_str(&format!("$env:{name} = $env:{carrier}; "));
        }
        let run = run(&|name| format!("$env:{name}"), "$provider");
        if asks.is_some() {
            line.push_str(&format!(
                "while ($true) {{ $provider = \"$(Read-Host $env:{ASK_VAR})\".Trim(); \
                 if ($provider) {{ & {run}; if ($LASTEXITCODE -eq 0) {{ exit 0 }} }} }}"
            ));
        } else {
            line.push_str(&format!("& {run}; exit $LASTEXITCODE"));
        }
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
        let run = run(&|name| format!("\"${name}\""), "\"$provider\"");
        if asks.is_some() {
            line.push_str(&format!(
                "while printf '%s: ' \"${ASK_VAR}\"; do read -r provider || exit 1; \
                 [ -z \"$provider\" ] || {{ {run} && exit 0; }}; done"
            ));
        } else {
            line.push_str(&run);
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
