//! Antigravity's launch, moved out of `acp::connection::launch`: the panel's
//! knobs as `agy acp` flags, the credential policy, the tree the CLI opens
//! (`--gemini-dir`), and the sign-in method the handshake sends. The paths the
//! rest of codeg names (`acp::connection::antigravity_launch_env`, …) are
//! re-exported from `acp::connection`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::acp::connection::{args_carry_flag, cursor_force_enabled, merge_agent_env};
use crate::acp::registry::{self, AgentDistribution};
use crate::agents::home_view;
use crate::models::agent::AgentType;

/// Antigravity 设置面板的权限模式旋钮（见 `AgentDistribution::System` 启动分支）。
/// `"1"` / `"true"` 时为 `agy acp` 附加 `--dangerously-skip-permissions`（Turbo 模式）；
/// 未设置、`"0"` 或其他值则保持默认，由会话 `mode` 与权限规则决定。
pub const ANTIGRAVITY_SKIP_PERMISSIONS_ENV: &str = "AGY_DANGEROUSLY_SKIP_PERMISSIONS";

/// 解析 Antigravity 是否启用 `--dangerously-skip-permissions`（Turbo 模式）。
/// 解析规则与 [`cursor_force_enabled`] / [`crate::acp::connection::kiro_trust_all_tools_enabled`] 一致。
pub fn antigravity_skip_permissions_enabled(value: Option<&str>) -> bool {
    cursor_force_enabled(value)
}

/// Antigravity panel knob for `agy acp --sandbox` (terminal commands run with
/// the CLI's sandbox restrictions). codeg-side only; `agy` reads no such env.
pub const ANTIGRAVITY_SANDBOX_ENV: &str = "AGY_SANDBOX";

/// Antigravity panel knob for `agy acp --disable-telemetry`. codeg-side only.
pub const ANTIGRAVITY_DISABLE_TELEMETRY_ENV: &str = "AGY_DISABLE_TELEMETRY";

/// The launch flags the Antigravity panel's knobs ask for, in a fixed order.
/// Each knob reads like [`cursor_force_enabled`]: only `"1"` / `"true"` turn
/// it on, so an unset row keeps the CLI's own defaults.
pub fn antigravity_knob_args(runtime_env: &BTreeMap<String, String>) -> Vec<String> {
    let on = |key: &str| cursor_force_enabled(runtime_env.get(key).map(String::as_str));
    let mut args = Vec::new();
    if antigravity_skip_permissions_enabled(
        runtime_env
            .get(ANTIGRAVITY_SKIP_PERMISSIONS_ENV)
            .map(String::as_str),
    ) {
        args.push("--dangerously-skip-permissions".to_string());
    }
    if on(ANTIGRAVITY_SANDBOX_ENV) {
        args.push("--sandbox".to_string());
    }
    if on(ANTIGRAVITY_DISABLE_TELEMETRY_ENV) {
        args.push("--disable-telemetry".to_string());
    }
    args
}

/// Everything an Antigravity launch appends after `acp`, in one place so a
/// managed copy, a system install and a custom agent wrapping the same CLI
/// cannot drift apart: the panel's knobs ([`antigravity_knob_args`]) and the
/// `--gemini-dir` that carries the tree to open when it isn't the default one
/// ([`opened_tree`]; the CLI rejects `GEMINI_HOME`).
///
/// Both distribution branches call this. `--gemini-dir` is a flag of the `acp`
/// subcommand in the release codeg pins (1.5.20), same as the knobs, so the
/// order it is appended in does not matter to the CLI.
///
/// A flag the recipe already carries is left alone: a custom agent's `args` are
/// hand-written and may pin its own `--gemini-dir` (a second account's tree) or
/// already pass a knob's flag, and `agy` takes the LAST occurrence — appending
/// codeg's would silently override the user's.
pub(crate) fn antigravity_launch_args(cmd_args: &mut Vec<String>, runtime_env: &BTreeMap<String, String>) {
    antigravity_launch_args_with(cmd_args, runtime_env, std::env::var_os("GEMINI_HOME"));
}

