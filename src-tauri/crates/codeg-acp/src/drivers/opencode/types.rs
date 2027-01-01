//! opencode driver: `types`. The parts of OpenCode's server API that the
//! driver uses, each named after the schema it reads (`packages/schema`,
//! `packages/protocol`, 2.6.7).
//!
//! OpenCode's API changes every few days, so everything it sends is read
//! leniently:
//!
//! - an unknown field is ignored, and an unknown word of a list of words is
//!   that enum's `Unknown`;
//! - an event Codeg doesn't know, or one whose data doesn't fit, is
//!   [`EventBody::Unknown`]: never an error, and never the end of the stream;
//! - an entry of a list that can't be read is left out ([`readable`]).
//!
//! What a stored row holds word for word (a tool's input, content and
//! metadata, a message's payload) stays JSON, so that the driver can hand it
//! to the functions history reads the row with.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Mutex, PoisonError};

use chrono::{DateTime, Utc};
use codeg_history::item_ids::opencode::StoredRow;
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Number, Value};

use crate::driver::McpServer;
use crate::drivers::{CODEG_MCP_CALL_LIMIT, CODEG_MCP_SERVER};

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// The entries of a list that can be read; the others are left out.
pub fn readable<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let entries = Option::<Vec<Value>>::deserialize(deserializer)?;
    Ok(entries
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect())
}

/// A count, which JavaScript may write as a fraction.
fn count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    // A cast from a float saturates, and is 0 for what is no number.
    Ok(f64::deserialize(deserializer)?.round() as u64)
}

fn some_count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    let number = Option::<f64>::deserialize(deserializer)?;
    Ok(number.map(|number| number.round() as u64))
}

/// `field` of `object`, taken out of it; `None` when it has none that reads as
/// a `T`.
fn take<T: DeserializeOwned>(object: &mut Map<String, Value>, field: &str) -> Option<T> {
    serde_json::from_value(object.remove(field)?).ok()
}

/// A time as OpenCode writes one: milliseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct Millis(pub i64);

impl Millis {
    pub fn at(self) -> Option<DateTime<Utc>> {
        DateTime::from_timestamp_millis(self.0)
    }
}

impl<'de> Deserialize<'de> for Millis {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self(f64::deserialize(deserializer)?.round() as i64))
    }
}

// ---------------------------------------------------------------------------
// Ids Codeg picks
// ---------------------------------------------------------------------------

/// The id of a message Codeg is about to send. OpenCode adds a message with
/// an id it has once only, so sending it again is safe, and the row it stores
/// keeps the id.
pub fn new_message_id() -> String {
    new_id("msg_")
}

/// The id of a session Codeg is about to create; creating it again answers the
/// same session.
pub fn new_session_id() -> String {
    new_id("ses_")
}

/// The id of the row an event writes, for the rows that take the event's.
pub fn row_id_of(event_id: &str) -> String {
    match event_id.strip_prefix("evt_") {
        Some(rest) => format!("msg_{rest}"),
        None => event_id.to_owned(),
    }
}

/// An id as `Identifier.ascending` makes one: the time and a counter in 12 hex
/// digits, which later ids sort after, then 14 random characters.
fn new_id(prefix: &str) -> String {
    const CHARS: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    static LAST: Mutex<u64> = Mutex::new(0);

    let now = u64::try_from(Utc::now().timestamp_millis()).unwrap_or_default() << 12;
    let stamp = {
        let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        *last = now.max(*last + 1);
        *last
    };
    let random = uuid::Uuid::new_v4().into_bytes();
    let tail: String = random
        .iter()
        .enumerate()
        // These two hold the UUID's version and variant.
        .filter(|(index, _)| !matches!(index, 6 | 8))
        .map(|(_, byte)| char::from(CHARS[usize::from(*byte) % CHARS.len()]))
        .collect();
    format!("{prefix}{:012x}{tail}", stamp & 0xffff_ffff_ffff)
}

// ---------------------------------------------------------------------------
// Shared pieces
// ---------------------------------------------------------------------------

/// `Location.Ref`: the folder a session, or an answer, is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LocationRef {
    pub directory: String,
}

impl LocationRef {
    pub fn new(directory: impl Into<String>) -> Self {
        Self {
            directory: directory.into(),
        }
    }
}

/// `Model.Ref`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModelRef {
    #[serde(rename = "providerID")]
    pub provider_id: String,
    pub id: String,
    /// The effort, one of the model's [`ModelVariant`]s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

impl ModelRef {
    /// The model a saved option value names, `<provider>/<model>`. A model's
    /// own id may have a slash in it.
    pub fn parse(value: &str) -> Option<Self> {
        let (provider, id) = value.split_once('/')?;
        (!provider.is_empty() && !id.is_empty()).then(|| Self {
            provider_id: provider.to_owned(),
            id: id.to_owned(),
            variant: None,
        })
    }

    /// The option value that names it, without its effort.
    pub fn value(&self) -> String {
        format!("{}/{}", self.provider_id, self.id)
    }
}

/// `Session.StructuredError`: why a step, a tool call or an execution failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionError {
    /// `provider.rate-limit`, `aborted`, `tool.error`, …: an open list.
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub message: String,
    /// The provider's HTTP status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<SessionErrorResponse>,
    /// How long the provider asked to wait, from when the failure was
    /// recorded.
    #[serde(
        default,
        rename = "retryAfterMs",
        deserialize_with = "some_count",
        skip_serializing_if = "Option::is_none"
    )]
    pub retry_after_ms: Option<u64>,
}

/// The provider's answer behind a [`SessionError`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionErrorResponse {
    pub body: String,
}

/// `TokenUsage.Info`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct TokenUsage {
    #[serde(deserialize_with = "count")]
    pub input: u64,
    #[serde(deserialize_with = "count")]
    pub output: u64,
    #[serde(deserialize_with = "count")]
    pub reasoning: u64,
    pub cache: TokenCache,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct TokenCache {
    #[serde(deserialize_with = "count")]
    pub read: u64,
    #[serde(deserialize_with = "count")]
    pub write: u64,
}

impl TokenUsage {
    /// `TokenUsage.total`: what the step's request and reply take up of the
    /// context window.
    pub fn total(&self) -> u64 {
        [
            self.output,
            self.reasoning,
            self.cache.read,
            self.cache.write,
        ]
        .into_iter()
        .fold(self.input, u64::saturating_add)
    }
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

/// `Session.Info`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    /// The session whose sub-agent this one is.
    #[serde(default, rename = "parentID")]
    pub parent_id: Option<String>,
    #[serde(default, rename = "projectID")]
    pub project_id: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<ModelRef>,
    #[serde(default)]
    pub tokens: TokenUsage,
    /// How its last execution ended; `None` before the first one has.
    #[serde(default)]
    pub outcome: Option<Outcome>,
    #[serde(default)]
    pub time: SessionTime,
    #[serde(default)]
    pub title: Option<String>,
    pub location: LocationRef,
    #[serde(default)]
    pub metadata: Option<Map<String, Value>>,
    /// A rewind that was staged and neither committed nor cleared.
    #[serde(default)]
    pub revert: Option<Revert>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SessionTime {
    pub created: Millis,
    pub updated: Millis,
    /// When the latest execution started.
    pub busy: Option<Millis>,
    /// When the last finished one ended.
    pub idle: Option<Millis>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Succeeded,
    Failed,
    Interrupted,
    #[serde(other)]
    Unknown,
}

/// The body of `POST /api/session`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SessionCreate {
    /// [`new_session_id`].
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<LocationRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<PermissionRule>,
}

/// `Session.Revert`: a rewind that is staged.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Revert {
    /// The first message that goes.
    #[serde(rename = "messageID")]
    pub message_id: String,
    /// The files as they were, to bring back when it is cleared; `None` when
    /// only the conversation is rewound, though the files were asked for too.
    #[serde(default)]
    pub snapshot: Option<String>,
    #[serde(default, deserialize_with = "readable")]
    pub files: Vec<FileDiff>,
}

/// `FileDiff.Info`, without its patch.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FileDiff {
    pub file: String,
    pub status: FileStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileStatus {
    Added,
    Deleted,
    Modified,
    #[serde(other)]
    Unknown,
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

/// `Session.Message`: a row of a session's history, as the route answers it.
/// What it holds stays JSON: it is the `data` of the stored row, which is what
/// history reads.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionMessage {
    pub id: String,
    /// `user`, `assistant`, `synthetic`, `shell`, `compaction`, …; `idle` is
    /// how an execution ended (`outcome`, `error`), and one that was cut off
    /// has none.
    pub kind: String,
    /// Everything but the id and the type.
    pub data: Value,
}

