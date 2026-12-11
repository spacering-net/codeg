//! `codeg-cli extension validate` (extensions plan §9.2, §3.2, §3.3):
//! offline, with the crate's own rules — the manifest (unknown names refused,
//! contributions matching capabilities, …), the files it names, the size
//! limits (`--official`: `ExtensionLimits::OFFICIAL_DEFAULT`), the tree hash,
//! the grant set and the consent fingerprint, and a static look at the host
//! API methods the bundle calls (`codeg_extension::api` method names found
//! in `dist/`, reported when unknown or not covered by a capability).
//! Exit 0 when there is no error, 1 otherwise. Stream C1.
//!
//! The method check is a hint and does not change the exit code: it reads
//! the package's `.js`/`.cjs`/`.mjs` files for calls, `.call("ns/method"`,
//! `.notify("ns/method"` and `.ns.method(` where `ns` is a namespace of
//! Codeg's method table. Bare strings are not calls: the SDK's bundle carries
//! the whole method table as strings. A frame's window methods
//! (`codeg_extension::frame::WINDOW_METHODS`, `ui/setPageAction` and the
//! like) are known names too: the window answers them, they need no
//! capability.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use codeg_extension::api::{method_spec, METHODS};
use codeg_extension::frame::window_method;
use codeg_extension::grants::{consent_sha256, grants_sha256, GrantSet};
use codeg_extension::ids::{ConsentSha256, ContentSha256};
use codeg_extension::manifest::{
    load_package, parse_manifest, ExtensionLimits, HostCompat, IssueSeverity, Manifest,
    ManifestIssue, ManifestProblem, PackageRules, MANIFEST_FILE_NAME,
};
use codeg_extension::protocol::{SETTINGS_CHANGED, SETTINGS_MIGRATE};
use codeg_extension::tree_hash::{digest_tree, ExecutableBits};
use codeg_protocol::cli_run::wire::Subtype;
use serde::Serialize;

use crate::args::GlobalArgs;
use crate::Failure;

use super::pack::npm_version_mismatch;
use super::ValidateArgs;

/// What `validate` found (the `--json` output).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationSummary {
    /// The manifest id, when it parsed.
    pub id: Option<String>,
    /// The manifest version, when it parsed.
    pub version: Option<String>,
    /// No errors (warnings allowed).
    pub ok: bool,
    /// Every error and warning.
    pub issues: Vec<ManifestIssue>,
    /// The tree hash.
    pub content_sha256: Option<ContentSha256>,
    /// The grant set.
    pub grants: Option<GrantSet>,
    /// The consent fingerprint.
    pub consent_sha256: Option<ConsentSha256>,
    /// Host API method names found in the bundle that this Codeg does not
    /// know, or that no granted capability allows.
    pub method_problems: Vec<String>,
}

/// A validated folder: the summary, and the manifest when it parsed.
pub(super) struct Inspection {
    pub summary: ValidationSummary,
    pub manifest: Option<Manifest>,
}

/// Names under a host namespace that are not host methods: what the SDK
/// adds to a namespace object (`codeg.settings.onDidChange(…)`), and the
/// protocol's own messages that share a namespace.
const NOT_HOST_METHODS: &[&str] = &["settings/onDidChange", SETTINGS_CHANGED, SETTINGS_MIGRATE];

/// Folders the method check does not read.
const SKIPPED_DIRS: &[&str] = &["node_modules", ".git"];

/// Runs `validate`.
pub fn run(_global: &GlobalArgs, args: &ValidateArgs) -> Result<i32, Failure> {
    warn_if_dist_also(&args.dir);
    let inspection = inspect(&args.dir, args.official)?;
    // A warning, and only on a valid package: only npm reads package.json
    // (`pack --npm` refuses the mismatch).
    if let Some(problem) = inspection
        .manifest
        .as_ref()
        .filter(|_| inspection.summary.ok)
        .and_then(|manifest| npm_version_mismatch(&args.dir, &manifest.version))
    {
        eprintln!("codeg-cli: warning: {problem}");
    }
    let summary = inspection.summary;
    if args.json {
        print_json(&summary)?;
    } else {
        print_report(&args.dir, &summary);
    }
    Ok(if summary.ok { 0 } else { 1 })
}

