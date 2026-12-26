//! Kimi Code's coding-plan limits: `GET {deployment}/coding/v1/usages` with
//! the OAuth token Kimi Code stored under `<KIMI_CODE_HOME>/credentials/`
//! (paseo `kimi-usage-source/server/usage.ts`; orca
//! `rate-limits/providers/kimi/kimi-fetcher.ts`, `kimi-usage-mapping.ts` and
//! `kimi/kimi-code-runtime-auth.ts`).
//!
//! The token is never refreshed here: Kimi Code rotates its refresh token, so a
//! refresh by anyone but the CLI would sign it out. An expired token is
//! reported as such and the CLI renews it the next time it runs.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::models::agent::AgentType;
use crate::usage_limits::http;
use crate::usage_limits::model::{
    NotApplicable, UsageFigures, UsageProblem, UsageWindow, WindowKind,
};
use crate::usage_limits::ownership::EffectiveEnv;

use super::{clamp_percent, digest, number, report_id, time, Attempt, Failure, Fetched};

const HOSTS: &[&str] = &["api.kimi.com", "api.kimi.ai"];
const TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_OAUTH_HOST: &str = "https://auth.kimi.com";
const DEFAULT_BASE_URL: &str = "https://api.kimi.com/coding/v1";
/// The provider Kimi Code's own sign-in feeds (`[providers."managed:kimi-code"]`).
pub(crate) const MANAGED_PROVIDER: &str = "managed:kimi-code";
/// The gate token codeg seeds for an API-key setup (`commands::acp`,
/// `seed_kimi_synthetic_credential_at`). It is never a login and never sent.
const SYNTHETIC_ACCESS_TOKEN: &str = "codeg-local-gate";

/// One official Kimi Code deployment and the credential slot a login to it
/// writes. The CLI names the slot `kimi-code` for the default deployment and
/// `kimi-code-env-{sha256(JSON.stringify({oauthHost, baseUrl}))[..16]}` for
/// any other (paseo `credentialSlot`, orca `resolveKimiCodeRuntimeAuth`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deployment {
    pub oauth_host: &'static str,
    pub base_url: &'static str,
    pub slot: &'static str,
}

/// paseo `KIMI_CODE_DEPLOYMENTS`; the global slot is paseo's `GLOBAL_SLOT`
/// test vector.
pub const DEPLOYMENTS: [Deployment; 2] = [
    Deployment {
        oauth_host: DEFAULT_OAUTH_HOST,
        base_url: DEFAULT_BASE_URL,
        slot: "kimi-code",
    },
    Deployment {
        oauth_host: "https://auth.kimi.ai",
        base_url: "https://api.kimi.ai/coding/v1",
        slot: "kimi-code-env-0e4f99c69cc27850",
    },
];

/// Where one Kimi Code login lives, and the deployment env the launch sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KimiLocation {
    /// `KIMI_CODE_HOME`, else `~/.kimi-code`.
    pub home: PathBuf,
    /// `KIMI_CODE_BASE_URL`.
    pub env_base_url: Option<String>,
    /// `KIMI_CODE_OAUTH_HOST`, else `KIMI_OAUTH_HOST`, with the variable's name.
    pub env_oauth_host: Option<(&'static str, String)>,
}

impl KimiLocation {
    pub fn from_env(env: &EffectiveEnv) -> Option<Self> {
        Some(Self {
            home: crate::acp::file_system_runtime::agent_home_dir(
                AgentType::KimiCode,
                env.overrides(),
            )?,
            env_base_url: env.get("KIMI_CODE_BASE_URL").map(str::to_string),
            env_oauth_host: env_oauth_host(env),
        })
    }

    pub fn report_id(&self) -> String {
        report_id("kimi", &self.home.display().to_string())
    }

    /// `config.toml`, which [`not_subscription_by_config`] reads.
    pub fn config_path(&self) -> PathBuf {
        self.home.join("config.toml")
    }

    fn slot_path(&self, deployment: &Deployment) -> PathBuf {
        self.home
            .join("credentials")
            .join(format!("{}.json", deployment.slot))
    }
}

fn env_oauth_host(env: &EffectiveEnv) -> Option<(&'static str, String)> {
    ["KIMI_CODE_OAUTH_HOST", "KIMI_OAUTH_HOST"]
        .into_iter()
        .find_map(|var| env.get(var).map(|value| (var, value.to_string())))
}

