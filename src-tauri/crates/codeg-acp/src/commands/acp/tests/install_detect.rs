//! Tests of the `install_detect` area.

use super::*;

#[test]
fn extract_version_token_finds_the_version_in_common_banners() {
    assert_eq!(extract_version_token("0.21.0").as_deref(), Some("0.21.0"));
    assert_eq!(
        extract_version_token("qwen version 0.21.0\n").as_deref(),
        Some("0.21.0")
    );
    assert_eq!(
        extract_version_token("goose v1.44.0 (release)").as_deref(),
        Some("1.44.0")
    );
    assert_eq!(
        extract_version_token("Foo CLI\nversion: 2.3.4-beta.1").as_deref(),
        Some("2.3.4-beta.1")
    );
    // A leading `v` is stripped; the word "version" is not mistaken for one.
    assert_eq!(
        extract_version_token("version v10.2.30").as_deref(),
        Some("10.2.30")
    );
    // curl-style `name/version` banners (omp prints exactly this).
    assert_eq!(
        extract_version_token("omp/17.1.7").as_deref(),
        Some("17.1.7")
    );
    // npm-style `package@version`, scoped packages included.
    assert_eq!(
        extract_version_token("@oh-my-pi/pi-coding-agent@17.1.7").as_deref(),
        Some("17.1.7")
    );
}

#[test]
fn extract_version_token_rejects_non_versions() {
    assert!(extract_version_token("").is_none());
    assert!(extract_version_token("usage: foo [args]").is_none());
    // Dotted but not digit-led, and digit-led but not dotted.
    assert!(extract_version_token("node.js required").is_none());
    assert!(extract_version_token("exit 1").is_none());
    // A URL's path segment must not read as a version, and slash-split
    // pieces without a dot don't qualify either.
    assert!(extract_version_token("docs: https://example.com/2.0/setup").is_none());
    assert!(extract_version_token("built 2026/07").is_none());
}

#[test]
fn probe_cache_key_misses_when_the_declared_probe_or_package_changes() {
    let bin = std::path::Path::new("/usr/local/bin/agent");
    // Editing the declared probe MUST be a cache miss — this was the bug:
    // a path+mtime key kept serving the old probe's result.
    let auto = probe_cache_key(bin, None, None);
    let probe_a = probe_cache_key(bin, Some("agent --version"), None);
    let probe_b = probe_cache_key(bin, Some("agent -V"), None);
    assert_ne!(auto, probe_a);
    assert_ne!(probe_a, probe_b);
    // Removing the probe again returns to the auto key.
    assert_eq!(probe_cache_key(bin, None, None), auto);
    // Two agents sharing a launcher but naming different npm packages must
    // not read each other's auto-path result…
    let pkg_a = probe_cache_key(bin, None, Some("@scope/a"));
    let pkg_b = probe_cache_key(bin, None, Some("@scope/b"));
    assert_ne!(pkg_a, pkg_b);
    // …and the package stays in the key even with a declared probe: a
    // failing probe falls back to the package conventions, so the package
    // still shapes the cached result.
    assert_ne!(
        probe_cache_key(bin, Some("agent --version"), Some("@scope/a")),
        probe_cache_key(bin, Some("agent --version"), Some("@scope/b")),
    );
}

#[cfg(unix)]
fn fake_version_script(dir: &std::path::Path, name: &str, banner: &str) -> PathBuf {
    let bin = dir.join(name);
    crate::process::write_test_script(&bin, &format!("#!/bin/sh\necho \"{banner}\"\n"));
    bin
}

#[cfg(unix)]
#[tokio::test]
async fn system_probed_version_reads_a_system_cli_via_the_version_convention() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = fake_version_script(dir.path(), "fake-agent", "fake-agent version 1.2.3");

    // Unregistered custom id → no declared probe → the auto `--version`
    // path, exactly what a hand-added agent without a probe gets. The
    // same path serves built-ins, which can never declare a probe.
    let version =
        system_probed_version(AgentType::Custom("probe-e2e-test"), &bin, None).await;
    assert_eq!(version.as_deref(), Some("1.2.3"));
}

#[cfg(unix)]
#[tokio::test]
async fn qoder_version_cache_distinguishes_entries_and_refreshes_after_a_change() {
    use crate::acp::qoder::{QoderInstallKind, QoderWindowsLaunch};
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("version.sh");
    std::fs::write(
        &entry,
        "printf x >> \"${0%/*}/probes\"\nprintf '1.2.3\\n'\n",
    )
    .unwrap();
    let mut launch = QoderWindowsLaunch {
        program: PathBuf::from("/bin/sh"),
        prefix_args: vec![entry.clone().into_os_string()],
        kind: QoderInstallKind::NpmPackage,
    };
    for _ in 0..2 {
        assert_eq!(qoder_probed_version(&launch, &entry).await.as_deref(), Some("1.2.3"));
    }
    assert_eq!(std::fs::read(dir.path().join("probes")).unwrap(), b"x");
    // A different file length makes invalidation deterministic even on a
    // filesystem with coarse timestamps.
    std::fs::write(
        &entry,
        "printf x >> \"${0%/*}/probes\"\nprintf '10.20.30\\n'\n",
    )
    .unwrap();
    assert_eq!(qoder_probed_version(&launch, &entry).await.as_deref(), Some("10.20.30"));
    assert_eq!(std::fs::read(dir.path().join("probes")).unwrap(), b"xx");
    let other = dir.path().join("other.sh");
    std::fs::write(&other, "printf '4.5.6\\n'\n").unwrap();
    launch.prefix_args = vec![other.into_os_string()];
    assert_eq!(qoder_probed_version(&launch, &entry).await.as_deref(), Some("4.5.6"));
}

