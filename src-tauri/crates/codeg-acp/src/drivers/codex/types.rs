//! codex driver: `types` (task D1).
//!
//! Hand-written serde for the part of `codex app-server`'s JSON-RPC protocol
//! the driver uses (DESIGN §3.1): the envelope, the client methods, the server
//! notifications and the approval server requests. JSON Schema is never read
//! at run time; it is what CI diffs (`scripts/agent-schema-diff`).
//!
//! # Sources
//!
//! Field names follow the experimental export at `rust-v0.177.4`, checked
//! against the 0.179.0 export and the 0.179.0 recordings
//! (`codeg-acp/tests/recordings/codex/0.179.0`). Differences:
//!
//! - `CodexErrorInfo` gained `gatewaySpendLimitExceeded` in 0.179.0.
//! - `ThreadResumeResponse.itemsRevision` and
//!   `ThreadTurnsListResponse.itemsRevision` are new in 0.179.0.
//! - `ThreadStartResponse.isolatedDynamicTools` is new in 0.179.0 (not read).
//! - The 0.179.0 `turns/list` turn (`ThreadListTurn`) adds `metadata`; it is
//!   read as [`Turn::metadata`].
//!
//! The version floor is 0.166.0: a field an older server may leave out is an
//! `Option` (or defaults), so only identity fields are required.
//!
//! # Conventions
//!
//! - Codex omits the `jsonrpc` field, and so does Codeg.
//! - **Open enums and unions** read anything they don't know into an
//!   `Unknown(serde_json::Value)` variant that writes back what was read, so a
//!   new variant never fails a frame. A known variant whose payload doesn't
//!   decode is kept as `Unknown` too. The method unions ([`ServerNotification`],
//!   [`ServerRequest`]) do the same with `Unknown { method, params }`.
//! - Client → server params omit `None` fields. Server → client types write a
//!   `T | null` field as `null` and leave out a field the schema marks
//!   optional (`?`), the way Codex does, so a decoded frame written back has
//!   only keys the frame had (the recording tests check exactly that).

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

// ---------------------------------------------------------------------------
// Open-enum machinery.
// ---------------------------------------------------------------------------

