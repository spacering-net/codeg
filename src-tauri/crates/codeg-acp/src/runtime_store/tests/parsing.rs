//! Pure parsing and policy: version output, Windows shims, install methods
//! and update commands, vendor data, the upgrade decision, the API shapes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{Duration, TimeZone, Utc};
use codeg_protocol::agent::ReadinessFix;
use serde_json::json;

use super::*;
use crate::models::agent::AgentType;
use crate::runtime_store::install::{decide_upgrade, UpgradeFacts};
use crate::runtime_store::shim::{
    cmd_shim_target, codex_js_package_root, is_codex_desktop_app, is_cwd_sensitive,
    normalize_windows,
};
use crate::runtime_store::vendor;

#[test]
fn version_output_is_read_strictly() {
    let cases: &[(Cli, &str, Option<&str>)] = &[
        (Cli::Claude, "2.1.352 (Claude Code)\n", Some("2.1.352")),
        (Cli::Claude, "v2.1.352 (Claude Code)", Some("2.1.352")),
        (Cli::Claude, "2.1.352", Some("2.1.352")),
        (Cli::Codex, "codex-cli 0.179.0\n", Some("0.179.0")),
        (Cli::Codex, "codex 0.179.0", Some("0.179.0")),
        (Cli::Codex, "codex-cli 0.180.0-alpha.2", Some("0.180.0-alpha.2")),
        (Cli::Pi, "1.10.0\n", Some("1.10.0")),
        (Cli::Pi, "pi 1.10.0", Some("1.10.0")),
        (Cli::OpenCode, "opencode v2.6.7\n", Some("2.6.7")),
        (Cli::OpenCode, "1.18.4", Some("1.18.4")),
        // Warnings and banners around the version are ignored.
        (
            Cli::Claude,
            "npm WARN config something\n2.1.352 (Claude Code)\n",
            Some("2.1.352"),
        ),
        // Junk.
        (Cli::Claude, "", None),
        (Cli::Claude, "claude", None),
        (Cli::Claude, "2.1 (Claude Code)", None),
        (Cli::Claude, "2.1.352.1 (Claude Code)", None),
        (Cli::Claude, "02.1.352 (Claude Code)", None),
        (Cli::Claude, "Version: 2.1.352", None),
        (Cli::Claude, "2.1.352 (Claude Code) extra", None),
        (Cli::Pi, "pi version 1.10.0", None),
        // Another CLI's shape.
        (Cli::Codex, "2.1.352 (Claude Code)", None),
        (Cli::Pi, "codex-cli 0.179.0", None),
        (Cli::OpenCode, "pi 1.10.0", None),
        // Two lines that disagree.
        (Cli::Claude, "2.1.352 (Claude Code)\n2.1.353 (Claude Code)", None),
    ];
    for (cli, output, expected) in cases {
        assert_eq!(
            parse_version_output(*cli, output).as_deref(),
            *expected,
            "{cli} {output:?}"
        );
    }
}

#[test]
fn npm_and_pnpm_cmd_shims_name_their_target() {
    let npm = r#"@ECHO off
GOTO start
:find_dp0
SET dp0=%~dp0
EXIT /b
:start
SETLOCAL
CALL :find_dp0

IF EXIST "%dp0%\node.exe" (
  SET "_prog=%dp0%\node.exe"
) ELSE (
  SET "_prog=node"
  SET PATHEXT=%PATHEXT:;.JS;=;%
)

endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & "%_prog%"  "%dp0%\node_modules\@openai\codex\bin\codex.js" %*
"#;
    assert_eq!(
        cmd_shim_target(npm, r"C:\Users\u\AppData\Roaming\npm\codex.cmd").as_deref(),
        Some(r"C:\Users\u\AppData\Roaming\npm\node_modules\@openai\codex\bin\codex.js")
    );

    let native = "@ECHO off\r\n\"%~dp0\\..\\lib\\claude.exe\" %*\r\n";
    assert_eq!(
        cmd_shim_target(native, r"C:\tools\claude\bin\claude.cmd").as_deref(),
        Some(r"C:\tools\claude\lib\claude.exe")
    );
}

