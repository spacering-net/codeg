//! Gemini CLI's Code Assist quota: `loadCodeAssist` names the user's Code
//! Assist project, `retrieveUserQuota` reports each model's bucket for it
//! (orca `providers/gemini/gemini-usage-fetcher.ts` and
//! `gemini-oauth-sources.ts`; the CLI itself, 0.60.0, in
//! `core/src/code_assist/server.ts` and `config/config.ts`
//! `refreshUserQuota`), with the Google sign-in Gemini CLI stored in
//! `<GEMINI_CLI_HOME|~>/.gemini/oauth_creds.json`.
//!
//! The token is never refreshed here (orca refreshes it with the CLI's OAuth
//! client; codeg does not): it lasts an hour, and an expired one is reported
//! as such until Gemini CLI runs again and renews it.

use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use crate::models::agent::AgentType;
use crate::usage_limits::http;
use crate::usage_limits::model::{
    NotApplicable, UsageFigures, UsageProblem, UsageWindow, WindowKind,
};
use crate::usage_limits::ownership::EffectiveEnv;

use super::{clamp_percent, digest, number, report_id, time, Attempt, Failure, Fetched};

const LOAD_URL: &str = "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist";
const QUOTA_URL: &str = "https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota";
const HOSTS: &[&str] = &["cloudcode-pa.googleapis.com"];
/// The CLI's Code Assist endpoint unless `CODE_ASSIST_ENDPOINT` moves it
/// (`server.ts:73`, `getBaseUrl`).
const DEFAULT_ENDPOINT: &str = "https://cloudcode-pa.googleapis.com";
/// When set to `true` the CLI keeps its sign-in in encrypted storage instead
/// of `oauth_creds.json` (`mcp/token-storage/index.ts`, `oauth2.ts`).
const ENCRYPTED_STORAGE_ENV: &str = "GEMINI_FORCE_ENCRYPTED_FILE_STORAGE";
/// orca `API_TIMEOUT_MS`.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Where one Gemini CLI sign-in lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeminiLocation {
    /// `<GEMINI_CLI_HOME>/.gemini`, else `~/.gemini`.
    pub gemini_dir: PathBuf,
    /// The sign-in is in the CLI's encrypted storage, not in a file codeg
    /// reads.
    pub encrypted_storage: bool,
    /// The agent's own proxy, which the quota requests take as the CLI would
    /// (`network::agent_proxy`). `None`: the global one.
    pub proxy: Option<String>,
}

impl GeminiLocation {
    pub fn from_env(env: &EffectiveEnv) -> Option<Self> {
        Some(Self {
            gemini_dir: crate::acp::file_system_runtime::agent_home_dir(
                AgentType::Gemini,
                env.overrides(),
            )?,
            encrypted_storage: env.get(ENCRYPTED_STORAGE_ENV) == Some("true"),
            proxy: crate::network::agent_proxy::launch_proxy(env.overrides()).map(str::to_owned),
        })
    }

    pub fn report_id(&self) -> String {
        report_id("gemini", &self.gemini_dir.display().to_string())
    }

    pub fn credentials_path(&self) -> PathBuf {
        self.gemini_dir.join("oauth_creds.json")
    }

    /// The user settings, whose `security.auth.selectedType` is the auth
    /// method an ACP session uses — the caller reads it for
    /// [`not_subscription`].
    pub fn settings_path(&self) -> PathBuf {
        self.gemini_dir.join("settings.json")
    }

    /// `{"active": "<email>", "old": [...]}` the CLI keeps for display
    /// (`utils/userAccountManager.ts`).
    pub fn accounts_path(&self) -> PathBuf {
        self.gemini_dir.join("google_accounts.json")
    }
}

