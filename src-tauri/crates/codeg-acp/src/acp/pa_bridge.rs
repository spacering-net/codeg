//! What the ACP layer asks of the personal agent running in this process:
//! the answers to its tools, and the owner's acts it must hear of (a prompt
//! sent on a connection, a cancel, the input an ask is for). The personal
//! agent sits above the ACP layer, so it implements [`PersonalAgentBridge`]
//! and installs it at startup (`personal_agent::bridge::install_hooks`); split
//! out for the crate layering.
//!
//! With no bridge installed every call answers as it does in a process that
//! runs no assistants (where `personal_agent::host::host()` is `None`): a
//! tool call is refused as not running, the notes are dropped, a cancel stops
//! no dispatch.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;

/// The answer to one tool call: `text` for hosts that show only text,
/// `data` for those that read the structure.
#[derive(Debug, Clone, Serialize)]
pub struct ToolOutcome {
    pub ok: bool,
    pub text: String,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub data: Value,
}

impl ToolOutcome {
    pub fn ok(text: impl Into<String>, data: Value) -> Self {
        Self {
            ok: true,
            text: text.into(),
            data,
        }
    }

    pub fn refused(text: impl Into<String>) -> Self {
        Self {
            ok: false,
            text: text.into(),
            data: Value::Null,
        }
    }

    /// Refused, with what the structure says of it.
    pub fn refused_with(text: impl Into<String>, data: Value) -> Self {
        Self {
            ok: false,
            text: text.into(),
            data,
        }
    }
}

/// What a personal-agent tool call answers in a process that runs no
/// assistants.
pub const NOT_RUNNING: &str = "the personal agent is not running in this codeg process";

/// The personal agent of this process, as the ACP layer reaches it.
#[async_trait]
pub trait PersonalAgentBridge: Send + Sync {
    /// Answer one personal-agent tool call from `parent_connection_id`
    /// (`personal_agent::tools::call`).
    async fn call_tool(
        &self,
        parent_connection_id: &str,
        tool: &str,
        args: Value,
    ) -> ToolOutcome;

    /// The owner sent a prompt from a codeg window on this connection or
    /// conversation (`personal_agent::note_owner_prompt`).
    fn note_owner_prompt(&self, connection_id: &str, conversation_id: Option<i32>);

    /// The brain on `connection_id` is about to ask the owner something, for
    /// this input (`personal_agent::note_ask_for`).
    async fn note_ask_for(&self, connection_id: &str, for_input: Option<String>);

    /// The owner canceled the turn on `connection_id` from its session; `true`
    /// when that stopped a dispatch (`personal_agent::stop::note_owner_cancel`).
    async fn note_owner_cancel(&self, connection_id: &str) -> Result<bool, String>;
}

static BRIDGE: OnceLock<Arc<dyn PersonalAgentBridge>> = OnceLock::new();

/// Install the personal agent's side, once per process (both entry points,
/// at startup). A second install is ignored.
pub fn install(bridge: Arc<dyn PersonalAgentBridge>) {
    let _ = BRIDGE.set(bridge);
}

fn installed() -> Option<&'static Arc<dyn PersonalAgentBridge>> {
    BRIDGE.get()
}

/// Answer one personal-agent tool call from `parent_connection_id`.
pub async fn call_tool(parent_connection_id: &str, tool: &str, args: Value) -> ToolOutcome {
    call_tool_on(installed(), parent_connection_id, tool, args).await
}

/// The owner sent a prompt from a codeg window (desktop or web) on this
/// connection or conversation: a dispatch of the personal agent's is handed
/// over. Called from the UI's send entry points only.
pub fn note_owner_prompt(connection_id: &str, conversation_id: Option<i32>) {
    note_owner_prompt_on(installed(), connection_id, conversation_id);
}

/// The brain on `connection_id` is about to ask the owner something and
/// named the input it asks for. Nothing for a connection that is no
/// assistant's.
pub async fn note_ask_for(connection_id: &str, for_input: Option<String>) {
    note_ask_for_on(installed(), connection_id, for_input).await;
}