fn strip_endpoint(value: &str) -> &str {
    value.trim().trim_end_matches('/')
}

fn api_key(var: &str) -> NotApplicable {
    NotApplicable::ApiKey {
        var: var.to_string(),
    }
}

/// The launch env alone moves Kimi Code off its sign-in:
///
/// - `KIMI_MODEL_NAME` makes the CLI's default model an env-defined one keyed
///   by `KIMI_MODEL_API_KEY` (Kimi Code 2.9.0 `applyEnvModelConfig`; codeg's
///   own config writer clears these for the same reason).
/// - `KIMI_CODE_BASE_URL` / `KIMI_CODE_OAUTH_HOST` / `KIMI_OAUTH_HOST` naming
///   anything but an official deployment (orca `resolveKimiCodeRuntimeAuth`):
///   the sign-in belongs to another service, and its token goes to no host
///   outside `HOSTS`. Whether an official base and an official host make an
///   official *pair* needs `config.toml` ([`not_subscription_by_config`]).
pub fn not_subscription(env: &EffectiveEnv) -> Option<NotApplicable> {
    if env.non_blank("KIMI_MODEL_NAME") {
        return Some(api_key("KIMI_MODEL_NAME"));
    }
    if let Some(base) = env.get("KIMI_CODE_BASE_URL") {
        if !DEPLOYMENTS
            .iter()
            .any(|d| d.base_url == strip_endpoint(base))
        {
            return Some(api_key("KIMI_CODE_BASE_URL"));
        }
    }
    if let Some((var, host)) = env_oauth_host(env) {
        if !DEPLOYMENTS
            .iter()
            .any(|d| d.oauth_host == strip_endpoint(&host))
        {
            return Some(api_key(var));
        }
    }
    None
}

/// What `config.toml` adds to [`not_subscription`]: a default model on another
/// provider (codeg's own API-key block among them), or a managed provider
/// pointed at a deployment that is not an official one.
pub fn not_subscription_by_config(
    location: &KimiLocation,
    config_toml: Option<&str>,
) -> Option<NotApplicable> {
    resolve_deployments(location, config_toml)
        .err()
        .map(|var| api_key(&var))
}

/// The deployments whose slots may hold the sign-in, or the variable (or
/// `config.toml`) that sends the traffic elsewhere.
///
/// With no deployment named anywhere both official slots are candidates and
/// the latest expiry wins (paseo `discoverFromEnv`). A deployment named by
/// env or by `[providers."managed:kimi-code"]` is resolved the way the CLI
/// resolves it (orca `resolveKimiCodeRuntimeAuth`, after Kimi Code's
/// `resolveKimiCodeRuntimeAuth`): an env override takes both values from env,
/// else both come from the config; only an official pair is read.
pub fn resolve_deployments(
    location: &KimiLocation,
    config_toml: Option<&str>,
) -> Result<Vec<Deployment>, String> {
    let table = config_toml
        .map(str::parse::<toml::Table>)
        .transpose()
        .map_err(|_| "config.toml".to_string())?;
    // `default_model` names an alias whose `provider` the turns go to.
    if let Some(table) = &table {
        let provider = table
            .get("default_model")
            .and_then(|v| v.as_str())
            .and_then(|alias| table.get("models")?.get(alias)?.get("provider"))
            .and_then(|v| v.as_str());
        if provider.is_some_and(|provider| provider != MANAGED_PROVIDER) {
            return Err("config.toml".to_string());
        }
    }
    let managed = table
        .as_ref()
        .and_then(|table| table.get("providers")?.get(MANAGED_PROVIDER));
    let managed_base = managed
        .and_then(|m| m.get("base_url"))
        .and_then(|v| v.as_str());
    let managed_host = managed
        .and_then(|m| m.get("oauth")?.get("oauth_host"))
        .and_then(|v| v.as_str());
    let has_env = location.env_base_url.is_some() || location.env_oauth_host.is_some();
    if !has_env && managed_base.is_none() && managed_host.is_none() {
        return Ok(DEPLOYMENTS.to_vec());
    }
    let base = location
        .env_base_url
        .as_deref()
        .or(managed_base)
        .map(strip_endpoint)
        .unwrap_or(DEFAULT_BASE_URL);
    let host = if has_env {
        location
            .env_oauth_host
            .as_ref()
            .map(|(_, host)| host.as_str())
    } else {
        managed_host
    }
    .map(strip_endpoint)
    .unwrap_or(DEFAULT_OAUTH_HOST);
    match DEPLOYMENTS
        .iter()
        .find(|d| d.base_url == base && d.oauth_host == host)
    {
        Some(deployment) => Ok(vec![*deployment]),
        None => Err(if location.env_base_url.is_some() {
            "KIMI_CODE_BASE_URL".to_string()
        } else if let Some((var, _)) = &location.env_oauth_host {
            var.to_string()
        } else {
            "config.toml".to_string()
        }),
    }
}

