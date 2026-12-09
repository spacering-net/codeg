//! Antigravity's Google quota from `agy usage --json` (1.5.22+; t3code
//! `antigravityUsageLimits.ts`, paseo `antigravity-provider`, orca
//! `antigravity-usage-command.ts`), run with the launch's own environment so
//! it reads the sign-in `agy acp --login` stored (verified on 1.5.25: the same
//! CLI tree, no copied token needed).
//!
//! On-activity: seeded once on first look and refreshed after Antigravity turns
//! (with a 5-minute cooldown), never idle-polled on background timer ticks,
//! respecting Google's CLI guidance against periodic polling while keeping
//! figures visible without forcing a manual click first.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;

use crate::usage_limits::http::redact_token_like;
use crate::usage_limits::model::{UsageFigures, UsageProblem, UsageWindow, WindowKind};
use crate::usage_limits::ownership::EffectiveEnv;

use super::{clamp_percent, digest, number, report_id, time, Attempt, Failure, Fetched};

const MIN_VERSION: (u64, u64, u64) = (1, 5, 22);
const USAGE_TIMEOUT: Duration = Duration::from_secs(30);
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_STDOUT: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityLocation {
    pub gemini_home: PathBuf,
    pub overrides: BTreeMap<String, String>,
}

impl AntigravityLocation {
    pub fn from_env(env: &EffectiveEnv) -> Option<Self> {
        Some(Self {
            gemini_home: crate::acp::connection::resolve_antigravity_launch_gemini_home(
                env.overrides(),
            )?,
            overrides: env.overrides().clone(),
        })
    }

    pub fn report_id(&self) -> String {
        report_id("antigravity", &self.gemini_home.display().to_string())
    }
}

fn command(binary: &std::path::Path, location: &AntigravityLocation) -> tokio::process::Command {
    let mut command = crate::process::tokio_command(binary);
    // The env a session launch hands `agy` (credential policy included), so
    // the read sees the sign-in the sessions use.
    for (key, value) in crate::acp::connection::antigravity_launch_env(&location.overrides) {
        if value.is_empty() {
            command.env_remove(&key);
        } else {
            command.env(&key, &value);
        }
    }
    command.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    crate::appimage_env::restore_tokio(&mut command);
    command
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

/// `1.5.25` (possibly with a prefix or suffix) as numbers.
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let token = text
        .split_whitespace()
        .find(|part| part.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    let mut parts = token
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<u64>().ok());
    Some((
        parts.next()??,
        parts.next()??,
        parts.next().flatten().unwrap_or(0),
    ))
}

/// Non-secret identity for an Antigravity home + auth method: survives
/// transient CLI timeouts so last known figures stay visible as stale, while
/// switching auth method (e.g. personal <-> business) invalidates old figures.
/// Note: `agy` does not expose a non-secret account email in `acp-auth-state.json`,
/// so switching between two accounts of the same auth method only refreshes on
/// the next successful read (not on a timeout).
fn location_fingerprint(location: &AntigravityLocation) -> String {
    let auth_tag =
        match crate::acp::connection::read_antigravity_cached_auth_state(&location.gemini_home) {
            crate::acp::connection::AntigravityCachedAuth::Method(method) => method,
            crate::acp::connection::AntigravityCachedAuth::Missing => "missing".to_string(),
            crate::acp::connection::AntigravityCachedAuth::Unreadable => "unreadable".to_string(),
        };
    let explicit_method = location
        .overrides
        .get("AGY_AUTH_METHOD")
        .map(|v| v.trim())
        .unwrap_or("");
    digest(&[
        "antigravity",
        &location.gemini_home.display().to_string(),
        explicit_method,
        &auth_tag,
    ])
}

