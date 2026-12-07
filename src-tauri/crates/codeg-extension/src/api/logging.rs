//! `log`: a line in the extension's log.
//!
//! The runtime keeps the last 500 lines (256 KB) per extension in memory for
//! the extension list and `codeg-cli extension logs`, and writes each line to
//! Codeg's own log under the target `codeg_lib::extensions::ext` with the
//! extension's id as a field. Lines on the process's stderr are logged the
//! same way at level `info`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Longest log message kept, in bytes; longer ones are cut.
pub const MAX_LOG_MESSAGE_BYTES: usize = 16 * 1024;

/// Params of the `log` notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LogParams {
    /// How severe.
    pub level: LogLevel,
    /// The message, cut to 16 KB.
    pub message: String,
    /// Structured detail, logged as JSON next to the message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// The severity of a log line.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub enum LogLevel {
    /// Something failed.
    Error,
    /// Something looks wrong.
    Warn,
    /// Normal operation.
    #[default]
    Info,
    /// Detail for debugging.
    Debug,
    /// Even more detail.
    Trace,
}

impl LogLevel {
    /// The wire name: `error`, `warn`, `info`, `debug` or `trace`.
    pub const fn as_str(self) -> &'static str {
        match self {
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
            LogLevel::Trace => "trace",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn logging_params_wire_form() {
        let params: LogParams = serde_json::from_value(json!({
            "level": "warn",
            "message": "rate limited by Jira",
            "data": { "retryAfter": 30 }
        }))
        .expect("deserialize");
        assert_eq!(params.level, LogLevel::Warn);
        assert_eq!(params.level.as_str(), "warn");
        for level in [
            LogLevel::Error,
            LogLevel::Warn,
            LogLevel::Info,
            LogLevel::Debug,
            LogLevel::Trace,
        ] {
            assert_eq!(
                serde_json::to_value(level).expect("serialize"),
                json!(level.as_str())
            );
        }
        assert!(serde_json::from_value::<LogParams>(json!({
            "level": "fatal",
            "message": "x"
        }))
        .is_err());
    }
}
