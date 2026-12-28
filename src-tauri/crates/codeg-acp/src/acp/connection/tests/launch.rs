//! Tests of the `launch` area.

use super::*;

/// Who is signed in stays out of the log and of the stderr buffer an error
/// quotes from, whichever way the line says it.
#[test]
fn an_agents_accounts_are_logged_nowhere() {
    let answer = r#"{"jsonrpc":"2.0","id":3,"result":{"state":"authenticated","accounts":[{"email":"me@example.com"}]}}"#;
    let update = r#"{"jsonrpc":"2.0","method":"auth/status_update","params":{"accounts":[{"name":"Me"}],"state":"authenticated"}}"#;
    let quoted = format!("sent: {}", serde_json::to_string(answer).unwrap());
    for (line, kept) in [
        (answer, r#""state":"authenticated""#),
        (update, "auth/status_update"),
        (quoted.as_str(), "sent: "),
    ] {
        let logged = without_accounts(line);
        assert!(logged.contains(kept), "{logged}");
        assert!(logged.ends_with("<accounts redacted>"), "{logged}");
        assert!(!logged.contains("example.com") && !logged.contains("Me"), "{logged}");

        let tail = Arc::new(StderrTail::new());
        let callback = agent_debug_callback("agent".to_string(), Arc::clone(&tail), true);
        callback(line, crate::acp::agent_process::LineDirection::Stderr);
        let kept = format!("{:?}", tail.tail_since(0, 10, 10_000).lines);
        assert!(kept.contains("<accounts redacted>"), "{kept}");
    }
    let other = r#"{"jsonrpc":"2.0","id":4,"result":{"sessionId":"s1"}}"#;
    assert_eq!(without_accounts(other), other);
}

/// A custom agent's knobs are read from its recipe's env AND its settings
/// row (the row wins), and an Antigravity custom agent's tree is the one
/// the launch really opens: a recipe-pinned `--gemini-dir`, else its own
/// env, never codeg's inherited `GEMINI_HOME`. A built-in reads its row,
/// untouched.
#[test]
fn knob_env_reads_the_recipe_and_the_row_for_a_custom_agent() {
    let recipe = AgentDistribution::Binary {
        version: "1.0.0",
        cmd: "agy",
        args: &["acp", "--gemini-dir", "/srv/agy-b"],
        env: &[
            ("AGY_LLM_GATEWAY_URL", "http://gw.local"),
            ("AGY_AUTH_METHOD", "gemini-api-key"),
        ],
        platforms: &[],
        dir_entry: None,
    };
    let row = BTreeMap::from([(
        "AGY_AUTH_METHOD".to_string(),
        "oauth-personal".to_string(),
    )]);
    let custom = AgentType::Custom("agy-b");
    let knobs = launch_knob_env(custom, AgentType::Antigravity, &recipe, &row);
    assert_eq!(
        knobs.get("AGY_LLM_GATEWAY_URL").map(String::as_str),
        Some("http://gw.local"),
        "a knob in the recipe's env counts"
    );
    assert_eq!(
        knobs.get("AGY_AUTH_METHOD").map(String::as_str),
        Some("oauth-personal"),
        "the row wins over the recipe, as in the child's env"
    );
    assert_eq!(
        knobs.get("GEMINI_HOME").map(String::as_str),
        Some("/srv/agy-b"),
        "the recipe-pinned tree is the one the handshake reads"
    );

    // No pinned tree and none in its env: codeg's own is not inherited.
    let unpinned = AgentDistribution::Binary {
        version: "1.0.0",
        cmd: "agy",
        args: &["acp"],
        env: &[],
        platforms: &[],
        dir_entry: None,
    };
    let empty = BTreeMap::new();
    let knobs = launch_knob_env(custom, AgentType::Antigravity, &unpinned, &empty);
    assert_eq!(knobs.get("GEMINI_HOME").map(String::as_str), Some(""));

    // A built-in reads its row and nothing else.
    let knobs = launch_knob_env(AgentType::Antigravity, AgentType::Antigravity, &recipe, &row);
    assert!(matches!(knobs, std::borrow::Cow::Borrowed(_)));
    assert_eq!(*knobs, row);
}

#[test]
fn recipe_flag_value_reads_both_spellings() {
    assert_eq!(
        recipe_flag_value(&["acp", "--gemini-dir", "/a"], "--gemini-dir").as_deref(),
        Some("/a")
    );
    assert_eq!(
        recipe_flag_value(&["acp", "--gemini-dir=/b"], "--gemini-dir").as_deref(),
        Some("/b")
    );
    assert_eq!(
        recipe_flag_value(&["--gemini-dir=/a", "--gemini-dir", "/b"], "--gemini-dir").as_deref(),
        Some("/b"),
        "the last occurrence is the one the CLI uses"
    );
    assert_eq!(recipe_flag_value(&["acp", "--gemini-dir"], "--gemini-dir"), None);
    let args = vec!["acp".to_string(), "--gemini-dir=/a".to_string()];
    assert!(args_carry_flag(&args, "--gemini-dir"));
    assert!(!args_carry_flag(&args, "--gemini"));
    assert!(!args_carry_flag(&args, "--model"));
    assert_eq!(recipe_flag_value(&["acp"], "--gemini-dir"), None);
}

/// deepseek-acp 0.14.0 predicts the next prompt after every turn, one model
/// call each. A connection nobody types into turns that off for its process;
/// one that composes leaves the user's own setting alone.
#[test]
fn prompt_suggestion_env_policy_turns_the_prediction_off_where_nobody_composes() {
    let key = "DEEPSEEK_ACP_PROMPT_SUGGESTIONS";
    let set = |value: &str| vec![(key.to_string(), value.to_string())];

    // No composer: off, and a user's `true` is replaced, not duplicated.
    let mut env = Vec::new();
    apply_prompt_suggestion_env_policy(AgentType::DeepSeek, &mut env, false);
    assert_eq!(env, set("false"));
    let mut env = set("true");
    apply_prompt_suggestion_env_policy(AgentType::DeepSeek, &mut env, false);
    assert_eq!(env, set("false"));

    // A composer: nothing added, and a user's `false` stands.
    let mut env = Vec::new();
    apply_prompt_suggestion_env_policy(AgentType::DeepSeek, &mut env, true);
    assert!(env.is_empty());
    let mut env = set("false");
    apply_prompt_suggestion_env_policy(AgentType::DeepSeek, &mut env, true);
    assert_eq!(env, set("false"));

    // The others have no such switch.
    for agent in [AgentType::Grok, AgentType::OpenCode] {
        let mut env = Vec::new();
        apply_prompt_suggestion_env_policy(agent, &mut env, false);
        assert!(env.is_empty(), "{agent:?}");
    }
}

#[test]
fn prepend_path_unix_prepends_and_keeps_single_key() {
    let mut env = BTreeMap::new();
    env.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
    prepend_dir_to_path_env(&mut env, "/home/u/.local/bin", "/fallback", false);
    assert_eq!(env.get("PATH").unwrap(), "/home/u/.local/bin:/usr/bin:/bin");
    assert_eq!(env.keys().filter(|k| k.as_str() == "PATH").count(), 1);
}

#[test]
fn prepend_path_unix_seeds_from_fallback_when_absent() {
    let mut env = BTreeMap::new();
    prepend_dir_to_path_env(&mut env, "/x/bin", "/usr/bin:/bin", false);
    assert_eq!(env.get("PATH").unwrap(), "/x/bin:/usr/bin:/bin");
}

#[test]
fn prepend_path_windows_is_case_insensitive_and_no_clobber() {
    // Regression for the `Path` vs `PATH` clobber: a pre-existing `Path`
    // must be reused (not joined by a second `PATH` key that a later
    // case-insensitive `Command::env` could overwrite).
    let mut env = BTreeMap::new();
    env.insert("Path".to_string(), r"C:\Windows".to_string());
    prepend_dir_to_path_env(
        &mut env,
        r"C:\Users\u\AppData\Local\OfficeCLI",
        "ignored-fallback",
        true,
    );
    // Exactly one PATH-ish key, the original casing preserved, value prepended.
    let path_keys: Vec<&String> =
        env.keys().filter(|k| k.eq_ignore_ascii_case("PATH")).collect();
    assert_eq!(path_keys.len(), 1, "{env:?}");
    assert_eq!(
        env.get("Path").unwrap(),
        r"C:\Users\u\AppData\Local\OfficeCLI;C:\Windows"
    );
}

#[test]
fn prepend_path_windows_seeds_from_fallback_with_semicolon() {
    let mut env = BTreeMap::new();
    prepend_dir_to_path_env(&mut env, r"C:\OfficeCLI", r"C:\Windows;C:\Windows\System32", true);
    // No prior key → default `Path` casing on Windows.
    assert_eq!(env.get("Path").unwrap(), r"C:\OfficeCLI;C:\Windows;C:\Windows\System32");
}

#[test]
fn prepend_path_windows_collapses_duplicate_casings() {
    // Pathological but possible: both `PATH` and `Path` present. All
    // PATH-ish keys must collapse to exactly one, prepended onto the
    // effective (last-applied → `Path`) value, so no stale duplicate can
    // overwrite the injected dir when the child Command applies env.
    let mut env = BTreeMap::new();
    env.insert("PATH".to_string(), r"C:\a".to_string());
    env.insert("Path".to_string(), r"C:\b".to_string());
    prepend_dir_to_path_env(&mut env, r"C:\OfficeCLI", "ignored-fallback", true);
    let path_keys: Vec<&String> =
        env.keys().filter(|k| k.eq_ignore_ascii_case("PATH")).collect();
    assert_eq!(path_keys.len(), 1, "exactly one PATH-ish key must remain: {env:?}");
    assert_eq!(env.get("Path").unwrap(), r"C:\OfficeCLI;C:\b");
}

#[test]
fn the_model_picker_reaches_the_claude_driver() {
    let mut runtime_env = BTreeMap::new();
    runtime_env.insert(
        crate::acp::claude_model_picker::LAUNCH_KEY.to_string(),
        "[\"glm-5.2\"]".to_string(),
    );
    runtime_env.insert(
        "ANTHROPIC_BASE_URL".to_string(),
        "https://relay".to_string(),
    );
    let merged = merge_agent_env_with_color(false, &[], &runtime_env, None);
    assert!(merged.iter().any(|(k, _)| k == "ANTHROPIC_BASE_URL"));
    // The driver reads it and keeps it from the CLI.
    assert!(
        merged
            .iter()
            .any(|(k, v)| k == crate::acp::claude_model_picker::LAUNCH_KEY && v == "[\"glm-5.2\"]"),
        "{merged:?}"
    );
}

// ─── merge_agent_env_with_color ─────────────────────────────────────

fn merged_value<'a>(merged: &'a [(String, String)], key: &str) -> Option<&'a str> {
    merged
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// The default launch must NOT force color — with EVERY variable checked,
/// not just the first one. Both force flags are unvetoable downstream
/// (`CLICOLOR_FORCE` outranks `NO_COLOR` by convention; `supports-color`
/// reads `FORCE_COLOR` first), so injecting either leaves no way for an
/// agent-run `gh … --json` to get parseable output back.
///
/// `TERM` is here for a different reason: it is the one entry that
/// overwrites an inherited value rather than filling in a missing one, so
/// leaking it into the default path would change what every un-opted-in
/// launch reports about its terminal.
/// The precedence that IS the temp-leak fix.
///
/// A self-extracting agent resolves its unpack root from `TMP` before
/// `TEMP` (Windows `GetTempPathW`). If a per-agent `env_json` `TMP` were
/// allowed to win — which it would under the ordinary `runtime_env`-last
/// rule every other variable follows — the extraction would land wherever
/// that points while codeg deleted an empty scratch directory and reported
/// the leak fixed. The whole fix is this one ordering, so it gets a test.
#[test]
fn scratch_dir_outranks_a_per_agent_temp_override() {
    let mut runtime_env = BTreeMap::new();
    for key in crate::acp::scratch_dir::TEMP_ENV_KEYS {
        runtime_env.insert(key.to_string(), "/somewhere/the/user/picked".to_string());
    }
    let scratch = Path::new("/scratch/codeg-acp/123-deadbeef");

    let merged = merge_agent_env_with_color(false, &[], &runtime_env, Some(scratch));

    for key in crate::acp::scratch_dir::TEMP_ENV_KEYS {
        assert_eq!(
            merged_value(&merged, key),
            Some("/scratch/codeg-acp/123-deadbeef"),
            "{key} must point at the scratch dir, not the per-agent override"
        );
    }
}

