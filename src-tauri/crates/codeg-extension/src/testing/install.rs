//! Doubles for the install side, and helpers that write test packages.
//!
//! - [`FakeSourceRegistry`]: serves preset packages per [`SourceSpec`]:
//!   resolutions (several in a row make a drift between preview and
//!   confirm), a package directory copied into the staging directory and
//!   really inspected, failures, update answers. The installer (I0) and the
//!   index source (I5, for delegation) test against it.
//! - [`FakeGitCredentials`], [`FakeNpmRegistry`]: preset credentials.
//! - [`FakeExtensionsBackup`]: the installer's backup side for BK.
//! - [`write_package`], [`write_minimal_package`], [`write_code_package`]:
//!   a valid package directory in a few lines.
//!
//! The doubles keep their state behind `std::sync::Mutex` and never hold it
//! across an await. Helpers panic on invalid input: they are for tests only.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::error::ExtError;
use crate::install::backup::{
    BackupError, CleanupReplay, ExtensionsBackup, ExtensionsLockGuard, SnapshotEntry,
    SnapshotEntryKind, SnapshotManifest,
};
use crate::install::credentials::{
    github_api_base, CredentialError, GitCredential, GitCredentialProvider, NpmRegistryConfig,
    NpmRegistryProvider,
};
use crate::install::overrides::SourceOverrides;
use crate::install::source::{
    Integrity, ResolvedSource, SourceContext, SourceError, SourceProvenance, SourceRegistry,
    SourceSpec, StagedPackage, UpdateCheck,
};
use crate::manifest::{parse_manifest, Manifest, MANIFEST_FILE_NAME};
use crate::settings::SecretValue;
use crate::tree_hash::ExecutableBits;
use crate::unpack::{copy_dir_snapshot, UnpackOptions};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// Test packages
// ---------------------------------------------------------------------------

/// The smallest valid manifest for `id`, as JSON: format 1, version `1.0.0`,
/// any Codeg, API 1, the id as its English title.
pub fn minimal_manifest_json(id: &str) -> Value {
    json!({
        "format": 1,
        "id": id,
        "version": "1.0.0",
        "codeg": ">=0.0.0",
        "api": 1,
        "title": { "en": id }
    })
}

/// [`minimal_manifest_json`] with a Node.js runtime (`dist/index.js`): a
/// code extension.
pub fn code_manifest_json(id: &str) -> Value {
    let mut manifest = minimal_manifest_json(id);
    manifest["runtime"] = json!({ "node": ">=20", "main": "dist/index.js" });
    manifest
}

/// Writes a package into `dir` (created if missing): `codeg-extension.json`
/// from `manifest`, plus `files` (`(path, bytes)`, parents created).
/// Returns the parsed manifest; panics if it does not parse.
pub fn write_package(
    dir: &Path,
    manifest: &Value,
    files: &[(&str, &[u8])],
) -> io::Result<Manifest> {
    fs::create_dir_all(dir)?;
    let bytes = serde_json::to_vec_pretty(manifest).map_err(io::Error::other)?;
    fs::write(dir.join(MANIFEST_FILE_NAME), &bytes)?;
    for (path, content) in files {
        let target = path
            .split('/')
            .fold(dir.to_path_buf(), |acc, segment| acc.join(segment));
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(target, content)?;
    }
    Ok(parse_manifest(&bytes)
        .unwrap_or_else(|error| panic!("test manifest does not parse: {error}")))
}

/// A minimal declarative package for `id` in `dir`.
pub fn write_minimal_package(dir: &Path, id: &str) -> io::Result<Manifest> {
    write_package(dir, &minimal_manifest_json(id), &[])
}

/// A minimal code package for `id` in `dir` (with `dist/index.js`).
pub fn write_code_package(dir: &Path, id: &str) -> io::Result<Manifest> {
    write_package(
        dir,
        &code_manifest_json(id),
        &[("dist/index.js", b"process.stdin.resume();\n".as_slice())],
    )
}

/// A directory spec and its resolution, for packages served from `dir`.
pub fn dir_source(dir: &Path) -> (SourceSpec, ResolvedSource) {
    let path = dir.to_string_lossy().into_owned();
    (
        SourceSpec::Dir { path: path.clone() },
        ResolvedSource::Dir { path },
    )
}

