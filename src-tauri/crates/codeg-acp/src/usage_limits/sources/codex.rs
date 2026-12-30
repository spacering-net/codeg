//! Codex's limits: one request to the ChatGPT backend's `wham/usage`, which is
//! where Codex has them from, with the token in `auth.json` while that lasts.
//!
//! Without such a token (a login in the keyring, one that ran out), with a proxy
//! of the account's own, or where the request brings neither figures nor a
//! wait, Codex's own app-server is asked — `account/read`, then
//! `account/rateLimits/read`. It is run from the codex the account's sessions
//! use, started as they are (its home, env and provider arguments), and reads
//! (and itself refreshes) its login wherever it keeps it. That takes several
//! times as long: the program starts, and asks for the account's workspaces
//! before the limits.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use codeg_protocol::agent::AgentInstanceId;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::time::Instant;

use crate::acp::native_cli;
use crate::models::agent::AgentType;
use crate::usage_limits::http;
use crate::usage_limits::model::{
    BalanceUnit, UsageBalance, UsageFigures, UsageProblem, UsageWindow, WindowKind,
};
use crate::usage_limits::ownership::EffectiveEnv;

use super::{
    clamp_percent, digest, jwt_claims, number, report_id, time, title_case, Attempt, Failure,
    Fetched,
};

const RPC_TIMEOUT: Duration = Duration::from_secs(10);
const WHAM_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const WHAM_HOSTS: &[&str] = &["chatgpt.com"];
/// The app-server may still be asked after it.
const WHAM_TIMEOUT: Duration = Duration::from_secs(10);
/// The least a `wham` 429 waits.
const WHAM_MIN_WAIT_SECS: u64 = 60;
const SESSION_MINS: f64 = 300.0;
const WEEK_MINS: f64 = 10_080.0;
const MONTH_MINS: f64 = 43_200.0;
/// Older Codex window lengths drift by a minute.
const DURATION_TOLERANCE_MINS: f64 = 1.0;

/// One `CODEX_HOME`, and how to start the codex that reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexLocation {
    /// The account whose `codex` is started.
    pub instance: AgentInstanceId,
    pub home: PathBuf,
    /// The account's env overrides, for the app-server it starts.
    pub overrides: BTreeMap<String, String>,
    /// The arguments the account adds: a shadow home keeps its login in a
    /// file and picks its provider with them.
    pub args: Vec<String>,
}

impl CodexLocation {
    /// The default account's location under `env`.
    pub fn from_env(env: &EffectiveEnv) -> Option<Self> {
        Some(Self {
            instance: AgentInstanceId::default_for(AgentType::Codex),
            home: crate::acp::file_system_runtime::agent_home_dir(
                AgentType::Codex,
                env.overrides(),
            )?,
            overrides: env.overrides().clone(),
            args: Vec::new(),
        })
    }

    /// Read by `instance`'s codex, started with `args`.
    pub fn launched_as(self, instance: &AgentInstanceId, args: &[String]) -> Self {
        Self {
            instance: instance.clone(),
            args: args.to_vec(),
            ..self
        }
    }

    pub fn report_id(&self) -> String {
        report_id("codex", &self.home.display().to_string())
    }

    /// Its env names a proxy, which a request of Codeg's own would go past.
    fn has_own_proxy(&self) -> bool {
        self.overrides.keys().any(|key| {
            key.eq_ignore_ascii_case("HTTPS_PROXY") || key.eq_ignore_ascii_case("ALL_PROXY")
        })
    }

    /// Codex keeps its login out of `auth.json`, whatever such a file is left:
    /// by an argument, else by its `config.toml`.
    async fn keeps_no_auth_file(&self) -> bool {
        const STORE: &str = "cli_auth_credentials_store";
        let argued = self.args.iter().rfind(|arg| {
            arg.strip_prefix(STORE)
                .is_some_and(|value| value.starts_with('='))
        });
        let config = match argued {
            Some(argued) => argued.clone(),
            None => tokio::fs::read_to_string(self.home.join("config.toml"))
                .await
                .unwrap_or_default(),
        };
        let store = config
            .parse::<toml::Table>()
            .ok()
            .and_then(|config| Some(config.get(STORE)?.as_str()?.to_owned()));
        matches!(store.as_deref(), Some("keyring" | "ephemeral"))
    }
}

/// `auth.json`, when the login is kept in a file.
#[derive(Debug, Clone, PartialEq)]
pub struct AuthFile {
    pub access_token: Option<String>,
    pub account_id: Option<String>,
    /// The person within the workspace, from the ID token's claims.
    user_id: Option<String>,
    /// Codex runs on the ChatGPT login in it, not on a key beside that.
    is_chatgpt: bool,
    raw_digest: String,
}

/// The ChatGPT user an ID token names: `chatgpt_user_id` in OpenAI's auth
/// claim, else `sub`, else the e-mail. Read locally, never verified — it only
/// keys cached figures.
pub(crate) fn id_token_user(token: &str) -> Option<String> {
    let claims = jwt_claims(token)?;
    let text = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    text(claims.pointer("/https:~1~1api.openai.com~1auth/chatgpt_user_id"))
        .or_else(|| text(claims.get("sub")))
        .or_else(|| text(claims.get("email")))
}

