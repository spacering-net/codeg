//! pi driver: `commands` (task G1).
//!
//! Pi's own slash commands belong to its TUI: over RPC only extension
//! commands, prompt templates and skills run from a `prompt`. The ones
//! pi-acp offered run here, on Pi's RPC methods ([`parse`], [`run`]): the
//! reply is an assistant message of the turn, and the dispatch is `Handled`.
//! `/compact` is a turn of its own ([`compact`]). Any other slash word goes to
//! Pi.

use std::fs;
use std::path::{Path, PathBuf};

use codeg_protocol::agent::{ResolvedLaunch, SlashCommand};
use serde_json::{json, Value};

use super::{str_of, Live, RESPONSE_WAIT};

/// The longest changelog shown.
const MAX_CHANGELOG_CHARS: usize = 20_000;
const CHANGELOG: &str = "CHANGELOG.md";
/// Where npm puts Pi, next to the shims it makes on Windows.
const PACKAGE: &str = "node_modules/@earendil-works/pi-coding-agent";
const NOTHING_TO_EXPORT: &str =
    "Nothing to export yet (no session messages). Send a prompt first.";

/// A prompt answered here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Session,
    /// Empty: how to use it.
    Name(String),
    Export,
    Changelog,
    /// `None` toggles.
    AutoCompact(Option<bool>),
    /// Show the delivery mode, or set it.
    Delivery(Queue, Option<String>),
}

/// One of Pi's two queues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Queue {
    Steering,
    FollowUp,
}

