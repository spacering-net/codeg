//! Codex's limits through its own app-server — `account/read`, then
//! `account/rateLimits/read` — run from the codex codeg's sessions use, which
//! reads (and itself refreshes) its login wherever it keeps it (t3code
//! `codexUsageLimits.ts`, orca `codex-rpc-rate-limit-probe.ts`).
//!
//! When the app-server cannot even be asked — it does not start, or fails
//! before the rate-limit request goes out — the ChatGPT backend's `wham/usage`
//! is read with the token in `auth.json` instead (paseo `codex-usage-source`).
//! Once the request has gone out, nothing else is tried: a second read would
//! only spend the same budget twice.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::time::Instant;

use crate::models::agent::AgentType;
use crate::usage_limits::http;
use crate::usage_limits::model::{
    BalanceUnit, UsageBalance, UsageFigures, UsageProblem, UsageWindow, WindowKind,
};
use crate::usage_limits::ownership::EffectiveEnv;

use super::{
    clamp_percent, digest, number, report_id, time, title_case, Attempt, Failure, Fetched,
};

const RPC_TIMEOUT: Duration = Duration::from_secs(10);
const WHAM_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const WHAM_HOSTS: &[&str] = &["chatgpt.com"];
const WHAM_TIMEOUT: Duration = Duration::from_secs(15);
/// The least a `wham` 429 waits.
const WHAM_MIN_WAIT_SECS: u64 = 60;
const SESSION_MINS: f64 = 300.0;
const WEEK_MINS: f64 = 10_080.0;
const MONTH_MINS: f64 = 43_200.0;
/// Older Codex window lengths drift by a minute (orca
/// `codex-rate-limit-window-classification.ts`).
const DURATION_TOLERANCE_MINS: f64 = 1.0;

/// One `CODEX_HOME`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexLocation {
    pub home: PathBuf,
    /// The agent's env overrides, for the app-server it starts.
    pub overrides: BTreeMap<String, String>,
}

impl CodexLocation {
    pub fn from_env(env: &EffectiveEnv) -> Option<Self> {
        Some(Self {
            home: crate::acp::file_system_runtime::agent_home_dir(
                AgentType::Codex,
                env.overrides(),
            )?,
            overrides: env.overrides().clone(),
        })
    }

    pub fn report_id(&self) -> String {
        report_id("codex", &self.home.display().to_string())
    }
}

/// `auth.json`, when the login is kept in a file.
#[derive(Debug, Clone, PartialEq)]
pub struct AuthFile {
    pub access_token: Option<String>,
    pub account_id: Option<String>,
    /// The person within the workspace, from the ID token's claims.
    user_id: Option<String>,
    raw_digest: String,
}

/// The ChatGPT user an ID token names: `chatgpt_user_id` in OpenAI's auth
/// claim, else `sub`, else the e-mail. Read locally, never verified — it only
/// keys cached figures.
pub(crate) fn id_token_user(token: &str) -> Option<String> {
    use base64::Engine;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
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
}

/// The login a session on `location` starts with, as [`fetch`] names it: the
/// auth file's [`AuthFile::fingerprint`], or `None` for a login kept in the
/// keyring, which ties no figures to it.
pub async fn current_fingerprint(location: &CodexLocation) -> Option<String> {
    read_auth_file(&location.home)
        .await
        .map(|auth| auth.fingerprint())
}

async fn read_auth_file(home: &std::path::Path) -> Option<AuthFile> {
    let raw = tokio::fs::read_to_string(home.join("auth.json"))
        .await
        .ok()?;
    Some(AuthFile::parse(&raw))
}

