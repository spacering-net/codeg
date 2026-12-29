//! Which codex a Codex session runs, and the "judge" that asks that codex
//! whether it accepts a catalog.
//!
//! codeg writes `model_catalog_json` for codex to load, and a single field
//! codex cannot parse makes it reject the whole file — every model then
//! vanishes and codex refuses to open a session. So anything codeg publishes
//! is checked by the codex that will read it, never by a schema codeg mirrors
//! (that would drift on every codex release).
//!
//! The codex is the one the driver launches for the default Codex account
//! ([`crate::acp::native_cli`]): codeg publishes into that account's
//! `CODEX_HOME`. Its version is asked each time rather than remembered: a
//! version manager's shim stays the same file when it is pointed at another
//! codex.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::acp::native_cli;
use crate::models::agent::AgentType;
use crate::runtime_store::{probe_version, Cli, VersionProbe};

/// Upper bound on each codex subprocess the judge or the catalog reader runs.
pub const CODEX_SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(15);

/// One codex runtime: the codex a launch would run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexRuntime {
    /// Its version, or the one codeg is tested with when it could not be
    /// read.
    pub version: String,
    /// Whether `version` is what the program printed. An unconfirmed runtime
    /// never makes a snapshot count as fresh for a confirmed version, and
    /// never reads as "the runtime changed".
    pub confirmed: bool,
    /// The codex itself. `None` when none is installed, which is also when
    /// nothing can be judged.
    pub program: Option<PathBuf>,
}

impl CodexRuntime {
    fn fallback() -> Self {
        Self {
            version: Cli::Codex.tested_version().unwrap_or_default().to_string(),
            confirmed: false,
            program: None,
        }
    }

    /// This runtime as a provenance entry, when it is a real, judgeable one.
    pub fn validated_entry(&self) -> Option<ValidatedRuntime> {
        if !self.confirmed {
            return None;
        }
        let program = self.program.as_ref()?;
        Some(ValidatedRuntime {
            version: self.version.clone(),
            program: program.to_string_lossy().into_owned(),
        })
    }
}

/// A runtime that judged a published catalog, as recorded in its provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidatedRuntime {
    pub version: String,
    /// The codex that was asked. Recorded as `codexJs`, its name when this
    /// was the `codex.js` inside the codex-acp package.
    #[serde(rename = "codexJs")]
    pub program: String,
}

impl ValidatedRuntime {
    /// Whether this entry names codex-acp's `codex.js`, which no session runs
    /// any more. Such an entry counts for nothing, whatever its version: the
    /// catalog is checked again and recorded for the codex that runs now.
    pub fn is_adapters(&self) -> bool {
        Path::new(&self.program)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("js"))
    }

    /// Ask this entry's codex again before it is trusted: one upgraded in
    /// place reports its new version, and one no longer on disk (or codex-acp's)
    /// is gone (`None`).
    pub async fn refreshed(&self) -> Option<ValidatedRuntime> {
        if self.is_adapters() {
            return None;
        }
        let version = version_of(Path::new(&self.program)).await?;
        Some(ValidatedRuntime {
            version,
            program: self.program.clone(),
        })
    }
}

/// The version `program` prints, when it runs and prints one.
async fn version_of(program: &Path) -> Option<String> {
    match probe_version(Cli::Codex, program, &[], None, false).await {
        VersionProbe::Version(version) => Some(version),
        VersionProbe::Unreadable(what) | VersionProbe::Failed(what) => {
            tracing::debug!(target: "codeg_lib::acp::codex_runtime", "[codex-catalog] no version from {}: {what}", program.display());
            None
        }
    }
}

/// The codex a Codex launch would run right now.
pub async fn current() -> CodexRuntime {
    #[cfg(test)]
    if let Some(runtime) = test_hooks::runtime() {
        return runtime;
    }
    match native_cli::default_program(AgentType::Codex).await {
        Some(program) => runtime_at(program).await,
        None => CodexRuntime::fallback(),
    }
}

/// The runtime `program` is. A codex that prints no version still runs: it
/// can be asked, just not trusted as a version.
async fn runtime_at(program: PathBuf) -> CodexRuntime {
    match version_of(&program).await {
        Some(version) => CodexRuntime {
            version,
            confirmed: true,
            program: Some(program),
        },
        None => CodexRuntime {
            program: Some(program),
            ..CodexRuntime::fallback()
        },
    }
}

/// Why the judge did not accept a catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JudgeError {
    /// No codex to ask.
    NotInstalled,
    /// codex refused the file; carries codex's own words.
    Rejected(String),
    /// codex accepted the file but printed a different number of models,
    /// i.e. it dropped some.
    CountMismatch {
        expected: usize,
        got: usize,
    },
    Timeout,
    Io(String),
}

