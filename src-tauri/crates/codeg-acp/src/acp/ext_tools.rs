//! Extension methods as model tools, on the host side (extensions plan §7.7;
//! plan deltas D9, D18). Owner after wave 0: P2.
//!
//! # The path of a tool
//!
//! 1. **Injection** (`inject_codeg_mcp_with_binary_locator`, `connection.rs`):
//!    before the "no companion group enabled" short circuit, [`launch_tools`]
//!    takes this launch's snapshot from the `ExtensionToolProvider`
//!    (`ext_bridge::current().tools`) — empty unless the launch is a session's,
//!    extensions are on, and the agent does not host its own tools.
//!    [`companion_features`] adds [`EXTENSION_TOOLS_FEATURE`] when the
//!    snapshot is not empty, so codeg-mcp is injected even with no other
//!    group on. Once the launch's token exists, [`bind_launch_tools`] stores
//!    the snapshot under it (tool name → instance, tool id, activation).
//! 2. **Listing** (`ListExtensionTools`, `delegation/listener.rs`):
//!    [`list_launch_tools`] answers the companion's `tools/list` from that
//!    binding — never from what happens to be active now.
//! 3. **Calling** (`CallExtensionTool`): [`call_launch_tool`] resolves
//!    (token, tool name) in the binding, refuses a caller whose agent hosts
//!    its own tools, and hands the call to `ExtensionToolProvider::call`,
//!    which validates, queues `tool/call` through the revocation gate against
//!    the bound activation, waits up to 30 s, validates the output. A tool
//!    whose activation was revoked is refused ("start a new session") even
//!    when a newer activation has the same tool.
//! 4. **Cancelling**: the companion closing the connection (the listener
//!    races the call against peer-close) or `CancelExtensionTool` by handle.
//! 5. **Teardown**: [`release_launch_tools`] drops the binding when the
//!    connection's token is revoked, and cancels the launch's calls still
//!    running.
//!
//! While extensions are off the snapshot is always empty: no feature word,
//! no binding, and codeg-mcp is injected exactly when it was before.
//!
//! # State
//!
//! The seams are free functions, so the bindings and the running calls live
//! in one process-wide `LaunchRegistry`, created on first use — and only
//! ever used after `ext_bridge::is_installed()` said yes: without a bridge no
//! seam touches it (no allocation, no lock). Its locks are plain
//! `std::sync::Mutex`es held only to copy something in or out, never across
//! an `.await`, and never while calling the revocation gate. The logic is in
//! `*_with` functions taking the registry and the provider explicitly, so unit
//! tests drive it with doubles and a registry of their own instead of
//! installing a bridge (which can happen once per process).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use codeg_extension::tools::{
    ExtensionTool, ExtensionToolProvider, ToolCallError, ToolCallOutput, ToolCallRequest,
    ToolLaunch, ToolSnapshot,
};
use tokio_util::sync::CancellationToken;

use crate::acp::delegation::listener::{ParentSessionLookup, TokenRegistry};
use crate::acp::delegation::transport::{
    BrokerCallExtensionToolRequest, BrokerCancelExtensionToolRequest,
    BrokerListExtensionToolsRequest, ExtensionToolCallOutcome, ExtensionToolDescriptor,
    ExtensionToolList,
};
use crate::acp::host_tools_policy::HostToolsPolicy;
use crate::models::agent::AgentType;

pub use crate::acp::delegation::transport::EXTENSION_TOOLS_FEATURE;

/// The extension tools one launch is offered, fixed for its lifetime.
#[derive(Debug, Clone, Default)]
pub struct LaunchTools {
    snapshot: ToolSnapshot,
}

impl LaunchTools {
    /// A launch offered `snapshot`.
    pub fn new(snapshot: ToolSnapshot) -> Self {
        Self { snapshot }
    }

    /// Whether the launch is offered no extension tool (then codeg-mcp is
    /// injected, or not, exactly as without extensions).
    pub fn is_empty(&self) -> bool {
        self.snapshot.is_empty()
    }

    /// The snapshot.
    pub fn snapshot(&self) -> &ToolSnapshot {
        &self.snapshot
    }
}

// ---------------------------------------------------------------------------
// The registry: bindings by token, running calls by (token, handle)
// ---------------------------------------------------------------------------

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// (launch token, the companion's `external_handle`).
type CallKey = (String, String);

/// One call in flight: what cancels it, and which registration owns the
/// entry (a forged duplicate handle replaces the entry; the first call's end
/// must then not remove the second's).
struct RunningCall {
    id: u64,
    cancel: CancellationToken,
}

/// The launches' tool bindings and their running calls.
#[derive(Default)]
struct LaunchRegistry {
    launches: Mutex<HashMap<String, LaunchTools>>,
    calls: Mutex<HashMap<CallKey, RunningCall>>,
    next_call: AtomicU64,
}

static REGISTRY: OnceLock<LaunchRegistry> = OnceLock::new();

/// The process's registry. Only called once a bridge is installed.
fn registry() -> &'static LaunchRegistry {
    REGISTRY.get_or_init(LaunchRegistry::default)
}

impl LaunchRegistry {
    /// Stores `tools` under `token`; nothing for an empty set.
    fn bind(&self, token: &str, tools: LaunchTools) {
        if tools.is_empty() {
            return;
        }
        lock(&self.launches).insert(token.to_owned(), tools);
    }

