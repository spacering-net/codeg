//! Agent process launch: spawn arguments, environment policies, PATH, preflight, `build_agent`.

use super::*;

/// Injected into the agent process only when the user has opted in — see
/// [`force_command_color_enabled`] for why it is not a default.
///
/// Four variables because no single one reaches the toolchain an agent actually
/// shells out to, and a toggle that leaves the common commands plain is one
/// users reasonably read as broken. Each covers a different half of a decision
/// some tool makes:
///
/// - `CLICOLOR` — the BSD *enable* flag. `CLICOLOR_FORCE` on its own is NOT one:
///   in BSD `ls` the two conditions are separate (`getenv("CLICOLOR")` decides
///   whether color exists at all, `getenv("CLICOLOR_FORCE")` only waives the
///   `isatty` requirement), so forcing without enabling leaves a bare `ls`
///   monochrome. Verified on macOS 26.6: `CLICOLOR_FORCE=1 FORCE_COLOR=1
///   TERM=xterm-256color ls` emits zero escapes; adding `CLICOLOR=1` colors it.
/// - `CLICOLOR_FORCE` — the waiver above, and the convention Go/Rust CLIs
///   (`gh` via go-gh, ripgrep) read as "force". An agent's stdout is a pipe, so
///   without it every `isatty` check answers no.
/// - `FORCE_COLOR` — what Node's `supports-color` reads, and so what `pnpm`,
///   `next`, `eslint`, `vitest` and the rest of the npm toolchain honor. That
///   family ignores both `CLICOLOR*` variables entirely, which is why the
///   toggle used to do nothing for the build command most people run first.
/// - `TERM` — not a color flag, a precondition for the others. BSD `ls` resolves
///   its palette through `tgetent(getenv("TERM"))` and stays monochrome when
///   TERM names nothing, which is the normal case for a codeg launched from
///   Finder rather than from a shell. `supports-color` reads it too, and answers
///   256 colors for a `-256color` suffix where `FORCE_COLOR=1` alone caps at 16.
///
/// `TERM` is the one entry here that OVERRIDES an inherited value rather than
/// filling in a missing one (`merge_agent_env` lists what a launch sets;
/// everything else is inherited). That is deliberate: the agent's stdout is a
/// pipe to codeg and never a terminal, so an inherited `TERM` describes the
/// shell that happened to start codeg — `screen-256color` under tmux, nothing
/// at all under Finder — not anything the agent is attached to. Pinning one
/// known-good entry is what makes the toggle behave the same in a packaged app
/// as in `pnpm tauri dev`. A per-agent env row still outranks all four.
pub(super) const DEFAULT_COMMAND_COLOR_ENV: [(&str, &str); 4] = [
    ("CLICOLOR", "1"),
    ("CLICOLOR_FORCE", "1"),
    ("FORCE_COLOR", "1"),
    ("TERM", "xterm-256color"),
];

/// Whether launches force color out of agent-run commands. Mirrors
/// `SystemTerminalSettings.colorize_command_output`, applied at startup and on
/// every save.
///
/// A process global rather than a handle threaded through the launch path
/// because [`merge_agent_env`] is a sync function with a dozen callers (down to
/// `antigravity_launch_env`, which the settings panel calls with no connection
/// in hand), and it already reads two other ambient sources the same way —
/// `proxy::current_proxy_env_vars` and `prepend_officecli_path`.
pub(super) static FORCE_COMMAND_COLOR: AtomicBool = AtomicBool::new(false);

/// Whether a launch should put [`DEFAULT_COMMAND_COLOR_ENV`] in the agent's
/// environment.
///
/// **Off by default**, which is a behavior change: launches used to force
/// `CLICOLOR_FORCE` unconditionally. The feature it buys is real — codeg
/// preserves ANSI through tool-call output streaming ([`trim_partial_ansi_tail`])
/// so the transcript's `<Terminal>` card renders command output in color — but
/// the cost was paid by everything else in the process tree.
///
/// codeg cannot scope the force to the output it renders. Agents like Claude
/// Code run their bash tool IN-PROCESS, so the commands whose color shows up in
/// the card are not spawned by codeg at all; the only reachable lever is the
/// agent's own environment, which every descendant inherits. So the same
/// variables that color the terminal card also color the output the agent pipes
/// into `jq` — and neither force flag can be vetoed downstream: `CLICOLOR_FORCE`
/// is by ecosystem convention the one color variable `NO_COLOR` cannot override
/// (`gh`, via go-gh, computes `forced || (!disabled && isTTY)`), and
/// `supports-color` reads `FORCE_COLOR` before it reads anything else. `gh pr
/// list --json number` emits ANSI *inside* the JSON, and the parse fails.
///
/// The quieter cost is that the agent captures those escapes into its OWN
/// context: every command it runs spends tokens on escape sequences and risks
/// the model misreading output it needs to parse. That is charged on every turn
/// whether or not anyone looks at the colored card, which is why the default is
/// off rather than on-with-an-escape-hatch.
///
/// Users who want the colored transcript turn it on in General Settings. A
/// per-agent row still wins over every variable this injects — `runtime_env`
/// outranks these defaults in [`merge_agent_env`] — so one agent can be exempted
/// while the toggle stays on globally. Exempt it with EMPTY values, not `0`: the
/// BSD pair is presence-checked (`CLICOLOR_FORCE=0` still reads as forced —
/// verified on macOS 26.6), and an empty value is what the spawn layer turns
/// into `env_remove`, the same convention `child_env_value` documents in
/// [`crate::acp::file_system_runtime`].
pub fn force_command_color_enabled() -> bool {
    FORCE_COMMAND_COLOR.load(Ordering::Relaxed)
}

