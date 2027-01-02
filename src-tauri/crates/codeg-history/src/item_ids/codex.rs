//! Item-ID mapping for codex (task A20b).
//!
//! The same Codex item gets the same [`ItemId`] whether the driver sees it on
//! the app-server wire or the parser reads it from the rollout (DESIGN §2.3,
//! §16.1). Proven against the 0.179.0 recordings in
//! `codeg-acp/tests/recordings/codex/0.179.0` (tests below).
//!
//! # Format
//!
//! ```text
//! <segment>:codex:<thread>:<turn>:m:<n>          the n-th message of the turn (0-based)
//! <segment>:codex:<thread>:<turn>:i:<native id>  any other item
//! <segment>:codex:<thread>:<turn>:p:<native id>  provisional (live only, see below)
//! ```
//!
//! `segment` is Codeg's opaque segment id, passed in. `thread` is the Codex
//! thread whose history holds the item and `turn` its Codex turn id. The items
//! only compare the result; a fork or a rewind reads the turn back out of it
//! (`Items::native_turn_of` in `codeg-acp/src/drivers/codex/items.rs`), so the
//! order of the parts is fixed.
//!
//! # Rules
//!
//! - **Messages** (`userMessage` / `agentMessage`; `UserMessage` /
//!   `AgentMessage` in the rollout) are numbered by their position among the
//!   turn's messages. Nothing else counts, so an item kind one side lacks never
//!   shifts a message. Their native ids are stable on 0.179.0 paginated
//!   threads, but Codex's own history builder gives `legacy` threads positional
//!   `item-N` ids (`thread_history.rs` `next_item_id`) and message text can
//!   repeat, so neither is the key.
//! - **Other items** use their native id: `item.id` live, `item_completed.item.id`
//!   in the rollout. For a tool that is the Responses `call_id`, for reasoning
//!   the `rs_…` id: the rollout's `function_call.call_id` / `reasoning.id` carry
//!   the same value, so older rollouts without `item_completed` give it too.
//!   The turn is part of the key because tool ids can repeat across turns.
//! - **The thread is the conversation's thread**, never a record's own
//!   `thread_id`: a fork's rollout inherits its parent's records through
//!   `history_base`, and those still say the parent. A fork copies turn ids and
//!   message ids, so the parent's and the fork's items differ only by thread.
//!   A revert moves the thread onto a `<thread>_<rolloutId>` file; the rollout id
//!   never enters the key, and the reverted turn is simply absent from the new
//!   chain (live: `thread.truncate` at that turn's `m:0`).
//!
//! History counts one message per `item_completed` `UserMessage` /
//! `AgentMessage` (per legacy `user_message` / non-empty `agent_message` event
//! in rollouts without `item_completed`), each message once. Model-context
//! copies are not messages: `response_item` messages (environment context,
//! developer text, the `<turn_aborted>` note, the compaction summary) and the
//! inter-agent `agent_message` response items (a sub-agent's task, its final
//! answer).
//!
//! Live counts in first-seen order through [`LiveOrdinals`] (every `item/*`
//! frame, deltas included: `item/agentMessage/delta` names `agentMessage`).
//! Re-seen ids (started, completed, rejoin replay) keep their number. History
//! counts in completion order; the two agree as long as no message of a turn
//! starts while another is still open, which no recording shows (a steer was
//! not recorded).
//!
//! # Provisional ids
//!
//! A live message is numbered only once its turn's earlier messages are known:
//! the driver saw the turn start ([`LiveOrdinals::turn_started`] on the
//! `turn/start` response or `turn/started`), or a full list of the turn
//! ([`LiveOrdinals::turn_listed`]). A driver that joins a running turn through
//! `thread/resume` gets `item/started` only for unfinished items: the completed
//! messages before them are not replayed (app-server README "Rejoining a
//! running thread"; `rejoin-replay` resume #2). Such messages get
//! `…:p:<native id>`, which no history id equals, and
//! [`LiveOrdinals::awaits_list`] says so for their turn. The driver then lists
//! the turn in full, `thread/items/list{turnId}` (every page),
//! `thread/turns/list{itemsView:"full"}` or `thread/read{includeTurns}`, and
//! `turn_listed` returns the `item.rebind{from, to}` events. Never a `summary`
//! list (the `thread/turns/list` default) or `turn/completed.items`: Codex
//! calls `summary` "only a display summary", and the latter carries only the
//! last agent message. Non-message items never wait: their native id is
//! durable at once.
//!
//! The recordings prove the first half: the joined reply's provisional id
//! (`rejoin-replay`), and full lists naming a turn's messages in rollout order
//! (`fork-chain-b`, completed turns only). **The rebind is unproven:** no
//! recording lists a turn the driver joined while it ran, so it rests on a
//! full list of a running turn naming its messages so far in rollout order,
//! and is shown only on hand-written frames shaped like the 0.179.0 schema
//! (`a_full_turn_list_binds_a_joined_reply`).
//!
//! # Where live and history cannot agree
//!
//! - A joined turn's message until a full list binds it: `p:` ids are never
//!   history ids. If the driver never lists the turn, it stays live-only.
//! - A reply, reasoning or a plan that a stop or a failure cut off: streamed
//!   live, never completed, not in the rollout (`interrupted-stream`).
//!   Live-only: it stays on the screen, and is gone once the conversation is
//!   opened again. A reply is the turn's last message, so no later id shifts,
//!   unless the turn had gone on without it (next rule) before it was cut off:
//!   the messages after it are then one higher than in the rollout until the
//!   conversation is opened again.
//! - A reply the turn went on without: the answer to an async question can
//!   interrupt one, and Codex neither completes it nor writes it down. Once the
//!   turn ends well the driver retracts it and gives its number back, so until
//!   then the messages after it are numbered one higher, per such reply, than
//!   in the rollout.
//! - A turn reverted after it ran: live-only until `thread.truncate`.
//! - A reply a `willRetry` supersedes: the driver retracts it and
//!   [`LiveOrdinals::retract`] gives its number back, or the retried reply would
//!   be numbered one higher than in the rollout (no recording has a partial
//!   reply before a retry).
//! - Turn lists of `legacy` threads renumber non-message items, so non-message
//!   items are taken from lists only for `historyMode: "paginated"` threads.
//! - Codex invents turn ids for rollouts that predate them (`thread_history.rs`
//!   `new_turn`: a fresh UUIDv7 or `rollout-<index>`); such turns cannot match.
//! - Not recorded, so unproven: an agent message that completes empty (Codex's
//!   legacy history builder drops it, live counts it) and message order under a
//!   steer.

use std::collections::HashMap;

use codeg_protocol::agent::{AgentEvent, ItemId};