#[derive(Clone, PartialEq)]
pub struct KimiCredentials {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
}

// Hand-written so a token never reaches a log line or a panic message.
impl std::fmt::Debug for KimiCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KimiCredentials")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// One slot file: `{access_token, refresh_token, expires_at (epoch seconds),
/// …}` (Kimi Code `tokenToWire`). codeg's synthetic gate token is not a login.
pub fn parse_credentials(raw: &str) -> Option<KimiCredentials> {
    let value: Value = serde_json::from_str(raw.trim()).ok()?;
    if value.get("_codeg_synthetic").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let access_token = text("access_token")?;
    if access_token == SYNTHETIC_ACCESS_TOKEN {
        return None;
    }
    Some(KimiCredentials {
        access_token,
        refresh_token: text("refresh_token"),
        expires_at: number(value.get("expires_at")).and_then(super::epoch),
    })
}

/// The login the CLI still refreshes: a login to another deployment leaves the
/// old slot behind with a dead token, so the latest expiry wins, no expiry
/// counting as the latest and the first slot winning a tie (paseo).
pub fn pick_login(
    found: Vec<(Deployment, KimiCredentials)>,
) -> Option<(Deployment, KimiCredentials)> {
    let mut best: Option<(Deployment, KimiCredentials)> = None;
    for (deployment, credentials) in found {
        let later = match &best {
            None => true,
            Some((_, known)) => match (credentials.expires_at, known.expires_at) {
                (_, None) => false,
                (None, Some(_)) => true,
                (Some(at), Some(known_at)) => at > known_at,
            },
        };
        if later {
            best = Some((deployment, credentials));
        }
    }
    best
}

/// The identity cached figures belong to. The slot file names no account, so
/// the login's refresh token stands in (it changes when the CLI rotates it).
pub fn fingerprint_of(credentials: &KimiCredentials) -> String {
    digest(&[
        "kimi-token",
        credentials
            .refresh_token
            .as_deref()
            .unwrap_or(&credentials.access_token),
    ])
}

async fn read_optional(path: &Path) -> Result<Option<String>, Failure> {
    match tokio::fs::read_to_string(path).await {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Failure::failed(format!(
            "cannot read {}: {error}",
            path.display()
        ))),
    }
}

/// The login at `location` now: `Ok(None)` when there is none.
async fn current_login(
    location: &KimiLocation,
) -> Result<Option<(Deployment, KimiCredentials)>, Failure> {
    let config = read_optional(&location.config_path()).await?;
    let deployments = resolve_deployments(location, config.as_deref()).map_err(|var| {
        Failure::new(UsageProblem::NoSubscription {
            message: Some(format!(
                "Kimi Code is routed through {var}, not the Kimi Code sign-in"
            )),
        })
    })?;
    let mut found = Vec::new();
    for deployment in deployments {
        if let Some(raw) = read_optional(&location.slot_path(&deployment)).await? {
            if let Some(credentials) = parse_credentials(&raw) {
                found.push((deployment, credentials));
            }
        }
    }
    Ok(pick_login(found))
}

/// Whether a sign-in the CLI would use is stored at `location`; the variable
/// (or `config.toml`) that sends its traffic elsewhere as the error.
pub(crate) fn has_login(
    location: &KimiLocation,
    config_toml: Option<&str>,
) -> Result<bool, String> {
    let deployments = resolve_deployments(location, config_toml)?;
    Ok(deployments.iter().any(|deployment| {
        std::fs::read_to_string(location.slot_path(deployment))
            .is_ok_and(|raw| parse_credentials(&raw).is_some())
    }))
}