/// Validates the package in `dir`. Blocking.
pub fn validate_dir(dir: &Path, official: bool) -> Result<ValidationSummary, Failure> {
    inspect(dir, official).map(|inspection| inspection.summary)
}

/// [`validate_dir`], keeping the manifest. Blocking.
pub(super) fn inspect(dir: &Path, official: bool) -> Result<Inspection, Failure> {
    let rules = if official {
        PackageRules::official(ExtensionLimits::OFFICIAL_DEFAULT)
    } else {
        PackageRules::self_installed()
    };
    let host = HostCompat::current();

    let (ok, mut issues, manifest, content) =
        match load_package(dir, ExecutableBits::FromDisk, &host, &rules) {
            Ok(loaded) => (
                true,
                loaded.warnings,
                Some(loaded.manifest),
                Some(loaded.digest.content_sha256),
            ),
            Err(error) => {
                let Some(report) = error.report() else {
                    return Err(Failure::new(
                        Subtype::ErrorDuringExecution,
                        "cannot_read_package",
                        error.to_string(),
                    ));
                };
                let mut issues = report.issues.clone();
                let manifest = fs::read(dir.join(MANIFEST_FILE_NAME))
                    .ok()
                    .and_then(|bytes| parse_manifest(&bytes).ok());
                // The tree hash on its own: load_package stops before it when
                // the manifest does not parse.
                let content = match digest_tree(dir, ExecutableBits::FromDisk) {
                    Ok(digest) => Some(digest.content_sha256),
                    Err(error) => {
                        let reported = issues.iter().any(|issue| {
                            matches!(issue.problem, ManifestProblem::InvalidTree { .. })
                        });
                        if error.is_invalid_package() && !reported {
                            issues.push(ManifestIssue::error(
                                "",
                                ManifestProblem::InvalidTree {
                                    code: error.code().to_owned(),
                                    message: error.to_string(),
                                },
                            ));
                        }
                        None
                    }
                };
                (false, issues, manifest, content)
            }
        };

    if let Some(hint) = dist_hint(dir) {
        for issue in &mut issues {
            if issue.problem == ManifestProblem::ManifestMissing {
                issue.message = format!("{} ({hint})", issue.message);
            }
        }
    }

    let grants = manifest.as_ref().map(Manifest::grants);
    let consent = match (&manifest, &grants) {
        (Some(manifest), Some(grants)) if manifest.is_code() => content
            .as_ref()
            .map(|content| consent_sha256(grants, content)),
        // No fingerprint for a tree that cannot be hashed (task card), even
        // though a declarative one needs only the grants.
        (Some(_), Some(grants)) if content.is_some() => Some(grants_sha256(grants)),
        _ => None,
    };
    let method_problems = method_problems(dir, manifest.as_ref());

    Ok(Inspection {
        summary: ValidationSummary {
            id: manifest.as_ref().map(|m| m.id.to_string()),
            version: manifest.as_ref().map(|m| m.version.to_string()),
            ok,
            issues,
            content_sha256: content,
            grants,
            consent_sha256: consent,
            method_problems,
        },
        manifest,
    })
}

/// "did you mean `<dir>/dist`" when `dir` has no manifest but its `dist/`
/// has one (the template's layout: the package is built into `dist/`).
fn dist_hint(dir: &Path) -> Option<String> {
    let dist = dir.join("dist");
    if dir.join(MANIFEST_FILE_NAME).is_file() || !dist.join(MANIFEST_FILE_NAME).is_file() {
        return None;
    }
    Some(format!(
        "the package is probably {}: `npm run build` writes it there",
        dist.display()
    ))
}

/// A warning on stderr when both `dir` and `dir/dist` hold a manifest: the
/// project root of the template's layout was given, the package is
/// `dist/`. `dir` is still what is checked.
pub(super) fn warn_if_dist_also(dir: &Path) {
    let dist = dir.join("dist");
    if dir.join(MANIFEST_FILE_NAME).is_file() && dist.join(MANIFEST_FILE_NAME).is_file() {
        eprintln!(
            "codeg-cli: warning: {} also holds a built package; checking {} itself (the \
             package to install or upload is probably {})",
            dist.display(),
            dir.display(),
            dist.display()
        );
    }
}

/// `value` as pretty JSON on stdout.
pub(super) fn print_json<T: Serialize>(value: &T) -> Result<(), Failure> {
    let text = serde_json::to_string_pretty(value).map_err(|error| {
        Failure::new(
            Subtype::ErrorDuringExecution,
            "output_failed",
            format!("cannot print the result: {error}"),
        )
    })?;
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{text}");
    let _ = out.flush();
    Ok(())
}

