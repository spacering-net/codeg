//! Installs against fixture release data: stage → verify → `--version` →
//! rename → switch, and what is left when a step fails. The "builds" are
//! shell scripts, so the tests that run them are Unix-only.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, Once};
use std::time::Duration;

use codeg_protocol::agent::ReadinessFix;
use serde_json::json;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::openpgp::{MANIFEST, OTHER_SIGNATURE, SIGNATURE};
use super::*;
use crate::runtime_store::install::{blames_the_release, sha256_bytes, unpack_blocking};
use crate::runtime_store::platform::has_avx2;
use crate::runtime_store::vendor::ArtifactKind;

const CLAUDE_BASE: &str = "https://downloads.claude.ai/claude-code-releases";
const CODEX_BASE: &str = "https://releases.openai.com/codex";
const CODEX_API: &str = "https://api.github.com/repos/openai/codex/releases";
const CODEX_GITHUB: &str = "https://github.com/openai/codex/releases";
const CODEX_ASSET: &str = "codex-package-x86_64-unknown-linux-musl.tar.gz";
const PI_RELEASES: &str = "https://github.com/earendil-works/pi/releases";
const OPENCODE_RELEASES: &str = "https://github.com/anomalyco/opencode/releases";
const OLD_RELEASE: &str = "2020-01-01T00:00:00Z";

fn claude_manifest(version: &str, binary: &[u8], build_date: &str) -> Vec<u8> {
    let mut platforms = serde_json::Map::new();
    platforms.insert(
        "linux-x64".to_owned(),
        json!({"binary": "claude", "checksum": sha256_bytes(binary), "size": binary.len()}),
    );
    serde_json::to_vec(&json!({
        "version": version,
        "buildDate": build_date,
        "platforms": platforms,
    }))
    .unwrap()
}

fn claude_binary(version: &str) -> String {
    script_body(&version_line(Cli::Claude, version))
}

fn claude_fetch(version: &str, manifest_for: &str, binary: &str) -> FakeFetch {
    FakeFetch::new()
        .with(
            format!("{CLAUDE_BASE}/{version}/manifest.json"),
            claude_manifest(version, manifest_for.as_bytes(), OLD_RELEASE),
        )
        .with(
            format!("{CLAUDE_BASE}/{version}/linux-x64/claude"),
            binary.to_owned(),
        )
}

fn codex_package(version: &str, with_rg: bool) -> Vec<u8> {
    let codex = script_body(&version_line(Cli::Codex, version));
    let helper = script_body("helper");
    let mut files: Vec<(&str, &[u8], u32)> = vec![
        ("bin/codex", codex.as_bytes(), 0o755),
        ("bin/codex-code-mode-host", helper.as_bytes(), 0o755),
        ("codex-resources/bwrap", helper.as_bytes(), 0o755),
        ("codex-package.json", &b"{}"[..], 0o644),
    ];
    if with_rg {
        files.push(("codex-path/rg", helper.as_bytes(), 0o755));
    }
    tar_gz(&files)
}

fn codex_release(version: &str, download_url: &str, package: &[u8]) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "tag_name": format!("rust-v{version}"),
        "assets": [{
            "name": CODEX_ASSET,
            "digest": format!("sha256:{}", sha256_bytes(package)),
            "browser_download_url": download_url,
        }],
    }))
    .unwrap()
}

fn new_store() -> (tempfile::TempDir, RuntimeStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = RuntimeStore::new(dir.path().join("agent-runtimes"));
    (dir, store)
}

struct Verifier {
    answer: Result<(), SignatureError>,
}

impl SignatureVerifier for Verifier {
    fn verify(
        &self,
        _data: &[u8],
        signature: &[u8],
        fingerprint: &str,
    ) -> Result<(), SignatureError> {
        assert_eq!(signature, b"sig");
        assert_eq!(fingerprint, "31DD DE24 DDFA B679 F42D 7BD2 BAA9 29FF 1A7E CACE");
        self.answer.clone()
    }
}

#[cfg(unix)]
#[tokio::test]
async fn claude_installs_and_switches_the_pointer() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.300");
    store.activate(cli, "2.1.300").unwrap();
    let binary = claude_binary("2.1.400");
    let fetch = claude_fetch("2.1.400", &binary, &binary);
    let compat = TestCompat::tested("2.1.400");
    let phases = Mutex::new(Vec::new());
    let progress = |phase: InstallPhase| phases.lock().unwrap().push(phase);
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };

    let installed = store.install(cli, None, &ctx).await.unwrap();
    assert_eq!(installed.version, "2.1.400");
    assert!(!installed.already_present);
    assert_eq!(installed.signature, SignatureState::Unchecked);
    assert_eq!(
        installed.executable,
        store.cli_dir(cli).join("2.1.400").join("claude")
    );
    assert_eq!(
        store.active(cli).unwrap(),
        ActivePointer {
            version: "2.1.400".to_owned(),
            previous: Some("2.1.300".to_owned()),
        }
    );
    let receipt = store.receipt(cli, "2.1.400").unwrap();
    assert_eq!(receipt.sha256, sha256_bytes(binary.as_bytes()));
    assert_eq!(receipt.source, format!("{CLAUDE_BASE}/2.1.400/linux-x64/claude"));
    assert_eq!(receipt.platform, "linux-x64");
    assert!(leftovers(&store, cli).is_empty());
    assert_eq!(store.last_install_log(cli), None);
    let phases = phases.into_inner().unwrap();
    assert_eq!(phases.first(), Some(&InstallPhase::Resolving));
    assert_eq!(phases.last(), Some(&InstallPhase::Activating));
    assert!(phases.contains(&InstallPhase::Verifying));
    assert!(phases.contains(&InstallPhase::Validating));
}

