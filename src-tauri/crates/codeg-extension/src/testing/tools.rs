//! A double for [`ExtensionToolProvider`].

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;

use crate::ids::{ActivationRef, InstanceId};
use crate::tools::{
    ExtensionTool, ExtensionToolProvider, ToolCallError, ToolCallOutput, ToolCallRequest,
    ToolLaunch, ToolSnapshot,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How a [`FakeToolProvider`] answers calls of one tool.
#[derive(Debug, Clone)]
pub enum ToolReply {
    /// Return this output.
    Output(ToolCallOutput),
    /// Fail with this error.
    Error(ToolCallError),
    /// Return this result after this (tokio) delay, unless the call is
    /// cancelled first.
    After(Duration, Result<ToolCallOutput, ToolCallError>),
    /// Wait until the call is cancelled, then fail with `Cancelled`.
    Hold,
}

/// A tool call a [`FakeToolProvider`] received.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedToolCall {
    /// The tool name.
    pub tool: String,
    /// The tool's activation.
    pub activation: ActivationRef,
    /// The input.
    pub input: Value,
    /// The conversation, if given.
    pub conversation_id: Option<String>,
}

#[derive(Default)]
struct FakeToolState {
    snapshot: ToolSnapshot,
    replies: HashMap<String, ToolReply>,
    revoked: HashSet<InstanceId>,
    launches: Vec<ToolLaunch>,
    calls: Vec<RecordedToolCall>,
}

/// A programmable [`ExtensionToolProvider`].
///
/// `snapshot` returns the preset snapshot (empty for a sandboxed launch);
/// `call` refuses sandboxed calls and calls of revoked instances, then answers
/// as programmed per tool name (by default `null` as text). Records every
/// launch and call.
pub struct FakeToolProvider {
    state: Mutex<FakeToolState>,
}

impl fmt::Debug for FakeToolProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeToolProvider").finish_non_exhaustive()
    }
}

impl FakeToolProvider {
    /// A provider with no tools.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeToolState::default()),
        })
    }

    /// What `snapshot` returns for unsandboxed launches.
    pub fn set_snapshot(&self, snapshot: ToolSnapshot) {
        lock(&self.state).snapshot = snapshot;
    }

    /// How calls of `tool_name` are answered.
    pub fn set_reply(&self, tool_name: &str, reply: ToolReply) {
        lock(&self.state)
            .replies
            .insert(tool_name.to_owned(), reply);
    }

    /// Calls of `tool_name` return `output`.
    pub fn reply(&self, tool_name: &str, output: ToolCallOutput) {
        self.set_reply(tool_name, ToolReply::Output(output));
    }

    /// Calls of `tool_name` fail with `error`.
    pub fn fail(&self, tool_name: &str, error: ToolCallError) {
        self.set_reply(tool_name, ToolReply::Error(error));
    }

    /// Calls of `tool_name` wait until cancelled.
    pub fn hold(&self, tool_name: &str) {
        self.set_reply(tool_name, ToolReply::Hold);
    }

    /// Later calls of `instance`'s tools fail with
    /// [`ToolCallError::Revoked`] (calls already waiting are not affected).
    pub fn revoke(&self, instance: InstanceId) {
        lock(&self.state).revoked.insert(instance);
    }

    /// Every launch `snapshot` was asked about, in order.
    pub fn launches(&self) -> Vec<ToolLaunch> {
        lock(&self.state).launches.clone()
    }

    /// Every call so far, in order (refused ones included).
    pub fn calls(&self) -> Vec<RecordedToolCall> {
        lock(&self.state).calls.clone()
    }
}

#[async_trait]
impl ExtensionToolProvider for FakeToolProvider {
    fn snapshot(&self, launch: &ToolLaunch) -> ToolSnapshot {
        let mut state = lock(&self.state);
        state.launches.push(launch.clone());
        if launch.agent_sandbox {
            ToolSnapshot::empty()
        } else {
            state.snapshot.clone()
        }
    }

