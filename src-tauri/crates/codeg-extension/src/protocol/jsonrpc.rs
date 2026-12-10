//! JSON-RPC 2.0 envelopes and the NDJSON framing of the process protocol.
//!
//! - **Framing**: one JSON message per line on the extension's stdin and
//!   stdout, `\n`-terminated (a `\r` before it is tolerated), UTF-8, like
//!   MCP's stdio transport. A message is at most [`MAX_MESSAGE_BYTES`] bytes,
//!   not counting the line break. Blank lines are ignored. stdout carries
//!   protocol messages only; every stderr line is a log line.
//! - **Messages**: requests (with an `id`), notifications (without), and
//!   responses (`result` or `error`). Params are always by name (an object).
//! - **Ids**: an integer or a string, chosen by the sender; each side keeps
//!   its own sequence. The host uses integers.
//!
//! [`LineDecoder`] splits a byte stream into lines with the size limit
//! enforced while reading; [`decode_line`] and [`encode_line`] convert one
//! line.

use std::borrow::Cow;
use std::fmt;

use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::error::{ExtError, ExtResult};

/// The `jsonrpc` member of every message.
pub const JSONRPC_VERSION: &str = "2.0";

/// Largest message, in bytes of its JSON text (the line without its line
/// break).
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

/// The method name of the cancellation notification, sent in both
/// directions.
pub const CANCEL_REQUEST: &str = "$/cancelRequest";

// ---------------------------------------------------------------------------
// Version and id
// ---------------------------------------------------------------------------

/// The `"jsonrpc": "2.0"` member. Reading anything else fails.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct JsonRpcVersion;

impl Serialize for JsonRpcVersion {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(JSONRPC_VERSION)
    }
}

impl<'de> Deserialize<'de> for JsonRpcVersion {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Cow::<'de, str>::deserialize(deserializer)?;
        if raw == JSONRPC_VERSION {
            Ok(JsonRpcVersion)
        } else {
            Err(serde::de::Error::custom(format!(
                "unsupported jsonrpc version {raw:?}; expected \"2.0\""
            )))
        }
    }
}

impl JsonSchema for JsonRpcVersion {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("JsonRpcVersion")
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed(concat!(module_path!(), "::JsonRpcVersion"))
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "const": "2.0"
        })
    }
}

/// The id of a request: an integer or a string.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(untagged)]
pub enum RequestId {
    /// An integer id.
    Number(i64),
    /// A string id.
    String(String),
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RequestId::Number(number) => write!(f, "{number}"),
            RequestId::String(text) => f.write_str(text),
        }
    }
}

impl From<i64> for RequestId {
    fn from(value: i64) -> Self {
        RequestId::Number(value)
    }
}

impl From<String> for RequestId {
    fn from(value: String) -> Self {
        RequestId::String(value)
    }
}

impl From<&str> for RequestId {
    fn from(value: &str) -> Self {
        RequestId::String(value.to_owned())
    }
}

// ---------------------------------------------------------------------------
// Request, notification
// ---------------------------------------------------------------------------

/// A request: a call that gets exactly one response with the same `id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Request {
    /// Always `"2.0"`.
    pub jsonrpc: JsonRpcVersion,
    /// Chosen by the sender, unique among its requests still waiting.
    pub id: RequestId,
    /// The method name.
    pub method: String,
    /// The params: an object; may be left out when the method takes none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    /// API 1.4, extension → host calls only: the `id` of the `hook/run`
    /// request this call is made on behalf of, when it is made while that
    /// hook's handler runs. Meaningful only from a process whose `initialize`
    /// answer set `hookScopedCalls`: Codeg then holds a call to the hook rule
    /// (`crate::api`, "When a method may be called") only while the
    /// `hook/run` it names is unanswered, so a call made elsewhere in the
    /// process meanwhile (an event handler, a command) is not. A member of
    /// the envelope rather than of `params`, so no method's params change.
    #[serde(default, rename = "hookRun", skip_serializing_if = "Option::is_none")]
    pub hook_run: Option<RequestId>,
}

