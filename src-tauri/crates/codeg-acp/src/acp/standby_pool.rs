//! Pre-warmed standby ACP connection pool with heartbeat / sliding-TTL maintenance.
//!
//! Opening a new conversation normally cold-starts an agent subprocess and runs
//! `initialize` → (`authenticate`) → `session/new` → saved preference replay,
//! which can take several seconds (especially for `agy acp` when fetching the
//! model list and loading MCP servers).
//!
//! This pool holds a small, bounded number of pristine, unattached connections
//! keyed by `(agent_type, working_dir)`. Connections enter the pool either via
//! silent background pre-warming (`ConnectionManager::prewarm_agent`) or when
//! an unused draft tab is closed / switched away (`recycle_or_release_idle`).
//! When the user opens a new conversation, `spawn_agent_seeded` claims a fresh,
//! fingerprint-matching standby connection in place — skipping subprocess boot
//! and handshake completely.
//!
//! While parked, a standby connection stays alive inside
//! `ConnectionManager::connections` with `SessionState::standby = true` (which
//! suppresses external event fan-out). Active user heartbeats (`touch`) slide
//! the TTL of the matching folder's standby entry so it stays warm for the
//! duration of the work session; `idle_sweep_task` checks liveness every minute
//! and evicts dead or expired entries. Any discarded Antigravity standby
//! connection whose session still has 0 steps is cleaned off disk so
//! `~/.gemini/antigravity-cli` never accumulates empty ghost sessions.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use codeg_protocol::agent::AgentInstanceId;
use crate::models::AgentType;

/// Default maximum number of standby connections kept across all agents/folders.
/// Override via `CODEG_ACP_STANDBY_MAX` (`0` disables standby pooling).
pub const DEFAULT_STANDBY_MAX_ENTRIES: usize = 2;

/// Default standby TTL (10 minutes). Slid forward whenever the frontend's 30s
/// keepalive touches an active tab for the same `(agent_type, working_dir)`.
/// Override via `CODEG_ACP_STANDBY_TTL_SECS` (`0` disables standby pooling).
pub const DEFAULT_STANDBY_TTL_SECS: u64 = 600;

/// Tuning knobs for [`StandbyPool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StandbyPoolConfig {
    pub max_entries: usize,
    pub ttl: Duration,
}

impl Default for StandbyPoolConfig {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_STANDBY_MAX_ENTRIES,
            ttl: Duration::from_secs(DEFAULT_STANDBY_TTL_SECS),
        }
    }
}

impl StandbyPoolConfig {
    pub fn from_env() -> Self {
        let max_entries = match std::env::var("CODEG_ACP_STANDBY_MAX") {
            Ok(raw) => raw.parse::<usize>().unwrap_or(DEFAULT_STANDBY_MAX_ENTRIES),
            Err(_) => DEFAULT_STANDBY_MAX_ENTRIES,
        };
        let ttl_secs = match std::env::var("CODEG_ACP_STANDBY_TTL_SECS") {
            Ok(raw) => raw.parse::<u64>().unwrap_or(DEFAULT_STANDBY_TTL_SECS),
            Err(_) => DEFAULT_STANDBY_TTL_SECS,
        };
        Self {
            max_entries,
            ttl: Duration::from_secs(ttl_secs),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.max_entries > 0 && !self.ttl.is_zero()
    }
}

/// Lookup key for a standby connection: same agent instance (kind + account)
/// in the same working folder.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StandbyKey {
    pub instance: AgentInstanceId,
    pub working_dir: Option<PathBuf>,
}

impl StandbyKey {
    pub fn agent_type(&self) -> AgentType {
        self.instance.kind()
    }
}

