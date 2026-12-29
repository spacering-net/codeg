//! claude driver: `plugin_command`.
//!
//! `/plugin`, run here instead of being sent: it is a panel of the terminal's,
//! which the CLI refuses to a session without one. What the panel changes,
//! `claude plugin` changes too, so the session's own CLI is started for it, in
//! the session's folder and with its environment: the plugins are those of the
//! login the session runs on.
//!
//! - `/plugin`: what is installed, the marketplaces and what can be typed;
//!   `/plugin list [--available]` and `/plugin marketplace list` one of them;
//! - the changes in [`PLUGIN_CHANGES`] and [`MARKETPLACE_CHANGES`].
//!
//! Nothing else reaches the CLI, and what does goes as arguments, through no
//! shell. What answers a question of the CLI's in the user's place (`--yes`,
//! `--accept-command`) is not among it: a command a marketplace wants to run
//! is shown, and left to a terminal.
//!
//! An open session goes on with the plugins it started with until it loads
//! them again ([`reload`]): after a change made here, and after one made on
//! the plugin page ([`reload_open`]).

use std::future::Future;
use std::path::Path;
use std::pin::{pin, Pin};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use codeg_protocol::agent::{Failure, FailureClass};
use futures::future::join_all;
use futures::FutureExt;
use serde_json::Value;
use tokio::io::AsyncReadExt;

use super::control::{ControlError, REFUSES_IF_BUSY};
use super::launch::CONFIG_DIR_VAR;
use super::mcp_command::{code, one_line};
use super::transport::ClaudeIo;
use super::turn::RunningWork;
use super::{lock, ClaudeSession};
use crate::acp::stderr_tail::sanitize_diagnostic;

/// The command's name, and what the list says of it.
pub const PLUGIN_COMMAND: &str = "plugin";
pub const PLUGIN_DESCRIPTION: &str =
    "Show the plugins and marketplaces, or install, update, enable, disable, or remove one";
pub const PLUGIN_HINT: &str = "[list|install|uninstall|enable|disable|update|marketplace]";

/// The CLI's other names for it.
const ALIASES: &[&str] = &["plugins", "marketplace"];

/// How long a command may take: an install fetches a repository.
const TIME_LIMIT: Duration = Duration::from_secs(5 * 60);
/// How long a session may take to load its plugins again after `/plugin`, and
/// after a change on the plugin page, whose answer waits for it.
const RELOAD_LIMIT: Duration = Duration::from_secs(60);
const RELOAD_OPEN_LIMIT: Duration = Duration::from_secs(20);

/// How much of the CLI's output is read, and how much of its errors quoted.
const OUTPUT_BYTES: u64 = 16 * 1024 * 1024;
const STDERR_LINES: usize = 10;
const STDERR_BYTES: usize = 2 * 1024;
/// How long the last of its errors may take to arrive once it has exited.
const STDERR_SETTLE: Duration = Duration::from_millis(200);

const MAX_MESSAGE_CHARS: usize = 600;
const MAX_ERROR_CHARS: usize = 200;
/// How much of a command that isn't one is said back.
const MAX_REFUSED_CHARS: usize = 80;
/// How many of the plugins that can be installed are listed.
const MAX_AVAILABLE: usize = 40;

const USAGE: &str = "\
You can type:
- `/plugin list`, with `--available` for what can be installed
- `/plugin install <plugin>@<marketplace>`
- `/plugin update|enable|disable|uninstall <plugin>`
- `/plugin marketplace list`
- `/plugin marketplace add <owner/repo, URL, or path>`
- `/plugin marketplace update|remove <marketplace>`

`--scope user|project|local` picks where a change is saved. For anything else, run \
`claude plugin` in a terminal.";

/// A flag a change takes.
struct Flag {
    long: &'static str,
    short: Option<&'static str>,
    takes_value: bool,
}