// ---------------------------------------------------------------------------
// FakeSourceRegistry
// ---------------------------------------------------------------------------

/// A failure a fake answers with ([`SourceError`] is not `Clone`).
#[derive(Debug, Clone, PartialEq)]
pub enum FakeFailure {
    /// [`SourceError::NotFound`].
    NotFound(String),
    /// [`SourceError::Network`].
    Network(String),
    /// [`SourceError::RateLimited`].
    RateLimited(Option<u64>),
    /// [`SourceError::AuthRequired`] for the host.
    AuthRequired(String),
    /// [`SourceError::Integrity`].
    Integrity {
        /// Expected checksum.
        expected: String,
        /// Actual checksum.
        actual: String,
    },
    /// [`SourceError::Cancelled`].
    Cancelled,
    /// [`SourceError::Ext`].
    Ext(ExtError),
}

impl FakeFailure {
    /// The error this failure stands for.
    pub fn to_error(&self) -> SourceError {
        match self {
            FakeFailure::NotFound(message) => SourceError::NotFound {
                message: message.clone(),
            },
            FakeFailure::Network(message) => SourceError::Network {
                message: message.clone(),
            },
            FakeFailure::RateLimited(retry_after_secs) => SourceError::RateLimited {
                retry_after_secs: *retry_after_secs,
                message: "rate limited (fake)".to_owned(),
            },
            FakeFailure::AuthRequired(host) => SourceError::AuthRequired {
                host: host.clone(),
                hint: None,
            },
            FakeFailure::Integrity { expected, actual } => SourceError::Integrity {
                expected: expected.clone(),
                actual: actual.clone(),
            },
            FakeFailure::Cancelled => SourceError::Cancelled,
            FakeFailure::Ext(error) => error.clone().into(),
        }
    }
}

/// What a [`FakeSourceRegistry`] serves for one spec.
#[derive(Debug, Clone)]
pub struct FakePackage {
    /// The spec it answers.
    pub spec: SourceSpec,
    /// Answers to `resolve`, used in order; the last one repeats.
    pub resolutions: Vec<ResolvedSource>,
    /// The package directory copied into the staging directory on `fetch`.
    pub package_dir: PathBuf,
    /// What `fetch` reports as checked.
    pub integrity: Integrity,
    /// Makes `resolve` fail.
    pub resolve_failure: Option<FakeFailure>,
    /// Makes `fetch` fail.
    pub fetch_failure: Option<FakeFailure>,
    /// What `check_update` answers.
    pub update: UpdateCheck,
}

impl FakePackage {
    /// Serves `package_dir` for `spec`, always resolving to `resolved`.
    pub fn new(
        spec: SourceSpec,
        resolved: ResolvedSource,
        package_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            spec,
            resolutions: vec![resolved],
            package_dir: package_dir.into(),
            integrity: Integrity::LocalCopy,
            resolve_failure: None,
            fetch_failure: None,
            update: UpdateCheck::UpToDate,
        }
    }
}

/// A call a [`FakeSourceRegistry`] received.
#[derive(Debug, Clone, PartialEq)]
pub enum SourceCall {
    /// `resolve`.
    Resolve(SourceSpec),
    /// `fetch`.
    Fetch {
        /// The spec.
        spec: SourceSpec,
        /// The resolution passed in.
        resolved: ResolvedSource,
        /// The staging directory given.
        staging: PathBuf,
    },
    /// `check_update`.
    CheckUpdate(SourceProvenance),
}

#[derive(Default)]
struct RegistryState {
    packages: Vec<FakePackage>,
    calls: Vec<SourceCall>,
}

/// A programmable [`SourceRegistry`].
#[derive(Default)]
pub struct FakeSourceRegistry {
    state: Mutex<RegistryState>,
}

impl FakeSourceRegistry {
    /// Serves nothing yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Serves `package` (replacing one for the same spec).
    pub fn serve(&self, package: FakePackage) {
        let mut state = lock(&self.state);
        state
            .packages
            .retain(|existing| existing.spec != package.spec);
        state.packages.push(package);
    }

