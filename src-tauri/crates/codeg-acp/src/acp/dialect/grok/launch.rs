//! Grok's launch: its root-level flags and its credential policy.

use std::collections::BTreeMap;

use crate::acp::dialect::Launch;

/// Grok's root-level launch flags, which go BEFORE its `agent stdio`
/// subcommand (which rejects them):
///  - `--no-auto-update`: codeg owns the pinned version, so suppress the CLI's
///    background self-update (it would drift off the pin and can break the ACP
///    contract). Config twin: `[cli].auto_update = false`.
///  - `--permission-mode <value>`: grok's real permission enum
///    (default/acceptEdits/auto/dontAsk/bypassPermissions/plan), read from the
///    Grok panel's `[ui].permission_mode`. Only passed for a mode other than
///    `default` and `acceptEdits` (which since 1.0.104 makes `agent stdio` exit
///    before `initialize`); `default`/unset leaves it off so ACP permission
///    requests still reach codeg's UI. (Grok exposes no ACP `modes` channel for
///    permission — verified against 0.2.99 — so this launch flag, not a live
///    `session/set_mode`, is the control point; since 1.0.98 a `plan` launch
///    alone advertises `default`/`plan` modes, which codeg does not drive.)
///
/// A recipe that already carries either flag keeps its own: grok rejects a
/// repeated root flag (1.0.97, see the registry entry), so a second copy would
/// stop a custom agent from starting at all.
pub(crate) fn grok_root_args(launch: &Launch<'_>, recipe: &[&str]) -> Vec<String> {
    let recipe_has = |flag: &str| {
        let prefix = format!("{flag}=");
        recipe
            .iter()
            .any(|a| *a == flag || a.starts_with(prefix.as_str()))
    };
    let mut parts = Vec::new();
    if !recipe_has("--no-auto-update") {
        parts.push("--no-auto-update".to_string());
    }
    // Same rule as Codex's preset: a custom agent reads the `config.toml` of
    // the `GROK_HOME` it launches with.
    let mode = if launch.agent.is_custom() {
        crate::commands::acp::grok_launch_permission_mode_for_env(launch.knob_env)
    } else {
        crate::commands::acp::grok_launch_permission_mode()
    };
    if let Some(mode) = mode.filter(|_| !recipe_has("--permission-mode")) {
        parts.push("--permission-mode".to_string());
        parts.push(mode);
    }
    parts
}

/// Grok's launch-time credential policy, mirroring `apply_cursor_env_policy`.
/// When the user picked the `grok login` subscription (recorded as
/// `GROK_AUTH_MODE=subscription` by the Grok settings panel), scrub any
/// `XAI_API_KEY` inherited from this process's environment so the CLI falls back
/// to the browser-login credential in `~/.grok/auth.json` rather than a leaked
/// shell/container export. An empty value tells the spawn layer
/// (`acp::agent_process`) to `env_remove` the inherited var. In api_key mode the key is
/// present and non-empty, so nothing is cleared; legacy/no-mode rows are left
/// untouched.
pub(crate) fn apply_grok_env_policy(
    merged: &mut Vec<(String, String)>,
    runtime_env: &BTreeMap<String, String>,
) {
    if runtime_env.get("GROK_AUTH_MODE").map(String::as_str) != Some("subscription") {
        return;
    }
    let key = "XAI_API_KEY";
    let already_set = merged
        .iter()
        .any(|(k, v)| k == key && !v.trim().is_empty());
    if !already_set {
        merged.retain(|(k, _)| k != key);
        merged.push((key.to_string(), String::new()));
    }
}
