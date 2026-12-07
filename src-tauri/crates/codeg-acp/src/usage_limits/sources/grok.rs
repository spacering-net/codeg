//! Grok's subscription credits: `GET
//! https://cli-chat-proxy.grok.com/v1/billing?format=credits`, the request the
//! Grok CLI's own `/usage` makes, with the session `grok login` stored in
//! `<GROK_HOME>/auth.json` (paseo `grok-usage-source/server/usage.ts`; orca
//! `rate-limits/providers/grok/grok-auth.ts`, `grok-fetcher.ts`).
//!
//! The session is never refreshed here: the CLI owns it. An expired one is
//! reported as such and the CLI renews it the next time it runs.

use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

use crate::models::agent::AgentType;
use crate::usage_limits::http;
use crate::usage_limits::model::{
    BalanceUnit, NotApplicable, UsageBalance, UsageFigures, UsageProblem, UsageWindow, WindowKind,
};
use crate::usage_limits::ownership::EffectiveEnv;

use super::{clamp_percent, digest, number, report_id, time, Attempt, Failure, Fetched};

const BILLING_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";
const HOSTS: &[&str] = &["cli-chat-proxy.grok.com"];
const DEFAULT_PROXY_BASE: &str = "https://cli-chat-proxy.grok.com/v1";
const TIMEOUT: Duration = Duration::from_secs(15);
/// xAI's own issuer; its entries win over any other (orca).
const PREFERRED_ISSUER: &str = "https://auth.x.ai";
/// Grok Build 2.0's Cursor-issued sign-in: xAI billing answers 401 to it
/// (orca `CURSOR_GROK_AUTH_KEY`).
const CURSOR_SESSION_KEY: &str = "cursor::session";

/// Where one Grok login lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrokLocation {
    /// `<GROK_HOME>/auth.json`, `GROK_HOME` defaulting to `~/.grok`.
    pub auth_path: PathBuf,
}

impl GrokLocation {
    pub fn from_env(env: &EffectiveEnv) -> Option<Self> {
        Some(Self {
            auth_path: crate::acp::file_system_runtime::agent_home_dir(
                AgentType::Grok,
                env.overrides(),
            )?
            .join("auth.json"),
        })
    }

    pub fn report_id(&self) -> String {
        report_id("grok", &self.auth_path.display().to_string())
    }
}

fn api_key(var: &str) -> Option<NotApplicable> {
    Some(NotApplicable::ApiKey {
        var: var.to_string(),
    })
}

/// The launch env takes Grok off its `grok login` session, or puts the
/// session where this source does not look:
///
/// - `GROK_AUTH_MODE` (codeg's Grok panel) `api_key` / `custom`; in
///   `subscription` mode the launch clears an inherited `XAI_API_KEY`
///   (`connection.rs` `apply_grok_env_policy`), so only the agent's own one
///   counts. Without a mode, any `XAI_API_KEY` does (the panel's
///   `inferGrokMode`). `GROK_CODE_XAI_API_KEY` is the CLI's older spelling of
///   it (Grok 1.0.104's bundled docs).
/// - `GROK_CLI_CHAT_PROXY_BASE_URL` naming another proxy (orca builds its
///   billing URL from it): the session's token goes to no host but the
///   official one.
/// - `GROK_AUTH_PATH` / `GROK_AUTH`: the CLI's login store moved to another
///   file or into the env (Grok 1.0.104 `xai-grok-login-store`), which no peer
///   reads.
pub fn not_subscription(env: &EffectiveEnv) -> Option<NotApplicable> {
    let overrides = env.overrides();
    let mode = overrides.get("GROK_AUTH_MODE").map(|m| m.trim());
    match mode {
        Some("api_key") | Some("custom") => return api_key("GROK_AUTH_MODE"),
        Some("subscription") => {
            if overrides
                .get("XAI_API_KEY")
                .is_some_and(|key| !key.trim().is_empty())
            {
                return api_key("XAI_API_KEY");
            }
        }
        _ => {
            if env.non_blank("XAI_API_KEY") {
                return api_key("XAI_API_KEY");
            }
        }
    }
    if env.non_blank("GROK_CODE_XAI_API_KEY") {
        return api_key("GROK_CODE_XAI_API_KEY");
    }
    if let Some(base) = env.get("GROK_CLI_CHAT_PROXY_BASE_URL") {
        let base = base.trim().trim_end_matches('/');
        if !base.is_empty() && base != DEFAULT_PROXY_BASE {
            return api_key("GROK_CLI_CHAT_PROXY_BASE_URL");
        }
    }
    for var in ["GROK_AUTH_PATH", "GROK_AUTH"] {
        if env.non_blank(var) {
            return Some(NotApplicable::CustomHome {
                var: var.to_string(),
            });
        }
    }
    None
}