#[cfg(unix)]
#[tokio::test]
async fn a_checksum_mismatch_switches_nothing() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.300");
    store.activate(cli, "2.1.300").unwrap();
    // Same length, other bytes: the size check passes, the sha256 doesn't.
    let published = claude_binary("2.1.400");
    let served = claude_binary("2.1.500");
    assert_eq!(published.len(), served.len());
    let fetch = claude_fetch("2.1.400", &published, &served);
    let compat = TestCompat::tested("2.1.400");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };

    let err = store.install(cli, None, &ctx).await.unwrap_err();
    assert!(matches!(err, StoreError::Checksum { .. }), "{err}");
    assert_eq!(store.active(cli).unwrap().version, "2.1.300");
    assert!(store.executable(cli, "2.1.400").is_none());
    assert!(!store.cli_dir(cli).join("2.1.400").exists());
    assert!(leftovers(&store, cli).is_empty());
    let log = store.last_install_log(cli).unwrap();
    assert!(log.contains("failed:"), "{log}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_build_that_says_another_version_switches_nothing() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    let wrong = claude_binary("2.1.401");
    let fetch = claude_fetch("2.1.400", &wrong, &wrong);
    let compat = TestCompat::tested("2.1.400");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let err = store.install(cli, None, &ctx).await.unwrap_err();
    assert!(matches!(err, StoreError::Validate { .. }), "{err}");
    assert!(store.active(cli).is_none());
    assert!(store.installed_versions(cli).is_empty());
    assert!(leftovers(&store, cli).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn a_verified_signature_is_recorded_and_a_bad_one_stops_the_install() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    let binary = claude_binary("2.1.400");
    let fetch = claude_fetch("2.1.400", &binary, &binary)
        .with(format!("{CLAUDE_BASE}/2.1.400/manifest.json.sig"), &b"sig"[..]);
    let compat = TestCompat::tested("2.1.400");
    let progress = no_progress();

    let rejecting = Verifier {
        answer: Err(SignatureError::Mismatch),
    };
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: Some(&rejecting),
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let err = store.install(cli, None, &ctx).await.unwrap_err();
    assert!(matches!(err, StoreError::Signature { .. }), "{err}");
    assert!(store.active(cli).is_none());
    // The build itself was never downloaded.
    let binary_url = format!("{CLAUDE_BASE}/2.1.400/linux-x64/claude");
    assert!(!fetch.requests().contains(&binary_url));

    let accepting = Verifier { answer: Ok(()) };
    let ctx = InstallContext {
        signature: Some(&accepting),
        ..ctx
    };
    let installed = store.install(cli, None, &ctx).await.unwrap();
    assert_eq!(installed.signature, SignatureState::Verified);
    assert_eq!(
        store.receipt(cli, "2.1.400").unwrap().signature,
        SignatureState::Verified
    );
}

#[tokio::test]
async fn an_installed_version_is_only_activated() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.400");
    let fetch = FakeFetch::new();
    let compat = TestCompat::tested("2.1.400");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let installed = store.install(cli, None, &ctx).await.unwrap();
    assert!(installed.already_present);
    assert!(fetch.requests().is_empty());
    assert_eq!(store.active(cli).unwrap().version, "2.1.400");
}

