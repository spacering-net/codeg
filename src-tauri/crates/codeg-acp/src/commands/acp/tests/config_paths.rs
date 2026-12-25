//! Tests of the `config_paths` area.

use super::*;

#[test]
fn opencode_config_dir_falls_back_when_xdg_config_home_empty() {
    // An empty XDG_CONFIG_HOME must fall back to <home>/.config, not resolve
    // to a relative "opencode/…" path. `dirs::home_dir()` ignores the HOME
    // env var on Windows, so derive the expected base from the same
    // resolution production uses instead of pinning HOME.
    temp_env::with_vars(
        [
            ("XDG_CONFIG_HOME", Some("")),
            ("OPENCODE_CONFIG_DIR", None::<&str>),
        ],
        || {
            assert_eq!(
                crate::acp::opencode_config::config_dir(),
                Some(home_dir_or_default().join(".config").join("opencode"))
            );
        },
    );
}

#[test]
fn opencode_paths_follow_xdg_and_opencode_config_dir() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg = tmp.path().join("xdg-config");
    let own = tmp.path().join("own-config");
    temp_env::with_vars(
        [
            ("HOME", Some(tmp.path())),
            ("XDG_CONFIG_HOME", Some(cfg.as_path())),
            ("OPENCODE_CONFIG_DIR", None::<&std::path::Path>),
        ],
        || {
            let no_overlay = BTreeMap::new();
            assert_eq!(
                resolve_opencode_config_path(&no_overlay),
                Some(cfg.join("opencode").join("opencode.json"))
            );
            // OpenCode 2 loads opencode.jsonc after opencode.json, so the
            // .jsonc file is the one whose keys take effect.
            fs::create_dir_all(cfg.join("opencode")).expect("mkdir");
            fs::write(cfg.join("opencode").join("opencode.json"), "{}").expect("json");
            fs::write(cfg.join("opencode").join("opencode.jsonc"), "{}").expect("jsonc");
            assert_eq!(
                resolve_opencode_config_path(&no_overlay),
                Some(cfg.join("opencode").join("opencode.jsonc"))
            );
        },
    );
    // OPENCODE_CONFIG_DIR replaces the XDG directory in OpenCode 2.
    temp_env::with_vars(
        [
            ("XDG_CONFIG_HOME", Some(cfg.as_path())),
            ("OPENCODE_CONFIG_DIR", Some(own.as_path())),
        ],
        || {
            assert_eq!(
                resolve_opencode_config_path(&BTreeMap::new()),
                Some(own.join("opencode.json"))
            );
        },
    );
    // The agent's own env row moves it too, over codeg's environment.
    let own_text = own.to_string_lossy().into_owned();
    let row = BTreeMap::from([("OPENCODE_CONFIG_DIR".to_string(), own_text)]);
    assert_eq!(
        resolve_opencode_config_path(&row),
        Some(own.join("opencode.json"))
    );
}

#[test]
fn opencode_config_text_round_trips_with_comments() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg = tmp.path().join("xdg-config");
    temp_env::with_vars(
        [
            ("XDG_CONFIG_HOME", Some(cfg.as_path())),
            ("OPENCODE_CONFIG_DIR", None::<&std::path::Path>),
        ],
        || {
            let dir = cfg.join("opencode");
            fs::create_dir_all(&dir).expect("mkdir");
            let text = "{\n  // my model\n  \"model\": \"a/b\",\n}\n";
            fs::write(dir.join("opencode.jsonc"), format!("\u{feff}{text}")).expect("seed");
            // Loaded as written (BOM aside): comments and trailing commas
            // reach the panel instead of a re-serialized copy.
            let no_overlay = BTreeMap::new();
            assert_eq!(
                load_agent_local_config_json(AgentType::OpenCode, &no_overlay).as_deref(),
                Some(text)
            );

            let edited = "{\n  // my model\n  \"model\": \"c/d\",\n}";
            persist_agent_local_config_json(AgentType::OpenCode, &no_overlay, Some(edited))
                .expect("persist");
            assert_eq!(
                fs::read_to_string(dir.join("opencode.jsonc")).expect("read"),
                format!("{edited}\n")
            );
            // No stray opencode.json next to it.
            assert!(!dir.join("opencode.json").exists());

            // Text OpenCode could not load is refused, and the file kept.
            let err = persist_agent_local_config_json(
                AgentType::OpenCode,
                &no_overlay,
                Some("{'a': 1}"),
            )
            .expect_err("single quotes are not JSONC");
            assert!(err.to_string().contains("invalid OpenCode config"), "{err}");
            assert_eq!(
                fs::read_to_string(dir.join("opencode.jsonc")).expect("read"),
                format!("{edited}\n")
            );

            // Invalid text on disk still reaches the panel, so a save
            // cannot silently replace it with an empty config.
            fs::write(dir.join("opencode.jsonc"), "{ \"model\": ").expect("broken");
            assert_eq!(
                load_agent_local_config_json(AgentType::OpenCode, &no_overlay).as_deref(),
                Some("{ \"model\": ")
            );
        },
    );
}