pub async fn fetch(location: &CodexLocation, now: DateTime<Utc>) -> Attempt {
    let auth = read_auth_file(&location.home).await;
    // In the keyring the login cannot be seen, so nothing ties old figures to
    // it: `None` keeps none on a failure (plan §5.3).
    let fingerprint = auth.as_ref().map(AuthFile::fingerprint);
    let result = match app_server(location).await {
        Ok(fetched) => Ok(fetched),
        Err(RpcOutcome::Answered(failure)) => Err(failure),
        Err(RpcOutcome::NotAsked(reason)) => {
            match auth.as_ref().and_then(|a| a.access_token.clone()) {
                Some(token) => {
                    wham(
                        crate::network::agent_proxy::launch_proxy(&location.overrides),
                        &token,
                        auth.as_ref().and_then(|a| a.account_id.as_deref()),
                        now,
                    )
                    .await
                }
                None => Err(Failure::failed(reason)),
            }
        }
    };
    Attempt {
        fingerprint,
        result,
    }
}

/// How an app-server read ended without figures.
enum RpcOutcome {
    /// The rate-limit request never went out: the backend may be asked.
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

/// The codex-acp wrapper Codeg's sessions run, found the way a session's
/// launch finds it; without one, the user's own `codex`.
async fn codex_program() -> Option<(PathBuf, &'static [&'static str])> {
    use crate::acp::registry::{self, AgentDistribution};
    use crate::commands::acp::{resolve_npx_command_for, resolve_vendor_cli};

    if let AgentDistribution::Npx { cmd, .. } =
        registry::get_agent_meta(AgentType::Codex).distribution
    {
        if let Some(wrapper) = resolve_npx_command_for(AgentType::Codex, cmd).await {
            // codex-acp runs the codex it bundles behind `cli`.
            return Some((wrapper, &["cli"]));
        }
    }
    let relation = registry::acp_adapter_relation(AgentType::Codex)?;
    let native = resolve_vendor_cli(relation.native_cmd, relation.extra_dirs).await?;
    Some((native, &[]))
}

