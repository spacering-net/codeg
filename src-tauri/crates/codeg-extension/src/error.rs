//! The error that crosses the extension boundary.
//!
//! [`ExtError`] is the JSON-RPC 2.0 error object, `{code, message, data?}`: the
//! one shape an extension process, an iframe panel, the CLI and the frontend
//! all see when a host call fails, and the shape the host reads when an
//! extension's handler fails. [`ExtErrorCode`] is the code table: the JSON-RPC
//! standard codes plus Codeg's own `-32001…-32007`. No other place invents
//! codes.
//!
//! Inside the host, each module has its own `thiserror` enum and carries an
//! `ExtError` in one variant:
//!
//! ```ignore
//! #[derive(Debug, thiserror::Error)]
//! pub enum InstallError {
//!     #[error(transparent)]
//!     Ext(#[from] ExtError),
//!     // …
//! }
//! ```

use std::borrow::Cow;
use std::fmt;

use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// `Result` with [`ExtError`] as the error.
pub type ExtResult<T> = Result<T, ExtError>;

/// The key under [`ExtError::data`] that marks a skeleton function nobody has
/// implemented yet; its value is the stream code that owns the function.
pub const NOT_IMPLEMENTED_DATA_KEY: &str = "notImplemented";

/// A JSON-RPC error code: the standard ones, Codeg's own, or one this build
/// does not know.
///
/// On the wire it is the bare integer. Reading never fails: a code outside the
/// table becomes [`ExtErrorCode::Other`] and is to be treated as "the
/// operation failed" (plan §4).
///
/// Build values with the named variants or [`ExtErrorCode::from_code`]; do not
/// put a code that has a named variant into `Other` (the two would compare
/// unequal).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExtErrorCode {
    /// `-32700`: the message is not valid JSON.
    ParseError,
    /// `-32600`: the message is not a valid request.
    InvalidRequest,
    /// `-32601`: no such method (also: the method exists but may not be called
    /// from this surface).
    MethodNotFound,
    /// `-32602`: the parameters do not match the method's schema.
    InvalidParams,
    /// `-32603`: the handler failed for a reason of its own.
    InternalError,
    /// `-32001` `capability_denied`: the extension was not granted the
    /// capability the method needs.
    CapabilityDenied,
    /// `-32002` `not_found`: the thing the call names does not exist.
    NotFound,
    /// `-32003` `conflict`: the call lost to a concurrent change (stale
    /// generation, already answered, already exists).
    Conflict,
    /// `-32004` `unavailable`: the other side cannot serve this now (process
    /// not running, activation revoked, feature switched off, not implemented
    /// yet).
    Unavailable,
    /// `-32005` `timeout`: the call ran out of time.
    Timeout,
    /// `-32006` `rate_limited`: too many calls in flight or queued.
    RateLimited,
    /// `-32007` `invalid_state`: the call is not allowed in the current state,
    /// e.g. a mutating host call made while handling a hook (plan §6.3).
    InvalidState,
    /// A code outside the table. Treat as "the operation failed".
    Other(i64),
}