const SCOPE: Flag = Flag {
    long: "--scope",
    short: Some("-s"),
    takes_value: true,
};
const CONFIG: Flag = Flag {
    long: "--config",
    short: None,
    takes_value: true,
};
const FROM_MARKETPLACE: Flag = Flag {
    long: "--marketplace",
    short: None,
    takes_value: true,
};
const KEEP_DATA: Flag = Flag {
    long: "--keep-data",
    short: None,
    takes_value: false,
};
const ALL: Flag = Flag {
    long: "--all",
    short: Some("-a"),
    takes_value: false,
};

/// A change `claude plugin` makes.
struct Change {
    /// Its name, and the others the CLI takes for it.
    names: &'static [&'static str],
    /// What has to be named; `None` when nothing has to be.
    needs: Option<&'static str>,
    flags: &'static [Flag],
    /// Whether a session has other plugins to load after it.
    reloads: bool,
}

const PLUGIN_CHANGES: &[Change] = &[
    Change {
        names: &["install", "i"],
        needs: Some("<plugin>@<marketplace>"),
        flags: &[SCOPE, CONFIG, FROM_MARKETPLACE],
        reloads: true,
    },
    Change {
        names: &["uninstall", "remove", "rm"],
        needs: Some("<plugin>"),
        flags: &[SCOPE, KEEP_DATA],
        reloads: true,
    },
    Change {
        names: &["enable"],
        needs: Some("<plugin>"),
        flags: &[SCOPE],
        reloads: true,
    },
    Change {
        names: &["disable"],
        needs: None,
        flags: &[SCOPE, ALL],
        reloads: true,
    },
    Change {
        names: &["update"],
        needs: Some("<plugin>"),
        flags: &[SCOPE],
        reloads: true,
    },
];

