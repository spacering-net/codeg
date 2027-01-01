use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Seek};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{AgentEvent, Failure, FailureClass, StopReason};
use serde_json::{Map, Value};
use walkdir::WalkDir;

use crate::history_events::{self, ConvertHooks, NativeIds, TurnCtx};
use crate::models::*;
use crate::parsers::{
    folder_name_from_path, title_from_user_text, truncate_str, AgentEnv, AgentParser, ParseError,
};

pub struct GeminiParser {
    base_dir: PathBuf,
}

impl Default for GeminiParser {
    fn default() -> Self {
        Self::new()
    }
}

impl GeminiParser {
    pub fn new() -> Self {
        Self::for_env(&AgentEnv::inherited())
    }

    /// The history of the Gemini CLI launched with `env`.
    pub fn for_env(env: &AgentEnv) -> Self {
        Self {
            base_dir: resolve_gemini_base_dir_for_env(env),
        }
    }

    /// Test-only constructor that lets callers point the parser at a fixture
    /// directory instead of `~/.gemini`.
    #[cfg(any(test, feature = "test-utils"))]
    pub fn with_base_dir(base_dir: PathBuf) -> Self {
        Self { base_dir }
    }

    fn tmp_dir(&self) -> PathBuf {
        self.base_dir.join("tmp")
    }

    fn history_dir(&self) -> PathBuf {
        self.base_dir.join("history")
    }

    fn projects_json_path(&self) -> PathBuf {
        self.base_dir.join("projects.json")
    }

    /// Gemini writes two shapes under a project's `chats/` directory:
    ///
    /// - a main session as `chats/session-<ts>-<shortId>.json[l]`;
    /// - a SUBAGENT session as `chats/<parentSessionId>/<sessionId>.jsonl` —
    ///   one directory deeper and with NO `session-` prefix
    ///   (`ChatRecordingService::initialize`, gemini-cli 0.60.0).
    ///
    /// Requiring both the prefix and `chats` as the immediate parent — what this
    /// used to do — made every subagent transcript invisible. Accept both
    /// layouts; anything else under `chats/` that fails to parse is skipped by
    /// the callers anyway.
    fn is_chat_file(path: &Path) -> bool {
        let Some(extension) = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
        else {
            return false;
        };
        if !matches!(extension.as_str(), "json" | "jsonl") {
            return false;
        }
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let parent_name = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str());

        if parent_name == Some("chats") {
            return file_name.starts_with("session-");
        }

