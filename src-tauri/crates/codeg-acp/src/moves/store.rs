//! Where a native session store is: the [`SegmentStore`] a move row keeps
//! for each side (`from_store` / `to_store`, task A24), the directories read
//! from it, the directories a transplant may write into, and the lock key of
//! the history group (`agents::history_group`, task B4).

use std::path::PathBuf;

use codeg_history::segments::SegmentStore;
use codeg_protocol::agent::{MoveError, ResolvedLaunch};

use crate::agents::history_group::{normalized_real_path, StoreKey};
use crate::models::agent::AgentType;

pub(crate) const CLAUDE_CONFIG_DIR: &str = "CLAUDE_CONFIG_DIR";
pub(crate) const CODEX_HOME: &str = "CODEX_HOME";
pub(crate) const CODEX_SQLITE_HOME: &str = "CODEX_SQLITE_HOME";
pub(crate) const PI_AGENT_DIR: &str = "PI_CODING_AGENT_DIR";
pub(crate) const PI_SESSION_DIR: &str = "PI_CODING_AGENT_SESSION_DIR";

/// The directories under a Codex home that hold rollouts.
pub(crate) const CODEX_ROLLOUT_DIRS: [&str; 2] = ["sessions", "archived_sessions"];

/// One instance's native session store, as a move reads and writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeStore {
    kind: AgentType,
    /// What the move row keeps and history reads back.
    pub segment: SegmentStore,
    /// Where Codex keeps `state_5.sqlite` when the launch moves it
    /// (`CODEX_SQLITE_HOME`, a shadow home's base). Only for reading the
    /// source's thread row; not a history variable, so not on the row.
    codex_sqlite_home: Option<PathBuf>,
}