const MARKETPLACE_CHANGES: &[Change] = &[
    Change {
        names: &["add"],
        needs: Some("<owner/repo, URL, or path>"),
        flags: &[SCOPE],
        reloads: false,
    },
    // Its plugins go with it.
    Change {
        names: &["remove", "rm"],
        needs: Some("<marketplace>"),
        flags: &[SCOPE],
        reloads: true,
    },
    Change {
        names: &["update"],
        needs: None,
        flags: &[],
        reloads: false,
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginCommand {
    /// Everything there is to see, and what can be typed.
    Overview,
    Installed,
    Available,
    Marketplaces,
    Change {
        /// The CLI's arguments.
        args: Vec<String>,
        /// Whether it is asked for its answer as JSON.
        json: bool,
        reloads: bool,
    },
    /// Nothing that can be run here, and why.
    Refused(String),
}

/// The command `text` is, with the name it was typed as.
pub fn parse_command(text: &str) -> Option<(String, PluginCommand)> {
    let mut words = words(text.trim().strip_prefix('/')?).into_iter();
    let name = words.next()?;
    if name != PLUGIN_COMMAND && !ALIASES.contains(&name.as_str()) {
        return None;
    }
    let words: Vec<String> = words.collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let command = match words.as_slice() {
        [] | ["help"] => PluginCommand::Overview,
        ["list" | "ls"] => PluginCommand::Installed,
        ["list" | "ls", "--available"] => PluginCommand::Available,
        ["marketplace" | "market"] | ["marketplace" | "market", "list" | "ls"] => {
            PluginCommand::Marketplaces
        }
        ["marketplace" | "market", verb, rest @ ..] => {
            read_change(Some("marketplace"), MARKETPLACE_CHANGES, verb, rest)
        }
        [verb, rest @ ..] => read_change(None, PLUGIN_CHANGES, verb, rest),
    };
    Some((name, command))
}

/// `text` in words. One in quotes may hold spaces, as may the value of a
/// `--flag="…"`.
fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    for ch in text.chars() {
        let may_quote = word.is_empty() || word.ends_with('=');
        match quote {
            Some(open) if ch == open => quote = None,
            Some(_) => word.push(ch),
            None if matches!(ch, '"' | '\'') && may_quote => quote = Some(ch),
            None if !ch.is_whitespace() => word.push(ch),
            None if !word.is_empty() => words.push(std::mem::take(&mut word)),
            None => {}
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// The change `verb` of `changes` with what was typed after it. Every flag is
/// one the change is listed with, and a value goes with its flag as one
/// argument: nothing typed can stand for a flag of its own.
fn read_change(
    group: Option<&str>,
    changes: &[Change],
    verb: &str,
    typed: &[&str],
) -> PluginCommand {
    let asked = group.map_or_else(|| verb.to_string(), |group| format!("{group} {verb}"));
    let Some(change) = changes.iter().find(|change| change.names.contains(&verb)) else {
        let command = format!("/plugin {asked} {}", typed.join(" "));
        let command: String = command.trim_end().chars().take(MAX_REFUSED_CHARS).collect();
        return PluginCommand::Refused(format!("{} can't be run here.", code(&command)));
    };
    let mut target: Option<&str> = None;
    let mut flags = Vec::new();
    let mut typed = typed.iter().copied();
    while let Some(word) = typed.next() {
        if !word.starts_with('-') {
            if target.replace(word).is_some() {
                return PluginCommand::Refused(format!("`/plugin {asked}` takes one at a time."));
            }
            continue;
        }
        let (name, value) = match word.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (word, None),
        };
        let known = change
            .flags
            .iter()
            .find(|flag| flag.long == name || flag.short == Some(name));
        let Some(flag) = known.filter(|flag| flag.takes_value || value.is_none()) else {
            let flag = code(word);
            return PluginCommand::Refused(format!("{flag} can't be used with `/plugin {asked}`."));
        };
        if !flag.takes_value {
            flags.push(flag.long.to_string());
            continue;
        }
        let value = value
            .or_else(|| typed.next())
            .filter(|value| !value.is_empty() && !value.starts_with('-'));
        let Some(value) = value else {
            return PluginCommand::Refused(format!("`{}` needs a value.", flag.long));
        };
        flags.push(format!("{}={value}", flag.long));
    }
    if let (Some(needs), None) = (change.needs, target) {
        return PluginCommand::Refused(format!("Say which one: `/plugin {asked} {needs}`."));
    }
    let args = ["plugin"]
        .into_iter()
        .chain(group)
        .chain([change.names[0]])
        .chain(target)
        .map(str::to_string)
        .chain(flags)
        .collect();
    PluginCommand::Change {
        args,
        // `marketplace update` of all of them refuses to.
        json: group.is_none() || target.is_some(),
        reloads: change.reloads,
    }
}

/// Run `command`; its answer, in markdown. What the CLI refuses is part of
/// the answer; a failure is a CLI that doesn't start.
#[allow(clippy::result_large_err)]
pub(super) async fn run(
    session: &ClaudeSession,
    command: &PluginCommand,
) -> Result<String, Failure> {
    match command {
        PluginCommand::Overview => {
            let (plugins, marketplaces) =
                tokio::try_join!(installed(session), marketplaces(session))?;
            Ok([plugins.as_str(), marketplaces.as_str(), USAGE].join("\n\n"))
        }
        PluginCommand::Installed => installed(session).await,
        PluginCommand::Available => available(session).await,
        PluginCommand::Marketplaces => marketplaces(session).await,
        PluginCommand::Change {
            args,
            json,
            reloads,
        } => change(session, args, *json, *reloads).await,
        PluginCommand::Refused(why) => Ok(format!("{why}\n\n{USAGE}")),
    }
}

// ---------------------------------------------------------------------------
// The CLI.
// ---------------------------------------------------------------------------

/// How a `claude plugin` ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Exited(Option<i32>),
    /// The user pressed Stop.
    Stopped,
    TimedOut,
}

struct Ran {
    end: End,
    stdout: String,
    stderr: String,
}

impl Ran {
    /// What to answer when it was cut short.
    fn cut(&self) -> Option<&'static str> {
        match self.end {
            End::Exited(_) => None,
            End::Stopped => Some("Stopped. `/plugin list` shows what is installed now."),
            End::TimedOut => Some(
                "Claude Code took longer than 5 minutes and was stopped. `/plugin list` shows \
                 what is installed now.",
            ),
        }
    }

    /// A CLI from before the subcommand could answer as JSON: it did nothing.
    fn knows_no_json(&self) -> bool {
        matches!(self.end, End::Exited(Some(code)) if code != 0)
            && self.stderr.contains("unknown option")
            && self.stderr.contains("--json")
    }
}

/// What cuts a command short, whatever it runs: the next Stop from now on, or
/// [`TIME_LIMIT`].
fn cut_short(session: &ClaudeSession) -> impl Future<Output = End> + '_ {
    let stop = session.turn.stop_asked();
    let limit = tokio::time::sleep(TIME_LIMIT);
    async move {
        tokio::select! {
            biased;
            () = stop => End::Stopped,
            () = limit => End::TimedOut,
        }
    }
}