impl AuthFile {
    pub fn parse(raw: &str) -> Self {
        let value: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
        let token = |key: &str| {
            value
                .get("tokens")
                .and_then(|tokens| tokens.get(key))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        Self {
            access_token: token("access_token"),
            account_id: token("account_id"),
            user_id: token("id_token").as_deref().and_then(id_token_user),
            is_chatgpt: match value.get("auth_mode").and_then(Value::as_str) {
                Some(mode) => mode == "chatgpt",
                None => value.get("OPENAI_API_KEY").is_none_or(Value::is_null),
            },
            raw_digest: digest(&["codex-auth", raw]),
        }
    }

    /// The workspace and the member of it the figures belong to — stable
    /// across codex's own token refreshes — else the file's content. Two
    /// members of one workspace have the same account id.
    pub fn fingerprint(&self) -> String {
        match (&self.account_id, &self.user_id) {
            (Some(account), Some(user)) => digest(&["codex-account", account, user]),
            _ => self.raw_digest.clone(),
        }
    }

    /// The token to ask the backend with, unless it ran out: only Codex renews
    /// it.
    fn live_token(&self, now: DateTime<Utc>) -> Option<&str> {
        let token = self.access_token.as_deref().filter(|_| self.is_chatgpt)?;
        let ends = jwt_claims(token)
            .and_then(|claims| number(claims.get("exp")))
            .and_then(super::epoch);
        ends.is_none_or(|at| at > now).then_some(token)
    }
}

/// The login a session on `location` starts with, as [`fetch`] names it: the
/// auth file's [`AuthFile::fingerprint`], or `None` for a login kept in the
/// keyring, which ties no figures to it.
pub async fn current_fingerprint(location: &CodexLocation) -> Option<String> {
    read_auth_file(location)
        .await
        .map(|auth| auth.fingerprint())
}

async fn read_auth_file(location: &CodexLocation) -> Option<AuthFile> {
    if location.keeps_no_auth_file().await {
        return None;
    }
    let raw = tokio::fs::read_to_string(location.home.join("auth.json"))
        .await
        .ok()?;
    Some(AuthFile::parse(&raw))
}

pub async fn fetch(location: &CodexLocation, now: DateTime<Utc>) -> Attempt {
    let program = native_cli::program_of(&location.instance);
    let ask = |token: String, account_id: Option<String>| async move {
        wham(&token, account_id.as_deref(), now).await
    };
    fetch_with(ask, program, location, now).await
}

/// [`fetch`] with `ask` for the request (its token and account id), and the
/// codex `program` finds; that is looked for only when it is needed.
async fn fetch_with<F, Fut>(
    ask: F,
    program: impl Future<Output = Option<PathBuf>>,
    location: &CodexLocation,
    now: DateTime<Utc>,
) -> Attempt
where
    F: FnOnce(String, Option<String>) -> Fut,
    Fut: Future<Output = Result<Fetched, Failure>>,
{
    let auth = read_auth_file(location).await;
    let attempt = Attempt {
        // In the keyring the login cannot be seen, so nothing ties old figures
        // to it: `None` keeps none on a failure (plan §5.3).
        fingerprint: auth.as_ref().map(AuthFile::fingerprint),
        result: read_once(ask, program, location, auth.as_ref(), now).await,
    };
    if attempt.fingerprint.is_none() {
        return attempt;
    }
    attempt.unless_signed_in_anew(current_fingerprint(location).await)
}

async fn read_once<F, Fut>(
    ask: F,
    program: impl Future<Output = Option<PathBuf>>,
    location: &CodexLocation,
    auth: Option<&AuthFile>,
    now: DateTime<Utc>,
) -> Result<Fetched, Failure>
where
    F: FnOnce(String, Option<String>) -> Fut,
    Fut: Future<Output = Result<Fetched, Failure>>,
{
    let login = auth
        .filter(|_| !location.has_own_proxy())
        .and_then(|auth| Some((auth.live_token(now)?, auth.account_id.clone())));
    let mut first = None;
    if let Some((token, account_id)) = login {
        let answer = ask(token.to_owned(), account_id).await;
        // A wait holds for the account, whoever asks. Otherwise Codex may do
        // better: it renews its login.
        let is_final = match &answer {
            Ok(fetched) => !fetched.figures.is_empty(),
            Err(failure) => failure.retry_after_secs > 0,
        };
        if is_final {
            return answer;
        }
        first = Some(answer);
    }
    match app_server(program.await.as_deref(), location).await {
        Ok(fetched) => Ok(fetched),
        Err(RpcOutcome::Answered(failure)) => Err(failure),
        Err(RpcOutcome::NotAsked(reason)) => first.unwrap_or_else(|| Err(Failure::failed(reason))),
    }
}

/// How an app-server read ended without figures.
enum RpcOutcome {
    /// The rate-limit request never went out.
    NotAsked(String),
    /// Codex answered (or the request went out): this is the result.
    Answered(Failure),
}

struct Rpc {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    stderr: Arc<Mutex<String>>,
    deadline: Instant,
}

impl Rpc {
    async fn send(&mut self, message: &Value) -> Result<(), String> {
        let mut line = message.to_string();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|error| format!("codex app-server closed its input: {error}"))?;
        self.stdin.flush().await.map_err(|error| error.to_string())
    }

