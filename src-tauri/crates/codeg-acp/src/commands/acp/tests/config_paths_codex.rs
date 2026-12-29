//! Tests of the `config_paths_codex` area.

use super::*;

// ---- Codex sandbox / approval structured controls -------------------
// Every expectation below was verified against a real codex-cli 0.145.0 by
// writing the shape into an isolated `CODEX_HOME` and reading the resulting
// `thread/start` sandbox back.

#[test]
fn parse_codex_sandbox_settings_reads_plain_keys() {
    let s = parse_codex_sandbox_settings(
        "approval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n",
    );
    assert_eq!(s.approval_policy.as_deref(), Some("never"));
    assert_eq!(s.sandbox_mode.as_deref(), Some("danger-full-access"));
    assert!(s.granular.is_none());
    assert!(!s.shadowed_by_default_permissions);
}

#[test]
fn parse_codex_sandbox_settings_normalizes_legacy_on_failure() {
    // `on-failure` is a serde ALIAS of `on-request` upstream, not a distinct
    // policy, so the panel must show it as `on-request` rather than as an
    // unknown value it would then clobber.
    let s = parse_codex_sandbox_settings("approval_policy = \"on-failure\"\n");
    assert_eq!(s.approval_policy.as_deref(), Some("on-request"));
}

#[test]
fn parse_codex_sandbox_settings_reads_granular_in_both_toml_forms() {
    let inline = parse_codex_sandbox_settings(
        "approval_policy = { granular = { sandbox_approval = true, rules = false, \
         skill_approval = true, request_permissions = false, mcp_elicitations = true } }\n",
    );
    let section = parse_codex_sandbox_settings(
        "[approval_policy.granular]\nsandbox_approval = true\nrules = false\n\
         skill_approval = true\nrequest_permissions = false\nmcp_elicitations = true\n",
    );
    for s in [inline, section] {
        assert!(s.approval_policy.is_none(), "granular is not a string form");
        let g = s.granular.expect("granular table");
        assert!(g.sandbox_approval && g.skill_approval && g.mcp_elicitations);
        assert!(!g.rules && !g.request_permissions);
    }
}

#[test]
fn parse_codex_sandbox_settings_reads_workspace_write_group() {
    let s = parse_codex_sandbox_settings(
        "sandbox_mode = \"workspace-write\"\n\n[sandbox_workspace_write]\n\
         writable_roots = [\"/srv/one\", \"/srv/two\"]\nnetwork_access = true\n\
         exclude_slash_tmp = true\n",
    );
    assert_eq!(s.workspace_write.writable_roots, ["/srv/one", "/srv/two"]);
    assert!(s.workspace_write.network_access);
    assert!(s.workspace_write.exclude_slash_tmp);
    assert!(!s.workspace_write.exclude_tmpdir_env_var);
}

#[test]
fn parse_codex_sandbox_settings_flags_profile_shadowing() {
    // `default_permissions` makes codex resolve permissions through the
    // profile pipeline and ignore `sandbox_mode` entirely — verified live:
    // `:read-only` + `danger-full-access` yields a read-only sandbox.
    let s = parse_codex_sandbox_settings(
        "sandbox_mode = \"danger-full-access\"\ndefault_permissions = \":read-only\"\n\n\
         [permissions.tight]\nfile_system = \"restricted\"\n",
    );
    assert!(s.shadowed_by_default_permissions);
    assert!(s.has_permissions_table);
}

#[test]
fn parse_codex_sandbox_settings_ignores_unknown_values_and_bad_toml() {
    let unknown = parse_codex_sandbox_settings(
        "approval_policy = \"yolo\"\nsandbox_mode = \"wide-open\"\n",
    );
    assert!(unknown.approval_policy.is_none());
    assert!(unknown.sandbox_mode.is_none());
    let broken = parse_codex_sandbox_settings("== not toml ==");
    assert!(broken.sandbox_mode.is_none());
}

