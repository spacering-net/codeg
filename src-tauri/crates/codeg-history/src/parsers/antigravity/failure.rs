//! What the ACP server tells the user when a turn dies, rebuilt from the
//! trajectory's record of it.
//!
//! When the agent executor fails (the model API answered 403, the quota ran
//! out, an MCP server would not start, …) `agy_acp_server` catches the SDK's
//! `AntigravityExecutionError`, sends ONE `agent_message_chunk` describing it
//! and ends the turn `end_turn` — there is no typed failure on the wire. The
//! harness has already stored the same failure as an `error_message` step
//! with `should_show_user` set, carrying the executor's raw error string
//! (`short_error`: "agent executor error: Error 403, Message: …, Status: …,
//! Details: [map[…]]: …"). Its `user_error_message` is the generic "Agent
//! execution terminated due to error.", or agy's own sentence for the errors
//! it knows (many more of them since 1.6.3).
//!
//! [`turn_failure_text`] turns that raw string into the words the server sent,
//! by the server's own rules (1.5.2 `server.py` `prompt`): the browser-MCP
//! wording, else `mcp_errors.mcp_load_failed_message`, else
//! `ccpa_connection.quota_errors.quota_exhausted_message`, else
//! `api_errors.format_execution_error`. The live failure line and the reopened
//! transcript's then say the same thing, and the live view can recognise the
//! chunk that told it.

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;

/// `browser_subagent.SERVER_NAME`.
const BROWSER_SERVER_NAME: &str = "chrome_devtools";

/// The words the ACP server sends the user for a turn its executor ended with
/// `raw`.
pub fn turn_failure_text(raw: &str) -> String {
    browser_failure_message(raw)
        .or_else(|| mcp_load_failed_message(raw))
        .or_else(|| quota_exhausted_message(raw))
        .unwrap_or_else(|| format_execution_error(raw))
}

/// Whether [`turn_failure_text`] tells the user something agy's own sentence
/// for `raw` leaves out. Since 1.6.3 agy words an exhausted quota "You have
/// exhausted your quota on this model." and an account to verify "Verification
/// Required", without the reset time and the link the raw error carries.
pub(super) fn says_more_than_agy(raw: &str) -> bool {
    quota_exhausted_message(raw).is_some() || action_link(raw).is_some()
}

/// The AIR failure category (`access|limit|request|service|unknown`) the raw
/// executor error falls in, read off its Google API status.
pub fn failure_category(raw: &str) -> &'static str {
    if quota_reason(raw).as_deref() == Some(QUOTA_EXHAUSTED_REASON) {
        return "limit";
    }
    let Some(caps) = api_error_re().captures(raw) else {
        return "unknown";
    };
    match &caps["status"] {
        "UNAUTHENTICATED" | "PERMISSION_DENIED" => "access",
        "RESOURCE_EXHAUSTED" => "limit",
        "INVALID_ARGUMENT" | "FAILED_PRECONDITION" | "NOT_FOUND" | "OUT_OF_RANGE" => "request",
        "UNAVAILABLE" | "INTERNAL" | "DEADLINE_EXCEEDED" => "service",
        _ => "unknown",
    }
}

/// The Google API status the raw executor error states (`PERMISSION_DENIED`).
pub fn api_status(raw: &str) -> Option<String> {
    api_error_re()
        .captures(raw)
        .map(|caps| caps["status"].to_string())
}

/// The `ErrorInfo` reason the raw executor error carries
/// (`UNSUPPORTED_LOCATION`, `QUOTA_EXHAUSTED`).
pub fn error_reason(raw: &str) -> Option<String> {
    quota_reason(raw)
}

/// A failure a fresh executor run gets past: Google flaking on one model call,
/// not refusing the account or the request. codeg asks the still-live session
/// to continue after one (see `acp::connection::AntigravityRetry`), a bounded
/// number of times, so a permanent fault still ends the turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransientFailure {
    /// The model API answered `NOT_FOUND (code 404)` ("Requested entity was
    /// not found."). agy 1.5.25, 2026-12-07: the session's very next model
    /// call went through.
    NotFound,
    /// The executor lost its model's placeholder key (`unknown model key
    /// MODEL_PLACEHOLDER_M535: model not found`). agy 1.5.25, 2026-12-07,
    /// twice: seconds after the server's periodic model-list refresh, once a
    /// generation under the old key had already gone through.
    UnknownModelKey,
}

