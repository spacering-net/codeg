//! claude driver: `status_command`.
//!
//! `/status`, run here instead of being sent: the CLI refuses it to a session
//! without a terminal. It says what Codex's does (`drivers::codex::commands`),
//! line for line: what the session runs with, the account, and what it used;
//! and which Claude Code runs.

use std::time::Duration;

use chrono::{DateTime, Local};
use codeg_protocol::agent::ContextUsage;
use serde_json::Value;

use super::{turn, ClaudeSession};
use crate::usage_limits::model::UsageWindow;

/// The command's name, and what the list says of it.
pub const STATUS_COMMAND: &str = "status";
pub const STATUS_DESCRIPTION: &str = "Display session configuration and token usage.";

/// How long the CLI may take to count its context.
const CONTEXT_WAIT: Duration = Duration::from_secs(5);
const NOT_AVAILABLE: &str = "data not available yet";

/// Whether `text` is the command, whatever is typed after it.
pub fn is_command(text: &str) -> bool {
    let word = text.split_whitespace().next();
    word.and_then(|word| word.strip_prefix('/')) == Some(STATUS_COMMAND)
}

/// The tokens of every request of the session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Spent {
    /// New input, what was written to the cache included.
    input: u64,
    cached: u64,
    output: u64,
}

impl Spent {
    /// What a root `result` adds up so far (`modelUsage`).
    pub(super) fn read(result: &Value) -> Option<Self> {
        let models = result.get("modelUsage").and_then(Value::as_object)?;
        let mut spent = Self::default();
        for usage in models.values() {
            let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
            spent.input += count("inputTokens") + count("cacheCreationInputTokens");
            spent.cached += count("cacheReadInputTokens");
            spent.output += count("outputTokens");
        }
        Some(spent)
    }
}

/// What the answer says.
#[derive(Default)]
struct Status {
    version: Option<String>,
    model: Option<String>,
    directory: String,
    mode: Option<String>,
    account: Option<Value>,
    session: String,
    spent: Option<Spent>,
    context: Option<ContextUsage>,
    limits: Vec<UsageWindow>,
}

pub(super) async fn run(session: &ClaudeSession) -> String {
    let context = match session.turn.context_now() {
        Some(usage) => Some(usage),
        None => turn::ask_context(&session.control, CONTEXT_WAIT)
            .await
            .ok()
            .flatten(),
    };
    let (model, mode) = session.options.model_and_mode();
    let started = session.initialize_response();
    let account = started.and_then(|response| response.raw.get("account"));
    let report = crate::usage_limits::report_of(&session.instance);
    let limits = report
        .as_ref()
        .and_then(|report| report.state.figures())
        .map(|figures| figures.windows.clone());
    let status = Status {
        version: started.and_then(|response| response.claude_code_version.clone()),
        model,
        directory: session.open.cwd.display().to_string(),
        mode,
        account: account.cloned(),
        session: session.turn.session_id(),
        spent: session.turn.spent(),
        context,
        limits: limits.unwrap_or_default(),
    };
    status_text(&status, Local::now())
}

fn status_text(status: &Status, now: DateTime<Local>) -> String {
    let unknown = |value: &Option<String>| value.clone().unwrap_or_else(|| "unknown".to_string());
    let mut lines = vec![
        format!("**Version:** {}", unknown(&status.version)),
        format!("**Model:** {}", unknown(&status.model)),
        format!("**Directory:** {}", status.directory),
        format!("**Approval:** {}", unknown(&status.mode)),
        format!("**Account:** {}", account_text(status.account.as_ref())),
        format!("**Session:** `{}`", status.session),
        String::new(),
    ];
    lines.push(match &status.spent {
        Some(spent) => format!(
            "**Token usage:** {} total  ({} input + {} cached input, {} output)",
            tokens(spent.input + spent.cached + spent.output),
            tokens(spent.input),
            tokens(spent.cached),
            tokens(spent.output),
        ),
        None => format!("**Token usage:** {NOT_AVAILABLE}"),
    });
    lines.push(match &status.context {
        Some(ContextUsage { used, size }) if *size > 0 => {
            let percent = (*used as f64 / *size as f64 * 100.0).round();
            let (used, size) = (tokens(*used), tokens(*size));
            format!("**Context window:** {percent}% used ({used} used / {size})")
        }
        _ => format!("**Context window:** {NOT_AVAILABLE}"),
    });
    if status.limits.is_empty() {
        lines.push(format!("**Limits:** {NOT_AVAILABLE}"));
    }
    lines.extend(status.limits.iter().map(|window| limit_line(window, now)));
    // Hard line breaks: one line each.
    lines.join("  \n")
}

