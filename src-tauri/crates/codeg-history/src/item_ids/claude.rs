//! Item IDs for Claude Code (task A20a; DESIGN §2.3, §16.1, §16.9): the same
//! item gets the same ID from a live stream-json frame and from the session
//! transcript (`projects/<bucket>/<session>.jsonl`, subagents under
//! `<session>/subagents/`).
//!
//! # Format
//!
//! `<segment>:claude:<session>:<ref>`
//!
//! - `<segment>`: the conversation segment, opaque, passed in (§5B). A fork is
//!   its own conversation, so its own segment.
//! - `<session>`: the Claude session the frame or record belongs to. Live: the
//!   session the process runs, which every frame from the CLI carries as
//!   `session_id` (the frames Codeg writes carry `""`). History: the record's
//!   `sessionId`. Resume and Transplant keep it. A fork's file holds copies of
//!   the parent's records with their `uuid`s unchanged and `sessionId`
//!   rewritten to the fork's, so the session alone already keeps a fork's
//!   copies apart from the originals. Subagent frames and records carry the
//!   parent's session.
//! - `<ref>`, per item:
//!
//! | `<ref>` | item | live frame | transcript record |
//! |---|---|---|---|
//! | `u:<uuid>` | user message (prompt, steer) | the `uuid` Codeg puts on the `user` frame it writes; its `isReplay` echo, `command_lifecycle.command_uuid` and `result.user_message_uuids` repeat it | the `user` record's `uuid`; a steer the running turn took in (`priority: "next"`) has no `user` record but a `queued_command` attachment (`commandMode: "prompt"`) whose `source_uuid` is that uuid |
//! | `a:<uuid>:<index>` | text, thinking, or the API-error text | the `assistant` frame's `uuid` and the block's index in its `message.content` | the `assistant` record's `uuid` and the block's index |
//! | `t:<id>` | tool call (`tool_use`, `server_tool_use`, `mcp_tool_use`) | the block's `id`, already on its `content_block_start` | the block's `id` |
//! | `~s:<api_message_id>:<index>` | provisional: a text or thinking block still streaming | the `stream_event`'s `api_message_id` and `event.index` | never |
//!
//! Every `assistant` frame and record of 2.1.352 holds exactly one block, so
//! `<index>` is 0 there; it stays in the key for transcripts that hold more.
//! Tool calls are keyed by their `id`, not their position: it is what
//! everything about a call names (`tool_result.tool_use_id`,
//! `can_use_tool.tool_use_id`, `task_started.tool_use_id`, a subagent frame's
//! `parent_tool_use_id`), and it is known from the first stream event, so a
//! tool call never needs a rebind. A root `result` names the user messages it
//! answers in `user_message_uuids`: both a prompt and its `next` steer in one
//! result, one each for a `now` steer's two results, none for a turn the CLI
//! started itself. Each is a `u:` item.
//!
//! # Provisional IDs and `item.rebind`
//!
//! With `--include-partial-messages` a text or thinking block streams before
//! the `assistant` frame that names its `uuid`; until then its ID is
//! `~s:<api_message_id>:<index>`. That frame arrives while the block is its
//! message's only open block (after the last delta, right before the block's
//! `content_block_stop`, with the same block type). The driver then sends
//! `item.rebind` from the provisional ID to `a:<uuid>:0` ([`rebind_streamed`])
//! and routes the `content_block_stop` to the durable ID. In every recording
//! the record's `apiBlockIndex` equals the stream index the rule bound. Frames
//! that never stream (a subagent's forwarded frames, the `<synthetic>`
//! API-error message) are durable at once, as are prompts (Codeg picks the
//! uuid) and tool calls.
//!
//! # Retraction
//!
//! `abandoned_blocks{api_message_id, from_block_index}` on a `message_stop`
//! stream event drops every block of that message from that index on that has
//! not had its `assistant` frame ([`is_abandoned`]). Such a block is closed
//! `retracted` under the ID it has (`~s:…`, or `t:<id>` for a cut tool call)
//! and never gets a durable one: the transcript never holds it. Seen once, on
//! an interrupt cutting a streaming `tool_use` (`interrupted-stream`).
//!
//! # No item, no ID
//!
//! - Tool results (`tool_result`, a server tool's `*_tool_result`) update the
//!   call their `tool_use_id` names.
//! - `[Request interrupted by user]` user records are written for the model
//!   and dropped; live and history carry the same uuid anyway.
//! - `<task-notification>` user records exist only in history. Live has
//!   `system/task_notification` (it updates the background task), then a
//!   turn the CLI starts itself, whose `system/init` and `result` list no
//!   uuid.
//! - A subagent's delegated prompt (the first record of its transcript) is the
//!   `Agent` call's `input.prompt`.
//! - Titles: `ai-title` records carry no `uuid` and no frame announces them;
//!   the title is session state.
//!
//! # Subagents
//!
//! A subagent's items use the same refs (its uuids are its own). Their
//! `parent_id` is the `Agent` call: `t:<parent_tool_use_id>` live,
//! `t:<toolUseId>` from `agent-<id>.meta.json` in history. Which of them reach
//! the wire depends on the launch: with `forwardSubagentText: true` (a
//! background agent) the replies were forwarded and the delegated prompt was
//! not; without it (a foreground agent) the prompt was and the reply was not,
//! so that reply exists only in history (`transplant-c1`). Such items are
//! upserted when history is read, under the same IDs; nothing is rebound.

