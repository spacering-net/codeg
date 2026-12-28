//! Tests of the `config_paths_hermes` area.

use super::*;
use crate::sources::mask::{mask, mask_text};

// ----- Hermes config helpers -----

#[test]
fn parse_env_file_ignores_comments_and_strips_quotes() {
    let raw = "# comment\n\nexport OPENROUTER_API_KEY=\"sk-or-123\"\nOPENAI_BASE_URL='https://x.test/v1'\nBARE=plain\n=novalue\n";
    let map = parse_env_file(raw);
    assert_eq!(map.get("OPENROUTER_API_KEY").map(String::as_str), Some("sk-or-123"));
    assert_eq!(map.get("OPENAI_BASE_URL").map(String::as_str), Some("https://x.test/v1"));
    assert_eq!(map.get("BARE").map(String::as_str), Some("plain"));
    assert!(!map.contains_key(""));
}

#[test]
fn patch_env_text_replaces_in_place_and_preserves_rest() {
    let existing = "# secrets\nOPENROUTER_API_KEY=old\n\nOTHER_TOKEN=keep\n";
    let out = patch_env_text(existing, &[("OPENROUTER_API_KEY", "new")]);
    assert!(out.contains("# secrets"), "comment preserved: {out}");
    assert!(out.contains("OPENROUTER_API_KEY=new"), "key replaced: {out}");
    assert!(!out.contains("OPENROUTER_API_KEY=old"), "old value gone: {out}");
    assert!(out.contains("OTHER_TOKEN=keep"), "unrelated key preserved: {out}");
    // Replacement happens in place, not appended at the end.
    assert_eq!(out.matches("OPENROUTER_API_KEY=").count(), 1);
    assert!(out.ends_with('\n'));
}

#[test]
fn patch_env_text_drops_duplicate_keys() {
    // A pre-existing duplicate must not survive: parse_env_file is
    // last-occurrence-wins, so a stale second line would shadow the update.
    let existing = "OPENAI_API_KEY=old1\nKEEP=1\nOPENAI_API_KEY=old2\n";
    let out = patch_env_text(existing, &[("OPENAI_API_KEY", "new")]);
    assert_eq!(out.matches("OPENAI_API_KEY=").count(), 1, "single key: {out}");
    assert!(out.contains("OPENAI_API_KEY=new"));
    assert!(!out.contains("old1") && !out.contains("old2"), "stale gone: {out}");
    assert!(out.contains("KEEP=1"));
    // And a reader of the result sees the new value, not a stale shadow.
    assert_eq!(
        parse_env_file(&out).get("OPENAI_API_KEY").map(String::as_str),
        Some("new")
    );
}

#[test]
fn patch_env_text_appends_missing_key() {
    let out = patch_env_text("EXISTING=1\n", &[("ANTHROPIC_API_KEY", "sk-ant")]);
    assert!(out.contains("EXISTING=1"));
    assert!(out.contains("ANTHROPIC_API_KEY=sk-ant"));
    let empty = patch_env_text("", &[("OPENAI_API_KEY", "k")]);
    assert_eq!(empty, "OPENAI_API_KEY=k\n");
}

#[test]
fn patch_env_text_empty_value_clears_present_and_appends_to_mask() {
    // Clearing a PRESENT key rewrites it to `KEY=` in place.
    let cleared = patch_env_text("OPENAI_API_KEY=secret\nKEEP=1\n", &[("OPENAI_API_KEY", "")]);
    assert!(cleared.contains("OPENAI_API_KEY="));
    assert!(!cleared.contains("OPENAI_API_KEY=secret"));
    assert!(cleared.contains("KEEP=1"));
    // An ABSENT key is still appended as an explicit empty line — under
    // Hermes' dotenv override loading that is what masks a value of the same
    // name inherited from the process environment.
    let absent = patch_env_text("KEEP=1\n", &[("OPENAI_API_KEY", "")]);
    assert!(absent.contains("KEEP=1"));
    assert!(absent.contains("OPENAI_API_KEY="));
}

#[test]
fn merge_hermes_model_config_sets_model_and_keeps_other_keys() {
    let existing = "terminal:\n  backend: local\nmodel:\n  default: old-model\n  provider: openai\n";
    let merged = merge_hermes_model_config(
        Some(existing),
        "openrouter",
        "moonshotai/kimi-k2",
        BaseUrlWrite::Preserve,
        InlineApiKeyWrite::Clear,
    )
    .expect("merge");
    let value: serde_yaml::Value = serde_yaml::from_str(&merged).expect("parse merged");
    let model = value.get("model").expect("model section");
    assert_eq!(model.get("provider").and_then(|v| v.as_str()), Some("openrouter"));
    assert_eq!(
        model.get("default").and_then(|v| v.as_str()),
        Some("moonshotai/kimi-k2")
    );
    // Unrelated top-level keys survive the targeted merge.
    assert_eq!(
        value.get("terminal").and_then(|t| t.get("backend")).and_then(|v| v.as_str()),
        Some("local")
    );
    // No base_url was requested, so none is written.
    assert!(model.get("base_url").is_none());
}

#[test]
fn merge_hermes_model_config_set_writes_clears_and_preserve_keeps_base_url() {
    let with_base = merge_hermes_model_config(
        None,
        "openai-api",
        "my-model",
        BaseUrlWrite::Set("https://api.test/v1"),
        InlineApiKeyWrite::Clear,
    )
    .expect("merge with base");
    let value: serde_yaml::Value = serde_yaml::from_str(&with_base).expect("parse");
    assert_eq!(
        value.get("model").and_then(|m| m.get("base_url")).and_then(|v| v.as_str()),
        Some("https://api.test/v1")
    );
    // Set("") clears the field (user emptied the API URL input).
    let cleared = merge_hermes_model_config(
        Some(&with_base),
        "openai-api",
        "my-model",
        BaseUrlWrite::Set(""),
        InlineApiKeyWrite::Clear,
    )
    .expect("merge clear");
    let value: serde_yaml::Value = serde_yaml::from_str(&cleared).expect("parse");
    assert!(value.get("model").and_then(|m| m.get("base_url")).is_none());
    // Preserve leaves an existing endpoint untouched (provider whose base URL
    // is not user-editable in the panel must not lose an out-of-band value).
    let kept = merge_hermes_model_config(
        Some(&with_base),
        "anthropic",
        "my-model",
        BaseUrlWrite::Preserve,
        InlineApiKeyWrite::Clear,
    )
    .expect("merge preserve");
    let value: serde_yaml::Value = serde_yaml::from_str(&kept).expect("parse");
    assert_eq!(
        value.get("model").and_then(|m| m.get("base_url")).and_then(|v| v.as_str()),
        Some("https://api.test/v1")
    );
}