fn print_report(dir: &Path, summary: &ValidationSummary) {
    let mut out = io::stdout().lock();
    let verdict = if summary.ok { "valid" } else { "invalid" };
    let _ = writeln!(out, "{}: {verdict}", dir.display());
    for issue in &summary.issues {
        let severity = match issue.severity {
            IssueSeverity::Error => "error",
            IssueSeverity::Warning => "warning",
        };
        let path = if issue.path.is_empty() {
            "(package)"
        } else {
            issue.path.as_str()
        };
        let detail = if issue.problem == ManifestProblem::ManifestMissing {
            // Carries the `dist/` hint.
            issue.message.clone()
        } else {
            issue.problem.to_string()
        };
        let _ = writeln!(out, "  {severity:<7} {path}: {detail}");
    }
    let field = |out: &mut io::StdoutLock<'_>, name: &str, value: &str| {
        let _ = writeln!(out, "{name:<15} {value}");
    };
    if let Some(id) = &summary.id {
        field(&mut out, "id", id);
    }
    if let Some(version) = &summary.version {
        field(&mut out, "version", version);
    }
    if let Some(content) = &summary.content_sha256 {
        field(&mut out, "contentSha256", content.as_str());
    }
    if let Some(consent) = &summary.consent_sha256 {
        field(&mut out, "consentSha256", consent.as_str());
    }
    if let Some(grants) = &summary.grants {
        let list = |items: Vec<String>| {
            if items.is_empty() {
                "none".to_owned()
            } else {
                items.join(", ")
            }
        };
        field(
            &mut out,
            "capabilities",
            &list(
                grants
                    .capabilities
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
            ),
        );
        field(
            &mut out,
            "hooks",
            &list(grants.hooks.iter().map(ToString::to_string).collect()),
        );
        field(
            &mut out,
            "events",
            &list(grants.events.iter().map(ToString::to_string).collect()),
        );
        let execution = if grants.execution.is_empty() {
            "none (declarative: runs no code)".to_owned()
        } else {
            grants
                .execution
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        field(&mut out, "runs code via", &execution);
        field(
            &mut out,
            "mcp",
            &list(
                grants
                    .mcp
                    .iter()
                    .map(|server| {
                        let mut line = format!("{} ({}", server.id, server.command);
                        for arg in &server.args {
                            line.push(' ');
                            line.push_str(arg);
                        }
                        line.push(')');
                        line
                    })
                    .collect(),
            ),
        );
        field(
            &mut out,
            "agents",
            &list(grants.agents.iter().map(|agent| agent.id.clone()).collect()),
        );
        field(
            &mut out,
            "tools",
            &list(grants.tools.iter().map(|tool| tool.id.clone()).collect()),
        );
    }
    if !summary.method_problems.is_empty() {
        let _ = writeln!(out, "host methods (a hint; does not fail the check):");
        for problem in &summary.method_problems {
            let _ = writeln!(out, "  {problem}");
        }
    }
    let _ = out.flush();
}

// ---------------------------------------------------------------------------
// The method check
// ---------------------------------------------------------------------------

/// The host methods the package's scripts call that this Codeg does not
/// know, or whose capability the manifest does not declare. Sorted by name.
fn method_problems(dir: &Path, manifest: Option<&Manifest>) -> Vec<String> {
    let namespaces: BTreeSet<&'static str> = METHODS
        .iter()
        .filter_map(|spec| spec.name.split_once('/').map(|(namespace, _)| namespace))
        .collect();
    let mut called = BTreeSet::new();
    let mut scripts = Vec::new();
    collect_scripts(dir, &mut scripts);
    for script in scripts {
        let Ok(bytes) = fs::read(&script) else {
            continue;
        };
        let source = String::from_utf8_lossy(&bytes);
        called.extend(method_calls(&source, &namespaces));
    }
    called
        .into_iter()
        .filter_map(|name| match method_spec(&name) {
            None if window_method(&name).is_some() => None,
            None => Some(format!("{name}: unknown to this Codeg")),
            Some(spec) => {
                let capability = spec.capability?;
                let manifest = manifest?;
                if manifest.capabilities.contains(&capability) {
                    None
                } else {
                    Some(format!("{name}: needs {capability}"))
                }
            }
        })
        .collect()
}