/// Metadata for a single parked standby connection.
#[derive(Debug, Clone)]
pub struct StandbyEntry {
    pub connection_id: String,
    pub key: StandbyKey,
    pub config_fingerprint: String,
    pub preferred_mode_id: Option<String>,
    pub preferred_config_values: BTreeMap<String, String>,
    pub parked_at: Instant,
    pub last_heartbeat_at: Instant,
    pub expires_at: Instant,
    /// `<GEMINI_HOME>/antigravity-cli/conversations` for Antigravity launches,
    /// used to clean up 0-step empty `.db` files when an unclaimed standby
    /// session is discarded.
    pub antigravity_sessions_dir: Option<PathBuf>,
    /// Cached Antigravity ACP `session_id` (`external_id`) so 0-step cleanup
    /// still succeeds even if the child process exits on its own and its
    /// `connections` entry is removed before `maintain_standby_pool` runs.
    pub antigravity_session_id: Option<String>,
}

/// Bounded LRU store of parked standby connections + in-flight prewarm dedup.
///
/// Entries are ordered from least-recently-used (front) to most-recently-used
/// (back). Because `max_entries` is tiny (typically 1–4), linear scans on a
/// `Vec` are faster and simpler than a linked map.
pub struct StandbyPool {
    config: StandbyPoolConfig,
    entries: Vec<StandbyEntry>,
    in_flight: HashSet<StandbyKey>,
    /// Monotonic invalidation generation, bumped on bulk invalidation
    /// (`take_by_agent`, `take_stale_fingerprints`, `take_all`). An in-flight
    /// prewarm that started on an older generation discards its spawned
    /// connection instead of parking a stale entry.
    generation: u64,
}

impl StandbyPool {
    pub fn from_env() -> Self {
        Self::with_config(StandbyPoolConfig::from_env())
    }

    pub fn with_config(config: StandbyPoolConfig) -> Self {
        Self {
            config,
            entries: Vec::new(),
            in_flight: HashSet::new(),
            generation: 0,
        }
    }

    pub fn current_generation(&self) -> u64 {
        self.generation
    }

    pub fn config(&self) -> StandbyPoolConfig {
        self.config
    }

