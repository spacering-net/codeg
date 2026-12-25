//! Item IDs for Pi (task A20c): the same logical item gets the same [`ItemId`]
//! whether the driver sees it live (`pi --mode rpc` frames) or a parser reads
//! it from the session file (DESIGN §2.3, §16.1, §16.9). Proven against the
//! P6c recordings (`codeg-acp/tests/recordings/pi/{1.10.0,1.5.1}`), see the
//! tests.
//!
//! # Format
//!
//! ```text
//! durable      <segment>:pi:<session>:<entry>[:<part>]
//! provisional  <segment>:pi:<session>:~<live ref>[:<part>]
//! ```
//!
//! - `<segment>`: the transcript segment, opaque, passed in.
//! - `<session>`: the session file's header `id`, which is `get_state.sessionId`
//!   live. A file without a header goes by the uuid its name ends with, as
//!   `parsers::pi` lists it. Entry ids alone are not unique: a fork (RPC
//!   `fork`, or `--fork <file> --session-id <uuid>`) copies its parent's
//!   entries into a file with a new header id and keeps their entry ids
//!   (`fork` recordings). The header id and not the path: a Transplant copies
//!   the file into another history group with the same header id and the same
//!   entry ids (`p1-other-agent-dir`), and a move must not duplicate the
//!   transcript (§5B).
//! - `<entry>`: the entry's `id` (8 hex digits, a UUID when Pi's short ids
//!   collide). An entry without one (session format v1, before Pi kept a
//!   tree) is `#<n>`: its position among the file's records, counting the
//!   lines that parse as JSON objects, in order, without the `type:"session"`
//!   header. That is the order Pi keeps them in (`parseSessionEntries`,
//!   `_buildIndex`), see [`entry_refs`].
//! - `<part>` ([`Part`]): nothing when the entry is the item; the index into an
//!   assistant message's `content` of the block that is the item (one message
//!   can hold thinking, text and tool calls at once); `error` for the failure
//!   an assistant message settled with.
//! - `<live ref>` ([`LiveRef`]): `<role>@<message.timestamp>`,
//!   `bash@<request id>` or `compaction@<n>`. `~` never starts an entry id or
//!   a position, so a provisional ID never equals a durable one.
//!
//! # What is an item
//!
//! Live and history apply the same rule:
//!
//! - `message` entries, by `message.role`:
//!   - `user`: one item, the whole message.
//!   - `assistant`: [`assistant_parts`]: one item per content block that holds
//!     something (non-empty `text` or `thinking`, every `toolCall`), then an
//!     `error` item when it settled with `stopReason:"error"`. `aborted` is never
//!     a failure, even with an `errorMessage`, so the empty message Pi appends
//!     after a stop during a tool call (`content:[]`, `stopReason:"aborted"`,
//!     §16.9) is no item at all.
//!   - `toolResult`: no item. It completes the tool call it answers: the block
//!     of the nearest assistant message before it whose `toolCall.id` is its
//!     `toolCallId` ([`tool_call_part`]). Live, `tool_execution_*` frames update
//!     the same item by `toolCallId`.
//!   - `bashExecution`: one item, a `bash` call with its output.
//!   - `system`: no item (the system prompt Pi records before a run's first
//!     request).
//! - `compaction` and `branch_summary`: one item each; `custom_message`: one
//!   item when `display` is true.
//! - Anything else (`model_change`, `thinking_level_change`, `session_info`,
//!   `label`, `custom`, `context_edit`, …): no item.
//!
//! An automatic retry keeps the failed attempt in the file (a `context_edit`
//! entry only hides it from the model), so its items stay, live and history.
//!
//! Live, a content block's item opens at the first frame that shows it holds
//! something ([`streamed_part`]: a `text_delta` / `thinking_delta` with text, or
//! `toolcall_start`), never at a bare `text_start` / `thinking_start`. Models
//! with reasoning open an empty thinking block at index 0 that stays empty
//! (`interrupted-stream`), and history has no item for it either. At
//! `message_end` the driver reconciles the message's items with
//! [`assistant_parts`] of the final message, which an extension's
//! `message_end` handler may have replaced: open items it lacks are retracted,
//! parts that were never opened are added.
//!
//! A user message opens at Pi's `message_start`, not when Codeg sends
//! `prompt`: an extension command answers `disposition:"handled"` and records
//! nothing (`extension`), a busy prompt is `queued` and recorded only when Pi
//! delivers it, never if `clear_queue` drops it (`streaming-behavior`), and
//! Pi records the text it delivers, which extensions and templates may have
//! rewritten.
//!
//! # Provisional IDs and `item.rebind`
//!
//! Live frames never carry the entry id. Pi appends the entry when the message
//! ends (`appendMessage(event.message)` right after it emits `message_end`,
//! `agent-session.js`), so every live item starts provisional:
//!
//! | live item | live ref, from | durable once |
//! |---|---|---|
//! | user / assistant / custom message | `role`, `timestamp` of the `message_start` message | its `message_end` |
//! | RPC `bash` run | the request id | its `bash` response; while a run streams Pi holds the record until the run ends (`agent_settled`) |
//! | compaction | the count of `compaction_start`s before it in the process | `compaction_end` with a `result` |
//!
//! After that event the driver reads the entries, preferably with
//! `get_entries` (1.5.1+; `since: <last bound entry id>` keeps it short): Pi
//! writes nothing to the file until the session has a user or assistant
//! message, so a `bash` run in a new session is not in the file yet. Or it
//! reads the file named by `get_state.sessionFile`. It finds the entry with
//! [`find_entry`] ([`EntryMatch`]) and publishes `item.rebind{from:
//! live_id(..), to: history_id(..)}` for each part it opened. Entries that
//! arrive in an `entry_appended` frame (a compaction or custom message an
//! extension adds at a turn boundary) carry their id and are durable at once.
//!
//! When the process ends without the closing frame, the driver binds what is
//! still open from the file: closing stdin mid-stream stops every frame (no
//! `message_end`, no `agent_end`), yet Pi persists the partial message as
//! `aborted` (`shutdown-mid-stream`), and after a stop during a tool the
//! result and the empty aborted message exist only in the file
//! (`shutdown-during-tool`). A provisional item with no entry by then (the
//! process was killed before Pi wrote it, a compaction that failed) is
//! retracted (`item.close{retracted}`, §16.1).
//!
//! An old v1 file keeps its `#<n>` IDs only until Pi opens it: Pi then gives
//! every record a fresh random id, keeps them in the same order, and rewrites
//! the file (`migrateV1ToV2`, `_rewriteFile`). After resuming such a session
//! the driver rebinds `#<n>` to [`migrated_entry`] for every item it holds.

