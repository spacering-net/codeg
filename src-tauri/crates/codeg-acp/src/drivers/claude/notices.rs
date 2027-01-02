//! claude driver: `notices` (task G2).
//!
//! What the CLI tells its host's user beside the reply, in the words
//! claude-agent-acp used (its `session-notices.js`): why a hook stopped a
//! prompt, a model that declined, servers and plugins that did not load, what
//! a plugin writes, Fast mode turned off. [`super::turn`] puts each one in the
//! transcript as a notice item.

use std::collections::HashSet;

use codeg_protocol::agent::NoticeSeverity;
use serde_json::Value;

/// The longest line that can stand as a notice's text; a longer one goes to
/// its detail.
const MAX_TEXT_CHARS: usize = 256;

/// A notice to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announcement {
    pub severity: NoticeSeverity,
    pub text: String,
    pub detail: Option<String>,
}

impl Announcement {
    pub fn warning(text: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            severity: NoticeSeverity::Warning,
            text: text.into(),
            detail: Some(detail.into()).filter(|detail| !detail.is_empty()),
        }
    }
}

fn field<'a>(raw: &'a Value, key: &str) -> Option<&'a str> {
    raw.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// `system/informational`: a hook's block reason or message, a warning.
/// Level `info` is only for the CLI's own transcript view.
pub fn informational(raw: &Value) -> Option<Announcement> {
    let content = field(raw, "content")?;
    let severity = match field(raw, "level") {
        Some("info") => return None,
        Some("warning") => NoticeSeverity::Warning,
        _ => NoticeSeverity::Info,
    };
    let (text, detail) = headline(content).unwrap_or_else(|| {
        let text = if severity == NoticeSeverity::Warning {
            "Claude reported a warning"
        } else {
            "Claude reported a notice"
        };
        (text, content)
    });
    Some(Announcement {
        severity,
        text: text.to_string(),
        detail: (!detail.is_empty()).then(|| detail.to_string()),
    })
}

/// The first line of `content` and the rest; `None` when that line is too long
/// to stand as a notice's text.
fn headline(content: &str) -> Option<(&str, &str)> {
    let (first, rest) = content.split_once('\n').unwrap_or((content, ""));
    let first = first.trim_end();
    (first.chars().count() <= MAX_TEXT_CHARS).then_some((first, rest.trim()))
}

/// `system/ui_log`: a line that a plugin writes for the user, which the CLI's
/// own screen shows under the plugin's name.
pub fn plugin_line(raw: &Value) -> Option<Announcement> {
    let content = field(raw, "text")?;
    let plugin = field(raw, "plugin").unwrap_or("A plugin");
    let (text, detail) = match headline(content) {
        Some((first, rest)) => (format!("{plugin}: {first}"), rest),
        None => (format!("{plugin} reported a notice"), content),
    };
    Some(Announcement {
        severity: NoticeSeverity::Info,
        text,
        detail: (!detail.is_empty()).then(|| detail.to_string()),
    })
}

/// `system/model_refusal_fallback`: a model declined, and another answered.
pub fn model_fallback(raw: &Value) -> Option<Announcement> {
    let original = field(raw, "original_model")?;
    let fallback = field(raw, "fallback_model")?;
    let category = field(raw, "api_refusal_category")
        .map(|category| format!(" ({category})"))
        .unwrap_or_default();
    let outcome = if field(raw, "scope") == Some("local") {
        format!("Only that response came from {fallback}; the session stays on {original}.")
    } else if field(raw, "direction") == Some("revert") {
        format!("The session stays on {original}.")
    } else {
        format!("The session will continue on {fallback}.")
    };
    Some(Announcement::warning(
        format!("{original} declined this request{category}; retried with {fallback}. {outcome}"),
        field(raw, "api_refusal_explanation").unwrap_or_default(),
    ))
}