    pub fn is_enabled(&self) -> bool {
        self.config.is_enabled()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Reserve an in-flight prewarm slot for `key`. Returns `false` if pooling
    /// is disabled, a prewarm for `key` is already running, or a non-expired
    /// standby entry for `key` is already parked.
    pub fn begin_prewarm(&mut self, key: StandbyKey, now: Instant) -> bool {
        if !self.is_enabled() {
            return false;
        }
        if self.in_flight.contains(&key) {
            return false;
        }
        if self
            .entries
            .iter()
            .any(|e| e.key == key && now < e.expires_at)
        {
            return false;
        }
        self.in_flight.insert(key);
        true
    }

    /// Release the in-flight prewarm reservation for `key`.
    pub fn finish_prewarm(&mut self, key: &StandbyKey) {
        self.in_flight.remove(key);
    }

    /// Park a pristine standby connection into the pool.
    ///
    /// Returns any entries that were displaced (a prior entry for the same
    /// key, LRU evictions over `max_entries`, or `entry` itself if pooling is
    /// disabled) so the caller can disconnect and clean them up outside the
    /// pool lock.
    pub fn park(&mut self, entry: StandbyEntry) -> Vec<StandbyEntry> {
        if !self.is_enabled() {
            return vec![entry];
        }
        let mut evicted = Vec::new();
        // Replace any existing entry for the same key or connection id.
        let mut i = 0;
        while i < self.entries.len() {
            if self.entries[i].key == entry.key
                || self.entries[i].connection_id == entry.connection_id
            {
                evicted.push(self.entries.remove(i));
            } else {
                i += 1;
            }
        }
        self.entries.push(entry);
        while self.entries.len() > self.config.max_entries {
            evicted.push(self.entries.remove(0));
        }
        evicted
    }

    /// Attempt to claim a parked entry matching `key` and `expected_fingerprint`
    /// that has not yet expired.
    ///
    /// Returns `(claimed, stale_entries)`. Any expired or fingerprint-mismatched
    /// entry matching `key` is removed and returned in `stale_entries` for
    /// immediate teardown.
    pub fn take_matching(
        &mut self,
        key: &StandbyKey,
        expected_fingerprint: &str,
        now: Instant,
    ) -> (Option<StandbyEntry>, Vec<StandbyEntry>) {
        let mut stale = Vec::new();
        let mut claimed = None;
        let mut i = 0;
        while i < self.entries.len() {
            if self.entries[i].key != *key {
                i += 1;
                continue;
            }
            let entry = self.entries.remove(i);
            if claimed.is_none()
                && now < entry.expires_at
                && entry.config_fingerprint == expected_fingerprint
            {
                claimed = Some(entry);
            } else {
                stale.push(entry);
            }
        }
        (claimed, stale)
    }

    /// Remove and return an entry by its `connection_id`, if parked.
    pub fn remove_by_connection_id(&mut self, conn_id: &str) -> Option<StandbyEntry> {
        let pos = self
            .entries
            .iter()
            .position(|e| e.connection_id == conn_id)?;
        Some(self.entries.remove(pos))
    }

    /// Remove and return all parked entries for `source` (e.g. sign-out or
    /// account disconnection). Also bumps the pool invalidation generation so
    /// any in-flight prewarm discards its result on completion.
    pub fn take_by_source(&mut self, source: &AgentInstanceId) -> Vec<StandbyEntry> {
        self.generation = self.generation.wrapping_add(1);
        let mut removed = Vec::new();
        let mut i = 0;
        while i < self.entries.len() {
            if self.entries[i].key.instance == *source {
                removed.push(self.entries.remove(i));
            } else {
                i += 1;
            }
        }
        removed
    }

    /// Remove and return all parked default-instance entries whose
    /// `config_fingerprint` no longer matches `fresh`. Bumps generation so
    /// racing in-flight prewarms for drifted configs do not park stale
    /// connections.
    pub fn take_stale_fingerprints(
        &mut self,
        fresh: &std::collections::HashMap<AgentType, String>,
    ) -> Vec<StandbyEntry> {
        if !fresh.is_empty() {
            self.generation = self.generation.wrapping_add(1);
        }
        let mut removed = Vec::new();
        let mut i = 0;
        while i < self.entries.len() {
            let drifted = self.entries[i].key.instance.is_default()
                && fresh
                    .get(&self.entries[i].key.agent_type())
                    .is_some_and(|current| *current != self.entries[i].config_fingerprint);
            if drifted {
                removed.push(self.entries.remove(i));
            } else {
                i += 1;
            }
        }
        removed
    }

    /// Drain all parked entries (e.g. on application shutdown).
    pub fn take_all(&mut self) -> Vec<StandbyEntry> {
        self.generation = self.generation.wrapping_add(1);
        std::mem::take(&mut self.entries)
    }

    /// Sliding-TTL heartbeat: extend `expires_at` and bump LRU recency for a
    /// non-expired parked entry matching `key`. Returns `true` when refreshed.
    pub fn touch_matching(&mut self, key: &StandbyKey, now: Instant) -> bool {
        let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.key == *key && now < e.expires_at)
        else {
            return false;
        };
        let mut entry = self.entries.remove(pos);
        entry.last_heartbeat_at = now;
        entry.expires_at = now + self.config.ttl;
        self.entries.push(entry);
        true
    }

    /// Remove and return all entries whose TTL has elapsed at `now`.
    pub fn take_expired(&mut self, now: Instant) -> Vec<StandbyEntry> {
        let mut expired = Vec::new();
        let mut i = 0;
        while i < self.entries.len() {
            if now >= self.entries[i].expires_at {
                expired.push(self.entries.remove(i));
            } else {
                i += 1;
            }
        }
        expired
    }

    /// Snapshot of currently parked connection ids (for liveness probing
    /// without holding the pool mutex across awaits).
    pub fn parked_connection_ids(&self) -> Vec<String> {
        self.entries
            .iter()
            .map(|e| e.connection_id.clone())
            .collect()
    }

    /// Record a successful liveness check on `conn_id` and cache its
    /// Antigravity session id once known so 0-step cleanup survives a child
    /// exiting on its own before the next maintenance tick.
    pub fn mark_heartbeat(
        &mut self,
        conn_id: &str,
        now: Instant,
        antigravity_session_id: Option<String>,
    ) {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|e| e.connection_id == conn_id)
        {
            entry.last_heartbeat_at = now;
            if entry.antigravity_session_id.is_none() {
                entry.antigravity_session_id = antigravity_session_id;
            }
        }
    }
}