    /// Drops `token`'s binding and cancels its running calls.
    fn release(&self, token: &str) {
        lock(&self.launches).remove(token);
        let mut cancelled: Vec<CancellationToken> = Vec::new();
        lock(&self.calls).retain(|(call_token, _), call| {
            if call_token == token {
                cancelled.push(call.cancel.clone());
                false
            } else {
                true
            }
        });
        // Outside the lock: cancelling wakes the calls' tasks.
        for cancel in cancelled {
            cancel.cancel();
        }
    }

    /// `token`'s binding.
    fn launch(&self, token: &str) -> Option<LaunchTools> {
        lock(&self.launches).get(token).cloned()
    }

    /// The tool `name` bound to `token`.
    #[cfg(test)]
    fn tool(&self, token: &str, name: &str) -> Option<ExtensionTool> {
        lock(&self.launches)
            .get(token)
            .and_then(|launch| launch.snapshot().get(name).cloned())
    }

    /// Resolves `name` in `token`'s binding and registers the call under
    /// (token, handle), as one step with respect to [`Self::release`]: the
    /// binding's lock is held while the call is registered, so a release
    /// either comes first (no binding: `None`) or finds the call and cancels
    /// it. Lock order: `launches`, then `calls`; nothing takes them the other
    /// way round.
    fn begin_call(
        &self,
        token: &str,
        name: &str,
        handle: &str,
    ) -> Option<(ExtensionTool, CallRegistration<'_>)> {
        let launches = lock(&self.launches);
        let tool = launches
            .get(token)
            .and_then(|launch| launch.snapshot().get(name).cloned())?;
        let registration = self.register_call(token, handle, CancellationToken::new());
        drop(launches);
        Some((tool, registration))
    }

    /// Records a running call. The returned registration removes the entry
    /// and cancels `cancel` when it is dropped — when the call ends, and when
    /// the future running it is dropped (the companion closed the socket).
    fn register_call(
        &self,
        token: &str,
        handle: &str,
        cancel: CancellationToken,
    ) -> CallRegistration<'_> {
        let id = self.next_call.fetch_add(1, Ordering::Relaxed);
        let key: CallKey = (token.to_owned(), handle.to_owned());
        lock(&self.calls).insert(
            key.clone(),
            RunningCall {
                id,
                cancel: cancel.clone(),
            },
        );
        CallRegistration {
            registry: self,
            key,
            id,
            cancel,
        }
    }

    /// Cancels the call `token`'s launch sent with `handle`. `false` when no
    /// such call is running.
    fn cancel_call(&self, token: &str, handle: &str) -> bool {
        let found = lock(&self.calls).remove(&(token.to_owned(), handle.to_owned()));
        match found {
            Some(call) => {
                call.cancel.cancel();
                true
            }
            None => false,
        }
    }

    /// The cancel token of a running call (tests watch it).
    #[cfg(test)]
    fn running_call(&self, token: &str, handle: &str) -> Option<CancellationToken> {
        lock(&self.calls)
            .get(&(token.to_owned(), handle.to_owned()))
            .map(|call| call.cancel.clone())
    }

    /// How many calls are running.
    #[cfg(test)]
    fn running_calls(&self) -> usize {
        lock(&self.calls).len()
    }
}

/// A running call's entry in the registry; see
/// [`LaunchRegistry::register_call`]. Holds no lock.
struct CallRegistration<'a> {
    registry: &'a LaunchRegistry,
    key: CallKey,
    id: u64,
    cancel: CancellationToken,
}

impl Drop for CallRegistration<'_> {
    fn drop(&mut self) {
        {
            let mut calls = lock(&self.registry.calls);
            if calls.get(&self.key).is_some_and(|call| call.id == self.id) {
                calls.remove(&self.key);
            }
        }
        // After a normal end nothing watches it any more; after a drop
        // mid-call this is what stops the extension's work (the provider's
        // pending call is dropped with the future as well).
        self.cancel.cancel();
    }
}

// ---------------------------------------------------------------------------
// Seams
// ---------------------------------------------------------------------------

/// Seam, codeg-mcp injection: this launch's extension tools.
///
/// `agent` is `Some` only for a session launch (`LaunchGroups::extension_tools`).
/// Empty for anything else, while extensions are off, and when `host_tools`
/// hands fs and terminal back to the agent's own sandbox (the tools run in
/// Codeg's process tree, outside it). Synchronous and cheap
/// (`ExtensionToolProvider::snapshot`); called once per launch. Empty without
/// asking anything else while no bridge is installed.
pub fn launch_tools(agent: Option<AgentType>, host_tools: HostToolsPolicy) -> LaunchTools {
    if !crate::acp::ext_bridge::is_installed() {
        return LaunchTools::default();
    }
    snapshot_for(
        crate::acp::ext_bridge::current().tools.as_ref(),
        agent,
        host_tools,
    )
}

/// [`launch_tools`] against `provider`. A launch that is not a session's is
/// not even asked about; a sandboxed one is asked with `agent_sandbox` set,
/// which the provider answers with nothing.
fn snapshot_for(
    provider: &dyn ExtensionToolProvider,
    agent: Option<AgentType>,
    host_tools: HostToolsPolicy,
) -> LaunchTools {
    let Some(agent) = agent else {
        return LaunchTools::default();
    };
    LaunchTools::new(provider.snapshot(&ToolLaunch {
        agent: agent.as_wire().into_owned(),
        // The same predicate as `TokenEntry::agent_hosts_tools` at injection.
        agent_sandbox: !host_tools.hosts_channels(),
    }))
}