#[test]
fn forwarding_scripts_name_their_absolute_target_unless_they_set_variables() {
    let scoop = "@rem forwards\r\n@\"C:\\Users\\u\\scoop\\apps\\codex\\current\\codex.exe\" %*\r\n";
    assert_eq!(
        cmd_shim_target(scoop, r"C:\Users\u\scoop\shims\codex.cmd").as_deref(),
        Some(r"C:\Users\u\scoop\apps\codex\current\codex.exe")
    );
    // A wrapper that sets its own variables does more than forward.
    let wrapper = "@SET CODEX_HOME=C:\\codex\r\n\"C:\\tools\\codex.exe\" %*\r\n";
    assert_eq!(cmd_shim_target(wrapper, r"C:\tools\codex.cmd"), None);
    // Only `node.exe`: nothing to start directly.
    assert_eq!(
        cmd_shim_target("\"%~dp0\\node.exe\" %*", r"C:\x\a.cmd"),
        None
    );
}

#[test]
fn windows_paths_normalize() {
    assert_eq!(normalize_windows(r"C:\a\b\..\c\.\d"), r"C:\a\c\d");
    assert_eq!(normalize_windows(r"C:\..\a"), r"C:\a");
    assert_eq!(normalize_windows("C:/a//b/"), r"C:\a\b");
    assert_eq!(normalize_windows(r"\\server\share\x\..\y"), r"\\server\share\y");
}

#[test]
fn npm_codex_js_is_recognized() {
    let root = codex_js_package_root(Path::new(
        "/usr/lib/node_modules/@openai/codex/bin/codex.js",
    ));
    assert_eq!(root, Some(PathBuf::from("/usr/lib/node_modules/@openai/codex")));
    assert_eq!(
        codex_js_package_root(Path::new("/usr/lib/node_modules/@other/codex/bin/codex.js")),
        None
    );
    assert_eq!(codex_js_package_root(Path::new("/usr/bin/codex")), None);
}

#[test]
fn per_folder_shims_and_desktop_apps_are_recognized() {
    let plain = Path::new("/usr/local/bin/claude");
    assert!(is_cwd_sensitive(
        Path::new("/home/u/.local/share/mise/shims/claude"),
        plain
    ));
    assert!(is_cwd_sensitive(Path::new("/home/u/.volta/bin/codex"), plain));
    assert!(is_cwd_sensitive(
        Path::new("/home/u/bin/claude"),
        Path::new("/opt/homebrew/bin/mise")
    ));
    assert!(!is_cwd_sensitive(plain, plain));

    assert!(is_codex_desktop_app(Path::new(
        "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex"
    )));
    assert!(is_codex_desktop_app(Path::new(
        "/Users/u/Applications/Codex.app/Contents/Resources/codex"
    )));
    assert!(is_codex_desktop_app(Path::new(
        r"C:\Program Files\WindowsApps\OpenAI.Codex_1.2.3.0_x64__2p2nqsd0c76g0\app\resources\codex.exe"
    )));
    assert!(!is_codex_desktop_app(Path::new("/usr/local/bin/codex")));
}

