//! Ending a process together with everything it started.
//!
//! On Unix this is the `kill_tree` crate. On Windows the tree is walked here
//! instead, because `kill_tree` 0.2.4 trusts every parent id a process
//! snapshot lists, and on Windows those ids go stale.
//!
//! A Windows process keeps the id of the process that started it after that
//! parent exits, and the system hands the freed id to a later process. Read as
//! parent links, stale ids join processes that are no relation, and can close
//! a loop: codeg started by a launcher that has since exited (an installer, an
//! updater) still lists the launcher's id as its parent, and once a process
//! somewhere under an agent is given that id, the links read
//! `agent → … → that process → codeg → agent`. `kill_tree` walks that loop with
//! no record of where it has been, so its list of processes grows until an
//! allocation fails, and a failed allocation aborts codeg outright
//! (`0xc0000409`, with no panic and nothing in the log). Had the walk ended, it
//! would have ended codeg and every agent it runs, as it ends any unrelated
//! process a stale id names.
//!
//! So here a listed parent counts only for a process that started no earlier
//! than the parent did. A process can only have been started by one that was
//! already running, and a process given a freed id started after everything
//! the id's previous holder started. No process is taken twice, and codeg
//! itself never. Each process taken is held open until it has been ended, so
//! its id cannot pass to another process in between.

/// What [`hold`] returns: while it lives, the process stays known.
#[must_use = "the process is held only while this lives"]
pub struct Held {
    #[cfg(windows)]
    _process: Option<imp::Handle>,
}