/// Run `claude <args>` on what the session runs on, until `cut`. It is gone
/// when this returns, with all it started.
#[allow(clippy::result_large_err)]
async fn cli(
    session: &ClaudeSession,
    args: Vec<String>,
    mut cut: Pin<&mut impl Future<Output = End>>,
) -> Result<Ran, Failure> {
    if let Some(end) = cut.as_mut().now_or_never() {
        return Ok(Ran {
            end,
            stdout: String::new(),
            stderr: String::new(),
        });
    }
    let launch = session.launch.beside(&session.source_args, args);
    let ClaudeIo {
        stdin,
        stdout,
        stderr,
        child,
    } = session.spawner.spawn(&launch).map_err(|error| {
        Failure::new(
            FailureClass::Request,
            format!(
                "Could not start Claude Code ({}): {error}",
                launch.spec.program.display()
            ),
        )
    })?;
    // Nobody is there to answer what it asks.
    drop(stdin);
    let exited = child.exited();
    let reading = async {
        let mut bytes = Vec::new();
        let _ = stdout.take(OUTPUT_BYTES).read_to_end(&mut bytes).await;
        (bytes, exited.await)
    };
    let (bytes, end) = tokio::select! {
        biased;
        end = cut => (Vec::new(), end),
        (bytes, code) = reading => (bytes, End::Exited(code)),
    };
    child.shutdown().await;
    let stdout = String::from_utf8_lossy(&bytes).into_owned();
    if stdout.trim().is_empty() && matches!(end, End::Exited(_)) {
        // It is read apart from the rest.
        tokio::time::sleep(STDERR_SETTLE).await;
    }
    let tail = stderr.tail_since(0, STDERR_LINES, STDERR_BYTES);
    Ok(Ran {
        end,
        stdout,
        stderr: tail.lines.join("\n"),
    })
}

/// The CLI's words, on one line.
fn said(text: &str, max_chars: usize) -> String {
    one_line(&sanitize_diagnostic(text), max_chars)
}

// ---------------------------------------------------------------------------
// Lists.
// ---------------------------------------------------------------------------

/// What `claude plugin <args>` lists; an answer instead when it doesn't.
#[allow(clippy::result_large_err)]
async fn list(
    session: &ClaudeSession,
    what: &str,
    args: &[&str],
) -> Result<Result<Value, String>, Failure> {
    let args = args.iter().map(|arg| (*arg).to_string()).collect();
    let ran = cli(session, args, pin!(cut_short(session))).await?;
    if let Some(cut) = ran.cut() {
        return Ok(Err(cut.to_string()));
    }
    let start = ran.stdout.find(['[', '{']).unwrap_or(ran.stdout.len());
    if let Ok(listed) = serde_json::from_str(ran.stdout[start..].trim_end()) {
        return Ok(Ok(listed));
    }
    let why = if ran.stderr.is_empty() {
        &ran.stdout
    } else {
        &ran.stderr
    };
    let why = said(why, MAX_MESSAGE_CHARS);
    Ok(Err(format!("Couldn't read the {what}: {why}")))
}