use std::fmt;

use codeg_protocol::agent::ItemId;
use serde_json::Value;

/// The provider namespace in an item ID.
const PROVIDER: &str = "pi";

/// Starts the entry slot of a provisional ID.
const PROVISIONAL: char = '~';

/// The durable reference to a persisted entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EntryRef {
    /// The entry's own `id`.
    Id(String),
    /// A v1 entry without an `id`: its position among its file's records
    /// (see [`entry_refs`]).
    Position(usize),
}

impl EntryRef {
    /// The reference of `record`, the `position`-th record of its file.
    pub fn of(record: &Value, position: usize) -> Self {
        match str_field(record, "id").filter(|id| !id.is_empty()) {
            Some(id) => Self::Id(id.to_owned()),
            None => Self::Position(position),
        }
    }
}

impl fmt::Display for EntryRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id(id) => f.write_str(id),
            Self::Position(position) => write!(f, "#{position}"),
        }
    }
}

/// Which item of an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Part {
    /// The entry is the item: a user message, a `bashExecution` run, a
    /// `compaction`, a `branch_summary`, a `custom_message`.
    Whole,
    /// Block `index` of an assistant message's `content`.
    Content(usize),
    /// The failure an assistant message settled with (`stopReason:"error"`).
    Error,
}

/// What live frames know about an item before Pi persists its entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LiveRef<'a> {
    /// A message (`message_start` / `message_update` / `message_end`): its
    /// role and `timestamp` (milliseconds, set when Pi created the message and
    /// persisted unchanged).
    Message { role: &'a str, timestamp: i64 },
    /// An RPC `bash` run: the request id Codeg sent it with.
    Bash { request_id: &'a str },
    /// A compaction: how many compactions the process started before it.
    Compaction { ordinal: u32 },
}

impl<'a> LiveRef<'a> {
    /// The live ref of a message frame's `message`, or `None` without a role
    /// or a timestamp.
    pub fn of_message(message: &'a Value) -> Option<Self> {
        Some(Self::Message {
            role: str_field(message, "role")?,
            timestamp: message.get("timestamp")?.as_i64()?,
        })
    }
}

impl fmt::Display for LiveRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message { role, timestamp } => write!(f, "{role}@{timestamp}"),
            Self::Bash { request_id } => write!(f, "bash@{request_id}"),
            Self::Compaction { ordinal } => write!(f, "compaction@{ordinal}"),
        }
    }
}

/// The ID of a persisted item: `session` is the file's header `id`, `entry`
/// comes from [`entry_refs`] (or [`find_entry`] for a live item).
pub fn history_id(segment: &str, session: &str, entry: &EntryRef, part: Part) -> ItemId {
    ItemId::new(format!(
        "{segment}:{PROVIDER}:{session}:{entry}{}",
        part_suffix(part)
    ))
}

/// The provisional ID of a live item, until its entry is known (module docs).
pub fn live_id(segment: &str, session: &str, live: LiveRef<'_>, part: Part) -> ItemId {
    ItemId::new(format!(
        "{segment}:{PROVIDER}:{session}:{PROVISIONAL}{live}{}",
        part_suffix(part)
    ))
}

fn part_suffix(part: Part) -> String {
    match part {
        Part::Whole => String::new(),
        Part::Content(index) => format!(":{index}"),
        Part::Error => ":error".to_owned(),
    }
}

/// The items an assistant message is, in order: one per content block that
/// holds something (non-empty `text`, non-empty `thinking`, every
/// `toolCall`), then [`Part::Error`] when it settled with
/// `stopReason:"error"`. An aborted message is never a failure, so the empty
/// one Pi appends after a stop during a tool call is no item (§16.9).
pub fn assistant_parts(message: &Value) -> Vec<Part> {
    let mut parts: Vec<Part> = message
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(_, block)| block_is_item(block))
        .map(|(index, _)| Part::Content(index))
        .collect();
    if str_field(message, "stopReason") == Some("error") {
        parts.push(Part::Error);
    }
    parts
}

/// Whether an assistant content block is an item. Thinking reads `thinking`,
/// then `text`, like `parsers::pi`.
fn block_is_item(block: &Value) -> bool {
    match str_field(block, "type") {
        Some("text") => str_field(block, "text").is_some_and(|text| !text.is_empty()),
        Some("thinking") => str_field(block, "thinking")
            .or_else(|| str_field(block, "text"))
            .is_some_and(|text| !text.is_empty()),
        Some("toolCall") => true,
        _ => false,
    }
}

/// The block a `message_update.assistantMessageEvent` shows to be an item, if
/// it shows one: a `text_delta` / `thinking_delta` with text, a `*_end` with
/// content, any `toolcall_*`. A bare `text_start` / `thinking_start` shows
/// nothing, since the block may stay empty.
pub fn streamed_part(event: &Value) -> Option<Part> {
    let index = usize::try_from(event.get("contentIndex")?.as_u64()?).ok()?;
    let has_text = |key: &str| str_field(event, key).is_some_and(|text| !text.is_empty());
    let shows = match str_field(event, "type")? {
        "text_delta" | "thinking_delta" => has_text("delta"),
        "text_end" | "thinking_end" => has_text("content"),
        "toolcall_start" | "toolcall_delta" | "toolcall_end" => true,
        _ => false,
    };
    shows.then_some(Part::Content(index))
}