/// Seam, codeg-mcp injection: the companion's `--features` value with the
/// extension tools taken into account. `base` is the value without them
/// (`None`: no group enabled). Returns `base` unchanged when `tools` is
/// empty; otherwise `base` with [`EXTENSION_TOOLS_FEATURE`] appended, or that
/// word alone.
pub fn companion_features(base: Option<String>, tools: &LaunchTools) -> Option<String> {
    if tools.is_empty() {
        return base;
    }
    Some(match base {
        Some(features) => format!("{features},{EXTENSION_TOOLS_FEATURE}"),
        None => EXTENSION_TOOLS_FEATURE.to_owned(),
    })
}

/// Seam, codeg-mcp injection, right after the launch's token is registered:
/// stores `tools` under `token` for [`list_launch_tools`] and
/// [`call_launch_tool`]. Nothing is stored for an empty set. Synchronous; must
/// not wait (it runs in the handshake). Touches nothing while no bridge is
/// installed.
pub fn bind_launch_tools(token: &str, tools: LaunchTools) {
    if !crate::acp::ext_bridge::is_installed() {
        return;
    }
    registry().bind(token, tools);
}

/// Seam, connection teardown, where the launch's token is revoked: drops its
/// binding and cancels its calls still running. A no-op for a token with
/// none. Synchronous; touches nothing (no binding table, no lock) while no
/// bridge is installed.
pub fn release_launch_tools(token: &str) {
    if !crate::acp::ext_bridge::is_installed() {
        return;
    }
    registry().release(token);
}

/// Seam, `ListExtensionTools`: the tools bound to the request's token, as the
/// companion lists them. Empty — never an error — for an unknown token and
/// for a caller whose agent hosts its own tools (`TokenEntry::agent_hosts_tools`).
pub async fn list_launch_tools(
    tokens: &TokenRegistry,
    request: BrokerListExtensionToolsRequest,
) -> ExtensionToolList {
    if !crate::acp::ext_bridge::is_installed() {
        return ExtensionToolList::default();
    }
    list_with(registry(), tokens, request).await
}

/// [`list_launch_tools`] against `registry`.
async fn list_with(
    registry: &LaunchRegistry,
    tokens: &TokenRegistry,
    request: BrokerListExtensionToolsRequest,
) -> ExtensionToolList {
    let Some(entry) = tokens.lookup(&request.token).await else {
        return ExtensionToolList::default();
    };
    if entry.agent_hosts_tools {
        return ExtensionToolList::default();
    }
    match registry.launch(&request.token) {
        Some(launch) => ExtensionToolList {
            tools: launch.snapshot().iter().map(descriptor).collect(),
        },
        None => ExtensionToolList::default(),
    }
}

/// Seam, `CallExtensionTool`: one call, resolved against the token's binding.
///
/// The listener drops this future when the companion closes the connection;
/// dropping it must cancel the call (`ToolCallRequest::cancel`), including a
/// `$/cancelRequest` to the extension when the request was already written.
/// The conversation id passed to the extension comes from `parents` for the
/// token's parent connection.
pub async fn call_launch_tool(
    tokens: &TokenRegistry,
    parents: &dyn ParentSessionLookup,
    request: BrokerCallExtensionToolRequest,
) -> ExtensionToolCallOutcome {
    if !crate::acp::ext_bridge::is_installed() {
        return unknown_tool(&request.tool);
    }
    call_with(
        registry(),
        crate::acp::ext_bridge::current().tools.as_ref(),
        tokens,
        parents,
        request,
    )
    .await
}

/// [`call_launch_tool`] against `registry` and `provider`.
///
/// Order: the token, then the caller's sandbox (refused before anything is
/// looked up for it), then the binding. The call is registered under
/// (token, handle) for [`cancel_launch_tool`] and [`release_launch_tools`]
/// together with the binding lookup; the registration's drop cancels the
/// call when this future is dropped.
async fn call_with(
    registry: &LaunchRegistry,
    provider: &dyn ExtensionToolProvider,
    tokens: &TokenRegistry,
    parents: &dyn ParentSessionLookup,
    request: BrokerCallExtensionToolRequest,
) -> ExtensionToolCallOutcome {
    let Some(entry) = tokens.lookup(&request.token).await else {
        return unknown_tool(&request.tool);
    };
    if entry.agent_hosts_tools {
        return call_outcome(Err(ToolCallError::SandboxDenied));
    }
    // Registered before the first await below, so a teardown during it
    // cancels this call instead of missing it.
    let Some((tool, registration)) =
        registry.begin_call(&request.token, &request.tool, &request.external_handle)
    else {
        return unknown_tool(&request.tool);
    };
    let cancel = registration.cancel.clone();
    let conversation_id = parents
        .current_conversation_id(&entry.parent_connection_id)
        .await
        .map(|id| id.to_string());
    let call = provider.call(
        &tool,
        ToolCallRequest {
            input: request.arguments,
            conversation_id,
            agent_sandbox: entry.agent_hosts_tools,
            cancel,
        },
    );
    // Its own limit is longer than some agents wait.
    let result = match entry.max_wait {
        Some(max_wait) => tokio::time::timeout(max_wait, call)
            .await
            .unwrap_or(Err(ToolCallError::Timeout { tool: request.tool })),
        None => call.await,
    };
    drop(registration);
    call_outcome(result)
}

