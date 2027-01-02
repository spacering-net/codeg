//! What `tauri build` puts in the desktop bundle besides codeg.
//!
//! The Tauri CLI bundles every binary target of this package (the workspace
//! root, `codeg`) whose `required-features` are all among the features it
//! builds with — its own `--features`, `tauri/custom-protocol` and the
//! config's `build.features`, never the manifest's defaults — and then adds
//! the `default-run` one. A target that requires no feature is bundled,
//! compiled with the desktop's features: the standalone server would ride
//! along whole. So every binary target but codeg must require a feature
//! `tauri build` is never given.
//!
//! The sidecars (`codeg-mcp`, `codeg-computer-helper`, `codeg-cli`) are no
//! targets of this package: each is the binary of a workspace package of its
//! own under `apps/`, which `tauri build` never compiles, built by
//! `scripts/prepare-sidecars.mjs` instead. So is the speech engine
//! (`codeg-speech`), which that script only stages when asked to.

use std::path::Path;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn strings(value: Option<&toml::Value>) -> Vec<String> {
    value
        .and_then(toml::Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| item.as_str().expect("a feature name").to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// The features `tauri build` builds with: `tauri/custom-protocol`, and
/// whatever any Tauri configuration file names under `build.features`.
fn features_tauri_build_is_given() -> Vec<String> {
    let mut given = vec!["tauri/custom-protocol".to_string()];
    for entry in std::fs::read_dir(root()).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        if !(name.starts_with("tauri") && name.ends_with(".conf.json")) {
            continue;
        }
        let config: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(root().join(&name)).unwrap()).unwrap();
        if let Some(features) = config["build"]["features"].as_array() {
            given.extend(
                features
                    .iter()
                    .map(|f| f.as_str().expect("a feature name").to_string()),
            );
        }
    }
    given
}