    /// The answer to request `id`; other lines (notifications) are skipped.
    async fn answer(&mut self, id: u64) -> Result<Value, String> {
        loop {
            let left = self.deadline.saturating_duration_since(Instant::now());
            let line = match tokio::time::timeout(left, self.lines.next_line()).await {
                Err(_) => return Err("codex app-server did not answer in time".into()),
                Ok(Err(error)) => return Err(error.to_string()),
                Ok(Ok(None)) => return Err(self.exited()),
                Ok(Ok(Some(line))) => line,
            };
            let Ok(message) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if message.get("id").and_then(Value::as_u64) == Some(id)
                && (message.get("result").is_some() || message.get("error").is_some())
            {
                return Ok(message);
            }
        }
    }

    fn exited(&self) -> String {
        let stderr = self.stderr.lock().map(|s| s.clone()).unwrap_or_default();
        let detail = http::redact_token_like(stderr.trim());
        let detail: String = detail.lines().rev().take(3).collect::<Vec<_>>().join(" / ");
        if detail.is_empty() {
            "codex app-server exited".into()
        } else {
            format!("codex app-server exited: {detail}")
        }
    }
}

fn rpc_error(message: &Value) -> Option<String> {
    let error = message.get("error")?;
    Some(
        error
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| error.to_string()),
    )
}

async fn spawn(program: Option<&Path>, location: &CodexLocation) -> Result<Rpc, String> {
    let program = program.ok_or("Codex is not installed")?;
    let mut command = crate::process::tokio_command(program);
    command.arg("app-server").args(&location.args);
    for (key, value) in &location.overrides {
        if value.is_empty() {
            command.env_remove(key);
        } else {
            command.env(key, value);
        }
    }
    crate::appimage_env::restore_tokio(&mut command);
    let cwd = if location.home.is_dir() {
        location.home.clone()
    } else {
        std::env::temp_dir()
    };
    command
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|error| format!("could not start codex app-server: {error}"))?;
    let stdin = child.stdin.take().ok_or("codex app-server has no input")?;
    let stdout = child
        .stdout
        .take()
        .ok_or("codex app-server has no output")?;
    let stderr = Arc::new(Mutex::new(String::new()));
    if let Some(mut pipe) = child.stderr.take() {
        let sink = Arc::clone(&stderr);
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            while let Ok(read) = pipe.read(&mut buf).await {
                if read == 0 {
                    break;
                }
                if let Ok(mut text) = sink.lock() {
                    if text.len() < 16 * 1024 {
                        text.push_str(&String::from_utf8_lossy(&buf[..read]));
                    }
                }
            }
        });
    }
    Ok(Rpc {
        child,
        stdin,
        lines: BufReader::new(stdout).lines(),
        stderr,
        deadline: Instant::now() + RPC_TIMEOUT,
    })
}

async fn app_server(
    program: Option<&Path>,
    location: &CodexLocation,
) -> Result<Fetched, RpcOutcome> {
    let mut rpc = spawn(program, location).await.map_err(RpcOutcome::NotAsked)?;
    let outcome = converse(&mut rpc).await;
    let _ = rpc.child.kill().await;
    outcome
}