/// Point live launches at the current setting. Called once at startup from the
/// persisted row and again on every save, so an already-running app picks the
/// change up on its next connection without a restart.
pub fn set_force_command_color(enabled: bool) {
    FORCE_COMMAND_COLOR.store(enabled, Ordering::Relaxed);
}

/// Runtime-env keys that carry a launch setting codeg itself acts on rather
/// than a variable for the agent: in the env so a change to them counts as a
/// config change, kept out of the child's. Each is set only for kinds whose
/// driver or dialect acts on it and drops it
/// ([`crate::acp::claude_model_picker::LAUNCH_KEY`],
/// [`crate::agents::home_view::LAUNCH_KEY`]), so [`merge_agent_env`] passes
/// them through.
pub(super) const LAUNCH_ONLY_PREFIX: &str = "CODEG_LAUNCH_";

pub fn is_launch_only_key(key: &str) -> bool {
    key.starts_with(LAUNCH_ONLY_PREFIX)
}

/// The env an ACP spawn gives the agent process from its instance's launch:
/// `launch.env_remove` taken out of what it inherits, then `launch.env_set`
/// on top, in the single-map form the rest of the spawn reads
/// ([`merge_agent_env`]; an empty value removes the variable, which
/// `acp::agent_process` applies). A name in both is set: removal runs first.
///
/// `launch.args` stay off an ACP spawn's command line. The resolver gives
/// arguments of an instance's own only to native kinds (a Codex shadow group
/// member's `-c` provider pick, a Pi sharer's `--session-dir`), and those
/// belong on the native CLI that kind's driver starts; the Claude, Codex and
/// Pi ACP adapters that still launch here are being removed, not taught them
/// (`-c` never rides codex-acp). An ACP kind's launch carries none.
pub(super) fn acp_spawn_env(
    launch: &codeg_protocol::agent::ResolvedLaunch,
) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = launch
        .env_remove
        .iter()
        .map(|name| (name.clone(), String::new()))
        .collect();
    for (name, value) in &launch.env_set {
        env.insert(name.clone(), value.clone());
    }
    env
}

/// `scratch` is the per-launch temp directory from
/// [`crate::acp::scratch_dir`], or `None` when isolation is off, is not applied
/// to this agent on this platform, or the directory could not be created (then
/// the child inherits the ambient temp dir, exactly as it did before).
pub(crate) fn merge_agent_env(
    env: &[(&'static str, &'static str)],
    runtime_env: &BTreeMap<String, String>,
    scratch: Option<&Path>,
) -> Vec<(String, String)> {
    merge_agent_env_with_color(force_command_color_enabled(), env, runtime_env, scratch)
}

/// [`merge_agent_env`] with the color decision handed in.
///
/// Split out so tests can choose the color decision: the setting lives in a
/// process global, and a test that wrote it would silently race every other
/// test in this module that merges an env.
pub(super) fn merge_agent_env_with_color(
    force_color: bool,
    env: &[(&'static str, &'static str)],
    runtime_env: &BTreeMap<String, String>,
    scratch: Option<&Path>,
) -> Vec<(String, String)> {
    // Env var order is not semantically meaningful; use map overwrite semantics
    // to keep precedence while avoiding repeated O(n) scans.
    let mut merged = BTreeMap::<String, String>::new();

    if force_color {
        for (key, value) in DEFAULT_COMMAND_COLOR_ENV {
            merged.insert(key.to_string(), value.to_string());
        }
    }

    for (key, value) in env {
        merged.insert((*key).to_string(), (*value).to_string());
    }

    for (key, value) in runtime_env {
        merged.insert(key.clone(), value.clone());
    }

    for (key, value) in proxy::current_proxy_env_vars() {
        merged.insert(key, value);
    }
    proxy::add_no_proxy_to_launch_env(&mut merged, &proxy::current_no_proxy_env_vars());

    // Ensure agent-invoked `officecli …` (from an enabled office skill) resolves
    // even when codeg installed the binary outside the user's shell PATH — the
    // Windows self-managed dir, or `~/.local/bin` under a GUI launch.
    prepend_officecli_path(&mut merged);
    prepend_own_cli_path(&mut merged);

    // LAST, after `runtime_env`, and that ordering is the whole fix rather than
    // a style choice. A self-extracting agent binary resolves its unpack
    // location from `TMP` before `TEMP` (Windows `GetTempPathW`), so leaving a
    // per-agent `env_json` `TMP` in place would send a 1.17 GB extraction
    // wherever that points while codeg cheerfully deleted an empty scratch
    // directory and reported the leak fixed. Users who want the churn on
    // another volume set `CODEG_ACP_TMP_ROOT`; users who want the old
    // pass-through wholesale set `CODEG_ACP_TMP_ISOLATION=0`.
    if let Some(dir) = scratch {
        crate::acp::scratch_dir::apply_to_env(&mut merged, dir);
    }

    merged.into_iter().collect()
}

