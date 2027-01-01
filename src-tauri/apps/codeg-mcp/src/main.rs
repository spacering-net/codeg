//! `codeg-mcp` — the per-launch stdio MCP companion that an agent CLI runs
//! to surface codeg's tools to its LLM: the ones agents have for one another
//! (`start_agent` etc.), `check_user_feedback` (pull the user's mid-turn
//! steering notes), `ask_user_question` (wait on a multiple-choice card), and
//! `get_session_info` (resolve a referenced session by id), plus the
//! chat-authoring tools (`create_automation` / `create_work_task`) and the
//! `submit_result` of a `codeg-cli --output-schema` run, gated by the
//! `--features` groups (`delegation` / `agents` / `feedback` / `ask` /
//! `sessions` / `tasks` / `result` / `automations` / `taskboard`).
//!
//! The agent's MCP config (injected by codeg via `load_mcp_servers_for_agent`)
//! spawns this binary with
//!
//!   codeg-mcp \
//!     --parent-connection-id <uuid> \
//!     --socket-path <abs path> \
//!     --token <ephemeral secret>
//!
//! and the binary exits early without a socket or a token. Every call goes by
//! the token; the connection id only names the launch in a process list.
//! `--custom-agents` optionally carries the `custom:<id>` slugs registered
//! in the parent, so `start_agent`'s schema can offer them as targets;
//! `--disabled-agents` optionally names the built-ins to drop from that
//! schema so only agents enabled in settings are advertised;
//! `--agent-instances` optionally carries the added agent instances an agent
//! may name (`kind@slug`, `=metered` after one that is paid by use), offered as
//! targets too.
//! Everything heavyweight — JSON-RPC dispatch, UDS round-trip, MCP tool
//! schema, cancellation tracking — lives in
//! the `codeg_mcp` library (`companion`, `relay`, `parent_watcher`) and
//! `codeg_protocol::acp::delegation::transport` so it's unit-testable
//! without spawning a process.
//!
//! Stdin lines are dispatched concurrently: synchronous methods
//! (`initialize`, `tools/list`) emit a response inline, `tools/call`
//! spawns a tokio task that drives the UDS round-trip racing a cancel
//! channel, and `notifications/cancelled` wakes the relevant task without
//! blocking the reader. Stdout writes are serialized through a mutex so
//! interleaved frames never corrupt the wire.

use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;

use codeg_mcp::companion::{
    dispatch_line, CompanionContext, CompanionFeatures, InflightCalls, LineAction,
};
use codeg_mcp::parent_watcher::{wait_for_parent_exit, DEFAULT_POLL_INTERVAL};
use codeg_mcp::relay::{relay, write_message};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::Mutex;

struct Args {
    socket_path: String,
    token: String,
    /// Optional PID of the codeg / codeg-server process that owns this
    /// session. When set, codeg-mcp exits as soon as the parent is gone so
    /// orphaned companions don't keep the binary file locked (Windows
    /// upgrade failure) or hold open a UDS / pipe nobody will ever read
    /// from. Omitted by older parents — backward compatible.
    parent_pid: Option<u32>,
    /// Comma-joined tool groups to expose (e.g.
    /// `delegation,feedback,ask,sessions,automations,taskboard`). Omitted by parents that predate
    /// feature gating; see `CompanionFeatures::parse` (defaults to
    /// delegation-only).
    features: Option<String>,
    /// Comma-joined `custom:<id>` slugs of the custom ACP agents registered
    /// in the parent at injection time, appended to `start_agent`'s
    /// `agent_type` enum. Omitted when the parent has none (the embedded
    /// builtin-only schema is served unchanged).
    custom_agents: Option<String>,
    /// Comma-joined wire slugs of the built-in agents the user has disabled
    /// in settings, removed from `start_agent`'s `agent_type` enum so
    /// only launchable targets are advertised. Omitted when nothing is
    /// disabled (disabled customs are simply left out of `--custom-agents`).
    disabled_agents: Option<String>,
    /// Comma-joined added agent instances (`kind@slug`) enabled at injection
    /// time, appended to `start_agent`'s `agent_type` enum after the
    /// built-ins and customs — only those whose kind is still offered.
    /// Omitted when there are none.
    agent_instances: Option<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut socket_path = None;
    let mut token = None;
    let mut parent_pid = None;
    let mut features = None;
    let mut custom_agents = None;
    let mut disabled_agents = None;
    let mut agent_instances = None;

    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--parent-connection-id" => {
                iter.next()
                    .ok_or_else(|| "--parent-connection-id requires a value".to_string())?;
            }
            "--socket-path" => {
                socket_path = Some(
                    iter.next()
                        .ok_or_else(|| "--socket-path requires a value".to_string())?,
                );
            }
            "--token" => {
                token = Some(
                    iter.next()
                        .ok_or_else(|| "--token requires a value".to_string())?,
                );
            }
            "--parent-pid" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| "--parent-pid requires a value".to_string())?;
                parent_pid = Some(
                    raw.parse::<u32>()
                        .map_err(|e| format!("--parent-pid must be a u32: {e}"))?,
                );
            }
            "--features" => {
                features = Some(
                    iter.next()
                        .ok_or_else(|| "--features requires a value".to_string())?,
                );
            }
            "--custom-agents" => {
                custom_agents = Some(
                    iter.next()
                        .ok_or_else(|| "--custom-agents requires a value".to_string())?,
                );
            }
            "--disabled-agents" => {
                disabled_agents = Some(
                    iter.next()
                        .ok_or_else(|| "--disabled-agents requires a value".to_string())?,
                );
            }
            "--agent-instances" => {
                agent_instances = Some(
                    iter.next()
                        .ok_or_else(|| "--agent-instances requires a value".to_string())?,
                );
            }
            "--help" | "-h" => {
                println!(
                    "codeg-mcp --parent-connection-id <uuid> --socket-path <path> --token <secret> [--parent-pid <pid>] [--features delegation,agents,feedback,ask,sessions,tasks,result] [--custom-agents custom:<id>,...] [--disabled-agents <agent>,...] [--agent-instances <agent>@<account>,...]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown arg: {other}")),
        }
    }
    Ok(Args {
        socket_path: socket_path.ok_or_else(|| "missing --socket-path".to_string())?,
        token: token.ok_or_else(|| "missing --token".to_string())?,
        parent_pid,
        features,
        custom_agents,
        disabled_agents,
        agent_instances,
    })
}