/// The `.js`, `.cjs` and `.mjs` files below `dir`, outside
/// [`SKIPPED_DIRS`], without following links.
fn collect_scripts(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(listing) = fs::read_dir(dir) else {
        return;
    };
    for entry in listing.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            let name = entry.file_name();
            if !SKIPPED_DIRS.iter().any(|skipped| name == *skipped) {
                collect_scripts(&path, out);
            }
        } else if file_type.is_file() {
            let script = path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| matches!(extension, "js" | "cjs" | "mjs"));
            if script {
                out.push(path);
            }
        }
    }
}

/// The host method names `source` calls: `.call("ns/m"`, `.notify("ns/m"`
/// (any quote) and `x.ns.m(`, for `ns` in `namespaces`. A namespace word
/// after a call or an index (`list()).folders.filter(`) is a result's field,
/// not the client's namespace.
fn method_calls(source: &str, namespaces: &BTreeSet<&'static str>) -> BTreeSet<String> {
    let bytes = source.as_bytes();
    let mut found = BTreeSet::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'.' {
            at += 1;
            continue;
        }
        let (word, after_word) = identifier(source, at + 1);
        if word.is_empty() {
            at += 1;
            continue;
        }
        if word == "call" || word == "notify" {
            if let Some(name) = string_argument(source, after_word) {
                if is_host_method_name(name, namespaces) {
                    found.insert(name.to_owned());
                }
            }
        }
        // What the `.` follows, across a line break: a name (`codeg.tasks`)
        // or optional chaining (`codeg?.tasks`).
        let before = bytes[..at]
            .iter()
            .rev()
            .find(|byte| !byte.is_ascii_whitespace());
        let on_a_name = before.is_some_and(|&byte| is_identifier_byte(byte) || byte == b'?');
        if on_a_name && namespaces.contains(word) && bytes.get(after_word) == Some(&b'.') {
            let (member, after_member) = identifier(source, after_word + 1);
            if !member.is_empty() && next_non_space(bytes, after_member) == Some(b'(') {
                let name = format!("{word}/{member}");
                if is_host_method_name(&name, namespaces) {
                    found.insert(name);
                }
            }
        }
        // `after_word` is at the next `.` of a chain, if there is one.
        at = after_word;
    }
    found
}

fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// The identifier starting at `start` (empty if none) and where it ends.
fn identifier(source: &str, start: usize) -> (&str, usize) {
    let bytes = source.as_bytes();
    let mut end = start;
    while end < bytes.len() && is_identifier_byte(bytes[end]) {
        end += 1;
    }
    // Only ASCII bytes were consumed, so both ends are char boundaries.
    (source.get(start..end).unwrap_or(""), end)
}

fn next_non_space(bytes: &[u8], mut at: usize) -> Option<u8> {
    while at < bytes.len() && bytes[at].is_ascii_whitespace() {
        at += 1;
    }
    bytes.get(at).copied()
}

/// After `call`/`notify` at `at`: `(` then a string literal; its text when
/// it is a plain one (no escapes, no `${`).
fn string_argument(source: &str, at: usize) -> Option<&str> {
    let bytes = source.as_bytes();
    let mut at = at;
    while at < bytes.len() && bytes[at].is_ascii_whitespace() {
        at += 1;
    }
    if bytes.get(at) != Some(&b'(') {
        return None;
    }
    at += 1;
    while at < bytes.len() && bytes[at].is_ascii_whitespace() {
        at += 1;
    }
    let quote = *bytes.get(at)?;
    if !matches!(quote, b'"' | b'\'' | b'`') {
        return None;
    }
    let start = at + 1;
    let length = bytes.get(start..)?.iter().position(|&byte| byte == quote)?;
    let text = source.get(start..start + length)?;
    if text.contains('\\') || text.contains('\n') || text.contains("${") {
        return None;
    }
    Some(text)
}

/// `ns/member` with `ns` a host namespace and `member` an identifier, and not
/// one of [`NOT_HOST_METHODS`].
fn is_host_method_name(name: &str, namespaces: &BTreeSet<&'static str>) -> bool {
    let Some((namespace, member)) = name.split_once('/') else {
        return false;
    };
    namespaces.contains(namespace)
        && !member.is_empty()
        && member.bytes().all(is_identifier_byte)
        && !NOT_HOST_METHODS.contains(&name)
}