/// Seam, `CancelExtensionTool`: cancels the call the token's launch sent with
/// `external_handle`, if it is still running. Fire-and-forget.
pub async fn cancel_launch_tool(tokens: &TokenRegistry, request: BrokerCancelExtensionToolRequest) {
    if !crate::acp::ext_bridge::is_installed() {
        return;
    }
    cancel_with(registry(), tokens, request).await;
}

/// [`cancel_launch_tool`] against `registry`. Only a valid token's own calls
/// can be cancelled: the key is (token, handle).
async fn cancel_with(
    registry: &LaunchRegistry,
    tokens: &TokenRegistry,
    request: BrokerCancelExtensionToolRequest,
) {
    if tokens.lookup(&request.token).await.is_none() {
        return;
    }
    if registry.cancel_call(&request.token, &request.external_handle) {
        tracing::debug!(
            target: "codeg_lib::extensions::tools",
            handle = %request.external_handle,
            reason = ?request.reason,
            "[extensions] extension tool call cancelled by the companion"
        );
    }
}

/// The broker descriptor of one bound tool: `name`, the description,
/// `input_schema`, `output_schema`.
pub fn descriptor(tool: &ExtensionTool) -> ExtensionToolDescriptor {
    ExtensionToolDescriptor {
        name: tool.name.clone(),
        description: tool.description.clone(),
        input_schema: tool.input_schema.clone(),
        output_schema: tool.output_schema.clone(),
    }
}

/// The broker outcome of a call: `Completed` with the text and structured
/// content; `Refused` for revoked, sandboxed, unknown and invalid-input calls
/// (the call never reached the extension); `Failed` for the rest.
pub fn call_outcome(result: Result<ToolCallOutput, ToolCallError>) -> ExtensionToolCallOutcome {
    match result {
        Ok(output) => ExtensionToolCallOutcome::Completed {
            text: output.text,
            structured: output.structured,
        },
        Err(
            error @ (ToolCallError::Revoked { .. }
            | ToolCallError::SandboxDenied
            | ToolCallError::InvalidInput { .. }),
        ) => ExtensionToolCallOutcome::Refused {
            reason: error.to_string(),
        },
        Err(
            error @ (ToolCallError::InvalidOutput { .. }
            | ToolCallError::Timeout { .. }
            | ToolCallError::Cancelled
            | ToolCallError::Ext(_)),
        ) => ExtensionToolCallOutcome::Failed {
            message: error.to_string(),
        },
    }
}