/// [`antigravity_launch_args`] for a CUSTOM agent.
///
/// Same flags, one difference: `--gemini-dir` is passed only when the agent's
/// own env names the tree. The built-in launch inherits a `GEMINI_HOME` the
/// codeg process itself was started with — that process IS the built-in agent's
/// owner. A custom agent's owner is its own env row: forcing codeg's variable
/// onto it would relocate a tree the user never configured, so nothing is
/// inherited here (an agent that needs a relocated tree sets `GEMINI_HOME` or
/// writes `--gemini-dir` into its own recipe, which the dedupe above honors).
pub(crate) fn antigravity_custom_launch_args(
    cmd_args: &mut Vec<String>,
    runtime_env: &BTreeMap<String, String>,
) {
    antigravity_launch_args_with(cmd_args, runtime_env, None);
}

pub(crate) fn antigravity_launch_args_with(
    cmd_args: &mut Vec<String>,
    runtime_env: &BTreeMap<String, String>,
    inherited_gemini_home: Option<std::ffi::OsString>,
) {
    for arg in antigravity_knob_args(runtime_env) {
        if !args_carry_flag(cmd_args, &arg) {
            cmd_args.push(arg);
        }
    }
    if args_carry_flag(cmd_args, "--gemini-dir") {
        return;
    }
    if let Some(dir) = opened_tree(runtime_env, inherited_gemini_home) {
        cmd_args.push("--gemini-dir".to_string());
        cmd_args.push(dir);
    }
}

/// codeg-side knob recording which Antigravity auth method the settings panel
/// chose. `agy acp` does not read it; the launch uses it to decide which
/// credential env vars may reach the process
/// ([`apply_antigravity_env_policy`]). Google sign-in uses the credential the
/// CLI stored; the API-key methods read the variables kept below.
pub(crate) const ANTIGRAVITY_AUTH_METHOD_ENV: &str = "AGY_AUTH_METHOD";

/// The three auth method ids `agy acp` advertises at `initialize`, canonical
/// spellings only. `vertex-ai` is the pre-rebrand alias for `agent-platform`;
/// the CLI still accepts it, but codeg never writes it. Gemini Enterprise is no
/// method of its own since agy 1.5.29 (see [`antigravity_panel_auth_method`]).
pub(crate) const ANTIGRAVITY_AUTH_METHODS: &[&str] = &["oauth-personal", "gemini-api-key", "agent-platform"];

/// The method the panel recorded in `AGY_AUTH_METHOD`, trimmed. A row saved
/// while the panel still offered Gemini Enterprise (`oauth-business`) is Google
/// sign-in: agy 1.5.29 made Enterprise a business plan picked after that one
/// sign-in, and reads its own cached `oauth-business` the same way
/// ([`antigravity_cached_auth_method`]).
pub(crate) fn antigravity_panel_auth_method(runtime_env: &BTreeMap<String, String>) -> Option<&str> {
    match runtime_env.get(ANTIGRAVITY_AUTH_METHOD_ENV)?.trim() {
        "oauth-business" => Some("oauth-personal"),
        method => Some(method),
    }
}

/// A `methodId` from the CLI's `acp-auth-state.json`, read the way agy 1.5.30
/// reads it (`normalizePersistedMethod`): `oauth-business` and
/// `terminal-login` are Google sign-in, `vertex-ai` is Agent Platform.
pub(crate) fn antigravity_cached_auth_method(cached: &str) -> &str {
    match cached.trim() {
        "oauth-business" | "terminal-login" => "oauth-personal",
        "vertex-ai" => "agent-platform",
        other => other,
    }
}

/// Credential env vars the Antigravity server reads, grouped by the auth method
/// that actually uses them. Anything outside the selected method's group is
/// cleared at launch so a value inherited from the developer's shell cannot
/// silently take over.
pub(crate) const ANTIGRAVITY_CREDENTIAL_ENV_VARS: &[&str] = &[
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_LOCATION",
];