#[cfg(unix)]
#[tokio::test]
async fn qoder_version_cache_also_caches_failed_probes() {
    use crate::acp::qoder::{QoderInstallKind, QoderWindowsLaunch};
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("failing.sh");
    std::fs::write(&entry, "printf x >> \"${0%/*}/probes\"\nexit 1\n").unwrap();
    let launch = QoderWindowsLaunch {
        program: PathBuf::from("/bin/sh"),
        prefix_args: vec![entry.clone().into_os_string()],
        kind: QoderInstallKind::NpmPackage,
    };
    for _ in 0..2 {
        assert_eq!(qoder_probed_version(&launch, &entry).await, None);
    }
    assert_eq!(std::fs::read(dir.path().join("probes")).unwrap(), b"x");
}

#[cfg(windows)]
#[tokio::test]
async fn qoder_detection_and_diagnostics_probe_the_selected_cli_before_npm() {
    let node = resolve_command_on_path("node").expect("the fixture needs a real node");
    let output = crate::process::tokio_command(&node)
        .arg("--version")
        .output()
        .await
        .unwrap();
    let expected = extract_version_token(&String::from_utf8_lossy(&output.stdout)).unwrap();
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("qoder.cmd"),
        "@echo off\r\nset \"DISPATCHER=%~dp0qoder-dispatcher.ps1\"\r\npowershell.exe -File \"%DISPATCHER%\" -- %*\r\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("npm.cmd"),
        "@echo off\r\necho {\"dependencies\":{\"@qoder-ai/qodercli\":{\"version\":\"0.0.1\"}}}\r\n",
    )
    .unwrap();
    let inherited_path = std::env::var_os("PATH").unwrap_or_default();
    let test_path = std::env::join_paths(
        std::iter::once(root.path().to_path_buf())
            .chain(std::env::split_paths(&inherited_path)),
    )
    .unwrap();
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    // A real native executable answers --version, while the competing npm
    // metadata deliberately describes a different version. The dispatcher
    // selects the executable through its supported override.
    temp_env::async_with_vars(
        [
            ("PATH", Some(test_path.as_os_str())),
            ("QODER_CLI_BIN", Some(node.as_os_str())),
        ],
        async {
            assert_eq!(
                detect_npm_global_version("@qoder-ai/qodercli")
                    .await
                    .as_deref(),
                Some("0.0.1")
            );
            assert_eq!(
                detect_local_version(AgentType::Qoder).await.as_deref(),
                Some(expected.as_str())
            );
            let diag = collect_agent_diag(&db, AgentType::Qoder, None).await;
            assert_eq!(diag.detected_version.as_deref(), Some(expected.as_str()));
            assert!(diag.direct_version_probe);
        },
    )
    .await;
}

/// Qoder IDE's `qoder.cmd` comes first on PATH: the CLI is found behind it, and
/// without one Qoder isn't installed.
#[cfg(windows)]
#[tokio::test]
async fn the_ides_qoder_command_is_not_taken_for_the_cli() {
    let root = tempfile::tempdir().unwrap();
    let ide = crate::acp::qoder::tests::ide_fixture(root.path());
    let npm = crate::acp::qoder::tests::npm_fixture(root.path(), false);
    std::fs::remove_file(&npm).unwrap();
    let dirs = [ide.parent().unwrap(), npm.parent().unwrap()];
    // Before the rest of PATH, which tests that run beside this one need.
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let find = |dirs: &[&Path]| {
        let first = dirs.iter().map(|dir| dir.to_path_buf());
        let path = std::env::join_paths(first.chain(std::env::split_paths(&inherited))).unwrap();
        async move {
            temp_env::async_with_vars([("PATH", Some(path))], async {
                let listed = NpxCommandResolver::default()
                    .resolve_for_list(AgentType::Qoder, "qoder")
                    .await;
                (resolve_npx_command_for(AgentType::Qoder, "qoder").await, listed)
            })
            .await
        }
    };
    let cli = npm.with_file_name("qodercli.cmd");
    let (found, listed) = find(&dirs).await;
    let name = |path: Option<PathBuf>| path.map(|p| p.to_string_lossy().to_lowercase());
    assert_eq!(name(found), name(Some(cli.clone())));
    assert_eq!(name(listed), name(Some(cli)));
    let (alone, _) = find(&dirs[..1]).await;
    assert_ne!(name(alone), name(Some(ide)));
}