#[test]
fn only_codeg_is_a_binary_target_tauri_build_bundles() {
    let manifest: toml::Table = std::fs::read_to_string(root().join("Cargo.toml"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        manifest["package"]["default-run"].as_str(),
        Some("codeg"),
        "the binary tauri build bundles as the app"
    );
    let defaults = strings(manifest["features"].get("default"));
    let given = features_tauri_build_is_given();
    let bins = manifest["bin"].as_array().expect("[[bin]] targets");
    let mut others = 0;
    for bin in bins {
        let name = bin["name"].as_str().unwrap();
        if name == "codeg" {
            continue;
        }
        others += 1;
        let required = strings(bin.get("required-features"));
        assert!(
            required
                .iter()
                .any(|feature| !given.contains(feature) && !defaults.contains(feature)),
            "`{name}` requires no feature tauri build lacks ({required:?}): it would be \
             compiled with the desktop's features and put in the desktop bundle"
        );
    }
    assert!(others >= 1, "codeg-server");
}

/// The binary target names of the workspace package at `dir`: its `[[bin]]`
/// entries, or the package's own name for an implicit `src/main.rs`.
fn package_bins(dir: &Path) -> (String, Vec<String>) {
    let manifest: toml::Table = std::fs::read_to_string(dir.join("Cargo.toml"))
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .parse()
        .unwrap();
    let package = manifest["package"]["name"].as_str().unwrap().to_string();
    let mut bins: Vec<String> = manifest
        .get("bin")
        .and_then(toml::Value::as_array)
        .map(|bins| {
            bins.iter()
                .map(|b| b["name"].as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default();
    if bins.is_empty() && dir.join("src/main.rs").is_file() {
        bins.push(package.clone());
    }
    (package, bins)
}

/// Each sidecar is the binary of the workspace package named like it, and
/// none is a binary target of this package any more, where `tauri build`
/// would compile it with the desktop's features.
#[test]
fn every_sidecar_is_a_workspace_package_of_its_own() {
    let manifest: toml::Table = std::fs::read_to_string(root().join("Cargo.toml"))
        .unwrap()
        .parse()
        .unwrap();
    let root_bins: Vec<&str> = manifest["bin"]
        .as_array()
        .expect("[[bin]] targets")
        .iter()
        .map(|b| b["name"].as_str().unwrap())
        .collect();
    for sidecar in [
        "codeg-mcp",
        "codeg-computer-helper",
        "codeg-cli",
        "codeg-speech",
    ] {
        assert!(
            !root_bins.contains(&sidecar),
            "`{sidecar}` is a binary target of codeg again: {root_bins:?}"
        );
        let (package, bins) = package_bins(&root().join("apps").join(sidecar));
        assert_eq!(package, sidecar);
        assert!(
            bins.iter().any(|b| b == sidecar),
            "apps/{sidecar} builds no `{sidecar}` binary: {bins:?}"
        );
    }
}

/// The desktop bundle carries `codeg-cli` as a sidecar, so the desktop user
/// needs no server package to have the command. Four places must agree: the
/// sidecar build, both bundle configurations, and the placeholders `build.rs`
/// writes for a build that skipped the sidecars.
#[test]
fn codeg_cli_is_a_sidecar_everywhere_the_desktop_build_looks() {
    let read = |file: &str| std::fs::read_to_string(root().join(file)).unwrap();
    let prepare = read("scripts/prepare-sidecars.mjs");
    let bin_names = prepare
        .lines()
        .find(|l| l.starts_with("const BIN_NAMES"))
        .expect("BIN_NAMES");
    assert!(bin_names.contains("\"codeg-cli\""), "{bin_names}");
    for sidecar in ["codeg-mcp", "codeg-computer-helper"] {
        assert!(
            bin_names.contains(&format!("\"{sidecar}\"")),
            "{bin_names} lacks {sidecar}"
        );
    }
    // Each name is built as the package of that name (`-p <name>`).
    assert!(
        prepare.contains(r#"BIN_NAMES.flatMap((name) => ["-p", name])"#),
        "prepare-sidecars builds the sidecars by package"
    );
    for config in ["tauri.conf.json", "tauri.macos.conf.json"] {
        let json: serde_json::Value = serde_json::from_str(&read(config)).unwrap();
        let bins: Vec<&str> = json["bundle"]["externalBin"]
            .as_array()
            .expect("externalBin")
            .iter()
            .map(|b| b.as_str().unwrap())
            .collect();
        assert!(bins.contains(&"binaries/codeg-cli"), "{config}: {bins:?}");
    }
    let build = read("build.rs");
    assert!(
        build.contains("\"codeg-cli\""),
        "build.rs writes no codeg-cli placeholder"
    );
}

/// The speech engine is one file on macOS and Windows on ARM, a sidecar, and a
/// directory with its libraries on Linux and Windows x64, a resource. Each
/// configuration must ask for the kind its platform has, `build.rs` must keep
/// an empty one of that kind for builds without the engine, and the release
/// must give Windows on ARM its own configuration.
#[test]
fn the_speech_engine_is_bundled_the_way_each_platform_has_it() {
    let read = |file: &str| std::fs::read_to_string(root().join(file)).unwrap();
    let bundle = |file: &str| {
        let json: serde_json::Value = serde_json::from_str(&read(file)).unwrap();
        json["bundle"].clone()
    };
    let sidecars = |file: &str| -> Vec<String> {
        bundle(file)["externalBin"]
            .as_array()
            .unwrap_or_else(|| panic!("{file}: externalBin"))
            .iter()
            .map(|bin| bin.as_str().unwrap().to_string())
            .collect()
    };
    let one_file = "binaries/codeg-speech".to_string();
    let common = sidecars("tauri.conf.json");
    assert!(!common.contains(&one_file), "a sidecar on every platform");
    assert!(sidecars("tauri.macos.conf.json").contains(&one_file));
    // A platform's list replaces the common one, so it must repeat it.
    let mut windows_arm64 = common;
    windows_arm64.push(one_file);
    assert_eq!(sidecars("tauri.windows-arm64.conf.json"), windows_arm64);

    for config in ["tauri.linux.conf.json", "tauri.windows.conf.json"] {
        let resources = &bundle(config)["resources"];
        assert_eq!(
            resources["binaries/codeg-speech"].as_str(),
            Some("codeg-speech/"),
            "{config}: {resources}"
        );
    }

    let build = read("build.rs");
    assert!(build.contains(r#"format!("binaries/codeg-speech-{triple}")"#));
    assert!(build.contains(r#"PathBuf::from("binaries/codeg-speech")"#));
    assert!(
        read("../.github/workflows/release.yml").contains(
            "matrix.target == 'aarch64-pc-windows-msvc' && \
             ' --config src-tauri/tauri.windows-arm64.conf.json'"
        ),
        "the release builds Windows on ARM without its configuration"
    );
}

/// macOS asks for the microphone, and for an agent's tool to control another
/// app, in the user's language, and only when codeg has the entitlement:
/// without it the answer is no and nothing is asked. The entitlements and the
/// strings are files of `macos/` the bundle has to be told about, one by one.
#[test]
fn the_macos_bundle_can_ask_for_the_microphone_and_apple_events() {
    let json: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(root().join("tauri.macos.conf.json")).unwrap(),
    )
    .unwrap();
    let macos = &json["bundle"]["macOS"];
    let entitlements = macos["entitlements"].as_str().expect("entitlements");
    let entitlements = std::fs::read_to_string(root().join(entitlements)).unwrap();
    for entitlement in [
        "com.apple.security.device.audio-input",
        "com.apple.security.automation.apple-events",
    ] {
        assert!(entitlements.contains(entitlement), "{entitlement}");
    }
    let usages = [
        "NSMicrophoneUsageDescription",
        "NSAppleEventsUsageDescription",
    ];
    let info = std::fs::read_to_string(root().join("Info.plist")).unwrap();
    for usage in usages {
        assert!(info.contains(usage), "Info.plist: {usage}");
    }
    let mut languages = 0;
    for entry in std::fs::read_dir(root().join("macos/lproj")).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        if !name.ends_with(".lproj") {
            continue;
        }
        languages += 1;
        let strings = root()
            .join("macos/lproj")
            .join(&name)
            .join("InfoPlist.strings");
        let strings = std::fs::read_to_string(strings).unwrap();
        for usage in usages {
            assert!(strings.contains(usage), "{name}: {usage}");
        }
        assert_eq!(
            macos["files"][format!("Resources/{name}")].as_str(),
            Some(format!("macos/lproj/{name}").as_str()),
        );
    }
    assert_eq!(languages, 10);
}

/// The release workflow gives `tauri build` no features of its own: one named
/// there would bring the binary target that requires it into the bundle.
#[test]
fn the_release_build_names_no_features() {
    let workflow =
        std::fs::read_to_string(root().join("../.github/workflows/release.yml")).unwrap();
    let mut tauri_args = 0;
    for line in workflow.lines() {
        let line = line.trim_start();
        if let Some(args) = line.strip_prefix("args:") {
            tauri_args += 1;
            assert!(!args.contains("--features"), "{line}");
        }
    }
    assert!(tauri_args >= 1, "the tauri-action steps pass their args");
}