#[cfg(test)]
mod tests {
    use codeg_extension::testing::install::{
        code_manifest_json, minimal_manifest_json, write_code_package, write_minimal_package,
        write_package,
    };
    use codeg_extension::tree_hash::hash_tree;
    use serde_json::json;

    use super::*;

    #[test]
    fn validate_reports_manifest_problems_with_their_paths() {
        let temp = tempfile::tempdir().expect("tempdir");

        // A hook and an event without their capabilities.
        let missing = temp.path().join("missing");
        let mut manifest = code_manifest_json("acme.board");
        manifest["contributes"] = json!({
            "hooks": [{ "event": "prompt.before" }],
            "events": ["turn.completed"]
        });
        write_package(
            &missing,
            &manifest,
            &[("dist/index.js", b"\"use strict\";\n".as_slice())],
        )
        .expect("package");
        let summary = validate_dir(&missing, false).expect("validate");
        assert!(!summary.ok);
        let errors: Vec<(&str, &ManifestProblem)> = summary
            .issues
            .iter()
            .filter(|issue| issue.severity == IssueSeverity::Error)
            .map(|issue| (issue.path.as_str(), &issue.problem))
            .collect();
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(matches!(
            errors[0],
            (
                "/contributes/hooks/0/event",
                ManifestProblem::MissingCapability { .. }
            )
        ));
        assert!(matches!(
            errors[1],
            (
                "/contributes/events/0",
                ManifestProblem::MissingCapability { .. }
            )
        ));
        // The manifest parsed, so the summary still has its id and hashes.
        assert_eq!(summary.id.as_deref(), Some("acme.board"));
        assert!(summary.content_sha256.is_some());

        // An unknown capability: "needs a newer Codeg" at its index.
        let unknown = temp.path().join("unknown");
        let mut manifest = minimal_manifest_json("acme.board");
        manifest["capabilities"] = json!(["notify", "teleport:write"]);
        // Written as is: `write_package` would refuse the manifest it holds.
        fs::create_dir_all(&unknown).expect("package dir");
        fs::write(
            unknown.join(MANIFEST_FILE_NAME),
            serde_json::to_vec_pretty(&manifest).expect("manifest json"),
        )
        .expect("manifest");
        let summary = validate_dir(&unknown, false).expect("validate");
        assert!(!summary.ok);
        assert_eq!(summary.issues.len(), 1, "{:?}", summary.issues);
        assert_eq!(summary.issues[0].path, "/capabilities/1");
        assert!(matches!(
            summary.issues[0].problem,
            ManifestProblem::NeedsNewerCodeg { .. }
        ));
        assert!(summary.id.is_none());

        let args = ValidateArgs {
            dir: unknown,
            official: false,
            json: true,
        };
        assert_eq!(run(&GlobalArgs::default(), &args).expect("run"), 1);
    }

    #[test]
    fn validate_prints_hash_grants_and_fingerprint() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manifest = write_code_package(temp.path(), "acme.board").expect("package");
        let summary = validate_dir(temp.path(), false).expect("validate");
        assert!(summary.ok, "{:?}", summary.issues);
        assert_eq!(summary.id.as_deref(), Some("acme.board"));
        assert_eq!(summary.version.as_deref(), Some("1.0.0"));

        let content = hash_tree(temp.path()).expect("tree hash");
        let grants = manifest.grants();
        assert_eq!(summary.content_sha256.as_ref(), Some(&content));
        assert_eq!(summary.grants.as_ref(), Some(&grants));
        assert_eq!(
            summary.consent_sha256,
            Some(consent_sha256(&grants, &content))
        );

        // A declarative package's fingerprint is its grants alone.
        let declarative = temp.path().join("declarative");
        let manifest = write_minimal_package(&declarative, "acme.plain").expect("package");
        let summary = validate_dir(&declarative, false).expect("validate");
        assert!(summary.ok, "{:?}", summary.issues);
        assert_eq!(
            summary.consent_sha256,
            Some(grants_sha256(&manifest.grants()))
        );

