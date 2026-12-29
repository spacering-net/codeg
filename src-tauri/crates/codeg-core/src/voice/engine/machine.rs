//! What of this computer the engine host needs, behind a trait so that tests
//! can put another one in its place.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use codeg_protocol::speech::BackendChoice;
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Child;

use super::link::{Ended, Link, Running};
use super::lock;
use crate::db::service::app_metadata_service;
use crate::voice::types::{VoiceError, VoiceErrorCode};

/// Names the engine program, for tests and unusual installations.
const PROGRAM_ENV: &str = "CODEG_SPEECH_BIN";

/// `app_metadata` key: the [`CpuOnly`]s by model.
const CPU_ONLY_KEY: &str = "voice_input_cpu_only";

const STDERR_TAIL: usize = 4096;

#[async_trait]
pub(super) trait Machine: Send + Sync {
    async fn launch(&self, backend: BackendChoice) -> Result<Link, VoiceError>;

    /// Bytes that can be had without pushing anything else out; `None` when
    /// unknown.
    fn free_memory(&self) -> Option<u64>;

    /// Whether the engine may be the stand-in that only tests use.
    fn takes_stand_in(&self) -> bool;

    /// The engine version with which `model` was found to run on the CPU
    /// only, on the operating system as it is now.
    async fn noted_cpu_only(&self, model: &str) -> Option<String>;

    /// Note that for later runs; `None` forgets it.
    async fn note_cpu_only(&self, model: &str, version: Option<&str>);
}

// ── the program ─────────────────────────────────────────────────────────────

const PROGRAM: &str = if cfg!(windows) {
    "codeg-speech.exe"
} else {
    "codeg-speech"
};

/// Where the engine program is.
#[derive(Default)]
pub(super) struct Program {
    resource_dir: OnceLock<PathBuf>,
}

impl Program {
    pub fn set_resource_dir(&self, dir: PathBuf) {
        let _ = self.resource_dir.set(dir);
    }

    /// `CODEG_SPEECH_BIN`, else next to this program (a sidecar, a server
    /// archive, `target/<profile>`) or in the desktop's resources, else on
    /// the `PATH`.
    pub fn locate(&self) -> Option<PathBuf> {
        if let Some(named) = std::env::var_os(PROGRAM_ENV).map(PathBuf::from) {
            if is_program(&named) {
                return Some(named);
            }
        }
        let beside = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        let mut dirs = beside.iter().chain(self.resource_dir.get());
        dirs.find_map(|dir| program_in(dir))
            .or_else(|| which::which(PROGRAM).ok().filter(|path| is_program(path)))
    }
}

/// In a directory of its own, with the libraries it loads (Windows x64,
/// Linux, every server archive), or as a single file.
fn program_in(dir: &Path) -> Option<PathBuf> {
    [dir.join("codeg-speech").join(PROGRAM), dir.join(PROGRAM)]
        .into_iter()
        .find(|path| is_program(path))
}

/// An empty file is the placeholder a build without the engine leaves
/// (`build.rs`).
fn is_program(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = true;
    meta.is_file() && meta.len() > 0 && executable
}

// ── this computer ───────────────────────────────────────────────────────────

pub(super) struct LocalMachine {
    program: Arc<Program>,
    conn: DatabaseConnection,
}

impl LocalMachine {
    pub fn new(program: Arc<Program>, conn: DatabaseConnection) -> Self {
        Self { program, conn }
    }

    async fn cpu_only(&self) -> BTreeMap<String, CpuOnly> {
        let saved = app_metadata_service::get_value(&self.conn, CPU_ONLY_KEY).await;
        saved
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }
}

/// A model that failed on the graphics card and then worked on the CPU. Holds
/// until the engine or the system (and with it the drivers) is another one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CpuOnly {
    engine: String,
    system: String,
}

#[async_trait]
impl Machine for LocalMachine {
    async fn launch(&self, backend: BackendChoice) -> Result<Link, VoiceError> {
        let program = self.program.locate().ok_or_else(|| {
            VoiceError::new(
                VoiceErrorCode::EngineMissing,
                "this installation has no speech engine",
            )
        })?;
        spawn(&program, backend).await.map_err(|e| {
            VoiceError::new(
                VoiceErrorCode::EngineFailed,
                format!("{} does not start: {e}", program.display()),
            )
        })
    }