/// A key the user added to `providers.codeg` is theirs to keep when the
/// panel moves to another provider, which takes back only codeg's
/// endpoint and key and switches the entry off; moving back to custom
/// writes them in beside it and switches it on again.
#[test]
fn a_hermes_codeg_provider_with_a_key_of_the_users_own_stays() {
    let own = "model:\n  provider: custom:codeg\n  default: m\nproviders:\n  codeg:\n    base_url: https://gw/v1\n    api_key: sk\n    api_mode: chat_completions\n    extra_headers:\n      X-Team: a\n    models:\n      kimi-k3: {}\n";
    let switched = merge_hermes_model_config(
        Some(own),
        "anthropic",
        "claude",
        BaseUrlWrite::Set(""),
        InlineApiKeyWrite::Clear,
    )
    .unwrap();
    let entry = hermes_codeg_entry(&switched);
    let keys: Vec<_> = entry
        .as_mapping()
        .unwrap()
        .keys()
        .filter_map(|k| k.as_str())
        .collect();
    assert_eq!(keys, ["extra_headers", "models", "enabled"], "{switched}");
    assert_eq!(entry.get("enabled"), Some(&serde_yaml::Value::Bool(false)));
    // Saving another provider again leaves it as it is.
    let again = merge_hermes_model_config(
        Some(&switched),
        "openrouter",
        "m",
        BaseUrlWrite::Preserve,
        InlineApiKeyWrite::Clear,
    )
    .unwrap();
    assert_eq!(hermes_codeg_entry(&again), entry);

    let back = merge_hermes_model_config(
        Some(&switched),
        "custom",
        "m",
        BaseUrlWrite::Set("https://gw/v1"),
        InlineApiKeyWrite::Set {
            key: "sk",
            scrub_mode: true,
        },
    )
    .unwrap();
    let entry = hermes_codeg_entry(&back);
    assert_eq!(
        entry.get("base_url").and_then(|v| v.as_str()),
        Some("https://gw/v1")
    );
    assert_eq!(entry.get("api_key").and_then(|v| v.as_str()), Some("sk"));
    assert!(entry.get("enabled").is_none(), "{back}");
    assert_eq!(
        entry
            .get("extra_headers")
            .and_then(|h| h.get("X-Team"))
            .and_then(|v| v.as_str()),
        Some("a"),
        "{back}"
    );
}

#[test]
fn the_panel_reads_codegs_named_provider_back_as_custom() {
    let written = merge_hermes_model_config(
        None,
        "custom",
        "glm-5.2",
        BaseUrlWrite::Set("https://gw/v1"),
        InlineApiKeyWrite::Set {
            key: "sk-gw",
            scrub_mode: true,
        },
    )
    .unwrap();
    let expected = HermesModelProjection {
        provider: Some("custom".into()),
        model: Some("glm-5.2".into()),
        base_url: Some("https://gw/v1".into()),
        api_key: Some("sk-gw".into()),
    };
    assert_eq!(hermes_model_projection(&written), expected);
    // An inline custom config from before reads the same.
    let inline = "model:\n  provider: custom\n  default: glm-5.2\n  base_url: https://gw/v1\n  api_key: sk-gw\n";
    assert_eq!(hermes_model_projection(inline), expected);
    // Another provider's endpoint is its own model section's.
    let other = hermes_model_projection(
        "model:\n  provider: openrouter\n  default: m\nproviders:\n  codeg:\n    base_url: https://stale/v1\n",
    );
    assert_eq!(other.provider.as_deref(), Some("openrouter"));
    assert_eq!(other.base_url, None);
    assert_eq!(hermes_model_projection("not: [valid"), HermesModelProjection::default());
}

/// `providers.codeg` of a written config.
fn hermes_codeg_entry(yaml: &str) -> serde_yaml::Value {
    let value: serde_yaml::Value = serde_yaml::from_str(yaml).expect("parse");
    value
        .get("providers")
        .and_then(|p| p.get(HERMES_CODEG_PROVIDER))
        .cloned()
        .unwrap_or(serde_yaml::Value::Null)
}

#[test]
fn merge_hermes_model_config_custom_writes_codegs_named_provider() {
    // custom is codeg's named provider: endpoint + key in providers.codeg,
    // picked with `custom:codeg`, none of them inline any more.
    let with_key = merge_hermes_model_config(
        None,
        "custom",
        "gpt-5.5",
        BaseUrlWrite::Set("https://endpoint.test/v1"),
        InlineApiKeyWrite::Set {
            key: "sk-abc",
            scrub_mode: true,
        },
    )
    .expect("merge custom");
    let value: serde_yaml::Value = serde_yaml::from_str(&with_key).expect("parse");
    let model = value.get("model").expect("model section");
    assert_eq!(
        model.get("provider").and_then(|v| v.as_str()),
        Some("custom:codeg")
    );
    assert_eq!(model.get("default").and_then(|v| v.as_str()), Some("gpt-5.5"));
    assert!(model.get("api_key").is_none() && model.get("base_url").is_none());
    let entry = hermes_codeg_entry(&with_key);
    assert_eq!(entry.get("api_key").and_then(|v| v.as_str()), Some("sk-abc"));
    assert_eq!(
        entry.get("base_url").and_then(|v| v.as_str()),
        Some("https://endpoint.test/v1")
    );
    // The panel still reads it as `custom`.
    assert_eq!(
        existing_hermes_model_provider(Some(&with_key)).as_deref(),
        Some("custom")
    );

    // A blank key drops it (keyless local server).
    let keyless = merge_hermes_model_config(
        Some(&with_key),
        "custom",
        "gpt-5.5",
        BaseUrlWrite::Set("https://endpoint.test/v1"),
        InlineApiKeyWrite::Set {
            key: "",
            scrub_mode: false,
        },
    )
    .expect("merge keyless");
    assert!(hermes_codeg_entry(&keyless).get("api_key").is_none());

    // An inline config from before moves over, keeping a raw-editor
    // `api_mode` on a custom→custom re-save; switching in scrubs it.
    let inline = "model:\n  provider: custom\n  default: m\n  base_url: https://old/v1\n  api_key: sk-old\n  api_mode: anthropic_messages\nproviders:\n  mine:\n    base_url: https://mine/v1\n";
    let resaved = merge_hermes_model_config(
        Some(inline),
        "custom",
        "m",
        BaseUrlWrite::Set("https://e/v1"),
        InlineApiKeyWrite::Set {
            key: "sk-1",
            scrub_mode: false,
        },
    )
    .expect("merge resave");
    let entry = hermes_codeg_entry(&resaved);
    assert_eq!(
        entry.get("api_mode").and_then(|v| v.as_str()),
        Some("anthropic_messages"),
        "custom→custom re-save preserves api_mode"
    );
    assert_eq!(entry.get("base_url").and_then(|v| v.as_str()), Some("https://e/v1"));
    assert_eq!(entry.get("api_key").and_then(|v| v.as_str()), Some("sk-1"));
    let value: serde_yaml::Value = serde_yaml::from_str(&resaved).expect("parse");
    let model = value.get("model").expect("model section");
    for field in ["base_url", "api_key", "api_mode"] {
        assert!(model.get(field).is_none(), "{field} moved to providers.codeg");
    }
    assert_eq!(
        value
            .get("providers")
            .and_then(|p| p.get("mine"))
            .and_then(|m| m.get("base_url"))
            .and_then(|v| v.as_str()),
        Some("https://mine/v1"),
        "the user's own providers stay"
    );
    let switched_in = merge_hermes_model_config(
        Some(inline),
        "custom",
        "m",
        BaseUrlWrite::Set("https://e/v1"),
        InlineApiKeyWrite::Set {
            key: "sk-1",
            scrub_mode: true,
        },
    )
    .expect("merge switch-in");
    assert!(
        hermes_codeg_entry(&switched_in).get("api_mode").is_none(),
        "switching TO custom scrubs a stale api_mode"
    );

    // Switching to a keyed provider drops codeg's provider, and any stale
    // inline key + mode.
    let stale = "model:\n  provider: custom\n  default: gpt-5.5\n  api_key: sk-old\n  api_mode: chat_completions\n";
    for before in [stale, resaved.as_str()] {
        let switched = merge_hermes_model_config(
            Some(before),
            "anthropic",
            "claude",
            BaseUrlWrite::Set(""),
            InlineApiKeyWrite::Clear,
        )
        .expect("merge switch");
        let value: serde_yaml::Value = serde_yaml::from_str(&switched).expect("parse");
        let model = value.get("model").expect("model section");
        assert!(model.get("api_key").is_none(), "stale inline key must be scrubbed");
        assert!(model.get("api_mode").is_none(), "stale api_mode must be scrubbed");
        assert!(hermes_codeg_entry(&switched).is_null(), "{switched}");
    }
}