/// Which of [`ANTIGRAVITY_CREDENTIAL_ENV_VARS`] the given method consumes.
pub(crate) fn antigravity_env_vars_for_method(method: &str) -> &'static [&'static str] {
    match method {
        // `auth.type = gemini-api-key` reads the key from GEMINI_API_KEY and
        // nothing else (the CLI's own auth_required message says so).
        "gemini-api-key" => &["GEMINI_API_KEY"],
        // Agent Platform (formerly Vertex AI) takes GOOGLE_API_KEY, or a
        // project + location from the GOOGLE_CLOUD_* pair.
        "agent-platform" => &[
            "GOOGLE_API_KEY",
            "GOOGLE_CLOUD_PROJECT",
            "GOOGLE_CLOUD_LOCATION",
        ],
        // `oauth-personal` 使用 CLI 缓存的 Google 登录凭据，不需要任何 API key / GCP
        // 变量：agy 1.5.30 的 Google 登录不读 GOOGLE_CLOUD_*（Enterprise 方案的项目
        // 随登录后所选方案而来）。
        _ => &[],
    }
}

/// 当用户在设置面板为 Antigravity 显式选择了非交互式认证方式且已提供凭据时，
/// 返回应在握手阶段发送给 `agy acp` 的 `authenticate` methodId。
///
/// 实测 `agy acp` 1.5.15 不会仅凭 `GEMINI_API_KEY` / `GOOGLE_CLOUD_*` 环境变量
/// 自动切换认证方式——在 `cache/acp-auth-state.json` 未记录对应方式时，
/// `session/new` 会直接返回 `-32000 Authentication required`。
pub(crate) fn antigravity_non_interactive_auth_method_for_env(
    runtime_env: &BTreeMap<String, String>,
) -> Option<&'static str> {
    let method = antigravity_panel_auth_method(runtime_env)?;
    let has = |key: &str| {
        runtime_env
            .get(key)
            .is_some_and(|value| !value.trim().is_empty())
    };
    match method {
        "gemini-api-key" if has("GEMINI_API_KEY") => Some("gemini-api-key"),
        "agent-platform"
            if has("GOOGLE_API_KEY")
                || (has("GOOGLE_CLOUD_PROJECT") && has("GOOGLE_CLOUD_LOCATION")) =>
        {
            Some("agent-platform")
        }
        _ => None,
    }
}

/// The ACP `authenticate` methodId this launch sends `agy acp` between
/// `initialize` and `session/new`, if any.
///
/// A gateway launch signs nothing in, except to leave another cached method
/// ([`antigravity_gateway_auth_method`]). Only the agent's own settings come to
/// that: a source of a provider then runs in a view that has none
/// ([`home_view`]).
///
/// The API-key methods always need one (see
/// [`antigravity_non_interactive_auth_method_for_env`]). Google sign-in needs
/// one only when the CLI's cached auth state names a DIFFERENT method: `agy acp`
/// keeps using the method its last `authenticate` recorded
/// in `<gemini home>/antigravity-cli/cache/acp-auth-state.json`, so a user who
/// switches the panel from an API key back to Google sign-in would otherwise
/// get `-32000 Authentication required` on every launch — the launch scrubs
/// `GEMINI_API_KEY` for the Google method while the CLI still authenticates
/// with it (verified against 1.5.18). With a cached Google credential that
/// `authenticate` answers at once; without one the CLI runs its own browser
/// sign-in (or, with no display, refuses), which is what choosing Google
/// sign-in asks for. With no cached state the CLI infers the method itself,
/// so nothing is sent.
pub(crate) fn antigravity_handshake_auth_method_for_env(
    runtime_env: &BTreeMap<String, String>,
) -> Option<&'static str> {
    // The state the CLI will read, so the view's when it runs in one.
    let cached = || {
        home_view::of_launch(runtime_env)
            .map(PathBuf::from)
            .or_else(|| resolve_antigravity_launch_gemini_home(runtime_env))
            .and_then(|home| read_antigravity_cached_auth_method(&home))
    };
    if antigravity_gateway_bound(runtime_env) {
        return antigravity_gateway_auth_method(cached().as_deref());
    }
    if let Some(method) = antigravity_non_interactive_auth_method_for_env(runtime_env) {
        return Some(method);
    }
    antigravity_oauth_switch_auth_method(runtime_env, cached().as_deref())
}