/// The servers of `system/init` that Codeg gave the session (`ours`) and that
/// did not start, each once a session (`told`). The user's own servers are
/// left to `/mcp`: a broken one would be told in every session.
pub fn servers_not_started(
    init: &Value,
    ours: &HashSet<String>,
    told: &mut HashSet<String>,
) -> Vec<Announcement> {
    let servers = init.get("mcp_servers").and_then(Value::as_array);
    let mut notices = Vec::new();
    for server in servers.into_iter().flatten() {
        let Some(name) = field(server, "name").filter(|name| ours.contains(*name)) else {
            continue;
        };
        let notice = match field(server, "status") {
            Some("failed") => Announcement::warning(
                format!("MCP server \"{name}\" failed to start"),
                "Its tools are unavailable in this session. Run /mcp for the error.",
            ),
            Some("needs-auth") => Announcement {
                severity: NoticeSeverity::Info,
                text: format!("MCP server \"{name}\" needs authentication"),
                detail: Some(
                    "Its tools are unavailable until the server is authenticated.".to_string(),
                ),
            },
            _ => continue,
        };
        if told.insert(name.to_string()) {
            notices.push(notice);
        }
    }
    notices
}

/// The plugins `system/init` says did not load (`plugin_errors`), one line
/// each: the plugin, then the CLI's own words.
pub fn plugins_not_loaded(init: &Value) -> Option<Announcement> {
    let errors = init.get("plugin_errors").and_then(Value::as_array)?;
    let mut plugins = HashSet::new();
    let lines: Vec<String> = errors
        .iter()
        .filter_map(|error| {
            let plugin = field(error, "plugin")?;
            // A folder that failed before it had a name is told by its path.
            let positional = plugin.starts_with("inline[") || plugin.starts_with("synced[");
            let name = field(error, "path")
                .filter(|_| positional)
                .unwrap_or(plugin);
            plugins.insert(name);
            let why = field(error, "message")
                .or_else(|| field(error, "type"))
                .unwrap_or("it did not load");
            Some(format!("{name}: {why}"))
        })
        .collect();
    let text = match plugins.len() {
        0 => return None,
        1 => "Claude Code couldn't load 1 plugin".to_string(),
        count => format!("Claude Code couldn't load {count} plugins"),
    };
    Some(Announcement::warning(text, lines.join("\n")))
}

/// Why Fast mode is off, for a `fast_mode_disabled_reason`; `None` for the
/// two that are no problem: nobody turned it on yet, and not known yet.
pub fn fast_mode_unavailable(reason: &str) -> Option<String> {
    let why = match reason {
        "sdk_opt_in_required" | "pending" => return None,
        "free" => "not available on the free plan",
        "extra_usage_disabled" => "requires extra usage to be enabled for this account",
        "model_not_allowed" => "not available for the selected model",
        "not_first_party" => "not available on this API provider",
        "disabled_by_env" => "disabled by environment configuration",
        "network_error" => "eligibility could not be verified (network error)",
        "preference" => "not enabled for your organization or API gateway",
        "unknown" => "currently unavailable",
        other => return Some(format!("not available ({other})")),
    };
    Some(why.to_string())
}