        // Subagent transcript: `chats/<parentSessionId>/<sessionId>.jsonl`.
        path.parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            == Some("chats")
    }

    /// The parent session id a subagent transcript belongs to, i.e. the
    /// directory name in `chats/<parentSessionId>/<sessionId>.jsonl`. `None`
    /// for a main session (whose parent directory IS `chats`).
    fn subagent_parent_id_from_chat_path(path: &Path) -> Option<String> {
        let parent = path.parent()?;
        let parent_name = parent.file_name()?.to_str()?;
        if parent_name == "chats" {
            return None;
        }
        (parent.parent()?.file_name()?.to_str()? == "chats")
            .then(|| parent_name.to_string())
    }

    /// What this session's subagents spent: `(when, usage)` per billed call.
    ///
    /// gemini-cli records a subagent as a session of its own at
    /// `chats/<parentSessionId>/<sessionId>.jsonl` (`kind: "subagent"`), which
    /// `parent_id` keeps out of the conversation list — and nothing counted its
    /// tokens. Each subagent's own subagents sit under ITS session id in turn,
    /// so the walk follows every generation, each session once. Every billed
    /// reply each file records counts ([`Self::billed_replies`]), compacted
    /// away or not.
    fn subagent_spend(path: &Path, session_id: &str) -> Vec<(Option<DateTime<Utc>>, TurnUsage)> {
        // The `chats/` directory the session file lives in, a level up for a
        // subagent's own file.
        let Some(parent) = path.parent() else {
            return Vec::new();
        };
        let chats = if parent.file_name().and_then(|n| n.to_str()) == Some("chats") {
            parent
        } else {
            match parent.parent() {
                Some(chats) => chats,
                None => return Vec::new(),
            }
        };

        let mut spend = Vec::new();
        let mut walked: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut pending = vec![session_id.to_string()];
        while let Some(id) = pending.pop() {
            if !super::is_safe_subagent_id(&id) || !walked.insert(id.clone()) {
                continue;
            }
            let Ok(entries) = fs::read_dir(chats.join(&id)) else {
                continue;
            };
            let mut files: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|file| Self::is_chat_file(file))
                .collect();
            files.sort();
            for file in files {
                let Ok(chat) = fs::File::open(&file) else {
                    continue;
                };
                let mut billed: Vec<_> = Self::billed_replies(&chat).into_values().collect();
                billed.sort_by_key(|(at, _)| *at);
                spend.extend(billed);
                if let Some(child) = Self::parse_chat_value(&file, &chat)
                    .as_ref()
                    .and_then(|value| value.get("sessionId"))
                    .and_then(Value::as_str)
                {
                    pending.push(child.to_string());
                }
            }
        }
        spend
    }

    /// Every billed reply a chat file records, by message id: `(when, usage)`.
    ///
    /// The transcript is what REPLAYING the file leaves, and replay drops
    /// replies that were billed all the same: a `$rewindTo` cuts the ones after
    /// its target, and a compaction rewrites the history as a `$set.messages`
    /// snapshot whose summary turns get fresh ids — the replies it summarized
    /// are simply gone from it, though their records, tokens included, are
    /// still in the file (gemini-cli 0.60.0 `GeminiChat::setHistory` →
    /// `updateMessagesFromHistory`; from 0.64.0 a `$patch` names them in
    /// `removeIds` instead). So the spend is read off every record
    /// instead: each reply line, and each reply inside a `$set.messages`
    /// array, keyed by its id so a reply restated as it updates — or kept, id
    /// and tokens intact, in a snapshot — counts once (its largest reading).
    /// A record with no id cannot be matched and is left to the transcript.
    /// Replies are found wherever replay finds them: their own lines, a
    /// metadata record's `messages`, a whole-file chat (`.json`, or JSON under a
    /// `.jsonl` name), and `$set.messages` snapshots.
    fn billed_replies(chat: &fs::File) -> HashMap<String, (Option<DateTime<Utc>>, TurnUsage)> {
        // Every top-level record: the file itself when it is one JSON document
        // (a `.json` chat, or one stored under a `.jsonl` name — replay accepts
        // both; a line of it may parse alone, which says nothing), else each
        // JSONL line.
        let whole = match super::read_json::<Value>(chat) {
            Ok(whole) => Some(whole),
            Err(ParseError::Json(error)) if !error.is_io() => None,
            Err(_) => return HashMap::new(),
        };
        let by_line = if whole.is_none() {
            let Ok(lines) = Self::lines(chat) else {
                return HashMap::new();
            };
            Some(lines)
        } else {
            None
        };
        let mut unreadable = false;
        let lines = by_line
            .into_iter()
            .flatten()
            .map_while(|line| {
                unreadable |= line.is_err();
                line.ok()
            })
            .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok());
        // A reply can be a record of its own, or sit in a `messages` array —
        // a metadata record's, a whole-file chat's, or a `$set` snapshot's.
        let records = whole.into_iter().chain(lines).flat_map(|mut root| {
            let nested: Vec<Value> = ["/messages", "/$set/messages"]
                .into_iter()
                .filter_map(|at| match root.pointer_mut(at)?.take() {
                    Value::Array(messages) => Some(messages),
                    _ => None,
                })
                .flatten()
                .collect();
            std::iter::once(root).chain(nested)
        });

        let mut billed: HashMap<String, (Option<DateTime<Utc>>, TurnUsage)> = HashMap::new();
        for record in records {
            let is_reply = matches!(
                record
                    .get("type")
                    .and_then(Value::as_str)
                    .map(str::to_ascii_lowercase)
                    .as_deref(),
                Some("gemini" | "assistant" | "model")
            );
            let Some(id) = record.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(usage) = is_reply.then(|| Self::parse_usage(&record)).flatten() else {
                continue;
            };
            let total = |u: &TurnUsage| {
                u.input_tokens
                    .saturating_add(u.output_tokens)
                    .saturating_add(u.cache_read_input_tokens)
            };
            match billed.get(id) {
                Some((_, kept)) if total(kept) >= total(&usage) => {}
                _ => {
                    billed.insert(
                        id.to_string(),
                        (Self::parse_timestamp(record.get("timestamp")), usage),
                    );
                }
            }
        }
        if unreadable {
            // Part of what it spent is no answer.
            return HashMap::new();
        }
        billed
    }

    /// The lines of `chat` from the first on.
    fn lines(
        mut chat: &fs::File,
    ) -> std::io::Result<impl Iterator<Item = std::io::Result<String>> + '_> {
        chat.rewind()?;
        Ok(BufReader::new(chat).lines())
    }

    /// The chat in the file at `path`, which `chat` is: what was looked up in
    /// it and what is read are of one file, whatever `path` names since.
    fn parse_chat_value(path: &Path, chat: &fs::File) -> Option<Value> {
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase());
        if extension.as_deref() == Some("jsonl") {
            let lines = Self::lines(chat).ok()?;
            Self::parse_jsonl_chat_value(lines, || Self::parse_legacy_record_value(chat))
        } else {
            super::read_json(chat).ok()
        }
    }

    /// Insert or REPLACE a message record, keeping the position it was first
    /// seen at. Gemini's reader is `messagesMap.set(id, record)` on a JS `Map`
    /// — a whole-record overwrite that preserves insertion order. The previous
    /// per-field merge kept stale keys (a `toolCalls` array from an earlier
    /// partial write survived a later record that dropped it), which surfaced
    /// as ghost tool calls in the transcript.
    fn upsert_message(
        messages: &mut Vec<Value>,
        index_by_id: &mut HashMap<String, usize>,
        id: &str,
        value: Value,
    ) {
        match index_by_id.get(id).copied() {
            Some(index) => messages[index] = value,
            None => {
                index_by_id.insert(id.to_string(), messages.len());
                messages.push(value);
            }
        }
    }

    /// `{"$rewindTo": "<id>"}` — drop that message and everything after it.
    /// When the id is unknown gemini clears the WHOLE history rather than
    /// leaving it untouched, so a rewind onto an already-rewound target does not
    /// resurrect anything.
    fn apply_rewind(
        messages: &mut Vec<Value>,
        index_by_id: &mut HashMap<String, usize>,
        rewind_id: &str,
    ) {
        match index_by_id.get(rewind_id).copied() {
            Some(index) => {
                messages.truncate(index);
                index_by_id.retain(|_, position| *position < index);
            }
            None => {
                messages.clear();
                index_by_id.clear();
            }
        }
    }

    /// The id of a message, or of a tool call.
    fn record_id(record: &Value) -> Option<&str> {
        record.get("id").and_then(Value::as_str)
    }

    fn patch_list<'a>(patch: &'a Map<String, Value>, key: &str) -> &'a [Value] {
        patch
            .get(key)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// `{id, content?, toolCalls?: [{id, result?}]}` — new content for that
    /// message, and new results for its tool calls. An id the history doesn't
    /// have is passed over, a message's or a call's.
    fn patch_message(
        messages: &mut [Value],
        index_by_id: &HashMap<String, usize>,
        patch: &Map<String, Value>,
    ) {
        let Some(message) = patch
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| index_by_id.get(id))
            .and_then(|index| messages[*index].as_object_mut())
        else {
            return;
        };
        if let Some(content) = patch.get("content") {
            message.insert("content".to_string(), content.clone());
        }
        let Some(calls) = message.get_mut("toolCalls").and_then(Value::as_array_mut) else {
            return;
        };
        for change in Self::patch_list(patch, "toolCalls") {
            let (Some(id), Some(result)) = (Self::record_id(change), change.get("result")) else {
                continue;
            };
            if let Some(call) = calls
                .iter_mut()
                .find(|call| Self::record_id(call) == Some(id))
                .and_then(Value::as_object_mut)
            {
                call.insert("result".to_string(), result.clone());
            }
        }
    }

    /// `{"$patch": {…}}` — what a history sync changed, in this order: the one
    /// message the patch itself names, each of `updates`, the messages
    /// `removeIds` drops, and `orderIds`, which moves the messages it names to
    /// the end in its order and leaves the others in front of them.
    fn apply_patch(
        messages: &mut Vec<Value>,
        index_by_id: &mut HashMap<String, usize>,
        patch: &Map<String, Value>,
    ) {
        Self::patch_message(messages, index_by_id, patch);
        for update in Self::patch_list(patch, "updates") {
            if let Some(update) = update.as_object() {
                Self::patch_message(messages, index_by_id, update);
            }
        }

        let removed: std::collections::HashSet<&str> = Self::patch_list(patch, "removeIds")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        messages.retain(|message| Self::record_id(message).is_none_or(|id| !removed.contains(id)));

        let mut places: HashMap<&str, usize> = HashMap::new();
        for id in Self::patch_list(patch, "orderIds")
            .iter()
            .filter_map(Value::as_str)
        {
            let next = places.len() + 1;
            places.entry(id).or_insert(next);
        }
        // Stable: the messages without a place keep the order they have.
        messages.sort_by_key(|message| {
            Self::record_id(message)
                .and_then(|id| places.get(id).copied())
                .unwrap_or(0)
        });

        index_by_id.clear();
        for (index, message) in messages.iter().enumerate() {
            if let Some(id) = Self::record_id(message) {
                index_by_id.insert(id.to_string(), index);
            }
        }
    }

    fn absorb_inline_messages(
        messages: &mut Vec<Value>,
        index_by_id: &mut HashMap<String, usize>,
        list: &[Value],
    ) {
        for message in list {
            // `isMessageRecord` upstream: a string `id` is the whole test.
            let Some(id) = message.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            Self::upsert_message(messages, index_by_id, id, message.clone());
        }
    }

    /// Replay a `.jsonl` transcript the way gemini-cli's own
    /// `loadConversationRecord` (packages/core/src/services/chatRecordingService.ts,
    /// 0.74.1) does. It classifies each line into one of five record kinds, in
    /// this order:
    ///
    /// 1. `$rewindTo` (string)  — truncate from that id; clear all if unknown.
    /// 2. `$patch` (object)     — what a history sync changed (see
    ///    [`Self::apply_patch`]); written since 0.64.0.
    /// 3. `id` (string)         — a message; whole-record replace, position kept.
    /// 4. `$set` (object)       — metadata merge; a `$set.messages` ARRAY CLEARS
    ///    the history and rebuilds it from that array.
    /// 5. `sessionId` + `projectHash` (both strings) — metadata merge, plus any
    ///    inline `messages` array APPENDED (not cleared).
    ///
    /// `GeminiChat.initialize()` reconciles history on startup, and resumes,
    /// aborted prompts and context compression do too. Up to 0.63 each of these
    /// rewrote the full array, so most transcripts of those versions carry their
    /// messages inside `$set.messages`; later ones carry the difference in a
    /// `$patch`.
    ///
    /// A line that is not valid JSON is SKIPPED (upstream wraps `JSON.parse` in
    /// its own try/catch); it used to abort the entire file, so one truncated
    /// write made a whole session disappear. `legacy` reads the file as one
    /// record ([`Self::parse_legacy_record_value`]).
    fn parse_jsonl_chat_value(
        lines: impl Iterator<Item = std::io::Result<String>>,
        legacy: impl FnOnce() -> Option<Value>,
    ) -> Option<Value> {
        let mut metadata = Map::new();
        let mut messages: Vec<Value> = Vec::new();
        let mut index_by_id: HashMap<String, usize> = HashMap::new();

        for line in lines {
            let line = line.ok()?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let Some(object) = value.as_object() else {
                continue;
            };

            if let Some(rewind_id) = object.get("$rewindTo").and_then(|v| v.as_str()) {
                Self::apply_rewind(&mut messages, &mut index_by_id, rewind_id);
                continue;
            }

            if let Some(patch) = object.get("$patch").and_then(|v| v.as_object()) {
                Self::apply_patch(&mut messages, &mut index_by_id, patch);
                continue;
            }

            // Own the id before handing `value` over: `object` borrows `value`,
            // so a `&str` into it cannot survive the move.
            if let Some(id) = object.get("id").and_then(|v| v.as_str()).map(str::to_string) {
                Self::upsert_message(&mut messages, &mut index_by_id, &id, value);
                continue;
            }

            if let Some(set) = object.get("$set").and_then(|v| v.as_object()) {
                if let Some(list) = set.get("messages").and_then(|v| v.as_array()) {
                    messages.clear();
                    index_by_id.clear();
                    Self::absorb_inline_messages(&mut messages, &mut index_by_id, list);
                }
                for (key, value) in set {
                    metadata.insert(key.clone(), value.clone());
                }
                continue;
            }

            let is_partial_metadata = object
                .get("sessionId")
                .and_then(|v| v.as_str())
                .is_some()
                && object.get("projectHash").and_then(|v| v.as_str()).is_some();
            if is_partial_metadata {
                for (key, value) in object {
                    metadata.insert(key.clone(), value.clone());
                }
                if let Some(list) = object.get("messages").and_then(|v| v.as_array()) {
                    Self::absorb_inline_messages(&mut messages, &mut index_by_id, list);
                }
            }
        }

        let has_session_id = metadata.get("sessionId").and_then(|v| v.as_str()).is_some();
        let has_project_hash = metadata
            .get("projectHash")
            .and_then(|v| v.as_str())
            .is_some();

        if !has_session_id || !has_project_hash {
            // `parseLegacyRecordFallback`: re-read the file as ONE JSON object.
            if let Some(legacy) = legacy() {
                return Some(legacy);
            }
            // Upstream gives up here. codeg keeps a transcript that named its
            // own session: `projectHash` is metadata codeg never reads, and
            // dropping the session would hide history the user can still see in
            // gemini's own `/resume` list for older files.
            if !has_session_id {
                return None;
            }
        }

        metadata.insert("messages".to_string(), Value::Array(messages));
        Some(Value::Object(metadata))
    }

    /// The pre-JSONL layout: the whole file is a single object carrying
    /// `sessionId` and a `messages` array (`parseLegacyRecordFallback`).
    fn parse_legacy_record_value(chat: &fs::File) -> Option<Value> {
        let value: Value = super::read_json(chat).ok()?;
        value.get("sessionId").and_then(|v| v.as_str())?;
        Some(value)
    }

    fn list_chat_files(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = Vec::new();

        // Scan both tmp/ (active sessions) and history/ (archived sessions)
        for dir in [self.tmp_dir(), self.history_dir()] {
            if !dir.exists() {
                continue;
            }
            let found = WalkDir::new(&dir)
                .into_iter()
                .filter_map(|e| e.ok())
                .map(|e| e.path().to_path_buf())
                .filter(|p| p.is_file() && Self::is_chat_file(p));
            files.extend(found);
        }

        files.sort();
        files.dedup();
        files
    }

    /// The project directory name that owns this transcript: the component
    /// directly above the `chats/` directory. Walking a fixed two levels up —
    /// what this used to do — lands on `chats` itself for a subagent transcript
    /// (`<alias>/chats/<parentSessionId>/<sessionId>.jsonl`), which would then be
    /// looked up as a project alias and never resolve.
    fn project_alias_from_chat_path(path: &Path) -> Option<String> {
        let components: Vec<_> = path.iter().collect();
        let chats_index = components
            .iter()
            .rposition(|component| component.to_str() == Some("chats"))?;
        let alias = components.get(chats_index.checked_sub(1)?)?;
        Some(alias.to_string_lossy().to_string())
    }

    fn read_project_root_file(path: PathBuf) -> Option<String> {
        let raw = fs::read_to_string(path).ok()?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    fn resolve_project_root(&self, alias: &str) -> Option<String> {
        let tmp_root = self.tmp_dir().join(alias).join(".project_root");
        if let Some(path) = Self::read_project_root_file(tmp_root) {
            return Some(path);
        }

        let history_root = self.history_dir().join(alias).join(".project_root");
        if let Some(path) = Self::read_project_root_file(history_root) {
            return Some(path);
        }

        self.resolve_project_root_from_projects_json(alias)
    }

    fn resolve_project_root_from_projects_json(&self, alias: &str) -> Option<String> {
        let raw = fs::read_to_string(self.projects_json_path()).ok()?;
        let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let projects = value.get("projects")?.as_object()?;
        projects
            .iter()
            .find_map(|(path, mapped_alias)| (mapped_alias.as_str() == Some(alias)).then_some(path))
            .map(|s| s.to_string())
    }

    fn parse_timestamp(value: Option<&serde_json::Value>) -> Option<DateTime<Utc>> {
        value.and_then(|v| v.as_str()?.parse::<DateTime<Utc>>().ok())
    }

    fn extract_text(value: &Value) -> Option<String> {
        match value {
            Value::String(text) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            }
            Value::Array(items) => {
                let mut parts = Vec::new();
                for item in items {
                    if let Some(text) = item.get("text").and_then(Self::extract_text) {
                        parts.push(text);
                    } else if let Some(text) = Self::extract_text(item) {
                        parts.push(text);
                    }
                }
                if parts.is_empty() {
                    None
                } else {
                    Some(parts.join("\n"))
                }
            }
            Value::Object(map) => {
                if let Some(text) = map.get("text").and_then(Self::extract_text) {
                    return Some(text);
                }
                if let Some(text) = map.get("message").and_then(Self::extract_text) {
                    return Some(text);
                }
                None
            }
            _ => None,
        }
    }

    fn extract_message_text(message: &Value) -> Option<String> {
        message
            .get("content")
            .and_then(Self::extract_text)
            .or_else(|| message.get("message").and_then(Self::extract_text))
    }

    fn parse_data_uri_image(raw: &str) -> Option<(String, String)> {
        let trimmed = raw.trim();
        let without_prefix = trimmed.strip_prefix("data:")?;
        let marker = ";base64,";
        let marker_idx = without_prefix.find(marker)?;
        let mime_type = without_prefix.get(..marker_idx)?.trim();
        if !mime_type.starts_with("image/") {
            return None;
        }
        let data = without_prefix.get(marker_idx + marker.len()..)?.trim();
        if data.is_empty() {
            return None;
        }
        Some((mime_type.to_string(), data.to_string()))
    }

    fn parse_user_image_part(part: &Value) -> Option<ContentBlock> {
        let inline = part
            .get("inlineData")
            .or_else(|| part.get("inline_data"))
            .unwrap_or(part);
        let data = inline
            .get("data")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())?;

        if let Some((mime_type, data)) = Self::parse_data_uri_image(data) {
            return Some(ContentBlock::Image {
                data,
                mime_type,
                uri: None,
            });
        }

        let mime_type = inline
            .get("mimeType")
            .or_else(|| inline.get("mime_type"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|m| !m.is_empty() && m.starts_with("image/"))?;
        let uri = inline
            .get("fileUri")
            .or_else(|| inline.get("uri"))
            .and_then(|u| u.as_str())
            .map(|s| s.to_string());

        Some(ContentBlock::Image {
            data: data.to_string(),
            mime_type: mime_type.to_string(),
            uri,
        })
    }

    fn parse_user_blocks(message: &Value) -> Vec<ContentBlock> {
        let mut blocks = Vec::new();
        let content = match message.get("content") {
            Some(c) => c,
            None => {
                if let Some(text) = message.get("message").and_then(Self::extract_text) {
                    blocks.push(ContentBlock::Text { text });
                }
                return blocks;
            }
        };

        if let Some(text) = content
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
        {
            blocks.push(ContentBlock::Text { text });
            return blocks;
        }

        if let Some(parts) = content.as_array() {
            for part in parts {
                if let Some(text) = part.get("text").and_then(Self::extract_text) {
                    blocks.push(ContentBlock::Text { text });
                } else if let Some(text) = Self::extract_text(part) {
                    blocks.push(ContentBlock::Text { text });
                }

                if let Some(image) = Self::parse_user_image_part(part) {
                    blocks.push(image);
                }
            }
            return blocks;
        }

        if let Some(image) = Self::parse_user_image_part(content) {
            blocks.push(image);
            return blocks;
        }

        if let Some(text) = Self::extract_text(content) {
            blocks.push(ContentBlock::Text { text });
        }

        blocks
    }

    fn parse_summary_from_value(&self, path: &Path, value: &Value) -> Option<ConversationSummary> {
        let id = value.get("sessionId").and_then(|v| v.as_str())?.to_string();
        let messages = value
            .get("messages")
            .and_then(|m| m.as_array())
            .cloned()
            .unwrap_or_default();

        let first_message_ts = messages
            .first()
            .and_then(|m| Self::parse_timestamp(m.get("timestamp")));
        let last_message_ts = messages
            .iter()
            .rev()
            .find_map(|m| Self::parse_timestamp(m.get("timestamp")));

        let started_at = Self::parse_timestamp(value.get("startTime"))
            .or(first_message_ts)
            .unwrap_or_else(Utc::now);
        let ended_at = Self::parse_timestamp(value.get("lastUpdated")).or(last_message_ts);

        // `$set.summary` is gemini's own session summary (`saveSummary`), the
        // closest thing to an authoritative title, so it wins. Next comes the
        // AI-generated title from the `update_topic` tool call (newest non-empty
        // one). Last resort is the first real user message, skipping the
        // injected `<session_context>` bootstrap envelope.
        let summary_title = value
            .get("summary")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_str(s, 100));

        let topic_title = messages.iter().rev().find_map(|m| {
            m.get("toolCalls")
                .and_then(|c| c.as_array())
                .and_then(|calls| {
                    calls.iter().rev().find_map(|call| {
                        if call.get("name").and_then(|n| n.as_str()) == Some("update_topic") {
                            call.get("args")
                                .and_then(|a| a.get("title"))
                                .and_then(|t| t.as_str())
                                .map(str::trim)
                                .filter(|t| !t.is_empty())
                                .map(|t| truncate_str(t, 100))
                        } else {
                            None
                        }
                    })
                })
        });

        let fallback_title = messages
            .iter()
            .filter(|m| m.get("type").and_then(|t| t.as_str()) == Some("user"))
            .filter_map(Self::extract_message_text)
            .find(|t| !t.trim_start().starts_with("<session_context"))
            .map(|t| title_from_user_text(&t));

        let title = summary_title.or(topic_title).or(fallback_title);

        let model = messages.iter().rev().find_map(|m| {
            m.get("model")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        });

        let folder_alias = Self::project_alias_from_chat_path(path);
        let folder_path = folder_alias
            .as_deref()
            .and_then(|alias| self.resolve_project_root(alias))
            // `$set.directories` is the workspace list gemini records for the
            // session (`recordDirectories`). It is the only in-file statement of
            // where the session ran, so it backs up the alias lookup when
            // neither `.project_root` nor `projects.json` knows the alias.
            .or_else(|| {
                value
                    .get("directories")
                    .and_then(|v| v.as_array())
                    .and_then(|list| list.first())
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
            });
        let folder_name = folder_path
            .as_ref()
            .map(|p| folder_name_from_path(p))
            .or(folder_alias);

        // A subagent transcript is a CHILD: `parent_id` keeps it out of the
        // import list and the root conversation list, exactly like a delegation
        // child from any other agent.
        let parent_id = (value.get("kind").and_then(|v| v.as_str()) == Some("subagent"))
            .then(|| Self::subagent_parent_id_from_chat_path(path))
            .flatten();

        Some(ConversationSummary {
            id,
            agent_type: AgentType::Gemini,
            folder_path,
            folder_name,
            title,
            started_at,
            ended_at,
            message_count: messages.len() as u32,
            model,
            git_branch: None,
            parent_id,
            parent_tool_use_id: None,
            delegation_call_id: None,
        })
    }

    fn result_preview(result: Option<&Value>) -> Option<String> {
        let v = result?;
        if let Some(s) = v.as_str() {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            return Some(trimmed.to_string());
        }
        serde_json::to_string(v).ok()
    }

    fn result_display_preview(result_display: Option<&Value>) -> Option<String> {
        let value = result_display?;
        if let Some(summary) = value
            .get("summary")
            .and_then(Self::extract_text)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            return Some(summary);
        }

        Self::result_preview(Some(value))
    }

    /// The parts of a call's `result` that are its own. A history sync gives
    /// every call the whole user turn that answered it, the responses to the
    /// calls that ran beside it among them. A result with no response under
    /// this call's id is taken as it is.
    fn own_result(call: &Value) -> Option<Value> {
        fn answered_call(part: &Value) -> Option<&str> {
            part.get("functionResponse")?.get("id")?.as_str()
        }

        let result = call.get("result")?;
        let (Some(id), Some(parts)) = (Self::record_id(call), result.as_array()) else {
            return Some(result.clone());
        };
        if !parts.iter().any(|part| answered_call(part) == Some(id)) {
            return Some(result.clone());
        }
        let own = parts
            .iter()
            .filter(|part| answered_call(part).is_none_or(|answered| answered == id))
            .cloned()
            .collect();
        Some(Value::Array(own))
    }

    fn tool_call_is_error(
        call: &Value,
        result: Option<&Value>,
        output_preview: Option<&str>,
    ) -> bool {
        if call
            .get("status")
            .and_then(|v| v.as_str())
            .map(|s| {
                matches!(
                    s.to_ascii_lowercase().as_str(),
                    "error" | "failed" | "failure" | "cancelled" | "canceled"
                )
            })
            .unwrap_or(false)
        {
            return true;
        }

        if result
            .and_then(|r| r.as_array())
            .map(|items| {
                items.iter().any(|item| {
                    item.get("functionResponse")
                        .and_then(|fr| fr.get("response"))
                        .and_then(|resp| resp.get("error"))
                        .is_some()
                })
            })
            .unwrap_or(false)
        {
            return true;
        }

        output_preview
            .map(|s| s.trim_start().to_ascii_lowercase().starts_with("error"))
            .unwrap_or(false)
    }

    fn parse_assistant_blocks(message: &Value) -> Vec<ContentBlock> {
        let mut blocks: Vec<ContentBlock> = Vec::new();

        if let Some(thoughts) = message.get("thoughts").and_then(|v| v.as_array()) {
            for thought in thoughts {
                let subject = thought
                    .get("subject")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let description = thought
                    .get("description")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let text = match (subject, description) {
                    (Some(sub), Some(desc)) => format!("{sub}: {desc}"),
                    (Some(sub), None) => sub.to_string(),
                    (None, Some(desc)) => desc.to_string(),
                    (None, None) => continue,
                };
                blocks.push(ContentBlock::Thinking { text });
            }
        }

        if let Some(tool_calls) = message.get("toolCalls").and_then(|v| v.as_array()) {
            for call in tool_calls {
                let tool_use_id = call
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let tool_name = call
                    .get("displayName")
                    .or_else(|| call.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let input_preview = call
                    .get("args")
                    .and_then(|v| serde_json::to_string(v).ok())
                    .or_else(|| {
                        call.get("input")
                            .and_then(|v| Self::result_preview(Some(v)))
                    });

                blocks.push(ContentBlock::ToolUse {
                    tool_use_id: tool_use_id.clone(),
                    tool_name,
                    input_preview,
                    status: None,
                    meta: None,
                });

                let result = Self::own_result(call);
                let output_preview = Self::result_display_preview(call.get("resultDisplay"))
                    .or_else(|| Self::result_preview(result.as_ref()));
                let is_error =
                    Self::tool_call_is_error(call, result.as_ref(), output_preview.as_deref());

                blocks.push(ContentBlock::ToolResult {
                    tool_use_id,
                    output_preview,
                    is_error,
                    agent_stats: None,
                    images: Vec::new(),
                    exit_code: None,
                });
            }
        }

        if let Some(text) = Self::extract_message_text(message) {
            blocks.push(ContentBlock::Text { text });
        }

        blocks
    }

    /// Gemini records `{input, output, cached, thoughts, tool, total}` straight
    /// from the API's `usageMetadata` (`recordMessageTokens`), where:
    ///
    /// - `input` is `promptTokenCount`, which **already includes** `cached`
    ///   (`cachedContentTokenCount`) — gemini's own telemetry derives the
    ///   uncached part as `max(0, prompt - cached)`;
    /// - `output` is `candidatesTokenCount`, which **excludes** `thoughts`
    ///   (`thoughtsTokenCount`) and `tool` (`toolUsePromptTokenCount`);
    /// - `total` is the API's `totalTokenCount`.
    ///
    /// codeg's [`TurnUsage`] buckets are Anthropic-shaped and DISJOINT —
    /// `compute_session_stats` adds all four. Passing `input` through verbatim
    /// alongside `cached` therefore counted the cache twice, and `thoughts` /
    /// `tool` were dropped entirely.
    fn parse_usage(message: &Value) -> Option<TurnUsage> {
        let tokens = message.get("tokens")?;
        let field = |key: &str| tokens.get(key).and_then(|v| v.as_u64());

        let input = field("input").unwrap_or(0);
        let cached = field("cached").unwrap_or(0);
        let output = field("output");
        let thoughts = field("thoughts");
        let tool = field("tool");

        let output_tokens = match (output, thoughts, tool) {
            // Nothing on the generated side was recorded: derive it from the
            // API total. `input` already carries `cached`, so subtracting it
            // again would undercount.
            (None, None, None) => field("total")
                .map(|total| total.saturating_sub(input))
                .unwrap_or(0),
            _ => output
                .unwrap_or(0)
                .saturating_add(thoughts.unwrap_or(0))
                .saturating_add(tool.unwrap_or(0)),
        };

        Some(TurnUsage {
            input_tokens: input.saturating_sub(cached),
            output_tokens,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: cached,
        })
    }

    /// The chat file that records `conversation_id`, parsed.
    fn find_chat(&self, conversation_id: &str) -> Option<(PathBuf, Value)> {
        for chat_file in self.list_chat_files() {
            let Ok(chat) = fs::File::open(&chat_file) else {
                continue;
            };
            let Ok(lines) = Self::lines(&chat) else {
                continue;
            };
            if !lines
                .map_while(Result::ok)
                .any(|line| line.contains(conversation_id))
            {
                continue;
            }

            let Some(value) = Self::parse_chat_value(&chat_file, &chat) else {
                continue;
            };
            let session_id = value.get("sessionId").and_then(|v| v.as_str());
            if session_id != Some(conversation_id) {
                continue;
            }

            return Some((chat_file, value));
        }
        None
    }

    /// A session's messages as `get_conversation` reads them, before they
    /// are grouped into turns.
    fn parse_messages(
        &self,
        path: &Path,
        value: &Value,
        conversation_id: &str,
    ) -> Result<ParsedMessages, ParseError> {
        let summary = self
            .parse_summary_from_value(path, value)
            .ok_or_else(|| ParseError::ConversationNotFound(conversation_id.to_string()))?;
        let messages_raw = value
            .get("messages")
            .and_then(|m| m.as_array())
            .into_iter()
            .flatten();

        let mut messages: Vec<UnifiedMessage> = Vec::new();
        // Ids of the rendered replies that carry their own usage; every other
        // billed reply the file records is spend no turn shows (see
        // `billed_replies`).
        let mut rendered_billed: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut turn_marks: HashMap<String, Vec<TurnMark>> = HashMap::new();
        for raw in messages_raw {
            let msg_id = raw
                .get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("msg-{}", messages.len()));
            let timestamp =
                Self::parse_timestamp(raw.get("timestamp")).unwrap_or(summary.started_at);
            let msg_type = raw
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();

            match msg_type.as_str() {
                "user" => {
                    let blocks = Self::parse_user_blocks(raw);
                    if blocks.is_empty() {
                        continue;
                    }
                    messages.push(UnifiedMessage {
                        id: msg_id,
                        role: MessageRole::User,
                        content: blocks,
                        timestamp,
                        usage: None,
                        duration_ms: None,
                        model: None,
                        completed_at: Some(timestamp),
                    agent_message_id: None,
                    });
                }
                "gemini" | "assistant" | "model" => {
                    let blocks = Self::parse_assistant_blocks(raw);
                    if blocks.is_empty() {
                        continue;
                    }
                    if Self::parse_usage(raw).is_some() {
                        rendered_billed.insert(msg_id.clone());
                    }
                    messages.push(UnifiedMessage {
                        id: msg_id,
                        role: MessageRole::Assistant,
                        content: blocks,
                        timestamp,
                        usage: Self::parse_usage(raw),
                        duration_ms: None,
                        model: raw
                            .get("model")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string()),
                        completed_at: Some(timestamp),
                    agent_message_id: None,
                    });
                }
                "system" => {
                    let Some(text) = Self::extract_message_text(raw) else {
                        continue;
                    };
                    messages.push(UnifiedMessage {
                        id: msg_id,
                        role: MessageRole::System,
                        content: vec![ContentBlock::Text { text }],
                        timestamp,
                        usage: None,
                        duration_ms: None,
                        model: None,
                        completed_at: Some(timestamp),
                    agent_message_id: None,
                    });
                }
                // No message of their own, but how the turn they close ended.
                "error" | "info" => {
                    let text = Self::extract_message_text(raw);
                    let mark = match (msg_type.as_str(), text) {
                        // A local command's error (`/model set` without a
                        // model) is in its own words, and fails no request.
                        ("error", Some(text)) if text.starts_with(GEMINI_API_ERROR_PREFIX) => {
                            TurnMark::Failed(text)
                        }
                        ("info", Some(text)) if GEMINI_CANCEL_NOTICES.contains(&text.as_str()) => {
                            TurnMark::Cancelled
                        }
                        _ => continue,
                    };
                    if let Some(last) = messages.last() {
                        turn_marks.entry(last.id.clone()).or_default().push(mark);
                    }
                }
                _ => {}
            }
        }

        Ok(ParsedMessages {
            summary,
            messages,
            rendered_billed,
            turn_marks,
        })
    }

    fn parse_conversation_detail(
        &self,
        path: &Path,
        value: &Value,
        conversation_id: &str,
    ) -> Result<ConversationDetail, ParseError> {
        let ParsedMessages {
            mut summary,
            messages,
            rendered_billed,
            ..
        } = self.parse_messages(path, value, conversation_id)?;

        let mut turns = group_into_turns(messages);
        super::relocate_orphaned_tool_results(&mut turns);
        super::structurize_read_tool_output(&mut turns);
        super::resolve_patch_line_numbers(&mut turns, summary.folder_path.as_deref());
        // Gemini logs no timings, so durations are inferred from the timeline.
        // The span that belongs to a reply is the one BEFORE it: taking the gap
        // to the *next* message charged the last reply of a turn with however
        // long the user then took to type (which the old `< 300_000` guard only
        // capped at five minutes rather than excluded).
        super::backfill_turn_durations(&mut turns, &[]);
        summary.message_count = turns.len() as u32;
        summary.id = conversation_id.to_string();
        // Gemini gauges context as `promptTokenCount / tokenLimit(model)`
        // (`getContextUsagePercentage`) — the reply is NOT resident in the
        // prompt window that produced it. `latest_turn_prompt_usage_tokens`
        // sums `input + cache_creation + cache_read`, which for the mapping in
        // `parse_usage` reconstitutes exactly `promptTokenCount`.
        let context_window_used_tokens = super::latest_turn_prompt_usage_tokens(&turns);
        // After the context reading: none of this occupied this prompt.
        let mut spend_elsewhere: Vec<(Option<DateTime<Utc>>, TurnUsage)> = fs::File::open(path)
            .map(|chat| Self::billed_replies(&chat))
            .unwrap_or_default()
            .into_iter()
            .filter(|(id, _)| !rendered_billed.contains(id))
            .map(|(_, spend)| spend)
            .collect();
        spend_elsewhere.sort_by_key(|(at, _)| *at);
        spend_elsewhere.extend(Self::subagent_spend(path, conversation_id));
        let mut unplaced = TurnUsage::default();
        for (at, usage) in &spend_elsewhere {
            if !super::add_usage_to_turn_current_at(&mut turns, *at, usage) {
                unplaced = TurnUsage {
                    input_tokens: unplaced.input_tokens.saturating_add(usage.input_tokens),
                    output_tokens: unplaced.output_tokens.saturating_add(usage.output_tokens),
                    cache_creation_input_tokens: unplaced
                        .cache_creation_input_tokens
                        .saturating_add(usage.cache_creation_input_tokens),
                    cache_read_input_tokens: unplaced
                        .cache_read_input_tokens
                        .saturating_add(usage.cache_read_input_tokens),
                };
            }
        }
        let context_window_max_tokens =
            super::infer_context_window_max_tokens(summary.model.as_deref());
        let session_stats = super::merge_context_window_stats(
            super::add_unplaced_usage_to_total(super::compute_session_stats(&turns), &unplaced),
            context_window_used_tokens,
            context_window_max_tokens,
        );

        Ok(ConversationDetail {
            summary,
            turns,
            session_stats,
            transcript_watermark: None,
        })
    }
}