/// The owner canceled the turn on `connection_id` from its session: a
/// session or chat dispatch running there is stopped as the owner's.
/// `Ok(true)` when one was.
pub async fn note_owner_cancel(connection_id: &str) -> Result<bool, String> {
    note_owner_cancel_on(installed(), connection_id).await
}

async fn call_tool_on(
    bridge: Option<&Arc<dyn PersonalAgentBridge>>,
    parent_connection_id: &str,
    tool: &str,
    args: Value,
) -> ToolOutcome {
    match bridge {
        Some(b) => b.call_tool(parent_connection_id, tool, args).await,
        None => ToolOutcome::refused(NOT_RUNNING),
    }
}

fn note_owner_prompt_on(
    bridge: Option<&Arc<dyn PersonalAgentBridge>>,
    connection_id: &str,
    conversation_id: Option<i32>,
) {
    if let Some(b) = bridge {
        b.note_owner_prompt(connection_id, conversation_id);
    }
}

async fn note_ask_for_on(
    bridge: Option<&Arc<dyn PersonalAgentBridge>>,
    connection_id: &str,
    for_input: Option<String>,
) {
    if let Some(b) = bridge {
        b.note_ask_for(connection_id, for_input).await;
    }
}

async fn note_owner_cancel_on(
    bridge: Option<&Arc<dyn PersonalAgentBridge>>,
    connection_id: &str,
) -> Result<bool, String> {
    match bridge {
        Some(b) => b.note_owner_cancel(connection_id).await,
        None => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// With no personal agent installed, each call answers as a process
    /// that runs no assistants does: a tool call is refused as not running,
    /// the notes go nowhere, a cancel stops nothing.
    #[tokio::test]
    async fn with_no_bridge_each_call_answers_as_with_no_assistants() {
        let out = call_tool_on(None, "conn-1", "dispatch", serde_json::json!({})).await;
        assert!(!out.ok);
        assert_eq!(out.text, NOT_RUNNING);
        assert!(out.data.is_null());
        note_owner_prompt_on(None, "conn-1", Some(3));
        note_ask_for_on(None, "conn-1", Some("#4".into())).await;
        assert_eq!(note_owner_cancel_on(None, "conn-1").await, Ok(false));
    }

    #[derive(Default)]
    struct Recorded(Mutex<Vec<String>>);

    #[async_trait]
    impl PersonalAgentBridge for Recorded {
        async fn call_tool(&self, parent: &str, tool: &str, _args: Value) -> ToolOutcome {
            self.0.lock().unwrap().push(format!("tool {parent} {tool}"));
            ToolOutcome::ok("done", Value::Null)
        }

        fn note_owner_prompt(&self, connection_id: &str, conversation_id: Option<i32>) {
            self.0
                .lock()
                .unwrap()
                .push(format!("prompt {connection_id} {conversation_id:?}"));
        }

        async fn note_ask_for(&self, connection_id: &str, for_input: Option<String>) {
            self.0
                .lock()
                .unwrap()
                .push(format!("ask {connection_id} {for_input:?}"));
        }

        async fn note_owner_cancel(&self, connection_id: &str) -> Result<bool, String> {
            self.0.lock().unwrap().push(format!("cancel {connection_id}"));
            Ok(true)
        }
    }

    /// An installed bridge gets every call as it was made.
    #[tokio::test]
    async fn an_installed_bridge_gets_every_call() {
        let rec = Arc::new(Recorded::default());
        let bridge: Arc<dyn PersonalAgentBridge> = rec.clone();
        let out = call_tool_on(Some(&bridge), "c", "bot_list", Value::Null).await;
        assert!(out.ok);
        note_owner_prompt_on(Some(&bridge), "c", None);
        note_ask_for_on(Some(&bridge), "c", Some("#1".into())).await;
        assert_eq!(note_owner_cancel_on(Some(&bridge), "c").await, Ok(true));
        assert_eq!(
            *rec.0.lock().unwrap(),
            vec![
                "tool c bot_list".to_string(),
                "prompt c None".to_string(),
                "ask c Some(\"#1\")".to_string(),
                "cancel c".to_string(),
            ]
        );
    }
}