    async fn call(
        &self,
        tool: &ExtensionTool,
        request: ToolCallRequest,
    ) -> Result<ToolCallOutput, ToolCallError> {
        let reply = {
            let mut state = lock(&self.state);
            state.calls.push(RecordedToolCall {
                tool: tool.name.clone(),
                activation: tool.activation.clone(),
                input: request.input.clone(),
                conversation_id: request.conversation_id.clone(),
            });
            if request.agent_sandbox {
                return Err(ToolCallError::SandboxDenied);
            }
            if state.revoked.contains(&tool.activation.instance) {
                return Err(ToolCallError::Revoked {
                    instance: tool.activation.instance.clone(),
                });
            }
            state.replies.get(&tool.name).cloned()
        };
        match reply {
            None => Ok(ToolCallOutput::from_result(Value::Null)),
            Some(ToolReply::Output(output)) => Ok(output),
            Some(ToolReply::Error(error)) => Err(error),
            Some(ToolReply::After(delay, result)) => {
                tokio::select! {
                    _ = tokio::time::sleep(delay) => result,
                    _ = request.cancel.cancelled() => Err(ToolCallError::Cancelled),
                }
            }
            Some(ToolReply::Hold) => {
                request.cancel.cancelled().await;
                Err(ToolCallError::Cancelled)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::activation;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    fn tool(name: &str) -> ExtensionTool {
        ExtensionTool {
            name: name.to_owned(),
            activation: activation("acme.jira", "a1"),
            tool_id: "search".to_owned(),
            description: "Search".to_owned(),
            input_schema: json!({ "type": "object" }),
            output_schema: None,
        }
    }

    fn request(cancel: CancellationToken, sandbox: bool) -> ToolCallRequest {
        ToolCallRequest {
            input: json!({ "q": "login" }),
            conversation_id: Some("3".to_owned()),
            agent_sandbox: sandbox,
            cancel,
        }
    }

    #[tokio::test]
    async fn testing_fake_tools_snapshot_and_calls() {
        let provider = FakeToolProvider::new();
        provider.set_snapshot(ToolSnapshot::new(vec![tool("ext_jira__search")]));
        let open = ToolLaunch {
            agent: "codex".to_owned(),
            agent_sandbox: false,
        };
        assert_eq!(provider.snapshot(&open).len(), 1);
        let sandboxed = ToolLaunch {
            agent: "codex".to_owned(),
            agent_sandbox: true,
        };
        assert!(provider.snapshot(&sandboxed).is_empty());
        assert_eq!(provider.launches().len(), 2);

        provider.reply(
            "ext_jira__search",
            ToolCallOutput::from_result(json!({ "hits": 1 })),
        );
        let output = provider
            .call(
                &tool("ext_jira__search"),
                request(CancellationToken::new(), false),
            )
            .await
            .expect("answered");
        assert_eq!(output.structured, Some(json!({ "hits": 1 })));

        let refused = provider
            .call(
                &tool("ext_jira__search"),
                request(CancellationToken::new(), true),
            )
            .await;
        assert_eq!(refused, Err(ToolCallError::SandboxDenied));

        provider.revoke(activation("acme.jira", "a1").instance);
        let revoked = provider
            .call(
                &tool("ext_jira__search"),
                request(CancellationToken::new(), false),
            )
            .await;
        assert!(matches!(revoked, Err(ToolCallError::Revoked { .. })));
        assert_eq!(provider.calls().len(), 3);
    }

    #[tokio::test]
    async fn testing_fake_tools_hold_ends_on_cancel() {
        let provider = FakeToolProvider::new();
        provider.hold("ext_jira__search");
        let cancel = CancellationToken::new();
        cancel.cancel();
        let result = provider
            .call(&tool("ext_jira__search"), request(cancel, false))
            .await;
        assert_eq!(result, Err(ToolCallError::Cancelled));
    }
}