#[test]
fn install_methods_are_read_from_the_real_path() {
    let cases: &[(Cli, &str, InstallMethod)] = &[
        (
            Cli::Claude,
            "/Users/u/.local/share/claude/versions/2.1.352",
            InstallMethod::Native,
        ),
        (
            Cli::Claude,
            "/Users/u/.local/share/claude/versions/bundles/2.1.352/claude.app/Contents/MacOS/claude",
            InstallMethod::Native,
        ),
        (
            Cli::Claude,
            "/opt/homebrew/Caskroom/claude-code/2.1.352/claude",
            InstallMethod::Homebrew {
                name: "claude-code".to_owned(),
                cask: true,
            },
        ),
        (
            Cli::Claude,
            r"C:\Users\u\AppData\Local\Microsoft\WinGet\Packages\Anthropic.ClaudeCode_x\claude.exe",
            InstallMethod::Winget,
        ),
        (
            Cli::Claude,
            "/usr/lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe",
            InstallMethod::Npm,
        ),
        (
            Cli::Claude,
            "/nix/store/abc-claude-code-2.1.352/bin/claude",
            InstallMethod::Nix,
        ),
        // A mise shim resolves into mise's keg, not Claude's.
        (
            Cli::Claude,
            "/opt/homebrew/Cellar/mise/2026.12.0/bin/mise",
            InstallMethod::Unknown,
        ),
        (
            Cli::Codex,
            "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex",
            InstallMethod::DesktopApp,
        ),
        (
            Cli::Codex,
            "/opt/homebrew/Caskroom/codex/0.179.0/codex",
            InstallMethod::Homebrew {
                name: "codex".to_owned(),
                cask: true,
            },
        ),
        (
            Cli::Codex,
            "/Users/u/.codex/packages/standalone/releases/0.179.0/bin/codex",
            InstallMethod::Native,
        ),
        (
            Cli::Pi,
            "/Users/u/.pi/agent/install/node_modules/@earendil-works/pi-coding-agent/dist/cli.js",
            InstallMethod::Native,
        ),
        (
            Cli::Pi,
            "/usr/lib/node_modules/@earendil-works/pi-coding-agent/dist/cli.js",
            InstallMethod::Npm,
        ),
        // Pi's Homebrew formula isn't told apart: `pi update` covers it.
        (
            Cli::Pi,
            "/opt/homebrew/Cellar/pi-coding-agent/1.10.0/libexec/lib/node_modules/@earendil-works/pi-coding-agent/dist/cli.js",
            InstallMethod::Npm,
        ),
        (
            Cli::OpenCode,
            "/Users/u/.opencode/bin/opencode",
            InstallMethod::Native,
        ),
        (
            Cli::OpenCode,
            "/opt/homebrew/Cellar/opencode-v2/2.6.7/bin/opencode",
            InstallMethod::Homebrew {
                name: "opencode-v2".to_owned(),
                cask: false,
            },
        ),
    ];
    for (cli, path, expected) in cases {
        assert_eq!(
            install_method(*cli, Path::new(path)),
            *expected,
            "{cli} {path}"
        );
    }
}

#[test]
fn update_command_matches_the_install_method() {
    let brew = |name: &str, cask: bool| InstallMethod::Homebrew {
        name: name.to_owned(),
        cask,
    };
    let cases: Vec<(Cli, InstallMethod, Option<&str>, Option<&str>)> = vec![
        (Cli::Claude, InstallMethod::Native, None, Some("claude update")),
        (Cli::Claude, InstallMethod::Npm, None, Some("claude update")),
        (
            Cli::Claude,
            brew("claude-code@latest", true),
            None,
            Some("brew upgrade --cask claude-code@latest"),
        ),
        (
            Cli::Claude,
            InstallMethod::Winget,
            None,
            Some("winget upgrade Anthropic.ClaudeCode"),
        ),
        (Cli::Claude, InstallMethod::Nix, None, None),
        (Cli::Codex, InstallMethod::Npm, Some("0.179.0"), Some("codex update")),
        (
            Cli::Codex,
            InstallMethod::Npm,
            Some("0.120.0"),
            Some("npm install -g @openai/codex@latest"),
        ),
        (
            Cli::Codex,
            brew("codex", false),
            Some("0.120.0"),
            Some("brew upgrade codex"),
        ),
        (Cli::Codex, brew("codex", true), Some("0.179.0"), Some("codex update")),
        (Cli::Codex, InstallMethod::DesktopApp, Some("0.179.0"), None),
        (Cli::Codex, InstallMethod::Unknown, None, Some("codex update")),
        (Cli::Pi, InstallMethod::Native, None, Some("pi update")),
        (Cli::Pi, InstallMethod::Npm, None, Some("pi update")),
        // Pi's own update knows Homebrew (§16.4).
        (Cli::Pi, brew("pi-coding-agent", false), None, Some("pi update")),
        (Cli::Pi, InstallMethod::Nix, None, Some("nix profile upgrade pi")),
        // OpenCode's own update knows how it was installed.
        (Cli::OpenCode, InstallMethod::Native, None, Some("opencode upgrade")),
        (Cli::OpenCode, brew("opencode", false), None, Some("opencode upgrade")),
        (Cli::OpenCode, InstallMethod::Nix, None, None),
    ];
    for (cli, method, version, expected) in cases {
        assert_eq!(
            update_command(cli, &method, version).as_deref(),
            expected,
            "{cli} {method:?} {version:?}"
        );
    }
}