/// codex refuses to load a config.toml holding `approval_policy =
/// "untrusted"` (0.160.1 and 0.164.0, measured: "is no longer supported;
/// remove this setting"), so no Codex session starts with it. The panel
/// still reads it, to show what is there and that it has to go, but codeg
/// never writes it; replacing or clearing it works as for any value.
#[test]
fn the_retired_untrusted_policy_is_read_but_never_written() {
    let base = "approval_policy = \"untrusted\"\nmodel = \"gpt-5\"\n";
    assert_eq!(
        parse_codex_sandbox_settings(base)
            .approval_policy
            .as_deref(),
        Some("untrusted")
    );

    let refused = apply_codex_sandbox_config(
        "model = \"gpt-5\"\n",
        &CodexSandboxStructuredConfig {
            approval_policy: set("untrusted".into()),
            ..Default::default()
        },
    )
    .expect_err("codeg must not write a policy codex refuses");
    assert!(
        refused.to_string().contains("no longer accepts"),
        "{refused}"
    );

    for (patch, want) in [
        (set("on-request".to_string()), Some("on-request")),
        (Some(None), None),
    ] {
        let merged = apply_codex_sandbox_config(
            base,
            &CodexSandboxStructuredConfig {
                approval_policy: patch,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!merged.contains("untrusted"), "{merged}");
        assert_eq!(
            parse_codex_sandbox_settings(&merged)
                .approval_policy
                .as_deref(),
            want
        );
        assert!(merged.contains("model = \"gpt-5\""));
    }
}

#[test]
fn apply_codex_sandbox_config_writes_and_preserves_unmanaged_keys() {
    let base = "# keep me\nmodel = \"gpt-5\"\n\n[features]\nskills = true\n";
    let merged = apply_codex_sandbox_config(
        base,
        &CodexSandboxStructuredConfig {
            approval_policy: set("never".into()),
            sandbox_mode: set("workspace-write".into()),
            writable_roots: Some(vec!["/srv/extra".into()]),
            network_access: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(merged.contains("# keep me"), "comments survive");
    assert!(merged.contains("model = \"gpt-5\""));
    assert!(merged.contains("skills = true"));
    let back = parse_codex_sandbox_settings(&merged);
    assert_eq!(back.approval_policy.as_deref(), Some("never"));
    assert_eq!(back.sandbox_mode.as_deref(), Some("workspace-write"));
    assert_eq!(back.workspace_write.writable_roots, ["/srv/extra"]);
    assert!(back.workspace_write.network_access);
}

#[test]
fn apply_codex_sandbox_config_writes_all_five_granular_keys() {
    // `sandbox_approval`, `rules` and `mcp_elicitations` have no upstream
    // default: a partial table makes codex refuse to load config.toml
    // ("missing field `sandbox_approval`"), so all five are always written.
    let merged = apply_codex_sandbox_config(
        "",
        &CodexSandboxStructuredConfig {
            granular: set(CodexGranularApproval {
                sandbox_approval: true,
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .unwrap();
    for key in [
        "sandbox_approval",
        "rules",
        "skill_approval",
        "request_permissions",
        "mcp_elicitations",
    ] {
        assert!(merged.contains(key), "granular table must carry {key}");
    }
    assert!(parse_codex_sandbox_settings(&merged).granular.is_some());
}

#[test]
fn apply_codex_sandbox_config_switches_granular_back_to_a_preset() {
    // The string form must REPLACE the table; an emptied `[approval_policy]`
    // would fail to deserialize as the externally tagged enum.
    let base = "[approval_policy.granular]\nsandbox_approval = true\nrules = true\n\
                skill_approval = false\nrequest_permissions = false\nmcp_elicitations = true\n";
    let merged = apply_codex_sandbox_config(
        base,
        &CodexSandboxStructuredConfig {
            approval_policy: set("on-request".into()),
            granular: Some(None),
            ..Default::default()
        },
    )
    .unwrap();
    let back = parse_codex_sandbox_settings(&merged);
    assert_eq!(back.approval_policy.as_deref(), Some("on-request"));
    assert!(back.granular.is_none(), "the granular table is gone");
    assert!(!merged.contains("sandbox_approval"));
}

#[test]
fn apply_codex_sandbox_config_keeps_root_keys_out_of_existing_tables() {
    // TOML positioning guard: a root scalar or the `[approval_policy]`
    // granular table must not be emitted AFTER an existing section, which
    // would silently reparent unrelated root keys into that section.
    let base = "model = \"gpt-5\"\nmodel_provider = \"codeg\"\n\n\
                [features]\nskills = true\n\n\
                [mcp_servers.ctx]\ncommand = \"npx\"\n";
    let merged = apply_codex_sandbox_config(
        base,
        &CodexSandboxStructuredConfig {
            granular: set(CodexGranularApproval {
                sandbox_approval: true,
                rules: true,
                ..Default::default()
            }),
            sandbox_mode: set("workspace-write".into()),
            network_access: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    let table = merged
        .parse::<toml::Table>()
        .expect("merged config must stay valid TOML");
    assert_eq!(
        table.get("model").and_then(toml::Value::as_str),
        Some("gpt-5"),
        "root keys must stay at the root"
    );
    assert_eq!(
        table.get("model_provider").and_then(toml::Value::as_str),
        Some("codeg")
    );
    assert_eq!(
        table
            .get("features")
            .and_then(toml::Value::as_table)
            .and_then(|t| t.get("skills"))
            .and_then(toml::Value::as_bool),
        Some(true),
        "unmanaged sections keep their own keys"
    );
    assert!(table.get("mcp_servers").is_some());
    let back = parse_codex_sandbox_settings(&merged);
    assert!(back.granular.is_some());
    assert_eq!(back.sandbox_mode.as_deref(), Some("workspace-write"));
    assert!(back.workspace_write.network_access);
}

#[test]
fn apply_codex_sandbox_config_removes_keys_and_empty_section() {
    let base = "approval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n\n\
                [sandbox_workspace_write]\nnetwork_access = true\n\n\
                [features]\nskills = true\n";
    let merged = apply_codex_sandbox_config(
        base,
        &CodexSandboxStructuredConfig {
            approval_policy: Some(None),
            granular: Some(None),
            sandbox_mode: Some(None),
            writable_roots: Some(vec![]),
            network_access: Some(false),
            exclude_tmpdir_env_var: Some(false),
            exclude_slash_tmp: Some(false),
        },
    )
    .unwrap();
    let back = parse_codex_sandbox_settings(&merged);
    assert!(back.approval_policy.is_none());
    assert!(back.sandbox_mode.is_none());
    assert!(
        !merged.contains("sandbox_workspace_write"),
        "empty section removed"
    );
    assert!(merged.contains("skills = true"), "other sections untouched");
}

#[test]
fn apply_codex_sandbox_config_leaves_absent_fields_untouched() {
    // The core of the patch contract. The settings panel sends the raw
    // config.toml text alongside this patch and the patch wins, so a field
    // the user did not move must not be written from the panel's (possibly
    // stale) view — otherwise a hand-edit in the raw editor gets reverted.
    let base = "approval_policy = \"never\"\nsandbox_mode = \"read-only\"\n\n\
                [sandbox_workspace_write]\nwritable_roots = [\"/srv/keep\"]\n\
                network_access = true\nexclude_slash_tmp = true\n";
    let merged = apply_codex_sandbox_config(
        base,
        // Only the sandbox mode moved.
        &CodexSandboxStructuredConfig {
            sandbox_mode: set("workspace-write".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let back = parse_codex_sandbox_settings(&merged);
    assert_eq!(back.sandbox_mode.as_deref(), Some("workspace-write"));
    assert_eq!(
        back.approval_policy.as_deref(),
        Some("never"),
        "an untouched approval must survive the patch"
    );
    assert_eq!(back.workspace_write.writable_roots, ["/srv/keep"]);
    assert!(back.workspace_write.network_access);
    assert!(back.workspace_write.exclude_slash_tmp);
}

#[test]
fn apply_codex_sandbox_config_empty_patch_is_a_no_op() {
    let base = "model = \"gpt-5\"\nsandbox_mode = \"read-only\"\n\n\
                [approval_policy.granular]\nsandbox_approval = true\nrules = true\n\
                skill_approval = false\nrequest_permissions = false\n\
                mcp_elicitations = true\n\n\
                [sandbox_workspace_write]\nnetwork_access = true\n";
    // An all-absent patch must not touch a single key.
    let merged =
        apply_codex_sandbox_config(base, &CodexSandboxStructuredConfig::default()).unwrap();
    assert_eq!(merged.trim(), base.trim());
}

#[test]
fn apply_codex_sandbox_config_partial_workspace_write_patch() {
    // Toggling one flag must not disturb its siblings or the roots list.
    let base = "[sandbox_workspace_write]\nwritable_roots = [\"/srv/keep\"]\n\
                network_access = true\n";
    let merged = apply_codex_sandbox_config(
        base,
        &CodexSandboxStructuredConfig {
            exclude_slash_tmp: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    let back = parse_codex_sandbox_settings(&merged);
    assert_eq!(back.workspace_write.writable_roots, ["/srv/keep"]);
    assert!(back.workspace_write.network_access);
    assert!(back.workspace_write.exclude_slash_tmp);

    // Clearing the last remaining key drops the now-bare section header.
    let emptied = apply_codex_sandbox_config(
        "[sandbox_workspace_write]\nnetwork_access = true\n",
        &CodexSandboxStructuredConfig {
            network_access: Some(false),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!emptied.contains("sandbox_workspace_write"));
}

#[test]
fn apply_codex_sandbox_config_rejects_bad_input() {
    // Relative writable_roots are NOT rejected by codex — they resolve
    // against CODEX_HOME ("rel/dir" → ~/.codex/rel/dir), silently granting
    // write access somewhere the user never meant. So codeg rejects them.
    assert!(apply_codex_sandbox_config(
        "",
        &CodexSandboxStructuredConfig {
            writable_roots: Some(vec!["rel/dir".into()]),
            ..Default::default()
        }
    )
    .is_err());
    assert!(apply_codex_sandbox_config(
        "",
        &CodexSandboxStructuredConfig {
            sandbox_mode: set("wide-open".into()),
            ..Default::default()
        }
    )
    .is_err());
    assert!(
        apply_codex_sandbox_config(
            "",
            &CodexSandboxStructuredConfig {
                approval_policy: set("never".into()),
                granular: set(CodexGranularApproval::default()),
                ..Default::default()
            }
        )
        .is_err(),
        "a string and a granular table cannot coexist"
    );
    assert!(
        apply_codex_sandbox_config("== not toml ==", &CodexSandboxStructuredConfig::default())
            .is_err(),
        "a malformed base must error, never silently overwrite the user's config"
    );
}

#[test]
fn apply_codex_sandbox_config_accepts_windows_absolute_roots() {
    let merged = apply_codex_sandbox_config(
        "",
        &CodexSandboxStructuredConfig {
            writable_roots: Some(vec!["C:\\work\\repo".into(), "\\\\srv\\share".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        parse_codex_sandbox_settings(&merged)
            .workspace_write
            .writable_roots
            .len(),
        2
    );
}

#[test]
fn codex_projection_folds_sandbox_keys_for_the_fingerprint() {
    // These keys only take effect at `thread/start`, so a running session
    // must be marked restart-required when they change; the projection is
    // what `fingerprint_config` hashes.
    let plain = codex_config_projection_from_toml("model = \"gpt-5\"\n");
    assert!(!plain.contains_key("sandboxMode"));
    assert!(!plain.contains_key("sandboxWorkspaceWrite"));
    let with_sandbox = codex_config_projection_from_toml(
        "model = \"gpt-5\"\napproval_policy = \"never\"\n\
         sandbox_mode = \"workspace-write\"\n\n\
         [sandbox_workspace_write]\nnetwork_access = true\n",
    );
    assert_eq!(
        with_sandbox.get("approvalPolicy").and_then(|v| v.as_str()),
        Some("never")
    );
    assert_eq!(
        with_sandbox.get("sandboxMode").and_then(|v| v.as_str()),
        Some("workspace-write")
    );
    assert!(with_sandbox.contains_key("sandboxWorkspaceWrite"));
    assert_ne!(plain, with_sandbox, "the fingerprint input must change");
}

#[test]
fn codex_projection_folds_default_mode_request_user_input() {
    // Feature flags resolve at thread creation, so turning questions on in
    // Default mode must mark running sessions restart-required.
    let base = "model = \"gpt-5\"\n";
    let plain = codex_config_projection_from_toml(base);
    assert!(!plain.contains_key("defaultModeRequestUserInput"));

    let on = codex_config_projection_from_toml(
        "model = \"gpt-5\"\n\n[features]\ndefault_mode_request_user_input = true\n",
    );
    assert_eq!(
        on.get("defaultModeRequestUserInput")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    assert_ne!(plain, on, "the fingerprint input must change");

    // Explicit `false` IS codex's default, so it must hash identically to
    // an untouched config — otherwise flipping the switch on and back off
    // would leave every running session falsely marked restart-required.
    let off = codex_config_projection_from_toml(
        "model = \"gpt-5\"\n\n[features]\ndefault_mode_request_user_input = false\n",
    );
    assert_eq!(plain, off);

    // Other `[features]` keys are not projected, and must not be mistaken
    // for this one.
    let other = codex_config_projection_from_toml(
        "model = \"gpt-5\"\n\n[features]\nskills = true\n",
    );
    assert_eq!(plain, other);
}

#[test]
fn codex_projection_folds_the_context_limits() {
    // Read when a thread is created: a changed one must mark running sessions
    // restart-required, and a config without them keeps its fingerprint.
    let plain = codex_config_projection_from_toml("model = \"gpt-5\"\n");
    assert!(!plain.contains_key("modelContextWindow"));
    assert!(!plain.contains_key("modelAutoCompactTokenLimit"));

    let large = codex_config_projection_from_toml(
        "model = \"gpt-5\"\nmodel_context_window = 1000000\nmodel_auto_compact_token_limit = 800000\n",
    );
    assert_eq!(
        large.get("modelContextWindow").and_then(serde_json::Value::as_i64),
        Some(1_000_000)
    );
    assert_eq!(
        large
            .get("modelAutoCompactTokenLimit")
            .and_then(serde_json::Value::as_i64),
        Some(800_000)
    );

    let earlier = codex_config_projection_from_toml(
        "model = \"gpt-5\"\nmodel_context_window = 1000000\nmodel_auto_compact_token_limit = 600000\n",
    );
    assert_ne!(large, earlier, "the fingerprint input must change");
}

#[test]
fn codex_config_projection_tracks_model_provider_for_fingerprint() {
    // Two configs sharing one base_url but naming different providers must
    // produce different projections, so `fingerprint_config` (which hashes
    // this projection) flags a provider switch even though the resolved
    // endpoint is unchanged. codex-acp 1.0.1 reads `model_provider` from
    // config.toml directly, so it is no longer pinned into the launch env
    // where the fingerprint previously caught it incidentally.
    let codeg = r#"
model = "gpt-5-codex"
model_provider = "codeg"

[model_providers.codeg]
base_url = "https://gateway.example/v1"
wire_api = "responses"

[model_providers.other]
base_url = "https://gateway.example/v1"
wire_api = "chat"
"#;
    let other = codeg.replace(
        "model_provider = \"codeg\"",
        "model_provider = \"other\"",
    );

    let p_codeg = codex_config_projection_from_toml(codeg);
    let p_other = codex_config_projection_from_toml(&other);

    assert_eq!(
        p_codeg.get("modelProvider").and_then(|v| v.as_str()),
        Some("codeg")
    );
    assert_eq!(
        p_other.get("modelProvider").and_then(|v| v.as_str()),
        Some("other")
    );
    // Same endpoint resolved for both providers...
    assert_eq!(p_codeg.get("apiBaseUrl"), p_other.get("apiBaseUrl"));
    // ...yet the projections differ, so the launch-config fingerprint does too.
    assert_ne!(p_codeg, p_other);

    // Deterministic for identical input.
    assert_eq!(codex_config_projection_from_toml(codeg), p_codeg);

    // `modelProvider` must NOT be an AgentRuntimeConfig key, or
    // build_runtime_env_from_setting would mirror it back into a runtime env
    // var (reintroducing the very MODEL_PROVIDER pin we removed).
    assert!(
        serde_json::from_value::<AgentRuntimeConfig>(serde_json::Value::Object(
            p_codeg.clone()
        ))
        .is_ok()
    );

    // No model_provider declared (official OpenAI / ChatGPT) → no
    // modelProvider key, matching the pre-1.0.1 "leave MODEL_PROVIDER unset"
    // behavior; the bare `model` still projects.
    let bare = codex_config_projection_from_toml("model = \"gpt-5-codex\"\n");
    assert!(!bare.contains_key("modelProvider"));
    assert_eq!(bare.get("model").and_then(|v| v.as_str()), Some("gpt-5-codex"));

    // Malformed TOML must not panic — yields an empty projection.
    assert!(codex_config_projection_from_toml("model_provider = ").is_empty());
}