    /// Serves `package_dir` for `spec`, resolving to `resolved`.
    pub fn serve_dir(
        &self,
        spec: SourceSpec,
        resolved: ResolvedSource,
        package_dir: impl Into<PathBuf>,
    ) {
        self.serve(FakePackage::new(spec, resolved, package_dir));
    }

    fn with_package(&self, spec: &SourceSpec, change: impl FnOnce(&mut FakePackage)) {
        let mut state = lock(&self.state);
        if let Some(package) = state.packages.iter_mut().find(|p| &p.spec == spec) {
            change(package);
        }
    }

    /// The next `resolve` after the current answer returns `moved` (a drift
    /// between preview and confirm).
    pub fn drift(&self, spec: &SourceSpec, moved: ResolvedSource) {
        self.with_package(spec, |package| package.resolutions.push(moved));
    }

    /// Makes `resolve` of `spec` fail.
    pub fn fail_resolve(&self, spec: &SourceSpec, failure: FakeFailure) {
        self.with_package(spec, |package| package.resolve_failure = Some(failure));
    }

    /// Makes `fetch` of `spec` fail.
    pub fn fail_fetch(&self, spec: &SourceSpec, failure: FakeFailure) {
        self.with_package(spec, |package| package.fetch_failure = Some(failure));
    }

    /// What `check_update` answers for `spec`.
    pub fn set_update(&self, spec: &SourceSpec, update: UpdateCheck) {
        self.with_package(spec, |package| package.update = update);
    }

    /// Every call so far.
    pub fn calls(&self) -> Vec<SourceCall> {
        lock(&self.state).calls.clone()
    }
}

fn not_served(spec: &SourceSpec) -> SourceError {
    SourceError::NotFound {
        message: format!("the fake registry serves nothing for {spec}"),
    }
}

#[async_trait]
impl SourceRegistry for FakeSourceRegistry {
    async fn resolve(
        &self,
        spec: &SourceSpec,
        _ctx: &SourceContext,
    ) -> Result<ResolvedSource, SourceError> {
        let mut state = lock(&self.state);
        state.calls.push(SourceCall::Resolve(spec.clone()));
        let package = state
            .packages
            .iter_mut()
            .find(|package| &package.spec == spec)
            .ok_or_else(|| not_served(spec))?;
        if let Some(failure) = &package.resolve_failure {
            return Err(failure.to_error());
        }
        if package.resolutions.len() > 1 {
            Ok(package.resolutions.remove(0))
        } else {
            package
                .resolutions
                .first()
                .cloned()
                .ok_or_else(|| not_served(spec))
        }
    }

    async fn fetch(
        &self,
        spec: &SourceSpec,
        resolved: &ResolvedSource,
        staging: &Path,
        ctx: &SourceContext,
    ) -> Result<StagedPackage, SourceError> {
        let (package_dir, integrity) = {
            let mut state = lock(&self.state);
            state.calls.push(SourceCall::Fetch {
                spec: spec.clone(),
                resolved: resolved.clone(),
                staging: staging.to_path_buf(),
            });
            let package = state
                .packages
                .iter()
                .find(|package| &package.spec == spec)
                .ok_or_else(|| not_served(spec))?;
            if let Some(failure) = &package.fetch_failure {
                return Err(failure.to_error());
            }
            (package.package_dir.clone(), package.integrity.clone())
        };
        if ctx.cancel.is_cancelled() {
            return Err(SourceError::Cancelled);
        }
        let report = copy_dir_snapshot(
            &package_dir,
            staging,
            &UnpackOptions {
                cancel: Some(ctx.cancel.clone()),
                ..UnpackOptions::default()
            },
        )?;
        let staged = StagedPackage::inspect(
            staging,
            ExecutableBits::Listed(&report.executables),
            resolved.clone(),
            integrity,
            &ctx.host,
            &ctx.rules,
        )?;
        if let SourceSpec::Index { expect, .. } = spec {
            if !expect.matches(&staged.manifest) {
                return Err(SourceError::index_mismatch(expect, &staged.manifest));
            }
        }
        Ok(staged)
    }

