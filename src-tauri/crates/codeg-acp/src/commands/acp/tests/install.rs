//! Tests of the `install` area.

use super::*;

#[cfg(unix)]
#[tokio::test]
async fn streaming_command_reports_exit_status_and_stderr() {
    let sh = std::path::Path::new("/bin/sh");
    let (ok, stderr) = run_streaming_command(
        sh,
        &["-c", "echo out; echo boom 1>&2; exit 3"],
        "t",
        &EventEmitter::Noop,
        std::time::Duration::from_secs(10),
    )
    .await
    .expect("spawned");
    assert!(!ok);
    assert!(stderr.contains("boom"), "{stderr:?}");

    let (ok, _) = run_streaming_command(
        sh,
        &["-c", "true"],
        "t",
        &EventEmitter::Noop,
        std::time::Duration::from_secs(10),
    )
    .await
    .expect("spawned");
    assert!(ok);
}

// A wedged updater must not hold the Settings page's package lock forever.
#[cfg(unix)]
#[tokio::test]
async fn streaming_command_gives_up_past_its_timeout() {
    let err = run_streaming_command(
        std::path::Path::new("/bin/sh"),
        &["-c", "sleep 5"],
        "t",
        &EventEmitter::Noop,
        std::time::Duration::from_millis(200),
    )
    .await
    .expect_err("timed out");
    assert!(err.to_string().contains("did not finish"), "{err}");
}

// Only a system agent with a self-updater can be upgraded this way; every
// agent codeg installs itself upgrades through its own actions instead.
#[tokio::test]
async fn only_self_updating_system_agents_take_the_system_update() {
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let err = acp_update_system_agent_core(
        AgentType::Codex,
        "t".to_string(),
        &db,
        &EventEmitter::Noop,
    )
    .await
    .expect_err("codex is not a system agent");
    assert!(err.to_string().contains("not updated through its own CLI"), "{err}");
}

#[test]
fn sanitize_custom_version_accepts_version_like_inputs() {
    assert_eq!(sanitize_custom_version("0.44.1").as_deref(), Some("0.44.1"));
    assert_eq!(
        sanitize_custom_version("  v1.2.3 ").as_deref(),
        Some("1.2.3")
    );
    assert_eq!(
        sanitize_custom_version("2026.5.20").as_deref(),
        Some("2026.5.20")
    );
    assert_eq!(
        sanitize_custom_version("1.2.3-beta.1").as_deref(),
        Some("1.2.3-beta.1")
    );
    assert_eq!(
        sanitize_custom_version("1.0.0+build.5").as_deref(),
        Some("1.0.0+build.5")
    );
}

#[test]
fn sanitize_custom_version_rejects_invalid_inputs() {
    for bad in [
        "",
        "   ",
        "latest",
        "next",
        "v",
        "2",
        "v9",
        "1.2 .3",
        "1.2.3@evil",
        "../etc",
    ] {
        assert_eq!(
            sanitize_custom_version(bad),
            None,
            "expected {bad:?} rejected"
        );
    }
}

#[test]
fn build_npm_install_spec_uses_registry_when_no_override() {
    assert_eq!(
        build_npm_install_spec("@google/gemini-cli@0.44.1", None).unwrap(),
        "@google/gemini-cli@0.44.1"
    );
    assert_eq!(
        build_npm_install_spec("@google/gemini-cli@0.44.1", Some("  ")).unwrap(),
        "@google/gemini-cli@0.44.1"
    );
}

#[test]
fn build_npm_install_spec_applies_custom_version() {
    assert_eq!(
        build_npm_install_spec("@google/gemini-cli@0.44.1", Some("0.43.0")).unwrap(),
        "@google/gemini-cli@0.43.0"
    );
    // Scoped/plain package name is preserved; a leading `v` is stripped.
    assert_eq!(
        build_npm_install_spec("cline@3.0.9", Some("v2.0.0")).unwrap(),
        "cline@2.0.0"
    );
}

#[test]
fn build_npm_install_spec_rejects_invalid_override() {
    assert!(build_npm_install_spec("cline@3.0.9", Some("latest")).is_err());
}

// hermes-agent's postinstall bootstraps its runtime, so codeg
// force-enables its lifecycle scripts. The spec, not the agent type, is
// what `npm_package_requires_scripts` keys off, so a custom version spec
// must still name the package, or the install leaves a shim that only
// fails later, at connect, with "runtime is not ready". The spec's own
// version is also the recorded fallback when detection comes up empty.
#[test]
fn hermes_custom_version_spec_keeps_lifecycle_scripts_and_records_its_version() {
    let spec = build_npm_install_spec("hermes-agent@1.1.0", Some("0.24.0")).unwrap();
    assert_eq!(spec, "hermes-agent@0.24.0");
    assert!(npm_package_requires_scripts(&spec));
    assert!(npm_package_bootstraps_runtime(&spec));
    assert_eq!(version_from_package_spec(&spec).as_deref(), Some("0.24.0"));
}

#[test]
fn apply_custom_version_to_url_substitutes_all_occurrences() {
    // Codex URL embeds the version twice (path tag + asset filename).
    let codex = "https://github.com/zed-industries/codex-acp/releases/download/v0.15.0/codex-acp-0.15.0-aarch64-apple-darwin.tar.gz";
    assert_eq!(
        apply_custom_version_to_url(codex, "0.15.0", "0.14.0"),
        "https://github.com/zed-industries/codex-acp/releases/download/v0.14.0/codex-acp-0.14.0-aarch64-apple-darwin.tar.gz"
    );

    // OpenCode URL embeds the version once (path tag only).
    let opencode = "https://github.com/anomalyco/opencode/releases/download/v1.15.12/opencode-darwin-arm64.zip";
    assert_eq!(
        apply_custom_version_to_url(opencode, "1.15.12", "1.16.0"),
        "https://github.com/anomalyco/opencode/releases/download/v1.16.0/opencode-darwin-arm64.zip"
    );
}

#[test]
fn binary_uninstall_refuses_only_when_the_user_install_is_all_there_is() {
    let user = PathBuf::from("/home/u/.local/bin/agy");
    // codeg had a copy: its removal is the whole uninstall.
    assert!(binary_uninstall_left_user_install("X", true, Some(user.clone())).is_none());
    // Nothing anywhere: clearing the (empty) cache is still a success, so a
    // stale recorded version can be reset.
    assert!(binary_uninstall_left_user_install("X", false, None).is_none());
    // Only the user's own install: refuse, naming it.
    let err = binary_uninstall_left_user_install("X", false, Some(user.clone()))
        .expect("refused")
        .to_string();
    assert!(err.contains(&user.display().to_string()), "{err}");
}