#[derive(Clone, PartialEq)]
pub struct GrokSession {
    pub token: String,
    pub user_id: Option<String>,
    pub email: Option<String>,
    pub team_id: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
}

// Hand-written so a token never reaches a log line or a panic message.
impl std::fmt::Debug for GrokSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GrokSession")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum GrokLogin {
    Session(GrokSession),
    /// Only a Cursor-issued sign-in, which billing does not take.
    CursorOnly,
    /// No entry carries a token.
    NoLogin,
}

fn session_of(entry: &Map<String, Value>) -> Option<GrokSession> {
    let text = |key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    Some(GrokSession {
        token: text("key")?,
        user_id: text("user_id"),
        email: text("email"),
        team_id: text("team_id"),
        expires_at: time(entry.get("expires_at")),
    })
}

fn is_preferred(key: &str) -> bool {
    key == PREFERRED_ISSUER
        || key
            .strip_prefix(PREFERRED_ISSUER)
            .is_some_and(|rest| rest.starts_with("::"))
}

/// The session in `auth.json` the CLI signs requests with; `None` when the
/// file is not a JSON object.
///
/// A legacy top-level `access_token` first (paseo
/// `extractGrokTokenFromAuth`), then the issuer-keyed entries (orca
/// `readGrokAuthSession`): a fresh `https://auth.x.ai::…` entry, else the
/// first expired one; another issuer only when there is no xAI entry at all;
/// the Cursor session last.
pub fn parse_auth(raw: &str, now: DateTime<Utc>) -> Option<GrokLogin> {
    let value: Value = serde_json::from_str(raw.trim()).ok()?;
    let entries = value.as_object()?;
    if let Some(token) = entries
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        return Some(GrokLogin::Session(GrokSession {
            token: token.to_string(),
            user_id: None,
            email: None,
            team_id: None,
            expires_at: None,
        }));
    }
    let mut preferred_seen = false;
    let mut expired_preferred: Option<GrokSession> = None;
    let mut fallback: Option<GrokSession> = None;
    let mut cursor = false;
    for (key, entry) in entries {
        let preferred = is_preferred(key);
        preferred_seen |= preferred;
        let Some(session) = entry.as_object().and_then(session_of) else {
            continue;
        };
        if key == CURSOR_SESSION_KEY {
            cursor = true;
            continue;
        }
        if preferred {
            if session.expires_at.is_none_or(|at| at > now) {
                return Some(GrokLogin::Session(session));
            }
            expired_preferred.get_or_insert(session);
            continue;
        }
        fallback.get_or_insert(session);
    }
    let selected = expired_preferred.or(if preferred_seen { None } else { fallback });
    Some(match selected {
        Some(session) => GrokLogin::Session(session),
        None if cursor => GrokLogin::CursorOnly,
        None => GrokLogin::NoLogin,
    })
}

/// The account cached figures belong to: the user (and team) the session
/// names, else the token.
pub fn fingerprint_of(session: &GrokSession) -> String {
    match &session.user_id {
        Some(user) => digest(&[
            "grok-account",
            user,
            session.team_id.as_deref().unwrap_or(""),
        ]),
        None => digest(&["grok-token", &session.token]),
    }
}

async fn read_login(location: &GrokLocation, now: DateTime<Utc>) -> Result<GrokLogin, Failure> {
    let raw = match tokio::fs::read_to_string(&location.auth_path).await {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(GrokLogin::NoLogin)
        }
        Err(error) => {
            return Err(Failure::failed(format!(
                "cannot read {}: {error}",
                location.auth_path.display()
            )))
        }
    };
    parse_auth(&raw, now).ok_or_else(|| {
        Failure::failed(format!(
            "{} is not a Grok login file",
            location.auth_path.display()
        ))
    })
}