use codeg_protocol::agent::{AgentEvent, ItemId};

/// The provider part of every Claude item ID.
pub const PROVIDER: &str = "claude";

/// What a live stream-json frame names an item by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveRef<'a> {
    /// A `user` frame Codeg wrote (a prompt, or a steer with `priority`
    /// `next` / `now`): its `uuid`, which Codeg picks and the CLI keeps. Its
    /// `isReplay` echo names the same uuid.
    Prompt { uuid: &'a str },
    /// Block `index` of an `assistant` frame's `message.content` that is not a
    /// tool call: text, thinking, the API-error text.
    Block { uuid: &'a str, index: usize },
    /// A tool-call block (see [`is_tool_call_block`]): its `id`, on the
    /// block's `content_block_start` and on its `assistant` frame.
    ToolUse { id: &'a str },
    /// A text or thinking block still streaming: the `stream_event`'s
    /// `api_message_id` and `event.index`. Provisional.
    Streaming { api_message_id: &'a str, index: u64 },
}

impl LiveRef<'_> {
    /// Whether the ID is provisional: it is later bound to a durable one with
    /// `item.rebind` ([`rebind_streamed`]), or closed `retracted`
    /// ([`is_abandoned`]).
    pub fn is_provisional(&self) -> bool {
        matches!(self, LiveRef::Streaming { .. })
    }
}

/// What a transcript record names an item by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryRef<'a> {
    /// A `user` record holding a prompt or a `now` steer: its `uuid`.
    UserRecord { uuid: &'a str },
    /// A `queued_command` attachment with `commandMode: "prompt"`, a steer the
    /// running turn took in: its `attachment.source_uuid` (the uuid Codeg
    /// sent), not the record's own `uuid`. An attachment without
    /// `source_uuid` (older CLIs, unverified) can only be keyed as a
    /// [`HistoryRef::UserRecord`] by its own `uuid`, which no live frame names.
    QueuedCommand { source_uuid: &'a str },
    /// Block `index` of an `assistant` record's `message.content` that is not
    /// a tool call.
    Block { uuid: &'a str, index: usize },
    /// A tool-call block's `id`.
    ToolUse { id: &'a str },
}

/// The ID of the item a live frame names. `session_id` is the session the
/// process runs.
pub fn live_id(segment: &str, session_id: &str, native: LiveRef<'_>) -> ItemId {
    let reference = match native {
        LiveRef::Prompt { uuid } => format!("u:{uuid}"),
        LiveRef::Block { uuid, index } => format!("a:{uuid}:{index}"),
        LiveRef::ToolUse { id } => format!("t:{id}"),
        LiveRef::Streaming {
            api_message_id,
            index,
        } => format!("~s:{api_message_id}:{index}"),
    };
    compose(segment, session_id, &reference)
}

/// The ID of the item a transcript record names. `session_id` is the record's
/// `sessionId`.
pub fn history_id(segment: &str, session_id: &str, native: HistoryRef<'_>) -> ItemId {
    let reference = match native {
        HistoryRef::UserRecord { uuid } | HistoryRef::QueuedCommand { source_uuid: uuid } => {
            format!("u:{uuid}")
        }
        HistoryRef::Block { uuid, index } => format!("a:{uuid}:{index}"),
        HistoryRef::ToolUse { id } => format!("t:{id}"),
    };
    compose(segment, session_id, &reference)
}

fn compose(segment: &str, session_id: &str, reference: &str) -> ItemId {
    ItemId::new(format!("{segment}:{PROVIDER}:{session_id}:{reference}"))
}

/// The `item.rebind` for a streamed text or thinking block, sent when the
/// `assistant` frame for `api_message_id` arrives while stream block
/// `stream_index` is that message's only open block. The frame holds that
/// block as `message.content[content_index]`.
pub fn rebind_streamed(
    segment: &str,
    session_id: &str,
    api_message_id: &str,
    stream_index: u64,
    frame_uuid: &str,
    content_index: usize,
) -> AgentEvent {
    AgentEvent::ItemRebind {
        from: live_id(
            segment,
            session_id,
            LiveRef::Streaming {
                api_message_id,
                index: stream_index,
            },
        ),
        to: live_id(
            segment,
            session_id,
            LiveRef::Block {
                uuid: frame_uuid,
                index: content_index,
            },
        ),
    }
}

/// Whether a `message_stop` stream event's
/// `abandoned_blocks{api_message_id: abandoned_message_id, from_block_index}`
/// drops stream block `index` of message `api_message_id`. Applied to blocks
/// that have not had their `assistant` frame: they are closed `retracted`.
pub fn is_abandoned(
    abandoned_message_id: &str,
    from_block_index: u64,
    api_message_id: &str,
    index: u64,
) -> bool {
    api_message_id == abandoned_message_id && index >= from_block_index
}

/// Whether a content block `type` is a tool call, keyed by its `id`:
/// `tool_use`, `server_tool_use`, `mcp_tool_use`.
pub fn is_tool_call_block(block_type: &str) -> bool {
    block_type.ends_with("tool_use")
}

/// Whether a content block `type` is a tool's result (`tool_result`,
/// `web_search_tool_result`, `mcp_tool_result`, …): it updates the call its
/// `tool_use_id` names and has no ID of its own.
pub fn is_tool_result_block(block_type: &str) -> bool {
    block_type.ends_with("tool_result")
}

/// The proofs, against the Claude Code 2.1.352 recordings in
/// `codeg-acp/tests/recordings/claude/2.1.352/<case>/`: `wire*.ndjson` (one
/// CLI process each) and `transcript/[<label>/]projects/<bucket>/`. `live`
/// and `history` below are deliberately small stand-ins for the driver and
/// the parser, applying only the rules in the module docs.
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    const SEG: &str = "seg-1";

    /// The items one side produced.
    #[derive(Default)]
    struct Items {
        /// The items present at the end.
        ids: BTreeSet<ItemId>,
        /// Live: items closed `retracted`.
        retracted: BTreeSet<ItemId>,
        /// Live: every `item.rebind` sent, with what it bound.
        rebinds: Vec<Rebind>,
        /// A subagent's item → the tool call it nests under.
        parents: BTreeMap<ItemId, ItemId>,
        /// Live: each root `result`'s `user_message_uuids` (empty when null).
        results: Vec<Vec<String>>,
    }

    struct Rebind {
        from: ItemId,
        to: ItemId,
        api_message_id: String,
        stream_index: u64,
        frame_uuid: String,
    }

    fn case_dir(case: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("codeg-acp")
            .join("tests")
            .join("recordings")
            .join("claude")
            .join("2.1.352")
            .join(case)
    }

    /// `transcript/[<label>/]projects/<bucket>/`: each case ran in one cwd,
    /// so one bucket.
    fn bucket(case: &str, label: Option<&str>) -> PathBuf {
        let mut root = case_dir(case).join("transcript");
        if let Some(label) = label {
            root = root.join(label);
        }
        let projects = root.join("projects");
        let mut buckets: Vec<PathBuf> = std::fs::read_dir(&projects)
            .unwrap_or_else(|e| panic!("{}: {e}", projects.display()))
            .map(|entry| entry.expect("dir entry").path())
            .filter(|path| path.is_dir())
            .collect();
        assert_eq!(buckets.len(), 1, "{}", projects.display());
        buckets.remove(0)
    }

    fn transcript(case: &str, label: Option<&str>, session: &str) -> PathBuf {
        bucket(case, label).join(format!("{session}.jsonl"))
    }

    /// A wire file's frames with their direction (`c2a` / `a2c`); stderr
    /// lines are skipped.
    fn wire(case: &str, file: &str) -> Vec<(String, Value)> {
        let path = case_dir(case).join(file);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let mut frames = Vec::new();
        for line in text.lines().filter(|line| !line.is_empty()) {
            let mut entry: Value = serde_json::from_str(line).expect("wire entry");
            let frame = entry["line"].take();
            if frame.is_object() {
                frames.push((str_at(&entry, "dir").to_owned(), frame));
            }
        }
        frames
    }

    /// A transcript's records; a torn line is skipped, as the parsers do.
    fn records(path: &Path) -> Vec<Value> {
        let text = std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        text.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .collect()
    }

    fn str_at<'v>(value: &'v Value, key: &str) -> &'v str {
        value[key]
            .as_str()
            .unwrap_or_else(|| panic!("no string `{key}` in {value}"))
    }

    fn only_tool_results(frame: &Value) -> bool {
        frame["message"]["content"].as_array().is_some_and(|blocks| {
            !blocks.is_empty()
                && blocks
                    .iter()
                    .all(|block| block["type"].as_str().is_some_and(is_tool_result_block))
        })
    }

    fn is_interrupt_marker(frame: &Value) -> bool {
        const MARKERS: [&str; 2] = [
            "[Request interrupted by user]",
            "[Request interrupted by user for tool use]",
        ];
        let content = &frame["message"]["content"];
        let text = match content.as_array().map(Vec::as_slice) {
            Some([block]) if block["type"] == "text" => block["text"].as_str(),
            Some(_) => None,
            None => content.as_str(),
        };
        text.is_some_and(|text| MARKERS.contains(&text))
    }

    /// The items one CLI process's frames create, and its session.
    fn live(segment: &str, case: &str, file: &str) -> (Items, String) {
        let frames = wire(case, file);
        let sessions: BTreeSet<&str> = frames
            .iter()
            .filter(|(dir, _)| dir == "a2c")
            .filter_map(|(_, frame)| frame["session_id"].as_str())
            .filter(|session| !session.is_empty())
            .collect();
        assert_eq!(sessions.len(), 1, "{case}/{file}: one session per process");
        let session = sessions.into_iter().next().expect("session").to_owned();

        let mut items = Items::default();
        // Stream blocks whose `content_block_stop` hasn't come yet:
        // (api_message_id, index) → the ID the block has now.
        let mut open: BTreeMap<(String, u64), ItemId> = BTreeMap::new();
        for (dir, frame) in &frames {
            match (dir.as_str(), frame["type"].as_str().unwrap_or_default()) {
                ("c2a", "user") => {
                    let uuid = str_at(frame, "uuid");
                    items
                        .ids
                        .insert(live_id(segment, &session, LiveRef::Prompt { uuid }));
                }
                ("a2c", "user") if frame["isReplay"].as_bool() == Some(true) => {
                    let uuid = str_at(frame, "uuid");
                    items
                        .ids
                        .insert(live_id(segment, &session, LiveRef::Prompt { uuid }));
                }
                ("a2c", "user") => {
                    // Tool results, the interrupt marker, a delegated prompt.
                    assert!(
                        only_tool_results(frame)
                            || is_interrupt_marker(frame)
                            || frame["parent_tool_use_id"].is_string(),
                        "{case}/{file}: unexpected user frame {}",
                        frame["uuid"]
                    );
                }
                ("a2c", "stream_event") => {
                    let api_message_id = str_at(frame, "api_message_id");
                    let event = &frame["event"];
                    match event["type"].as_str() {
                        Some("content_block_start") => {
                            let index = event["index"].as_u64().expect("block index");
                            let block = &event["content_block"];
                            let native = if is_tool_call_block(str_at(block, "type")) {
                                LiveRef::ToolUse {
                                    id: str_at(block, "id"),
                                }
                            } else {
                                LiveRef::Streaming {
                                    api_message_id,
                                    index,
                                }
                            };
                            let item = live_id(segment, &session, native);
                            items.ids.insert(item.clone());
                            open.insert((api_message_id.to_owned(), index), item);
                        }
                        Some("content_block_stop") => {
                            let index = event["index"].as_u64().expect("block index");
                            open.remove(&(api_message_id.to_owned(), index));
                        }
                        _ => {}
                    }
                    let abandoned = &frame["abandoned_blocks"];
                    if abandoned.is_object() {
                        let message = str_at(abandoned, "api_message_id");
                        let from = abandoned["from_block_index"]
                            .as_u64()
                            .expect("from_block_index");
                        let dropped: Vec<(String, u64)> = open
                            .keys()
                            .filter(|(id, index)| is_abandoned(message, from, id, *index))
                            .cloned()
                            .collect();
                        for key in dropped {
                            let item = open.remove(&key).expect("open block");
                            items.ids.remove(&item);
                            items.retracted.insert(item);
                        }
                    }
                }
                ("a2c", "assistant") => {
                    let uuid = str_at(frame, "uuid");
                    let api_message_id = str_at(&frame["message"], "id");
                    let blocks = frame["message"]["content"]
                        .as_array()
                        .expect("assistant content");
                    for (index, block) in blocks.iter().enumerate() {
                        let block_type = str_at(block, "type");
                        let item = if is_tool_call_block(block_type) {
                            live_id(
                                segment,
                                &session,
                                LiveRef::ToolUse {
                                    id: str_at(block, "id"),
                                },
                            )
                        } else if is_tool_result_block(block_type) {
                            continue;
                        } else {
                            let item = live_id(segment, &session, LiveRef::Block { uuid, index });
                            let streaming: Vec<(String, u64)> = open
                                .keys()
                                .filter(|(id, _)| id == api_message_id)
                                .cloned()
                                .collect();
                            match streaming.as_slice() {
                                // Never streamed: durable at once.
                                [] => {}
                                [(_, stream_index)] => {
                                    let stream_index = *stream_index;
                                    let key = (api_message_id.to_owned(), stream_index);
                                    let from = open
                                        .insert(key, item.clone())
                                        .expect("open block");
                                    assert_eq!(
                                        rebind_streamed(
                                            segment,
                                            &session,
                                            api_message_id,
                                            stream_index,
                                            uuid,
                                            index,
                                        ),
                                        AgentEvent::ItemRebind {
                                            from: from.clone(),
                                            to: item.clone(),
                                        },
                                        "{case}/{file}: the open block of {api_message_id}"
                                    );
                                    items.ids.remove(&from);
                                    items.rebinds.push(Rebind {
                                        from,
                                        to: item.clone(),
                                        api_message_id: api_message_id.to_owned(),
                                        stream_index,
                                        frame_uuid: uuid.to_owned(),
                                    });
                                }
                                several => panic!(
                                    "{case}/{file}: {} open blocks of {api_message_id}",
                                    several.len()
                                ),
                            }
                            item
                        };
                        if let Some(parent) = frame["parent_tool_use_id"].as_str() {
                            let parent = LiveRef::ToolUse { id: parent };
                            items
                                .parents
                                .insert(item.clone(), live_id(segment, &session, parent));
                        }
                        items.ids.insert(item);
                    }
                }
                ("a2c", "result") => {
                    let uuids: Vec<String> = frame["user_message_uuids"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                    items.results.push(uuids);
                }
                _ => {}
            }
        }
        assert!(open.is_empty(), "{case}/{file}: a stream block never ended");
        (items, session)
    }

    /// The items one transcript file holds. `parent` is the tool call a
    /// subagent's transcript nests under.
    fn history(segment: &str, path: &Path, parent: Option<&str>) -> Items {
        let mut items = Items::default();
        for record in records(path) {
            match record["type"].as_str() {
                Some("user") => {
                    let notification = record["message"]["content"]
                        .as_str()
                        .is_some_and(|text| text.trim_start().starts_with("<task-notification>"));
                    let no_item = record["isMeta"].as_bool() == Some(true)
                        || record["isSidechain"].as_bool() == Some(true)
                        || only_tool_results(&record)
                        || is_interrupt_marker(&record)
                        || notification;
                    if !no_item {
                        let native = HistoryRef::UserRecord {
                            uuid: str_at(&record, "uuid"),
                        };
                        items
                            .ids
                            .insert(history_id(segment, str_at(&record, "sessionId"), native));
                    }
                }
                Some("attachment") => {
                    let attachment = &record["attachment"];
                    if attachment["type"] == "queued_command"
                        && attachment["commandMode"] == "prompt"
                        && record["isMeta"].as_bool() != Some(true)
                    {
                        let native = HistoryRef::QueuedCommand {
                            source_uuid: str_at(attachment, "source_uuid"),
                        };
                        items
                            .ids
                            .insert(history_id(segment, str_at(&record, "sessionId"), native));
                    }
                }
                Some("assistant") => {
                    let session = str_at(&record, "sessionId");
                    let uuid = str_at(&record, "uuid");
                    let blocks = record["message"]["content"]
                        .as_array()
                        .map(Vec::as_slice)
                        .unwrap_or_default();
                    for (index, block) in blocks.iter().enumerate() {
                        let block_type = str_at(block, "type");
                        let native = if is_tool_call_block(block_type) {
                            HistoryRef::ToolUse {
                                id: str_at(block, "id"),
                            }
                        } else if is_tool_result_block(block_type) {
                            continue;
                        } else {
                            HistoryRef::Block { uuid, index }
                        };
                        let item = history_id(segment, session, native);
                        if let Some(parent) = parent {
                            let parent = HistoryRef::ToolUse { id: parent };
                            items
                                .parents
                                .insert(item.clone(), history_id(segment, session, parent));
                        }
                        items.ids.insert(item);
                    }
                }
                _ => {}
            }
        }
        items
    }

    /// A session's subagent transcripts (`<session>/subagents/agent-<id>.jsonl`),
    /// each nested under the tool call its `.meta.json` names.
    fn subagents(segment: &str, bucket: &Path, session: &str) -> Items {
        let dir = bucket.join(session).join("subagents");
        let mut metas: Vec<PathBuf> = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
            .map(|entry| entry.expect("dir entry").path())
            .filter(|path| path.to_string_lossy().ends_with(".meta.json"))
            .collect();
        metas.sort();
        let mut items = Items::default();
        for meta in metas {
            let text = std::fs::read_to_string(&meta)
                .unwrap_or_else(|e| panic!("{}: {e}", meta.display()));
            let meta_json: Value = serde_json::from_str(&text).expect("subagent meta");
            let stem = meta
                .to_string_lossy()
                .trim_end_matches(".meta.json")
                .to_owned();
            let child = history(
                segment,
                Path::new(&format!("{stem}.jsonl")),
                Some(str_at(&meta_json, "toolUseId")),
            );
            items.ids.extend(child.ids);
            items.parents.extend(child.parents);
        }
        items
    }

    #[test]
    fn formats_each_reference() {
        let id = |native| live_id("seg", "s1", native);
        assert_eq!(id(LiveRef::Prompt { uuid: "u1" }).as_str(), "seg:claude:s1:u:u1");
        assert_eq!(
            id(LiveRef::Block { uuid: "m1", index: 2 }).as_str(),
            "seg:claude:s1:a:m1:2"
        );
        assert_eq!(
            id(LiveRef::ToolUse { id: "toolu_1" }).as_str(),
            "seg:claude:s1:t:toolu_1"
        );
        assert_eq!(
            id(LiveRef::Streaming {
                api_message_id: "msg_1",
                index: 3
            })
            .as_str(),
            "seg:claude:s1:~s:msg_1:3"
        );
        for native in [
            HistoryRef::UserRecord { uuid: "u1" },
            HistoryRef::QueuedCommand { source_uuid: "u1" },
        ] {
            assert_eq!(
                history_id("seg", "s1", native),
                id(LiveRef::Prompt { uuid: "u1" })
            );
        }
        assert_eq!(
            history_id("seg", "s1", HistoryRef::Block { uuid: "m1", index: 2 }),
            id(LiveRef::Block { uuid: "m1", index: 2 })
        );
        assert_eq!(
            history_id("seg", "s1", HistoryRef::ToolUse { id: "toolu_1" }),
            id(LiveRef::ToolUse { id: "toolu_1" })
        );
        assert!(LiveRef::Streaming {
            api_message_id: "msg_1",
            index: 0
        }
        .is_provisional());
        assert!(!LiveRef::ToolUse { id: "toolu_1" }.is_provisional());
        assert!(is_tool_call_block("server_tool_use") && !is_tool_call_block("text"));
        assert!(is_tool_result_block("web_search_tool_result"));
        assert!(is_abandoned("msg_1", 1, "msg_1", 2));
        assert!(!is_abandoned("msg_1", 1, "msg_1", 0));
        assert!(!is_abandoned("msg_1", 0, "msg_2", 0));
    }

    #[test]
    fn resume_keeps_every_id() {
        let (first, session) = live(SEG, "resume", "wire.setup.ndjson");
        let (resumed, resumed_session) = live(SEG, "resume", "wire.ndjson");
        assert_eq!(resumed_session, session, "--resume keeps the session id");
        let stored = history(SEG, &transcript("resume", None, &session), None);
        assert_eq!(&first.ids | &resumed.ids, stored.ids);
        assert_eq!(stored.ids.len(), 4, "two prompts, two replies");
        assert!(first.ids.is_disjoint(&resumed.ids));
    }

    #[test]
    fn fork_keeps_uuids_under_its_own_session_and_segment() {
        let (parent_live, parent) = live("seg-parent", "fork", "wire.setup.ndjson");
        let (fork_live, fork) = live("seg-fork", "fork", "wire.ndjson");
        assert_ne!(parent, fork);
        let parent_file = transcript("fork", None, &parent);
        let fork_file = transcript("fork", None, &fork);

        // The fork's file holds the parent's prompt and reply with their uuids.
        let uuids = |path: &Path| -> BTreeSet<String> {
            records(path)
                .iter()
                .filter(|record| record["type"] == "user" || record["type"] == "assistant")
                .map(|record| str_at(record, "uuid").to_owned())
                .collect()
        };
        let parent_uuids = uuids(&parent_file);
        assert_eq!(parent_uuids.len(), 2);
        assert!(parent_uuids.is_subset(&uuids(&fork_file)));

        let parent_stored = history("seg-parent", &parent_file, None);
        let fork_stored = history("seg-fork", &fork_file, None);
        assert_eq!(parent_live.ids, parent_stored.ids);
        assert!(fork_live.ids.is_subset(&fork_stored.ids));
        assert_eq!(
            fork_stored.ids.len() - fork_live.ids.len(),
            2,
            "the copied prompt and reply come from the file only"
        );
        assert!(parent_stored.ids.is_disjoint(&fork_stored.ids));
        // Under one segment the fork's session still keeps the copies apart.
        let fork_under_parent_segment = history("seg-parent", &fork_file, None);
        assert!(parent_stored.ids.is_disjoint(&fork_under_parent_segment.ids));
    }

    #[test]
    fn repeated_prompt_ids_never_collide() {
        let (sent, session) = live(SEG, "repeated-prompt", "wire.ndjson");
        let path = transcript("repeated-prompt", None, &session);
        let stored = history(SEG, &path, None);
        assert_eq!(sent.ids, stored.ids);
        assert_eq!(stored.ids.len(), 4, "two prompts, two replies");
        // The same text twice: only the uuids Codeg picked tell them apart.
        let prompts: Vec<Value> = records(&path)
            .into_iter()
            .filter(|record| record["type"] == "user")
            .collect();
        assert_eq!(prompts.len(), 2);
        assert_eq!(prompts[0]["message"], prompts[1]["message"]);
        assert_eq!(sent.rebinds.len(), 2, "each reply streamed, then was bound");
    }

    #[test]
    fn interrupted_stream_retracts_the_abandoned_block() {
        let (sent, session) = live(SEG, "interrupted-stream", "wire.ndjson");
        let path = transcript("interrupted-stream", None, &session);
        let stored = history(SEG, &path, None);
        // The interrupt cut a streaming Bash call: `abandoned_blocks` lists it,
        // no `assistant` frame or record ever holds it.
        let cut = live_id(
            SEG,
            &session,
            LiveRef::ToolUse {
                id: "toolu_016mU5pY8MXLP36TdwtRjZGo",
            },
        );
        assert_eq!(sent.retracted, BTreeSet::from([cut.clone()]));
        assert!(!stored.ids.contains(&cut));
        assert_eq!(sent.ids, stored.ids);
        // The interrupt marker is no item, but has one uuid on both sides.
        let marker_live: Vec<String> = wire("interrupted-stream", "wire.ndjson")
            .iter()
            .filter(|(dir, frame)| {
                dir == "a2c" && frame["type"] == "user" && is_interrupt_marker(frame)
            })
            .map(|(_, frame)| str_at(frame, "uuid").to_owned())
            .collect();
        let marker_stored: Vec<String> = records(&path)
            .iter()
            .filter(|record| record["type"] == "user" && is_interrupt_marker(record))
            .map(|record| str_at(record, "uuid").to_owned())
            .collect();
        assert_eq!(marker_live.len(), 1);
        assert_eq!(marker_live, marker_stored);
    }

    #[test]
    fn steer_results_name_user_items() {
        for case in ["steer", "steer-now"] {
            let (sent, session) = live(SEG, case, "wire.ndjson");
            let stored = history(SEG, &transcript(case, None, &session), None);
            assert_eq!(sent.ids, stored.ids, "{case}");
            for uuid in sent.results.iter().flatten() {
                let prompt = live_id(SEG, &session, LiveRef::Prompt { uuid: uuid.as_str() });
                assert!(stored.ids.contains(&prompt), "{case}: a result names {uuid}");
            }
        }

        // `next`: one result lists the prompt and the steer. The steer has no
        // `user` record, only the `queued_command` attachment.
        let (sent, session) = live(SEG, "steer", "wire.ndjson");
        assert_eq!(sent.results.len(), 1);
        assert_eq!(sent.results[0].len(), 2);
        let steer = sent.results[0][1].as_str();
        let stored = records(&transcript("steer", None, &session));
        assert!(!stored
            .iter()
            .any(|record| record["type"] == "user" && record["uuid"] == steer));
        assert!(stored
            .iter()
            .any(|record| record["attachment"]["source_uuid"] == steer));

        // `now`: an intermediate result for the prompt, then one for the steer.
        let (sent, _) = live(SEG, "steer-now", "wire.ndjson");
        assert_eq!(sent.results.len(), 2);
        assert!(sent.results.iter().all(|uuids| uuids.len() == 1));
    }

    #[test]
    fn subagent_items_nest_under_the_agent_call() {
        let (sent, session) = live(SEG, "subagent", "wire.ndjson");
        let dir = bucket("subagent", None);
        let root = history(SEG, &dir.join(format!("{session}.jsonl")), None);
        let children = subagents(SEG, &dir, &session);
        assert_eq!(sent.ids, &root.ids | &children.ids);
        assert_eq!(sent.parents, children.parents);
        let agent_call = live_id(
            SEG,
            &session,
            LiveRef::ToolUse {
                id: "toolu_01Fom5299eYRS9pm8o6DNUrc",
            },
        );
        assert!(root.ids.contains(&agent_call));
        assert_eq!(children.parents.len(), 2, "the forwarded thinking and text");
        assert!(children.parents.values().all(|parent| *parent == agent_call));

        // `task_notification.report_message_uuids` names the child's reply.
        let reports: Vec<String> = wire("subagent", "wire.ndjson")
            .iter()
            .filter(|(_, frame)| frame["subtype"] == "task_notification")
            .filter_map(|(_, frame)| frame["report_message_uuids"].as_array())
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        assert_eq!(reports.len(), 1);
        for uuid in &reports {
            let reply = live_id(SEG, &session, LiveRef::Block { uuid, index: 0 });
            assert!(children.ids.contains(&reply));
        }
        // The root result came while the child ran; the turn the CLI then
        // started itself lists no uuid.
        assert_eq!(sent.results.len(), 2);
        assert!(sent.results[1].is_empty());
    }

    #[test]
    fn transplant_keeps_ids_and_unforwarded_child_replies_are_history_only() {
        let (in_a, session) = live(SEG, "transplant-c1", "wire.setup.ndjson");
        let (in_b, session_b) = live(SEG, "transplant-c1", "wire.ndjson");
        assert_eq!(session, session_b, "B resumed A's session");
        let bucket_b = bucket("transplant-c1", Some("B"));
        let root = history(SEG, &bucket_b.join(format!("{session}.jsonl")), None);
        let children = subagents(SEG, &bucket_b, &session);
        assert_eq!(&in_a.ids | &in_b.ids, root.ids);
        // Without `forwardSubagentText` the delegated prompt reached the wire
        // (no item) and the child's reply did not.
        assert!(in_a.parents.is_empty());
        assert_eq!(children.ids.len(), 1);
        assert!(children.ids.is_disjoint(&in_a.ids));
        let agent_call = live_id(
            SEG,
            &session,
            LiveRef::ToolUse {
                id: "toolu_014KHUUNiCw9YwUrZtopHfBC",
            },
        );
        assert!(in_a.ids.contains(&agent_call));
        assert!(children.parents.values().all(|parent| *parent == agent_call));
    }

    #[test]
    fn titles_have_no_item() {
        for (file, label) in [
            ("wire.ndjson", "nonessential-default"),
            ("wire.nonessential-off.ndjson", "nonessential-off"),
        ] {
            let (sent, session) = live(SEG, "title", file);
            let path = transcript("title", Some(label), &session);
            let stored = records(&path);
            let titles: Vec<&Value> = stored
                .iter()
                .filter(|record| record["type"] == "ai-title")
                .collect();
            assert!(!titles.is_empty(), "{label}: the CLI wrote a title");
            assert!(
                titles.iter().all(|record| record["uuid"].is_null()),
                "{label}: a title record has no uuid to key an item by"
            );
            assert_eq!(sent.ids, history(SEG, &path, None).ids, "{label}");
        }
    }

    #[test]
    fn streamed_blocks_bind_to_the_record_holding_them() {
        // 2.1.352 records carry `apiBlockIndex`: an independent witness that
        // the open-block rule bound each stream block to the right record.
        for (case, file, label) in [
            ("narration", "wire.ndjson", None),
            ("transplant-c1", "wire.setup.ndjson", Some("A")),
            ("subagent", "wire.ndjson", None),
        ] {
            let (sent, session) = live(SEG, case, file);
            let assistants: BTreeMap<String, Value> =
                records(&transcript(case, label, &session))
                    .into_iter()
                    .filter(|record| record["type"] == "assistant")
                    .map(|record| (str_at(&record, "uuid").to_owned(), record))
                    .collect();
            assert!(!sent.rebinds.is_empty(), "{case}");
            for rebind in &sent.rebinds {
                let record = &assistants[&rebind.frame_uuid];
                assert_eq!(record["message"]["id"], rebind.api_message_id.as_str());
                assert_eq!(record["apiBlockIndex"], rebind.stream_index);
                let streaming = LiveRef::Streaming {
                    api_message_id: &rebind.api_message_id,
                    index: rebind.stream_index,
                };
                assert_eq!(rebind.from, live_id(SEG, &session, streaming));
                let block = LiveRef::Block {
                    uuid: &rebind.frame_uuid,
                    index: 0,
                };
                assert_eq!(rebind.to, live_id(SEG, &session, block));
            }
            assert!(
                sent.ids.iter().all(|id| !id.as_str().contains(":~s:")),
                "{case}: no provisional ID outlives its block"
            );
        }

        // The `<synthetic>` API-error message never streams: durable at once.
        let (sent, session) = live(SEG, "failure", "wire.ndjson");
        assert!(sent.rebinds.is_empty());
        assert_eq!(
            sent.ids,
            history(SEG, &transcript("failure", None, &session), None).ids
        );
    }
}