async fn converse(rpc: &mut Rpc) -> Result<Fetched, RpcOutcome> {
    rpc.send(&json!({
        "id": 1,
        "method": "initialize",
        "params": {
            "clientInfo": { "name": "codeg", "title": "Codeg", "version": env!("CARGO_PKG_VERSION") },
            "capabilities": null,
        },
    }))
    .await
    .map_err(RpcOutcome::NotAsked)?;
    let initialized = rpc.answer(1).await.map_err(RpcOutcome::NotAsked)?;
    if let Some(error) = rpc_error(&initialized) {
        return Err(RpcOutcome::NotAsked(error));
    }
    rpc.send(&json!({ "method": "initialized" }))
        .await
        .map_err(RpcOutcome::NotAsked)?;
    rpc.send(&json!({ "id": 2, "method": "account/read", "params": { "refreshToken": false } }))
        .await
        .map_err(RpcOutcome::NotAsked)?;
    let account = rpc.answer(2).await.map_err(RpcOutcome::NotAsked)?;
    if let Some(error) = rpc_error(&account) {
        return Err(RpcOutcome::NotAsked(error));
    }
    let account = account.get("result").cloned().unwrap_or(Value::Null);
    let (account_label, account_plan) = match account.get("account") {
        None | Some(Value::Null) => {
            return Err(RpcOutcome::Answered(Failure::new(
                UsageProblem::NotSignedIn,
            )))
        }
        Some(info) if info.get("type").and_then(Value::as_str) == Some("apiKey") => {
            return Err(RpcOutcome::Answered(Failure::new(
                UsageProblem::NoSubscription { message: None },
            )))
        }
        Some(info) => (
            info.get("email")
                .and_then(Value::as_str)
                .map(str::to_string),
            info.get("planType")
                .and_then(Value::as_str)
                .and_then(title_case),
        ),
    };
    // From here on the request is out: whatever happens is the answer.
    rpc.send(&json!({ "id": 3, "method": "account/rateLimits/read", "params": null }))
        .await
        .map_err(|error| RpcOutcome::Answered(Failure::failed(error)))?;
    let limits = rpc
        .answer(3)
        .await
        .map_err(|error| RpcOutcome::Answered(Failure::failed(error)))?;
    if let Some(error) = rpc_error(&limits) {
        return Err(RpcOutcome::Answered(Failure::failed(
            http::redact_token_like(&error),
        )));
    }
    let result = limits.get("result").cloned().unwrap_or(Value::Null);
    let plan = main_snapshot(&result)
        .and_then(|snapshot| snapshot.get("planType"))
        .and_then(Value::as_str)
        .and_then(title_case)
        .or(account_plan);
    Ok(Fetched {
        figures: parse_rate_limits(&result),
        account_label,
        plan_label: plan,
    })
}