        let json = serde_json::to_value(&summary).expect("summary serializes");
        for key in [
            "id",
            "version",
            "ok",
            "issues",
            "contentSha256",
            "grants",
            "consentSha256",
            "methodProblems",
        ] {
            assert!(json.get(key).is_some(), "{key}");
        }
    }

    #[test]
    fn validate_official_applies_size_limits() {
        let temp = tempfile::tempdir().expect("tempdir");
        write_minimal_package(temp.path(), "acme.many").expect("package");
        let files = temp.path().join("files");
        fs::create_dir_all(&files).expect("dir");
        for index in 0..2001 {
            fs::write(files.join(format!("f{index}.txt")), b"x").expect("file");
        }
        let self_installed = validate_dir(temp.path(), false).expect("validate");
        assert!(self_installed.ok, "{:?}", self_installed.issues);

        let official = validate_dir(temp.path(), true).expect("validate");
        assert!(!official.ok);
        assert!(official
            .issues
            .iter()
            .any(|issue| matches!(issue.problem, ManifestProblem::TooManyFiles { .. })));
        assert_eq!(official.content_sha256, self_installed.content_sha256);
    }

    #[test]
    fn validate_flags_unknown_host_methods() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bundle = b"\"use strict\";\n\
            async function main(codeg) {\n\
              await codeg.call(\"conversations/nope\", {});\n\
              await codeg.tasks.create({ title: \"x\" });\n\
              await codeg.conversations.list({});\n\
              codeg.settings.onDidChange(() => {});\n\
              await frame.call(\"ui/setPageAction\", { id: \"refresh\", badge: 2 });\n\
              await frame.ui.openUrl({ url: \"https://example.com\" });\n\
            }\n";
        let table = b"const HOST_METHODS = [\"tasks/create\", \"conversations/bogus\", 'automations/zap'];\n\
            const names = HOST_METHODS.map((name) => name.split(\"/\"));\n";
        let mut manifest = code_manifest_json("acme.board");
        manifest["capabilities"] = json!(["conversations:read"]);
        write_package(
            temp.path(),
            &manifest,
            &[
                ("dist/index.js", bundle.as_slice()),
                ("dist/sdk.mjs", table.as_slice()),
                (
                    "node_modules/x/index.js",
                    b"codeg.call(\"conversations/ignored\")\n".as_slice(),
                ),
            ],
        )
        .expect("package");

        let summary = validate_dir(temp.path(), false).expect("validate");
        // A hint only: the package itself is valid.
        assert!(summary.ok, "{:?}", summary.issues);
        assert_eq!(
            summary.method_problems,
            vec![
                "conversations/nope: unknown to this Codeg".to_owned(),
                "tasks/create: needs tasks:write".to_owned(),
            ]
        );
    }

    #[test]
    fn validate_points_at_dist_when_the_manifest_is_there() {
        let temp = tempfile::tempdir().expect("tempdir");
        write_minimal_package(&temp.path().join("dist"), "acme.board").expect("package");
        let summary = validate_dir(temp.path(), false).expect("validate");
        assert!(!summary.ok);
        let missing = summary
            .issues
            .iter()
            .find(|issue| issue.problem == ManifestProblem::ManifestMissing)
            .expect("manifestMissing");
        assert!(missing.message.contains("dist"), "{}", missing.message);
        assert_eq!(
            run(
                &GlobalArgs::default(),
                &ValidateArgs {
                    dir: temp.path().to_path_buf(),
                    official: false,
                    json: false,
                },
            )
            .expect("run"),
            1
        );
    }

    #[test]
    fn validate_method_calls_reads_only_calls() {
        let namespaces: BTreeSet<&'static str> =
            ["conversations", "tasks", "settings"].into_iter().collect();
        let found = method_calls(
            "a.call('tasks/get'); b.notify(`tasks/x`); c.call(`tasks/${n}`); \
             d.call(name); e.tasks .start(); f.tasks.cancel (1); g.other.thing(); \
             h.call(\"frame/resize\"); \"conversations/list\"; i.settings.get({}); \
             (await c.tasks.list()).tasks.filter(x); r[0].tasks.map(y); \
             codeg?.tasks.start(); codeg\n  .conversations.get(1)",
            &namespaces,
        );
        let found: Vec<&str> = found.iter().map(String::as_str).collect();
        assert_eq!(
            found,
            vec![
                "conversations/get",
                "settings/get",
                "tasks/cancel",
                "tasks/get",
                "tasks/list",
                "tasks/start",
                "tasks/x"
            ]
        );
    }
}