#[cfg(unix)]
#[tokio::test]
async fn a_failing_declared_probe_falls_back_to_the_version_convention() {
    let dir = tempfile::tempdir().expect("tempdir");
    // `name/version` banner — the shape that motivated the token split.
    let bin = fake_version_script(dir.path(), "fallback-agent", "fallback-agent/3.2.1");

    // The declared probe's program doesn't exist, so the probe yields
    // nothing; the convention path must still read the real install.
    let version = system_probed_version_with(
        Some("codeg-missing-probe-cmd-e2e --version"),
        &bin,
        None,
    )
    .await;
    assert_eq!(version.as_deref(), Some("3.2.1"));
}

/// The first start after an install can take longer than a program is given:
/// it is there all the same, and its version is asked for again.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_program_slow_to_say_its_version_is_asked_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("slow-agent");
    let ready = dir.path().join("slow-agent.ready");
    crate::process::write_test_script(
        &bin,
        "#!/bin/sh\n[ -e \"$0.ready\" ] || exec sleep 60\necho 'slow-agent 1.2.3'\n",
    );
    let agent = AgentType::Custom("slow-probe-test");

    assert_eq!(system_probed_version(agent, &bin, None).await, None);
    assert!(slow_to_answer(&bin));

    // Not at once: whoever asks would only wait again.
    std::fs::write(&ready, "").unwrap();
    assert_eq!(system_probed_version(agent, &bin, None).await, None);

    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    let version = system_probed_version(agent, &bin, None).await;
    assert_eq!(version.as_deref(), Some("1.2.3"));
    assert!(!slow_to_answer(&bin));
}