    async fn check_update(
        &self,
        provenance: &SourceProvenance,
        _ctx: &SourceContext,
    ) -> Result<UpdateCheck, SourceError> {
        let mut state = lock(&self.state);
        state
            .calls
            .push(SourceCall::CheckUpdate(provenance.clone()));
        Ok(state
            .packages
            .iter()
            .find(|package| package.spec == provenance.spec)
            .map(|package| package.update.clone())
            .unwrap_or(UpdateCheck::NotChecked))
    }
}

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

/// A programmable [`GitCredentialProvider`].
#[derive(Default)]
pub struct FakeGitCredentials {
    credentials: Mutex<BTreeMap<String, GitCredential>>,
    unusable: Mutex<BTreeMap<String, String>>,
    asked: Mutex<Vec<String>>,
}

impl FakeGitCredentials {
    /// No accounts.
    pub fn new() -> Self {
        Self::default()
    }

    /// One account: `token` for `username` on `host`, with the host's
    /// default API base.
    pub fn with_token(host: &str, username: &str, token: &str) -> Self {
        let fake = Self::new();
        fake.insert(GitCredential {
            host: host.to_ascii_lowercase(),
            api_base: github_api_base(host, &SourceOverrides::default()),
            username: username.to_owned(),
            token: SecretValue::new(token),
        });
        fake
    }

    /// Adds or replaces the account of `credential.host`.
    pub fn insert(&self, credential: GitCredential) {
        lock(&self.credentials).insert(credential.host.clone(), credential);
    }

    /// Makes `host`'s account unusable (its token cannot be read).
    pub fn make_unusable(&self, host: &str, message: &str) {
        lock(&self.unusable).insert(host.to_ascii_lowercase(), message.to_owned());
    }

    /// The hosts asked so far, in order.
    pub fn asked(&self) -> Vec<String> {
        lock(&self.asked).clone()
    }
}

#[async_trait]
impl GitCredentialProvider for FakeGitCredentials {
    async fn credential_for(&self, host: &str) -> Result<Option<GitCredential>, CredentialError> {
        let host = host.to_ascii_lowercase();
        lock(&self.asked).push(host.clone());
        if let Some(message) = lock(&self.unusable).get(&host) {
            return Err(CredentialError::Unusable {
                host,
                message: message.clone(),
            });
        }
        Ok(lock(&self.credentials).get(&host).cloned())
    }
}

/// A preset [`NpmRegistryProvider`].
pub struct FakeNpmRegistry {
    config: Mutex<NpmRegistryConfig>,
}

impl FakeNpmRegistry {
    /// The registry at `url`, with an optional token.
    pub fn new(url: &str, token: Option<&str>) -> Self {
        Self {
            config: Mutex::new(NpmRegistryConfig {
                url: url.trim_end_matches('/').to_owned(),
                token: token.map(SecretValue::new),
            }),
        }
    }

    /// Changes the registry answered from now on.
    pub fn set(&self, config: NpmRegistryConfig) {
        *lock(&self.config) = config;
    }
}

#[async_trait]
impl NpmRegistryProvider for FakeNpmRegistry {
    async fn registry(&self) -> Result<NpmRegistryConfig, CredentialError> {
        Ok(lock(&self.config).clone())
    }
}

// ---------------------------------------------------------------------------
// Backup
// ---------------------------------------------------------------------------

/// A call a [`FakeExtensionsBackup`] received.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupCall {
    /// `lock_blocking`.
    Lock,
    /// `snapshot_manifest`.
    Snapshot,
    /// `replay_cleanup`.
    ReplayCleanup,
}

struct HeldLock(Arc<AtomicUsize>);

