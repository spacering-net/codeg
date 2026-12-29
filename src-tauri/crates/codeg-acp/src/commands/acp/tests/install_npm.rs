//! Tests of the `install_npm` area.

use super::*;

/// The script flags reach exactly the packages whose install needs their
/// scripts, and name the package, which npm 12 needs before it runs a
/// script of a global install or an `npx` run.
#[test]
fn installs_name_the_packages_whose_scripts_npm_must_run() {
    for (specs, name) in [
        (
            &["hermes-agent@1.1.2", "hermes-agent@0.24.0", "hermes-agent"][..],
            "hermes-agent",
        ),
        (
            &["@xai-official/grok@1.0.122", "@xai-official/grok"][..],
            "@xai-official/grok",
        ),
    ] {
        for spec in specs {
            assert_eq!(
                npm_run_scripts_args(spec),
                [
                    "--ignore-scripts=false".to_string(),
                    format!("--allow-scripts={name}"),
                ],
                "{spec}"
            );
        }
    }
    // Every other agent keeps the user's own script policy, and so does a
    // package whose name only starts like one of those.
    for spec in [
        "cline@3.0.77",
        "@xai-official/grok-darwin-arm64@1.0.77",
        "hermes-agent-npm@1.0.0",
    ] {
        assert!(npm_run_scripts_args(spec).is_empty(), "{spec}");
    }
    // Grok's postinstall downloads nothing and leaves no runtime to check.
    assert!(!npm_package_bootstraps_runtime("@xai-official/grok@1.0.122"));
    assert_eq!(
        hermes_npx_argv("hermes-agent@1.1.2", &["acp", "--setup"]),
        [
            "npx",
            "-y",
            "--ignore-scripts=false",
            "--allow-scripts=hermes-agent",
            "--package",
            "hermes-agent@1.1.2",
            "hermes",
            "acp",
            "--setup",
        ]
    );
}

#[test]
fn npm_bootstrap_failure_names_the_proxy_only_for_a_wrapper_download() {
    let download = || {
        AcpError::Protocol(
            "failed to install npm package globally: Installation failed: fetch failed"
                .to_string(),
        )
    };

    let annotated = annotate_npm_bootstrap_failure("hermes-agent@1.1.2", download());
    let text = annotated.to_string();
    assert!(text.contains("fetch failed"), "keeps the original error");
    assert!(text.contains("HTTP(S)_PROXY"), "adds the proxy hint");

    // A package whose install runs no bootstrap can't fail this way, so the
    // hint would be noise even on a matching message. That includes Grok,
    // whose postinstall codeg also runs but which downloads nothing.
    for other in [
        "@zed-industries/claude-code-acp",
        "@xai-official/grok@1.0.122",
    ] {
        let other = annotate_npm_bootstrap_failure(other, download());
        assert!(!other.to_string().contains("HTTP(S)_PROXY"));
    }

    // A hermes failure that isn't a download stays untouched.
    let permissions = annotate_npm_bootstrap_failure(
        "hermes-agent@1.1.2",
        AcpError::Protocol("failed to install npm package globally: EACCES".to_string()),
    );
    assert!(!permissions.to_string().contains("HTTP(S)_PROXY"));
}

/// The proxy hint is keyed on npm's URL-parse failure, so every other way an
/// install can die has to pass through untouched. (The positive branch also
/// requires a scheme-less proxy in the process env; asserting that would
/// mean mutating env under a parallel test binary.)
#[test]
fn npm_proxy_url_hint_leaves_unrelated_failures_alone() {
    for err in [
        AcpError::Protocol("failed to install npm package globally: EACCES".to_string()),
        AcpError::Protocol("failed to install npm package globally: ETIMEDOUT".to_string()),
        AcpError::SdkNotInstalled("npm is not installed".to_string()),
    ] {
        let before = err.to_string();
        assert_eq!(
            annotate_npm_proxy_url_failure(err).to_string(),
            before,
            "only an ERR_INVALID_URL failure may be annotated"
        );
    }
}