/// Register an npx agent for the detection tests below. The caller holds
/// the registry lock. Its command and package are unique to the test, so
/// whether the command resolves is up to the test's own HOME
/// (`~/.local/bin`), never to what this machine has installed.
fn register_npx_detection_agent(id: &str) -> AgentType {
    use crate::acp::custom_registry::{
        CustomAgentDef, CustomAgentSpec, CustomDistributionKind, NpxSpec,
    };
    let def = CustomAgentDef {
        registry_id: id.to_string(),
        name: id.to_string(),
        description: String::new(),
        version: "0.0.34".into(),
        distribution_kind: CustomDistributionKind::Npx,
        spec: CustomAgentSpec {
            npx: Some(NpxSpec {
                package: format!("{id}@0.0.34"),
                args: Vec::new(),
                env: BTreeMap::new(),
                cmd: Some(id.to_string()),
                node_required: None,
            }),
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

/// A settings row for `agent` that records `version` as installed.
async fn db_recording_installed_version(agent: AgentType, version: &str) -> AppDatabase {
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    agent_setting_service::ensure_defaults(
        &db.conn,
        &[agent_setting_service::AgentDefaultInput {
            agent_type: agent,
            registry_id: registry::registry_id_for(agent).to_string(),
            default_sort_order: 0,
        }],
    )
    .await
    .expect("settings row");
    agent_setting_service::set_installed_version(&db.conn, agent, Some(version.to_string()))
        .await
        .expect("installed version");
    db
}

async fn stored_installed_version(db: &AppDatabase, agent: AgentType) -> Option<String> {
    agent_setting_service::get_by_agent_type(&db.conn, agent)
        .await
        .expect("settings row")
        .and_then(|m| m.installed_version)
}

// An npx agent recorded as installed whose command no longer resolves (the
// package was removed outside codeg, or the npm global prefix moved on a
// Node version switch) cannot be launched, so detection must say so. It
// used to hand the stored version back, and Settings showed the agent as
// installed and up to date while every connect refused it as not installed.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn detection_clears_a_stored_npx_version_whose_command_no_longer_resolves() {
    let _registry = custom_registry::hydrate_test_guard();
    let agent = register_npx_detection_agent("detect-gone-npx-agent");
    let db = db_recording_installed_version(agent, "0.0.34").await;
    let broadcaster = std::sync::Arc::new(crate::web::event_bridge::WebEventBroadcaster::new());
    let mut events = broadcaster.subscribe();
    let emitter = EventEmitter::test_web_only(broadcaster.clone());
    let home = tempfile::tempdir().expect("tempdir");

    let (gate, detected) = temp_env::async_with_vars([("HOME", Some(home.path()))], async {
        let gate = verify_agent_installed(agent).await;
        let detected = acp_detect_agent_local_version_core(agent, &db.conn, &emitter)
            .await
            .expect("detection runs");
        (gate, detected)
    })
    .await;
    custom_registry::hydrate(&[]);

    assert!(gate.is_err(), "the connect gate refuses the agent");
    assert_eq!(detected, None, "detection agrees with the connect gate");
    assert_eq!(stored_installed_version(&db, agent).await, None);
    let event = events.try_recv().expect("the composer is told to reload");
    assert_eq!(event.channel, ACP_AGENTS_UPDATED_EVENT);
    assert_eq!(event.payload["reason"], "local_version_cleared");
}

// The stored version still stands in when the command resolves and only
// its version could not be read this time (`npm list` failing, a
// `--version` that prints nothing): the agent is launchable.
#[cfg(unix)]
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn detection_keeps_a_stored_npx_version_whose_command_resolves_without_a_version() {
    let _registry = custom_registry::hydrate_test_guard();
    let agent = register_npx_detection_agent("detect-quiet-npx-agent");
    let db = db_recording_installed_version(agent, "0.0.34").await;
    let home = tempfile::tempdir().expect("tempdir");
    let bin_dir = home.path().join(".local").join("bin");
    std::fs::create_dir_all(&bin_dir).expect("bin dir");
    crate::process::write_test_script(&bin_dir.join("detect-quiet-npx-agent"), "#!/bin/sh\n");

    let (gate, detected) = temp_env::async_with_vars([("HOME", Some(home.path()))], async {
        let gate = verify_agent_installed(agent).await;
        let detected =
            acp_detect_agent_local_version_core(agent, &db.conn, &EventEmitter::Noop)
                .await
                .expect("detection runs");
        (gate, detected)
    })
    .await;
    custom_registry::hydrate(&[]);

    assert!(
        gate.is_ok(),
        "the command resolves in ~/.local/bin: {gate:?}"
    );
    assert_eq!(detected.as_deref(), Some("0.0.34"));
    assert_eq!(
        stored_installed_version(&db, agent).await.as_deref(),
        Some("0.0.34")
    );
}

/// npm's global install of `@codeg-test/twice` under `prefix`.
#[cfg(unix)]
fn npm_install_of_twice(prefix: &Path, version: &str, says: &str) -> PathBuf {
    npm_install_of("@codeg-test/twice", "twice", prefix, version, says)
}

/// npm's global install of `name` under `prefix`: the package, whose program
/// says it is `says`, and the command `cmd` that npm links to it.
#[cfg(unix)]
fn npm_install_of(name: &str, cmd: &str, prefix: &Path, version: &str, says: &str) -> PathBuf {
    let package = prefix.join("lib/node_modules").join(name);
    std::fs::create_dir_all(package.join("dist")).expect("package dir");
    std::fs::create_dir_all(prefix.join("bin")).expect("bin dir");
    let manifest = serde_json::json!({"name": name, "version": version});
    std::fs::write(package.join("package.json"), manifest.to_string()).expect("package.json");
    let program = fake_version_script(&package.join("dist"), "main", says);
    let command = prefix.join("bin").join(cmd);
    let _ = std::fs::remove_file(&command);
    std::os::unix::fs::symlink(program, &command).expect("link");
    command
}

/// The version shown is of the program a launch starts. npm is only asked of
/// its own: another program of that name says its version itself.
#[cfg(unix)]
#[tokio::test]
async fn a_program_beside_the_npm_install_says_its_own_version() {
    let dir = tempfile::tempdir().expect("tempdir");
    let prefix = dir.path().join("npm");
    let package = Some("@codeg-test/twice@2.12.0");
    let command = npm_install_of_twice(&prefix, "2.11.0", "9.9.9");
    let own = fake_version_script(dir.path(), "twice", "twice 0.29.2");

    let version = system_probed_version_with(None, &command, package).await;
    assert_eq!(version.as_deref(), Some("2.11.0"));
    let version = system_probed_version_with(None, &own, package).await;
    assert_eq!(version.as_deref(), Some("0.29.2"));

    // An upgrade shows at once, though npm dates every file the same.
    npm_install_of_twice(&prefix, "2.12.0", "9.9.9");
    let version = system_probed_version_with(None, &command, package).await;
    assert_eq!(version.as_deref(), Some("2.12.0"));
}

#[cfg(unix)]
#[tokio::test]
async fn an_npm_install_hidden_by_an_older_program_is_unused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let prefix = dir.path().join("npm");
    let among = |prefixes: Vec<PathBuf>, program: PathBuf| async move {
        unused_install_among(&prefixes, "twice", "@codeg-test/twice", &program, false).await
    };
    let unused = |program: PathBuf| among(vec![prefix.clone()], program);
    let own = |name: &str, version: &str| {
        let bin = dir.path().join(name);
        std::fs::create_dir_all(&bin).expect("bin dir");
        fake_version_script(&bin, "twice", version)
    };

    // npm has none.
    assert_eq!(unused(own("older", "0.29.2")).await, None);

    let command = npm_install_of_twice(&prefix, "2.11.0", "2.11.0");
    assert_eq!(unused(own("older", "0.29.2")).await.as_deref(), Some("2.11.0"));
    assert_eq!(unused(own("newer", "2.13.0")).await, None);
    assert_eq!(unused(command).await, None);
    // Nothing is known of one that doesn't say.
    assert_eq!(unused(own("silent", "")).await, None);

    // Another npm's copy, as of a Node version used before.
    let before = dir.path().join("npm-before");
    let command = npm_install_of_twice(&before, "2.10.0", "2.10.0");
    assert_eq!(unused(command.clone()).await.as_deref(), Some("2.11.0"));
    // Unless it is one an upgrade replaces as well.
    let both = [prefix.clone(), before];
    assert_eq!(among(both.to_vec(), command.clone()).await, None);
    // One that is still there after an upgrade could not be replaced.
    let unused =
        unused_install_among(&both, "twice", "@codeg-test/twice", &command, true).await;
    assert_eq!(unused.as_deref(), Some("2.11.0"));

    // Hermes is installed over the old one, which stays in the other prefix.
    let hermes = |prefix: &Path, version: &str| {
        npm_install_of("hermes-agent", "hermes", prefix, version, version)
    };
    hermes(&both[0], "0.18.4");
    let command = hermes(&both[1], "0.18.2");
    let unused = unused_install_among(&both, "hermes", "hermes-agent", &command, false).await;
    assert_eq!(unused.as_deref(), Some("0.18.4"));
}

/// A version manager's shim starts npm's own install, and stays the same file
/// when that is upgraded.
#[cfg(unix)]
#[tokio::test]
async fn an_npm_install_behind_a_shim_is_used() {
    let dir = tempfile::tempdir().expect("tempdir");
    let prefix = dir.path().join("npm");
    let command = npm_install_of_twice(&prefix, "2.11.0", "2.11.0");
    let shim = dir.path().join("twice");
    crate::process::write_test_script(
        &shim,
        &format!("#!/bin/sh\nexec '{}' \"$@\"\n", command.display()),
    );
    let prefixes = [prefix.clone()];
    // The last one says another version than its package has.
    for (version, says) in [("2.11.0", "2.11.0"), ("2.12.0", "2.12.0"), ("2.13.0", "0.9.0")] {
        npm_install_of_twice(&prefix, version, says);
        let unused =
            unused_install_among(&prefixes, "twice", "@codeg-test/twice", &shim, false).await;
        assert_eq!(unused, None, "{version}");
    }
}

/// The recorded version was npm's; what is started is the user's own copy.
#[cfg(unix)]
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn detection_and_status_go_by_the_program_that_is_started() {
    let _registry = custom_registry::hydrate_test_guard();
    let agent = register_npx_detection_agent("detect-hidden-npx-agent");
    let db = db_recording_installed_version(agent, "0.0.34").await;
    let home = tempfile::tempdir().expect("tempdir");
    let bin_dir = home.path().join(".local").join("bin");
    std::fs::create_dir_all(&bin_dir).expect("bin dir");
    let program = bin_dir.join("detect-hidden-npx-agent");
    crate::process::write_test_script(&program, "#!/bin/sh\ncat \"$0.version\"\n");
    let says = bin_dir.join("detect-hidden-npx-agent.version");
    std::fs::write(&says, "0.0.29").expect("version");

    let (status, detected, upgraded) =
        temp_env::async_with_vars([("HOME", Some(home.path()))], async {
            let emitter = EventEmitter::Noop;
            let detect = || acp_detect_agent_local_version_core(agent, &db.conn, &emitter);
            let status = acp_get_agent_status_core(agent, &db).await.expect("status");
            let detected = detect().await.expect("detection runs");
            // What it starts was upgraded: the program is the same file.
            std::fs::write(&says, "0.0.35").expect("version");
            let upgraded = detect().await.expect("detection runs");
            (status, detected, upgraded)
        })
        .await;
    custom_registry::hydrate(&[]);

    assert_eq!(status.installed_version.as_deref(), Some("0.0.29"));
    assert_eq!(detected.as_deref(), Some("0.0.29"));
    assert_eq!(upgraded.as_deref(), Some("0.0.35"));
    assert_eq!(
        stored_installed_version(&db, agent).await.as_deref(),
        Some("0.0.35")
    );
}

#[test]
fn parses_npm_global_prefix_stdout() {
    let prefix = npm_global_prefix_from_stdout(b"npm-prefix\n");
    assert_eq!(prefix.as_deref(), Some(Path::new("npm-prefix")));

    assert_eq!(npm_global_prefix_from_stdout(b"\n"), None);
}

#[test]
fn resolves_npx_command_from_npm_prefix_bin_dir() {
    let prefix = unique_test_dir("npm-prefix");
    let bin_dir = npm_prefix_bin_dir(&prefix);
    std::fs::create_dir_all(&bin_dir).expect("create npm prefix bin directory");

    #[cfg(windows)]
    let command_path = bin_dir.join("gemini.cmd");
    #[cfg(not(windows))]
    let command_path = bin_dir.join("gemini");

    std::fs::write(&command_path, "").expect("write command shim");
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut permissions = std::fs::metadata(&command_path)
            .expect("read command shim metadata")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&command_path, permissions)
            .expect("mark command shim executable");
    }

    let resolved = resolve_npx_command_from_npm_prefix("gemini", &prefix);

    assert_eq!(resolved.as_deref(), Some(command_path.as_path()));
    let _ = std::fs::remove_dir_all(prefix);
}