pub fn resolve_gemini_base_dir() -> PathBuf {
    resolve_gemini_base_dir_for_env(&AgentEnv::inherited())
}

/// The `.gemini` dir of the Gemini CLI launched with `env`: under its
/// `GEMINI_CLI_HOME`, else under `~`.
pub fn resolve_gemini_base_dir_for_env(env: &AgentEnv) -> PathBuf {
    resolve_gemini_base_dir_from(env.var_os("GEMINI_CLI_HOME"), dirs::home_dir())
}

fn resolve_gemini_base_dir_from(
    gemini_cli_home_env: Option<std::ffi::OsString>,
    home_dir: Option<PathBuf>,
) -> PathBuf {
    gemini_cli_home_env
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir.unwrap_or_default())
        .join(".gemini")
}

impl AgentParser for GeminiParser {
    fn list_conversations(&self) -> Result<Vec<ConversationSummary>, ParseError> {
        let mut conversations = Vec::new();

        for chat_file in self.list_chat_files() {
            // NOTE: not routed through `summary_cache` — unlike the other
            // single-file parsers, a Gemini summary is not a pure function of the
            // chat file's bytes: `parse_summary_from_value` resolves `folder_path`
            // from external `.project_root` / `projects.json` files that can change
            // while the chat file does not, so an (mtime, size) key on the chat
            // file alone would serve a stale folder. See summary_cache.rs.
            let Ok(chat) = fs::File::open(&chat_file) else {
                continue;
            };
            let Some(value) = Self::parse_chat_value(&chat_file, &chat) else {
                continue;
            };
            if let Some(summary) = self.parse_summary_from_value(&chat_file, &value) {
                conversations.push(summary);
            }
        }

        conversations.sort_by_key(|b| std::cmp::Reverse(b.started_at));
        Ok(conversations)
    }