/// Remove an unused 0-step Antigravity conversation database left behind by a
/// discarded standby connection (`agy acp` persists an empty `.db` the moment
/// `session/new` runs, and neither `session/close` nor process exit deletes it).
///
/// Fail-closed: if the `.db` has any row in `steps`, cannot be opened/queried,
/// or `session_id` is not a plain filename component, nothing is deleted.
pub fn discard_empty_antigravity_session(sessions_dir: &Path, session_id: &str) -> bool {
    if session_id.is_empty()
        || session_id.contains('/')
        || session_id.contains('\\')
        || session_id.contains("..")
    {
        return false;
    }
    let db_path = sessions_dir.join(format!("{session_id}.db"));
    let Ok(meta) = std::fs::metadata(&db_path) else {
        return false;
    };

    // Confirm 0 steps before touching anything on disk.
    let is_empty = if meta.len() == 0 {
        true
    } else {
        match is_antigravity_db_zero_steps(&db_path) {
            Ok(empty) => empty,
            Err(err) => {
                tracing::debug!(
                    target: "codeg_lib::acp::standby_pool",
                    "[ACP][standby] skipping Antigravity discard for {session_id}: {err}"
                );
                return false;
            }
        }
    };

    if !is_empty {
        tracing::debug!(
            target: "codeg_lib::acp::standby_pool",
            "[ACP][standby] preserving non-empty Antigravity session {session_id}"
        );
        return false;
    }

    let removed = std::fs::remove_file(&db_path).is_ok();
    for suffix in ["-wal", "-shm"] {
        let sidecar = sessions_dir.join(format!("{session_id}.db{suffix}"));
        let _ = std::fs::remove_file(sidecar);
    }

    if removed {
        if let Some(cli_dir) = sessions_dir.parent() {
            let summary_db =
                cli_dir.join(crate::parsers::antigravity::SUMMARY_DB_NAME);
            remove_empty_summary_row(&summary_db, session_id);
        }
        tracing::info!(
            target: "codeg_lib::acp::standby_pool",
            "[ACP][standby] discarded unused 0-step Antigravity session {session_id}"
        );
    }
    removed
}

fn is_antigravity_db_zero_steps(db_path: &Path) -> Result<bool, rusqlite::Error> {
    let conn = rusqlite::Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let _ = conn.busy_timeout(Duration::from_millis(200));
    match conn.query_row("SELECT count(*) FROM steps", [], |row| row.get::<_, i64>(0)) {
        Ok(0) => Ok(true),
        Ok(_) => Ok(false),
        Err(rusqlite::Error::SqliteFailure(_, Some(ref msg)))
            if msg.contains("no such table") =>
        {
            Ok(true)
        }
        Err(e) => Err(e),
    }
}