impl Request {
    /// A request with `params` serialized.
    ///
    /// # Errors
    ///
    /// serde's error when `params` cannot be serialized.
    pub fn new(
        id: impl Into<RequestId>,
        method: impl Into<String>,
        params: impl Serialize,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self {
            jsonrpc: JsonRpcVersion,
            id: id.into(),
            method: method.into(),
            params: Some(serde_json::to_value(params)?),
            hook_run: None,
        })
    }

    /// The params read as `T` (absent or `null` read as `{}`).
    ///
    /// # Errors
    ///
    /// `invalid_params`, as [`crate::api::parse_params`].
    pub fn params_as<T: DeserializeOwned>(&self) -> ExtResult<T> {
        crate::api::parse_params(&self.method, self.params.clone())
    }
}

/// A notification: a call without an `id`, which gets no response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Notification {
    /// Always `"2.0"`.
    pub jsonrpc: JsonRpcVersion,
    /// The method name.
    pub method: String,
    /// The params: an object; may be left out when the method takes none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl Notification {
    /// A notification with `params` serialized.
    ///
    /// # Errors
    ///
    /// serde's error when `params` cannot be serialized.
    pub fn new(
        method: impl Into<String>,
        params: impl Serialize,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self {
            jsonrpc: JsonRpcVersion,
            method: method.into(),
            params: Some(serde_json::to_value(params)?),
        })
    }

    /// A notification without params.
    pub fn bare(method: impl Into<String>) -> Self {
        Self {
            jsonrpc: JsonRpcVersion,
            method: method.into(),
            params: None,
        }
    }

    /// The params read as `T` (absent or `null` read as `{}`).
    ///
    /// # Errors
    ///
    /// `invalid_params`, as [`crate::api::parse_params`].
    pub fn params_as<T: DeserializeOwned>(&self) -> ExtResult<T> {
        crate::api::parse_params(&self.method, self.params.clone())
    }
}

/// Params of `$/cancelRequest`: the sender gives up on one of its own
/// requests. The receiver stops working on it if it can and still answers it
/// (usually with an error); a late answer is ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CancelParams {
    /// The `id` of the request to cancel.
    pub id: RequestId,
}

// ---------------------------------------------------------------------------
// Response
// ---------------------------------------------------------------------------

/// The answer to a request: its `result`, or an `error`.
///
/// On the wire exactly one of `result` and `error` is present; `result` may
/// be `null`. `id` is `null` only when the request's id could not be read.
#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    /// The request's id; `None` when it could not be read.
    pub id: Option<RequestId>,
    /// The result, or the error.
    pub outcome: Result<Value, ExtError>,
}

impl Response {
    /// A successful response with `result` serialized.
    ///
    /// # Errors
    ///
    /// serde's error when `result` cannot be serialized.
    pub fn success(id: RequestId, result: impl Serialize) -> Result<Self, serde_json::Error> {
        Ok(Self {
            id: Some(id),
            outcome: Ok(serde_json::to_value(result)?),
        })
    }

    /// A failed response.
    pub fn failure(id: Option<RequestId>, error: ExtError) -> Self {
        Self {
            id,
            outcome: Err(error),
        }
    }

    /// The result read as `T`; the error as sent otherwise.
    ///
    /// # Errors
    ///
    /// The response's own error, or `internal_error` when the result does
    /// not match `T`.
    pub fn result_as<T: DeserializeOwned>(&self) -> ExtResult<T> {
        match &self.outcome {
            Ok(value) => serde_json::from_value(value.clone())
                .map_err(|error| ExtError::internal(format!("unexpected result shape: {error}"))),
            Err(error) => Err(error.clone()),
        }
    }

    fn to_map(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert(
            "jsonrpc".to_owned(),
            Value::String(JSONRPC_VERSION.to_owned()),
        );
        map.insert(
            "id".to_owned(),
            match &self.id {
                Some(RequestId::Number(number)) => Value::from(*number),
                Some(RequestId::String(text)) => Value::String(text.clone()),
                None => Value::Null,
            },
        );
        match &self.outcome {
            Ok(result) => {
                map.insert("result".to_owned(), result.clone());
            }
            Err(error) => {
                // An `ExtError` always serializes; fall back to a bare object
                // rather than dropping the member.
                let error = serde_json::to_value(error).unwrap_or_else(|_| {
                    Value::Object(Map::from_iter([
                        ("code".to_owned(), Value::from(error.code.code())),
                        ("message".to_owned(), Value::String(error.message.clone())),
                    ]))
                });
                map.insert("error".to_owned(), error);
            }
        }
        map
    }