/// `message` as a command's name and the rest of it.
fn split(message: &str) -> Option<(&str, &str)> {
    let line = message.trim().strip_prefix('/')?;
    let (name, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    Some((name, rest.trim()))
}

/// `/compact`: its instructions, when it has any.
pub fn compact(message: &str) -> Option<Option<String>> {
    match split(message)? {
        ("compact", "") => Some(None),
        ("compact", rest) => Some(Some(rest.to_owned())),
        _ => None,
    }
}

/// The command `message` is, if it is one answered here.
pub fn parse(message: &str) -> Option<Command> {
    let (name, rest) = split(message)?;
    let first = || {
        let word = rest.split_whitespace().next().unwrap_or_default();
        unquoted(word).to_lowercase()
    };
    let mode = || Some(first()).filter(|mode| !mode.is_empty());
    Some(match name {
        "session" => Command::Session,
        "name" => Command::Name(unquoted(rest).trim().to_owned()),
        "export" => Command::Export,
        "changelog" => Command::Changelog,
        "autocompact" => Command::AutoCompact(match first().as_str() {
            "on" | "true" | "enable" | "enabled" => Some(true),
            "off" | "false" | "disable" | "disabled" => Some(false),
            _ => None,
        }),
        "steering" => Command::Delivery(Queue::Steering, mode()),
        "follow-up" => Command::Delivery(Queue::FollowUp, mode()),
        _ => return None,
    })
}

/// Whether `message` is any of the above: it runs as a prompt, not a steer.
pub fn is_command(message: &str) -> bool {
    compact(message).is_some() || parse(message).is_some()
}

/// `text` without the quotes around it.
fn unquoted(text: &str) -> &str {
    ['"', '\'']
        .into_iter()
        .find_map(|quote| text.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(text)
}

/// What there is to type: the commands above, then Pi's own (`listed`,
/// `get_commands`); its skills only while its settings offer them.
pub fn menu(listed: &[Value], skills: bool) -> Vec<SlashCommand> {
    let delivery = Some("(no args to show) all | one-at-a-time");
    let built_in = [
        (
            "compact",
            "Manually compact the session context",
            Some("optional custom instructions"),
        ),
        (
            "autocompact",
            "Toggle automatic context compaction",
            Some("on|off|toggle"),
        ),
        (
            "export",
            "Export session to an HTML file in the session cwd",
            None,
        ),
        (
            "session",
            "Show session stats (messages, tokens, cost, session file)",
            None,
        ),
        ("name", "Set session display name", Some("<name>")),
        (
            "steering",
            "Get/set pi steering message delivery mode (how queued steering messages are \
             delivered)",
            delivery,
        ),
        (
            "follow-up",
            "Get/set pi follow-up message delivery mode (how queued follow-up messages are \
             delivered)",
            delivery,
        ),
        ("changelog", "Show pi changelog", None),
    ];
    let mut menu: Vec<SlashCommand> = built_in
        .into_iter()
        .map(|(name, description, hint)| SlashCommand {
            name: name.to_owned(),
            description: Some(description.to_owned()),
            input_hint: hint.map(str::to_owned),
        })
        .collect();
    for command in listed {
        let source = str_of(command, "source").unwrap_or("command");
        let name = str_of(command, "name").unwrap_or_default().trim();
        let known = menu.iter().any(|command| command.name == name);
        if name.is_empty() || known || (source == "skill" && !skills) {
            continue;
        }
        let description = str_of(command, "description")
            .map(str::trim)
            .filter(|description| !description.is_empty())
            .map_or_else(|| format!("({source})"), str::to_owned);
        menu.push(SlashCommand {
            name: name.to_owned(),
            description: Some(description),
            // Pi doesn't say which take arguments.
            input_hint: Some("optional arguments".to_owned()),
        });
    }
    menu
}

/// Run `command`: what to answer.
pub(super) async fn run(live: &Live, launch: &ResolvedLaunch, command: Command) -> String {
    let answered = match command {
        Command::Session => ask(live, json!({"type": "get_session_stats"}))
            .await
            .map(|stats| stats_text(&stats)),
        Command::Name(name) => set_name(live, name).await,
        Command::Export => export(live).await,
        Command::Changelog => {
            let program = launch.program.clone();
            tokio::task::spawn_blocking(move || changelog(&program))
                .await
                .map_err(|error| error.to_string())
        }
        Command::AutoCompact(enabled) => auto_compact(live, enabled).await,
        Command::Delivery(queue, mode) => delivery(live, queue, mode).await,
    };
    answered.unwrap_or_else(|error| format!("Error: {error}"))
}

/// The data Pi answers `command` with, or why it didn't.
async fn ask(live: &Live, command: Value) -> Result<Value, String> {
    match live.transport.request_within(command, RESPONSE_WAIT).await {
        Ok(response) if response.success => Ok(response.data),
        Ok(response) => Err(response.error_text()),
        Err(error) => Err(error.to_string()),
    }
}

async fn set_name(live: &Live, name: String) -> Result<String, String> {
    if name.is_empty() {
        return Ok("Usage: /name <name>".to_owned());
    }
    // Pi reports the new name (`session_info_changed`), the title.
    ask(live, json!({"type": "set_session_name", "name": name}))
        .await
        .map_err(|error| format!("Failed to set session name: {error}"))?;
    Ok(format!("Session name set: {name}"))
}

async fn auto_compact(live: &Live, enabled: Option<bool>) -> Result<String, String> {
    let enabled = match enabled {
        Some(enabled) => enabled,
        None => {
            let state = ask(live, json!({"type": "get_state"})).await?;
            state.get("autoCompactionEnabled").and_then(Value::as_bool) != Some(true)
        }
    };
    ask(live, json!({"type": "set_auto_compaction", "enabled": enabled})).await?;
    let now = if enabled { "enabled" } else { "disabled" };
    Ok(format!("Auto-compaction {now}."))
}

async fn delivery(live: &Live, queue: Queue, mode: Option<String>) -> Result<String, String> {
    let (command, label, field, setter) = match queue {
        Queue::Steering => ("steering", "Steering", "steeringMode", "set_steering_mode"),
        Queue::FollowUp => ("follow-up", "Follow-up", "followUpMode", "set_follow_up_mode"),
    };
    match mode.as_deref() {
        None => {
            let state = ask(live, json!({"type": "get_state"})).await?;
            let mode = str_of(&state, field).unwrap_or("unknown");
            Ok(format!("{label} mode: {mode}"))
        }
        Some(mode @ ("all" | "one-at-a-time")) => {
            ask(live, json!({"type": setter, "mode": mode})).await?;
            Ok(format!("{label} mode set to: {mode}"))
        }
        Some(_) => Ok(format!("Usage: /{command} all | /{command} one-at-a-time")),
    }
}

/// The session as an HTML file in its folder, linked.
async fn export(live: &Live) -> Result<String, String> {
    let state = ask(live, json!({"type": "get_state"})).await?;
    let messages = state.get("messageCount").and_then(Value::as_u64);
    let file = str_of(&state, "sessionFile").map(PathBuf::from);
    // Pi writes the file with the first answer.
    let written = match file {
        Some(file) => tokio::fs::metadata(file)
            .await
            .is_ok_and(|file| file.len() > 0),
        None => false,
    };
    if messages.unwrap_or(0) == 0 || !written {
        return Ok(NOTHING_TO_EXPORT.to_owned());
    }
    let session_id = live.shared.lock().session_id.clone();
    let name = export_name(&session_id);
    let path = live.open.cwd.join(&name);
    let exported = ask(live, json!({"type": "export_html", "outputPath": path.to_string_lossy()}))
        .await
        .map_err(|error| format!("Export failed: {error}"))?;
    let path = str_of(&exported, "path").map_or(path, PathBuf::from);
    Ok(match url::Url::from_file_path(&path) {
        Ok(link) => format!("Session exported: [{name}]({link})"),
        Err(()) => format!("Session exported: {}", path.display()),
    })
}

fn export_name(session_id: &str) -> String {
    let safe: String = session_id
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => c,
            _ => '_',
        })
        .collect();
    format!("pi-session-{safe}.html")
}

