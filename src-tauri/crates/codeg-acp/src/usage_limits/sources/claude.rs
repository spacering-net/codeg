//! Claude Code's subscription limits: the OAuth usage endpoint the CLI's own
//! `/usage` reads (undocumented; paseo `claude-usage-source`, orca
//! `providers/claude`, t3code `claudeUsageLimits.ts`), with the login Claude
//! Code stored — the macOS keychain item, else `.credentials.json`.
//!
//! The token is never refreshed here: Claude rotates refresh tokens, so a
//! refresh by anyone but the CLI would sign the CLI out. An expired token is
//! reported as such and the CLI renews it the next time it runs.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

use crate::models::agent::AgentType;
use crate::usage_limits::http;
use crate::usage_limits::model::{
    BalanceUnit, UsageBalance, UsageFigures, UsageProblem, UsageWindow, WindowKind,
};
use crate::usage_limits::ownership::EffectiveEnv;

use super::{
    clamp_percent, digest, number, report_id, time, title_case, Attempt, Failure, Fetched,
};

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const HOSTS: &[&str] = &["api.anthropic.com"];
const OAUTH_BETA: &str = "oauth-2025-04-20";
/// Without a Claude Code user agent the endpoint answers 429 much sooner
/// (orca `claude-oauth-usage-request.ts`).
const USER_AGENT: &str = "claude-code/2.1.0";
const KEYCHAIN_SERVICE: &str = "Claude Code-credentials";
const KEYCHAIN_FALLBACK_ACCOUNT: &str = "claude-code-user";
#[cfg(target_os = "macos")]
const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Where one Claude login lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeLocation {
    /// `CLAUDE_CONFIG_DIR`, else `~/.claude`.
    pub config_dir: PathBuf,
    /// The file holding `oauthAccount` (the account label).
    pub global_config: PathBuf,
    pub keychain_service: String,
    pub keychain_account: String,
}

impl ClaudeLocation {
    pub fn from_env(env: &EffectiveEnv) -> Option<Self> {
        let config_dir = crate::acp::file_system_runtime::agent_home_dir(
            AgentType::ClaudeCode,
            env.overrides(),
        )?;
        // Claude Code keeps its global config in the config dir when one is
        // set, else beside it in the home directory.
        let global_config = match env.get("CLAUDE_CONFIG_DIR") {
            Some(_) => config_dir.join(".claude.json"),
            None => crate::acp::file_system_runtime::child_home_dir(env.overrides())?
                .join(".claude.json"),
        };
        // `CLAUDE_SECURESTORAGE_CONFIG_DIR` names the keychain item instead of
        // the config dir; set but empty, it asks for the plain name.
        let keychain_dir = match env.raw("CLAUDE_SECURESTORAGE_CONFIG_DIR") {
            Some(dir) => Some(dir.to_string()),
            None => env.get("CLAUDE_CONFIG_DIR").map(str::to_string),
        };
        Some(Self {
            config_dir,
            global_config,
            keychain_service: keychain_service(keychain_dir.as_deref()),
            keychain_account: keychain_account(env.get("USER")),
        })
    }

    pub fn report_id(&self) -> String {
        report_id(
            "claude",
            &format!("{}\0{}", self.keychain_service, self.config_dir.display()),
        )
    }
}

/// Claude Code's keychain service name: the plain one, or — for a config
/// directory — that name plus the first 8 hex digits of SHA-256 over the
/// NFC-normalized directory (CLI 2.1.59 `_c()`).
pub fn keychain_service(config_dir: Option<&str>) -> String {
    match config_dir.filter(|dir| !dir.is_empty()) {
        Some(dir) => {
            use sha2::{Digest, Sha256};
            let normalized: String = dir.nfc().collect();
            let hash = format!("{:x}", Sha256::digest(normalized.as_bytes()));
            format!("{KEYCHAIN_SERVICE}-{}", &hash[..8])
        }
        None => KEYCHAIN_SERVICE.to_string(),
    }
}