/// Holds `process_id`'s process open, on Windows, for as long as the result
/// lives, so a later [`blocking::kill_tree`] or [`tokio::kill_tree`] on it
/// still finds what it started after it has exited and its `Child` has let
/// go of it. Without a holder an exited target counts as gone, and what lists
/// it as a parent is left alone (see `imp::kill_tree`). Tokio's `Child` lets
/// go as soon as a `wait` sees the exit, which `wait_with_output` does while
/// a descendant can still be holding the output pipes open.
///
/// Call it while the `Child` is not yet reaped, so the id is still that
/// process's. On Unix this does nothing: there the crate's walk is used, and
/// an orphan is re-parented away from the id anyway.
pub fn hold(process_id: Option<u32>) -> Held {
    #[cfg(windows)]
    {
        Held {
            _process: process_id.and_then(imp::hold),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = process_id;
        Held {}
    }
}

/// Like `kill_tree::blocking`.
pub mod blocking {
    use ::kill_tree::{Config, Outputs, Result};

    /// Ends `process_id` and everything it started, children first. Blocking.
    pub fn kill_tree(process_id: u32) -> Result<Outputs> {
        kill_tree_with_config(process_id, &Config::default())
    }

    /// [`kill_tree`] with `config`: the signal sent (Unix; Windows has none)
    /// and whether `process_id` itself is ended too.
    // The crate's own walk, which `clippy.toml` keeps everything else from
    // calling, runs only here and in `tokio` below, and only on Unix.
    #[allow(clippy::disallowed_methods)]
    pub fn kill_tree_with_config(process_id: u32, config: &Config) -> Result<Outputs> {
        #[cfg(windows)]
        {
            super::imp::kill_tree(process_id, config)
        }
        #[cfg(not(windows))]
        {
            ::kill_tree::blocking::kill_tree_with_config(process_id, config)
        }
    }
}

/// Like `kill_tree::tokio`.
pub mod tokio {
    use ::kill_tree::{Config, Outputs, Result};

    /// Ends `process_id` and everything it started, children first.
    pub async fn kill_tree(process_id: u32) -> Result<Outputs> {
        kill_tree_with_config(process_id, &Config::default()).await
    }

    /// [`kill_tree`] with `config`, as for
    /// [`super::blocking::kill_tree_with_config`].
    #[allow(clippy::disallowed_methods)]
    pub async fn kill_tree_with_config(process_id: u32, config: &Config) -> Result<Outputs> {
        // On Windows `kill_tree::tokio` does this work synchronously as well:
        // a snapshot and a few calls per process.
        #[cfg(windows)]
        {
            super::imp::kill_tree(process_id, config)
        }
        #[cfg(not(windows))]
        {
            ::kill_tree::tokio::kill_tree_with_config(process_id, config).await
        }
    }
}

/// The walk itself, kept apart from the system calls so it can be tested on
/// any platform.
#[cfg(any(windows, test))]
mod walk {
    use std::collections::{HashMap, HashSet, VecDeque};

    /// Everything `target` started, and everything those started, as
    /// `(pid, parent)` in the order found: each after its parent.
    ///
    /// `listed` is a snapshot's `(pid, parent)` pairs, each parent the id of
    /// the process that started that one, as recorded then. `started(pid)`
    /// says when the process that has `pid` now started, or `None` when it
    /// cannot be asked (it is gone, or not ours to end); such a process is
    /// left out, with everything below it. A listed parent counts only for a
    /// process started no earlier than that parent (see the module docs), no
    /// process is taken twice, and `this`, codeg itself, never.
    pub(super) fn descendants(
        target: u32,
        target_started: u64,
        listed: impl IntoIterator<Item = (u32, u32)>,
        this: u32,
        mut started: impl FnMut(u32) -> Option<u64>,
    ) -> Vec<(u32, u32)> {
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for (pid, parent) in listed {
            // The System Idle Process lists itself as its own parent.
            if pid != parent {
                children.entry(parent).or_default().push(pid);
            }
        }
        let mut found = Vec::new();
        let mut taken = HashSet::from([target, this]);
        let mut queue = VecDeque::from([(target, target_started)]);
        while let Some((parent, parent_started)) = queue.pop_front() {
            for &pid in children.get(&parent).into_iter().flatten() {
                if !taken.insert(pid) {
                    continue;
                }
                if let Some(child_started) = started(pid).filter(|&s| s >= parent_started) {
                    found.push((pid, parent));
                    queue.push_back((pid, child_started));
                }
            }
        }
        found
    }

    /// Those of `found` that `relisted`, a snapshot taken once all of them
    /// were held open, still lists under the same parent, or no longer lists
    /// at all (they have exited; nothing else can have their id while they are
    /// held). Each is kept only while its parent is.
    ///
    /// The walk opens each process a moment after the first snapshot listed
    /// it, and one that exited in that moment may have passed its id to a
    /// newer process the snapshot never saw. Held open, the newer process
    /// shows up here under its own parent.
    pub(super) fn confirmed(
        target: u32,
        found: Vec<(u32, u32)>,
        relisted: impl IntoIterator<Item = (u32, u32)>,
    ) -> Vec<(u32, u32)> {
        let parents: HashMap<u32, u32> = relisted.into_iter().collect();
        let mut kept = HashSet::from([target]);
        found
            .into_iter()
            .filter(|&(pid, parent)| {
                let same = parents.get(&pid).is_none_or(|&now| now == parent);
                same && kept.contains(&parent) && kept.insert(pid)
            })
            .collect()
    }
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::io;

    use ::kill_tree::{Config, Error, Output, Outputs, Result};
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, FILETIME,
        HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_TERMINATE,
    };

    use super::walk::{confirmed, descendants};

    /// A process as a snapshot lists it.
    pub(super) struct Listed {
        pub(super) pid: u32,
        /// The id of the process that started it, as recorded then.
        pub(super) parent: u32,
        pub(super) name: String,
    }

    /// `TH32CS_SNAPPROCESS`.
    const SNAP_PROCESSES: u32 = 0x0000_0002;

    /// `MAX_PATH`, the length of `PROCESSENTRY32W::szExeFile`.
    const MAX_PATH: usize = 260;

    /// `PROCESSENTRY32W`. Declared here, with the three calls that fill it:
    /// windows-sys has them behind a feature this crate does not turn on
    /// (`Win32_System_Diagnostics_ToolHelp`), and turning one on rebuilds
    /// every crate that shares windows-sys, Tauri among them.
    #[repr(C)]
    struct ProcessEntry {
        size: u32,
        usage: u32,
        process_id: u32,
        default_heap_id: usize,
        module_id: u32,
        threads: u32,
        parent_process_id: u32,
        priority_base: i32,
        flags: u32,
        exe_file: [u16; MAX_PATH],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> HANDLE;
        fn Process32FirstW(snapshot: HANDLE, entry: *mut ProcessEntry) -> i32;
        fn Process32NextW(snapshot: HANDLE, entry: *mut ProcessEntry) -> i32;
    }

    /// A handle, closed when dropped.
    pub(super) struct Handle(HANDLE);

    // SAFETY: a process handle is a kernel object reference, usable and
    // closable from any thread.
    unsafe impl Send for Handle {}

    /// A handle that keeps `pid`'s process object, and so its id, alive.
    /// `None` when it cannot be opened.
    pub(super) fn hold(pid: u32) -> Option<Handle> {
        // SAFETY: no pointers; the result is a handle this module owns, or
        // null.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        (!handle.is_null()).then_some(Handle(handle))
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: a handle this module opened, closed exactly once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// A process held open, to be dated and ended. While it is held, the
    /// system gives its id to no other process.
    struct Process(Handle);

    impl Process {
        fn open(pid: u32) -> io::Result<Self> {
            // SAFETY: no pointers; the result is a handle this module owns, or
            // null.
            let handle = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
                    0,
                    pid,
                )
            };
            if handle.is_null() {
                Err(io::Error::last_os_error())
            } else {
                Ok(Self(Handle(handle)))
            }
        }

        /// When it started, as a FILETIME.
        fn started(&self) -> Option<u64> {
            let zero = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
            // SAFETY: four valid out-pointers and a live handle.
            let ok = unsafe {
                GetProcessTimes(self.0 .0, &mut created, &mut exited, &mut kernel, &mut user)
            };
            (ok != 0).then(|| {
                (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime)
            })
        }

        /// Ends it, with the exit code `kill_tree` uses. The system refuses to
        /// end a process that has already exited, with "access denied".
        fn terminate(&self) -> io::Result<()> {
            // SAFETY: a live handle, opened with PROCESS_TERMINATE.
            if unsafe { TerminateProcess(self.0 .0, 1) } != 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }
    }

    /// Every process running now, as a snapshot lists it. One that has exited
    /// is not listed, even while a handle holds it.
    fn snapshot() -> io::Result<Vec<Listed>> {
        // SAFETY: no pointers; the result is a handle this module owns, or
        // INVALID_HANDLE_VALUE.
        let handle = unsafe { CreateToolhelp32Snapshot(SNAP_PROCESSES, 0) };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let snapshot = Handle(handle);
        let mut entry = ProcessEntry {
            size: std::mem::size_of::<ProcessEntry>() as u32,
            usage: 0,
            process_id: 0,
            default_heap_id: 0,
            module_id: 0,
            threads: 0,
            parent_process_id: 0,
            priority_base: 0,
            flags: 0,
            exe_file: [0; MAX_PATH],
        };
        let mut listed = Vec::new();
        // SAFETY: a live snapshot handle, and an entry whose `size` is its
        // own, as both calls require.
        let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) } != 0;
        while more {
            let name = &entry.exe_file;
            let len = name
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(name.len());
            listed.push(Listed {
                pid: entry.process_id,
                parent: entry.parent_process_id,
                name: String::from_utf16_lossy(&name[..len]),
            });
            // SAFETY: as above.
            more = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
        }
        let end = io::Error::last_os_error();
        if end.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
            Ok(listed)
        } else {
            Err(end)
        }
    }

    /// Ends `target` and everything it started, children first and `target`
    /// last, reported as `kill_tree` reports it.
    pub(super) fn kill_tree(target: u32, config: &Config) -> Result<Outputs> {
        // `kill_tree` refuses these two, and so does this.
        let refused = match target {
            0 => Some("Not allowed to kill System Idle Process"),
            4 => Some("Not allowed to kill System"),
            _ => None,
        };
        if let Some(reason) = refused {
            return Err(Error::InvalidProcessId {
                process_id: target,
                reason: reason.into(),
            });
        }

        let listed = snapshot()?;
        let root = match Process::open(target) {
            Ok(root) => root,
            // Gone. What lists it as a parent cannot be told apart from what a
            // later holder of its id started, so it is all left alone. A
            // caller that may kill after reaping keeps it with `hold`.
            Err(e) if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => {
                return Ok(if config.include_target {
                    vec![Output::MaybeAlreadyTerminated {
                        process_id: target,
                        source: Error::Io(e),
                    }]
                } else {
                    Vec::new()
                });
            }
            Err(e) => return Err(Error::Io(e)),
        };

        let mut held: HashMap<u32, Process> = HashMap::new();
        let found = match root.started() {
            Some(root_started) => {
                let pairs = listed.iter().map(|p| (p.pid, p.parent));
                descendants(target, root_started, pairs, std::process::id(), |pid| {
                    let process = Process::open(pid).ok()?;
                    let started = process.started()?;
                    held.insert(pid, process);
                    Some(started)
                })
            }
            None => Vec::new(),
        };
        let found = if found.is_empty() {
            found
        } else {
            let relisted = snapshot()?;
            confirmed(target, found, relisted.iter().map(|p| (p.pid, p.parent)))
        };

        let listed: HashMap<u32, &Listed> = listed.iter().map(|p| (p.pid, p)).collect();
        let mut outputs = Outputs::new();
        for &(pid, _) in found.iter().rev() {
            let Some(process) = held.get(&pid) else {
                continue;
            };
            match end(pid, process, &listed) {
                Ok(output) => outputs.push(output),
                Err(e) => tracing::debug!(target: "codeg_lib::process_tree::imp", "[process_tree] pid={pid} under {target}: {e}"),
            }
        }
        if config.include_target {
            outputs.push(end(target, &root, &listed)?);
        }
        Ok(outputs)
    }

    /// Ends one held process: `Killed`, or `MaybeAlreadyTerminated` for one
    /// that had already exited, as `kill_tree` has it.
    fn end(pid: u32, process: &Process, listed: &HashMap<u32, &Listed>) -> io::Result<Output> {
        match process.terminate() {
            Ok(()) => {
                let (parent_process_id, name) = listed
                    .get(&pid)
                    .map_or((0, String::new()), |p| (p.parent, p.name.clone()));
                Ok(Output::Killed {
                    process_id: pid,
                    parent_process_id,
                    name,
                })
            }
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                Ok(Output::MaybeAlreadyTerminated {
                    process_id: pid,
                    source: Error::Io(e),
                })
            }
            Err(e) => Err(e),
        }
    }

    #[cfg(test)]
    pub(super) fn listed_now() -> Vec<Listed> {
        snapshot().expect("a process snapshot")
    }
}