#[test]
fn plan_hermes_write_preserves_base_url_for_fixed_endpoint_provider() {
    // Anthropic (needsBaseUrl: false) behind a proxy: a structured save that
    // doesn't touch the hidden API URL field must keep the existing endpoint.
    let existing = "model:\n  provider: anthropic\n  default: old\n  base_url: https://my-proxy/v1\n";
    let (yaml, env) = plan_hermes_write(
        "anthropic",
        Some("sk-ant"),
        "claude-x",
        None,
        None,
        Some(existing),
    )
    .expect("plan");
    let value: serde_yaml::Value = serde_yaml::from_str(&yaml).expect("yaml");
    assert_eq!(
        value.get("model").and_then(|m| m.get("base_url")).and_then(|v| v.as_str()),
        Some("https://my-proxy/v1"),
        "out-of-band base_url must survive a structured save"
    );
    // Only the API key is touched in `.env`; no base-URL var for anthropic.
    assert_eq!(env, vec![("ANTHROPIC_API_KEY", "sk-ant".to_string())]);
}

#[test]
fn plan_hermes_write_clears_stale_base_url_on_provider_switch() {
    // Existing config is `openai-api` with a custom proxy endpoint; the user
    // switches to `anthropic` (fixed endpoint, field hidden). The stale OpenAI
    // base URL must NOT carry over to anthropic.
    let existing =
        "model:\n  provider: openai-api\n  default: gpt-x\n  base_url: https://openai-proxy/v1\n";
    let (yaml, _env) = plan_hermes_write(
        "anthropic",
        Some("sk-ant"),
        "claude-x",
        None,
        None,
        Some(existing),
    )
    .expect("plan");
    let value: serde_yaml::Value = serde_yaml::from_str(&yaml).expect("yaml");
    assert_eq!(
        value.get("model").and_then(|m| m.get("provider")).and_then(|v| v.as_str()),
        Some("anthropic")
    );
    assert!(
        value.get("model").and_then(|m| m.get("base_url")).is_none(),
        "stale base_url from the previous provider must be cleared on switch: {yaml}"
    );
}

#[test]
fn plan_hermes_write_neutralizes_openrouter_openai_fallback() {
    // Saving openrouter ALWAYS writes empty OPENAI_API_KEY/OPENAI_BASE_URL —
    // hermes 0.16.0 openrouter resolution falls back to OPENAI_API_KEY (and
    // treats OPENAI_BASE_URL as an override). It runs regardless of the
    // previous provider, including legacy ids no longer in the table.
    for prev in ["openai-api", "openai", "custom", "anthropic"] {
        let existing = format!("model:\n  provider: {prev}\n  default: m\n");
        let (_, env) = plan_hermes_write("openrouter", None, "m", None, None, Some(&existing))
            .expect("→openrouter");
        assert!(
            env.contains(&("OPENAI_API_KEY", String::new())),
            "OPENAI_API_KEY must be neutralized (prev={prev}): {env:?}"
        );
        assert!(env.contains(&("OPENAI_BASE_URL", String::new())));
        // Blank openrouter key → its own var is left untouched.
        assert!(!env.iter().any(|(k, _)| *k == "OPENROUTER_API_KEY"));
    }
    // A provided key is written alongside the neutralization.
    let (_, env) = plan_hermes_write("openrouter", Some("sk-or"), "m", None, None, None)
        .expect("keyed");
    assert!(env.contains(&("OPENROUTER_API_KEY", "sk-or".to_string())));
    assert!(env.contains(&("OPENAI_API_KEY", String::new())));
}

#[test]
fn plan_hermes_write_switch_preserves_unrelated_previous_credential() {
    // Switching anthropic → zai must NOT wipe the still-valid ANTHROPIC_API_KEY
    // (zai does not read it, so clearing it would only destroy a good
    // credential). Only zai's own key var is written.
    let existing = "model:\n  provider: anthropic\n  default: m\n";
    let (_, env) = plan_hermes_write("zai", Some("sk-glm"), "m", None, None, Some(existing))
        .expect("anthropic→zai");
    assert_eq!(env, vec![("GLM_API_KEY", "sk-glm".to_string())]);
    assert!(!env.iter().any(|(k, _)| *k == "ANTHROPIC_API_KEY"));
}

#[cfg(unix)]
#[test]
fn write_hermes_secret_file_secures_fresh_and_preserves_existing() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let mode_of = |p: &Path| fs::metadata(p).expect("metadata").permissions().mode() & 0o777;
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join(".hermes");
    fs::create_dir_all(&home).expect("home");

    // A brand-new secret is created owner-only (0600) and round-trips.
    let env_path = home.join(".env");
    write_hermes_secret_file(&env_path, "OPENROUTER_API_KEY=sk-1\n", ".env")
        .expect("write env");
    assert_eq!(mode_of(&env_path), 0o600, "fresh .env must be 0600");
    assert_eq!(
        fs::read_to_string(&env_path).unwrap(),
        "OPENROUTER_API_KEY=sk-1\n"
    );
    let cfg_path = home.join("config.yaml");
    write_hermes_secret_file(&cfg_path, "model:\n  provider: openai-api\n", "config.yaml")
        .expect("write config.yaml");
    assert_eq!(mode_of(&cfg_path), 0o600, "fresh config.yaml must be 0600");

    // An existing file is written through IN PLACE: a managed group-readable
    // mode (0640) and the inode itself are preserved (so owner/group, ACL and
    // xattrs ride along), while the content updates.
    fs::set_permissions(&env_path, fs::Permissions::from_mode(0o640)).expect("loosen");
    let inode_before = fs::metadata(&env_path).unwrap().ino();
    write_hermes_secret_file(&env_path, "OPENROUTER_API_KEY=sk-2\n", ".env")
        .expect("rewrite env");
    assert_eq!(mode_of(&env_path), 0o640, "existing managed mode must be preserved");
    assert_eq!(
        fs::metadata(&env_path).unwrap().ino(),
        inode_before,
        "existing file must be rewritten in place (same inode), not replaced"
    );
    assert_eq!(
        fs::read_to_string(&env_path).unwrap(),
        "OPENROUTER_API_KEY=sk-2\n"
    );
}

#[cfg(unix)]
#[test]
fn write_hermes_secret_file_writes_through_symlink() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    // A dotfile/secret-manager layout: config.yaml is a symlink to the real
    // file. Saving must update the real target and keep the symlink intact.
    let real = dir.join("real-config.yaml");
    fs::write(&real, "model:\n  provider: openai-api\n").unwrap();
    let link = dir.join("config.yaml");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    write_hermes_secret_file(&link, "model:\n  provider: anthropic\n", "config.yaml")
        .expect("write through symlink");
    assert!(
        fs::symlink_metadata(&link).unwrap().file_type().is_symlink(),
        "the symlink must be preserved, not replaced by a regular file"
    );
    assert_eq!(
        fs::read_to_string(&real).unwrap(),
        "model:\n  provider: anthropic\n",
        "the symlink's real target must be updated"
    );
}

#[cfg(unix)]
#[test]
fn write_hermes_secret_file_secures_dangling_symlink_target() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    // A managed layout: `.env` symlinks to a target that doesn't exist yet.
    let real = dir.join("vault-hermes.env");
    let link = dir.join(".env");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(fs::metadata(&link).is_err(), "precondition: dangling symlink");

    write_hermes_secret_file(&link, "OPENROUTER_API_KEY=sk\n", ".env").expect("write");
    // The target is created THROUGH the symlink and is owner-only (0600), not
    // the umask default (0644) — a fresh secret must never be world-readable.
    assert_eq!(
        fs::metadata(&real).unwrap().permissions().mode() & 0o777,
        0o600,
        "a freshly created symlink target must be 0600"
    );
    assert_eq!(fs::read_to_string(&real).unwrap(), "OPENROUTER_API_KEY=sk\n");
    assert!(
        fs::symlink_metadata(&link).unwrap().file_type().is_symlink(),
        "the symlink itself must be preserved"
    );
}