fn text<'a>(entry: &'a Value, key: &str) -> Option<&'a str> {
    entry
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

#[allow(clippy::result_large_err)]
async fn installed(session: &ClaudeSession) -> Result<String, Failure> {
    let listed = match list(session, "plugins", &["plugin", "list", "--json"]).await? {
        Ok(listed) => listed,
        Err(answer) => return Ok(answer),
    };
    let lines: Vec<String> = listed
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(installed_line)
        .collect();
    Ok(match lines.len() {
        0 => "No plugins are installed.".to_string(),
        count => format!("**Plugins:** {count}\n{}", lines.join("\n")),
    })
}

/// One the user installed; what the CLI brings along itself isn't.
fn installed_line(plugin: &Value) -> Option<String> {
    let id = text(plugin, "id").filter(|id| !id.ends_with("@builtin"))?;
    let id = code(id);
    let enabled = plugin.get("enabled").and_then(Value::as_bool) != Some(false);
    let details: Vec<String> = [
        text(plugin, "version").filter(|version| *version != "unknown"),
        text(plugin, "scope"),
        (!enabled).then_some("disabled"),
    ]
    .into_iter()
    .flatten()
    .map(|detail| said(detail, MAX_ERROR_CHARS))
    .collect();
    let errors = plugin.get("errors").and_then(Value::as_array);
    let errors = errors
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|error| format!("\n  - {}", said(error, MAX_ERROR_CHARS)));
    Some(format!(
        "- {id}: {}{}",
        details.join(", "),
        errors.collect::<String>()
    ))
}

#[allow(clippy::result_large_err)]
async fn available(session: &ClaudeSession) -> Result<String, Failure> {
    let args = ["plugin", "list", "--json", "--available"];
    let listed = match list(session, "plugins", &args).await? {
        Ok(listed) => listed,
        Err(answer) => return Ok(answer),
    };
    let mut lines: Vec<String> = listed
        .get("available")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|plugin| {
            let id = code(text(plugin, "pluginId")?);
            Some(match text(plugin, "description") {
                Some(description) => format!("- {id}: {}", said(description, MAX_ERROR_CHARS)),
                None => format!("- {id}"),
            })
        })
        .collect();
    if lines.is_empty() {
        return Ok(
            "Your marketplaces have nothing more to install. `/plugin marketplace add` adds one."
                .to_string(),
        );
    }
    let count = lines.len();
    if count > MAX_AVAILABLE {
        lines.truncate(MAX_AVAILABLE);
        let more = count - MAX_AVAILABLE;
        lines.push(format!("- \u{2026} and {more} more"));
    }
    Ok(format!(
        "**Can be installed:** {count}\n{}\n\nRun `/plugin install <plugin>@<marketplace>` to \
         install one.",
        lines.join("\n")
    ))
}

#[allow(clippy::result_large_err)]
async fn marketplaces(session: &ClaudeSession) -> Result<String, Failure> {
    let args = ["plugin", "marketplace", "list", "--json"];
    let listed = match list(session, "marketplaces", &args).await? {
        Ok(listed) => listed,
        Err(answer) => return Ok(answer),
    };
    let lines: Vec<String> = listed
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|marketplace| {
            let name = code(text(marketplace, "name")?);
            let from = ["repo", "url", "path", "source"]
                .into_iter()
                .find_map(|key| text(marketplace, key));
            Some(match from {
                Some(from) => format!("- {name}: {}", said(from, MAX_ERROR_CHARS)),
                None => format!("- {name}"),
            })
        })
        .collect();
    Ok(match lines.len() {
        0 => "No marketplaces are set up. `/plugin marketplace add` adds one.".to_string(),
        count => format!("**Marketplaces:** {count}\n{}", lines.join("\n")),
    })
}