// ── Owned process trees ─────────────────────────────────────────────────
//
// `hold` and `kill_tree` above end a tree by walking it after the fact, which
// on Unix cannot find an orphan that was re-parented away. A process Codeg
// starts for an extension (its runtime, an MCP server it declared, an agent it
// contributes) is instead started inside a group Codeg owns from the first
// instruction on, and ended as that group (extensions plan §5).

/// Why [`spawn_owned`] could not start a process.
#[derive(Debug, thiserror::Error)]
pub enum SpawnOwnedError {
    /// The operating system refused to start the program.
    #[error("failed to start the process: {0}")]
    Spawn(#[source] std::io::Error),
    /// The program started, but could not be put under its own process group
    /// (Unix) or Job Object (Windows). It has been ended again: a process
    /// Codeg cannot end as a whole is not handed out.
    #[error("failed to give the process its own process group or job: {0}")]
    Group(#[source] std::io::Error),
    #[error(transparent)]
    Ext(#[from] codeg_extension::ExtError),
}

/// Starts `command` as the root of a process tree Codeg owns, and hands back
/// the root with its three standard streams piped.
///
/// - **Unix**: the child is made the leader of a new process group
///   (`setpgid(0, 0)` before `exec`), so everything it starts, orphans
///   included, stays in a group [`OwnedGroup::kill`] ends with one `killpg`.
/// - **Windows**: the child is put in a fresh Job Object created with
///   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, before it can start anything of its
///   own. The job handle lives in the [`OwnedGroup`]; when the last clone of it
///   is dropped (Codeg exiting included) the system ends the whole job.
///
/// What the command had set for stdin, stdout and stderr is replaced by pipes,
/// and `kill_on_drop` is set, so dropping the [`OwnedChild`] without waiting
/// still ends the root. Environment, arguments and working directory are the
/// caller's: an extension's runtime gets the whitelisted environment of §5 from
/// its caller, not from here.
///
/// Synchronous on purpose: it is called inside
/// `codeg_extension::gate::RevocationGate::commit`'s effect, where nothing may
/// wait. It must run within a Tokio runtime (the pipes and the child's reaper
/// are registered with it). It neither takes nor needs any lock.
pub fn spawn_owned(command: ::tokio::process::Command) -> Result<OwnedChild, SpawnOwnedError> {
    // NOT_IMPLEMENTED(R1)
    drop(command);
    Err(codeg_extension::ExtError::not_implemented("R1").into())
}

/// A process started by [`spawn_owned`]: the root of an owned tree.
///
/// The pipes are public fields, like `tokio::process::Child`'s, so a transport
/// can take them by value. [`Self::wait`] reaps the root only; the rest of the
/// tree is ended through [`Self::group`].
pub struct OwnedChild {
    pub stdin: Option<::tokio::process::ChildStdin>,
    pub stdout: Option<::tokio::process::ChildStdout>,
    pub stderr: Option<::tokio::process::ChildStderr>,
    child: ::tokio::process::Child,
    group: OwnedGroup,
}

impl OwnedChild {
    /// The root's process id, while it has not been reaped.
    pub fn id(&self) -> Option<u32> {
        self.child.id()
    }

    /// A handle that ends the whole tree. Cheap to clone, `Send + Sync`: take
    /// one before moving the child into the task that waits on it, so a stop
    /// path elsewhere can end the tree while that task keeps waiting.
    pub fn group(&self) -> OwnedGroup {
        self.group.clone()
    }

    /// Waits for the root to exit and reaps it. Cancel-safe.
    pub async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.child.wait().await
    }

    /// The root's exit status if it has exited, without waiting.
    pub fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.child.try_wait()
    }

    /// The root as a plain `tokio::process::Child`, with the pipes still held
    /// here put back on it, and the group handle. For code that already owns
    /// a `Child` the usual way (an ACP agent's `ChildGuard`): it keeps doing
    /// so, and ends the tree through the [`OwnedGroup`].
    pub fn into_child(mut self) -> (::tokio::process::Child, OwnedGroup) {
        self.child.stdin = self.stdin.take();
        self.child.stdout = self.stdout.take();
        self.child.stderr = self.stderr.take();
        (self.child, self.group)
    }

    /// Ends the tree in order: [`OwnedGroup::terminate`], up to `grace` for
    /// the root to exit, then [`OwnedGroup::kill`] and a final wait. Returns
    /// the root's exit status. The caller sends any protocol-level `shutdown`
    /// first; this is only the process side (§5: 2 s after `shutdown`, the
    /// whole group or job is ended).
    pub async fn shutdown(
        self,
        grace: std::time::Duration,
    ) -> std::io::Result<std::process::ExitStatus> {
        // NOT_IMPLEMENTED(R1)
        let _ = grace;
        drop(self);
        Err(std::io::Error::other(
            codeg_extension::ExtError::not_implemented("R1"),
        ))
    }
}

/// The whole tree of an [`OwnedChild`], as something any task can end.
///
/// Registered with the revocation gate as the "in flight" entry of a spawn,
/// and in the shutdown registry, so revoking an activation or quitting Codeg
/// ends every process the activation started, wherever the [`OwnedChild`]
/// itself is being waited on. Neither method blocks or awaits; both are safe
/// under a lock, including the gate's write lock.
#[derive(Clone)]
pub struct OwnedGroup {
    /// The root's process id; on Unix also the process group id. (R1 adds
    /// the shared Windows job handle beside it; the fields are private.)
    root_pid: u32,
}

impl OwnedGroup {
    /// The root's process id (on Unix, the group id), for logs.
    pub fn root_pid(&self) -> u32 {
        self.root_pid
    }