impl TransientFailure {
    /// The HTTP status upstream answered with, when it answered one.
    pub fn http_status(self) -> Option<u16> {
        match self {
            TransientFailure::NotFound => Some(404),
            TransientFailure::UnknownModelKey => None,
        }
    }
}

/// The transport error's own status marker (`… transport error (NotFound,
/// HTTP 404): …: NOT_FOUND (code 404): Requested entity was not found.`; the
/// stored `short_error` keeps only its tail).
const NOT_FOUND_MARKER: &str = "NOT_FOUND (code 404)";
const UNKNOWN_MODEL_KEY_MARKER: &str = "unknown model key MODEL_PLACEHOLDER_";

/// Whether the raw executor error is one of the [`TransientFailure`]s.
///
/// Anything the server words specially (browser, MCP, quota) never is, and a
/// Go API error is judged by its own status alone: only `Error 404 … Status:
/// NOT_FOUND`.
pub fn transient_failure(raw: &str) -> Option<TransientFailure> {
    if browser_failure_message(raw).is_some()
        || mcp_load_failed_message(raw).is_some()
        || quota_reason(raw).as_deref() == Some(QUOTA_EXHAUSTED_REASON)
    {
        return None;
    }
    if let Some(caps) = api_error_re().captures(raw) {
        return (&caps["code"] == "404" && &caps["status"] == "NOT_FOUND")
            .then_some(TransientFailure::NotFound);
    }
    if raw.contains(NOT_FOUND_MARKER) {
        Some(TransientFailure::NotFound)
    } else if raw.contains(UNKNOWN_MODEL_KEY_MARKER) {
        Some(TransientFailure::UnknownModelKey)
    } else {
        None
    }
}

/// A model call that failed and that agy makes again on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCallRetry {
    /// Which try failed, counted from 1.
    pub attempt: Option<u32>,
    /// The HTTP status the model API answered, when it answered one.
    pub http_status: Option<u16>,
    pub text: String,
}

/// Read `API error (attempt 2): Error 503, Message: …, Status: …, Details: […]`.
/// A call that got no answer has the transport's error there instead.
pub(super) fn model_call_retry(raw: &str) -> ModelCallRetry {
    static ATTEMPT: OnceLock<Regex> = OnceLock::new();
    let attempt = ATTEMPT
        .get_or_init(|| Regex::new(r"^API error \(attempt (\d+)\):\s*").unwrap())
        .captures(raw);
    let error = attempt.as_ref().map_or(raw, |caps| &raw[caps[0].len()..]);
    let api_error = api_error_re().captures(error);
    ModelCallRetry {
        attempt: attempt.as_ref().and_then(|caps| caps[1].parse().ok()),
        http_status: api_error.as_ref().and_then(|caps| caps["code"].parse().ok()),
        text: super::truncate_str(
            api_error
                .as_ref()
                .map_or(error, |caps| &caps["message"])
                .trim(),
            super::TOOL_OUTPUT_CAP,
        ),
    }
}

// ---------------------------------------------------------------------------
// browser_subagent.execution_error_message
// ---------------------------------------------------------------------------

fn browser_failure_message(raw: &str) -> Option<String> {
    raw.contains(&format!("MCP load failed for {BROWSER_SERVER_NAME}"))
        .then(|| {
            "Browser automation could not start (the chrome-devtools-mcp tool provider failed \
             to launch), so this request could not be completed. Retry after ensuring \
             Node.js/npx is installed and that `npx chrome-devtools-mcp@>=1` can be fetched \
             from your npm registry. Other functionality is unaffected."
                .to_string()
        })
}

// ---------------------------------------------------------------------------
// mcp_errors.mcp_load_failed_message
// ---------------------------------------------------------------------------