/// All three names, every time. Setting only `TMPDIR` would leave `TMP`
/// inherited from codeg's own environment, and `GetTempPathW` reads `TMP`
/// first.
#[test]
fn scratch_dir_sets_every_temp_variable_the_child_might_read() {
    let merged = merge_agent_env_with_color(
        false,
        &[],
        &BTreeMap::new(),
        Some(Path::new("/scratch/x")),
    );
    for key in crate::acp::scratch_dir::TEMP_ENV_KEYS {
        assert_eq!(merged_value(&merged, key), Some("/scratch/x"), "{key}");
    }
}

/// No scratch dir (isolation off, or the directory could not be created)
/// must leave the environment exactly as it was — the child then inherits
/// the ambient temp dir, which is the pre-fix behaviour and a working
/// launch.
#[test]
fn without_a_scratch_dir_the_temp_variables_are_untouched() {
    let mut runtime_env = BTreeMap::new();
    runtime_env.insert("TMP".to_string(), "/user/choice".to_string());

    let merged = merge_agent_env_with_color(false, &[], &runtime_env, None);

    assert_eq!(merged_value(&merged, "TMP"), Some("/user/choice"));
    assert_eq!(merged_value(&merged, "TEMP"), None);
    assert_eq!(merged_value(&merged, "TMPDIR"), None);
}