/// The part of `assistant` (a message) holding the `toolCall` whose id is
/// `tool_call_id`: the item a `toolResult` and the `tool_execution_*` frames
/// for that id update.
pub fn tool_call_part(assistant: &Value, tool_call_id: &str) -> Option<Part> {
    assistant
        .get("content")?
        .as_array()?
        .iter()
        .position(|block| {
            str_field(block, "type") == Some("toolCall")
                && str_field(block, "id") == Some(tool_call_id)
        })
        .map(Part::Content)
}

/// Each record of a session file that is an entry, with its reference.
///
/// `records` are the file's lines that parse as JSON, in order (blank and torn
/// lines dropped, as Pi drops them), or the `entries` of a `get_entries`
/// answer: the same records without the header. Headers (`type:"session"`)
/// and anything that is not an object are skipped and not counted, so a
/// position is the same for both.
pub fn entry_refs(records: &[Value]) -> impl Iterator<Item = (EntryRef, &Value)> {
    records
        .iter()
        .filter(|record| record.is_object() && str_field(record, "type") != Some("session"))
        .enumerate()
        .map(|(position, record)| (EntryRef::of(record, position), record))
}

/// How a live item finds the entry Pi persisted for it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EntryMatch<'a> {
    /// A message Pi persists as a `message` entry (`user`, `assistant`,
    /// `toolResult`, `system`): the same role and `timestamp`. Pi appends the
    /// very object it emitted.
    Message { role: &'a str, timestamp: i64 },
    /// A `custom` message: Pi persists it as a `custom_message` entry, which
    /// keeps no timestamp, so it is found by `customType` and `content`.
    Custom {
        custom_type: &'a str,
        content: &'a Value,
    },
    /// An RPC `bash` run, persisted as a `bashExecution` message: the command
    /// sent and the response's `output` and `exitCode`.
    Bash {
        command: &'a str,
        output: &'a str,
        exit_code: Option<i64>,
    },
    /// A compaction: `firstKeptEntryId` and `summary` of the
    /// `compaction_end.result` (or the `compact` response).
    Compaction {
        first_kept_entry_id: &'a str,
        summary: &'a str,
    },
}

impl<'a> EntryMatch<'a> {
    /// The match for a message frame's `message` (`message_end`, or the
    /// `message_start` when the process ended before it).
    pub fn of_message(message: &'a Value) -> Option<Self> {
        let role = str_field(message, "role")?;
        if role == "custom" {
            return Some(Self::Custom {
                custom_type: str_field(message, "customType")?,
                content: message.get("content")?,
            });
        }
        Some(Self::Message {
            role,
            timestamp: message.get("timestamp")?.as_i64()?,
        })
    }

    fn matches(&self, record: &Value) -> bool {
        let kind = str_field(record, "type");
        match *self {
            Self::Message { role, timestamp } => {
                kind == Some("message")
                    && record.get("message").is_some_and(|message| {
                        str_field(message, "role") == Some(role)
                            && message.get("timestamp").and_then(Value::as_i64) == Some(timestamp)
                    })
            }
            Self::Custom {
                custom_type,
                content,
            } => {
                kind == Some("custom_message")
                    && str_field(record, "customType") == Some(custom_type)
                    && record.get("content") == Some(content)
            }
            Self::Bash {
                command,
                output,
                exit_code,
            } => {
                kind == Some("message")
                    && record.get("message").is_some_and(|run| {
                        str_field(run, "role") == Some("bashExecution")
                            && str_field(run, "command") == Some(command)
                            && str_field(run, "output") == Some(output)
                            && run.get("exitCode").and_then(Value::as_i64) == exit_code
                    })
            }
            Self::Compaction {
                first_kept_entry_id,
                summary,
            } => {
                kind == Some("compaction")
                    && str_field(record, "firstKeptEntryId") == Some(first_kept_entry_id)
                    && str_field(record, "summary") == Some(summary)
            }
        }
    }
}

/// The entry Pi persisted for a live item: the oldest of `entries` (see
/// [`entry_refs`]) that `want` matches and `taken` does not claim. `taken`
/// answers whether the reducer already holds an item of that entry, so binding
/// a session's live items in the order they came gives each its own entry
/// even when two share a key (two identical `bash` runs Pi wrote at the end of
/// a run).
pub fn find_entry(
    entries: &[Value],
    want: &EntryMatch<'_>,
    mut taken: impl FnMut(&EntryRef) -> bool,
) -> Option<EntryRef> {
    entry_refs(entries)
        .filter(|(_, record)| want.matches(record))
        .map(|(entry, _)| entry)
        .find(|entry| !taken(entry))
}

/// The entry `#position` of a v1 file names after Pi migrated the file: the
/// record at the same position of the rewritten file (`rewritten` read like
/// [`entry_refs`]' `records`).
pub fn migrated_entry(rewritten: &[Value], position: usize) -> Option<EntryRef> {
    entry_refs(rewritten).nth(position).map(|(entry, _)| entry)
}