fn stats_text(stats: &Value) -> String {
    let mut lines = Vec::new();
    let text = |key: &str| str_of(stats, key).filter(|text| !text.is_empty());
    if let Some(id) = text("sessionId") {
        lines.push(format!("Session: {id}"));
    }
    if let Some(file) = text("sessionFile") {
        lines.push(format!("Session file: {file}"));
    }
    let number = |value: &Value, key: &str| value.get(key).filter(|n| n.is_number()).cloned();
    if let Some(messages) = number(stats, "totalMessages") {
        lines.push(format!("Messages: {messages}"));
    }
    if let Some(cost) = number(stats, "cost") {
        lines.push(format!("Cost: {cost}"));
    }
    let tokens = stats.get("tokens").unwrap_or(&Value::Null);
    let parts: Vec<String> = [
        ("input", "in"),
        ("output", "out"),
        ("cacheRead", "cache read"),
        ("cacheWrite", "cache write"),
        ("total", "total"),
    ]
    .into_iter()
    .filter_map(|(key, label)| Some(format!("{label} {}", number(tokens, key)?)))
    .collect();
    if !parts.is_empty() {
        lines.push(format!("Tokens: {}", parts.join(", ")));
    }
    if lines.is_empty() {
        return format!("Session stats:\n{stats:#}");
    }
    lines.join("\n")
}

/// The changelog of the Pi `program` runs, from its package.
fn changelog(program: &Path) -> String {
    let Some(path) = changelog_path(program) else {
        return "Changelog not found (couldn't locate pi installation).".to_owned();
    };
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => return format!("Failed to read changelog: {error}"),
    };
    match text.char_indices().nth(MAX_CHANGELOG_CHARS) {
        Some((end, _)) => format!("{}\n\n...(truncated)...", &text[..end]),
        None => text,
    }
}