impl Drop for HeldLock {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A programmable [`ExtensionsBackup`]: a lock that counts its holders,
/// a preset snapshot manifest (by default the records file and every
/// directory under `installs/`, `data/` except `data/dev`, and `settings/`
/// except `settings/dev` that exists under the root), a preset cleanup replay.
pub struct FakeExtensionsBackup {
    root: PathBuf,
    held: Arc<AtomicUsize>,
    busy: AtomicBool,
    manifest: Mutex<Option<SnapshotManifest>>,
    replay: Mutex<CleanupReplay>,
    calls: Mutex<Vec<BackupCall>>,
}

impl FakeExtensionsBackup {
    /// A backup side for the extensions root `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            held: Arc::new(AtomicUsize::new(0)),
            busy: AtomicBool::new(false),
            manifest: Mutex::new(None),
            replay: Mutex::new(CleanupReplay::default()),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Makes `lock_blocking` answer [`BackupError::Busy`] (or not).
    pub fn set_busy(&self, busy: bool) {
        self.busy.store(busy, Ordering::SeqCst);
    }

    /// Presets the snapshot manifest.
    pub fn set_snapshot(&self, manifest: SnapshotManifest) {
        *lock(&self.manifest) = Some(manifest);
    }

    /// Presets the cleanup replay's result.
    pub fn set_replay(&self, replay: CleanupReplay) {
        *lock(&self.replay) = replay;
    }

    /// Whether a guard is held now.
    pub fn is_locked(&self) -> bool {
        self.held.load(Ordering::SeqCst) > 0
    }

    /// Every call so far.
    pub fn calls(&self) -> Vec<BackupCall> {
        lock(&self.calls).clone()
    }

    fn default_manifest(&self) -> SnapshotManifest {
        let mut entries = Vec::new();
        if self.root.join("records.json").is_file() {
            entries.push(SnapshotEntry {
                path: "records.json".to_owned(),
                kind: SnapshotEntryKind::File,
                private: false,
            });
        }
        for (top, private) in [("installs", false), ("data", true), ("settings", false)] {
            let Ok(listing) = fs::read_dir(self.root.join(top)) else {
                continue;
            };
            let mut names: Vec<String> = listing
                .filter_map(Result::ok)
                .filter(|item| item.path().is_dir())
                .map(|item| item.file_name().to_string_lossy().into_owned())
                .filter(|name| name != "dev")
                .collect();
            names.sort();
            for name in names {
                entries.push(SnapshotEntry {
                    path: format!("{top}/{name}"),
                    kind: SnapshotEntryKind::Directory,
                    private,
                });
            }
        }
        SnapshotManifest {
            root: self.root.clone(),
            entries,
        }
    }
}

impl ExtensionsBackup for FakeExtensionsBackup {
    fn extensions_root(&self) -> PathBuf {
        self.root.clone()
    }

    fn lock_blocking(&self, _wait: Duration) -> Result<ExtensionsLockGuard, BackupError> {
        lock(&self.calls).push(BackupCall::Lock);
        if self.busy.load(Ordering::SeqCst) {
            return Err(BackupError::Busy);
        }
        self.held.fetch_add(1, Ordering::SeqCst);
        Ok(ExtensionsLockGuard::new(HeldLock(self.held.clone())))
    }

    fn snapshot_manifest(
        &self,
        _guard: &ExtensionsLockGuard,
    ) -> Result<SnapshotManifest, BackupError> {
        lock(&self.calls).push(BackupCall::Snapshot);
        let preset = lock(&self.manifest).clone();
        Ok(preset.unwrap_or_else(|| self.default_manifest()))
    }