    fn get_conversation(&self, conversation_id: &str) -> Result<ConversationDetail, ParseError> {
        let (chat_file, value) = self
            .find_chat(conversation_id)
            .ok_or_else(|| ParseError::ConversationNotFound(conversation_id.to_string()))?;
        self.parse_conversation_detail(&chat_file, &value, conversation_id)
    }

    /// The session's items under [`NativeIds`]. Gemini's store has stable ids
    /// of its own, and `NativeIds` builds its references from exactly those:
    /// the message record's `id` (`m:<id>:<block>`) and each tool call's `id`
    /// (`tool:<id>`). Thoughts have none, so they keep their place in the
    /// record. The `<session_context>` record Gemini opens a session with is
    /// its own bootstrap, not a prompt, and makes nothing; a turn ends as the
    /// `info` / `error` records after it say (see [`TurnMark`]).
    fn read_events(
        &self,
        conversation_id: &str,
        segment: &str,
    ) -> Result<Vec<AgentEvent>, ParseError> {
        let (chat_file, value) = self
            .find_chat(conversation_id)
            .ok_or_else(|| ParseError::ConversationNotFound(conversation_id.to_string()))?;
        let ParsedMessages {
            mut messages,
            turn_marks,
            ..
        } = self.parse_messages(&chat_file, &value, conversation_id)?;
        messages.retain(|message| !is_session_context(message));
        Ok(history_events::events_from_messages(
            AgentType::Gemini,
            segment,
            conversation_id,
            &messages,
            &NativeIds {
                kind: AgentType::Gemini,
            },
            &GeminiTurnEnds { marks: &turn_marks },
        ))
    }
}

/// A session's messages before they are grouped into turns
/// ([`GeminiParser::parse_messages`]).
struct ParsedMessages {
    summary: ConversationSummary,
    messages: Vec<UnifiedMessage>,
    /// Ids of the rendered replies that carry their own usage; every other
    /// billed reply the file records is spend no turn shows (see
    /// `billed_replies`).
    rendered_billed: std::collections::HashSet<String>,
    /// How turns ended, by the id of the message the record came after.
    turn_marks: HashMap<String, Vec<TurnMark>>,
}

/// The `info` texts Gemini CLI records when the user cancels a request
/// (`useGeminiStream.ts`, 0.60.0: Esc, a cancelled tool, the user's
/// cancellation event).
const GEMINI_CANCEL_NOTICES: [&str; 2] = ["Request cancelled.", "User cancelled the request."];

/// How a failed model request reads in an `error` record: Gemini CLI 0.60.0
/// formats it with `parseAndFormatApiError` (`[API Error: <message>]`, with
/// the status and a rate-limit hint when it has them), which only its two
/// model-request paths use in the interactive CLI (`handleErrorEvent` and
/// `submitQuery`'s catch in `useGeminiStream.ts`). Every other `error` record
/// is a local command's or a tool's diagnostic in its own words.
const GEMINI_API_ERROR_PREFIX: &str = "[API Error:";

/// How a turn ended, as a record Gemini CLI keeps for it says: its history
/// manager records every `info`, `warning` and `error` item it shows
/// (`useHistoryManager.ts`), among them the cancellation notices and the API
/// failure `useGeminiStream.ts` reports ([`GEMINI_API_ERROR_PREFIX`]). A
/// reply is only recorded once its stream completed, so a cancelled or failed
/// stream leaves no reply after the mark. A mark ends only a prompt turn: a
/// failure follows the request the turn's prompt made.
enum TurnMark {
    Cancelled,
    /// The failure as Gemini formatted it for the user.
    Failed(String),
}

/// Whether a user record is the `<session_context>` envelope Gemini CLI
/// opens a session's history with, recognized as Gemini recognizes it (a
/// text part starting with the tag), rather than a prompt.
fn is_session_context(message: &UnifiedMessage) -> bool {
    matches!(message.role, MessageRole::User)
        && !message.content.is_empty()
        && message.content.iter().all(|block| match block {
            ContentBlock::Text { text } => text.trim_start().starts_with("<session_context>"),
            _ => false,
        })
}

/// A turn's end from the [`TurnMark`]s recorded in it: the last one, unless
/// the agent replied after it or the turn has no prompt.
struct GeminiTurnEnds<'a> {
    marks: &'a HashMap<String, Vec<TurnMark>>,
}

impl ConvertHooks for GeminiTurnEnds<'_> {
    fn turn_end(
        &self,
        cx: &TurnCtx<'_>,
        messages: &[UnifiedMessage],
    ) -> Option<(StopReason, Option<Failure>)> {
        // Items before the first prompt made no request to fail or cancel.
        cx.opener?;
        let mut end = None;
        for message in messages {
            if matches!(message.role, MessageRole::Assistant) {
                // The agent carried on after an earlier mark.
                end = None;
            }
            if let Some(mark) = self.marks.get(&message.id).and_then(|marks| marks.last()) {
                end = Some(mark);
            }
        }
        Some(match end? {
            TurnMark::Cancelled => (StopReason::Cancelled, None),
            TurnMark::Failed(text) => (
                StopReason::Error,
                Some(Failure::new(FailureClass::Other, text.clone())),
            ),
        })
    }
}

fn group_into_turns(messages: Vec<UnifiedMessage>) -> Vec<MessageTurn> {
    let mut turns = Vec::new();
    let mut i = 0;

    while i < messages.len() {
        let msg = &messages[i];

        if matches!(msg.role, MessageRole::User) {
            turns.push(MessageTurn {
                send_id: None,
                extension_appended: Vec::new(),
                id: format!("turn-{}", turns.len()),
                role: TurnRole::User,
                blocks: msg.content.clone(),
                timestamp: msg.timestamp,
                usage: None,
                duration_ms: None,
                model: None,
                completed_at: msg.completed_at,
            agent_message_id: None,
            });
            i += 1;
            continue;
        }

        if matches!(msg.role, MessageRole::System) {
            turns.push(MessageTurn {
                send_id: None,
                extension_appended: Vec::new(),
                id: format!("turn-{}", turns.len()),
                role: TurnRole::System,
                blocks: msg.content.clone(),
                timestamp: msg.timestamp,
                usage: None,
                duration_ms: None,
                model: None,
                completed_at: msg.completed_at,
            agent_message_id: None,
            });
            i += 1;
            continue;
        }

        let mut blocks = msg.content.clone();
        let mut usage = msg.usage.clone();
        let mut duration_ms = msg.duration_ms;
        let mut models: Vec<String> = msg.model.iter().cloned().collect();
        let timestamp = msg.timestamp;
        let mut completed_at = msg.completed_at;
        i += 1;

        // Only absorb immediately following Tool messages
        // (stop at the next assistant message to keep turns small for virtualization)
        while i < messages.len() && matches!(messages[i].role, MessageRole::Tool) {
            blocks.extend(messages[i].content.clone());
            if usage.is_none() {
                usage = messages[i].usage.clone();
            }
            if duration_ms.is_none() {
                duration_ms = messages[i].duration_ms;
            }
            if let Some(model) = &messages[i].model {
                models.push(model.clone());
            }
            if messages[i].completed_at.is_some() {
                completed_at = messages[i].completed_at;
            }
            i += 1;
        }

        let model = models.pop();

        turns.push(MessageTurn {
            send_id: None,
            extension_appended: Vec::new(),
            id: format!("turn-{}", turns.len()),
            role: TurnRole::Assistant,
            blocks,
            timestamp,
            usage,
            duration_ms,
            model,
            completed_at,
        agent_message_id: None,
        });
    }

    turns
}

#[cfg(test)]
mod tests {
    use super::resolve_gemini_base_dir_from;
    use super::GeminiParser;
    use crate::models::{ContentBlock, TurnRole};
    use crate::parsers::AgentParser;
    use chrono::{DateTime, Utc};
    use std::env;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn parses_gemini_session_detail_from_chat_json() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time ok")
            .as_nanos();
        let base: PathBuf = env::temp_dir().join(format!("codeg-gemini-test-{nanos}"));
        let chats_dir = base.join("tmp").join("codeg").join("chats");
        fs::create_dir_all(&chats_dir).expect("create chat dir");
        fs::write(
            base.join("tmp").join("codeg").join(".project_root"),
            "/Users/test/workspace/demo",
        )
        .expect("write project root");