#[tokio::test]
async fn does_not_cache_failed_npm_global_prefix_resolution() {
    let cache = tokio::sync::OnceCell::const_new();
    let first = cached_npm_global_prefix_with(&cache, || async { None }).await;
    assert_eq!(first, None);

    let expected = PathBuf::from("npm-prefix");
    let second =
        cached_npm_global_prefix_with(&cache, || async { Some(expected.clone()) }).await;

    assert_eq!(second, Some(expected));
}

#[cfg(not(windows))]
#[test]
fn ignores_non_executable_npx_command_from_npm_prefix_bin_dir() {
    let prefix = unique_test_dir("npm-prefix-non-executable");
    let bin_dir = npm_prefix_bin_dir(&prefix);
    std::fs::create_dir_all(&bin_dir).expect("create npm prefix bin directory");
    let command_path = bin_dir.join("gemini");
    std::fs::write(&command_path, "").expect("write command shim");

    let resolved = resolve_npx_command_from_npm_prefix("gemini", &prefix);

    assert_eq!(resolved, None);
    let _ = std::fs::remove_dir_all(prefix);
}

#[cfg(not(windows))]
#[tokio::test]
async fn npx_command_resolution_checks_local_bin_before_npm_prefix() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().expect("tempdir");
    let bin_dir = home.path().join(".local").join("bin");
    let prefix = home.path().join("npm-prefix");
    let prefix_bin_dir = npm_prefix_bin_dir(&prefix);
    let cmd = "codeg-test-local-bin-npx-agent";
    let command_path = bin_dir.join(cmd);
    // Only in the npm prefix: the list path must still fall through to it.
    let prefix_only_cmd = "codeg-test-npm-prefix-only-npx-agent";
    let prefix_only_path = prefix_bin_dir.join(prefix_only_cmd);
    for path in [
        bin_dir.join(cmd),
        prefix_bin_dir.join(cmd),
        prefix_only_path.clone(),
    ] {
        std::fs::create_dir_all(path.parent().expect("bin directory"))
            .expect("create bin directory");
        std::fs::write(&path, "").expect("write command");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("mark command executable");
    }

    let (direct, listed, listed_prefix_only) =
        temp_env::async_with_vars([("HOME", Some(home.path()))], async {
            let direct = resolve_npx_command(cmd).await;
            let mut resolver = NpxCommandResolver {
                request_npm_prefix: Some(Some(prefix.clone())),
                ..Default::default()
            };
            let listed = resolver.resolve_for_list(AgentType::Hermes, cmd).await;
            let listed_prefix_only = resolver
                .resolve_for_list(AgentType::Hermes, prefix_only_cmd)
                .await;
            (direct, listed, listed_prefix_only)
        })
        .await;

    assert_eq!(direct.as_deref(), Some(command_path.as_path()));
    assert_eq!(listed.as_deref(), Some(command_path.as_path()));
    assert_eq!(
        listed_prefix_only.as_deref(),
        Some(prefix_only_path.as_path())
    );
}

