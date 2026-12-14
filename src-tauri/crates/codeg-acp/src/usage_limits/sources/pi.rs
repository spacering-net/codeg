//! Pi's subscription logins: the `anthropic` and `openai-codex` entries of its
//! `auth.json` with `type: "oauth"` (paseo `claude-usage-source/server/
//! stores.ts` `readHarness`, `codex-usage-source/server/stores.ts`
//! `readHarness`), read with the same queries as Claude Code's and Codex's
//! own logins: Claude's OAuth usage endpoint and the ChatGPT backend's
//! `wham/usage` (paseo `claude-usage-source/server/usage.ts` `fetchUsage`,
//! `codex-usage-source/server/usage.ts` `fetchUsage`).
//!
//! One `auth.json` is one report (plan §5.2: never merged with Claude Code's
//! or Codex's cards). It may hold both logins; then both are read and their
//! windows sit side by side, each id prefixed with `claude:` / `codex:` and
//! each scope naming its vendor.
//!
//! Pi refreshes its tokens itself; nothing here does. An expired entry is
//! reported as such and Pi renews it the next time it runs.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::models::agent::AgentType;
use crate::usage_limits::model::{NotApplicable, UsageFigures, UsageProblem};
use crate::usage_limits::ownership::EffectiveEnv;

use super::{digest, report_id, time, Attempt, Failure, Fetched};

const ANTHROPIC_ENTRY: &str = "anthropic";
const CODEX_ENTRY: &str = "openai-codex";

/// One Pi agent directory, as the agent is launched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiLocation {
    /// `PI_CODING_AGENT_DIR` (through Pi's tilde rule), else `~/.pi/agent`.
    pub agent_dir: PathBuf,
}

impl PiLocation {
    /// A relative agent dir is relative to the session's workspace, which a
    /// usage read has none of.
    pub fn from_env(env: &EffectiveEnv) -> Result<Self, NotApplicable> {
        let agent_dir = crate::commands::acp::pi_agent_dir_for_env(env.overrides());
        if !agent_dir.is_absolute() {
            return Err(NotApplicable::CustomHome {
                var: "PI_CODING_AGENT_DIR".to_string(),
            });
        }
        Ok(Self { agent_dir })
    }

    pub fn auth_file(&self) -> PathBuf {
        self.agent_dir.join("auth.json")
    }

    pub fn report_id(&self) -> String {
        report_id("pi", &self.auth_file().display().to_string())
    }
}

/// Whether a Pi launched with `env` cannot be measured. Pi takes a login in
/// `auth.json` over any provider key in the env (`AuthStorage.getApiKey`:
/// runtime override, then `auth.json`, then env), and no peer has an env rule
/// for it. A bound codeg model provider is decided before this.
pub fn not_subscription(_env: &EffectiveEnv) -> Option<NotApplicable> {
    None
}

/// One `type: "oauth"` entry: `{access, refresh, expires, accountId?}`
/// (pi-ai `utils/oauth/{anthropic,openai-codex}.js`).
#[derive(Clone, PartialEq)]
pub struct PiOauth {
    pub access: String,
    pub refresh: Option<String>,
    /// Pi writes milliseconds.
    pub expires_at: Option<DateTime<Utc>>,
    /// The ChatGPT workspace, on the `openai-codex` entry.
    pub account_id: Option<String>,
}

// Hand-written so a token never reaches a log line or a panic message.
impl std::fmt::Debug for PiOauth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PiOauth")
            .field("expires_at", &self.expires_at)
            .field("account_id", &self.account_id)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PiAuth {
    pub anthropic: Option<PiOauth>,
    pub codex: Option<PiOauth>,
}

impl PiAuth {
    pub fn is_empty(&self) -> bool {
        self.anthropic.is_none() && self.codex.is_none()
    }
}

fn oauth_entry(document: &Value, name: &str) -> Option<PiOauth> {
    let entry = document.get(name)?;
    if entry.get("type").and_then(Value::as_str) != Some("oauth") {
        return None;
    }
    let text = |key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    Some(PiOauth {
        access: text("access")?,
        refresh: text("refresh"),
        expires_at: time(entry.get("expires")),
        account_id: text("accountId"),
    })
}