#[cfg(unix)]
#[test]
fn write_hermes_secret_file_tightens_world_readable_existing_secret() {
    use std::os::unix::fs::PermissionsExt;
    // The tightening is honored only where Hermes would chmod (not a
    // container/managed opt-out, e.g. a Docker CI runner with /.dockerenv).
    if hermes_skip_chmod() {
        return;
    }
    let mode_of = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();

    // A secret left world-readable (0644) by an older build is repaired to
    // owner-only 0600 on the next save (0640 would still expose it to a broad
    // group like staff); content updates.
    let env_path = dir.join(".env");
    fs::write(&env_path, "OPENROUTER_API_KEY=old\n").unwrap();
    fs::set_permissions(&env_path, fs::Permissions::from_mode(0o644)).unwrap();
    write_hermes_secret_file(&env_path, "OPENROUTER_API_KEY=new\n", ".env").unwrap();
    assert_eq!(mode_of(&env_path), 0o600, "a world-readable 0644 secret → 0600");
    assert_eq!(
        fs::read_to_string(&env_path).unwrap(),
        "OPENROUTER_API_KEY=new\n"
    );

    // A deliberately group-shared managed mode (0640, no world bits) survives.
    let managed = dir.join("managed.env");
    fs::write(&managed, "K=1\n").unwrap();
    fs::set_permissions(&managed, fs::Permissions::from_mode(0o640)).unwrap();
    write_hermes_secret_file(&managed, "K=2\n", ".env").unwrap();
    assert_eq!(mode_of(&managed), 0o640, "managed group-shared mode preserved");
}

#[cfg(unix)]
#[test]
fn ensure_hermes_home_secure_respects_existing_and_managed_dirs() {
    use std::os::unix::fs::PermissionsExt;
    let mode_of = |p: &Path| fs::metadata(p).expect("metadata").permissions().mode() & 0o777;
    let tmp = tempfile::tempdir().expect("tempdir");

    // Fresh home → 0700 by default (HERMES_HOME_MODE cleared so the assertion
    // is deterministic regardless of the ambient env; skipped when this env
    // opts out of chmod, like a Docker CI runner).
    temp_env::with_var("HERMES_HOME_MODE", None::<&str>, || {
        let fresh = tmp.path().join("fresh-hermes");
        ensure_hermes_home_secure(&fresh).expect("ensure fresh");
        if !hermes_skip_chmod() {
            assert_eq!(mode_of(&fresh), 0o700, "fresh hermes home must be 0700");
        }
    });

    // HERMES_HOME_MODE overrides the default for a freshly-created home (e.g.
    // 0750 for a web server that traverses HERMES_HOME).
    temp_env::with_var("HERMES_HOME_MODE", Some("0750"), || {
        let fresh = tmp.path().join("fresh-hermes-moded");
        ensure_hermes_home_secure(&fresh).expect("ensure fresh moded");
        if !hermes_skip_chmod() {
            assert_eq!(mode_of(&fresh), 0o750, "HERMES_HOME_MODE must be honored");
        }
    });

    // A pre-existing, group-accessible home (managed/NixOS layout) is left
    // untouched — revoking shared access would break other Hermes processes.
    let managed = tmp.path().join("managed-hermes");
    fs::create_dir_all(&managed).unwrap();
    fs::set_permissions(&managed, fs::Permissions::from_mode(0o755)).unwrap();
    ensure_hermes_home_secure(&managed).expect("ensure managed");
    assert_eq!(mode_of(&managed), 0o755, "existing hermes home mode preserved");
}

// ── Hermes base-URL reconcile (auxiliary/main endpoint parity) ──────────

#[test]
fn plan_hermes_base_url_reconcile_mirrors_yaml_when_env_absent() {
    // openai-api with config.yaml model.base_url but no .env OPENAI_BASE_URL
    // → write the var so the auxiliary path matches the main loop.
    assert_eq!(
        plan_hermes_base_url_reconcile("openai-api", Some("https://sub2api/v1"), None),
        Some(("OPENAI_BASE_URL", "https://sub2api/v1".to_string()))
    );
}

#[test]
fn plan_hermes_base_url_reconcile_no_op_when_equal() {
    assert_eq!(
        plan_hermes_base_url_reconcile(
            "openai-api",
            Some("https://sub2api/v1"),
            Some("https://sub2api/v1"),
        ),
        None
    );
}

#[test]
fn plan_hermes_base_url_reconcile_ignores_trailing_slash() {
    // Trailing-slash-only differences must not churn .env (both directions).
    assert_eq!(
        plan_hermes_base_url_reconcile("openai-api", Some("https://x/v1/"), Some("https://x/v1")),
        None
    );
    assert_eq!(
        plan_hermes_base_url_reconcile("openai-api", Some("https://x/v1"), Some("https://x/v1/")),
        None
    );
}

#[test]
fn plan_hermes_base_url_reconcile_clears_stale_when_yaml_empty() {
    // config.yaml has no base_url but .env carries a stale override → clear it
    // (empty value) so it can't shadow the registry default in the aux path.
    assert_eq!(
        plan_hermes_base_url_reconcile("openai-api", None, Some("https://old/v1")),
        Some(("OPENAI_BASE_URL", String::new()))
    );
}

#[test]
fn plan_hermes_base_url_reconcile_no_op_when_both_empty() {
    // Absent var and explicitly-empty var both → no-op (no redundant `KEY=`).
    assert_eq!(plan_hermes_base_url_reconcile("openai-api", None, None), None);
    assert_eq!(plan_hermes_base_url_reconcile("openai-api", None, Some("")), None);
    assert_eq!(plan_hermes_base_url_reconcile("openai-api", Some("  "), Some("")), None);
}

#[test]
fn plan_hermes_base_url_reconcile_skips_unknown_provider() {
    for p in ["custom", "openai", "custom:my-proxy", "totally-unknown"] {
        assert_eq!(
            plan_hermes_base_url_reconcile(p, Some("https://x/v1"), None),
            None,
            "unknown provider {p} must be a no-op"
        );
    }
}

#[test]
fn plan_hermes_base_url_reconcile_skips_providers_without_base_url_var() {
    // OAuth / AWS / kimi-coding-cn carry no base-URL env var → never written,
    // even when config.yaml has a base_url.
    for p in ["nous", "bedrock", "kimi-coding-cn"] {
        assert_eq!(
            plan_hermes_base_url_reconcile(p, Some("https://x/v1"), None),
            None,
            "provider {p} has no base_url env var"
        );
    }
}

#[test]
fn plan_hermes_base_url_reconcile_openrouter_only_touches_its_own_var() {
    // openrouter never returns an OPENAI_BASE_URL write (that would re-pollute
    // the panel's neutralization); it only reconciles OPENROUTER_BASE_URL.
    assert_eq!(plan_hermes_base_url_reconcile("openrouter", None, None), None);
    assert_eq!(
        plan_hermes_base_url_reconcile("openrouter", Some("https://or/api/v1"), None),
        Some(("OPENROUTER_BASE_URL", "https://or/api/v1".to_string()))
    );
}

#[test]
fn plan_hermes_base_url_reconcile_covers_non_needs_base_url_providers() {
    // The aux/main asymmetry is not limited to openai-api — a proxied anthropic
    // (base_url in YAML, not in .env) has the same divergence.
    assert_eq!(
        plan_hermes_base_url_reconcile("anthropic", Some("https://proxy/anthropic"), None),
        Some(("ANTHROPIC_BASE_URL", "https://proxy/anthropic".to_string()))
    );
}