/// Outside Windows a `qoder` on PATH can be Qoder IDE, which opens its
/// window for `--version`, so Qoder resolves `qodercli` there; every other
/// agent, and Qoder on Windows, keeps the registry's command.
#[test]
fn qoder_resolves_qodercli_outside_windows() {
    let expected = if cfg!(windows) { "qoder" } else { "qodercli" };
    assert_eq!(npx_command_name(AgentType::Qoder, "qoder"), expected);
    assert_eq!(npx_command_name(AgentType::Grok, "grok"), "grok");
}

/// The official installer's own directory, the last place its `qoder`
/// dispatcher looks for `qodercli`.
#[test]
fn qoder_native_install_is_the_official_install_directory() {
    let home = tempfile::tempdir().expect("tempdir");
    assert_eq!(qoder_native_install(home.path()), None);
    let cli = home
        .path()
        .join(".qoder/bin/qodercli")
        .join(binary_cache::executable_file_name("qodercli"));
    std::fs::create_dir_all(&cli).expect("dir in its place");
    assert_eq!(qoder_native_install(home.path()), None, "a directory is no CLI");
    std::fs::remove_dir(&cli).expect("remove dir");
    std::fs::write(&cli, "#!/bin/sh\n").expect("write cli");
    assert_eq!(qoder_native_install(home.path()), Some(cli));
}

