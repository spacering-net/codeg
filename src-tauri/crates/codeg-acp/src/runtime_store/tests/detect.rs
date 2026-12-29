//! Detection on fixture trees: scripts printing a version stand in for the
//! CLIs, so these run on Unix only.

#![cfg(unix)]

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::Duration;

use codeg_protocol::agent::{BinaryOrigin, BinarySource};
use serde_json::json;

use super::*;
use crate::runtime_store::install::detect_or_adopt_from;
use crate::runtime_store::shim::codex_vendor_binary;
use crate::runtime_store::version::probe_version_within;

struct Fixture {
    dir: tempfile::TempDir,
    store: RuntimeStore,
    host: HostEnv,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let store = RuntimeStore::new(dir.path().join("data").join("agent-runtimes"));
    let host = host(&home);
    Fixture { dir, store, host }
}

impl Fixture {
    fn path(&self, relative: &str) -> PathBuf {
        relative
            .split('/')
            .fold(self.dir.path().to_path_buf(), |dir, part| dir.join(part))
    }

    async fn run(
        &self,
        cli: Cli,
        source: SourceSetting,
        compat: &dyn CompatPolicy,
        explicit_path: Option<&str>,
        cwd: Option<&Path>,
    ) -> Detection {
        let request = DetectRequest {
            cli,
            source,
            explicit_path,
            host: &self.host,
            store: &self.store,
            compat,
            cwd,
        };
        crate::runtime_store::detect(&request).await
    }

    async fn auto(&self, cli: Cli) -> Detection {
        self.run(cli, SourceSetting::Auto, &CatalogCompat, None, None)
            .await
    }
}

fn rows(detection: &Detection) -> Vec<(CliOrigin, CliVerdict)> {
    detection
        .candidates
        .iter()
        .map(|candidate| (candidate.origin, candidate.verdict))
        .collect()
}