impl SessionMessage {
    /// The row as the history side reads it. `seq` is its place among the rows
    /// read with it.
    pub fn stored(&self, seq: i64) -> StoredRow<'_> {
        StoredRow {
            id: &self.id,
            seq,
            kind: &self.kind,
            data: &self.data,
        }
    }

    pub fn is_user(&self) -> bool {
        self.kind == "user"
    }

    pub fn created(&self) -> Option<Millis> {
        self.time("created")
    }

    /// When a message of the agent was done.
    pub fn completed(&self) -> Option<Millis> {
        self.time("completed")
    }

    fn time(&self, field: &str) -> Option<Millis> {
        Millis::deserialize(self.data.get("time")?.get(field)?).ok()
    }

    /// For how many milliseconds a message of the user waited until the agent
    /// took it up: it got its id when it was sent, and an id holds the last 36
    /// bits of that time.
    pub fn waited(&self) -> Option<i64> {
        const SPAN: i64 = 1 << 36;
        let sent = i64::from_str_radix(self.id.strip_prefix("msg_")?.get(..9)?, 16).ok()?;
        let waited = (self.created()?.0 - sent).rem_euclid(SPAN);
        Some(if waited < SPAN / 2 { waited } else { waited - SPAN })
    }
}

impl<'de> Deserialize<'de> for SessionMessage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut row = Map::<String, Value>::deserialize(deserializer)?;
        let id = take(&mut row, "id").ok_or_else(|| D::Error::missing_field("id"))?;
        let kind = take(&mut row, "type").ok_or_else(|| D::Error::missing_field("type"))?;
        Ok(Self {
            id,
            kind,
            data: Value::Object(row),
        })
    }
}

/// Which messages of a session to read: one page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageQuery {
    pub order: MessageOrder,
    /// At most 200, which is also what `None` asks for.
    pub limit: Option<u32>,
    /// [`MessagePage::next`] of the page before.
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MessageOrder {
    #[default]
    OldestFirst,
    NewestFirst,
}

/// A page of a session's messages. What still waits in the inbox isn't among
/// them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MessagePage {
    /// In the order asked for.
    pub messages: Vec<SessionMessage>,
    /// Where the next page starts; `None` after the last one.
    pub next: Option<String>,
}

/// From the route's answer, `{data, cursor: {previous?, next?}}`.
impl<'de> Deserialize<'de> for MessagePage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Answer {
            #[serde(deserialize_with = "readable")]
            data: Vec<SessionMessage>,
            #[serde(default)]
            cursor: Cursor,
        }
        #[derive(Default, Deserialize)]
        struct Cursor {
            #[serde(default)]
            next: Option<String>,
        }
        let answer = Answer::deserialize(deserializer)?;
        Ok(Self {
            messages: answer.data,
            next: answer.cursor.next,
        })
    }
}

// ---------------------------------------------------------------------------
// The inbox: what was sent and isn't delivered yet
// ---------------------------------------------------------------------------

/// `Session.Inbox.Delivery`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    /// Before the agent's next model call, also in the middle of its work.
    Steer,
    /// Once the agent has finished what it is at.
    Queue,
    #[serde(other)]
    Unknown,
}

/// What an inbox item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InboxKind {
    User,
    /// A note of OpenCode's to the model: a job's result, a goal's round.
    Synthetic,
    Compaction,
    Move,
    #[serde(other)]
    Unknown,
}

/// `Session.Inbox.Item`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct InboxItem {
    #[serde(rename = "type")]
    pub kind: InboxKind,
    /// What the row it becomes holds: `text`, `files`, `agents`, `skills`,
    /// `metadata` of a user message; `text`, `description`, `metadata` of a
    /// synthetic one.
    #[serde(default)]
    pub payload: Map<String, Value>,
    pub delivery: Delivery,
}

impl InboxItem {
    pub fn text(&self) -> Option<&str> {
        self.payload.get("text").and_then(Value::as_str)
    }
}

/// `Session.Inbox.Info`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct InboxInfo {
    /// The id of the message it becomes.
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(flatten)]
    pub item: InboxItem,
}

/// `PromptInput.FileAttachment`.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct FileAttachment {
    /// A `file:` or `data:` URL, up to 20 MB.
    pub uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Without the bytes of a `data:` URL.
impl fmt::Debug for FileAttachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = self
            .uri
            .strip_prefix("data:")
            .and_then(|data| data.split(',').next())
            .map(|head| format!("data:{head},…"));
        f.debug_struct("FileAttachment")
            .field("uri", shown.as_ref().unwrap_or(&self.uri))
            .field("name", &self.name)
            .field("description", &self.description)
            .finish()
    }
}

/// `PromptInput.SkillAttachment`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillAttachment {
    /// [`SkillInfo::id`].
    pub id: String,
}

/// The body of `POST /api/session/:id/prompt`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PromptInput {
    /// [`new_message_id`]; the same one when it is sent again.
    pub id: String,
    pub text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileAttachment>,
    /// The skills it is told to use, as a `/skill` at its start names one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<SkillAttachment>,
    /// Kept on the message; the model doesn't see it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    pub delivery: Delivery,
}

/// The body of `POST /api/session/:id/command`. There is no id in it: what the
/// command sends, if anything, is seen as it is enqueued.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CommandInput {
    /// Without its slash.
    pub name: String,
    /// Its arguments.
    pub text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileAttachment>,
    pub delivery: Delivery,
}

// ---------------------------------------------------------------------------
// Permissions
// ---------------------------------------------------------------------------

/// `Permission.Request`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PermissionRequest {
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// `bash`, `edit`, `webfetch`, `external_directory`, ….
    pub action: String,
    /// What the action would touch: commands, paths, addresses.
    #[serde(default)]
    pub resources: Vec<String>,
    /// What "always" would allow from then on. Nothing would be saved when it
    /// is empty.
    #[serde(default)]
    pub save: Vec<String>,
    #[serde(default)]
    pub metadata: Map<String, Value>,
    /// The tool call that asks.
    #[serde(default)]
    pub source: Option<PermissionSource>,
    /// What the agent says about it.
    #[serde(default)]
    pub message: Option<String>,
}

/// `Permission.Source`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PermissionSource {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, rename = "messageID")]
    pub message_id: String,
    /// The tool call's.
    #[serde(default)]
    pub id: String,
}

/// `Permission.Reply`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionReply {
    Once,
    Always,
    Reject,
    #[serde(other)]
    Unknown,
}

/// `Permission.Rule`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PermissionRule {
    pub action: String,
    pub resource: String,
    pub effect: PermissionEffect,
}

/// `Permission.Effect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionEffect {
    Allow,
    Deny,
    Ask,
}

// ---------------------------------------------------------------------------
// Forms: questions, and what an MCP server or a plugin asks for
// ---------------------------------------------------------------------------

/// The session a form belongs to when an MCP server asks: none of the real
/// ones.
pub const GLOBAL_SESSION: &str = "global";

/// The project of every folder that is in none ([`SessionInfo::project_id`]).
pub const GLOBAL_PROJECT: &str = "global";

/// `Form.Answer`: a form's values by field key, each a text, a number, yes or
/// no, or a list of texts. One may be a credential, so `Debug` shows the keys
/// alone.
#[derive(Clone, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct FormAnswer(pub BTreeMap<String, Value>);

impl fmt::Debug for FormAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

/// `Form.Info`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct FormInfo {
    pub id: String,
    /// [`GLOBAL_SESSION`] when an MCP server asks.
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub metadata: Map<String, Value>,
    #[serde(default)]
    pub fields: Vec<FormField>,
}

impl FormInfo {
    /// The agent's question tool asks.
    pub fn is_question(&self) -> bool {
        self.metadata.get("kind").and_then(Value::as_str) == Some("question")
    }
}

/// `Form.Field`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct FormField {
    pub key: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub required: bool,
    /// Take the default without asking.
    #[serde(default)]
    pub hidden: bool,
    /// The field counts only while all of these hold. One that doesn't is
    /// neither required nor answered.
    #[serde(default)]
    pub when: Vec<FormWhen>,
    #[serde(flatten)]
    pub kind: FormFieldKind,
}

/// `Form.When`: a condition on the answer to a field before this one.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct FormWhen {
    pub key: String,
    pub op: FormOp,
    pub value: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FormOp {
    Eq,
    Neq,
    #[serde(other)]
    Unknown,
}

/// What a [`FormField`] takes, by its `type`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", rename_all_fields = "camelCase")]
pub enum FormFieldKind {
    String {
        /// `email`, `uri`, `date` or `date-time`.
        #[serde(default)]
        format: Option<String>,
        #[serde(default)]
        min_length: Option<u32>,
        #[serde(default)]
        max_length: Option<u32>,
        #[serde(default)]
        pattern: Option<String>,
        #[serde(default)]
        placeholder: Option<String>,
        #[serde(default)]
        default: Option<String>,
        /// Pick one of these instead of typing.
        #[serde(default)]
        options: Vec<FormOption>,
        /// Another text than one of the options is fine too.
        #[serde(default)]
        custom: bool,
    },
    Number {
        #[serde(default)]
        minimum: Option<Number>,
        #[serde(default)]
        maximum: Option<Number>,
        #[serde(default)]
        default: Option<Number>,
    },
    Integer {
        #[serde(default)]
        minimum: Option<Number>,
        #[serde(default)]
        maximum: Option<Number>,
        #[serde(default)]
        default: Option<Number>,
    },
    Boolean {
        #[serde(default)]
        default: Option<bool>,
    },
    Multiselect {
        #[serde(default)]
        options: Vec<FormOption>,
        #[serde(default)]
        min_items: Option<u32>,
        #[serde(default)]
        max_items: Option<u32>,
        #[serde(default)]
        custom: bool,
        #[serde(default)]
        default: Vec<String>,
    },
    /// Something to finish on a web page; answered with `true`.
    External {
        url: String,
    },
    #[serde(other)]
    Unknown,
}