/// The two logins in an `auth.json`; anything else in it is ignored.
pub fn parse_auth(raw: &str) -> PiAuth {
    let Ok(document) = serde_json::from_str::<Value>(raw) else {
        return PiAuth::default();
    };
    PiAuth {
        anthropic: oauth_entry(&document, ANTHROPIC_ENTRY),
        codex: oauth_entry(&document, CODEX_ENTRY),
    }
}

async fn read_auth(location: &PiLocation) -> PiAuth {
    match tokio::fs::read_to_string(location.auth_file()).await {
        Ok(raw) => parse_auth(&raw),
        Err(_) => PiAuth::default(),
    }
}

/// Whether there is a login to read — for discovery, without a request.
pub async fn has_login(location: &PiLocation) -> bool {
    !read_auth(location).await.is_empty()
}

/// The Claude login: Pi keeps no account id for it and the token is opaque,
/// so the refresh token stands for it (Claude Code's own fallback).
fn anthropic_identity(entry: &PiOauth) -> String {
    digest(&[
        "pi-claude-token",
        entry.refresh.as_deref().unwrap_or(&entry.access),
    ])
}

/// The ChatGPT login: the workspace and the member of it the access token
/// names — stable across Pi's refreshes — else the refresh token.
fn codex_identity(entry: &PiOauth) -> String {
    let user = super::codex::id_token_user(&entry.access);
    match (&entry.account_id, user) {
        (Some(account), Some(user)) => digest(&["pi-codex-account", account, &user]),
        _ => digest(&[
            "pi-codex-token",
            entry.refresh.as_deref().unwrap_or(&entry.access),
        ]),
    }
}

/// Both logins' identities (plan §5.3); `None` without either.
pub fn fingerprint(auth: &PiAuth) -> Option<String> {
    if auth.is_empty() {
        return None;
    }
    let claude = auth
        .anthropic
        .as_ref()
        .map(anthropic_identity)
        .unwrap_or_default();
    let codex = auth.codex.as_ref().map(codex_identity).unwrap_or_default();
    Some(digest(&["pi", &claude, &codex]))
}