    fn free_memory(&self) -> Option<u64> {
        free_memory()
    }

    fn takes_stand_in(&self) -> bool {
        cfg!(debug_assertions)
    }

    async fn noted_cpu_only(&self, model: &str) -> Option<String> {
        let noted = self.cpu_only().await.remove(model)?;
        (noted.system == system_version()).then_some(noted.engine)
    }

    async fn note_cpu_only(&self, model: &str, version: Option<&str>) {
        let mut models = self.cpu_only().await;
        match version {
            Some(version) => {
                let note = CpuOnly {
                    engine: version.to_string(),
                    system: system_version(),
                };
                models.insert(model.to_string(), note);
            }
            None => {
                models.remove(model);
            }
        }
        let saved = match serde_json::to_string(&models) {
            Ok(json) => app_metadata_service::upsert_value(&self.conn, CPU_ONLY_KEY, &json)
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(e) = saved {
            tracing::warn!(
                target: "codeg_lib::voice::engine",
                "could not note which speech models run on the CPU: {e}"
            );
        }
    }
}

async fn spawn(program: &Path, backend: BackendChoice) -> std::io::Result<Link> {
    let mut child = crate::process::spawn_retrying_exec_busy(|| {
        let mut command = crate::process::tokio_command(program);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if backend == BackendChoice::Cpu {
            // A driver can crash just being looked for.
            command.env("TRANSCRIBE_BACKENDS", "cpu");
        }
        // Overlays and screen recorders hook themselves into every Vulkan
        // program there, and crash computing ones.
        if cfg!(windows) {
            command.env("VK_LOADER_LAYERS_DISABLE", "~implicit~");
        }
        command.spawn()
    })
    .await?;
    let missing = || std::io::Error::other("no pipe");
    let writer = child.stdin.take().ok_or_else(missing)?;
    let reader = child.stdout.take().ok_or_else(missing)?;
    let stderr = child.stderr.take().ok_or_else(missing)?;
    let tail = Arc::new(Mutex::new(Vec::new()));
    // Read to the end always: a full pipe would stop the engine.
    tokio::spawn(keep_tail(stderr, tail.clone()));
    Ok(Link {
        reader: Box::new(reader),
        writer: Box::new(writer),
        running: Arc::new(ChildProcess {
            child: Mutex::new(child),
            stderr: tail,
        }),
    })
}

async fn keep_tail(mut stderr: impl AsyncRead + Unpin, tail: Arc<Mutex<Vec<u8>>>) {
    let mut buffer = [0u8; 1024];
    while let Ok(n) = stderr.read(&mut buffer).await {
        if n == 0 {
            return;
        }
        let mut tail = lock(&tail);
        tail.extend_from_slice(&buffer[..n]);
        let excess = tail.len().saturating_sub(STDERR_TAIL);
        tail.drain(..excess);
    }
}

struct ChildProcess {
    child: Mutex<Child>,
    stderr: Arc<Mutex<Vec<u8>>>,
}

impl Running for ChildProcess {
    fn kill(&self) {
        let _ = lock(&self.child).start_kill();
    }

    fn ended(&self) -> Option<Ended> {
        match lock(&self.child).try_wait() {
            Ok(status) => status.map(|status| Ended {
                how: status.to_string(),
                killed: was_killed(status),
            }),
            Err(e) => Some(Ended {
                how: e.to_string(),
                killed: false,
            }),
        }
    }