impl ExtErrorCode {
    /// Every code in the table (everything except [`ExtErrorCode::Other`]).
    pub const KNOWN: &'static [ExtErrorCode] = &[
        ExtErrorCode::ParseError,
        ExtErrorCode::InvalidRequest,
        ExtErrorCode::MethodNotFound,
        ExtErrorCode::InvalidParams,
        ExtErrorCode::InternalError,
        ExtErrorCode::CapabilityDenied,
        ExtErrorCode::NotFound,
        ExtErrorCode::Conflict,
        ExtErrorCode::Unavailable,
        ExtErrorCode::Timeout,
        ExtErrorCode::RateLimited,
        ExtErrorCode::InvalidState,
    ];

    /// The integer on the wire.
    pub const fn code(self) -> i64 {
        match self {
            ExtErrorCode::ParseError => -32700,
            ExtErrorCode::InvalidRequest => -32600,
            ExtErrorCode::MethodNotFound => -32601,
            ExtErrorCode::InvalidParams => -32602,
            ExtErrorCode::InternalError => -32603,
            ExtErrorCode::CapabilityDenied => -32001,
            ExtErrorCode::NotFound => -32002,
            ExtErrorCode::Conflict => -32003,
            ExtErrorCode::Unavailable => -32004,
            ExtErrorCode::Timeout => -32005,
            ExtErrorCode::RateLimited => -32006,
            ExtErrorCode::InvalidState => -32007,
            ExtErrorCode::Other(code) => code,
        }
    }

    /// The code for a wire integer; never fails.
    pub const fn from_code(code: i64) -> Self {
        match code {
            -32700 => ExtErrorCode::ParseError,
            -32600 => ExtErrorCode::InvalidRequest,
            -32601 => ExtErrorCode::MethodNotFound,
            -32602 => ExtErrorCode::InvalidParams,
            -32603 => ExtErrorCode::InternalError,
            -32001 => ExtErrorCode::CapabilityDenied,
            -32002 => ExtErrorCode::NotFound,
            -32003 => ExtErrorCode::Conflict,
            -32004 => ExtErrorCode::Unavailable,
            -32005 => ExtErrorCode::Timeout,
            -32006 => ExtErrorCode::RateLimited,
            -32007 => ExtErrorCode::InvalidState,
            other => ExtErrorCode::Other(other),
        }
    }

    /// The snake_case name used in documentation and logs
    /// (`capability_denied`, `invalid_params`, …); `"error"` for a code
    /// outside the table.
    pub const fn name(self) -> &'static str {
        match self {
            ExtErrorCode::ParseError => "parse_error",
            ExtErrorCode::InvalidRequest => "invalid_request",
            ExtErrorCode::MethodNotFound => "method_not_found",
            ExtErrorCode::InvalidParams => "invalid_params",
            ExtErrorCode::InternalError => "internal_error",
            ExtErrorCode::CapabilityDenied => "capability_denied",
            ExtErrorCode::NotFound => "not_found",
            ExtErrorCode::Conflict => "conflict",
            ExtErrorCode::Unavailable => "unavailable",
            ExtErrorCode::Timeout => "timeout",
            ExtErrorCode::RateLimited => "rate_limited",
            ExtErrorCode::InvalidState => "invalid_state",
            ExtErrorCode::Other(_) => "error",
        }
    }

    /// Whether the code is in the table.
    pub const fn is_known(self) -> bool {
        !matches!(self, ExtErrorCode::Other(_))
    }
}

impl fmt::Display for ExtErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExtErrorCode::Other(code) => write!(f, "error {code}"),
            known => f.write_str(known.name()),
        }
    }
}

impl From<ExtErrorCode> for i64 {
    fn from(code: ExtErrorCode) -> Self {
        code.code()
    }
}

impl From<i64> for ExtErrorCode {
    fn from(code: i64) -> Self {
        ExtErrorCode::from_code(code)
    }
}

impl Serialize for ExtErrorCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_i64(self.code())
    }
}

impl<'de> Deserialize<'de> for ExtErrorCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        i64::deserialize(deserializer).map(ExtErrorCode::from_code)
    }
}

impl JsonSchema for ExtErrorCode {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("ExtErrorCode")
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed(concat!(module_path!(), "::ExtErrorCode"))
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "integer",
            "description": "JSON-RPC error code. Standard: -32700 parse_error, -32600 invalid_request, -32601 method_not_found, -32602 invalid_params, -32603 internal_error. Codeg: -32001 capability_denied, -32002 not_found, -32003 conflict, -32004 unavailable, -32005 timeout, -32006 rate_limited, -32007 invalid_state. Treat any other code as a plain failure."
        })
    }
}

