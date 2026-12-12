use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use notify::event::ModifyKind;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct DirectoryId {
    device: u64,
    inode: u64,
}

impl DirectoryId {
    fn from_path(path: &Path) -> std::io::Result<Self> {
        let metadata = fs::metadata(path)?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

#[derive(Default)]
struct WatchPathSnapshot {
    physical_dirs: HashMap<PathBuf, Vec<PathBuf>>,
    logical_dirs: HashSet<PathBuf>,
}

impl WatchPathSnapshot {
    fn map_path(&self, path: &Path) -> Vec<PathBuf> {
        if let Some(logical_dirs) = self.physical_dirs.get(path) {
            return logical_dirs.clone();
        }

        let Some(parent) = path.parent() else {
            return vec![path.to_path_buf()];
        };
        let Some(logical_dirs) = self.physical_dirs.get(parent) else {
            return vec![path.to_path_buf()];
        };
        let Some(name) = path.file_name() else {
            return logical_dirs.clone();
        };

        logical_dirs
            .iter()
            .map(|logical_dir| logical_dir.join(name))
            .collect()
    }

    fn path_changes_topology(&self, path: &Path) -> bool {
        if self.logical_dirs.contains(path) {
            return true;
        }

        if !path
            .parent()
            .is_some_and(|parent| self.logical_dirs.contains(parent))
        {
            return false;
        }

        fs::symlink_metadata(path)
            .map(|metadata| metadata.file_type().is_symlink())
            .unwrap_or(false)
            || fs::metadata(path)
                .map(|metadata| metadata.is_dir())
                .unwrap_or(false)
    }
}

#[derive(Clone, Default)]
pub(super) struct LinuxWatchMapper {
    snapshot: Arc<Mutex<WatchPathSnapshot>>,
}

impl LinuxWatchMapper {
    pub(super) fn prepare_event(&self, mut event: Event) -> (Event, bool) {
        let snapshot = match self.snapshot.lock() {
            Ok(snapshot) => snapshot,
            Err(_) => return (event, true),
        };

        let mut mapped_paths = Vec::new();
        let mut seen = HashSet::new();
        for path in &event.paths {
            for mapped in snapshot.map_path(path) {
                if seen.insert(mapped.clone()) {
                    mapped_paths.push(mapped);
                }
            }
        }

        let topology_changed = event.need_rescan()
            || matches!(
                event.kind,
                EventKind::Create(_)
                    | EventKind::Remove(_)
                    | EventKind::Modify(ModifyKind::Name(_))
            ) && mapped_paths
                .iter()
                .any(|path| snapshot.path_changes_topology(path));

        event.paths = mapped_paths;
        (event, topology_changed)
    }

    fn replace(&self, snapshot: WatchPathSnapshot) {
        if let Ok(mut current) = self.snapshot.lock() {
            *current = snapshot;
        }
    }
}

#[derive(Default)]
struct DesiredDirectory {
    physical_path: PathBuf,
    logical_paths: HashSet<PathBuf>,
}

pub(super) struct LinuxWatchTopology {
    root: PathBuf,
    registered: HashMap<DirectoryId, PathBuf>,
    mapper: LinuxWatchMapper,
}

impl LinuxWatchTopology {
    pub(super) fn new(root: PathBuf, mapper: LinuxWatchMapper) -> Self {
        Self {
            root,
            registered: HashMap::new(),
            mapper,
        }
    }

    pub(super) fn reconcile(&mut self, watcher: &mut RecommendedWatcher) -> Result<bool, String> {
        let mut desired = HashMap::new();
        let mut ancestors = HashSet::new();
        let mut visited = HashSet::new();
        let mut errors = Vec::new();
        let root = self.root.clone();

        self.visit_directory(
            watcher,
            &root,
            &root,
            true,
            &mut ancestors,
            &mut visited,
            &mut desired,
            &mut errors,
        )?;

        let stale = self
            .registered
            .keys()
            .filter(|id| !desired.contains_key(id))
            .copied()
            .collect::<Vec<_>>();
        for id in stale {
            if let Some(path) = self.registered.remove(&id) {
                if let Err(error) = watcher.unwatch(&path) {
                    tracing::debug!(
                        "[workspace-state-watch] stale directory already unwatched for {}: {}",
                        path.display(),
                        error
                    );
                }
            }
        }

        let physical_dirs = desired
            .values()
            .map(|entry| {
                (
                    entry.physical_path.clone(),
                    entry.logical_paths.iter().cloned().collect(),
                )
            })
            .collect();
        let logical_dirs = desired
            .values()
            .flat_map(|entry| entry.logical_paths.iter().cloned())
            .collect();
        self.mapper.replace(WatchPathSnapshot {
            physical_dirs,
            logical_dirs,
        });

        for error in &errors {
            tracing::warn!("[workspace-state-watch] {error}");
        }
        Ok(errors.is_empty())
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_directory(
        &mut self,
        watcher: &mut RecommendedWatcher,
        physical_path: &Path,
        logical_path: &Path,
        is_root: bool,
        ancestors: &mut HashSet<DirectoryId>,
        visited: &mut HashSet<(DirectoryId, PathBuf)>,
        desired: &mut HashMap<DirectoryId, DesiredDirectory>,
        errors: &mut Vec<String>,
    ) -> Result<(), String> {
        let physical_path = match fs::canonicalize(physical_path) {
            Ok(path) => path,
            Err(error) if !is_root => {
                errors.push(format!(
                    "failed to resolve watched directory {}: {error}",
                    physical_path.display()
                ));
                return Ok(());
            }
            Err(error) => {
                return Err(format!(
                    "failed to resolve workspace root {}: {error}",
                    physical_path.display()
                ));
            }
        };
        let id = match DirectoryId::from_path(&physical_path) {
            Ok(id) => id,
            Err(error) if !is_root => {
                errors.push(format!(
                    "failed to identify watched directory {}: {error}",
                    physical_path.display()
                ));
                return Ok(());
            }
            Err(error) => {
                return Err(format!(
                    "failed to identify workspace root {}: {error}",
                    physical_path.display()
                ));
            }
        };

        if !visited.insert((id, logical_path.to_path_buf())) {
            return Ok(());
        }

        if !self.ensure_registered(watcher, id, &physical_path, is_root, errors)? {
            return Ok(());
        }

        if ancestors.contains(&id) {
            return Ok(());
        }

        let desired_entry = desired.entry(id).or_default();
        desired_entry.physical_path = physical_path.clone();
        desired_entry
            .logical_paths
            .insert(logical_path.to_path_buf());

        ancestors.insert(id);

        let entries = match fs::read_dir(&physical_path) {
            Ok(entries) => entries,
            Err(error) if !is_root => {
                errors.push(format!(
                    "failed to read watched directory {}: {error}",
                    physical_path.display()
                ));
                ancestors.remove(&id);
                return Ok(());
            }
            Err(error) => {
                ancestors.remove(&id);
                return Err(format!(
                    "failed to read workspace root {}: {error}",
                    physical_path.display()
                ));
            }
        };

        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    errors.push(format!(
                        "failed to read an entry under {}: {error}",
                        physical_path.display()
                    ));
                    continue;
                }
            };
            if entry.file_name() == "node_modules" {
                continue;
            }

            let entry_path = entry.path();
            let logical_child = logical_path.join(entry.file_name());
            let metadata = match fs::symlink_metadata(&entry_path) {
                Ok(metadata) => metadata,
                Err(error) => {
                    errors.push(format!(
                        "failed to inspect {}: {error}",
                        entry_path.display()
                    ));
                    continue;
                }
            };
            let is_directory = metadata.is_dir()
                || metadata.file_type().is_symlink()
                    && fs::metadata(&entry_path)
                        .map(|target| target.is_dir())
                        .unwrap_or(false);
            if !is_directory {
                continue;
            }

            self.visit_directory(
                watcher,
                &entry_path,
                &logical_child,
                false,
                ancestors,
                visited,
                desired,
                errors,
            )?;
        }

        ancestors.remove(&id);
        Ok(())
    }