/// The provider tag in every Codex item id.
pub const PROVIDER: &str = "codex";

/// The native id of a failed turn's error, which Codex keeps on the turn
/// (`turn/completed.turn.error`, the rollout's `task_complete.error`) rather than
/// as an item: a turn has one at most.
pub const TURN_ERROR: &str = "turn-error";

/// Whether a Codex item type is a message for the ordinal: the app-server's
/// `userMessage` / `agentMessage`, or the rollout's `UserMessage` /
/// `AgentMessage`.
pub fn is_message_type(item_type: &str) -> bool {
    matches!(
        item_type,
        "userMessage" | "agentMessage" | "UserMessage" | "AgentMessage"
    )
}

/// What the rollout gives for one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryRef<'a> {
    /// A user or agent message: its 0-based position among its turn's
    /// messages, each message counted once.
    Message { ordinal: u32 },
    /// Any other item: `item_completed.item.id` (a tool's `call_id`, a
    /// reasoning `rs_…` id, a compaction uuid…).
    Other { native_id: &'a str },
}

/// The id of a history item. `thread_id` is the thread whose rollout chain is
/// read (its head's `session_meta.id`), `turn_id` the record's `turn_id`.
pub fn history_id(segment: &str, thread_id: &str, turn_id: &str, item: HistoryRef<'_>) -> ItemId {
    match item {
        HistoryRef::Message { ordinal } => message_id(segment, thread_id, turn_id, ordinal),
        HistoryRef::Other { native_id } => other_id(segment, thread_id, turn_id, native_id),
    }
}

/// The id of the item a live frame names: `params.threadId`, `params.turnId`,
/// and `params.item.type` / `params.item.id`, or for a frame that names an
/// item by `params.itemId` (deltas, output, approval requests) the type in
/// its method (`item/agentMessage/delta` → `agentMessage`). Messages are
/// numbered through `ordinals`; one in a turn whose earlier messages are
/// unknown gets a provisional id.
pub fn live_id(
    segment: &str,
    ordinals: &mut LiveOrdinals,
    thread_id: &str,
    turn_id: &str,
    item_type: &str,
    item_id: &str,
) -> ItemId {
    if !is_message_type(item_type) {
        return other_id(segment, thread_id, turn_id, item_id);
    }
    match ordinals.observe(thread_id, turn_id, item_id) {
        Some(ordinal) => message_id(segment, thread_id, turn_id, ordinal),
        None => provisional_id(segment, thread_id, turn_id, item_id),
    }
}

fn message_id(segment: &str, thread_id: &str, turn_id: &str, ordinal: u32) -> ItemId {
    ItemId::new(format!("{segment}:{PROVIDER}:{thread_id}:{turn_id}:m:{ordinal}"))
}

fn other_id(segment: &str, thread_id: &str, turn_id: &str, native_id: &str) -> ItemId {
    ItemId::new(format!("{segment}:{PROVIDER}:{thread_id}:{turn_id}:i:{native_id}"))
}

fn provisional_id(segment: &str, thread_id: &str, turn_id: &str, native_id: &str) -> ItemId {
    ItemId::new(format!("{segment}:{PROVIDER}:{thread_id}:{turn_id}:p:{native_id}"))
}

/// The live side's message numbering: per `(thread, turn)`, the native ids of
/// its messages in first-seen order, and whether that order starts at the
/// turn's first message.
#[derive(Debug, Default, Clone)]
pub struct LiveOrdinals {
    turns: HashMap<(String, String), TurnMessages>,
}

#[derive(Debug, Default, Clone)]
struct TurnMessages {
    /// The turn's earlier messages are all known, so `ids` positions are the
    /// durable ordinals. Until then `ids` holds the messages that got
    /// provisional ids.
    anchored: bool,
    ids: Vec<String>,
}

impl LiveOrdinals {
    pub fn new() -> Self {
        Self::default()
    }

    /// The driver saw the turn begin (the `turn/start` response or
    /// `turn/started`): its messages are numbered from 0. A start that arrives
    /// after one of the turn's messages numbers nothing; a list binds those.
    pub fn turn_started(&mut self, thread_id: &str, turn_id: &str) {
        let turn = self.turn_mut(thread_id, turn_id);
        if !turn.anchored && turn.ids.is_empty() {
            turn.anchored = true;
        }
    }

    /// Whether the turn has messages holding provisional ids: the driver
    /// fetches its list and passes it to [`Self::turn_listed`].
    pub fn awaits_list(&self, thread_id: &str, turn_id: &str) -> bool {
        self.turns
            .get(&(thread_id.to_owned(), turn_id.to_owned()))
            .is_some_and(|turn| !turn.anchored && !turn.ids.is_empty())
    }

    /// A full list of the turn's messages so far, in order (native ids from
    /// `thread/items/list{turnId}`, `thread/turns/list{itemsView:"full"}` or
    /// `thread/read{includeTurns}`; never a `summary` list). Messages that
    /// had provisional ids get their numbers; the returned `item.rebind` events
    /// say which. Messages seen live but missing from the list (still
    /// streaming) follow the listed ones. A list of an already numbered turn
    /// only adds messages it did not know.
    pub fn turn_listed(
        &mut self,
        segment: &str,
        thread_id: &str,
        turn_id: &str,
        message_ids: &[&str],
    ) -> Vec<AgentEvent> {
        let turn = self.turn_mut(thread_id, turn_id);
        if turn.anchored {
            for id in message_ids {
                if !turn.ids.iter().any(|known| known.as_str() == *id) {
                    turn.ids.push((*id).to_owned());
                }
            }
            return Vec::new();
        }
        let pending = std::mem::take(&mut turn.ids);
        turn.ids = message_ids.iter().map(|id| (*id).to_owned()).collect();
        for id in &pending {
            if !turn.ids.contains(id) {
                turn.ids.push(id.clone());
            }
        }
        turn.anchored = true;
        let ids = &turn.ids;
        pending
            .iter()
            .map(|id| AgentEvent::ItemRebind {
                from: provisional_id(segment, thread_id, turn_id, id),
                to: message_id(segment, thread_id, turn_id, position(ids, id)),
            })
            .collect()
    }