    fn from_map(mut map: Map<String, Value>) -> ExtResult<Self> {
        check_version(&map)?;
        let id = match map.remove("id") {
            None | Some(Value::Null) => None,
            Some(value) => Some(read_id(value)?),
        };
        let result = map.remove("result");
        let error = map.remove("error");
        let outcome = match (result, error) {
            (Some(result), None) => Ok(result),
            (None, Some(error)) => Err(serde_json::from_value::<ExtError>(error)
                .map_err(|e| ExtError::invalid_request(format!("malformed error object: {e}")))?),
            (Some(_), Some(_)) => {
                return Err(ExtError::invalid_request(
                    "a response has both `result` and `error`",
                ))
            }
            (None, None) => {
                return Err(ExtError::invalid_request(
                    "a response needs `result` or `error`",
                ))
            }
        };
        if id.is_none() && outcome.is_ok() {
            return Err(ExtError::invalid_request(
                "a successful response needs the request's `id`",
            ));
        }
        Ok(Self { id, outcome })
    }
}

impl Serialize for Response {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_map().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Response {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let map = Map::<String, Value>::deserialize(deserializer)?;
        Response::from_map(map).map_err(|error| serde::de::Error::custom(error.message))
    }
}

impl JsonSchema for Response {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("Response")
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed(concat!(module_path!(), "::Response"))
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let id = generator.subschema_for::<RequestId>();
        let error = generator.subschema_for::<ExtError>();
        json_schema!({
            "description": "The answer to a request: exactly one of `result` (any JSON value, `null` included) and `error`. `id` is `null` only when the request's id could not be read.",
            "oneOf": [
                {
                    "type": "object",
                    "properties": {
                        "jsonrpc": { "type": "string", "const": "2.0" },
                        "id": id,
                        "result": true
                    },
                    "required": ["jsonrpc", "id", "result"]
                },
                {
                    "type": "object",
                    "properties": {
                        "jsonrpc": { "type": "string", "const": "2.0" },
                        "id": { "anyOf": [id, { "type": "null" }] },
                        "error": error
                    },
                    "required": ["jsonrpc", "id", "error"]
                }
            ]
        })
    }
}

// ---------------------------------------------------------------------------
// Any message
// ---------------------------------------------------------------------------

/// Any protocol message.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    /// A request.
    Request(Request),
    /// A notification.
    Notification(Notification),
    /// A response.
    Response(Response),
}

impl Message {
    /// Classifies and reads a JSON value: a `method` with an `id` is a
    /// request, a `method` without one a notification, anything with
    /// `result` or `error` a response.
    ///
    /// # Errors
    ///
    /// `invalid_request` for anything that is not one of the three, or whose
    /// members have the wrong types.
    pub fn from_value(value: Value) -> ExtResult<Message> {
        let Value::Object(map) = value else {
            return Err(ExtError::invalid_request("a message must be a JSON object"));
        };
        if map.contains_key("method") {
            check_version(&map)?;
            let has_id = map.get("id").is_some_and(|id| !id.is_null());
            if has_id {
                serde_json::from_value::<Request>(Value::Object(map))
                    .map(Message::Request)
                    .map_err(|error| {
                        ExtError::invalid_request(format!("malformed request: {error}"))
                    })
            } else if map.contains_key("id") {
                Err(ExtError::invalid_request(
                    "a request's `id` must not be null",
                ))
            } else {
                serde_json::from_value::<Notification>(Value::Object(map))
                    .map(Message::Notification)
                    .map_err(|error| {
                        ExtError::invalid_request(format!("malformed notification: {error}"))
                    })
            }
        } else if map.contains_key("result") || map.contains_key("error") {
            Response::from_map(map).map(Message::Response)
        } else {
            Err(ExtError::invalid_request(
                "a message needs `method`, `result` or `error`",
            ))
        }
    }

