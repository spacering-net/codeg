//! claude driver: `mcp_command` (task G2).
//!
//! `/mcp`, run here instead of being sent. In a session without a terminal
//! the CLI only counts its servers, and refuses to reconnect, enable or
//! disable one; the control protocol does all of it. As claude-agent-acp's
//! (its `mcp-command.js`):
//!
//! - `/mcp`: the servers, by status, with each one's error and tool count;
//! - `/mcp reconnect [<server>|all]`: with no name, every server that isn't
//!   connected and isn't disabled;
//! - `/mcp enable|disable <server>|all`.
//!
//! Any other argument goes to the CLI.

use codeg_protocol::agent::Failure;
use futures::future::join_all;
use serde_json::Value;

use super::control::{ControlChannel, ControlError};

/// The command's name, and what the list says of it.
pub const MCP_COMMAND: &str = "mcp";
pub const MCP_DESCRIPTION: &str =
    "Show the MCP servers and their status, or reconnect, enable, or disable a server";
pub const MCP_HINT: &str = "[reconnect|enable|disable [<server>|all]]";

/// The longest error shown for a server.
const MAX_ERROR_CHARS: usize = 160;

/// The statuses in the order they are listed, with their heading and what
/// the summary counts them as.
const GROUPS: &[(&str, &str, &str)] = &[
    ("failed", "Failed", "failed"),
    ("needs-auth", "Needs authentication", "need authentication"),
    ("pending", "Connecting", "connecting"),
    ("connected", "Connected", "connected"),
    ("disabled", "Disabled", "disabled"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Reconnect,
    Enable,
    Disable,
}

impl Action {
    fn parse(word: &str) -> Option<Self> {
        match word.to_ascii_lowercase().as_str() {
            "reconnect" => Some(Self::Reconnect),
            "enable" => Some(Self::Enable),
            "disable" => Some(Self::Disable),
            _ => None,
        }
    }

    fn verb(self) -> &'static str {
        match self {
            Self::Reconnect => "reconnect",
            Self::Enable => "enable",
            Self::Disable => "disable",
        }
    }

    fn done(self) -> &'static str {
        match self {
            Self::Reconnect => "Reconnected",
            Self::Enable => "Enabled",
            Self::Disable => "Disabled",
        }
    }

    /// Whether `all` takes in a server with this status.
    fn applies(self, status: &str) -> bool {
        match self {
            Self::Reconnect => matches!(status, "failed" | "pending" | "needs-auth"),
            Self::Enable => status == "disabled",
            Self::Disable => status != "disabled",
        }
    }

    fn nothing_to_do(self) -> &'static str {
        match self {
            Self::Reconnect => {
                "Every MCP server is connected or disabled. There is nothing to reconnect."
            }
            Self::Enable => "Every MCP server is already enabled.",
            Self::Disable => "Every MCP server is already disabled.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpCommand {
    Status,
    All(Action),
    One(Action, String),
    /// `enable` or `disable` naming no server.
    Unnamed(Action),
}

/// The `/mcp` command `text` is, if it is one Codeg runs.
pub fn parse_command(text: &str) -> Option<McpCommand> {
    let mut words = text.split_whitespace();
    if words.next()?.strip_prefix('/') != Some(MCP_COMMAND) {
        return None;
    }
    let Some(action) = words.next() else {
        return Some(McpCommand::Status);
    };
    let action = Action::parse(action)?;
    let server = words.collect::<Vec<_>>().join(" ");
    Some(match server.as_str() {
        "all" => McpCommand::All(action),
        "" if action == Action::Reconnect => McpCommand::All(action),
        "" => McpCommand::Unnamed(action),
        _ => McpCommand::One(action, server),
    })
}