/// The account-wide snapshot: `rateLimitsByLimitId.codex`, else `rateLimits`
/// when it is not a model's own bucket (older CLIs send no id).
fn main_snapshot(result: &Value) -> Option<&Value> {
    if let Some(codex) = result
        .get("rateLimitsByLimitId")
        .and_then(|by_id| by_id.get("codex"))
        .filter(|v| v.is_object())
    {
        return Some(codex);
    }
    let snapshot = result.get("rateLimits").filter(|v| v.is_object())?;
    match snapshot.get("limitId").and_then(Value::as_str) {
        None | Some("") | Some("codex") => Some(snapshot),
        Some(_) => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Period {
    Session,
    Weekly,
    Monthly,
    Other(f64),
}

fn classify(mins: f64) -> Period {
    let near = |target: f64| (mins - target).abs() <= DURATION_TOLERANCE_MINS;
    if near(SESSION_MINS) {
        Period::Session
    } else if near(WEEK_MINS) {
        Period::Weekly
    } else if near(MONTH_MINS) {
        Period::Monthly
    } else {
        Period::Other(mins)
    }
}

/// `primary` / `secondary` are positions, not periods: the length says which
/// window each is. Without one, paid plans have a five-hour primary and a
/// weekly secondary, and Free / Go a monthly primary.
fn window_from_slot(
    slot: &str,
    used: f64,
    duration_mins: Option<f64>,
    resets_at: Option<DateTime<Utc>>,
    plan: Option<&str>,
) -> UsageWindow {
    let monthly_plan = matches!(plan, Some("free") | Some("go"));
    let mins = duration_mins.unwrap_or(match slot {
        "primary" if monthly_plan => MONTH_MINS,
        "primary" => SESSION_MINS,
        _ => WEEK_MINS,
    });
    let (id, kind, label) = match classify(mins) {
        Period::Session => ("five_hour".to_string(), WindowKind::Session, "Session"),
        Period::Weekly => ("weekly".to_string(), WindowKind::Weekly, "Weekly"),
        Period::Monthly => ("monthly".to_string(), WindowKind::Monthly, "Monthly"),
        Period::Other(_) => (slot.to_string(), WindowKind::Other, "Limit"),
    };
    UsageWindow {
        id,
        kind,
        label: label.to_string(),
        scope_label: None,
        used_percent: clamp_percent(used),
        resets_at,
        duration_mins: Some(mins.round() as u32),
        model_scope: Vec::new(),
    }
}

fn push_unique(windows: &mut Vec<UsageWindow>, mut window: UsageWindow, slot: &str) {
    if windows.iter().any(|known| known.id == window.id) {
        window.id = slot.to_string();
    }
    windows.push(window);
}

/// The figures in an `account/rateLimits/read` result.
pub fn parse_rate_limits(result: &Value) -> UsageFigures {
    let mut windows = Vec::new();
    let mut balances = Vec::new();
    if let Some(snapshot) = main_snapshot(result) {
        let plan = snapshot.get("planType").and_then(Value::as_str);
        for slot in ["primary", "secondary"] {
            let Some(window) = snapshot.get(slot).filter(|v| v.is_object()) else {
                continue;
            };
            let Some(used) = number(window.get("usedPercent")) else {
                continue;
            };
            let window = window_from_slot(
                slot,
                used,
                number(window.get("windowDurationMins")),
                number(window.get("resetsAt")).and_then(super::epoch),
                plan,
            );
            push_unique(&mut windows, window, slot);
        }
        if let Some(limit) = snapshot.get("individualLimit").filter(|v| v.is_object()) {
            if let Some(remaining) = number(limit.get("remainingPercent")) {
                windows.push(spend_window(
                    100.0 - remaining,
                    number(limit.get("resetsAt")).and_then(super::epoch),
                ));
            }
        }
        if let Some(credits) = snapshot.get("credits").filter(|v| v.is_object()) {
            let unlimited = credits.get("unlimited").and_then(Value::as_bool) == Some(true);
            if let (false, Some(balance)) = (unlimited, number(credits.get("balance"))) {
                let mut entry = UsageBalance::new("credits", "Credits", BalanceUnit::Credits);
                entry.remaining = Some(balance);
                balances.push(entry);
            }
        }
    }
    let reset_credits = result
        .get("rateLimitResetCredits")
        .and_then(|credits| number(credits.get("availableCount")))
        .map(|count| count.max(0.0) as u32);
    UsageFigures {
        windows,
        balances,
        reset_credits,
    }
}

fn spend_window(used: f64, resets_at: Option<DateTime<Utc>>) -> UsageWindow {
    UsageWindow {
        id: "monthly_spend".into(),
        kind: WindowKind::Monthly,
        label: "Monthly spend".into(),
        scope_label: None,
        used_percent: clamp_percent(used),
        resets_at,
        duration_mins: None,
        model_scope: Vec::new(),
    }
}

/// The figures in a `wham/usage` answer, with its plan and e-mail.
pub fn parse_wham(body: &Value) -> (UsageFigures, Option<String>, Option<String>) {
    let plan_id = body.get("plan_type").and_then(Value::as_str);
    let mut windows = Vec::new();
    if let Some(limits) = body.get("rate_limit").filter(|v| v.is_object()) {
        for (field, slot) in [
            ("primary_window", "primary"),
            ("secondary_window", "secondary"),
        ] {
            let Some(window) = limits.get(field).filter(|v| v.is_object()) else {
                continue;
            };
            let Some(used) = number(window.get("used_percent")) else {
                continue;
            };
            let window = window_from_slot(
                slot,
                used,
                number(window.get("limit_window_seconds")).map(|secs| secs / 60.0),
                number(window.get("reset_at")).and_then(super::epoch),
                plan_id,
            );
            push_unique(&mut windows, window, slot);
        }
    }
    if let Some(limit) = body
        .get("spend_control")
        .and_then(|spend| spend.get("individual_limit"))
        .filter(|v| v.is_object())
    {
        let used = number(limit.get("used_percent"))
            .or_else(|| number(limit.get("remaining_percent")).map(|left| 100.0 - left));
        if let Some(used) = used {
            windows.push(spend_window(used, time(limit.get("reset_at"))));
        }
    }
    let mut balances = Vec::new();
    if let Some(credits) = body.get("credits").filter(|v| v.is_object()) {
        let unlimited = credits.get("unlimited").and_then(Value::as_bool) == Some(true);
        if let (false, Some(balance)) = (unlimited, number(credits.get("balance"))) {
            let mut entry = UsageBalance::new("credits", "Credits", BalanceUnit::Credits);
            entry.remaining = Some(balance);
            balances.push(entry);
        }
    }
    let reset_credits = body
        .get("rate_limit_reset_credits")
        .and_then(|credits| number(credits.get("available_count")))
        .map(|count| count.max(0.0) as u32);
    (
        UsageFigures {
            windows,
            balances,
            reset_credits,
        },
        plan_id.and_then(title_case),
        body.get("email")
            .and_then(Value::as_str)
            .map(str::to_string),
    )
}

/// Why `answer` brings no figures, with the wait it asks for.
fn refusal(answer: &http::HttpAnswer, token: &str, now: DateTime<Utc>) -> Option<Failure> {
    let wait = http::retry_after_secs(answer.retry_after.as_deref(), now);
    if answer.status == 429 {
        return Some(Failure {
            // At least a minute, so a 429 without `Retry-After` still reads
            // as a wait where another login's answer would hide it (Pi).
            retry_after_secs: wait.max(WHAM_MIN_WAIT_SECS),
            ..Failure::failed("rate limited")
        });
    }
    http::status_problem(answer, token).map(|problem| Failure {
        retry_after_secs: wait,
        ..Failure::new(problem)
    })
}

pub(crate) async fn wham(
    token: &str,
    account_id: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Fetched, Failure> {
    let mut headers = vec![
        ("Authorization", format!("Bearer {token}")),
        ("Accept", "application/json".to_string()),
        (
            "User-Agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)".to_string(),
        ),
    ];
    if let Some(account) = account_id {
        headers.push(("ChatGPT-Account-Id", account.to_string()));
    }
    let answer = http::get(WHAM_URL, WHAM_HOSTS, &headers, token, WHAM_TIMEOUT)
        .await
        .map_err(Failure::new)?;
    if let Some(failure) = refusal(&answer, token, now) {
        return Err(failure);
    }
    if answer.body.trim_start().starts_with('<') {
        return Err(Failure::failed("the usage endpoint answered HTML"));
    }
    let body: Value = serde_json::from_str(&answer.body)
        .map_err(|_| Failure::failed("the usage endpoint did not answer JSON"))?;
    let (figures, plan_label, account_label) = parse_wham(&body);
    Ok(Fetched {
        figures,
        account_label,
        plan_label,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let raw = match name {
            "rate_limits" => include_str!("fixtures/codex_rate_limits.json"),
            "wham" => include_str!("fixtures/codex_wham.json"),
            _ => unreachable!(),
        };
        serde_json::from_str(raw).unwrap()
    }

    #[test]
    fn the_codex_bucket_is_read_and_windows_go_by_length() {
        let figures = parse_rate_limits(&fixture("rate_limits"));
        let ids: Vec<&str> = figures.windows.iter().map(|w| w.id.as_str()).collect();
        // 301 minutes is a drifted five-hour window; the model bucket in
        // `rateLimits` is ignored in favour of `rateLimitsByLimitId.codex`.
        assert_eq!(ids, ["five_hour", "weekly", "monthly_spend"]);
        assert_eq!(figures.windows[0].used_percent, 92.0);
        assert_eq!(
            figures.windows[0].resets_at.unwrap().timestamp(),
            1_796_550_000
        );
        assert_eq!(figures.windows[2].used_percent, 40.0);
        assert_eq!(figures.balances[0].remaining, Some(12.5));
        assert_eq!(figures.reset_credits, Some(1));
    }

    #[test]
    fn a_model_bucket_alone_is_not_the_main_allowance() {
        let result = json!({
            "rateLimits": {"limitId": "gpt-5-codex-mini", "primary": {"usedPercent": 50, "windowDurationMins": 300}}
        });
        assert!(parse_rate_limits(&result).windows.is_empty());
        let legacy = json!({
            "rateLimits": {"primary": {"usedPercent": 50}, "secondary": {"usedPercent": 10}}
        });
        let ids: Vec<String> = parse_rate_limits(&legacy)
            .windows
            .into_iter()
            .map(|w| w.id)
            .collect();
        assert_eq!(ids, ["five_hour", "weekly"]);
    }

    #[test]
    fn free_and_go_plans_have_a_monthly_primary() {
        for plan in ["free", "go"] {
            let result = json!({"rateLimits": {"planType": plan, "primary": {"usedPercent": 5}}});
            let figures = parse_rate_limits(&result);
            assert_eq!(figures.windows[0].id, "monthly");
            assert_eq!(figures.windows[0].kind, WindowKind::Monthly);
        }
        let explicit =
            json!({"rateLimits": {"primary": {"usedPercent": 5, "windowDurationMins": 43199}}});
        assert_eq!(parse_rate_limits(&explicit).windows[0].id, "monthly");
        let odd = json!({"rateLimits": {"primary": {"usedPercent": 5, "windowDurationMins": 60}}});
        let window = &parse_rate_limits(&odd).windows[0];
        assert_eq!(
            (window.id.as_str(), window.kind),
            ("primary", WindowKind::Other)
        );
    }

    #[test]
    fn the_backend_answer_maps_the_same_way() {
        let (figures, plan, email) = parse_wham(&fixture("wham"));
        let ids: Vec<&str> = figures.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["five_hour", "weekly", "monthly_spend"]);
        assert_eq!(figures.windows[2].used_percent, 25.0);
        assert_eq!(figures.balances[0].remaining, Some(3.0));
        assert_eq!(figures.reset_credits, Some(2));
        assert_eq!(plan.as_deref(), Some("Plus"));
        assert_eq!(email.as_deref(), Some("x@example.com"));
        let unlimited = json!({"credits": {"unlimited": true, "balance": "0"}});
        assert!(parse_wham(&unlimited).0.balances.is_empty());
    }

    fn id_token(claims: &str) -> String {
        use base64::Engine;
        let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims);
        format!("eyJhbGciOiJub25lIn0.{body}.sig")
    }

    #[test]
    fn the_auth_file_fingerprint_is_the_member_not_the_token() {
        let file = |access: &str, account: &str, user: &str| {
            AuthFile::parse(&format!(
                r#"{{"tokens":{{"access_token":"{access}","account_id":"{account}","id_token":"{}"}},"last_refresh":"{access}"}}"#,
                id_token(&format!(
                    r#"{{"sub":"s","https://api.openai.com/auth":{{"chatgpt_user_id":"{user}"}}}}"#
                ))
            ))
        };
        // A refresh changes the tokens, not who it is.
        assert_eq!(
            file("a", "ws", "u1").fingerprint(),
            file("b", "ws", "u1").fingerprint()
        );
        // Another member of the same workspace, or another workspace.
        assert_ne!(
            file("a", "ws", "u1").fingerprint(),
            file("a", "ws", "u2").fingerprint()
        );
        assert_ne!(
            file("a", "ws", "u1").fingerprint(),
            file("a", "ws2", "u1").fingerprint()
        );
        // No ID token: the file's content stands in.
        let bare = AuthFile::parse(r#"{"tokens":{"access_token":"a","account_id":"ws"}}"#);
        let other = AuthFile::parse(r#"{"tokens":{"access_token":"b","account_id":"ws"}}"#);
        assert_ne!(bare.fingerprint(), other.fingerprint());
        let api_key = AuthFile::parse(r#"{"OPENAI_API_KEY":"sk-x"}"#);
        assert_eq!(api_key.access_token, None);
    }

    #[test]
    fn only_a_chatgpt_token_that_lasts_is_asked_with() {
        let now = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let asks = |more: &str, token: &str| {
            let raw = format!(r#"{{{more}"tokens":{{"access_token":"{token}"}}}}"#);
            AuthFile::parse(&raw).live_token(now).is_some()
        };
        let lasting = id_token(r#"{"exp":1800000060}"#);
        assert!(asks("", &lasting));
        assert!(asks(r#""OPENAI_API_KEY":null,"#, &lasting));
        assert!(asks(r#""auth_mode":"chatgpt","OPENAI_API_KEY":"sk-x","#, &lasting));
        assert!(!asks("", &id_token(r#"{"exp":1800000000}"#)));
        // Codex runs on the key then, whatever login is left beside it.
        assert!(!asks(r#""auth_mode":"apikey","#, &lasting));
        assert!(!asks(r#""OPENAI_API_KEY":"sk-x","#, &lasting));
    }

    #[test]
    fn a_refusal_keeps_the_wait_it_names() {
        let refused = |status, retry_after: Option<&str>| {
            let answer = http::HttpAnswer {
                status,
                retry_after: retry_after.map(str::to_owned),
                body: String::new(),
            };
            refusal(&answer, "t", Utc::now()).map(|failure| failure.retry_after_secs)
        };
        assert_eq!(refused(200, None), None);
        assert_eq!(refused(401, None), Some(0));
        assert_eq!(refused(429, None), Some(60));
        assert_eq!(refused(429, Some("90")), Some(90));
        assert_eq!(refused(503, Some("120")), Some(120));
    }

    fn location_at(home: &Path) -> CodexLocation {
        CodexLocation {
            instance: AgentInstanceId::default_for(AgentType::Codex),
            home: home.to_path_buf(),
            overrides: BTreeMap::from([("CODEX_HOME".to_string(), home.display().to_string())]),
            args: Vec::new(),
        }
    }

    /// A codex in `dir` whose session window is at 42 %; it writes down how it
    /// was started.
    #[cfg(unix)]
    fn fake_codex(dir: &Path) -> PathBuf {
        let program = dir.join("codex");
        crate::process::write_test_script(
            &program,
            r#"#!/bin/sh
printf '%s|%s\n' "$*" "$CODEX_HOME" > "${0%/*}/started"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) echo '{"id":1,"result":{}}';;
    *'"method":"account/read"'*)
      echo '{"id":2,"result":{"account":{"type":"chatgpt","email":"a@example.com","planType":"plus"}}}';;
    *'"method":"account/rateLimits/read"'*)
      echo '{"id":3,"result":{"rateLimits":{"limitId":"codex","primary":{"usedPercent":42,"windowDurationMins":300,"resetsAt":1800000000}}}}';;
  esac
done
"#,
        );
        program
    }

    const LOGIN: &str = r#"{"tokens":{"access_token":"a","account_id":"ws"}}"#;

    async fn not_asked(_: String, _: Option<String>) -> Result<Fetched, Failure> {
        panic!("there is no token to ask with")
    }

    async fn not_looked_for() -> Option<PathBuf> {
        panic!("codex is not needed")
    }

    /// The backend has the figures: no codex is even looked for.
    #[tokio::test]
    async fn the_backend_is_asked_with_the_token_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("auth.json"), LOGIN).unwrap();
        let ask = |token: String, account_id: Option<String>| async move {
            assert_eq!((token.as_str(), account_id.as_deref()), ("a", Some("ws")));
            let (figures, plan_label, account_label) = parse_wham(&fixture("wham"));
            Ok(Fetched {
                figures,
                account_label,
                plan_label,
            })
        };
        let location = location_at(dir.path());
        let attempt = fetch_with(ask, not_looked_for(), &location, Utc::now()).await;
        assert_eq!(attempt.result.unwrap().figures.windows.len(), 3);
        assert_eq!(
            attempt.fingerprint,
            Some(AuthFile::parse(LOGIN).fingerprint())
        );
    }

    /// Codex renews a login the backend refuses; a wait is the account's.
    #[cfg(unix)]
    #[tokio::test]
    async fn codex_is_asked_after_a_refusal_but_not_after_a_wait() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("auth.json"), LOGIN).unwrap();
        let program = fake_codex(dir.path());
        let location = location_at(dir.path());
        let failure = |retry_after_secs| Failure {
            retry_after_secs,
            ..Failure::new(UsageProblem::Rejected { status: 401 })
        };

        let refuse = |_, _| async move { Err(failure(0)) };
        let found = async { Some(program.clone()) };
        let attempt = fetch_with(refuse, found, &location, Utc::now()).await;
        let figures = attempt.result.unwrap().figures;
        assert_eq!(figures.windows[0].used_percent, 42.0);

        let refuse = |_, _| async move { Err(failure(0)) };
        let missing = async { None };
        let attempt = fetch_with(refuse, missing, &location, Utc::now()).await;
        assert_eq!(attempt.result.unwrap_err(), failure(0));

        let wait = |_, _| async move { Err(failure(60)) };
        let attempt = fetch_with(wait, not_looked_for(), &location, Utc::now()).await;
        assert_eq!(attempt.result.unwrap_err(), failure(60));
    }

    /// A file left beside the keyring is another login's, and Codeg's own
    /// request would not take the account's proxy.
    #[tokio::test]
    async fn codeg_asks_only_as_codex_would() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("auth.json"), LOGIN).unwrap();
        let mut proxied = location_at(dir.path());
        let proxy = ("HTTPS_PROXY".to_owned(), "http://127.0.0.1:9".to_owned());
        proxied.overrides.extend([proxy]);
        let attempt = fetch_with(not_asked, async { None }, &proxied, Utc::now()).await;
        assert!(attempt.result.is_err());

        let config = "cli_auth_credentials_store = \"keyring\"\n";
        std::fs::write(dir.path().join("config.toml"), config).unwrap();
        let mut location = location_at(dir.path());
        let attempt = fetch_with(not_asked, async { None }, &location, Utc::now()).await;
        assert!(attempt.result.is_err());
        assert_eq!(attempt.fingerprint, None);

        // The arguments go before the file.
        location.args = vec![
            "-c".to_owned(),
            "cli_auth_credentials_store=\"file\"".to_owned(),
        ];
        assert!(current_fingerprint(&location).await.is_some());
    }

    #[tokio::test]
    async fn figures_of_a_login_that_changed_meanwhile_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("auth.json");
        std::fs::write(&file, LOGIN).unwrap();
        let other = r#"{"tokens":{"access_token":"b","account_id":"ws2"}}"#;
        let ask = |_, _| async {
            std::fs::write(&file, other).unwrap();
            let (figures, plan_label, account_label) = parse_wham(&fixture("wham"));
            Ok(Fetched {
                figures,
                account_label,
                plan_label,
            })
        };
        let location = location_at(dir.path());
        let attempt = fetch_with(ask, not_looked_for(), &location, Utc::now()).await;
        assert!(attempt.result.is_err());
        assert_eq!(
            attempt.fingerprint,
            Some(AuthFile::parse(other).fingerprint())
        );
    }

    /// The account's own codex is started as its sessions are: `app-server`,
    /// its provider arguments, its home.
    #[cfg(unix)]
    #[tokio::test]
    async fn without_a_token_the_accounts_native_codex_is_asked() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let program = fake_codex(dir.path());
        let store = "cli_auth_credentials_store=\"file\"";
        let location = location_at(&home).launched_as(
            &"codex@work".parse().unwrap(),
            &["-c".to_string(), store.to_string()],
        );
        assert_eq!(location.instance.to_string(), "codex@work");

        let found = async { Some(program) };
        let attempt = fetch_with(not_asked, found, &location, Utc::now()).await;
        let fetched = attempt.result.expect("the fake codex answers");
        assert_eq!(fetched.account_label.as_deref(), Some("a@example.com"));
        assert_eq!(fetched.figures.windows.len(), 1);
        assert_eq!(fetched.figures.windows[0].used_percent, 42.0);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("started")).unwrap(),
            format!("app-server -c {store}|{}\n", home.display())
        );
    }

    #[tokio::test]
    async fn a_codex_that_is_not_installed_says_so() {
        let dir = tempfile::tempdir().unwrap();
        // No token in a file either, so nothing else can be asked.
        let missing = async { None };
        let attempt = fetch_with(not_asked, missing, &location_at(dir.path()), Utc::now()).await;
        assert_eq!(attempt.fingerprint, None);
        let failure = attempt.result.unwrap_err();
        assert!(
            format!("{failure:?}").contains("Codex is not installed"),
            "{failure:?}"
        );
    }

    /// What a quota push is checked against: the login in `auth.json` now,
    /// so a session whose account was switched under it stops matching.
    #[tokio::test]
    async fn the_current_fingerprint_follows_the_auth_file() {
        let dir = tempfile::tempdir().unwrap();
        let location = location_at(dir.path());
        // Kept in the keyring (or signed out): no login to tie figures to.
        assert_eq!(current_fingerprint(&location).await, None);
        let a = r#"{"tokens":{"access_token":"a","account_id":"ws-a"}}"#;
        std::fs::write(dir.path().join("auth.json"), a).unwrap();
        let first = current_fingerprint(&location).await;
        assert_eq!(first, Some(AuthFile::parse(a).fingerprint()));
        let b = r#"{"tokens":{"access_token":"b","account_id":"ws-b"}}"#;
        std::fs::write(dir.path().join("auth.json"), b).unwrap();
        assert_ne!(current_fingerprint(&location).await, first);
    }
}