/// An open string enum: each known wire string is a variant; anything else
/// (a new string, or not a string at all) is kept in `Unknown`.
macro_rules! open_string_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $( $(#[$vmeta:meta])* $variant:ident = $wire:literal, )+
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub enum $name {
            $( $(#[$vmeta])* $variant, )+
            /// A value this build doesn't know, kept as sent.
            Unknown(Value),
        }

        impl $name {
            /// The wire string; `None` for an unknown value that isn't one.
            pub fn as_wire(&self) -> Option<&str> {
                match self {
                    $( Self::$variant => Some($wire), )+
                    Self::Unknown(value) => value.as_str(),
                }
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                match self {
                    $( Self::$variant => serializer.serialize_str($wire), )+
                    Self::Unknown(value) => value.serialize(serializer),
                }
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = Value::deserialize(deserializer)?;
                let known = match value.as_str() {
                    $( Some($wire) => Some(Self::$variant), )+
                    _ => None,
                };
                Ok(known.unwrap_or(Self::Unknown(value)))
            }
        }
    };
}

/// An open union of objects tagged by the field `$tag`: each known tag
/// decodes into its struct (which never names the tag field); anything else
/// is kept in `Unknown`.
macro_rules! open_tagged_union {
    (
        $(#[$meta:meta])*
        pub enum $name:ident ($tag:literal) {
            $( $(#[$vmeta:meta])* $variant:ident($ty:ty) = $wire:literal, )+
        }
    ) => {
        $(#[$meta])*
        // Wire values are decoded, matched and moved on, never stored in
        // bulk: boxing the big variants would only complicate matching.
        #[allow(clippy::large_enum_variant)]
        #[derive(Debug, Clone, PartialEq)]
        pub enum $name {
            $( $(#[$vmeta])* $variant($ty), )+
            /// A variant this build doesn't know, or a known one whose
            /// payload didn't decode; kept as sent.
            Unknown(Value),
        }

        impl $name {
            /// The tag as sent.
            pub fn tag(&self) -> Option<&str> {
                match self {
                    $( Self::$variant(_) => Some($wire), )+
                    Self::Unknown(value) => value.get($tag).and_then(Value::as_str),
                }
            }

            pub fn is_unknown(&self) -> bool {
                matches!(self, Self::Unknown(_))
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                match self {
                    $( Self::$variant(inner) => serialize_tagged(serializer, $tag, $wire, inner), )+
                    Self::Unknown(value) => value.serialize(serializer),
                }
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = Value::deserialize(deserializer)?;
                let tag = value.get($tag).and_then(Value::as_str).map(str::to_owned);
                Ok(match tag.as_deref() {
                    $( Some($wire) => match decode_variant::<$ty>(stringify!($name), $wire, &value) {
                        Some(inner) => Self::$variant(inner),
                        None => Self::Unknown(value),
                    }, )+
                    _ => Self::Unknown(value),
                })
            }
        }
    };
}

/// A union keyed by JSON-RPC method: each known method decodes its params
/// into its struct; anything else is `Unknown { method, params }`.
macro_rules! method_union {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $( $(#[$vmeta:meta])* $variant:ident($ty:ty) = $method:literal, )+
        }
    ) => {
        $(#[$meta])*
        // As for `open_tagged_union!`: decoded, matched, moved on.
        #[allow(clippy::large_enum_variant)]
        #[derive(Debug, Clone, PartialEq)]
        pub enum $name {
            $( $(#[$vmeta])* $variant($ty), )+
            /// A method this build doesn't know, or a known one whose params
            /// didn't decode: passed through as sent.
            Unknown { method: String, params: Value },
        }

        impl $name {
            /// Every method with a typed variant.
            pub const METHODS: &'static [&'static str] = &[ $( $method, )+ ];

            /// The typed form of a frame's `method` and `params` (`Null` when
            /// the frame had none).
            pub fn from_parts(method: &str, params: Value) -> Self {
                let params = if params.is_null() { Value::Object(Map::new()) } else { params };
                match method {
                    $( $method => match decode_variant::<$ty>(stringify!($name), $method, &params) {
                        Some(inner) => Self::$variant(inner),
                        None => Self::Unknown { method: method.to_owned(), params },
                    }, )+
                    _ => Self::Unknown { method: method.to_owned(), params },
                }
            }

            pub fn method(&self) -> &str {
                match self {
                    $( Self::$variant(_) => $method, )+
                    Self::Unknown { method, .. } => method,
                }
            }

            /// The params, written back.
            pub fn params(&self) -> Result<Value, serde_json::Error> {
                match self {
                    $( Self::$variant(inner) => serde_json::to_value(inner), )+
                    Self::Unknown { params, .. } => Ok(params.clone()),
                }
            }

            pub fn is_unknown(&self) -> bool {
                matches!(self, Self::Unknown { .. })
            }
        }
    };
}

/// Client methods: a marker type per method tying its name to its params and
/// response, so `transport.call::<ThreadStart>(&params)` is checked.
macro_rules! client_methods {
    (
        $( $(#[$meta:meta])* $marker:ident = $method:literal ($params:ty) -> $response:ty; )+
    ) => {
        $(
            $(#[$meta])*
            #[derive(Debug, Clone, Copy)]
            pub enum $marker {}

            impl ClientMethod for $marker {
                const METHOD: &'static str = $method;
                type Params = $params;
                type Response = $response;
            }
        )+

        /// Every client method with a marker, for the schema diff and tests.
        pub const CLIENT_METHODS: &[&str] = &[ $( $method, )+ ];
    };
}

fn serialize_tagged<S: Serializer, T: Serialize>(
    serializer: S,
    tag: &str,
    wire: &str,
    inner: &T,
) -> Result<S::Ok, S::Error> {
    let mut value = serde_json::to_value(inner).map_err(serde::ser::Error::custom)?;
    match &mut value {
        Value::Object(map) => {
            map.insert(tag.to_owned(), Value::String(wire.to_owned()));
        }
        _ => {
            return Err(serde::ser::Error::custom(
                "a tagged variant must serialize to an object",
            ))
        }
    }
    value.serialize(serializer)
}

/// `value` decoded as `T`, or `None` (logged) when the shape doesn't fit.
/// The log names the union and the tag only: serde's message can quote
/// values from the frame.
fn decode_variant<T: DeserializeOwned>(union: &str, tag: &str, value: &Value) -> Option<T> {
    match T::deserialize(value) {
        Ok(inner) => Some(inner),
        Err(_) => {
            tracing::debug!(
                target: "codeg_lib::drivers::codex::types",
                "[codex] {union} `{tag}` did not decode; kept as unknown"
            );
            None
        }
    }
}

/// The variant name and payload of a single-key object such as
/// `{"granular": {...}}`.
fn single_key(value: &Value) -> Option<(&str, &Value)> {
    let map = value.as_object()?;
    if map.len() != 1 {
        return None;
    }
    map.iter().next().map(|(key, inner)| (key.as_str(), inner))
}

fn single_key_value<T: Serialize, E: serde::ser::Error>(key: &str, inner: &T) -> Result<Value, E> {
    let inner = serde_json::to_value(inner).map_err(E::custom)?;
    let mut map = Map::new();
    map.insert(key.to_owned(), inner);
    Ok(Value::Object(map))
}

/// What `Debug` prints in place of a value that can carry credentials.
struct Redacted;

impl fmt::Debug for Redacted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// `Some(<redacted>)` / `None`: whether the value was there, not what it was.
fn redacted<T>(value: &Option<T>) -> Option<Redacted> {
    value.as_ref().map(|_| Redacted)
}

/// An object with no fields we read: `{}` on the way out, any object (or
/// anything at all) on the way in. Used for unit-like tagged variants and
/// for `Record<string, never>` params.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Empty;

impl Serialize for Empty {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Map::new().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Empty {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        IgnoredAny::deserialize(deserializer)?;
        Ok(Self)
    }
}

// ---------------------------------------------------------------------------
// JSON-RPC envelope.
// ---------------------------------------------------------------------------

/// A JSON-RPC id. Codeg's own requests use integers; server requests are
/// numbered by the server from 0, in a space of their own.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    Integer(i64),
    String(String),
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Integer(id) => write!(f, "{id}"),
            Self::String(id) => f.write_str(id),
        }
    }
}

/// A JSON-RPC error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    /// JSON-RPC "invalid request": what Codex answers most refusals with.
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INTERNAL_ERROR: i64 = -32603;

    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// `data.type`, e.g. `modelProviderNotConfigured`.
    pub fn data_type(&self) -> Option<&str> {
        self.data.as_ref()?.get("type")?.as_str()
    }

    /// "thread X is closing; retry …": a resume or a request right after an
    /// unsubscribe, until the thread has closed (§3.1 pitfall). Retryable.
    pub fn is_thread_closing(&self) -> bool {
        self.message
            .strip_prefix("thread ")
            .is_some_and(|rest| rest.contains(" is closing; retry"))
    }

    /// "no rollout found for thread id X": Codex saved nothing under that
    /// id. It has no type of its own (`-32600`), and Codex says it both of a
    /// thread that never ran a turn and of one whose rollout is gone.
    pub fn is_thread_unsaved(&self) -> bool {
        self.message.starts_with("no rollout found for thread id")
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (code {})", self.message, self.code)
    }
}

/// One frame from the app-server, classified by shape.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// The answer to one of Codeg's requests.
    Response { id: RequestId, result: Value },
    /// A refusal of one of Codeg's requests. `id` is `None` only for an
    /// error the server couldn't attach to a request.
    Error {
        id: Option<RequestId>,
        error: RpcError,
    },
    /// A request from the server ([`ServerRequest`]).
    Request {
        id: RequestId,
        method: String,
        params: Value,
    },
    /// A notification ([`ServerNotification`]).
    Notification { method: String, params: Value },
}

impl Incoming {
    /// Classify a decoded line; `Err` gives back a value that is no JSON-RPC
    /// frame at all.
    pub fn from_value(value: Value) -> Result<Self, Value> {
        let mut map = match value {
            Value::Object(map) => map,
            other => return Err(other),
        };
        let id = match map.get("id").cloned() {
            None | Some(Value::Null) => None,
            Some(raw) => match RequestId::deserialize(raw) {
                Ok(id) => Some(id),
                Err(_) => return Err(Value::Object(map)),
            },
        };
        let method = map.get("method").and_then(Value::as_str).map(str::to_owned);
        if let Some(method) = method {
            let params = map.remove("params").unwrap_or(Value::Null);
            return Ok(match id {
                Some(id) => Self::Request { id, method, params },
                None => Self::Notification { method, params },
            });
        }
        if let Some(raw) = map.get("error").cloned() {
            return match RpcError::deserialize(raw) {
                Ok(error) => Ok(Self::Error { id, error }),
                Err(_) => Err(Value::Object(map)),
            };
        }
        match (id, map.remove("result")) {
            (Some(id), Some(result)) => Ok(Self::Response { id, result }),
            (_, result) => {
                if let Some(result) = result {
                    map.insert("result".to_owned(), result);
                }
                Err(Value::Object(map))
            }
        }
    }
}

/// A client request frame. `params` is left out when `Null`.
pub fn request_frame(id: &RequestId, method: &str, params: Value) -> Value {
    let mut map = Map::new();
    map.insert("id".to_owned(), serde_json::to_value(id).unwrap_or(Value::Null));
    map.insert("method".to_owned(), Value::String(method.to_owned()));
    if !params.is_null() {
        map.insert("params".to_owned(), params);
    }
    Value::Object(map)
}

/// A client notification frame (`initialized`). `params` is left out when
/// `Null`.
pub fn notification_frame(method: &str, params: Value) -> Value {
    let mut map = Map::new();
    map.insert("method".to_owned(), Value::String(method.to_owned()));
    if !params.is_null() {
        map.insert("params".to_owned(), params);
    }
    Value::Object(map)
}

/// The answer to a server request.
pub fn response_frame(id: &RequestId, result: Value) -> Value {
    let mut map = Map::new();
    map.insert("id".to_owned(), serde_json::to_value(id).unwrap_or(Value::Null));
    map.insert("result".to_owned(), result);
    Value::Object(map)
}

/// A refusal of a server request.
pub fn error_frame(id: &RequestId, error: &RpcError) -> Value {
    let mut map = Map::new();
    map.insert("id".to_owned(), serde_json::to_value(id).unwrap_or(Value::Null));
    map.insert(
        "error".to_owned(),
        serde_json::to_value(error).unwrap_or(Value::Null),
    );
    Value::Object(map)
}

/// One client method: its name, params and response.
pub trait ClientMethod {
    const METHOD: &'static str;
    type Params: Serialize + Send + Sync;
    type Response: DeserializeOwned + Send;
}

client_methods! {
    Initialize = "initialize" (InitializeParams) -> InitializeResponse;
    ThreadStart = "thread/start" (ThreadStartParams) -> ThreadStartResponse;
    ThreadResume = "thread/resume" (ThreadResumeParams) -> ThreadResumeResponse;
    ThreadFork = "thread/fork" (ThreadForkParams) -> ThreadForkResponse;
    ThreadRevert = "thread/revert" (ThreadRevertParams) -> ThreadRevertResponse;
    ThreadUnsubscribe = "thread/unsubscribe" (ThreadIdParams) -> ThreadUnsubscribeResponse;
    ThreadUnarchive = "thread/unarchive" (ThreadIdParams) -> ThreadUnarchiveResponse;
    ThreadRead = "thread/read" (ThreadReadParams) -> ThreadReadResponse;
    ThreadTurnsList = "thread/turns/list" (ThreadTurnsListParams) -> ThreadTurnsListResponse;
    ThreadItemsList = "thread/items/list" (ThreadItemsListParams) -> ThreadItemsListResponse;
    ThreadDelete = "thread/delete" (ThreadIdParams) -> Empty;
    ThreadInjectItems = "thread/inject_items" (ThreadInjectItemsParams) -> Empty;
    ThreadSample = "thread/sample" (ThreadSampleParams) -> ThreadSampleResponse;
    ThreadCompactStart = "thread/compact/start" (ThreadIdParams) -> Empty;
    ThreadSettingsUpdate = "thread/settings/update" (ThreadSettingsUpdateParams) -> Empty;
    ThreadSetName = "thread/name/set" (ThreadSetNameParams) -> Empty;
    ThreadGoalSet = "thread/goal/set" (ThreadGoalSetParams) -> ThreadGoalSetResponse;
    ThreadGoalClear = "thread/goal/clear" (ThreadGoalClearParams) -> ThreadGoalClearResponse;
    ThreadGoalGet = "thread/goal/get" (ThreadIdParams) -> ThreadGoalGetResponse;
    TurnStart = "turn/start" (TurnStartParams) -> TurnStartResponse;
    TurnSteer = "turn/steer" (TurnSteerParams) -> TurnSteerResponse;
    TurnInterrupt = "turn/interrupt" (TurnInterruptParams) -> Empty;
    ModelList = "model/list" (ModelListParams) -> ModelListResponse;
    CollaborationModeList = "collaborationMode/list" (Empty) -> CollaborationModeListResponse;
    ConfigRead = "config/read" (ConfigReadParams) -> ConfigReadResponse;
    ConfigRequirementsRead = "configRequirements/read" (()) -> ConfigRequirementsReadResponse;
    ConfigValueWrite = "config/value/write" (ConfigValueWriteParams) -> ConfigWriteResponse;
    HooksList = "hooks/list" (HooksListParams) -> HooksListResponse;
    AccountRead = "account/read" (GetAccountParams) -> GetAccountResponse;
    /// What requests carry, answered without the network, which
    /// `account/read` asks first for a ChatGPT login.
    GetAuthStatus = "getAuthStatus" (GetAuthStatusParams) -> GetAuthStatusResponse;
    AccountRateLimitsRead = "account/rateLimits/read" (()) -> GetAccountRateLimitsResponse;
    AccountLoginStart = "account/login/start" (LoginAccountParams) -> LoginAccountResponse;
    AccountLoginCancel = "account/login/cancel" (CancelLoginAccountParams) -> CancelLoginAccountResponse;
    /// Only for a home being signed out: it revokes every saved login there
    /// (§16.3).
    AccountLogout = "account/logout" (()) -> Empty;
    ReviewStart = "review/start" (ReviewStartParams) -> ReviewStartResponse;
    SkillsList = "skills/list" (SkillsListParams) -> SkillsListResponse;
    McpServerStatusList = "mcpServerStatus/list" (McpServerStatusListParams) -> McpServerStatusListResponse;
    McpServerReload = "config/mcpServer/reload" (Empty) -> Empty;
    McpServerOauthLogin = "mcpServer/oauth/login" (McpServerOauthLoginParams) -> McpServerOauthLoginResponse;
}

// ---------------------------------------------------------------------------
// Handshake.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientInfo {
    pub name: String,
    pub title: Option<String>,
    pub version: String,
}

impl ClientInfo {
    /// What Codeg calls itself. `name` becomes the `originator` of every
    /// rollout and the first token of `userAgent`.
    pub fn codeg() -> Self {
        Self {
            name: "codeg".to_owned(),
            title: Some("Codeg".to_owned()),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeCapabilities {
    /// Always `true`: the methods and fields Codeg uses are experimental.
    pub experimental_api: bool,
    #[serde(default)]
    pub request_attestation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opt_out_notification_methods: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    pub client_info: ClientInfo,
    pub capabilities: Option<InitializeCapabilities>,
}

impl InitializeParams {
    /// Codeg's handshake: `experimentalApi: true` (§3.1).
    pub fn codeg() -> Self {
        Self {
            client_info: ClientInfo::codeg(),
            capabilities: Some(InitializeCapabilities {
                experimental_api: true,
                request_attestation: false,
                opt_out_notification_methods: None,
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResponse {
    /// `<originator>/<codex version> (<os>; <arch>) <terminal> (<client>; <client version>)`.
    pub user_agent: String,
    pub codex_home: Option<String>,
    pub platform_family: Option<String>,
    pub platform_os: Option<String>,
}

impl InitializeResponse {
    /// Codex's version, from `userAgent`.
    pub fn version(&self) -> Option<semver::Version> {
        parse_user_agent_version(&self.user_agent)
    }
}

/// The Codex version in an `initialize` `userAgent`: the part after the last
/// `/` of its first token (`codeg/0.179.0 (Mac OS …)` → `0.179.0`).
pub fn parse_user_agent_version(user_agent: &str) -> Option<semver::Version> {
    let first = user_agent.split_whitespace().next()?;
    let (_, version) = first.rsplit_once('/')?;
    semver::Version::parse(version).ok()
}

// ---------------------------------------------------------------------------
// Policies and settings.
// ---------------------------------------------------------------------------

/// The approval policy. `{granular: …}` is what Full Access sends (§16.9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskForApproval {
    Untrusted,
    OnRequest,
    Never,
    Granular(GranularApproval),
    /// Kept as sent (older servers had `on-failure`).
    Unknown(Value),
}

/// Which prompts a granular policy still shows (`true` = ask). Snake-case on
/// the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GranularApproval {
    pub sandbox_approval: bool,
    pub rules: bool,
    pub skill_approval: bool,
    pub request_permissions: bool,
    pub mcp_elicitations: bool,
}

impl Serialize for AskForApproval {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Untrusted => serializer.serialize_str("untrusted"),
            Self::OnRequest => serializer.serialize_str("on-request"),
            Self::Never => serializer.serialize_str("never"),
            Self::Granular(granular) => {
                single_key_value::<_, S::Error>("granular", granular)?.serialize(serializer)
            }
            Self::Unknown(value) => value.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for AskForApproval {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let known = match value.as_str() {
            Some("untrusted") => Some(Self::Untrusted),
            Some("on-request") => Some(Self::OnRequest),
            Some("never") => Some(Self::Never),
            Some(_) => None,
            None => match single_key(&value) {
                Some(("granular", inner)) => GranularApproval::deserialize(inner)
                    .ok()
                    .map(Self::Granular),
                _ => None,
            },
        };
        Ok(known.unwrap_or(Self::Unknown(value)))
    }
}

open_string_enum! {
    /// The sandbox a thread starts with (`thread/start.sandbox`).
    pub enum SandboxMode {
        ReadOnly = "read-only",
        WorkspaceWrite = "workspace-write",
        DangerFullAccess = "danger-full-access",
    }
}

open_tagged_union! {
    /// The effective sandbox (responses, `turn/start.sandboxPolicy`).
    pub enum SandboxPolicy ("type") {
        DangerFullAccess(Empty) = "dangerFullAccess",
        ReadOnly(ReadOnlySandbox) = "readOnly",
        ExternalSandbox(ExternalSandbox) = "externalSandbox",
        WorkspaceWrite(WorkspaceWriteSandbox) = "workspaceWrite",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadOnlySandbox {
    #[serde(default)]
    pub network_access: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSandbox {
    pub network_access: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceWriteSandbox {
    #[serde(default)]
    pub writable_roots: Vec<String>,
    #[serde(default)]
    pub network_access: bool,
    #[serde(default)]
    pub exclude_tmpdir_env_var: bool,
    #[serde(default)]
    pub exclude_slash_tmp: bool,
}

open_string_enum! {
    pub enum ApprovalsReviewer {
        User = "user",
        AutoReview = "auto_review",
        GuardianSubagent = "guardian_subagent",
    }
}

open_string_enum! {
    /// A collaboration mode's kind (`plan` is Codex's plan mode).
    pub enum ModeKind {
        Plan = "plan",
        Default = "default",
    }
}

/// A per-turn collaboration mode. `settings` is snake-case on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollaborationMode {
    pub mode: ModeKind,
    pub settings: CollaborationSettings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollaborationSettings {
    pub model: String,
    pub reasoning_effort: Option<String>,
    pub developer_instructions: Option<String>,
}

/// One preset of `collaborationMode/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollaborationModeMask {
    pub name: String,
    pub mode: Option<ModeKind>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollaborationModeListResponse {
    #[serde(default)]
    pub data: Vec<CollaborationModeMask>,
}

/// Per-thread `config` overrides: a TOML-shaped object (`projects`,
/// `mcp_servers`, `model_providers`, `shell_environment_policy`, `hooks`, …).
/// D2/D3 build it; nesting, never dotted keys (§3.1 pitfall).
pub type ConfigOverrides = Map<String, Value>;

// ---------------------------------------------------------------------------
// User input.
// ---------------------------------------------------------------------------

open_tagged_union! {
    /// One block of a user message (`turn/start.input`, `userMessage.content`).
    pub enum UserInput ("type") {
        Text(TextInput) = "text",
        Image(ImageInput) = "image",
        LocalImage(LocalImageInput) = "localImage",
        Skill(NamedPathInput) = "skill",
        Mention(NamedPathInput) = "mention",
    }
}

impl UserInput {
    /// A plain text block.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(TextInput {
            text: text.into(),
            text_elements: Vec::new(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextInput {
    pub text: String,
    /// Snake-case on the wire; Codeg sends `[]`.
    #[serde(default)]
    pub text_elements: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalImageInput {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedPathInput {
    pub name: String,
    pub path: String,
}

// ---------------------------------------------------------------------------
// Threads and turns.
// ---------------------------------------------------------------------------

/// A thread as the server reports it. `turns` is filled only when asked for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    pub session_id: Option<String>,
    pub forked_from_id: Option<String>,
    pub parent_thread_id: Option<String>,
    #[serde(default)]
    pub preview: String,
    #[serde(default)]
    pub ephemeral: bool,
    pub history_mode: Option<ThreadHistoryMode>,
    pub model_provider: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    pub status: Option<ThreadStatus>,
    /// The rollout file (§5B passes it back as `path`).
    pub path: Option<String>,
    pub cwd: Option<String>,
    pub cli_version: Option<String>,
    /// `SessionSource`: a string (`vscode`, `cli`, …) or an object
    /// (`{subAgent: …}`); V1 children are recognized by it.
    pub source: Option<Value>,
    pub thread_source: Option<String>,
    pub agent_nickname: Option<String>,
    pub agent_role: Option<String>,
    pub name: Option<String>,
    #[serde(default)]
    pub turns: Vec<Turn>,
}

open_string_enum! {
    pub enum ThreadHistoryMode {
        Legacy = "legacy",
        Paginated = "paginated",
    }
}

/// A thread's load state. `systemError` counts as stopped (§16.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadStatus {
    NotLoaded,
    Idle,
    SystemError,
    Active { active_flags: Vec<ThreadActiveFlag> },
    Unknown(Value),
}

open_string_enum! {
    pub enum ThreadActiveFlag {
        WaitingOnApproval = "waitingOnApproval",
        WaitingOnUserInput = "waitingOnUserInput",
    }
}

impl Serialize for ThreadStatus {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = Map::new();
        let kind = match self {
            Self::NotLoaded => "notLoaded",
            Self::Idle => "idle",
            Self::SystemError => "systemError",
            Self::Active { active_flags } => {
                map.insert(
                    "activeFlags".to_owned(),
                    serde_json::to_value(active_flags).map_err(serde::ser::Error::custom)?,
                );
                "active"
            }
            Self::Unknown(value) => return value.serialize(serializer),
        };
        map.insert("type".to_owned(), Value::String(kind.to_owned()));
        map.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ThreadStatus {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let known = match value.get("type").and_then(Value::as_str) {
            Some("notLoaded") => Some(Self::NotLoaded),
            Some("idle") => Some(Self::Idle),
            Some("systemError") => Some(Self::SystemError),
            Some("active") => {
                let flags = value
                    .get("activeFlags")
                    .cloned()
                    .unwrap_or(Value::Array(Vec::new()));
                Vec::<ThreadActiveFlag>::deserialize(flags)
                    .ok()
                    .map(|active_flags| Self::Active { active_flags })
            }
            _ => None,
        };
        Ok(known.unwrap_or(Self::Unknown(value)))
    }
}

/// One turn. In `turns/list` it also carries `metadata`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    pub id: String,
    pub client_turn_id: Option<String>,
    pub root_turn_id: Option<String>,
    #[serde(default)]
    pub items: Vec<ThreadItem>,
    pub items_view: Option<TurnItemsView>,
    pub status: TurnStatus,
    pub error: Option<TurnError>,
    pub started_at: Option<i64>,
    pub completed_at: Option<i64>,
    pub duration_ms: Option<i64>,
    /// `ThreadListTurn.metadata` (0.179.0 `turns/list` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

open_string_enum! {
    pub enum TurnStatus {
        Completed = "completed",
        Interrupted = "interrupted",
        Failed = "failed",
        InProgress = "inProgress",
    }
}

open_string_enum! {
    pub enum TurnItemsView {
        NotLoaded = "notLoaded",
        Summary = "summary",
        Full = "full",
    }
}

open_string_enum! {
    pub enum SortDirection {
        Asc = "asc",
        Desc = "desc",
    }
}

/// Why a turn (or one attempt of it) failed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnError {
    pub message: String,
    pub codex_error_info: Option<CodexErrorInfo>,
    pub additional_details: Option<String>,
}

/// The classified error code: a string, or a single-key object carrying an
/// HTTP status (a custom gateway's 401 arrives as `httpConnectionFailed`,
/// §16.9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexErrorInfo {
    Code(CodexErrorCode),
    HttpConnectionFailed(HttpStatus),
    ResponseStreamConnectionFailed(HttpStatus),
    ResponseStreamDisconnected(HttpStatus),
    ResponseTooManyFailedAttempts(HttpStatus),
    ActiveTurnNotSteerable { turn_kind: NonSteerableTurnKind },
    Unknown(Value),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpStatus {
    pub http_status_code: Option<u16>,
}

impl CodexErrorInfo {
    /// The HTTP status of an HTTP-shaped error.
    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::HttpConnectionFailed(status)
            | Self::ResponseStreamConnectionFailed(status)
            | Self::ResponseStreamDisconnected(status)
            | Self::ResponseTooManyFailedAttempts(status) => status.http_status_code,
            _ => None,
        }
    }

    /// The native code for `Failure::native_code`: the string, or the
    /// single key.
    pub fn native_code(&self) -> Option<String> {
        match self {
            Self::Code(code) => code.as_wire().map(str::to_owned),
            Self::HttpConnectionFailed(_) => Some("httpConnectionFailed".to_owned()),
            Self::ResponseStreamConnectionFailed(_) => {
                Some("responseStreamConnectionFailed".to_owned())
            }
            Self::ResponseStreamDisconnected(_) => Some("responseStreamDisconnected".to_owned()),
            Self::ResponseTooManyFailedAttempts(_) => {
                Some("responseTooManyFailedAttempts".to_owned())
            }
            Self::ActiveTurnNotSteerable { .. } => Some("activeTurnNotSteerable".to_owned()),
            Self::Unknown(value) => value
                .as_str()
                .map(str::to_owned)
                .or_else(|| single_key(value).map(|(key, _)| key.to_owned())),
        }
    }
}

impl Serialize for CodexErrorInfo {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let value = match self {
            Self::Code(code) => return code.serialize(serializer),
            Self::HttpConnectionFailed(status) => {
                single_key_value::<_, S::Error>("httpConnectionFailed", status)?
            }
            Self::ResponseStreamConnectionFailed(status) => {
                single_key_value::<_, S::Error>("responseStreamConnectionFailed", status)?
            }
            Self::ResponseStreamDisconnected(status) => {
                single_key_value::<_, S::Error>("responseStreamDisconnected", status)?
            }
            Self::ResponseTooManyFailedAttempts(status) => {
                single_key_value::<_, S::Error>("responseTooManyFailedAttempts", status)?
            }
            Self::ActiveTurnNotSteerable { turn_kind } => {
                let mut inner = Map::new();
                inner.insert(
                    "turnKind".to_owned(),
                    serde_json::to_value(turn_kind).map_err(serde::ser::Error::custom)?,
                );
                single_key_value::<_, S::Error>("activeTurnNotSteerable", &inner)?
            }
            Self::Unknown(value) => return value.serialize(serializer),
        };
        value.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for CodexErrorInfo {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        if value.is_string() {
            // `CodexErrorCode` keeps any string, known or not.
            return Ok(match CodexErrorCode::deserialize(&value) {
                Ok(code) => Self::Code(code),
                Err(_) => Self::Unknown(value),
            });
        }
        let http = |inner: &Value| HttpStatus::deserialize(inner).ok();
        let decoded = match single_key(&value) {
            Some(("httpConnectionFailed", inner)) => http(inner).map(Self::HttpConnectionFailed),
            Some(("responseStreamConnectionFailed", inner)) => {
                http(inner).map(Self::ResponseStreamConnectionFailed)
            }
            Some(("responseStreamDisconnected", inner)) => {
                http(inner).map(Self::ResponseStreamDisconnected)
            }
            Some(("responseTooManyFailedAttempts", inner)) => {
                http(inner).map(Self::ResponseTooManyFailedAttempts)
            }
            Some(("activeTurnNotSteerable", inner)) => inner
                .get("turnKind")
                .and_then(|kind| NonSteerableTurnKind::deserialize(kind).ok())
                .map(|turn_kind| Self::ActiveTurnNotSteerable { turn_kind }),
            _ => None,
        };
        Ok(decoded.unwrap_or(Self::Unknown(value)))
    }
}

open_string_enum! {
    /// The string codes of [`CodexErrorInfo`]. The four spend-limit codes
    /// are §16.3's.
    pub enum CodexErrorCode {
        ContextWindowExceeded = "contextWindowExceeded",
        SessionBudgetExceeded = "sessionBudgetExceeded",
        UsageLimitExceeded = "usageLimitExceeded",
        ApiKeySpendLimitExceeded = "apiKeySpendLimitExceeded",
        ProjectSpendLimitExceeded = "projectSpendLimitExceeded",
        OrganizationSpendLimitExceeded = "organizationSpendLimitExceeded",
        /// New in 0.179.0.
        GatewaySpendLimitExceeded = "gatewaySpendLimitExceeded",
        RateLimitExceeded = "rateLimitExceeded",
        FlexUnavailable = "flexUnavailable",
        ServerOverloaded = "serverOverloaded",
        ModelNotFound = "modelNotFound",
        PolicyCapacityUnavailable = "policyCapacityUnavailable",
        InferenceHookDenied = "inferenceHookDenied",
        CyberPolicy = "cyberPolicy",
        BioPolicy = "bioPolicy",
        MisalignmentPolicyViolation = "misalignmentPolicyViolation",
        TooManyDenials = "tooManyDenials",
        InternalServerError = "internalServerError",
        Unauthorized = "unauthorized",
        BadRequest = "badRequest",
        ThreadRollbackFailed = "threadRollbackFailed",
        SandboxError = "sandboxError",
        Other = "other",
    }
}

open_string_enum! {
    pub enum NonSteerableTurnKind {
        Review = "review",
        Compact = "compact",
    }
}

// ---------------------------------------------------------------------------
// Items.
// ---------------------------------------------------------------------------

open_tagged_union! {
    /// One item of a turn. Not read: the per-item `startedAtMs` /
    /// `completedAtMs` (the item notifications carry them too), but for a
    /// sleep's. Not typed (kept as `Unknown`): `functionCallOutput`.
    pub enum ThreadItem ("type") {
        UserMessage(UserMessageItem) = "userMessage",
        HookPrompt(HookPromptItem) = "hookPrompt",
        AgentMessage(AgentMessageItem) = "agentMessage",
        Plan(PlanItem) = "plan",
        Reasoning(ReasoningItem) = "reasoning",
        CommandExecution(CommandExecutionItem) = "commandExecution",
        FileChange(FileChangeItem) = "fileChange",
        McpToolCall(McpToolCallItem) = "mcpToolCall",
        DynamicToolCall(DynamicToolCallItem) = "dynamicToolCall",
        CollabAgentToolCall(CollabAgentToolCallItem) = "collabAgentToolCall",
        /// How a V2 subagent is announced: there is no `thread/started` for
        /// it (§16.9).
        SubAgentActivity(SubAgentActivityItem) = "subAgentActivity",
        WebSearch(WebSearchItem) = "webSearch",
        ImageView(ImageViewItem) = "imageView",
        ImageGeneration(ImageGenerationItem) = "imageGeneration",
        EnteredReviewMode(ReviewModeItem) = "enteredReviewMode",
        ExitedReviewMode(ReviewModeItem) = "exitedReviewMode",
        ContextCompaction(ContextCompactionItem) = "contextCompaction",
        Sleep(SleepItem) = "sleep",
    }
}

impl ThreadItem {
    /// As [`ServerNotification::is_news`].
    pub fn is_news(&self) -> bool {
        self.is_unknown() && self.tag() != Some("functionCallOutput")
    }

    /// The item's id, whatever its type.
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::UserMessage(item) => Some(&item.id),
            Self::HookPrompt(item) => Some(&item.id),
            Self::AgentMessage(item) => Some(&item.id),
            Self::Plan(item) => Some(&item.id),
            Self::Reasoning(item) => Some(&item.id),
            Self::CommandExecution(item) => Some(&item.id),
            Self::FileChange(item) => Some(&item.id),
            Self::McpToolCall(item) => Some(&item.id),
            Self::DynamicToolCall(item) => Some(&item.id),
            Self::CollabAgentToolCall(item) => Some(&item.id),
            Self::SubAgentActivity(item) => Some(&item.id),
            Self::WebSearch(item) => Some(&item.id),
            Self::ImageView(item) => Some(&item.id),
            Self::ImageGeneration(item) => Some(&item.id),
            Self::EnteredReviewMode(item) | Self::ExitedReviewMode(item) => Some(&item.id),
            Self::ContextCompaction(item) => Some(&item.id),
            Self::Sleep(item) => Some(&item.id),
            Self::Unknown(value) => value.get("id").and_then(Value::as_str),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserMessageItem {
    pub id: String,
    pub client_id: Option<String>,
    #[serde(default)]
    pub content: Vec<UserInput>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookPromptItem {
    pub id: String,
    #[serde(default)]
    pub fragments: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMessageItem {
    pub id: String,
    #[serde(default)]
    pub text: String,
    pub phase: Option<MessagePhase>,
    /// `async`: the message asks the user something the turn doesn't wait
    /// on (`questions`); answered by a later turn (0.177+).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<AgentMessageDelivery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions: Option<Vec<AsyncUserInputQuestion>>,
}

open_string_enum! {
    pub enum AgentMessageDelivery {
        Async = "async",
    }
}

/// A question an `async` agent message asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsyncUserInputQuestion {
    #[serde(default)]
    pub title: String,
    pub options: Option<Vec<String>>,
}

open_string_enum! {
    pub enum MessagePhase {
        Commentary = "commentary",
        PartialAnswer = "partial_answer",
        FinalAnswer = "final_answer",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanItem {
    pub id: String,
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningItem {
    pub id: String,
    #[serde(default)]
    pub summary: Vec<String>,
    #[serde(default)]
    pub content: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandExecutionItem {
    pub id: String,
    #[serde(default)]
    pub command: String,
    pub cwd: Option<String>,
    pub process_id: Option<String>,
    pub source: Option<CommandExecutionSource>,
    pub status: ExecutionStatus,
    #[serde(default)]
    pub command_actions: Vec<CommandAction>,
    /// Authoritative on `item/completed` (the first chunk may never stream,
    /// §16.9 rejoin replay).
    pub aggregated_output: Option<String>,
    pub exit_code: Option<i64>,
    pub duration_ms: Option<i64>,
}

open_string_enum! {
    /// Status of a command or a patch.
    pub enum ExecutionStatus {
        InProgress = "inProgress",
        Completed = "completed",
        Failed = "failed",
        Declined = "declined",
    }
}

open_string_enum! {
    pub enum CommandExecutionSource {
        Agent = "agent",
        UserShell = "userShell",
        UnifiedExecStartup = "unifiedExecStartup",
        UnifiedExecInteraction = "unifiedExecInteraction",
    }
}

open_tagged_union! {
    /// What a command does, as Codex parsed it.
    pub enum CommandAction ("type") {
        Read(ReadCommandAction) = "read",
        ListFiles(ListFilesCommandAction) = "listFiles",
        Search(SearchCommandAction) = "search",
        /// Codex's own `unknown` action (a command it didn't classify).
        Generic(GenericCommandAction) = "unknown",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadCommandAction {
    pub command: String,
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListFilesCommandAction {
    pub command: String,
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchCommandAction {
    pub command: String,
    pub query: Option<String>,
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenericCommandAction {
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileChangeItem {
    pub id: String,
    #[serde(default)]
    pub changes: Vec<FileUpdateChange>,
    pub status: ExecutionStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileUpdateChange {
    pub path: String,
    pub kind: PatchChangeKind,
    #[serde(default)]
    pub diff: String,
}

open_tagged_union! {
    pub enum PatchChangeKind ("type") {
        Add(Empty) = "add",
        Delete(Empty) = "delete",
        Update(UpdatePatch) = "update",
    }
}

/// Snake-case on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatePatch {
    pub move_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolCallItem {
    pub id: String,
    /// The server name as Codex has it (normalize before matching, §3.1).
    pub server: String,
    pub tool: String,
    pub status: ToolCallStatus,
    #[serde(default)]
    pub arguments: Value,
    pub read_only_hint: Option<bool>,
    pub result: Option<McpToolCallResult>,
    pub error: Option<McpToolCallError>,
    pub duration_ms: Option<i64>,
}

open_string_enum! {
    /// Status of an MCP or dynamic tool call.
    pub enum ToolCallStatus {
        InProgress = "inProgress",
        Completed = "completed",
        Failed = "failed",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolCallResult {
    #[serde(default)]
    pub content: Vec<Value>,
    pub structured_content: Option<Value>,
    #[serde(rename = "_meta")]
    pub meta: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolCallError {
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DynamicToolCallItem {
    pub id: String,
    pub namespace: Option<String>,
    pub tool: String,
    #[serde(default)]
    pub arguments: Value,
    pub status: ToolCallStatus,
    pub content_items: Option<Vec<Value>>,
    pub success: Option<bool>,
    pub duration_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollabAgentToolCallItem {
    pub id: String,
    pub tool: CollabAgentTool,
    pub status: CollabAgentToolCallStatus,
    pub sender_thread_id: String,
    /// Can be empty (`wait`, §16.9); children come from `subAgentActivity`.
    #[serde(default)]
    pub receiver_thread_ids: Vec<String>,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub agents_states: BTreeMap<String, CollabAgentState>,
}

open_string_enum! {
    pub enum CollabAgentTool {
        SpawnAgent = "spawnAgent",
        SendInput = "sendInput",
        ResumeAgent = "resumeAgent",
        Wait = "wait",
        CloseAgent = "closeAgent",
        SendMessage = "sendMessage",
        FollowupTask = "followupTask",
        InterruptAgent = "interruptAgent",
        ListAgents = "listAgents",
    }
}

open_string_enum! {
    pub enum CollabAgentToolCallStatus {
        InProgress = "inProgress",
        Completed = "completed",
        Failed = "failed",
        Interrupted = "interrupted",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollabAgentState {
    pub status: CollabAgentStatus,
    pub message: Option<String>,
}

open_string_enum! {
    pub enum CollabAgentStatus {
        PendingInit = "pendingInit",
        Running = "running",
        Interrupted = "interrupted",
        Completed = "completed",
        Errored = "errored",
        Shutdown = "shutdown",
        NotFound = "notFound",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubAgentActivityItem {
    pub id: String,
    pub kind: SubAgentActivityKind,
    /// The child's thread: claim it on the transport (§16.9).
    pub agent_thread_id: String,
    pub agent_path: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
}

open_string_enum! {
    pub enum SubAgentActivityKind {
        Started = "started",
        Interacted = "interacted",
        Interrupted = "interrupted",
        Completed = "completed",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WebSearchItem {
    pub id: String,
    #[serde(default)]
    pub query: String,
    pub action: Option<Value>,
    pub results: Option<Vec<Value>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageViewItem {
    pub id: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageGenerationItem {
    pub id: String,
    #[serde(default)]
    pub status: String,
    pub revised_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewModeItem {
    pub id: String,
    #[serde(default)]
    pub review: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextCompactionItem {
    pub id: String,
}

/// The agent waiting (`clock.sleep`): it ends after `duration_ms`, or early
/// when new input reaches its turn. One the user stops is never completed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SleepItem {
    pub id: String,
    /// How long it was asked to wait.
    pub duration_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_ms: Option<i64>,
}

// ---------------------------------------------------------------------------
// Thread methods.
// ---------------------------------------------------------------------------

/// Params that are only a thread id (`thread/unsubscribe`,
/// `thread/unarchive`, `thread/delete`, `thread/compact/start`,
/// `thread/goal/get`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadIdParams {
    pub thread_id: String,
}

impl ThreadIdParams {
    pub fn new(thread_id: impl Into<String>) -> Self {
        Self {
            thread_id: thread_id.into(),
        }
    }
}

/// Responses items to put into a thread's history, as the model gets them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadInjectItemsParams {
    pub thread_id: String,
    pub items: Vec<Value>,
}

/// `Debug` hides `config` (it can carry provider credentials).
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadStartParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Always sent from the session's mode (§16.9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<AskForApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxMode>,
    /// A named permission profile; can't be combined with `sandbox`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<String>,
    /// Per-thread config: trust, MCP servers, provider, shell env, hooks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<ConfigOverrides>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub developer_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ephemeral: Option<bool>,
    /// Where the thread's tools run (`TurnEnvironmentParams`). `None` is the
    /// default environment; empty leaves the thread without one: the shell
    /// and file tools are still offered, and every call to one fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environments: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_source: Option<String>,
    /// Codeg's trust card decides the folder, not Codex's implicit trust
    /// (§16.9; 0.181.0+, `trust::disable_implicit_trust`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_implicit_project_trust: Option<bool>,
}

impl fmt::Debug for ThreadStartParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThreadStartParams")
            .field("model", &self.model)
            .field("model_provider", &self.model_provider)
            .field("cwd", &self.cwd)
            .field("approval_policy", &self.approval_policy)
            .field("approvals_reviewer", &self.approvals_reviewer)
            .field("sandbox", &self.sandbox)
            .field("permissions", &self.permissions)
            .field("config", &redacted(&self.config))
            .field("base_instructions", &self.base_instructions)
            .field("developer_instructions", &self.developer_instructions)
            .field("ephemeral", &self.ephemeral)
            .field("environments", &self.environments)
            .field("thread_source", &self.thread_source)
            .field(
                "disable_implicit_project_trust",
                &self.disable_implicit_project_trust,
            )
            .finish()
    }
}

/// What `thread/start` and `thread/fork` answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadStartResponse {
    pub thread: Thread,
    pub model: Option<String>,
    pub model_provider: Option<String>,
    pub cwd: Option<String>,
    pub approval_policy: Option<AskForApproval>,
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    pub sandbox: Option<SandboxPolicy>,
    pub reasoning_effort: Option<String>,
    /// The speed it runs at (`priority` for Fast); `None` is standard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
}

pub type ThreadForkResponse = ThreadStartResponse;

/// `Debug` hides `config`.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadResumeParams {
    pub thread_id: String,
    /// The rollout to resume from (§5B transplant, §16.9 ancestors).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<AskForApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<String>,
    /// Re-send the provider definition on every resume (§16.9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<ConfigOverrides>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub developer_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_turns: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_turns_page: Option<InitialTurnsPage>,
}

impl fmt::Debug for ThreadResumeParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThreadResumeParams")
            .field("thread_id", &self.thread_id)
            .field("path", &self.path)
            .field("model", &self.model)
            .field("model_provider", &self.model_provider)
            .field("cwd", &self.cwd)
            .field("approval_policy", &self.approval_policy)
            .field("approvals_reviewer", &self.approvals_reviewer)
            .field("sandbox", &self.sandbox)
            .field("permissions", &self.permissions)
            .field("config", &redacted(&self.config))
            .field("base_instructions", &self.base_instructions)
            .field("developer_instructions", &self.developer_instructions)
            .field("exclude_turns", &self.exclude_turns)
            .field("initial_turns_page", &self.initial_turns_page)
            .finish()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitialTurnsPage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_direction: Option<SortDirection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items_view: Option<TurnItemsView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadResumeResponse {
    pub thread: Thread,
    pub model: Option<String>,
    pub model_provider: Option<String>,
    pub cwd: Option<String>,
    pub approval_policy: Option<AskForApproval>,
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    pub sandbox: Option<SandboxPolicy>,
    pub reasoning_effort: Option<String>,
    /// The speed it runs at (`priority` for Fast); `None` is standard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    pub collaboration_mode: Option<CollaborationMode>,
    pub initial_turns_page: Option<TurnsPage>,
    pub turns_backwards_cursor: Option<String>,
    pub items_backwards_cursor: Option<String>,
    /// New in 0.179.0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items_revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnsPage {
    #[serde(default)]
    pub data: Vec<Turn>,
    pub next_cursor: Option<String>,
    pub backwards_cursor: Option<String>,
}

/// `Debug` hides `config`.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadForkParams {
    pub thread_id: String,
    /// Fork through this turn, inclusive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_id: Option<String>,
    /// Fork before this turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Always the parent's model: without it the fork takes the config
    /// default (§16.9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<AskForApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<ConfigOverrides>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub developer_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ephemeral: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_turns: Option<bool>,
}

impl fmt::Debug for ThreadForkParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThreadForkParams")
            .field("thread_id", &self.thread_id)
            .field("last_turn_id", &self.last_turn_id)
            .field("before_turn_id", &self.before_turn_id)
            .field("path", &self.path)
            .field("model", &self.model)
            .field("model_provider", &self.model_provider)
            .field("cwd", &self.cwd)
            .field("approval_policy", &self.approval_policy)
            .field("approvals_reviewer", &self.approvals_reviewer)
            .field("sandbox", &self.sandbox)
            .field("permissions", &self.permissions)
            .field("config", &redacted(&self.config))
            .field("base_instructions", &self.base_instructions)
            .field("developer_instructions", &self.developer_instructions)
            .field("ephemeral", &self.ephemeral)
            .field("thread_source", &self.thread_source)
            .field("exclude_turns", &self.exclude_turns)
            .finish()
    }
}

/// One answer of the model on a copy of the thread, which has nothing of it
/// afterwards. The thread must be idle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSampleParams {
    pub thread_id: String,
    /// The thread's latest turn; refused when it has gone on since.
    pub expected_turn_id: String,
    pub prompt: String,
    /// Taken only where it leaves the prompt cache as it is.
    pub effort: Option<String>,
    /// Starts no MCP servers for the copy, where the model needs none to see
    /// the same tools.
    pub disable_mcp: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSampleResponse {
    /// `None` when it called a tool or said nothing.
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRevertParams {
    pub thread_id: String,
    /// Drop this turn and everything after it.
    pub before_turn_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRevertResponse {
    pub thread: Thread,
    pub turns_backwards_cursor: Option<String>,
    pub items_backwards_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadUnsubscribeResponse {
    pub status: ThreadUnsubscribeStatus,
}

open_string_enum! {
    pub enum ThreadUnsubscribeStatus {
        NotLoaded = "notLoaded",
        NotSubscribed = "notSubscribed",
        Unsubscribed = "unsubscribed",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadUnarchiveResponse {
    pub thread: Thread,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadReadParams {
    pub thread_id: String,
    /// Deprecated for paginated threads (`deprecationNotice`); page instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_turns: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadReadResponse {
    pub thread: Thread,
    pub read_state: Option<Value>,
}

/// One page of turns. Shrink `limit` when a page comes back over the line
/// limit (`RequestError::ResponseTooLarge`, §16.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTurnsListParams {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_direction: Option<SortDirection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items_view: Option<TurnItemsView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTurnsListResponse {
    #[serde(default)]
    pub data: Vec<Turn>,
    /// New in 0.179.0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items_revision: Option<String>,
    pub next_cursor: Option<String>,
    pub backwards_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadItemsListParams {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// A cursor string or `{type:"item", itemId}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_direction: Option<SortDirection>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadItemsListResponse {
    #[serde(default)]
    pub data: Vec<ThreadListEntry>,
    pub next_cursor: Option<String>,
    pub backwards_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadListEntry {
    pub turn_id: String,
    pub item: ThreadItem,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_deferred: Option<bool>,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
}

/// Settings to change before the next turn (`thread/settings/update`; sent
/// before a compact, §16.3).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSettingsUpdateParams {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<AskForApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_policy: Option<SandboxPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// `Some(None)` (null) goes back to the standard speed; left out, the
    /// thread keeps its own.
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collaboration_mode: Option<CollaborationMode>,
}

/// The settings a thread runs with (`thread/settings/updated`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSettings {
    pub cwd: Option<String>,
    pub approval_policy: Option<AskForApproval>,
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    pub sandbox_policy: Option<SandboxPolicy>,
    /// The thread's permission profile (0.179.0): `None` when the server
    /// left the field out, `Some(None)` when it said no profile is active.
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub active_permission_profile: Option<Option<ActivePermissionProfile>>,
    pub model: Option<String>,
    pub model_provider: Option<String>,
    pub effort: Option<String>,
    /// `Some(None)`: the standard speed; `None`: not said.
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<Option<String>>,
    pub summary: Option<Value>,
    pub collaboration_mode: Option<CollaborationMode>,
}

/// `ActivePermissionProfile`: the profile id (`:workspace`, a
/// `[permissions.<id>]` name) and what it extends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivePermissionProfile {
    pub id: String,
    #[serde(default)]
    pub extends: Option<String>,
}

/// A field that is there, `null` included (`Some(None)`); with
/// `#[serde(default)]` a missing one stays `None`.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSetNameParams {
    pub thread_id: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadGoalSetParams {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ThreadGoalStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadGoalSetResponse {
    pub goal: ThreadGoal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadGoalClearParams {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadGoalClearResponse {
    #[serde(default)]
    pub cleared: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadGoalGetResponse {
    pub goal: Option<ThreadGoal>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadGoal {
    pub thread_id: String,
    #[serde(default)]
    pub objective: String,
    pub status: ThreadGoalStatus,
    pub token_budget: Option<i64>,
    #[serde(default)]
    pub tokens_used: i64,
    #[serde(default)]
    pub time_used_seconds: i64,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

open_string_enum! {
    pub enum ThreadGoalStatus {
        Active = "active",
        Paused = "paused",
        Blocked = "blocked",
        UsageLimited = "usageLimited",
        BudgetLimited = "budgetLimited",
        Complete = "complete",
    }
}

// ---------------------------------------------------------------------------
// Turn methods.
// ---------------------------------------------------------------------------

/// `turn/start`: model / effort / collaboration mode per turn (§3.1).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnStartParams {
    pub thread_id: String,
    #[serde(default)]
    pub input: Vec<UserInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_user_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<AskForApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_policy: Option<SandboxPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// `Some(None)` (null) goes back to the standard speed; left out, the
    /// thread keeps its own.
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collaboration_mode: Option<CollaborationMode>,
}

/// `review/start`: a review turn on the thread itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewStartParams {
    pub thread_id: String,
    pub target: ReviewTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ReviewTarget {
    UncommittedChanges,
    BaseBranch { branch: String },
    Commit { sha: String, title: Option<String> },
    Custom { instructions: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewStartResponse {
    pub turn: Turn,
}

/// Accepted is not succeeded: the turn can still fail (§16.9).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnStartResponse {
    pub turn: Turn,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnSteerParams {
    pub thread_id: String,
    #[serde(default)]
    pub input: Vec<UserInput>,
    /// Required: the running turn the steer is for.
    pub expected_turn_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_user_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnSteerResponse {
    pub turn_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnInterruptParams {
    pub thread_id: String,
    pub turn_id: String,
}

// ---------------------------------------------------------------------------
// Models and config.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_hidden: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelListResponse {
    #[serde(default)]
    pub data: Vec<Model>,
    pub next_cursor: Option<String>,
}

/// One model. There is no context window here (§16.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: String,
    #[serde(default)]
    pub model: String,
    pub upgrade: Option<String>,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub supported_reasoning_efforts: Vec<ReasoningEffortOption>,
    pub default_reasoning_effort: Option<String>,
    #[serde(default)]
    pub input_modalities: Vec<Value>,
    #[serde(default)]
    pub is_default: bool,
    /// The speeds it offers beside the standard one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub service_tiers: Vec<ModelServiceTier>,
    /// The same before `serviceTiers` (deprecated).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_speed_tiers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelServiceTier {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningEffortOption {
    pub reasoning_effort: String,
    #[serde(default)]
    pub description: String,
}

/// `skills/list`: the skills of the folders `cwds`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillsListParams {
    pub cwds: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillsListResponse {
    #[serde(default)]
    pub data: Vec<SkillsListEntry>,
}

/// One folder's skills.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillsListEntry {
    #[serde(default)]
    pub skills: Vec<SkillMetadata>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillMetadata {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// From `SKILL.md`; `interface.short_description` wins.
    pub short_description: Option<String>,
    pub interface: Option<SkillInterface>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillInterface {
    pub short_description: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerStatusListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// `toolsAndAuthOnly` leaves the resources out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The thread whose connections to report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerStatusListResponse {
    #[serde(default)]
    pub data: Vec<McpServerStatus>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerStatus {
    pub name: String,
    /// `connected`, `failed`, …; `None` when Codex can't tell.
    pub runtime_status: Option<String>,
    #[serde(default)]
    pub tools: Map<String, Value>,
    pub tools_error: Option<String>,
    pub auth_status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerOauthLoginParams {
    pub name: String,
    pub thread_id: String,
}

/// `Debug` leaves the address out (it carries the login's state).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerOauthLoginResponse {
    pub authorization_url: String,
}

impl fmt::Debug for McpServerOauthLoginResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpServerOauthLoginResponse")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigReadParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_layers: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// The effective config, TOML-shaped (snake-case keys), as is. `Debug`
/// hides `config` and `layers` (provider tokens, headers).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigReadResponse {
    #[serde(default)]
    pub config: Map<String, Value>,
    #[serde(default)]
    pub origins: Map<String, Value>,
    /// The schema says `T | null`, but 0.179.0 leaves it out unless
    /// `includeLayers` was asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layers: Option<Vec<Value>>,
}

impl fmt::Debug for ConfigReadResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigReadResponse")
            .field("config", &Redacted)
            .field("origins", &self.origins.keys().collect::<Vec<_>>())
            .field("layers", &redacted(&self.layers))
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigRequirementsReadResponse {
    pub requirements: Option<ConfigRequirements>,
}

/// Managed requirements; modes are filtered by them (§16.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigRequirements {
    pub model_provider: Option<String>,
    pub allowed_model_providers: Option<Vec<String>>,
    pub allowed_login_methods: Option<Vec<Value>>,
    pub cli_auth_credentials_store: Option<Value>,
    pub allowed_approval_policies: Option<Vec<AskForApproval>>,
    pub allowed_approvals_reviewers: Option<Vec<ApprovalsReviewer>>,
    pub allowed_sandbox_modes: Option<Vec<SandboxMode>>,
    pub allowed_permission_profiles: Option<BTreeMap<String, bool>>,
    pub default_permissions: Option<String>,
}

/// `Debug` hides `value`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigValueWriteParams {
    /// Dotted TOML key path.
    pub key_path: String,
    pub value: Value,
    pub merge_strategy: MergeStrategy,
    /// The config file; `realpath` of a shadow's linked file (§5A W1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<String>,
}

impl fmt::Debug for ConfigValueWriteParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigValueWriteParams")
            .field("key_path", &self.key_path)
            .field("value", &Redacted)
            .field("merge_strategy", &self.merge_strategy)
            .field("file_path", &self.file_path)
            .field("expected_version", &self.expected_version)
            .finish()
    }
}

open_string_enum! {
    pub enum MergeStrategy {
        Replace = "replace",
        Upsert = "upsert",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigWriteResponse {
    pub status: WriteStatus,
    #[serde(default)]
    pub version: String,
    pub file_path: Option<String>,
    pub overridden_metadata: Option<Value>,
}

open_string_enum! {
    pub enum WriteStatus {
        Ok = "ok",
        OkOverridden = "okOverridden",
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HooksListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwds: Option<Vec<String>>,
    #[serde(
        rename = "threadId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HooksListResponse {
    #[serde(default)]
    pub data: Vec<HooksListEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HooksListEntry {
    pub cwd: String,
    #[serde(default)]
    pub hooks: Vec<HookMetadata>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub errors: Vec<Value>,
}

/// One hook. A hook Codeg injects runs only with a per-thread
/// `hooks.state.<key>.trusted_hash = currentHash` (§16.9).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookMetadata {
    /// Embeds the layer index (`…:0:0`).
    pub key: String,
    pub event_name: Option<String>,
    pub source_path: Option<String>,
    pub source: Option<String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub is_managed: bool,
    pub current_hash: Option<String>,
    pub trust_status: Option<HookTrustStatus>,
    pub handler_type: Option<String>,
}

open_string_enum! {
    pub enum HookTrustStatus {
        Managed = "managed",
        Untrusted = "untrusted",
        Trusted = "trusted",
        Modified = "modified",
    }
}

// ---------------------------------------------------------------------------
// Accounts.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetAccountParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetAccountResponse {
    /// `None`: signed out.
    pub account: Option<Account>,
    #[serde(default)]
    pub requires_openai_auth: bool,
}

open_tagged_union! {
    pub enum Account ("type") {
        /// Not validated by the login or by `account/read` (§16.9).
        ApiKey(Empty) = "apiKey",
        Chatgpt(ChatgptAccount) = "chatgpt",
        AmazonBedrock(BedrockAccount) = "amazonBedrock",
        Gcp(Empty) = "gcp",
    }
}

/// A ChatGPT sign-in. `Debug` leaves out the email and the workspace name.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatgptAccount {
    pub email: Option<String>,
    pub plan_type: Option<Value>,
    pub workspace_name: Option<String>,
}

impl fmt::Debug for ChatgptAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatgptAccount")
            .field("plan_type", &self.plan_type)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BedrockAccount {
    #[serde(default)]
    pub uses_codex_managed_credentials: bool,
}

open_string_enum! {
    pub enum AuthMode {
        ApiKey = "apikey",
        Chatgpt = "chatgpt",
        ChatgptAuthTokens = "chatgptAuthTokens",
        Headers = "headers",
        AgentIdentity = "agentIdentity",
        PersonalAccessToken = "personalAccessToken",
        BedrockApiKey = "bedrockApiKey",
        BedrockAccessKeys = "bedrockAccessKeys",
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetAuthStatusParams {
    pub include_token: Option<bool>,
    pub refresh_token: Option<bool>,
}

/// `Debug` hides the token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetAuthStatusResponse {
    /// `None`: nothing, or nothing the provider in use would take.
    pub auth_method: Option<AuthMode>,
    /// The key, or the ChatGPT access token. `None` beside
    /// [`AuthMode::Chatgpt`]: the login ended and can't be refreshed.
    pub auth_token: Option<String>,
    /// Whether the provider in use takes OpenAI's login or key.
    pub requires_openai_auth: Option<bool>,
}

impl fmt::Debug for GetAuthStatusResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GetAuthStatusResponse")
            .field("auth_method", &self.auth_method)
            .field("auth_token", &redacted(&self.auth_token))
            .field("requires_openai_auth", &self.requires_openai_auth)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetAccountRateLimitsResponse {
    pub rate_limits: RateLimitSnapshot,
    pub rate_limits_by_limit_id: Option<BTreeMap<String, RateLimitSnapshot>>,
    /// `false`: ordinary usage is used up (quota evidence, §5C). `None`
    /// (null or absent, before 0.177): unknown; don't infer it from the
    /// percentages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinary_usage_allowed: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimitSnapshot {
    pub limit_id: Option<String>,
    pub limit_name: Option<String>,
    /// The model a per-model bucket is for (`normalModelSlug`).
    pub normal_model_slug: Option<String>,
    pub primary: Option<RateLimitWindow>,
    pub secondary: Option<RateLimitWindow>,
    pub credits: Option<CreditsSnapshot>,
    pub spend_control_reached: Option<bool>,
    pub plan_type: Option<Value>,
    pub rate_limit_reached_type: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimitWindow {
    pub used_percent: f64,
    pub window_duration_mins: Option<i64>,
    /// Unix seconds.
    pub resets_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreditsSnapshot {
    #[serde(default)]
    pub has_credits: bool,
    #[serde(default)]
    pub unlimited: bool,
    pub balance: Option<String>,
}

/// `account/login/start`. Never logged: `Debug` hides the secrets.
#[derive(Clone, PartialEq, Eq)]
pub enum LoginAccountParams {
    ApiKey { api_key: String },
    Chatgpt,
    ChatgptDeviceCode,
}

impl fmt::Debug for LoginAccountParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ApiKey { .. } => f.write_str("ApiKey { api_key: <redacted> }"),
            Self::Chatgpt => f.write_str("Chatgpt"),
            Self::ChatgptDeviceCode => f.write_str("ChatgptDeviceCode"),
        }
    }
}

impl Serialize for LoginAccountParams {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = Map::new();
        let kind = match self {
            Self::ApiKey { api_key } => {
                map.insert("apiKey".to_owned(), Value::String(api_key.clone()));
                "apiKey"
            }
            Self::Chatgpt => "chatgpt",
            Self::ChatgptDeviceCode => "chatgptDeviceCode",
        };
        map.insert("type".to_owned(), Value::String(kind.to_owned()));
        map.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for LoginAccountParams {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;

        let value = Value::deserialize(deserializer)?;
        match value.get("type").and_then(Value::as_str) {
            Some("apiKey") => value
                .get("apiKey")
                .and_then(Value::as_str)
                .map(|api_key| Self::ApiKey {
                    api_key: api_key.to_owned(),
                })
                .ok_or_else(|| D::Error::missing_field("apiKey")),
            Some("chatgpt") => Ok(Self::Chatgpt),
            Some("chatgptDeviceCode") => Ok(Self::ChatgptDeviceCode),
            _ => Err(D::Error::custom("unsupported login type")),
        }
    }
}

open_tagged_union! {
    pub enum LoginAccountResponse ("type") {
        ApiKey(Empty) = "apiKey",
        /// Browser sign-in; the port is fixed (1455), so serialize them.
        Chatgpt(ChatgptLoginStarted) = "chatgpt",
        ChatgptDeviceCode(DeviceCodeLoginStarted) = "chatgptDeviceCode",
    }
}

/// `Debug` hides `auth_url` (it carries the OAuth state).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatgptLoginStarted {
    pub login_id: String,
    pub auth_url: String,
}

impl fmt::Debug for ChatgptLoginStarted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatgptLoginStarted")
            .field("login_id", &self.login_id)
            .field("auth_url", &Redacted)
            .finish()
    }
}

/// `Debug` hides `user_code`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCodeLoginStarted {
    pub login_id: String,
    pub verification_url: String,
    pub user_code: String,
}

impl fmt::Debug for DeviceCodeLoginStarted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceCodeLoginStarted")
            .field("login_id", &self.login_id)
            .field("verification_url", &self.verification_url)
            .field("user_code", &Redacted)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelLoginAccountParams {
    pub login_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelLoginAccountResponse {
    pub status: Value,
}

// ---------------------------------------------------------------------------
// Server notifications.
// ---------------------------------------------------------------------------

method_union! {
    /// A notification from the app-server. Not typed (kept as `Unknown`):
    /// [`UNUSED_NOTIFICATIONS`], of which `remoteControl/status/changed`
    /// carries the hostname: scrub it from anything recorded.
    pub enum ServerNotification {
        /// A turn error. `willRetry: true` is one failed attempt
        /// (`retracted` for its draft, §16.1).
        Error(ErrorNotification) = "error",
        ThreadStarted(ThreadStartedNotification) = "thread/started",
        ThreadStatusChanged(ThreadStatusChangedNotification) = "thread/status/changed",
        /// For a child: unloaded, not closed (§16.3). Not to be waited on.
        ThreadClosed(ThreadIdNotification) = "thread/closed",
        ThreadArchived(ThreadIdNotification) = "thread/archived",
        ThreadUnarchived(ThreadIdNotification) = "thread/unarchived",
        ThreadReverted(ThreadIdNotification) = "thread/reverted",
        ThreadNameUpdated(ThreadNameUpdatedNotification) = "thread/name/updated",
        ThreadSettingsUpdated(ThreadSettingsUpdatedNotification) = "thread/settings/updated",
        ThreadTokenUsageUpdated(ThreadTokenUsageUpdatedNotification) = "thread/tokenUsage/updated",
        ThreadGoalUpdated(ThreadGoalUpdatedNotification) = "thread/goal/updated",
        ThreadGoalCleared(ThreadIdNotification) = "thread/goal/cleared",
        TurnStarted(TurnNotification) = "turn/started",
        /// Can arrive before the `turn/start` response (§3.1).
        TurnCompleted(TurnNotification) = "turn/completed",
        TurnDiffUpdated(TurnDiffUpdatedNotification) = "turn/diff/updated",
        TurnPlanUpdated(TurnPlanUpdatedNotification) = "turn/plan/updated",
        ItemStarted(ItemStartedNotification) = "item/started",
        ItemCompleted(ItemCompletedNotification) = "item/completed",
        AgentMessageDelta(ItemDeltaNotification) = "item/agentMessage/delta",
        PlanDelta(ItemDeltaNotification) = "item/plan/delta",
        ReasoningSummaryTextDelta(ReasoningSummaryTextDeltaNotification) = "item/reasoning/summaryTextDelta",
        ReasoningSummaryPartAdded(ReasoningSummaryPartAddedNotification) = "item/reasoning/summaryPartAdded",
        ReasoningTextDelta(ReasoningTextDeltaNotification) = "item/reasoning/textDelta",
        CommandExecutionOutputDelta(ItemDeltaNotification) = "item/commandExecution/outputDelta",
        FileChangeOutputDelta(ItemDeltaNotification) = "item/fileChange/outputDelta",
        FileChangePatchUpdated(FileChangePatchUpdatedNotification) = "item/fileChange/patchUpdated",
        McpToolCallProgress(McpToolCallProgressNotification) = "item/mcpToolCall/progress",
        /// The server withdrew a request it had sent.
        ServerRequestResolved(ServerRequestResolvedNotification) = "serverRequest/resolved",
        McpServerStartupStatusUpdated(McpServerStartupStatusNotification) = "mcpServer/startupStatus/updated",
        HookStarted(HookNotification) = "hook/started",
        HookCompleted(HookNotification) = "hook/completed",
        ContextCompacted(TurnIdNotification) = "thread/compacted",
        ModelRerouted(ModelReroutedNotification) = "model/rerouted",
        Warning(WarningNotification) = "warning",
        ConfigWarning(ConfigWarningNotification) = "configWarning",
        DeprecationNotice(DeprecationNoticeNotification) = "deprecationNotice",
        AccountUpdated(AccountUpdatedNotification) = "account/updated",
        AccountRateLimitsUpdated(AccountRateLimitsUpdatedNotification) = "account/rateLimits/updated",
        /// Can arrive before the `account/login/start` response.
        AccountLoginCompleted(AccountLoginCompletedNotification) = "account/login/completed",
    }
}

/// The other notifications Codex 0.177–0.180 can send: known, with nothing to
/// show (but for `commands::REVIEW_COMPLETED`). One in neither list is news.
pub const UNUSED_NOTIFICATIONS: &[&str] = &[
    "account/gatewayOAuth/changed",
    "app/list/updated",
    "autoApprovalReview/strictReviewRequired",
    "command/exec/outputDelta",
    "externalAgentConfig/import/completed",
    "externalAgentConfig/import/progress",
    "fs/changed",
    "fuzzyFileSearch/sessionCompleted",
    "fuzzyFileSearch/sessionUpdated",
    "guardianWarning",
    "item/autoApprovalReview/completed",
    "item/autoApprovalReview/started",
    "item/commandExecution/terminalInteraction",
    "mcpServer/event/stream/notification",
    "mcpServer/oauthLogin/completed",
    "model/safetyBuffering/updated",
    "model/verification",
    "modelProvider/authRecoveryCompleted",
    "modelProvider/authRecoveryStarted",
    "process/exited",
    "process/outputDelta",
    "project/changed",
    "rawResponse/completed",
    "rawResponseItem/completed",
    "remoteControl/status/changed",
    "skills/changed",
    "thread/attachment/updated",
    "thread/deleted",
    "thread/environment/connected",
    "thread/environment/disconnected",
    "thread/prediction/updated",
    "thread/project/updated",
    "thread/queue/changed",
    "thread/readState/changed",
    "thread/realtime/closed",
    "thread/realtime/error",
    "thread/realtime/item/completed",
    "thread/realtime/item/started",
    "thread/realtime/item/transcript/delta",
    "thread/realtime/itemAdded",
    "thread/realtime/outputAudio/delta",
    "thread/realtime/sdp",
    "thread/realtime/started",
    "thread/realtime/transcript/delta",
    "thread/realtime/transcript/done",
    "thread/sample/textDelta",
    "thread/search/partial",
    "thread/section/changed",
    "turn/moderationMetadata",
    "windows/worldWritableWarning",
    "windowsSandbox/setupCompleted",
];

impl ServerNotification {
    /// Nothing this version of Codeg knows, or can't read any more
    /// (`drivers::unknown`).
    pub fn is_news(&self) -> bool {
        self.is_unknown() && !UNUSED_NOTIFICATIONS.contains(&self.method())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorNotification {
    pub error: TurnError,
    #[serde(default)]
    pub will_retry: bool,
    pub thread_id: String,
    pub turn_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadStartedNotification {
    pub thread: Thread,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadStatusChangedNotification {
    pub thread_id: String,
    pub status: ThreadStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadIdNotification {
    pub thread_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnIdNotification {
    pub thread_id: String,
    pub turn_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadNameUpdatedNotification {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSettingsUpdatedNotification {
    pub thread_id: String,
    pub thread_settings: ThreadSettings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTokenUsageUpdatedNotification {
    pub thread_id: String,
    pub turn_id: Option<String>,
    pub token_usage: ThreadTokenUsage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTokenUsage {
    pub total: TokenUsageBreakdown,
    pub last: TokenUsageBreakdown,
    /// Refines Codeg's catalog capacity (§16.3).
    pub model_context_window: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsageBreakdown {
    #[serde(default)]
    pub total_tokens: i64,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub cached_input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    #[serde(default)]
    pub reasoning_output_tokens: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadGoalUpdatedNotification {
    pub thread_id: String,
    pub turn_id: Option<String>,
    pub goal: ThreadGoal,
}

/// `turn/started`, `turn/completed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnNotification {
    pub thread_id: String,
    pub turn: Turn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnDiffUpdatedNotification {
    pub thread_id: String,
    pub turn_id: String,
    #[serde(default)]
    pub diff: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnPlanUpdatedNotification {
    pub thread_id: String,
    pub turn_id: String,
    pub explanation: Option<String>,
    #[serde(default)]
    pub plan: Vec<TurnPlanStep>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnPlanStep {
    pub step: String,
    pub status: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemStartedNotification {
    pub item: ThreadItem,
    pub thread_id: String,
    pub turn_id: String,
    pub started_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemCompletedNotification {
    pub item: ThreadItem,
    pub thread_id: String,
    pub turn_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_token_count: Option<i64>,
    pub completed_at_ms: Option<i64>,
}

/// A text delta of one item (agent message, plan, command output, legacy
/// patch output).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemDeltaNotification {
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub delta: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningSummaryTextDeltaNotification {
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub delta: String,
    #[serde(default)]
    pub summary_index: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningSummaryPartAddedNotification {
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    #[serde(default)]
    pub summary_index: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningTextDeltaNotification {
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub delta: String,
    #[serde(default)]
    pub content_index: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChangePatchUpdatedNotification {
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    #[serde(default)]
    pub changes: Vec<FileUpdateChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolCallProgressNotification {
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerRequestResolvedNotification {
    pub thread_id: String,
    pub request_id: RequestId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerStartupStatusNotification {
    /// `None` for a process-level server.
    pub thread_id: Option<String>,
    pub name: String,
    pub status: McpServerStartupState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    pub error: Option<String>,
    pub failure_reason: Option<Value>,
}

open_string_enum! {
    pub enum McpServerStartupState {
        Starting = "starting",
        Ready = "ready",
        Failed = "failed",
        Cancelled = "cancelled",
    }
}

/// `hook/started`, `hook/completed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookNotification {
    pub thread_id: String,
    pub turn_id: Option<String>,
    /// `HookRunSummary`, as is.
    pub run: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelReroutedNotification {
    pub thread_id: String,
    pub turn_id: String,
    pub from_model: String,
    pub to_model: String,
    pub reason: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WarningNotification {
    pub thread_id: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigWarningNotification {
    pub summary: String,
    pub details: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeprecationNoticeNotification {
    pub summary: String,
    pub details: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountUpdatedNotification {
    pub auth_mode: Option<AuthMode>,
    pub plan_type: Option<Value>,
    pub reason: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountRateLimitsUpdatedNotification {
    pub rate_limits: RateLimitSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountLoginCompletedNotification {
    pub login_id: Option<String>,
    #[serde(default)]
    pub success: bool,
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// Server requests.
// ---------------------------------------------------------------------------

method_union! {
    /// A request from the app-server. Answer every one: Codex waits. Not
    /// typed: `item/tool/call` (Codeg registers no dynamic tools),
    /// `account/chatgptAuthTokens/refresh`, `attestation/generate`, and the
    /// legacy `applyPatchApproval` / `execCommandApproval`.
    pub enum ServerRequest {
        /// Identity = JSON-RPC id + `approvalId`; one item can ask twice
        /// (§16.1, §16.9).
        CommandExecutionApproval(CommandExecutionRequestApprovalParams) = "item/commandExecution/requestApproval",
        FileChangeApproval(FileChangeRequestApprovalParams) = "item/fileChange/requestApproval",
        PermissionsApproval(PermissionsRequestApprovalParams) = "item/permissions/requestApproval",
        McpServerElicitation(McpServerElicitationRequestParams) = "mcpServer/elicitation/request",
        ToolRequestUserInput(ToolRequestUserInputParams) = "item/tool/requestUserInput",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandExecutionRequestApprovalParams {
    /// Missing before the field existed: a plain command.
    pub kind: Option<CommandExecutionApprovalKind>,
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub started_at_ms: Option<i64>,
    /// `None` for the first ask; `sandbox-retry:<uuid>` for the retry
    /// outside the sandbox (§16.9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    pub environment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_approval_context: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_actions: Option<Vec<CommandAction>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_permissions: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_execpolicy_amendment: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_network_policy_amendments: Option<Vec<Value>>,
    /// The answers this ask allows; `None` on servers that don't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_decisions: Option<Vec<CommandExecutionApprovalDecision>>,
}

open_string_enum! {
    pub enum CommandExecutionApprovalKind {
        Command = "command",
        HumanCommand = "humanCommand",
        WriteStdin = "writeStdin",
    }
}

/// An answer to a command approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandExecutionApprovalDecision {
    Accept,
    AcceptForSession,
    /// `{acceptWithExecpolicyAmendment: {execpolicy_amendment}}`.
    AcceptWithExecpolicyAmendment { execpolicy_amendment: Value },
    /// `{applyNetworkPolicyAmendment: {network_policy_amendment}}`.
    ApplyNetworkPolicyAmendment { network_policy_amendment: Value },
    Decline,
    Cancel,
    Unknown(Value),
}

impl Serialize for CommandExecutionApprovalDecision {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let amendment = |outer: &str, inner: &str, value: &Value| {
            let mut map = Map::new();
            map.insert(inner.to_owned(), value.clone());
            single_key_value::<_, S::Error>(outer, &map)
        };
        let value = match self {
            Self::Accept => return serializer.serialize_str("accept"),
            Self::AcceptForSession => return serializer.serialize_str("acceptForSession"),
            Self::Decline => return serializer.serialize_str("decline"),
            Self::Cancel => return serializer.serialize_str("cancel"),
            Self::AcceptWithExecpolicyAmendment {
                execpolicy_amendment,
            } => amendment(
                "acceptWithExecpolicyAmendment",
                "execpolicy_amendment",
                execpolicy_amendment,
            )?,
            Self::ApplyNetworkPolicyAmendment {
                network_policy_amendment,
            } => amendment(
                "applyNetworkPolicyAmendment",
                "network_policy_amendment",
                network_policy_amendment,
            )?,
            Self::Unknown(value) => return value.serialize(serializer),
        };
        value.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for CommandExecutionApprovalDecision {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let decoded = match value.as_str() {
            Some("accept") => Some(Self::Accept),
            Some("acceptForSession") => Some(Self::AcceptForSession),
            Some("decline") => Some(Self::Decline),
            Some("cancel") => Some(Self::Cancel),
            Some(_) => None,
            None => Self::decode_amendment(&value),
        };
        Ok(decoded.unwrap_or(Self::Unknown(value)))
    }
}

impl CommandExecutionApprovalDecision {
    fn decode_amendment(value: &Value) -> Option<Self> {
        match single_key(value) {
            Some(("acceptWithExecpolicyAmendment", inner)) => inner
                .get("execpolicy_amendment")
                .cloned()
                .map(|execpolicy_amendment| Self::AcceptWithExecpolicyAmendment {
                    execpolicy_amendment,
                }),
            Some(("applyNetworkPolicyAmendment", inner)) => inner
                .get("network_policy_amendment")
                .cloned()
                .map(|network_policy_amendment| Self::ApplyNetworkPolicyAmendment {
                    network_policy_amendment,
                }),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandExecutionRequestApprovalResponse {
    pub decision: CommandExecutionApprovalDecision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChangeRequestApprovalParams {
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChangeRequestApprovalResponse {
    pub decision: FileChangeApprovalDecision,
}

open_string_enum! {
    pub enum FileChangeApprovalDecision {
        Accept = "accept",
        AcceptForSession = "acceptForSession",
        Decline = "decline",
        Cancel = "cancel",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionsRequestApprovalParams {
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub environment_id: Option<String>,
    pub started_at_ms: Option<i64>,
    pub cwd: Option<String>,
    pub reason: Option<String>,
    /// `{network, fileSystem}`, as is; the grant echoes a subset of it.
    pub permissions: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionsRequestApprovalResponse {
    pub permissions: Value,
    pub scope: PermissionGrantScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict_auto_review: Option<bool>,
}

open_string_enum! {
    pub enum PermissionGrantScope {
        Turn = "turn",
        Session = "session",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerElicitationRequestParams {
    pub thread_id: String,
    pub turn_id: Option<String>,
    pub server_name: String,
    pub environment_id: Option<String>,
    /// The `mode`-tagged rest of the request.
    #[serde(flatten)]
    pub request: McpElicitation,
}

open_tagged_union! {
    /// What an MCP server asks for. Not typed: `openai/userVerification`,
    /// `openai/form`, `openaiForm`.
    pub enum McpElicitation ("mode") {
        Form(FormElicitation) = "form",
        Url(UrlElicitation) = "url",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormElicitation {
    pub message: String,
    /// A JSON Schema object.
    pub requested_schema: Value,
    #[serde(rename = "_meta")]
    pub meta: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UrlElicitation {
    pub message: String,
    pub url: String,
    pub elicitation_id: String,
    #[serde(rename = "_meta")]
    pub meta: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerElicitationRequestResponse {
    pub action: McpServerElicitationAction,
    pub content: Option<Value>,
    #[serde(rename = "_meta")]
    pub meta: Option<Value>,
}

open_string_enum! {
    pub enum McpServerElicitationAction {
        Accept = "accept",
        Decline = "decline",
        Cancel = "cancel",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolRequestUserInputParams {
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
    #[serde(default)]
    pub questions: Vec<ToolRequestUserInputQuestion>,
    /// `false`: answered in the background (`outlives_turn`).
    #[serde(default)]
    pub is_blocking: bool,
    pub auto_resolution_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolRequestUserInputQuestion {
    pub id: String,
    #[serde(default)]
    pub header: String,
    #[serde(default)]
    pub question: String,
    #[serde(default)]
    pub is_other: bool,
    #[serde(default)]
    pub is_secret: bool,
    pub options: Option<Vec<ToolRequestUserInputOption>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRequestUserInputOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

/// Answers keyed by question id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRequestUserInputResponse {
    pub answers: BTreeMap<String, ToolRequestUserInputAnswer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRequestUserInputAnswer {
    pub answers: Vec<String>,
}

// ---------------------------------------------------------------------------
// Routing.
// ---------------------------------------------------------------------------

/// The thread a server frame belongs to: `params.threadId`, or
/// `params.thread.id` for `thread/started`. `None` for process-level frames
/// (account notifications, a process-level MCP server, …).
pub fn frame_thread_id(params: &Value) -> Option<&str> {
    params
        .get("threadId")
        .and_then(Value::as_str)
        .or_else(|| params.get("thread")?.get("id")?.as_str())
        .filter(|id| !id.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    fn recordings_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recordings/codex/0.179.0")
    }

    fn wire_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
            .map(|entry| entry.expect("dir entry").path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                wire_files(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "ndjson") {
                out.push(path);
            }
        }
    }

    /// `(dir, message)` of every JSON-RPC line of one wire file.
    fn frames(path: &Path) -> Vec<(String, Value)> {
        let text = std::fs::read_to_string(path).expect("read recording");
        text.lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| {
                let record: Value = serde_json::from_str(line).expect("recording line");
                let dir = record["dir"].as_str().expect("dir").to_owned();
                let message = record.get("line")?.clone();
                // stderr lines are strings.
                message.is_object().then_some((dir, message))
            })
            .collect()
    }

    /// Every key `ours` has (recursively, through objects and arrays) is in
    /// `original`: a decoded frame written back invents no field, so no
    /// field name is misspelt.
    fn assert_keys_subset(ours: &Value, original: &Value, at: &str) {
        match (ours, original) {
            (Value::Object(ours), Value::Object(original)) => {
                for (key, value) in ours {
                    let Some(theirs) = original.get(key) else {
                        panic!("{at}: `{key}` is not in the frame");
                    };
                    assert_keys_subset(value, theirs, &format!("{at}.{key}"));
                }
            }
            (Value::Array(ours), Value::Array(original)) => {
                assert_eq!(ours.len(), original.len(), "{at}: array length");
                for (index, (value, theirs)) in ours.iter().zip(original).enumerate() {
                    assert_keys_subset(value, theirs, &format!("{at}[{index}]"));
                }
            }
            (Value::Object(_), _) => panic!("{at}: an object where the frame has {original}"),
            _ => {}
        }
    }

    fn roundtrip<T: DeserializeOwned + Serialize>(value: &Value) -> Value {
        let typed: T = T::deserialize(value).expect("decodes");
        serde_json::to_value(&typed).expect("encodes")
    }

    /// A typed response written back, by the method it answers; `None` for
    /// a method without a typed response.
    fn typed_response(method: &str, result: &Value) -> Option<Value> {
        Some(match method {
            "initialize" => roundtrip::<InitializeResponse>(result),
            "thread/start" | "thread/fork" => roundtrip::<ThreadStartResponse>(result),
            "thread/resume" => roundtrip::<ThreadResumeResponse>(result),
            "thread/revert" => roundtrip::<ThreadRevertResponse>(result),
            "thread/unsubscribe" => roundtrip::<ThreadUnsubscribeResponse>(result),
            "thread/read" => roundtrip::<ThreadReadResponse>(result),
            "thread/turns/list" => roundtrip::<ThreadTurnsListResponse>(result),
            "turn/start" => roundtrip::<TurnStartResponse>(result),
            "config/read" => roundtrip::<ConfigReadResponse>(result),
            "config/value/write" => roundtrip::<ConfigWriteResponse>(result),
            "hooks/list" => roundtrip::<HooksListResponse>(result),
            "account/read" => roundtrip::<GetAccountResponse>(result),
            "account/login/start" => roundtrip::<LoginAccountResponse>(result),
            "thread/compact/start" | "turn/interrupt" | "thread/settings/update" => {
                roundtrip::<Empty>(result)
            }
            _ => return None,
        })
    }

    /// A typed client request written back; `None` for a method Codeg has no
    /// params type for (`thread/list`, `plugin/list`).
    fn typed_params(method: &str, params: &Value) -> Option<Value> {
        Some(match method {
            "initialize" => roundtrip::<InitializeParams>(params),
            "thread/start" => roundtrip::<ThreadStartParams>(params),
            "thread/resume" => roundtrip::<ThreadResumeParams>(params),
            "thread/fork" => roundtrip::<ThreadForkParams>(params),
            "thread/revert" => roundtrip::<ThreadRevertParams>(params),
            "thread/unsubscribe" | "thread/compact/start" => roundtrip::<ThreadIdParams>(params),
            "thread/read" => roundtrip::<ThreadReadParams>(params),
            "thread/turns/list" => roundtrip::<ThreadTurnsListParams>(params),
            "thread/settings/update" => roundtrip::<ThreadSettingsUpdateParams>(params),
            "turn/start" => roundtrip::<TurnStartParams>(params),
            "turn/interrupt" => roundtrip::<TurnInterruptParams>(params),
            "config/read" => roundtrip::<ConfigReadParams>(params),
            "config/value/write" => roundtrip::<ConfigValueWriteParams>(params),
            "hooks/list" => roundtrip::<HooksListParams>(params),
            "account/read" => roundtrip::<GetAccountParams>(params),
            "account/login/start" => roundtrip::<LoginAccountParams>(params),
            _ => return None,
        })
    }

    /// Codeg's answer to a server request, written back.
    fn typed_answer(method: &str, result: &Value) -> Value {
        match method {
            "item/commandExecution/requestApproval" => {
                roundtrip::<CommandExecutionRequestApprovalResponse>(result)
            }
            "mcpServer/elicitation/request" => {
                roundtrip::<McpServerElicitationRequestResponse>(result)
            }
            other => panic!("no answer type for {other}"),
        }
    }

    /// Every recorded 0.179.0 frame decodes; none of the server's falls into
    /// `Unknown` but the named untyped notifications; written back, each
    /// keeps only keys it had; the client's own requests and answers are
    /// written back unchanged.
    #[test]
    fn every_recorded_frame_decodes_and_writes_back() {
        let mut files = Vec::new();
        wire_files(&recordings_root(), &mut files);
        assert!(files.len() > 30, "recordings missing: {}", files.len());
        let mut typed = 0usize;
        for file in &files {
            let at_file = file.display().to_string();
            // Per process: client request ids → method, server request ids →
            // method.
            let mut client_requests: HashMap<RequestId, String> = HashMap::new();
            let mut server_requests: HashMap<RequestId, String> = HashMap::new();
            for (index, (dir, message)) in frames(file).into_iter().enumerate() {
                let at = format!("{at_file} frame {index}");
                let incoming = Incoming::from_value(message.clone())
                    .unwrap_or_else(|frame| panic!("{at}: not JSON-RPC: {frame}"));
                match (dir.as_str(), incoming) {
                    ("c2a", Incoming::Request { id, method, params }) => {
                        if let Some(ours) = typed_params(&method, &params) {
                            assert_eq!(ours, params, "{at}: {method} params");
                            typed += 1;
                        }
                        client_requests.insert(id, method);
                    }
                    ("c2a", Incoming::Notification { method, .. }) => {
                        assert_eq!(method, "initialized", "{at}");
                    }
                    ("c2a", Incoming::Response { id, result }) => {
                        let method = server_requests.get(&id).expect("answered request");
                        assert_eq!(typed_answer(method, &result), result, "{at}");
                        typed += 1;
                    }
                    ("a2c", Incoming::Response { id, result }) => {
                        let method = client_requests.get(&id).expect("asked request");
                        if let Some(ours) = typed_response(method, &result) {
                            assert_keys_subset(&ours, &result, &format!("{at} {method}"));
                            typed += 1;
                        }
                    }
                    ("a2c", Incoming::Error { id, error }) => {
                        assert!(id.is_some(), "{at}: error without id");
                        assert!(!error.message.is_empty(), "{at}");
                    }
                    ("a2c", Incoming::Request { id, method, params }) => {
                        let request = ServerRequest::from_parts(&method, params.clone());
                        assert!(!request.is_unknown(), "{at}: {method} fell into Unknown");
                        let ours = request.params().expect("encodes");
                        assert_keys_subset(&ours, &params, &format!("{at} {method}"));
                        server_requests.insert(id, method);
                        typed += 1;
                    }
                    ("a2c", Incoming::Notification { method, params }) => {
                        let notification =
                            ServerNotification::from_parts(&method, params.clone());
                        assert!(!notification.is_news(), "{at}: {method} is no news");
                        if UNUSED_NOTIFICATIONS.contains(&method.as_str()) {
                            assert!(notification.is_unknown(), "{at}: {method} is typed now");
                            continue;
                        }
                        assert!(
                            !notification.is_unknown(),
                            "{at}: {method} fell into Unknown"
                        );
                        if let ServerNotification::ItemStarted(ItemStartedNotification {
                            item,
                            ..
                        })
                        | ServerNotification::ItemCompleted(ItemCompletedNotification {
                            item,
                            ..
                        }) = &notification
                        {
                            assert!(!item.is_unknown(), "{at}: item {:?}", item.tag());
                        }
                        let ours = notification.params().expect("encodes");
                        assert_keys_subset(&ours, &params, &format!("{at} {method}"));
                        typed += 1;
                    }
                    (dir, other) => panic!("{at}: unexpected {dir} frame {other:?}"),
                }
            }
        }
        assert!(typed > 500, "only {typed} typed frames");
    }

    /// A name in both lists would be shown and still counted as unused.
    #[test]
    fn a_notification_is_typed_or_unused_not_both() {
        for method in UNUSED_NOTIFICATIONS {
            assert!(!ServerNotification::METHODS.contains(method), "{method}");
        }
    }

    #[test]
    fn an_unknown_notification_passes_through() {
        let params = json!({"threadId": "t1", "brandNew": [1, 2]});
        let notification = ServerNotification::from_parts("thread/brandNew", params.clone());
        assert!(notification.is_unknown());
        assert_eq!(notification.method(), "thread/brandNew");
        assert_eq!(notification.params().unwrap(), params);
    }

    #[test]
    fn a_known_method_with_a_bad_shape_is_unknown_not_an_error() {
        let params = json!({"threadId": 7});
        let notification = ServerNotification::from_parts("thread/closed", params.clone());
        assert!(notification.is_unknown());
        assert!(notification.is_news(), "Codeg can't read it any more");
        assert_eq!(notification.params().unwrap(), params);
    }

    #[test]
    fn an_unknown_item_type_passes_through_inside_a_typed_frame() {
        let item = json!({"type": "hologram", "id": "i1", "depth": 3});
        let params = json!({
            "item": item, "threadId": "t1", "turnId": "u1", "startedAtMs": 1
        });
        match ServerNotification::from_parts("item/started", params.clone()) {
            ServerNotification::ItemStarted(started) => {
                assert!(started.item.is_unknown());
                assert_eq!(started.item.tag(), Some("hologram"));
                assert_eq!(started.item.id(), Some("i1"));
                assert_eq!(serde_json::to_value(&started).unwrap(), params);
            }
            other => panic!("expected ItemStarted, got {other:?}"),
        }
    }

    #[test]
    fn open_enums_keep_unknown_values() {
        let status: TurnStatus = serde_json::from_value(json!("paused")).unwrap();
        assert_eq!(status, TurnStatus::Unknown(json!("paused")));
        assert_eq!(serde_json::to_value(&status).unwrap(), json!("paused"));

        let policy: AskForApproval = serde_json::from_value(json!("on-failure")).unwrap();
        assert_eq!(policy, AskForApproval::Unknown(json!("on-failure")));

        let thread: ThreadStatus =
            serde_json::from_value(json!({"type": "hibernating"})).unwrap();
        assert!(matches!(thread, ThreadStatus::Unknown(_)));

        let info: CodexErrorInfo =
            serde_json::from_value(json!({"quotaWobble": {"x": 1}})).unwrap();
        assert_eq!(info.native_code().as_deref(), Some("quotaWobble"));
        assert_eq!(
            serde_json::to_value(&info).unwrap(),
            json!({"quotaWobble": {"x": 1}})
        );
        let code: CodexErrorInfo = serde_json::from_value(json!("brandNewCode")).unwrap();
        assert_eq!(code, CodexErrorInfo::Code(CodexErrorCode::Unknown(json!("brandNewCode"))));
    }

    #[test]
    fn error_info_reads_codes_and_http_statuses() {
        let spend: CodexErrorInfo =
            serde_json::from_value(json!("gatewaySpendLimitExceeded")).unwrap();
        assert_eq!(
            spend,
            CodexErrorInfo::Code(CodexErrorCode::GatewaySpendLimitExceeded)
        );
        let http: CodexErrorInfo =
            serde_json::from_value(json!({"httpConnectionFailed": {"httpStatusCode": 401}}))
                .unwrap();
        assert_eq!(http.http_status(), Some(401));
        assert_eq!(http.native_code().as_deref(), Some("httpConnectionFailed"));
        let steer: CodexErrorInfo = serde_json::from_value(
            json!({"activeTurnNotSteerable": {"turnKind": "compact"}}),
        )
        .unwrap();
        assert_eq!(
            steer,
            CodexErrorInfo::ActiveTurnNotSteerable {
                turn_kind: NonSteerableTurnKind::Compact
            }
        );
        assert_eq!(
            serde_json::to_value(&steer).unwrap(),
            json!({"activeTurnNotSteerable": {"turnKind": "compact"}})
        );
    }

    #[test]
    fn the_granular_policy_is_written_the_way_codex_reads_it() {
        let full_access = AskForApproval::Granular(GranularApproval {
            sandbox_approval: false,
            rules: false,
            skill_approval: false,
            request_permissions: false,
            mcp_elicitations: true,
        });
        let written = serde_json::to_value(&full_access).unwrap();
        assert_eq!(
            written,
            json!({"granular": {
                "sandbox_approval": false, "rules": false, "skill_approval": false,
                "request_permissions": false, "mcp_elicitations": true
            }})
        );
        assert_eq!(
            serde_json::from_value::<AskForApproval>(written).unwrap(),
            full_access
        );
    }

    #[test]
    fn the_handshake_asks_for_the_experimental_api_and_reads_the_version() {
        let params = serde_json::to_value(InitializeParams::codeg()).unwrap();
        assert_eq!(params["capabilities"]["experimentalApi"], json!(true));
        assert_eq!(params["clientInfo"]["name"], json!("codeg"));

        let version = parse_user_agent_version(
            "codeg-live/0.179.0 (Mac OS 27.2.1; arm64) xterm-256color (codeg-live; 0.0.0)",
        );
        assert_eq!(version, Some(semver::Version::new(0, 179, 0)));
        assert_eq!(
            parse_user_agent_version("codeg/0.180.0-alpha.15 (Linux; x86_64)")
                .map(|v| v.to_string())
                .as_deref(),
            Some("0.180.0-alpha.15")
        );
        assert_eq!(parse_user_agent_version("codeg (no version)"), None);
        assert_eq!(parse_user_agent_version(""), None);
    }

    #[test]
    fn envelope_classification() {
        let response = Incoming::from_value(json!({"id": 3, "result": {"ok": true}})).unwrap();
        assert_eq!(
            response,
            Incoming::Response {
                id: RequestId::Integer(3),
                result: json!({"ok": true})
            }
        );
        let error = Incoming::from_value(json!({
            "error": {"code": -32600, "message": "thread t is closing; retry thread/resume after the thread is closed"},
            "id": 4
        }))
        .unwrap();
        match error {
            Incoming::Error { id, error } => {
                assert_eq!(id, Some(RequestId::Integer(4)));
                assert!(error.is_thread_closing());
            }
            other => panic!("{other:?}"),
        }
        let request =
            Incoming::from_value(json!({"id": "a", "method": "x/y", "params": {}})).unwrap();
        assert!(matches!(request, Incoming::Request { id: RequestId::String(_), .. }));
        let notification = Incoming::from_value(json!({"method": "x/z"})).unwrap();
        assert_eq!(
            notification,
            Incoming::Notification {
                method: "x/z".to_owned(),
                params: Value::Null
            }
        );
        assert!(Incoming::from_value(json!([1, 2])).is_err());
        assert!(Incoming::from_value(json!({"id": 1})).is_err());

        // Codeg's frames: no `jsonrpc`, no `params` when there are none.
        assert_eq!(
            request_frame(&RequestId::Integer(1), "account/rateLimits/read", Value::Null),
            json!({"id": 1, "method": "account/rateLimits/read"})
        );
        assert_eq!(
            notification_frame("initialized", Value::Null),
            json!({"method": "initialized"})
        );
        let refusal = RpcError::new(RpcError::METHOD_NOT_FOUND, "nope");
        assert_eq!(
            error_frame(&RequestId::Integer(0), &refusal),
            json!({"id": 0, "error": {"code": -32601, "message": "nope"}})
        );
    }

    #[test]
    fn frames_route_by_thread_id() {
        assert_eq!(frame_thread_id(&json!({"threadId": "a"})), Some("a"));
        assert_eq!(frame_thread_id(&json!({"thread": {"id": "b"}})), Some("b"));
        assert_eq!(frame_thread_id(&json!({"threadId": null, "name": "x"})), None);
        assert_eq!(frame_thread_id(&json!({"rateLimits": {}})), None);
    }

    #[test]
    fn secrets_and_emails_stay_out_of_debug() {
        let login = LoginAccountParams::ApiKey {
            api_key: "sk-secret".to_owned(),
        };
        assert!(!format!("{login:?}").contains("sk-secret"));
        assert_eq!(
            serde_json::to_value(&login).unwrap(),
            json!({"type": "apiKey", "apiKey": "sk-secret"})
        );
        let status: GetAuthStatusResponse = serde_json::from_value(json!({
            "authMethod": "apikey", "authToken": "sk-secret", "requiresOpenaiAuth": true
        }))
        .unwrap();
        assert_eq!(status.auth_method, Some(AuthMode::ApiKey));
        assert_eq!(status.auth_token.as_deref(), Some("sk-secret"));
        assert!(!format!("{status:?}").contains("sk-secret"));
        let account = ChatgptAccount {
            email: Some("someone@example.invalid".to_owned()),
            plan_type: Some(json!("plus")),
            workspace_name: Some("Team".to_owned()),
        };
        let printed = format!("{account:?}");
        assert!(!printed.contains("someone@"), "{printed}");
        assert!(!printed.contains("Team"), "{printed}");

        let mut config = ConfigOverrides::new();
        config.insert(
            "model_providers".to_owned(),
            json!({"codeg": {"experimental_bearer_token": "tok-fixture-secret"}}),
        );
        let start = ThreadStartParams {
            model: Some("gpt-x".to_owned()),
            config: Some(config.clone()),
            ..ThreadStartParams::default()
        };
        let resume = ThreadResumeParams {
            thread_id: "t".to_owned(),
            config: Some(config.clone()),
            ..ThreadResumeParams::default()
        };
        let fork = ThreadForkParams {
            thread_id: "t".to_owned(),
            config: Some(config.clone()),
            ..ThreadForkParams::default()
        };
        let read = ConfigReadResponse {
            config: config.clone(),
            origins: Map::new(),
            layers: Some(vec![Value::Object(config.clone())]),
        };
        let write = ConfigValueWriteParams {
            key_path: "model_providers.codeg.experimental_bearer_token".to_owned(),
            value: json!("tok-fixture-secret"),
            merge_strategy: MergeStrategy::Replace,
            file_path: None,
            expected_version: None,
        };
        let browser = ChatgptLoginStarted {
            login_id: "l1".to_owned(),
            auth_url: "https://auth.invalid/?state=state-fixture-secret".to_owned(),
        };
        let device = DeviceCodeLoginStarted {
            login_id: "l2".to_owned(),
            verification_url: "https://auth.invalid/device".to_owned(),
            user_code: "CODE-fixture-secret".to_owned(),
        };
        let printed = [
            format!("{start:?}"),
            format!("{resume:?}"),
            format!("{fork:?}"),
            format!("{read:?}"),
            format!("{write:?}"),
            format!("{browser:?}"),
            format!("{device:?}"),
        ];
        for printed in &printed {
            assert!(!printed.contains("fixture-secret"), "{printed}");
            assert!(printed.contains("<redacted>"), "{printed}");
        }
        // What isn't secret still shows.
        assert!(printed[0].contains("gpt-x"));
        assert!(printed[4].contains("experimental_bearer_token"));
        // And the wire form is untouched.
        assert_eq!(
            serde_json::to_value(&device).unwrap()["userCode"],
            "CODE-fixture-secret"
        );
    }

    /// An `async` agent message keeps its delivery and questions.
    #[test]
    fn an_async_agent_message_keeps_its_questions() {
        let frame = json!({
            "method": "item/completed",
            "params": {
                "threadId": "t", "turnId": "u", "completedAtMs": 1,
                "item": {
                    "type": "agentMessage", "id": "m1", "text": "Which one?",
                    "phase": "final_answer", "moderation": null, "memoryCitation": null,
                    "delivery": "async",
                    "questions": [
                        {"title": "Pick a database", "options": ["sqlite", "postgres"]},
                        {"title": "Anything else?", "options": null}
                    ]
                }
            }
        });
        let notification =
            ServerNotification::from_parts("item/completed", frame["params"].clone());
        let ServerNotification::ItemCompleted(completed) = &notification else {
            panic!("not typed: {notification:?}");
        };
        let ThreadItem::AgentMessage(message) = &completed.item else {
            panic!("not an agent message: {:?}", completed.item);
        };
        assert_eq!(message.delivery, Some(AgentMessageDelivery::Async));
        let questions = message.questions.as_deref().expect("questions");
        assert_eq!(questions.len(), 2);
        assert_eq!(questions[0].title, "Pick a database");
        assert_eq!(
            questions[0].options.as_deref(),
            Some(&["sqlite".to_owned(), "postgres".to_owned()][..])
        );
        assert_eq!(questions[1].options, None);
        // Written back as read.
        let written = notification.params().unwrap();
        assert_eq!(written["item"]["delivery"], "async");
        assert_eq!(written["item"]["questions"], frame["params"]["item"]["questions"]);
        // A delivery this build doesn't know is kept.
        let later: AgentMessageDelivery = serde_json::from_value(json!("deferred")).unwrap();
        assert!(matches!(later, AgentMessageDelivery::Unknown(_)));
    }

    #[test]
    fn rate_limits_read_ordinary_usage_allowed() {
        let base = json!({
            "rateLimits": {
                "limitId": "codex", "limitName": null, "primary": null, "secondary": null,
                "credits": null, "spendControlReached": null, "planType": null,
                "rateLimitReachedType": null
            },
            "rateLimitsByLimitId": null
        });
        for (field, expected) in [
            (Some(json!(false)), Some(false)),
            (Some(json!(true)), Some(true)),
            (Some(Value::Null), None),
            (None, None),
        ] {
            let mut frame = base.clone();
            if let Some(field) = field {
                frame["ordinaryUsageAllowed"] = field;
            }
            let read: GetAccountRateLimitsResponse = serde_json::from_value(frame).unwrap();
            assert_eq!(read.ordinary_usage_allowed, expected);
        }
    }

    #[test]
    fn client_methods_are_unique() {
        let mut methods = CLIENT_METHODS.to_vec();
        methods.sort_unstable();
        methods.dedup();
        assert_eq!(methods.len(), CLIENT_METHODS.len());
        assert_eq!(<ThreadStart as ClientMethod>::METHOD, "thread/start");
    }
}