    fn replay_cleanup(&self) -> Result<CleanupReplay, BackupError> {
        lock(&self.calls).push(BackupCall::ReplayCleanup);
        Ok(lock(&self.replay).clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::source::IndexExpectation;
    use crate::manifest::PackageVersion;
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn fake_registry_serves_stages_and_drifts() {
        let package = tempfile::tempdir().expect("tempdir");
        write_code_package(package.path(), "acme.board").expect("package");
        let (spec, resolved) = dir_source(package.path());
        let registry = FakeSourceRegistry::new();
        registry.serve_dir(spec.clone(), resolved.clone(), package.path());
        let moved = ResolvedSource::Dir {
            path: "/elsewhere".to_owned(),
        };
        registry.drift(&spec, moved.clone());

        let ctx = SourceContext::new(CancellationToken::new());
        assert_eq!(
            registry.resolve(&spec, &ctx).await.expect("resolve"),
            resolved
        );
        assert_eq!(registry.resolve(&spec, &ctx).await.expect("resolve"), moved);
        assert_eq!(registry.resolve(&spec, &ctx).await.expect("resolve"), moved);

        let staging_root = tempfile::tempdir().expect("tempdir");
        let staging = staging_root.path().join("op");
        let staged = registry
            .fetch(&spec, &resolved, &staging, &ctx)
            .await
            .expect("fetch");
        assert_eq!(staged.manifest.id.as_str(), "acme.board");
        assert!(staged.grants.is_code());
        assert_eq!(staged.files, 2);
        assert!(staging.join("dist/index.js").is_file());

        registry.fail_fetch(&spec, FakeFailure::Network("offline".to_owned()));
        let error = registry
            .fetch(&spec, &resolved, &staging_root.path().join("op2"), &ctx)
            .await
            .expect_err("failure");
        assert_eq!(error.code(), "network");
        assert_eq!(registry.calls().len(), 5);
    }

    #[tokio::test]
    async fn fake_registry_checks_index_expectations() {
        let package = tempfile::tempdir().expect("tempdir");
        write_minimal_package(package.path(), "acme.board").expect("package");
        let (inner, resolved) = dir_source(package.path());
        let spec = SourceSpec::Index {
            index_url: "http://127.0.0.1:1/index.json".to_owned(),
            inner: Box::new(inner),
            expect: IndexExpectation {
                id: "acme.other".parse().expect("id"),
                version: PackageVersion::new(1, 0, 0),
            },
        };
        let registry = FakeSourceRegistry::new();
        registry.serve_dir(spec.clone(), resolved.clone(), package.path());
        let ctx = SourceContext::new(CancellationToken::new());
        let staging = tempfile::tempdir().expect("tempdir");
        let error = registry
            .fetch(&spec, &resolved, &staging.path().join("op"), &ctx)
            .await
            .expect_err("mismatch");
        assert_eq!(error.code(), "indexMismatch");
    }

    #[tokio::test]
    async fn fake_credentials_and_registry() {
        let credentials = FakeGitCredentials::with_token("GitHub.com", "me", "ghp_x");
        let found = credentials
            .credential_for("github.com")
            .await
            .expect("ok")
            .expect("account");
        assert_eq!(found.username, "me");
        assert_eq!(found.api_base, "https://api.github.com");
        assert_eq!(
            credentials.credential_for("ghe.example").await.expect("ok"),
            None
        );
        credentials.make_unusable("github.com", "token missing");
        assert!(credentials.credential_for("github.com").await.is_err());
        assert_eq!(credentials.asked().len(), 3);

        let npm = FakeNpmRegistry::new("http://127.0.0.1:9/", Some("t"));
        let config = npm.registry().await.expect("config");
        assert_eq!(config.url, "http://127.0.0.1:9");
        assert_eq!(config.token.as_ref().map(SecretValue::expose), Some("t"));
    }

    #[test]
    fn fake_backup_counts_lock_holders_and_lists_a_snapshot() {
        let root = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(root.path().join("installs/acme.board")).expect("mkdir");
        fs::create_dir_all(root.path().join("data/acme.board")).expect("mkdir");
        fs::create_dir_all(root.path().join("data/dev/acme.board")).expect("mkdir");
        fs::write(root.path().join("records.json"), b"{}").expect("write");
        let backup = FakeExtensionsBackup::new(root.path());
        let guard = backup.lock_blocking(Duration::from_secs(1)).expect("lock");
        assert!(backup.is_locked());
        let manifest = backup.snapshot_manifest(&guard).expect("manifest");
        let paths: Vec<&str> = manifest.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            ["records.json", "installs/acme.board", "data/acme.board"]
        );
        assert!(manifest.entries[2].private);
        drop(guard);
        assert!(!backup.is_locked());
        backup.set_busy(true);
        assert!(matches!(
            backup.lock_blocking(Duration::from_secs(1)),
            Err(BackupError::Busy)
        ));
        assert!(backup.replay_cleanup().expect("replay").is_clean());
        assert_eq!(
            backup.calls(),
            [
                BackupCall::Lock,
                BackupCall::Snapshot,
                BackupCall::Lock,
                BackupCall::ReplayCleanup
            ]
        );
    }
}