const MCP_REMEDY: &str = "Fix the MCP server, or remove it from your configuration and start a \
                          new session, to continue.";

fn mcp_load_failed_message(raw: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?s)MCP load failed for (?P<name>[a-zA-Z0-9_-]+): (?P<reason>.*)").unwrap()
    });
    let caps = re.captures(raw)?;
    let name = &caps["name"];
    let reason = tidy_mcp_reason(&caps["reason"]);
    if reason.is_empty() {
        return Some(format!(
            "The MCP server '{name}' failed to initialize. {MCP_REMEDY}"
        ));
    }
    let separator = if reason.ends_with('.') { "" } else { "." };
    Some(format!(
        "The MCP server '{name}' failed to initialize: {reason}{separator} {MCP_REMEDY}"
    ))
}

fn tidy_mcp_reason(reason: &str) -> String {
    static WHITESPACE: OnceLock<Regex> = OnceLock::new();
    static STRAY_COLON: OnceLock<Regex> = OnceLock::new();
    let collapsed = WHITESPACE
        .get_or_init(|| Regex::new(r"\s+").unwrap())
        .replace_all(reason, " ");
    let collapsed = STRAY_COLON
        .get_or_init(|| Regex::new(r"\s+:\s+").unwrap())
        .replace_all(collapsed.trim(), ": ");
    collapsed.trim().trim_start_matches(':').trim().to_string()
}

// ---------------------------------------------------------------------------
// ccpa_connection.quota_errors.quota_exhausted_message
// ---------------------------------------------------------------------------

const QUOTA_EXHAUSTED_REASON: &str = "QUOTA_EXHAUSTED";
const QUOTA_HEADER: &str = "Usage Limit Reached";
const QUOTA_BODY: &str = "You have reached your current quota for this period.";

/// The FIRST `reason:` in the raw error, as upstream's `re.search` reads it.
fn quota_reason(raw: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\breason:([A-Z_]+)").unwrap())
        .captures(raw)
        .map(|caps| caps[1].to_string())
}

fn quota_exhausted_message(raw: &str) -> Option<String> {
    if quota_reason(raw).as_deref() != Some(QUOTA_EXHAUSTED_REASON) {
        return None;
    }
    let reset = quota_reset_sentence(raw);
    Some(if reset.is_empty() {
        format!("{QUOTA_HEADER}\n\n{QUOTA_BODY}")
    } else {
        format!("{QUOTA_HEADER}\n\n{QUOTA_BODY} {reset}")
    })
}

fn quota_reset_sentence(raw: &str) -> String {
    static DELAY: OnceLock<Regex> = OnceLock::new();
    static STAMP: OnceLock<Regex> = OnceLock::new();
    let delay = DELAY
        .get_or_init(|| Regex::new(r"\bquotaResetDelay:([^\s\]]+)").unwrap())
        .captures(raw)
        .and_then(|caps| parse_go_duration(&caps[1]));
    // Python's `if delay:` — a zero delay falls through to the timestamp.
    if let Some(seconds) = delay.filter(|s| *s != 0.0) {
        return format!("Your limit will reset in {}.", format_duration(seconds));
    }
    STAMP
        .get_or_init(|| Regex::new(r"\bquotaResetTimeStamp:([^\s\]]+)").unwrap())
        .captures(raw)
        .and_then(|caps| format_timestamp(&caps[1]))
        .map(|moment| format!("Your limit will reset on {moment}."))
        .unwrap_or_default()
}

/// A Go duration literal ("119h36m35.41909833s") in seconds.
fn parse_go_duration(value: &str) -> Option<f64> {
    static WHOLE: OnceLock<Regex> = OnceLock::new();
    static PART: OnceLock<Regex> = OnceLock::new();
    let value = value.trim();
    let whole =
        WHOLE.get_or_init(|| Regex::new(r"^(?:\d+(?:\.\d+)?(?:ns|us|µs|μs|ms|h|m|s))+$").unwrap());
    if !whole.is_match(value) {
        return None;
    }
    let part = PART.get_or_init(|| Regex::new(r"(\d+(?:\.\d+)?)(ns|us|µs|μs|ms|h|m|s)").unwrap());
    let mut total = 0.0;
    for caps in part.captures_iter(value) {
        let amount: f64 = caps[1].parse().ok()?;
        let unit = match &caps[2] {
            "ns" => 1e-9,
            "us" | "µs" | "μs" => 1e-6,
            "ms" => 1e-3,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            _ => return None,
        };
        total += amount * unit;
    }
    Some(total)
}

