//! The part of the diagnostics report about the conversation it was opened
//! from. All of it is what Codeg itself holds: nothing is asked of a CLI that
//! may hang.

use chrono::{DateTime, TimeDelta, Utc};
use codeg_protocol::agent::{Request, RequestPayload};

use super::preflight::diag_check;
use super::*;
use crate::acp::connection::hosted;
use crate::acp::session_state::Transcript;
use crate::acp::stderr_tail::sanitize_diagnostic;
use crate::driver::shell::shell_of;
use crate::drivers::{error_output, runtime};

/// How much of the CLI's error output is told.
const ERROR_LINES: usize = 20;
const ERROR_BYTES: usize = 8 * 1024;
/// How much of a failure's own words is told.
const MESSAGE_CHARS: usize = 1000;
/// How many of the requests that wait are named.
const REQUESTS: usize = 10;

/// What is known of the connection `connection_id`: its account and CLI, what
/// it is at, what waits for an answer (never what was asked), what failed
/// last, and the last of what its CLI wrote to stderr.
pub(super) async fn connection_section(
    manager: &ConnectionManager,
    connection_id: &str,
) -> DiagSection {
    let info = |label: &str, value: &str| diag_check(label, value, DiagLevel::Info, None);
    let section = |checks| DiagSection {
        title: "This conversation".to_string(),
        checks,
    };
    let Some((state, emitter)) = manager.get_state_and_emitter(connection_id).await else {
        return section(vec![diag_check(
            "connection",
            "ended",
            DiagLevel::Warn,
            Some("its agent isn't running any more; the conversation shows what it ended with"),
        )]);
    };
    let (agent, status, active_at, last_error) = {
        let state = state.read().await;
        (
            state.agent_type,
            hosted::shown_status(&state),
            state.last_activity_at,
            state.last_error.clone(),
        )
    };
    let now = Utc::now();
    let mut checks = vec![info("agent", &agent.to_string())];

    let hosted = hosted::of(connection_id);
    if let Some(hosted) = &hosted {
        let launch = hosted.launch();
        let located = runtime::installed().and_then(|clis| clis.located(&launch.program));
        let version = match located {
            Some(cli) if cli.managed => format!("{} (installed by Codeg)", cli.version),
            Some(cli) => cli.version,
            None => "unknown".to_string(),
        };
        checks.push(info("account", &launch.instance.to_string()));
        checks.push(info("CLI", &launch.program.display().to_string()));
        checks.push(info("CLI version", &version));
    }

    let level = match status {
        ConnectionStatus::Disconnected | ConnectionStatus::Error => DiagLevel::Warn,
        _ => DiagLevel::Info,
    };
    let quiet = age(now - active_at);
    let status = format!("{}, last event {quiet} ago", name_of(&status));
    checks.push(diag_check("connection", &status, level, None));

    let shell = shell_of(connection_id);
    let (requests, failure) = match &shell {
        Some(shell) => shell.read_transcript(|transcript| {
            let failures = transcript.turns().filter_map(|turn| turn.failure.clone());
            (waiting(transcript, active_at, now), failures.last())
        }),
        None => (Vec::new(), None),
    };
    checks.push(info("unanswered requests", &list(&requests)));
    if failure.is_none() && last_error.is_none() {
        checks.push(info("last failure", "none"));
    }
    if let Some(failure) = failure {
        let code = failure.native_code.map(|code| format!(", {code}"));
        let class = name_of(&failure.class) + &code.unwrap_or_default();
        let words = told(&format!("[{class}] {}", failure.message));
        checks.push(diag_check("last failure", &words, DiagLevel::Warn, None));
    }
    if let Some(error) = last_error {
        let code = error.code.map(|code| format!("[{code}] "));
        let words = told(&(code.unwrap_or_default() + &error.message));
        checks.push(diag_check("last error", &words, DiagLevel::Warn, None));
    }

    let output = shell.and_then(|shell| error_output::of(&shell.event_sink(&emitter)));
    let output = match output {
        Some(output) => list(&output.tail_since(0, ERROR_LINES, ERROR_BYTES).lines),
        None => "not available".to_string(),
    };
    let shared = hosted.is_some() && agent == AgentType::Codex;
    checks.push(diag_check(
        "CLI error output, last lines",
        &output,
        DiagLevel::Info,
        shared.then_some("shared by all Codex conversations of this account"),
    ));
    section(checks)
}

/// Each open request's kind, and for how long it has waited.
fn waiting(transcript: &Transcript, active_at: DateTime<Utc>, now: DateTime<Utc>) -> Vec<String> {
    let requests = transcript.open_requests();
    let mut told: Vec<String> = requests
        .iter()
        .take(REQUESTS)
        .map(|request| {
            let item = request.item_id.as_ref().and_then(|id| transcript.item(id));
            let waited = match item.and_then(|item| item.at) {
                Some(asked_at) => age(now - asked_at),
                // It came with the last event, or before it.
                None => format!("at least {}", age(now - active_at)),
            };
            format!("{}, waiting {waited}", kind_of(request))
        })
        .collect();
    if requests.len() > REQUESTS {
        told.push(format!("and {} more", requests.len() - REQUESTS));
    }
    told
}

fn kind_of(request: &Request) -> String {
    match &request.payload {
        RequestPayload::Approval { subject, .. } => format!("approval ({})", name_of(subject)),
        RequestPayload::Question { .. } => "question".to_string(),
        RequestPayload::Form { .. } => "form".to_string(),
        RequestPayload::Url { .. } => "link to open".to_string(),
        _ => "unknown".to_string(),
    }
}

/// `value`'s name on the wire (`prompting`, `usage_limit`).
fn name_of(value: &impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        _ => "unknown".to_string(),
    }
}

fn list(lines: &[String]) -> String {
    if lines.is_empty() {
        return "none".to_string();
    }
    lines.join("\n")
}

/// An agent's words, without credentials and not too long.
fn told(text: &str) -> String {
    let text = sanitize_diagnostic(text);
    match text.char_indices().nth(MESSAGE_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

fn age(elapsed: TimeDelta) -> String {
    match elapsed.num_seconds().max(0) {
        seconds @ 0..=119 => format!("{seconds} s"),
        seconds @ 120..=7199 => format!("{} min", seconds / 60),
        seconds => format!("{} h", seconds / 3600),
    }
}