    /// The message as a JSON value.
    pub fn to_value(&self) -> Value {
        let value = match self {
            Message::Request(request) => serde_json::to_value(request),
            Message::Notification(notification) => serde_json::to_value(notification),
            Message::Response(response) => Ok(Value::Object(response.to_map())),
        };
        // Requests and notifications are plain data with string keys, so
        // serializing them cannot fail.
        value.unwrap_or(Value::Null)
    }

    /// The method name, for a request or a notification.
    pub fn method(&self) -> Option<&str> {
        match self {
            Message::Request(request) => Some(&request.method),
            Message::Notification(notification) => Some(&notification.method),
            Message::Response(_) => None,
        }
    }
}

impl From<Request> for Message {
    fn from(request: Request) -> Self {
        Message::Request(request)
    }
}

impl From<Notification> for Message {
    fn from(notification: Notification) -> Self {
        Message::Notification(notification)
    }
}

impl From<Response> for Message {
    fn from(response: Response) -> Self {
        Message::Response(response)
    }
}

impl Serialize for Message {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Message::Request(request) => request.serialize(serializer),
            Message::Notification(notification) => notification.serialize(serializer),
            Message::Response(response) => response.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for Message {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Message::from_value(value).map_err(|error| serde::de::Error::custom(error.message))
    }
}

impl JsonSchema for Message {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("Message")
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed(concat!(module_path!(), "::Message"))
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let request = generator.subschema_for::<Request>();
        let notification = generator.subschema_for::<Notification>();
        let response = generator.subschema_for::<Response>();
        json_schema!({
            "description": "One line of the protocol: a request, a notification or a response.",
            "anyOf": [request, notification, response]
        })
    }
}

fn check_version(map: &Map<String, Value>) -> ExtResult<()> {
    match map.get("jsonrpc") {
        Some(Value::String(version)) if version == JSONRPC_VERSION => Ok(()),
        _ => Err(ExtError::invalid_request("`jsonrpc` must be \"2.0\"")),
    }
}

fn read_id(value: Value) -> ExtResult<RequestId> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .map(RequestId::Number)
            .ok_or_else(|| ExtError::invalid_request("a numeric `id` must be an integer")),
        Value::String(text) => Ok(RequestId::String(text)),
        _ => Err(ExtError::invalid_request(
            "`id` must be an integer or a string",
        )),
    }
}

// ---------------------------------------------------------------------------
// Framing
// ---------------------------------------------------------------------------

/// A line that cannot be sent or read as a protocol message.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum FrameError {
    /// The message is larger than the limit.
    #[error("a protocol message of {size} bytes exceeds the {limit}-byte limit")]
    TooLarge {
        /// The message's size (for an incoming line: the bytes seen before
        /// giving up on it).
        size: usize,
        /// The limit.
        limit: usize,
    },
    /// The line is not JSON.
    #[error("a protocol line is not valid JSON: {0}")]
    Parse(String),
    /// The line is JSON but not a valid message.
    #[error(transparent)]
    Invalid(#[from] ExtError),
    /// The message could not be serialized.
    #[error("a protocol message could not be serialized: {0}")]
    Serialize(String),
}

impl From<FrameError> for ExtError {
    fn from(error: FrameError) -> Self {
        match error {
            FrameError::TooLarge { .. } => ExtError::invalid_request(error.to_string()),
            FrameError::Parse(message) => ExtError::parse_error(message),
            FrameError::Invalid(error) => error,
            FrameError::Serialize(message) => ExtError::internal(message),
        }
    }
}

/// Encodes one message as a line: its JSON text and `\n`.
///
/// # Errors
///
/// [`FrameError::TooLarge`] when the JSON text is over [`MAX_MESSAGE_BYTES`];
/// [`FrameError::Serialize`] when it cannot be serialized.
pub fn encode_line(message: &Message) -> Result<Vec<u8>, FrameError> {
    encode_line_with_limit(message, MAX_MESSAGE_BYTES)
}