/// Whether a Cursor launch gets the root `--force` (Run Everything) flag, from
/// the panel's `CURSOR_FORCE` knob.
///
/// The knob is TRI-state on purpose. It used to be written as "1" for on and
/// *deleted* for off, which made "the user chose Ask" indistinguishable from
/// "never configured" — and since the panel rendered the missing key as Run
/// Everything while this function rendered it as Ask, the switch showed one
/// thing and the session did another. Off is now written as an explicit "0",
/// and both sides read the same rule: unset means Ask.
///
/// Unset resolving to Ask (not Run Everything) is deliberate. It is what every
/// Cursor session has actually been doing all along, so no existing install
/// silently loses its confirmation prompts; `--force` also turns cursor's own
/// sandbox off (`approvalMode: unrestricted` → `insecure_none`), which is not
/// something to switch on for someone who never asked.
pub fn cursor_force_enabled(value: Option<&str>) -> bool {
    let Some(value) = value.map(str::trim) else {
        return false;
    };
    value == "1" || value.eq_ignore_ascii_case("true")
}

/// The Kiro panel's permission-mode knob (see `acp::dialect::kiro`'s
/// `launch_args`).
pub const KIRO_TRUST_ALL_TOOLS_ENV: &str = "KIRO_TRUST_ALL_TOOLS";

/// Whether the knob asks for `--trust-all-tools`. Same reading as
/// [`cursor_force_enabled`]: `"1"` / `"true"` turn it on; unset, `"0"` and
/// anything unrecognized leave the CLI asking — the safe side.
pub fn kiro_trust_all_tools_enabled(value: Option<&str>) -> bool {
    cursor_force_enabled(value)
}

/// The API-key variable cursor-agent reads ahead of `CURSOR_API_KEY` (from
/// 2026.11.30-6facbbb; see `apply_cursor_env_policy` in
/// `crate::acp::dialect::cursor`).
pub const CURSOR_GROK_API_KEY_ENV: &str = "GROK_BUILD_API_KEY";

/// Turn an adapter's predicted follow-up prompt off for a connection nobody
/// types into. `prompt_suggestions` is `SessionState.wants_prompt_suggestions`.
///
/// deepseek-acp (0.14.0) predicts the user's next prompt after every turn that
/// ends normally, one more model call each, which codeg offers in the empty
/// composer (`AcpEvent::PromptSuggestion`). An automation run, a chat-channel
/// bot, a `codeg-cli` run and a one-shot generation have no composer. The
/// adapter has no per-session switch, only a variable (its dialect's,
/// `prompt_suggestions_env`), so it is set for its whole process, after the
/// user's environment: a user's `true` cannot bring back a call whose answer
/// nothing shows. A connection that composes leaves the variable as the user
/// set it, and a user's `false` keeps the prediction off everywhere.
pub(super) fn apply_prompt_suggestion_env_policy(
    agent_type: AgentType,
    merged: &mut Vec<(String, String)>,
    prompt_suggestions: bool,
) {
    let Some(key) = crate::acp::dialect::dialect_for(agent_type).prompt_suggestions_env() else {
        return;
    };
    if prompt_suggestions {
        return;
    }
    merged.retain(|(k, _)| k != key);
    merged.push((key.to_string(), "false".to_string()));
}

/// Prepend `dir` to the PATH entry of `env`, seeding from `fallback_path` when
/// `env` has no PATH key of its own. Removes any pre-existing PATH key first
/// (case-insensitively when `windows`, since Windows env keys are
/// case-insensitive) so the result has exactly one PATH entry — otherwise a
/// differently-cased duplicate (e.g. an inherited `Path` plus an inserted
/// `PATH`) could clobber the injected value when the child `Command` applies
/// them. Pure (no env/fs access) so it is unit-tested for both platforms.
pub(super) fn prepend_dir_to_path_env(
    env: &mut BTreeMap<String, String>,
    dir: &str,
    fallback_path: &str,
    windows: bool,
) {
    let sep = if windows { ';' } else { ':' };
    // Collect every PATH-ish key. `BTreeMap` iterates sorted, so when several
    // differently-cased keys exist (e.g. both `Path` and `PATH`), the last is
    // the one the child `Command` applies last — i.e. the effective value under
    // Windows' case-insensitive env. Remove all of them so exactly one PATH
    // entry remains; a stale duplicate could otherwise overwrite the injected
    // value when the child applies them in order.
    let matching: Vec<String> = env
        .keys()
        .filter(|k| {
            if windows {
                k.eq_ignore_ascii_case("PATH")
            } else {
                k.as_str() == "PATH"
            }
        })
        .cloned()
        .collect();
    let mut existing_val: Option<String> = None;
    for k in &matching {
        existing_val = env.remove(k);
    }
    let existing_val = existing_val.unwrap_or_else(|| fallback_path.to_string());
    let new_path = if existing_val.is_empty() {
        dir.to_string()
    } else {
        format!("{dir}{sep}{existing_val}")
    };
    // Reuse the effective (last-sorted) key's casing when present; otherwise
    // default to the platform-conventional name (`Path` on Windows, `PATH` on Unix).
    let key = matching
        .into_iter()
        .next_back()
        .unwrap_or_else(|| if windows { "Path" } else { "PATH" }.to_string());
    env.insert(key, new_path);
}