/// The model gateway `agy acp` sends every model call to once it is set — the
/// model list and each turn, in the format `AGY_LLM_GATEWAY_WIRE_PROTOCOL`
/// names (`genai`: `/v1beta/models` + `streamGenerateContent`; `openai`:
/// `/v1/models` + `/v1/chat/completions`), with `AGY_LLM_GATEWAY_API_KEY` as a
/// Bearer token. A model provider's address and key go here
/// (`commands::acp::agent_env_keys`).
pub(crate) const ANTIGRAVITY_GATEWAY_URL_ENV: &str = "AGY_LLM_GATEWAY_URL";

/// The gateway variables a launch without a gateway strips when it only
/// inherited them ([`apply_antigravity_env_policy`]).
pub(crate) const ANTIGRAVITY_GATEWAY_ENV_VARS: &[&str] = &[
    ANTIGRAVITY_GATEWAY_URL_ENV,
    "AGY_LLM_GATEWAY_API_KEY",
    crate::acp::antigravity_gateway::GATEWAY_WIRE_PROTOCOL_ENV,
    crate::acp::antigravity_gateway::GATEWAY_MODELS_ENV,
];

/// Whether this launch points `agy acp` at a model gateway — a model provider,
/// or the URL set in the agent's env by hand.
///
/// What the CLI does with one (verified against 1.5.20, isolated home, a local
/// Gemini-format gateway):
///
///   * with no cached auth method, or a cached Google sign-in, every call goes
///     to the gateway — signed in to Google or not at all, and without the
///     `AGY_ACP_ENABLE_GATEWAY_AUTH` gate the standalone 1.4 server needed;
///   * with `gemini-api-key` cached and a `GEMINI_API_KEY` in the env, only the
///     model list does: the turn goes to Google with that key;
///   * with `gemini-api-key` cached and no key, `session/new` is refused
///     (`-32000 Authentication required`);
///   * the same goes for a method in the CLI's `settings.json` (`auth.type`);
///   * `authenticate oauth-personal` answers at once, with no Google
///     credential stored and no browser, and records `oauth-personal`.
///
/// So such a launch carries none of the Google credentials
/// ([`apply_antigravity_env_policy`]). Where the tree has another method, the
/// agent's own settings switch the cached one back to Google sign-in
/// ([`antigravity_gateway_auth_method`]); a provider's source runs in a view
/// without one ([`home_view`]), so the user's own stays.
pub(crate) fn antigravity_gateway_bound(runtime_env: &BTreeMap<String, String>) -> bool {
    runtime_env
        .get(ANTIGRAVITY_GATEWAY_URL_ENV)
        .is_some_and(|url| !url.trim().is_empty())
}

/// The `authenticate` a gateway launch sends: `oauth-personal` when the CLI's
/// cached method is another one — which would send the turn to Google, or
/// refuse the session — and nothing when it already is (a cached
/// `oauth-business` is: [`antigravity_cached_auth_method`]), or none is cached.
pub(crate) fn antigravity_gateway_auth_method(cached: Option<&str>) -> Option<&'static str> {
    match cached.map(antigravity_cached_auth_method) {
        None | Some("") | Some("oauth-personal") => None,
        Some(_) => Some("oauth-personal"),
    }
}

/// `methodId` from the CLI's `antigravity-cli/cache/acp-auth-state.json`
/// (`{"methodId":"gemini-api-key"}`). Unreadable or absent reads as `None`.
pub(crate) fn read_antigravity_cached_auth_method(gemini_home: &Path) -> Option<String> {
    match read_antigravity_cached_auth_state(gemini_home) {
        AntigravityCachedAuth::Method(method) => Some(method),
        AntigravityCachedAuth::Missing | AntigravityCachedAuth::Unreadable => None,
    }
}