/// `Form.Option`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FormOption {
    pub value: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
}

// ---------------------------------------------------------------------------
// Background jobs and shells
// ---------------------------------------------------------------------------

/// `Job.Info`: work that outlives the call that started it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct JobInfo {
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub status: JobStatus,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub time: JobTime,
    #[serde(default)]
    pub progress: Option<JobProgress>,
    #[serde(flatten)]
    pub kind: JobKind,
}

/// `Job.Status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    Running,
    Completed,
    Error,
    Cancelled,
    #[serde(other)]
    Unknown,
}

/// `Job.Time`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct JobTime {
    pub started: Millis,
    pub completed: Option<Millis>,
}

/// `Job.Progress`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct JobProgress {
    /// Of `total`, or a share of 1 without one.
    pub progress: Option<f64>,
    pub total: Option<f64>,
    pub message: Option<String>,
    pub phase: Option<String>,
}

/// What a [`JobInfo`] is, by its `kind`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum JobKind {
    /// A command; the job's id is its shell's.
    Shell {
        #[serde(rename = "shellID")]
        shell_id: String,
        command: String,
    },
    Subagent {
        #[serde(rename = "childSessionID")]
        child_session_id: String,
        agent: String,
        description: String,
    },
    Image {
        path: String,
        model: String,
    },
    Video {
        path: String,
    },
    CodeMode,
    #[serde(other)]
    Unknown,
}

/// `Shell.Info`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ShellInfo {
    pub id: String,
    pub status: ShellStatus,
    pub command: String,
    #[serde(default)]
    pub cwd: String,
    /// The absolute path of the file its output goes to.
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub exit: Option<Number>,
    #[serde(default)]
    pub signal: Option<String>,
    /// `sessionID`, `background`, … as the one that started it says.
    #[serde(default)]
    pub metadata: Map<String, Value>,
}

/// `Shell.Status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShellStatus {
    Running,
    Exited,
    Timeout,
    Killed,
    #[serde(other)]
    Unknown,
}

/// `Shell.Output`: a part of what a shell wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellOutput {
    pub output: String,
    /// Where the next part starts, in bytes: all of `size` at the end.
    #[serde(default, deserialize_with = "count")]
    pub cursor: u64,
    #[serde(default, deserialize_with = "count")]
    pub size: u64,
    #[serde(default)]
    pub truncated: bool,
}

// ---------------------------------------------------------------------------
// The goal
// ---------------------------------------------------------------------------

/// `Goal.State`, of the `/goal` plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalState {
    pub id: String,
    pub objective: String,
    pub status: GoalStatus,
    /// Why it last changed: the reviewer's words, or what paused it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// How often the agent was sent on with it.
    #[serde(default, deserialize_with = "count")]
    pub rounds: u64,
    #[serde(default, rename = "maxRounds", deserialize_with = "count")]
    pub max_rounds: u64,
}

/// `Goal.Status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GoalStatus {
    Active,
    Paused,
    Complete,
    #[serde(other)]
    Unknown,
}

// ---------------------------------------------------------------------------
// What a folder offers
// ---------------------------------------------------------------------------

/// `Model.Info`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(rename = "providerID")]
    pub provider_id: String,
    pub name: String,
    /// `chat` when it isn't said; a session runs on no other.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub capabilities: ModelCapabilities,
    /// The efforts it offers.
    #[serde(default, deserialize_with = "readable")]
    pub variants: Vec<ModelVariant>,
    #[serde(default)]
    pub experimental: ModelExperimental,
    /// `alpha`, `beta`, `deprecated` or `active`.
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub limit: ModelLimit,
}

fn yes() -> bool {
    true
}

impl ModelInfo {
    /// The model without an effort.
    pub fn reference(&self) -> ModelRef {
        ModelRef {
            provider_id: self.provider_id.clone(),
            id: self.id.clone(),
            variant: None,
        }
    }

    /// Whether a session can run on it.
    pub fn is_chat(&self) -> bool {
        self.kind.as_deref().is_none_or(|kind| kind == "chat")
    }
}

/// `Model.Capabilities`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ModelCapabilities {
    pub tools: bool,
    /// `text`, `image`, `pdf`, ….
    pub input: Vec<String>,
}

/// `Model.Variant`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ModelVariant {
    pub id: String,
}

/// `Model.Info.experimental`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ModelExperimental {
    /// The variant the provider takes when none is asked for.
    pub default_variant: Option<String>,
}

/// `Model.Info.limit`, in tokens; 0 when it isn't known.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ModelLimit {
    #[serde(deserialize_with = "count")]
    pub context: u64,
    #[serde(deserialize_with = "some_count")]
    pub input: Option<u64>,
    #[serde(deserialize_with = "count")]
    pub output: u64,
}

/// `Provider.Info`, for its name.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
}

/// `Agent.Info`: a mode of the session, or a sub-agent.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AgentInfo {
    pub id: String,
    pub name: String,
    /// The model it runs on when the session has none of its own.
    #[serde(default)]
    pub model: Option<ModelRef>,
    #[serde(default)]
    pub description: Option<String>,
    pub mode: AgentMode,
    #[serde(default)]
    pub hidden: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentMode {
    Subagent,
    Primary,
    All,
    #[serde(other)]
    Unknown,
}

/// `Command.Info`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CommandInfo {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// `Skill.Info`, without its text.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SkillInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// `Plugin.Info`. A folder has none until its plugins are loaded.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PluginInfo {
    #[serde(default)]
    pub id: Option<String>,
    pub state: PluginState,
}

/// `Plugin.State`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum PluginState {
    Active,
    Failed {
        error: String,
    },
    #[serde(other)]
    Unknown,
}

/// `Config.Entry`, as far as the driver needs it. What it leaves out may be a
/// provider's key.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ConfigEntry {
    /// A file, or what the launch or an administrator has set.
    Document { info: ConfigInfo },
    /// Also a `directory`, which was searched and sets nothing.
    #[serde(other)]
    Unknown,
}

/// `Config.Info`: `None` for what an entry says nothing of.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ConfigInfo {
    /// Whether OpenCode keeps the files as they were before each step.
    pub snapshots: Option<bool>,
}

/// Whether a folder's configuration lets OpenCode keep snapshots. The last
/// document that says so counts; when none does, it keeps them.
pub fn snapshots_enabled(entries: &[ConfigEntry]) -> bool {
    let said = |entry: &ConfigEntry| match entry {
        ConfigEntry::Document { info } => info.snapshots,
        ConfigEntry::Unknown => None,
    };
    entries.iter().rev().find_map(said).unwrap_or(true)
}

/// `Vcs.Info`, without its branches.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct VcsInfo {
    /// `git`, `hg`, …; `None` when the folder isn't in a repository.
    pub provider: Option<String>,
}

/// `ServerInfo`, without the name of the computer.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServerInfo {
    pub version: String,
    pub pid: u32,
}

// ---------------------------------------------------------------------------
// MCP servers
// ---------------------------------------------------------------------------

/// `Mcp.Server`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct McpServerInfo {
    pub name: String,
    pub status: McpStatus,
}

/// `Mcp.Status`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum McpStatus {
    Connected,
    Pending,
    Disabled,
    Failed {
        error: String,
    },
    NeedsAuth {
        error: String,
    },
    #[serde(other)]
    Unknown,
}

/// `Mcp.ServerConfig`. `Debug` hides what [`McpServer`]'s does.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum McpServerConfig {
    Local {
        /// The program, then its arguments.
        command: Vec<String>,
        environment: BTreeMap<String, String>,
        /// Always `false` ([`Self::of`]).
        codemode: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        timeout: Option<McpTimeout>,
    },
    Remote {
        url: String,
        headers: BTreeMap<String, String>,
        /// Always `false`: OpenCode is not to sign in to it by itself.
        oauth: bool,
        /// Always `false` ([`Self::of`]).
        codemode: bool,
    },
}

/// How long a server may take over things, in milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpTimeout {
    /// One call of a tool.
    pub execution: u64,
}

impl McpServerConfig {
    /// The name `server` goes by, and its config. Its tools stay out of Code
    /// Mode, which would hide them behind the one tool `execute`: the model sees
    /// each as `<name>_<tool>`, and its calls are calls of their own.
    pub fn of(server: &McpServer) -> (&str, Self) {
        match server {
            McpServer::Stdio {
                name,
                command,
                args,
                env,
            } => {
                let program = command.to_string_lossy().into_owned();
                let config = Self::Local {
                    command: std::iter::once(program).chain(args.iter().cloned()).collect(),
                    environment: env.clone(),
                    codemode: false,
                    timeout: (name == CODEG_MCP_SERVER).then_some(McpTimeout {
                        execution: CODEG_MCP_CALL_LIMIT.as_millis() as u64,
                    }),
                };
                (name.as_str(), config)
            }
            McpServer::Http { name, url, headers } => {
                let config = Self::Remote {
                    url: url.clone(),
                    headers: headers.clone(),
                    oauth: false,
                    codemode: false,
                };
                (name.as_str(), config)
            }
        }
    }
}