#[test]
fn merge_agent_env_omits_the_color_env_by_default() {
    let merged = merge_agent_env_with_color(false, &[], &BTreeMap::new(), None);
    for key in ["CLICOLOR", "CLICOLOR_FORCE", "FORCE_COLOR", "TERM"] {
        assert_eq!(merged_value(&merged, key), None, "{key} must not be set");
    }
}

/// All four, because they cover disjoint decisions: `CLICOLOR` enables color
/// for the BSD family at all, `CLICOLOR_FORCE` waives the `isatty` check
/// that family (and go-gh) makes, `FORCE_COLOR` covers everything npm-based
/// (which ignores both `CLICOLOR*` outright), and `TERM` is what the
/// terminfo lookup needs before any of them can pick a palette.
///
/// Splitting `CLICOLOR` out is not pedantry: with the other three but not
/// it, a bare `ls` still comes back monochrome, which is the exact symptom
/// this setting exists to fix.
#[test]
fn merge_agent_env_injects_the_whole_color_env_when_opted_in() {
    let merged = merge_agent_env_with_color(true, &[], &BTreeMap::new(), None);
    assert_eq!(merged_value(&merged, "CLICOLOR"), Some("1"));
    assert_eq!(merged_value(&merged, "CLICOLOR_FORCE"), Some("1"));
    assert_eq!(merged_value(&merged, "FORCE_COLOR"), Some("1"));
    assert_eq!(merged_value(&merged, "TERM"), Some("xterm-256color"));
}

