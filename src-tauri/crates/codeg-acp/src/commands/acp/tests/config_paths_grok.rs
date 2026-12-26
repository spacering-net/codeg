//! Tests of the `config_paths_grok` area.

use super::*;

#[test]
fn parse_grok_settings_reads_documented_keys() {
    let toml = "[ui]\npermission_mode = \"acceptEdits\"\n\n\
                [models]\ndefault_reasoning_effort = \"high\"\n";
    let s = parse_grok_settings(toml);
    assert_eq!(s.permission_mode.as_deref(), Some("acceptEdits"));
    assert_eq!(s.default_reasoning_effort.as_deref(), Some("high"));
}

#[test]
fn parse_grok_settings_migrates_legacy_permission_values() {
    // codeg's old codeg-invented markers map onto grok's real enum so the
    // dropdown, launch flag, and grok's TUI agree.
    let approve = parse_grok_settings("[ui]\npermission_mode = \"always-approve\"\n");
    assert_eq!(approve.permission_mode.as_deref(), Some("bypassPermissions"));
    let ask = parse_grok_settings("[ui]\npermission_mode = \"ask\"\n");
    assert_eq!(ask.permission_mode.as_deref(), Some("default"));
    // A real grok mode is preserved untouched.
    let real = parse_grok_settings("[ui]\npermission_mode = \"auto\"\n");
    assert_eq!(real.permission_mode.as_deref(), Some("auto"));
}

#[test]
fn parse_grok_settings_absent_or_malformed_is_none() {
    let s = parse_grok_settings("[cli]\nauto_update = true\n");
    assert!(s.permission_mode.is_none());
    assert!(s.default_reasoning_effort.is_none());
    // Malformed TOML → all None, never panics.
    let bad = parse_grok_settings("this is not = = = toml");
    assert!(bad.default_reasoning_effort.is_none());
}