/// `program` is a link to a script a few folders into the package, or a shim
/// next to `node_modules`.
fn changelog_path(program: &Path) -> Option<PathBuf> {
    let program = which::which(program).ok()?;
    let program = fs::canonicalize(&program).unwrap_or(program);
    program
        .ancestors()
        .skip(1)
        .take(4)
        .flat_map(|dir| [dir.join(PACKAGE).join(CHANGELOG), dir.join(CHANGELOG)])
        .find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_adapters_commands_are_answered_here() {
        use Queue::{FollowUp, Steering};
        for (typed, command) in [
            ("/session", Some(Command::Session)),
            ("  /export ", Some(Command::Export)),
            ("/changelog", Some(Command::Changelog)),
            ("/name", Some(Command::Name(String::new()))),
            ("/name \"The parser\"", Some(Command::Name("The parser".into()))),
            ("/name Bob's day", Some(Command::Name("Bob's day".into()))),
            ("/autocompact", Some(Command::AutoCompact(None))),
            ("/autocompact ON", Some(Command::AutoCompact(Some(true)))),
            ("/autocompact disable", Some(Command::AutoCompact(Some(false)))),
            ("/steering", Some(Command::Delivery(Steering, None))),
            (
                "/follow-up All",
                Some(Command::Delivery(FollowUp, Some("all".into()))),
            ),
            // Pi's: an extension's, a template, a skill; and plain text.
            ("/deploy now", None),
            ("/skill:review", None),
            ("/sessions", None),
            ("see /session", None),
            ("/compact", None),
        ] {
            assert_eq!(parse(typed), command, "{typed}");
        }
    }

    #[test]
    fn compact_takes_instructions() {
        assert_eq!(compact("  /compact  "), Some(None));
        assert_eq!(
            compact("/compact keep the\nnotes"),
            Some(Some("keep the\nnotes".to_owned()))
        );
        assert_eq!(compact("/compactify"), None);
        assert_eq!(compact("please /compact"), None);
    }

    #[test]
    fn the_menu_lists_pi_s_commands_after_the_built_in_ones() {
        let listed = [
            json!({"name": "deploy", "description": " Ship it ", "source": "extension"}),
            json!({"name": "fix", "source": "prompt"}),
            json!({"name": "session", "description": "Another", "source": "extension"}),
            json!({"name": "skill:review", "description": "Review", "source": "skill"}),
            json!({"name": " "}),
        ];
        let menu_with = |skills: bool| menu(&listed, skills);
        let names = |menu: &[SlashCommand]| -> Vec<String> {
            menu.iter().map(|command| command.name.clone()).collect()
        };
        let all = menu_with(true);
        assert_eq!(
            names(&all),
            [
                "compact",
                "autocompact",
                "export",
                "session",
                "name",
                "steering",
                "follow-up",
                "changelog",
                "deploy",
                "fix",
                "skill:review",
            ]
        );
        assert_eq!(all[8].description.as_deref(), Some("Ship it"));
        assert_eq!(all[9].description.as_deref(), Some("(prompt)"));
        assert_eq!(all[9].input_hint.as_deref(), Some("optional arguments"));
        assert!(!names(&menu_with(false)).contains(&"skill:review".to_owned()));
    }

    #[test]
    fn stats_read_like_the_adapters() {
        let stats = json!({
            "sessionId": "s-1",
            "sessionFile": "/p/s-1.jsonl",
            "totalMessages": 4,
            "cost": 0.25,
            "tokens": {"input": 10, "output": 2, "cacheRead": 3, "cacheWrite": 0, "total": 15},
        });
        assert_eq!(
            stats_text(&stats),
            "Session: s-1\nSession file: /p/s-1.jsonl\nMessages: 4\nCost: 0.25\n\
             Tokens: in 10, out 2, cache read 3, cache write 0, total 15"
        );
    }

    #[test]
    fn an_export_is_named_after_its_session() {
        assert_eq!(export_name("a.b/c-1_d"), "pi-session-a_b_c-1_d.html");
    }

    #[test]
    fn the_changelog_is_the_package_s() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let package = dir.path().join(PACKAGE);
        let script = package.join("dist").join("bundle").join("cli.js");
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(&script, "").unwrap();
        fs::write(package.join(CHANGELOG), "x".repeat(MAX_CHANGELOG_CHARS + 1)).unwrap();
        // A shim next to `node_modules`; its name is Windows' own there.
        let shim = dir.path().join(if cfg!(windows) { "pi.cmd" } else { "pi" });
        fs::write(&shim, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(changelog(&script).ends_with("\n\n...(truncated)..."));
        }
        assert!(changelog(&shim).starts_with("xxx"));
        assert_eq!(
            changelog(&dir.path().join("missing")),
            "Changelog not found (couldn't locate pi installation)."
        );
    }
}