/// Prepend an agent's own installer directories (see
/// [`registry::binary_system_dirs`]) to a merged env's PATH.
///
/// Operates on the merged `Vec` rather than inside [`merge_agent_env`] because
/// it is the one PATH contributor that depends on WHICH agent is launching,
/// and `merge_agent_env` is deliberately agent-agnostic (it is also called from
/// the settings panel, with no agent process in hand).
pub(crate) fn prepend_agent_install_dirs_path(env: &mut Vec<(String, String)>, agent_type: AgentType) {
    // The dirs are the vendor's own install locations, so a custom agent that
    // launches that vendor's CLI needs them for the same reason the built-in
    // does: to find itself when it re-execs.
    let dirs = registry::binary_system_dirs(crate::acp::agent_family::builtin_family(agent_type));
    if dirs.is_empty() {
        return;
    }
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let fallback = std::env::var("PATH").unwrap_or_default();
    let mut map: BTreeMap<String, String> = std::mem::take(env).into_iter().collect();
    // Reverse, because each pass prepends: walking `[a, b]` forwards would
    // leave `b` ahead of `a` and quietly invert the registry's declared
    // precedence the first time an agent lists two directories.
    for dir in dirs.iter().rev() {
        let joined = home.join(dir);
        if !joined.is_dir() {
            continue;
        }
        prepend_dir_to_path_env(
            &mut map,
            &joined.to_string_lossy(),
            &fallback,
            cfg!(windows),
        );
    }
    *env = map.into_iter().collect();
}

/// Prepend codeg's known OfficeCLI install dir to `env`'s PATH when officecli is
/// installed there but not yet on the live PATH (see
/// `officecli::officecli_agent_path_dir`). Applied to both the agent process
/// env (`merge_agent_env`) and the ACP terminal runtime's base env, so an
/// agent-invoked `officecli` resolves whether the agent execs it directly or
/// runs it through the client `terminal/create` tool. PATH-only: never forwards
/// model/API secrets.
pub(super) fn prepend_officecli_path(env: &mut BTreeMap<String, String>) {
    if let Some(dir) = crate::commands::officecli::officecli_agent_path_dir() {
        let fallback = std::env::var("PATH").unwrap_or_default();
        prepend_dir_to_path_env(env, &dir.to_string_lossy(), &fallback, cfg!(windows));
    }
}

/// Prepend the directory of codeg's own `codeg-cli` (`cli_run::shim`) to a
/// merged env's PATH — the process's PATH already starts with it, but an
/// agent's own env may set PATH outright. PATH-only, like the above.
pub(super) fn prepend_own_cli_path(env: &mut BTreeMap<String, String>) {
    if let Some(dir) = crate::cli_run::shim::path_dir() {
        let fallback = std::env::var("PATH").unwrap_or_default();
        prepend_dir_to_path_env(env, &dir.to_string_lossy(), &fallback, cfg!(windows));
    }
}

/// `line` up to the `accounts` of an `auth/status` answer or update, which
/// name people. Whatever follows goes with them, so a line that is no JSON of
/// its own (an adapter's log quoting the message, escaped) is covered too.
pub(super) fn without_accounts(line: &str) -> std::borrow::Cow<'_, str> {
    match line.find("\"accounts") {
        Some(at) => format!("{}<accounts redacted>", &line[..at]).into(),
        None => line.into(),
    }
}

/// Build the `with_debug` callback for a spawned agent.
///
/// stderr does double duty: it is tee'd to `tracing::debug!` (historical
/// behavior, invisible at the default `Info` level) AND pushed into
/// `stderr_tail`, an in-memory ring buffer that survives regardless of the log
/// level. The buffer is what a silent-`EndTurn` diagnosis reads from — see
/// [`crate::acp::stderr_tail`]. stdin/stdout are NEVER buffered: they carry
/// JSON-RPC traffic including prompt text and file contents. Neither the log
/// nor the buffer gets the accounts of a sign-in status ([`without_accounts`]).
pub(crate) fn agent_debug_callback(
    agent_name: String,
    stderr_tail: Arc<StderrTail>,
    stdio_debug_enabled: bool,
) -> impl Fn(&str, crate::acp::agent_process::LineDirection) + Send + Sync + 'static {
    move |line, dir| {
        let line = without_accounts(line);
        let line = line.as_ref();
        let (tag, enabled) = match dir {
            crate::acp::agent_process::LineDirection::Stderr => {
                stderr_tail.push(line);
                ("stderr", true)
            }
            crate::acp::agent_process::LineDirection::Stdout => ("stdout", stdio_debug_enabled),
            crate::acp::agent_process::LineDirection::Stdin => ("stdin", stdio_debug_enabled),
        };
        if !enabled {
            return;
        }
        const MAX: usize = 256;
        if line.len() > MAX {
            let head = line
                .char_indices()
                .take_while(|(i, _)| *i < MAX)
                .last()
                .map(|(i, c)| i + c.len_utf8())
                .unwrap_or(MAX);
            tracing::debug!(target: "codeg_lib::acp::connection", 
                "[ACP][{agent_name}][{tag}] {}... <truncated {} bytes>",
                &line[..head],
                line.len() - head
            );
        } else {
            tracing::debug!(target: "codeg_lib::acp::connection", "[ACP][{agent_name}][{tag}] {line}");
        }
    }
}

/// Whether `args` already pass `flag`, in either spelling a CLI accepts:
/// `--flag [value]` or `--flag=value`.
pub(crate) fn args_carry_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|arg| {
        arg == flag
            || arg
                .strip_prefix(flag)
                .is_some_and(|rest| rest.starts_with('='))
    })
}

/// The value a recipe pins for `flag`, as `--flag value` or `--flag=value`.
/// The LAST occurrence, which is the one the CLI acts on.
pub(crate) fn recipe_flag_value(args: &[&str], flag: &str) -> Option<String> {
    let prefix = format!("{flag}=");
    args.iter().enumerate().rev().find_map(|(index, arg)| {
        if *arg == flag {
            args.get(index + 1).map(|value| (*value).to_string())
        } else {
            arg.strip_prefix(prefix.as_str()).map(str::to_string)
        }
    })
}