    fn last_words(&self) -> String {
        String::from_utf8_lossy(&lock(&self.stderr)).trim().into()
    }
}

/// No crash ends in this signal; the system short of memory and people do it.
#[cfg(unix)]
fn was_killed(status: ExitStatus) -> bool {
    use std::os::unix::process::ExitStatusExt;
    matches!(status.signal(), Some(libc::SIGKILL | libc::SIGTERM))
}

/// Task Manager's "End task" exits with 1, as a failed program may.
#[cfg(not(unix))]
fn was_killed(_status: ExitStatus) -> bool {
    false
}

// ── memory ──────────────────────────────────────────────────────────────────

/// Free pages, and those that only hold what can be read again.
#[cfg(target_os = "macos")]
fn free_memory() -> Option<u64> {
    // SAFETY: plain numbers, for which all zeros is a value.
    let mut stats: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: `stats` has room for `count` integers, which is what the flavor
    // fills in.
    #[allow(deprecated)] // libc points to another crate for this one call.
    let result = unsafe {
        libc::host_statistics64(
            libc::mach_host_self(),
            libc::HOST_VM_INFO64,
            (&mut stats as *mut libc::vm_statistics64).cast(),
            &mut count,
        )
    };
    if result != libc::KERN_SUCCESS {
        return None;
    }
    // SAFETY: takes a constant, touches no memory.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let pages = u64::from(stats.free_count) + u64::from(stats.inactive_count);
    Some(pages * u64::try_from(page).ok()?)
}

/// The system's own estimate, or what the container has left.
#[cfg(target_os = "linux")]
fn free_memory() -> Option<u64> {
    let read = |path: &str| std::fs::read_to_string(path).ok();
    let system = field(&read("/proc/meminfo")?, "MemAvailable:")? * 1024;
    let container = || {
        // cgroup v2, which has this file only below its root.
        let number = |text: String| text.trim().parse::<u64>().ok();
        let limit = number(read("/sys/fs/cgroup/memory.max")?)?;
        let used = number(read("/sys/fs/cgroup/memory.current")?)?;
        let cache = field(&read("/sys/fs/cgroup/memory.stat")?, "inactive_file")?;
        Some(limit.saturating_sub(used.saturating_sub(cache)))
    };
    Some(container().map_or(system, |free| free.min(system)))
}

/// The number after `name` in a `/proc` or cgroup table.
#[cfg(any(target_os = "linux", test))]
fn field(table: &str, name: &str) -> Option<u64> {
    table.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        (words.next() == Some(name)).then(|| words.next()?.parse().ok())?
    })
}