/// The settings writers that replace a file the MCP page also edits take
/// the MCP write lock (`commands::mcp_engine::lock`): while another
/// writer holds it they write nothing, and they go ahead once it is let
/// go. Qoder's `settings.json`, OpenCode's config and its plugin list
/// stand for the rest here — theirs are the files an environment
/// variable can move into a temp directory.
#[test]
fn settings_writers_wait_for_the_mcp_write_lock() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let qoder = tmp.path().join("qoder");
    let opencode = tmp.path().join("opencode");
    temp_env::with_vars(
        [
            ("QODER_CONFIG_DIR", Some(qoder.as_path())),
            ("OPENCODE_CONFIG_DIR", Some(opencode.as_path())),
        ],
        || {
            let held = crate::commands::mcp_engine::lock::acquire_blocking().expect("lock");
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let writers = std::thread::spawn(move || {
                let outcome = persist_qoder_settings(&BTreeMap::new(), "{\"a\": 1}")
                    .and_then(|()| {
                        persist_opencode_config_text(&BTreeMap::new(), "{\"model\": \"a/b\"}")
                    })
                    .and_then(|()| {
                        opencode_plugins::add_plugin("some-plugin")
                            .map(|_| ())
                            .map_err(AcpError::Protocol)
                    });
                let _ = done_tx.send(());
                outcome
            });
            assert!(
                done_rx.recv_timeout(Duration::from_millis(250)).is_err(),
                "a writer went ahead while the lock was someone else's"
            );
            assert!(!qoder.join("settings.json").exists());
            assert!(!opencode.join("opencode.json").exists());

            drop(held);
            writers.join().expect("join").expect("the writers finish");
            assert_eq!(
                fs::read_to_string(qoder.join("settings.json")).expect("qoder"),
                "{\"a\": 1}\n"
            );
            let config = fs::read_to_string(opencode.join("opencode.json")).expect("opencode");
            assert!(config.contains("\"a/b\""), "{config}");
            assert!(config.contains("some-plugin"), "{config}");
        },
    );
}

#[test]
fn merge_json_values_clears_stale_custom_model_option_via_null() {
    // The local-config cascade (cascade_update_agent_config) encodes a
    // cleared model key as JSON-null. merge_json_values must DELETE that key
    // from the on-disk config (nested under `env`) while preserving sibling
    // keys — this is what stops a stale ANTHROPIC_CUSTOM_MODEL_OPTION* in
    // ~/.claude/settings.json from winning after binding to a provider that
    // omits the trio (parse_provider_model yields `None` => null here).
    let mut base = serde_json::json!({
        "env": {
            "ANTHROPIC_CUSTOM_MODEL_OPTION": "gw/opus-stale",
            "ANTHROPIC_CUSTOM_MODEL_OPTION_NAME": "Stale",
            "ANTHROPIC_MODEL": "keep-me"
        }
    });
    let patch = serde_json::json!({
        "env": {
            "ANTHROPIC_CUSTOM_MODEL_OPTION": null,
            "ANTHROPIC_CUSTOM_MODEL_OPTION_NAME": null
        }
    });
    merge_json_values(&mut base, &patch);
    let env = base
        .get("env")
        .and_then(|v| v.as_object())
        .expect("env object survives the merge");
    assert!(!env.contains_key("ANTHROPIC_CUSTOM_MODEL_OPTION"));
    assert!(!env.contains_key("ANTHROPIC_CUSTOM_MODEL_OPTION_NAME"));
    assert_eq!(
        env.get("ANTHROPIC_MODEL").and_then(|v| v.as_str()),
        Some("keep-me")
    );
}