/// Split an optional comma-joined arg value into its non-empty entries.
fn parse_csv(raw: Option<&str>) -> Vec<String> {
    raw.map(|csv| {
        csv.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    })
    .unwrap_or_default()
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    // Stderr-only subscriber: stdout is the JSON-RPC protocol channel, and
    // concurrent mcp processes share no log file. No hub/buffer/emitter.
    let _log_guard = codeg_base::logging::init::init_mcp();

    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "codeg-mcp: {e}");
            return ExitCode::from(2);
        }
    };
    let ctx = CompanionContext {
        socket_path: args.socket_path,
        token: args.token,
        features: CompanionFeatures::parse(args.features.as_deref()),
        custom_agents: parse_csv(args.custom_agents.as_deref()),
        disabled_agents: parse_csv(args.disabled_agents.as_deref()),
        agent_instances: parse_csv(args.agent_instances.as_deref()),
        result_schema: Default::default(),
    };

    let stdin = tokio::io::stdin();
    let stdout = Arc::new(Mutex::new(tokio::io::stdout()));
    let inflight = Arc::new(InflightCalls::new());
    let mut lines = BufReader::new(stdin).lines();

    // Optional parent-PID watchdog. Composed as a separate future so the
    // main loop can race it against stdin reads via `tokio::select!`;
    // when no PID was provided we substitute a never-ready future, which
    // tokio's branch evaluation skips for free.
    let watchdog: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> =
        match args.parent_pid {
            Some(pid) => Box::pin(wait_for_parent_exit(pid, DEFAULT_POLL_INTERVAL)),
            None => Box::pin(std::future::pending()),
        };
    tokio::pin!(watchdog);

    loop {
        tokio::select! {
            // Bias toward parent-exit detection: if the watchdog fires
            // mid-stdin-read we want to bail rather than finish a round-trip
            // whose response no one will read.
            biased;
            _ = &mut watchdog => {
                let _ = writeln!(
                    std::io::stderr(),
                    "codeg-mcp: parent process exited, shutting down"
                );
                // The sockets of the calls in flight close with the process,
                // which is how the parent learns that nobody waits for them.
                // Hard exit on purpose: `tokio::io::stdin()` parks a
                // blocking worker thread that the runtime can't cancel,
                // so returning normally would keep the process alive
                // until the parent agent CLI also closes stdin — defeating
                // the watchdog. The agent CLI sees the stdout pipe close
                // and tears down its MCP client cleanly.
                std::process::exit(0);
            }
            line_result = lines.next_line() => {
                let line = match line_result {
                    Ok(Some(l)) => l,
                    Ok(None) => break,
                    Err(e) => {
                        let _ = writeln!(std::io::stderr(), "codeg-mcp: read stdin: {e}");
                        return ExitCode::from(1);
                    }
                };
                let line = line.trim().to_string();
                if line.is_empty() {
                    continue;
                }
                let action = dispatch_line(&ctx, inflight.clone(), &line).await;
                match action {
                    LineAction::Respond(resp) => {
                        if let Err(e) = write_message(&stdout, &resp).await {
                            let _ = writeln!(std::io::stderr(), "codeg-mcp: write stdout: {e}");
                            return ExitCode::from(1);
                        }
                    }
                    LineAction::Spawn(spawned) => {
                        // Drive the round-trip in a detached task so the
                        // stdin reader stays responsive — the next line may
                        // be a `notifications/cancelled` for THIS request.
                        let stdout = stdout.clone();
                        tokio::spawn(async move {
                            if let Err(e) = relay(&stdout, spawned).await {
                                let _ = writeln!(
                                    std::io::stderr(),
                                    "codeg-mcp: write stdout: {e}"
                                );
                            }
                        });
                    }
                    LineAction::Silent => {}
                }
            }
        }
    }
    ExitCode::SUCCESS
}