/// The opt-in is a DEFAULT, not an override: a per-agent env row still
/// wins — for every injected variable, so the escape hatch is not half a
/// hatch. A user who turned the toggle on globally can exempt one agent and
/// get machine-parseable output back from it.
///
/// Empty rather than `"0"` for the BSD pair on purpose: those are
/// presence-checked, so `CLICOLOR_FORCE=0` still reads as forced. An empty
/// value is what the spawn layer turns into `env_remove`, and this asserts
/// the row reaches the merge intact so that removal can happen.
#[test]
fn runtime_env_still_outranks_the_color_default() {
    let runtime_env = BTreeMap::from([
        ("CLICOLOR".to_string(), String::new()),
        ("CLICOLOR_FORCE".to_string(), String::new()),
        ("FORCE_COLOR".to_string(), "0".to_string()),
        ("TERM".to_string(), "dumb".to_string()),
    ]);
    let merged = merge_agent_env_with_color(true, &[], &runtime_env, None);
    assert_eq!(merged_value(&merged, "CLICOLOR"), Some(""));
    assert_eq!(merged_value(&merged, "CLICOLOR_FORCE"), Some(""));
    assert_eq!(merged_value(&merged, "FORCE_COLOR"), Some("0"));
    assert_eq!(merged_value(&merged, "TERM"), Some("dumb"));
}