#[test]
fn merge_json_values_never_materializes_a_removal_into_a_missing_parent() {
    // The regression: binding a Claude provider that configures NO models
    // against a ~/.claude/settings.json that has no `env` object yet. Every
    // ANTHROPIC_*_MODEL entry of the cascade patch is a removal, and the old
    // merge copied the whole `env` subtree in verbatim because the key was
    // absent — writing the sentinels out as real JSON nulls. The Claude Code
    // CLI stringifies settings env into `process.env`, so those became the
    // model name "null" and every row of the composer's model picker read
    // `null`.
    let mut base = serde_json::json!({ "effortLevel": "high" });
    let patch = serde_json::json!({
        "env": {
            "ANTHROPIC_BASE_URL": "https://gw.example",
            "ANTHROPIC_AUTH_TOKEN": "sk-1",
            "ANTHROPIC_MODEL": null,
            "ANTHROPIC_DEFAULT_OPUS_MODEL": null,
            "ANTHROPIC_CUSTOM_MODEL_OPTION": null
        }
    });
    merge_json_values(&mut base, &patch);
    let env = base
        .get("env")
        .and_then(|v| v.as_object())
        .expect("env object created for the real values");
    assert_eq!(
        env.get("ANTHROPIC_BASE_URL").and_then(|v| v.as_str()),
        Some("https://gw.example")
    );
    assert_eq!(
        env.get("ANTHROPIC_AUTH_TOKEN").and_then(|v| v.as_str()),
        Some("sk-1")
    );
    // Not "present and null" — absent.
    assert!(!env.contains_key("ANTHROPIC_MODEL"));
    assert!(!env.contains_key("ANTHROPIC_DEFAULT_OPUS_MODEL"));
    assert!(!env.contains_key("ANTHROPIC_CUSTOM_MODEL_OPTION"));
    // Untouched siblings survive.
    assert_eq!(
        base.get("effortLevel").and_then(|v| v.as_str()),
        Some("high")
    );
}

#[test]
fn merge_json_values_skips_a_patch_subtree_that_is_only_removals() {
    // Same missing-parent case, but the patch has nothing real to add:
    // creating an empty `env` husk in a config that never had one would be
    // writing a key the user never asked for.
    let mut base = serde_json::json!({});
    merge_json_values(
        &mut base,
        &serde_json::json!({ "env": { "ANTHROPIC_MODEL": null } }),
    );
    assert!(!base.as_object().expect("object").contains_key("env"));

    // An object the patch author wrote as empty IS a value — it still lands.
    let mut base = serde_json::json!({});
    merge_json_values(&mut base, &serde_json::json!({ "env": {} }));
    assert_eq!(base.get("env"), Some(&serde_json::json!({})));
}

#[test]
fn merge_json_values_strips_removals_when_replacing_a_mistyped_base() {
    // A base whose `env` is not an object can't be merged into, so the patch
    // replaces it — still without materializing the sentinels.
    let mut base = serde_json::json!({ "env": "not-an-object" });
    merge_json_values(
        &mut base,
        &serde_json::json!({ "env": { "ANTHROPIC_BASE_URL": "https://gw", "ANTHROPIC_MODEL": null } }),
    );
    assert_eq!(
        base.get("env"),
        Some(&serde_json::json!({ "ANTHROPIC_BASE_URL": "https://gw" }))
    );

    // Arrays are data, not key/value maps: a null element is preserved.
    let mut base = serde_json::json!({});
    merge_json_values(&mut base, &serde_json::json!({ "xs": [1, null, 2] }));
    assert_eq!(base.get("xs"), Some(&serde_json::json!([1, null, 2])));
}