/// Run `command`; its answer, in markdown. What the CLI refuses is part of
/// the answer; a failure is a CLI that can't be asked, with nothing changed.
#[allow(clippy::result_large_err)]
pub async fn run(control: &ControlChannel, command: &McpCommand) -> Result<String, Failure> {
    let servers = match read_servers(control).await {
        Ok(servers) => servers,
        Err(ControlError::Refused { message, .. }) => return Ok(unread(&message)),
        Err(error) => return Err(error.into_failure()),
    };
    let (action, targets) = match command {
        McpCommand::Status => return Ok(status_text(&servers)),
        McpCommand::Unnamed(action) => {
            let verb = action.verb();
            let ask = format!("Name a server or `all`, for example `/mcp {verb} <server>`.");
            return Ok(format!("{ask}\n\n{}", status_text(&servers)));
        }
        McpCommand::One(action, name) => {
            if !servers.iter().any(|server| server.name == *name) {
                let unknown = format!("There's no MCP server named {}.", code(name));
                return Ok(format!("{unknown}\n\n{}", status_text(&servers)));
            }
            (*action, vec![name.clone()])
        }
        McpCommand::All(action) => {
            let mut names: Vec<String> = servers
                .iter()
                .filter(|server| action.applies(&server.status))
                .map(|server| server.name.clone())
                .collect();
            names.dedup();
            if names.is_empty() {
                let nothing = action.nothing_to_do();
                return Ok(format!("{nothing}\n\n{}", status_text(&servers)));
            }
            (*action, names)
        }
    };
    let results = join_all(targets.iter().map(|name| async move {
        let reply = match action {
            Action::Reconnect => control.mcp_reconnect(name).await,
            Action::Enable => control.mcp_toggle(name, true).await,
            Action::Disable => control.mcp_toggle(name, false).await,
        };
        match reply {
            Ok(_) => format!("- {} {}", action.done(), code(name)),
            Err(error) => {
                let why = reason(error);
                let (verb, name) = (action.verb(), code(name));
                format!("- Couldn't {verb} {name}: {}", short_error(&why))
            }
        }
    }))
    .await;
    // The command ran, whatever becomes of this.
    let after = match read_servers(control).await {
        Ok(servers) => status_text(&servers),
        Err(error) => unread(&reason(error)),
    };
    Ok(format!("{}\n\n{after}", results.join("\n")))
}

/// Why a request failed, in the CLI's own words when it refused it.
fn reason(error: ControlError) -> String {
    match error {
        ControlError::Refused { message, .. } => message,
        other => other.to_string(),
    }
}

fn unread(why: &str) -> String {
    format!("Couldn't read the MCP servers: {}", short_error(why))
}

struct Server {
    name: String,
    status: String,
    error: Option<String>,
    tools: Option<usize>,
}

async fn read_servers(control: &ControlChannel) -> Result<Vec<Server>, ControlError> {
    let reply = control.mcp_status().await?;
    let servers = reply.payload.get("mcpServers").and_then(Value::as_array);
    Ok(servers
        .into_iter()
        .flatten()
        .filter_map(|server| {
            let text = |key: &str| server.get(key).and_then(Value::as_str).map(str::to_string);
            Some(Server {
                name: text("name")?,
                status: text("status").unwrap_or_else(|| "unknown".to_string()),
                error: text("error").filter(|error| !error.trim().is_empty()),
                tools: server.get("tools").and_then(Value::as_array).map(Vec::len),
            })
        })
        .collect())
}