#[test]
fn sha256sums_are_read_strictly() {
    let hex = "a".repeat(64);
    let upper = "B".repeat(64);
    let text = format!(
        "{hex}  pi-darwin-arm64.tar.gz\n{upper} *pi-windows-x64.zip\nnot a line\n{hex}  ../escape\n{}  short.tar.gz\n",
        "c".repeat(10)
    );
    let sums = vendor::parse_sha256sums(&text);
    assert_eq!(
        sums,
        BTreeMap::from([
            ("pi-darwin-arm64.tar.gz".to_owned(), hex.clone()),
            ("pi-windows-x64.zip".to_owned(), "b".repeat(64)),
        ])
    );
    assert_eq!(
        vendor::sha256_hex(&format!("sha256:{upper}")),
        Some("b".repeat(64))
    );
    assert_eq!(vendor::sha256_hex("sha256:xyz"), None);
}

#[test]
fn release_tags_are_read_strictly() {
    let body = |tag: &str| {
        serde_json::to_vec(&json!({
            "tag_name": tag,
            "published_at": "2026-12-11T10:00:00Z",
            "assets": [{"name": "a.tar.gz", "digest": format!("sha256:{}", "d".repeat(64))}],
        }))
        .unwrap()
    };
    let release = vendor::parse_release("u", &body("rust-v0.179.0"), "rust-v").unwrap();
    assert_eq!(release.version, "0.179.0");
    assert_eq!(
        release.released_at,
        Some(Utc.with_ymd_and_hms(2026, 12, 11, 10, 0, 0).unwrap())
    );
    assert_eq!(
        release.asset("a.tar.gz").unwrap().sha256,
        Some("d".repeat(64))
    );
    assert!(release.asset("b.tar.gz").is_err());
    assert!(vendor::parse_release("u", &body("v0.179.0"), "rust-v").is_err());
    assert!(vendor::parse_release("u", &body("rust-v0.179"), "rust-v").is_err());
    assert!(vendor::parse_release("u", b"not json", "v").is_err());

    assert_eq!(
        vendor::github_api_releases("https://github.com/openai/codex/releases").as_deref(),
        Some("https://api.github.com/repos/openai/codex/releases")
    );
    assert_eq!(
        vendor::github_api_releases("https://example.com/openai/codex/releases"),
        None
    );
    assert_eq!(
        vendor::parse_version_text("u", b"2.1.400\n").unwrap(),
        "2.1.400"
    );
    assert!(vendor::parse_version_text("u", b"<html>").is_err());
}

#[test]
fn claude_manifest_names_this_platform_s_build() {
    let manifest = serde_json::to_vec(&json!({
        "version": "2.1.400",
        "buildDate": "2026-12-14T08:08:12Z",
        "platforms": {
            "linux-x64": {"binary": "claude", "checksum": "e".repeat(64), "size": 12},
            "win32-x64": {"binary": "claude.exe", "checksum": "f".repeat(64), "size": 13},
        },
    }))
    .unwrap();
    let artifact =
        vendor::claude_artifact("https://b", "2.1.400", "m", &manifest, linux_x64()).unwrap();
    assert_eq!(artifact.url, "https://b/2.1.400/linux-x64/claude");
    assert_eq!(artifact.sha256, "e".repeat(64));
    assert_eq!(artifact.size, Some(12));
    // Asked for another version than the manifest's.
    assert!(vendor::claude_artifact("https://b", "2.1.401", "m", &manifest, linux_x64()).is_err());
    // No musl build in this manifest.
    assert!(matches!(
        vendor::claude_artifact("https://b", "2.1.400", "m", &manifest, linux_x64_musl()),
        Err(StoreError::UnsupportedPlatform { cli: Cli::Claude })
    ));
    assert!(vendor::claude_build_date(&manifest).is_some());
}

