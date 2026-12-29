//! ZCode's conversations, with those from before Codeg ran ZCode itself.
//!
//! Those went through the community's bridge (`zcode-acp`), and Codeg recorded them
//! ([`acp_transcript`]), as it does for every agent whose history it can't read.
//! ZCode has them in its database, too, mostly under another id: the bridge gave a
//! conversation one before ZCode did.
//!
//! - One that ZCode has all of is read there, under ZCode's id. Codeg puts that on
//!   the conversation when it starts ([`ZCodeHistory::id_at_zcode`]), and on what it
//!   recorded of it, for the time when ZCode's database is gone.
//! - Any other is read from what Codeg recorded, and ZCode can't go on with it
//!   ([`ZCodeHistory::is_only_recorded`]): it has nothing of it any more, or had lost
//!   it once and has the part since then.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use codeg_protocol::agent::AgentEvent;

use super::{bridged_sessions, unreadable, ZCodeParser};
use crate::acp::registry::registry_id_for;
use crate::acp_transcript;
use crate::models::{AgentType, ConversationDetail, ConversationSummary};
use crate::parsers::acp_native::AcpNativeParser;
use crate::parsers::{AgentEnv, AgentParser, ParseError};

/// Where the ZCode app has its accounts: the name the bridge has for the folder, and
/// ZCode's own for the one it is in.
pub const HOME_VAR: &str = "ZCODE_HOME";
pub const HOME_BASE_VAR: &str = "ZCODE_DATA_BASE_DIR";

/// That folder of a process whose environment has `var`. The bridge keeps its list
/// there.
pub fn app_home(user_home: &Path, var: impl Fn(&str) -> Option<String>) -> PathBuf {
    let named = |name: &str| var(name).filter(|value| !value.trim().is_empty());
    match (named(HOME_VAR), named(HOME_BASE_VAR)) {
        (Some(home), _) => home.into(),
        (None, Some(base)) => Path::new(&base).join(".zcode"),
        (None, None) => user_home.join(".zcode"),
    }
}

pub struct ZCodeHistory {
    zcode: ZCodeParser,
    recorded: AcpNativeParser,
    /// Where Codeg's records are.
    records: PathBuf,
    /// Where the app has its accounts, if anywhere.
    home: Option<PathBuf>,
    /// The bridge's list there, once it was needed.
    listed: OnceLock<HashMap<String, String>>,
    /// The records others go on from, once they were needed.
    continued: OnceLock<HashSet<String>>,
}

impl ZCodeHistory {
    pub fn for_env(env: &AgentEnv) -> Self {
        Self::of(env, codeg_base::paths::codeg_acp_transcripts_root())
    }