/// `security.auth.selectedType` of the user settings (JSON with comments,
/// read with the same lenient parser as OpenCode's config). `Err` when the
/// text cannot be read as settings.
fn selected_auth_type(settings: &str) -> Result<Option<String>, ()> {
    let value = crate::acp::opencode_config::parse(settings).map_err(|_| ())?;
    if !value.is_object() {
        return Err(());
    }
    Ok(value
        .pointer("/security/auth/selectedType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string))
}

/// Whether the sessions draw on something other than the Google sign-in.
/// `user_settings` is the text of [`GeminiLocation::settings_path`], `None`
/// when there is no such file.
///
/// An ACP session authenticates with the settings' `selectedType`, else the
/// gateway when `GOOGLE_GEMINI_BASE_URL` is set, else the Gemini API key
/// (`acp/acpSessionManager.ts:71-74`); only `oauth-personal` reads the
/// stored sign-in. Ahead of it, `GOOGLE_GENAI_USE_GCA` with
/// `GOOGLE_CLOUD_ACCESS_TOKEN` replaces the stored token (`oauth2.ts:155`),
/// and `CODE_ASSIST_ENDPOINT` moves the Code Assist traffic elsewhere.
pub fn not_subscription(env: &EffectiveEnv, user_settings: Option<&str>) -> Option<NotApplicable> {
    let api_key = |var: &str| {
        Some(NotApplicable::ApiKey {
            var: var.to_string(),
        })
    };
    // Plain JS truthiness: any non-empty value counts.
    if env.get("GOOGLE_GENAI_USE_GCA").is_some() && env.get("GOOGLE_CLOUD_ACCESS_TOKEN").is_some() {
        return api_key("GOOGLE_CLOUD_ACCESS_TOKEN");
    }
    if let Some(endpoint) = env.get("CODE_ASSIST_ENDPOINT") {
        if endpoint.trim().trim_end_matches('/').to_ascii_lowercase() != DEFAULT_ENDPOINT {
            return api_key("CODE_ASSIST_ENDPOINT");
        }
    }
    let selected = match user_settings.map(selected_auth_type) {
        Some(Ok(selected)) => selected,
        None => None,
        Some(Err(())) => return Some(NotApplicable::UnknownAuth),
    };
    match selected.as_deref() {
        Some("oauth-personal") => None,
        Some("gemini-api-key") => api_key("GEMINI_API_KEY"),
        Some("vertex-ai") => api_key("GOOGLE_GENAI_USE_VERTEXAI"),
        Some("gateway") => api_key("GOOGLE_GEMINI_BASE_URL"),
        // Compute ADC, Cloud Shell, or a method this CLI does not know.
        Some(_) => Some(NotApplicable::UnknownAuth),
        None if env.get("GOOGLE_GEMINI_BASE_URL").is_some() => api_key("GOOGLE_GEMINI_BASE_URL"),
        // No method on record: a session would ask for the API key.
        None => Some(NotApplicable::UnknownAuth),
    }
}

#[derive(Clone, PartialEq)]
pub struct GeminiCredentials {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub id_token: Option<String>,
}

// Hand-written so a token never reaches a log line or a panic message.
impl std::fmt::Debug for GeminiCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeminiCredentials")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// `oauth_creds.json` as google-auth-library writes it: `access_token`,
/// `refresh_token`, `expiry_date` in milliseconds, maybe `id_token` (orca
/// `GeminiCredentialsSchema`).
pub fn parse_credentials(raw: &str) -> Option<GeminiCredentials> {
    let value: Value = serde_json::from_str(raw.trim()).ok()?;
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    Some(GeminiCredentials {
        access_token: text("access_token")?,
        refresh_token: text("refresh_token"),
        expires_at: time(value.get("expiry_date")),
        id_token: text("id_token"),
    })
}

/// `sub` and `email` of the ID token. Read locally, never verified — they
/// only key and label the figures.
fn id_token_claims(token: &str) -> (Option<String>, Option<String>) {
    use base64::Engine;
    let Some(payload) = token.split('.').nth(1) else {
        return (None, None);
    };
    let Ok(bytes) =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('='))
    else {
        return (None, None);
    };
    let Ok(claims) = serde_json::from_slice::<Value>(&bytes) else {
        return (None, None);
    };
    let text = |key: &str| {
        claims
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    (text("sub"), text("email"))
}

/// The Google account the figures belong to — its subject survives the
/// CLI's hourly refreshes — else the refresh token, which a refresh keeps.
pub fn fingerprint_of(credentials: &GeminiCredentials) -> String {
    let subject = credentials
        .id_token
        .as_deref()
        .and_then(|token| id_token_claims(token).0);
    match subject {
        Some(subject) => digest(&["gemini-account", &subject]),
        None => digest(&[
            "gemini-token",
            credentials
                .refresh_token
                .as_deref()
                .unwrap_or(&credentials.access_token),
        ]),
    }
}

/// The active account of `google_accounts.json`.
pub fn parse_active_account(raw: &str) -> Option<String> {
    let value: Value = serde_json::from_str(raw).ok()?;
    value
        .get("active")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

async fn read_credentials(location: &GeminiLocation) -> Option<GeminiCredentials> {
    if location.encrypted_storage {
        return None;
    }
    let raw = tokio::fs::read_to_string(location.credentials_path())
        .await
        .ok()?;
    parse_credentials(&raw)
}

async fn account_label(
    location: &GeminiLocation,
    credentials: &GeminiCredentials,
) -> Option<String> {
    if let Some(email) = credentials
        .id_token
        .as_deref()
        .and_then(|token| id_token_claims(token).1)
    {
        return Some(email);
    }
    let raw = tokio::fs::read_to_string(location.accounts_path())
        .await
        .ok()?;
    parse_active_account(&raw)
}

/// The fingerprint of the sign-in at `location` now.
pub async fn current_fingerprint(location: &GeminiLocation) -> Option<String> {
    read_credentials(location)
        .await
        .map(|credentials| fingerprint_of(&credentials))
}

pub async fn fetch(location: &GeminiLocation, now: DateTime<Utc>) -> Attempt {
    let attempt = read_once(location, now).await;
    // Signed in to another account while the requests were out: what came
    // back is the old sign-in's.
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

async fn read_once(location: &GeminiLocation, now: DateTime<Utc>) -> Attempt {
    if location.encrypted_storage {
        return Attempt {
            fingerprint: None,
            result: Err(Failure::failed(format!(
                "Gemini CLI keeps its sign-in in encrypted storage ({ENCRYPTED_STORAGE_ENV}), which codeg does not read"
            ))),
        };
    }
    let Some(credentials) = read_credentials(location).await else {
        return Attempt {
            fingerprint: None,
            result: Err(Failure::new(UsageProblem::NotSignedIn)),
        };
    };
    let fingerprint = Some(fingerprint_of(&credentials));
    if credentials.expires_at.is_some_and(|at| at <= now) {
        return Attempt {
            fingerprint,
            result: Err(Failure::new(UsageProblem::Expired {
                expires_at: credentials.expires_at,
                refreshed_by: AgentType::Gemini,
            })),
        };
    }
    let token = credentials.access_token.as_str();
    Attempt {
        fingerprint,
        result: read_quota(location, &credentials, now)
            .await
            .map_err(|failure| failure.redacted(token)),
    }
}

async fn read_quota(
    location: &GeminiLocation,
    credentials: &GeminiCredentials,
    now: DateTime<Utc>,
) -> Result<Fetched, Failure> {
    let token = credentials.access_token.as_str();
    let proxy = location.proxy.as_deref();
    let load = post(proxy, LOAD_URL, load_request(), token, now).await?;
    let project = project_of(&load).ok_or_else(|| {
        Failure::failed("Gemini reported no Code Assist project for this account")
    })?;
    let quota = post(proxy, QUOTA_URL, json!({ "project": project }), token, now).await?;
    let figures = parse_quota(&quota);
    if figures.is_empty() {
        return Err(Failure::failed("Gemini reported no quota"));
    }
    Ok(Fetched {
        figures,
        account_label: account_label(location, credentials).await,
        plan_label: tier_label(&load),
    })
}

/// The body orca sends (`gemini-oauth-sources.ts:156`).
fn load_request() -> Value {
    json!({ "metadata": { "ideType": "GEMINI_CLI", "pluginType": "GEMINI" } })
}

async fn post(
    proxy: Option<&str>,
    url: &str,
    body: Value,
    token: &str,
    now: DateTime<Utc>,
) -> Result<Value, Failure> {
    let headers = [
        ("Authorization", format!("Bearer {token}")),
        ("Content-Type", "application/json".to_string()),
    ];
    let answer = http::send_via(
        proxy,
        reqwest::Method::POST,
        url,
        HOSTS,
        &headers,
        Some(body.to_string()),
        token,
        REQUEST_TIMEOUT,
    )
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
    if answer.body.trim_start().starts_with('<') {
        return Err(Failure::failed("the quota endpoint answered HTML"));
    }
    serde_json::from_str(&answer.body)
        .map_err(|_| Failure::failed("the quota endpoint did not answer JSON"))
}

/// `cloudaicompanionProject` of a `loadCodeAssist` answer (orca
/// `loadProjectId`).
pub fn project_of(load: &Value) -> Option<String> {
    load.get("cloudaicompanionProject")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// The tier's name, paid tier first, as the CLI reads it (`setup.ts`
/// `userTierName: paidTier?.name ?? currentTier.name`).
pub fn tier_label(load: &Value) -> Option<String> {
    ["paidTier", "currentTier"].into_iter().find_map(|key| {
        load.get(key)?
            .get("name")?
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    })
}

/// One window per model from a `retrieveUserQuota` answer (`buckets[]` of
/// `{modelId, remainingFraction, resetTime}`; orca `parseQuotaResponse`
/// also takes a bare array). A bucket without a model or a fraction is
/// skipped, as the CLI skips it; a model reported twice keeps its most used
/// bucket.
pub fn parse_quota(body: &Value) -> UsageFigures {
    let buckets = match body {
        Value::Array(items) => items.as_slice(),
        _ => body
            .get("buckets")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]),
    };
    let mut windows: Vec<UsageWindow> = Vec::new();
    for bucket in buckets {
        let Some(model) = bucket
            .get("modelId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
        else {
            continue;
        };
        let Some(left) = number(bucket.get("remainingFraction")) else {
            continue;
        };
        let window = UsageWindow {
            id: format!("gemini:{model}"),
            kind: WindowKind::Other,
            label: format!("Quota · {model}"),
            scope_label: Some(model.to_string()),
            used_percent: clamp_percent((1.0 - left) * 100.0),
            resets_at: time(bucket.get("resetTime")),
            duration_mins: None,
            model_scope: vec![model.to_string()],
        };
        match windows.iter_mut().find(|known| known.id == window.id) {
            Some(known) if window.used_percent > known.used_percent => *known = window,
            Some(_) => {}
            None => windows.push(window),
        }
    }
    UsageFigures {
        windows,
        balances: Vec::new(),
        reset_credits: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, HashMap};

    fn env(overrides: &[(&str, &str)], parent: &[(&str, &str)]) -> EffectiveEnv {
        EffectiveEnv::with_parent(
            overrides
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>(),
            parent
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<HashMap<_, _>>(),
        )
    }

    fn api_key(var: &str) -> Option<NotApplicable> {
        Some(NotApplicable::ApiKey {
            var: var.to_string(),
        })
    }

    fn jwt(claims: Value) -> String {
        use base64::Engine;
        let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
        format!("e30.{body}.sig")
    }

    const GOOGLE: &str = r#"{"security":{"auth":{"selectedType":"oauth-personal"}}}"#;

    #[test]
    fn only_a_google_sign_in_on_the_default_endpoint_is_the_subscription() {
        let none = env(&[], &[]);
        assert_eq!(not_subscription(&none, Some(GOOGLE)), None);
        // Comments and trailing commas, as the CLI writes them.
        assert_eq!(
            not_subscription(
                &none,
                Some("{\n  // auth\n  \"security\": {\"auth\": {\"selectedType\": \"oauth-personal\",},},\n}")
            ),
            None
        );
        for (method, var) in [
            ("gemini-api-key", "GEMINI_API_KEY"),
            ("vertex-ai", "GOOGLE_GENAI_USE_VERTEXAI"),
            ("gateway", "GOOGLE_GEMINI_BASE_URL"),
        ] {
            let settings = format!(r#"{{"security":{{"auth":{{"selectedType":"{method}"}}}}}}"#);
            assert_eq!(
                not_subscription(&none, Some(&settings)),
                api_key(var),
                "{method}"
            );
        }
        assert_eq!(
            not_subscription(
                &none,
                Some(r#"{"security":{"auth":{"selectedType":"compute-default-credentials"}}}"#)
            ),
            Some(NotApplicable::UnknownAuth)
        );
        // No method on record, or settings that cannot be read.
        assert_eq!(
            not_subscription(&none, None),
            Some(NotApplicable::UnknownAuth)
        );
        assert_eq!(
            not_subscription(&none, Some("{}")),
            Some(NotApplicable::UnknownAuth)
        );
        assert_eq!(
            not_subscription(&none, Some("{not json")),
            Some(NotApplicable::UnknownAuth)
        );
        assert_eq!(
            not_subscription(&env(&[], &[("GOOGLE_GEMINI_BASE_URL", "https://gw")]), None),
            api_key("GOOGLE_GEMINI_BASE_URL")
        );
        // A key in the env does not override a Google method on record.
        assert_eq!(
            not_subscription(&env(&[("GEMINI_API_KEY", "k")], &[]), Some(GOOGLE)),
            None
        );
        // A token override and a moved Code Assist endpoint win over it.
        assert_eq!(
            not_subscription(
                &env(
                    &[
                        ("GOOGLE_GENAI_USE_GCA", "true"),
                        ("GOOGLE_CLOUD_ACCESS_TOKEN", "t")
                    ],
                    &[]
                ),
                Some(GOOGLE)
            ),
            api_key("GOOGLE_CLOUD_ACCESS_TOKEN")
        );
        assert_eq!(
            not_subscription(
                &env(&[], &[("CODE_ASSIST_ENDPOINT", "https://proxy.example")]),
                Some(GOOGLE)
            ),
            api_key("CODE_ASSIST_ENDPOINT")
        );
        assert_eq!(
            not_subscription(
                &env(
                    &[(
                        "CODE_ASSIST_ENDPOINT",
                        "https://cloudcode-pa.googleapis.com/"
                    )],
                    &[]
                ),
                Some(GOOGLE)
            ),
            None
        );
    }

    #[test]
    fn credentials_parse_and_the_account_outlives_a_refresh() {
        // Shape of orca gemini-oauth-sources.test.ts 6-12.
        let id_token = jwt(json!({"sub": "1234", "email": "a@example.com"}));
        let raw = |access: &str| {
            json!({
                "access_token": access,
                "refresh_token": "a-refresh",
                "expiry_date": 1_800_000_000_000u64,
                "id_token": id_token,
                "token_type": "Bearer"
            })
            .to_string()
        };
        let one = parse_credentials(&raw("a-access")).unwrap();
        let two = parse_credentials(&raw("a-new")).unwrap();
        assert_eq!(one.expires_at.unwrap().timestamp(), 1_800_000_000);
        assert_eq!(fingerprint_of(&one), fingerprint_of(&two));
        assert_eq!(
            id_token_claims(one.id_token.as_deref().unwrap())
                .1
                .as_deref(),
            Some("a@example.com")
        );
        // Without an ID token the refresh token keys it.
        let bare = |refresh: &str| GeminiCredentials {
            access_token: "x".into(),
            refresh_token: Some(refresh.into()),
            expires_at: None,
            id_token: None,
        };
        assert_eq!(fingerprint_of(&bare("r1")), fingerprint_of(&bare("r1")));
        assert_ne!(fingerprint_of(&bare("r1")), fingerprint_of(&bare("r2")));
        assert!(parse_credentials(r#"{"refresh_token":"r"}"#).is_none());
        assert!(parse_credentials("nope").is_none());
        assert_eq!(
            parse_active_account(r#"{"active":"a@example.com","old":[]}"#).as_deref(),
            Some("a@example.com")
        );
        assert_eq!(parse_active_account(r#"{"active":null,"old":[]}"#), None);
    }

    #[test]
    fn the_load_answer_names_the_project_and_the_tier() {
        // gemini-cli code_assist/server.test.ts 555-563.
        let load: Value =
            serde_json::from_str(include_str!("fixtures/gemini_load_code_assist.json")).unwrap();
        assert_eq!(project_of(&load).as_deref(), Some("projects/test"));
        assert_eq!(tier_label(&load).as_deref(), Some("Free"));
        let paid = json!({"currentTier": {"name": "Free"}, "paidTier": {"name": "Pro"}});
        assert_eq!(tier_label(&paid).as_deref(), Some("Pro"));
        assert_eq!(project_of(&json!({"cloudaicompanionProject": null})), None);
        assert_eq!(project_of(&json!({"cloudaicompanionProject": " "})), None);
        assert_eq!(
            load_request(),
            json!({"metadata": {"ideType": "GEMINI_CLI", "pluginType": "GEMINI"}})
        );
    }

    #[test]
    fn buckets_become_one_window_per_model() {
        // Buckets of gemini-cli config.test.ts 3161-3240 with reset times;
        // field shape of orca `QuotaBucketSchema`.
        let body: Value = serde_json::from_str(include_str!("fixtures/gemini_quota.json")).unwrap();
        let figures = parse_quota(&body);
        let ids: Vec<&str> = figures.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "gemini:gemini-2.5-pro",
                "gemini:gemini-2.5-flash",
                "gemini:gemini-3-pro-preview"
            ]
        );
        let pro = &figures.windows[0];
        assert!((pro.used_percent - 80.0).abs() < 1e-9);
        assert_eq!(pro.model_scope, vec!["gemini-2.5-pro".to_string()]);
        assert_eq!(pro.kind, WindowKind::Other);
        assert_eq!(
            pro.resets_at,
            Some(
                DateTime::parse_from_rfc3339("2026-12-08T00:00:00Z")
                    .unwrap()
                    .with_timezone(&Utc)
            )
        );
        let preview = &figures.windows[2];
        assert_eq!(preview.used_percent, 0.0);
        assert_eq!(preview.resets_at, None);
        // A bare array, and a model reported twice keeps the fuller bucket.
        let twice = parse_quota(&json!([
            {"modelId": "m", "remainingFraction": 0.9},
            {"modelId": "m", "remainingFraction": 0.4},
            {"modelId": "m", "remainingFraction": 0.7}
        ]));
        assert_eq!(twice.windows.len(), 1);
        assert!((twice.windows[0].used_percent - 60.0).abs() < 1e-9);
        assert!(parse_quota(&json!({})).is_empty());
        assert!(parse_quota(&json!({"buckets": []})).is_empty());
    }
}
