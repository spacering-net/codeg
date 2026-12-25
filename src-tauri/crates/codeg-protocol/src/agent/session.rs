//! Session state kept apart from the transcript (DESIGN §2.3 "State"), changed
//! by `session.patch` events.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};

use super::capabilities::SessionCapabilities;
use super::failure::LimitHit;
use super::ids::CredentialBinding;
use super::instance::AgentInstanceId;
use super::moves::MoveReason;
use super::option::ConfigOption;

/// A partial update of session state. An absent field leaves the value as it
/// is. The four clearable fields (`relay`, `retry`, `prompt_suggestion`,
/// `remote_control`) take `null` to clear.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPatch {
    /// The agent's native session id changed (a new session, `/clear`, a
    /// handoff). Lifecycle writes it to `conversation.external_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// A title the agent chose (`own_titles`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The whole option catalog with current values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<ConfigOption>>,
    /// The whole slash-command list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commands: Option<Vec<SlashCommand>>,
    /// The effective capabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<SessionCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_usage: Option<ContextUsage>,
    /// The credential the session runs on: the usage report the composer
    /// shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_binding: Option<CredentialBinding>,
    /// The instance the conversation is now on (after a move, §5C).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<AgentInstanceId>,
    /// A usage-limit relay in progress (§5C); `null` when it's over.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "clearable"
    )]
    pub relay: Option<Option<RelayStatus>>,
    /// The agent is retrying, or parked waiting for a usage reset (Claude
    /// ≥2.1.348, §16.2); `null` when it's over. Shown as progress, never as
    /// an error.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "clearable"
    )]
    pub retry: Option<Option<RetryStatus>>,
    /// The prompt the agent predicts next (gray composer text).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "clearable"
    )]
    pub prompt_suggestion: Option<Option<String>>,
    /// Claude Remote Control on (`Some`) or off (`null`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "clearable"
    )]
    pub remote_control: Option<Option<RemoteControl>>,
    /// The agent's config changed on disk since the session started; a
    /// restart picks it up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_stale: Option<bool>,
}

/// `null` → `Some(None)` (clear); a value → `Some(Some(v))`. Absent fields
/// never reach it (`default` gives `None`).
fn clearable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashCommand {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// What to type after the command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_hint: Option<String>,
}

/// Tokens in the context window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContextUsage {
    pub used: u64,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayStatus {
    pub state: RelayState,
    pub to: AgentInstanceId,
    pub reason: MoveReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayState {
    Moving,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
    /// When the next try happens; for a parked usage limit, the reset time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_at: Option<DateTime<Utc>>,
    /// The agent's transient error text, when it gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Set while parked on a usage limit ("waiting for reset").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<LimitHit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteControl {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_url: Option<String>,
    /// It started with the session on its own (`remoteControlAtStartup`), not
    /// by the user's `/remote-control`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub at_startup: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn absent_null_and_value_are_three_different_patches() {
        let absent: SessionPatch = serde_json::from_value(json!({})).unwrap();
        assert_eq!(absent.prompt_suggestion, None);

        let cleared: SessionPatch =
            serde_json::from_value(json!({ "prompt_suggestion": null })).unwrap();
        assert_eq!(cleared.prompt_suggestion, Some(None));
        assert_eq!(
            serde_json::to_value(&cleared).unwrap(),
            json!({ "prompt_suggestion": null })
        );

        let set: SessionPatch =
            serde_json::from_value(json!({ "prompt_suggestion": "run the tests" })).unwrap();
        assert_eq!(set.prompt_suggestion, Some(Some("run the tests".to_string())));
    }
}