/// The CLI's cached auth method, telling a file that is not there (the CLI
/// infers a personal Google sign-in) from one that cannot be read or parsed.
/// The launch treats both as "nothing cached"; the usage page may not, since
/// it must only read a Google quota for a login it knows is Google's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AntigravityCachedAuth {
    Missing,
    Unreadable,
    Method(String),
}

pub(crate) fn read_antigravity_cached_auth_state(gemini_home: &Path) -> AntigravityCachedAuth {
    let path = gemini_home
        .join("antigravity-cli")
        .join("cache")
        .join("acp-auth-state.json");
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return AntigravityCachedAuth::Missing
        }
        Err(_) => return AntigravityCachedAuth::Unreadable,
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return AntigravityCachedAuth::Unreadable;
    };
    match value.get("methodId").and_then(serde_json::Value::as_str) {
        Some(method) => AntigravityCachedAuth::Method(method.trim().to_string()),
        None => AntigravityCachedAuth::Unreadable,
    }
}

/// Google sign-in, when the panel recorded it and the CLI's cached method is
/// another one.
pub(crate) fn antigravity_oauth_switch_auth_method(
    runtime_env: &BTreeMap<String, String>,
    cached: Option<&str>,
) -> Option<&'static str> {
    if antigravity_panel_auth_method(runtime_env)? != "oauth-personal" {
        return None;
    }
    match antigravity_cached_auth_method(cached?) {
        "" | "oauth-personal" => None,
        _ => Some("oauth-personal"),
    }
}