/// Turning the toggle off must not disturb anything else the merge does —
/// the registry env and the per-agent row still land.
#[test]
fn merge_agent_env_without_color_keeps_other_layers() {
    let runtime_env = BTreeMap::from([("FROM_ROW".to_string(), "row".to_string())]);
    let merged =
        merge_agent_env_with_color(false, &[("FROM_REGISTRY", "registry")], &runtime_env, None);
    assert_eq!(merged_value(&merged, "FROM_REGISTRY"), Some("registry"));
    assert_eq!(merged_value(&merged, "FROM_ROW"), Some("row"));
}

/// Cline's registry env (in-process sessions, no self-update; see the
/// Cline registry entry) is what an npx launch merges, and a per-agent row
/// can still put Cline back on its hub without losing the other default.
#[test]
fn cline_launch_env_reaches_the_merge_and_a_row_still_wins() {
    let AgentDistribution::Npx { env, .. } =
        registry::get_agent_meta(AgentType::Cline).distribution
    else {
        panic!("Cline is an npx agent");
    };
    let merged = merge_agent_env_with_color(false, env, &BTreeMap::new(), None);
    assert_eq!(
        merged_value(&merged, "CLINE_SESSION_BACKEND_MODE"),
        Some("local")
    );
    assert_eq!(merged_value(&merged, "CLINE_NO_AUTO_UPDATE"), Some("1"));

    let row = BTreeMap::from([("CLINE_SESSION_BACKEND_MODE".to_string(), "auto".to_string())]);
    let merged = merge_agent_env_with_color(false, env, &row, None);
    assert_eq!(
        merged_value(&merged, "CLINE_SESSION_BACKEND_MODE"),
        Some("auto")
    );
    assert_eq!(merged_value(&merged, "CLINE_NO_AUTO_UPDATE"), Some("1"));
}

/// A launch that carries a proxy leaves with the loopback exception, in
/// both spellings — the agent's own local services (OpenCode's embedded
/// server, Antigravity's harness socket) must never be sent to it. The proxy
/// comes from the per-agent row so the test does not depend on this
/// machine's environment; `*` is what an inherited `NO_PROXY=*` yields.
#[test]
fn a_proxied_launch_env_carries_the_loopback_exception() {
    let runtime_env = BTreeMap::from([(
        "HTTP_PROXY".to_string(),
        "http://10.0.0.2:3128".to_string(),
    )]);
    let merged = merge_agent_env_with_color(false, &[], &runtime_env, None);
    for key in ["NO_PROXY", "no_proxy"] {
        let value = merged_value(&merged, key).unwrap_or_default();
        assert!(
            value.starts_with("localhost,127.0.0.1,::1,[::1]") || value == "*",
            "{key}: {value:?}"
        );
    }
}

/// An ACP spawn takes its env from the instance's launch: every removed
/// variable is taken out (an empty value), every set one is set, a name in
/// both is set, and none of the launch's arguments ride along.
#[test]
fn an_acp_spawn_applies_the_launch_env_and_none_of_its_args() {
    use codeg_protocol::agent::{AgentInstanceId, CredentialBinding, ResolvedLaunch};
    let launch = ResolvedLaunch {
        instance: "codex@work".parse::<AgentInstanceId>().unwrap(),
        program: PathBuf::from("codex-acp"),
        args: vec!["-c".to_owned(), "model_provider=\"codeg-openai\"".to_owned()],
        env_set: BTreeMap::from([
            ("CODEX_HOME".to_owned(), "/homes/codex@work".to_owned()),
            ("CODEX_CONFIG".to_owned(), "{}".to_owned()),
        ]),
        env_remove: vec!["OPENAI_API_KEY".to_owned(), "CODEX_CONFIG".to_owned()],
        home: BTreeMap::new(),
        credential_binding: CredentialBinding::new("codex:work"),
        provider_binding: None,
    };
    let env = acp_spawn_env(&launch);
    assert_eq!(
        env,
        BTreeMap::from([
            ("CODEX_CONFIG".to_owned(), "{}".to_owned()),
            ("CODEX_HOME".to_owned(), "/homes/codex@work".to_owned()),
            ("OPENAI_API_KEY".to_owned(), String::new()),
        ])
    );
    assert!(env.values().all(|value| !value.contains("model_provider")));
}