async fn spawn(location: &CodexLocation) -> Result<Rpc, String> {
    let (program, prefix) = codex_program()
        .await
        .ok_or_else(|| "Codex is not installed".to_string())?;
    let mut command = crate::process::tokio_command(&program);
    command.args(prefix).arg("app-server");
    for (key, value) in &location.overrides {
        if crate::acp::connection::is_launch_only_key(key) {
            continue;
        }
        if value.is_empty() {
            command.env_remove(key);
        } else {
            command.env(key, value);
        }
    }
    // The agent's own proxy, as its sessions get it (`merge_agent_env`).
    let mut proxy_env = BTreeMap::new();
    if crate::network::agent_proxy::apply_launch_proxy(&location.overrides, &mut proxy_env) {
        for (key, value) in proxy_env {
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

async fn app_server(location: &CodexLocation) -> Result<Fetched, RpcOutcome> {
    let mut rpc = spawn(location).await.map_err(RpcOutcome::NotAsked)?;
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
/// weekly secondary, and Free / Go a monthly primary (t3code).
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

/// The windows of an ACP `quota/status_update` from codex-acp 2.14.0 (#865):
/// `{pools: [{poolId, label?, state?, meters: [{meterId, usedPercent?,
/// window?, resetsAt?, status?, used?, limit?, …}]}]}`, the shape
/// claude-agent-acp sends (see `claude::quota_windows`).
///
/// The adapter builds it from codex's rate-limit snapshots
/// (`src/AccountQuota.ts`): a pool per rate-limit bucket, named by the
/// bucket's `limitId`, with the meters `primary` and `secondary` (window as an
/// ISO 8601 duration, `PT5H` / `P7D`, reset as an RFC 3339 time), and a
/// `credits` pool whose `spend_cap` meter is the monthly spend limit
/// (`used` / `limit`). As in [`parse_rate_limits`], only the `codex` bucket is
/// the account's allowance — another is a model's own — and the windows go by
/// their length; a meter without one is left to the read. The credit balance
/// has no window and is left to the read too.
pub fn quota_windows(status: &Value) -> Vec<UsageWindow> {
    let mut windows = Vec::new();
    let pools = status
        .get("pools")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let pool = |id: &str| {
        pools
            .iter()
            .find(|pool| pool.get("poolId").and_then(Value::as_str) == Some(id))
    };
    let meters = |pool: &Value| {
        pool.get("meters")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    if let Some(codex) = pool("codex") {
        let meters = meters(codex);
        for slot in ["primary", "secondary"] {
            let Some(meter) = meters
                .iter()
                .find(|meter| meter.get("meterId").and_then(Value::as_str) == Some(slot))
            else {
                continue;
            };
            let Some(used) = number(meter.get("usedPercent")) else {
                continue;
            };
            // Without a length the slot alone does not say the period: a
            // Free / Go plan's primary is monthly, and the push names no plan.
            // The read, which knows the plan, fills that one in.
            let Some(mins) = meter
                .get("window")
                .and_then(Value::as_str)
                .and_then(iso_duration_mins)
            else {
                continue;
            };
            let window =
                window_from_slot(slot, used, Some(mins), time(meter.get("resetsAt")), None);
            push_unique(&mut windows, window, slot);
        }
    }
    if let Some(credits) = pool("credits") {
        let cap = meters(credits)
            .into_iter()
            .find(|meter| meter.get("meterId").and_then(Value::as_str) == Some("spend_cap"));
        if let Some(cap) = cap {
            let used = match (number(cap.get("used")), number(cap.get("limit"))) {
                (Some(used), Some(limit)) if limit > 0.0 => Some(used / limit * 100.0),
                _ => None,
            };
            let used = match (used, cap.get("status").and_then(Value::as_str)) {
                (Some(used), Some("exceeded")) => Some(used.max(100.0)),
                (None, Some("exceeded")) => Some(100.0),
                (used, _) => used,
            };
            if let Some(used) = used {
                windows.push(spend_window(used, time(cap.get("resetsAt"))));
            }
        }
    }
    windows
}

/// Minutes in the ISO 8601 durations the adapter writes for a window length:
/// whole days (`P7D`), hours (`PT5H`) or minutes (`PT90M`).
fn iso_duration_mins(text: &str) -> Option<f64> {
    let (unit_mins, digits) = if let Some(rest) = text.strip_prefix("PT") {
        if let Some(hours) = rest.strip_suffix('H') {
            (60.0, hours)
        } else {
            (1.0, rest.strip_suffix('M')?)
        }
    } else {
        (1440.0, text.strip_prefix('P')?.strip_suffix('D')?)
    };
    let count: u32 = digits.parse().ok()?;
    (count > 0).then(|| f64::from(count) * unit_mins)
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
    if let Some(balance) = number(body.get("credits").and_then(|c| c.get("balance"))) {
        let mut entry = UsageBalance::new("credits", "Credits", BalanceUnit::Credits);
        entry.remaining = Some(balance);
        balances.push(entry);
    }
    (
        UsageFigures {
            windows,
            balances,
            reset_credits: None,
        },
        plan_id.and_then(title_case),
        body.get("email")
            .and_then(Value::as_str)
            .map(str::to_string),
    )
}

pub(crate) async fn wham(
    proxy: Option<&str>,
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
    let answer = http::get_via(proxy, WHAM_URL, WHAM_HOSTS, &headers, token, WHAM_TIMEOUT)
        .await
        .map_err(Failure::new)?;
    if answer.status == 429 {
        return Err(Failure {
            problem: UsageProblem::Failed {
                message: "rate limited".into(),
            },
            // At least a minute, so a 429 without `Retry-After` still reads
            // as a wait where another login's answer would hide it (Pi).
            retry_after_secs: http::retry_after_secs(answer.retry_after.as_deref(), now)
                .max(WHAM_MIN_WAIT_SECS),
            claude_rate_limited: false,
        });
    }
    if let Some(problem) = http::status_problem(&answer, token) {
        return Err(Failure::new(problem));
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

    /// A `quota/status_update` as codex-acp 2.14.1 builds it for a Plus plan
    /// with a monthly spend limit: the `codex` pool's two windows by their
    /// length, a model's bucket left out, the spend cap as a share.
    #[test]
    fn a_quota_update_maps_onto_the_reads_windows() {
        let status = json!({"pools": [
            {"poolId": "codex", "state": "available", "meters": [
                {"meterId": "primary", "usedPercent": 42, "window": "PT5H",
                 "resetsAt": "2026-12-14T18:00:00.000Z"},
                {"meterId": "secondary", "usedPercent": 7, "window": "P7D",
                 "resetsAt": "2026-12-20T00:00:00.000Z"}
            ]},
            {"poolId": "gpt-6.3-astra", "label": "GPT-6.3 Astra", "meters": [
                {"meterId": "primary", "usedPercent": 99, "window": "PT5H"}
            ]},
            {"poolId": "credits", "label": "Credits", "state": "available", "meters": [
                {"meterId": "balance", "unit": "credits", "remaining": 12.5},
                {"meterId": "spend_cap", "label": "Monthly spend limit", "window": "P1M",
                 "unit": "USD", "used": 25, "limit": 100,
                 "resetsAt": "2027-01-01T00:00:00.000Z"}
            ]}
        ]});
        let windows = quota_windows(&status);
        let seen: Vec<(&str, f64, Option<u32>)> = windows
            .iter()
            .map(|w| (w.id.as_str(), w.used_percent, w.duration_mins))
            .collect();
        assert_eq!(
            seen,
            [
                ("five_hour", 42.0, Some(300)),
                ("weekly", 7.0, Some(10_080)),
                ("monthly_spend", 25.0, None)
            ]
        );
        assert_eq!(
            windows[0].resets_at,
            DateTime::parse_from_rfc3339("2026-12-14T18:00:00Z")
                .ok()
                .map(|t| t.with_timezone(&Utc))
        );
        // A spent cap is spent whatever the figures say.
        let spent = json!({"pools": [{"poolId": "credits", "meters": [
            {"meterId": "spend_cap", "status": "exceeded", "unit": "USD"}
        ]}]});
        assert_eq!(quota_windows(&spent)[0].used_percent, 100.0);
        // A meter with no length is left to the read, which knows the plan.
        let unlengthed = json!({"pools": [{"poolId": "codex", "meters": [
            {"meterId": "primary", "usedPercent": 10}
        ]}]});
        assert!(quota_windows(&unlengthed).is_empty());
        // A provider with no rate limits pushes an empty `codex` pool.
        let empty = json!({"pools": [{"poolId": "codex", "meters": []}]});
        assert!(quota_windows(&empty).is_empty());
        assert!(quota_windows(&json!({})).is_empty());
    }

    #[test]
    fn iso_durations_read_as_minutes() {
        assert_eq!(iso_duration_mins("PT5H"), Some(300.0));
        assert_eq!(iso_duration_mins("P7D"), Some(10_080.0));
        assert_eq!(iso_duration_mins("PT90M"), Some(90.0));
        assert_eq!(iso_duration_mins("P1M"), None);
        assert_eq!(iso_duration_mins("PT0H"), None);
        assert_eq!(iso_duration_mins("5h"), None);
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
        assert_eq!(plan.as_deref(), Some("Plus"));
        assert_eq!(email.as_deref(), Some("x@example.com"));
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

    /// What a quota push is checked against: the login in `auth.json` now,
    /// so a session whose account was switched under it stops matching.
    #[tokio::test]
    async fn the_current_fingerprint_follows_the_auth_file() {
        let dir = tempfile::tempdir().unwrap();
        let location = CodexLocation {
            home: dir.path().to_path_buf(),
            overrides: BTreeMap::new(),
        };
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