/// The variables a launch's codeg-side knobs are read from.
///
/// For a built-in that is its settings row (`runtime_env`), unchanged. A custom
/// agent's owner writes variables in two places — the recipe's own `env` and
/// the settings row — and both reach the child, so its knobs are read from both
/// (the row wins, as it does in the child's environment).
///
/// The family's dialect then adjusts the map (`AcpDialect::launch_knobs`):
/// Antigravity's names the tree the launch really opens as `GEMINI_HOME`.
pub(super) fn launch_knob_env<'a>(
    agent_type: AgentType,
    family: AgentType,
    distribution: &AgentDistribution,
    runtime_env: &'a BTreeMap<String, String>,
) -> std::borrow::Cow<'a, BTreeMap<String, String>> {
    if !agent_type.is_custom() {
        return std::borrow::Cow::Borrowed(runtime_env);
    }
    let (env, args): (&[(&str, &str)], &[&str]) = match distribution {
        AgentDistribution::Npx { env, args, .. }
        | AgentDistribution::Binary { env, args, .. }
        | AgentDistribution::Uvx { env, args, .. }
        | AgentDistribution::System { env, args, .. } => (env, args),
        // Only a built-in is native, and those returned above.
        AgentDistribution::Native { .. } => (&[], &[]),
    };
    let mut knobs: BTreeMap<String, String> = env
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect();
    knobs.extend(
        runtime_env
            .iter()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    crate::acp::dialect::dialect_for_family(family).launch_knobs(args, &mut knobs);
    std::borrow::Cow::Owned(knobs)
}

/// The prediction switch the `npx` branch sets for every DeepSeek launch, for a
/// CUSTOM agent that reaches the same adapter through a `Binary`, `System` or
/// `uvx` recipe (no built-in ships that way, so built-ins are untouched).
pub(super) fn apply_custom_adapter_env_policy(
    agent_type: AgentType,
    family: AgentType,
    merged: &mut Vec<(String, String)>,
    prompt_suggestions: bool,
) {
    if !agent_type.is_custom() {
        return;
    }
    apply_prompt_suggestion_env_policy(family, merged, prompt_suggestions);
}

/// Claude Code, Codex and Pi run on their native drivers: there is no ACP
/// command to build for them.
fn runs_natively(name: &str) -> AcpError {
    AcpError::protocol(format!("{name} runs on its native driver, not over ACP"))
}