/// The servers as a summary line and one list for each status.
fn status_text(servers: &[Server]) -> String {
    if servers.is_empty() {
        return "No MCP servers are configured.".to_string();
    }
    let mut groups: Vec<(&str, &str, &str)> = GROUPS.to_vec();
    for server in servers {
        // A status of a newer CLI is listed under its own name.
        let status = server.status.as_str();
        if !groups.iter().any(|(known, _, _)| *known == status) {
            groups.push((status, status, status));
        }
    }
    let mut counts = Vec::new();
    let mut blocks = Vec::new();
    for (status, title, counted) in groups {
        let members: Vec<&Server> = servers.iter().filter(|s| s.status == status).collect();
        match members.len() {
            0 => continue,
            1 if status == "needs-auth" => counts.push("1 needs authentication".to_string()),
            count => counts.push(format!("{count} {counted}")),
        }
        let lines: Vec<String> = members.into_iter().map(server_line).collect();
        blocks.push(format!("**{title}**\n{}", lines.join("\n")));
    }
    let total = servers.len();
    blocks.insert(0, format!("**MCP servers:** {total} ({})", counts.join(", ")));
    if servers.iter().any(|s| Action::Reconnect.applies(&s.status)) {
        blocks.push(
            "Run `/mcp reconnect <server>` to reconnect one server, or `/mcp reconnect` to \
             reconnect every server that is not connected and not disabled."
                .to_string(),
        );
    }
    blocks.join("\n\n")
}

fn server_line(server: &Server) -> String {
    let tools = server.tools.map(|count| match count {
        1 => "1 tool".to_string(),
        count => format!("{count} tools"),
    });
    let details: Vec<String> = server
        .error
        .as_deref()
        .map(short_error)
        .into_iter()
        .chain(tools)
        .collect();
    let name = code(&server.name);
    if details.is_empty() {
        format!("- {name}")
    } else {
        format!("- {name}: {}", details.join("; "))
    }
}

/// `text` as inline code.
pub(super) fn code(text: &str) -> String {
    if text.contains('`') {
        format!("`` {text} ``")
    } else {
        format!("`{text}`")
    }
}

/// An error on one line, cut to [`MAX_ERROR_CHARS`].
fn short_error(error: &str) -> String {
    one_line(error, MAX_ERROR_CHARS)
}