/// A duration in words, to its two largest non-zero units ("4 days, 23
/// hours"); floored at one second.
fn format_duration(total_seconds: f64) -> String {
    const UNITS: [(&str, u64); 4] = [
        ("day", 86_400),
        ("hour", 3_600),
        ("minute", 60),
        ("second", 1),
    ];
    let mut remaining = (total_seconds as u64).max(1);
    let mut parts: Vec<String> = Vec::new();
    for (name, size) in UNITS {
        if parts.len() == 2 {
            break;
        }
        let amount = remaining / size;
        remaining %= size;
        if amount > 0 {
            parts.push(if amount == 1 {
                format!("{amount} {name}")
            } else {
                format!("{amount} {name}s")
            });
        }
    }
    parts.join(", ")
}

/// An RFC 3339 instant as "Nov 29, 2026 10:00 UTC"; a stamp with no offset
/// is taken as UTC, as upstream does.
fn format_timestamp(value: &str) -> Option<String> {
    use chrono::{DateTime, NaiveDateTime, Utc};
    let value = value.trim().replace('Z', "+00:00");
    let utc: DateTime<Utc> = DateTime::parse_from_rfc3339(&value)
        .map(|dt| dt.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            [
                "%Y-%m-%dT%H:%M:%S%.f",
                "%Y-%m-%d %H:%M:%S%.f",
                "%Y-%m-%dT%H:%M",
            ]
            .iter()
            .find_map(|fmt| NaiveDateTime::parse_from_str(&value, fmt).ok())
            .map(|naive| naive.and_utc())
        })?;
    Some(format!(
        "{} {}, {} {} UTC",
        utc.format("%b"),
        utc.format("%-d"),
        utc.format("%Y"),
        utc.format("%H:%M")
    ))
}

// ---------------------------------------------------------------------------
// api_errors.format_execution_error
// ---------------------------------------------------------------------------

/// Go's Google API error: `Error <code>, Message: <msg>, Status: <STATUS>, …`.
fn api_error_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?s)Error (?P<code>\d+), Message: (?P<message>.+?), Status: (?P<status>[A-Z_]+)",
        )
        .unwrap()
    })
}

fn format_execution_error(raw: &str) -> String {
    if let Some(caps) = api_error_re().captures(raw) {
        let message = caps["message"].trim();
        if !message.is_empty() {
            return match action_link(raw) {
                Some(link) => format!("{message}\n\n{link}"),
                None => message.to_string(),
            };
        }
    }
    static DETAILS: OnceLock<Regex> = OnceLock::new();
    let sanitized = DETAILS
        .get_or_init(|| Regex::new(r"(?s),\s*Details:\s*\[.*\]").unwrap())
        .replace_all(raw, "");
    format!("Agent execution error: {}", sanitized.trim())
}

const ERROR_INFO_PREFIX: &str = "map[@type:type.googleapis.com/google.rpc.ErrorInfo";
const METADATA_PREFIX: &str = "metadata:map[";

struct ErrorInfo {
    reason: String,
    metadata: HashMap<String, String>,
}

/// A user action the backend can attach to an `ErrorInfo` (upstream mirrors
/// jetski's `buildErrorResp`).
struct ErrorAction {
    url_key: &'static str,
    link_text_key: &'static str,
    default_link_text: &'static str,
    reason: Option<&'static str>,
    requires_ui_message: bool,
}