    fn ensure_registered(
        &mut self,
        watcher: &mut RecommendedWatcher,
        id: DirectoryId,
        physical_path: &Path,
        is_root: bool,
        errors: &mut Vec<String>,
    ) -> Result<bool, String> {
        if self
            .registered
            .get(&id)
            .is_some_and(|path| path == physical_path)
        {
            return Ok(true);
        }

        if let Some(previous) = self.registered.remove(&id) {
            if let Err(error) = watcher.unwatch(&previous) {
                tracing::debug!(
                    "[workspace-state-watch] moved directory already unwatched for {}: {}",
                    previous.display(),
                    error
                );
            }
        }

        match watcher.watch(physical_path, RecursiveMode::NonRecursive) {
            Ok(()) => {
                self.registered.insert(id, physical_path.to_path_buf());
                Ok(true)
            }
            Err(error) if !is_root => {
                errors.push(format!(
                    "failed to watch directory {}: {error}",
                    physical_path.display()
                ));
                Ok(false)
            }
            Err(error) => Err(format!(
                "failed to watch workspace root {}: {error}",
                physical_path.display()
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn watcher() -> (
        RecommendedWatcher,
        mpsc::Receiver<notify::Result<notify::Event>>,
    ) {
        let (tx, rx) = mpsc::channel();
        let watcher = notify::recommended_watcher(move |event| {
            let _ = tx.send(event);
        })
        .expect("create watcher");
        (watcher, rx)
    }

    fn drain(rx: &mpsc::Receiver<notify::Result<notify::Event>>) {
        while rx.try_recv().is_ok() {}
    }

    fn receive_paths(
        rx: &mpsc::Receiver<notify::Result<notify::Event>>,
        mapper: &LinuxWatchMapper,
        expected: &Path,
    ) -> Vec<PathBuf> {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Ok(result) = rx.recv_timeout(remaining) else {
                break;
            };
            let event = result.expect("watch event");
            let (event, _) = mapper.prepare_event(event);
            if event.paths.iter().any(|path| path == expected) {
                return event.paths;
            }
        }
        panic!("did not receive event for {}", expected.display());
    }

    fn receive_topology_change(
        rx: &mpsc::Receiver<notify::Result<notify::Event>>,
        mapper: &LinuxWatchMapper,
        expected_paths: &[&Path],
    ) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Ok(result) = rx.recv_timeout(remaining) else {
                break;
            };
            let event = result.expect("watch event");
            let (event, topology_changed) = mapper.prepare_event(event);
            if topology_changed
                && event
                    .paths
                    .iter()
                    .any(|path| expected_paths.contains(&path.as_path()))
            {
                return;
            }
        }
        panic!("did not receive a topology change for {expected_paths:?}");
    }

    fn assert_no_paths_under(
        rx: &mpsc::Receiver<notify::Result<notify::Event>>,
        ignored_root: &Path,
    ) {
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Ok(result) = rx.recv_timeout(remaining) else {
                return;
            };
            let event = result.expect("watch event");
            assert!(
                event.paths.iter().all(|path| !path.starts_with(ignored_root)),
                "received an event under ignored path {}: {:?}",
                ignored_root.display(),
                event.paths
            );
        }
    }