#[test]
fn antigravity_settings_keep_every_other_key_and_an_unreadable_file() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("antigravity-cli").join("settings.json");
    let on = r#"{"useG1Credits":true}"#;
    persist_antigravity_settings(&path, on).expect("creates the file");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "{\n  \"useG1Credits\": true\n}\n"
    );

    fs::write(
        &path,
        r#"{"auth":{"type":"oauth-personal"},"useG1Credits":true,"permissions":{"allow":["command(ls)"]}}"#,
    )
    .unwrap();
    persist_antigravity_settings(&path, r#"{"useG1Credits":false}"#).unwrap();
    let settings: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        settings,
        serde_json::json!({
            "auth": { "type": "oauth-personal" },
            "useG1Credits": false,
            "permissions": { "allow": ["command(ls)"] },
        })
    );

    let broken = r#"{"permissions": {"allow": ["command(ls)"]"#;
    fs::write(&path, broken).unwrap();
    persist_antigravity_settings(&path, on).expect_err("refused");
    assert_eq!(fs::read_to_string(&path).unwrap(), broken);
}

#[test]
fn cursor_structured_config_merges_preserving_unknown_keys() {
    // The panel's structured save must only touch the managed keys —
    // editor prefs and other CLI-owned keys survive verbatim, and
    // empty-string scalars remove their key.
    let base = r#"{
  "version": 1,
  "editor": { "vimMode": true },
  "approvalMode": "allowlist",
  "sandbox": { "mode": "disabled", "networkAccess": "full" },
  "permissions": { "allow": ["Shell(ls)"], "deny": [] }
}"#;
    let patch = crate::acp::types::CursorStructuredConfig {
        sandbox_mode: Some("enabled".to_string()),
        permissions_allow: Some(vec![
            "Shell(npm run build)".to_string(),
            "  ".to_string(), // blank rows are dropped
        ]),
        permissions_deny: None, // untouched
    };
    let merged = apply_cursor_structured_config(base, &patch).expect("merge");
    let v: serde_json::Value = serde_json::from_str(&merged).expect("valid json");
    assert_eq!(v.pointer("/editor/vimMode"), Some(&serde_json::json!(true)));
    assert_eq!(
        v.pointer("/sandbox/networkAccess"),
        Some(&serde_json::json!("full"))
    );
    assert!(
        v.get("approvalMode").is_none(),
        "the legacy approvalMode key is dropped: the CLI never reads it \
         from cli-config.json"
    );
    assert_eq!(v.pointer("/sandbox/mode"), Some(&serde_json::json!("enabled")));
    assert_eq!(
        v.pointer("/permissions/allow"),
        Some(&serde_json::json!(["Shell(npm run build)"]))
    );
    assert_eq!(v.pointer("/permissions/deny"), Some(&serde_json::json!([])));
}

#[test]
fn instructions_write_creates_the_file_and_its_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent").join("AGENTS.md");
    write_instructions_file(&path, "# Rules\n").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "# Rules\n");
    write_instructions_file(&path, "").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "");
}

#[test]
fn instructions_write_of_empty_text_never_creates_a_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let agent_dir = dir.path().join("agent");
    write_instructions_file(&agent_dir.join("AGENTS.md"), "").unwrap();
    assert!(!agent_dir.exists());
}

#[test]
fn instructions_write_refuses_a_file_it_cannot_read_as_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("AGENTS.md");
    fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
    assert!(write_instructions_file(&path, "# Rules").is_err());
    assert_eq!(fs::read(&path).unwrap(), vec![0xff, 0xfe, 0x00]);
}