const ERROR_ACTIONS: [ErrorAction; 2] = [
    ErrorAction {
        reason: Some("VALIDATION_REQUIRED"),
        url_key: "validation_url",
        link_text_key: "validation_url_link_text",
        default_link_text: "Verify your account",
        requires_ui_message: false,
    },
    ErrorAction {
        reason: None,
        url_key: "appeal_url",
        link_text_key: "appeal_url_link_text",
        default_link_text: "Submit Appeal",
        requires_ui_message: true,
    },
];

impl ErrorAction {
    fn link(&self, info: &ErrorInfo) -> Option<String> {
        if self.reason.is_some_and(|reason| info.reason != reason) {
            return None;
        }
        if self.requires_ui_message
            && info.metadata.get("uiMessage").map(String::as_str) != Some("true")
        {
            return None;
        }
        let url = info
            .metadata
            .get(self.url_key)
            .map(String::as_str)
            .unwrap_or("");
        if !is_google_https_url(url) {
            return None;
        }
        let text = info
            .metadata
            .get(self.link_text_key)
            .map(String::as_str)
            .filter(|text| !text.is_empty())
            .unwrap_or(self.default_link_text);
        Some(format!("{text}: {url}"))
    }
}

/// Only a Google-hosted https link is surfaced as clickable chat text.
fn is_google_https_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("");
    parsed.scheme() == "https" && (host == "google.com" || host.ends_with(".google.com"))
}

/// The text up to the `]` closing the `[` just before `start`.
fn bracket_body(text: &str, start: usize) -> Option<&str> {
    let mut depth = 1_u32;
    for (offset, byte) in text.as_bytes().get(start..)?.iter().enumerate() {
        match byte {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return text.get(start..start + offset);
                }
            }
            _ => {}
        }
    }
    None
}

/// Go prints map entries as space-separated `key:value`; a value may hold
/// spaces, so an entry only starts at a space followed by `identifier:`.
fn parse_metadata(body: &str) -> HashMap<String, String> {
    static KEY_AHEAD: OnceLock<Regex> = OnceLock::new();
    let key_ahead = KEY_AHEAD.get_or_init(|| Regex::new(r"^[A-Za-z_]\w*:").unwrap());
    let mut entries = Vec::new();
    let mut start = 0;
    for (i, ch) in body.char_indices() {
        if ch == ' ' && key_ahead.is_match(&body[i + 1..]) {
            entries.push(&body[start..i]);
            start = i + 1;
        }
    }
    entries.push(&body[start..]);
    entries
        .into_iter()
        .filter_map(|entry| {
            let (key, value) = entry.split_once(':')?;
            Some((key.to_string(), value.to_string()))
        })
        .collect()
}

fn error_infos(raw: &str) -> Vec<ErrorInfo> {
    static REASON: OnceLock<Regex> = OnceLock::new();
    let reason_re = REASON.get_or_init(|| Regex::new(r"\breason:(?P<reason>\w+)").unwrap());
    let mut infos = Vec::new();
    let mut found = raw.find(ERROR_INFO_PREFIX);
    while let Some(start) = found {
        let Some(body) = bracket_body(raw, start + "map[".len()) else {
            break;
        };
        let mut body = body.to_string();
        let mut metadata = HashMap::new();
        if let Some(meta_start) = body.find(METADATA_PREFIX) {
            if let Some(meta_body) = bracket_body(&body, meta_start + METADATA_PREFIX.len()) {
                metadata = parse_metadata(meta_body);
                let whole = format!("{METADATA_PREFIX}{meta_body}]");
                body = body.replace(&whole, "");
            }
        }
        let reason = reason_re
            .captures(&body)
            .map(|caps| caps["reason"].to_string())
            .unwrap_or_default();
        infos.push(ErrorInfo { reason, metadata });
        let next_from = start + ERROR_INFO_PREFIX.len();
        found = raw[next_from..]
            .find(ERROR_INFO_PREFIX)
            .map(|i| next_from + i);
    }
    infos
}