fn remove_empty_summary_row(summary_db: &Path, session_id: &str) {
    if !summary_db.exists() {
        return;
    }
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        summary_db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return;
    };
    let _ = conn.busy_timeout(Duration::from_millis(500));
    // Prefer guarding on step_count = 0 when the column exists; fall back to
    // deleting by conversation_id alone (we already proved steps == 0 above).
    let res = conn.execute(
        "DELETE FROM conversation_summaries WHERE conversation_id = ?1 AND COALESCE(step_count, 0) = 0",
        [session_id],
    );
    if let Err(rusqlite::Error::SqliteFailure(_, Some(ref msg))) = res {
        if msg.contains("no such column") {
            let _ = conn.execute(
                "DELETE FROM conversation_summaries WHERE conversation_id = ?1",
                [session_id],
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_entry(
        id: &str,
        agent: AgentType,
        dir: Option<&str>,
        fp: &str,
        now: Instant,
        ttl: Duration,
    ) -> StandbyEntry {
        StandbyEntry {
            connection_id: id.to_string(),
            key: StandbyKey {
                instance: AgentInstanceId::default_for(agent),
                working_dir: dir.map(PathBuf::from),
            },
            config_fingerprint: fp.to_string(),
            preferred_mode_id: None,
            preferred_config_values: BTreeMap::new(),
            parked_at: now,
            last_heartbeat_at: now,
            expires_at: now + ttl,
            antigravity_sessions_dir: None,
            antigravity_session_id: None,
        }
    }

    #[test]
    fn park_enforces_lru_capacity_and_replaces_same_key() {
        let now = Instant::now();
        let ttl = Duration::from_secs(60);
        let mut pool = StandbyPool::with_config(StandbyPoolConfig {
            max_entries: 2,
            ttl,
        });

        let e1 = make_entry("c1", AgentType::Antigravity, Some("/a"), "fp1", now, ttl);
        assert!(pool.park(e1).is_empty());

        let e2 = make_entry("c2", AgentType::ClaudeCode, Some("/a"), "fp2", now, ttl);
        assert!(pool.park(e2).is_empty());

        // Same key replaces c1 without touching c2.
        let e1_new = make_entry("c1b", AgentType::Antigravity, Some("/a"), "fp1", now, ttl);
        let evicted = pool.park(e1_new);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].connection_id, "c1");
        assert_eq!(pool.len(), 2);

        // Third distinct key evicts oldest (c2).
        let e3 = make_entry("c3", AgentType::Codex, Some("/b"), "fp3", now, ttl);
        let evicted = pool.park(e3);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].connection_id, "c2");
        assert_eq!(pool.len(), 2);
    }

    #[test]
    fn take_matching_checks_fingerprint_and_expiry() {
        let now = Instant::now();
        let ttl = Duration::from_secs(60);
        let mut pool = StandbyPool::with_config(StandbyPoolConfig {
            max_entries: 2,
            ttl,
        });
        let key = StandbyKey {
            instance: AgentInstanceId::default_for(AgentType::Antigravity),
            working_dir: Some(PathBuf::from("/proj")),
        };

        // Fingerprint mismatch evicts as stale instead of claiming.
        pool.park(make_entry(
            "c1",
            AgentType::Antigravity,
            Some("/proj"),
            "old-fp",
            now,
            ttl,
        ));
        let (claimed, stale) = pool.take_matching(&key, "new-fp", now);
        assert!(claimed.is_none());
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].connection_id, "c1");
        assert!(pool.is_empty());

        // Matching fingerprint + non-expired succeeds.
        pool.park(make_entry(
            "c2",
            AgentType::Antigravity,
            Some("/proj"),
            "new-fp",
            now,
            ttl,
        ));
        let (claimed, stale) = pool.take_matching(&key, "new-fp", now + Duration::from_secs(10));
        assert!(stale.is_empty());
        assert_eq!(claimed.unwrap().connection_id, "c2");

        // Expired entry is returned in stale.
        pool.park(make_entry(
            "c3",
            AgentType::Antigravity,
            Some("/proj"),
            "new-fp",
            now,
            ttl,
        ));
        let (claimed, stale) = pool.take_matching(&key, "new-fp", now + Duration::from_secs(61));
        assert!(claimed.is_none());
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].connection_id, "c3");
    }

    #[test]
    fn touch_matching_slides_ttl_and_promotes_lru() {
        let now = Instant::now();
        let ttl = Duration::from_secs(60);
        let mut pool = StandbyPool::with_config(StandbyPoolConfig {
            max_entries: 2,
            ttl,
        });
        pool.park(make_entry(
            "c1",
            AgentType::Antigravity,
            Some("/a"),
            "fp1",
            now,
            ttl,
        ));
        pool.park(make_entry(
            "c2",
            AgentType::ClaudeCode,
            Some("/a"),
            "fp2",
            now,
            ttl,
        ));

        let key_a = StandbyKey {
            instance: AgentInstanceId::default_for(AgentType::Antigravity),
            working_dir: Some(PathBuf::from("/a")),
        };
        let later = now + Duration::from_secs(50);
        assert!(pool.touch_matching(&key_a, later));

        // At now + 70s, c2 is expired while c1 was slid out to now + 110s.
        let expired = pool.take_expired(now + Duration::from_secs(70));
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].connection_id, "c2");
        assert_eq!(pool.len(), 1);
    }

    #[test]
    fn begin_prewarm_dedups_in_flight_and_parked_keys() {
        let now = Instant::now();
        let ttl = Duration::from_secs(60);
        let mut pool = StandbyPool::with_config(StandbyPoolConfig {
            max_entries: 2,
            ttl,
        });
        let key = StandbyKey {
            instance: AgentInstanceId::default_for(AgentType::Antigravity),
            working_dir: Some(PathBuf::from("/a")),
        };

        assert!(pool.begin_prewarm(key.clone(), now));
        assert!(!pool.begin_prewarm(key.clone(), now), "already in flight");
        pool.finish_prewarm(&key);

        pool.park(make_entry(
            "c1",
            AgentType::Antigravity,
            Some("/a"),
            "fp1",
            now,
            ttl,
        ));
        assert!(!pool.begin_prewarm(key.clone(), now), "already parked");
        assert!(
            pool.begin_prewarm(key, now + Duration::from_secs(61)),
            "expired parked entry allows fresh prewarm"
        );
    }

    #[test]
    fn disabled_pool_refuses_prewarm_and_evicts_parked() {
        let now = Instant::now();
        let mut pool = StandbyPool::with_config(StandbyPoolConfig {
            max_entries: 0,
            ttl: Duration::from_secs(60),
        });
        assert!(!pool.is_enabled());
        let key = StandbyKey {
            instance: AgentInstanceId::default_for(AgentType::Antigravity),
            working_dir: None,
        };
        assert!(!pool.begin_prewarm(key, now));
        let evicted = pool.park(make_entry(
            "c1",
            AgentType::Antigravity,
            None,
            "fp",
            now,
            Duration::from_secs(60),
        ));
        assert_eq!(evicted.len(), 1);
        assert!(pool.is_empty());
    }

    #[test]
    fn discard_empty_antigravity_session_removes_zero_step_and_preserves_non_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let cli_dir = tmp.path().join("antigravity-cli");
        let sessions_dir = cli_dir.join("conversations");
        std::fs::create_dir_all(&sessions_dir).unwrap();

        let summary_db = cli_dir.join(crate::parsers::antigravity::SUMMARY_DB_NAME);
        {
            let conn = rusqlite::Connection::open(&summary_db).unwrap();
            conn.execute(
                "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, step_count INTEGER)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES ('empty-zero', 0), ('empty-table', 0), ('real-chat', 2)",
                [],
            )
            .unwrap();
        }

        // 1. 0-byte db
        std::fs::write(sessions_dir.join("empty-zero.db"), b"").unwrap();
        assert!(discard_empty_antigravity_session(&sessions_dir, "empty-zero"));
        assert!(!sessions_dir.join("empty-zero.db").exists());

        // 2. SQLite db with empty steps table
        {
            let conn = rusqlite::Connection::open(sessions_dir.join("empty-table.db")).unwrap();
            conn.execute(
                "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_payload BLOB)",
                [],
            )
            .unwrap();
        }
        assert!(discard_empty_antigravity_session(
            &sessions_dir,
            "empty-table"
        ));
        assert!(!sessions_dir.join("empty-table.db").exists());

        // 3. SQLite db with 1 step must NEVER be deleted
        {
            let conn = rusqlite::Connection::open(sessions_dir.join("real-chat.db")).unwrap();
            conn.execute(
                "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_payload BLOB)",
                [],
            )
            .unwrap();
            conn.execute("INSERT INTO steps VALUES (0, X'01')", [])
                .unwrap();
        }
        assert!(!discard_empty_antigravity_session(
            &sessions_dir,
            "real-chat"
        ));
        assert!(sessions_dir.join("real-chat.db").exists());

        // 4. Path traversal is rejected
        assert!(!discard_empty_antigravity_session(
            &sessions_dir,
            "../evil"
        ));

        // Summary rows for deleted empty sessions are gone; real-chat remains.
        let conn = rusqlite::Connection::open(&summary_db).unwrap();
        let remaining: Vec<String> = conn
            .prepare("SELECT conversation_id FROM conversation_summaries ORDER BY conversation_id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(remaining, vec!["real-chat".to_string()]);
    }
}