    /// Of the ZCode launched with `env`, with Codeg's records in `records`.
    pub fn of(env: &AgentEnv, records: PathBuf) -> Self {
        let var = |name: &str| env.var(name);
        let user_home = var(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
        let user_home = user_home.filter(|home| !home.is_empty()).map(PathBuf::from);
        let user_home = user_home.or_else(dirs::home_dir);
        Self::over(
            ZCodeParser::for_env(env),
            records,
            user_home.map(|home| app_home(&home, var)),
        )
    }

    /// Of the ZCode whose files are all in `zcode`, with Codeg's records in
    /// `records`.
    #[cfg(any(test, feature = "test-utils"))]
    pub fn new_in(zcode: PathBuf, records: PathBuf) -> Self {
        Self::over(ZCodeParser::with_base_dir(zcode.clone()), records, Some(zcode))
    }

    fn over(zcode: ZCodeParser, records: PathBuf, home: Option<PathBuf>) -> Self {
        Self {
            zcode,
            recorded: AcpNativeParser::new_in(AgentType::ZCode, records.clone()),
            records,
            home,
            listed: OnceLock::new(),
            continued: OnceLock::new(),
        }
    }

    /// ZCode's id of the conversation the bridge called `id`, if that is another one
    /// and ZCode has all of the conversation.
    pub fn id_at_zcode(&self, id: &str) -> Option<String> {
        let known = self.listed(id).filter(|known| known != id)?;
        let whole = self.before(id).is_empty() && self.zcode_has(&known).unwrap_or(false);
        whole.then_some(known)
    }

    /// The file of what Codeg recorded of `id`, and the one it has once the
    /// conversation is called `own`. `None` when there is none to rename, or another
    /// record goes on from it by its name.
    pub fn record_as(&self, id: &str, own: &str) -> Option<(PathBuf, PathBuf)> {
        let agent = registry_id_for(AgentType::ZCode);
        let continued = self
            .continued
            .get_or_init(|| acp_transcript::superseded_session_ids_in(&self.records, agent));
        if continued.contains(id) {
            return None;
        }
        let file = acp_transcript::transcript_path_in(&self.records, agent, id)?;
        let new = acp_transcript::transcript_path_in(&self.records, agent, own)?;
        (file.is_file() && !new.exists()).then_some((file, new))
    }

    /// Whether what Codeg recorded of `id` is all there is of it, or all but a part.
    pub fn is_only_recorded(&self, id: &str) -> Result<bool, ParseError> {
        if !self.before(id).is_empty() {
            return Ok(true);
        }
        let agent = registry_id_for(AgentType::ZCode);
        if !acp_transcript::has_entries_in(&self.records, agent, id) {
            return Ok(false);
        }
        Ok(!self.zcode_has(id)?)
    }

    fn listed(&self, id: &str) -> Option<String> {
        let home = self.home.as_ref()?;
        self.listed.get_or_init(|| bridged_sessions(home)).get(id).cloned()
    }

    /// The recorded conversations that `id` goes on from, which ZCode had lost.
    fn before(&self, id: &str) -> Vec<String> {
        let agent = registry_id_for(AgentType::ZCode);
        acp_transcript::continuation_ancestors_in(&self.records, agent, id)
    }

    fn zcode_has(&self, id: &str) -> Result<bool, ParseError> {
        match self.zcode.session(id) {
            Ok((db, session)) => {
                let messages = db.outline(&session.id).map_err(unreadable)?;
                Ok(!messages.is_empty())
            }
            Err(ParseError::ConversationNotFound(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn reader_of(&self, id: &str) -> &dyn AgentParser {
        // Where ZCode's database can't be read, there still is what was recorded.
        if self.is_only_recorded(id).unwrap_or(true) {
            &self.recorded
        } else {
            &self.zcode
        }
    }
}

impl AgentParser for ZCodeHistory {
    fn list_conversations(&self) -> Result<Vec<ConversationSummary>, ParseError> {
        let recorded = self.recorded.list_conversations()?;
        let mut all = match self.zcode.list_conversations() {
            Ok(all) => all,
            Err(error) if recorded.is_empty() => return Err(error),
            Err(error) => {
                tracing::warn!(
                    target: "codeg_lib::parsers::zcode",
                    %error,
                    "only the conversations Codeg recorded are listed"
                );
                Vec::new()
            }
        };
        let known: HashSet<String> = all.iter().map(|summary| summary.id.clone()).collect();
        let at_zcode = |id: &String| self.listed(id).unwrap_or_else(|| id.clone());
        // What ZCode has a part of only.
        let mut parts = HashSet::new();
        let mut only_recorded = Vec::new();
        for summary in recorded {
            let before = self.before(&summary.id);
            if before.is_empty() && known.contains(&at_zcode(&summary.id)) {
                continue;
            }
            parts.extend(before.iter().chain([&summary.id]).map(at_zcode));
            only_recorded.push(summary);
        }
        all.retain(|summary| !parts.contains(&summary.id));
        all.extend(only_recorded);
        Ok(all)
    }

    fn get_conversation(&self, conversation_id: &str) -> Result<ConversationDetail, ParseError> {
        self.reader_of(conversation_id).get_conversation(conversation_id)
    }

    fn own_record_contains(&self, conversation_id: &str, needle: &str) -> Option<bool> {
        self.reader_of(conversation_id)
            .own_record_contains(conversation_id, needle)
    }

    fn read_events(
        &self,
        conversation_id: &str,
        segment: &str,
    ) -> Result<Vec<AgentEvent>, ParseError> {
        self.reader_of(conversation_id)
            .read_events(conversation_id, segment)
    }
}

/// What the bridge and ZCode left on a computer, for tests.
#[cfg(any(test, feature = "test-utils"))]
pub mod testing {
    use rusqlite::{params, Connection};
    use serde_json::json;

    use super::*;
    use crate::acp_transcript::{append_line_in, TranscriptHeader};

    /// The conversation `id` in the database of the ZCode whose files are in
    /// `folder`: the user said `said`, and was answered.
    pub fn at_zcode(folder: &Path, id: &str, said: &str) {
        std::fs::create_dir_all(folder.join("cli/db")).unwrap();
        let db = Connection::open(folder.join("cli/db/db.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS session (id text primary key, parent_id text, \
             directory text not null, title text not null, revert text, \
             time_created integer not null, time_updated integer not null, \
             task_type text, time_deleted integer);
             CREATE TABLE IF NOT EXISTS message (id text primary key, session_id text, \
             time_created integer not null, data text not null, sequence integer);
             CREATE TABLE IF NOT EXISTS part (id text primary key, message_id text, \
             session_id text, time_created integer not null, data text not null, \
             sequence integer);
             CREATE TABLE IF NOT EXISTS session_entry (id text primary key, session_id text, \
             type text, time_created integer not null, data text not null);
             CREATE TABLE IF NOT EXISTS session_target (session_id text primary key, \
             status text not null);",
        )
        .unwrap();
        db.execute(
            "INSERT INTO session (id, directory, title, time_created, time_updated, task_type) \
             VALUES (?1, '/work/app', '', 1000, 2000, 'interactive')",
            [id],
        )
        .unwrap();
        let user = json!({
            "role": "user",
            "semantics": {
                "origin": "real_user", "kind": "user_message", "uiVisibility": "visible",
            },
        });
        let reply = json!({
            "role": "assistant", "modelId": "glm-5", "finish": "stop",
            "time": { "created": 1_500, "completed": 2_000 },
            "semantics": { "origin": "agent_runtime", "uiVisibility": "visible" },
        });
        for (nth, (data, text)) in [(user, said), (reply, "Done.")].into_iter().enumerate() {
            let message = format!("{id}/m{nth}");
            let at = 1_000 + 500 * i64::try_from(nth).unwrap();
            db.execute(
                "INSERT INTO message (id, session_id, time_created, data) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![message, id, at, data.to_string()],
            )
            .unwrap();
            let part = json!({ "type": "text", "text": text });
            db.execute(
                "INSERT INTO part (id, message_id, session_id, time_created, data) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![format!("{message}/p"), message, id, at, part.to_string()],
            )
            .unwrap();
        }
    }

    /// The conversation `id` as Codeg recorded it in `records`, in which the user
    /// said `said`; it goes on from `before`.
    pub fn recorded(records: &Path, id: &str, said: &str, before: Option<&str>) {
        let agent = registry_id_for(AgentType::ZCode);
        let mut header = TranscriptHeader::new("zcode", id, "/work/app", 1_000);
        header.continues_from = before.map(str::to_owned);
        append_line_in(records, agent, id, &serde_json::to_string(&header).unwrap());
        let prompt = json!([{ "type": "text", "text": said }]);
        let prompt = json!({ "t": 1_100, "k": "prompt", "p": prompt });
        append_line_in(records, agent, id, &prompt.to_string());
    }

    /// The list the bridge keeps in `home`: its ids with ZCode's.
    pub fn bridge_list(home: &Path, ids: &[(&str, &str)]) {
        let list: serde_json::Map<_, _> = ids
            .iter()
            .map(|(id, known)| {
                let entry = json!({ "cwd": "/work/app", "zcodeSid": known, "createdAt": 1 });
                (id.to_string(), entry)
            })
            .collect();
        std::fs::create_dir_all(home.join("v2")).unwrap();
        let file = home.join("v2/acp-lazy-sessions.json");
        std::fs::write(file, serde_json::Value::from(list).to_string()).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{at_zcode, bridge_list, recorded};
    use super::*;
    use crate::models::ContentBlock;

    struct Computer {
        dir: tempfile::TempDir,
    }

    impl Computer {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
            }
        }

        fn zcode(&self) -> PathBuf {
            self.dir.path().join(".zcode")
        }

        fn records(&self) -> PathBuf {
            self.dir.path().join("records")
        }

        fn history(&self) -> ZCodeHistory {
            ZCodeHistory::new_in(self.zcode(), self.records())
        }

        fn listed(&self) -> Vec<String> {
            let all = self.history().list_conversations().unwrap();
            let mut ids: Vec<String> = all.into_iter().map(|summary| summary.id).collect();
            ids.sort();
            ids
        }

        /// What the user said in `id`.
        fn said(&self, id: &str) -> Vec<String> {
            let detail = self.history().get_conversation(id).unwrap();
            assert_eq!(detail.summary.agent_type, AgentType::ZCode);
            let blocks = detail.turns.into_iter().flat_map(|turn| turn.blocks);
            blocks
                .filter_map(|block| match block {
                    ContentBlock::Text { text } if text != "Done." => Some(text),
                    _ => None,
                })
                .collect()
        }
    }

    #[test]
    fn what_zcode_has_all_of_is_read_there_and_listed_once() {
        let computer = Computer::new();
        at_zcode(&computer.zcode(), "sess_1", "one, at ZCode");
        at_zcode(&computer.zcode(), "sess_2", "two, at ZCode");
        at_zcode(&computer.zcode(), "sess_3", "said in the app");
        // The bridge had an id of its own for the first, and ZCode's for the second.
        recorded(&computer.records(), "b1", "one, recorded", None);
        recorded(&computer.records(), "sess_2", "two, recorded", None);
        bridge_list(&computer.zcode(), &[("b1", "sess_1")]);

        assert_eq!(computer.listed(), ["sess_1", "sess_2", "sess_3"]);
        let history = computer.history();
        assert_eq!(history.id_at_zcode("b1").as_deref(), Some("sess_1"));
        assert_eq!(history.id_at_zcode("sess_2"), None);
        for (id, said) in [
            ("sess_1", "one, at ZCode"),
            ("sess_2", "two, at ZCode"),
            ("sess_3", "said in the app"),
        ] {
            assert!(!history.is_only_recorded(id).unwrap(), "{id}");
            assert_eq!(computer.said(id), [said]);
            assert_eq!(history.own_record_contains(id, said), Some(true));
        }
    }

    #[test]
    fn what_zcode_hasnt_got_is_read_from_codegs_record() {
        let computer = Computer::new();
        recorded(&computer.records(), "b1", "nobody knows it", None);
        recorded(&computer.records(), "b2", "ZCode forgot it", None);
        recorded(&computer.records(), "sess_9", "deleted in the app", None);
        bridge_list(&computer.zcode(), &[("b2", "sess_2")]);
        for has_database in [false, true] {
            if has_database {
                at_zcode(&computer.zcode(), "sess_1", "another one");
            }
            let history = computer.history();
            for (id, said) in [
                ("b1", "nobody knows it"),
                ("b2", "ZCode forgot it"),
                ("sess_9", "deleted in the app"),
            ] {
                assert_eq!(history.id_at_zcode(id), None, "{id}");
                assert!(history.is_only_recorded(id).unwrap(), "{id}");
                assert_eq!(computer.said(id), [said]);
                let events = history.read_events(id, "s0").unwrap();
                assert!(events
                    .iter()
                    .any(|event| matches!(event, AgentEvent::ItemUpsert { .. })));
                // Codeg wrote it: it doesn't say that ZCode got it.
                assert_eq!(history.own_record_contains(id, said), None);
            }
        }
        assert_eq!(computer.listed(), ["b1", "b2", "sess_1", "sess_9"]);
        // One that neither has isn't Codeg's to go on with.
        assert!(!computer.history().is_only_recorded("sess_0").unwrap());
    }

    #[test]
    fn a_record_is_renamed_unless_another_needs_its_name() {
        let computer = Computer::new();
        for (id, before) in [("b1", None), ("b2", None), ("b3", Some("b2")), ("sess_4", None)] {
            recorded(&computer.records(), id, "hello", before);
        }
        let history = computer.history();
        let folder = computer.records().join(registry_id_for(AgentType::ZCode));
        let files = (folder.join("b1.jsonl"), folder.join("sess_1.jsonl"));
        assert_eq!(history.record_as("b1", "sess_1"), Some(files));
        assert_eq!(history.record_as("b2", "sess_2"), None, "another goes on from it");
        assert_eq!(history.record_as("b1", "sess_4"), None, "there is one");
        assert_eq!(history.record_as("b9", "sess_9"), None, "nothing was recorded");
    }

    /// The bridge couldn't open the conversation once, and it went on in a new
    /// session: ZCode has each part by itself.
    #[test]
    fn one_zcode_has_in_parts_is_read_and_listed_as_a_whole() {
        let computer = Computer::new();
        at_zcode(&computer.zcode(), "sess_1", "first");
        at_zcode(&computer.zcode(), "sess_2", "then");
        recorded(&computer.records(), "b1", "first", None);
        recorded(&computer.records(), "b2", "then", Some("b1"));
        bridge_list(&computer.zcode(), &[("b1", "sess_1"), ("b2", "sess_2")]);

        assert_eq!(computer.listed(), ["b2"]);
        assert_eq!(computer.said("b2"), ["first", "then"]);
        assert_eq!(computer.history().id_at_zcode("b2"), None);
        assert!(computer.history().is_only_recorded("b2").unwrap());
    }

    #[test]
    fn a_database_that_cant_be_read_hides_nothing_codeg_recorded() {
        let computer = Computer::new();
        recorded(&computer.records(), "b1", "hello", None);
        let db = computer.zcode().join("cli/db/db.sqlite");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(&db, "this is no database, however long the text of it gets").unwrap();
        assert_eq!(computer.listed(), ["b1"]);
        assert_eq!(computer.said("b1"), ["hello"]);
        assert!(computer.history().is_only_recorded("b1").is_err());
        assert_eq!(computer.history().id_at_zcode("b1"), None);
    }

    #[test]
    fn the_accounts_are_where_the_variables_say() {
        let user = Path::new("/home/me");
        assert_eq!(app_home(user, |_| None), Path::new("/home/me/.zcode"));
        let base = |name: &str| (name == HOME_BASE_VAR).then(|| "/data".to_owned());
        assert_eq!(app_home(user, base), Path::new("/data/.zcode"));
        let home = |name: &str| (name == HOME_VAR).then(|| "/z".to_owned());
        assert_eq!(app_home(user, home), Path::new("/z"));
    }
}