impl NativeStore {
    /// The store of a launch ([`SegmentStore::from_home`]). An error when
    /// the launch can't locate a root the kind's history needs.
    pub fn of_launch(launch: &ResolvedLaunch) -> Result<Self, MoveError> {
        let kind = launch.instance.kind();
        let segment = SegmentStore::from_home(
            kind,
            &launch.home,
            &launch.env_set,
            &launch.env_remove,
        )
        .ok_or_else(|| MoveError::Failed {
            message: format!(
                "{} has no session store Codeg can locate",
                launch.instance
            ),
        })?;
        let codex_sqlite_home = match kind {
            AgentType::Codex => launch
                .env_set
                .get(CODEX_SQLITE_HOME)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from),
            _ => None,
        };
        Ok(Self {
            kind,
            segment,
            codex_sqlite_home,
        })
    }

    /// A move row's column read back; `None` when absent or unreadable.
    pub(crate) fn from_row(kind: AgentType, raw: Option<&str>) -> Option<Self> {
        Some(Self {
            kind,
            segment: SegmentStore::from_json(kind, raw)?,
            codex_sqlite_home: None,
        })
    }

    /// The directory `name` names, when set.
    fn dir(&self, name: &str) -> Option<PathBuf> {
        self.segment
            .env()
            .get(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    }

    fn require(&self, name: &str) -> Result<PathBuf, MoveError> {
        self.dir(name).ok_or_else(|| MoveError::Failed {
            message: format!("the session store names no {name}"),
        })
    }

    /// Claude Code's config directory.
    pub(crate) fn claude_config_dir(&self) -> Result<PathBuf, MoveError> {
        self.require(CLAUDE_CONFIG_DIR)
    }

    /// Codex's home.
    pub(crate) fn codex_home(&self) -> Result<PathBuf, MoveError> {
        self.require(CODEX_HOME)
    }

    /// Where Codex keeps `state_5.sqlite`: `CODEX_SQLITE_HOME`, else its home.
    pub(crate) fn codex_sqlite_home(&self) -> Result<PathBuf, MoveError> {
        match &self.codex_sqlite_home {
            Some(dir) => Ok(dir.clone()),
            None => self.codex_home(),
        }
    }

    /// Pi's session directory: `PI_CODING_AGENT_SESSION_DIR`, else
    /// `<PI_CODING_AGENT_DIR>/sessions` (Pi's default, the parser's rule).
    pub(crate) fn pi_session_dir(&self) -> Result<PathBuf, MoveError> {
        match self.dir(PI_SESSION_DIR) {
            Some(dir) => Ok(dir),
            None => Ok(self.require(PI_AGENT_DIR)?.join("sessions")),
        }
    }

    /// The directory whose identity is the history group's, as
    /// `history_group::store_location` names it: Claude's `projects`,
    /// Codex's `sessions`, Pi's session dir.
    fn group_dir(&self) -> Option<PathBuf> {
        match self.kind {
            AgentType::ClaudeCode => self.claude_config_dir().ok().map(|dir| dir.join("projects")),
            AgentType::Codex => self.codex_home().ok().map(|home| home.join("sessions")),
            AgentType::Pi => self.pi_session_dir().ok(),
            _ => None,
        }
    }

    /// The directories a transplant into this store may write under, each
    /// resolved (links followed: a Codex shadow's `sessions` is its base's).
    /// A destination whose resolved parent is under none of them is refused.
    pub(crate) fn write_roots(&self) -> Vec<PathBuf> {
        let dirs: Vec<PathBuf> = match self.kind {
            AgentType::ClaudeCode => self.claude_config_dir().into_iter().collect(),
            AgentType::Codex => self
                .codex_home()
                .map(|home| {
                    CODEX_ROLLOUT_DIRS
                        .iter()
                        .map(|dir| home.join(dir))
                        .collect()
                })
                .unwrap_or_default(),
            AgentType::Pi => self.pi_session_dir().into_iter().collect(),
            _ => Vec::new(),
        };
        dirs.iter().map(|dir| normalized_real_path(dir)).collect()
    }

    /// The store lock's key: the history group's identity
    /// ([`StoreKey::of_dir`]), so two spellings of one store share a lock.
    pub(crate) fn lock_key(&self) -> String {
        match self.group_dir() {
            Some(dir) => format!("{:?}", StoreKey::of_dir(self.kind, &dir)),
            None => format!("{:?}:{}", self.kind, self.segment.to_json()),
        }
    }
}