/// Antigravity's launch credential policy, in the spirit of
/// Cursor's `apply_cursor_env_policy` but strictly stronger.
///
/// Once the panel has recorded a method, the panel OWNS all four credential
/// vars: a value survives into the child only if the chosen method reads it AND
/// the panel actually stored one. Everything else is cleared — an empty value
/// tells the spawn layer (`acp::agent_process`) to `env_remove` the inherited
/// one.
///
/// UNCONDITIONALLY, unlike Cursor's version, which skips a key the caller's own
/// `runtime_env` already set to a non-empty value. That guard makes sense when
/// the credential and the mode are independent; here they are not. A
/// `GEMINI_API_KEY` sitting in `merged` on an `oauth-personal` session can only
/// come from a stale panel row (the user switched away from API-key auth) or a
/// shell/container export — and in both cases honoring it authenticates as
/// something other than what the user picked, silently. Keeping it would also
/// disagree with the method the panel shows.
///
/// The non-empty half is what makes "reads it" insufficient on its own, and it
/// is not hypothetical — it is the Agent Platform panel's central choice. That
/// method takes EITHER a `GOOGLE_API_KEY` or a project + location, and the
/// server suppresses the pair whenever the key is set (its `_vertex_config`
/// logs "project and location suppressed by the key"); the panel encodes that
/// by hiding the project/location fields while a key is typed and DELETING
/// `GOOGLE_API_KEY` from the stored row when it is not. Leaving the key merely
/// "allowed" therefore let an inherited one — a dev shell, a CI container —
/// override the project the user explicitly filled in, sending the session to
/// another account and another billing target with nothing on screen to say so.
/// The same reasoning covers an inherited `GOOGLE_CLOUD_PROJECT`, which would
/// otherwise outrank the `gcp` block in the settings file codeg just wrote.
///
/// The cost is that a credential supplied ONLY by the surrounding environment
/// stops working once a method is recorded — but the panel already warns about
/// exactly that state (`missingGeminiApiKey`, `missingAgentPlatformConfig`), so
/// this makes the launch agree with what the user was told rather than quietly
/// contradict it.
///
/// Legacy rows with no recorded method — and any unrecognized value — are left
/// completely untouched, so an operator-provisioned container env that never
/// went through the panel keeps working. A row saved as Gemini Enterprise is
/// Google sign-in ([`antigravity_panel_auth_method`]), its project and location
/// cleared like any other credential.
///
/// A gateway launch ([`antigravity_gateway_bound`]) is the exception to both:
/// all four are cleared whatever the method, legacy rows included. Any other
/// launch strips the gateway variables it only inherited, legacy rows too.
pub(crate) fn apply_antigravity_env_policy(
    merged: &mut Vec<(String, String)>,
    runtime_env: &BTreeMap<String, String>,
) {
    // `agy acp` 不读取 `GEMINI_HOME`，且该变量存在会导致 `session/new` 失败。
    // 按 `acp::agent_process` 约定，空字符串会触发 `cmd.env_remove("GEMINI_HOME")`，
    // 从而连父进程或容器环境中继承的 `GEMINI_HOME` 也一并清除；目录位置改由
    // `--gemini-dir`（`antigravity_gemini_dir_arg`）传递。
    merged.retain(|(key, _)| key != "GEMINI_HOME" && key != home_view::LAUNCH_KEY);
    merged.push(("GEMINI_HOME".to_string(), String::new()));

    // A gateway launch talks to the gateway alone: a Google credential next to
    // it would send the turn to Google instead (see
    // [`antigravity_gateway_bound`]), whatever method the panel recorded.
    if antigravity_gateway_bound(runtime_env) {
        for key in ANTIGRAVITY_CREDENTIAL_ENV_VARS {
            merged.retain(|(k, _)| k != key);
            merged.push(((*key).to_string(), String::new()));
        }
        return;
    }
    // No gateway on this launch: one the codeg process itself inherited (a
    // dev shell, a container) must not quietly put the session on it — the
    // URL alone moves every model call, and away from the Google sign-in the
    // panel shows. A gateway variable the row sets stays the user's.
    for key in ANTIGRAVITY_GATEWAY_ENV_VARS {
        if !runtime_env.contains_key(*key) {
            merged.retain(|(k, _)| k != key);
            merged.push(((*key).to_string(), String::new()));
        }
    }

    let Some(method) = antigravity_panel_auth_method(runtime_env)
        .filter(|method| ANTIGRAVITY_AUTH_METHODS.contains(method))
    else {
        return;
    };
    let keep = antigravity_env_vars_for_method(method);
    for key in ANTIGRAVITY_CREDENTIAL_ENV_VARS {
        let kept = keep.contains(key)
            && merged
                .iter()
                .any(|(k, v)| k == key && !v.trim().is_empty());
        if kept {
            continue;
        }
        merged.retain(|(k, _)| k != key);
        merged.push(((*key).to_string(), String::new()));
    }
}

/// The tree the CLI this launch starts opens, when it isn't the default one:
/// the view it runs in ([`home_view`]), else the relocated one. Everything but
/// the CLI process itself goes on reading [`antigravity_gemini_dir_arg`]'s.
fn opened_tree(
    runtime_env: &BTreeMap<String, String>,
    inherited: Option<std::ffi::OsString>,
) -> Option<String> {
    home_view::of_launch(runtime_env)
        .map(str::to_owned)
        .or_else(|| antigravity_gemini_dir_arg_with_inherited(runtime_env, inherited))
}

/// The `--gemini-dir` value for a launch that carries `GEMINI_HOME`, if any.
///
/// The standalone server codeg used before took the tree's location from the
/// `GEMINI_HOME` variable. `agy acp` takes it from `--gemini-dir` instead and
/// REJECTS a set `GEMINI_HOME` (verified against 1.5.15: `session/new` answers
/// `Failed to start Antigravity conversation`). Translating the variable keeps
/// a relocated tree working and keeps the parser (`resolve_gemini_home`) and
/// the CLI pointed at the same directory.
pub fn antigravity_gemini_dir_arg(runtime_env: &BTreeMap<String, String>) -> Option<String> {
    antigravity_gemini_dir_arg_with_inherited(runtime_env, std::env::var_os("GEMINI_HOME"))
}