/// The download before an upgrade fetches all that the install then takes from
/// the cache, and runs nothing of the package.
#[test]
fn a_package_is_downloaded_into_a_folder_of_its_own() {
    let args = npm_download_args("cline@3.0.77", Path::new("downloads"));
    assert_eq!(args[..2], ["install", "-g"]);
    assert_eq!(args.last().map(String::as_str), Some("cline@3.0.77"));
    for flag in ["--prefix=downloads", "--ignore-scripts", NPM_INCLUDE_OPTIONAL] {
        assert!(args.iter().any(|arg| arg == flag), "{flag}");
    }
}

/// Told apart from an install that fails: "Upgrade all" stops for it.
#[test]
fn a_download_that_fails_says_so_and_keeps_npms_words() {
    let failed = npm_download_failure("cline@3.0.77", "npm error code ENOTFOUND\n");
    let AcpError::DownloadFailed(text) = failed else {
        panic!("{failed:?}");
    };
    assert!(text.contains("cline@3.0.77"), "{text}");
    assert!(text.contains("nothing was changed"), "{text}");
    assert!(text.ends_with("npm error code ENOTFOUND"), "{text}");
}

/// The tracing summary is the only trace a silent optional-dependency skip
/// leaves, so it keeps npm's warnings even on success, falls back to the
/// tail of a failed run that tagged nothing, and never slices a multi-byte
/// character in half (npm prints OEM-codepage bytes on a localized Windows,
/// and the collected stderr holds Chinese after lossy decoding).
#[test]
fn summarize_npm_stderr_filters_warnings_and_caps_utf8_safely() {
    // A successful run: only the tagged warnings survive, in order.
    let success = "\
added 12 packages in 4s\n\
npm warn EBADPLATFORM Unsupported platform for @anthropic-ai/claude-agent-sdk-linux-x64@1.2.3\n\
npm warn optional SKIPPING OPTIONAL DEPENDENCY: fsevents@2.3.3\n\
found 0 vulnerabilities\n";
    let summary = summarize_npm_stderr(success, false);
    assert!(summary.contains("EBADPLATFORM"), "{summary}");
    assert!(
        summary.contains("SKIPPING OPTIONAL DEPENDENCY"),
        "{summary}"
    );
    assert!(!summary.contains("added 12 packages"), "{summary}");
    assert!(!summary.contains("found 0 vulnerabilities"), "{summary}");

    // A successful run with nothing to say summarises to nothing.
    assert_eq!(summarize_npm_stderr("added 3 packages in 1s\n", false), "");

    // A failed run that tagged nothing falls back to its tail, oldest
    // first, so an untagged cause is not lost with the tagged ones.
    let failed = "\
npm http fetch GET 200 https://registry.npmjs.org/x\n\
something the mirror printed\n\
Claude native binary not found for win32-x64\n";
    let summary = summarize_npm_stderr(failed, true);
    assert!(
        summary.contains("Claude native binary not found"),
        "{summary}"
    );
    assert!(
        summary.contains("something the mirror printed"),
        "{summary}"
    );
    assert!(summary.starts_with("npm http fetch"), "{summary}");
    // The tail keeps its order, so the last line stays last.
    assert!(summary.ends_with("win32-x64"), "{summary}");

    // At most eight lines.
    let many = (0..20)
        .map(|i| format!("npm warn line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(summarize_npm_stderr(&many, true).lines().count(), 8);

    // A very long single line is cut on a character boundary: this must not
    // panic, and must not exceed the cap.
    let long = format!("npm error {}", "中文".repeat(4000));
    let summary = summarize_npm_stderr(&long, true);
    assert!(summary.starts_with("npm error 中文"), "{summary}");
    assert!(summary.chars().count() <= NPM_STDERR_SUMMARY_CHARS);
    // No replacement characters from a mid-character cut.
    assert!(!summary.contains('\u{FFFD}'), "{summary}");

    // Empty and whitespace-only input.
    assert_eq!(summarize_npm_stderr("", true), "");
    assert_eq!(summarize_npm_stderr("\n   \n\t\n", true), "");
}