#[cfg(unix)]
#[test]
fn instructions_write_goes_through_a_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("dotfiles-CLAUDE.md");
    fs::write(&target, "old").unwrap();
    let link = dir.path().join("CLAUDE.md");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    write_instructions_file(&link, "new").unwrap();
    assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(fs::read_to_string(&target).unwrap(), "new");
}

#[test]
fn test_agent_system_instructions_paths() {
    // A home of the test's own, with every relocation the agents' homes
    // read removed, so nothing here looks into the machine's real home.
    let home = tempfile::tempdir().unwrap();
    let mut env = BTreeMap::from([(
        CHILD_HOME_KEY.to_string(),
        home.path().to_string_lossy().into_owned(),
    )]);
    for key in [
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "GEMINI_CLI_HOME",
        "KIMI_CODE_HOME",
        "PI_CODING_AGENT_DIR",
        "GROK_HOME",
        "DSH_HOME",
        "QODER_CONFIG_DIR",
        "QODER_CLI_HOME",
        "QODER_CONFIG_DIR_NAME",
        "KIRO_HOME",
        "CODEBUDDY_CONFIG_DIR",
        "TRAE_HOME",
        "OPENCODE_CONFIG_DIR",
        "XDG_CONFIG_HOME",
    ] {
        env.insert(key.to_string(), String::new());
    }
    assert_eq!(
        agent_system_instructions_path(AgentType::ClaudeCode, &env),
        Some(home.path().join(".claude").join("CLAUDE.md"))
    );
    // Trae reads `AGENTS.override.md` first: from the fixture's `.trae`,
    // or a `TRAE_HOME` the env names, never the machine's `~/.trae`.
    assert_eq!(
        agent_system_instructions_path(AgentType::Trae, &env),
        Some(home.path().join(".trae").join("AGENTS.md"))
    );
    let trae_home = home.path().join("trae-b");
    fs::create_dir_all(&trae_home).unwrap();
    fs::write(trae_home.join("AGENTS.override.md"), "rules").unwrap();
    let trae_text = trae_home.to_string_lossy().into_owned();
    let mut trae_env = env.clone();
    trae_env.insert("TRAE_HOME".to_string(), trae_text);
    assert_eq!(
        agent_system_instructions_path(AgentType::Trae, &trae_env),
        Some(trae_home.join("AGENTS.override.md"))
    );
    // A relative `TRAE_HOME` names no directory codeg can locate.
    trae_env.insert("TRAE_HOME".to_string(), "trae-b".to_string());
    let relative = agent_system_instructions_path(AgentType::Trae, &trae_env);
    assert_eq!(relative, None);
    // The agents that hang their file off the home take the fixture's.
    let opencode = home.path().join(".config").join("opencode");
    assert_eq!(
        agent_system_instructions_path(AgentType::OpenCode, &env),
        Some(opencode.join("AGENTS.md"))
    );
    assert_eq!(
        agent_system_instructions_path(AgentType::CommandCode, &env),
        Some(home.path().join(".commandcode").join("AGENTS.md"))
    );
    assert_eq!(
        agent_system_instructions_path(AgentType::ZCode, &env),
        Some(home.path().join(".zcode").join("AGENTS.md"))
    );
    let file_name = |agent: AgentType| {
        agent_system_instructions_path(agent, &env)
            .and_then(|path| path.file_name().map(|n| n.to_string_lossy().into_owned()))
    };
    assert_eq!(file_name(AgentType::ClaudeCode).as_deref(), Some("CLAUDE.md"));
    assert_eq!(file_name(AgentType::Gemini).as_deref(), Some("GEMINI.md"));
    for agent in [
        AgentType::Antigravity,
        AgentType::OpenCode,
        AgentType::Cline,
        AgentType::KimiCode,
        AgentType::Grok,
        AgentType::DeepSeek,
        AgentType::Qoder,
        AgentType::Kiro,
        AgentType::CommandCode,
        AgentType::ZCode,
    ] {
        assert_eq!(file_name(agent).as_deref(), Some("AGENTS.md"), "{agent:?}");
    }
    let antigravity = agent_system_instructions_path(AgentType::Antigravity, &env).unwrap();
    assert!(antigravity.ends_with(".gemini/AGENTS.md"));
    let kiro = agent_system_instructions_path(AgentType::Kiro, &env).unwrap();
    assert!(kiro.ends_with("steering/AGENTS.md"));
    let cline = agent_system_instructions_path(AgentType::Cline, &env).unwrap();
    assert!(cline.ends_with(".agents/AGENTS.md"));
    // Codex, Trae, Pi and CodeBuddy pick among candidates that exist on
    // this machine; their rules are covered by the helpers' tests.
    for agent in [AgentType::Codex, AgentType::Trae, AgentType::Pi, AgentType::CodeBuddy] {
        assert!(agent_system_instructions_path(agent, &env).is_some(), "{agent:?}");
    }
    for agent in [
        AgentType::Hermes,
        AgentType::Cursor,
        AgentType::MiniMaxCode,
        AgentType::OpenClaw,
        AgentType::Custom("my-bot"),
    ] {
        assert_eq!(agent_system_instructions_path(agent, &env), None, "{agent:?}");
    }
}