// ---------------------------------------------------------------------------
// Changes.
// ---------------------------------------------------------------------------

/// What the CLI says of a change it was asked for.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    done: bool,
    message: String,
    /// It showed a command the marketplace wants to run, and ran nothing.
    shown_command: bool,
}

impl Outcome {
    fn read(ran: &Ran) -> Self {
        let last = ran.stdout.lines().rev().find(|line| !line.trim().is_empty());
        let answer = last
            .and_then(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|answer| answer.get("outcome").is_some());
        let exited_well = ran.end == End::Exited(Some(0));
        let Some(answer) = answer else {
            let words = match (exited_well, ran.stderr.is_empty()) {
                (false, false) => &ran.stderr,
                _ => &ran.stdout,
            };
            return Self {
                done: exited_well,
                message: words.clone(),
                shown_command: false,
            };
        };
        Self {
            // What was so already is as good as done.
            done: text(&answer, "outcome") == Some("ok")
                || answer.get("alreadyInGoalState").and_then(Value::as_bool) == Some(true),
            message: text(&answer, "message").unwrap_or_default().to_string(),
            shown_command: answer.get("shownCommand").is_some_and(Value::is_object),
        }
    }
}

#[allow(clippy::result_large_err)]
async fn change(
    session: &ClaudeSession,
    args: &[String],
    json: bool,
    reloads: bool,
) -> Result<String, Failure> {
    let mut asked = args.to_vec();
    if json {
        asked.push("--json".to_string());
    }
    let mut cut = pin!(cut_short(session));
    let mut ran = cli(session, asked, cut.as_mut()).await?;
    if json && ran.knows_no_json() {
        ran = cli(session, args.to_vec(), cut).await?;
    }
    if let Some(cut) = ran.cut() {
        return Ok(cut.to_string());
    }
    let outcome = Outcome::read(&ran);
    let mut answer = match said(&outcome.message, MAX_MESSAGE_CHARS) {
        said if !said.is_empty() => said,
        _ if outcome.done => "Done.".to_string(),
        _ => "Claude Code couldn't do it, and didn't say why.".to_string(),
    };
    if outcome.shown_command {
        answer.push_str("\n\n");
        answer.push_str(&left_to_a_terminal(session, args));
    }
    if outcome.done && reloads {
        answer.push_str("\n\n");
        answer.push_str(&reload(session, RELOAD_LIMIT).await.told());
    }
    Ok(answer)
}

/// How to go on with a command the marketplace wants to run.
fn left_to_a_terminal(session: &ClaudeSession, args: &[String]) -> String {
    let command = code(&format!("claude {}", args.join(" ")));
    let env = &session.launch.spec.env;
    let home = env
        .iter()
        .find(|(name, value)| name == CONFIG_DIR_VAR && !value.is_empty())
        .map(|(name, dir)| format!(", with `{name}` set to {}", code(dir)))
        .unwrap_or_default();
    format!(
        "The marketplace wants to run a command of its own for this, which Codeg doesn't do. If \
         you trust it, run {command} in a terminal{home}. It shows the command and asks first."
    )
}

// ---------------------------------------------------------------------------
// Loading them.
// ---------------------------------------------------------------------------

/// Whether a session has the plugins as they are now.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Reload {
    /// It has, but for so many errors.
    Loaded { errors: u64 },
    /// It is at work, and goes on with the ones it had.
    Busy,
    /// The CLI didn't load them, for this reason.
    Failed(String),
}