#[test]
fn platform_names() {
    let mac = Platform {
        os: Os::Macos,
        arch: Arch::Arm64,
        musl: false,
    };
    let windows = Platform {
        os: Os::Windows,
        arch: Arch::X64,
        musl: false,
    };
    let alpine = Platform {
        arch: Arch::Arm64,
        ..linux_x64_musl()
    };
    assert_eq!(mac.claude_key(), "darwin-arm64");
    assert_eq!(windows.claude_key(), "win32-x64");
    assert_eq!(alpine.claude_key(), "linux-arm64-musl");
    assert_eq!(windows.codex_triple(), "x86_64-pc-windows-msvc");
    assert_eq!(alpine.codex_triple(), "aarch64-unknown-linux-musl");
    assert_eq!(mac.pi_asset().as_deref(), Some("pi-darwin-arm64.tar.gz"));
    assert_eq!(windows.pi_asset().as_deref(), Some("pi-windows-x64.zip"));
    assert_eq!(alpine.pi_asset(), None);
    for (platform, avx2, asset) in [
        (mac, true, "opencode-darwin-arm64.zip"),
        (mac, false, "opencode-darwin-arm64.zip"),
        (windows, true, "opencode-windows-x64.zip"),
        (windows, false, "opencode-windows-x64-baseline.zip"),
        (alpine, true, "opencode-linux-arm64-musl.tar.gz"),
        (linux_x64(), true, "opencode-linux-x64.tar.gz"),
        (linux_x64_musl(), false, "opencode-linux-x64-baseline-musl.tar.gz"),
    ] {
        assert_eq!(platform.opencode_asset(avx2), asset);
    }
    assert_eq!(windows.exe("codex"), "codex.exe");
}

fn facts<'a>(
    current: Option<&'a str>,
    latest: &'a str,
    released_hours_ago: Option<i64>,
    failed: &'a [String],
) -> UpgradeFacts<'a> {
    let now = Utc.with_ymd_and_hms(2026, 12, 21, 12, 0, 0).unwrap();
    UpgradeFacts {
        current,
        latest,
        released_at: released_hours_ago.map(|hours| now - Duration::hours(hours)),
        first_seen: now,
        now,
        failed,
        asked_for: None,
    }
}