/// Build an AcpAgent from registry metadata.
pub(super) async fn build_agent(
    agent_type: AgentType,
    runtime_env: &BTreeMap<String, String>,
    cwd: &Path,
    stderr_tail: &Arc<StderrTail>,
    scratch: Option<&Path>,
    prompt_suggestions: bool,
) -> Result<AcpAgent, AcpError> {
    // Extension seam (§3.3): an extension's agent starts from the command its
    // declaration was prepared into (`ext_agent`), never through the registry
    // lookups and the PATH / cache fallbacks below.
    if agent_type.is_extension_agent() {
        return crate::acp::ext_agent::build_extension_agent(
            agent_type,
            runtime_env,
            cwd,
            stderr_tail,
            scratch,
            prompt_suggestions,
        )
        .await;
    }
    // A conversation can outlive the custom-agent definition it was started
    // with (the user deleted it in settings). `get_agent_meta` cannot report
    // that — it is infallible — so it hands back a placeholder with an empty
    // command. Catch it here, before we try to spawn nothing and surface an
    // opaque ENOENT.
    if let Some(id) = agent_type.custom_id() {
        if !crate::acp::custom_registry::is_registered(id) {
            return Err(AcpError::SdkNotInstalled(format!(
                "The custom agent \"{id}\" is no longer registered. Re-add it in Settings → Agents to use this conversation."
            )));
        }
    }
    let meta = registry::get_agent_meta(agent_type);
    debug_assert_eq!(meta.agent_type, agent_type);
    // Which built-in CLI this launch runs. For a built-in that is `agent_type`
    // itself; for a custom agent it is the product its recipe launches (see
    // `acp::agent_family`) — the only thing that lets the codeg-side knobs in
    // its env_json (a panel flag, a policy, an extra argument) take effect.
    // Everything that identifies the AGENT — cache and scratch directories,
    // transcripts, settings rows, metadata — keeps using `agent_type`.
    let family = crate::acp::agent_family::builtin_family(agent_type);
    // Where this launch's knobs are read from: `runtime_env` itself for a
    // built-in, the recipe's env plus the row for a custom agent (see
    // `launch_knob_env`).
    let knob_env = launch_knob_env(agent_type, family, &meta.distribution, runtime_env);
    let knob_env: &BTreeMap<String, String> = &knob_env;
    // The launch as the dialect sees it. Each branch below asks it first and
    // runs the agents' own code only where it declined.
    let dialect = crate::acp::dialect::dialect_for_family(family);
    let dialect_launch = crate::acp::dialect::Launch {
        agent: agent_type,
        family,
        channel: match &meta.distribution {
            AgentDistribution::Npx { .. } => crate::acp::dialect::LaunchChannel::Npx,
            AgentDistribution::Binary { .. } => crate::acp::dialect::LaunchChannel::Binary,
            AgentDistribution::Uvx { .. } => crate::acp::dialect::LaunchChannel::Uvx,
            AgentDistribution::System { .. } => crate::acp::dialect::LaunchChannel::System,
            AgentDistribution::Native { .. } => return Err(runs_natively(meta.name)),
        },
        knob_env,
        runtime_env,
        cwd,
    };

    let agent = match meta.distribution {
        AgentDistribution::Npx { cmd, args, env, .. } => {
            let mut merged_env = merge_agent_env(env, runtime_env, scratch);
            let prepared = match dialect.prepare_launch(&dialect_launch, &mut merged_env) {
                Some(prepare) => Some(prepare.await?),
                None => None,
            };
            let mut launch_prep = prepared.unwrap_or_default();
            apply_prompt_suggestion_env_policy(family, &mut merged_env, prompt_suggestions);
            dialect.launch_env(&dialect_launch, &mut merged_env);
            prepend_agent_install_dirs_path(&mut merged_env, agent_type);
            let mut parts: Vec<String> = Vec::new();
            for (k, v) in &merged_env {
                parts.push(format!("{k}={v}"));
            }
            let resolved_command =
                crate::commands::acp::resolve_npx_command_for(agent_type, cmd).await;
            let bridge_command = resolved_command
                .as_ref()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| {
                    // Never the bare `qoder` outside Windows: on PATH it can
                    // be Qoder IDE (see `npx_command_name`).
                    let cmd = crate::commands::acp::npx_command_name(agent_type, cmd);
                    crate::process::normalized_program(cmd)
                        .to_string_lossy()
                        .to_string()
                });
            // The program the dialect runs instead of the bridge command.
            let dialect_program = dialect
                .launch_program(
                    &dialect_launch,
                    &mut launch_prep,
                    &bridge_command,
                    resolved_command.as_deref(),
                    &merged_env,
                )
                .transpose()?;
            if let Some(program) = dialect_program {
                parts.extend(program);
            } else {
                parts.push(bridge_command);
            }
            // Root-level flags the dialect puts BEFORE the recipe's own
            // arguments (Grok's, ahead of its `agent stdio` subcommand).
            if let Some(root_args) = dialect.launch_root_args(&dialect_launch, args) {
                parts.extend(root_args);
            }
            let mut recipe_args: Vec<String> = args.iter().map(|a| (*a).to_string()).collect();
            dialect.launch_args(&dialect_launch, &mut recipe_args);
            for a in recipe_args {
                parts.push(a);
            }
            let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
            let agent_name = meta.name.to_string();
            let tail = Arc::clone(stderr_tail);
            AcpAgent::from_args(&refs)
                .map(|a| {
                    // `false`: this branch never logged stdin/stdout, and the
                    // shared callback must not quietly widen that. Only the
                    // Binary branch opts into the CODEG_ACP_DEBUG stdio dump.
                    a.with_debug(agent_debug_callback(agent_name, tail, false))
                })
                .map_err(|e| AcpError::SpawnFailed(e.to_string()))
        }
        AgentDistribution::Binary {
            version: registry_version,
            cmd,
            args,
            env,
            platforms,
            ..
        } => {
            let platform = registry::current_platform();
            let _ = platforms
                .iter()
                .find(|p| p.platform == platform)
                .ok_or_else(|| {
                    AcpError::PlatformNotSupported(format!(
                        "{} is not available on {platform}",
                        meta.name
                    ))
                })?;

            // Session-page connect must never trigger a download. Use
            // the best cached version available (tolerates users on
            // older-but-still-working binaries); return SdkNotInstalled
            // only when nothing is cached, so the frontend can prompt
            // the user to install it from the Agent Settings page.
            //
            // With nothing cached, every binary agent falls back to a
            // user-installed CLI on PATH (e.g. `cursor-agent` from the
            // official install script, a brew `opencode`, or the user's
            // own install of a custom tool) before giving up — mirroring
            // the Uvx `system_cmd` fallback.
            //
            // INVARIANT: the substring "is not installed" is matched
            // verbatim by the frontend catch block in
            // `src/contexts/acp-connections-context.tsx` to surface a
            // localized install prompt. Do not change the wording.
            let cached =
                crate::acp::binary_cache::find_best_cached_binary_for_agent(agent_type, cmd)?;
            let (binary_path, cached_version) = match cached {
                Some((path, cached_version)) => {
                    if cached_version == registry_version {
                        tracing::info!(target: "codeg_lib::acp::connection", 
                            "[ACP][{}] Using cached binary {cached_version}",
                            meta.name
                        );
                    } else {
                        tracing::info!(target: "codeg_lib::acp::connection", 
                            "[ACP][{}] Using cached binary {cached_version} (registry recommends {registry_version})",
                            meta.name
                        );
                    }
                    (path, Some(cached_version))
                }
                None => {
                    let system =
                        crate::commands::acp::resolve_system_agent_binary_for(agent_type, cmd)
                        .ok_or_else(|| {
                            AcpError::SdkNotInstalled(format!(
                                "{} is not installed. Please install it in Agent Settings.",
                                meta.name
                            ))
                        })?;
                    tracing::info!(target: "codeg_lib::acp::connection", 
                        "[ACP][{}] No cached binary; using system {} from PATH",
                        meta.name,
                        system.display()
                    );
                    (system, None)
                }
            };

            let binary_str = binary_path.to_string_lossy().to_string();
            let binary_size = std::fs::metadata(&binary_path)
                .map(|m| m.len())
                .unwrap_or(0);
            let mut server = McpServerStdio::new(meta.name, &binary_str);
            let mut cmd_args: Vec<String> = args.iter().map(|a| (*a).to_string()).collect();
            dialect.launch_args(&dialect_launch, &mut cmd_args);
            // A binary that is found but cannot run this connection is refused
            // here, with the way out (OpenCode's dialect refuses a 1.x build of
            // the built-in agent, which codeg configures in OpenCode 2's terms).
            if let Some(check) = dialect.check_launch(
                &dialect_launch,
                &binary_path,
                cached_version.as_deref(),
                registry_version,
            ) {
                check.await?;
            }
            let cmd_args_for_log = cmd_args.clone();
            if !cmd_args.is_empty() {
                server = server.args(cmd_args);
            }
            let mut merged_env = merge_agent_env(env, runtime_env, scratch);
            // codeg launches the binary by absolute path, so this is not about
            // finding it — it is about the agent finding ITSELF. An agent that
            // re-execs its own CLI for a subtask looks it up on PATH, and a
            // desktop launch never inherits the shell rc line the vendor's
            // installer appended.
            prepend_agent_install_dirs_path(&mut merged_env, agent_type);
            apply_custom_adapter_env_policy(
                agent_type,
                family,
                &mut merged_env,
                prompt_suggestions,
            );
            dialect.launch_env(&dialect_launch, &mut merged_env);
            let env_key_list: Vec<&str> = merged_env.iter().map(|(k, _)| k.as_str()).collect();
            if !merged_env.is_empty() {
                let env_vars: Vec<agent_client_protocol::schema::v1::EnvVariable> = merged_env
                    .iter()
                    .map(|(k, v)| agent_client_protocol::schema::v1::EnvVariable::new(k, v))
                    .collect();
                server = server.env(env_vars);
            }
            // Spawn-time diagnostic dump: binary identity, args, and env
            // key list (values omitted — they may contain API keys). If
            // the connection hangs later, these lines pin down exactly
            // which binary was invoked and how.
            tracing::info!(target: "codeg_lib::acp::connection", 
                "[ACP][{}] binary_path={} size={} platform={} args={:?} env_keys={:?}",
                meta.name,
                binary_str,
                binary_size,
                registry::current_platform(),
                cmd_args_for_log,
                env_key_list
            );

            // Stdio logging policy:
            // - stderr is always on: it's the agent's own diagnostic
            //   output (ANSI log lines) and does not contain user data.
            // - stdin / stdout carry JSON-RPC traffic that includes
            //   prompt text, tool-call arguments, file read/write
            //   contents, and permission-response payloads — all of
            //   which may contain API keys pasted by users or file
            //   contents the agent is editing. They are gated behind
            //   the `CODEG_ACP_DEBUG=1` env var so production builds
            //   don't persist user content into OS-level log files
            //   (Console.app on macOS, journald on Linux).
            // - Max line length is kept short so what does get logged
            //   captures the JSON-RPC envelope (method, id) rather
            //   than large payload bodies.
            let stdio_debug_enabled = std::env::var("CODEG_ACP_DEBUG")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            let agent_name = meta.name.to_string();
            let tail = Arc::clone(stderr_tail);
            Ok(
                AcpAgent::new(agent_client_protocol::schema::v1::McpServer::Stdio(server)).with_debug(
                    agent_debug_callback(agent_name, tail, stdio_debug_enabled),
                ),
            )
        }
        AgentDistribution::Uvx {
            package,
            cmd,
            args,
            env,
            python,
            system_cmd,
            ..
        } => {
            // The knob handling every other branch does, which this one used to
            // skip entirely: a Python agent (fast-agent, goose, …) got its env
            // passed through but never the flags or policies codeg reads out of
            // it. No built-in ships through uvx today, so `family` here is a
            // custom agent's CLI identity (or the custom agent itself).
            let mut merged_env = merge_agent_env(env, runtime_env, scratch);
            dialect.launch_env(&dialect_launch, &mut merged_env);
            apply_custom_adapter_env_policy(
                agent_type,
                family,
                &mut merged_env,
                prompt_suggestions,
            );
            prepend_agent_install_dirs_path(&mut merged_env, agent_type);
            let mut parts: Vec<String> = Vec::new();
            for (k, v) in &merged_env {
                parts.push(format!("{k}={v}"));
            }
            if let Some(uvx_path) = crate::commands::acp::resolve_uvx_command() {
                // Primary: `uvx [--python <ver>] --from <pinned package> <entry
                // script>`. uvx fetches + caches the pinned package on first use;
                // the `--python` pin keeps it on an interpreter the agent
                // supports (see the registry `python` field).
                parts.push(uvx_path.to_string_lossy().to_string());
                parts.extend(crate::commands::acp::uvx_python_args(python));
                parts.push("--from".into());
                parts.push(package.to_string());
                parts.push(cmd.to_string());
                let mut recipe_args: Vec<String> = args.iter().map(|a| (*a).to_string()).collect();
                dialect.launch_args(&dialect_launch, &mut recipe_args);
                for a in recipe_args {
                    parts.push(a);
                }
            } else if let Some((sys_path, sys_args)) = system_cmd.and_then(|(c, a)| {
                crate::commands::acp::resolve_command_on_path(c).map(|path| (path, a))
            }) {
                // Fallback: the agent's own CLI is already on PATH, installed
                // via pipx / `uv tool install` / an official installer rather
                // than provisioned through uvx.
                tracing::warn!(target: "codeg_lib::acp::connection", 
                    "[ACP][{}] uvx unavailable; falling back to system command {:?}",
                    meta.name, sys_path
                );
                // `system_cmd` is a complete launch recipe for the PATH binary;
                // the uvx entry-script `args` don't necessarily apply to it.
                parts.push(sys_path.to_string_lossy().to_string());
                let mut recipe_args: Vec<String> =
                    sys_args.iter().map(|a| (*a).to_string()).collect();
                dialect.launch_args(&dialect_launch, &mut recipe_args);
                for a in recipe_args {
                    parts.push(a);
                }
            } else {
                // INVARIANT: the substring "is not installed" is matched
                // verbatim by the frontend catch block in
                // `src/contexts/acp-connections-context.tsx` to surface a
                // localized install prompt. Do not change the wording.
                return Err(AcpError::SdkNotInstalled(format!(
                    "{} is not installed. Please install it in Agent Settings.",
                    meta.name
                )));
            }
            let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
            let agent_name = meta.name.to_string();
            let tail = Arc::clone(stderr_tail);
            AcpAgent::from_args(&refs)
                .map(|a| {
                    // `false` for the same reason as the Npx branch above.
                    a.with_debug(agent_debug_callback(agent_name, tail, false))
                })
                .map_err(|e| AcpError::SpawnFailed(e.to_string()))
        }
        AgentDistribution::System { cmd, args, env, .. } => {
            // Nothing is ever cached for a system agent, so the user's own
            // install is the only candidate — resolved the same way the Binary
            // branch's fallback resolves one (PATH, `~/.local/bin`, the
            // vendor's installer dirs), because a desktop app launched from
            // Finder or the Dock rarely inherits the PATH line the vendor's
            // installer appended to the shell rc.
            //
            // INVARIANT: the substring "is not installed" is matched verbatim
            // by the frontend catch block in
            // `src/contexts/acp-connections-context.tsx` to surface a
            // localized install prompt. Do not change the wording.
            let binary_path =
                crate::commands::acp::resolve_system_agent_binary_for(agent_type, cmd)
                    .ok_or_else(|| {
                        AcpError::SdkNotInstalled(format!(
                            "{} is not installed. Please install it in Agent Settings.",
                            meta.name
                        ))
                    })?;
            let binary_str = binary_path.to_string_lossy().to_string();
            let mut cmd_args: Vec<String> = args.iter().map(|a| (*a).to_string()).collect();
            // The family's knob flags (Kiro's `--trust-all-tools`, say).
            dialect.launch_args(&dialect_launch, &mut cmd_args);
            let mut merged_env = merge_agent_env(env, runtime_env, scratch);
            prepend_agent_install_dirs_path(&mut merged_env, agent_type);
            apply_custom_adapter_env_policy(
                agent_type,
                family,
                &mut merged_env,
                prompt_suggestions,
            );
            // The family's credential policy (Antigravity's: the panel's auth
            // method decides which credential the CLI may see, and
            // `GEMINI_HOME` is dropped for `--gemini-dir`).
            dialect.launch_env(&dialect_launch, &mut merged_env);
            let mut server = McpServerStdio::new(meta.name, &binary_str);
            if !cmd_args.is_empty() {
                server = server.args(cmd_args.clone());
            }
            let env_key_list: Vec<&str> = merged_env.iter().map(|(k, _)| k.as_str()).collect();
            // Same spawn-time dump as the Binary branch: which binary, which
            // args, which env KEYS (never values — they may hold API keys).
            tracing::info!(target: "codeg_lib::acp::connection", 
                "[ACP][{}] system binary_path={} args={:?} env_keys={:?}",
                meta.name,
                binary_str,
                cmd_args,
                env_key_list
            );
            if !merged_env.is_empty() {
                let env_vars: Vec<agent_client_protocol::schema::v1::EnvVariable> = merged_env
                    .iter()
                    .map(|(k, v)| agent_client_protocol::schema::v1::EnvVariable::new(k, v))
                    .collect();
                server = server.env(env_vars);
            }
            // stdin/stdout carry user content; dumped only under
            // CODEG_ACP_DEBUG, exactly like the Binary branch.
            let stdio_debug_enabled = std::env::var("CODEG_ACP_DEBUG")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            let agent_name = meta.name.to_string();
            let tail = Arc::clone(stderr_tail);
            Ok(
                AcpAgent::new(agent_client_protocol::schema::v1::McpServer::Stdio(server)).with_debug(
                    agent_debug_callback(agent_name, tail, stdio_debug_enabled),
                ),
            )
        }
        AgentDistribution::Native { .. } => Err(runs_natively(meta.name)),
    }?;

    // Run the agent subprocess in the session's working directory rather than
    // codeg's own process cwd (a desktop app launched from the Dock often
    // inherits "/"). A coding agent belongs in its project root. This is
    // required for Hermes, whose local terminal backend force-exports
    // TERMINAL_CWD = os.getcwd() at import (clobbering any inherited value)
    // and reports that as the agent's "Current working directory" in its
    // system prompt — without pinning it would believe it lives in "/". For
    // agents that already use the ACP session/new cwd this is a harmless
    // alignment (process cwd == session cwd). Guard on an existing directory
    // so a not-yet-created working_dir (e.g. a worktree path) can't make the
    // spawn fail.
    let agent = if cwd.is_dir() {
        agent.with_current_dir(cwd)
    } else {
        agent
    };
    Ok(agent)
}