/// A failed call, as it travels between the host and an extension, an iframe
/// panel, the CLI or the frontend: the JSON-RPC 2.0 error object.
///
/// `message` is for people (developers reading logs, a toast); programs branch
/// on `code` and, where a method documents it, on `data`.
///
/// Never put a secret, a credential or a launch token into `message` or
/// `data`: both reach extension code and logs. Local paths are fine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ExtError {
    /// What kind of failure this is.
    pub code: ExtErrorCode,
    /// A short description for people.
    pub message: String,
    /// Structured detail, where the failing method documents one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl ExtError {
    /// An error with the given code and message, without data.
    pub fn new(code: ExtErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// The same error carrying `data`.
    #[must_use]
    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    /// Whether this error has the given code.
    pub fn is(&self, code: ExtErrorCode) -> bool {
        self.code == code
    }

    /// `-32700`: the message is not valid JSON.
    pub fn parse_error(message: impl Into<String>) -> Self {
        Self::new(ExtErrorCode::ParseError, message)
    }

    /// `-32600`: the message is not a valid request.
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(ExtErrorCode::InvalidRequest, message)
    }

    /// `-32601`: no such method, or not callable from this surface.
    pub fn method_not_found(message: impl Into<String>) -> Self {
        Self::new(ExtErrorCode::MethodNotFound, message)
    }

    /// `-32602`: the parameters do not match the method's schema.
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(ExtErrorCode::InvalidParams, message)
    }

    /// `-32603`: the handler failed for a reason of its own.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ExtErrorCode::InternalError, message)
    }

    /// `-32001`: a needed capability was not granted.
    pub fn capability_denied(message: impl Into<String>) -> Self {
        Self::new(ExtErrorCode::CapabilityDenied, message)
    }

    /// `-32002`: the thing the call names does not exist.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ExtErrorCode::NotFound, message)
    }

    /// `-32003`: the call lost to a concurrent change.
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(ExtErrorCode::Conflict, message)
    }

    /// `-32004`: the other side cannot serve this now.
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(ExtErrorCode::Unavailable, message)
    }

    /// `-32005`: the call ran out of time.
    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new(ExtErrorCode::Timeout, message)
    }

    /// `-32006`: too many calls in flight or queued.
    pub fn rate_limited(message: impl Into<String>) -> Self {
        Self::new(ExtErrorCode::RateLimited, message)
    }

    /// `-32007`: not allowed in the current state.
    pub fn invalid_state(message: impl Into<String>) -> Self {
        Self::new(ExtErrorCode::InvalidState, message)
    }

    /// The error a skeleton function returns until its stream implements it:
    /// `unavailable`, with the owning stream's code under
    /// [`NOT_IMPLEMENTED_DATA_KEY`] in `data`.
    ///
    /// ```ignore
    /// // NOT_IMPLEMENTED(I0)
    /// Err(ExtError::not_implemented("I0").into())
    /// ```
    pub fn not_implemented(stream: &'static str) -> Self {
        let mut data = serde_json::Map::new();
        data.insert(
            NOT_IMPLEMENTED_DATA_KEY.to_owned(),
            Value::String(stream.to_owned()),
        );
        Self {
            code: ExtErrorCode::Unavailable,
            message: format!("not implemented yet ({stream})"),
            data: Some(Value::Object(data)),
        }
    }

    /// The stream code of a [`ExtError::not_implemented`] error, if this is
    /// one.
    pub fn not_implemented_stream(&self) -> Option<&str> {
        self.data.as_ref()?.get(NOT_IMPLEMENTED_DATA_KEY)?.as_str()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn error_code_round_trips_every_known_code() {
        for code in ExtErrorCode::KNOWN.iter().copied() {
            assert!(code.is_known());
            assert_eq!(ExtErrorCode::from_code(code.code()), code);
            let wire = serde_json::to_value(code).expect("serialize code");
            assert_eq!(wire, json!(code.code()));
            let back: ExtErrorCode = serde_json::from_value(wire).expect("deserialize code");
            assert_eq!(back, code);
        }
    }

    #[test]
    fn error_code_table_matches_the_plan() {
        assert_eq!(ExtErrorCode::ParseError.code(), -32700);
        assert_eq!(ExtErrorCode::InvalidRequest.code(), -32600);
        assert_eq!(ExtErrorCode::MethodNotFound.code(), -32601);
        assert_eq!(ExtErrorCode::InvalidParams.code(), -32602);
        assert_eq!(ExtErrorCode::InternalError.code(), -32603);
        assert_eq!(ExtErrorCode::CapabilityDenied.code(), -32001);
        assert_eq!(ExtErrorCode::NotFound.code(), -32002);
        assert_eq!(ExtErrorCode::Conflict.code(), -32003);
        assert_eq!(ExtErrorCode::Unavailable.code(), -32004);
        assert_eq!(ExtErrorCode::Timeout.code(), -32005);
        assert_eq!(ExtErrorCode::RateLimited.code(), -32006);
        assert_eq!(ExtErrorCode::InvalidState.code(), -32007);
        assert_eq!(ExtErrorCode::CapabilityDenied.name(), "capability_denied");
        assert_eq!(ExtErrorCode::InvalidState.name(), "invalid_state");
    }

    #[test]
    fn error_code_unknown_is_kept_and_never_fails_to_parse() {
        let code: ExtErrorCode = serde_json::from_value(json!(-32099)).expect("deserialize code");
        assert_eq!(code, ExtErrorCode::Other(-32099));
        assert!(!code.is_known());
        assert_eq!(code.code(), -32099);
        assert_eq!(code.name(), "error");
        assert_eq!(code.to_string(), "error -32099");
        assert_eq!(
            serde_json::to_value(code).expect("serialize code"),
            json!(-32099)
        );
    }

    #[test]
    fn error_serializes_as_the_json_rpc_error_object() {
        let plain = ExtError::capability_denied("needs conversations:write");
        assert_eq!(
            serde_json::to_value(&plain).expect("serialize error"),
            json!({ "code": -32001, "message": "needs conversations:write" })
        );

        let with_data = ExtError::conflict("stale").with_data(json!({ "generation": 4 }));
        let wire = serde_json::to_value(&with_data).expect("serialize error");
        assert_eq!(
            wire,
            json!({ "code": -32003, "message": "stale", "data": { "generation": 4 } })
        );
        let back: ExtError = serde_json::from_value(wire).expect("deserialize error");
        assert_eq!(back, with_data);
    }

    #[test]
    fn error_reads_an_object_from_an_extension_with_extra_fields_and_unknown_code() {
        let back: ExtError = serde_json::from_value(json!({
            "code": 7,
            "message": "boom",
            "stack": "ignored"
        }))
        .expect("deserialize error");
        assert_eq!(back.code, ExtErrorCode::Other(7));
        assert_eq!(back.message, "boom");
        assert_eq!(back.data, None);
    }

    #[test]
    fn error_constructors_use_their_codes() {
        let cases = [
            (ExtError::parse_error("m"), ExtErrorCode::ParseError),
            (ExtError::invalid_request("m"), ExtErrorCode::InvalidRequest),
            (
                ExtError::method_not_found("m"),
                ExtErrorCode::MethodNotFound,
            ),
            (ExtError::invalid_params("m"), ExtErrorCode::InvalidParams),
            (ExtError::internal("m"), ExtErrorCode::InternalError),
            (
                ExtError::capability_denied("m"),
                ExtErrorCode::CapabilityDenied,
            ),
            (ExtError::not_found("m"), ExtErrorCode::NotFound),
            (ExtError::conflict("m"), ExtErrorCode::Conflict),
            (ExtError::unavailable("m"), ExtErrorCode::Unavailable),
            (ExtError::timeout("m"), ExtErrorCode::Timeout),
            (ExtError::rate_limited("m"), ExtErrorCode::RateLimited),
            (ExtError::invalid_state("m"), ExtErrorCode::InvalidState),
        ];
        for (error, code) in cases {
            assert!(error.is(code), "{error} should be {code}");
            assert_eq!(error.message, "m");
            assert_eq!(error.data, None);
        }
    }

    #[test]
    fn error_not_implemented_names_its_stream() {
        let error = ExtError::not_implemented("I0");
        assert_eq!(error.code, ExtErrorCode::Unavailable);
        assert_eq!(error.not_implemented_stream(), Some("I0"));
        assert!(error.message.contains("I0"));
        assert_eq!(ExtError::unavailable("x").not_implemented_stream(), None);
    }

    #[test]
    fn error_displays_code_name_and_message() {
        assert_eq!(
            ExtError::invalid_state("in a hook").to_string(),
            "invalid_state: in a hook"
        );
        assert_eq!(
            ExtError::new(ExtErrorCode::Other(5), "odd").to_string(),
            "error 5: odd"
        );
    }

    #[test]
    fn error_is_a_std_error_usable_behind_transparent() {
        #[derive(Debug, thiserror::Error)]
        enum ModuleError {
            #[error(transparent)]
            Ext(#[from] ExtError),
        }

        fn fails() -> Result<(), ModuleError> {
            Err(ExtError::not_implemented("K0a-3").into())
        }

        let error = fails().expect_err("must fail");
        let ModuleError::Ext(inner) = &error;
        assert_eq!(inner.not_implemented_stream(), Some("K0a-3"));
        assert_eq!(error.to_string(), inner.to_string());
    }

    #[test]
    fn error_schema_is_an_object_with_an_integer_code() {
        let schema = schemars::schema_for!(ExtError);
        let value = schema.as_value();
        assert_eq!(value.pointer("/type"), Some(&json!("object")));
        assert_eq!(
            value.pointer("/properties/code/type"),
            Some(&json!("integer"))
        );
        assert_eq!(
            value.pointer("/properties/message/type"),
            Some(&json!("string"))
        );
    }
}