/// The lock key of a row's `to_store` (recovery, a waiting fresh session).
pub(crate) fn row_lock_key(to_instance: &str, to_store: Option<&str>) -> String {
    let kind = to_instance
        .parse::<codeg_protocol::agent::AgentInstanceId>()
        .map(|id| id.kind())
        .ok();
    match kind.and_then(|kind| NativeStore::from_row(kind, to_store)) {
        Some(store) => store.lock_key(),
        None => format!("{to_instance}:{}", to_store.unwrap_or_default()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use codeg_protocol::agent::{AgentInstanceId, CredentialBinding};

    use super::*;

    /// A launch of `instance` whose home is `home` (`(variable, directory)`)
    /// and whose env sets `env_set`.
    pub(crate) fn launch_of(
        instance: &AgentInstanceId,
        home: &[(&str, &Path)],
        env_set: &[(&str, &Path)],
    ) -> ResolvedLaunch {
        ResolvedLaunch {
            instance: instance.clone(),
            program: PathBuf::from("agent"),
            args: Vec::new(),
            env_set: env_set
                .iter()
                .map(|(name, dir)| (name.to_string(), dir.to_string_lossy().into_owned()))
                .collect(),
            env_remove: Vec::new(),
            home: home
                .iter()
                .map(|(name, dir)| (name.to_string(), dir.to_path_buf()))
                .collect::<BTreeMap<_, _>>(),
            credential_binding: CredentialBinding::from("test".to_owned()),
            provider_binding: None,
        }
    }

    fn id(raw: &str) -> AgentInstanceId {
        raw.parse().unwrap()
    }

    #[test]
    fn the_row_keeps_the_segment_store_and_reads_it_back() {
        let dir = tempfile::tempdir().unwrap();
        let launch = launch_of(&id("codex@b"), &[(CODEX_HOME, dir.path())], &[]);
        let store = NativeStore::of_launch(&launch).unwrap();
        let json = store.segment.to_json();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            value["env"][CODEX_HOME],
            serde_json::json!(dir.path().to_string_lossy())
        );
        let back = NativeStore::from_row(AgentType::Codex, Some(&json)).unwrap();
        assert_eq!(back.segment, store.segment);
        assert_eq!(NativeStore::from_row(AgentType::Codex, Some("{oops")), None);
        assert_eq!(NativeStore::from_row(AgentType::Codex, None), None);
    }

    #[test]
    fn the_sqlite_home_comes_from_the_launch_and_credentials_never_reach_the_row() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("codex-b");
        let sqlite = root.path().join("codex-a");
        let mut launch = launch_of(
            &id("codex@b"),
            &[(CODEX_HOME, home.as_path())],
            &[(CODEX_SQLITE_HOME, sqlite.as_path())],
        );
        launch
            .env_set
            .insert("OPENAI_API_KEY".to_owned(), "sk-secret".to_owned());
        let store = NativeStore::of_launch(&launch).unwrap();
        assert_eq!(store.codex_home().unwrap(), home);
        assert_eq!(store.codex_sqlite_home().unwrap(), sqlite);
        assert!(!store.segment.to_json().contains("sk-secret"));
        assert!(!store.segment.env().contains_key(CODEX_SQLITE_HOME));
    }

    #[test]
    fn pi_session_dir_defaults_under_the_agent_dir() {
        let root = tempfile::tempdir().unwrap();
        let agent = root.path().join("pi");
        let own = launch_of(&id("pi"), &[(PI_AGENT_DIR, agent.as_path())], &[]);
        assert_eq!(
            NativeStore::of_launch(&own).unwrap().pi_session_dir().unwrap(),
            agent.join("sessions")
        );
        let shared_dir = root.path().join("shared/sessions");
        let agent_b = root.path().join("pi-b");
        let shared = launch_of(
            &id("pi@b"),
            &[
                (PI_AGENT_DIR, agent_b.as_path()),
                (PI_SESSION_DIR, shared_dir.as_path()),
            ],
            &[],
        );
        assert_eq!(
            NativeStore::of_launch(&shared).unwrap().pi_session_dir().unwrap(),
            shared_dir
        );
    }

    #[test]
    fn a_launch_without_its_root_has_no_store() {
        let launch = launch_of(&id("claude_code@x"), &[], &[]);
        assert!(NativeStore::of_launch(&launch).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_codex_shadow_locks_and_writes_where_its_base_does() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("base");
        let shadow = root.path().join("shadow");
        let other = root.path().join("other");
        for dir in CODEX_ROLLOUT_DIRS {
            std::fs::create_dir_all(base.join(dir)).unwrap();
            std::fs::create_dir_all(other.join(dir)).unwrap();
        }
        std::fs::create_dir_all(&shadow).unwrap();
        for dir in CODEX_ROLLOUT_DIRS {
            std::os::unix::fs::symlink(base.join(dir), shadow.join(dir)).unwrap();
        }
        let store = |instance: &str, home: &Path| {
            NativeStore::of_launch(&launch_of(&id(instance), &[(CODEX_HOME, home)], &[])).unwrap()
        };
        let base_store = store("codex", &base);
        let shadow_store = store("codex@shadow", &shadow);
        let other_store = store("codex@other", &other);
        assert_eq!(base_store.lock_key(), shadow_store.lock_key());
        assert_ne!(base_store.lock_key(), other_store.lock_key());
        assert_eq!(base_store.write_roots(), shadow_store.write_roots());
        assert_eq!(
            row_lock_key("codex@shadow", Some(&shadow_store.segment.to_json())),
            base_store.lock_key()
        );
    }
}