#[test]
fn codex_style_instructions_use_a_non_blank_override() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(codex_style_instructions_file(dir.path()), dir.path().join("AGENTS.md"));
    fs::write(dir.path().join("AGENTS.override.md"), " \n").unwrap();
    assert_eq!(codex_style_instructions_file(dir.path()), dir.path().join("AGENTS.md"));
    fs::write(dir.path().join("AGENTS.override.md"), "# Override").unwrap();
    assert_eq!(
        codex_style_instructions_file(dir.path()),
        dir.path().join("AGENTS.override.md")
    );
}

#[test]
fn instructions_save_stays_on_the_shown_file_when_the_resolution_flips() {
    let dir = tempfile::tempdir().unwrap();
    let override_file = dir.path().join("AGENTS.override.md");
    let agents_file = dir.path().join("AGENTS.md");
    fs::write(&override_file, "# Override").unwrap();
    fs::write(&agents_file, "# Fallback").unwrap();
    let candidates = || vec![override_file.clone(), agents_file.clone()];
    let shown = override_file.display().to_string();

    // Blanking the shown override flips Codex's resolution to AGENTS.md…
    write_instructions_file(&override_file, "").unwrap();
    let resolved = codex_style_instructions_file(dir.path());
    assert_eq!(resolved, agents_file);
    // …but the next save still lands on the file the editor showed.
    let target = instructions_write_target(resolved, candidates(), Some(&shown)).unwrap();
    assert_eq!(target, override_file);
    write_instructions_file(&target, "# New").unwrap();
    assert_eq!(fs::read_to_string(&agents_file).unwrap(), "# Fallback");
    assert_eq!(fs::read_to_string(&override_file).unwrap(), "# New");
}

#[test]
fn instructions_save_refuses_a_path_that_is_not_the_agents_file() {
    let dir = tempfile::tempdir().unwrap();
    let agents_file = dir.path().join("AGENTS.md");
    let elsewhere = dir.path().join("elsewhere.md").display().to_string();
    assert!(instructions_write_target(
        agents_file.clone(),
        vec![agents_file.clone()],
        Some(&elsewhere)
    )
    .is_err());
    assert_eq!(
        instructions_write_target(agents_file.clone(), vec![agents_file.clone()], None)
            .unwrap(),
        agents_file
    );
}

#[test]
fn first_existing_instructions_file_falls_back_to_the_first_name() {
    let dir = tempfile::tempdir().unwrap();
    let names = ["AGENTS.override.md", "AGENTS.md", "CLAUDE.md"];
    assert_eq!(
        first_existing_file(dir.path(), &names),
        dir.path().join("AGENTS.override.md")
    );
    fs::write(dir.path().join("CLAUDE.md"), "x").unwrap();
    assert_eq!(first_existing_file(dir.path(), &names), dir.path().join("CLAUDE.md"));
}