pub async fn fetch(location: &AntigravityLocation) -> Attempt {
    let result = read(location).await.map_err(|failure| failure.redacted(""));
    // Keep the location+auth fingerprint on success and transient failures so
    // a timeout leaves stale figures visible; drop it on sign-out, expiry,
    // rejection, outdated CLI, or no-subscription so old figures never linger.
    let fingerprint = match &result {
        Err(failure)
            if matches!(
                failure.problem,
                UsageProblem::NotSignedIn
                    | UsageProblem::Expired { .. }
                    | UsageProblem::Rejected { .. }
                    | UsageProblem::NoSubscription { .. }
                    | UsageProblem::Outdated { .. }
            ) =>
        {
            None
        }
        _ => Some(location_fingerprint(location)),
    };
    Attempt {
        fingerprint,
        result,
    }
}

async fn read(location: &AntigravityLocation) -> Result<Fetched, Failure> {
    let binary = crate::acp::antigravity_login::resolve_cli()
        .map_err(|error| Failure::failed(error.to_string()))?;
    let outdated = || {
        Failure::new(UsageProblem::Outdated {
            min_version: format!("{}.{}.{}", MIN_VERSION.0, MIN_VERSION.1, MIN_VERSION.2),
        })
    };
    let mut version = command(&binary, location);
    version.arg("--version");
    if let Ok(Ok(output)) = tokio::time::timeout(VERSION_TIMEOUT, version.output()).await {
        if let Some(found) = parse_version(&String::from_utf8_lossy(&output.stdout)) {
            if found < MIN_VERSION {
                return Err(outdated());
            }
        }
    }
    let mut usage = command(&binary, location);
    usage.arg("usage").arg("--json");
    let output = match tokio::time::timeout(USAGE_TIMEOUT, usage.output()).await {
        Err(_) => return Err(Failure::failed("agy usage did not finish in time")),
        Ok(Err(error)) => return Err(Failure::failed(format!("could not run agy: {error}"))),
        Ok(Ok(output)) => output,
    };
    let stdout = String::from_utf8_lossy(&output.stdout[..output.stdout.len().min(MAX_STDOUT)]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.success() {
        return parse_output(&stdout).map(|figures| Fetched {
            figures,
            account_label: None,
            plan_label: None,
        });
    }
    Err(classify_stderr(&stderr).unwrap_or_else(outdated))
}

/// What a failed run said, or `None` for "this agy has no `usage`".
pub fn classify_stderr(stderr: &str) -> Option<Failure> {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("unexpected argument \"usage\"") {
        return None;
    }
    if lower.contains("please sign in") {
        return Some(Failure::new(UsageProblem::NotSignedIn));
    }
    let line = stderr
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or("agy usage failed");
    let line = line.strip_prefix("Error: ").unwrap_or(line);
    Some(Failure::failed(
        redact_token_like(line)
            .chars()
            .take(300)
            .collect::<String>(),
    ))
}

/// The figures in `agy usage --json`.
pub fn parse_output(stdout: &str) -> Result<UsageFigures, Failure> {
    let value: Value = serde_json::from_str(stdout.trim())
        .map_err(|_| Failure::failed("agy usage did not print JSON"))?;
    if value.get("status").and_then(Value::as_str) != Some("SUCCESS") {
        let message = value
            .get("error")
            .or_else(|| value.get("response"))
            .and_then(Value::as_str)
            .unwrap_or("agy usage did not succeed")
            .to_string();
        // A key sign-in has no subscription quota (paseo).
        let lower = message.to_ascii_lowercase();
        if lower.contains("gemini_api_key")
            || lower.contains("api key")
            || lower.contains("api_key")
        {
            return Err(Failure::new(UsageProblem::NoSubscription {
                message: Some(message),
            }));
        }
        return Err(Failure::failed(redact_token_like(&message)));
    }
    let groups = value
        .pointer("/command/data/groups")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut windows = Vec::new();
    for group in &groups {
        let group_name = group
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or("Antigravity");
        let group_label = strip_models_suffix(group_name);
        for bucket in group
            .get("buckets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if bucket.get("disabled").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(left) = number(bucket.get("remaining_fraction")) else {
                continue;
            };
            let Some(id) = bucket.get("id").and_then(Value::as_str) else {
                continue;
            };
            let (kind, period, mins) = match bucket.get("window").and_then(Value::as_str) {
                Some("5h") => (WindowKind::Session, "5-hour", Some(300)),
                Some("weekly") => (WindowKind::Weekly, "Weekly", Some(10_080)),
                _ => (WindowKind::Other, "Quota", None),
            };
            windows.push(UsageWindow {
                id: format!("agy:{id}"),
                kind,
                label: format!("{group_label} · {period}"),
                scope_label: Some(group_label.clone()),
                used_percent: clamp_percent((1.0 - left) * 100.0),
                // An untouched bucket has not started: older agy reports the
                // Unix epoch, 1.5.25 "now + the window" (a time that moves on
                // with every read). Neither is a reset to show.
                resets_at: if left >= 1.0 {
                    None
                } else {
                    time(bucket.get("reset_time"))
                },
                duration_mins: mins,
                model_scope: Vec::new(),
            });
        }
    }
    if windows.is_empty() {
        return Err(Failure::failed("agy usage reported no quota"));
    }
    Ok(UsageFigures {
        windows,
        balances: Vec::new(),
        reset_credits: None,
    })
}