        let file_path = chats_dir.join("session-2026-03-02T04-30-32c7d221.json");
        let content = r#"{
  "sessionId": "32c7d221-0553-46c8-ba50-e664719cae7f",
  "projectHash": "abc",
  "startTime": "2026-03-02T04:30:20.796Z",
  "lastUpdated": "2026-03-02T04:33:13.631Z",
  "messages": [
    {
      "id": "u1",
      "timestamp": "2026-03-02T04:30:20.796Z",
      "type": "user",
      "content": [{"text": "你会做什么"}]
    },
    {
      "id": "a1",
      "timestamp": "2026-03-02T04:33:13.631Z",
      "type": "gemini",
      "content": "我是一个助手",
      "toolCalls": [
        {
          "id": "cli_help-1",
          "name": "cli_help",
          "args": {"question": "你会做什么"},
          "resultDisplay": "ok",
          "status": "success"
        }
      ],
      "tokens": {"input": 12, "output": 34, "cached": 5},
      "model": "gemini-3.1-pro-preview"
    }
  ]
}"#;
        fs::write(&file_path, content).expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let summaries = parser.list_conversations().expect("list conversations");
        assert_eq!(summaries.len(), 1);
        assert_eq!(
            summaries[0].id,
            "32c7d221-0553-46c8-ba50-e664719cae7f".to_string()
        );

        let detail = parser
            .get_conversation("32c7d221-0553-46c8-ba50-e664719cae7f")
            .expect("get conversation");
        assert_eq!(detail.turns.len(), 2);
        assert_eq!(
            detail.summary.folder_path.as_deref(),
            Some("/Users/test/workspace/demo")
        );
        assert!(detail.session_stats.is_some());
        let stats = detail.session_stats.expect("session stats");
        // `input: 12` is `promptTokenCount` and ALREADY contains `cached: 5`,
        // so the prompt window holds 12 tokens, not 12 + 5. The old expectation
        // of 51 additionally folded in the 34 output tokens, which gemini itself
        // never counts against the context window.
        assert_eq!(stats.context_window_used_tokens, Some(12));
        assert_eq!(stats.context_window_max_tokens, Some(1_048_576));
        let percent = stats
            .context_window_usage_percent
            .expect("context window percent");
        assert!((percent - (12.0 / 1_048_576.0) * 100.0).abs() < 1e-9);
        // 7 uncached input + 5 cached + 34 output.
        assert_eq!(stats.total_tokens, Some(46));

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn gemini_prefers_update_topic_title_over_first_user_message() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time ok")
            .as_nanos();
        let base: PathBuf = env::temp_dir().join(format!("codeg-gemini-topic-{nanos}"));
        let chats_dir = base.join("tmp").join("codeg").join("chats");
        fs::create_dir_all(&chats_dir).expect("create chat dir");
        fs::write(
            base.join("tmp").join("codeg").join(".project_root"),
            "/Users/test/workspace/demo",
        )
        .expect("write project root");

        let file_path = chats_dir.join("session-2026-03-02T04-30-topic.json");
        let content = r#"{
  "sessionId": "topic-session",
  "startTime": "2026-03-02T04:30:20.796Z",
  "lastUpdated": "2026-03-02T04:33:13.631Z",
  "messages": [
    {"id": "u1", "timestamp": "2026-03-02T04:30:20.796Z", "type": "user", "content": [{"text": "first user prompt"}]},
    {"id": "a1", "timestamp": "2026-03-02T04:31:00.000Z", "type": "gemini", "content": "ok", "toolCalls": [
      {"id": "ut-1", "name": "update_topic", "args": {"title": "Stale Topic", "strategic_intent": "x"}, "status": "success"}
    ]},
    {"id": "a2", "timestamp": "2026-03-02T04:32:00.000Z", "type": "gemini", "content": "ok", "toolCalls": [
      {"id": "ut-2", "name": "update_topic", "args": {"title": "Analyzing Commit", "strategic_intent": "y"}, "status": "success"}
    ]}
  ]
}"#;
        fs::write(&file_path, content).expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let summaries = parser.list_conversations().expect("list conversations");
        let _ = fs::remove_dir_all(&base);

        assert_eq!(summaries.len(), 1);
        // Newest update_topic title wins, over the stale topic and the first
        // user message.
        assert_eq!(summaries[0].title.as_deref(), Some("Analyzing Commit"));
    }

    #[test]
    fn gemini_falls_back_to_real_prompt_skipping_session_context() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time ok")
            .as_nanos();
        let base: PathBuf = env::temp_dir().join(format!("codeg-gemini-ctx-{nanos}"));
        let chats_dir = base.join("tmp").join("codeg").join("chats");
        fs::create_dir_all(&chats_dir).expect("create chat dir");
        fs::write(
            base.join("tmp").join("codeg").join(".project_root"),
            "/Users/test/workspace/demo",
        )
        .expect("write project root");

        let file_path = chats_dir.join("session-2026-03-02T04-30-ctx.json");
        let content = r#"{
  "sessionId": "ctx-session",
  "startTime": "2026-03-02T04:30:20.796Z",
  "lastUpdated": "2026-03-02T04:33:13.631Z",
  "messages": [
    {"id": "u0", "timestamp": "2026-03-02T04:30:20.796Z", "type": "user", "content": [{"text": "<session_context>\nThis is the Gemini CLI. Setting up context.\n</session_context>"}]},
    {"id": "u1", "timestamp": "2026-03-02T04:30:21.000Z", "type": "user", "content": [{"text": "the real first prompt"}]}
  ]
}"#;
        fs::write(&file_path, content).expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let summaries = parser.list_conversations().expect("list conversations");
        let _ = fs::remove_dir_all(&base);

        assert_eq!(summaries.len(), 1);
        // The injected <session_context> envelope is skipped so the real prompt
        // becomes the title.
        assert_eq!(summaries[0].title.as_deref(), Some("the real first prompt"));
    }

    #[test]
    fn parses_gemini_session_detail_from_jsonl_chat_log() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time ok")
            .as_nanos();
        let base: PathBuf = env::temp_dir().join(format!("codeg-gemini-jsonl-test-{nanos}"));
        let chats_dir = base.join("tmp").join("codeg-jsonl").join("chats");
        fs::create_dir_all(&chats_dir).expect("create chat dir");
        fs::write(
            base.join("tmp").join("codeg-jsonl").join(".project_root"),
            "/Users/test/workspace/jsonl-demo",
        )
        .expect("write project root");

        let file_path = chats_dir.join("session-2026-05-11T13-22-jsonl.jsonl");
        let content = r#"{"kind":"main","sessionId":"jsonl-session-1","projectHash":"abc","startTime":"2026-05-11T13:22:43.000Z","lastUpdated":"2026-05-11T13:22:43.000Z"}
{"kind":"main","sessionId":"jsonl-session-1","projectHash":"abc","startTime":"2026-05-11T13:22:43.000Z","lastUpdated":"2026-05-11T13:22:44.000Z"}
{"id":"u1","timestamp":"2026-05-11T13:23:16.870Z","type":"user","content":[{"text":"hello from jsonl"}]}
{"$set":{"lastUpdated":"2026-05-11T13:23:16.870Z"}}
{"id":"a1","timestamp":"2026-05-11T13:23:23.568Z","type":"gemini","content":"partial answer","model":"gemini-2.5-pro"}
{"id":"a1","timestamp":"2026-05-11T13:23:23.568Z","type":"gemini","content":"final answer","toolCalls":[{"id":"read-1","name":"read_file","args":{"path":"README.md"},"resultDisplay":{"summary":"Read README.md"},"status":"success"}],"tokens":{"input":10,"output":20,"cached":3},"model":"gemini-2.5-pro"}
"#;
        fs::write(&file_path, content).expect("write jsonl chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let summaries = parser.list_conversations().expect("list conversations");
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].id, "jsonl-session-1");
        assert_eq!(summaries[0].message_count, 2);
        assert_eq!(summaries[0].title.as_deref(), Some("hello from jsonl"));
        assert_eq!(
            summaries[0].folder_path.as_deref(),
            Some("/Users/test/workspace/jsonl-demo")
        );

        let detail = parser
            .get_conversation("jsonl-session-1")
            .expect("get conversation");
        assert_eq!(detail.turns.len(), 2);
        assert!(matches!(detail.turns[0].role, TurnRole::User));
        assert!(matches!(detail.turns[1].role, TurnRole::Assistant));

        let assistant = &detail.turns[1];
        assert_eq!(assistant.model.as_deref(), Some("gemini-2.5-pro"));
        let text_blocks: Vec<&str> = assistant
            .blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text_blocks, vec!["final answer"]);
        assert!(assistant.blocks.iter().any(|block| matches!(
            block,
            ContentBlock::ToolResult {
                output_preview: Some(output),
                is_error: false,
                ..
            } if output == "Read README.md"
        )));
        let stats = detail.session_stats.expect("session stats");
        // 7 uncached input (10 prompt − 3 cached) + 3 cached + 20 output.
        assert_eq!(stats.total_tokens, Some(30));

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn parse_detail_completion_time_uses_assistant_timestamp_not_next_message_gap() {
        // Regression: Gemini's `duration_ms` heuristic is `next_msg.ts -
        // assistant.ts`, which means a quick user follow-up makes the gap
        // meaningless as a duration. completed_at must NOT be derived from
        // that gap; it must reflect when the assistant message was logged.
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time ok")
            .as_nanos();
        let base: PathBuf = env::temp_dir().join(format!("codeg-gemini-completed-{nanos}"));
        let chats_dir = base.join("tmp").join("codeg").join("chats");
        fs::create_dir_all(&chats_dir).expect("create chat dir");

        let file_path = chats_dir.join("session-completed.json");
        let content = r#"{
  "sessionId": "completed-1",
  "projectHash": "abc",
  "startTime": "2026-03-02T04:30:00.000Z",
  "lastUpdated": "2026-03-02T04:30:50.000Z",
  "messages": [
    {"id": "u1", "timestamp": "2026-03-02T04:30:00.000Z", "type": "user", "content": [{"text": "ping"}]},
    {"id": "a1", "timestamp": "2026-03-02T04:30:02.000Z", "type": "gemini", "content": "pong", "model": "gemini-3.1-pro-preview"},
    {"id": "u2", "timestamp": "2026-03-02T04:30:50.000Z", "type": "user", "content": [{"text": "follow-up after 48s"}]}
  ]
}"#;
        fs::write(&file_path, content).expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let detail = parser
            .get_conversation("completed-1")
            .expect("get conversation");

        let assistant = detail
            .turns
            .iter()
            .find(|t| matches!(t.role, TurnRole::Assistant))
            .expect("assistant turn");
        let completed_at = assistant.completed_at.expect("completed_at populated");
        let expected = "2026-03-02T04:30:02.000Z".parse::<DateTime<Utc>>().unwrap();
        assert_eq!(completed_at, expected);
        // The naive `timestamp + (next_user.ts - assistant.ts)` would land
        // on the second user message timestamp.
        let wrong = "2026-03-02T04:30:50.000Z".parse::<DateTime<Utc>>().unwrap();
        assert_ne!(completed_at, wrong);

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn gemini_cli_home_env_overrides_user_home() {
        let resolved = resolve_gemini_base_dir_from(
            Some(std::ffi::OsString::from("/tmp/gemini-home")),
            Some(PathBuf::from("/Users/default")),
        );
        assert_eq!(resolved, PathBuf::from("/tmp/gemini-home/.gemini"));
    }

    #[test]
    fn gemini_defaults_to_home_dot_gemini() {
        let resolved = resolve_gemini_base_dir_from(None, Some(PathBuf::from("/Users/default")));
        assert_eq!(resolved, PathBuf::from("/Users/default/.gemini"));
    }

    /// Build a `<base>/tmp/<alias>/chats/` directory with a `.project_root`,
    /// returning the base so the caller can point a parser at it.
    fn chat_fixture(tag: &str, alias: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time ok")
            .as_nanos();
        let base: PathBuf = env::temp_dir().join(format!("codeg-gemini-{tag}-{nanos}"));
        let chats_dir = base.join("tmp").join(alias).join("chats");
        fs::create_dir_all(&chats_dir).expect("create chat dir");
        fs::write(
            base.join("tmp").join(alias).join(".project_root"),
            "/Users/test/workspace/demo",
        )
        .expect("write project root");
        base
    }

    fn message_texts(detail: &crate::models::ConversationDetail) -> Vec<String> {
        detail
            .turns
            .iter()
            .flat_map(|turn| turn.blocks.iter())
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// The shape every ACP-driven session actually has: the messages live ONLY
    /// inside a `$set.messages` array. This used to parse as zero messages.
    #[test]
    fn jsonl_rebuilds_history_from_set_messages() {
        let base = chat_fixture("setmsgs", "codeg");
        let file_path = base
            .join("tmp")
            .join("codeg")
            .join("chats")
            .join("session-2026-09-09T06-29-setmsgs.jsonl");
        let content = r#"{"sessionId":"set-msgs-1","projectHash":"abc","startTime":"2026-09-09T06:29:23.000Z","lastUpdated":"2026-09-09T06:29:23.000Z","kind":"main"}
{"$set":{"messages":[{"id":"u1","timestamp":"2026-09-09T06:29:24.000Z","type":"user","content":[{"text":"hello from set"}]},{"id":"a1","timestamp":"2026-09-09T06:29:25.000Z","type":"gemini","content":"hi there","model":"gemini-3-pro"}],"lastUpdated":"2026-09-09T06:29:25.000Z"}}
"#;
        fs::write(&file_path, content).expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let summaries = parser.list_conversations().expect("list conversations");
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].message_count, 2);
        assert_eq!(summaries[0].title.as_deref(), Some("hello from set"));

        let detail = parser
            .get_conversation("set-msgs-1")
            .expect("get conversation");
        assert_eq!(message_texts(&detail), vec!["hello from set", "hi there"]);

        let _ = fs::remove_dir_all(base);
    }

    /// `$set.messages` REPLACES the history wholesale (upstream clears the map
    /// first), and bare records appended afterwards extend it.
    #[test]
    fn jsonl_set_messages_replaces_then_appends() {
        let base = chat_fixture("replace", "codeg");
        let file_path = base
            .join("tmp")
            .join("codeg")
            .join("chats")
            .join("session-replace.jsonl");
        let content = r#"{"sessionId":"replace-1","projectHash":"abc","startTime":"2026-09-09T06:00:00.000Z","lastUpdated":"2026-09-09T06:00:00.000Z"}
{"id":"old","timestamp":"2026-09-09T06:00:01.000Z","type":"user","content":[{"text":"dropped by the rewrite"}]}
{"$set":{"messages":[{"id":"u1","timestamp":"2026-09-09T06:00:02.000Z","type":"user","content":[{"text":"kept one"}]}]}}
{"id":"a1","timestamp":"2026-09-09T06:00:03.000Z","type":"gemini","content":"appended after"}
"#;
        fs::write(&file_path, content).expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let detail = parser.get_conversation("replace-1").expect("conversation");
        let _ = fs::remove_dir_all(&base);

        assert_eq!(message_texts(&detail), vec!["kept one", "appended after"]);
    }

    /// `$rewindTo` drops the target and everything after it.
    #[test]
    fn jsonl_rewind_truncates_from_target() {
        let base = chat_fixture("rewind", "codeg");
        let file_path = base
            .join("tmp")
            .join("codeg")
            .join("chats")
            .join("session-rewind.jsonl");
        let content = r#"{"sessionId":"rewind-1","projectHash":"abc","startTime":"2026-09-09T06:00:00.000Z","lastUpdated":"2026-09-09T06:00:00.000Z"}
{"id":"u1","timestamp":"2026-09-09T06:00:01.000Z","type":"user","content":[{"text":"first"}]}
{"id":"a1","timestamp":"2026-09-09T06:00:02.000Z","type":"gemini","content":"answer one"}
{"id":"u2","timestamp":"2026-09-09T06:00:03.000Z","type":"user","content":[{"text":"regretted question"}]}
{"id":"a2","timestamp":"2026-09-09T06:00:04.000Z","type":"gemini","content":"regretted answer"}
{"$rewindTo":"u2"}
{"id":"u3","timestamp":"2026-09-09T06:00:05.000Z","type":"user","content":[{"text":"second attempt"}]}
"#;
        fs::write(&file_path, content).expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let detail = parser.get_conversation("rewind-1").expect("conversation");
        let _ = fs::remove_dir_all(&base);

        assert_eq!(
            message_texts(&detail),
            vec!["first", "answer one", "second attempt"]
        );
    }

    /// A rewind onto an id that is no longer present clears the WHOLE history
    /// upstream, rather than leaving it untouched.
    #[test]
    fn jsonl_rewind_to_unknown_id_clears_everything() {
        let base = chat_fixture("rewind-miss", "codeg");
        let file_path = base
            .join("tmp")
            .join("codeg")
            .join("chats")
            .join("session-rewind-miss.jsonl");
        let content = r#"{"sessionId":"rewind-miss-1","projectHash":"abc","startTime":"2026-09-09T06:00:00.000Z","lastUpdated":"2026-09-09T06:00:00.000Z"}
{"id":"u1","timestamp":"2026-09-09T06:00:01.000Z","type":"user","content":[{"text":"first"}]}
{"$rewindTo":"never-written"}
{"id":"u2","timestamp":"2026-09-09T06:00:02.000Z","type":"user","content":[{"text":"only survivor"}]}
"#;
        fs::write(&file_path, content).expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let detail = parser
            .get_conversation("rewind-miss-1")
            .expect("conversation");
        let _ = fs::remove_dir_all(&base);

        assert_eq!(message_texts(&detail), vec!["only survivor"]);
    }

    /// The messages a log leaves, as `(id, content)`: a question, its answer
    /// and a second question, then `patch`.
    fn patched(patch: &str) -> Vec<(String, String)> {
        let log = format!(
            r#"{{"sessionId":"patch-1","projectHash":"abc"}}
{{"id":"u1","type":"user","content":"first"}}
{{"id":"a1","type":"gemini","content":"answer"}}
{{"id":"u2","type":"user","content":"second"}}
{patch}
"#
        );
        let lines = log.lines().map(|line| Ok(line.to_owned()));
        let value = GeminiParser::parse_jsonl_chat_value(lines, || None).expect("a session");
        value["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .map(|message| {
                (
                    message["id"].as_str().expect("id").to_string(),
                    message["content"].as_str().expect("content").to_string(),
                )
            })
            .collect()
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected
            .iter()
            .map(|(id, content)| (id.to_string(), content.to_string()))
            .collect()
    }

    /// A `$patch` may name one message itself, or several in `updates`.
    #[test]
    fn jsonl_patch_gives_messages_new_content() {
        assert_eq!(
            patched(r#"{"$patch":{"id":"a1","content":"masked"}}"#),
            pairs(&[("u1", "first"), ("a1", "masked"), ("u2", "second")])
        );
        assert_eq!(
            patched(
                r#"{"$patch":{"updates":[{"id":"u1","content":"one"},{"id":"u2","content":"two"}]}}"#
            ),
            pairs(&[("u1", "one"), ("a1", "answer"), ("u2", "two")])
        );
    }

    #[test]
    fn jsonl_patch_removes_messages_wherever_they_are() {
        assert_eq!(
            patched(r#"{"$patch":{"removeIds":["u1","a1"]}}"#),
            pairs(&[("u2", "second")])
        );
        // The places of the rest are known again: a rewind cuts at the right one.
        assert_eq!(
            patched(concat!(
                r#"{"$patch":{"removeIds":["u1"]}}"#,
                "\n",
                r#"{"$rewindTo":"u2"}"#
            )),
            pairs(&[("a1", "answer")])
        );
    }

    /// `orderIds` puts the messages it names last, in its order; one it leaves
    /// out stays in front of them.
    #[test]
    fn jsonl_patch_orders_messages() {
        assert_eq!(
            patched(r#"{"$patch":{"orderIds":["u2","a1","u1"]}}"#),
            pairs(&[("u2", "second"), ("a1", "answer"), ("u1", "first")])
        );
        assert_eq!(
            patched(r#"{"$patch":{"orderIds":["a1","u1"]}}"#),
            pairs(&[("u2", "second"), ("a1", "answer"), ("u1", "first")])
        );
    }

    /// Ids the history doesn't have change nothing, and a patch is no message
    /// for carrying an `id`.
    #[test]
    fn jsonl_patch_passes_over_ids_it_does_not_know() {
        let untouched = pairs(&[("u1", "first"), ("a1", "answer"), ("u2", "second")]);
        assert_eq!(
            patched(
                r#"{"$patch":{"id":"x","content":"?","updates":[{"id":"y","content":"?"}],"removeIds":["z"],"orderIds":["w"]}}"#
            ),
            untouched
        );
        assert_eq!(
            patched(r#"{"id":"p1","$patch":{"content":"?"}}"#),
            untouched
        );
    }

    /// A compaction as Gemini CLI 0.64.0 on writes it: the summary as new
    /// messages at the end, then one patch that removes what it stands for and
    /// moves it to the front. What the removed reply cost still counts.
    #[test]
    fn jsonl_patch_replays_a_compaction() {
        let base = chat_fixture("patch-compaction", "codeg");
        let file_path = base
            .join("tmp")
            .join("codeg")
            .join("chats")
            .join("session-patch-compaction.jsonl");
        let content = r#"{"sessionId":"compact-1","projectHash":"abc","startTime":"2026-09-09T06:00:00.000Z","lastUpdated":"2026-09-09T06:00:00.000Z"}
{"id":"u1","timestamp":"2026-09-09T06:00:01.000Z","type":"user","content":[{"text":"long ago"}]}
{"id":"a1","timestamp":"2026-09-09T06:00:02.000Z","type":"gemini","content":"summed up","tokens":{"input":100,"output":10,"cached":0}}
{"id":"u2","timestamp":"2026-09-09T06:00:03.000Z","type":"user","content":[{"text":"just now"}]}
{"id":"a2","timestamp":"2026-09-09T06:00:04.000Z","type":"gemini","content":"kept","tokens":{"input":40,"output":4,"cached":0}}
{"id":"s1","timestamp":"2026-09-09T06:00:05.000Z","type":"user","content":[{"text":"the summary"}]}
{"id":"s2","timestamp":"2026-09-09T06:00:05.000Z","type":"gemini","content":"Got it."}
{"$patch":{"removeIds":["u1","a1"],"orderIds":["s1","s2","u2","a2"]}}
{"$set":{"lastUpdated":"2026-09-09T06:00:05.000Z"}}
"#;
        fs::write(&file_path, content).expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let detail = parser.get_conversation("compact-1").expect("conversation");
        let _ = fs::remove_dir_all(&base);

        assert_eq!(
            message_texts(&detail),
            vec!["the summary", "Got it.", "just now", "kept"]
        );
        let input: u64 = detail
            .turns
            .iter()
            .filter_map(|turn| turn.usage.as_ref())
            .map(|usage| usage.input_tokens)
            .sum();
        assert_eq!(input, 140);
    }

    /// A patch gives each call of a reply the whole user turn that answered
    /// them. Every call keeps its own response out of it: its neighbour's
    /// output isn't shown as its own, and its neighbour's failure isn't its.
    #[test]
    fn jsonl_patch_gives_each_tool_call_its_own_result() {
        let base = chat_fixture("patch-calls", "codeg");
        let file_path = base
            .join("tmp")
            .join("codeg")
            .join("chats")
            .join("session-patch-calls.jsonl");
        let content = r#"{"sessionId":"calls-1","projectHash":"abc","startTime":"2026-09-09T06:00:00.000Z","lastUpdated":"2026-09-09T06:00:00.000Z"}
{"id":"u1","timestamp":"2026-09-09T06:00:01.000Z","type":"user","content":[{"text":"read both"}]}
{"id":"a1","timestamp":"2026-09-09T06:00:02.000Z","type":"gemini","content":"","toolCalls":[{"id":"c1","name":"run_shell_command","args":{"command":"cat a"},"status":"success","result":[{"functionResponse":{"id":"c1","response":{"output":"before the patch"}}}]},{"id":"c2","name":"run_shell_command","args":{"command":"cat b"},"status":"success"}]}
{"$patch":{"updates":[{"id":"a1","toolCalls":[{"id":"c1","result":[{"functionResponse":{"id":"c1","response":{"output":"text of a"}}},{"functionResponse":{"id":"c2","response":{"error":"no such file"}}}]},{"id":"c2","result":[{"functionResponse":{"id":"c1","response":{"output":"text of a"}}},{"functionResponse":{"id":"c2","response":{"error":"no such file"}}}]},{"id":"c9","result":[]}]}]}}
"#;
        fs::write(&file_path, content).expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let detail = parser.get_conversation("calls-1").expect("conversation");
        let _ = fs::remove_dir_all(&base);

        assert_own_results(&detail);
    }

    /// The same turn as Gemini CLI 0.60.0 writes it: the sync restates the whole
    /// history, each call with the responses to both.
    #[test]
    fn jsonl_set_messages_give_each_tool_call_its_own_result() {
        let base = chat_fixture("set-calls", "codeg");
        let file_path = base
            .join("tmp")
            .join("codeg")
            .join("chats")
            .join("session-set-calls.jsonl");
        let content = r#"{"sessionId":"calls-0","projectHash":"abc","startTime":"2026-09-09T06:00:00.000Z","lastUpdated":"2026-09-09T06:00:00.000Z"}
{"id":"u1","timestamp":"2026-09-09T06:00:01.000Z","type":"user","content":[{"text":"read both"}]}
{"$set":{"messages":[{"id":"u1","timestamp":"2026-09-09T06:00:01.000Z","type":"user","content":[{"text":"read both"}]},{"id":"a1","timestamp":"2026-09-09T06:00:02.000Z","type":"gemini","content":"","toolCalls":[{"id":"c1","name":"run_shell_command","args":{"command":"cat a"},"status":"success","result":[{"functionResponse":{"id":"c1","response":{"output":"text of a"}}},{"functionResponse":{"id":"c2","response":{"error":"no such file"}}}]},{"id":"c2","name":"run_shell_command","args":{"command":"cat b"},"status":"success","result":[{"functionResponse":{"id":"c1","response":{"output":"text of a"}}},{"functionResponse":{"id":"c2","response":{"error":"no such file"}}}]}]},{"id":"r1","timestamp":"2026-09-09T06:00:03.000Z","type":"user","content":[{"functionResponse":{"id":"c1","response":{"output":"text of a"}}},{"functionResponse":{"id":"c2","response":{"error":"no such file"}}}]}]}}
"#;
        fs::write(&file_path, content).expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let detail = parser.get_conversation("calls-0").expect("conversation");
        let _ = fs::remove_dir_all(&base);

        assert_own_results(&detail);
    }

    /// `c1` read its file and `c2` didn't find its own.
    #[track_caller]
    fn assert_own_results(detail: &crate::models::ConversationDetail) {
        let results: Vec<(&str, &str, bool)> = detail
            .turns
            .iter()
            .flat_map(|turn| turn.blocks.iter())
            .filter_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id: Some(id),
                    output_preview: Some(output),
                    is_error,
                    ..
                } => Some((id.as_str(), output.as_str(), *is_error)),
                _ => None,
            })
            .collect();
        assert_eq!(results.len(), 2, "{results:?}");
        let (id, output, is_error) = results[0];
        assert_eq!((id, is_error), ("c1", false));
        assert!(output.contains("text of a"), "{output}");
        assert!(!output.contains("no such file"), "{output}");
        let (id, output, is_error) = results[1];
        assert_eq!((id, is_error), ("c2", true));
        assert!(output.contains("no such file"), "{output}");
        assert!(!output.contains("text of a"), "{output}");
    }

    /// A repeated id REPLACES the record in place: the position is the first
    /// one seen, and fields the newer record omits do NOT survive.
    #[test]
    fn jsonl_repeated_id_replaces_whole_record_in_place() {
        let base = chat_fixture("replace-id", "codeg");
        let file_path = base
            .join("tmp")
            .join("codeg")
            .join("chats")
            .join("session-replace-id.jsonl");
        let content = r#"{"sessionId":"replace-id-1","projectHash":"abc","startTime":"2026-09-09T06:00:00.000Z","lastUpdated":"2026-09-09T06:00:00.000Z"}
{"id":"a1","timestamp":"2026-09-09T06:00:01.000Z","type":"gemini","content":"draft","toolCalls":[{"id":"ghost-1","name":"read_file","args":{"path":"x"},"status":"success"}]}
{"id":"u1","timestamp":"2026-09-09T06:00:02.000Z","type":"user","content":[{"text":"later user turn"}]}
{"id":"a1","timestamp":"2026-09-09T06:00:03.000Z","type":"gemini","content":"final"}
"#;
        fs::write(&file_path, content).expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let detail = parser
            .get_conversation("replace-id-1")
            .expect("conversation");
        let _ = fs::remove_dir_all(&base);

        // Position of `a1` is where it FIRST appeared, ahead of `u1`.
        assert_eq!(message_texts(&detail), vec!["final", "later user turn"]);
        // The tool call from the superseded record must not linger.
        assert!(
            !detail
                .turns
                .iter()
                .flat_map(|turn| turn.blocks.iter())
                .any(|block| matches!(block, ContentBlock::ToolUse { .. })),
            "stale toolCalls survived a whole-record replace"
        );
    }

    /// One unparseable line must not take the whole transcript down with it.
    #[test]
    fn jsonl_skips_malformed_lines() {
        let base = chat_fixture("badline", "codeg");
        let file_path = base
            .join("tmp")
            .join("codeg")
            .join("chats")
            .join("session-badline.jsonl");
        let content = r#"{"sessionId":"badline-1","projectHash":"abc","startTime":"2026-09-09T06:00:00.000Z","lastUpdated":"2026-09-09T06:00:00.000Z"}
{"id":"u1","timestamp":"2026-09-09T06:00:01.000Z","type":"user","content":[{"text":"before the tear"}]}
{"id":"a1","timestamp":"2026-09-09T06:00:02.000Z","type":"gemini","content":"tru
{"id":"a2","timestamp":"2026-09-09T06:00:03.000Z","type":"gemini","content":"after the tear"}
"#;
        fs::write(&file_path, content).expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let detail = parser.get_conversation("badline-1").expect("conversation");
        let _ = fs::remove_dir_all(&base);

        assert_eq!(
            message_texts(&detail),
            vec!["before the tear", "after the tear"]
        );
    }

    /// A `.jsonl` file that is really one pretty-printed JSON object falls back
    /// to the legacy single-record reader.
    #[test]
    fn jsonl_falls_back_to_legacy_single_object() {
        let base = chat_fixture("legacy", "codeg");
        let file_path = base
            .join("tmp")
            .join("codeg")
            .join("chats")
            .join("session-legacy.jsonl");
        let content = r#"{
  "sessionId": "legacy-1",
  "startTime": "2026-09-09T06:00:00.000Z",
  "lastUpdated": "2026-09-09T06:00:01.000Z",
  "messages": [
    {"id": "u1", "timestamp": "2026-09-09T06:00:00.000Z", "type": "user", "content": [{"text": "legacy prompt"}]}
  ]
}"#;
        fs::write(&file_path, content).expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let detail = parser.get_conversation("legacy-1").expect("conversation");
        let _ = fs::remove_dir_all(&base);

        assert_eq!(message_texts(&detail), vec!["legacy prompt"]);
    }

    /// A brand-new session whose history never changed carries metadata only —
    /// `updateMessagesFromHistory` writes nothing when nothing moved. It must
    /// still list, just with no messages.
    #[test]
    fn jsonl_metadata_only_session_still_lists() {
        let base = chat_fixture("empty", "codeg");
        let file_path = base
            .join("tmp")
            .join("codeg")
            .join("chats")
            .join("session-empty.jsonl");
        let content = r#"{"sessionId":"empty-1","projectHash":"abc","startTime":"2026-09-09T06:00:00.000Z","lastUpdated":"2026-09-09T06:00:00.000Z","kind":"main"}
{"$set":{"lastUpdated":"2026-09-09T06:00:05.000Z"}}
"#;
        fs::write(&file_path, content).expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let summaries = parser.list_conversations().expect("list conversations");
        let _ = fs::remove_dir_all(&base);

        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].id, "empty-1");
        assert_eq!(summaries[0].message_count, 0);
    }

    /// `$set.summary` outranks both `update_topic` and the first user message.
    #[test]
    fn jsonl_prefers_metadata_summary_for_title() {
        let base = chat_fixture("summary", "codeg");
        let file_path = base
            .join("tmp")
            .join("codeg")
            .join("chats")
            .join("session-summary.jsonl");
        let content = r#"{"sessionId":"summary-1","projectHash":"abc","startTime":"2026-09-09T06:00:00.000Z","lastUpdated":"2026-09-09T06:00:00.000Z"}
{"id":"u1","timestamp":"2026-09-09T06:00:01.000Z","type":"user","content":[{"text":"the raw prompt"}]}
{"id":"a1","timestamp":"2026-09-09T06:00:02.000Z","type":"gemini","content":"ok","toolCalls":[{"id":"ut-1","name":"update_topic","args":{"title":"Topic Title"},"status":"success"}]}
{"$set":{"summary":"Authoritative Session Summary"}}
"#;
        fs::write(&file_path, content).expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let summaries = parser.list_conversations().expect("list conversations");
        let _ = fs::remove_dir_all(&base);

        assert_eq!(
            summaries[0].title.as_deref(),
            Some("Authoritative Session Summary")
        );
    }

    /// Subagent transcripts live one directory deeper and have no `session-`
    /// prefix. They must be discovered, attributed to the right project, and
    /// marked as children so they never import as root conversations.
    #[test]
    fn discovers_subagent_transcripts_as_children() {
        let base = chat_fixture("subagent", "codeg");
        let nested = base
            .join("tmp")
            .join("codeg")
            .join("chats")
            .join("parent-session-id");
        fs::create_dir_all(&nested).expect("create nested chat dir");
        fs::write(
            nested.join("11111111-2222-3333-4444-555555555555.jsonl"),
            r#"{"sessionId":"sub-1","projectHash":"abc","startTime":"2026-09-09T06:00:00.000Z","lastUpdated":"2026-09-09T06:00:00.000Z","kind":"subagent"}
{"$set":{"messages":[{"id":"u1","timestamp":"2026-09-09T06:00:01.000Z","type":"user","content":[{"text":"investigate the auth flow"}]}]}}
"#,
        )
        .expect("write subagent chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let summaries = parser.list_conversations().expect("list conversations");
        let detail = parser.get_conversation("sub-1").expect("conversation");
        let _ = fs::remove_dir_all(&base);

        let sub = summaries
            .iter()
            .find(|s| s.id == "sub-1")
            .expect("subagent session listed");
        assert_eq!(sub.parent_id.as_deref(), Some("parent-session-id"));
        // The project alias is the directory ABOVE `chats`, not `chats` itself.
        assert_eq!(
            sub.folder_path.as_deref(),
            Some("/Users/test/workspace/demo")
        );
        assert_eq!(message_texts(&detail), vec!["investigate the auth flow"]);
    }

    /// A session's subagents — every generation, each in its own file under
    /// its parent's session id — spend toward the session that ran them.
    #[test]
    fn subagent_spend_counts_toward_the_session_that_ran_it() {
        let base = chat_fixture("subagent-spend", "codeg");
        let chats = base.join("tmp").join("codeg").join("chats");
        fs::create_dir_all(chats.join("main-1")).expect("create child dir");
        fs::create_dir_all(chats.join("sub-1")).expect("create grandchild dir");
        fs::write(
            chats.join("session-2026-09-09T06-00-main1.jsonl"),
            r#"{"sessionId":"main-1","projectHash":"abc","startTime":"2026-09-09T06:00:00.000Z","lastUpdated":"2026-09-09T06:00:00.000Z","kind":"main"}
{"id":"u1","timestamp":"2026-09-09T06:00:01.000Z","type":"user","content":[{"text":"look into it"}]}
{"id":"a1","timestamp":"2026-09-09T06:00:02.000Z","type":"gemini","content":"delegating","tokens":{"input":100,"output":10,"cached":0}}
{"id":"a2","timestamp":"2026-09-09T06:00:03.000Z","type":"gemini","content":"","tokens":{"input":40,"output":4,"cached":0}}
{"id":"r1","timestamp":"2026-09-09T06:00:04.000Z","type":"gemini","content":"rewound away","tokens":{"input":9,"output":0,"cached":0}}
{"$rewindTo":"r1"}
"#,
        )
        .expect("write main chat");
        fs::write(
            chats.join("main-1").join("aaaa.jsonl"),
            r#"{"sessionId":"sub-1","projectHash":"abc","startTime":"2026-09-09T06:00:02.000Z","lastUpdated":"2026-09-09T06:00:02.000Z","kind":"subagent"}
{"id":"s0","timestamp":"2026-09-09T06:00:02.400Z","type":"gemini","content":"compacted away","tokens":{"input":5,"output":0,"cached":0}}
{"id":"s1","timestamp":"2026-09-09T06:00:02.500Z","type":"gemini","content":"child work","tokens":{"input":20,"output":2,"cached":0}}
{"$set":{"messages":[{"id":"fresh-1","timestamp":"2026-09-09T06:00:02.550Z","type":"user","content":[{"text":"summary"}]},{"id":"s1","timestamp":"2026-09-09T06:00:02.500Z","type":"gemini","content":"child work","tokens":{"input":20,"output":2,"cached":0}}]}}
"#,
        )
        .expect("write child chat");
        fs::write(
            chats.join("sub-1").join("bbbb.jsonl"),
            r#"{"sessionId":"sub-2","projectHash":"abc","startTime":"2026-09-09T06:00:02.600Z","lastUpdated":"2026-09-09T06:00:02.600Z","kind":"subagent"}
{"id":"g1","timestamp":"2026-09-09T06:00:02.700Z","type":"gemini","content":"grandchild work","tokens":{"input":3,"output":1,"cached":0}}
"#,
        )
        .expect("write grandchild chat");
        // Two more children, in the other layouts replay accepts: a metadata
        // record carrying the messages, and one JSON document under `.jsonl`.
        fs::write(
            chats.join("main-1").join("cccc.jsonl"),
            r#"{"sessionId":"sub-3","projectHash":"abc","startTime":"2026-09-09T06:00:02.000Z","lastUpdated":"2026-09-09T06:00:02.000Z","kind":"subagent","messages":[{"id":"m3","timestamp":"2026-09-09T06:00:02.800Z","type":"gemini","content":"inline","tokens":{"input":11,"output":0,"cached":0}}]}
"#,
        )
        .expect("write inline child chat");
        fs::write(
            chats.join("main-1").join("dddd.jsonl"),
            "{\n  \"sessionId\": \"sub-4\",\n  \"kind\": \"subagent\",\n  \"messages\": [\n    {\n      \"id\": \"m5\",\n      \"timestamp\": \"2026-09-09T06:00:02.850Z\",\n      \"type\": \"gemini\",\n      \"content\": \"multi-line\",\n      \"tokens\": {\"input\": 17, \"output\": 0, \"cached\": 0}\n    },\n    {\"id\": \"m4\", \"timestamp\": \"2026-09-09T06:00:02.900Z\", \"type\": \"gemini\", \"content\": \"whole\", \"tokens\": {\"input\": 13, \"output\": 0, \"cached\": 0}}\n  ]\n}\n",
        )
        .expect("write whole-file child chat");

        let detail = GeminiParser::with_base_dir(base.clone())
            .get_conversation("main-1")
            .expect("conversation");
        let _ = fs::remove_dir_all(&base);

        let total = detail
            .turns
            .iter()
            .filter_map(|t| t.usage.as_ref())
            .fold((0, 0), |(i, o), u| {
                (i + u.input_tokens, o + u.output_tokens)
            });
        // Own reply, an own call that rendered nothing, one rewound away, the
        // child's reply compacted away and the one its snapshot kept (once),
        // grandchild.
        assert_eq!(
            total,
            (100 + 40 + 9 + 5 + 20 + 3 + 11 + 17 + 13, 10 + 4 + 2 + 1)
        );
    }

    /// `$set.directories` backs up folder resolution when the alias is unknown
    /// to both `.project_root` and `projects.json`.
    #[test]
    fn falls_back_to_metadata_directories_for_folder_path() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time ok")
            .as_nanos();
        let base: PathBuf = env::temp_dir().join(format!("codeg-gemini-dirs-{nanos}"));
        let chats_dir = base.join("tmp").join("unmapped-alias").join("chats");
        fs::create_dir_all(&chats_dir).expect("create chat dir");
        // Deliberately NO `.project_root` and no `projects.json`.
        fs::write(
            chats_dir.join("session-dirs.jsonl"),
            r#"{"sessionId":"dirs-1","projectHash":"abc","startTime":"2026-09-09T06:00:00.000Z","lastUpdated":"2026-09-09T06:00:00.000Z"}
{"$set":{"directories":["/Users/test/workspace/from-metadata"]}}
{"id":"u1","timestamp":"2026-09-09T06:00:01.000Z","type":"user","content":[{"text":"hi"}]}
"#,
        )
        .expect("write chat file");

        let parser = GeminiParser::with_base_dir(base.clone());
        let summaries = parser.list_conversations().expect("list conversations");
        let _ = fs::remove_dir_all(&base);

        assert_eq!(
            summaries[0].folder_path.as_deref(),
            Some("/Users/test/workspace/from-metadata")
        );
    }

    #[test]
    fn usage_treats_cached_as_a_subset_of_input() {
        let message = serde_json::json!({
            "tokens": {"input": 100, "output": 20, "cached": 40, "thoughts": 7, "tool": 3}
        });
        let usage = GeminiParser::parse_usage(&message).expect("usage");
        // 100 prompt tokens of which 40 were cache hits.
        assert_eq!(usage.input_tokens, 60);
        assert_eq!(usage.cache_read_input_tokens, 40);
        assert_eq!(usage.cache_creation_input_tokens, 0);
        // candidates + thoughts + tool.
        assert_eq!(usage.output_tokens, 30);
    }

    #[test]
    fn usage_derives_output_from_total_when_generated_side_is_absent() {
        let message = serde_json::json!({
            "tokens": {"input": 100, "cached": 40, "total": 130}
        });
        let usage = GeminiParser::parse_usage(&message).expect("usage");
        assert_eq!(usage.input_tokens, 60);
        assert_eq!(usage.cache_read_input_tokens, 40);
        // `total - input`; `input` already carries `cached`, so it is not
        // subtracted twice.
        assert_eq!(usage.output_tokens, 30);
    }

    #[test]
    fn parses_user_inline_image_block() {
        let message = serde_json::json!({
            "content": [
                {"text": "这是什么"},
                {"inlineData": {"mimeType": "image/jpeg", "data": "QUJD"}}
            ]
        });

        let blocks = GeminiParser::parse_user_blocks(&message);
        assert_eq!(blocks.len(), 2);
        assert!(matches!(&blocks[0], ContentBlock::Text { text } if text == "这是什么"));
        assert!(matches!(
            &blocks[1],
            ContentBlock::Image { data, mime_type, uri }
            if data == "QUJD" && mime_type == "image/jpeg" && uri.is_none()
        ));
    }

    #[test]
    fn parses_user_data_uri_image_block() {
        let message = serde_json::json!({
            "content": [
                {
                    "inlineData": {
                        "data": "data:image/png;base64,QUJD"
                    }
                }
            ]
        });

        let blocks = GeminiParser::parse_user_blocks(&message);
        assert_eq!(blocks.len(), 1);
        assert!(matches!(
            &blocks[0],
            ContentBlock::Image { data, mime_type, uri }
            if data == "QUJD" && mime_type == "image/png" && uri.is_none()
        ));
    }

    /// #948: built with an agent's launch env, the parser reads where THAT
    /// env puts the agent's files, not where codeg's own environment does.
    #[test]
    fn for_env_reads_the_home_of_the_launch_env() {
        let env =
            crate::parsers::AgentEnv::with_overrides(&[("GEMINI_CLI_HOME", "/relocated/gemini")]);
        assert_eq!(
            GeminiParser::for_env(&env).base_dir,
            PathBuf::from("/relocated/gemini").join(".gemini")
        );
    }

    /// `read_events`: Gemini's records as items, under `NativeIds`.
    mod read_events {
        use super::GeminiParser;
        use crate::parsers::{AgentParser, ParseError};
        use codeg_protocol::agent::{AgentEvent, Failure, FailureClass, Item, ItemBody, StopReason};
        use std::fs;

        const SEG: &str = "seg-1";

        /// A parser over a scratch `.gemini` holding one chat file.
        fn parser_with(file_name: &str, content: &str) -> (tempfile::TempDir, GeminiParser) {
            let dir = tempfile::tempdir().expect("tempdir");
            let chats = dir.path().join("tmp").join("codeg").join("chats");
            fs::create_dir_all(&chats).expect("create chat dir");
            fs::write(chats.join(file_name), content).expect("write chat file");
            let parser = GeminiParser::with_base_dir(dir.path().to_path_buf());
            (dir, parser)
        }

        fn items(events: &[AgentEvent]) -> Vec<&Item> {
            events
                .iter()
                .filter_map(|event| match event {
                    AgentEvent::ItemUpsert { item } => Some(item),
                    _ => None,
                })
                .collect()
        }

        /// Each item's reference: its id after `<segment>:<kind>:<session>:`,
        /// checking that it starts so.
        fn refs<'e>(events: &'e [AgentEvent], session: &str) -> Vec<&'e str> {
            items(events)
                .into_iter()
                .map(|item| {
                    let id = item.id.as_str();
                    assert!(id.starts_with(&format!("{SEG}:")), "{id}");
                    id.split_once(&format!(":{session}:"))
                        .unwrap_or_else(|| panic!("{id} names no {session}"))
                        .1
                })
                .collect()
        }

        /// `(turn id, stop reason)` per turn, checking that each starts once
        /// and completes once, and that every item is upserted inside one.
        fn turns(events: &[AgentEvent]) -> Vec<(String, StopReason)> {
            let mut turns = Vec::new();
            let mut open: Option<String> = None;
            for event in events {
                match event {
                    AgentEvent::TurnStarted { turn_id, .. } => {
                        assert!(open.is_none(), "{turn_id} started inside another turn");
                        open = Some(turn_id.to_string());
                    }
                    AgentEvent::ItemUpsert { item } => {
                        assert!(open.is_some(), "{} outside a turn", item.id);
                    }
                    AgentEvent::TurnCompleted {
                        turn_id,
                        stop_reason,
                        ..
                    } => {
                        let id = open.take().expect("a turn completed twice");
                        assert_eq!(id, turn_id.as_str());
                        turns.push((id, *stop_reason));
                    }
                    _ => {}
                }
            }
            assert!(open.is_none(), "a turn never completed");
            turns
        }

        /// One turn per prompt, ids from Gemini's own record and call ids
        /// (thoughts by their place in the record), a tool call and its result
        /// as one item, the same events on every read.
        #[test]
        fn a_session_reads_back_under_its_record_ids() {
            let (_dir, parser) = parser_with(
                "session-2026-03-02T04-30-items.json",
                r#"{
  "sessionId": "ses-gem",
  "projectHash": "abc",
  "startTime": "2026-03-02T04:30:00.000Z",
  "lastUpdated": "2026-03-02T04:31:00.000Z",
  "messages": [
    {"id": "u1", "timestamp": "2026-03-02T04:30:00.000Z", "type": "user", "content": [{"text": "read it"}]},
    {"id": "a1", "timestamp": "2026-03-02T04:30:05.000Z", "type": "gemini", "content": "done",
     "thoughts": [{"subject": "Plan", "description": "read the file"}],
     "toolCalls": [{"id": "read-1", "name": "read_file", "args": {"path": "README.md"}, "resultDisplay": "ok", "status": "success"}],
     "model": "gemini-3-pro"},
    {"id": "u2", "timestamp": "2026-03-02T04:30:30.000Z", "type": "user", "content": [{"text": "thanks"}]},
    {"id": "a2", "timestamp": "2026-03-02T04:30:35.000Z", "type": "gemini", "content": "you're welcome"}
  ]
}"#,
            );
            let events = parser.read_events("ses-gem", SEG).expect("read_events");
            assert_eq!(
                events,
                parser.read_events("ses-gem", SEG).expect("read again")
            );

            // a1's blocks: the thought, the call and its result, the text.
            assert_eq!(
                refs(&events, "ses-gem"),
                ["m:u1:0", "m:a1:0", "tool:read-1", "m:a1:3", "m:u2:0", "m:a2:0"]
            );
            let tool = items(&events)
                .into_iter()
                .find(|item| item.id.as_str().ends_with(":tool:read-1"))
                .expect("the tool call");
            assert!(matches!(tool.body, ItemBody::ToolCall(_)));
            assert_eq!(
                turns(&events),
                [
                    ("t0".to_string(), StopReason::EndTurn),
                    ("t1".to_string(), StopReason::EndTurn),
                ]
            );

            assert!(matches!(
                parser.read_events("ses-missing", SEG),
                Err(ParseError::ConversationNotFound(_))
            ));
        }

        /// The JSONL log's bookkeeping lines (metadata, `$set`, `$rewindTo`)
        /// make no item, and a rewound message is gone.
        #[test]
        fn bookkeeping_lines_and_rewound_messages_make_no_item() {
            let (_dir, parser) = parser_with(
                "session-2026-09-09T06-00-rewind.jsonl",
                r#"{"sessionId":"ses-rw","projectHash":"abc","startTime":"2026-09-09T06:00:00.000Z","lastUpdated":"2026-09-09T06:00:00.000Z"}
{"id":"u1","timestamp":"2026-09-09T06:00:01.000Z","type":"user","content":[{"text":"first"}]}
{"id":"a1","timestamp":"2026-09-09T06:00:02.000Z","type":"gemini","content":"one"}
{"id":"u2","timestamp":"2026-09-09T06:00:03.000Z","type":"user","content":[{"text":"rewound"}]}
{"$rewindTo":"u2"}
{"$set":{"lastUpdated":"2026-09-09T06:00:04.000Z"}}
{"id":"u3","timestamp":"2026-09-09T06:00:05.000Z","type":"user","content":[{"text":"second"}]}
"#,
            );
            let events = parser.read_events("ses-rw", SEG).expect("read_events");
            assert_eq!(refs(&events, "ses-rw"), ["m:u1:0", "m:a1:0", "m:u3:0"]);
            assert_eq!(turns(&events).len(), 2);
        }

        /// Each turn's `(stop reason, failure)`.
        fn ends(events: &[AgentEvent]) -> Vec<(StopReason, Option<Failure>)> {
            events
                .iter()
                .filter_map(|event| match event {
                    AgentEvent::TurnCompleted {
                        stop_reason,
                        failure,
                        ..
                    } => Some((*stop_reason, failure.clone())),
                    _ => None,
                })
                .collect()
        }

        /// The records Gemini CLI 0.60.0 keeps for a cancelled request and an
        /// API failure end their turns `cancelled` and `error`, and make no
        /// item; a failure the agent replied after, and any other notice, do
        /// not end a turn.
        #[test]
        fn a_cancel_and_a_failure_end_their_turns() {
            let (_dir, parser) = parser_with(
                "session-2026-09-09T07-00-ends.jsonl",
                r#"{"sessionId":"ses-end","projectHash":"abc","startTime":"2026-09-09T07:00:00.000Z","lastUpdated":"2026-09-09T07:00:00.000Z"}
{"id":"u1","timestamp":"2026-09-09T07:00:01.000Z","type":"user","content":[{"text":"first"}]}
{"id":"a1","timestamp":"2026-09-09T07:00:02.000Z","type":"gemini","content":"partial"}
{"id":"i1","timestamp":"2026-09-09T07:00:03.000Z","type":"info","content":"Request cancelled."}
{"id":"u2","timestamp":"2026-09-09T07:00:04.000Z","type":"user","content":[{"text":"second"}]}
{"id":"e2","timestamp":"2026-09-09T07:00:05.000Z","type":"error","content":"[API Error: quota exceeded]"}
{"id":"u3","timestamp":"2026-09-09T07:00:06.000Z","type":"user","content":[{"text":"third"}]}
{"id":"e3","timestamp":"2026-09-09T07:00:07.000Z","type":"error","content":"[API Error: overloaded]"}
{"id":"a3","timestamp":"2026-09-09T07:00:08.000Z","type":"gemini","content":"recovered"}
{"id":"u4","timestamp":"2026-09-09T07:00:09.000Z","type":"user","content":[{"text":"fourth"}]}
{"id":"a4","timestamp":"2026-09-09T07:00:10.000Z","type":"gemini","content":"fine"}
{"id":"i4","timestamp":"2026-09-09T07:00:11.000Z","type":"info","content":"Chat history compressed."}
{"id":"u5","timestamp":"2026-09-09T07:00:12.000Z","type":"user","content":[{"text":"fifth"}]}
{"id":"i5","timestamp":"2026-09-09T07:00:13.000Z","type":"info","content":"User cancelled the request."}
"#,
            );
            let events = parser.read_events("ses-end", SEG).expect("read_events");
            assert_eq!(
                refs(&events, "ses-end"),
                ["m:u1:0", "m:a1:0", "m:u2:0", "m:u3:0", "m:a3:0", "m:u4:0", "m:a4:0", "m:u5:0"]
            );
            assert_eq!(turns(&events).len(), 5);
            assert_eq!(
                ends(&events),
                [
                    (StopReason::Cancelled, None),
                    (
                        StopReason::Error,
                        Some(Failure::new(FailureClass::Other, "[API Error: quota exceeded]")),
                    ),
                    (StopReason::EndTurn, None),
                    (StopReason::EndTurn, None),
                    (StopReason::Cancelled, None),
                ]
            );
        }

        /// An `error` a local command records (`/model set` without a model,
        /// with no prompt record of its own) after a turn that went well
        /// leaves that turn `end_turn`, and makes no item.
        #[test]
        fn a_local_command_error_fails_no_turn() {
            let (_dir, parser) = parser_with(
                "session-2026-09-09T08-00-local.jsonl",
                r#"{"sessionId":"ses-local","projectHash":"abc","startTime":"2026-09-09T08:00:00.000Z","lastUpdated":"2026-09-09T08:00:00.000Z"}
{"id":"u1","timestamp":"2026-09-09T08:00:01.000Z","type":"user","content":[{"text":"hi"}]}
{"id":"a1","timestamp":"2026-09-09T08:00:02.000Z","type":"gemini","content":"hello"}
{"id":"e1","timestamp":"2026-09-09T08:00:03.000Z","type":"error","content":"Usage: /model set <model-name> [--persist]"}
"#,
            );
            let events = parser.read_events("ses-local", SEG).expect("read_events");
            assert_eq!(refs(&events, "ses-local"), ["m:u1:0", "m:a1:0"]);
            assert_eq!(ends(&events), [(StopReason::EndTurn, None)]);
        }

        /// The `<session_context>` record Gemini opens a session with is no
        /// prompt: it makes no item and no turn of its own. The detail still
        /// shows it as before.
        #[test]
        fn the_session_context_bootstrap_opens_no_turn() {
            let (_dir, parser) = parser_with(
                "session-2026-03-02T04-30-bootstrap.json",
                r#"{
  "sessionId": "ses-boot",
  "projectHash": "abc",
  "startTime": "2026-03-02T04:30:00.000Z",
  "lastUpdated": "2026-03-02T04:31:00.000Z",
  "messages": [
    {"id": "u0", "timestamp": "2026-03-02T04:30:20.796Z", "type": "user", "content": [{"text": "<session_context>\nThis is the Gemini CLI. Setting up context.\n</session_context>"}]},
    {"id": "u1", "timestamp": "2026-03-02T04:30:21.000Z", "type": "user", "content": [{"text": "the real first prompt"}]},
    {"id": "a1", "timestamp": "2026-03-02T04:30:25.000Z", "type": "gemini", "content": "hello"}
  ]
}"#,
            );
            let events = parser.read_events("ses-boot", SEG).expect("read_events");
            assert_eq!(refs(&events, "ses-boot"), ["m:u1:0", "m:a1:0"]);
            assert_eq!(turns(&events), [("t0".to_string(), StopReason::EndTurn)]);

            let detail = parser.get_conversation("ses-boot").expect("detail");
            let texts = super::message_texts(&detail);
            assert!(
                texts[0].starts_with("<session_context>"),
                "the detail keeps the bootstrap: {texts:?}"
            );
        }
    }
}