/// The first user action link found in the error's details.
fn action_link(raw: &str) -> Option<String> {
    error_infos(raw)
        .iter()
        .find_map(|info| ERROR_ACTIONS.iter().find_map(|action| action.link(info)))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Field captures from agy 1.5.2 against a gateway answering 403 / 429
    // (the `short_error` of the stored step); the expected strings are the
    // `agent_message_chunk` the server sent for the same turn.
    const RAW_403: &str = "agent executor error: Error 403, Message: Your current account is not eligible for Gemini Code Assist for individuals because it is not currently available in your location., Status: PERMISSION_DENIED, Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo domain:cloudaicompanion.googleapis.com metadata:map[error_number:1008 uiMessage:true] reason:UNSUPPORTED_LOCATION]]: Error 403, Message: Your current account is not eligible for Gemini Code Assist for individuals because it is not currently available in your location., Status: PERMISSION_DENIED, Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo domain:cloudaicompanion.googleapis.com metadata:map[error_number:1008 uiMessage:true] reason:UNSUPPORTED_LOCATION]]";
    const RAW_429: &str = "agent executor error: Error 429, Message: You have exhausted your capacity on this model. Your quota will reset after 119h36m35s., Status: RESOURCE_EXHAUSTED, Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo domain:cloudcode-pa.googleapis.com metadata:map[model:gemini-3.8-flash quotaResetDelay:119h36m35.41909833s quotaResetTimeStamp:2026-11-29T10:00:00Z] reason:QUOTA_EXHAUSTED]]";

    #[test]
    fn an_api_error_reads_as_its_public_message() {
        assert_eq!(
            turn_failure_text(RAW_403),
            "Your current account is not eligible for Gemini Code Assist for individuals \
             because it is not currently available in your location."
        );
        assert_eq!(failure_category(RAW_403), "access");
    }

    #[test]
    fn an_exhausted_quota_reads_as_the_usage_limit_notice() {
        assert_eq!(
            turn_failure_text(RAW_429),
            "Usage Limit Reached\n\nYou have reached your current quota for this period. \
             Your limit will reset in 4 days, 23 hours."
        );
        assert_eq!(failure_category(RAW_429), "limit");
    }

    #[test]
    fn a_quota_with_only_a_reset_stamp_names_the_moment() {
        let raw = "Error 429, Message: out, Status: RESOURCE_EXHAUSTED, Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo metadata:map[quotaResetTimeStamp:2026-11-29T10:05:00Z] reason:QUOTA_EXHAUSTED]]";
        assert_eq!(
            turn_failure_text(raw),
            "Usage Limit Reached\n\nYou have reached your current quota for this period. \
             Your limit will reset on Nov 29, 2026 10:05 UTC."
        );
        let bare = "Error 429, Message: out, Status: RESOURCE_EXHAUSTED, Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo reason:QUOTA_EXHAUSTED]]";
        assert_eq!(
            turn_failure_text(bare),
            "Usage Limit Reached\n\nYou have reached your current quota for this period."
        );
    }

    #[test]
    fn durations_keep_their_two_largest_units() {
        assert_eq!(parse_go_duration("1h30m"), Some(5400.0));
        assert_eq!(parse_go_duration("1x"), None);
        assert_eq!(format_duration(0.2), "1 second");
        assert_eq!(format_duration(86_400.0 + 300.0), "1 day, 5 minutes");
        assert_eq!(format_duration(7_322.0), "2 hours, 2 minutes");
    }

    #[test]
    fn a_google_action_link_follows_the_message() {
        let raw = "Error 403, Message: Verify first, Status: PERMISSION_DENIED, Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo domain:x metadata:map[validation_url:https://accounts.google.com/verify validation_url_link_text:Verify now please] reason:VALIDATION_REQUIRED]]";
        assert_eq!(
            turn_failure_text(raw),
            "Verify first\n\nVerify now please: https://accounts.google.com/verify"
        );
        // Appeals need `uiMessage:true`; a non-Google host is never linked.
        let appeal = "Error 403, Message: Banned, Status: PERMISSION_DENIED, Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo metadata:map[appeal_url:https://support.google.com/a uiMessage:true] reason:X]]";
        assert_eq!(
            turn_failure_text(appeal),
            "Banned\n\nSubmit Appeal: https://support.google.com/a"
        );
        let foreign = "Error 403, Message: Banned, Status: PERMISSION_DENIED, Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo metadata:map[appeal_url:https://evil.example/a uiMessage:true] reason:X]]";
        assert_eq!(turn_failure_text(foreign), "Banned");
    }

    #[test]
    fn anything_else_is_reported_without_its_details() {
        assert_eq!(
            turn_failure_text("boom, Details: [map[secret:1]]"),
            "Agent execution error: boom"
        );
        assert_eq!(failure_category("boom"), "unknown");
    }

    // Verbatim from agy 1.5.25, 2026-12-07: the stored `short_error` of the two
    // `error_message` steps, and the executor's log line for the first.
    const STORED_404: &str = "NOT_FOUND (code 404): Requested entity was not found.";
    const LOGGED_404: &str = "agent executor error: generating and executing: transport error (NotFound, HTTP 404): Requested entity was not found.: NOT_FOUND (code 404): Requested entity was not found.";
    const STORED_MODEL_KEY: &str = "agent executor error: generating and executing: unknown model key MODEL_PLACEHOLDER_M535: model not found";

    #[test]
    fn an_upstream_not_found_is_transient() {
        for raw in [STORED_404, LOGGED_404] {
            assert_eq!(
                transient_failure(raw),
                Some(TransientFailure::NotFound),
                "{raw}"
            );
        }
        assert_eq!(TransientFailure::NotFound.http_status(), Some(404));
        // Still worded and filed as before: the retry changes when the
        // failure ends the turn, not what it says.
        assert_eq!(
            turn_failure_text(STORED_404),
            "Agent execution error: NOT_FOUND (code 404): Requested entity was not found."
        );
        assert_eq!(failure_category(STORED_404), "unknown");
        // The Go API error's shape of the same answer.
        let go = "agent executor error: Error 404, Message: Requested entity was not found., Status: NOT_FOUND";
        assert_eq!(transient_failure(go), Some(TransientFailure::NotFound));
    }

    #[test]
    fn a_lost_model_placeholder_key_is_transient() {
        assert_eq!(
            transient_failure(STORED_MODEL_KEY),
            Some(TransientFailure::UnknownModelKey)
        );
        assert_eq!(TransientFailure::UnknownModelKey.http_status(), None);
        assert_eq!(
            turn_failure_text(STORED_MODEL_KEY),
            format!("Agent execution error: {STORED_MODEL_KEY}")
        );
    }

    #[test]
    fn refusals_and_local_faults_are_not_transient() {
        // The account, the quota, a request upstream rejected.
        assert_eq!(transient_failure(RAW_403), None);
        assert_eq!(transient_failure(RAW_429), None);
        let invalid = "Error 400, Message: Bad model, Status: INVALID_ARGUMENT";
        assert_eq!(transient_failure(invalid), None);
        // A Go API error is judged by its status, whatever its body quotes.
        let mixed = format!("Error 403, Message: denied, Status: PERMISSION_DENIED: {STORED_404}");
        assert_eq!(transient_failure(&mixed), None);
        // An MCP server or the browser that would not start.
        assert_eq!(
            transient_failure("MCP load failed for broken: NOT_FOUND (code 404)"),
            None
        );
        assert_eq!(
            transient_failure("MCP load failed for chrome_devtools: x"),
            None
        );
        // A model key that is not a placeholder, or no marker at all.
        assert_eq!(
            transient_failure("unknown model key gemini-9-ultra: model not found"),
            None
        );
        assert_eq!(transient_failure("boom"), None);
        assert_eq!(transient_failure(""), None);
    }

    #[test]
    fn mcp_load_failures_name_the_server() {
        let raw =
            "MCP load failed for broken: broken_mcp: startup failure\n: connection closed: EOF";
        assert_eq!(
            turn_failure_text(raw),
            "The MCP server 'broken' failed to initialize: broken_mcp: startup failure: \
             connection closed: EOF. Fix the MCP server, or remove it from your configuration \
             and start a new session, to continue."
        );
        assert!(turn_failure_text("MCP load failed for chrome_devtools: x")
            .starts_with("Browser automation could not start"));
    }
}