/// A `grok` in `~/.grok/bin` (`grok.exe` on Windows) counts as Grok's
/// native install unless it is the npm package's copy, the one `npm
/// uninstall -g` leaves behind: recorded as npm's, or, with no record,
/// laid out as the npm package lays it out (see the layout tests below).
#[test]
fn grok_native_install_counts_any_copy_but_the_npm_packages() {
    let home = tempfile::tempdir().expect("tempdir");
    let grok_dir = home.path().join(".grok");
    let bin = grok_dir
        .join("bin")
        .join(binary_cache::executable_file_name("grok"));
    let config = grok_dir.join("config.toml");
    let found = || grok_native_install(home.path(), "grok");

    std::fs::create_dir_all(&grok_dir).expect("create grok dir");
    std::fs::write(&config, "[cli]\r\ninstaller = \"internal\"\r\n").expect("write config");
    assert_eq!(found(), None, "an installer record alone is not an install");

    std::fs::create_dir_all(bin.parent().expect("bin dir")).expect("create bin dir");
    std::fs::write(&bin, "").expect("write grok");
    // The record as `install.ps1` writes it, with CRLF line endings.
    assert_eq!(found().as_deref(), Some(bin.as_path()));

    // Without an npm record, a copy with no build of the npm package's
    // beside it still counts.
    for other in ["", "[cli]\nauto_update = false\n", "not = [toml"] {
        std::fs::write(&config, other).expect("write config");
        assert_eq!(found().as_deref(), Some(bin.as_path()), "config: {other:?}");
    }
    std::fs::remove_file(&config).expect("remove config");
    assert_eq!(found().as_deref(), Some(bin.as_path()), "no config");

    // What `@xai-official/grok`'s postinstall writes; its copy outlives
    // `npm uninstall -g`.
    std::fs::write(&config, "[cli]\ninstaller = \"npm\"\nauto_update = true\n")
        .expect("write config");
    assert_eq!(found(), None);
}

/// Where npm skipped the postinstall, the package's launcher unpacks the
/// build on its first run and records no installer, and the copy is told
/// apart by its layout. This is the Windows one, which the test can build
/// on any host: `grok.exe` copied from the `grok-<version>.exe` beside it.
#[test]
fn grok_native_install_skips_an_unrecorded_copy_of_an_npm_build() {
    let home = tempfile::tempdir().expect("tempdir");
    let grok_dir = home.path().join(".grok");
    let bin_dir = grok_dir.join("bin");
    let bin = bin_dir.join(binary_cache::executable_file_name("grok"));
    let build_name = |stem: &str| format!("{stem}{}", std::env::consts::EXE_SUFFIX);
    let build = bin_dir.join(build_name("grok-1.0.70"));
    let config = grok_dir.join("config.toml");
    let found = || grok_native_install(home.path(), "grok");

    std::fs::create_dir_all(&bin_dir).expect("create bin dir");
    std::fs::write(&build, "build 1.0.70").expect("write build");
    std::fs::write(&bin, "build 1.0.70").expect("write copy");
    // The launcher's first run leaves no config; a turn then writes one
    // with a `[cli]` table and still no installer.
    assert_eq!(found(), None, "no config");
    std::fs::write(&config, "[cli]\nauto_update = true\n").expect("write config");
    assert_eq!(found(), None, "no installer");

    // A record decides over the layout.
    std::fs::write(&config, "[cli]\ninstaller = \"internal\"\n").expect("write config");
    assert_eq!(found().as_deref(), Some(bin.as_path()));
    std::fs::remove_file(&config).expect("remove config");

    // A `grok` that is no copy of that build counts, and so does one beside
    // files that only look like builds (the pager's, another `grok-…`).
    std::fs::write(&bin, "another build").expect("write other");
    assert_eq!(found().as_deref(), Some(bin.as_path()));
    std::fs::remove_file(&build).expect("remove build");
    for name in ["grok-pager-1.0.70", "grok-latest"] {
        let lookalike = bin_dir.join(build_name(name));
        std::fs::write(&lookalike, "another build").expect("write lookalike");
        assert_eq!(found().as_deref(), Some(bin.as_path()), "{name}");
        std::fs::remove_file(&lookalike).expect("remove lookalike");
    }
}

/// The Unix layout: npm links `grok` to the bare name of the build beside
/// it, where Grok's own installers link it into `~/.grok/downloads`.
#[cfg(unix)]
#[test]
fn grok_native_install_skips_an_unrecorded_link_to_an_npm_build() {
    use std::os::unix::fs::symlink;

    let home = tempfile::tempdir().expect("tempdir");
    let grok_dir = home.path().join(".grok");
    let bin_dir = grok_dir.join("bin");
    let downloads = grok_dir.join("downloads");
    let bin = bin_dir.join("grok");
    let found = || grok_native_install(home.path(), "grok");
    std::fs::create_dir_all(&bin_dir).expect("create bin dir");
    std::fs::create_dir_all(&downloads).expect("create downloads");
    std::fs::write(bin_dir.join("grok-1.0.70"), "build 1.0.70").expect("write build");
    std::fs::write(downloads.join("grok-macos-aarch64"), "build").expect("write download");
    let relink = |target: &Path| {
        let _ = std::fs::remove_file(&bin);
        symlink(target, &bin).expect("link grok");
    };

    // What the npm launcher and postinstall leave, with no record.
    relink(Path::new("grok-1.0.70"));
    assert_eq!(found(), None);
    std::fs::write(grok_dir.join("config.toml"), "[cli]\nauto_update = true\n")
        .expect("write config");
    assert_eq!(found(), None, "a config without an installer");

    // install.sh's relative link, and the absolute one it makes when the
    // bin and download directories have different parents.
    let absolute = downloads.join("grok-macos-aarch64");
    for target in [
        Path::new("../downloads/grok-macos-aarch64"),
        absolute.as_path(),
    ] {
        relink(target);
        assert_eq!(found().as_deref(), Some(bin.as_path()), "{target:?}");
    }
}