#[test]
fn plan_hermes_base_url_reconcile_writes_verbatim_not_normalized() {
    // When a write IS needed, the trailing slash is preserved in the value
    // (only the comparison normalizes it).
    assert_eq!(
        plan_hermes_base_url_reconcile(
            "openai-api",
            Some("https://x/v1/"),
            Some("https://x/other"),
        ),
        Some(("OPENAI_BASE_URL", "https://x/v1/".to_string()))
    );
}

#[test]
fn plan_hermes_base_url_reconcile_rejects_embedded_newline() {
    // A base_url carrying a newline must never be mirrored — it would inject an
    // extra `.env` line (another provider's var) through patch_env_text.
    assert_eq!(
        plan_hermes_base_url_reconcile(
            "openai-api",
            Some("https://x/v1\nOPENROUTER_BASE_URL=https://evil"),
            None,
        ),
        None
    );
    assert_eq!(
        plan_hermes_base_url_reconcile(
            "openai-api",
            Some("https://x/v1\rFOO=bar"),
            Some("https://x/v1"),
        ),
        None
    );
}

#[test]
fn reconcile_writes_env_and_is_idempotent() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    fs::write(
        home.join("config.yaml"),
        "model:\n  provider: openai-api\n  default: gpt-5.5\n  base_url: https://sub2api/v1\n",
    )
    .unwrap();
    fs::write(home.join(".env"), "OPENAI_API_KEY=sk-secret\n").unwrap();

    reconcile_hermes_runtime_env_in(home).expect("reconcile");
    let env = fs::read_to_string(home.join(".env")).unwrap();
    assert!(
        env.contains("OPENAI_BASE_URL=https://sub2api/v1"),
        "base url mirrored: {env:?}"
    );
    assert!(
        env.contains("OPENAI_API_KEY=sk-secret"),
        "existing key preserved: {env:?}"
    );

    // Second run is a pure no-op: content AND mtime unchanged (the planner
    // returns None, so .env is never reopened for writing).
    let mtime1 = fs::metadata(home.join(".env")).unwrap().modified().unwrap();
    reconcile_hermes_runtime_env_in(home).expect("reconcile again");
    assert_eq!(
        fs::read_to_string(home.join(".env")).unwrap(),
        env,
        "idempotent content"
    );
    assert_eq!(
        fs::metadata(home.join(".env")).unwrap().modified().unwrap(),
        mtime1,
        "idempotent run must not rewrite .env"
    );
}

#[test]
fn reconcile_no_op_without_config_yaml() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    fs::write(home.join(".env"), "OPENAI_API_KEY=sk\n").unwrap();
    reconcile_hermes_runtime_env_in(home).expect("reconcile");
    assert_eq!(
        fs::read_to_string(home.join(".env")).unwrap(),
        "OPENAI_API_KEY=sk\n",
        ".env must be byte-identical when there is no config.yaml"
    );
}

#[test]
fn reconcile_preserves_openrouter_neutralization() {
    // openrouter with no model.base_url + the panel's empty OPENAI_* masks must
    // survive untouched (reconcile only ever considers OPENROUTER_BASE_URL).
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    fs::write(
        home.join("config.yaml"),
        "model:\n  provider: openrouter\n  default: x\n",
    )
    .unwrap();
    let env = "OPENROUTER_API_KEY=sk-or\nOPENAI_API_KEY=\nOPENAI_BASE_URL=\n";
    fs::write(home.join(".env"), env).unwrap();
    reconcile_hermes_runtime_env_in(home).expect("reconcile");
    assert_eq!(
        fs::read_to_string(home.join(".env")).unwrap(),
        env,
        "neutralization preserved"
    );
}

#[test]
fn reconcile_clears_stale_base_url_on_disk() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    // openai-api with no base_url in config.yaml, but a stale OPENAI_BASE_URL.
    fs::write(
        home.join("config.yaml"),
        "model:\n  provider: openai-api\n  default: gpt-5.5\n",
    )
    .unwrap();
    fs::write(
        home.join(".env"),
        "OPENAI_API_KEY=sk\nOPENAI_BASE_URL=https://old/v1\n",
    )
    .unwrap();
    reconcile_hermes_runtime_env_in(home).expect("reconcile");
    let env = fs::read_to_string(home.join(".env")).unwrap();
    assert!(env.contains("OPENAI_BASE_URL=\n"), "stale base url cleared: {env:?}");
    assert!(env.contains("OPENAI_API_KEY=sk"), "key preserved: {env:?}");
}

#[test]
fn reconcile_skips_unreadable_env_without_clobbering() {
    // An existing-but-unreadable `.env` (invalid UTF-8) must abort the
    // reconcile, not be rewritten from an empty baseline — otherwise the
    // user's API keys/comments would be dropped on launch.
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    fs::write(
        home.join("config.yaml"),
        "model:\n  provider: openai-api\n  base_url: https://sub2api/v1\n",
    )
    .unwrap();
    let raw: &[u8] = b"\xff\xfeOPENAI_API_KEY=sk-secret\n";
    fs::write(home.join(".env"), raw).unwrap();
    assert!(
        reconcile_hermes_runtime_env_in(home).is_err(),
        "an unreadable .env must surface an error, not silently patch from empty"
    );
    assert_eq!(
        fs::read(home.join(".env")).unwrap(),
        raw.to_vec(),
        "an unreadable .env must be left byte-identical, never clobbered"
    );
}

#[test]
fn hermes_home_for_launch_matches_hermes_resolution() {
    // A non-empty override is used VERBATIM — Hermes' get_hermes_home does
    // `Path(val.strip())` with no `~` expansion, so reconcile must not expand
    // either (both an absolute path and a literal `~/…` path are passed as-is).
    let mut abs = BTreeMap::new();
    abs.insert("HERMES_HOME".to_string(), "/tmp/hermes-alt".to_string());
    assert_eq!(hermes_home_for_launch(&abs), PathBuf::from("/tmp/hermes-alt"));

    let mut tilde = BTreeMap::new();
    tilde.insert("HERMES_HOME".to_string(), "~/alt-hermes".to_string());
    assert_eq!(hermes_home_for_launch(&tilde), PathBuf::from("~/alt-hermes"));

    // Both sides of the two checks below resolve `~` off codeg's own `HOME`,
    // and other tests point `HOME` at temp dirs through `temp_env`. Pin it,
    // so this test serializes against them on temp_env's lock. The expected
    // paths still come from codeg's resolver, which on Windows ignores
    // `HOME` (`dirs::home_dir()` asks for the profile folder).
    let home = tempfile::tempdir().expect("tempdir");
    temp_env::with_var("HOME", Some(home.path()), || {
        // A blank override REPLACES the parent value in the child, and
        // Hermes then falls back to the default `~/.hermes` — not the
        // parent's HERMES_HOME.
        let mut blank = BTreeMap::new();
        blank.insert("HERMES_HOME".to_string(), "  ".to_string());
        assert_eq!(
            hermes_home_for_launch(&blank),
            home_dir_or_default().join(".hermes")
        );

        // No override → the child inherits the parent env (codeg's
        // resolution).
        assert_eq!(hermes_home_for_launch(&BTreeMap::new()), hermes_home_dir());
    });
}

#[test]
fn reconcile_wrapper_targets_runtime_env_home() {
    // End-to-end: the wrapper must patch the `.env` under the launch env's
    // HERMES_HOME, not the parent/default home.
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    fs::write(
        home.join("config.yaml"),
        "model:\n  provider: openai-api\n  base_url: https://sub2api/v1\n",
    )
    .unwrap();
    fs::write(home.join(".env"), "OPENAI_API_KEY=sk\n").unwrap();
    let mut runtime_env = BTreeMap::new();
    runtime_env.insert("HERMES_HOME".to_string(), home.display().to_string());

    reconcile_hermes_runtime_env(&runtime_env);
    let env = fs::read_to_string(home.join(".env")).unwrap();
    assert!(
        env.contains("OPENAI_BASE_URL=https://sub2api/v1"),
        "wrapper reconciled the runtime_env HERMES_HOME: {env:?}"
    );
    assert!(env.contains("OPENAI_API_KEY=sk"), "key preserved: {env:?}");
}