/// `text` on one line of at most `max_chars`, with no markdown in it.
pub(super) fn one_line(text: &str, max_chars: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = if line.chars().count() > max_chars {
        let kept: String = line.chars().take(max_chars - 1).collect();
        format!("{}\u{2026}", kept.trim_end())
    } else {
        line
    };
    let mut escaped = String::with_capacity(cut.len());
    for ch in cut.chars() {
        if matches!(ch, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '|') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use codeg_protocol::agent::FailureClass;
    use serde_json::json;

    use super::super::control::NoHandler;
    use super::super::options::ProbeRouter;
    use super::super::transport::memory::{
        control_error, control_success, MemorySpawner, Responder,
    };
    use super::super::transport::{Outbox, Transport};
    use super::*;

    #[test]
    fn the_command_is_parsed_as_the_adapter_did() {
        let all = |action| Some(McpCommand::All(action));
        assert_eq!(parse_command(" /mcp "), Some(McpCommand::Status));
        assert_eq!(parse_command("/mcp reconnect"), all(Action::Reconnect));
        assert_eq!(parse_command("/mcp Disable all"), all(Action::Disable));
        assert_eq!(
            parse_command("/mcp enable my server"),
            Some(McpCommand::One(Action::Enable, "my server".to_string()))
        );
        assert_eq!(
            parse_command("/mcp enable"),
            Some(McpCommand::Unnamed(Action::Enable))
        );
        for other in ["/mcp add x", "/mcp:db:query", "/mcps", "mcp", ""] {
            assert_eq!(parse_command(other), None, "{other}");
        }
    }

    /// Two servers: `db` failed until it is reconnected, `web` disabled and
    /// never enabled.
    fn cli() -> Responder {
        let reconnected = std::sync::atomic::AtomicBool::new(false);
        let order = std::sync::atomic::Ordering::SeqCst;
        Arc::new(move |frame: &Value| {
            let id = frame["request_id"].as_str().unwrap_or_default();
            match frame["request"]["subtype"].as_str() {
                Some("mcp_status") => {
                    let db = if reconnected.load(order) {
                        json!({ "name": "db", "status": "connected", "tools": [{}, {}] })
                    } else {
                        json!({ "name": "db", "status": "failed", "error": "spawn\n db_x ENOENT" })
                    };
                    let web = json!({ "name": "web", "status": "disabled" });
                    vec![control_success(id, json!({ "mcpServers": [db, web] }))]
                }
                Some("mcp_reconnect") => {
                    reconnected.store(true, order);
                    vec![control_success(id, json!({}))]
                }
                Some("mcp_toggle") => vec![control_error(id, "Blocked by policy")],
                _ => Vec::new(),
            }
        })
    }

    fn connected(spawner: &MemorySpawner) -> (Arc<ControlChannel>, Transport) {
        let (outbox, pipe) = Outbox::new();
        let control = Arc::new(ControlChannel::new(outbox, Arc::new(NoHandler)));
        let router = Arc::new(ProbeRouter(Arc::clone(&control)));
        let transport = Transport::start(spawner.open(), pipe, router);
        (control, transport)
    }

    #[tokio::test]
    async fn only_a_cli_that_cant_be_asked_is_a_failure() {
        // It lists its one server once, then refuses to.
        let listed = std::sync::atomic::AtomicBool::new(false);
        let spawner = MemorySpawner::new(Arc::new(move |frame: &Value| {
            let id = frame["request_id"].as_str().unwrap_or_default();
            let asked = frame["request"]["subtype"].as_str();
            if asked != Some("mcp_status") {
                return vec![control_success(id, json!({}))];
            }
            if listed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return vec![control_error(id, "MCP is off")];
            }
            let web = json!({ "name": "web", "status": "disabled" });
            vec![control_success(id, json!({ "mcpServers": [web] }))]
        }));
        let (control, transport) = connected(&spawner);

        // The change is made, so the command wasn't refused.
        let enable = parse_command("/mcp enable web").unwrap();
        assert_eq!(
            run(&control, &enable).await.unwrap(),
            "- Enabled `web`\n\nCouldn't read the MCP servers: MCP is off"
        );
        assert_eq!(
            run(&control, &McpCommand::Status).await.unwrap(),
            "Couldn't read the MCP servers: MCP is off"
        );

        spawner.peers()[0].exit(Some(1));
        transport.exited().await;
        let failure = run(&control, &McpCommand::Status).await.unwrap_err();
        assert_eq!(failure.class, FailureClass::Transport);
        transport.close().await;
    }

    #[tokio::test]
    async fn it_lists_the_servers_and_changes_them() {
        let spawner = MemorySpawner::new(cli());
        let (control, transport) = connected(&spawner);

        let answer = run(&control, &McpCommand::Status).await.unwrap();
        assert!(
            answer.starts_with(
                "**MCP servers:** 2 (1 failed, 1 disabled)\n\n\
                 **Failed**\n- `db`: spawn db\\_x ENOENT\n\n**Disabled**\n- `web`\n\nRun "
            ),
            "{answer}"
        );

        let enabled = parse_command("/mcp enable web").unwrap();
        let answer = run(&control, &enabled).await.unwrap();
        assert!(
            answer.starts_with("- Couldn't enable `web`: Blocked by policy\n\n"),
            "{answer}"
        );

        let reconnect = parse_command("/mcp reconnect").unwrap();
        assert_eq!(
            run(&control, &reconnect).await.unwrap(),
            "- Reconnected `db`\n\n**MCP servers:** 2 (1 connected, 1 disabled)\n\n\
             **Connected**\n- `db`: 2 tools\n\n**Disabled**\n- `web`"
        );
        assert!(run(&control, &reconnect)
            .await
            .unwrap()
            .starts_with("Every MCP server is connected or disabled."));

        let unknown = McpCommand::One(Action::Disable, "nope".to_string());
        assert!(run(&control, &unknown)
            .await
            .unwrap()
            .starts_with("There's no MCP server named `nope`."));
        transport.close().await;
    }
}