/// Who the session is signed in as (the `initialize` answer's `account`).
fn account_text(account: Option<&Value>) -> String {
    let Some(account) = account else {
        return "unknown".to_string();
    };
    let text = |key: &str| {
        account
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    match text("apiProvider") {
        None | Some("firstParty" | "gateway") => {}
        Some("bedrock") => return "Amazon Bedrock".to_string(),
        Some("vertex") => return "Google Vertex AI".to_string(),
        Some("foundry") => return "Microsoft Foundry".to_string(),
        Some(other) => return other.to_string(),
    }
    let (email, plan) = (text("email"), text("subscriptionType"));
    if email.is_some() || plan.is_some() {
        let plan = plan.map(|plan| format!(" {plan}")).unwrap_or_default();
        let email = email.map(|email| format!(" ({email})")).unwrap_or_default();
        return format!("Claude{plan}{email}");
    }
    let key = |name: &str| text(name).is_some_and(|source| source != "none");
    if key("apiKeySource") || key("tokenSource") {
        "API key configured".to_string()
    } else {
        "not logged in".to_string()
    }
}

/// `950`, `1.2K`, `3.4M`.
fn tokens(count: u64) -> String {
    match count {
        1_000_000.. => format!("{:.1}M", count as f64 / 1e6),
        1_000.. => format!("{:.1}K", count as f64 / 1e3),
        _ => count.to_string(),
    }
}

fn limit_line(window: &UsageWindow, now: DateTime<Local>) -> String {
    let prefix = window
        .scope_label
        .as_ref()
        .map(|scope| format!("{scope} "))
        .unwrap_or_default();
    let label = match window.duration_mins {
        None | Some(0) => "Limit".to_string(),
        Some(10_080) => "Weekly limit".to_string(),
        Some(minutes) if minutes % 1_440 == 0 => format!("{}d limit", minutes / 1_440),
        Some(minutes) if minutes % 60 == 0 => format!("{}h limit", minutes / 60),
        Some(minutes) => format!("{minutes}m limit"),
    };
    let resets = window
        .resets_at
        .map(|at| {
            let at = at.with_timezone(&Local);
            // The reader may be in another time zone than the server.
            let format = if at.date_naive() == now.date_naive() {
                " (resets %H:%M UTC%:z)"
            } else {
                " (resets %H:%M UTC%:z on %-d %b)"
            };
            at.format(format).to_string()
        })
        .unwrap_or_default();
    let left = (100.0 - window.used_percent).round();
    format!("**{prefix}{label}:** {left}% left{resets}")
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use serde_json::json;

    use super::*;
    use crate::usage_limits::model::WindowKind;

    #[test]
    fn the_first_word_is_the_command() {
        assert!(is_command(" /status now"));
        for other in ["/statusline", "status", "/status:x", ""] {
            assert!(!is_command(other), "{other}");
        }
    }

    #[test]
    fn it_reads_as_codexs_does() {
        let result = json!({ "modelUsage": {
            "claude-opus-5-5": { "inputTokens": 200, "cacheCreationInputTokens": 1_000,
                "cacheReadInputTokens": 2_000_000, "outputTokens": 300 },
            "claude-haiku-5-5": { "inputTokens": 40, "outputTokens": 0 },
        }});
        let now = Local.with_ymd_and_hms(2026, 3, 2, 9, 0, 0).unwrap();
        let window = |minutes, scope: Option<&str>, resets_at| UsageWindow {
            id: "five_hour".to_string(),
            kind: WindowKind::Session,
            label: "Session".to_string(),
            scope_label: scope.map(str::to_string),
            used_percent: 12.4,
            resets_at,
            duration_mins: Some(minutes),
            model_scope: Vec::new(),
        };
        let later = now + chrono::Duration::hours(3);
        let resets = format!(
            "**5h limit:** 88% left (resets 12:00 UTC{})  ",
            later.format("%:z")
        );
        let status = Status {
            version: Some("2.1.358".to_string()),
            model: Some("claude-opus-5-5".to_string()),
            directory: "/work/repo".to_string(),
            mode: Some("Accept edits".to_string()),
            account: Some(json!({
                "email": "me@example.com", "subscriptionType": "max", "apiProvider": "firstParty",
            })),
            session: "sess".to_string(),
            spent: Spent::read(&result),
            context: Some(ContextUsage {
                used: 50_000,
                size: 200_000,
            }),
            limits: vec![
                window(300, None, Some(later.with_timezone(&Utc))),
                window(10_080, Some("Opus"), None),
            ],
        };
        assert_eq!(
            status_text(&status, now).lines().collect::<Vec<_>>(),
            [
                "**Version:** 2.1.358  ",
                "**Model:** claude-opus-5-5  ",
                "**Directory:** /work/repo  ",
                "**Approval:** Accept edits  ",
                "**Account:** Claude max (me@example.com)  ",
                "**Session:** `sess`  ",
                "  ",
                "**Token usage:** 2.0M total  (1.2K input + 2.0M cached input, 300 output)  ",
                "**Context window:** 25% used (50.0K used / 200.0K)  ",
                resets.as_str(),
                "**Opus Weekly limit:** 88% left",
            ]
        );
    }

    #[test]
    fn what_is_not_known_is_said() {
        let text = status_text(&Status::default(), Local::now());
        for line in [
            "**Version:** unknown",
            "**Model:** unknown",
            "**Account:** unknown",
            "**Token usage:** data not available yet",
            "**Context window:** data not available yet",
            "**Limits:** data not available yet",
        ] {
            assert!(text.contains(line), "{line} in {text}");
        }
    }

    #[test]
    fn the_account_is_named_by_what_pays() {
        let named = |account: Value| account_text(Some(&account));
        assert_eq!(
            named(json!({ "tokenSource": "ANTHROPIC_AUTH_TOKEN", "apiProvider": "firstParty" })),
            "API key configured"
        );
        assert_eq!(named(json!({ "apiProvider": "bedrock" })), "Amazon Bedrock");
        assert_eq!(named(json!({ "tokenSource": "none" })), "not logged in");
    }
}