/// The account Claude Code files its keychain item under.
pub fn keychain_account(user: Option<&str>) -> String {
    match user {
        Some(user)
            if !user.is_empty()
                && user
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-') =>
        {
            user.to_string()
        }
        _ => KEYCHAIN_FALLBACK_ACCOUNT.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeCredentials {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub subscription_type: Option<String>,
    pub rate_limit_tier: Option<String>,
}

/// `{"claudeAiOauth": {...}}` as Claude Code stores it.
pub fn parse_credentials(raw: &str) -> Option<ClaudeCredentials> {
    let value: Value = serde_json::from_str(raw.trim()).ok()?;
    let oauth = value.get("claudeAiOauth")?;
    let text = |key: &str| {
        oauth
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    Some(ClaudeCredentials {
        access_token: text("accessToken")?,
        refresh_token: text("refreshToken"),
        expires_at: time(oauth.get("expiresAt")),
        subscription_type: text("subscriptionType"),
        rate_limit_tier: text("rateLimitTier"),
    })
}

#[cfg(target_os = "macos")]
async fn keychain_read(service: &str, account: Option<&str>) -> Option<String> {
    let mut command = crate::process::tokio_command("/usr/bin/security");
    command.arg("find-generic-password");
    if let Some(account) = account {
        command.arg("-a").arg(account);
    }
    command
        .arg("-w")
        .arg("-s")
        .arg(service)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(KEYCHAIN_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The login at `location`: the keychain item (with the account, then
/// without, as Claude Code itself falls back), else the credentials file.
pub async fn read_credentials(location: &ClaudeLocation) -> Option<ClaudeCredentials> {
    #[cfg(target_os = "macos")]
    for account in [Some(location.keychain_account.as_str()), None] {
        if let Some(raw) = keychain_read(&location.keychain_service, account).await {
            if let Some(credentials) = parse_credentials(&raw) {
                return Some(credentials);
            }
        }
    }
    let path = location.config_dir.join(".credentials.json");
    let raw = tokio::fs::read_to_string(&path).await.ok()?;
    parse_credentials(&raw)
}

/// The account a login belongs to, from Claude Code's global config.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeAccount {
    pub email: Option<String>,
    pub account_uuid: Option<String>,
    pub organization_uuid: Option<String>,
}

pub fn parse_account(raw: &str) -> ClaudeAccount {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return ClaudeAccount::default();
    };
    let Some(account) = value.get("oauthAccount") else {
        return ClaudeAccount::default();
    };
    let text = |key: &str| {
        account
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    ClaudeAccount {
        email: text("emailAddress"),
        account_uuid: text("accountUuid"),
        organization_uuid: text("organizationUuid"),
    }
}

async fn read_account(path: &Path) -> ClaudeAccount {
    match tokio::fs::read_to_string(path).await {
        Ok(raw) => parse_account(&raw),
        Err(_) => ClaudeAccount::default(),
    }
}

/// The identity figures belong to: the account and organization when Claude
/// Code recorded them — stable across the CLI's own token refreshes — else
/// the refresh token.
pub fn fingerprint_of(credentials: &ClaudeCredentials, account: &ClaudeAccount) -> String {
    match (&account.account_uuid, &account.organization_uuid) {
        (Some(account), organization) => digest(&[
            "claude-account",
            account,
            organization.as_deref().unwrap_or(""),
        ]),
        (None, _) => digest(&[
            "claude-token",
            credentials
                .refresh_token
                .as_deref()
                .unwrap_or(&credentials.access_token),
        ]),
    }
}

/// The fingerprint of the login at `location` now, for a session that is
/// about to report figures of its own (plan §8).
pub async fn current_fingerprint(location: &ClaudeLocation) -> Option<String> {
    let credentials = read_credentials(location).await?;
    let account = read_account(&location.global_config).await;
    Some(fingerprint_of(&credentials, &account))
}

/// "Max 5x" from `max` and `default_claude_max_5x`.
pub fn plan_label(
    subscription_type: Option<&str>,
    rate_limit_tier: Option<&str>,
) -> Option<String> {
    let label = title_case(subscription_type?)?;
    let tier = rate_limit_tier
        .and_then(|tier| tier.rsplit('_').next())
        .filter(|tier| {
            tier.len() >= 2
                && tier.ends_with(['x', 'X'])
                && tier[..tier.len() - 1].bytes().all(|b| b.is_ascii_digit())
        });
    Some(match tier {
        Some(tier) => format!("{label} {tier}"),
        None => label,
    })
}

pub async fn fetch(location: &ClaudeLocation, now: DateTime<Utc>) -> Attempt {
    let attempt = read_once(location, now).await;
    // Signed in to another account while the request was out: whatever came
    // back — figures or a failure — is the old login's, and is not kept
    // under the new one.
    if attempt.fingerprint.is_some() {
        let now_fingerprint = current_fingerprint(location).await;
        if now_fingerprint != attempt.fingerprint {
            // The endpoint's wait is the location's, whoever is signed in.
            let (retry_after_secs, claude_rate_limited) = match &attempt.result {
                Err(failure) => (failure.retry_after_secs, failure.claude_rate_limited),
                Ok(_) => (0, false),
            };
            return Attempt {
                fingerprint: now_fingerprint,
                result: Err(Failure {
                    problem: UsageProblem::Failed {
                        message: "the sign-in changed during the read".into(),
                    },
                    retry_after_secs,
                    claude_rate_limited,
                }),
            };
        }
    }
    attempt
}

async fn read_once(location: &ClaudeLocation, now: DateTime<Utc>) -> Attempt {
    let Some(credentials) = read_credentials(location).await else {
        return Attempt {
            fingerprint: None,
            result: Err(Failure::new(UsageProblem::NotSignedIn)),
        };
    };
    let account = read_account(&location.global_config).await;
    let fingerprint = Some(fingerprint_of(&credentials, &account));
    if credentials.expires_at.is_some_and(|at| at <= now) {
        return Attempt {
            fingerprint,
            result: Err(Failure::new(UsageProblem::Expired {
                expires_at: credentials.expires_at,
                refreshed_by: AgentType::ClaudeCode,
            })),
        };
    }
    let result = query_usage(&credentials.access_token, now)
        .await
        .map(|figures| Fetched {
            figures,
            account_label: account.email.clone(),
            plan_label: plan_label(
                credentials.subscription_type.as_deref(),
                credentials.rate_limit_tier.as_deref(),
            ),
        });
    Attempt {
        fingerprint,
        result,
    }
}

/// The OAuth usage endpoint with `token`, answered as figures. Shared with
/// Pi, whose Anthropic sign-in asks the same endpoint.
pub(crate) async fn query_usage(token: &str, now: DateTime<Utc>) -> Result<UsageFigures, Failure> {
    let headers = [
        ("Authorization", format!("Bearer {token}")),
        ("anthropic-beta", OAUTH_BETA.to_string()),
        ("Accept", "application/json".to_string()),
        ("User-Agent", USER_AGENT.to_string()),
    ];
    let answer = http::get(USAGE_URL, HOSTS, &headers, token, REQUEST_TIMEOUT)
        .await
        .map_err(Failure::new)?;
    if answer.status == 429 {
        return Err(Failure {
            problem: UsageProblem::Failed {
                message: "rate limited".into(),
            },
            retry_after_secs: http::retry_after_secs(answer.retry_after.as_deref(), now),
            claude_rate_limited: true,
        });
    }
    if let Some(problem) = http::status_problem(&answer, token) {
        return Err(Failure::new(problem));
    }
    serde_json::from_str::<Value>(&answer.body)
        .map(|body| parse_usage(&body))
        .map_err(|_| Failure::failed("the usage endpoint did not answer JSON"))
}

/// Fold a name into an id fragment: `Claude Opus` → `claude_opus`.
pub fn normalize_name(name: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for ch in name.trim().chars().flat_map(char::to_lowercase) {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dimension {
    Model,
    Surface,
}

#[derive(Debug, Clone)]
struct Scoped {
    dimension: Dimension,
    id: Option<String>,
    name: String,
    used: Option<f64>,
    resets_at: Option<DateTime<Utc>>,
}

fn same_limit(a: &Scoped, b: &Scoped) -> bool {
    if a.dimension != b.dimension {
        return false;
    }
    match (&a.id, &b.id) {
        (Some(x), Some(y)) => x == y,
        _ => normalize_name(&a.name) == normalize_name(&b.name),
    }
}

/// A plain window (`five_hour`, `seven_day`, `seven_day_opus`): `utilization`
/// is a percentage here, unlike the session stream's fraction.
fn window_used(value: &Value) -> Option<f64> {
    number(value.get("utilization")).or_else(|| number(value.get("used_percentage")))
}

fn base_window(
    id: &str,
    kind: WindowKind,
    label: &str,
    mins: u32,
    value: &Value,
) -> Option<UsageWindow> {
    Some(UsageWindow {
        id: id.to_string(),
        kind,
        label: label.to_string(),
        scope_label: None,
        used_percent: clamp_percent(window_used(value)?),
        resets_at: time(value.get("resets_at")),
        duration_mins: Some(mins),
        model_scope: Vec::new(),
    })
}

fn scoped_limits(body: &Value) -> Vec<Scoped> {
    let mut limits: Vec<Scoped> = Vec::new();
    for (field, name) in [("seven_day_opus", "Opus"), ("seven_day_sonnet", "Sonnet")] {
        if let Some(value) = body.get(field).filter(|v| v.is_object()) {
            limits.push(Scoped {
                dimension: Dimension::Model,
                id: None,
                name: name.to_string(),
                used: window_used(value),
                resets_at: time(value.get("resets_at")),
            });
        }
    }
    // `limits[]` entries one at a time: a malformed one is skipped, not fatal.
    for entry in body
        .get("limits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if entry.get("kind").and_then(Value::as_str) != Some("weekly_scoped") {
            continue;
        }
        let Some(scope) = entry.get("scope") else {
            continue;
        };
        let found = [("model", Dimension::Model), ("surface", Dimension::Surface)]
            .into_iter()
            .find_map(|(key, dimension)| {
                let label = scope.get(key).filter(|v| v.is_object())?;
                let id = label
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_string);
                let name = label
                    .get("display_name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_string)
                    .or_else(|| id.clone())?;
                Some((dimension, id, name))
            });
        let Some((dimension, id, name)) = found else {
            continue;
        };
        let scoped = Scoped {
            dimension,
            id,
            name,
            used: number(entry.get("percent")),
            resets_at: time(entry.get("resets_at")),
        };
        // The `limits[]` shape wins on identity; each value falls back to the
        // legacy twin it replaces.
        match limits.iter().position(|known| same_limit(known, &scoped)) {
            Some(index) => {
                let twin = limits[index].clone();
                limits[index] = Scoped {
                    used: scoped.used.or(twin.used),
                    resets_at: scoped.resets_at.or(twin.resets_at),
                    ..scoped
                };
            }
            None => limits.push(scoped),
        }
    }
    limits
}

/// Money as `{amount_minor, currency, exponent}` (`spend`) in major units.
fn money(value: Option<&Value>) -> Option<(f64, Option<String>)> {
    let value = value?;
    if let Some(plain) = value.as_f64() {
        return Some((plain, None));
    }
    let minor = number(value.get("amount_minor"))?;
    let exponent = number(value.get("exponent")).unwrap_or(2.0);
    if exponent.fract() != 0.0 || !(0.0..=6.0).contains(&exponent) {
        return None;
    }
    let currency = value
        .get("currency")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string);
    Some((minor / 10f64.powi(exponent as i32), currency))
}

struct Spend {
    enabled: bool,
    spent: Option<f64>,
    limit: Option<f64>,
    percent: Option<f64>,
    currency: String,
}

/// orca `claude-usage-credits.ts`: the `spend` object, else the older
/// `extra_usage` whose amounts are minor units at `decimal_places`.
fn spend(body: &Value) -> Option<Spend> {
    if let Some(spend) = body.get("spend").filter(|v| v.is_object()) {
        let spent = money(spend.get("used"));
        let limit = money(spend.get("limit"))
            .or_else(|| money(spend.get("cap").and_then(|cap| cap.get("money"))));
        if let Some((limit_amount, limit_currency)) = limit {
            let spent_amount = spent.as_ref().map(|(amount, _)| *amount);
            let percent = number(spend.get("percent"))
                .map(clamp_percent)
                .or(match spent_amount {
                    Some(used) if limit_amount > 0.0 => {
                        Some(clamp_percent(used / limit_amount * 100.0))
                    }
                    _ => None,
                });
            let currency = spent
                .and_then(|(_, currency)| currency)
                .or(limit_currency)
                .unwrap_or_else(|| "USD".to_string());
            return Some(Spend {
                enabled: spend.get("enabled").and_then(Value::as_bool) == Some(true),
                spent: spent_amount,
                limit: Some(limit_amount),
                percent,
                currency,
            });
        }
    }
    let extra = body.get("extra_usage").filter(|v| v.is_object())?;
    let exponent = number(extra.get("decimal_places")).unwrap_or(2.0);
    if exponent.fract() != 0.0 || !(0.0..=6.0).contains(&exponent) {
        return None;
    }
    let scale = 10f64.powi(exponent as i32);
    let limit = number(extra.get("monthly_limit")).map(|minor| minor / scale)?;
    let spent = number(extra.get("used_credits")).map(|minor| minor / scale);
    let percent = match spent {
        Some(used) if limit > 0.0 => Some(clamp_percent(used / limit * 100.0)),
        _ => None,
    };
    Some(Spend {
        enabled: extra.get("is_enabled").and_then(Value::as_bool) == Some(true),
        spent,
        limit: Some(limit),
        percent,
        currency: extra
            .get("currency")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .unwrap_or("USD")
            .to_string(),
    })
}

/// The figures in one answer of the usage endpoint.
pub fn parse_usage(body: &Value) -> UsageFigures {
    let mut windows = Vec::new();
    if let Some(window) = body
        .get("five_hour")
        .and_then(|v| base_window("five_hour", WindowKind::Session, "Session", 300, v))
    {
        windows.push(window);
    }
    if let Some(window) = body
        .get("seven_day")
        .and_then(|v| base_window("weekly", WindowKind::Weekly, "Weekly", 10_080, v))
    {
        windows.push(window);
    }
    let mut taken: Vec<String> = windows.iter().map(|w| w.id.clone()).collect();
    for limit in scoped_limits(body) {
        let Some(used) = limit.used else { continue };
        let prefix = match limit.dimension {
            Dimension::Model => "weekly_model",
            Dimension::Surface => "weekly_surface",
        };
        // Canonicalize model scopes by normalized display name (e.g. `Opus` ->
        // `opus`, `Fable` -> `fable`) so polled `limits[]` entries with opaque
        // API model ids match the session stream's `weekly_model:<name>` ids
        // instead of duplicating the window.
        let fragment = match limit.dimension {
            Dimension::Model => {
                let normalized = normalize_name(&limit.name);
                if normalized.is_empty() {
                    limit.id.clone().unwrap_or(normalized)
                } else {
                    normalized
                }
            }
            Dimension::Surface => limit
                .id
                .clone()
                .unwrap_or_else(|| normalize_name(&limit.name)),
        };
        let mut id = format!("{prefix}:{fragment}");
        let mut suffix = 2;
        while taken.contains(&id) {
            id = format!("{prefix}:{fragment}_{suffix}");
            suffix += 1;
        }
        taken.push(id.clone());
        windows.push(UsageWindow {
            id,
            kind: WindowKind::Weekly,
            label: format!("Weekly · {}", limit.name),
            scope_label: Some(limit.name.clone()),
            used_percent: clamp_percent(used),
            resets_at: limit.resets_at,
            duration_mins: Some(10_080),
            // A surface limit meters an entry point, not a model: it never
            // stands for the model the user is on (plan §8).
            model_scope: match limit.dimension {
                Dimension::Model => vec![normalize_name(&limit.name)],
                Dimension::Surface => Vec::new(),
            },
        });
    }
    let mut balances = Vec::new();
    if let Some(spend) = spend(body).filter(|spend| spend.enabled) {
        // A cap of zero is "no extra usage allowed": no percentage of it.
        if let (Some(percent), Some(limit)) = (spend.percent, spend.limit) {
            if limit > 0.0 {
                windows.push(UsageWindow {
                    id: "monthly_spend".into(),
                    kind: WindowKind::Monthly,
                    label: "Monthly spend".into(),
                    scope_label: None,
                    used_percent: percent,
                    resets_at: None,
                    duration_mins: Some(43_200),
                    model_scope: Vec::new(),
                });
            }
        }
        let mut balance = UsageBalance::new(
            "extra_usage",
            "Extra usage",
            BalanceUnit::Currency(spend.currency.to_ascii_uppercase()),
        );
        balance.used = spend.spent;
        balance.limit = spend.limit;
        balance.remaining = match (spend.spent, spend.limit) {
            (Some(used), Some(limit)) => Some((limit - used).max(0.0)),
            _ => None,
        };
        balances.push(balance);
    }
    UsageFigures {
        windows,
        balances,
        reset_credits: None,
    }
}

/// A window from the session stream's `SDKRateLimitInfo`
/// (`_meta["_claude/rateLimit"]` of a `usage_update`, or the `rateLimit` of a
/// prompt that failed with `errorKind: "rate_limit"`). `utilization` is a
/// fraction there. Overage buckets are left out, as t3code leaves them.
pub fn stream_window(info: &Value) -> Option<UsageWindow> {
    let kind = info.get("rateLimitType").and_then(Value::as_str)?;
    let (id, window_kind, label, mins, scope, model_scope): (
        String,
        WindowKind,
        String,
        u32,
        Option<String>,
        Vec<String>,
    ) = match kind {
        "five_hour" => (
            "five_hour".into(),
            WindowKind::Session,
            "Session".into(),
            300,
            None,
            Vec::new(),
        ),
        "seven_day" => (
            "weekly".into(),
            WindowKind::Weekly,
            "Weekly".into(),
            10_080,
            None,
            Vec::new(),
        ),
        "seven_day_oauth_apps" | "seven_day_cowork" => {
            let suffix = kind.strip_prefix("seven_day_").unwrap_or(kind);
            let display = match suffix {
                "oauth_apps" => "OAuth Apps".to_string(),
                _ => title_case(&suffix.replace('_', " ")).unwrap_or_else(|| suffix.to_string()),
            };
            (
                format!("weekly_surface:{suffix}"),
                WindowKind::Weekly,
                format!("Weekly · {display}"),
                10_080,
                Some(display),
                Vec::new(),
            )
        }
        other => {
            let suffix = other.strip_prefix("seven_day_")?;
            let normalized = normalize_name(suffix);
            if normalized.is_empty() {
                return None;
            }
            let display = title_case(&normalized.replace('_', " "))?;
            (
                format!("weekly_model:{normalized}"),
                WindowKind::Weekly,
                format!("Weekly · {display}"),
                10_080,
                Some(display),
                vec![normalized],
            )
        }
    };
    let rejected = info.get("status").and_then(Value::as_str) == Some("rejected");
    let used = match number(info.get("utilization")) {
        Some(fraction) => clamp_percent(fraction * 100.0),
        None if rejected => 100.0,
        None => return None,
    };
    // Turned away: the window is spent, whatever the rounded figure says.
    let used = if rejected { used.max(100.0) } else { used };
    Some(UsageWindow {
        id,
        kind: window_kind,
        label,
        scope_label: scope,
        used_percent: clamp_percent(used),
        resets_at: number(info.get("resetsAt")).and_then(super::epoch),
        duration_mins: Some(mins),
        model_scope,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keychain_names_follow_claude_code() {
        assert_eq!(keychain_service(None), "Claude Code-credentials");
        assert_eq!(keychain_service(Some("")), "Claude Code-credentials");
        // Same vectors as paseo's tests (sha256 hex, first 8).
        assert_eq!(
            keychain_service(Some("/fixture/work")),
            "Claude Code-credentials-84f4a13a"
        );
        assert_eq!(
            keychain_service(Some("/fixture/secure-storage")),
            "Claude Code-credentials-4c089723"
        );
        // NFC: a decomposed é hashes like the composed one.
        assert_eq!(
            keychain_service(Some("/caf\u{0065}\u{0301}")),
            keychain_service(Some("/caf\u{00e9}"))
        );
        assert_eq!(keychain_account(Some("alice.b-c_1")), "alice.b-c_1");
        assert_eq!(keychain_account(Some("a b")), "claude-code-user");
        assert_eq!(keychain_account(None), "claude-code-user");
    }

    #[test]
    fn credentials_and_plan_labels_parse() {
        let raw = r#"{"claudeAiOauth":{"accessToken":"at","refreshToken":"rt","expiresAt":1800000000000,"subscriptionType":"max","rateLimitTier":"default_claude_max_5x"}}"#;
        let credentials = parse_credentials(raw).unwrap();
        assert_eq!(credentials.access_token, "at");
        assert_eq!(credentials.expires_at.unwrap().timestamp(), 1_800_000_000);
        assert_eq!(
            plan_label(
                credentials.subscription_type.as_deref(),
                credentials.rate_limit_tier.as_deref()
            )
            .as_deref(),
            Some("Max 5x")
        );
        assert_eq!(
            plan_label(Some("pro"), Some("default_claude_ai")).as_deref(),
            Some("Pro")
        );
        assert_eq!(plan_label(None, Some("x")), None);
        assert!(parse_credentials(r#"{"claudeAiOauth":{}}"#).is_none());
        assert!(parse_credentials("not json").is_none());
    }

    #[test]
    fn the_account_identity_outlives_a_token_refresh() {
        let account = parse_account(
            r#"{"oauthAccount":{"emailAddress":"a@example.com","accountUuid":"u1","organizationUuid":"o1"},"projects":{}}"#,
        );
        assert_eq!(account.email.as_deref(), Some("a@example.com"));
        let creds = |token: &str| ClaudeCredentials {
            access_token: token.into(),
            refresh_token: Some(format!("r-{token}")),
            expires_at: None,
            subscription_type: None,
            rate_limit_tier: None,
        };
        assert_eq!(
            fingerprint_of(&creds("one"), &account),
            fingerprint_of(&creds("two"), &account)
        );
        let other = ClaudeAccount {
            account_uuid: Some("u2".into()),
            ..account.clone()
        };
        assert_ne!(
            fingerprint_of(&creds("one"), &account),
            fingerprint_of(&creds("one"), &other)
        );
        // Without a recorded account the token stands in.
        let none = ClaudeAccount::default();
        assert_ne!(
            fingerprint_of(&creds("one"), &none),
            fingerprint_of(&creds("two"), &none)
        );
    }

    #[test]
    fn usage_maps_windows_scopes_and_spend() {
        let body: Value = serde_json::from_str(include_str!("fixtures/claude_usage.json")).unwrap();
        let figures = parse_usage(&body);
        let ids: Vec<&str> = figures.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "five_hour",
                "weekly",
                "weekly_model:opus",
                "weekly_surface:claude_code",
                "monthly_spend"
            ]
        );
        let five = &figures.windows[0];
        assert_eq!(five.used_percent, 62.0);
        assert_eq!(five.kind, WindowKind::Session);
        assert_eq!(
            five.resets_at.unwrap().timestamp(),
            DateTime::parse_from_rfc3339("2026-12-06T09:00:00Z")
                .unwrap()
                .timestamp()
        );
        // The `limits[]` entry replaces the legacy Opus key, keeping its reset.
        let opus = &figures.windows[2];
        assert_eq!(opus.used_percent, 71.0);
        assert_eq!(opus.model_scope, vec!["opus".to_string()]);
        assert!(opus.resets_at.is_some());
        // A surface is never a model scope.
        assert!(figures.windows[3].model_scope.is_empty());
        // Spend in minor units at the reported exponent.
        let spend = &figures.windows[4];
        assert!((spend.used_percent - 24.8).abs() < 1e-9);
        let balance = &figures.balances[0];
        assert_eq!(balance.unit, BalanceUnit::Currency("USD".into()));
        assert!((balance.used.unwrap() - 12.4).abs() < 1e-9);
        assert_eq!(balance.limit, Some(50.0));
    }

    #[test]
    fn legacy_extra_usage_uses_its_decimal_places_and_a_zero_cap_has_no_percent() {
        let body = json!({
            "extra_usage": {"is_enabled": true, "monthly_limit": 5000, "used_credits": 1240, "currency": "usd", "decimal_places": 2}
        });
        let figures = parse_usage(&body);
        assert_eq!(figures.windows.len(), 1);
        assert!((figures.windows[0].used_percent - 24.8).abs() < 1e-9);
        assert!((figures.balances[0].used.unwrap() - 12.4).abs() < 1e-9);
        let zero =
            json!({"extra_usage": {"is_enabled": true, "monthly_limit": 0, "used_credits": 0}});
        let figures = parse_usage(&zero);
        assert!(figures.windows.is_empty());
        assert_eq!(figures.balances[0].limit, Some(0.0));
        let off =
            json!({"extra_usage": {"is_enabled": false, "monthly_limit": 5000, "used_credits": 1}});
        assert!(parse_usage(&off).is_empty());
    }

    #[test]
    fn a_malformed_entry_does_not_take_the_rest_down() {
        let body = json!({
            "five_hour": {"utilization": "bad"},
            "seven_day": {"utilization": 10, "resets_at": null},
            "limits": [{"kind": "weekly_scoped"}, 7, {"kind": "weekly_scoped", "percent": 5, "scope": {"model": {"display_name": "Fable"}}}]
        });
        let ids: Vec<String> = parse_usage(&body)
            .windows
            .into_iter()
            .map(|w| w.id)
            .collect();
        assert_eq!(ids, ["weekly", "weekly_model:fable"]);
    }

    #[test]
    fn stream_info_is_a_fraction_and_rejected_means_spent() {
        let window = stream_window(&json!({
            "status": "allowed_warning", "rateLimitType": "five_hour", "utilization": 0.83, "resetsAt": 1800000000
        }))
        .unwrap();
        assert_eq!(window.id, "five_hour");
        assert!((window.used_percent - 83.0).abs() < 1e-9);
        assert_eq!(window.resets_at.unwrap().timestamp(), 1_800_000_000);
        let rejected = stream_window(&json!({
            "status": "rejected", "rateLimitType": "seven_day_opus", "resetsAt": 1800000000
        }))
        .unwrap();
        assert_eq!(rejected.id, "weekly_model:opus");
        assert_eq!(rejected.used_percent, 100.0);
        assert!(stream_window(&json!({"rateLimitType": "overage", "utilization": 0.5})).is_none());
        assert!(
            stream_window(&json!({"status": "allowed", "rateLimitType": "five_hour"})).is_none()
        );
        // Newer model buckets map to the same canonical id as `parse_usage` so
        // rejections and stream updates never drop or duplicate windows.
        let fable = stream_window(&json!({
            "status": "rejected", "rateLimitType": "seven_day_fable", "resetsAt": 1800000000
        }))
        .unwrap();
        assert_eq!(fable.id, "weekly_model:fable");
        assert_eq!(fable.scope_label.as_deref(), Some("Fable"));
        assert_eq!(fable.model_scope, vec!["fable".to_string()]);
        assert_eq!(fable.used_percent, 100.0);
    }

    #[test]
    fn polled_model_scope_with_api_id_merges_with_stream_window() {
        let body = json!({
            "limits": [{
                "kind": "weekly_scoped",
                "percent": 71,
                "resets_at": "2026-12-13T08:00:00Z",
                "scope": {"model": {"id": "claude-opus-4-6", "display_name": "Opus"}}
            }]
        });
        let mut figures = parse_usage(&body);
        assert_eq!(figures.windows.len(), 1);
        assert_eq!(figures.windows[0].id, "weekly_model:opus");
        let incoming = stream_window(&json!({
            "status": "allowed_warning",
            "rateLimitType": "seven_day_opus",
            "utilization": 0.85,
            "resetsAt": DateTime::parse_from_rfc3339("2026-12-13T08:00:00Z").unwrap().timestamp()
        }))
        .unwrap();
        let now = DateTime::parse_from_rfc3339("2026-12-08T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!(crate::usage_limits::passive::merge_window(
            &mut figures,
            incoming,
            now
        ));
        assert_eq!(figures.windows.len(), 1);
        assert_eq!(figures.windows[0].used_percent, 85.0);
    }
}