#[test]
fn apply_grok_structured_config_sets_and_creates_tables() {
    // Starting from an empty file, both keys land in their tables.
    let merged = apply_grok_structured_config(
        "",
        &GrokStructuredConfig {
            default_reasoning_effort: Some("high".into()),
            permission_mode: Some("acceptEdits".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let back = parse_grok_settings(&merged);
    assert_eq!(back.default_reasoning_effort.as_deref(), Some("high"));
    assert_eq!(back.permission_mode.as_deref(), Some("acceptEdits"));
}

#[test]
fn apply_grok_structured_config_preserves_other_sections_and_comments() {
    let base = "# my grok config\n[cli]\nauto_update = true  # keep me\n\n\
                [mcp_servers.context7]\ncommand = \"npx\"\n\n[models]\ndefault = \"grok-4.5\"\n";
    let merged = apply_grok_structured_config(
        base,
        &GrokStructuredConfig {
            default_reasoning_effort: Some("low".into()),
            permission_mode: Some("bypassPermissions".into()),
            ..Default::default()
        },
    )
    .unwrap();
    // Comments + unmanaged sections/keys survive (toml_edit is format-
    // preserving); the unmanaged `[models].default` is NOT touched.
    assert!(merged.contains("# my grok config"));
    assert!(merged.contains("# keep me"));
    assert!(merged.contains("[mcp_servers.context7]"));
    assert!(merged.contains("default = \"grok-4.5\""));
    let back = parse_grok_settings(&merged);
    assert_eq!(back.default_reasoning_effort.as_deref(), Some("low"));
    assert_eq!(back.permission_mode.as_deref(), Some("bypassPermissions"));
}

#[test]
fn apply_grok_structured_config_preserves_inline_table_siblings() {
    // A `[models]` written as an inline table must keep its other keys when a
    // managed key is set (regression: `is_table()` misses inline tables and
    // would clobber the whole value).
    let base = "models = { default = \"grok-4.5\", session_summary = \"grok-4.5\" }\n";
    let merged = apply_grok_structured_config(
        base,
        &GrokStructuredConfig {
            default_reasoning_effort: Some("high".into()),
            permission_mode: None,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(merged.contains("session_summary"), "inline sibling preserved");
    assert!(merged.contains("grok-4.5"), "inline default preserved");
    assert_eq!(
        parse_grok_settings(&merged).default_reasoning_effort.as_deref(),
        Some("high")
    );
}

#[test]
fn apply_grok_structured_config_removes_on_none() {
    let base = "[ui]\npermission_mode = \"ask\"\n\n\
                [models]\ndefault_reasoning_effort = \"high\"\n";
    let merged =
        apply_grok_structured_config(base, &GrokStructuredConfig::default()).unwrap();
    let back = parse_grok_settings(&merged);
    assert!(back.permission_mode.is_none(), "unset removes the key");
    assert!(back.default_reasoning_effort.is_none());
}

#[test]
fn apply_grok_structured_config_rejects_malformed_or_incompatible_base() {
    assert!(
        apply_grok_structured_config("== not toml ==", &GrokStructuredConfig::default())
            .is_err(),
        "a malformed base must error, never silently overwrite the user's config"
    );
    // A section that exists as a scalar must error rather than be replaced.
    let incompatible = apply_grok_structured_config(
        "ui = 1\n",
        &GrokStructuredConfig {
            default_reasoning_effort: None,
            permission_mode: Some("ask".into()),
            ..Default::default()
        },
    );
    assert!(
        incompatible.is_err(),
        "an incompatible non-table section must error, not clobber"
    );
}

#[test]
fn parse_grok_settings_reads_custom_model_and_session() {
    let toml = "[model.foo]\nmodel = \"foo\"\nbase_url = \"https://api/v1\"\n\
                api_key = \"sk-1\"\napi_backend = \"responses\"\ncontext_window = 262144\n\n\
                [models]\ndefault = \"foo\"\n\n\
                [session]\nauto_compact_threshold_percent = 90\n";
    let s = parse_grok_settings(toml);
    assert_eq!(s.custom_model_id.as_deref(), Some("foo"));
    assert_eq!(s.custom_base_url.as_deref(), Some("https://api/v1"));
    assert_eq!(s.custom_api_key.as_deref(), Some("sk-1"));
    assert_eq!(s.custom_api_backend.as_deref(), Some("responses"));
    assert_eq!(s.custom_context_window, Some(262144));
    assert_eq!(s.auto_compact_threshold_percent, Some(90));
}

/// The endpoint's other models ride codeg's own provider, which follows
/// the managed endpoint; codeg removes only tables naming that provider.
#[test]
fn grok_extra_models_ride_codegs_provider_and_only_codegs_go() {
    let custom = |extras: Option<Vec<&str>>, base: &str| GrokStructuredConfig {
        custom_model_id: Some("main".into()),
        custom_base_url: Some(base.into()),
        custom_api_key: Some("sk-gw".into()),
        custom_api_backend: Some("chat_completions".into()),
        custom_extra_models: extras.map(|ids| ids.into_iter().map(String::from).collect()),
        ..Default::default()
    };
    let user_own = "[model.mine]\nmodel = \"mine\"\nbase_url = \"https://own/v1\"\n";
    let merged = apply_grok_structured_config(
        user_own,
        &custom(Some(vec!["glm-5.2", "main", "mine", "kimi-k3"]), "https://gw/v1"),
    )
    .unwrap();
    let back = parse_grok_settings(&merged);
    assert_eq!(back.custom_model_id.as_deref(), Some("main"));
    // Not the managed model, and not a table of the user's own.
    assert_eq!(back.custom_extra_models, ["glm-5.2", "kimi-k3"]);
    let doc: toml::Table = toml::from_str(&merged).unwrap();
    assert_eq!(doc["model"]["glm-5.2"]["model"].as_str(), Some("glm-5.2"));
    assert_eq!(doc["model"]["mine"]["base_url"].as_str(), Some("https://own/v1"));
    assert!(doc["model"]["mine"].get("model_provider").is_none());
    let provider = &doc["model_providers"]["codeg"];
    assert_eq!(provider["base_url"].as_str(), Some("https://gw/v1"));
    assert_eq!(provider["api_key"].as_str(), Some("sk-gw"));
    assert_eq!(provider["api_backend"].as_str(), Some("chat_completions"));

    // An untouched list keeps the extras and follows the endpoint.
    let moved = apply_grok_structured_config(&merged, &custom(None, "https://gw2/v1")).unwrap();
    let back = parse_grok_settings(&moved);
    assert_eq!(back.custom_extra_models, ["glm-5.2", "kimi-k3"]);
    let doc: toml::Table = toml::from_str(&moved).unwrap();
    assert_eq!(doc["model_providers"]["codeg"]["base_url"].as_str(), Some("https://gw2/v1"));

    // Unpicked ones go; an emptied list takes the provider with it.
    let fewer = apply_grok_structured_config(&moved, &custom(Some(vec!["kimi-k3"]), "https://gw2/v1"))
        .unwrap();
    assert_eq!(parse_grok_settings(&fewer).custom_extra_models, ["kimi-k3"]);
    let none = apply_grok_structured_config(&fewer, &custom(Some(vec![]), "https://gw2/v1")).unwrap();
    let doc: toml::Table = toml::from_str(&none).unwrap();
    assert!(doc.get("model_providers").is_none(), "{none}");
    assert!(doc["model"].get("kimi-k3").is_none());
    assert_eq!(doc["model"]["mine"]["base_url"].as_str(), Some("https://own/v1"));

    // Clearing the managed model clears codeg's extras too.
    let cleared = apply_grok_structured_config(&fewer, &GrokStructuredConfig::default()).unwrap();
    let doc: toml::Table = toml::from_str(&cleared).unwrap();
    assert!(doc.get("model_providers").is_none(), "{cleared}");
    assert!(doc["model"].get("kimi-k3").is_none());
    assert!(doc["model"].get("mine").is_some());
}

/// A key the user added to `[model_providers.codeg]` is theirs to keep:
/// emptying the extras or clearing the model takes back only codeg's
/// endpoint and key, and the next extras ride the user's key again.
#[test]
fn a_grok_codeg_provider_with_a_key_of_the_users_own_stays() {
    let own = "[model_providers.codeg]\nbase_url = \"https://gw/v1\"\nmax_request_bytes = 25000000\n";
    let settings = |extras: Vec<&str>| GrokStructuredConfig {
        custom_model_id: Some("main".into()),
        custom_base_url: Some("https://gw2/v1".into()),
        custom_api_key: Some("sk-gw".into()),
        custom_extra_models: Some(extras.into_iter().map(String::from).collect()),
        ..Default::default()
    };
    let with = apply_grok_structured_config(own, &settings(vec!["x"])).unwrap();
    let doc: toml::Table = toml::from_str(&with).unwrap();
    // The endpoint codeg's extras ride follows the panel; the user's key stays.
    assert_eq!(doc["model_providers"]["codeg"]["base_url"].as_str(), Some("https://gw2/v1"));
    assert_eq!(doc["model_providers"]["codeg"]["max_request_bytes"].as_integer(), Some(25000000));
    for after in [
        apply_grok_structured_config(&with, &settings(vec![])).unwrap(),
        apply_grok_structured_config(&with, &GrokStructuredConfig::default()).unwrap(),
    ] {
        let doc: toml::Table = toml::from_str(&after).unwrap();
        let provider = doc["model_providers"]["codeg"].as_table().unwrap();
        assert_eq!(
            provider.keys().collect::<Vec<_>>(),
            ["max_request_bytes"],
            "{after}"
        );
        assert!(
            doc.get("model").and_then(|m| m.get("x")).is_none(),
            "{after}"
        );

        let again = apply_grok_structured_config(&after, &settings(vec!["y"])).unwrap();
        let doc: toml::Table = toml::from_str(&again).unwrap();
        let provider = &doc["model_providers"]["codeg"];
        assert_eq!(
            provider["base_url"].as_str(),
            Some("https://gw2/v1"),
            "{again}"
        );
        assert_eq!(provider["api_key"].as_str(), Some("sk-gw"), "{again}");
        assert_eq!(
            provider["max_request_bytes"].as_integer(),
            Some(25000000),
            "{again}"
        );
    }
}

#[test]
fn a_grok_extra_made_the_managed_model_carries_its_own_endpoint() {
    let first = apply_grok_structured_config(
        "",
        &GrokStructuredConfig {
            custom_model_id: Some("main".into()),
            custom_base_url: Some("https://gw/v1".into()),
            custom_extra_models: Some(vec!["next".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    let renamed = apply_grok_structured_config(
        &first,
        &GrokStructuredConfig {
            custom_model_id: Some("next".into()),
            custom_base_url: Some("https://gw/v1".into()),
            custom_extra_models: Some(vec![]),
            ..Default::default()
        },
    )
    .unwrap();
    let doc: toml::Table = toml::from_str(&renamed).unwrap();
    assert!(doc["model"]["next"].get("model_provider").is_none(), "{renamed}");
    assert_eq!(doc["model"]["next"]["base_url"].as_str(), Some("https://gw/v1"));
    assert!(parse_grok_settings(&renamed).custom_extra_models.is_empty());
}

#[test]
fn parse_grok_settings_untracks_default_without_model_block() {
    // `[models].default` naming a stock model (no `[model.*]` block) is not a
    // codeg-managed custom model — the panel must show the custom fields empty.
    let toml = "[model.foo]\nbase_url = \"x\"\n\n[models]\ndefault = \"grok-4.5\"\n";
    let s = parse_grok_settings(toml);
    assert!(s.custom_model_id.is_none());
    assert!(s.custom_base_url.is_none());
}

#[test]
fn apply_grok_custom_model_round_trips_through_parse() {
    let merged = apply_grok_structured_config(
        "",
        &GrokStructuredConfig {
            custom_model_id: Some("my-grok".into()),
            custom_base_url: Some("https://gw/v1".into()),
            custom_api_key: Some("sk-x".into()),
            custom_api_backend: Some("responses".into()),
            custom_context_window: Some(131072),
            auto_compact_threshold_percent: Some(80),
            ..Default::default()
        },
    )
    .unwrap();
    // The model becomes the default, and the block carries `model = <id>`.
    assert!(merged.contains("[model.my-grok]") || merged.contains("[model.\"my-grok\"]"));
    assert!(merged.contains("model = \"my-grok\""));
    let back = parse_grok_settings(&merged);
    assert_eq!(back.custom_model_id.as_deref(), Some("my-grok"));
    assert_eq!(back.custom_base_url.as_deref(), Some("https://gw/v1"));
    assert_eq!(back.custom_api_key.as_deref(), Some("sk-x"));
    assert_eq!(back.custom_api_backend.as_deref(), Some("responses"));
    assert_eq!(back.custom_context_window, Some(131072));
    assert_eq!(back.auto_compact_threshold_percent, Some(80));
}

#[test]
fn apply_grok_custom_model_empty_base_url_omits_key() {
    // "Leave empty ⇒ official endpoint": no `base_url` key is written.
    let merged = apply_grok_structured_config(
        "",
        &GrokStructuredConfig {
            custom_model_id: Some("foo".into()),
            custom_base_url: Some("   ".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!merged.contains("base_url"), "empty base_url must omit the key");
    let back = parse_grok_settings(&merged);
    assert_eq!(back.custom_model_id.as_deref(), Some("foo"));
    assert!(back.custom_base_url.is_none());
}

#[test]
fn apply_grok_custom_model_non_positive_context_window_omitted() {
    let merged = apply_grok_structured_config(
        "",
        &GrokStructuredConfig {
            custom_model_id: Some("foo".into()),
            custom_context_window: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!merged.contains("context_window"));
    assert!(parse_grok_settings(&merged).custom_context_window.is_none());
}

#[test]
fn apply_grok_custom_model_rename_moves_block() {
    let base = "[model.old]\nmodel = \"old\"\nbase_url = \"https://old/v1\"\n\n\
                [models]\ndefault = \"old\"\n";
    let merged = apply_grok_structured_config(
        base,
        &GrokStructuredConfig {
            custom_model_id: Some("new".into()),
            custom_base_url: Some("https://new/v1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!merged.contains("old"), "the stale block + default must be gone");
    let back = parse_grok_settings(&merged);
    assert_eq!(back.custom_model_id.as_deref(), Some("new"));
    assert_eq!(back.custom_base_url.as_deref(), Some("https://new/v1"));
}

#[test]
fn apply_grok_custom_model_update_preserves_unmanaged_block_keys() {
    // Editing a managed block keeps keys codeg doesn't own (e.g. temperature).
    let base = "[model.foo]\nmodel = \"foo\"\ntemperature = 0.7\nbase_url = \"https://old/v1\"\n\n\
                [models]\ndefault = \"foo\"\n";
    let merged = apply_grok_structured_config(
        base,
        &GrokStructuredConfig {
            custom_model_id: Some("foo".into()),
            custom_base_url: Some("https://new/v1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(merged.contains("temperature"), "unmanaged key preserved");
    let back = parse_grok_settings(&merged);
    assert_eq!(back.custom_base_url.as_deref(), Some("https://new/v1"));
}

#[test]
fn apply_grok_custom_model_clear_removes_managed_block_and_default() {
    let base = "[model.foo]\nmodel = \"foo\"\nbase_url = \"https://x/v1\"\n\n\
                [models]\ndefault = \"foo\"\n";
    let merged =
        apply_grok_structured_config(base, &GrokStructuredConfig::default()).unwrap();
    assert!(!merged.contains("[model."), "managed block removed");
    let back = parse_grok_settings(&merged);
    assert!(back.custom_model_id.is_none());
}

/// The `reasoning_efforts` value of `[model.<id>]` in `merged`, as TOML text.
fn grok_efforts_text(merged: &str, id: &str) -> Option<String> {
    let doc = merged.parse::<toml_edit::Document>().unwrap();
    doc.get("model")?
        .as_table_like()?
        .get(id)?
        .as_table_like()?
        .get("reasoning_efforts")
        .map(|item| item.to_string().trim().to_string())
}

#[test]
fn parse_grok_settings_reads_reasoning_efforts_in_every_form() {
    // Bare strings, inline tables (their `value`, not their `id`) and mixed
    // case all read as the lowercased level Grok sends; an entry with no
    // readable level is skipped.
    let inline = "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n\
                  reasoning_efforts = [\"Low\", { id = \"deep\", value = \"high\", label = \"Deep\" }, \
                  { id = \"broken\" }, 7]\n";
    assert_eq!(
        parse_grok_settings(inline).custom_reasoning_efforts,
        vec!["low", "high"]
    );
    // An array of tables reads the same.
    let aot = "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n\n\
               [[model.foo.reasoning_efforts]]\nvalue = \"medium\"\n\n\
               [[model.foo.reasoning_efforts]]\nvalue = \"xhigh\"\ndefault = true\n";
    assert_eq!(
        parse_grok_settings(aot).custom_reasoning_efforts,
        vec!["medium", "xhigh"]
    );
    // Absent key, or a block that is not the managed model ⇒ nothing declared.
    for body in [
        "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n",
        "[models]\ndefault = \"grok-4.5\"\n\n[model.foo]\nreasoning_efforts = [\"low\"]\n",
    ] {
        let levels = parse_grok_settings(body).custom_reasoning_efforts;
        assert!(levels.is_empty(), "{body}");
    }
}

#[test]
fn apply_grok_reasoning_efforts_writes_bare_levels_and_round_trips() {
    let merged = apply_grok_structured_config(
        "",
        &GrokStructuredConfig {
            custom_model_id: Some("grok-4.7".into()),
            custom_reasoning_efforts: Some(vec![
                "low".into(),
                "medium".into(),
                " High ".into(),
                "xhigh".into(),
                "".into(),
            ]),
            ..Default::default()
        },
    )
    .unwrap();
    // The shape verified against grok 1.0.62, 1.0.70 and 1.0.77: bare levels
    // make it advertise `supportsReasoningEffort` with exactly these
    // `reasoningEfforts`.
    assert_eq!(
        grok_efforts_text(&merged, "grok-4.7").as_deref(),
        Some("[\"low\", \"medium\", \"high\", \"xhigh\"]")
    );
    assert_eq!(
        parse_grok_settings(&merged).custom_reasoning_efforts,
        vec!["low", "medium", "high", "xhigh"]
    );
}

#[test]
fn apply_grok_reasoning_efforts_none_leaves_a_hand_written_list() {
    // No levels sent — the panel's chips were untouched, or the client
    // predates the field: the hand-written list must survive, even though
    // every other field is managed.
    let base = "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n\
                reasoning_efforts = [{ id = \"deep\", value = \"high\", label = \"Deep\" }]\n";
    let merged = apply_grok_structured_config(
        base,
        &GrokStructuredConfig {
            custom_model_id: Some("foo".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(merged.contains(
        "reasoning_efforts = [{ id = \"deep\", value = \"high\", label = \"Deep\" }]"
    ));
}

#[test]
fn apply_grok_reasoning_efforts_unchanged_list_is_left_as_written() {
    // Saving other fields sends the levels the panel read back. Matching the
    // file (case-insensitively, skipping unreadable entries) leaves the
    // user's layout, comments and extra fields alone — in both TOML forms.
    let inline = "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n\
                  reasoning_efforts = [\n  \"Low\", # cheap\n  { value = \"high\", default = true },\n  { id = \"broken\" },\n]\n";
    let aot = "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n\n\
               [[model.foo.reasoning_efforts]]\nvalue = \"low\" # cheap\n\n\
               [[model.foo.reasoning_efforts]]\nvalue = \"high\"\ndefault = true\n";
    for base in [inline, aot] {
        let merged = apply_grok_structured_config(
            base,
            &GrokStructuredConfig {
                custom_model_id: Some("foo".into()),
                custom_base_url: Some("https://gw/v1".into()),
                custom_reasoning_efforts: Some(vec!["low".into(), "high".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        // Untouched: the comment and the per-entry default are still there.
        assert!(merged.contains("# cheap"), "{merged}");
        assert!(merged.contains("default = true"), "{merged}");
        assert_eq!(
            parse_grok_settings(&merged).custom_base_url.as_deref(),
            Some("https://gw/v1")
        );
    }
}

#[test]
fn apply_grok_reasoning_efforts_change_keeps_the_entries_still_listed() {
    // A changed list keeps each surviving level's own entry (its id, label
    // and default stay), adds new levels as bare strings, drops the removed
    // ones — including an AoT, which becomes one inline array.
    let inline = "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n\
                  reasoning_efforts = [\"low\", { id = \"deep\", value = \"high\", label = \"Deep\" }, \"xhigh\"]\n";
    let aot = "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n\n\
               [[model.foo.reasoning_efforts]]\nvalue = \"low\"\n\n\
               [[model.foo.reasoning_efforts]]\nid = \"deep\"\nvalue = \"high\"\nlabel = \"Deep\"\n\n\
               [[model.foo.reasoning_efforts]]\nvalue = \"xhigh\"\n";
    for (base, kept_low) in [(inline, "\"low\""), (aot, "{ value = \"low\" }")] {
        let merged = apply_grok_structured_config(
            base,
            &GrokStructuredConfig {
                custom_model_id: Some("foo".into()),
                custom_reasoning_efforts: Some(vec![
                    "low".into(),
                    "medium".into(),
                    "high".into(),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            grok_efforts_text(&merged, "foo"),
            Some(format!(
                "[{kept_low}, \"medium\", {{ id = \"deep\", value = \"high\", label = \"Deep\" }}]"
            )),
            "{merged}"
        );
        assert!(!merged.contains("[[model.foo.reasoning_efforts]]"));
        assert_eq!(
            parse_grok_settings(&merged).custom_reasoning_efforts,
            vec!["low", "medium", "high"]
        );
    }
}

#[test]
fn apply_grok_reasoning_efforts_empty_hands_levels_back_to_the_endpoint() {
    let base = "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n\
                reasoning_efforts = [\"low\", \"high\"]\n";
    let merged = apply_grok_structured_config(
        base,
        &GrokStructuredConfig {
            custom_model_id: Some("foo".into()),
            custom_reasoning_efforts: Some(vec!["  ".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!merged.contains("reasoning_efforts"), "{merged}");
    assert_eq!(
        parse_grok_settings(&merged).custom_model_id.as_deref(),
        Some("foo")
    );
}

#[test]
fn apply_grok_reasoning_efforts_follow_a_rename() {
    // A rename starts a fresh block; the levels the panel holds land in it.
    let base = "[models]\ndefault = \"old\"\n\n[model.old]\nmodel = \"old\"\n\
                reasoning_efforts = [\"low\", \"high\"]\n";
    let merged = apply_grok_structured_config(
        base,
        &GrokStructuredConfig {
            custom_model_id: Some("new".into()),
            custom_reasoning_efforts: Some(vec!["low".into(), "high".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!merged.contains("old"), "{merged}");
    let back = parse_grok_settings(&merged);
    assert_eq!(back.custom_model_id.as_deref(), Some("new"));
    assert_eq!(back.custom_reasoning_efforts, vec!["low", "high"]);
}

#[test]
fn apply_grok_reasoning_efforts_left_alone_move_with_a_rename() {
    // The panel sends no levels while its chips are untouched; a rename must
    // not drop the list with the old block. An array of tables arrives as
    // one inline array, and a block renamed onto keeps a list of its own.
    let rename = |base: &str| {
        apply_grok_structured_config(
            base,
            &GrokStructuredConfig {
                custom_model_id: Some("new".into()),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let inline = rename(
        "[models]\ndefault = \"old\"\n\n[model.old]\nmodel = \"old\"\n\
         reasoning_efforts = [\"low\", { id = \"deep\", value = \"high\" }]\n",
    );
    assert!(!inline.contains("old"), "{inline}");
    assert_eq!(
        grok_efforts_text(&inline, "new").as_deref(),
        Some("[\"low\", { id = \"deep\", value = \"high\" }]")
    );

    let aot = rename(
        "[models]\ndefault = \"old\"\n\n[model.old]\nmodel = \"old\"\n\n\
         [[model.old.reasoning_efforts]]\nvalue = \"low\"\n\n\
         [[model.old.reasoning_efforts]]\nvalue = \"xhigh\"\ndefault = true\n",
    );
    assert!(!aot.contains("[[model."), "{aot}");
    assert_eq!(
        grok_efforts_text(&aot, "new").as_deref(),
        Some("[{ value = \"low\" }, { value = \"xhigh\", default = true }]")
    );
    assert_eq!(
        parse_grok_settings(&aot).custom_reasoning_efforts,
        vec!["low", "xhigh"]
    );

    let onto = rename(
        "[models]\ndefault = \"old\"\n\n[model.old]\nreasoning_efforts = [\"low\"]\n\n\
         [model.new]\nreasoning_efforts = [\"max\"]\n",
    );
    assert_eq!(
        parse_grok_settings(&onto).custom_reasoning_efforts,
        vec!["max"]
    );
}

#[test]
fn apply_grok_custom_model_clear_leaves_handset_stock_default() {
    // Clearing the (empty) custom form must NOT delete a hand-set stock
    // `[models].default` that was never codeg-managed.
    let base = "[models]\ndefault = \"grok-4.5\"\n";
    let merged =
        apply_grok_structured_config(base, &GrokStructuredConfig::default()).unwrap();
    assert!(merged.contains("default = \"grok-4.5\""));
}

#[test]
fn apply_grok_session_compaction_clamps_and_removes() {
    // Out-of-range value clamps into 0–100.
    let over = apply_grok_structured_config(
        "",
        &GrokStructuredConfig {
            auto_compact_threshold_percent: Some(150),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        parse_grok_settings(&over).auto_compact_threshold_percent,
        Some(100)
    );
    // `None` removes an existing key.
    let base = "[session]\nauto_compact_threshold_percent = 70\n";
    let cleared =
        apply_grok_structured_config(base, &GrokStructuredConfig::default()).unwrap();
    assert!(parse_grok_settings(&cleared)
        .auto_compact_threshold_percent
        .is_none());
}