fn shown(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[tokio::test]
async fn the_first_usable_candidate_wins_in_detection_order() {
    let mut f = fixture();
    let cli = Cli::Claude;
    script(&f.path("path1/claude"), "2.1.300 (Claude Code)");
    script(&f.path("login/claude"), "2.1.400 (Claude Code)");
    script(&f.path("home/.local/bin/claude"), "2.1.401 (Claude Code)");
    script(&f.path("brew/claude"), "2.1.402 (Claude Code)");
    script(&f.path("vm/claude"), "2.1.403 (Claude Code)");
    fake_install(&f.store, cli, "2.1.352");
    f.store.activate(cli, "2.1.352").unwrap();
    f.host.path = vec![f.path("path1")];
    // PATH's folder again, then one PATH lacks.
    f.host.login_shell_path = vec![f.path("path1"), f.path("login")];
    f.host.homebrew_bins = vec![f.path("brew")];
    f.host.version_manager_dirs = vec![f.path("vm")];

    let detection = f.auto(cli).await;
    assert_eq!(
        rows(&detection),
        vec![
            (CliOrigin::Path, CliVerdict::Used),
            (CliOrigin::LoginShell, CliVerdict::Superseded),
            (CliOrigin::VendorDir, CliVerdict::Superseded),
            (CliOrigin::VendorDir, CliVerdict::Superseded),
            (CliOrigin::VersionManager, CliVerdict::Superseded),
            (CliOrigin::Managed, CliVerdict::Superseded),
        ]
    );
    let used = &detection.candidates[0];
    assert_eq!(used.path, shown(&f.path("path1/claude")));
    assert_eq!(used.version.as_deref(), Some("2.1.300"));
    // Later candidates aren't run.
    assert_eq!(detection.candidates[1].version, None);
    let chosen = detection.chosen.as_ref().unwrap();
    assert_eq!(chosen.program, f.path("path1/claude"));
    assert_eq!(chosen.version, "2.1.300");
    assert!(!chosen.is_managed());
    assert!(!chosen.cwd_sensitive);
    assert_eq!(
        chosen.binary_source(),
        BinarySource {
            origin: BinaryOrigin::Mine,
            path: Some(shown(&f.path("path1/claude"))),
        }
    );
    assert_eq!(detection.update_command().as_deref(), Some("claude update"));
}

#[tokio::test]
async fn too_old_broken_unreadable_and_unrunnable_candidates_are_skipped() {
    let mut f = fixture();
    let cli = Cli::Claude;
    script(&f.path("old/claude"), "2.1.100 (Claude Code)");
    script(&f.path("broken/claude"), "2.1.390 (Claude Code)");
    script(&f.path("junk/claude"), "hello from a wrapper");
    std::fs::create_dir_all(f.path("plain")).unwrap();
    std::fs::write(f.path("plain/claude"), "not executable").unwrap();
    script(&f.path("good/claude"), "2.1.400 (Claude Code)");
    std::fs::create_dir_all(f.path("link")).unwrap();
    symlink(f.path("good/claude"), f.path("link/claude")).unwrap();
    f.host.path = ["old", "broken", "junk", "plain", "good", "link"]
        .iter()
        .map(|dir| f.path(dir))
        .collect();
    let compat = TestCompat {
        broken: vec![(cli, "2.1.390".to_owned())],
        ..TestCompat::default()
    };

    let detection = f
        .run(cli, SourceSetting::Auto, &compat, None, None)
        .await;
    assert_eq!(
        rows(&detection),
        vec![
            (CliOrigin::Path, CliVerdict::TooOld),
            (CliOrigin::Path, CliVerdict::Broken),
            (CliOrigin::Path, CliVerdict::UnreadableVersion),
            (CliOrigin::Path, CliVerdict::NotExecutable),
            (CliOrigin::Path, CliVerdict::Used),
            (CliOrigin::Path, CliVerdict::Duplicate),
        ]
    );
    let candidates = &detection.candidates;
    assert_eq!(candidates[0].version.as_deref(), Some("2.1.100"));
    assert_eq!(
        candidates[0].detail.as_deref(),
        Some("Codeg needs 2.1.280 or newer")
    );
    assert_eq!(candidates[1].version.as_deref(), Some("2.1.390"));
    assert!(candidates[2]
        .detail
        .as_deref()
        .is_some_and(|detail| detail.contains("hello from a wrapper")));
    assert!(candidates[5]
        .detail
        .as_deref()
        .is_some_and(|detail| detail.contains(&shown(&f.path("good/claude")))));
    assert_eq!(detection.chosen.unwrap().version, "2.1.400");
}

#[tokio::test]
async fn the_source_setting_rules_candidates_out() {
    let mut f = fixture();
    let cli = Cli::Codex;
    script(&f.path("path1/codex"), "codex-cli 0.179.0");
    fake_install(&f.store, cli, "0.180.0");
    f.store.activate(cli, "0.180.0").unwrap();
    f.host.path = vec![f.path("path1")];

    let codeg = f
        .run(cli, SourceSetting::Codeg, &CatalogCompat, None, None)
        .await;
    assert_eq!(
        rows(&codeg),
        vec![
            (CliOrigin::Path, CliVerdict::ExcludedBySource),
            (CliOrigin::Managed, CliVerdict::Used),
        ]
    );
    assert_eq!(
        codeg.candidates[0].detail.as_deref(),
        Some("source setting: codeg")
    );
    let chosen = codeg.chosen.as_ref().unwrap();
    assert!(chosen.is_managed());
    assert_eq!(chosen.version, "0.180.0");
    assert_eq!(
        chosen.binary_source(),
        BinarySource {
            origin: BinaryOrigin::Codeg,
            path: None,
        }
    );
    // Nothing of the user's was looked at: no "update mine".
    assert_eq!(codeg.update_command(), None);

    let mine = f
        .run(cli, SourceSetting::Mine, &CatalogCompat, None, None)
        .await;
    assert_eq!(
        rows(&mine),
        vec![
            (CliOrigin::Path, CliVerdict::Used),
            (CliOrigin::Managed, CliVerdict::Superseded),
        ]
    );

    // "Mine" with nothing of the user's: Codeg's copy isn't used.
    f.host.path.clear();
    let nothing = f
        .run(cli, SourceSetting::Mine, &CatalogCompat, None, None)
        .await;
    assert_eq!(
        rows(&nothing),
        vec![(CliOrigin::Managed, CliVerdict::ExcludedBySource)]
    );
    assert!(nothing.chosen.is_none());

    // Auto with nothing of the user's falls back to Codeg's copy.
    let auto = f.auto(cli).await;
    assert_eq!(rows(&auto), vec![(CliOrigin::Managed, CliVerdict::Used)]);
}

#[tokio::test]
async fn an_explicit_program_is_used_as_it_is() {
    let mut f = fixture();
    let cli = Cli::Claude;
    script(&f.path("mine/claude"), "2.1.400 (Claude Code)");
    script(&f.path("vendor-var/claude"), "2.1.410 (Claude Code)");
    script(&f.path("old/claude"), "2.1.100 (Claude Code)");
    script(&f.path("path1/claude"), "2.1.420 (Claude Code)");
    f.host.path = vec![f.path("path1")];

    // Codeg's variable wins over the vendor's.
    f.host
        .vars
        .insert("CODEG_CLAUDE_PATH".to_owned(), shown(&f.path("mine/claude")));
    f.host.vars.insert(
        "CLAUDE_CODE_EXECUTABLE".to_owned(),
        shown(&f.path("vendor-var/claude")),
    );
    let detection = f.auto(cli).await;
    assert_eq!(rows(&detection), vec![(CliOrigin::Explicit, CliVerdict::Used)]);
    assert_eq!(detection.chosen.unwrap().version, "2.1.400");

    // Too old: nothing is chosen, nothing else is tried.
    f.host.vars.clear();
    f.host
        .vars
        .insert("CLAUDE_CODE_EXECUTABLE".to_owned(), shown(&f.path("old/claude")));
    let detection = f.auto(cli).await;
    assert_eq!(
        rows(&detection),
        vec![(CliOrigin::Explicit, CliVerdict::TooOld)]
    );
    assert!(detection.chosen.is_none());
    // "Update mine" is offered for the too-old copy.
    assert_eq!(detection.update_command().as_deref(), Some("claude update"));

    // The instance's setting wins over the variables; `~` is the home.
    script(&f.path("home/tools/claude"), "2.1.430 (Claude Code)");
    let detection = f
        .run(
            cli,
            SourceSetting::Auto,
            &CatalogCompat,
            Some("~/tools/claude"),
            None,
        )
        .await;
    assert_eq!(detection.chosen.unwrap().version, "2.1.430");

    // A bare name is looked up on PATH.
    script(&f.path("path1/claude-next"), "2.1.440 (Claude Code)");
    let detection = f
        .run(cli, SourceSetting::Auto, &CatalogCompat, Some("claude-next"), None)
        .await;
    assert_eq!(
        detection.chosen.unwrap().path,
        f.path("path1/claude-next")
    );

    // Missing.
    let detection = f
        .run(
            cli,
            SourceSetting::Auto,
            &CatalogCompat,
            Some("/nowhere/claude"),
            None,
        )
        .await;
    assert_eq!(
        rows(&detection),
        vec![(CliOrigin::Explicit, CliVerdict::NotExecutable)]
    );
    assert_eq!(detection.candidates[0].detail.as_deref(), Some("not found"));
}

#[tokio::test]
async fn pi_reads_the_old_adapter_variable() {
    let mut f = fixture();
    script(&f.path("pi-bin/pi"), "1.10.0");
    f.host
        .vars
        .insert("PI_ACP_PI_COMMAND".to_owned(), shown(&f.path("pi-bin/pi")));
    let detection = f.auto(Cli::Pi).await;
    assert_eq!(rows(&detection), vec![(CliOrigin::Explicit, CliVerdict::Used)]);
}

#[tokio::test]
async fn opencode_is_found_where_its_installer_puts_it() {
    let f = fixture();
    script(&f.path("home/.opencode/bin/opencode"), "opencode v2.6.7");
    let detection = f.auto(Cli::OpenCode).await;
    assert_eq!(rows(&detection), vec![(CliOrigin::VendorDir, CliVerdict::Used)]);
    assert_eq!(detection.chosen.unwrap().version, "2.6.7");
}

impl Fixture {
    /// What a launch of OpenCode finds when Codeg downloaded `version` of it
    /// earlier, to run it over ACP.
    async fn opencode_after_acp(
        &self,
        source: SourceSetting,
        explicit_path: Option<&str>,
        version: &str,
    ) -> Detection {
        let downloaded = AdapterBinary {
            path: self.path("acp-binaries/opencode"),
            version: version.to_owned(),
        };
        let request = DetectRequest {
            cli: Cli::OpenCode,
            source,
            explicit_path,
            host: &self.host,
            store: &self.store,
            compat: &CatalogCompat,
            cwd: None,
        };
        detect_or_adopt_from(&request, move || Some(downloaded)).await
    }
}

#[tokio::test]
async fn the_opencode_downloaded_for_acp_runs_when_there_is_no_other() {
    let f = fixture();
    script(&f.path("acp-binaries/opencode"), "opencode v2.6.6");
    let detection = f
        .opencode_after_acp(SourceSetting::Auto, None, "2.6.6")
        .await;
    assert_eq!(rows(&detection), vec![(CliOrigin::Managed, CliVerdict::Used)]);
    let chosen = detection.chosen.unwrap();
    assert_eq!(chosen.version, "2.6.6");
    assert!(chosen.program.starts_with(f.store.root()));
}

#[tokio::test]
async fn the_opencode_downloaded_for_acp_stays_where_the_user_decided_otherwise() {
    let f = fixture();
    script(&f.path("acp-binaries/opencode"), "opencode v2.6.6");
    let mine = f
        .opencode_after_acp(SourceSetting::Mine, None, "2.6.6")
        .await;
    assert_eq!(mine.chosen, None);
    let missing = f.path("nowhere/opencode");
    let named = f
        .opencode_after_acp(SourceSetting::Auto, Some(&shown(&missing)), "2.6.6")
        .await;
    assert_eq!(named.chosen, None);
    script(&f.path("home/.opencode/bin/opencode"), "opencode v2.6.7");
    let own = f
        .opencode_after_acp(SourceSetting::Auto, None, "2.6.6")
        .await;
    assert_eq!(own.chosen.unwrap().version, "2.6.7");
    assert!(f.store.installed_versions(Cli::OpenCode).is_empty());
}

#[tokio::test]
async fn an_opencode_downloaded_for_acp_that_is_too_old_is_told_not_taken_over() {
    let f = fixture();
    let path = f.path("acp-binaries/opencode");
    script(&path, "opencode v2.4.1");
    let detection = f
        .opencode_after_acp(SourceSetting::Auto, None, "2.4.1")
        .await;
    assert_eq!(detection.chosen, None);
    let expected = CliCandidate {
        path: shown(&path),
        version: Some("2.4.1".to_owned()),
        origin: CliOrigin::Managed,
        verdict: CliVerdict::TooOld,
        detail: Some("Codeg needs 2.6.6 or newer".to_owned()),
    };
    assert_eq!(detection.candidates, [expected]);
    assert!(path.exists(), "it stays where it is");
    assert!(f.store.installed_versions(Cli::OpenCode).is_empty());
}

#[tokio::test]
async fn a_downloaded_opencode_that_does_not_run_is_tried_once() {
    let f = fixture();
    let path = f.path("acp-binaries/opencode");
    script(&path, "something else");
    for _ in 0..2 {
        let detection = f
            .opencode_after_acp(SourceSetting::Auto, None, "2.6.6")
            .await;
        assert_eq!(detection.chosen, None);
        assert!(f.store.is_passed_over(&path));
        // It isn't tried again even though it would run now.
        script(&path, "opencode v2.6.6");
    }
    assert!(f.store.installed_versions(Cli::OpenCode).is_empty());
    assert!(leftovers(&f.store, Cli::OpenCode).is_empty());
}

#[tokio::test]
async fn an_opencode_removed_while_it_is_taken_over_stays_removed() {
    let f = fixture();
    let path = f.path("acp-binaries/opencode");
    let (runs, go_on) = (f.path("runs"), f.path("go-on"));
    let slow = format!(
        "#!/bin/sh\n: > '{}'\nwhile [ ! -e '{}' ]; do sleep 0.05; done\necho 'opencode v2.6.6'\n",
        shown(&runs),
        shown(&go_on)
    );
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    crate::process::write_test_script(&path, &slow);
    let (detection, ()) = tokio::join!(
        f.opencode_after_acp(SourceSetting::Auto, None, "2.6.6"),
        async {
            while !runs.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            f.store.uninstall(Cli::OpenCode).unwrap();
            std::fs::write(&go_on, "").unwrap();
        }
    );
    assert_eq!(detection.chosen, None);
    assert!(f.store.active(Cli::OpenCode).is_none());
    assert!(f.store.installed_versions(Cli::OpenCode).is_empty());
    assert!(leftovers(&f.store, Cli::OpenCode).is_empty());
    // Nothing is wrong with the program itself.
    assert!(!f.store.is_passed_over(&path));
}

#[tokio::test]
async fn claude_s_native_install_is_found_once() {
    let f = fixture();
    let cli = Cli::Claude;
    let versions = f.path("home/.local/share/claude/versions");
    script(&versions.join("2.1.300"), "2.1.300 (Claude Code)");
    script(&versions.join("2.1.400"), "2.1.400 (Claude Code)");
    std::fs::create_dir_all(f.path("home/.local/bin")).unwrap();
    symlink(versions.join("2.1.400"), f.path("home/.local/bin/claude")).unwrap();

    let detection = f.auto(cli).await;
    // `~/.local/bin/claude` first; the newest version file is the same file.
    assert_eq!(
        rows(&detection),
        vec![
            (CliOrigin::VendorDir, CliVerdict::Used),
            (CliOrigin::VendorDir, CliVerdict::Duplicate),
        ]
    );
    assert_eq!(
        detection.candidates[1].path,
        shown(&versions.join("2.1.400"))
    );
    let chosen = detection.chosen.as_ref().unwrap();
    assert_eq!(chosen.version, "2.1.400");
    assert_eq!(chosen.install_method, Some(InstallMethod::Native));
}

#[tokio::test]
async fn npm_codex_runs_its_native_binary() {
    let mut f = fixture();
    let cli = Cli::Codex;
    let prefix = f.path("npm");
    let package = prefix
        .join("lib")
        .join("node_modules")
        .join("@openai")
        .join("codex");
    write_package(
        &package,
        json!({"name": "@openai/codex", "version": "0.179.0"}),
    );
    script(&package.join("bin").join("codex.js"), "node would run this");
    // As published: the platform package is an npm alias of
    // `@openai/codex` (`npm:@openai/codex@0.179.0-linux-x64`), installed
    // under the alias's name.
    let platform_package = package
        .join("node_modules")
        .join("@openai")
        .join("codex-linux-x64");
    write_package(
        &platform_package,
        json!({"name": "@openai/codex", "version": "0.179.0-linux-x64"}),
    );
    let binary = platform_package
        .join("vendor")
        .join("x86_64-unknown-linux-musl")
        .join("bin")
        .join("codex");
    script(&binary, "codex-cli 0.179.0");
    std::fs::create_dir_all(prefix.join("bin")).unwrap();
    symlink(
        Path::new("../lib/node_modules/@openai/codex/bin/codex.js"),
        prefix.join("bin").join("codex"),
    )
    .unwrap();
    f.host.path = vec![prefix.join("bin")];

    let detection = f.auto(cli).await;
    let chosen = detection.chosen.as_ref().unwrap();
    let root = std::fs::canonicalize(&package).unwrap();
    assert_eq!(
        std::fs::canonicalize(&chosen.program).unwrap(),
        std::fs::canonicalize(&binary).unwrap()
    );
    assert_eq!(
        chosen.env,
        vec![
            ("CODEX_MANAGED_BY_NPM".to_owned(), "1".to_owned()),
            ("CODEX_MANAGED_PACKAGE_ROOT".to_owned(), shown(&root)),
        ]
    );
    assert_eq!(chosen.version, "0.179.0");
    assert_eq!(chosen.install_method, Some(InstallMethod::Npm));
    assert_eq!(detection.update_command().as_deref(), Some("codex update"));
}

#[tokio::test]
async fn a_per_folder_shim_is_asked_in_the_session_s_folder() {
    let mut f = fixture();
    let cli = Cli::Claude;
    script(&f.path("mise/shims/claude"), "2.1.400 (Claude Code)");
    std::fs::create_dir_all(f.path("project")).unwrap();
    f.host.path = vec![f.path("mise/shims")];
    let project = f.path("project");
    let detection = f
        .run(cli, SourceSetting::Auto, &CatalogCompat, None, Some(&project))
        .await;
    let chosen = detection.chosen.as_ref().unwrap();
    assert!(chosen.cwd_sensitive);
    assert!(detection.candidates[0].detail.is_some());
}

#[tokio::test]
async fn codeg_s_own_folder_on_path_is_listed_once_as_managed() {
    let mut f = fixture();
    let cli = Cli::Pi;
    fake_install(&f.store, cli, "1.10.0");
    f.store.activate(cli, "1.10.0").unwrap();
    f.host.path = vec![f.store.cli_dir(cli).join("1.10.0")];
    let detection = f.auto(cli).await;
    assert_eq!(rows(&detection), vec![(CliOrigin::Managed, CliVerdict::Used)]);
    let diagnostics = detection.diagnostics(Some("last log".to_owned()));
    assert_eq!(diagnostics.candidates, detection.candidates);
    assert_eq!(diagnostics.update_command, None);
    assert_eq!(diagnostics.last_install_log.as_deref(), Some("last log"));
}

#[tokio::test]
async fn nothing_found_is_an_empty_list() {
    let f = fixture();
    let detection = f.auto(Cli::Codex).await;
    assert!(detection.candidates.is_empty());
    assert!(detection.chosen.is_none());
    assert_eq!(detection.update_command(), None);
}

#[test]
fn codex_s_platform_package_is_found_under_its_alias() {
    let f = fixture();
    // A project install: the platform package is hoisted beside
    // `@openai/codex`, as in the published 0.179.0 tree.
    let modules = f.path("project/node_modules/@openai");
    let root = modules.join("codex");
    write_package(&root, json!({"name": "@openai/codex", "version": "0.179.0"}));
    let alias = modules.join("codex-linux-x64");
    let binary = alias
        .join("vendor")
        .join("x86_64-unknown-linux-musl")
        .join("bin")
        .join("codex");
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    std::fs::write(&binary, "not run").unwrap();
    // Another package in the alias's folder isn't taken.
    write_package(&alias, json!({"name": "left-pad", "version": "1.0.0"}));
    assert_eq!(codex_vendor_binary(&root, linux_x64()), None);
    write_package(
        &alias,
        json!({"name": "@openai/codex", "version": "0.179.0-linux-x64"}),
    );
    assert_eq!(codex_vendor_binary(&root, linux_x64()), Some(binary));
}

#[tokio::test]
async fn a_per_folder_shim_is_asked_again_after_the_selection_changes() {
    let mut f = fixture();
    let cli = Cli::Claude;
    // Stands in for mise: runs whatever the folder selects.
    let shim = f.path("mise/shims/claude");
    std::fs::create_dir_all(shim.parent().unwrap()).unwrap();
    crate::process::write_test_script(&shim, "#!/bin/sh\ncat .selected\n");
    let project = f.path("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join(".selected"), "2.1.400 (Claude Code)\n").unwrap();
    f.host.path = vec![f.path("mise/shims")];

    let first = f
        .run(cli, SourceSetting::Auto, &CatalogCompat, None, Some(&project))
        .await;
    assert_eq!(first.chosen.unwrap().version, "2.1.400");
    // `mise use` in the same folder: the shim itself (path, size, mtime) is
    // unchanged.
    std::fs::write(project.join(".selected"), "2.1.410 (Claude Code)\n").unwrap();
    let second = f
        .run(cli, SourceSetting::Auto, &CatalogCompat, None, Some(&project))
        .await;
    assert_eq!(second.chosen.unwrap().version, "2.1.410");
}

#[tokio::test]
async fn a_program_too_busy_to_answer_is_what_it_said_before() {
    let f = fixture();
    let program = f.path("mise/shims/claude");
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    let busy = f.path("busy");
    let script = |version: &str| {
        let body = format!(
            "#!/bin/sh\nif [ -e '{}' ]; then exec sleep 30; fi\necho '{version}'\n",
            busy.display()
        );
        crate::process::write_test_script(&program, &body);
    };
    let ask = |limit: Duration| {
        probe_version_within(Cli::Claude, &program, &[], None, false, limit)
    };

    script("2.1.400");
    let said = VersionProbe::Version("2.1.400".to_owned());
    assert_eq!(ask(Duration::from_secs(60)).await, said);
    std::fs::write(&busy, "").unwrap();
    assert_eq!(ask(Duration::from_millis(100)).await, said);

    // Another program at the same place: nothing is known of it.
    script("2.1.410-beta.1");
    let failed = ask(Duration::from_millis(100)).await;
    assert!(
        matches!(&failed, VersionProbe::Failed(why) if why.contains("did not answer")),
        "{failed:?}"
    );
}