pub async fn fetch(location: &PiLocation, now: DateTime<Utc>) -> Attempt {
    let attempt = read_once(location, now).await;
    // Signed in again while the requests were out: what came back is the old
    // login's, and is not kept under the new one.
    if attempt.fingerprint.is_some() {
        let now_fingerprint = fingerprint(&read_auth(location).await);
        if now_fingerprint != attempt.fingerprint {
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

async fn read_once(location: &PiLocation, now: DateTime<Utc>) -> Attempt {
    let auth = read_auth(location).await;
    let Some(fingerprint) = fingerprint(&auth) else {
        return Attempt {
            fingerprint: None,
            result: Err(Failure::new(UsageProblem::NotSignedIn)),
        };
    };
    let claude = async {
        match &auth.anthropic {
            Some(entry) => Some(read_claude(entry, now).await),
            None => None,
        }
    };
    let codex = async {
        match &auth.codex {
            Some(entry) => Some(read_codex(entry, now).await),
            None => None,
        }
    };
    let (claude, codex) = tokio::join!(claude, codex);
    Attempt {
        fingerprint: Some(fingerprint),
        result: combine(claude, codex),
    }
}

fn expired(entry: &PiOauth, now: DateTime<Utc>) -> Option<Failure> {
    entry.expires_at.filter(|at| *at <= now).map(|at| {
        Failure::new(UsageProblem::Expired {
            expires_at: Some(at),
            refreshed_by: AgentType::Pi,
        })
    })
}

async fn read_claude(entry: &PiOauth, now: DateTime<Utc>) -> Result<Fetched, Failure> {
    if let Some(failure) = expired(entry, now) {
        return Err(failure);
    }
    let figures = super::claude::query_usage(&entry.access, now)
        .await
        .map_err(|failure| failure.redacted(&entry.access))?;
    Ok(Fetched {
        figures: tag(figures, "claude", "Claude"),
        // Pi keeps neither the account nor the plan of this login.
        account_label: None,
        plan_label: None,
    })
}

async fn read_codex(entry: &PiOauth, now: DateTime<Utc>) -> Result<Fetched, Failure> {
    if let Some(failure) = expired(entry, now) {
        return Err(failure);
    }
    let fetched = super::codex::wham(None, &entry.access, entry.account_id.as_deref(), now)
        .await
        .map_err(|failure| failure.redacted(&entry.access))?;
    Ok(Fetched {
        figures: tag(fetched.figures, "codex", "Codex"),
        account_label: fetched.account_label,
        plan_label: fetched.plan_label.map(|plan| format!("Codex {plan}")),
    })
}

/// `figures` of one login on the shared card: ids prefixed with `prefix:`,
/// the English label and the scope (shown as is) naming `vendor`.
pub fn tag(mut figures: UsageFigures, prefix: &str, vendor: &str) -> UsageFigures {
    for window in &mut figures.windows {
        window.id = format!("{prefix}:{}", window.id);
        window.label = format!("{vendor} · {}", window.label);
        window.scope_label = Some(match window.scope_label.take() {
            Some(scope) => format!("{vendor} · {scope}"),
            None => vendor.to_string(),
        });
    }
    for balance in &mut figures.balances {
        balance.id = format!("{prefix}:{}", balance.id);
        balance.label = format!("{vendor} · {}", balance.label);
    }
    figures
}

/// One result from the two reads. Figures from either make a success (the
/// other's windows are then simply absent); only when every login read failed
/// is the result a failure — the one that says most, or both messages.
///
/// A read that was told to wait (a 429, `Retry-After`) fails the whole read
/// even when the other answered: a success would clear the location's wait
/// and the endpoint would be asked again on the next tick. The card keeps
/// its last figures meanwhile.
pub fn combine(
    claude: Option<Result<Fetched, Failure>>,
    codex: Option<Result<Fetched, Failure>>,
) -> Result<Fetched, Failure> {
    let mut fetched: Option<Fetched> = None;
    let mut failures: Vec<(&str, Failure)> = Vec::new();
    for (vendor, part) in [("Claude", claude), ("Codex", codex)] {
        match part {
            None => {}
            Some(Ok(part)) => {
                let into = fetched.get_or_insert_with(|| Fetched {
                    figures: UsageFigures::default(),
                    account_label: None,
                    plan_label: None,
                });
                into.figures.windows.extend(part.figures.windows);
                into.figures.balances.extend(part.figures.balances);
                into.figures.reset_credits =
                    into.figures.reset_credits.or(part.figures.reset_credits);
                into.account_label = into.account_label.take().or(part.account_label);
                into.plan_label = into.plan_label.take().or(part.plan_label);
            }
            Some(Err(failure)) => failures.push((vendor, failure)),
        }
    }
    let told_to_wait = failures
        .iter()
        .any(|(_, failure)| failure.claude_rate_limited || failure.retry_after_secs > 0);
    if let Some(fetched) = fetched.filter(|_| !told_to_wait) {
        return Ok(fetched);
    }
    let retry_after_secs = failures
        .iter()
        .map(|(_, failure)| failure.retry_after_secs)
        .max()
        .unwrap_or(0);
    let claude_rate_limited = failures
        .iter()
        .any(|(_, failure)| failure.claude_rate_limited);
    let named = |vendor: &str, failure: &Failure| match &failure.problem {
        UsageProblem::Failed { message } => Some(format!("{vendor}: {message}")),
        _ => None,
    };
    // A specific problem (expired, rejected, no plan) says more than a
    // generic failure; two generic ones are both told.
    let problem = match failures
        .iter()
        .find(|(_, failure)| !matches!(failure.problem, UsageProblem::Failed { .. }))
    {
        Some((_, failure)) => failure.problem.clone(),
        None => {
            let messages: Vec<String> = failures
                .iter()
                .filter_map(|(vendor, failure)| named(vendor, failure))
                .collect();
            if messages.is_empty() {
                UsageProblem::NotSignedIn
            } else {
                UsageProblem::Failed {
                    message: messages.join("; "),
                }
            }
        }
    };
    Err(Failure {
        problem,
        retry_after_secs,
        claude_rate_limited,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage_limits::model::{UsageWindow, WindowKind};

    fn auth_fixture() -> String {
        include_str!("fixtures/pi_auth.json").to_string()
    }

    fn window(id: &str, scope: Option<&str>) -> UsageWindow {
        UsageWindow {
            id: id.to_string(),
            kind: WindowKind::Session,
            label: "Session".into(),
            scope_label: scope.map(str::to_string),
            used_percent: 10.0,
            resets_at: None,
            duration_mins: Some(300),
            model_scope: Vec::new(),
        }
    }

    fn fetched(windows: Vec<UsageWindow>, account: Option<&str>) -> Fetched {
        Fetched {
            figures: UsageFigures {
                windows,
                ..UsageFigures::default()
            },
            account_label: account.map(str::to_string),
            plan_label: None,
        }
    }

    #[test]
    fn only_oauth_entries_are_read() {
        let auth = parse_auth(&auth_fixture());
        let anthropic = auth.anthropic.as_ref().unwrap();
        assert_eq!(anthropic.access, "redacted-anthropic-access");
        assert_eq!(
            anthropic.refresh.as_deref(),
            Some("redacted-anthropic-refresh")
        );
        assert_eq!(
            anthropic.expires_at.unwrap().timestamp_millis(),
            1_999_999_999_000
        );
        assert_eq!(anthropic.account_id, None);
        let codex = auth.codex.as_ref().unwrap();
        assert_eq!(codex.account_id.as_deref(), Some("ws-1"));
        // Tokens never show in debug output.
        assert!(!format!("{auth:?}").contains("redacted-anthropic-access"));

        let keys_only = parse_auth(
            r#"{"anthropic":{"type":"api_key","key":"sk-ant"},"openai":{"type":"oauth","access":"a"}}"#,
        );
        assert!(keys_only.is_empty());
        assert!(parse_auth("not json").is_empty());
        let one = parse_auth(r#"{"openai-codex":{"type":"oauth","access":"a","expires":1}}"#);
        assert!(one.anthropic.is_none());
        assert!(one.codex.is_some());
    }

    fn jwt(claims: &str) -> String {
        use base64::Engine;
        let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims);
        format!("eyJhbGciOiJub25lIn0.{body}.sig")
    }

    #[test]
    fn the_fingerprint_follows_both_logins() {
        let entry = |access: &str, refresh: &str, account: Option<&str>| PiOauth {
            access: access.to_string(),
            refresh: Some(refresh.to_string()),
            expires_at: None,
            account_id: account.map(str::to_string),
        };
        let token = |user: &str| jwt(&format!(r#"{{"sub":"{user}"}}"#));
        let both = |claude_refresh: &str, codex: PiOauth| PiAuth {
            anthropic: Some(entry("a", claude_refresh, None)),
            codex: Some(codex),
        };
        assert_eq!(fingerprint(&PiAuth::default()), None);
        // A Codex refresh changes the tokens, not the member.
        assert_eq!(
            fingerprint(&both("r", entry(&token("u1"), "x", Some("ws")))),
            fingerprint(&both("r", entry(&token("u1"), "y", Some("ws"))))
        );
        assert_ne!(
            fingerprint(&both("r", entry(&token("u1"), "x", Some("ws")))),
            fingerprint(&both("r", entry(&token("u2"), "x", Some("ws"))))
        );
        // Another Claude login.
        assert_ne!(
            fingerprint(&both("r", entry(&token("u1"), "x", Some("ws")))),
            fingerprint(&both("r2", entry(&token("u1"), "x", Some("ws"))))
        );
        // A login added or removed.
        let codex_only = PiAuth {
            anthropic: None,
            codex: Some(entry(&token("u1"), "x", Some("ws"))),
        };
        assert_ne!(
            fingerprint(&codex_only),
            fingerprint(&both("r", entry(&token("u1"), "x", Some("ws"))))
        );
    }

    #[test]
    fn each_logins_figures_name_their_vendor() {
        let figures = tag(
            UsageFigures {
                windows: vec![
                    window("five_hour", None),
                    window("weekly_model:opus", Some("Opus")),
                ],
                ..UsageFigures::default()
            },
            "claude",
            "Claude",
        );
        assert_eq!(figures.windows[0].id, "claude:five_hour");
        assert_eq!(figures.windows[0].label, "Claude · Session");
        assert_eq!(figures.windows[0].scope_label.as_deref(), Some("Claude"));
        assert_eq!(figures.windows[1].id, "claude:weekly_model:opus");
        assert_eq!(
            figures.windows[1].scope_label.as_deref(),
            Some("Claude · Opus")
        );
    }

    #[test]
    fn one_login_read_makes_a_success() {
        let ok = combine(
            Some(Ok(fetched(vec![window("claude:five_hour", None)], None))),
            Some(Err(Failure::failed("HTTP 500"))),
        )
        .unwrap();
        assert_eq!(ok.figures.windows.len(), 1);

        let both = combine(
            Some(Ok(fetched(vec![window("claude:five_hour", None)], None))),
            Some(Ok(fetched(
                vec![window("codex:five_hour", None)],
                Some("x@example.com"),
            ))),
        )
        .unwrap();
        let ids: Vec<&str> = both.figures.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["claude:five_hour", "codex:five_hour"]);
        assert_eq!(both.account_label.as_deref(), Some("x@example.com"));
    }

    #[test]
    fn failures_keep_the_most_specific_problem_and_the_claude_wait() {
        let limited = Failure {
            problem: UsageProblem::Failed {
                message: "rate limited".into(),
            },
            retry_after_secs: 120,
            claude_rate_limited: true,
        };
        let failure =
            combine(Some(Err(limited)), Some(Err(Failure::failed("HTTP 502")))).unwrap_err();
        assert_eq!(
            failure.problem,
            UsageProblem::Failed {
                message: "Claude: rate limited; Codex: HTTP 502".into()
            }
        );
        assert_eq!(failure.retry_after_secs, 120);
        assert!(failure.claude_rate_limited);

        // Told to wait while the other login answered: still a failure, so
        // the location's wait holds.
        let limited = Failure {
            problem: UsageProblem::Failed {
                message: "rate limited".into(),
            },
            retry_after_secs: 3600,
            claude_rate_limited: true,
        };
        let failure = combine(
            Some(Err(limited)),
            Some(Ok(fetched(vec![window("codex:five_hour", None)], None))),
        )
        .unwrap_err();
        assert!(failure.claude_rate_limited);
        assert_eq!(failure.retry_after_secs, 3600);

        let failure = combine(
            Some(Err(Failure::failed("HTTP 502"))),
            Some(Err(Failure::new(UsageProblem::Rejected { status: 401 }))),
        )
        .unwrap_err();
        assert_eq!(failure.problem, UsageProblem::Rejected { status: 401 });

        let failure = combine(None, Some(Err(Failure::failed("timeout")))).unwrap_err();
        assert_eq!(
            failure.problem,
            UsageProblem::Failed {
                message: "Codex: timeout".into()
            }
        );
    }

    #[tokio::test]
    async fn an_expired_login_is_not_sent() {
        let entry = PiOauth {
            access: "a".into(),
            refresh: None,
            expires_at: time(Some(&serde_json::json!(1_700_000_000_000_i64))),
            account_id: None,
        };
        let now = Utc::now();
        for result in [
            read_claude(&entry, now).await,
            read_codex(&entry, now).await,
        ] {
            assert!(matches!(
                result.unwrap_err().problem,
                UsageProblem::Expired {
                    refreshed_by: AgentType::Pi,
                    ..
                }
            ));
        }
    }

    #[tokio::test]
    async fn no_auth_file_is_not_signed_in() {
        let dir = tempfile::tempdir().unwrap();
        let location = PiLocation {
            agent_dir: dir.path().to_path_buf(),
        };
        assert!(!has_login(&location).await);
        let attempt = fetch(&location, Utc::now()).await;
        assert_eq!(attempt.fingerprint, None);
        assert_eq!(
            attempt.result.unwrap_err().problem,
            UsageProblem::NotSignedIn
        );
        std::fs::write(location.auth_file(), auth_fixture()).unwrap();
        assert!(has_login(&location).await);
    }
}