impl fmt::Debug for McpServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local {
                command,
                environment,
                ..
            } => f
                .debug_struct("Local")
                .field("command", &command.first())
                .field("environment", &environment.keys().collect::<Vec<_>>())
                .finish(),
            Self::Remote { headers, .. } => f
                .debug_struct("Remote")
                .field("headers", &headers.keys().collect::<Vec<_>>())
                .finish(),
        }
    }
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

/// One event of a server's stream.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// `evt_…`. Some rows take their id from it ([`row_id_of`]). Empty for one
    /// Codeg made ([`Event::told`]).
    pub id: String,
    pub created: Option<Millis>,
    /// The session it is about, a sub-agent's included; [`GLOBAL_SESSION`] for
    /// an MCP server's form; `None` for one about a folder or the server.
    pub session: Option<String>,
    /// Its place among the session's events. Deltas, progress, usage, requests
    /// and jobs have none.
    pub durable: Option<Durable>,
    /// The folder it came from.
    pub location: Option<LocationRef>,
    /// What the row it writes gets as its `metadata`.
    pub metadata: Option<Map<String, Value>>,
    pub body: EventBody,
}

/// `Event.DurableEnvelope`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Durable {
    /// The session it is counted in, or for `worktree.resolved` the project.
    #[serde(rename = "aggregateID")]
    pub aggregate_id: String,
    /// Grows with every event that is counted; gaps are fine.
    pub seq: u64,
}

impl Event {
    /// The event of a frame; `None` for one that is no event at all.
    pub fn read(frame: Value) -> Option<Self> {
        let Value::Object(mut frame) = frame else {
            return None;
        };
        let kind: String = take(&mut frame, "type")?;
        let data = frame
            .remove("data")
            .unwrap_or_else(|| Value::Object(Map::new()));
        Some(Self {
            id: take(&mut frame, "id").unwrap_or_default(),
            created: take(&mut frame, "created"),
            session: session_of(&data),
            durable: take(&mut frame, "durable"),
            location: take(&mut frame, "location"),
            metadata: take(&mut frame, "metadata"),
            body: EventBody::read(&kind, data),
        })
    }

    /// An event for something Codeg asked for instead of being told, such as
    /// the goal of `session` after a run.
    pub fn told(session: impl Into<String>, body: EventBody) -> Self {
        Self {
            id: String::new(),
            created: None,
            session: Some(session.into()),
            durable: None,
            location: None,
            metadata: None,
            body,
        }
    }

    /// Whether it is about `session` itself, not about one of its sub-agents'.
    pub fn is_of(&self, session: &str) -> bool {
        self.session.as_deref() == Some(session)
    }
}

/// The session an event's data names: its own `sessionID`, or that of the form
/// or the job in it. A shell is the one's that started it.
fn session_of(data: &Value) -> Option<String> {
    let named = |value: &Value| {
        let session = value.get("sessionID")?.as_str()?;
        Some(session.to_owned())
    };
    named(data)
        .or_else(|| named(data.get("form")?))
        .or_else(|| named(data.get("info")?))
        .or_else(|| named(data.get("info")?.get("metadata")?))
}

macro_rules! event_bodies {
    (
        bare { $( $(#[$bare_meta:meta])* $bare:ident = $bare_kind:literal, )+ }
        data { $( $(#[$meta:meta])* $variant:ident($data:ty) = $kind:literal, )+ }
    ) => {
        /// What an [`Event`] says. The names of the events of a session leave
        /// out `Session`.
        // Read, looked at and dropped, never kept in bulk: a box around the big
        // ones would only complicate matching.
        #[allow(clippy::large_enum_variant)]
        #[derive(Debug, Clone, PartialEq)]
        pub enum EventBody {
            $( $(#[$bare_meta])* $bare, )+
            $( $(#[$meta])* $variant($data), )+
            /// One Codeg knows and has no use for, by its type.
            Ignored(String),
            /// One Codeg doesn't know, or can't read: worth a warning in the
            /// log, by its type alone.
            Unknown { kind: String, data: Value },
        }

        impl EventBody {
            /// Every type with a variant of its own.
            pub const KINDS: &'static [&'static str] = &[ $( $bare_kind, )+ $( $kind, )+ ];

            /// The event's `type`.
            pub fn kind(&self) -> &str {
                match self {
                    $( Self::$bare => $bare_kind, )+
                    $( Self::$variant(_) => $kind, )+
                    Self::Ignored(kind) | Self::Unknown { kind, .. } => kind,
                }
            }

            /// The body of an event of type `kind`.
            pub fn read(kind: &str, data: Value) -> Self {
                let read = match kind {
                    $( $bare_kind => Some(Self::$bare), )+
                    $( $kind => <$data>::deserialize(&data).ok().map(Self::$variant), )+
                    _ if is_ignored(kind) => Some(Self::Ignored(kind.to_owned())),
                    _ => None,
                };
                read.unwrap_or_else(|| Self::Unknown {
                    kind: kind.to_owned(),
                    data,
                })
            }
        }
    };
}

event_bodies! {
    bare {
        /// The first frame of every stream.
        ServerConnected = "server.connected",
        /// The folder's services were shut down, and with them the MCP servers
        /// added to it.
        LocationShutdown = "location.shutdown",
        ProviderUpdated = "provider.updated",
        ModelUpdated = "model.updated",
        AgentUpdated = "agent.updated",
        CommandUpdated = "command.updated",
        SkillUpdated = "skill.updated",
        PluginUpdated = "plugin.updated",
        Deleted = "session.deleted",
        /// The session is busy until one of the other three.
        ExecutionStarted = "session.execution.started",
        ExecutionSucceeded = "session.execution.succeeded",
        RevertCleared = "session.revert.cleared",
    }
    data {
        Created(Created) = "session.created",
        Forked(Forked) = "session.forked",
        AgentSelected(AgentSelected) = "session.agent.selected",
        ModelSelected(ModelSelected) = "session.model.selected",
        Moved(Moved) = "session.moved",
        Renamed(Renamed) = "session.renamed",
        InboxEnqueued(InboxEnqueued) = "session.inbox.enqueued",
        /// The item became a message, under its id: the model reads it next.
        InboxDelivered(InboxRef) = "session.inbox.delivered",
        InboxCancelled(InboxRef) = "session.inbox.cancelled",
        InboxDeliveryChanged(InboxDeliveryChanged) = "session.inbox.delivery.changed",
        ExecutionFailed(ExecutionFailed) = "session.execution.failed",
        ExecutionInterrupted(ExecutionInterrupted) = "session.execution.interrupted",
        Synthetic(Synthetic) = "session.synthetic",
        SkillActivated(SkillActivated) = "session.skill.activated",
        /// A command the user ran, not one of the agent's.
        SessionShellStarted(SessionShellStarted) = "session.shell.started",
        SessionShellEnded(SessionShellEnded) = "session.shell.ended",
        /// A request to the model; what follows is the assistant message it
        /// names.
        StepStarted(StepStarted) = "session.step.started",
        StepEnded(StepEnded) = "session.step.ended",
        StepFailed(StepFailed) = "session.step.failed",
        TextStarted(PartStarted) = "session.text.started",
        TextDelta(PartDelta) = "session.text.delta",
        TextEnded(PartEnded) = "session.text.ended",
        ReasoningStarted(PartStarted) = "session.reasoning.started",
        ReasoningDelta(PartDelta) = "session.reasoning.delta",
        ReasoningEnded(PartEnded) = "session.reasoning.ended",
        ToolInputStarted(ToolInputStarted) = "session.tool.input.started",
        ToolInputDelta(ToolInputDelta) = "session.tool.input.delta",
        ToolInputEnded(ToolInputEnded) = "session.tool.input.ended",
        ToolCalled(ToolCalled) = "session.tool.called",
        ToolProgress(ToolProgress) = "session.tool.progress",
        ToolSuccess(ToolSuccess) = "session.tool.success",
        ToolFailed(ToolFailed) = "session.tool.failed",
        /// The step is tried again at `at`, unless it is stopped; the next
        /// step's start ends the wait.
        RetryScheduled(RetryScheduled) = "session.retry.scheduled",
        CompactionStarted(CompactionStarted) = "session.compaction.started",
        CompactionDelta(CompactionDelta) = "session.compaction.delta",
        CompactionEnded(CompactionEnded) = "session.compaction.ended",
        CompactionFailed(CompactionFailed) = "session.compaction.failed",
        RevertStaged(RevertStaged) = "session.revert.staged",
        /// The message and everything after it is gone.
        RevertCommitted(RevertCommitted) = "session.revert.committed",
        /// The parts of an assistant message were replaced.
        MessageContentUpdated(MessageContentUpdated) = "session.message.content.updated",
        PermissionAsked(PermissionRequest) = "permission.asked",
        PermissionReplied(PermissionReplied) = "permission.replied",
        FormCreated(FormCreated) = "form.created",
        /// Answered, here or by another client.
        FormReplied(FormRef) = "form.replied",
        FormCancelled(FormRef) = "form.cancelled",
        JobUpdated(JobUpdated) = "experimental.job.updated",
        /// Any command starts one, the agent's in the foreground too.
        ShellCreated(ShellCreated) = "shell.created",
        ShellExited(ShellExited) = "shell.exited",
        McpStatusChanged(McpStatusChanged) = "mcp.status.changed",
        GoalChanged(GoalChanged) = "rpc.opencode.goal.changed",
    }
}

/// The types 2.6.7 has that say nothing the driver needs: what other clients
/// show, or what another event says too.
fn is_ignored(kind: &str) -> bool {
    const FAMILIES: &[&str] = &[
        "experimental.mcp.",
        "experimental.push.",
        "experimental.space.",
        "installation.",
        "persistent-pty.",
        "pty.",
        // A plugin's; the goal's is known by its name.
        "rpc.",
        "session.asset.",
        "tui.",
        "vcs.",
        "worktree.",
        "workspace.",
    ];
    const KINDS: &[&str] = &[
        "artifact.updated",
        "config.updated",
        "credential.switched",
        "credential.updated",
        "filesystem.changed",
        "integration.updated",
        "lsp.updated",
        "mcp.resources.changed",
        "mcp.tools.changed",
        "models-dev.refreshed",
        "project.updated",
        "reference.updated",
        "session.archived",
        "session.idle",
        "session.instructions.updated",
        "session.metadata.updated",
        "session.permissions",
        "session.status",
        "session.step.first-token",
        "session.step.streamed",
        "session.tool.durable",
        "session.unarchived",
        "session.usage.recorded",
        "session.usage.updated",
        "session.viewed",
        "shell.deleted",
        "websearch.updated",
    ];
    FAMILIES.iter().any(|family| kind.starts_with(family)) || KINDS.contains(&kind)
}

/// `session.created`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Created {
    /// The session whose sub-agent this one is.
    #[serde(default, rename = "parentID")]
    pub parent_id: Option<String>,
    pub location: LocationRef,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<ModelRef>,
}

/// `session.forked`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Forked {
    #[serde(rename = "parentID")]
    pub parent_id: String,
}

/// `session.agent.selected`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AgentSelected {
    pub agent: String,
}

/// `session.model.selected`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ModelSelected {
    pub model: ModelRef,
}

/// `session.moved`: the session works in another folder now.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Moved {
    pub location: LocationRef,
}

/// `session.renamed`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Renamed {
    pub title: String,
}

/// `session.inbox.enqueued`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct InboxEnqueued {
    #[serde(rename = "inboxID")]
    pub inbox_id: String,
    pub item: InboxItem,
}

/// `session.inbox.delivered`, `session.inbox.cancelled`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct InboxRef {
    #[serde(rename = "inboxID")]
    pub inbox_id: String,
}

/// `session.inbox.delivery.changed`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct InboxDeliveryChanged {
    #[serde(rename = "inboxID")]
    pub inbox_id: String,
    pub delivery: Delivery,
}