/// [`encode_line`] with another size limit (for tests).
///
/// # Errors
///
/// As [`encode_line`].
pub fn encode_line_with_limit(message: &Message, limit: usize) -> Result<Vec<u8>, FrameError> {
    let mut bytes =
        serde_json::to_vec(message).map_err(|error| FrameError::Serialize(error.to_string()))?;
    if bytes.len() > limit {
        return Err(FrameError::TooLarge {
            size: bytes.len(),
            limit,
        });
    }
    bytes.push(b'\n');
    Ok(bytes)
}

/// Decodes one line (with or without its `\n` / `\r\n`) into a message.
///
/// # Errors
///
/// [`FrameError::TooLarge`], [`FrameError::Parse`] (not JSON, or not UTF-8),
/// [`FrameError::Invalid`] (JSON, but not a message).
pub fn decode_line(line: &[u8]) -> Result<Message, FrameError> {
    let line = trim_line_end(line);
    if line.len() > MAX_MESSAGE_BYTES {
        return Err(FrameError::TooLarge {
            size: line.len(),
            limit: MAX_MESSAGE_BYTES,
        });
    }
    let value: Value =
        serde_json::from_slice(line).map_err(|error| FrameError::Parse(error.to_string()))?;
    Ok(Message::from_value(value)?)
}