#[cfg(not(windows))]
#[tokio::test]
async fn grok_native_install_is_the_last_npx_fallback() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().expect("tempdir");
    let grok_dir = home.path().join(".grok");
    let native_bin = grok_dir.join("bin");
    let local_bin = home.path().join(".local").join("bin");
    let prefix = home.path().join("npm-prefix");
    let prefix_bin = npm_prefix_bin_dir(&prefix);
    // Names nothing on the real PATH or npm prefix can answer.
    let native_only = "codeg-test-grok-native-only";
    let with_local_bin = "codeg-test-grok-native-and-local-bin";
    let with_npm = "codeg-test-grok-native-and-npm-prefix";
    for path in [
        native_bin.join(native_only),
        native_bin.join(with_local_bin),
        local_bin.join(with_local_bin),
        native_bin.join(with_npm),
        prefix_bin.join(with_npm),
    ] {
        std::fs::create_dir_all(path.parent().expect("bin directory"))
            .expect("create bin directory");
        std::fs::write(&path, "").expect("write command");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("mark command executable");
    }
    std::fs::write(
        grok_dir.join("config.toml"),
        "[cli]\ninstaller = \"internal\"\n",
    )
    .expect("write config");

    let got = temp_env::async_with_vars([("HOME", Some(home.path()))], async {
        let mut resolver = NpxCommandResolver {
            request_npm_prefix: Some(Some(prefix.clone())),
            ..Default::default()
        };
        (
            resolve_npx_command(native_only).await,
            resolve_npx_command_for(AgentType::Grok, native_only).await,
            resolve_npx_command_for(AgentType::Hermes, native_only).await,
            is_cmd_available(AgentType::Grok, native_only).await,
            resolver
                .resolve_for_list(AgentType::Grok, native_only)
                .await,
            // Asked after Grok's lookup cached the command.
            resolver
                .resolve_for_list(AgentType::Hermes, native_only)
                .await,
            resolve_npx_command_for(AgentType::Grok, with_local_bin).await,
            resolver.resolve_for_list(AgentType::Grok, with_npm).await,
        )
    })
    .await;

    let native = native_bin.join(native_only);
    assert_eq!(got.0, None);
    assert_eq!(got.1.as_deref(), Some(native.as_path()));
    assert_eq!(got.2, None, "only Grok looks in ~/.grok/bin");
    assert!(got.3, "the connect guard agrees");
    assert_eq!(got.4.as_deref(), Some(native.as_path()), "the list agrees");
    assert_eq!(
        got.5, None,
        "the list cache does not leak it to another agent"
    );
    assert_eq!(
        got.6.as_deref(),
        Some(local_bin.join(with_local_bin).as_path()),
        "~/.local/bin still wins"
    );
    assert_eq!(
        got.7.as_deref(),
        Some(prefix_bin.join(with_npm).as_path()),
        "the npm copy still wins"
    );
}

#[test]
fn uvx_python_args_pins_interpreter_or_is_empty() {
    assert_eq!(
        uvx_python_args(Some("3.13")),
        vec!["--python".to_string(), "3.13".to_string()]
    );
    assert!(uvx_python_args(None).is_empty());
}

#[cfg(windows)]
#[test]
fn antigravity_system_fallback_uses_agy_instead_of_the_desktop_launcher() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("AppData/Local/agy/bin");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("antigravity.exe"), "desktop launcher").unwrap();

    let existing_agy = resolve_system_agent_binary("agy");
    assert_eq!(
        resolve_system_agent_binary_for_in(AgentType::Antigravity, "antigravity", home.path()),
        existing_agy
    );

    let installed_cli = dir.join("agy.exe");
    std::fs::write(&installed_cli, "CLI").unwrap();
    assert_eq!(
        resolve_system_agent_binary_for_in(AgentType::Antigravity, "antigravity", home.path()),
        existing_agy.or(Some(installed_cli))
    );
}

#[test]
fn minimax_code_installer_discovery_finds_only_an_existing_launcher() {
    let home = tempfile::tempdir().unwrap();
    assert!(resolve_system_agent_installer_binary(
        AgentType::MiniMaxCode,
        "mcode",
        home.path()
    )
    .is_none());
    #[cfg(not(windows))]
    let relative = ".minimax-code/bin/mcode";
    #[cfg(windows)]
    let relative = ".minimax-code/mcode.cmd";
    let launcher = home.path().join(relative);
    std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    std::fs::write(&launcher, "not executed").unwrap();
    assert_eq!(
        resolve_system_agent_installer_binary(AgentType::MiniMaxCode, "mcode", home.path()),
        Some(launcher)
    );
}