/// `session.execution.failed`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ExecutionFailed {
    pub error: SessionError,
}

/// `session.execution.interrupted`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ExecutionInterrupted {
    pub reason: InterruptReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InterruptReason {
    User,
    /// The server is going: another one goes on with the run.
    Shutdown,
    Superseded,
    Inactivity,
    #[serde(other)]
    Unknown,
}

/// `session.synthetic`: a note to the model that no inbox item brought.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Synthetic {
    pub text: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub metadata: Option<Map<String, Value>>,
}

/// `session.skill.activated`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SkillActivated {
    pub id: String,
    pub name: String,
    pub text: String,
}

/// `session.shell.started`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SessionShellStarted {
    pub shell: ShellInfo,
}

/// `session.shell.ended`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SessionShellEnded {
    pub shell: ShellInfo,
    pub output: ShellOutput,
}

/// `session.step.started`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StepStarted {
    #[serde(rename = "assistantMessageID")]
    pub message_id: String,
    pub agent: String,
    pub model: ModelRef,
    /// The row's creation time.
    pub started: Millis,
}

/// `session.step.ended`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StepEnded {
    #[serde(rename = "assistantMessageID")]
    pub message_id: String,
    pub finish: FinishReason,
    #[serde(default)]
    pub tokens: TokenUsage,
    /// The files it changed, relative to the folder.
    #[serde(default)]
    pub files: Vec<String>,
}

/// `LLM.FinishReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FinishReason {
    Stop,
    Length,
    ToolCalls,
    ContentFilter,
    Error,
    #[serde(other)]
    Unknown,
}

/// `session.step.failed`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StepFailed {
    #[serde(rename = "assistantMessageID")]
    pub message_id: String,
    pub error: SessionError,
    /// `content-filter`, when that is why.
    #[serde(default)]
    pub finish: Option<FinishReason>,
    #[serde(default)]
    pub tokens: Option<TokenUsage>,
}

/// `session.text.started`, `session.reasoning.started`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PartStarted {
    #[serde(rename = "assistantMessageID")]
    pub message_id: String,
    /// Which text, or which reasoning, of the message it is.
    pub ordinal: usize,
}

/// `session.text.delta`, `session.reasoning.delta`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PartDelta {
    #[serde(rename = "assistantMessageID")]
    pub message_id: String,
    pub ordinal: usize,
    pub delta: String,
}

/// `session.text.ended`, `session.reasoning.ended`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PartEnded {
    #[serde(rename = "assistantMessageID")]
    pub message_id: String,
    pub ordinal: usize,
    /// All of it.
    pub text: String,
}

/// `session.tool.input.started`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ToolInputStarted {
    #[serde(rename = "assistantMessageID")]
    pub message_id: String,
    /// The call's.
    pub id: String,
    /// The tool's.
    pub name: String,
}

/// `session.tool.input.delta`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ToolInputDelta {
    #[serde(rename = "assistantMessageID")]
    pub message_id: String,
    pub id: String,
    pub delta: String,
}

/// `session.tool.input.ended`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ToolInputEnded {
    #[serde(rename = "assistantMessageID")]
    pub message_id: String,
    pub id: String,
    pub text: String,
}

/// `session.tool.called`: the call runs, or was `executed` by the provider.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ToolCalled {
    #[serde(rename = "assistantMessageID")]
    pub message_id: String,
    pub id: String,
    pub input: Map<String, Value>,
    #[serde(default)]
    pub executed: bool,
}

/// `session.tool.progress`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ToolProgress {
    #[serde(rename = "assistantMessageID")]
    pub message_id: String,
    pub id: String,
    /// All of what is known now, a command's output so far among it: it takes
    /// the place of the metadata before.
    pub metadata: Map<String, Value>,
}

/// `session.tool.success`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ToolSuccess {
    #[serde(rename = "assistantMessageID")]
    pub message_id: String,
    pub id: String,
    /// `Tool.Content` entries.
    pub content: Vec<Value>,
    #[serde(default)]
    pub metadata: Option<Map<String, Value>>,
    #[serde(default)]
    pub executed: bool,
}

/// `session.tool.failed`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ToolFailed {
    #[serde(rename = "assistantMessageID")]
    pub message_id: String,
    pub id: String,
    pub error: SessionError,
    #[serde(default)]
    pub content: Option<Vec<Value>>,
    #[serde(default)]
    pub metadata: Option<Map<String, Value>>,
    #[serde(default)]
    pub executed: bool,
}

/// `session.retry.scheduled`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RetryScheduled {
    #[serde(rename = "assistantMessageID")]
    pub message_id: String,
    pub attempt: u32,
    pub at: Millis,
    pub error: SessionError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompactionReason {
    Auto,
    Manual,
    #[serde(other)]
    Unknown,
}

/// `session.compaction.started`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CompactionStarted {
    pub reason: CompactionReason,
    /// The inbox item that asked for it, whose id the row takes; an automatic
    /// one takes the event's ([`row_id_of`]).
    #[serde(default, rename = "inputID")]
    pub input_id: Option<String>,
}

/// `session.compaction.delta`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CompactionDelta {
    pub text: String,
}

/// `session.compaction.ended`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CompactionEnded {
    pub reason: CompactionReason,
    /// The summary, all of it.
    pub text: String,
    #[serde(default)]
    pub model: Option<ModelRef>,
}

/// `session.compaction.failed`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CompactionFailed {
    pub reason: CompactionReason,
    pub error: SessionError,
    #[serde(default, rename = "inputID")]
    pub input_id: Option<String>,
}

/// `session.revert.staged`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RevertStaged {
    pub revert: Revert,
}

/// `session.revert.committed`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RevertCommitted {
    /// The first message that went.
    pub to: String,
}

/// `session.message.content.updated`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MessageContentUpdated {
    #[serde(rename = "messageID")]
    pub message_id: String,
    /// The row's `content`, all of it.
    pub content: Vec<Value>,
}

/// `permission.replied`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PermissionReplied {
    #[serde(rename = "requestID")]
    pub request_id: String,
    pub reply: PermissionReply,
}