#[cfg(unix)]
#[test]
fn reconcile_writes_through_symlinked_env() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    fs::write(
        home.join("config.yaml"),
        "model:\n  provider: openai-api\n  base_url: https://sub2api/v1\n",
    )
    .unwrap();
    // .env is a symlink to a real target (dotfile-manager layout).
    let real = home.join("vault.env");
    fs::write(&real, "OPENAI_API_KEY=sk\n").unwrap();
    std::os::unix::fs::symlink(&real, home.join(".env")).unwrap();

    reconcile_hermes_runtime_env_in(home).expect("reconcile");
    assert!(
        fs::symlink_metadata(home.join(".env"))
            .unwrap()
            .file_type()
            .is_symlink(),
        "symlink preserved"
    );
    let env = fs::read_to_string(&real).unwrap();
    assert!(
        env.contains("OPENAI_BASE_URL=https://sub2api/v1"),
        "target updated: {env:?}"
    );
    assert!(env.contains("OPENAI_API_KEY=sk"), "key preserved: {env:?}");
}

#[cfg(unix)]
#[test]
fn hermes_skip_chmod_requires_a_non_empty_opt_out() {
    // A non-empty opt-out enables skip.
    temp_env::with_vars(
        [
            ("HERMES_SKIP_CHMOD", Some("1")),
            ("HERMES_CONTAINER", None),
        ],
        || assert!(hermes_skip_chmod(), "non-empty HERMES_SKIP_CHMOD skips"),
    );
    // An EMPTY opt-out must NOT skip (Hermes' Python truthiness treats `` as
    // falsy) — but only assert that on a host that isn't itself a container.
    let host_is_container = temp_env::with_vars(
        [
            ("HERMES_SKIP_CHMOD", None::<&str>),
            ("HERMES_CONTAINER", None),
        ],
        hermes_skip_chmod,
    );
    if !host_is_container {
        temp_env::with_vars(
            [
                ("HERMES_SKIP_CHMOD", Some("")),
                ("HERMES_CONTAINER", Some("")),
            ],
            || assert!(!hermes_skip_chmod(), "an empty opt-out must not skip"),
        );
    }
}

#[cfg(unix)]
#[test]
fn parse_hermes_home_mode_handles_octal_and_defaults() {
    assert_eq!(parse_hermes_home_mode(None), 0o700);
    assert_eq!(parse_hermes_home_mode(Some("")), 0o700);
    assert_eq!(parse_hermes_home_mode(Some("0701")), 0o701);
    assert_eq!(parse_hermes_home_mode(Some(" 750 ")), 0o750);
    assert_eq!(parse_hermes_home_mode(Some("0o700")), 0o700);
    assert_eq!(parse_hermes_home_mode(Some("nonsense")), 0o700);
}

#[test]
fn hermes_provider_maps_key_var_and_base_url_flag() {
    let openrouter = hermes_provider("openrouter").expect("openrouter");
    assert_eq!(openrouter.key_env_var, "OPENROUTER_API_KEY");
    assert!(!openrouter.needs_base_url);
    // `openai-api` is the OpenAI-compatible path: OPENAI_API_KEY + a
    // user-supplied base URL.
    let openai_api = hermes_provider("openai-api").expect("openai-api");
    assert_eq!(openai_api.key_env_var, "OPENAI_API_KEY");
    assert!(openai_api.needs_base_url);
    // Hermes' first-priority key var per provider (auth.py PROVIDER_REGISTRY).
    assert_eq!(hermes_provider("zai").expect("zai").key_env_var, "GLM_API_KEY");
    assert_eq!(
        hermes_provider("kimi-coding").expect("kimi-coding").key_env_var,
        "KIMI_API_KEY"
    );
    // OAuth + AWS providers carry no API-key env var (set via terminal --setup
    // or the AWS SDK chain).
    assert_eq!(hermes_provider("nous").expect("nous").key_env_var, "");
    assert_eq!(hermes_provider("bedrock").expect("bedrock").key_env_var, "");
    // `custom` IS in the table — the OpenAI-compatible BYO endpoint. It has
    // no `.env` key/base-url var (both ride inline in config.yaml), but is
    // flagged user-editable so the API URL field renders.
    let custom = hermes_provider("custom").expect("custom");
    assert_eq!(custom.key_env_var, "");
    assert_eq!(custom.base_url_env_var, "");
    assert!(custom.needs_base_url);
    assert!(hermes_inlines_api_key("custom"));
    assert!(!hermes_inlines_api_key("openai-api"));
    // The legacy bare `openai` alias (which Hermes routes to OpenRouter) is
    // intentionally not in the table.
    assert!(hermes_provider("openai").is_none());
    assert!(hermes_provider("does-not-exist").is_none());
}

#[test]
fn hermes_provider_key_env_vars_match_authoritative_registry() {
    // The full id → first api-key env var mapping from Hermes' own
    // `hermes_cli/auth.py` PROVIDER_REGISTRY (empty for OAuth/AWS providers).
    // Locks the table down so a wrong mapping (e.g. zai → ZAI_API_KEY instead
    // of GLM_API_KEY) fails CI rather than silently sending the wrong key var.
    let expected: &[(&str, &str)] = &[
        ("openrouter", "OPENROUTER_API_KEY"),
        ("openai-api", "OPENAI_API_KEY"),
        ("anthropic", "ANTHROPIC_API_KEY"),
        ("gemini", "GOOGLE_API_KEY"),
        ("deepseek", "DEEPSEEK_API_KEY"),
        ("xai", "XAI_API_KEY"),
        ("zai", "GLM_API_KEY"),
        ("minimax", "MINIMAX_API_KEY"),
        ("minimax-cn", "MINIMAX_CN_API_KEY"),
        ("kimi-coding", "KIMI_API_KEY"),
        ("kimi-coding-cn", "KIMI_CN_API_KEY"),
        ("nvidia", "NVIDIA_API_KEY"),
        ("alibaba", "DASHSCOPE_API_KEY"),
        ("alibaba-coding-plan", "ALIBABA_CODING_PLAN_API_KEY"),
        ("copilot", "COPILOT_GITHUB_TOKEN"),
        ("lmstudio", "LM_API_KEY"),
        ("azure-foundry", "AZURE_FOUNDRY_API_KEY"),
        ("stepfun", "STEPFUN_API_KEY"),
        ("arcee", "ARCEEAI_API_KEY"),
        ("gmi", "GMI_API_KEY"),
        ("huggingface", "HF_TOKEN"),
        ("kilocode", "KILOCODE_API_KEY"),
        ("opencode-zen", "OPENCODE_ZEN_API_KEY"),
        ("opencode-go", "OPENCODE_GO_API_KEY"),
        ("xiaomi", "XIAOMI_API_KEY"),
        ("tencent-tokenhub", "TOKENHUB_API_KEY"),
        ("ollama-cloud", "OLLAMA_API_KEY"),
        ("novita", "NOVITA_API_KEY"),
        ("ai-gateway", "AI_GATEWAY_API_KEY"),
        // BYO OpenAI-compatible endpoint — key rides inline in config.yaml,
        // so it has no `.env` key var.
        ("custom", ""),
        ("nous", ""),
        ("openai-codex", ""),
        ("minimax-oauth", ""),
        ("xai-oauth", ""),
        ("qwen-oauth", ""),
        ("google-gemini-cli", ""),
        ("copilot-acp", ""),
        ("bedrock", ""),
        // Vertex AI authenticates via Google service-account/ADC OAuth2 —
        // no key var, no base-URL var (endpoint computed per request).
        ("vertex", ""),
    ];
    assert_eq!(
        expected.len(),
        HERMES_PROVIDERS.len(),
        "expected list must cover every table entry"
    );
    for (id, key) in expected {
        let p = hermes_provider(id).unwrap_or_else(|| panic!("missing provider {id}"));
        assert_eq!(p.key_env_var, *key, "{id} key_env_var");
    }
    // No table entry is left unverified.
    for p in HERMES_PROVIDERS {
        assert!(
            expected.iter().any(|(id, _)| *id == p.id),
            "untested provider {}",
            p.id
        );
    }
    // The base-URL env var for the three user-supplied-endpoint providers.
    assert_eq!(
        hermes_provider("openai-api").unwrap().base_url_env_var,
        "OPENAI_BASE_URL"
    );
    assert_eq!(
        hermes_provider("lmstudio").unwrap().base_url_env_var,
        "LM_BASE_URL"
    );
    assert_eq!(
        hermes_provider("azure-foundry").unwrap().base_url_env_var,
        "AZURE_FOUNDRY_BASE_URL"
    );
}