    /// The driver retracted a message (a reply a `willRetry` superseded): its
    /// number goes back, so the retried reply gets the number the rollout will
    /// give it. Messages numbered after it move down one; publish the returned
    /// `item.rebind` events in order, after the retraction.
    pub fn retract(
        &mut self,
        segment: &str,
        thread_id: &str,
        turn_id: &str,
        item_id: &str,
    ) -> Vec<AgentEvent> {
        let key = (thread_id.to_owned(), turn_id.to_owned());
        let Some(turn) = self.turns.get_mut(&key) else {
            return Vec::new();
        };
        let Some(index) = turn.ids.iter().position(|known| known.as_str() == item_id) else {
            return Vec::new();
        };
        turn.ids.remove(index);
        if !turn.anchored {
            return Vec::new();
        }
        let first = u32::try_from(index).unwrap_or(u32::MAX);
        (first..)
            .take(turn.ids.len() - index)
            .map(|ordinal| AgentEvent::ItemRebind {
                from: message_id(segment, thread_id, turn_id, ordinal + 1),
                to: message_id(segment, thread_id, turn_id, ordinal),
            })
            .collect()
    }

    /// The message's number, recording it if new; `None` while the turn's
    /// earlier messages are unknown.
    fn observe(&mut self, thread_id: &str, turn_id: &str, item_id: &str) -> Option<u32> {
        let turn = self.turn_mut(thread_id, turn_id);
        if !turn.ids.iter().any(|known| known.as_str() == item_id) {
            turn.ids.push(item_id.to_owned());
        }
        turn.anchored.then(|| position(&turn.ids, item_id))
    }

    fn turn_mut(&mut self, thread_id: &str, turn_id: &str) -> &mut TurnMessages {
        self.turns
            .entry((thread_id.to_owned(), turn_id.to_owned()))
            .or_default()
    }
}