impl std::fmt::Display for JudgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JudgeError::NotInstalled => write!(f, "codex is not installed"),
            JudgeError::Rejected(msg) => write!(f, "codex rejected the catalog: {msg}"),
            JudgeError::CountMismatch { expected, got } => {
                write!(f, "codex loaded {got} of the catalog's {expected} models")
            }
            JudgeError::Timeout => write!(f, "codex did not answer in time"),
            JudgeError::Io(msg) => write!(f, "{msg}"),
        }
    }
}

fn oracle_dir() -> PathBuf {
    crate::paths::codeg_home_dir()
        .join("cache")
        .join("codex")
        .join("oracle")
}

/// Ask the codex at `program` whether it loads `catalog` as a
/// `model_catalog_json`.
///
/// Runs `codex debug models -c model_catalog_json="<file>"` — the static
/// loader codex itself uses for that key — with `CODEX_HOME` pointed at an
/// empty directory so the user's own config.toml cannot interfere. Accepted
/// means exit 0 **and** as many models printed as went in. codex prints the
/// catalog re-serialized, not byte for byte, so only the count is compared.
///
/// What it does not check — auth filtering, and the URL loader's slug, size
/// and redirect rules — the callers check themselves.
pub async fn judge(program: &Path, catalog: &[u8]) -> Result<usize, JudgeError> {
    #[cfg(test)]
    if let Some(verdict) = test_hooks::judge(program, catalog) {
        return verdict;
    }
    judge_in(&oracle_dir(), program, catalog).await
}

/// [`judge`], with its passing files under `dir`.
async fn judge_in(dir: &Path, program: &Path, catalog: &[u8]) -> Result<usize, JudgeError> {
    let expected = serde_json::from_slice::<serde_json::Value>(catalog)
        .ok()
        .as_ref()
        .and_then(|v| v.get("models"))
        .and_then(serde_json::Value::as_array)
        .map(Vec::len)
        .ok_or_else(|| JudgeError::Rejected("the catalog has no models array".into()))?;
    if !program.is_file() {
        return Err(JudgeError::NotInstalled);
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let file = dir.join(format!("catalog-{id}.json"));
    let home = dir.join(format!("home-{id}"));
    let write = {
        let (file, home, bytes) = (file.clone(), home.clone(), catalog.to_vec());
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            std::fs::create_dir_all(&home)?;
            std::fs::write(&file, bytes)
        })
        .await
    };
    match write {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(JudgeError::Io(format!("write judge file: {e}"))),
        Err(e) => return Err(JudgeError::Io(format!("write judge file: {e}"))),
    }
    let result = run_judge(program, &file, &home, expected).await;
    let _ = tokio::fs::remove_file(&file).await;
    let _ = tokio::fs::remove_dir_all(&home).await;
    result
}

async fn run_judge(
    program: &Path,
    file: &Path,
    home: &Path,
    expected: usize,
) -> Result<usize, JudgeError> {
    // A TOML basic string, escaped the way codex's `-c` parser reads it, so
    // a Windows path's backslashes survive.
    let value = toml_edit::Value::from(file.to_string_lossy().into_owned()).to_string();
    let mut cmd = crate::process::tokio_command(program);
    cmd.arg("debug")
        .arg("models")
        .arg("-c")
        .arg(format!("model_catalog_json={}", value.trim()))
        .env("CODEX_HOME", home)
        .kill_on_drop(true);
    let output = match tokio::time::timeout(CODEX_SUBPROCESS_TIMEOUT, cmd.output()).await {
        Err(_) => return Err(JudgeError::Timeout),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(JudgeError::NotInstalled)
        }
        Ok(Err(e)) => return Err(JudgeError::Io(format!("run codex: {e}"))),
        Ok(Ok(output)) => output,
    };
    if !output.status.success() {
        return Err(JudgeError::Rejected(codex_complaint(&output.stderr)));
    }
    let got = serde_json::from_slice::<serde_json::Value>(&output.stdout)
        .ok()
        .as_ref()
        .and_then(|v| v.get("models"))
        .and_then(serde_json::Value::as_array)
        .map(Vec::len)
        .ok_or_else(|| JudgeError::Rejected("codex printed no catalog".into()))?;
    if got != expected {
        return Err(JudgeError::CountMismatch { expected, got });
    }
    Ok(got)
}

/// The useful part of codex's stderr: its last non-blank lines, bounded.
fn codex_complaint(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let tail = lines
        .iter()
        .rev()
        .take(3)
        .rev()
        .copied()
        .collect::<Vec<_>>()
        .join(" ");
    let mut out: String = tail.chars().take(500).collect();
    if out.is_empty() {
        out = "codex exited with an error".into();
    }
    out
}