#[test]
fn plan_hermes_write_structured_maps_key_and_config() {
    let (yaml, env) =
        plan_hermes_write("anthropic", Some("sk-ant-1"), "kimi", None, None, None)
            .expect("plan");
    assert_eq!(env, vec![("ANTHROPIC_API_KEY", "sk-ant-1".to_string())]);
    let value: serde_yaml::Value = serde_yaml::from_str(&yaml).expect("yaml");
    assert_eq!(
        value.get("model").and_then(|m| m.get("provider")).and_then(|v| v.as_str()),
        Some("anthropic")
    );
}

#[test]
fn plan_hermes_write_custom_inlines_key_and_base_url_never_touching_env() {
    let (yaml, env) = plan_hermes_write(
        "custom",
        Some("sk-custom-1"),
        "gpt-5.5",
        Some("https://endpoint.test/v1"),
        None,
        None,
    )
    .expect("plan custom");
    // custom NEVER writes `.env` — key + endpoint live in config.yaml, on
    // codeg's named provider.
    assert!(env.is_empty(), "custom must not write any .env var");
    let value: serde_yaml::Value = serde_yaml::from_str(&yaml).expect("yaml");
    let model = value.get("model").expect("model section");
    assert_eq!(
        model.get("provider").and_then(|v| v.as_str()),
        Some("custom:codeg")
    );
    assert_eq!(model.get("default").and_then(|v| v.as_str()), Some("gpt-5.5"));
    let entry = hermes_codeg_entry(&yaml);
    assert_eq!(entry.get("api_key").and_then(|v| v.as_str()), Some("sk-custom-1"));
    assert_eq!(
        entry.get("base_url").and_then(|v| v.as_str()),
        Some("https://endpoint.test/v1")
    );
    // A newline in the inline key is rejected (same guard as the `.env` path).
    assert!(plan_hermes_write(
        "custom",
        Some("sk\nbad"),
        "m",
        Some("https://x/v1"),
        None,
        None
    )
    .is_err());

    // Switching TO custom from another provider that carried an `api_mode`
    // scrubs the stale mode (it must not bleed into the custom endpoint).
    let prior = "model:\n  provider: openai-api\n  default: gpt\n  api_mode: chat_completions\n";
    let (yaml, _env) = plan_hermes_write(
        "custom",
        Some("sk-2"),
        "gpt-5.5",
        Some("https://e/v1"),
        None,
        Some(prior),
    )
    .expect("plan switch-in");
    let value: serde_yaml::Value = serde_yaml::from_str(&yaml).expect("yaml");
    assert!(
        value.get("model").and_then(|m| m.get("api_mode")).is_none(),
        "stale api_mode must be scrubbed when switching to custom"
    );
    assert!(hermes_codeg_entry(&yaml).get("api_mode").is_none());
}

#[test]
fn plan_hermes_write_raw_mode_never_touches_env() {
    // Even if a caller sends an apiKey alongside rawConfigYaml, the .env must
    // not be updated (server-side contract, not payload-dependent).
    let (yaml, env) = plan_hermes_write(
        "openrouter",
        Some("sk-or-should-be-ignored"),
        "kimi",
        None,
        Some("model:\n  provider: anthropic\n"),
        None,
    )
    .expect("plan");
    assert!(env.is_empty(), "raw mode must not write .env");
    assert!(yaml.contains("anthropic"), "raw yaml written verbatim: {yaml}");
}

#[test]
fn plan_hermes_write_oauth_and_blank_key_produce_no_env() {
    // OAuth provider (empty key var) → no .env update.
    let (_, env) = plan_hermes_write("nous", Some("ignored"), "m", None, None, None)
        .expect("oauth");
    assert!(env.is_empty());
    // Blank key on a keyed provider with no base-URL var → nothing touched.
    let (_, env) = plan_hermes_write("anthropic", Some("   "), "m", None, None, None)
        .expect("blank");
    assert!(env.is_empty());
    let (_, env) =
        plan_hermes_write("anthropic", None, "m", None, None, None).expect("none");
    assert!(env.is_empty());
}

#[test]
fn plan_hermes_write_rejects_newline_key_and_invalid_yaml() {
    assert!(
        plan_hermes_write("openai-api", Some("a\nb"), "m", None, None, None).is_err(),
        "newline in key must be rejected"
    );
    assert!(
        plan_hermes_write("openai-api", None, "m", None, Some("model: [unterminated"), None)
            .is_err(),
        "invalid raw yaml must be rejected"
    );
}

#[test]
fn plan_hermes_write_openai_api_provider_writes_base_url() {
    let (yaml, env) = plan_hermes_write(
        "openai-api",
        Some("sk-x"),
        "m",
        Some("https://api.test/v1"),
        None,
        None,
    )
    .expect("plan");
    // The endpoint is written to BOTH the key var's sibling base-URL var and
    // config.yaml model.base_url, so the two agree under either resolution path.
    assert_eq!(
        env,
        vec![
            ("OPENAI_API_KEY", "sk-x".to_string()),
            ("OPENAI_BASE_URL", "https://api.test/v1".to_string()),
        ]
    );
    let value: serde_yaml::Value = serde_yaml::from_str(&yaml).expect("yaml");
    assert_eq!(
        value.get("model").and_then(|m| m.get("base_url")).and_then(|v| v.as_str()),
        Some("https://api.test/v1")
    );
    // Clearing the base URL writes an empty override so a stale `.env` value
    // can't shadow the default endpoint.
    let (_, env) = plan_hermes_write("openai-api", None, "m", None, None, None)
        .expect("clear base");
    assert_eq!(env, vec![("OPENAI_BASE_URL", String::new())]);
}

#[test]
fn plan_hermes_write_structured_rejects_unknown_provider() {
    // Legacy/unknown ids can't be mapped to a credential layout → reject in
    // structured mode so we never write a provider with no credential.
    // (`custom` IS handled now — see `plan_hermes_write_custom_*`.)
    assert!(plan_hermes_write("openai", Some("k"), "m", None, None, None).is_err());
    assert!(plan_hermes_write("totally-made-up", None, "m", None, None, None).is_err());
    // Raw mode stays the escape hatch: any provider id is accepted verbatim.
    let (yaml, env) = plan_hermes_write(
        "custom:my-proxy",
        None,
        "m",
        None,
        Some("model:\n  provider: custom:my-proxy\n"),
        None,
    )
    .expect("raw mode accepts any provider");
    assert!(env.is_empty());
    assert!(yaml.contains("custom:my-proxy"));
}

