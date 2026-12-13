//! How large a Claude Code launch may grow before it compacts, taken from the
//! owner's own `autoCompactWindow`.
//!
//! A codeg Claude session only shrinks between turns. claude-agent-acp
//! compacts an *idle* session (54 minutes after a response, at least 200k of
//! context), and Claude Code arms its own idle compaction for attended
//! sessions only. A work task is one turn of hundreds of steps, so nothing
//! shrinks it: measured on 2026-12-12, one work task ran 415 requests to a
//! 405k context with zero compactions — 106.9M cache-read tokens, 62% of that
//! task's own bill.
//!
//! Claude Code also has a threshold compaction that runs unattended, before
//! each request. Measured against the CLI the adapter ships (2.1.337) in sdk
//! entrypoint mode: three 159 KB reads took a session to `level=compact` and
//! the context fell from 99,616 to 62,426 tokens mid-turn, with the task
//! finishing normally. Its window comes from what the provider advertises, and
//! a gateway model can advertise a whole-context window, so the threshold
//! sits above anything this workload reaches. `CLAUDE_CODE_AUTO_COMPACT_WINDOW`
//! lowers it (the CLI keeps the smaller of the two, with an 80,000 floor —
//! measured: 12,000 became 80,000, and 170,000 left a 150,000 model window
//! untouched).
//!
//! The owner says the same thing with `autoCompactWindow` in `settings.json`,
//! which is what the desktop app reads. The bundled CLI ignores it, so codeg
//! reads it and hands the env var to the launch.
//!
//! When the owner has not set a window, [`DEFAULT_WINDOW`] is used. Leaving it
//! unset is not the safe choice it looks like: the provider advertises a
//! whole-context window for this workload, so the CLI's own threshold never
//! trips and a long task pays cache-read on 400k of context for hundreds of
//! requests. The default is the same order as T3 Code's, and the CLI still
//! compacts with its own summarizer — the task, the recent turns and the tool
//! history survive; only the oldest prefix is folded away.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

/// The CLI's window override; see the module notes.
pub const WINDOW_ENV: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";

/// The low end the CLI itself honours. A smaller value is passed through and
/// left to the CLI to raise, so the launch always says what the owner said.
pub const CLI_MIN_WINDOW: u64 = 80_000;

/// The window a launch gets when the owner set none.
///
/// The measured bill above 150k of context is 256.1M cache-read tokens over two
/// days — 10.6% of the whole bill — and a work task crosses it routinely. The
/// CLI summarises as it compacts, so this bounds spend without dropping work.
pub const DEFAULT_WINDOW: u64 = 150_000;

/// The window `settings.json` asks for, if it names a usable one.
pub fn window_from_settings(config_dir: &Path) -> Option<u64> {
    let raw = std::fs::read_to_string(config_dir.join("settings.json")).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    value.get("autoCompactWindow")?.as_u64().filter(|n| *n > 0)
}

/// Adds [`WINDOW_ENV`] to a Claude launch's env: the owner's window when they
/// asked for one, [`DEFAULT_WINDOW`] otherwise. A launch that already names a
/// window keeps it.
pub fn apply(runtime_env: &mut BTreeMap<String, String>) {
    if runtime_env.contains_key(WINDOW_ENV) {
        return;
    }
    let config_dir = crate::parsers::claude::resolve_claude_config_dir_for_env(
        &crate::parsers::AgentEnv::from_overrides(runtime_env.clone()),
    );
    let window = window_from_settings(&config_dir).unwrap_or(DEFAULT_WINDOW);
    runtime_env.insert(WINDOW_ENV.to_string(), window.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(json: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("settings.json"), json).unwrap();
        dir
    }

    fn env_for(dir: &tempfile::TempDir) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        env.insert(
            "CLAUDE_CONFIG_DIR".to_string(),
            dir.path().to_string_lossy().into_owned(),
        );
        env
    }

    #[test]
    fn the_owners_window_reaches_the_launch() {
        let dir = settings(r#"{"autoCompactWindow": 170000}"#);
        assert_eq!(window_from_settings(dir.path()), Some(170000));
        let mut env = env_for(&dir);
        apply(&mut env);
        assert_eq!(
            env.get(WINDOW_ENV).map(String::as_str),
            Some("170000"),
            "the CLI's window override is set from the owner's setting"
        );
    }

    #[test]
    fn nothing_the_owner_says_unreadable_falls_back_to_the_default() {
        for json in [
            "{}",
            r#"{"autoCompactWindow": 0}"#,
            r#"{"autoCompactWindow": -5}"#,
            r#"{"autoCompactWindow": "170000"}"#,
            r#"{"autoCompactWindow": null}"#,
            "not json",
        ] {
            let dir = settings(json);
            assert_eq!(window_from_settings(dir.path()), None, "{json}");
            let mut env = env_for(&dir);
            apply(&mut env);
            assert_eq!(
                env.get(WINDOW_ENV).map(String::as_str),
                Some("150000"),
                "{json}"
            );
        }
        // No file at all, the common case for a first run.
        let missing = tempfile::tempdir().unwrap();
        assert_eq!(window_from_settings(missing.path()), None);
        let mut env = env_for(&missing);
        apply(&mut env);
        assert_eq!(env.get(WINDOW_ENV).map(String::as_str), Some("150000"));
    }

    #[test]
    fn the_default_is_a_window_the_cli_will_not_raise() {
        // The CLI raises anything below its floor, which would turn the default
        // into a different number than the one measured. Read the value back
        // through the launch path so this is a property of what ships.
        let dir = tempfile::tempdir().unwrap();
        let mut env = env_for(&dir);
        apply(&mut env);
        let window: u64 = env.get(WINDOW_ENV).unwrap().parse().unwrap();
        assert!(window >= CLI_MIN_WINDOW, "{window} is below the CLI floor");
    }

    #[test]
    fn a_launch_that_names_its_own_window_keeps_it() {
        let dir = settings(r#"{"autoCompactWindow": 170000}"#);
        let mut env = env_for(&dir);
        env.insert(WINDOW_ENV.to_string(), "300000".to_string());
        apply(&mut env);
        assert_eq!(env.get(WINDOW_ENV).map(String::as_str), Some("300000"));
    }
}