#[test]
fn auto_upgrade_follows_the_policy() {
    let none: &[String] = &[];
    let compat = TestCompat::default();
    let decide = |cli: Cli, given: &UpgradeFacts<'_>| decide_upgrade(cli, given, &compat);

    assert_eq!(
        decide(Cli::Claude, &facts(None, "2.1.400", Some(48), none)),
        UpgradeDecision::NotInstalled
    );
    // Never a downgrade.
    assert_eq!(
        decide(Cli::Claude, &facts(Some("2.1.400"), "2.1.300", Some(48), none)),
        UpgradeDecision::UpToDate {
            version: "2.1.400".to_owned()
        }
    );
    assert_eq!(
        decide(Cli::Claude, &facts(Some("2.1.300"), "2.1.400", Some(48), none)),
        UpgradeDecision::Upgrade {
            from: "2.1.300".to_owned(),
            to: "2.1.400".to_owned()
        }
    );
    // Out for 2 hours: waits until 24 h after the release.
    let soaking = decide(Cli::Claude, &facts(Some("2.1.300"), "2.1.400", Some(2), none));
    assert!(
        matches!(&soaking, UpgradeDecision::Soaking { version, ready_at }
            if version == "2.1.400"
                && *ready_at == Utc.with_ymd_and_hms(2026, 12, 22, 10, 0, 0).unwrap()),
        "{soaking:?}"
    );
    // No release time: 24 h from when Codeg first saw it (now).
    assert!(matches!(
        decide(Cli::Pi, &facts(Some("1.9.0"), "1.10.0", None, none)),
        UpgradeDecision::Soaking { .. }
    ));
    // Outside the range.
    for (cli, current, latest) in [
        (Cli::Claude, "2.1.300", "2.2.0"),
        (Cli::Claude, "2.1.300", "2.1.401-beta.1"),
        (Cli::Pi, "1.9.0", "2.0.0"),
        (Cli::Codex, "0.179.0", "0.180.0"),
        (Cli::OpenCode, "2.6.6", "2.7.0"),
    ] {
        assert_eq!(
            decide(cli, &facts(Some(current), latest, Some(48), none)),
            UpgradeDecision::HeldBack {
                version: latest.to_owned(),
                reason: HeldBackReason::OutsideRange
            },
            "{cli} {latest}"
        );
    }
    // Broken and failed versions are skipped.
    let broken = TestCompat {
        broken: vec![(Cli::Claude, "2.1.400".to_owned())],
        ..TestCompat::default()
    };
    assert_eq!(
        decide_upgrade(
            Cli::Claude,
            &facts(Some("2.1.300"), "2.1.400", Some(48), none),
            &broken
        ),
        UpgradeDecision::HeldBack {
            version: "2.1.400".to_owned(),
            reason: HeldBackReason::Broken
        }
    );
    let failed = vec!["2.1.400".to_owned()];
    assert_eq!(
        decide(Cli::Claude, &facts(Some("2.1.300"), "2.1.400", Some(48), &failed)),
        UpgradeDecision::HeldBack {
            version: "2.1.400".to_owned(),
            reason: HeldBackReason::FailedBefore
        }
    );
    // A version asked for by its number stays, unless it isn't the one in
    // place any more.
    for (asked_for, stays) in [("2.1.300", true), ("2.1.200", false)] {
        let given = UpgradeFacts {
            asked_for: Some(asked_for),
            ..facts(Some("2.1.300"), "2.1.400", Some(48), none)
        };
        let expected = if stays {
            UpgradeDecision::HeldBack {
                version: "2.1.400".to_owned(),
                reason: HeldBackReason::AskedFor,
            }
        } else {
            UpgradeDecision::Upgrade {
                from: "2.1.300".to_owned(),
                to: "2.1.400".to_owned(),
            }
        };
        assert_eq!(decide(Cli::Claude, &given), expected, "{asked_for}");
    }
    // Codex moves only into a version the manifest marks supported.
    let supported = TestCompat {
        supported: vec![(Cli::Codex, "0.180.0".to_owned())],
        ..TestCompat::default()
    };
    assert_eq!(
        decide_upgrade(
            Cli::Codex,
            &facts(Some("0.179.0"), "0.180.0", Some(48), none),
            &supported
        ),
        UpgradeDecision::Upgrade {
            from: "0.179.0".to_owned(),
            to: "0.180.0".to_owned()
        }
    );
}

#[test]
fn api_shapes_use_camel_case_fields_and_snake_case_values() {
    let candidate = CliCandidate {
        path: "/usr/local/bin/claude".to_owned(),
        version: Some("2.1.100".to_owned()),
        origin: CliOrigin::LoginShell,
        verdict: CliVerdict::TooOld,
        detail: Some("Codeg needs 2.1.280 or newer".to_owned()),
    };
    assert_eq!(
        serde_json::to_value(&candidate).unwrap(),
        json!({
            "path": "/usr/local/bin/claude",
            "version": "2.1.100",
            "origin": "login_shell",
            "verdict": "too_old",
            "detail": "Codeg needs 2.1.280 or newer",
        })
    );
    let diagnostics = AgentDiagnostics {
        candidates: vec![],
        update_command: Some("claude update".to_owned()),
        last_install_log: None,
    };
    assert_eq!(
        serde_json::to_value(&diagnostics).unwrap(),
        json!({"candidates": [], "updateCommand": "claude update"})
    );
    let plan = InstallPlan {
        route: InstallPlanRoute::ManagedDownload,
        version: "1.10.0".to_owned(),
        source: "@earendil-works/pi-coding-agent@1.10.0".to_owned(),
        directory: "/data/agent-runtimes/pi/1.10.0".to_owned(),
        size_bytes: Some(42),
        prerequisites: vec![InstallPrerequisite {
            name: "Node.js 22.19.0 or newer".to_owned(),
            met: false,
            fix: Some(ReadinessFix::InstallRuntime),
        }],
        command: None,
    };
    assert_eq!(
        serde_json::to_value(&plan).unwrap(),
        json!({
            "route": "managed_download",
            "version": "1.10.0",
            "source": "@earendil-works/pi-coding-agent@1.10.0",
            "directory": "/data/agent-runtimes/pi/1.10.0",
            "sizeBytes": 42,
            "prerequisites": [
                {"name": "Node.js 22.19.0 or newer", "met": false, "fix": "install_runtime"}
            ],
        })
    );
    for (verdict, wire) in [
        (CliVerdict::Used, "used"),
        (CliVerdict::Superseded, "superseded"),
        (CliVerdict::Duplicate, "duplicate"),
        (CliVerdict::Broken, "broken"),
        (CliVerdict::UnreadableVersion, "unreadable_version"),
        (CliVerdict::NotExecutable, "not_executable"),
        (CliVerdict::ExcludedBySource, "excluded_by_source"),
    ] {
        assert_eq!(serde_json::to_value(verdict).unwrap(), json!(wire));
    }
    for (origin, wire) in [
        (CliOrigin::Explicit, "explicit"),
        (CliOrigin::Path, "path"),
        (CliOrigin::VendorDir, "vendor_dir"),
        (CliOrigin::VersionManager, "version_manager"),
        (CliOrigin::Managed, "managed"),
    ] {
        assert_eq!(serde_json::to_value(origin).unwrap(), json!(wire));
    }
}