    /// Asks the whole tree to stop: `SIGTERM` to the group on Unix. Windows
    /// has no polite signal for a job, so there it is [`Self::kill`]. A group
    /// that has already exited is not an error.
    pub fn terminate(&self) -> std::io::Result<()> {
        // NOT_IMPLEMENTED(R1)
        Err(std::io::Error::other(
            codeg_extension::ExtError::not_implemented("R1"),
        ))
    }

    /// Ends the whole tree now: `SIGKILL` to the group on Unix,
    /// `TerminateJobObject` on Windows. A group that has already exited is not
    /// an error.
    pub fn kill(&self) -> std::io::Result<()> {
        // NOT_IMPLEMENTED(R1)
        Err(std::io::Error::other(
            codeg_extension::ExtError::not_implemented("R1"),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::walk::{confirmed, descendants};

    /// Children are found after their parent, grandchildren after them, and
    /// nothing outside the tree.
    #[test]
    fn a_tree_is_found_parents_first() {
        // codeg (1) started 100 and 500; 100 started 200 and 300; 200 started
        // 400.
        let snapshot = [
            (1, 0),
            (100, 1),
            (200, 100),
            (300, 100),
            (400, 200),
            (500, 1),
        ];
        let started = HashMap::from([
            (1, 1),
            (100, 10),
            (200, 20),
            (300, 30),
            (400, 40),
            (500, 50),
        ]);
        let found = descendants(100, 10, snapshot, 1, |pid| started.get(&pid).copied());
        assert_eq!(found, vec![(200, 100), (300, 100), (400, 200)]);
    }

    /// The loop behind codeg's aborts. codeg (10) was started by a launcher
    /// that has exited (20), and a process under the agent (100) was later
    /// given 20, so the listed parents run agent → 30 → 20 → codeg → agent.
    /// The walk ends, and takes neither codeg nor its other agent (101).
    #[test]
    fn a_loop_through_codeg_ends_and_leaves_codeg_alone() {
        let snapshot = [(10, 20), (100, 10), (101, 10), (30, 100), (20, 30)];
        let started = HashMap::from([
            (10, 1_000),
            (100, 2_000),
            (101, 2_500),
            (30, 3_000),
            (20, 4_000),
        ]);
        let found = descendants(100, 2_000, snapshot, 10, |pid| started.get(&pid).copied());
        assert_eq!(found, vec![(30, 100), (20, 30)]);
    }

    /// A listed parent that started after the process naming it is a later
    /// holder of a freed id, not its parent, even where that process is not
    /// codeg: it is left out, with everything below it.
    #[test]
    fn a_parent_younger_than_its_child_is_no_parent() {
        // 20 is the agent's child; 50, started before 20 by an earlier holder
        // of that id, still names 20 as its parent, and 60 is 50's own child.
        let snapshot = [(100, 1), (20, 100), (50, 20), (60, 50)];
        let started = HashMap::from([(100, 2_000), (20, 4_000), (50, 1_500), (60, 1_600)]);
        let found = descendants(100, 2_000, snapshot, 999, |pid| started.get(&pid).copied());
        assert_eq!(found, vec![(20, 100)]);
    }

    /// Even where start times cannot tell the links apart, no process is taken
    /// twice, so a loop still ends.
    #[test]
    fn a_loop_ends_even_where_start_times_cannot_tell() {
        let snapshot = [(100, 300), (200, 100), (300, 200)];
        let found = descendants(100, 7, snapshot, 999, |_| Some(7));
        assert_eq!(found, vec![(200, 100), (300, 200)]);
    }

    /// codeg is never taken, whatever the links and times say.
    #[test]
    fn codeg_is_never_taken() {
        let snapshot = [(100, 1), (50, 100), (60, 50)];
        let found = descendants(100, 10, snapshot, 50, |pid| Some(u64::from(pid)));
        assert!(found.is_empty(), "{found:?}");
    }

    /// A process that cannot be asked when it started is left out, with
    /// everything below it; its siblings are not.
    #[test]
    fn a_process_that_cannot_be_asked_is_left_out() {
        let snapshot = [(100, 1), (200, 100), (300, 100), (400, 200)];
        let started = HashMap::from([(100, 10), (300, 30), (400, 40)]);
        let found = descendants(100, 10, snapshot, 1, |pid| started.get(&pid).copied());
        assert_eq!(found, vec![(300, 100)]);
    }

    /// A process the second snapshot lists under another parent took a freed
    /// id after the first: it is left out, with what was found below it. One
    /// no longer listed has exited and stays; so does one listed as before.
    #[test]
    fn a_process_relisted_under_another_parent_is_left_out() {
        let found = vec![(200, 100), (300, 100), (400, 200), (500, 300)];
        let relisted = [(100, 1), (200, 77), (300, 100), (400, 200)];
        assert_eq!(
            confirmed(100, found, relisted),
            vec![(300, 100), (500, 300)]
        );
    }

    /// Windows: a running tree, `cmd` and the `ping` it started, is ended
    /// whole, the child before the target.
    #[cfg(windows)]
    #[test]
    fn a_running_tree_is_ended_whole() {
        use std::time::{Duration, Instant};

        let mut shell = std::process::Command::new("cmd")
            .args(["/d", "/c", "ping -n 30 127.0.0.1 >nul"])
            .spawn()
            .expect("start cmd");
        let target = shell.id();
        let deadline = Instant::now() + Duration::from_secs(20);
        let ping = loop {
            let found = super::imp::listed_now()
                .into_iter()
                .find(|p| p.parent == target && p.name.eq_ignore_ascii_case("ping.exe"));
            if let Some(ping) = found {
                break ping.pid;
            }
            assert!(Instant::now() < deadline, "ping never started under cmd");
            std::thread::sleep(Duration::from_millis(20));
        };

        let outputs = super::blocking::kill_tree(target).expect("end the tree");
        let killed: Vec<u32> = outputs
            .iter()
            .filter_map(|output| match output {
                kill_tree::Output::Killed { process_id, .. } => Some(*process_id),
                kill_tree::Output::MaybeAlreadyTerminated { .. } => None,
            })
            .collect();
        assert!(killed.contains(&ping), "{outputs:?}");
        // `cmd` may exit on its own once `ping` is ended, before its turn.
        let last = outputs.last().map(|output| match output {
            kill_tree::Output::Killed { process_id, .. }
            | kill_tree::Output::MaybeAlreadyTerminated { process_id, .. } => *process_id,
        });
        assert_eq!(last, Some(target), "{outputs:?}");
        assert!(shell.wait().is_ok());
    }

    /// Windows: a target that has exited and been reaped, but is held, still
    /// leads to what it left running.
    #[cfg(windows)]
    #[test]
    fn a_held_target_that_has_exited_still_leads_to_its_tree() {
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let mut shell = Command::new("cmd")
            .args(["/d", "/c", "start", "/b", "ping", "-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start cmd");
        let target = shell.id();
        let held = super::hold(Some(target));
        assert!(shell.wait().is_ok());
        drop(shell);

        let deadline = Instant::now() + Duration::from_secs(20);
        let ping = loop {
            let found = super::imp::listed_now()
                .into_iter()
                .find(|p| p.parent == target && p.name.eq_ignore_ascii_case("ping.exe"));
            if let Some(ping) = found {
                break ping.pid;
            }
            assert!(Instant::now() < deadline, "ping never started under cmd");
            std::thread::sleep(Duration::from_millis(20));
        };

        let outputs = super::blocking::kill_tree(target).expect("end the tree");
        drop(held);
        let killed = outputs.iter().any(|output| {
            matches!(output, kill_tree::Output::Killed { process_id, .. } if *process_id == ping)
        });
        assert!(killed, "{outputs:?}");
    }

    // ── spawn_owned (R1) ──

    #[test]
    #[ignore = "R1: pending"]
    fn spawn_owned_pipes_all_three_streams() {
        // A child that echoes stdin to stdout and writes a line to stderr:
        // the three `OwnedChild` pipes are `Some` even when the command had
        // set `Stdio::null()` for them, and carry the bytes both ways.
    }

    #[test]
    #[ignore = "R1: pending"]
    fn spawn_owned_kill_ends_an_orphaned_grandchild() {
        // The root starts a grandchild and exits, leaving it re-parented (on
        // Unix to init/launchd). `OwnedGroup::kill` still ends it: it is in
        // the root's process group (Unix) or job (Windows). Walk-based
        // `kill_tree` cannot find it — that is the case this API exists for.
    }

    #[test]
    #[ignore = "R1: pending"]
    fn spawn_owned_group_handle_ends_the_tree_from_another_task() {
        // One task owns the `OwnedChild` and waits on it; another holds only
        // a cloned `OwnedGroup` and calls `kill`. The waiting task's `wait`
        // returns, and no process of the tree is left.
    }

    #[test]
    #[ignore = "R1: pending"]
    fn spawn_owned_shutdown_escalates_after_the_grace_period() {
        // A root that ignores SIGTERM (Unix) is still gone once
        // `shutdown(grace)` returns, no later than about `grace` plus the
        // kill; one that exits on SIGTERM is not killed.
    }

    #[test]
    #[ignore = "R1: pending"]
    fn spawn_owned_terminate_and_kill_tolerate_an_exited_group() {
        // After the whole tree has exited and been reaped, `terminate` and
        // `kill` return `Ok(())` and signal nothing (no stray `killpg` on a
        // reused id).
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "R1: pending"]
    fn spawn_owned_dropping_the_last_group_handle_ends_the_job() {
        // With every `OwnedGroup` clone and the `OwnedChild` dropped, the job
        // handle closes and `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` ends the
        // whole tree — what happens to extension processes when Codeg exits.
    }
}