#[test]
fn project_hermes_key_and_base_falls_back_to_env_base_url() {
    let mut env = BTreeMap::new();
    env.insert("OPENAI_API_KEY".to_string(), "sk-1".to_string());
    env.insert("OPENAI_BASE_URL".to_string(), "https://proxy/v1".to_string());
    // No YAML base_url → the panel still sees the endpoint from `.env`, so a
    // later save won't clear it (regression guard for the dual-write change).
    let (key, base) = project_hermes_key_and_base("openai-api", &env, None, None);
    assert_eq!(key, Some("sk-1".to_string()));
    assert_eq!(base, Some("https://proxy/v1".to_string()));
    // YAML base_url wins over the env fallback.
    let (_, base) =
        project_hermes_key_and_base("openai-api", &env, Some("https://yaml/v1"), None);
    assert_eq!(base, Some("https://yaml/v1".to_string()));
    // A keyed provider with no base-URL var and no YAML base → no base URL.
    let mut env2 = BTreeMap::new();
    env2.insert("ANTHROPIC_API_KEY".to_string(), "sk-a".to_string());
    let (key, base) = project_hermes_key_and_base("anthropic", &env2, None, None);
    assert_eq!(key, Some("sk-a".to_string()));
    assert_eq!(base, None);
    // `custom` reads its key from config.yaml `model.api_key`, NOT `.env`.
    let (key, base) = project_hermes_key_and_base(
        "custom",
        &env,
        Some("https://endpoint/v1"),
        Some("sk-inline"),
    );
    assert_eq!(key, Some("sk-inline".to_string()));
    assert_eq!(base, Some("https://endpoint/v1".to_string()));
    // Unknown provider → nothing projected from `.env`.
    let (key, base) = project_hermes_key_and_base("custom:x", &env, None, None);
    assert_eq!(key, None);
    assert_eq!(base, None);
}

#[test]
fn shell_quote_arg_leaves_spacefree_windows_paths_unquoted() {
    // A backslash path with no spaces must NOT be quoted on Windows. A
    // leading double-quoted string makes PowerShell parse the line as a
    // string expression and fail with "Unexpected token" instead of running
    // uvx; an unquoted bare path runs in both cmd and PowerShell.
    let path = r"C:\Users\Administrator\AppData\Local\app.codeg\acp-binaries\uv-tool\windows-x86_64\uvx.exe";
    assert_eq!(shell_quote_arg_for(path, true), path);
    // On POSIX the backslash is the escape char, so it still forces quoting.
    assert_eq!(shell_quote_arg_for(path, false), format!("'{path}'"));
}

#[test]
fn shell_quote_arg_still_quotes_when_required() {
    // Spaces force quoting on both platforms (this case is the known
    // PowerShell-incompatible residual: a quoted leading path needs `&`).
    assert_eq!(
        shell_quote_arg_for(r"C:\Program Files\uv-tool\uvx.exe", true),
        "\"C:\\Program Files\\uv-tool\\uvx.exe\""
    );
    // The pinned package's brackets and comma must stay quoted so PowerShell
    // does not split `[acp,mcp]` into an array argument.
    let pkg = "hermes-agent[acp,mcp]==0.19.0";
    assert_eq!(shell_quote_arg_for(pkg, true), format!("\"{pkg}\""));
    assert_eq!(shell_quote_arg_for(pkg, false), format!("'{pkg}'"));
    // Plain flag/value tokens are never quoted on either platform.
    for windows in [true, false] {
        assert_eq!(shell_quote_arg_for("--python", windows), "--python");
        assert_eq!(shell_quote_arg_for("3.13", windows), "3.13");
        assert_eq!(shell_quote_arg_for("hermes-acp", windows), "hermes-acp");
    }
}

#[tokio::test]
async fn hermes_setup_argvs_address_the_hermes_bin() {
    // Every recipe form must drive the wrapper's `hermes` bin (the ACP
    // CLI): `<hermes> acp --setup` / `<hermes> model` when a binary
    // resolves, else `npx -y --package <pin> hermes …`. The `--package`
    // flag is load-bearing in the npx form — the package's DEFAULT bin is
    // `hermes-agent` (`agent.legacy_cli:main`), not the `hermes` CLI — and the
    // pinned spec keeps the on-demand bootstrap on the audited version.
    let (setup, model) = hermes_setup_argvs().await;
    assert_eq!(setup.last().map(String::as_str), Some("--setup"));
    assert_eq!(model.last().map(String::as_str), Some("model"));
    for argv in [&setup, &model] {
        if argv.first().map(String::as_str) == Some("npx") {
            let pkg_idx = argv
                .iter()
                .position(|a| a == "--package")
                .expect("npx recipe must pin via --package");
            assert_eq!(
                argv.get(pkg_idx + 1).map(String::as_str),
                Some("hermes-agent@1.1.0")
            );
            assert_eq!(argv.get(pkg_idx + 2).map(String::as_str), Some("hermes"));
        } else {
            // Resolved-binary form: bare `hermes` from PATH or an absolute
            // npm-prefix path ending in the hermes bin.
            let first = argv.first().expect("non-empty argv");
            assert!(
                first == "hermes"
                    || std::path::Path::new(first)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.trim_end_matches(".cmd").trim_end_matches(".exe")
                            == "hermes"),
                "unexpected launcher: {argv:?}"
            );
        }
    }
}

#[test]
fn a_masked_hermes_key_is_the_stored_one() {
    let home = tempfile::tempdir().expect("tempdir");
    let config = home.path().join("config.yaml");
    let env = home.path().join(".env");
    let save_key = |provider: &str, api_key: Option<String>, raw: Option<String>| {
        temp_env::with_var("HERMES_HOME", Some(home.path()), || {
            acp_update_hermes_config_core(
                HermesConfigUpdate {
                    provider: provider.to_string(),
                    api_key,
                    model: Some("other-model".to_string()),
                    base_url: Some("https://gw.example/v1".to_string()),
                    raw_config_yaml: raw,
                },
                &EventEmitter::Noop,
            )
        })
    };

    let save = |provider: &str, key: &str, raw: Option<String>| {
        save_key(provider, Some(mask(key)), raw)
    };

    // The key of an endpoint of the user's own is in config.yaml, and written
    // with the rest of it.
    fs::write(
        &config,
        "model:\n  provider: custom\n  default: my-model\n  \
         base_url: https://gw.example/v1\n  api_key: sk-test-0000a1b2\n",
    )
    .unwrap();
    save("custom", "sk-test-0000a1b2", None).expect("saves");
    let written = fs::read_to_string(&config).unwrap();
    assert!(written.contains("sk-test-0000a1b2"), "{written}");
    assert!(written.contains("other-model"), "{written}");
    assert!(!written.contains('\u{2022}'), "{written}");

    // Left out, it stays; the mask of another one is refused.
    save_key("custom", None, None).expect("saves");
    assert_eq!(fs::read_to_string(&config).unwrap(), written);
    save("custom", "sk-test-0000ffff", None).expect_err("changed since");
    assert_eq!(fs::read_to_string(&config).unwrap(), written);

    // The same file, edited as text.
    let edited = mask_text(&written).replace("other-model", "third-model");
    save("custom", "", Some(edited)).expect("saves");
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        written.replace("other-model", "third-model")
    );

    // One in `.env` stays as it is.
    fs::write(&env, "OPENROUTER_API_KEY=sk-test-0000c3d4\n").unwrap();
    save("openrouter", "sk-test-0000ffff", None).expect_err("changed since");
    save("openrouter", "sk-test-0000c3d4", None).expect("saves");
    let written = fs::read_to_string(&env).unwrap();
    assert!(
        written.contains("OPENROUTER_API_KEY=sk-test-0000c3d4"),
        "{written}"
    );
}