/// Run `<program> debug models --bundled`: the official catalog compiled into
/// this codex, in file order.
pub async fn bundled_catalog_output(program: &Path) -> Option<String> {
    let mut cmd = crate::process::tokio_command(program);
    cmd.arg("debug")
        .arg("models")
        .arg("--bundled")
        .kill_on_drop(true);
    let output = tokio::time::timeout(CODEX_SUBPROCESS_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Remove judge leftovers a crashed run left behind. Best-effort.
pub fn sweep_oracle_dir() {
    let dir = oracle_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let cutoff = SystemTime::now() - Duration::from_secs(10 * 60);
    for entry in entries.flatten() {
        let path = entry.path();
        let old = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .is_some_and(|m| m < cutoff);
        if !old {
            continue;
        }
        if path.is_dir() {
            let _ = std::fs::remove_dir_all(&path);
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Stand-ins for the machine's own codex, per test thread: a test that sets
/// none finds no codex installed.
#[cfg(test)]
pub mod test_hooks {
    use super::*;
    use std::cell::RefCell;

    type JudgeFn = Box<dyn Fn(&Path, &[u8]) -> Result<usize, JudgeError>>;

    thread_local! {
        static RUNTIME: RefCell<Option<CodexRuntime>> = const { RefCell::new(None) };
        static JUDGE: RefCell<Option<JudgeFn>> = const { RefCell::new(None) };
    }

    pub fn set_runtime(runtime: Option<CodexRuntime>) {
        RUNTIME.with(|r| *r.borrow_mut() = runtime);
    }

    pub fn set_judge(judge: Option<JudgeFn>) {
        JUDGE.with(|j| *j.borrow_mut() = judge);
    }

    pub(super) fn runtime() -> Option<CodexRuntime> {
        RUNTIME.with(|r| r.borrow().clone())
    }

    pub(super) fn judge(program: &Path, catalog: &[u8]) -> Option<Result<usize, JudgeError>> {
        JUDGE.with(|j| j.borrow().as_ref().map(|f| f(program, catalog)))
    }

    /// A confirmed runtime of `version` whose codex is `program` (need not
    /// exist).
    pub fn runtime_of(version: &str, program: &str) -> CodexRuntime {
        CodexRuntime {
            version: version.to_string(),
            confirmed: true,
            program: Some(PathBuf::from(program)),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A codex at `<dir>/codex` that prints `version` and answers
    /// `debug models` with two models: `--bundled` as the compiled-in
    /// catalog, else the file it is given, which it only loads from an empty
    /// `CODEX_HOME`.
    #[cfg(unix)]
    pub fn fake_codex(dir: &Path, version: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let program = dir.join("codex");
        crate::process::write_test_script(
            &program,
            &format!(
                r#"#!/bin/sh
case "$*" in
  --version) echo "codex-cli {version}" ;;
  "debug models --bundled") echo '{{"models":[{{"slug":"a"}},{{"slug":"b"}}]}}' ;;
  "debug models -c model_catalog_json="*)
    if [ -n "$(ls -A "$CODEX_HOME")" ]; then echo "home is not empty" >&2; exit 1; fi
    file=${{4#model_catalog_json=\"}}
    file=${{file%\"}}
    if grep -q bogus "$file"; then echo "unknown variant bogus" >&2; exit 1; fi
    echo '{{"models":[{{"slug":"a"}},{{"slug":"b"}}]}}' ;;
  *) echo "unexpected: $*" >&2; exit 2 ;;
esac
"#
            ),
        );
        program
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_native_codex_is_a_runtime_of_the_version_it_prints() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_codex(dir.path(), "0.179.0");
        let runtime = runtime_at(program.clone()).await;
        assert_eq!(runtime.version, "0.179.0");
        assert!(runtime.confirmed);
        assert_eq!(runtime.program.as_deref(), Some(program.as_path()));
        let entry = runtime.validated_entry().unwrap();
        assert_eq!(entry.program, program.to_string_lossy());

        // Asked again each time: the same file may run another codex.
        fake_codex(dir.path(), "0.180.0");
        assert_eq!(runtime_at(program).await.version, "0.180.0");
    }

    /// A codex whose version cannot be read can still judge, but is never
    /// recorded as the runtime.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_codex_without_a_readable_version_is_asked_but_never_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_codex(dir.path(), "nightly");
        let runtime = runtime_at(program.clone()).await;
        assert!(!runtime.confirmed);
        assert_eq!(Some(runtime.version.as_str()), Cli::Codex.tested_version());
        assert_eq!(runtime.program, Some(program));
        assert!(runtime.validated_entry().is_none());
    }

    #[tokio::test]
    async fn no_codex_is_an_unconfirmed_runtime_nothing_can_be_asked_of() {
        test_hooks::set_runtime(None);
        let runtime = current().await;
        assert!(!runtime.confirmed);
        assert!(runtime.program.is_none());
        assert!(runtime.validated_entry().is_none());
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            judge_in(
                dir.path(),
                &dir.path().join("codex"),
                br#"{"models":[{}]}"#
            )
            .await,
            Err(JudgeError::NotInstalled)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_native_codex_judges_a_catalog_and_prints_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_codex(dir.path(), "0.179.0");
        let oracle = dir.path().join("oracle");
        let ask = |catalog: &'static [u8]| judge_in(&oracle, &program, catalog);
        assert_eq!(
            ask(br#"{"models":[{"slug":"a"},{"slug":"b"}]}"#).await,
            Ok(2)
        );
        assert_eq!(
            ask(br#"{"models":[{"slug":"a"}]}"#).await,
            Err(JudgeError::CountMismatch {
                expected: 1,
                got: 2
            })
        );
        assert!(matches!(
            ask(br#"{"models":[{"slug":"bogus"},{}]}"#).await,
            Err(JudgeError::Rejected(msg)) if msg.contains("unknown variant bogus")
        ));
        let left = std::fs::read_dir(&oracle).unwrap().count();
        assert_eq!(left, 0, "the judge leaves nothing behind");
        let printed = bundled_catalog_output(&program).await.unwrap();
        assert!(printed.contains(r#""slug":"b""#));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_validated_entry_follows_an_in_place_upgrade_and_drops_when_gone() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_codex(dir.path(), "0.160.1");
        let entry = ValidatedRuntime {
            version: "0.160.1".into(),
            program: program.to_string_lossy().into_owned(),
        };
        assert_eq!(entry.refreshed().await.unwrap().version, "0.160.1");
        fake_codex(dir.path(), "0.160.2");
        assert_eq!(entry.refreshed().await.unwrap().version, "0.160.2");
        std::fs::remove_file(&program).unwrap();
        assert!(entry.refreshed().await.is_none());
    }

    /// A record written while sessions ran codex-acp still reads, and its
    /// codex is gone even while the package is on disk.
    #[tokio::test]
    async fn an_adapters_codex_js_is_read_but_never_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let js = dir.path().join("codex.js");
        std::fs::write(&js, "// codex").unwrap();
        let entry: ValidatedRuntime = serde_json::from_value(serde_json::json!({
            "version": "0.179.0",
            "codexJs": js.to_string_lossy(),
        }))
        .unwrap();
        assert_eq!(entry.program, js.to_string_lossy());
        assert!(entry.is_adapters());
        assert!(entry.refreshed().await.is_none());
        let native = ValidatedRuntime {
            version: "0.179.0".into(),
            program: "/opt/codex".into(),
        };
        assert!(!native.is_adapters());
        assert_eq!(
            serde_json::to_value(&native).unwrap(),
            serde_json::json!({"version": "0.179.0", "codexJs": "/opt/codex"})
        );
    }

    /// Against the codex on this machine's PATH: the judge accepts the
    /// bundled catalog and refuses what codex refuses. `--ignored` only — it
    /// needs a real install.
    #[tokio::test]
    #[ignore]
    async fn the_real_judge_agrees_with_codex() {
        let program = which::which("codex").expect("codex installed");
        let good = serde_json::to_vec(&serde_json::json!({
            "models": crate::acp::codex_model_catalog::bundled_snapshot_models()
        }))
        .unwrap();
        assert_eq!(judge(&program, &good).await.unwrap(), 11);
        assert!(matches!(
            judge(&program, br#"{"models":[]}"#).await,
            Err(JudgeError::Rejected(msg)) if msg.contains("at least one model")
        ));
        let mut models = crate::acp::codex_model_catalog::bundled_snapshot_models();
        models[0]["shell_type"] = serde_json::json!("bogus");
        let bad = serde_json::to_vec(&serde_json::json!({ "models": models })).unwrap();
        assert!(matches!(
            judge(&program, &bad).await,
            Err(JudgeError::Rejected(msg)) if msg.contains("bogus")
        ));
    }

    #[test]
    fn complaint_keeps_the_last_lines_bounded() {
        let msg =
            codex_complaint(b"\nwarn: x\nError: unknown variant `bogus`, expected one of\n\n");
        assert_eq!(
            msg,
            "warn: x Error: unknown variant `bogus`, expected one of"
        );
        assert_eq!(codex_complaint(b"  \n"), "codex exited with an error");
        assert!(codex_complaint("é".repeat(2000).as_bytes()).chars().count() <= 500);
    }
}