fn str_field<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    //! Each test reads a recorded case both ways: the wire as the driver sees
    //! it (the live rules above, bound to entries with `find_entry`) and the
    //! session file as a parser reads it, and compares the IDs.

    use super::*;
    use serde_json::json;
    use std::collections::{HashMap, HashSet};
    use std::fs;
    use std::path::{Path, PathBuf};

    const SEGMENT: &str = "seg";

    /// `codeg-acp/tests/recordings/pi/<rel>`.
    fn recording(rel: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../codeg-acp/tests/recordings/pi")
            .join(rel)
    }

    fn json_lines(path: &Path) -> Vec<Value> {
        let text = fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        parse_lines(&text)
    }

    /// Lines as JSON, blank and unparsable ones dropped, the way Pi reads a
    /// session file.
    fn parse_lines(text: &str) -> Vec<Value> {
        text.lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    /// The records `{seq, ts_ms, dir, line}` of `<case>/<file>`.
    fn wire(case: &str, file: &str) -> Vec<Value> {
        json_lines(&recording(case).join(file))
    }

    /// The `sessionId` of every `get_state` answer, in order.
    fn sessions(frames: &[Value]) -> Vec<String> {
        frames
            .iter()
            .map(|frame| &frame["line"])
            .filter(|line| line["type"] == "response" && line["command"] == "get_state")
            .filter_map(|line| line["data"]["sessionId"].as_str())
            .map(str::to_owned)
            .collect()
    }

    /// The session file of `session` in `recordings/pi/<dir>`.
    fn transcript(dir: &str, session: &str) -> Vec<Value> {
        let dir = recording(dir);
        let suffix = format!("_{session}.jsonl");
        let path = fs::read_dir(&dir)
            .unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(&suffix))
            })
            .unwrap_or_else(|| panic!("no *{suffix} in {}", dir.display()));
        json_lines(&path)
    }

    fn header_id(records: &[Value]) -> &str {
        records
            .iter()
            .find(|record| record["type"] == "session")
            .and_then(|header| header["id"].as_str())
            .expect("a session header")
    }

    /// One live item as the driver holds it until Pi persists its entry.
    struct LiveItem<'w> {
        live: LiveRef<'w>,
        part: Part,
        want: EntryMatch<'w>,
    }

    /// One process's stdout read with the live rules (module docs).
    #[derive(Default)]
    struct Live<'w> {
        items: Vec<LiveItem<'w>>,
        /// Each `toolResult` message: its tool call id and the item it updates.
        results: Vec<(&'w str, LiveRef<'w>, Part)>,
    }

    fn live(frames: &[Value]) -> Live<'_> {
        let mut live = Live::default();
        // The assistant message being streamed: its `message_start` message
        // and the parts opened so far.
        let mut streaming: Option<(&Value, Vec<Part>)> = None;
        let mut calls: HashMap<&str, (LiveRef<'_>, Part)> = HashMap::new();
        let mut bash: HashMap<&str, &str> = HashMap::new();
        let mut compactions = 0;
        let mut compacting = None;
        for frame in frames {
            let line = &frame["line"];
            let kind = line["type"].as_str().unwrap_or_default();
            if frame["dir"] == "c2a" {
                if kind == "bash" {
                    let command = line["command"].as_str().expect("a command");
                    bash.insert(line["id"].as_str().expect("a request id"), command);
                }
                continue;
            }
            if frame["dir"] != "a2c" {
                continue;
            }
            match kind {
                "message_start" => {
                    let message = &line["message"];
                    let whole = || LiveItem {
                        live: LiveRef::of_message(message).expect("role and timestamp"),
                        part: Part::Whole,
                        want: EntryMatch::of_message(message).expect("a message"),
                    };
                    match message["role"].as_str() {
                        Some("user") => live.items.push(whole()),
                        Some("custom") if message["display"] == true => live.items.push(whole()),
                        Some("assistant") => streaming = Some((message, Vec::new())),
                        _ => {}
                    }
                }
                "message_update" => {
                    let event = &line["assistantMessageEvent"];
                    let shown = streamed_part(event);
                    if let (Some((_, opened)), Some(part)) = (streaming.as_mut(), shown) {
                        if !opened.contains(&part) {
                            opened.push(part);
                        }
                    }
                }
                "message_end" => {
                    let message = &line["message"];
                    match message["role"].as_str() {
                        Some("assistant") => {
                            let (_, opened) = streaming.take().expect("a message_start first");
                            let parts = assistant_parts(message);
                            // The streaming rule opened exactly the blocks history keeps.
                            let blocks: Vec<Part> = parts
                                .iter()
                                .copied()
                                .filter(|part| *part != Part::Error)
                                .collect();
                            assert_eq!(opened, blocks, "blocks streamed for {message}");
                            let live_ref = LiveRef::of_message(message).expect("a live ref");
                            let want = EntryMatch::of_message(message).expect("a message");
                            let content = message["content"].as_array().into_iter().flatten();
                            for (index, block) in content.enumerate() {
                                if block["type"] == "toolCall" {
                                    let id = block["id"].as_str().expect("a tool call id");
                                    calls.insert(id, (live_ref, Part::Content(index)));
                                }
                            }
                            for part in parts {
                                live.items.push(LiveItem {
                                    live: live_ref,
                                    part,
                                    want,
                                });
                            }
                        }
                        Some("toolResult") => {
                            let id = message["toolCallId"].as_str().expect("a tool call id");
                            let (call, part) = calls[id];
                            live.results.push((id, call, part));
                        }
                        _ => {}
                    }
                }
                "response" if line["command"] == "bash" && line["success"] == true => {
                    let request_id = line["id"].as_str().expect("a request id");
                    let data = &line["data"];
                    live.items.push(LiveItem {
                        live: LiveRef::Bash { request_id },
                        part: Part::Whole,
                        want: EntryMatch::Bash {
                            command: bash[request_id],
                            output: data["output"].as_str().unwrap_or_default(),
                            exit_code: data["exitCode"].as_i64(),
                        },
                    });
                }
                "compaction_start" => {
                    compacting = Some(compactions);
                    compactions += 1;
                }
                "compaction_end" => {
                    let ordinal = compacting.take().expect("a compaction_start first");
                    let result = &line["result"];
                    // A failed compaction ("Nothing to compact") has no result and no entry.
                    if let (Some(first_kept_entry_id), Some(summary)) =
                        (result["firstKeptEntryId"].as_str(), result["summary"].as_str())
                    {
                        live.items.push(LiveItem {
                            live: LiveRef::Compaction { ordinal },
                            part: Part::Whole,
                            want: EntryMatch::Compaction {
                                first_kept_entry_id,
                                summary,
                            },
                        });
                    }
                }
                _ => {}
            }
        }
        // Stdin closed mid-message: no `message_end` comes, but Pi persisted the
        // partial message, which the driver finds by its `message_start`.
        if let Some((message, opened)) = streaming {
            let live_ref = LiveRef::of_message(message).expect("role and timestamp");
            let want = EntryMatch::of_message(message).expect("a message");
            for part in opened {
                live.items.push(LiveItem {
                    live: live_ref,
                    part,
                    want,
                });
            }
        }
        live
    }

    /// What the reducer holds after binding one process's live items.
    #[derive(Default)]
    struct Bound {
        /// Durable IDs, in live order.
        items: Vec<ItemId>,
        /// The `item.rebind{from, to}` pairs.
        rebinds: Vec<(ItemId, ItemId)>,
        /// Each tool result: its call id and the durable ID of the item it updates.
        results: Vec<(String, ItemId)>,
    }

    /// Binds `live`'s items as the driver does after each persisting event.
    /// `taken`: the entries the reducer holds items of (shared by the processes
    /// of one session).
    fn bind(
        live: &Live<'_>,
        entries: &[Value],
        session: &str,
        taken: &mut HashSet<EntryRef>,
    ) -> Bound {
        let mut bound: HashMap<LiveRef<'_>, EntryRef> = HashMap::new();
        let mut out = Bound::default();
        for item in &live.items {
            let entry = match bound.get(&item.live).cloned() {
                Some(entry) => entry,
                None => {
                    let entry = find_entry(entries, &item.want, |entry| taken.contains(entry))
                        .unwrap_or_else(|| panic!("no entry for {}", item.live));
                    taken.insert(entry.clone());
                    bound.insert(item.live, entry.clone());
                    entry
                }
            };
            let to = history_id(SEGMENT, session, &entry, item.part);
            out.rebinds
                .push((live_id(SEGMENT, session, item.live, item.part), to.clone()));
            out.items.push(to);
        }
        for (call_id, call, part) in &live.results {
            let to = history_id(SEGMENT, session, &bound[call], *part);
            out.results.push((String::from(*call_id), to));
        }
        out
    }

    /// What a parser reads from a session file: its items in file order, and
    /// each tool result with the item of the call it completes.
    struct History {
        items: Vec<ItemId>,
        results: Vec<(String, ItemId)>,
    }

    fn history(records: &[Value], session: &str) -> History {
        let entries: Vec<(EntryRef, &Value)> = entry_refs(records).collect();
        let mut out = History {
            items: Vec::new(),
            results: Vec::new(),
        };
        for (at, (entry, record)) in entries.iter().enumerate() {
            let message = &record["message"];
            let parts = match (record["type"].as_str(), message["role"].as_str()) {
                (Some("message"), Some("user" | "bashExecution")) => vec![Part::Whole],
                (Some("message"), Some("assistant")) => assistant_parts(message),
                (Some("message"), Some("toolResult")) => {
                    let call_id = message["toolCallId"].as_str().expect("a tool call id");
                    let call = entries[..at]
                        .iter()
                        .rev()
                        .filter(|(_, earlier)| earlier["message"]["role"] == "assistant")
                        .find_map(|(earlier_entry, earlier)| {
                            tool_call_part(&earlier["message"], call_id)
                                .map(|part| history_id(SEGMENT, session, earlier_entry, part))
                        })
                        .unwrap_or_else(|| panic!("no call for the tool result {call_id}"));
                    out.results.push((call_id.to_owned(), call));
                    Vec::new()
                }
                (Some("compaction" | "branch_summary"), _) => vec![Part::Whole],
                (Some("custom_message"), _) if record["display"] == true => vec![Part::Whole],
                _ => Vec::new(),
            };
            for part in parts {
                out.items.push(history_id(SEGMENT, session, entry, part));
            }
        }
        out
    }

    /// A single-process case: its session (first `get_state`), its file, and
    /// its live items bound to that file.
    fn single(case: &str) -> (String, Vec<Value>, Bound) {
        let frames = wire(case, "wire.ndjson");
        let session = sessions(&frames)
            .first()
            .cloned()
            .unwrap_or_else(|| panic!("{case}: a get_state answer"));
        let records = transcript(&format!("{case}/transcript"), &session);
        assert_eq!(header_id(&records), session, "{case}");
        let bound = bind(&live(&frames), &records, &session, &mut HashSet::new());
        (session, records, bound)
    }

    #[test]
    fn ids_follow_the_documented_format() {
        let session = "b99595c4-def2-447b-916a-9b5c81ffba13";
        let id = |entry: &str, part| {
            let entry = EntryRef::Id(entry.to_owned());
            history_id("seg", session, &entry, part)
        };
        assert_eq!(
            id("6774b43b", Part::Whole).as_str(),
            "seg:pi:b99595c4-def2-447b-916a-9b5c81ffba13:6774b43b"
        );
        assert_eq!(
            id("c7471e16", Part::Content(0)).as_str(),
            "seg:pi:b99595c4-def2-447b-916a-9b5c81ffba13:c7471e16:0"
        );
        assert_eq!(
            id("7ab4161c", Part::Error).as_str(),
            "seg:pi:b99595c4-def2-447b-916a-9b5c81ffba13:7ab4161c:error"
        );
        assert_eq!(
            history_id("seg", session, &EntryRef::Position(3), Part::Content(1)).as_str(),
            "seg:pi:b99595c4-def2-447b-916a-9b5c81ffba13:#3:1"
        );
        let reply = LiveRef::Message {
            role: "assistant",
            timestamp: 1_797_852_880_917,
        };
        assert_eq!(
            live_id("seg", session, reply, Part::Content(0)).as_str(),
            "seg:pi:b99595c4-def2-447b-916a-9b5c81ffba13:~assistant@1797852880917:0"
        );
        let run = LiveRef::Bash {
            request_id: "codeg-1",
        };
        assert_eq!(
            live_id("seg", session, run, Part::Whole).as_str(),
            "seg:pi:b99595c4-def2-447b-916a-9b5c81ffba13:~bash@codeg-1"
        );
        assert_eq!(
            live_id("seg", session, LiveRef::Compaction { ordinal: 0 }, Part::Whole).as_str(),
            "seg:pi:b99595c4-def2-447b-916a-9b5c81ffba13:~compaction@0"
        );
    }

    #[test]
    fn resume_keeps_the_ids_of_both_processes() {
        for version in ["1.10.0", "1.5.1"] {
            let case = format!("{version}/resume");
            let seed = wire(&case, "wire.seed.ndjson");
            let main = wire(&case, "wire.ndjson");
            let session = sessions(&seed)[0].clone();
            assert_eq!(sessions(&main)[0], session, "{case}: resume reopens the same file");
            let records = transcript(&format!("{case}/transcript"), &session);
            assert_eq!(header_id(&records), session, "{case}");

            let mut taken = HashSet::new();
            let first = bind(&live(&seed), &records, &session, &mut taken);
            let second = bind(&live(&main), &records, &session, &mut taken);
            let items = [first.items.clone(), second.items.clone()].concat();
            assert_eq!(items, history(&records, &session).items, "{case}");
            assert_eq!(items.len(), 4, "{case}: two prompts, two replies");

            let provisional: HashSet<&ItemId> = first
                .rebinds
                .iter()
                .chain(&second.rebinds)
                .map(|(from, _)| from)
                .collect();
            assert_eq!(provisional.len(), 4, "{case}");
            assert!(items.iter().all(|id| !provisional.contains(id)), "{case}");
        }
    }

    #[test]
    fn a_fork_copies_entry_ids_but_not_item_ids() {
        for version in ["1.10.0", "1.5.1"] {
            let case = format!("{version}/fork");
            let dir = format!("{case}/transcript");
            let main = wire(&case, "wire.ndjson");
            let states = sessions(&main);
            let parent = states.first().cloned().expect("get_state before the fork");
            let child = states.last().cloned().expect("get_state after the fork");
            assert_ne!(parent, child, "{case}: RPC `fork` moves the process to a new file");

            // The parent's two turns, live and from its file.
            let parent_records = transcript(&dir, &parent);
            let parent_items = history(&parent_records, &parent).items;
            let bound = bind(&live(&main), &parent_records, &parent, &mut HashSet::new());
            assert_eq!(bound.items, parent_items, "{case}");

            // RPC `fork` at the second prompt: the child holds the branch before
            // it, entry ids unchanged; only the session tells the items apart.
            let child_records = transcript(&dir, &child);
            let child_items = history(&child_records, &child).items;
            let parent_entries: HashSet<EntryRef> = entry_refs(&parent_records)
                .map(|(entry, _)| entry)
                .collect();
            assert!(
                entry_refs(&child_records).all(|(entry, _)| parent_entries.contains(&entry)),
                "{case}: the fork copies entry ids"
            );
            let rekeyed = history(&parent_records, &child).items;
            assert_eq!(child_items, rekeyed[..child_items.len()].to_vec(), "{case}");
            assert!(
                child_items.iter().all(|id| !parent_items.contains(id)),
                "{case}: same entries, other session, other IDs"
            );

            // `--fork <file> --session-id <uuid>` in a fresh process: the whole
            // parent under the new session, then the new turn.
            let fresh = wire(&case, "wire.fresh-fork.ndjson");
            let fresh_session = sessions(&fresh)[0].clone();
            let fresh_records = transcript(&dir, &fresh_session);
            let fresh_items = history(&fresh_records, &fresh_session).items;
            let mut taken = HashSet::new();
            let gamma = bind(&live(&fresh), &fresh_records, &fresh_session, &mut taken).items;
            assert_eq!(gamma.len(), 2, "{case}");
            let copied = history(&parent_records, &fresh_session).items;
            assert!(copied.iter().all(|id| !parent_items.contains(id)), "{case}");
            assert_eq!(fresh_items, [copied, gamma].concat(), "{case}");
        }
    }

    #[test]
    fn an_identical_prompt_twice_gets_two_ids() {
        let case = "1.10.0/repeated-prompt";
        let (session, records, bound) = single(case);
        let items = history(&records, &session).items;
        assert_eq!(bound.items, items);

        let prompts: Vec<&Value> = records
            .iter()
            .filter(|record| record["message"]["role"] == "user")
            .map(|record| &record["message"]["content"])
            .collect();
        assert_eq!(prompts.len(), 2);
        assert_eq!(prompts[0], prompts[1], "the same text twice");
        assert_eq!(items.iter().collect::<HashSet<_>>().len(), 4);
        let provisional: HashSet<&ItemId> = bound.rebinds.iter().map(|(from, _)| from).collect();
        assert_eq!(provisional.len(), 4, "message timestamps tell the live copies apart too");
    }

    #[test]
    fn an_interrupted_stream_binds_to_its_aborted_entry() {
        for version in ["1.10.0", "1.5.1"] {
            let case = format!("{version}/interrupted-stream");
            let (session, records, bound) = single(&case);
            assert_eq!(bound.items, history(&records, &session).items, "{case}");

            // Block 0 is the empty thinking block (no item either way), block 1
            // the partial text; `aborted` with an `errorMessage` is no failure.
            let aborted = &records.last().expect("the partial reply")["message"];
            assert_eq!(aborted["stopReason"], "aborted", "{case}");
            assert!(aborted["errorMessage"].is_string(), "{case}");
            assert_eq!(assistant_parts(aborted), [Part::Content(1)], "{case}");
        }
    }

    #[test]
    fn closing_stdin_mid_stream_binds_from_the_file() {
        for version in ["1.10.0", "1.5.1"] {
            let case = format!("{version}/shutdown-mid-stream");
            let replies = wire(&case, "wire.ndjson")
                .iter()
                .map(|frame| &frame["line"])
                .filter(|line| line["type"] == "message_end")
                .filter(|line| line["message"]["role"] == "assistant")
                .count();
            assert_eq!(replies, 0, "{case}: no message_end once stdin is closed");
            let (session, records, bound) = single(&case);
            assert_eq!(bound.items, history(&records, &session).items, "{case}");
            assert_eq!(bound.items.len(), 2, "{case}: the prompt and the partial text");
        }
    }

    #[test]
    fn tool_results_update_their_call_and_get_no_id() {
        let cases = [
            "1.10.0/permission",
            "1.10.0/extension",
            "1.10.0/stop-during-tool",
        ];
        for case in cases {
            let (session, records, bound) = single(case);
            let loaded = history(&records, &session);
            assert_eq!(bound.items, loaded.items, "{case}");
            assert_eq!(bound.results, loaded.results, "{case}");
            assert_eq!(loaded.results.len(), 1, "{case}");
            assert!(loaded.items.contains(&loaded.results[0].1), "{case}");
        }
    }

    #[test]
    fn the_empty_aborted_message_after_a_stopped_tool_is_no_item() {
        for case in ["1.10.0/stop-during-tool", "1.10.0/shutdown-during-tool"] {
            let (session, records, bound) = single(case);
            let empty = &records.last().expect("the empty aborted message")["message"];
            assert_eq!(empty["role"], "assistant", "{case}");
            assert_eq!(empty["stopReason"], "aborted", "{case}");
            assert_eq!(empty["content"], json!([]), "{case}");
            assert!(assistant_parts(empty).is_empty(), "{case}");
            assert_eq!(bound.items, history(&records, &session).items, "{case}");
        }

        // Stdin closed during the tool: the tool's result is only in the file.
        // The call's ID agrees; its result comes from history.
        let (session, records, bound) = single("1.10.0/shutdown-during-tool");
        let loaded = history(&records, &session);
        assert!(bound.results.is_empty());
        assert_eq!(loaded.results.len(), 1);
        assert!(bound.items.contains(&loaded.results[0].1));
    }

    #[test]
    fn a_failed_reply_is_an_error_item_both_ways() {
        for case in ["1.10.0/failure", "1.10.0/failure-invalid-model"] {
            let (session, records, bound) = single(case);
            let items = history(&records, &session).items;
            assert_eq!(bound.items, items, "{case}");
            let last = items.last().expect("the failed reply");
            assert!(last.as_str().ends_with(":error"), "{case}: {last}");
        }
    }

    #[test]
    fn bash_runs_and_compactions_bind_by_their_results() {
        // The live refs of a case's provisional IDs other than messages'.
        fn others(case: &str) -> Vec<String> {
            let (session, records, bound) = single(case);
            assert_eq!(bound.items, history(&records, &session).items, "{case}");
            let prefix = format!("{SEGMENT}:pi:{session}:~");
            bound
                .rebinds
                .iter()
                .filter_map(|(from, _)| from.as_str().strip_prefix(prefix.as_str()))
                .filter(|live| !live.starts_with("user@") && !live.starts_with("assistant@"))
                .map(str::to_owned)
                .collect()
        }
        assert_eq!(others("1.10.0/bash-execution"), ["bash@codeg-1", "bash@codeg-2"]);
        assert_eq!(others("1.10.0/compact"), ["compaction@0"]);
        assert!(others("1.10.0/compact-nothing-to-compact").is_empty());
    }

    #[test]
    fn only_prompts_pi_delivers_become_user_messages() {
        // `/codeg-tools` and `/codeg-ui` are handled by an extension; of five
        // prompts, one is refused while busy and two queued ones are dropped
        // by `clear_queue`.
        let cases = [
            ("1.10.0/extension", 3, 1),
            ("1.10.0/streaming-behavior", 5, 2),
        ];
        for (case, prompts, delivered) in cases {
            let frames = wire(case, "wire.ndjson");
            let sent = frames
                .iter()
                .filter(|frame| frame["dir"] == "c2a" && frame["line"]["type"] == "prompt")
                .count();
            assert_eq!(sent, prompts, "{case}");
            let users = live(&frames)
                .items
                .iter()
                .filter(|item| matches!(item.live, LiveRef::Message { role: "user", .. }))
                .count();
            assert_eq!(users, delivered, "{case}");
            let (_, records, _) = single(case);
            let recorded = records
                .iter()
                .filter(|record| record["message"]["role"] == "user")
                .count();
            assert_eq!(recorded, delivered, "{case}");
        }
    }

    #[test]
    fn a_transplant_copy_keeps_every_id() {
        let case = "1.10.0/p1-other-agent-dir";
        // `main`: instance B resumes A's own file and appends to it.
        // `transplant`: A's file copied into B's dir, B resumes the copy.
        let main = wire(case, "wire.ndjson");
        let transplant = wire(case, "wire.transplant.ndjson");
        let session = sessions(&main)[0].clone();
        assert_eq!(sessions(&transplant)[0], session, "the copy keeps the header id");

        // Both reopen the repeated-prompt session.
        let before = transcript("1.10.0/repeated-prompt/transcript", &session);
        let in_a = transcript(&format!("{case}/transcript/A"), &session);
        let in_b = transcript(&format!("{case}/transcript/B"), &session);
        let before_items = history(&before, &session).items;
        let a_items = history(&in_a, &session).items;
        let b_items = history(&in_b, &session).items;
        assert!(a_items.starts_with(&before_items));
        assert!(b_items.starts_with(&a_items), "the copy's items keep their IDs");

        let mut taken: HashSet<EntryRef> = entry_refs(&before).map(|(entry, _)| entry).collect();
        let from_b = bind(&live(&main), &in_a, &session, &mut taken).items;
        assert_eq!([before_items, from_b].concat(), a_items);
        let transplanted = bind(&live(&transplant), &in_b, &session, &mut taken).items;
        assert_eq!([a_items, transplanted].concat(), b_items);
    }

    #[test]
    fn get_entries_and_the_file_give_the_same_references() {
        fn refs(records: &[Value]) -> Vec<EntryRef> {
            entry_refs(records).map(|(entry, _)| entry).collect()
        }
        let case = "1.10.0/p4-shared-session-dir";
        let frames = wire(case, "wire.a-resume-b.ndjson");
        let session = sessions(&frames)[0].clone();
        let answer = frames
            .iter()
            .map(|frame| &frame["line"])
            .find(|line| line["command"] == "get_entries")
            .expect("a get_entries answer");
        let from_rpc = answer["data"]["entries"].as_array().expect("entries");
        let from_file = transcript(&format!("{case}/transcript"), &session);
        assert_eq!(refs(from_rpc), refs(&from_file));

        let reply = from_file
            .iter()
            .find(|record| record["message"]["role"] == "assistant")
            .expect("a reply");
        let want = EntryMatch::of_message(&reply["message"]).expect("a message");
        let found = find_entry(from_rpc, &want, |_| false);
        assert!(found.is_some());
        assert_eq!(found, find_entry(&from_file, &want, |_| false));
    }

    #[test]
    fn entries_without_an_id_use_their_position_until_pi_migrates_the_file() {
        // A v1 file (no `version`, no `id` / `parentId`) with a blank line and
        // a torn line, both of which Pi skips.
        let v1 = parse_lines(concat!(
            r#"{"type":"session","id":"0b1e8c5a-0000-4000-8000-000000000001","timestamp":"2025-01-01T00:00:00.000Z","cwd":"/w"}"#,
            "\n",
            r#"{"type":"message","timestamp":"2025-01-01T00:00:01.000Z","message":{"role":"user","content":"hi","timestamp":1735689601000}}"#,
            "\n\n",
            r#"{"type":"message","timestamp":"2025-01-01T00:00:02.000Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":""},{"type":"text","text":"hello"}],"timestamp":1735689601500}}"#,
            "\n",
            r#"{"type":"message","timestamp":"#,
            "\n",
            r#"{"type":"model_change","timestamp":"2025-01-01T00:00:03.000Z","provider":"p","modelId":"m"}"#,
            "\n",
            r#"{"type":"message","timestamp":"2025-01-01T00:00:04.000Z","message":{"role":"user","content":"again","timestamp":1735689604000}}"#,
            "\n",
        ));
        let session = header_id(&v1).to_owned();
        let positions: Vec<EntryRef> = entry_refs(&v1).map(|(entry, _)| entry).collect();
        assert_eq!(positions, (0..4).map(EntryRef::Position).collect::<Vec<_>>());
        let items = history(&v1, &session).items;
        assert_eq!(
            items.iter().map(ItemId::as_str).collect::<Vec<_>>(),
            [
                "seg:pi:0b1e8c5a-0000-4000-8000-000000000001:#0",
                "seg:pi:0b1e8c5a-0000-4000-8000-000000000001:#1:1",
                "seg:pi:0b1e8c5a-0000-4000-8000-000000000001:#3",
            ]
        );

        // Opening it, Pi gives every record a fresh id in order and rewrites
        // the file without the blank and torn lines (`migrateV1ToV2`).
        let mut rewritten = v1.clone();
        let mut parent: Option<String> = None;
        for (n, record) in rewritten
            .iter_mut()
            .filter(|record| record["type"] != "session")
            .enumerate()
        {
            let id = format!("{:08x}", 0xa000 + n);
            record["id"] = Value::String(id.clone());
            record["parentId"] = parent.clone().map_or(Value::Null, Value::String);
            parent = Some(id);
        }
        rewritten[0]["version"] = json!(3);
        for (position, (_, record)) in entry_refs(&v1).enumerate() {
            let migrated = migrated_entry(&rewritten, position).expect("same count");
            let EntryRef::Id(id) = &migrated else {
                panic!("a migrated entry has an id");
            };
            let same = rewritten
                .iter()
                .find(|candidate| candidate["id"] == id.as_str())
                .expect("the migrated record");
            assert_eq!(same["type"], record["type"]);
            assert_eq!(same["message"], record["message"]);
        }
    }

    #[test]
    fn a_custom_message_binds_by_type_and_content() {
        // `sendCustomMessage`: the frames carry a timestamp, the
        // `custom_message` entry keeps none (`appendCustomMessageEntry`).
        let message = json!({
            "role": "custom", "customType": "note", "content": "build passed",
            "display": true, "timestamp": 1_797_853_000_000_i64
        });
        let entries = [
            json!({"type": "custom_message", "customType": "note", "content": "build started",
                   "display": true, "id": "aaaa0001", "parentId": null,
                   "timestamp": "2026-12-21T11:00:00.000Z"}),
            json!({"type": "custom_message", "customType": "note", "content": "build passed",
                   "display": true, "id": "aaaa0002", "parentId": "aaaa0001",
                   "timestamp": "2026-12-21T11:00:01.000Z"}),
        ];
        let want = EntryMatch::of_message(&message).expect("a custom message");
        assert_eq!(
            find_entry(&entries, &want, |_| false),
            Some(EntryRef::Id("aaaa0002".to_owned()))
        );
        let live_ref = LiveRef::of_message(&message).expect("role and timestamp");
        assert_eq!(live_ref.to_string(), "custom@1797853000000");
    }

    #[test]
    fn the_same_key_twice_binds_oldest_first() {
        // Two identical `!` runs while a turn streams: Pi writes both after the
        // run, and the driver binds them in the order it ran them.
        let run = |id: &str| {
            json!({"type": "message", "id": id, "parentId": null,
                   "timestamp": "2026-12-21T11:00:00.000Z",
                   "message": {"role": "bashExecution", "command": "date +%Y", "output": "2026\n",
                               "exitCode": 0, "cancelled": false, "truncated": false,
                               "timestamp": 1_797_853_000_000_i64}})
        };
        let entries = [run("bbbb0001"), run("bbbb0002")];
        let want = EntryMatch::Bash {
            command: "date +%Y",
            output: "2026\n",
            exit_code: Some(0),
        };
        let mut taken: HashSet<EntryRef> = HashSet::new();
        let first = find_entry(&entries, &want, |entry| taken.contains(entry)).expect("first");
        taken.insert(first.clone());
        let second = find_entry(&entries, &want, |entry| taken.contains(entry)).expect("second");
        assert_eq!(first, EntryRef::Id("bbbb0001".to_owned()));
        assert_eq!(second, EntryRef::Id("bbbb0002".to_owned()));
    }
}