#[cfg(windows)]
fn free_memory() -> Option<u64> {
    /// `MEMORYSTATUSEX`. `windows-sys` has it behind a feature that nothing
    /// else here needs.
    #[repr(C)]
    #[derive(Default)]
    struct MemoryStatus {
        length: u32,
        load: u32,
        total_physical: u64,
        free_physical: u64,
        total_page_file: u64,
        free_page_file: u64,
        total_virtual: u64,
        free_virtual: u64,
        free_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
    }

    let mut status = MemoryStatus {
        length: std::mem::size_of::<MemoryStatus>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` is laid out as the call expects and says its size.
    let read = unsafe { GlobalMemoryStatusEx(&mut status) } != 0;
    read.then_some(status.free_physical)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn free_memory() -> Option<u64> {
    None
}

// ── the system's version ────────────────────────────────────────────────────

/// Changes with every update of the system, which on macOS brings the
/// graphics drivers and elsewhere often comes with them.
fn system_version() -> String {
    let version = system_build().unwrap_or_else(|| "unknown".into());
    format!("{} {version}", std::env::consts::OS)
}

#[cfg(target_os = "macos")]
fn system_build() -> Option<String> {
    let mut buffer = [0u8; 64];
    let mut size: libc::size_t = buffer.len();
    // SAFETY: the name is NUL-terminated; `buffer` holds `size` bytes.
    let result = unsafe {
        libc::sysctlbyname(
            c"kern.osversion".as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return None;
    }
    let text = std::ffi::CStr::from_bytes_until_nul(&buffer).ok()?;
    Some(text.to_str().ok()?.to_string())
}

#[cfg(target_os = "linux")]
fn system_build() -> Option<String> {
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").ok()?;
    Some(release.trim().to_string())
}

#[cfg(windows)]
fn system_build() -> Option<String> {
    /// `OSVERSIONINFOW`.
    #[repr(C)]
    struct VersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }

    // Unlike `GetVersionEx`, this one does not answer by the program's
    // manifest.
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(info: *mut VersionInfo) -> i32;
    }

    let mut info = VersionInfo {
        size: std::mem::size_of::<VersionInfo>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        service_pack: [0; 128],
    };
    // SAFETY: `info` is laid out as the call expects and says its size.
    let read = unsafe { RtlGetVersion(&mut info) } == 0;
    read.then(|| format!("{}.{}.{}", info.major, info.minor, info.build))
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn system_build() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;

    fn put(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(path, mode).unwrap();
        }
    }

    #[test]
    fn the_program_is_a_file_or_in_a_directory_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(program_in(dir.path()), None);

        let single = tempfile::tempdir().unwrap();
        let program = single.path().join(PROGRAM);
        put(&program, "");
        assert_eq!(program_in(single.path()), None, "a build's placeholder");
        put(&program, "x");
        assert_eq!(program_in(single.path()), Some(program));

        let program = dir.path().join("codeg-speech").join(PROGRAM);
        put(&program, "x");
        assert_eq!(program_in(dir.path()), Some(program));
    }

    #[test]
    fn the_resource_directory_is_searched() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("codeg-speech").join(PROGRAM);
        put(&program, "x");
        let place = Program::default();
        place.set_resource_dir(dir.path().to_path_buf());
        temp_env::with_var_unset(PROGRAM_ENV, || {
            assert_eq!(place.locate(), Some(program.clone()));
        });
        let named = dir.path().join("elsewhere");
        put(&named, "x");
        temp_env::with_var(PROGRAM_ENV, Some(&named), || {
            assert_eq!(place.locate(), Some(named.clone()));
        });
    }

    #[test]
    fn memory_tables_are_read_by_name() {
        let table = "MemFree:  1 kB\nMemAvailable:   2048 kB\n";
        assert_eq!(field(table, "MemAvailable:"), Some(2048));
        assert_eq!(field(table, "Mem"), None);
        assert_eq!(field("inactive_file 7\n", "inactive_file"), Some(7));
    }

    #[test]
    fn this_computer_has_memory_and_a_version() {
        assert!(free_memory().is_some_and(|free| free > 0));
        assert!(!system_version().ends_with("unknown"));
    }

    #[tokio::test]
    async fn notes_hold_for_one_system_version() {
        let db = fresh_in_memory_db().await;
        let machine = LocalMachine::new(Arc::default(), db.conn.clone());
        assert_eq!(machine.noted_cpu_only("m").await, None);
        machine.note_cpu_only("m", Some("0.6.0")).await;
        machine.note_cpu_only("n", Some("0.6.0")).await;
        assert_eq!(machine.noted_cpu_only("m").await, Some("0.6.0".into()));

        machine.note_cpu_only("m", None).await;
        assert_eq!(machine.noted_cpu_only("m").await, None);
        assert_eq!(machine.noted_cpu_only("n").await, Some("0.6.0".into()));

        let old = r#"{"n":{"engine":"0.6.0","system":"macos 1"}}"#;
        app_metadata_service::upsert_value(&db.conn, CPU_ONLY_KEY, old)
            .await
            .unwrap();
        assert_eq!(machine.noted_cpu_only("n").await, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_process_is_heard_to_its_end() {
        use crate::voice::engine::link::{read_frame, wait_ended};
        use codeg_protocol::speech::SpeechEvent;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("engine");
        crate::process::write_test_script(
            &program,
            "#!/bin/sh\nhead -c 100000 /dev/zero | tr '\\0' x >&2\n\
             echo \"backends=$TRANSCRIBE_BACKENDS\" >&2\nexit 3\n",
        );
        let mut link = spawn(&program, BackendChoice::Cpu).await.unwrap();
        let end = read_frame::<SpeechEvent>(&mut link.reader).await.unwrap();
        assert!(end.is_none());
        let ended = wait_ended(&*link.running, Duration::from_secs(10)).await;
        assert!(ended.is_some_and(|ended| !ended.killed && ended.how.contains('3')));
        // The other pipe is drained by a task of its own.
        for _ in 0..500 {
            if link.running.last_words().ends_with("backends=cpu") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let tail = link.running.last_words();
        assert!(tail.ends_with("backends=cpu") && tail.len() <= STDERR_TAIL);

        crate::process::write_test_script(&program, "#!/bin/sh\nexec sleep 60\n");
        let link = spawn(&program, BackendChoice::Auto).await.unwrap();
        assert_eq!(link.running.ended(), None);
        link.running.kill();
        let ended = wait_ended(&*link.running, Duration::from_secs(10)).await;
        assert!(ended.is_some_and(|ended| ended.killed));
    }
}