/// The fingerprint of the login at `location` now.
pub async fn current_fingerprint(location: &KimiLocation) -> Option<String> {
    let (_, credentials) = current_login(location).await.ok()??;
    Some(fingerprint_of(&credentials))
}

pub async fn fetch(location: &KimiLocation, now: DateTime<Utc>) -> Attempt {
    let attempt = read_once(location, now).await;
    // Signed in again while the request was out: whatever came back is the
    // old login's, and is not kept under the new one.
    if attempt.fingerprint.is_some() {
        let now_fingerprint = current_fingerprint(location).await;
        if now_fingerprint != attempt.fingerprint {
            let retry_after_secs = match &attempt.result {
                Err(failure) => failure.retry_after_secs,
                Ok(_) => 0,
            };
            return Attempt {
                fingerprint: now_fingerprint,
                result: Err(Failure {
                    problem: UsageProblem::Failed {
                        message: "the sign-in changed during the read".into(),
                    },
                    retry_after_secs,
                    claude_rate_limited: false,
                }),
            };
        }
    }
    attempt
}

async fn read_once(location: &KimiLocation, now: DateTime<Utc>) -> Attempt {
    let (deployment, credentials) = match current_login(location).await {
        Ok(Some(login)) => login,
        Ok(None) => {
            return Attempt {
                fingerprint: None,
                result: Err(Failure::new(UsageProblem::NotSignedIn)),
            }
        }
        Err(failure) => {
            return Attempt {
                fingerprint: None,
                result: Err(failure),
            }
        }
    };
    let token = credentials.access_token.clone();
    Attempt {
        fingerprint: Some(fingerprint_of(&credentials)),
        result: read(&deployment, &credentials, now)
            .await
            .map_err(|failure| failure.redacted(&token)),
    }
}

async fn read(
    deployment: &Deployment,
    credentials: &KimiCredentials,
    now: DateTime<Utc>,
) -> Result<Fetched, Failure> {
    if credentials.expires_at.is_some_and(|at| at <= now) {
        return Err(Failure::new(UsageProblem::Expired {
            expires_at: credentials.expires_at,
            refreshed_by: AgentType::KimiCode,
        }));
    }
    let token = credentials.access_token.as_str();
    // The CLI's own `fetchManagedUsage` headers; no custom User-Agent (orca).
    let headers = [
        ("Authorization", format!("Bearer {token}")),
        ("Accept", "application/json".to_string()),
    ];
    let url = format!("{}/usages", deployment.base_url);
    let answer = http::get(&url, HOSTS, &headers, token, TIMEOUT)
        .await
        .map_err(Failure::new)?;
    if answer.status == 429 {
        return Err(Failure {
            problem: UsageProblem::Failed {
                message: "rate limited".into(),
            },
            retry_after_secs: http::retry_after_secs(answer.retry_after.as_deref(), now),
            claude_rate_limited: false,
        });
    }
    if let Some(problem) = http::status_problem(&answer, token) {
        return Err(Failure::new(problem));
    }
    let body: Value = serde_json::from_str(&answer.body)
        .map_err(|_| Failure::failed("the usage endpoint did not answer JSON"))?;
    let figures = parse_usages(&body);
    if figures.is_empty() {
        return Err(Failure::failed("the usage answer had no limits"));
    }
    Ok(Fetched {
        figures,
        account_label: None,
        plan_label: None,
    })
}

/// `{limit, used, remaining}` as a percentage: `used`, else `limit −
/// remaining`, over a positive `limit` (paseo `usedPctFromFields`, orca
/// `mapWindow`).
fn used_percent(fields: &Value) -> Option<f64> {
    let limit = number(fields.get("limit")).filter(|limit| *limit > 0.0)?;
    let used = number(fields.get("used"))
        .or_else(|| number(fields.get("remaining")).map(|remaining| limit - remaining))?;
    Some(clamp_percent(used / limit * 100.0))
}

fn has_usage_data(fields: &Value) -> bool {
    fields.is_object()
        && ["limit", "used", "remaining"]
            .iter()
            .any(|key| fields.get(key).is_some_and(|v| !v.is_null()))
}

fn reset_of(fields: &Value) -> Option<DateTime<Utc>> {
    ["resetTime", "resetAt", "reset_time", "reset_at"]
        .iter()
        .find_map(|key| time(fields.get(key)))
}