/// The CLI turned off the Fast mode the user had on.
pub fn fast_mode_turned_off(why: &str) -> Announcement {
    let mut sentence: String = why.chars().take(1).flat_map(char::to_uppercase).collect();
    sentence.extend(why.chars().skip(1));
    sentence.push('.');
    Announcement::warning("Fast mode turned off", sentence)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_informational_message_is_a_notice_unless_it_is_only_info() {
        let told = |level: &str, content: &str| {
            informational(&json!({ "level": level, "content": content }))
        };
        assert_eq!(told("info", "noise"), None);
        assert_eq!(told("warning", "  "), None);
        assert_eq!(
            told("warning", "Blocked by the policy hook\nAsk Kim first"),
            Some(Announcement::warning(
                "Blocked by the policy hook",
                "Ask Kim first"
            ))
        );
        let long = "x".repeat(MAX_TEXT_CHARS + 1);
        let notice = told("notice", &long).unwrap();
        assert_eq!(notice.severity, NoticeSeverity::Info);
        assert_eq!(notice.text, "Claude reported a notice");
        assert_eq!(notice.detail, Some(long));
    }

    #[test]
    fn a_plugins_line_is_a_notice_under_its_name() {
        let told = |text: &str| plugin_line(&json!({ "plugin": "greeter", "text": text }));
        assert_eq!(told(" \n"), None);
        let line = told("Sent a note\nwith your prompt").unwrap();
        assert_eq!(line.severity, NoticeSeverity::Info);
        assert_eq!(line.text, "greeter: Sent a note");
        assert_eq!(line.detail.as_deref(), Some("with your prompt"));
        assert_eq!(told("Hello").unwrap().detail, None);
        let long = "x".repeat(MAX_TEXT_CHARS + 1);
        let line = told(&long).unwrap();
        assert_eq!(line.text, "greeter reported a notice");
        assert_eq!(line.detail, Some(long));
    }

    #[test]
    fn a_fallback_says_what_the_session_runs_on_now() {
        let fallback = |scope: &str| {
            model_fallback(&json!({
                "scope": scope, "direction": "retry",
                "original_model": "claude-fable-5-2", "fallback_model": "claude-opus-5-5",
                "api_refusal_category": "cyber", "api_refusal_explanation": "Because.",
            }))
            .unwrap()
        };
        assert_eq!(
            fallback("session"),
            Announcement::warning(
                "claude-fable-5-2 declined this request (cyber); retried with claude-opus-5-5. \
                 The session will continue on claude-opus-5-5.",
                "Because."
            )
        );
        assert!(fallback("local")
            .text
            .ends_with("the session stays on claude-fable-5-2."));
    }

    #[test]
    fn only_codegs_own_servers_are_told_and_once() {
        let init = json!({ "mcp_servers": [
            { "name": "codeg", "status": "failed" },
            { "name": "mine", "status": "failed" },
            { "name": "db", "status": "needs-auth" },
            { "name": "ok", "status": "connected" },
        ] });
        let ours = ["codeg", "db", "ok"].map(str::to_string).into();
        let mut told = HashSet::new();
        let texts: Vec<String> = servers_not_started(&init, &ours, &mut told)
            .into_iter()
            .map(|notice| notice.text)
            .collect();
        assert_eq!(
            texts,
            [
                "MCP server \"codeg\" failed to start",
                "MCP server \"db\" needs authentication",
            ]
        );
        assert!(servers_not_started(&init, &ours, &mut told).is_empty());
    }

    #[test]
    fn plugins_that_did_not_load_are_listed() {
        let init = json!({ "plugin_errors": [
            { "plugin": "fmt@team", "type": "hook-load-failed", "message": "Bad hook" },
            { "plugin": "fmt@team", "type": "generic-error" },
            { "plugin": "inline[0]", "type": "path-not-found", "path": "/w/p" },
        ] });
        assert_eq!(
            plugins_not_loaded(&init),
            Some(Announcement::warning(
                "Claude Code couldn't load 2 plugins",
                "fmt@team: Bad hook\nfmt@team: generic-error\n/w/p: path-not-found"
            ))
        );
        assert_eq!(plugins_not_loaded(&json!({ "plugin_errors": [] })), None);
        assert_eq!(plugins_not_loaded(&json!({})), None);
    }

    #[test]
    fn fast_mode_reasons_are_explained_but_the_two_that_are_no_problem() {
        assert_eq!(fast_mode_unavailable("sdk_opt_in_required"), None);
        assert_eq!(fast_mode_unavailable("pending"), None);
        assert_eq!(
            fast_mode_unavailable("brand_new").as_deref(),
            Some("not available (brand_new)")
        );
        let why = fast_mode_unavailable("free").unwrap();
        assert_eq!(
            fast_mode_turned_off(&why).detail.as_deref(),
            Some("Not available on the free plan.")
        );
    }
}