/// The fingerprint of the login at `location` now.
pub async fn current_fingerprint(location: &GrokLocation, now: DateTime<Utc>) -> Option<String> {
    match read_login(location, now).await.ok()? {
        GrokLogin::Session(session) => Some(fingerprint_of(&session)),
        _ => None,
    }
}

pub async fn fetch(location: &GrokLocation, now: DateTime<Utc>) -> Attempt {
    let attempt = read_once(location, now).await;
    // Signed in again while the request was out: whatever came back is the
    // old login's, and is not kept under the new one.
    if attempt.fingerprint.is_some() {
        let now_fingerprint = current_fingerprint(location, now).await;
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

async fn read_once(location: &GrokLocation, now: DateTime<Utc>) -> Attempt {
    let session = match read_login(location, now).await {
        Ok(GrokLogin::Session(session)) => session,
        Ok(GrokLogin::CursorOnly) => {
            return Attempt {
                fingerprint: None,
                result: Err(Failure::new(UsageProblem::NoSubscription {
                    message: Some(
                        "Grok reports no usage for a Grok Build 2.0 (Cursor) sign-in".into(),
                    ),
                })),
            }
        }
        Ok(GrokLogin::NoLogin) => {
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
    Attempt {
        fingerprint: Some(fingerprint_of(&session)),
        result: read(&session, now)
            .await
            .map_err(|failure| failure.redacted(&session.token)),
    }
}

async fn read(session: &GrokSession, now: DateTime<Utc>) -> Result<Fetched, Failure> {
    if session.expires_at.is_some_and(|at| at <= now) {
        return Err(Failure::new(UsageProblem::Expired {
            expires_at: session.expires_at,
            refreshed_by: AgentType::Grok,
        }));
    }
    let token = session.token.as_str();
    // orca `grokRequestHeaders`.
    let mut headers = vec![
        ("Authorization", format!("Bearer {token}")),
        ("X-XAI-Token-Auth", "xai-grok-cli".to_string()),
        ("Accept", "application/json".to_string()),
    ];
    if let Some(user) = &session.user_id {
        headers.push(("x-userid", user.clone()));
    }
    let answer = http::get(BILLING_URL, HOSTS, &headers, token, TIMEOUT)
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
        .map_err(|_| Failure::failed("the billing endpoint did not answer JSON"))?;
    let (figures, plan_label) = parse_billing(&body)?;
    Ok(Fetched {
        figures,
        account_label: session.email.clone(),
        plan_label,
    })
}

/// The fields of a billing config at the top level, in older answers (orca
/// `FLAT_BILLING_FIELDS`).
const FLAT_FIELDS: &[&str] = &[
    "creditUsagePercent",
    "currentPeriod",
    "billingPeriodStart",
    "billingPeriodEnd",
    "subscriptionTier",
    "monthlyLimit",
    "used",
    "onDemandCap",
    "onDemandUsed",
    "prepaidBalance",
];

fn money(value: Option<&Value>) -> Option<f64> {
    number(value?.get("val"))
}

/// The figures and the plan tier in one billing answer:
///
/// - `creditUsagePercent` over `currentPeriod` — `USAGE_PERIOD_TYPE_WEEKLY` the
///   weekly window, `…_MONTHLY` the monthly one, any other type a window of its
///   own without an invented length (paseo `grokUsageWindow`); it resets at
///   the period's `end`, else `billingPeriodEnd` (orca);
/// - without a percentage, `used / monthlyLimit` as the monthly window (orca
///   `mapMonthlyUsage`);
/// - `monthlyLimit` and `used` (or the older `usage.creditUsage`) as a
///   credits balance (paseo `grokCreditBalance`).
pub fn parse_billing(body: &Value) -> Result<(UsageFigures, Option<String>), Failure> {
    let config = match body.get("config").filter(|c| c.is_object()) {
        Some(config) => config,
        None if FLAT_FIELDS.iter().any(|field| body.get(field).is_some()) => body,
        None => {
            return Err(Failure::new(UsageProblem::NoSubscription {
                message: Some("the billing answer has no plan".into()),
            }))
        }
    };
    let period = config.get("currentPeriod");
    let resets_at =
        time(period.and_then(|p| p.get("end"))).or_else(|| time(config.get("billingPeriodEnd")));
    let mut windows = Vec::new();
    if let Some(percent) = number(config.get("creditUsagePercent")) {
        let kind = period
            .and_then(|p| p.get("type"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let (id, window_kind, label, mins) = match kind {
            Some("USAGE_PERIOD_TYPE_WEEKLY") => (
                "weekly".to_string(),
                WindowKind::Weekly,
                "Weekly".to_string(),
                Some(10_080),
            ),
            Some("USAGE_PERIOD_TYPE_MONTHLY") => (
                "monthly".to_string(),
                WindowKind::Monthly,
                "Monthly".to_string(),
                Some(43_200),
            ),
            Some(other) => (
                format!("grok:period:{other}"),
                WindowKind::Other,
                other.to_string(),
                None,
            ),
            None => (
                "grok:period:unknown".to_string(),
                WindowKind::Other,
                "Current period".to_string(),
                None,
            ),
        };
        windows.push(UsageWindow {
            id,
            kind: window_kind,
            label,
            scope_label: None,
            used_percent: clamp_percent(percent),
            resets_at,
            duration_mins: mins,
            model_scope: Vec::new(),
        });
    }
    let limit = money(config.get("monthlyLimit"));
    let used = money(config.get("used"));
    if windows.is_empty() {
        if let (Some(limit), Some(used)) = (limit, used) {
            if limit > 0.0 {
                windows.push(UsageWindow {
                    id: "monthly".into(),
                    kind: WindowKind::Monthly,
                    label: "Monthly".into(),
                    scope_label: None,
                    used_percent: clamp_percent(used / limit * 100.0),
                    resets_at,
                    duration_mins: Some(43_200),
                    model_scope: Vec::new(),
                });
            }
        }
    }
    let mut balances = Vec::new();
    let used = used.or_else(|| number(body.pointer("/usage/creditUsage")));
    if limit.is_some() || used.is_some() {
        // Only a named monthly allowance makes the credits monthly (paseo).
        let mut balance = match limit {
            Some(_) => {
                UsageBalance::new("monthly_credits", "Monthly credits", BalanceUnit::Credits)
            }
            None => UsageBalance::new("credits", "Credits", BalanceUnit::Credits),
        };
        balance.used = used;
        balance.limit = limit;
        balance.remaining = match (limit, used) {
            (Some(limit), Some(used)) => Some((limit - used).max(0.0)),
            _ => None,
        };
        balances.push(balance);
    }
    if windows.is_empty() && balances.is_empty() {
        return Err(Failure::new(UsageProblem::NoSubscription {
            message: Some("Grok reported no credit usage for this account".into()),
        }));
    }
    let tier = config
        .get("subscriptionTier")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    Ok((
        UsageFigures {
            windows,
            balances,
            reset_credits: None,
        },
        tier,
    ))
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

    fn env(overrides: &[(&str, &str)], parent: &[(&str, &str)]) -> EffectiveEnv {
        let map = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<Vec<_>>()
        };
        EffectiveEnv::with_parent(
            map(overrides).into_iter().collect::<BTreeMap<_, _>>(),
            map(parent).into_iter().collect::<HashMap<_, _>>(),
        )
    }

    fn session(login: Option<GrokLogin>) -> GrokSession {
        match login {
            Some(GrokLogin::Session(session)) => session,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_xai_entry_wins_and_the_cursor_session_is_last() {
        // orca `grok-fetcher.test.ts`, NOW = 2026-12-01T12:00Z.
        let now = at("2026-12-01T12:00:00Z");
        let raw = json!({
            "cursor::session": {"key": "cursor-token", "oidc_issuer": "https://cursor.com", "expires_at": "2026-12-02T12:00:00Z"},
            "https://sso.example.test::client": {"key": "sso-token", "expires_at": "2026-12-02T12:00:00Z"}
        })
        .to_string();
        assert_eq!(session(parse_auth(&raw, now)).token, "sso-token");
        let raw = json!({
            "https://auth.x.ai::client": {"key": "xai-token", "expires_at": "2026-12-01T11:59:00Z"},
            "cursor::session": {"key": "cursor-token"}
        })
        .to_string();
        let expired = session(parse_auth(&raw, now));
        assert_eq!(expired.token, "xai-token");
        assert!(expired.expires_at.is_some_and(|at| at <= now));
        // An expired xAI entry still shuts out another issuer.
        let raw = json!({
            "https://auth.x.ai::a": {"key": "old", "expires_at": "2026-11-01T00:00:00Z"},
            "https://sso.example.test::b": {"key": "other"},
            "https://auth.x.ai::c": {"key": "fresh", "expires_at": "2026-12-09T00:00:00Z"}
        })
        .to_string();
        assert_eq!(session(parse_auth(&raw, now)).token, "fresh");
        let raw = json!({"https://auth.x.ai::a": {"key": "old", "expires_at": "2026-11-01T00:00:00Z"}, "https://sso.example.test::b": {"key": "other"}}).to_string();
        assert_eq!(session(parse_auth(&raw, now)).token, "old");
        assert_eq!(
            parse_auth(&json!({"cursor::session": {"key": "c"}}).to_string(), now),
            Some(GrokLogin::CursorOnly)
        );
        assert_eq!(
            parse_auth(
                &json!({"https://auth.x.ai::a": {"key": ""}}).to_string(),
                now
            ),
            Some(GrokLogin::NoLogin)
        );
        assert_eq!(parse_auth("[]", now), None);
        // The legacy shape (paseo).
        assert_eq!(
            session(parse_auth(r#"{"access_token":"legacy"}"#, now)).token,
            "legacy"
        );
    }

    #[test]
    fn the_account_identity_outlives_a_token_refresh() {
        // paseo's nested auth.json sample.
        let now = at("2026-07-01T00:00:00Z");
        let raw = |token: &str| {
            json!({"https://auth.x.ai::test-user-id": {
                "key": token, "refresh_token": "rt_nested", "expires_at": "2026-08-01T00:00:00Z",
                "user_id": "test-user-id", "email": "user@example.com"
            }})
            .to_string()
        };
        let one = session(parse_auth(&raw("nested_jwt_token"), now));
        let two = session(parse_auth(&raw("rotated"), now));
        assert_eq!(one.email.as_deref(), Some("user@example.com"));
        assert_eq!(fingerprint_of(&one), fingerprint_of(&two));
        assert!(!format!("{one:?}").contains("nested_jwt_token"));
        let anonymous = |token: &str| GrokSession {
            token: token.into(),
            user_id: None,
            email: None,
            team_id: None,
            expires_at: None,
        };
        assert_ne!(
            fingerprint_of(&anonymous("a")),
            fingerprint_of(&anonymous("b"))
        );
    }

    #[test]
    fn env_routes_that_leave_the_login() {
        assert_eq!(not_subscription(&env(&[], &[])), None);
        assert_eq!(
            not_subscription(&env(&[], &[("XAI_API_KEY", "xai-1")])),
            Some(NotApplicable::ApiKey {
                var: "XAI_API_KEY".into()
            })
        );
        // Subscription mode clears an inherited key at launch.
        assert_eq!(
            not_subscription(&env(
                &[("GROK_AUTH_MODE", "subscription")],
                &[("XAI_API_KEY", "xai-1")]
            )),
            None
        );
        assert_eq!(
            not_subscription(&env(
                &[("GROK_AUTH_MODE", "subscription"), ("XAI_API_KEY", "own")],
                &[]
            )),
            Some(NotApplicable::ApiKey {
                var: "XAI_API_KEY".into()
            })
        );
        assert_eq!(
            not_subscription(&env(&[("GROK_AUTH_MODE", "custom")], &[])),
            Some(NotApplicable::ApiKey {
                var: "GROK_AUTH_MODE".into()
            })
        );
        assert_eq!(
            not_subscription(&env(
                &[(
                    "GROK_CLI_CHAT_PROXY_BASE_URL",
                    "https://cli-chat-proxy.grok.com/v1/"
                )],
                &[]
            )),
            None
        );
        assert_eq!(
            not_subscription(&env(
                &[(
                    "GROK_CLI_CHAT_PROXY_BASE_URL",
                    "https://grok-proxy.acme.com/v1"
                )],
                &[]
            )),
            Some(NotApplicable::ApiKey {
                var: "GROK_CLI_CHAT_PROXY_BASE_URL".into()
            })
        );
        assert_eq!(
            not_subscription(&env(&[("GROK_AUTH_PATH", "/elsewhere/auth.json")], &[])),
            Some(NotApplicable::CustomHome {
                var: "GROK_AUTH_PATH".into()
            })
        );
    }

    #[test]
    fn a_weekly_percent_over_its_period() {
        // paseo "fetches Grok unified-billing usage as a weekly window".
        let body: Value = serde_json::from_str(include_str!("fixtures/grok_billing.json")).unwrap();
        let (figures, tier) = parse_billing(&body).unwrap();
        assert_eq!(tier, None);
        assert_eq!(figures.windows.len(), 1);
        let weekly = &figures.windows[0];
        assert_eq!(weekly.id, "weekly");
        assert_eq!(weekly.kind, WindowKind::Weekly);
        assert_eq!(weekly.used_percent, 76.0);
        assert_eq!(
            weekly.resets_at,
            Some(at("2026-08-31T09:41:40.001370+00:00"))
        );
        assert!(figures.balances.is_empty());
    }

    #[test]
    fn monthly_credits_become_a_window_and_a_balance() {
        // paseo "live billing shape (config.used.val)".
        let body = json!({"config": {
            "monthlyLimit": {"val": 150000}, "used": {"val": 37886},
            "billingPeriodStart": "2026-07-01T00:00:00+00:00", "billingPeriodEnd": "2026-08-01T00:00:00+00:00"
        }});
        let (figures, tier) = parse_billing(&body).unwrap();
        assert_eq!(tier, None);
        let monthly = &figures.windows[0];
        assert_eq!(monthly.id, "monthly");
        assert!((monthly.used_percent - 37886.0 / 1500.0).abs() < 1e-9);
        assert_eq!(monthly.resets_at, Some(at("2026-08-01T00:00:00Z")));
        let balance = &figures.balances[0];
        assert_eq!(balance.id, "monthly_credits");
        assert_eq!(balance.unit, BalanceUnit::Credits);
        assert_eq!(balance.used, Some(37886.0));
        assert_eq!(balance.remaining, Some(112_114.0));
        assert_eq!(balance.limit, Some(150_000.0));
    }

    #[test]
    fn zero_legacy_and_unfamiliar_shapes() {
        // paseo: zeros are kept (no percentage of a zero allowance).
        let (figures, _) =
            parse_billing(&json!({"config": {"monthlyLimit": {"val": 0}, "used": {"val": 0}}}))
                .unwrap();
        assert!(figures.windows.is_empty());
        assert_eq!(figures.balances[0].remaining, Some(0.0));
        // The older `usage.creditUsage`.
        let (figures, _) = parse_billing(
            &json!({"config": {"monthlyLimit": {"val": 50}}, "usage": {"creditUsage": 10}}),
        )
        .unwrap();
        assert_eq!(figures.balances[0].used, Some(10.0));
        assert_eq!(figures.balances[0].remaining, Some(40.0));
        // Spend without an allowance is plain credits.
        let (figures, _) = parse_billing(&json!({"config": {"used": {"val": 11}}})).unwrap();
        assert_eq!(figures.balances[0].id, "credits");
        // No monthly length is invented for another period type.
        for (kind, id, label) in [
            (None, "grok:period:unknown", "Current period"),
            (
                Some("USAGE_PERIOD_TYPE_DAILY"),
                "grok:period:USAGE_PERIOD_TYPE_DAILY",
                "USAGE_PERIOD_TYPE_DAILY",
            ),
        ] {
            let body =
                json!({"config": {"creditUsagePercent": 11, "currentPeriod": {"type": kind}}});
            let (figures, _) = parse_billing(&body).unwrap();
            assert_eq!(figures.windows[0].id, id);
            assert_eq!(figures.windows[0].label, label);
            assert_eq!(figures.windows[0].duration_mins, None);
        }
        // The tier is shown as sent.
        let (_, tier) = parse_billing(
            &json!({"config": {"creditUsagePercent": 1, "subscriptionTier": " tier-fixture "}}),
        )
        .unwrap();
        assert_eq!(tier.as_deref(), Some("tier-fixture"));
        // A flat answer (orca), and none at all.
        let (figures, _) = parse_billing(&json!({"creditUsagePercent": 25})).unwrap();
        assert_eq!(figures.windows[0].used_percent, 25.0);
        assert!(matches!(
            parse_billing(&json!({})).unwrap_err().problem,
            UsageProblem::NoSubscription { .. }
        ));
    }
}