fn text_of(value: Option<&Value>, key: &str) -> Option<String> {
    value?
        .get(key)
        .and_then(|v| match v {
            Value::String(text) => Some(text.trim().to_string()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .filter(|text| !text.is_empty())
}

/// A name the vendor gave the limit (paseo `explicitUsageLabel`).
fn explicit_label(parts: &[Option<&Value>]) -> Option<String> {
    parts.iter().find_map(|part| {
        ["name", "title", "scope"]
            .iter()
            .find_map(|key| text_of(*part, key))
    })
}

/// A window length: `duration` in a `TIME_UNIT_*` the vendor names exactly
/// (paseo `durationLabel`; an unfamiliar unit gives none, not a guess).
fn duration(parts: &[Option<&Value>]) -> Option<(f64, String, f64)> {
    let count = parts
        .iter()
        .find_map(|part| number(part.and_then(|p| p.get("duration"))))
        .filter(|count| *count > 0.0)?;
    let unit = parts.iter().find_map(|part| text_of(*part, "timeUnit"))?;
    let normalized = unit
        .to_ascii_uppercase()
        .trim_start_matches("TIME_UNIT_")
        .to_string();
    let per = match normalized.as_str() {
        "SECOND" => 1.0 / 60.0,
        "MINUTE" => 1.0,
        "HOUR" => 60.0,
        "DAY" => 1440.0,
        "WEEK" => 10_080.0,
        _ => return None,
    };
    Some((count, normalized.to_ascii_lowercase(), count * per))
}

fn id_part(text: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for ch in text.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            if gap && !out.is_empty() {
                out.push('_');
            }
            gap = false;
            out.push(ch);
        } else {
            gap = true;
        }
    }
    out
}

/// paseo `durationLabel`: "5-hour limit", "2-day limit".
fn duration_label(count: f64, unit: &str) -> String {
    if unit == "minute" && count % 60.0 == 0.0 {
        return format!("{}-hour limit", count / 60.0);
    }
    format!("{count}-{unit} limit")
}

struct Taken(Vec<String>);

impl Taken {
    fn unique(&mut self, base: String) -> String {
        let mut id = base.clone();
        let mut suffix = 2;
        while self.0.contains(&id) {
            id = format!("{base}_{suffix}");
            suffix += 1;
        }
        self.0.push(id.clone());
        id
    }
}

/// One limit as a window. A five-hour limit is the session window and a
/// one-week limit the weekly one (orca); anything else keeps the vendor's
/// length and name (paseo).
fn limit_window(
    fields: &Value,
    meta: &[Option<&Value>],
    default_mins: Option<f64>,
    index: usize,
    taken: &mut Taken,
) -> Option<UsageWindow> {
    let used = used_percent(fields)?;
    let label = explicit_label(meta);
    let length = duration(meta);
    let mins = length.as_ref().map(|(_, _, mins)| *mins).or(default_mins);
    let standard = match mins {
        Some(300.0) => Some(("five_hour", WindowKind::Session, "Session")),
        Some(10_080.0) => Some(("weekly", WindowKind::Weekly, "Weekly")),
        _ => None,
    };
    let (id, kind, label) = match standard {
        Some((id, kind, standard_label)) if !taken.0.iter().any(|t| t == id) => {
            taken.0.push(id.to_string());
            (id.to_string(), kind, standard_label.to_string())
        }
        _ => {
            let (base, fallback) = match (&length, &label) {
                (Some((count, unit, _)), _) => (
                    format!("kimi:{}_{unit}", id_part(&count.to_string())),
                    duration_label(*count, unit),
                ),
                (None, Some(label)) => (format!("kimi:{}", id_part(label)), label.clone()),
                (None, None) => (
                    format!("kimi:limit_{}", index + 1),
                    format!("Limit {}", index + 1),
                ),
            };
            (
                taken.unique(base),
                WindowKind::Other,
                label.clone().unwrap_or(fallback),
            )
        }
    };
    Some(UsageWindow {
        id,
        kind,
        label,
        scope_label: None,
        used_percent: used,
        resets_at: reset_of(fields),
        duration_mins: mins.filter(|m| *m >= 1.0).map(|m| m.round() as u32),
        model_scope: Vec::new(),
    })
}

/// The figures in one answer of `/usages`:
///
/// - `usage` — the weekly allowance (orca `mapKimiUsageResponse`: "Top-level
///   usage is weekly"), unless it names a length of its own;
/// - `limits[]` — `{window: {duration, timeUnit}, detail: {limit, used |
///   remaining, resetTime}}`, or the same fields on the entry itself (paseo);
///   a malformed entry is skipped;
/// - `usages.limit_month_total.used_ratio` — the monthly pool, 0–1 (orca
///   `mapRatioWindow`).
///
/// Kimi Code 2.9.0's own `/usage` also reads `usages.limit_5h` / `limit_7d`
/// and the `boosterWallet` balance; no peer parses those, so they are left out.
pub fn parse_usages(body: &Value) -> UsageFigures {
    let mut windows = Vec::new();
    let mut taken = Taken(Vec::new());
    // The top-level allowance first, so it keeps the weekly id.
    if let Some(usage) = body.get("usage").filter(|u| has_usage_data(u)) {
        windows.extend(limit_window(
            usage,
            &[Some(usage)],
            Some(10_080.0),
            0,
            &mut taken,
        ));
    }
    for (index, limit) in body
        .get("limits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        if !limit.is_object() {
            continue;
        }
        // `detail` when it carries figures, else the entry itself (paseo
        // `limitFields`).
        let fields = limit
            .get("detail")
            .filter(|detail| has_usage_data(detail))
            .unwrap_or(limit);
        if !has_usage_data(fields) {
            continue;
        }
        let meta = [limit.get("window"), Some(limit), Some(fields)];
        windows.extend(limit_window(fields, &meta, None, index, &mut taken));
    }
    if let Some(month) = body.pointer("/usages/limit_month_total") {
        if let Some(ratio) = number(month.get("used_ratio")) {
            let id = taken.unique("monthly".to_string());
            windows.push(UsageWindow {
                id,
                kind: WindowKind::Monthly,
                label: "Monthly".into(),
                scope_label: None,
                used_percent: clamp_percent(ratio * 100.0),
                resets_at: time(month.get("reset_time")),
                duration_mins: Some(43_200),
                model_scope: Vec::new(),
            });
        }
    }
    let rank = |kind: WindowKind| match kind {
        WindowKind::Session => 0,
        WindowKind::Weekly => 1,
        WindowKind::Monthly => 2,
        WindowKind::Other => 3,
    };
    windows.sort_by_key(|w| rank(w.kind));
    UsageFigures {
        windows,
        balances: Vec::new(),
        reset_credits: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::{BTreeMap, HashMap};

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn location(base: Option<&str>, host: Option<(&'static str, &str)>) -> KimiLocation {
        KimiLocation {
            home: PathBuf::from("/fixture/.kimi-code"),
            env_base_url: base.map(str::to_string),
            env_oauth_host: host.map(|(var, value)| (var, value.to_string())),
        }
    }

    fn env(overrides: &[(&str, &str)]) -> EffectiveEnv {
        EffectiveEnv::with_parent(
            overrides
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>(),
            HashMap::new(),
        )
    }

    #[test]
    fn the_global_slot_is_the_clis_hash() {
        use sha2::{Digest, Sha256};
        let scope =
            r#"{"oauthHost":"https://auth.kimi.ai","baseUrl":"https://api.kimi.ai/coding/v1"}"#;
        let hash = format!("{:x}", Sha256::digest(scope.as_bytes()));
        assert_eq!(
            DEPLOYMENTS[1].slot,
            format!("kimi-code-env-{}", &hash[..16])
        );
    }

    #[test]
    fn credentials_parse_and_the_synthetic_gate_is_no_login() {
        // paseo `writeKimiCredentials`.
        let raw = r#"{"access_token":"kimi_cli_token","refresh_token":"rt_kimi","expires_at":1798812800,"expires_in":900,"scope":"kimi-code","token_type":"Bearer"}"#;
        let credentials = parse_credentials(raw).unwrap();
        assert_eq!(credentials.access_token, "kimi_cli_token");
        assert_eq!(credentials.expires_at.unwrap().timestamp(), 1_798_812_800);
        assert!(!format!("{credentials:?}").contains("kimi_cli_token"));
        // Optional fields may be null (paseo).
        assert!(parse_credentials(
            r#"{"access_token":"t","expires_at":null,"expires_in":null,"scope":null}"#
        )
        .is_some_and(|c| c.expires_at.is_none()));
        let synthetic = r#"{"access_token":"codeg-local-gate","refresh_token":"","expires_at":9999999999,"_codeg_synthetic":true}"#;
        assert!(parse_credentials(synthetic).is_none());
        assert!(parse_credentials(r#"{"access_token":"codeg-local-gate"}"#).is_none());
        assert!(parse_credentials(r#"{"access_token":""}"#).is_none());
        assert!(parse_credentials("nope").is_none());
    }

    #[test]
    fn the_latest_expiry_wins_and_no_expiry_counts_as_latest() {
        let creds = |token: &str, expires: Option<i64>| KimiCredentials {
            access_token: token.into(),
            refresh_token: None,
            expires_at: expires.and_then(|s| DateTime::from_timestamp(s, 0)),
        };
        // paseo "prefers the login the CLI still refreshes over a stale slot".
        let (deployment, picked) = pick_login(vec![
            (DEPLOYMENTS[0], creds("stale", Some(1_791_426_752))),
            (DEPLOYMENTS[1], creds("live", Some(1_793_292_337))),
        ])
        .unwrap();
        assert_eq!(deployment, DEPLOYMENTS[1]);
        assert_eq!(picked.access_token, "live");
        let (_, picked) = pick_login(vec![
            (DEPLOYMENTS[0], creds("open", None)),
            (DEPLOYMENTS[1], creds("dated", Some(2_000_000_000))),
        ])
        .unwrap();
        assert_eq!(picked.access_token, "open");
        let (_, picked) = pick_login(vec![
            (DEPLOYMENTS[0], creds("first", Some(5))),
            (DEPLOYMENTS[1], creds("second", Some(5))),
        ])
        .unwrap();
        assert_eq!(picked.access_token, "first");
        assert!(pick_login(Vec::new()).is_none());
    }

    #[test]
    fn deployments_resolve_like_the_cli() {
        // Nothing named: both official slots.
        assert_eq!(
            resolve_deployments(&location(None, None), None).unwrap(),
            DEPLOYMENTS.to_vec()
        );
        // The managed provider names the global deployment.
        let global = r#"
[providers."managed:kimi-code"]
base_url = "https://api.kimi.ai/coding/v1/"
oauth = { oauth_host = "https://auth.kimi.ai" }
"#;
        assert_eq!(
            resolve_deployments(&location(None, None), Some(global)).unwrap(),
            vec![DEPLOYMENTS[1]]
        );
        // An env override takes both values from env (orca): base alone keeps
        // the default host, a pair the CLI would hash into another slot.
        assert_eq!(
            resolve_deployments(
                &location(Some("https://api.kimi.ai/coding/v1"), None),
                Some(global)
            )
            .unwrap_err(),
            "KIMI_CODE_BASE_URL"
        );
        assert_eq!(
            resolve_deployments(
                &location(
                    Some("https://api.kimi.ai/coding/v1"),
                    Some(("KIMI_OAUTH_HOST", "https://auth.kimi.ai/"))
                ),
                None
            )
            .unwrap(),
            vec![DEPLOYMENTS[1]]
        );
        let custom = r#"
[providers."managed:kimi-code"]
base_url = "https://gateway.example/coding/v1"
"#;
        assert_eq!(
            resolve_deployments(&location(None, None), Some(custom)).unwrap_err(),
            "config.toml"
        );
        assert!(resolve_deployments(&location(None, None), Some("= broken")).is_err());
    }

    #[test]
    fn a_default_model_on_another_provider_is_not_the_subscription() {
        // codeg's own API-key block (`commands::acp`, KIMI_MANAGED_PROVIDER).
        let codeg_managed = r#"
default_model = "codeg-managed"
[providers.codeg]
type = "openai"
[models.codeg-managed]
provider = "codeg"
model = "gpt-x"
"#;
        assert_eq!(
            not_subscription_by_config(&location(None, None), Some(codeg_managed)),
            Some(NotApplicable::ApiKey {
                var: "config.toml".into()
            })
        );
        let signed_in = r#"
default_model = "kimi-code/kimi-for-coding"
[models."kimi-code/kimi-for-coding"]
provider = "managed:kimi-code"
"#;
        assert_eq!(
            not_subscription_by_config(&location(None, None), Some(signed_in)),
            None
        );
        assert_eq!(
            not_subscription_by_config(&location(None, None), None),
            None
        );
    }

    #[test]
    fn env_routes_that_leave_the_sign_in() {
        assert_eq!(not_subscription(&env(&[])), None);
        assert_eq!(
            not_subscription(&env(&[("KIMI_MODEL_NAME", "gpt-x")])),
            Some(NotApplicable::ApiKey {
                var: "KIMI_MODEL_NAME".into()
            })
        );
        assert_eq!(
            not_subscription(&env(&[(
                "KIMI_CODE_BASE_URL",
                "https://gateway.example/v1"
            )])),
            Some(NotApplicable::ApiKey {
                var: "KIMI_CODE_BASE_URL".into()
            })
        );
        assert_eq!(
            not_subscription(&env(&[("KIMI_OAUTH_HOST", "https://sso.example")])),
            Some(NotApplicable::ApiKey {
                var: "KIMI_OAUTH_HOST".into()
            })
        );
        assert_eq!(
            not_subscription(&env(&[(
                "KIMI_CODE_BASE_URL",
                "https://api.kimi.ai/coding/v1/"
            )])),
            None
        );
    }

    #[test]
    fn usages_map_weekly_session_and_monthly() {
        // paseo `usage.test.ts` "normalizes weekly and enforced rolling usage
        // windows", plus the monthly ratio orca maps.
        let body: Value = serde_json::from_str(include_str!("fixtures/kimi_usages.json")).unwrap();
        let figures = parse_usages(&body);
        let ids: Vec<&str> = figures.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["five_hour", "weekly", "monthly", "kimi:2_hour"]);
        let session = &figures.windows[0];
        assert_eq!(session.used_percent, 100.0);
        assert_eq!(session.kind, WindowKind::Session);
        assert_eq!(session.duration_mins, Some(300));
        assert_eq!(session.resets_at, Some(at("2026-07-31T17:01:45Z")));
        let weekly = &figures.windows[1];
        assert_eq!(weekly.used_percent, 61.0);
        assert_eq!(weekly.resets_at, Some(at("2026-08-05T00:01:45Z")));
        let monthly = &figures.windows[2];
        assert!((monthly.used_percent - 42.5).abs() < 1e-9);
        assert_eq!(monthly.resets_at, Some(at("2026-09-01T00:00:00Z")));
        let other = &figures.windows[3];
        assert_eq!(other.kind, WindowKind::Other);
        assert_eq!(other.label, "2-hour limit");
        assert_eq!(other.used_percent, 50.0);
        assert!(figures.balances.is_empty());
    }

    #[test]
    fn malformed_unnamed_and_duplicate_limits() {
        // paseo: a malformed entry is skipped, direct fields and `reset_at`
        // are read, a label names the window, duplicates stay apart, and an
        // unfamiliar unit gives no length.
        let body = json!({
            "usage": null,
            "limits": [
                {"window": {"duration": "invalid"}, "detail": {}},
                7,
                {"name": "Burst quota", "limit": "80", "remaining": "20", "reset_at": "2026-08-01T00:00:00Z"},
                {"window": {"duration": 300, "timeUnit": "TIME_UNIT_MINUTE"}, "detail": {"limit": "100", "used": "10"}},
                {"window": {"duration": 300, "timeUnit": "TIME_UNIT_MINUTE"}, "detail": {"limit": "100", "used": "10"}},
                {"window": {"duration": 2, "timeUnit": "TIME_UNIT_NOT_HOUR"}, "detail": {"limit": "100", "used": "11"}}
            ]
        });
        let figures = parse_usages(&body);
        let ids: Vec<&str> = figures.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "five_hour",
                "kimi:burst_quota",
                "kimi:300_minute",
                "kimi:limit_6"
            ]
        );
        let burst = &figures.windows[1];
        assert_eq!(burst.label, "Burst quota");
        assert_eq!(burst.used_percent, 75.0);
        assert_eq!(burst.resets_at, Some(at("2026-08-01T00:00:00Z")));
        assert_eq!(figures.windows[2].label, "5-hour limit");
        assert_eq!(figures.windows[3].label, "Limit 6");
        assert_eq!(figures.windows[3].duration_mins, None);
        assert!(parse_usages(&json!({"usage": {"limit": "0", "used": "1"}})).is_empty());
    }
}