/// 支持注入父进程 `GEMINI_HOME` 的三态解析：
/// - `runtime_env` 显式设为空串：表示清除，不传 `--gemini-dir`；
/// - `runtime_env` 设为非空值：优先使用该值；
/// - `runtime_env` 未设置：回退到父进程继承的 `GEMINI_HOME`（与历史解析器保持一致）。
///
/// 展开 `~` 时复用 `child_home_dir`，正确处理 `HOME=""` 和 Windows `USERPROFILE`。
pub(crate) fn antigravity_gemini_dir_arg_with_inherited(
    runtime_env: &BTreeMap<String, String>,
    inherited: Option<std::ffi::OsString>,
) -> Option<String> {
    let configured = match runtime_env.get("GEMINI_HOME") {
        Some(value) if value.trim().is_empty() => return None,
        Some(value) => std::ffi::OsString::from(value.trim()),
        None => inherited.filter(|value| !value.to_string_lossy().trim().is_empty())?,
    };
    let home = crate::acp::file_system_runtime::child_home_dir(runtime_env).or_else(dirs::home_dir);
    let resolved = crate::parsers::antigravity::resolve_gemini_home_from_value(
        Some(configured),
        home,
    );
    Some(resolved.to_string_lossy().into_owned())
}

/// 解析本次启动 `agy acp` 实际使用的 Gemini 根目录（与 `--gemini-dir` 规则完全一致）。
///
/// 当 `antigravity_gemini_dir_arg` 传入了显式目录时直接使用该目录；
/// 否则 `agy acp` 默认使用子进程家目录下的 `.gemini`。
pub(crate) fn resolve_antigravity_launch_gemini_home(
    runtime_env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    resolve_antigravity_launch_gemini_home_with_inherited(
        runtime_env,
        std::env::var_os("GEMINI_HOME"),
    )
}

pub(crate) fn resolve_antigravity_launch_gemini_home_with_inherited(
    runtime_env: &BTreeMap<String, String>,
    inherited: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    if let Some(dir) = antigravity_gemini_dir_arg_with_inherited(runtime_env, inherited) {
        return Some(PathBuf::from(dir));
    }
    crate::acp::file_system_runtime::child_home_dir(runtime_env)
        .or_else(dirs::home_dir)
        .map(|home| home.join(".gemini"))
}

/// The environment a real Antigravity launch hands the CLI process.
///
/// Factored out of `connection::launch::build_agent` so the browser-free sign-in flow
/// ([`crate::acp::antigravity_login`]) spawns `agy acp --login`
/// with the SAME environment. That identity is the point: `GEMINI_HOME`
/// decides the CLI's tree, and the panel's `AGY_AUTH_METHOD` decides which
/// credential variables `apply_antigravity_env_policy` lets through — a child
/// with a different environment could sign in successfully and then be read by
/// a launch that filters its credential away.
///
/// Both distribution shapes contribute their declared `env`: the registry's
/// `Binary` entry (the managed copy, which also carries the auto-update opt-out
/// — see `registry::ANTIGRAVITY_DISABLE_AUTO_UPDATE_ENV`) and the `System`
/// shape the entry used to be declared as.
///
/// No scratch directory: the sign-in/sign-out children are short-lived and
/// `agy` is not a self-extracting onefile (see `acp::scratch_dir`).
pub fn antigravity_launch_env(runtime_env: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let registry_env: &[(&'static str, &'static str)] =
        match registry::get_agent_meta(AgentType::Antigravity).distribution {
            AgentDistribution::System { env, .. } => env,
            AgentDistribution::Binary { env, .. } => env,
            _ => &[],
        };
    let mut merged = merge_agent_env(registry_env, runtime_env, None);
    apply_antigravity_env_policy(&mut merged, runtime_env);
    merged
}

/// The auth method ids Antigravity advertises, for callers that must validate a
/// method id before acting on it.
pub fn is_antigravity_auth_method(method_id: &str) -> bool {
    ANTIGRAVITY_AUTH_METHODS.contains(&method_id)
}