    #[test]
    fn maps_one_physical_path_to_all_logical_aliases() {
        let physical = PathBuf::from("/target/project/src");
        let snapshot = WatchPathSnapshot {
            physical_dirs: HashMap::from([(
                physical.clone(),
                vec![
                    PathBuf::from("/workspace/src"),
                    PathBuf::from("/workspace/alias/src"),
                ],
            )]),
            logical_dirs: HashSet::new(),
        };

        assert_eq!(
            snapshot.map_path(&physical.join("main.rs")),
            vec![
                PathBuf::from("/workspace/src/main.rs"),
                PathBuf::from("/workspace/alias/src/main.rs"),
            ]
        );
    }

    #[test]
    fn reconcile_prunes_node_modules_from_the_watch_topology() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("node_modules/workspace");
        fs::create_dir_all(&root).expect("workspace root");
        let root = fs::canonicalize(root).expect("canonical root");
        let source = root.join("src");
        let dependencies = root.join("node_modules");
        let dependency = dependencies.join("package/lib");
        fs::create_dir_all(&source).expect("source tree");
        fs::create_dir_all(&dependency).expect("dependency tree");
        std::os::unix::fs::symlink(&root, dependency.join("cycle")).expect("dependency cycle");

        let mapper = LinuxWatchMapper::default();
        let mut topology = LinuxWatchTopology::new(root.clone(), mapper.clone());
        let (mut watcher, rx) = watcher();
        assert!(topology.reconcile(&mut watcher).expect("reconcile"));