fn trim_line_end(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// Splits a byte stream into protocol lines, enforcing the size limit while
/// reading: a line over the limit is reported once as
/// [`FrameError::TooLarge`] and skipped up to its line break, without being
/// buffered whole. Blank lines are skipped.
#[derive(Debug)]
pub struct LineDecoder {
    buffer: Vec<u8>,
    limit: usize,
    /// Bytes of an oversized line seen so far, while skipping it.
    skipping: Option<usize>,
}

impl Default for LineDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl LineDecoder {
    /// A decoder with the protocol's limit, [`MAX_MESSAGE_BYTES`].
    pub fn new() -> Self {
        Self::with_limit(MAX_MESSAGE_BYTES)
    }

    /// A decoder with another limit (for tests).
    pub fn with_limit(limit: usize) -> Self {
        Self {
            buffer: Vec::new(),
            limit,
            skipping: None,
        }
    }

    /// Feeds bytes; returns every line completed by them, in order, without
    /// the line break (a trailing `\r` removed), or the error for an
    /// oversized one.
    pub fn push(&mut self, mut chunk: &[u8]) -> Vec<Result<Vec<u8>, FrameError>> {
        let mut out = Vec::new();
        while !chunk.is_empty() {
            let newline = chunk.iter().position(|&byte| byte == b'\n');
            let (part, rest, complete) = match newline {
                Some(at) => (&chunk[..at], &chunk[at + 1..], true),
                None => (chunk, &chunk[chunk.len()..], false),
            };
            chunk = rest;

            if let Some(seen) = self.skipping.as_mut() {
                *seen += part.len();
                if complete {
                    self.skipping = None;
                }
                continue;
            }

            if self.buffer.len() + part.len() > self.limit + 1 {
                // Over the limit even allowing for a trailing `\r`: report
                // once, drop what is buffered, skip to the line break.
                let seen = self.buffer.len() + part.len();
                self.buffer.clear();
                out.push(Err(FrameError::TooLarge {
                    size: seen,
                    limit: self.limit,
                }));
                if !complete {
                    self.skipping = Some(seen);
                }
                continue;
            }

            self.buffer.extend_from_slice(part);
            if complete {
                let line = std::mem::take(&mut self.buffer);
                if let Some(result) = self.finish_line(line) {
                    out.push(result);
                }
            }
        }
        out
    }

    /// Ends the stream: the last line when it had no line break.
    pub fn finish(mut self) -> Option<Result<Vec<u8>, FrameError>> {
        if self.skipping.is_some() {
            return None;
        }
        let line = std::mem::take(&mut self.buffer);
        self.finish_line(line)
    }

    fn finish_line(&self, mut line: Vec<u8>) -> Option<Result<Vec<u8>, FrameError>> {
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            return None;
        }
        if line.len() > self.limit {
            return Some(Err(FrameError::TooLarge {
                size: line.len(),
                limit: self.limit,
            }));
        }
        Some(Ok(line))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decode(text: &str) -> Message {
        decode_line(text.as_bytes()).unwrap_or_else(|error| panic!("{text}: {error}"))
    }

    #[test]
    fn protocol_messages_round_trip_through_lines() {
        let messages = [
            Message::Request(
                Request::new(1_i64, "initialize", json!({ "locale": "en" })).expect("request"),
            ),
            Message::Request(Request::new("abc", "hook/run", json!({})).expect("request")),
            Message::Notification(Notification::bare("initialized")),
            Message::Notification(
                Notification::new("log", json!({ "level": "info", "message": "hi" }))
                    .expect("notification"),
            ),
            Message::Response(
                Response::success(RequestId::Number(1), json!({ "handlers": {} }))
                    .expect("response"),
            ),
            Message::Response(
                Response::success(RequestId::Number(2), Value::Null).expect("response"),
            ),
            Message::Response(Response::failure(
                Some(RequestId::Number(3)),
                ExtError::timeout("slow"),
            )),
            Message::Response(Response::failure(None, ExtError::parse_error("bad json"))),
        ];
        for message in messages {
            let line = encode_line(&message).expect("encode");
            assert_eq!(line.last(), Some(&b'\n'));
            assert_eq!(line.iter().filter(|&&b| b == b'\n').count(), 1);
            let back = decode_line(&line).expect("decode");
            assert_eq!(back, message);
        }
    }

    #[test]
    fn protocol_message_classification() {
        assert!(matches!(
            decode(r#"{"jsonrpc":"2.0","id":7,"method":"conversations/list","params":{}}"#),
            Message::Request(Request {
                id: RequestId::Number(7),
                ..
            })
        ));
        assert!(matches!(
            decode(r#"{"jsonrpc":"2.0","method":"exit"}"#),
            Message::Notification(Notification { params: None, .. })
        ));
        let response = decode(r#"{"jsonrpc":"2.0","id":"x","result":null}"#);
        assert_eq!(
            response,
            Message::Response(Response {
                id: Some(RequestId::String("x".to_owned())),
                outcome: Ok(Value::Null),
            })
        );
        match decode(
            r#"{"jsonrpc":"2.0","id":4,"error":{"code":-32007,"message":"in a hook","data":{"x":1}}}"#,
        ) {
            Message::Response(Response {
                outcome: Err(error),
                ..
            }) => {
                assert!(error.is(crate::error::ExtErrorCode::InvalidState));
                assert_eq!(error.data, Some(json!({ "x": 1 })));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn protocol_request_hook_run_member() {
        let tagged = decode(
            r#"{"jsonrpc":"2.0","id":"c1","method":"conversations/list","params":{},"hookRun":7}"#,
        );
        let Message::Request(request) = &tagged else {
            panic!("unexpected {tagged:?}");
        };
        assert_eq!(request.hook_run, Some(RequestId::Number(7)));
        // Kept on the way out, and the params are untouched.
        assert_eq!(request.params, Some(json!({})));
        assert_eq!(tagged.to_value()["hookRun"], json!(7));

        let plain = decode(r#"{"jsonrpc":"2.0","id":1,"method":"conversations/list"}"#);
        let Message::Request(request) = &plain else {
            panic!("unexpected {plain:?}");
        };
        assert_eq!(request.hook_run, None);
        // Left out when absent, so requests the host sends are unchanged.
        assert!(plain.to_value().get("hookRun").is_none());

        let malformed =
            decode_line(br#"{"jsonrpc":"2.0","id":1,"method":"conversations/list","hookRun":{}}"#)
                .expect_err("a hookRun that is no request id");
        assert!(matches!(malformed, FrameError::Invalid(_)), "{malformed:?}");
    }

    #[test]
    fn protocol_rejects_malformed_messages() {
        let cases = [
            (r#"[1,2]"#, crate::error::ExtErrorCode::InvalidRequest),
            (
                r#"{"jsonrpc":"1.0","method":"x"}"#,
                crate::error::ExtErrorCode::InvalidRequest,
            ),
            (
                r#"{"method":"x"}"#,
                crate::error::ExtErrorCode::InvalidRequest,
            ),
            (
                r#"{"jsonrpc":"2.0","id":null,"method":"x"}"#,
                crate::error::ExtErrorCode::InvalidRequest,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1.5,"result":1}"#,
                crate::error::ExtErrorCode::InvalidRequest,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"result":1,"error":{"code":1,"message":"x"}}"#,
                crate::error::ExtErrorCode::InvalidRequest,
            ),
            (
                r#"{"jsonrpc":"2.0","id":null,"result":1}"#,
                crate::error::ExtErrorCode::InvalidRequest,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1}"#,
                crate::error::ExtErrorCode::InvalidRequest,
            ),
            (r#"{not json"#, crate::error::ExtErrorCode::ParseError),
        ];
        for (line, code) in cases {
            let error: ExtError = decode_line(line.as_bytes()).expect_err(line).into();
            assert_eq!(error.code, code, "{line}");
        }
    }

    #[test]
    fn protocol_frame_size_limit_is_enforced_both_ways() {
        let big = "x".repeat(64);
        let message = Message::Notification(
            Notification::new("log", json!({ "message": big })).expect("notification"),
        );
        let error = encode_line_with_limit(&message, 32).expect_err("too large");
        assert!(matches!(error, FrameError::TooLarge { limit: 32, .. }));
        assert!(encode_line_with_limit(&message, 4096).is_ok());
        assert_eq!(MAX_MESSAGE_BYTES, 4 * 1024 * 1024);

        let oversized = vec![b' '; MAX_MESSAGE_BYTES + 1];
        assert!(matches!(
            decode_line(&oversized),
            Err(FrameError::TooLarge { .. })
        ));
    }

    #[test]
    fn protocol_line_decoder_splits_skips_and_limits() {
        let mut decoder = LineDecoder::with_limit(16);
        let mut lines = decoder.push(b"{\"a\":1}\r\n\n{\"b\"");
        lines.extend(decoder.push(b":2}\n"));
        let ok: Vec<Vec<u8>> = lines.into_iter().map(|line| line.expect("line")).collect();
        assert_eq!(ok, vec![b"{\"a\":1}".to_vec(), b"{\"b\":2}".to_vec()]);

        // An oversized line is reported once, across chunks, then skipped.
        let mut out = decoder.push(b"0123456789");
        assert!(out.is_empty());
        out.extend(decoder.push(b"0123456789"));
        out.extend(decoder.push(b"0123456789\n{\"c\":3}\n"));
        assert_eq!(out.len(), 2);
        assert!(matches!(
            out[0],
            Err(FrameError::TooLarge { limit: 16, .. })
        ));
        assert_eq!(out[1].as_ref().expect("line"), b"{\"c\":3}");

        // A last line without a line break comes out at the end.
        let mut decoder = LineDecoder::new();
        assert!(decoder.push(b"{\"d\":4}").is_empty());
        assert_eq!(
            decoder.finish().expect("last line").expect("line"),
            b"{\"d\":4}".to_vec()
        );
        assert!(LineDecoder::new().finish().is_none());
    }

    #[test]
    fn protocol_typed_params_and_results() {
        let request =
            Request::new(9_i64, "conversations/get", json!({ "id": "5" })).expect("request");
        let params: crate::api::conversations::GetConversationParams =
            request.params_as().expect("params");
        assert_eq!(params.id, "5");

        let response =
            Response::success(RequestId::Number(9), json!({ "deleted": true })).expect("response");
        let result: crate::api::DeleteResult = response.result_as().expect("result");
        assert!(result.deleted);
        let failed = Response::failure(Some(RequestId::Number(9)), ExtError::not_found("gone"));
        assert!(failed
            .result_as::<crate::api::DeleteResult>()
            .expect_err("error")
            .is(crate::error::ExtErrorCode::NotFound));

        let cancel = CancelParams {
            id: RequestId::Number(9),
        };
        assert_eq!(
            serde_json::to_value(&cancel).expect("serialize"),
            json!({ "id": 9 })
        );
    }
}
