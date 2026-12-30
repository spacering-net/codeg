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
    let spec = build_npm_install_spec("hermes-agent@1.1.2", Some("0.24.0")).unwrap();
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

/// Registers a custom agent whose recommended version is `1.1.0`: a program
/// downloaded from `base` as it is, without an archive around it.
fn register_downloaded_agent(id: &str, base: &str) -> AgentType {
    use crate::acp::custom_registry::{
        BinaryPlatformSpec, CustomAgentDef, CustomAgentSpec, CustomDistributionKind,
    };
    let program = BinaryPlatformSpec {
        archive: format!("{base}/1.1.0/program"),
        cmd: "program".into(),
        ..Default::default()
    };
    let def = CustomAgentDef {
        registry_id: id.to_string(),
        name: id.to_string(),
        description: String::new(),
        version: "1.1.0".into(),
        distribution_kind: CustomDistributionKind::Binary,
        spec: CustomAgentSpec {
            binary: BTreeMap::from([(registry::current_platform().to_string(), program)]),
            ..Default::default()
        },
        icon_url: None,
        skills_shared_store: false,
        skills_dir: None,
        source: Default::default(),
        version_probe: None,
        supports_mcp: true,
        client_capabilities: Default::default(),
    };
    assert!(
        custom_registry::hydrate(&[def]).is_empty(),
        "the definition registers"
    );
    AgentType::custom(id).expect("a valid custom id")
}

/// Has every version but `9.9.9`; answers after a moment, with what reads as
/// a program for this computer.
async fn program_server() -> String {
    use axum::http::{StatusCode, Uri};

    let header: &[u8] = if cfg!(target_os = "macos") {
        &[0xCF, 0xFA, 0xED, 0xFE]
    } else if cfg!(target_os = "linux") {
        b"\x7FELF"
    } else {
        b"MZ\0\0"
    };
    let app = axum::Router::new().fallback(move |uri: Uri| async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if uri.path().contains("9.9.9") {
            Err(StatusCode::NOT_FOUND)
        } else {
            Ok(header.to_vec())
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move { axum::serve(listener, app).await });
    base
}

async fn download(agent: AgentType, version: Option<&str>) -> Result<(), AcpError> {
    acp_download_agent_binary_core(
        agent,
        version.map(str::to_owned),
        "t".to_string(),
        &EventEmitter::Noop,
    )
    .await
}

fn downloaded(agent: AgentType) -> Option<String> {
    binary_cache::detect_installed_version(agent, "program").expect("the cache reads")
}

// The newest version there is gets launched, so one asked for by number has to
// be the only one. A wrong number, or no network, leaves the agent as it was.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_version_asked_for_takes_the_place_of_the_others_once_it_is_there() {
    let _registry = custom_registry::hydrate_test_guard();
    let agent = register_downloaded_agent("replace-downloaded-agent", &program_server().await);
    let home = tempfile::tempdir().expect("tempdir");
    let vars = ["CODEG_HOME", "HOME"].map(|name| (name, Some(home.path())));
    temp_env::async_with_vars(vars, async {
        download(agent, None).await.expect("the recommended one");
        assert_eq!(downloaded(agent).as_deref(), Some("1.1.0"));

        let error = download(agent, Some("9.9.9"))
            .await
            .expect_err("there is no such version");
        assert!(error.to_string().contains("404"), "{error}");
        assert_eq!(downloaded(agent).as_deref(), Some("1.1.0"));

        download(agent, Some("1.0.0")).await.expect("an older one");
        assert_eq!(downloaded(agent).as_deref(), Some("1.0.0"));

        // The recommended one by its number, with a newer one there.
        download(agent, Some("2.0.0")).await.expect("a newer one");
        download(agent, Some("1.1.0")).await.expect("back again");
        assert_eq!(downloaded(agent).as_deref(), Some("1.1.0"));
    })
    .await;
    custom_registry::hydrate(&[]);
}

// Two windows, or the same request again: a download goes on without its
// client, and two of one agent would take each other's files away.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn downloads_of_one_agent_take_turns() {
    let _registry = custom_registry::hydrate_test_guard();
    let agent = register_downloaded_agent("turns-downloaded-agent", &program_server().await);
    let home = tempfile::tempdir().expect("tempdir");
    let vars = ["CODEG_HOME", "HOME"].map(|name| (name, Some(home.path())));
    temp_env::async_with_vars(vars, async {
        let (one, other) = tokio::join!(download(agent, None), download(agent, None));
        one.expect("the first one");
        other.expect("the same one again");
        assert_eq!(downloaded(agent).as_deref(), Some("1.1.0"));

        // Each takes the place of the others.
        let (one, other) = tokio::join!(
            download(agent, Some("1.0.0")),
            download(agent, Some("1.2.0"))
        );
        one.expect("one version");
        other.expect("another one");
    })
    .await;
    custom_registry::hydrate(&[]);
}