        let snapshot = mapper.snapshot.lock().expect("mapper");
        assert!(snapshot.logical_dirs.contains(&root));
        assert!(snapshot.logical_dirs.contains(&source));
        assert!(!snapshot.logical_dirs.contains(&dependencies));
        assert!(!snapshot.logical_dirs.contains(&dependency));
        drop(snapshot);

        drain(&rx);
        let source_file = source.join("watched.rs");
        fs::write(&source_file, b"watched").expect("write source");
        let _ = receive_paths(&rx, &mapper, &source_file);

        drain(&rx);
        let ignored = dependency.join("ignored.js");
        fs::write(&ignored, b"ignored").expect("write dependency");
        assert_no_paths_under(&rx, &dependencies);
    }

    #[test]
    fn shared_symlink_target_stays_watched_after_alias_removal() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = fs::canonicalize(temp.path()).expect("canonical root");
        let real = root.join("real");
        let alias = root.join("alias");
        fs::create_dir_all(&real).expect("real directory");
        std::os::unix::fs::symlink(&real, &alias).expect("directory symlink");

        let mapper = LinuxWatchMapper::default();
        let mut topology = LinuxWatchTopology::new(root.clone(), mapper.clone());
        let (mut watcher, rx) = watcher();
        assert!(topology.reconcile(&mut watcher).expect("reconcile"));

        drain(&rx);
        let first = real.join("first.txt");
        fs::write(&first, b"first").expect("write first");
        let first_paths = receive_paths(&rx, &mapper, &first);
        assert!(first_paths.contains(&alias.join("first.txt")));

        fs::remove_file(&alias).expect("remove alias");
        assert!(topology.reconcile(&mut watcher).expect("reconcile removal"));
        drain(&rx);

        let after = real.join("after.txt");
        fs::write(&after, b"after").expect("write after");
        let after_paths = receive_paths(&rx, &mapper, &after);
        assert!(!after_paths.contains(&alias.join("after.txt")));
    }

    #[test]
    fn reconcile_adds_runtime_directories() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = fs::canonicalize(temp.path()).expect("canonical root");
        let mapper = LinuxWatchMapper::default();
        let mut topology = LinuxWatchTopology::new(root.clone(), mapper.clone());
        let (mut watcher, rx) = watcher();
        assert!(topology.reconcile(&mut watcher).expect("initial reconcile"));
        drain(&rx);

        let created = root.join("created");
        fs::create_dir(&created).expect("create directory");
        let event = receive_paths(&rx, &mapper, &created);
        assert!(event.contains(&created));
        assert!(topology.reconcile(&mut watcher).expect("reconcile create"));
        drain(&rx);

        let nested = created.join("nested.txt");
        fs::write(&nested, b"nested").expect("write nested");
        let _ = receive_paths(&rx, &mapper, &nested);
    }

    #[test]
    fn reconcile_moves_runtime_directories() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = fs::canonicalize(temp.path()).expect("canonical root");
        let old = root.join("old");
        let new = root.join("new");
        fs::create_dir(&old).expect("old directory");

        let mapper = LinuxWatchMapper::default();
        let mut topology = LinuxWatchTopology::new(root.clone(), mapper.clone());
        let (mut watcher, rx) = watcher();
        assert!(topology.reconcile(&mut watcher).expect("initial reconcile"));
        drain(&rx);

        fs::rename(&old, &new).expect("rename directory");
        receive_topology_change(&rx, &mapper, &[&old, &new]);
        assert!(topology.reconcile(&mut watcher).expect("reconcile move"));
        drain(&rx);

        let nested = new.join("nested.txt");
        fs::write(&nested, b"nested").expect("write nested");
        let paths = receive_paths(&rx, &mapper, &nested);
        assert!(!paths.contains(&old.join("nested.txt")));
    }
}
