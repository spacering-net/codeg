//! Claude Code: `projects/<bucket>/<id>.jsonl`, in whatever bucket it is now (a
//! `/cd` moves it into the new cwd's, R11e C11). The CLI finds it by its id.

use codeg_history::parsers::claude::find_session_file_in;

use super::SessionFiles;
use crate::moves::store::NativeStore;

pub(super) fn find(store: &NativeStore, session_id: &str) -> Option<SessionFiles> {
    let projects = store.claude_config_dir().ok()?.join("projects");
    find_session_file_in(&projects, session_id).map(|_| SessionFiles::default())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::moves::store::tests::launch_of;
    use crate::moves::store::CLAUDE_CONFIG_DIR;

    #[test]
    fn a_session_is_found_in_whatever_bucket_it_is() {
        let root = tempfile::tempdir().unwrap();
        let instance = "claude_code@test".parse().unwrap();
        let launch = launch_of(&instance, &[(CLAUDE_CONFIG_DIR, root.path())], &[]);
        let store = NativeStore::of_launch(&launch).unwrap();
        let id = "1b2c3d4e-0000-4000-8000-000000000001";
        assert_eq!(find(&store, id), None);
        // After a `/cd`: the transcript sits in the new cwd's bucket.
        let bucket = root.path().join("projects/-work-after-cd");
        fs::create_dir_all(&bucket).unwrap();
        fs::write(bucket.join(format!("{id}.jsonl")), "{}\n").unwrap();
        assert_eq!(find(&store, id), Some(SessionFiles::default()));
    }
}