fn strip_models_suffix(name: &str) -> String {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    match lower.strip_suffix(" models") {
        Some(_) => trimmed[..trimmed.len() - " models".len()]
            .trim()
            .to_string(),
        None => trimmed.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_become_windows_by_group() {
        let figures = parse_output(include_str!("fixtures/agy_usage.json")).unwrap();
        let labels: Vec<&str> = figures.windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Claude and GPT · 5-hour",
                "Claude and GPT · Weekly",
                "Gemini · 5-hour"
            ]
        );
        let first = &figures.windows[0];
        assert!((first.used_percent - 45.0).abs() < 1e-9);
        assert_eq!(first.kind, WindowKind::Session);
        assert!(first.resets_at.is_some());
        // The epoch means the window has not started.
        assert!(figures.windows[2].resets_at.is_none());
    }

    #[test]
    fn an_untouched_bucket_has_no_reset() {
        // agy 1.5.25: a full bucket's reset is "now + a week", moving on with
        // every read.
        let figures = parse_output(
            r#"{"status":"SUCCESS","command":{"data":{"groups":[{"name":"Gemini Models","buckets":[
                {"id":"gemini-weekly","window":"weekly","remaining_fraction":1,"reset_time":"2026-12-15T14:00:11Z"},
                {"id":"gemini-5h","window":"5h","remaining_fraction":0.9,"reset_time":"2026-12-08T18:00:00Z"}
            ]}]}}}"#,
        )
        .unwrap();
        assert_eq!(figures.windows[0].label, "Gemini · Weekly");
        assert!(figures.windows[0].resets_at.is_none());
        assert!(figures.windows[1].resets_at.is_some());
    }

    #[test]
    fn failures_are_told_apart() {
        assert_eq!(
            classify_stderr("Error: please sign in with `agy` first")
                .unwrap()
                .problem,
            UsageProblem::NotSignedIn
        );
        assert!(classify_stderr("error: unexpected argument \"usage\" found").is_none());
        // Measured on 1.5.25 with an account in an unsupported region.
        let failure = classify_stderr(
            "Error: retrieving quota summary: failed to retrieve user quota summary: PERMISSION_DENIED (code 403): Your current account is not eligible for Gemini Code Assist for individuals because it is not currently available in your location.\n",
        )
        .unwrap();
        match failure.problem {
            UsageProblem::Failed { message } => {
                assert!(message.starts_with("retrieving quota summary"), "{message}")
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            parse_output(r#"{"status":"ERROR","error":"Quota is only available with Google sign-in; GEMINI_API_KEY is set"}"#)
                .unwrap_err()
                .problem,
            UsageProblem::NoSubscription { .. }
        ));
        assert!(parse_output("not json").is_err());
    }

    #[test]
    fn versions_compare() {
        assert_eq!(parse_version("1.5.25\n"), Some((1, 5, 25)));
        assert_eq!(parse_version("agy 1.5.20 (abc)"), Some((1, 5, 20)));
        assert!(parse_version("1.5.21").unwrap() < MIN_VERSION);
        assert!(parse_version("1.6.0").unwrap() >= MIN_VERSION);
        assert_eq!(parse_version("dev"), None);
    }
}