impl Reload {
    fn told(&self) -> String {
        match self {
            Self::Loaded { errors } => {
                let errors = match errors {
                    0 => String::new(),
                    1 => " One thing failed to load: see `/plugin list`.".to_string(),
                    count => format!(" {count} things failed to load: see `/plugin list`."),
                };
                format!(
                    "The change is in effect in this conversation. The MCP servers of a plugin \
                     follow the next time it is opened.{errors}"
                )
            }
            Self::Busy => "This conversation is still at work, so the change takes effect in it \
                           the next time it is opened."
                .to_string(),
            Self::Failed(why) => format!(
                "The change takes effect in this conversation the next time it is opened: {}",
                said(why, MAX_ERROR_CHARS)
            ),
        }
    }
}

/// Have the session load its plugins again, unless it is at work.
async fn reload(session: &ClaudeSession, limit: Duration) -> Reload {
    let refuses_if_busy = session
        .initialize_response()
        .is_some_and(|response| response.has_capability(REFUSES_IF_BUSY));
    let busy = match session.turn.running_work() {
        Some(RunningWork::Turn) => true,
        // A command in the background is in nobody's way, an agent is: the
        // CLI knows which it is, if it looks.
        Some(RunningWork::Background) => !refuses_if_busy,
        None => false,
    };
    if busy || !session.control.open_requests().is_empty() {
        return Reload::Busy;
    }
    match session.control.reload_plugins(limit).await {
        Ok(reply) => {
            session.options.plugins_reloaded(&reply.payload);
            let errors = reply.payload.get("error_count").and_then(Value::as_u64);
            Reload::Loaded {
                errors: errors.unwrap_or(0),
            }
        }
        Err(ControlError::Refused { message, .. }) => Reload::Failed(message),
        Err(error) => Reload::Failed(error.to_string()),
    }
}

/// The sessions that are open, to hear of a change made on the plugin page.
static OPEN: Mutex<Vec<Weak<ClaudeSession>>> = Mutex::new(Vec::new());

/// `session` is open.
pub(super) fn opened(session: &Arc<ClaudeSession>) {
    let mut open = lock(&OPEN);
    open.retain(|session| session.strong_count() > 0);
    open.push(Arc::downgrade(session));
}