#[tokio::test]
async fn a_broken_or_malformed_version_is_refused_before_any_download() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    let fetch = FakeFetch::new();
    let compat = TestCompat {
        broken: vec![(cli, "2.1.400".to_owned())],
        tested: Some("2.1.400".to_owned()),
        ..TestCompat::default()
    };
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let err = store.install(cli, None, &ctx).await.unwrap_err();
    assert!(matches!(err, StoreError::Broken { .. }), "{err}");
    let err = store.install(cli, Some("../2.1.400"), &ctx).await.unwrap_err();
    assert!(matches!(err, StoreError::BadVersion(_)), "{err}");
    assert!(fetch.requests().is_empty());
    assert!(store.active(cli).is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn codex_installs_from_its_own_channel() {
    let (_dir, store) = new_store();
    let cli = Cli::Codex;
    let package = codex_package("0.180.0", true);
    let download = format!("{CODEX_BASE}/releases/0.180.0/{CODEX_ASSET}");
    let fetch = FakeFetch::new()
        .with(
            format!("{CODEX_BASE}/releases/0.180.0/release.json"),
            codex_release("0.180.0", &download, &package),
        )
        .with(download.clone(), package);
    let compat = TestCompat::tested("0.180.0");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let installed = store.install(cli, None, &ctx).await.unwrap();
    let dir = store.cli_dir(cli).join("0.180.0");
    assert_eq!(installed.executable, dir.join("bin").join("codex"));
    assert!(dir.join("codex-path").join("rg").is_file());
    assert_eq!(store.receipt(cli, "0.180.0").unwrap().source, download);
    assert_eq!(store.active(cli).unwrap().version, "0.180.0");
    assert!(leftovers(&store, cli).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn codex_falls_back_to_github() {
    let (_dir, store) = new_store();
    let cli = Cli::Codex;
    let package = codex_package("0.180.0", true);
    let github_download = format!("{CODEX_GITHUB}/download/rust-v0.180.0/{CODEX_ASSET}");
    // Codex's own channel is down; GitHub's API has the release.
    let fetch = FakeFetch::new()
        .with(
            format!("{CODEX_API}/tags/rust-v0.180.0"),
            codex_release("0.180.0", &github_download, &package),
        )
        .with(github_download.clone(), package.clone());
    let compat = TestCompat::tested("0.180.0");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    store.install(cli, None, &ctx).await.unwrap();
    assert_eq!(store.receipt(cli, "0.180.0").unwrap().source, github_download);

    // The channel answers but its download fails: GitHub's copy is used.
    let (_dir, store) = new_store();
    let own_download = format!("{CODEX_BASE}/releases/0.180.0/{CODEX_ASSET}");
    let fetch = FakeFetch::new()
        .with(
            format!("{CODEX_BASE}/releases/0.180.0/release.json"),
            codex_release("0.180.0", &own_download, &package),
        )
        .with(github_download.clone(), package);
    let ctx = InstallContext {
        fetch: &fetch,
        ..ctx
    };
    let installed = store.install(cli, None, &ctx).await.unwrap();
    assert_eq!(installed.version, "0.180.0");
    let requests = fetch.requests();
    assert!(requests.contains(&own_download));
    assert!(requests.contains(&github_download));
}

#[cfg(unix)]
#[tokio::test]
async fn a_codex_package_missing_a_helper_switches_nothing() {
    let (_dir, store) = new_store();
    let cli = Cli::Codex;
    let package = codex_package("0.180.0", false);
    let download = format!("{CODEX_BASE}/releases/0.180.0/{CODEX_ASSET}");
    let fetch = FakeFetch::new()
        .with(
            format!("{CODEX_BASE}/releases/0.180.0/release.json"),
            codex_release("0.180.0", &download, &package),
        )
        .with(download, package);
    let compat = TestCompat::tested("0.180.0");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let err = store.install(cli, None, &ctx).await.unwrap_err();
    assert!(
        matches!(&err, StoreError::Unpack(reason) if reason.contains("codex-path/rg")),
        "{err}"
    );
    assert!(store.installed_versions(cli).is_empty());
    assert!(leftovers(&store, cli).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn pi_leaves_its_archive_folder_behind() {
    let (_dir, store) = new_store();
    let cli = Cli::Pi;
    let pi = script_body(&version_line(cli, "1.11.0"));
    let package = tar_gz(&[("pi/pi", pi.as_bytes(), 0o755)]);
    let sums = format!(
        "{}  pi-linux-x64.tar.gz\n{}  pi-darwin-arm64.tar.gz\n",
        sha256_bytes(&package),
        "0".repeat(64)
    );
    let fetch = FakeFetch::new()
        .with(format!("{PI_RELEASES}/download/v1.11.0/SHA256SUMS"), sums)
        .with(
            format!("{PI_RELEASES}/download/v1.11.0/pi-linux-x64.tar.gz"),
            package,
        );
    let compat = TestCompat::tested("1.11.0");
    // Nothing is moved before the commit: Windows can't while an antivirus
    // looks at the new files, and only the commit waits for it.
    let stayed = AtomicUsize::new(0);
    let progress = |phase: InstallPhase| {
        if phase == InstallPhase::Validating {
            let staging = store.cli_dir(cli).join(&leftovers(&store, cli)[0]);
            assert!(staging.join("unpacked").join("pi").join("pi").is_file());
            stayed.fetch_add(1, Ordering::Relaxed);
        }
    };
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let installed = store.install(cli, None, &ctx).await.unwrap();
    assert_eq!(stayed.load(Ordering::Relaxed), 1);
    assert_eq!(
        installed.executable,
        store.cli_dir(cli).join("1.11.0").join("pi")
    );
    assert!(leftovers(&store, cli).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn opencode_installs_the_build_for_this_processor_and_c_library() {
    let (_dir, store) = new_store();
    let cli = Cli::OpenCode;
    let program = script_body(&version_line(cli, "2.6.7"));
    let package = tar_gz(&[("opencode", program.as_bytes(), 0o755)]);
    let platform = linux_x64_musl();
    let asset = platform.opencode_asset(has_avx2());
    let url = format!("{OPENCODE_RELEASES}/download/v2.6.7/{asset}");
    let sums = format!(
        "{}  opencode-linux-x64.tar.gz\n{}  {asset}\n",
        "0".repeat(64),
        sha256_bytes(&package)
    );
    let fetch = FakeFetch::new()
        .with(format!("{OPENCODE_RELEASES}/download/v2.6.7/SHA256SUMS"), sums)
        .with(url.clone(), package);
    let compat = TestCompat::tested("2.6.7");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform,
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let plan = store.install_plan(cli, None, &ctx, None).await.unwrap();
    assert_eq!(plan.route, InstallPlanRoute::ManagedDownload);
    assert_eq!(plan.source, url);
    assert!(plan.prerequisites.is_empty());
    let installed = store.install(cli, None, &ctx).await.unwrap();
    assert_eq!(
        installed.executable,
        store.cli_dir(cli).join("2.6.7").join("opencode")
    );
    assert_eq!(store.active(cli).unwrap().version, "2.6.7");
    assert_eq!(store.receipt(cli, "2.6.7").unwrap().source, url);
    assert!(leftovers(&store, cli).is_empty());
}

#[tokio::test]
async fn an_opencode_build_the_release_does_not_list_is_not_downloaded() {
    let (_dir, store) = new_store();
    let sums = format!("{}  opencode-darwin-arm64.zip\n", "0".repeat(64));
    let sums_url = format!("{OPENCODE_RELEASES}/download/v2.6.7/SHA256SUMS");
    let fetch = FakeFetch::new().with(sums_url.clone(), sums);
    let compat = TestCompat::tested("2.6.7");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let err = store.install(Cli::OpenCode, None, &ctx).await.unwrap_err();
    assert!(
        matches!(&err, StoreError::Vendor { reason, .. } if reason.contains("not listed")),
        "{err}"
    );
    assert_eq!(fetch.requests(), vec![sums_url]);
    assert!(store.active(Cli::OpenCode).is_none());
}

#[tokio::test]
async fn the_plan_says_what_an_install_will_do_without_downloading() {
    let (_dir, store) = new_store();
    let binary = claude_binary("2.1.400");
    let fetch = claude_fetch("2.1.400", &binary, &binary);
    let compat = TestCompat::tested("2.1.400");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let plan = store.install_plan(Cli::Claude, None, &ctx, None).await.unwrap();
    assert_eq!(plan.route, InstallPlanRoute::ManagedDownload);
    assert_eq!(plan.version, "2.1.400");
    assert_eq!(plan.source, format!("{CLAUDE_BASE}/2.1.400/linux-x64/claude"));
    assert_eq!(plan.size_bytes, Some(binary.len() as u64));
    assert_eq!(
        plan.directory,
        store
            .cli_dir(Cli::Claude)
            .join("2.1.400")
            .to_string_lossy()
    );
    assert!(plan.prerequisites.is_empty());
    assert_eq!(
        fetch.requests(),
        vec![format!("{CLAUDE_BASE}/2.1.400/manifest.json")]
    );
    assert!(store.active(Cli::Claude).is_none());
}

#[tokio::test]
async fn pi_on_musl_plans_the_npm_route_and_needs_node() {
    let (_dir, store) = new_store();
    let sums = format!(
        "{}  pi-coding-agent-install-package.json\n{}  pi-coding-agent-install-package-lock.json\n",
        "1".repeat(64),
        "2".repeat(64)
    );
    let fetch =
        FakeFetch::new().with(format!("{PI_RELEASES}/download/v1.11.0/SHA256SUMS"), sums);
    let compat = TestCompat::tested("1.11.0");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64_musl(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let plan = store.install_plan(Cli::Pi, None, &ctx, None).await.unwrap();
    assert_eq!(plan.route, InstallPlanRoute::Npm);
    assert_eq!(plan.source, "@earendil-works/pi-coding-agent@1.11.0");
    // `npm install -g` isn't the same thing (it replaces the user's own Pi
    // and skips the lockfile): no command is offered.
    assert_eq!(plan.command, None);
    assert_eq!(
        plan.prerequisites,
        vec![InstallPrerequisite {
            name: "Node.js 22.19.0 or newer".to_owned(),
            met: false,
            fix: Some(ReadinessFix::InstallRuntime),
        }]
    );
    let plan = store
        .install_plan(Cli::Pi, None, &ctx, Some("v22.19.0"))
        .await
        .unwrap();
    assert!(plan.prerequisites[0].met);
    assert_eq!(plan.prerequisites[0].fix, None);
    let plan = store
        .install_plan(Cli::Pi, None, &ctx, Some("v20.11.1"))
        .await
        .unwrap();
    assert!(!plan.prerequisites[0].met);
}

/// An old claude-agent-acp install under `prefix`, carrying `binary` as
/// the SDK's Claude `version`.
#[cfg(unix)]
fn adapter_install(prefix: &Path, version: &str, binary: &str) -> PathBuf {
    let adapter = prefix
        .join("lib")
        .join("node_modules")
        .join("@agentclientprotocol")
        .join("claude-agent-acp");
    write_package(
        &adapter,
        json!({"name": "@agentclientprotocol/claude-agent-acp", "version": "0.117.1"}),
    );
    let modules = adapter.join("node_modules").join("@anthropic-ai");
    write_package(
        &modules.join("claude-agent-sdk"),
        json!({
            "name": "@anthropic-ai/claude-agent-sdk",
            "version": "0.3.400",
            "claudeCodeVersion": version,
        }),
    );
    let platform_package = modules.join("claude-agent-sdk-linux-x64");
    write_package(
        &platform_package,
        json!({"name": "@anthropic-ai/claude-agent-sdk-linux-x64", "version": "0.3.400"}),
    );
    let path = platform_package.join("claude");
    crate::process::write_test_script(&path, binary);
    path
}

#[cfg(unix)]
#[tokio::test]
async fn an_old_adapter_s_claude_is_adopted_when_its_checksum_matches() {
    let (dir, store) = new_store();
    let binary = claude_binary("2.1.400");
    let path = adapter_install(&dir.path().join("npm"), "2.1.400", &binary);
    let found = claude_adapter_binaries(&[dir.path().join("npm")], linux_x64());
    assert_eq!(
        found,
        vec![AdapterBinary {
            path,
            version: "2.1.400".to_owned(),
        }]
    );
    // Only the manifest is fetched; the build is never downloaded.
    let fetch = FakeFetch::new().with(
        format!("{CLAUDE_BASE}/2.1.400/manifest.json"),
        claude_manifest("2.1.400", binary.as_bytes(), OLD_RELEASE),
    );
    let compat = TestCompat::tested("2.1.400");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let installed = store.adopt_claude(&found[0], &ctx).await.unwrap();
    assert_eq!(installed.version, "2.1.400");
    assert_eq!(store.active(Cli::Claude).unwrap().version, "2.1.400");
    assert_eq!(fetch.requests().len(), 1);
    assert!(leftovers(&store, Cli::Claude).is_empty());
}

#[test]
fn an_old_adapter_is_found_where_npm_put_it() {
    let dir = tempfile::tempdir().unwrap();
    let (unix, windows) = (dir.path().join("unix"), dir.path().join("windows"));
    let prefixes = [unix.clone(), windows.clone()];
    let none = |cli| assert!(!has_old_adapter(cli, &prefixes), "{cli}");
    Cli::ALL.into_iter().for_each(none);

    let scope = "@agentclientprotocol";
    write_package(
        &unix.join("lib").join("node_modules").join(scope).join("codex-acp"),
        json!({"name": "@agentclientprotocol/codex-acp", "version": "2.18.0"}),
    );
    write_package(
        &windows.join("node_modules").join(scope).join("claude-agent-acp"),
        json!({"name": "@agentclientprotocol/claude-agent-acp", "version": "0.119.2"}),
    );
    assert!(has_old_adapter(Cli::Codex, &prefixes));
    assert!(has_old_adapter(Cli::Claude, &prefixes));
    assert!(!has_old_adapter(Cli::Codex, &[windows]));
    none(Cli::Pi);
    write_package(
        &unix.join("lib").join("node_modules").join("pi-acp"),
        json!({"name": "pi-acp", "version": "0.0.36"}),
    );
    assert!(has_old_adapter(Cli::Pi, &prefixes));
}

#[cfg(unix)]
#[tokio::test]
async fn an_adapter_binary_that_differs_from_the_release_is_not_adopted() {
    let (dir, store) = new_store();
    let carried = claude_binary("2.1.400");
    let published = claude_binary("2.1.500");
    adapter_install(&dir.path().join("npm"), "2.1.400", &carried);
    let found = claude_adapter_binaries(&[dir.path().join("npm")], linux_x64());
    let fetch = FakeFetch::new().with(
        format!("{CLAUDE_BASE}/2.1.400/manifest.json"),
        claude_manifest("2.1.400", published.as_bytes(), OLD_RELEASE),
    );
    let compat = TestCompat::tested("2.1.400");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let err = store.adopt_claude(&found[0], &ctx).await.unwrap_err();
    assert!(matches!(err, StoreError::Checksum { .. }), "{err}");
    assert!(store.installed_versions(Cli::Claude).is_empty());
    assert!(store.active(Cli::Claude).is_none());
    assert!(leftovers(&store, Cli::Claude).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn an_opencode_downloaded_earlier_becomes_codeg_s_copy_without_the_network() {
    let (dir, store) = new_store();
    let cli = Cli::OpenCode;
    let path = dir.path().join("cache").join("opencode");
    script(&path, &version_line(cli, "2.6.7"));
    let binary = AdapterBinary {
        path: path.clone(),
        version: "2.6.7".to_owned(),
    };
    let fetch = FakeFetch::new();
    let compat = TestCompat::tested("2.6.8");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let installed = store.adopt_opencode(&binary, 0, &ctx).await.unwrap();
    assert_eq!(installed.version, "2.6.7");
    assert_eq!(store.active(cli).unwrap().version, "2.6.7");
    let receipt = store.receipt(cli, "2.6.7").unwrap();
    assert_eq!(receipt.source, path.to_string_lossy());
    assert_eq!(receipt.sha256, receipt.entry_sha256);
    // The file it came from stays: something else may be running it.
    assert!(path.is_file());
    assert!(fetch.requests().is_empty());
    assert!(leftovers(&store, cli).is_empty());

    // Removed again while its folder was in use: the folder is used again.
    store.set_in_use(cli, &["2.6.7".to_owned()]);
    store.uninstall(cli).unwrap();
    assert!(store.active(cli).is_none());
    let late = store.adopt_opencode(&binary, 0, &ctx).await.unwrap_err();
    assert!(matches!(late, StoreError::Superseded { .. }), "{late}");
    assert!(store.active(cli).is_none(), "a takeover from before the removal");
    let since = store.removals(cli);
    let installed = store.adopt_opencode(&binary, since, &ctx).await.unwrap();
    assert!(installed.already_present);
    assert_eq!(store.active(cli).unwrap().version, "2.6.7");
}

/// Going back to an older version isn't undone, neither by the version left
/// nor by the releases after it, until the user moves on.
#[cfg(unix)]
#[tokio::test]
async fn auto_upgrade_leaves_a_version_the_user_went_back_to() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    for version in ["2.1.300", "2.1.350", "2.1.400", "2.1.402"] {
        fake_install(&store, cli, version);
    }
    store.activate(cli, "2.1.400").unwrap();
    let compat = TestCompat::tested("2.1.350");
    let progress = no_progress();
    let binary = claude_binary("2.1.400");
    let fetch = claude_fetch("2.1.400", &binary, &binary)
        .with(format!("{CLAUDE_BASE}/latest"), "2.1.400\n");
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };

    store.install(cli, Some("2.1.300"), &ctx).await.unwrap();
    assert_eq!(store.active(cli).unwrap().version, "2.1.300");
    assert!(matches!(
        store.auto_upgrade(cli, &ctx, ClaudeChannel::Latest).await,
        Ok(UpgradeDecision::HeldBack { version, .. }) if version == "2.1.400"
    ));

    let next = |version: &str| {
        let binary = claude_binary(version);
        claude_fetch(version, &binary, &binary)
            .with(format!("{CLAUDE_BASE}/latest"), format!("{version}\n"))
    };
    let later = next("2.1.402");
    let decide = || store.check_auto_upgrade(cli, &later, &compat, ClaudeChannel::Latest);
    let stays = UpgradeDecision::HeldBack {
        version: "2.1.402".to_owned(),
        reason: HeldBackReason::AskedFor,
    };
    let taken = |from: &str| UpgradeDecision::Upgrade {
        from: from.to_owned(),
        to: "2.1.402".to_owned(),
    };
    assert_eq!(decide().await.unwrap(), stays);

    // The recommended version, by its number or not.
    for recommended in [None, Some("2.1.350")] {
        store.install(cli, Some("2.1.300"), &ctx).await.unwrap();
        assert_eq!(decide().await.unwrap(), stays);
        store.install(cli, recommended, &ctx).await.unwrap();
        assert_eq!(decide().await.unwrap(), taken("2.1.350"), "{recommended:?}");
    }

    // The newest one: the release after it is taken.
    store.install(cli, Some("2.1.402"), &ctx).await.unwrap();
    assert_eq!(store.active(cli).unwrap().version, "2.1.402");
    let after = store
        .check_auto_upgrade(cli, &next("2.1.404"), &compat, ClaudeChannel::Latest)
        .await
        .unwrap();
    assert!(matches!(after, UpgradeDecision::Upgrade { .. }), "{after:?}");
}

/// The vendors release faster than versions are tested: the newest release is
/// often one auto-upgrade doesn't take.
#[cfg(unix)]
#[tokio::test]
async fn while_the_newest_release_is_held_back_the_tested_one_is_taken() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.300");
    store.activate(cli, "2.1.300").unwrap();
    let fetch = FakeFetch::new()
        .with(format!("{CLAUDE_BASE}/latest"), "2.2.0\n")
        .with(
            format!("{CLAUDE_BASE}/2.2.0/manifest.json"),
            claude_manifest("2.2.0", b"build", OLD_RELEASE),
        );
    let held_back = UpgradeDecision::HeldBack {
        version: "2.2.0".to_owned(),
        reason: HeldBackReason::OutsideRange,
    };
    let two_days_ago = Utc::now() - chrono::Duration::hours(48);
    for seen in ["2.1.290", "2.1.350", "2.1.351"] {
        store.first_seen(cli, seen, two_days_ago).unwrap();
    }
    for (tested, taken) in [
        ("2.1.350", true),
        // Older than the copy in place, marked broken, seen just now.
        ("2.1.290", false),
        ("2.1.351", false),
        ("2.1.352", false),
    ] {
        let compat = TestCompat {
            broken: vec![(cli, "2.1.351".to_owned())],
            ..TestCompat::tested(tested)
        };
        let decision = store
            .check_auto_upgrade(cli, &fetch, &compat, ClaudeChannel::Latest)
            .await
            .unwrap();
        let expected = if taken {
            UpgradeDecision::Upgrade {
                from: "2.1.300".to_owned(),
                to: tested.to_owned(),
            }
        } else {
            held_back.clone()
        };
        assert_eq!(decision, expected, "{tested}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn auto_upgrade_moves_to_a_released_version_and_remembers_a_failed_one() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.300");
    store.activate(cli, "2.1.300").unwrap();
    let compat = TestCompat::default();
    let progress = no_progress();

    // Released today: still waiting.
    let fresh = FakeFetch::new()
        .with(format!("{CLAUDE_BASE}/latest"), "2.1.400\n")
        .with(
            format!("{CLAUDE_BASE}/2.1.400/manifest.json"),
            claude_manifest(
                "2.1.400",
                claude_binary("2.1.400").as_bytes(),
                &Utc::now().to_rfc3339(),
            ),
        );
    let decision = store
        .check_auto_upgrade(cli, &fresh, &compat, ClaudeChannel::Latest)
        .await
        .unwrap();
    assert!(
        matches!(&decision, UpgradeDecision::Soaking { version, .. } if version == "2.1.400"),
        "{decision:?}"
    );

    // Out for long enough, but the build says another version: the install
    // fails, nothing switches, and the version is held back from then on.
    let wrong = claude_binary("2.1.401");
    let broken_build = claude_fetch("2.1.400", &wrong, &wrong)
        .with(format!("{CLAUDE_BASE}/latest"), "2.1.400\n");
    let ctx = InstallContext {
        fetch: &broken_build,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    assert!(store
        .auto_upgrade(cli, &ctx, ClaudeChannel::Latest)
        .await
        .is_err());
    assert_eq!(store.active(cli).unwrap().version, "2.1.300");
    assert_eq!(store.failed_versions(cli), vec!["2.1.400"]);
    assert_eq!(
        store
            .check_auto_upgrade(cli, &broken_build, &compat, ClaudeChannel::Latest)
            .await
            .unwrap(),
        UpgradeDecision::HeldBack {
            version: "2.1.400".to_owned(),
            reason: HeldBackReason::FailedBefore,
        }
    );

    // The next release installs and becomes active.
    let binary = claude_binary("2.1.402");
    let good = claude_fetch("2.1.402", &binary, &binary)
        .with(format!("{CLAUDE_BASE}/latest"), "2.1.402\n");
    let ctx = InstallContext {
        fetch: &good,
        ..ctx
    };
    assert_eq!(
        store
            .auto_upgrade(cli, &ctx, ClaudeChannel::Latest)
            .await
            .unwrap(),
        UpgradeDecision::Upgrade {
            from: "2.1.300".to_owned(),
            to: "2.1.402".to_owned(),
        }
    );
    assert_eq!(
        store.active(cli).unwrap(),
        ActivePointer {
            version: "2.1.402".to_owned(),
            previous: Some("2.1.300".to_owned()),
        }
    );
}

/// An auto-upgrade from 2.1.300 to 2.1.400 over `fetch` that fails: why, and
/// the versions held back from then on.
async fn failed_upgrade(fetch: FakeFetch) -> (StoreError, Vec<String>) {
    failed_checked_upgrade(fetch, None).await
}

/// The same with the release's signature checked by `signature`.
async fn failed_checked_upgrade(
    fetch: FakeFetch,
    signature: Option<&dyn SignatureVerifier>,
) -> (StoreError, Vec<String>) {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.300");
    store.activate(cli, "2.1.300").unwrap();
    let fetch = fetch.with(format!("{CLAUDE_BASE}/latest"), "2.1.400\n");
    let compat = TestCompat::default();
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let err = store
        .auto_upgrade(cli, &ctx, ClaudeChannel::Latest)
        .await
        .unwrap_err();
    assert_eq!(store.active(cli).unwrap().version, "2.1.300");
    (err, store.failed_versions(cli))
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_validation_timeout_does_not_blame_the_release() {
    let slow = "#!/bin/sh\nexec sleep 600\n";
    let (err, held_back) = failed_upgrade(claude_fetch("2.1.400", slow, slow)).await;
    let said = err.to_string();
    assert!(said.contains("did not answer within 60 s"), "{said}");
    assert!(held_back.is_empty());
}

#[tokio::test]
async fn a_portal_page_does_not_blame_the_release() {
    // In place of the build; the release data came through before.
    let page = "<html>Sign in to use the hotel's Wi-Fi</html>";
    let binary = claude_binary("2.1.400");
    let (err, held_back) = failed_upgrade(claude_fetch("2.1.400", &binary, page)).await;
    assert!(matches!(err, StoreError::Size { .. }), "{err}");
    assert!(held_back.is_empty());

    // In place of the release data too.
    let manifest = format!("{CLAUDE_BASE}/2.1.400/manifest.json");
    let (_dir, store) = new_store();
    let fetch = FakeFetch::new().with(manifest, page);
    let compat = TestCompat::tested("2.1.400");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let err = store.install(Cli::Claude, None, &ctx).await.unwrap_err();
    assert!(matches!(err, StoreError::Vendor { .. }), "{err}");
    assert!(!blames_the_release(&err));
}

/// The release files of 2.1.358 as the vendor publishes them, up to where
/// the download begins.
#[tokio::test]
async fn the_vendor_s_own_release_passes_the_signature_check() {
    let (_dir, store) = new_store();
    let release = format!("{CLAUDE_BASE}/2.1.358");
    let fetch = FakeFetch::new()
        .with(format!("{release}/manifest.json"), MANIFEST)
        .with(format!("{release}/manifest.json.sig"), SIGNATURE);
    let compat = TestCompat::tested("2.1.358");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: Some(&ReleaseKey::CLAUDE),
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let plan = store
        .install_plan(Cli::Claude, None, &ctx, None)
        .await
        .unwrap();
    assert_eq!(plan.source, format!("{release}/linux-x64/claude"));
    assert!(fetch
        .requests()
        .contains(&format!("{release}/manifest.json.sig")));
}

/// Nothing is installed without the vendor's signature, but only one that
/// doesn't fit the release counts against it.
#[tokio::test]
async fn only_a_signature_that_does_not_fit_blames_the_release() {
    let signature = format!("{CLAUDE_BASE}/2.1.400/manifest.json.sig");
    let binary = claude_binary("2.1.400");
    let release = || claude_fetch("2.1.400", &binary, &binary);
    let page = "<html>Sign in to use the hotel's Wi-Fi</html>";
    let cases = [
        // None published yet.
        (release(), "HTTP 404); try again later"),
        (release().with(&signature, page), "signature); try again later"),
        // The vendor has a new key.
        (
            release().with(&signature, OTHER_SIGNATURE),
            "32B387B6F021AEB8874228583DEF826A7DE35856); update Codeg",
        ),
    ];
    for (fetch, advice) in cases {
        let (err, held_back) = failed_checked_upgrade(fetch, Some(&ReleaseKey::CLAUDE)).await;
        let said = err.to_string();
        assert!(
            said.starts_with("claude 2.1.400 was not installed and nothing was changed"),
            "{said}"
        );
        assert!(said.contains(advice), "{said}");
        assert!(held_back.is_empty(), "{said}");
    }

    // The vendor's own, but made for another release.
    let fetch = release().with(&signature, SIGNATURE);
    let (err, held_back) = failed_checked_upgrade(fetch, Some(&ReleaseKey::CLAUDE)).await;
    assert!(
        matches!(
            err,
            StoreError::Signature {
                reason: SignatureError::Mismatch,
                ..
            }
        ),
        "{err}"
    );
    assert_eq!(held_back, vec!["2.1.400"]);
}

/// A page in place of the manifest alone doesn't fit the vendor's signature
/// either: it is told apart before.
#[tokio::test]
async fn a_portal_page_for_a_signed_manifest_does_not_blame_the_release() {
    let (_dir, store) = new_store();
    let release = format!("{CLAUDE_BASE}/2.1.358");
    let fetch = FakeFetch::new()
        .with(format!("{release}/manifest.json"), "<html></html>")
        .with(format!("{release}/manifest.json.sig"), SIGNATURE);
    let compat = TestCompat::tested("2.1.358");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: Some(&ReleaseKey::CLAUDE),
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let err = store.install(Cli::Claude, None, &ctx).await.unwrap_err();
    assert!(matches!(err, StoreError::Vendor { .. }), "{err}");
    assert!(!blames_the_release(&err));
}

#[test]
fn a_full_disk_while_unpacking_does_not_blame_the_release() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("pi.tar.gz");
    std::fs::write(&archive, tar_gz(&[("pi/pi", b"build", 0o755)])).unwrap();
    // Stands in for a full disk: the package is sound, writing it out fails.
    let dest = dir.path().join("unpacked");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("pi"), "in the way").unwrap();
    let err = unpack_blocking(ArtifactKind::TarGz, &archive, &dest).unwrap_err();
    assert!(matches!(err, StoreError::Io { .. }), "{err}");
    assert!(!blames_the_release(&err));
}

#[test]
fn a_damaged_package_blames_the_release() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("pi.tar.gz");
    // Hashes barely compress, so half the package ends inside the file.
    let body: String = (0..4096_u32)
        .map(|n| sha256_bytes(&n.to_le_bytes()))
        .collect();
    let mut package = tar_gz(&[("pi/pi", body.as_bytes(), 0o755)]);
    package.truncate(package.len() / 2);
    std::fs::write(&archive, package).unwrap();
    let dest = dir.path().join("unpacked");
    let err = unpack_blocking(ArtifactKind::TarGz, &archive, &dest).unwrap_err();
    assert!(matches!(err, StoreError::Unpack(_)), "{err}");
    assert!(blames_the_release(&err));
}

#[cfg(unix)]
#[tokio::test]
async fn a_wrong_version_blames_the_release() {
    let wrong = claude_binary("2.1.401");
    let (err, held_back) = failed_upgrade(claude_fetch("2.1.400", &wrong, &wrong)).await;
    assert!(matches!(err, StoreError::Validate { ran: true, .. }), "{err}");
    assert_eq!(held_back, vec!["2.1.400"]);

    // So does a build that gives up by itself: it would every time.
    let refuses = "#!/bin/sh\necho 'this system is too old' >&2\nexit 1\n";
    let (err, held_back) = failed_upgrade(claude_fetch("2.1.400", refuses, refuses)).await;
    assert!(err.to_string().contains("this system is too old"), "{err}");
    assert_eq!(held_back, vec!["2.1.400"]);
}

#[cfg(unix)]
#[tokio::test]
async fn an_archive_link_out_of_the_package_is_refused_and_nothing_outside_changes() {
    use std::os::unix::fs::PermissionsExt;

    let (dir, store) = new_store();
    let cli = Cli::Pi;
    let victim = dir.path().join("outside").join("victim");
    std::fs::create_dir_all(victim.parent().unwrap()).unwrap();
    std::fs::write(&victim, "keep me").unwrap();
    std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o644)).unwrap();
    let absolute = victim.to_string_lossy().into_owned();
    let real_pi = script_body(&version_line(cli, "1.11.0"));
    let cases: Vec<(Vec<u8>, &str)> = vec![
        // `pi/pi`, the entry, links to a file outside the store.
        (
            tar_gz_with_links(&[], &[("pi/pi", absolute.as_str())]),
            "links outside",
        ),
        (
            tar_gz_with_links(&[], &[("pi/pi", "../../../../../outside/victim")]),
            "links outside",
        ),
        // Each link looks inside on its own; followed, they climb out to
        // the victim.
        (
            tar_gz_with_links(
                &[],
                &[
                    ("pi/u", ".."),
                    ("pi/v", "u/.."),
                    ("pi/w", "v/.."),
                    ("pi/x", "w/.."),
                    ("pi/y", "x/.."),
                    ("pi/pi", "y/outside/victim"),
                ],
            ),
            "links outside",
        ),
        // Inside, but the entry itself must not be a link.
        (
            tar_gz_with_links(
                &[("pi/pi-real", real_pi.as_bytes(), 0o755)],
                &[("pi/pi", "pi-real")],
            ),
            "is a link",
        ),
    ];
    for (package, expected) in cases {
        let sums = format!("{}  pi-linux-x64.tar.gz\n", sha256_bytes(&package));
        let fetch = FakeFetch::new()
            .with(format!("{PI_RELEASES}/download/v1.11.0/SHA256SUMS"), sums)
            .with(
                format!("{PI_RELEASES}/download/v1.11.0/pi-linux-x64.tar.gz"),
                package,
            );
        let compat = TestCompat::tested("1.11.0");
        let progress = no_progress();
        let ctx = InstallContext {
            fetch: &fetch,
            compat: &compat,
            platform: linux_x64(),
            signature: None,
            progress: &progress,
            cancel: CancellationToken::new(),
        };
        let err = store.install(cli, None, &ctx).await.unwrap_err();
        assert!(
            matches!(&err, StoreError::Unpack(reason) if reason.contains(expected)),
            "{expected}: {err}"
        );
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me");
        let mode = std::fs::metadata(&victim).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o644);
        assert!(store.installed_versions(cli).is_empty());
        assert!(store.active(cli).is_none());
        assert!(leftovers(&store, cli).is_empty());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_installed_copy_that_changed_is_installed_again() {
    use std::os::unix::fs::PermissionsExt;

    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    let binary = claude_binary("2.1.400");
    let fetch = claude_fetch("2.1.400", &binary, &binary);
    let compat = TestCompat::tested("2.1.400");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let installed = store.install(cli, None, &ctx).await.unwrap();
    let program = installed.executable;

    // Changed in place (same size, other bytes).
    std::fs::write(&program, claude_binary("2.1.401")).unwrap();
    let downloads = fetch.requests().len();
    let again = store.install(cli, None, &ctx).await.unwrap();
    assert!(!again.already_present);
    assert_eq!(std::fs::read_to_string(&program).unwrap(), binary);
    assert!(fetch.requests().len() > downloads);

    // No longer executable.
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o644)).unwrap();
    let again = store.install(cli, None, &ctx).await.unwrap();
    assert!(!again.already_present);
    let mode = std::fs::metadata(&program).unwrap().permissions().mode();
    assert_ne!(mode & 0o111, 0);

    // Intact: used as it is, nothing fetched.
    let requests = fetch.requests().len();
    let again = store.install(cli, None, &ctx).await.unwrap();
    assert!(again.already_present);
    assert_eq!(fetch.requests().len(), requests);
    assert_eq!(store.active(cli).unwrap().version, "2.1.400");
    assert!(leftovers(&store, cli).is_empty());
    assert_eq!(store.last_install_log(cli), None);
}

/// Auto-upgrade from 2.1.300 to 2.1.400 (out long enough), with `meanwhile`
/// run while the build downloads.
#[cfg(unix)]
async fn upgrade_with(
    store: &RuntimeStore,
    meanwhile: &(dyn Fn() + Send + Sync),
) -> UpgradeDecision {
    let cli = Cli::Claude;
    let binary = claude_binary("2.1.400");
    let fetch = claude_fetch("2.1.400", &binary, &binary)
        .with(format!("{CLAUDE_BASE}/latest"), "2.1.400\n");
    let compat = TestCompat::default();
    let once = Once::new();
    let progress = |phase: InstallPhase| {
        if matches!(phase, InstallPhase::Downloading { .. }) {
            once.call_once(meanwhile);
        }
    };
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    store
        .auto_upgrade(cli, &ctx, ClaudeChannel::Latest)
        .await
        .unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn an_upgrade_doesn_t_undo_an_activation_made_while_it_downloaded() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.300");
    fake_install(&store, cli, "2.1.500");
    store.activate(cli, "2.1.300").unwrap();
    // Another upgrade (or the user) moves to a newer version meanwhile.
    let decision = upgrade_with(&store, &|| {
        store.activate(cli, "2.1.500").unwrap();
    })
    .await;
    assert_eq!(
        decision,
        UpgradeDecision::HeldBack {
            version: "2.1.400".to_owned(),
            reason: HeldBackReason::ActiveChanged,
        }
    );
    assert_eq!(store.active(cli).unwrap().version, "2.1.500");
    assert!(store.receipt(cli, "2.1.400").is_none());
    // Not a failure of 2.1.400: it stays eligible.
    assert!(store.failed_versions(cli).is_empty());
    assert!(leftovers(&store, cli).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn an_upgrade_doesn_t_undo_a_rollback_made_while_it_downloaded() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.300");
    store.activate(cli, "2.1.300").unwrap();
    // A concurrent upgrade to the same version lands, fails its first start
    // and is rolled back, all before this one finishes.
    let decision = upgrade_with(&store, &|| {
        fake_install(&store, cli, "2.1.400");
        store.activate(cli, "2.1.400").unwrap();
        assert!(matches!(
            store.report_start_failure(cli, "2.1.400").unwrap(),
            StartFailure::RolledBack { .. }
        ));
    })
    .await;
    assert_eq!(
        decision,
        UpgradeDecision::HeldBack {
            version: "2.1.400".to_owned(),
            reason: HeldBackReason::FailedBefore,
        }
    );
    assert_eq!(store.active(cli).unwrap().version, "2.1.300");
    assert!(store.last_rollback(cli).is_some());
    // The download wasn't committed over the failed copy.
    assert_eq!(store.receipt(cli, "2.1.400").unwrap().source, "fixture");
    assert!(leftovers(&store, cli).is_empty());
}

#[tokio::test]
async fn versions_below_the_floor_are_refused_before_any_download() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    let fetch = FakeFetch::new();
    let compat = TestCompat::tested("2.1.100");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let below = |err: &StoreError| {
        matches!(err, StoreError::BelowFloor { floor, .. } if floor == "2.1.280")
    };
    let err = store.install(cli, None, &ctx).await.unwrap_err();
    assert!(below(&err), "{err}");
    let err = store.install(cli, Some("2.1.200"), &ctx).await.unwrap_err();
    assert!(below(&err), "{err}");
    let err = store
        .install_plan(cli, Some("2.1.200"), &ctx, None)
        .await
        .unwrap_err();
    assert!(below(&err), "{err}");
    let old_adapter = AdapterBinary {
        path: PathBuf::from("/nowhere/claude"),
        version: "2.1.100".to_owned(),
    };
    let err = store.adopt_claude(&old_adapter, &ctx).await.unwrap_err();
    assert!(below(&err), "{err}");
    assert!(fetch.requests().is_empty());
    assert!(store.installed_versions(cli).is_empty());
}

#[tokio::test]
async fn the_newest_release_is_offered_when_an_install_would_take_it() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    let newest = |version: &str| {
        FakeFetch::new()
            .with(format!("{CLAUDE_BASE}/latest"), format!("{version}\n"))
            .with(
                format!("{CLAUDE_BASE}/{version}/manifest.json"),
                claude_manifest(version, b"build", &Utc::now().to_rfc3339()),
            )
    };
    let compat = TestCompat {
        broken: vec![(cli, "2.1.402".to_owned())],
        ..TestCompat::default()
    };
    // Just out, or outside auto-upgrade's range: the user may still take it.
    // Broken or a pre-release: not offered.
    for (version, offered) in [
        ("2.1.400", true),
        ("2.2.0", true),
        ("2.1.402", false),
        ("2.1.403-beta.1", false),
    ] {
        let latest = store
            .latest_installable(cli, &newest(version), &compat, ClaudeChannel::Latest)
            .await
            .unwrap();
        assert_eq!(latest.as_deref(), offered.then_some(version), "{version}");
    }
    assert!(store
        .latest_installable(cli, &FakeFetch::new(), &compat, ClaudeChannel::Latest)
        .await
        .is_err());
}

#[tokio::test]
async fn an_update_for_the_user_s_own_copy_follows_the_upgrade_policy() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    let released = |version: &str, date: &str| {
        FakeFetch::new()
            .with(format!("{CLAUDE_BASE}/latest"), format!("{version}\n"))
            .with(
                format!("{CLAUDE_BASE}/{version}/manifest.json"),
                claude_manifest(version, b"build", date),
            )
    };
    let compat = TestCompat::default();
    let channel = ClaudeChannel::Latest;
    let out = released("2.1.400", OLD_RELEASE);
    assert_eq!(
        store
            .available_update(cli, "2.1.300", &out, &compat, channel)
            .await
            .unwrap()
            .as_deref(),
        Some("2.1.400")
    );
    // Up to date.
    assert_eq!(
        store
            .available_update(cli, "2.1.400", &out, &compat, channel)
            .await
            .unwrap(),
        None
    );
    // Out for less than 24 h.
    let fresh = released("2.1.410", &Utc::now().to_rfc3339());
    assert_eq!(
        store
            .available_update(cli, "2.1.300", &fresh, &compat, channel)
            .await
            .unwrap(),
        None
    );
    // Marked broken.
    let broken = TestCompat {
        broken: vec![(cli, "2.1.400".to_owned())],
        ..TestCompat::default()
    };
    assert_eq!(
        store
            .available_update(cli, "2.1.300", &out, &broken, channel)
            .await
            .unwrap(),
        None
    );
    // Outside the range (Claude 2.1.x).
    let next_minor = released("2.2.0", OLD_RELEASE);
    assert_eq!(
        store
            .available_update(cli, "2.1.300", &next_minor, &compat, channel)
            .await
            .unwrap(),
        None
    );
    // No managed copy was needed, none was made.
    assert!(store.active(cli).is_none());
    assert!(store.installed_versions(cli).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn a_cached_copy_that_vanishes_while_it_is_checked_is_installed_normally() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.300");
    store.activate(cli, "2.1.300").unwrap();
    // Installed before but not active: the upgrade would reuse it.
    fake_install(&store, cli, "2.1.400");
    let binary = claude_binary("2.1.400");
    let fetch = claude_fetch("2.1.400", &binary, &binary)
        .with(format!("{CLAUDE_BASE}/latest"), "2.1.400\n");
    let compat = TestCompat::default();
    let once = Once::new();
    // Hashed, but GC removes it before it is activated.
    let progress = |phase: InstallPhase| {
        if phase == InstallPhase::Activating {
            once.call_once(|| {
                store.gc(cli, &[]).unwrap();
                let later = Utc::now() + chrono::TimeDelta::days(8);
                let report = store.gc_at(cli, &[], later).unwrap();
                assert_eq!(report.removed, vec!["2.1.400"]);
            });
        }
    };
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let decision = store
        .auto_upgrade(cli, &ctx, ClaudeChannel::Latest)
        .await
        .unwrap();
    assert_eq!(
        decision,
        UpgradeDecision::Upgrade {
            from: "2.1.300".to_owned(),
            to: "2.1.400".to_owned(),
        }
    );
    // Installed the normal way, from the release.
    assert_eq!(store.active(cli).unwrap().version, "2.1.400");
    assert_eq!(
        store.receipt(cli, "2.1.400").unwrap().source,
        format!("{CLAUDE_BASE}/2.1.400/linux-x64/claude")
    );
    assert!(store.failed_versions(cli).is_empty());
    assert!(leftovers(&store, cli).is_empty());
}

#[tokio::test]
async fn a_damaged_copy_in_use_is_reported_before_any_download() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    let program = fake_install(&store, cli, "2.1.400");
    store.activate(cli, "2.1.400").unwrap();
    std::fs::write(&program, "changed").unwrap();
    store.set_in_use(cli, &["2.1.400".to_owned()]);
    let fetch = FakeFetch::new();
    let compat = TestCompat::tested("2.1.400");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let err = store.install(cli, None, &ctx).await.unwrap_err();
    assert!(matches!(err, StoreError::InUse { .. }), "{err}");
    assert!(fetch.requests().is_empty());
    assert_eq!(std::fs::read_to_string(&program).unwrap(), "changed");
}

/// A download that never gets past its first bytes.
struct Endless {
    documents: FakeFetch,
    started: Notify,
}

#[async_trait]
impl Fetch for Endless {
    async fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, FetchError> {
        self.documents.get(url, limit).await
    }

    async fn download(
        &self,
        _url: &str,
        dest: &Path,
        _size: Option<u64>,
        progress: &(dyn Fn(Transfer) + Send + Sync),
    ) -> Result<Downloaded, FetchError> {
        std::fs::write(dest, b"half").unwrap();
        progress(Transfer {
            done: 4,
            total: None,
            retrying: false,
        });
        self.started.notify_one();
        std::future::pending().await
    }
}

#[tokio::test]
async fn cancel_cleans_staging() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.300");
    store.activate(cli, "2.1.300").unwrap();
    let binary = claude_binary("2.1.400");
    let fetch = Endless {
        documents: claude_fetch("2.1.400", &binary, &binary),
        started: Notify::new(),
    };
    let compat = TestCompat::tested("2.1.400");
    let progress = no_progress();
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let (result, ()) = tokio::join!(store.install(cli, None, &ctx), async {
        fetch.started.notified().await;
        assert_eq!(leftovers(&store, cli).len(), 1);
        ctx.cancel.cancel();
    });
    assert!(matches!(result, Err(StoreError::Cancelled)));
    assert!(leftovers(&store, cli).is_empty());
    // Nothing failed: no log to copy, and the version isn't to blame.
    assert_eq!(store.last_install_log(cli), None);
    assert!(store.failed_versions(cli).is_empty());
    assert_eq!(store.active(cli).unwrap().version, "2.1.300");
}

/// No network at all.
#[derive(Default)]
struct Offline {
    tries: AtomicUsize,
}

#[async_trait]
impl Fetch for Offline {
    async fn get(&self, url: &str, _limit: u64) -> Result<Vec<u8>, FetchError> {
        self.tries.fetch_add(1, Ordering::SeqCst);
        Err(FetchError::Network {
            url: url.to_owned(),
            message: "dns error".to_owned(),
        })
    }

    async fn download(
        &self,
        _url: &str,
        _dest: &Path,
        _size: Option<u64>,
        _progress: &(dyn Fn(Transfer) + Send + Sync),
    ) -> Result<Downloaded, FetchError> {
        unreachable!("the release data was never read")
    }

    fn retry_waits(&self) -> &[Duration] {
        &[Duration::ZERO; 3]
    }
}

#[tokio::test]
async fn offline_is_tried_again_and_says_so() {
    let (_dir, store) = new_store();
    let cli = Cli::Claude;
    let fetch = Offline::default();
    let compat = TestCompat::tested("2.1.400");
    let phases = Mutex::new(Vec::new());
    let progress = |phase: InstallPhase| phases.lock().unwrap().push(phase);
    let ctx = InstallContext {
        fetch: &fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    let err = store.install(cli, None, &ctx).await.unwrap_err();
    assert!(matches!(err, StoreError::Fetch(FetchError::Network { .. })), "{err}");
    assert_eq!(fetch.tries.load(Ordering::SeqCst), 4);
    let retrying = InstallPhase::Retrying {
        done: 0,
        total: None,
    };
    assert_eq!(
        *phases.lock().unwrap(),
        vec![InstallPhase::Resolving, retrying, retrying, retrying]
    );
    assert!(store.last_install_log(cli).unwrap().contains("dns error"));
}