/// The refusal for a name this launch was not bound (or an unknown token:
/// the answer does not tell the two apart).
fn unknown_tool(name: &str) -> ExtensionToolCallOutcome {
    ExtensionToolCallOutcome::Refused {
        reason: format!("unknown tool: {name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use async_trait::async_trait;
    use codeg_extension::testing::{activation, FakeToolProvider, ToolReply};
    use codeg_extension::tools::{
        assign_tool_names, ToolNameKey, MAX_TOOL_NAME_LEN, TOOL_CALL_TIMEOUT,
    };
    use serde_json::{json, Value};

    use crate::acp::delegation::listener::TokenEntry;

    const TOKEN: &str = "tok-1";
    const SEARCH: &str = "ext_jira__search";

    struct StaticParents(Option<i32>);

    #[async_trait]
    impl ParentSessionLookup for StaticParents {
        async fn current_conversation_id(&self, _parent_connection_id: &str) -> Option<i32> {
            self.0
        }
    }

    /// A parent lookup that waits until the test lets it go: the call is
    /// then between resolving its binding and reaching the provider.
    #[derive(Default)]
    struct GatedParents {
        entered: tokio::sync::Notify,
        go: tokio::sync::Notify,
    }

    #[async_trait]
    impl ParentSessionLookup for GatedParents {
        async fn current_conversation_id(&self, _parent_connection_id: &str) -> Option<i32> {
            self.entered.notify_one();
            self.go.notified().await;
            Some(7)
        }
    }

    fn tool(name: &str, instance: &str, activation_id: &str) -> ExtensionTool {
        ExtensionTool {
            name: name.to_owned(),
            activation: activation(instance, activation_id),
            tool_id: "search".to_owned(),
            description: "Search issues".to_owned(),
            input_schema: json!({ "type": "object" }),
            output_schema: None,
        }
    }

    fn tools(list: Vec<ExtensionTool>) -> LaunchTools {
        LaunchTools::new(ToolSnapshot::new(list))
    }

    async fn token_registry(agent_hosts_tools: bool) -> Arc<TokenRegistry> {
        waiting_registry(agent_hosts_tools, None).await
    }

    async fn waiting_registry(
        agent_hosts_tools: bool,
        max_wait: Option<Duration>,
    ) -> Arc<TokenRegistry> {
        let tokens = Arc::new(TokenRegistry::default());
        tokens
            .register(
                TOKEN.to_owned(),
                TokenEntry {
                    parent_connection_id: "conn-1".to_owned(),
                    working_dir: PathBuf::from("/work"),
                    agent_hosts_tools,
                    given: Default::default(),
                    max_wait,
                },
            )
            .await;
        tokens
    }

    fn call_request(name: &str, handle: &str, arguments: Value) -> BrokerCallExtensionToolRequest {
        BrokerCallExtensionToolRequest {
            token: TOKEN.to_owned(),
            tool: name.to_owned(),
            arguments,
            external_handle: handle.to_owned(),
        }
    }

    /// Runs one call on a task of its own (so the test can drop it, cancel
    /// it, or let paused time run), against shared doubles.
    fn spawn_call(
        registry: &Arc<LaunchRegistry>,
        provider: &Arc<FakeToolProvider>,
        tokens: &Arc<TokenRegistry>,
        request: BrokerCallExtensionToolRequest,
    ) -> tokio::task::JoinHandle<ExtensionToolCallOutcome> {
        let registry = Arc::clone(registry);
        let provider = Arc::clone(provider);
        let tokens = Arc::clone(tokens);
        tokio::spawn(async move {
            let parents = StaticParents(Some(7));
            call_with(&registry, provider.as_ref(), &tokens, &parents, request).await
        })
    }

    /// Yields until the call `handle` is registered; its cancel token.
    async fn running(registry: &LaunchRegistry, handle: &str) -> CancellationToken {
        for _ in 0..1_000 {
            if let Some(cancel) = registry.running_call(TOKEN, handle) {
                return cancel;
            }
            tokio::task::yield_now().await;
        }
        panic!("the call {handle} never started");
    }

    #[test]
    fn ext_tools_features_are_untouched_without_tools() {
        let none = LaunchTools::default();
        assert_eq!(companion_features(None, &none), None);
        assert_eq!(
            companion_features(Some("delegation,feedback".to_owned()), &none),
            Some("delegation,feedback".to_owned())
        );
        assert!(launch_tools(None, HostToolsPolicy::from_env(&Default::default())).is_empty());
    }

    /// Tested up to the seams `connection.rs` chains at injection
    /// (`launch_tools` → `companion_features` → `bind_launch_tools`); the
    /// injection itself is X1's.
    #[tokio::test]
    async fn ext_tools_companion_injected_for_tools_alone() {
        let provider = FakeToolProvider::new();
        provider.set_snapshot(ToolSnapshot::new(vec![tool(SEARCH, "acme.jira", "a1")]));
        let launch = snapshot_for(
            provider.as_ref(),
            Some(AgentType::Codex),
            HostToolsPolicy::Default,
        );
        assert_eq!(launch.snapshot().len(), 1);
        let asked = provider.launches();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].agent, "codex");
        assert!(!asked[0].agent_sandbox);

        // No other group on: the companion is still injected, for the tools.
        assert_eq!(
            companion_features(None, &launch),
            Some(EXTENSION_TOOLS_FEATURE.to_owned())
        );
        assert_eq!(
            companion_features(Some("delegation".to_owned()), &launch),
            Some(format!("delegation,{EXTENSION_TOOLS_FEATURE}"))
        );

        let registry = LaunchRegistry::default();
        registry.bind(TOKEN, launch);
        let bound = registry.tool(TOKEN, SEARCH).expect("bound to the token");
        assert_eq!(bound.activation, activation("acme.jira", "a1"));
    }

    #[tokio::test]
    async fn ext_tools_not_offered_to_probe_or_one_shot_launches() {
        let provider = FakeToolProvider::new();
        provider.set_snapshot(ToolSnapshot::new(vec![tool(SEARCH, "acme.jira", "a1")]));
        // A probe (and any launch that is not a session's) has no agent in
        // `LaunchGroups::extension_tools`: the provider is not even asked.
        let probe = snapshot_for(provider.as_ref(), None, HostToolsPolicy::Default);
        assert!(probe.is_empty());
        assert!(provider.launches().is_empty());
        assert_eq!(companion_features(None, &probe), None);

        // Nothing is bound for it, so nothing can be listed or called.
        let registry = LaunchRegistry::default();
        registry.bind(TOKEN, probe);
        assert!(registry.launch(TOKEN).is_none());
        let tokens = token_registry(false).await;
        let listed = list_with(
            &registry,
            &tokens,
            BrokerListExtensionToolsRequest {
                token: TOKEN.to_owned(),
            },
        )
        .await;
        assert!(listed.tools.is_empty());
    }

    #[tokio::test]
    async fn ext_tools_agent_sandbox_gets_none_at_listing_and_calling() {
        let provider = FakeToolProvider::new();
        provider.set_snapshot(ToolSnapshot::new(vec![tool(SEARCH, "acme.jira", "a1")]));
        // CODEG_ACP_HOST_TOOLS=agent: the snapshot is asked for a sandboxed
        // launch and is empty.
        let launch = snapshot_for(
            provider.as_ref(),
            Some(AgentType::ClaudeCode),
            HostToolsPolicy::Agent,
        );
        assert!(launch.is_empty());
        assert!(provider.launches()[0].agent_sandbox);

        // A forged binding on a sandboxed token still lists nothing and
        // refuses calls before the provider sees them.
        let registry = Arc::new(LaunchRegistry::default());
        registry.bind(TOKEN, tools(vec![tool(SEARCH, "acme.jira", "a1")]));
        let tokens = token_registry(true).await;
        let listed = list_with(
            &registry,
            &tokens,
            BrokerListExtensionToolsRequest {
                token: TOKEN.to_owned(),
            },
        )
        .await;
        assert!(listed.tools.is_empty());
        let outcome = spawn_call(
            &registry,
            &provider,
            &tokens,
            call_request(SEARCH, "h1", json!({})),
        )
        .await
        .expect("call task");
        assert_eq!(
            outcome,
            ExtensionToolCallOutcome::Refused {
                reason: ToolCallError::SandboxDenied.to_string()
            }
        );
        assert!(provider.calls().is_empty());
    }

    #[tokio::test]
    async fn ext_tools_list_is_the_binding_not_the_current_set() {
        let provider = FakeToolProvider::new();
        provider.set_snapshot(ToolSnapshot::new(vec![tool(SEARCH, "acme.jira", "a1")]));
        let launch = snapshot_for(
            provider.as_ref(),
            Some(AgentType::Codex),
            HostToolsPolicy::Default,
        );
        let registry = LaunchRegistry::default();
        registry.bind(TOKEN, launch);

        // A second extension is enabled after the launch.
        provider.set_snapshot(ToolSnapshot::new(vec![
            tool(SEARCH, "acme.jira", "a1"),
            tool("ext_board__search", "acme.board", "b1"),
        ]));

        let tokens = token_registry(false).await;
        let listed = list_with(
            &registry,
            &tokens,
            BrokerListExtensionToolsRequest {
                token: TOKEN.to_owned(),
            },
        )
        .await;
        assert_eq!(
            listed.tools,
            vec![descriptor(&tool(SEARCH, "acme.jira", "a1"))]
        );
        // An unknown token lists nothing, and is no error.
        let unknown = list_with(
            &registry,
            &tokens,
            BrokerListExtensionToolsRequest {
                token: "nope".to_owned(),
            },
        )
        .await;
        assert!(unknown.tools.is_empty());
    }

    /// At this layer the provider decides "revoked" (the root crate's
    /// `ToolProvider` asks the gate); what is checked here is that the old
    /// launch resolves to the old activation and the refusal reaches the
    /// companion as such.
    #[tokio::test]
    async fn ext_tools_call_after_revocation_is_refused_even_with_a_newer_activation() {
        let provider = FakeToolProvider::new();
        let registry = Arc::new(LaunchRegistry::default());
        registry.bind(TOKEN, tools(vec![tool(SEARCH, "acme.jira", "a1")]));
        // Reloaded: a new activation serves a tool of the same name.
        provider.revoke(activation("acme.jira", "a1").instance);
        provider.set_snapshot(ToolSnapshot::new(vec![tool(SEARCH, "acme.jira", "a2")]));

        let tokens = token_registry(false).await;
        let outcome = spawn_call(
            &registry,
            &provider,
            &tokens,
            call_request(SEARCH, "h1", json!({})),
        )
        .await
        .expect("call task");
        match outcome {
            ExtensionToolCallOutcome::Refused { reason } => {
                assert!(reason.contains("start a new session"), "{reason}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        let calls = provider.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].activation, activation("acme.jira", "a1"));
    }

    /// The 30 s bound and the gate's in-flight item are the provider's (see
    /// `tools_provider_call_times_out_and_cancels` in the root crate); here a
    /// provider that gives up after 30 s of paused time turns into `Failed`,
    /// and the call's registration is gone afterwards.
    #[tokio::test(start_paused = true)]
    async fn ext_tools_call_is_queued_through_the_gate_and_answers_within_30s() {
        let provider = FakeToolProvider::new();
        provider.set_reply(
            SEARCH,
            ToolReply::After(
                TOOL_CALL_TIMEOUT,
                Err(ToolCallError::Timeout {
                    tool: SEARCH.to_owned(),
                }),
            ),
        );
        let registry = Arc::new(LaunchRegistry::default());
        registry.bind(TOKEN, tools(vec![tool(SEARCH, "acme.jira", "a1")]));
        let tokens = token_registry(false).await;
        let started = tokio::time::Instant::now();
        let outcome = spawn_call(
            &registry,
            &provider,
            &tokens,
            call_request(SEARCH, "h1", json!({ "q": "login" })),
        )
        .await
        .expect("call task");
        assert_eq!(
            outcome,
            ExtensionToolCallOutcome::Failed {
                message: ToolCallError::Timeout {
                    tool: SEARCH.to_owned()
                }
                .to_string()
            }
        );
        assert!(started.elapsed() >= TOOL_CALL_TIMEOUT);
        assert!(started.elapsed() < TOOL_CALL_TIMEOUT + Duration::from_secs(1));
        assert_eq!(registry.running_calls(), 0);
        let calls = provider.calls();
        assert_eq!(calls[0].input, json!({ "q": "login" }));
        assert_eq!(calls[0].conversation_id.as_deref(), Some("7"));
    }

    /// An agent that waits less than the provider would is answered in time, and
    /// the call is given up.
    #[tokio::test(start_paused = true)]
    async fn ext_tools_call_is_over_when_the_agent_stops_waiting() {
        let provider = FakeToolProvider::new();
        provider.hold(SEARCH);
        let registry = Arc::new(LaunchRegistry::default());
        registry.bind(TOKEN, tools(vec![tool(SEARCH, "acme.jira", "a1")]));
        let tokens = waiting_registry(false, Some(Duration::from_secs(25))).await;
        let started = tokio::time::Instant::now();
        let outcome = spawn_call(
            &registry,
            &provider,
            &tokens,
            call_request(SEARCH, "h1", json!({})),
        )
        .await
        .expect("call task");
        let ExtensionToolCallOutcome::Failed { message } = outcome else {
            panic!("expected a failure, got {outcome:?}");
        };
        assert!(message.contains("may have run"), "{message}");
        assert_eq!(started.elapsed().as_secs(), 25);
        assert_eq!(registry.running_calls(), 0);
    }

    /// Tested up to `call_launch_tool`'s future: the listener drops it when
    /// the companion closes the socket (`listener.rs`, X2); the
    /// `$/cancelRequest` after the written frame is R2's, driven by the
    /// cancellation seen here.
    #[tokio::test]
    async fn ext_tools_peer_close_cancels_the_call() {
        let provider = FakeToolProvider::new();
        provider.hold(SEARCH);
        let registry = Arc::new(LaunchRegistry::default());
        registry.bind(TOKEN, tools(vec![tool(SEARCH, "acme.jira", "a1")]));
        let tokens = token_registry(false).await;
        let task = spawn_call(
            &registry,
            &provider,
            &tokens,
            call_request(SEARCH, "h1", json!({})),
        );
        let cancel = running(&registry, "h1").await;
        assert!(!cancel.is_cancelled());

        // The listener drops the future.
        task.abort();
        let _ = task.await;
        assert!(cancel.is_cancelled());
        assert_eq!(registry.running_calls(), 0);
    }

    #[tokio::test]
    async fn ext_tools_cancel_by_handle_cancels_the_call() {
        let provider = FakeToolProvider::new();
        provider.hold(SEARCH);
        let registry = Arc::new(LaunchRegistry::default());
        registry.bind(TOKEN, tools(vec![tool(SEARCH, "acme.jira", "a1")]));
        let tokens = token_registry(false).await;
        let task = spawn_call(
            &registry,
            &provider,
            &tokens,
            call_request(SEARCH, "h1", json!({})),
        );
        let cancel = running(&registry, "h1").await;

        // An unknown handle (or another token's) is a no-op.
        cancel_with(
            &registry,
            &tokens,
            BrokerCancelExtensionToolRequest {
                token: TOKEN.to_owned(),
                external_handle: "other".to_owned(),
                reason: None,
            },
        )
        .await;
        cancel_with(
            &registry,
            &tokens,
            BrokerCancelExtensionToolRequest {
                token: "nope".to_owned(),
                external_handle: "h1".to_owned(),
                reason: None,
            },
        )
        .await;
        assert!(!cancel.is_cancelled());

        cancel_with(
            &registry,
            &tokens,
            BrokerCancelExtensionToolRequest {
                token: TOKEN.to_owned(),
                external_handle: "h1".to_owned(),
                reason: Some("user".to_owned()),
            },
        )
        .await;
        let outcome = task.await.expect("call task");
        assert_eq!(
            outcome,
            ExtensionToolCallOutcome::Failed {
                message: ToolCallError::Cancelled.to_string()
            }
        );
        assert_eq!(registry.running_calls(), 0);
    }

    /// The schema check is the provider's (root crate,
    /// `tools_provider_call_validates_input_before_anything`); here its
    /// refusal is a `Refused`: the model is told the call never ran.
    #[tokio::test]
    async fn ext_tools_invalid_input_never_reaches_the_extension() {
        let provider = FakeToolProvider::new();
        let invalid = ToolCallError::InvalidInput {
            tool: SEARCH.to_owned(),
            message: "at /q: want string, but got number".to_owned(),
        };
        provider.fail(SEARCH, invalid.clone());
        let registry = Arc::new(LaunchRegistry::default());
        registry.bind(TOKEN, tools(vec![tool(SEARCH, "acme.jira", "a1")]));
        let tokens = token_registry(false).await;
        let outcome = spawn_call(
            &registry,
            &provider,
            &tokens,
            call_request(SEARCH, "h1", json!({ "q": 3 })),
        )
        .await
        .expect("call task");
        assert_eq!(
            outcome,
            ExtensionToolCallOutcome::Refused {
                reason: invalid.to_string()
            }
        );
    }

    #[tokio::test]
    async fn ext_tools_string_and_object_results_render_as_mcp_content() {
        assert_eq!(
            call_outcome(Ok(ToolCallOutput::from_result(json!("plain")))),
            ExtensionToolCallOutcome::Completed {
                text: "plain".to_owned(),
                structured: None,
            }
        );
        assert_eq!(
            call_outcome(Ok(ToolCallOutput::from_result(json!({ "hits": 2 })))),
            ExtensionToolCallOutcome::Completed {
                text: r#"{"hits":2}"#.to_owned(),
                structured: Some(json!({ "hits": 2 })),
            }
        );
        let invalid = ToolCallError::InvalidOutput {
            tool: SEARCH.to_owned(),
            message: "at the top level: missing properties 'hits'".to_owned(),
        };
        assert_eq!(
            call_outcome(Err(invalid.clone())),
            ExtensionToolCallOutcome::Failed {
                message: invalid.to_string()
            }
        );
        assert!(matches!(
            call_outcome(Err(ToolCallError::Ext(
                codeg_extension::ExtError::internal("boom")
            ))),
            ExtensionToolCallOutcome::Failed { .. }
        ));

        // And through a call: the object result arrives as both.
        let provider = FakeToolProvider::new();
        provider.reply(SEARCH, ToolCallOutput::from_result(json!({ "hits": 1 })));
        let registry = Arc::new(LaunchRegistry::default());
        registry.bind(TOKEN, tools(vec![tool(SEARCH, "acme.jira", "a1")]));
        let tokens = token_registry(false).await;
        let outcome = spawn_call(
            &registry,
            &provider,
            &tokens,
            call_request(SEARCH, "h1", json!({})),
        )
        .await
        .expect("call task");
        assert_eq!(
            outcome,
            ExtensionToolCallOutcome::Completed {
                text: r#"{"hits":1}"#.to_owned(),
                structured: Some(json!({ "hits": 1 })),
            }
        );
    }

    #[tokio::test]
    async fn ext_tools_binding_released_with_the_token() {
        let provider = FakeToolProvider::new();
        provider.hold(SEARCH);
        let registry = Arc::new(LaunchRegistry::default());
        registry.bind(TOKEN, tools(vec![tool(SEARCH, "acme.jira", "a1")]));
        let tokens = token_registry(false).await;
        let running_task = spawn_call(
            &registry,
            &provider,
            &tokens,
            call_request(SEARCH, "h1", json!({})),
        );
        let cancel = running(&registry, "h1").await;

        // Connection teardown: the call still running is cancelled and the
        // binding is gone.
        registry.release(TOKEN);
        assert!(cancel.is_cancelled());
        assert_eq!(
            running_task.await.expect("call task"),
            ExtensionToolCallOutcome::Failed {
                message: ToolCallError::Cancelled.to_string()
            }
        );
        assert!(registry.launch(TOKEN).is_none());

        // A late call on the token (still registered here, to show it is the
        // binding that refuses) is refused; the listing is empty.
        let late = spawn_call(
            &registry,
            &provider,
            &tokens,
            call_request(SEARCH, "h2", json!({})),
        )
        .await
        .expect("call task");
        assert_eq!(late, unknown_tool(SEARCH));
        let listed = list_with(
            &registry,
            &tokens,
            BrokerListExtensionToolsRequest {
                token: TOKEN.to_owned(),
            },
        )
        .await;
        assert!(listed.tools.is_empty());
        // Releasing again, or a token never bound, is a no-op.
        registry.release(TOKEN);
        registry.release("never-bound");

        // Teardown while a call is between its binding lookup and the
        // provider (awaiting the conversation id): the call is already
        // registered, so the release cancels it and the provider gets a
        // cancelled token.
        let provider = FakeToolProvider::new();
        provider.hold(SEARCH);
        registry.bind(TOKEN, tools(vec![tool(SEARCH, "acme.jira", "a1")]));
        let parents = Arc::new(GatedParents::default());
        let task = {
            let registry = Arc::clone(&registry);
            let provider = Arc::clone(&provider);
            let tokens = Arc::clone(&tokens);
            let parents = Arc::clone(&parents);
            tokio::spawn(async move {
                call_with(
                    &registry,
                    provider.as_ref(),
                    &tokens,
                    parents.as_ref(),
                    call_request(SEARCH, "h3", json!({})),
                )
                .await
            })
        };
        parents.entered.notified().await;
        let cancel = registry.running_call(TOKEN, "h3").expect("registered");
        registry.release(TOKEN);
        assert!(cancel.is_cancelled());
        parents.go.notify_one();
        assert_eq!(
            task.await.expect("call task"),
            ExtensionToolCallOutcome::Failed {
                message: ToolCallError::Cancelled.to_string()
            }
        );
        assert_eq!(registry.running_calls(), 0);
    }

    #[tokio::test]
    async fn ext_tools_names_follow_the_mcp_rules_with_hash_suffix_on_collision() {
        let keys = vec![
            ToolNameKey {
                instance: activation("acme.jira", "a1").instance,
                tool_id: "search".to_owned(),
            },
            ToolNameKey {
                instance: activation("other.jira", "o1").instance,
                tool_id: "search".to_owned(),
            },
            ToolNameKey {
                instance: activation("acme.board", "b1").instance,
                tool_id: "issues.find".to_owned(),
            },
            ToolNameKey {
                instance: activation("acme.board", "b1").instance,
                tool_id: "x".repeat(60),
            },
        ];
        let names = assign_tool_names(&keys);
        let instances = ["acme.jira", "other.jira", "acme.board", "acme.board"];
        let acts = ["a1", "o1", "b1", "b1"];
        let snapshot: Vec<ExtensionTool> = names
            .iter()
            .zip(instances.iter().zip(acts.iter()))
            .map(|(name, (instance, act))| tool(name, instance, act))
            .collect();
        let registry = LaunchRegistry::default();
        registry.bind(TOKEN, tools(snapshot));
        let tokens = token_registry(false).await;
        let listed: Vec<String> = list_with(
            &registry,
            &tokens,
            BrokerListExtensionToolsRequest {
                token: TOKEN.to_owned(),
            },
        )
        .await
        .tools
        .into_iter()
        .map(|descriptor| descriptor.name)
        .collect();

        assert_eq!(listed.len(), 4, "{listed:?}");
        for name in &listed {
            assert!(name.starts_with("ext_"), "{name}");
            assert!(name.len() <= MAX_TOOL_NAME_LEN, "{name}");
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
                "{name}"
            );
        }
        // Both `jira` tools carry a suffix, and they differ.
        assert!(listed[0].starts_with("ext_jira__search_"));
        assert!(listed[1].starts_with("ext_jira__search_"));
        assert_ne!(listed[0], listed[1]);
        assert_eq!(listed[0].len(), "ext_jira__search_".len() + 6);
        // No collision, no suffix; `.` is not in the MCP character set.
        assert_eq!(listed[2], "ext_board__issues_find");
        assert_eq!(listed[3].len(), MAX_TOOL_NAME_LEN);
    }
}