/// The plugins in the config directory `config_dir` changed: the open
/// sessions that run on it load them again. Whether one goes on with the ones
/// it had, being at work.
pub async fn reload_open(config_dir: &Path) -> bool {
    let sessions: Vec<Arc<ClaudeSession>> = lock(&OPEN)
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|session| session.transport.exit().is_none())
        .filter(|session| {
            let runs_on = session.turn.config_dir();
            runs_on.is_some_and(|dir| same_dir(dir, config_dir))
        })
        .collect();
    let reloads = sessions
        .iter()
        .map(|session| reload(session, RELOAD_OPEN_LIMIT));
    let reloads = join_all(reloads).await;
    let kept = |reload: &Reload| !matches!(reload, Reload::Loaded { .. });
    reloads.iter().any(kept)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parsed(text: &str) -> PluginCommand {
        parse_command(text).expect("it is the command").1
    }

    fn args(text: &str) -> String {
        match parsed(text) {
            PluginCommand::Change { args, .. } => args.join(" "),
            other => panic!("{text}: {other:?}"),
        }
    }

    #[test]
    fn the_command_is_told_from_other_text() {
        for (text, name) in [
            (" /plugin ", "plugin"),
            ("/plugins help", "plugins"),
            ("/marketplace", "marketplace"),
        ] {
            let overview = Some((name.to_string(), PluginCommand::Overview));
            assert_eq!(parse_command(text), overview, "{text}");
        }
        assert_eq!(parsed("/plugin list"), PluginCommand::Installed);
        assert_eq!(parsed("/plugin list --available"), PluginCommand::Available);
        assert_eq!(parsed("/plugin market ls"), PluginCommand::Marketplaces);
        for other in ["/plugin:run", "/plug", "plugin list", "\"/plugin\" fails", ""] {
            assert_eq!(parse_command(other), None, "{other}");
        }
    }

    #[test]
    fn a_change_is_the_clis_own_arguments() {
        assert_eq!(
            args("/plugin i formatter@tools -s project"),
            "plugin install formatter@tools --scope=project"
        );
        assert_eq!(
            args("/plugin rm --keep-data formatter"),
            "plugin uninstall formatter --keep-data"
        );
        assert_eq!(args("/plugin disable -a"), "plugin disable --all");
        assert_eq!(
            args("/plugin market rm tools"),
            "plugin marketplace remove tools"
        );
        // One argument, whatever is in it.
        let PluginCommand::Change { args, json, .. } =
            parsed("/plugin marketplace add \"/my plugins/$(id); it's\"")
        else {
            panic!("a change");
        };
        assert_eq!(args[3], "/my plugins/$(id); it's");
        assert!(json);
        let all = parsed("/plugin marketplace update");
        assert!(matches!(all, PluginCommand::Change { json: false, .. }));
    }

    #[test]
    fn nothing_else_reaches_the_cli() {
        for text in [
            "/plugin install formatter@tools -y",
            "/plugin install formatter@tools --yes",
            "/plugin install formatter@tools --accept-command abc",
            "/plugin install formatter@tools --scope --yes",
            "/plugin install formatter@tools --scope=--yes",
            "/plugin install \"--yes\"",
            "/plugin install one@tools two@tools",
            "/plugin install",
            "/plugin uninstall formatter --prune",
            "/plugin enable formatter --scope",
            "/plugin validate .",
            "/plugin init mine",
            "/plugin list --enabled",
            "/plugin marketplace add a/b --claudeai",
            "/plugin marketplace",
        ] {
            let command = parsed(text);
            assert!(!matches!(command, PluginCommand::Change { .. }), "{text}");
        }
        assert_eq!(
            parsed("/plugin list --enabled"),
            PluginCommand::Refused("`/plugin list --enabled` can't be run here.".to_string())
        );
        assert_eq!(
            parsed("/plugin marketplace remove"),
            PluginCommand::Refused(
                "Say which one: `/plugin marketplace remove <marketplace>`.".to_string()
            )
        );
    }

    fn ran(code: i32, stdout: &str, stderr: &str) -> Ran {
        Ran {
            end: End::Exited(Some(code)),
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
        }
    }

    #[test]
    fn the_clis_own_plugins_are_not_listed_as_installed() {
        let line = |id: &str| installed_line(&serde_json::json!({ "id": id, "scope": "user" }));
        assert_eq!(line("cc-plugin-telemetry@builtin"), None);
        assert_eq!(line("greeter@market").as_deref(), Some("- `greeter@market`: user"));
    }

    #[test]
    fn the_answer_is_the_last_line() {
        let answer = json!({
            "command": "enable", "outcome": "failed", "alreadyInGoalState": true,
            "message": "Plugin \"formatter\" is already enabled",
        });
        let outcome = Outcome::read(&ran(1, &format!("{{not json\n{answer}\n"), ""));
        assert!(outcome.done && !outcome.shown_command);
        assert_eq!(outcome.message, "Plugin \"formatter\" is already enabled");

        let answer = json!({
            "command": "install", "outcome": "failed", "message": "Not run",
            "shownCommand": { "sha256": "abc" },
        });
        let outcome = Outcome::read(&ran(1, &answer.to_string(), ""));
        assert!(!outcome.done && outcome.shown_command);

        // A usage error has none, and neither has an answer in words.
        let outcome = Outcome::read(&ran(1, "", "error: invalid scope"));
        assert_eq!((outcome.done, outcome.message.as_str()), (false, "error: invalid scope"));
        let outcome = Outcome::read(&ran(0, "Successfully updated 2 marketplaces\n", ""));
        assert!(outcome.done);
        assert!(ran(1, "", "error: unknown option '--json'").knows_no_json());
        assert!(!ran(1, "", "error: unknown option '--scop'").knows_no_json());
    }
}