/// Where `id` stands in `ids`; callers only ask for ids they just placed.
fn position(ids: &[String], id: &str) -> u32 {
    let index = ids
        .iter()
        .position(|known| known.as_str() == id)
        .unwrap_or(ids.len());
    u32::try_from(index).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::{BTreeSet, HashMap, HashSet};
    use std::fs;
    use std::path::{Path, PathBuf};

    use codeg_protocol::agent::{AgentEvent, ItemId};
    use serde_json::{json, Value};

    const SEGMENT: &str = "seg-1";

    fn case_dir(case: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../codeg-acp/tests/recordings/codex/0.179.0")
            .join(case)
    }

    fn str_at<'a>(value: &'a Value, key: &str) -> &'a str {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("no string `{key}` in {value}"))
    }

    fn id(thread: &str, turn: &str, tail: &str) -> ItemId {
        ItemId::new(format!("{SEGMENT}:codex:{thread}:{turn}:{tail}"))
    }

    fn set(ids: impl IntoIterator<Item = ItemId>) -> BTreeSet<ItemId> {
        ids.into_iter().collect()
    }

    // ---- the wire side ----------------------------------------------------

    /// One JSON-RPC line of a recorded app-server process.
    struct Frame {
        seq: u64,
        /// `c2a` (client → app-server) or `a2c`.
        dir: String,
        line: Value,
    }

    /// A recorded process's JSON-RPC lines in order; stderr lines are skipped.
    fn wire(case: &str, file: &str) -> Vec<Frame> {
        let path = case_dir(case).join(file);
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        text.lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| {
                let record: Value = serde_json::from_str(line).expect("wire record");
                let line = record.get("line")?;
                line.is_object().then(|| Frame {
                    seq: record["seq"].as_u64().expect("seq"),
                    dir: str_at(&record, "dir").to_owned(),
                    line: line.clone(),
                })
            })
            .collect()
    }

    /// Every `wire*.ndjson` of a case: one per app-server process.
    fn wires(case: &str) -> Vec<String> {
        let mut files: Vec<String> = fs::read_dir(case_dir(case))
            .expect("case dir")
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.starts_with("wire") && name.ends_with(".ndjson"))
            .collect();
        files.sort();
        files
    }

    /// What one replayed process named.
    #[derive(Default)]
    struct Live {
        /// Every item id a frame named, with the frame's `seq`.
        ids: Vec<(u64, ItemId)>,
        /// The rebinds full turn lists produced.
        rebinds: Vec<AgentEvent>,
        /// Each turn listed in full: thread, turn, native message ids in list
        /// order.
        lists: Vec<(String, String, Vec<String>)>,
    }

    impl Live {
        fn set(&self) -> BTreeSet<ItemId> {
            self.ids.iter().map(|(_, id)| id.clone()).collect()
        }

        fn in_thread(&self, thread: &str) -> BTreeSet<ItemId> {
            let prefix = format!("{SEGMENT}:codex:{thread}:");
            self.set()
                .into_iter()
                .filter(|id| id.as_str().starts_with(&prefix))
                .collect()
        }
    }

    /// Replays a process the way the driver maps it: `turn/started` anchors a
    /// turn; `item/started`, `item/completed`, `turn/completed` items and every
    /// `item/<type>/…` frame with an `itemId` go through [`live_id`]; a turn
    /// listed `full` (by `thread/turns/list`, or among the turns a `thread/*`
    /// response carries) numbers its messages with `turn_listed` first, and a
    /// `summary` turn is skipped. The driver joins at `from_seq`: earlier
    /// frames are not seen.
    fn replay(frames: &[Frame], ordinals: &mut LiveOrdinals, from_seq: u64) -> Live {
        let mut live = Live::default();
        let mut requests: HashMap<String, &Frame> = HashMap::new();
        for frame in frames.iter().filter(|frame| frame.seq >= from_seq) {
            let line = &frame.line;
            if let Some(method) = line.get("method").and_then(Value::as_str) {
                if frame.dir == "c2a" {
                    if let Some(request_id) = line.get("id") {
                        requests.insert(request_id.to_string(), frame);
                    }
                } else {
                    named_items(method, &line["params"], ordinals, frame.seq, &mut live);
                }
            } else if frame.dir == "a2c" {
                let request = line
                    .get("id")
                    .and_then(|request_id| requests.get(&request_id.to_string()));
                if let Some(request) = request {
                    listed_turns(&request.line, &line["result"], ordinals, frame.seq, &mut live);
                }
            }
        }
        live
    }

    fn named_items(
        method: &str,
        params: &Value,
        ordinals: &mut LiveOrdinals,
        seq: u64,
        live: &mut Live,
    ) {
        match method {
            "turn/started" => {
                ordinals.turn_started(str_at(params, "threadId"), str_at(&params["turn"], "id"));
            }
            "item/started" | "item/completed" => {
                let item = &params["item"];
                let item_id = live_id(
                    SEGMENT,
                    ordinals,
                    str_at(params, "threadId"),
                    str_at(params, "turnId"),
                    str_at(item, "type"),
                    str_at(item, "id"),
                );
                live.ids.push((seq, item_id));
            }
            "turn/completed" => {
                let turn = &params["turn"];
                for item in turn["items"].as_array().into_iter().flatten() {
                    let item_id = live_id(
                        SEGMENT,
                        ordinals,
                        str_at(params, "threadId"),
                        str_at(turn, "id"),
                        str_at(item, "type"),
                        str_at(item, "id"),
                    );
                    live.ids.push((seq, item_id));
                }
            }
            _ => {
                let mut parts = method.split('/');
                let named = params.get("itemId").and_then(Value::as_str);
                if let (Some("item"), Some(item_type), Some(_), Some(native)) =
                    (parts.next(), parts.next(), parts.next(), named)
                {
                    let item_id = live_id(
                        SEGMENT,
                        ordinals,
                        str_at(params, "threadId"),
                        str_at(params, "turnId"),
                        item_type,
                        native,
                    );
                    live.ids.push((seq, item_id));
                }
            }
        }
    }

    /// The turns a response lists in full. Only messages are taken from
    /// lists: other items are durable the moment a frame names them.
    fn listed_turns(
        request: &Value,
        result: &Value,
        ordinals: &mut LiveOrdinals,
        seq: u64,
        live: &mut Live,
    ) {
        let (thread, turns) = if str_at(request, "method") == "thread/turns/list" {
            (str_at(&request["params"], "threadId"), &result["data"])
        } else {
            match result["thread"].get("id").and_then(Value::as_str) {
                Some(thread) => (thread, &result["thread"]["turns"]),
                None => return,
            }
        };
        for turn in turns.as_array().into_iter().flatten() {
            if turn["itemsView"] != "full" {
                continue;
            }
            let turn_id = str_at(turn, "id");
            let messages: Vec<(&str, &str)> = turn["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|item| (str_at(item, "type"), str_at(item, "id")))
                .filter(|(item_type, _)| is_message_type(item_type))
                .collect();
            let message_ids: Vec<&str> = messages.iter().map(|(_, native)| *native).collect();
            live.rebinds
                .extend(ordinals.turn_listed(SEGMENT, thread, turn_id, &message_ids));
            for (item_type, native) in &messages {
                let item_id = live_id(SEGMENT, ordinals, thread, turn_id, item_type, native);
                live.ids.push((seq, item_id));
            }
            live.lists.push((
                thread.to_owned(),
                turn_id.to_owned(),
                message_ids.iter().map(|native| (*native).to_owned()).collect(),
            ));
        }
    }

    // ---- the rollout side -------------------------------------------------

    /// Every rollout of a case's `transcript/`, sorted.
    fn rollouts(case: &str) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = walkdir::WalkDir::new(case_dir(case).join("transcript"))
            .into_iter()
            .filter_map(Result::ok)
            .map(walkdir::DirEntry::into_path)
            .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
            .collect();
        files.sort();
        files
    }

    /// `rollout-<YYYY-MM-DDTHH-MM-SS>-<thread>[_<rollout>].jsonl` → (thread,
    /// rollout id); an ordinary rollout's rollout id is its thread id.
    fn rollout_name(path: &Path) -> (String, String) {
        let name = path.file_name().and_then(|name| name.to_str()).expect("name");
        let ids = name
            .strip_prefix("rollout-")
            .and_then(|rest| rest.strip_suffix(".jsonl"))
            .and_then(|rest| rest.get(20..))
            .expect("rollout file name");
        match ids.split_once('_') {
            Some((thread, rollout)) => (thread.to_owned(), rollout.to_owned()),
            None => (ids.to_owned(), ids.to_owned()),
        }
    }

    /// The rollout a thread currently uses: the newest file named for it.
    fn rollout_of(case: &str, thread: &str) -> PathBuf {
        rollouts(case)
            .into_iter()
            .filter(|path| rollout_name(path).0 == thread)
            .max_by_key(|path| path.file_name().map(ToOwned::to_owned))
            .unwrap_or_else(|| panic!("{case}: no rollout for {thread}"))
    }

    fn read_records(path: &Path) -> Vec<Value> {
        fs::read_to_string(path)
            .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("rollout record"))
            .collect()
    }

    fn ordinal(record: &Value) -> u64 {
        record["ordinal"].as_u64().expect("record ordinal")
    }

    /// The records of the chain `head` opens, spliced the way the parser does:
    /// a `history_base` names the rollout (by rollout id) holding the earlier
    /// history; its records below `end_ordinal_exclusive` come first, then the
    /// head's own records from there on, under the head's header.
    fn rollout_chain(case: &str, head: &Path) -> Vec<Value> {
        let files = rollouts(case);
        let mut records = read_records(head);
        let mut continuations = Vec::new();
        while let Some(base) = records[0]["payload"]
            .get("history_base")
            .filter(|base| base.is_object())
            .cloned()
        {
            let base_rollout = str_at(&base, "thread_id");
            let cut = base["end_ordinal_exclusive"].as_u64().expect("cut");
            let path = files
                .iter()
                .find(|path| rollout_name(path).1 == base_rollout)
                .unwrap_or_else(|| panic!("{case}: no rollout {base_rollout}"));
            continuations.push((std::mem::replace(&mut records, read_records(path)), cut));
        }
        for (own, cut) in continuations.into_iter().rev() {
            let mut own = own.into_iter();
            let mut spliced = vec![own.next().expect("header")];
            spliced.extend(records.into_iter().filter(|record| ordinal(record) < cut));
            spliced.extend(own.filter(|record| ordinal(record) >= cut));
            records = spliced;
        }
        records
    }

    /// The `item_completed` items of a chain: (turn, type, native id), each once.
    fn completed_items(records: &[Value]) -> Vec<(&str, &str, &str)> {
        let mut seen = HashSet::new();
        records
            .iter()
            .filter(|record| {
                record["type"] == "event_msg" && record["payload"]["type"] == "item_completed"
            })
            .map(|record| {
                let payload = &record["payload"];
                let item = &payload["item"];
                (str_at(payload, "turn_id"), str_at(item, "type"), str_at(item, "id"))
            })
            .filter(|(turn, _, native)| seen.insert((*turn, *native)))
            .collect()
    }

    /// The history side: the chain head's thread; each completed item of its
    /// turn, messages numbered by their position among the turn's messages.
    fn history(records: &[Value]) -> Vec<ItemId> {
        let thread = str_at(&records[0]["payload"], "id");
        let mut counts: HashMap<&str, u32> = HashMap::new();
        completed_items(records)
            .into_iter()
            .map(|(turn, item_type, native)| {
                let item = if is_message_type(item_type) {
                    let next = counts.entry(turn).or_insert(0);
                    *next += 1;
                    HistoryRef::Message { ordinal: *next - 1 }
                } else {
                    HistoryRef::Other { native_id: native }
                };
                history_id(SEGMENT, thread, turn, item)
            })
            .collect()
    }

    /// A turn's message native ids in rollout order.
    fn rollout_messages(records: &[Value], turn: &str) -> Vec<String> {
        completed_items(records)
            .into_iter()
            .filter(|(item_turn, item_type, _)| *item_turn == turn && is_message_type(item_type))
            .map(|(_, _, native)| native.to_owned())
            .collect()
    }

    fn method_is(frame: &Frame, method: &str) -> bool {
        frame.line["method"] == method
    }

    // ---- unit rules -------------------------------------------------------

    #[test]
    fn ids_are_namespaced_by_segment_thread_and_turn() {
        let mut ordinals = LiveOrdinals::new();
        ordinals.turn_started("thr", "t1");
        let mut live = |turn: &str, item_type: &str, native: &str| {
            live_id("seg", &mut ordinals, "thr", turn, item_type, native)
                .as_str()
                .to_owned()
        };
        assert_eq!(live("t1", "userMessage", "u1"), "seg:codex:thr:t1:m:0");
        assert_eq!(live("t1", "commandExecution", "call_1"), "seg:codex:thr:t1:i:call_1");
        assert_eq!(live("t1", "agentMessage", "a1"), "seg:codex:thr:t1:m:1");
        // Seen again (completed, replayed, a delta): same number.
        assert_eq!(live("t1", "agentMessage", "a1"), "seg:codex:thr:t1:m:1");
        assert_eq!(live("t1", "userMessage", "u1"), "seg:codex:thr:t1:m:0");
        // A tool id reused in another turn is another item.
        ordinals.turn_started("thr", "t2");
        let mut live = |turn: &str, item_type: &str, native: &str| {
            live_id("seg", &mut ordinals, "thr", turn, item_type, native)
                .as_str()
                .to_owned()
        };
        assert_eq!(live("t2", "commandExecution", "call_1"), "seg:codex:thr:t2:i:call_1");

        assert_eq!(
            history_id("seg", "thr", "t1", HistoryRef::Message { ordinal: 1 }).as_str(),
            "seg:codex:thr:t1:m:1"
        );
        assert_eq!(
            history_id("seg", "thr", "t1", HistoryRef::Other { native_id: "call_1" }).as_str(),
            "seg:codex:thr:t1:i:call_1"
        );
        assert_ne!(
            history_id("seg", "thr", "t1", HistoryRef::Message { ordinal: 0 }),
            history_id("seg-2", "thr", "t1", HistoryRef::Message { ordinal: 0 })
        );
        assert!(is_message_type("AgentMessage") && !is_message_type("reasoning"));
    }

    #[test]
    fn a_joined_turn_stays_provisional_until_listed() {
        let mut ordinals = LiveOrdinals::new();
        let reply = live_id("seg", &mut ordinals, "thr", "t", "agentMessage", "a");
        assert_eq!(reply.as_str(), "seg:codex:thr:t:p:a");
        // A start after one of the turn's messages numbers nothing.
        ordinals.turn_started("thr", "t");
        assert_eq!(live_id("seg", &mut ordinals, "thr", "t", "agentMessage", "a"), reply);
        // Other items never wait.
        assert_eq!(
            live_id("seg", &mut ordinals, "thr", "t", "reasoning", "rs_1").as_str(),
            "seg:codex:thr:t:i:rs_1"
        );

        let rebinds = ordinals.turn_listed("seg", "thr", "t", &["u", "a"]);
        assert_eq!(
            rebinds,
            vec![AgentEvent::ItemRebind {
                from: reply,
                to: ItemId::new("seg:codex:thr:t:m:1"),
            }]
        );
        assert_eq!(
            live_id("seg", &mut ordinals, "thr", "t", "userMessage", "u").as_str(),
            "seg:codex:thr:t:m:0"
        );
        // Listing a numbered turn again changes nothing.
        assert!(ordinals.turn_listed("seg", "thr", "t", &["u", "a"]).is_empty());
    }

    #[test]
    fn a_still_streaming_message_follows_the_listed_ones() {
        let mut ordinals = LiveOrdinals::new();
        let streaming = live_id("seg", &mut ordinals, "thr", "t", "agentMessage", "a2");
        let rebinds = ordinals.turn_listed("seg", "thr", "t", &["u", "a1"]);
        assert_eq!(
            rebinds,
            vec![AgentEvent::ItemRebind {
                from: streaming,
                to: ItemId::new("seg:codex:thr:t:m:2"),
            }]
        );
    }

    #[test]
    fn a_retracted_reply_gives_its_number_back() {
        let mut ordinals = LiveOrdinals::new();
        ordinals.turn_started("thr", "t");
        let mut live = |item_type: &str, native: &str| {
            live_id("seg", &mut ordinals, "thr", "t", item_type, native)
                .as_str()
                .to_owned()
        };
        assert_eq!(live("userMessage", "u"), "seg:codex:thr:t:m:0");
        assert_eq!(live("agentMessage", "partial"), "seg:codex:thr:t:m:1");
        assert!(ordinals.retract("seg", "thr", "t", "partial").is_empty());
        let mut live = |item_type: &str, native: &str| {
            live_id("seg", &mut ordinals, "thr", "t", item_type, native)
                .as_str()
                .to_owned()
        };
        // The retried reply is numbered as the rollout will number it.
        assert_eq!(live("agentMessage", "retry"), "seg:codex:thr:t:m:1");
        // Retracting an earlier message moves the later ones down, in order.
        assert_eq!(
            ordinals.retract("seg", "thr", "t", "u"),
            vec![AgentEvent::ItemRebind {
                from: ItemId::new("seg:codex:thr:t:m:1"),
                to: ItemId::new("seg:codex:thr:t:m:0"),
            }]
        );
        assert!(ordinals.retract("seg", "thr", "unknown", "x").is_empty());
    }

    // ---- proofs on the 0.179.0 recordings ---------------------------------

    const RESUME_A: &str = "01a2986b-90ec-7442-8804-b57fa3eb8846";
    const RESUME_B: &str = "01a2986b-c85e-7473-80b9-99e67a8b44a3";

    /// Process 1 runs turn 1 and exits; process 2 resumes with
    /// `excludeTurns`, lists turn 1 (`summary`, so not taken) and runs turn 2.
    #[test]
    fn resume_in_a_new_process_keeps_ids() {
        for (first, second, thread) in [
            ("wire.ndjson", "wire-convA-p2.ndjson", RESUME_A),
            ("wire-convB-p1.ndjson", "wire-convB-p2.ndjson", RESUME_B),
        ] {
            let first = replay(&wire("resume", first), &mut LiveOrdinals::new(), 0);
            let second = replay(&wire("resume", second), &mut LiveOrdinals::new(), 0);
            let history = set(history(&rollout_chain("resume", &rollout_of("resume", thread))));

            assert_eq!(history.len(), 4, "{thread}: two turns of two messages");
            // Each process numbered the turn it ran; the rollout both appended
            // to gives the two turns the same ids.
            assert_eq!(first.set().len(), 2, "{thread}");
            assert_eq!(second.set().len(), 2, "{thread}");
            assert!(first.set().is_disjoint(&second.set()), "{thread}");
            assert_eq!(&first.set() | &second.set(), history, "{thread}");
            assert!(second.lists.is_empty(), "{thread}: its turn list is a summary");
            assert!(first.rebinds.is_empty() && second.rebinds.is_empty());
        }
    }

    const REJOIN_THREAD: &str = "01a29865-639b-7172-8a58-063ced642f5e";
    const REJOIN_TURN: &str = "01a29865-63eb-7663-8a8f-01bc2659eedd";
    const REJOIN_COMMAND: &str = "call_md28NQg53K19mn0Tteijp7Qh";
    const REJOIN_REPLY: &str = "msg_017d0bc1dcb814ab016b290fcc6bcc87d1b7e87bfd3ae0319c";

    /// A running command; `thread/resume` while subscribed, then unsubscribe
    /// and resume again. Each resume replays the unfinished command.
    #[test]
    fn rejoin_replay_repeats_ids_and_a_joined_reply_stays_provisional() {
        let frames = wire("rejoin-replay", "wire.ndjson");
        let records = rollout_chain("rejoin-replay", &rollout_of("rejoin-replay", REJOIN_THREAD));
        let history = history(&records);
        let command = id(REJOIN_THREAD, REJOIN_TURN, &format!("i:{REJOIN_COMMAND}"));
        let reply = id(REJOIN_THREAD, REJOIN_TURN, "m:1");
        assert!(history.contains(&command) && history.contains(&reply));

        // A driver that saw the turn start: every replay names the same items.
        let whole = replay(&frames, &mut LiveOrdinals::new(), 0);
        assert_eq!(whole.set(), set(history.clone()));
        let command_starts: Vec<u64> = frames
            .iter()
            .filter(|frame| {
                method_is(frame, "item/started")
                    && frame.line["params"]["item"]["id"] == REJOIN_COMMAND
            })
            .map(|frame| frame.seq)
            .collect();
        assert_eq!(command_starts.len(), 3, "the start and two replays");
        for (seq, item_id) in &whole.ids {
            if command_starts.contains(seq) {
                assert_eq!(item_id, &command);
            }
        }

        // A driver that joins at resume #2 sees only unfinished items: the
        // command keeps its id, the reply gets a provisional one that no
        // history id equals.
        let resume_2 = frames
            .iter()
            .filter(|frame| method_is(frame, "thread/resume"))
            .nth(1)
            .expect("second resume")
            .seq;
        let mut ordinals = LiveOrdinals::new();
        let joined = replay(&frames, &mut ordinals, resume_2);
        let provisional = id(REJOIN_THREAD, REJOIN_TURN, &format!("p:{REJOIN_REPLY}"));
        assert_eq!(joined.set(), set([command, provisional.clone()]));
        assert!(!history.contains(&provisional));
        assert!(!history.iter().any(|item| item.as_str().contains(":p:")));
        assert!(ordinals.awaits_list(REJOIN_THREAD, REJOIN_TURN));

        // The rollout numbers that reply m:1, the id a full list of the turn
        // has to bind it to. The recording has no list after the join, so
        // the binding is shown only on hand-written frames
        // (`a_full_turn_list_binds_a_joined_reply`).
        assert_eq!(rollout_messages(&records, REJOIN_TURN)[1], REJOIN_REPLY);
        assert!(joined.lists.is_empty() && joined.rebinds.is_empty());
    }

    /// No recording lists a turn the driver joined while it ran, so the rebind
    /// half of the provisional rule is shown on hand-written frames shaped
    /// like the schema at `rust-v0.179.0`, in
    /// `codex-rs/app-server-protocol/schema/typescript/v2/`:
    /// `ItemStartedNotification`, `AgentMessageDeltaNotification`,
    /// `ItemCompletedNotification`,
    /// `ThreadTurnsListParams`, `ThreadTurnsListResponse` of
    /// `ThreadTurnsListTurn` (`TurnItemsView`, `TurnStatus`), and the
    /// `userMessage` / `commandExecution` / `agentMessage` `ThreadItem`s. The
    /// JSON-RPC envelope is the recorded one (`fork-chain-b`). The joined
    /// reply is still streaming, so the list holds only what completed before.
    #[test]
    fn a_full_turn_list_binds_a_joined_reply() {
        const THREAD: &str = "01b00000-0000-7000-8000-000000000001";
        const TURN: &str = "01b00000-0000-7000-8000-000000000002";
        const USER: &str = "01b00000-0000-7000-8000-000000000003";
        const COMMAND: &str = "call_synthetic";
        const REPLY: &str = "msg_synthetic";
        let reply = |text: &str, completed_at: Option<u64>| {
            json!({
                "type": "agentMessage", "moderation": null, "id": REPLY, "text": text,
                "phase": "final_answer", "memoryCitation": null, "delivery": null,
                "questions": null, "startedAtMs": 3000, "completedAtMs": completed_at
            })
        };
        let listed_turn = |view: &str| {
            json!({
                "id": TURN, "clientTurnId": null, "rootTurnId": TURN,
                "items": [
                    {
                        "type": "userMessage", "id": USER, "clientId": null,
                        "content": [{"type": "text", "text": "run it", "text_elements": []}],
                        "startedAtMs": 1000, "completedAtMs": 1000
                    },
                    {
                        "type": "commandExecution", "id": COMMAND, "pluginId": null,
                        "scriptPath": null, "command": "ls", "cwd": "/ws", "processId": null,
                        "source": "agent", "status": "completed", "commandActions": [],
                        "aggregatedOutput": "", "exitCode": 0, "durationMs": 5,
                        "startedAtMs": 2000, "completedAtMs": 2005
                    }
                ],
                "itemsView": view, "status": "inProgress", "error": null,
                "startedAt": 1, "completedAt": null, "durationMs": null
            })
        };
        let notification = |seq: u64, method: &str, params: Value| Frame {
            seq,
            dir: "a2c".to_owned(),
            line: json!({"method": method, "params": params, "emittedAtMs": 3000}),
        };
        let list = |seq: u64, request: u64, view: &str| {
            [
                Frame {
                    seq,
                    dir: "c2a".to_owned(),
                    line: json!({
                        "id": request, "method": "thread/turns/list",
                        "params": {"threadId": THREAD, "limit": 1, "itemsView": view}
                    }),
                },
                Frame {
                    seq: seq + 1,
                    dir: "a2c".to_owned(),
                    line: json!({"id": request, "result": {
                        "data": [listed_turn(view)], "itemsRevision": null,
                        "nextCursor": null, "backwardsCursor": null
                    }}),
                },
            ]
        };
        let mut ordinals = LiveOrdinals::new();

        // Joined mid-turn: the prompt and the command completed before.
        let mut frames = vec![
            notification(
                1,
                "item/started",
                json!({"item": reply("", None), "threadId": THREAD, "turnId": TURN,
                    "startedAtMs": 3000}),
            ),
            notification(
                2,
                "item/agentMessage/delta",
                json!({"threadId": THREAD, "turnId": TURN, "itemId": REPLY, "delta": "Done"}),
            ),
        ];
        // A summary list binds nothing.
        frames.extend(list(3, 1, "summary"));
        let joined = replay(&frames, &mut ordinals, 0);
        let provisional = id(THREAD, TURN, &format!("p:{REPLY}"));
        assert_eq!(
            joined.ids,
            vec![(1_u64, provisional.clone()), (2_u64, provisional.clone())]
        );
        assert!(joined.rebinds.is_empty() && joined.lists.is_empty());
        assert!(ordinals.awaits_list(THREAD, TURN));

        // A full list does; the command is not a message, so the reply is m:1.
        let mut frames = Vec::from(list(10, 2, "full"));
        frames.push(notification(
            12,
            "item/completed",
            json!({"item": reply("Done", Some(3100)), "threadId": THREAD, "turnId": TURN,
                "completedAtMs": 3100}),
        ));
        let listed = replay(&frames, &mut ordinals, 0);
        let durable = id(THREAD, TURN, "m:1");
        assert_eq!(
            listed.rebinds,
            vec![AgentEvent::ItemRebind {
                from: provisional,
                to: durable.clone(),
            }]
        );
        assert_eq!(
            listed.lists,
            vec![(THREAD.to_owned(), TURN.to_owned(), vec![USER.to_owned()])]
        );
        assert_eq!(listed.ids, vec![(11_u64, id(THREAD, TURN, "m:0")), (12_u64, durable)]);
        assert!(!ordinals.awaits_list(THREAD, TURN));
    }

    /// Every full turn list in the recordings (`thread/read{includeTurns}`,
    /// all in `fork-chain-b`, all of completed turns) names the turn's
    /// messages in the order the rollout completes them. The `summary` lists
    /// are not checked: they are never taken.
    #[test]
    fn full_turn_lists_name_messages_in_rollout_order() {
        let mut checked = 0;
        for file in ["wire.ndjson", "wire-parent-first.ndjson", "wire-read-only.ndjson"] {
            let live = replay(&wire("fork-chain-b", file), &mut LiveOrdinals::new(), 0);
            assert!(!live.lists.is_empty(), "{file}");
            assert!(live.rebinds.is_empty(), "{file}");
            for (thread, turn, listed) in &live.lists {
                let records = rollout_chain("fork-chain-b", &rollout_of("fork-chain-b", thread));
                assert_eq!(listed, &rollout_messages(&records, turn), "{file} {turn}");
                checked += 1;
            }
        }
        assert_eq!(checked, 6);
    }

    const FORK_PARENT: &str = "01a29863-d733-7eb2-8df5-e2cb0054e462";
    const FORK_CHILD: &str = "01a29863-eb18-73d1-afae-1a1087c41339";
    const FORK_TURN_1: &str = "01a29863-d7bd-7160-a6ad-332defea178d";

    /// Turn 1 on the parent, `thread/fork`, turn 2 on the fork (`fork`); a
    /// later process reopens the same threads and reads the fork with
    /// `thread/read{includeTurns}`, both turns `full` (`fork-chain-b`).
    #[test]
    fn a_fork_keeps_turn_and_message_ids_but_its_items_are_its_own() {
        let live = replay(&wire("fork", "wire.ndjson"), &mut LiveOrdinals::new(), 0);
        let parent_records = rollout_chain("fork", &rollout_of("fork", FORK_PARENT));
        let parent = set(history(&parent_records));
        let fork_records = rollout_chain("fork", &rollout_of("fork", FORK_CHILD));
        let fork = set(history(&fork_records));

        // The fork's inherited records still name the parent thread.
        assert!(fork_records.iter().any(|record| {
            record["payload"]["type"] == "item_completed"
                && record["payload"]["thread_id"] == FORK_PARENT
        }));
        assert_eq!(parent.len(), 2);
        assert_eq!(fork.len(), 4);
        assert_eq!(live.in_thread(FORK_PARENT), parent);
        // The process ran turn 2 on the fork; turn 1 the fork inherited.
        let inherited = set([
            id(FORK_CHILD, FORK_TURN_1, "m:0"),
            id(FORK_CHILD, FORK_TURN_1, "m:1"),
        ]);
        let unseen: BTreeSet<ItemId> = fork
            .difference(&live.in_thread(FORK_CHILD))
            .cloned()
            .collect();
        assert_eq!(unseen, inherited);

        // Reading the fork in full lists turn 1 under the parent's turn id
        // with the parent's message ids…
        let read = replay(&wire("fork-chain-b", "wire.ndjson"), &mut LiveOrdinals::new(), 0);
        let fork_b = set(history(&rollout_chain(
            "fork-chain-b",
            &rollout_of("fork-chain-b", FORK_CHILD),
        )));
        assert_eq!(fork_b, fork, "fork-chain-b reopens the same threads");
        let (_, _, listed) = read
            .lists
            .iter()
            .find(|(thread, turn, _)| thread == FORK_CHILD && turn == FORK_TURN_1)
            .expect("turn 1 read on the fork");
        assert_eq!(listed, &rollout_messages(&parent_records, FORK_TURN_1));
        assert_eq!(read.in_thread(FORK_CHILD), fork);
        // …yet the fork's copy is a different item.
        assert!(parent.is_disjoint(&fork));
    }

    const REPEATED_THREAD: &str = "01a29864-03ea-7341-b2c1-371e4cc27369";

    /// The same prompt sent twice as two turns.
    #[test]
    fn identical_prompts_are_distinct_items() {
        let frames = wire("repeated-prompt", "wire.ndjson");
        let live = replay(&frames, &mut LiveOrdinals::new(), 0);
        let history = history(&rollout_chain(
            "repeated-prompt",
            &rollout_of("repeated-prompt", REPEATED_THREAD),
        ));

        let prompts: Vec<&Value> = frames
            .iter()
            .filter(|frame| {
                method_is(frame, "item/completed")
                    && frame.line["params"]["item"]["type"] == "userMessage"
            })
            .map(|frame| &frame.line["params"]["item"]["content"])
            .collect();
        assert_eq!(prompts.len(), 2);
        assert_eq!(prompts[0], prompts[1]);
        assert_eq!(history.len(), 4);
        assert_eq!(set(history.clone()).len(), 4);
        assert_eq!(live.set(), set(history));
    }

    const INTERRUPTED_THREAD: &str = "01a29864-d93a-7651-972e-6cbcfe294eeb";
    const INTERRUPTED_TURN: &str = "01a29864-d981-79c0-97a8-e39b7178e0a1";

    /// `turn/interrupt` after a few deltas of the reply.
    #[test]
    fn an_interrupted_reply_is_live_only() {
        let frames = wire("interrupted-stream", "wire.ndjson");
        let live = replay(&frames, &mut LiveOrdinals::new(), 0);
        let records = rollout_chain(
            "interrupted-stream",
            &rollout_of("interrupted-stream", INTERRUPTED_THREAD),
        );
        let history = set(history(&records));

        let partial = id(INTERRUPTED_THREAD, INTERRUPTED_TURN, "m:1");
        assert!(history.is_subset(&live.set()));
        assert_eq!(
            live.set().difference(&history).cloned().collect::<Vec<_>>(),
            vec![partial]
        );
        // It streamed, never completed, and the turn ended interrupted…
        assert!(frames.iter().any(|frame| method_is(frame, "item/agentMessage/delta")));
        assert!(!frames.iter().any(|frame| {
            method_is(frame, "item/completed")
                && frame.line["params"]["item"]["type"] == "agentMessage"
        }));
        assert!(frames.iter().any(|frame| {
            method_is(frame, "turn/completed")
                && frame.line["params"]["turn"]["status"] == "interrupted"
        }));
        // …and the rollout keeps the abort, not the partial reply.
        assert!(records.iter().any(|record| record["payload"]["type"] == "turn_aborted"));
    }

    const COMPACT_THREAD: &str = "01a29866-c5bd-7bb0-83f5-800ea3f4d217";
    const COMPACTION: &str = "01a29866-f6b3-7f13-bf97-78afe58d48b9";

    /// Turns 1 and 2, `thread/revert{beforeTurnId: turn 2}` (a new
    /// `<thread>_<rolloutId>` segment), a compaction, turn 3.
    #[test]
    fn a_revert_segment_keeps_the_thread_ids() {
        let frames = wire("compact", "wire.ndjson");
        let live = replay(&frames, &mut LiveOrdinals::new(), 0);
        let head = rollout_of("compact", COMPACT_THREAD);
        let (thread, rollout) = rollout_name(&head);
        assert_eq!(thread, COMPACT_THREAD);
        assert_ne!(rollout, COMPACT_THREAD, "the current rollout is a revert segment");
        let history = set(history(&rollout_chain("compact", &head)));

        let reverted_turn = frames
            .iter()
            .find(|frame| method_is(frame, "thread/revert"))
            .map(|frame| str_at(&frame.line["params"], "beforeTurnId").to_owned())
            .expect("revert");
        let reverted: BTreeSet<ItemId> = live
            .set()
            .into_iter()
            .filter(|item| item.as_str().contains(&format!(":{reverted_turn}:")))
            .collect();
        assert_eq!(reverted.len(), 2, "live saw the reverted turn");
        let kept: BTreeSet<ItemId> = live.set().difference(&reverted).cloned().collect();
        assert_eq!(kept, history);
        assert_eq!(history.len(), 5);
        assert!(history.iter().any(|item| item.as_str().ends_with(&format!(":i:{COMPACTION}"))));
        assert!(history.iter().all(|item| {
            item.as_str().starts_with(&format!("{SEGMENT}:codex:{COMPACT_THREAD}:"))
                && !item.as_str().contains(&rollout)
        }));
    }

    /// Every case whose `transcript/` holds the rollouts of the threads its
    /// processes drove or read in full: each live id has its history twin,
    /// and no driver that saw its turns start needed a provisional id.
    /// (`fork-chain` names no item: its processes only page `summary` lists.)
    #[test]
    fn every_recorded_live_item_has_its_history_twin() {
        const CASES: &[&str] = &[
            "child-unload",
            "elicitation",
            "env",
            "failure",
            "fork",
            "fork-chain-b",
            "hooks-trusted",
            "permission",
            "permission-pooled",
            "provider-fallback",
            "rejoin-replay",
            "repeated-prompt",
            "resume",
            "resume-pooled",
            "shadow-x1-x7",
            "shadow-x8-deleted",
            "transplant-x3-path",
            "trust",
            "two-approvals",
        ];
        for case in CASES {
            let mut live = BTreeSet::new();
            for file in wires(case) {
                let process = replay(&wire(case, &file), &mut LiveOrdinals::new(), 0);
                assert!(process.rebinds.is_empty(), "{case}/{file}");
                live.extend(process.set());
            }
            let threads: BTreeSet<String> = rollouts(case)
                .iter()
                .map(|path| rollout_name(path).0)
                .collect();
            let mut history = BTreeSet::new();
            for thread in &threads {
                history.extend(self::history(&rollout_chain(case, &rollout_of(case, thread))));
            }
            assert!(!live.is_empty(), "{case}");
            assert!(
                live.is_subset(&history),
                "{case}: live-only {:?}",
                live.difference(&history).collect::<Vec<_>>()
            );
            assert!(!live.iter().any(|item| item.as_str().contains(":p:")), "{case}");
        }
    }

    /// Non-message native ids are the Responses refs older rollouts carry too:
    /// a tool's `function_call.call_id`, a reasoning item's `id`. Compactions
    /// and sub-agent completions exist only as `item_completed`.
    #[test]
    fn other_items_are_keyed_by_their_responses_ref() {
        let mut checked = 0;
        for case in ["child-unload", "elicitation", "env", "permission", "two-approvals"] {
            for head in rollouts(case) {
                let records = read_records(&head);
                let refs: HashSet<&str> = records
                    .iter()
                    .filter(|record| record["type"] == "response_item")
                    .filter_map(|record| {
                        let payload = &record["payload"];
                        match payload["type"].as_str()? {
                            "function_call" => payload["call_id"].as_str(),
                            "reasoning" => payload["id"].as_str(),
                            _ => None,
                        }
                    })
                    .collect();
                for (_, item_type, native) in completed_items(&records) {
                    if is_message_type(item_type)
                        || item_type == "ContextCompaction"
                        || native.starts_with("subagent-completed-")
                    {
                        continue;
                    }
                    assert!(refs.contains(native), "{case}: {item_type} {native}");
                    checked += 1;
                }
            }
        }
        assert!(checked >= 10, "{checked}");
    }
}