#[test]
fn install_phases_map_to_a_percentage() {
    assert_eq!(InstallPhase::Resolving.percent(), Some(0));
    assert_eq!(
        InstallPhase::Downloading {
            done: 50,
            total: Some(100)
        }
        .percent(),
        Some(45)
    );
    assert_eq!(
        InstallPhase::Downloading {
            done: 50,
            total: None
        }
        .percent(),
        None
    );
    assert_eq!(InstallPhase::Activating.percent(), Some(99));
}

#[test]
fn explicit_path_variables_prefer_codeg_s_name() {
    assert_eq!(
        Cli::Claude.path_vars(),
        &["CODEG_CLAUDE_PATH", "CLAUDE_CODE_EXECUTABLE"]
    );
    assert_eq!(Cli::Codex.path_vars(), &["CODEG_CODEX_PATH", "CODEX_PATH"]);
    assert_eq!(Cli::Pi.path_vars(), &["CODEG_PI_PATH", "PI_ACP_PI_COMMAND"]);
    assert_eq!(Cli::Claude.launch_env(), &[("DISABLE_AUTOUPDATER", "1")]);
    assert_eq!(Cli::Pi.launch_env(), &[("PI_SKIP_VERSION_CHECK", "1")]);
    assert_eq!(Cli::OpenCode.path_vars(), &["CODEG_OPENCODE_PATH"]);
    assert_eq!(
        Cli::OpenCode.launch_env(),
        &[("OPENCODE_DISABLE_AUTOUPDATE", "1")]
    );
}

#[test]
fn an_agent_has_a_cli_when_the_catalog_calls_it_native() {
    for cli in Cli::ALL {
        let native = cli.record().unwrap().protocol.is_native();
        assert_eq!(
            Cli::from_agent_type(cli.agent_type()),
            native.then_some(cli),
            "{cli}"
        );
    }
    // ZCode's comes with its app: Codeg installs none.
    for record in crate::agents::catalog::all() {
        assert_eq!(
            Cli::from_agent_type(record.kind).is_some(),
            record.protocol.is_native() && record.kind != AgentType::ZCode,
            "{:?}",
            record.kind
        );
    }
}

#[test]
fn floors_come_from_the_catalog() {
    assert!(Cli::Claude.meets_floor("2.1.352"));
    assert!(!Cli::Claude.meets_floor("2.1.100"));
    assert!(!Cli::Claude.meets_floor("not a version"));
    assert!(Cli::Codex.meets_floor("0.179.0"));
    assert!(!Cli::Pi.meets_floor("1.0.0"));
    assert_eq!(Cli::from_agent_type(Cli::Pi.agent_type()), Some(Cli::Pi));
    // Without a manifest, the catalog's tested version is the supported one.
    let tested = Cli::Codex.tested_version().unwrap();
    assert_eq!(CatalogCompat.is_supported(Cli::Codex, tested), Some(true));
    assert_eq!(CatalogCompat.is_supported(Cli::Codex, "0.1.0"), None);
}