/// `form.created`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct FormCreated {
    pub form: FormInfo,
}

/// `form.replied`, whose answer is left unread, and `form.cancelled`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FormRef {
    pub id: String,
}

/// `experimental.job.updated`: a job started, went to the background, or
/// ended.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct JobUpdated {
    pub info: JobInfo,
}

/// `shell.created`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ShellCreated {
    pub info: ShellInfo,
}

/// `shell.exited`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ShellExited {
    pub id: String,
    pub status: ShellStatus,
    #[serde(default)]
    pub exit: Option<Number>,
}

/// `mcp.status.changed`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct McpStatusChanged {
    pub server: String,
}

/// The goal plugin's `changed`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GoalChanged {
    /// `None`: it was cleared.
    #[serde(default)]
    pub goal: Option<GoalState>,
}

/// The place `frame` gives, when it is the marker a session's log ends with
/// (`EventLog.Synced`): `Some(None)` for a session without an event.
pub fn log_synced(frame: &Value) -> Option<Option<u64>> {
    let marker = frame.get("type")?.as_str()? == "log.synced";
    marker.then(|| frame.get("seq").and_then(Value::as_u64))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The body of a frame of the source's own fixtures
    /// (`cli-rs/parity/fixtures/F.7/folds.json`), which leave the envelope's
    /// `aggregateID` a dummy.
    fn body(kind: &str, data: Value) -> EventBody {
        let frame = json!({
            "id": "evt_9000",
            "created": 1000,
            "type": kind,
            "durable": { "aggregateID": "x", "seq": 0, "version": 1 },
            "data": data,
            "location": { "directory": "/project" },
        });
        Event::read(frame).expect("an event").body
    }

    #[test]
    fn an_events_envelope_is_read() {
        let event = Event::read(json!({
            "id": "evt_9052",
            "created": 1052,
            "type": "session.tool.success",
            "durable": { "aggregateID": "ses_a", "seq": 7, "version": 2 },
            "data": {
                "sessionID": "ses_a",
                "assistantMessageID": "msg_0005",
                "id": "call_2",
                "content": [{ "type": "text", "text": "ok" }],
                "executed": true,
            },
            "location": { "directory": "/project" },
        }))
        .unwrap();

        assert_eq!(event.id, "evt_9052");
        assert_eq!(event.created, Some(Millis(1052)));
        assert!(event.is_of("ses_a"));
        assert_eq!(event.durable.as_ref().unwrap().seq, 7);
        assert_eq!(event.location, Some(LocationRef::new("/project")));
        assert_eq!(event.body.kind(), "session.tool.success");
        let EventBody::ToolSuccess(success) = event.body else {
            panic!("not a tool's success");
        };
        assert_eq!(success.content, [json!({ "type": "text", "text": "ok" })]);
        assert!(success.executed);
    }

    #[test]
    fn a_frame_without_a_type_is_no_event_and_the_first_frame_has_no_time() {
        assert_eq!(Event::read(json!({ "id": "evt_1" })), None);
        assert_eq!(Event::read(json!([])), None);

        let connected = json!({ "id": "evt_9109", "type": "server.connected", "data": {} });
        let connected = Event::read(connected).unwrap();
        assert_eq!(connected.body, EventBody::ServerConnected);
        assert_eq!((connected.created, connected.session), (None, None));
    }

    /// One of each type the driver uses, as the source's fixtures have them.
    #[test]
    fn every_event_the_driver_uses_is_read() {
        let error = json!({ "type": "provider.error", "message": "boom" });
        let tokens = json!({
            "input": 1, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 },
        });
        let shell = json!({
            "id": "sh_1", "status": "exited", "command": "ls", "cwd": "/project",
            "shell": "bash", "file": "/tmp/sh_1", "metadata": { "sessionID": "ses_a" },
            "time": { "started": 13 }, "exit": 0,
        });
        let part = json!({
            "sessionID": "ses_a", "assistantMessageID": "msg_0005", "ordinal": 0,
            "delta": "lo", "text": "hello",
        });
        let call = json!({
            "sessionID": "ses_a", "assistantMessageID": "msg_0005", "id": "call_1",
            "name": "edit", "delta": "}", "text": "{}", "input": { "command": "ls" },
            "executed": false, "metadata": { "lines": 3 }, "error": error,
            "content": [{ "type": "text", "text": "ok" }],
        });
        let inbox = json!({
            "sessionID": "ses_a", "inboxID": "msg_0007", "delivery": "queue",
            "item": { "type": "user", "payload": { "text": "queued" }, "delivery": "queue" },
        });
        let examples = [
            ("server.connected", json!({})),
            ("location.shutdown", json!({})),
            ("provider.updated", json!({})),
            ("model.updated", json!({})),
            ("agent.updated", json!({})),
            ("command.updated", json!({})),
            ("skill.updated", json!({})),
            ("plugin.updated", json!({})),
            ("session.deleted", json!({ "sessionID": "ses_a" })),
            ("session.execution.started", json!({ "sessionID": "ses_a" })),
            ("session.execution.succeeded", json!({ "sessionID": "ses_a" })),
            ("session.revert.cleared", json!({ "sessionID": "ses_a" })),
            (
                "session.created",
                json!({
                    "sessionID": "ses_b", "projectID": "x", "location": { "directory": "x" },
                    "slug": "x", "version": "x", "parentID": "ses_a",
                }),
            ),
            (
                "session.forked",
                json!({
                    "sessionID": "ses_a", "parentID": "ses_x",
                    "boundary": { "type": "before", "messageID": "msg_x" },
                }),
            ),
            (
                "session.agent.selected",
                json!({ "sessionID": "ses_a", "agent": "plan", "previous": "build" }),
            ),
            (
                "session.model.selected",
                json!({ "sessionID": "ses_a", "model": { "id": "n", "providerID": "p" } }),
            ),
            (
                "session.moved",
                json!({
                    "sessionID": "ses_a", "location": { "directory": "/other" },
                    "projectID": "other", "subpath": "sub",
                }),
            ),
            (
                "session.renamed",
                json!({ "sessionID": "ses_a", "title": "Renamed" }),
            ),
            ("session.inbox.enqueued", inbox.clone()),
            ("session.inbox.delivered", inbox.clone()),
            ("session.inbox.cancelled", inbox.clone()),
            ("session.inbox.delivery.changed", inbox),
            (
                "session.execution.failed",
                json!({ "sessionID": "ses_a", "error": error }),
            ),
            (
                "session.execution.interrupted",
                json!({ "sessionID": "ses_a", "reason": "user" }),
            ),
            (
                "session.synthetic",
                json!({ "sessionID": "ses_a", "text": "note", "description": "Note" }),
            ),
            (
                "session.skill.activated",
                json!({ "sessionID": "ses_a", "id": "x", "name": "x", "text": "x" }),
            ),
            (
                "session.shell.started",
                json!({ "sessionID": "ses_a", "shell": shell }),
            ),
            (
                "session.shell.ended",
                json!({
                    "sessionID": "ses_a", "shell": shell,
                    "output": { "output": "out", "cursor": 3, "size": 3, "truncated": false },
                }),
            ),
            (
                "session.step.started",
                json!({
                    "sessionID": "ses_a", "assistantMessageID": "msg_0008", "agent": "build",
                    "model": { "id": "m", "providerID": "p" }, "started": 30,
                }),
            ),
            (
                "session.step.ended",
                json!({
                    "sessionID": "ses_a", "assistantMessageID": "msg_0005", "finish": "stop",
                    "cost": 1, "tokens": tokens,
                }),
            ),
            (
                "session.step.failed",
                json!({
                    "sessionID": "ses_a", "assistantMessageID": "msg_0005", "error": error,
                }),
            ),
            ("session.text.started", part.clone()),
            ("session.text.delta", part.clone()),
            ("session.text.ended", part.clone()),
            ("session.reasoning.started", part.clone()),
            ("session.reasoning.delta", part.clone()),
            ("session.reasoning.ended", part),
            ("session.tool.input.started", call.clone()),
            ("session.tool.input.delta", call.clone()),
            ("session.tool.input.ended", call.clone()),
            ("session.tool.called", call.clone()),
            ("session.tool.progress", call.clone()),
            ("session.tool.success", call.clone()),
            ("session.tool.failed", call),
            (
                "session.retry.scheduled",
                json!({
                    "sessionID": "ses_a", "assistantMessageID": "msg_0005", "attempt": 2,
                    "at": 99, "error": error,
                }),
            ),
            (
                "session.compaction.started",
                json!({ "sessionID": "ses_a", "reason": "manual", "inputID": "msg_0009" }),
            ),
            (
                "session.compaction.delta",
                json!({ "sessionID": "ses_a", "text": "mary" }),
            ),
            (
                "session.compaction.ended",
                json!({
                    "sessionID": "ses_a", "reason": "auto", "text": "summary", "cost": 1,
                    "tokens": tokens,
                }),
            ),
            (
                "session.compaction.failed",
                json!({ "sessionID": "ses_a", "reason": "auto", "error": error }),
            ),
            (
                "session.revert.staged",
                json!({ "sessionID": "ses_a", "revert": { "messageID": "msg_0004" } }),
            ),
            (
                "session.revert.committed",
                json!({ "sessionID": "ses_a", "to": "msg_0004" }),
            ),
            (
                "session.message.content.updated",
                json!({
                    "sessionID": "ses_a", "messageID": "msg_0005",
                    "content": [{ "type": "text", "text": "hel" }],
                }),
            ),
            (
                "permission.asked",
                json!({
                    "id": "per_2", "sessionID": "ses_a", "action": "edit", "resources": ["a"],
                }),
            ),
            (
                "permission.replied",
                json!({ "sessionID": "ses_a", "requestID": "per_1", "reply": "once" }),
            ),
            (
                "form.created",
                json!({
                    "form": {
                        "id": "frm_2", "sessionID": "ses_a", "title": "Pick",
                        "fields": [{ "key": "x", "type": "string" }],
                    },
                }),
            ),
            (
                "form.replied",
                json!({ "id": "frm_1", "sessionID": "ses_a", "answer": {} }),
            ),
            (
                "form.cancelled",
                json!({ "id": "frm_1", "sessionID": "ses_a" }),
            ),
            (
                "experimental.job.updated",
                json!({
                    "info": {
                        "kind": "shell", "id": "x", "sessionID": "ses_x", "status": "running",
                        "time": { "started": 0 }, "shellID": "x", "command": "x",
                    },
                }),
            ),
            ("shell.created", json!({ "info": shell })),
            ("shell.exited", json!({ "id": "sh_1", "status": "running" })),
            ("mcp.status.changed", json!({ "server": "x" })),
            (
                "rpc.opencode.goal.changed",
                json!({ "sessionID": "ses_a", "goal": null }),
            ),
        ];

        for (kind, data) in &examples {
            let read = body(kind, data.clone());
            let known = !matches!(read, EventBody::Unknown { .. } | EventBody::Ignored(_));
            assert!(known, "{kind}: {read:?}");
            assert_eq!(read.kind(), *kind);
        }
        for kind in EventBody::KINDS {
            let shown = examples.iter().any(|(example, _)| example == kind);
            assert!(shown, "no example of {kind}");
        }
    }

    #[test]
    fn what_codeg_has_no_use_for_is_told_from_what_it_does_not_know() {
        for kind in [
            "session.usage.updated",
            "session.status",
            "tui.toast.show",
            "persistent-pty.added",
            "experimental.space.updated",
            "rpc.x",
        ] {
            assert_eq!(body(kind, json!({})), EventBody::Ignored(kind.to_owned()));
        }

        let data = json!({ "sessionID": "ses_a", "colour": "blue" });
        let unknown = |kind: &str| EventBody::Unknown {
            kind: kind.to_owned(),
            data: data.clone(),
        };
        assert_eq!(body("session.painted", data.clone()), unknown("session.painted"));
        // A type it knows, with other data than it reads.
        assert_eq!(body("session.renamed", data.clone()), unknown("session.renamed"));
    }

    #[test]
    fn new_fields_and_new_words_do_not_make_an_event_unreadable() {
        let read = body(
            "session.step.ended",
            json!({
                "sessionID": "ses_a", "assistantMessageID": "msg_0005", "finish": "paused",
                "tokens": { "input": 2.0, "output": 3, "cache": { "read": 4 }, "audio": 9 },
                "mood": "good",
            }),
        );
        let EventBody::StepEnded(step) = read else {
            panic!("{read:?}");
        };
        assert_eq!(step.finish, FinishReason::Unknown);
        assert_eq!(step.tokens.total(), 9);
    }

    #[test]
    fn an_event_belongs_to_the_session_its_data_names() {
        let session = |kind: &str, data: Value| {
            let frame = json!({ "id": "evt_1", "type": kind, "data": data });
            Event::read(frame).unwrap().session
        };
        let form = json!({
            "form": {
                "id": "frm_1", "sessionID": "global", "title": "Ask",
                "fields": [{ "key": "x", "type": "string" }],
            },
        });
        assert_eq!(session("form.created", form).as_deref(), Some(GLOBAL_SESSION));
        let job = json!({ "info": { "sessionID": "ses_x" } });
        assert_eq!(
            session("experimental.job.updated", job).as_deref(),
            Some("ses_x")
        );
        let shell = json!({ "info": { "id": "sh_3", "metadata": { "sessionID": "ses_a" } } });
        assert_eq!(session("shell.created", shell).as_deref(), Some("ses_a"));
        assert_eq!(session("model.updated", json!({})), None);
    }

    /// `schema/test/session-error.test.ts`.
    #[test]
    fn a_failure_keeps_what_the_provider_said() {
        let limited: SessionError = serde_json::from_value(json!({
            "type": "provider.rate-limit",
            "message": "Slow down",
            "status": 429,
            "response": { "body": "{\"error\":{}}" },
        }))
        .unwrap();
        assert_eq!(limited.kind, "provider.rate-limit");
        assert_eq!(limited.status, Some(429));
        assert_eq!(limited.response.unwrap().body, "{\"error\":{}}");

        let free: SessionError = serde_json::from_value(json!({
            "type": "provider.free-limit",
            "message": "Free usage exceeded",
            "retryAfterMs": 3_600_000,
        }))
        .unwrap();
        assert_eq!(free.retry_after_ms, Some(3_600_000));
    }

    #[test]
    fn a_message_is_the_row_history_reads() {
        let row: SessionMessage = serde_json::from_value(json!({
            "id": "msg_0001", "type": "user", "text": "hello", "time": { "created": 10 },
        }))
        .unwrap();
        assert!(row.is_user());
        assert_eq!(row.created(), Some(Millis(10)));
        let stored = row.stored(3);
        assert_eq!((stored.id, stored.seq, stored.kind), ("msg_0001", 3, "user"));
        assert_eq!(
            *stored.data,
            json!({ "text": "hello", "time": { "created": 10 } })
        );

        let nameless = json!({ "type": "user", "text": "hello" });
        assert!(serde_json::from_value::<SessionMessage>(nameless).is_err());
    }

    #[test]
    fn a_page_of_messages_says_where_the_next_one_starts() {
        let page: MessagePage = serde_json::from_value(json!({
            "data": [
                {
                    "id": "msg_0002", "type": "assistant", "agent": "build",
                    "model": { "providerID": "p", "id": "m" },
                    "content": [{ "type": "text", "text": "done" }],
                    "time": { "created": 11, "completed": 12 },
                },
                { "text": "no id and no type" },
                { "id": "msg_0001", "type": "user", "text": "hello", "time": { "created": 10 } },
            ],
            "cursor": { "next": "msg_0001" },
        }))
        .unwrap();
        let ids: Vec<&str> = page.messages.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, ["msg_0002", "msg_0001"]);
        assert_eq!(page.next.as_deref(), Some("msg_0001"));

        let last = json!({ "data": [], "cursor": {} });
        let last: MessagePage = serde_json::from_value(last).unwrap();
        assert_eq!(last, MessagePage::default());
    }

    #[test]
    fn a_session_and_its_staged_rewind_are_read() {
        let session: SessionInfo = serde_json::from_value(json!({
            "id": "ses_b", "projectID": "project", "agent": "build",
            "model": { "providerID": "p", "id": "m" }, "title": "Title ses_b", "cost": 0.5,
            "tokens": {
                "input": 1, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 },
            },
            "time": { "created": 1, "updated": 2 }, "location": { "directory": "/project" },
            "parentID": "ses_a", "outcome": "interrupted",
            "revert": {
                "messageID": "msg_0004",
                "files": [
                    {
                        "file": "a.txt", "patch": "", "additions": 1, "deletions": 0,
                        "status": "added",
                    },
                    { "path": "written by an older version" },
                ],
            },
        }))
        .unwrap();
        assert_eq!(session.parent_id.as_deref(), Some("ses_a"));
        assert_eq!(session.project_id.as_deref(), Some("project"));
        assert_eq!(session.model.unwrap().value(), "p/m");
        assert_eq!(session.outcome, Some(Outcome::Interrupted));
        let revert = session.revert.unwrap();
        assert_eq!(revert.message_id, "msg_0004");
        let files: Vec<&str> = revert.files.iter().map(|file| file.file.as_str()).collect();
        assert_eq!(files, ["a.txt"]);
    }

    #[test]
    fn an_inbox_item_keeps_its_payload_as_sent() {
        let info: InboxInfo = serde_json::from_value(json!({
            "id": "msg_0006", "sessionID": "ses_a", "time": { "created": 18 }, "type": "user",
            "delivery": "steer", "payload": { "text": "next", "agents": [{ "name": "explore" }] },
        }))
        .unwrap();
        assert_eq!(info.item.kind, InboxKind::User);
        assert_eq!(info.item.delivery, Delivery::Steer);
        assert_eq!(info.item.text(), Some("next"));
        assert_eq!(
            Value::Object(info.item.payload),
            json!({ "text": "next", "agents": [{ "name": "explore" }] })
        );
    }

    #[test]
    fn a_jobs_kind_says_what_else_it_has() {
        let job = |kind: Value| {
            let mut job = json!({
                "id": "job_1", "sessionID": "ses_a", "status": "running",
                "time": { "started": 5 },
            });
            let (fields, kind) = (job.as_object_mut().unwrap(), kind.as_object().unwrap());
            fields.extend(kind.clone());
            serde_json::from_value::<JobInfo>(job).unwrap().kind
        };
        assert_eq!(
            job(json!({
                "kind": "subagent", "childSessionID": "ses_b", "agent": "explore",
                "description": "Look around",
            })),
            JobKind::Subagent {
                child_session_id: "ses_b".to_owned(),
                agent: "explore".to_owned(),
                description: "Look around".to_owned(),
            }
        );
        assert_eq!(job(json!({ "kind": "codemode" })), JobKind::CodeMode);
        assert_eq!(job(json!({ "kind": "dream", "depth": 2 })), JobKind::Unknown);
    }

    #[test]
    fn a_form_is_read_with_its_conditions() {
        let form: FormInfo = serde_json::from_value(json!({
            "id": "frm_1", "sessionID": "ses_a", "title": "Deploy",
            "metadata": { "kind": "question" },
            "fields": [
                {
                    "key": "target", "type": "string", "required": true, "custom": true,
                    "options": [{ "value": "prod", "label": "Production" }],
                },
                {
                    "key": "replicas", "type": "integer", "minimum": 1,
                    "when": [{ "key": "target", "op": "eq", "value": "prod" }],
                },
                { "key": "where", "type": "multiselect", "options": [], "minItems": 1 },
                { "key": "sign", "type": "external", "url": "https://example.invalid/a" },
                { "key": "later", "type": "hologram" },
            ],
        }))
        .unwrap();
        assert!(form.is_question());
        let FormFieldKind::String { options, custom, .. } = &form.fields[0].kind else {
            panic!("{:?}", form.fields[0]);
        };
        assert_eq!(options[0].label, "Production");
        assert!(*custom && form.fields[0].required);
        assert_eq!(form.fields[1].when[0].op, FormOp::Eq);
        assert!(matches!(
            &form.fields[1].kind,
            FormFieldKind::Integer { minimum: Some(minimum), .. } if minimum.as_i64() == Some(1)
        ));
        assert!(matches!(
            form.fields[2].kind,
            FormFieldKind::Multiselect { min_items: Some(1), .. }
        ));
        assert!(matches!(form.fields[3].kind, FormFieldKind::External { .. }));
        assert_eq!(form.fields[4].kind, FormFieldKind::Unknown);
    }

    /// `schema/test/model.test.ts`: a model with only what it must have.
    #[test]
    fn a_model_is_read_and_named_as_the_option_names_it() {
        let model: ModelInfo = serde_json::from_value(json!({
            "id": "openai/gpt-5.5", "modelID": "gpt-5.5", "providerID": "openrouter",
            "name": "GPT-5.5",
            "capabilities": { "tools": true, "input": ["text", "image"], "output": ["text"] },
            "variants": [{ "id": "high", "settings": { "reasoningEffort": "high" } }],
            "experimental": { "defaultVariant": "high" },
            "time": { "released": 0 }, "cost": [], "status": "active", "enabled": true,
            "limit": { "context": 200_000, "output": 32_000 },
        }))
        .unwrap();
        assert!(model.is_chat() && model.enabled);
        assert_eq!(model.variants[0].id, "high");
        assert_eq!(model.experimental.default_variant.as_deref(), Some("high"));
        assert_eq!(model.limit.context, 200_000);

        let reference = model.reference();
        assert_eq!(reference.value(), "openrouter/openai/gpt-5.5");
        assert_eq!(ModelRef::parse(&reference.value()), Some(reference));
        assert_eq!(ModelRef::parse("gpt-5.5"), None);
        assert_eq!(ModelRef::parse("openai/"), None);
    }

    #[test]
    fn what_is_sent_has_the_routes_names_and_leaves_out_what_is_not_set() {
        let prompt = PromptInput {
            id: "msg_0001".to_owned(),
            text: "hello".to_owned(),
            files: vec![FileAttachment {
                uri: "file:///project/a.txt".to_owned(),
                name: Some("a.txt".to_owned()),
                description: None,
            }],
            skills: vec![SkillAttachment {
                id: "review".to_owned(),
            }],
            metadata: None,
            delivery: Delivery::Steer,
        };
        assert_eq!(
            serde_json::to_value(&prompt).unwrap(),
            json!({
                "id": "msg_0001", "text": "hello", "delivery": "steer",
                "files": [{ "uri": "file:///project/a.txt", "name": "a.txt" }],
                "skills": [{ "id": "review" }],
            })
        );

        let create = SessionCreate {
            id: "ses_1".to_owned(),
            model: ModelRef::parse("p/m"),
            location: Some(LocationRef::new("/project")),
            permissions: vec![PermissionRule {
                action: "bash".to_owned(),
                resource: "*".to_owned(),
                effect: PermissionEffect::Ask,
            }],
            ..SessionCreate::default()
        };
        assert_eq!(
            serde_json::to_value(&create).unwrap(),
            json!({
                "id": "ses_1", "model": { "providerID": "p", "id": "m" },
                "location": { "directory": "/project" },
                "permissions": [{ "action": "bash", "resource": "*", "effect": "ask" }],
            })
        );
    }

    #[test]
    fn an_mcp_server_is_handed_over_and_its_secrets_are_not_printed() {
        let server = McpServer::Stdio {
            name: "codeg-mcp".to_owned(),
            command: "/opt/codeg-mcp".into(),
            args: vec!["--stdio".to_owned()],
            env: BTreeMap::from([("TOKEN".to_owned(), "secret-token".to_owned())]),
        };
        let (name, config) = McpServerConfig::of(&server);
        assert_eq!(name, "codeg-mcp");
        assert_eq!(
            serde_json::to_value(&config).unwrap(),
            json!({
                "type": "local", "command": ["/opt/codeg-mcp", "--stdio"],
                "environment": { "TOKEN": "secret-token" }, "codemode": false,
                "timeout": { "execution": 86_400_000 },
            })
        );
        let printed = format!("{config:?}");
        assert!(printed.contains("TOKEN") && !printed.contains("secret-token"));
        let users = McpServer::Stdio {
            name: "files".to_owned(),
            command: "/opt/files".into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        };
        let users = serde_json::to_value(McpServerConfig::of(&users).1).unwrap();
        assert!(users.get("timeout").is_none(), "{users}");

        let attachment = FileAttachment {
            uri: "data:image/png;base64,AAAA".to_owned(),
            name: None,
            description: None,
        };
        let printed = format!("{attachment:?}");
        assert!(printed.contains("data:image/png;base64,…") && !printed.contains("AAAA"));

        let answer = FormAnswer(BTreeMap::from([("key".to_owned(), json!("sk-secret"))]));
        assert_eq!(format!("{answer:?}"), r#"{"key"}"#);
        assert_eq!(serde_json::to_value(&answer).unwrap(), json!({ "key": "sk-secret" }));
    }

    #[test]
    fn new_ids_have_opencodes_form_and_sort_by_age() {
        let ids: Vec<String> = (0..50).map(|_| new_message_id()).collect();
        for id in &ids {
            let rest = id.strip_prefix("msg_").expect("a message id");
            assert_eq!(rest.len(), 26);
            assert!(rest[..12].bytes().all(|byte| byte.is_ascii_hexdigit()));
            assert!(rest.bytes().all(|byte| byte.is_ascii_alphanumeric()));
        }
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(new_session_id().starts_with("ses_"));
        assert_eq!(row_id_of("evt_9052"), "msg_9052");
    }

    #[test]
    fn a_logs_marker_says_how_far_the_session_is() {
        let marker = json!({ "type": "log.synced", "aggregateID": "ses_a", "seq": 29 });
        assert_eq!(log_synced(&marker), Some(Some(29)));
        let marker = json!({ "type": "log.synced", "aggregateID": "ses_a" });
        assert_eq!(log_synced(&marker), Some(None));
        let event = json!({ "id": "evt_1", "type": "session.renamed", "seq": 4, "data": {} });
        assert_eq!(log_synced(&event), None);
    }

    #[test]
    fn the_last_document_that_says_so_decides_on_snapshots() {
        let entries = |entries: Value| -> Vec<ConfigEntry> {
            serde_json::from_value(entries).unwrap()
        };
        let off = json!({ "type": "document", "path": "/a", "info": { "snapshots": false } });
        let on = json!({ "type": "document", "path": "/b", "info": { "snapshots": true } });
        let other = json!({
            "type": "document",
            "info": { "model": "p/m", "providers": { "p": { "options": { "apiKey": "sk-1" } } } },
        });
        let folder = json!({ "type": "directory", "path": "/project/.opencode" });

        assert!(snapshots_enabled(&[]));
        assert!(snapshots_enabled(&entries(json!([folder, other]))));
        assert!(!snapshots_enabled(&entries(json!([on, off, other, folder]))));
        assert!(snapshots_enabled(&entries(json!([off, on]))));
        // Nothing of a key is kept.
        assert!(!format!("{:?}", entries(json!([other]))).contains("sk-1"));
    }
}
