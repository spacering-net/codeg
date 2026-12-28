//! Fixture folders under a temporary directory, fixture bytes for the
//! network, shell scripts standing in for the CLIs (Unix). Nothing here reads
//! the real home folder or the network.

// The tests that run scripts are Unix-only; on Windows some helpers go
// unused.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

mod detect;
mod fetch;
mod install;
mod openpgp;
mod parsing;
mod remembered;
mod store;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::Utc;

use super::install::sha256_bytes;
use super::store::{RECEIPT_FILE, REFUSE_WRITES_TO};
use super::*;

/// Serves fixture bytes by URL; anything else is a 404. Records requests.
#[derive(Default)]
pub(super) struct FakeFetch {
    files: HashMap<String, Vec<u8>>,
    requests: Mutex<Vec<String>>,
}

impl FakeFetch {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn with(mut self, url: impl Into<String>, body: impl Into<Vec<u8>>) -> Self {
        self.files.insert(url.into(), body.into());
        self
    }

    pub(super) fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl Fetch for FakeFetch {
    async fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, FetchError> {
        self.requests.lock().unwrap().push(url.to_owned());
        match self.files.get(url) {
            Some(body) if body.len() as u64 > limit => Err(FetchError::TooLarge {
                url: url.to_owned(),
                limit,
            }),
            Some(body) => Ok(body.clone()),
            None => Err(FetchError::Status {
                url: url.to_owned(),
                status: 404,
            }),
        }
    }

    async fn download(
        &self,
        url: &str,
        dest: &Path,
        _size: Option<u64>,
        progress: &(dyn Fn(Transfer) + Send + Sync),
    ) -> Result<Downloaded, FetchError> {
        let body = self.get(url, u64::MAX).await?;
        std::fs::write(dest, &body).map_err(|source| FetchError::Io {
            path: dest.to_path_buf(),
            source,
        })?;
        let size = body.len() as u64;
        progress(Transfer {
            done: size,
            total: Some(size),
            retrying: false,
        });
        Ok(Downloaded {
            size,
            resumed: false,
        })
    }
}

/// A compatibility manifest of fixed answers.
#[derive(Default)]
pub(super) struct TestCompat {
    pub broken: Vec<(Cli, String)>,
    pub supported: Vec<(Cli, String)>,
    pub tested: Option<String>,
}

impl TestCompat {
    pub(super) fn tested(version: &str) -> Self {
        Self {
            tested: Some(version.to_owned()),
            ..Self::default()
        }
    }
}

impl CompatPolicy for TestCompat {
    fn is_broken(&self, cli: Cli, version: &str) -> bool {
        self.broken
            .iter()
            .any(|(broken_cli, broken)| *broken_cli == cli && broken == version)
    }

    fn is_supported(&self, cli: Cli, version: &str) -> Option<bool> {
        self.supported
            .iter()
            .any(|(supported_cli, supported)| *supported_cli == cli && supported == version)
            .then_some(true)
    }

    fn tested_version(&self, _cli: Cli) -> Option<String> {
        self.tested.clone()
    }
}

/// The platform the fixtures are named for. Its builds are shell scripts
/// here, so the tests run the same on macOS and Linux.
pub(super) fn linux_x64() -> Platform {
    Platform {
        os: Os::Linux,
        arch: Arch::X64,
        musl: false,
    }
}

pub(super) fn linux_x64_musl() -> Platform {
    Platform {
        musl: true,
        ..linux_x64()
    }
}

/// A host with only a home folder: no PATH, no Homebrew, no apps, no
/// version managers.
pub(super) fn host(home: &Path) -> HostEnv {
    HostEnv {
        platform: linux_x64(),
        home: Some(home.to_path_buf()),
        path: Vec::new(),
        login_shell_path: Vec::new(),
        vars: BTreeMap::new(),
        homebrew_bins: Vec::new(),
        app_dirs: Vec::new(),
        version_manager_dirs: Vec::new(),
    }
}

/// What `cli --version` prints for `version`.
pub(super) fn version_line(cli: Cli, version: &str) -> String {
    match cli {
        Cli::Claude => format!("{version} (Claude Code)"),
        Cli::Codex => format!("codex-cli {version}"),
        Cli::Pi => version.to_owned(),
        Cli::OpenCode => format!("opencode v{version}"),
    }
}

/// A shell script printing `output`.
pub(super) fn script_body(output: &str) -> String {
    format!("#!/bin/sh\necho '{output}'\n")
}

/// Writes an executable script at `path` printing `output`.
#[cfg(unix)]
pub(super) fn script(path: &Path, output: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    crate::process::write_test_script(path, &script_body(output));
}

/// Writes `body` at `path` with the execute bits. Never run: a file
/// written in place can't be executed safely while tests fork (see
/// `write_test_script`).
pub(super) fn write_executable(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// A managed version, as if installed: a receipt and an executable entry
/// matching it (not run: detection trusts the receipt).
pub(super) fn fake_install(store: &RuntimeStore, cli: Cli, version: &str) -> PathBuf {
    let dir = store.version_dir(cli, version).unwrap();
    let entry = dir.join(cli.name());
    let body = script_body(&version_line(cli, version));
    write_executable(&entry, &body);
    let receipt = Receipt {
        version: version.to_owned(),
        entry: cli.name().to_owned(),
        sha256: "0".repeat(64),
        entry_sha256: sha256_bytes(body.as_bytes()),
        source: "fixture".to_owned(),
        platform: "linux-x64".to_owned(),
        signature: SignatureState::Unchecked,
        installed_at: Utc::now(),
    };
    std::fs::write(
        dir.join(RECEIPT_FILE),
        serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    entry
}

/// An npm package folder with this `package.json`.
pub(super) fn write_package(dir: &Path, manifest: serde_json::Value) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("package.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
}

/// A `.tar.gz` of `(path, body, mode)` entries.
pub(super) fn tar_gz(files: &[(&str, &[u8], u32)]) -> Vec<u8> {
    tar_gz_with_links(files, &[])
}

/// A `.tar.gz` of `(path, body, mode)` files, then `(path, target)`
/// symlinks.
pub(super) fn tar_gz_with_links(files: &[(&str, &[u8], u32)], links: &[(&str, &str)]) -> Vec<u8> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut builder = tar::Builder::new(encoder);
    for (path, body, mode) in files {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(body.len() as u64);
        header.set_mode(*mode);
        builder.append_data(&mut header, path, *body).unwrap();
    }
    for (path, target) in links {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        builder.append_link(&mut header, path, target).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}

/// Makes writes of the file `name` fail on this thread until dropped.
pub(super) struct RefuseWrites;

impl RefuseWrites {
    pub(super) fn to(name: &str) -> Self {
        REFUSE_WRITES_TO.with(|refused| *refused.borrow_mut() = Some(name.to_owned()));
        RefuseWrites
    }
}

impl Drop for RefuseWrites {
    fn drop(&mut self) {
        REFUSE_WRITES_TO.with(|refused| *refused.borrow_mut() = None);
    }
}

/// No staging, retired or moved-aside folders left under the CLI's folder.
pub(super) fn leftovers(store: &RuntimeStore, cli: Cli) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(store.cli_dir(cli)) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            [".staging-", ".retired-", ".aside-"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
        })
        .collect()
}

pub(super) fn no_progress() -> impl Fn(InstallPhase) + Send + Sync {
    |_phase: InstallPhase| {}
}
