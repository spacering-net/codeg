//! Extension methods as model tools (extensions plan §7.7): the root crate's
//! `ExtensionToolProvider`, injected into `codeg-acp` through `ext_bridge`
//! (`codeg-acp/acp/ext_tools.rs` binds the snapshot to the launch token and
//! routes broker calls here).
//!
//! Owner after wave 0: P2 (with `codeg-acp/acp/ext_tools.rs` and the
//! codeg-mcp tool part). This implementation lives in the root crate because
//! it needs the activation source and the lifecycle coordinator; it reaches
//! them only through their traits.
//!
//! - `snapshot`: the `contributes.tools` of the active extensions, in chain
//!   order, named with `assign_tool_names`; empty when the launch runs in the
//!   agent's own sandbox or the switch is off. Every declared tool is listed
//!   (the manifest validator guarantees a `runtime`); a tool the process did
//!   not register a handler for fails when called.
//! - `call`: validates the input (outside any lock), `ensure_running`, then
//!   in one `RevocationGate::commit(&[tool.activation], ToolCall, …)`
//!   reserves `tool/call` on the handle (`RuntimeHandle::reserve_call`), and
//!   awaits the pending call outside the gate, at most
//!   `TOOL_CALL_TIMEOUT`; validates the output (a tool that declares an
//!   output schema must answer with a matching object).
//!
//! Descriptions are resolved to Codeg's interface language, read
//! synchronously from the host's cached value ([`LocaleSource`]) when a
//! launch takes its snapshot.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use codeg_extension::gate::{CommitError, InFlight, InFlightKind, RevocationGate};
use codeg_extension::ids::ActivationRef;
use codeg_extension::protocol::{ToolCallParams, TOOL_CALL};
use codeg_extension::runtime::{
    ActivationSet, ActivationSource, ExtensionLifecycle, LifecycleError,
};
use codeg_extension::tools::{
    assign_tool_names, ExtensionTool, ExtensionToolProvider, ToolCallError, ToolCallOutput,
    ToolCallRequest, ToolLaunch, ToolNameKey, ToolSnapshot, TOOL_CALL_TIMEOUT,
};
use codeg_extension::ExtError;
use serde_json::Value;

use crate::commands::experimental::ExtensionsSwitch;

/// Where the provider reads the interface language tool descriptions are
/// resolved to (`LocalizedText::resolve` falls back to `en`, then to the
/// first entry). Synchronous and cheap: it is asked on the launch path.
pub type LocaleSource = Arc<dyn Fn() -> String + Send + Sync>;

/// Where a tool's schemas are said to live while compiled: a `$ref` to
/// anything outside them resolves elsewhere and is refused ([`NoLoads`]).
const INPUT_SCHEMA_URL: &str = "https://codeg.invalid/extension-tool/input.json";
const OUTPUT_SCHEMA_URL: &str = "https://codeg.invalid/extension-tool/output.json";

/// How many of a value's mismatches the model is told, and how long each may
/// be (as for `--output-schema`).
const MAX_ERRORS: usize = 8;
const MAX_ERROR_CHARS: usize = 300;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// (activation, tool id): one declaration of one enablement.
type SchemaKey = (ActivationRef, String);

/// The model tool provider. One per host.
pub struct ToolProvider {
    switch: ExtensionsSwitch,
    gate: Arc<RevocationGate>,
    activations: Arc<dyn ActivationSource>,
    lifecycle: Arc<dyn ExtensionLifecycle>,
    /// The interface language of the descriptions.
    locale: LocaleSource,
    /// Compiled schemas by (activation, tool id). Locked only to look up or
    /// insert; compiling and validating happen outside it. Entries of
    /// activations no longer current are dropped on insert.
    schemas: Mutex<HashMap<SchemaKey, Arc<CompiledTool>>>,
}

impl ToolProvider {
    /// A provider over the host's gate, activations and coordinator, with
    /// descriptions in the language `locale` answers.
    pub fn new(
        switch: ExtensionsSwitch,
        gate: Arc<RevocationGate>,
        activations: Arc<dyn ActivationSource>,
        lifecycle: Arc<dyn ExtensionLifecycle>,
        locale: LocaleSource,
    ) -> Arc<Self> {
        Arc::new(Self {
            switch,
            gate,
            activations,
            lifecycle,
            locale,
            schemas: Mutex::new(HashMap::new()),
        })
    }

    /// `tool`'s compiled schemas, compiled on first use. A schema that does
    /// not compile fails the call (the extension's fault, reported as such).
    fn compiled(&self, tool: &ExtensionTool) -> Result<Arc<CompiledTool>, ToolCallError> {
        let key: SchemaKey = (tool.activation.clone(), tool.tool_id.clone());
        if let Some(found) = lock(&self.schemas).get(&key) {
            return Ok(Arc::clone(found));
        }
        let compiled = match CompiledTool::compile(tool) {
            Ok(compiled) => Arc::new(compiled),
            Err(message) => {
                tracing::warn!(
                    target: "codeg_lib::extensions::tools",
                    ext_id = %tool.activation.instance,
                    tool = %tool.tool_id,
                    "[extensions] a tool's declared schema does not compile: {message}"
                );
                return Err(ToolCallError::Ext(ExtError::internal(format!(
                    "{}: {message}",
                    tool.name
                ))));
            }
        };
        // Read before taking the cache lock: the source is cheap and safe
        // under any lock, but nothing needs it to be under this one.
        let set = self.activations.current();
        let mut cache = lock(&self.schemas);
        cache.retain(|(activation, _), _| set.is_current(activation));
        cache.insert(key, Arc::clone(&compiled));
        Ok(compiled)
    }
}

/// Every tool the extensions in `set` declare, named for one launch, the
/// descriptions in `locale`. Deterministic: chain order, then declaration
/// order.
pub fn snapshot_of(set: &ActivationSet, locale: &str) -> ToolSnapshot {
    let actives = set.in_chain_order();
    let mut keys: Vec<ToolNameKey> = Vec::new();
    let mut declared = Vec::new();
    for active in &actives {
        for tool in &active.manifest.contributes.tools {
            keys.push(ToolNameKey {
                instance: active.instance().clone(),
                tool_id: tool.id.as_str().to_owned(),
            });
            declared.push((active, tool));
        }
    }
    let names = assign_tool_names(&keys);
    let tools: Vec<ExtensionTool> = declared
        .into_iter()
        .zip(names)
        .map(|((active, tool), name)| ExtensionTool {
            name,
            activation: active.activation.clone(),
            tool_id: tool.id.as_str().to_owned(),
            description: tool.description.resolve(locale).to_owned(),
            input_schema: tool.input.clone(),
            output_schema: tool.output.clone(),
        })
        .collect();
    ToolSnapshot::new(tools)
}

/// What ended the wait for an answer.
enum Wait {
    Answered(Result<Value, ExtError>),
    Revoked,
    Cancelled,
    TimedOut,
}

#[async_trait]
impl ExtensionToolProvider for ToolProvider {
    fn snapshot(&self, launch: &ToolLaunch) -> ToolSnapshot {
        if launch.agent_sandbox || !self.switch.is_on() {
            return ToolSnapshot::empty();
        }
        let locale = (self.locale)();
        snapshot_of(&self.activations.current(), &locale)
    }

    async fn call(
        &self,
        tool: &ExtensionTool,
        request: ToolCallRequest,
    ) -> Result<ToolCallOutput, ToolCallError> {
        if request.agent_sandbox {
            return Err(ToolCallError::SandboxDenied);
        }
        let ToolCallRequest {
            input,
            conversation_id,
            cancel,
            ..
        } = request;
        let revoked = || ToolCallError::Revoked {
            instance: tool.activation.instance.clone(),
        };

        // 0. A call of a launch whose activation is gone is refused as such
        //    whatever its arguments (a snapshot check; the commit below is
        //    the one that counts).
        if !self.gate.is_valid(&tool.activation) {
            return Err(revoked());
        }

        // 1. The input, before anything else and outside any lock.
        {
            let compiled = self.compiled(tool)?;
            compiled.check(compiled.input, &input).map_err(|message| {
                ToolCallError::InvalidInput {
                    tool: tool.name.clone(),
                    message,
                }
            })?;
        }

        // 2. The process, outside the gate (an on-demand extension starts
        //    here; R1 commits the spawn through the gate itself).
        let started = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ToolCallError::Cancelled),
            started = self.lifecycle.ensure_running(&tool.activation) => started,
        };
        let handle = match started {
            Ok(handle) => handle,
            // Revoked while starting: `NotActive`, or a start that failed
            // because the activation went away under it.
            Err(LifecycleError::NotActive { .. }) => return Err(revoked()),
            Err(_) if !self.gate.is_valid(&tool.activation) => return Err(revoked()),
            Err(error) => return Err(ToolCallError::Ext(error.into())),
        };

        // 3. One critical section: the activation is still the bound one,
        //    the request is queued, the call is in flight under it.
        let params = serde_json::to_value(ToolCallParams {
            tool: tool.tool_id.clone(),
            input,
            conversation_id,
        })
        .map_err(|error| {
            ToolCallError::Ext(ExtError::internal(format!(
                "cannot encode the tool/call params: {error}"
            )))
        })?;
        let committed = self.gate.commit(
            std::slice::from_ref(&tool.activation),
            InFlightKind::ToolCall,
            |_ticket: &InFlight| handle.reserve_call(TOOL_CALL, params),
        );
        let (mut pending, guard) = match committed {
            Ok(committed) => committed.into_parts(),
            Err(CommitError::Revoked { .. }) => return Err(revoked()),
            Err(CommitError::Effect(error)) => return Err(ToolCallError::Ext(error)),
        };

        // 4. The answer, outside the gate. Revocation wins over everything
        //    (a late answer of a revoked activation is discarded); dropping
        //    or cancelling `pending` makes the transport drop the unwritten
        //    frame or follow the written one with `$/cancelRequest`.
        let deadline = tokio::time::sleep(TOOL_CALL_TIMEOUT);
        tokio::pin!(deadline);
        let wait = tokio::select! {
            biased;
            _ = guard.cancelled() => Wait::Revoked,
            _ = cancel.cancelled() => Wait::Cancelled,
            _ = &mut deadline => Wait::TimedOut,
            answer = &mut pending => Wait::Answered(answer),
        };
        let value = match wait {
            Wait::Answered(Ok(value)) => value,
            Wait::Answered(Err(error)) => {
                // The transport settles a revoked activation's calls with
                // `unavailable`, possibly before the guard is cancelled (the
                // gate marks the activation gone first); say what really
                // happened.
                if guard.is_cancelled() || !self.gate.is_valid(&tool.activation) {
                    return Err(revoked());
                }
                return Err(ToolCallError::Ext(error));
            }
            Wait::Revoked => {
                pending.cancel();
                return Err(revoked());
            }
            Wait::Cancelled => {
                pending.cancel();
                return Err(ToolCallError::Cancelled);
            }
            Wait::TimedOut => {
                pending.cancel();
                return Err(ToolCallError::Timeout {
                    tool: tool.name.clone(),
                });
            }
        };
        drop(pending);
        guard.finish();

        // 5. The output. A tool that declares an output schema advertises it
        //    to the agent (`outputSchema`), and MCP clients then require
        //    structured content matching it: such a tool must answer with a
        //    matching object. Without one, a string is plain text.
        if tool.output_schema.is_some() {
            if !value.is_object() {
                return Err(ToolCallError::InvalidOutput {
                    tool: tool.name.clone(),
                    message: "the tool declares an output schema, so its result must be an \
                              object matching it"
                        .to_owned(),
                });
            }
            let compiled = self.compiled(tool)?;
            if let Some(index) = compiled.output {
                compiled
                    .check(index, &value)
                    .map_err(|message| ToolCallError::InvalidOutput {
                        tool: tool.name.clone(),
                        message,
                    })?;
            }
        }
        Ok(ToolCallOutput::from_result(value))
    }
}

// ---------------------------------------------------------------------------
// Schemas
// ---------------------------------------------------------------------------

/// Refuses every load: a schema is checked as written, never with what a
/// `$ref` to elsewhere would fetch (a file on this machine, say).
struct NoLoads;

impl boon::UrlLoader for NoLoads {
    fn load(&self, url: &str) -> Result<Value, Box<dyn std::error::Error>> {
        Err(format!("{url} is outside the schema, and nothing outside it is read").into())
    }
}

/// One tool's input schema and, when declared, its output schema, compiled
/// (2020-12 unless the schema names another draft).
struct CompiledTool {
    schemas: boon::Schemas,
    input: boon::SchemaIndex,
    output: Option<boon::SchemaIndex>,
}

impl CompiledTool {
    fn compile(tool: &ExtensionTool) -> Result<Self, String> {
        let mut compiler = boon::Compiler::new();
        compiler.set_default_draft(boon::Draft::V2020_12);
        compiler.use_loader(Box::new(NoLoads));
        compiler
            .add_resource(INPUT_SCHEMA_URL, tool.input_schema.clone())
            .map_err(|e| format!("the input schema cannot be read: {e:#}"))?;
        if let Some(output) = &tool.output_schema {
            compiler
                .add_resource(OUTPUT_SCHEMA_URL, output.clone())
                .map_err(|e| format!("the output schema cannot be read: {e:#}"))?;
        }
        let mut schemas = boon::Schemas::new();
        let input = compiler
            .compile(INPUT_SCHEMA_URL, &mut schemas)
            .map_err(|e| format!("the input schema is not a valid JSON Schema: {e:#}"))?;
        let output = match &tool.output_schema {
            Some(_) => Some(
                compiler
                    .compile(OUTPUT_SCHEMA_URL, &mut schemas)
                    .map_err(|e| format!("the output schema is not a valid JSON Schema: {e:#}"))?,
            ),
            None => None,
        };
        Ok(Self {
            schemas,
            input,
            output,
        })
    }

    /// `value` against the schema at `index`; the mismatches, for the model.
    fn check(&self, index: boon::SchemaIndex, value: &Value) -> Result<(), String> {
        self.schemas
            .validate(value, index)
            .map_err(|error| mismatches(&error).join("; "))
    }
}

/// The leaf mismatches of a validation error, deduplicated and bounded.
fn mismatches(error: &boon::ValidationError) -> Vec<String> {
    fn leaves(error: &boon::ValidationError, out: &mut Vec<String>) {
        if error.causes.is_empty() {
            let place = error.instance_location.to_string();
            let place = if place.is_empty() {
                "the top level".to_string()
            } else {
                place
            };
            let mut line = format!("at {place}: {}", error.kind);
            if line.chars().count() > MAX_ERROR_CHARS {
                line = line.chars().take(MAX_ERROR_CHARS).collect::<String>() + "…";
            }
            if !out.contains(&line) {
                out.push(line);
            }
            return;
        }
        for cause in &error.causes {
            leaves(cause, out);
        }
    }
    let mut out = Vec::new();
    leaves(error, &mut out);
    out.truncate(MAX_ERRORS);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    use codeg_extension::gate::ExpectedActivation;
    use codeg_extension::manifest::{ContributionId, Manifest, ToolContribution};
    use codeg_extension::runtime::RuntimeHandle;
    use codeg_extension::testing::{
        activation, active_extension, minimal_manifest, FakeActivationSource, FakeLifecycle,
        FakeRuntime, HeldCall, LifecycleCall,
    };
    use codeg_extension::tools::tool_name_hash;
    use codeg_extension::LocalizedText;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    fn manifest_with_tool(
        id: &str,
        tool_id: &str,
        input: Value,
        output: Option<Value>,
    ) -> Arc<Manifest> {
        let mut manifest = (*minimal_manifest(id)).clone();
        manifest.contributes.tools.push(ToolContribution {
            id: ContributionId::new(tool_id).expect("valid tool id"),
            description: LocalizedText::en(format!("{tool_id} of {id}")),
            input,
            output,
        });
        Arc::new(manifest)
    }

    fn any_input() -> Value {
        json!({ "type": "object" })
    }

    fn query_input() -> Value {
        json!({
            "type": "object",
            "properties": { "q": { "type": "string" } },
            "required": ["q"]
        })
    }

    struct Fixture {
        gate: Arc<RevocationGate>,
        source: Arc<FakeActivationSource>,
        lifecycle: Arc<FakeLifecycle>,
        provider: Arc<ToolProvider>,
        /// What the provider's locale source answers (`en` to start with).
        locale: Arc<Mutex<String>>,
    }

    /// A provider over a real gate; `lifecycle_checks_gate`: whether the
    /// lifecycle double refuses `ensure_running` for an activation the gate
    /// no longer has (as R1's does).
    fn fixture(on: bool, lifecycle_checks_gate: bool) -> Fixture {
        let gate = Arc::new(RevocationGate::new());
        let source = FakeActivationSource::new();
        let lifecycle = if lifecycle_checks_gate {
            FakeLifecycle::with_gate(Arc::clone(&gate))
        } else {
            FakeLifecycle::new()
        };
        let locale = Arc::new(Mutex::new("en".to_owned()));
        let provider = ToolProvider::new(
            ExtensionsSwitch::new(on),
            Arc::clone(&gate),
            source.clone(),
            lifecycle.clone(),
            {
                let locale = Arc::clone(&locale);
                Arc::new(move || lock(&locale).clone())
            },
        );
        Fixture {
            gate,
            source,
            lifecycle,
            provider,
            locale,
        }
    }

    impl Fixture {
        fn publish(&self, instance: &str, act: &str, manifest: Arc<Manifest>) -> ActivationRef {
            let activation = activation(instance, act);
            self.gate
                .publish(activation.clone(), || Ok::<(), ExtError>(()))
                .expect("published");
            self.source
                .activate(active_extension(activation.clone(), manifest));
            activation
        }

        fn revoke(&self, activation: &ActivationRef) {
            let revocation = self
                .gate
                .revoke(&activation.instance, &ExpectedActivation::Current)
                .expect("revoked");
            assert_eq!(revocation.activation(), Some(activation));
            self.source.deactivate(&activation.instance);
        }

        fn snapshot(&self) -> ToolSnapshot {
            self.provider.snapshot(&ToolLaunch {
                agent: "codex".to_owned(),
                agent_sandbox: false,
            })
        }

        fn tool(&self, name: &str) -> ExtensionTool {
            self.snapshot()
                .get(name)
                .cloned()
                .expect("tool in the snapshot")
        }
    }

    fn request(input: Value, cancel: CancellationToken) -> ToolCallRequest {
        ToolCallRequest {
            input,
            conversation_id: Some("12".to_owned()),
            agent_sandbox: false,
            cancel,
        }
    }

    fn spawn_call(
        provider: &Arc<ToolProvider>,
        tool: ExtensionTool,
        request: ToolCallRequest,
    ) -> tokio::task::JoinHandle<Result<ToolCallOutput, ToolCallError>> {
        let provider = Arc::clone(provider);
        tokio::spawn(async move { provider.call(&tool, request).await })
    }

    /// Yields until `runtime` holds a call; takes it.
    async fn held_call(runtime: &FakeRuntime) -> HeldCall {
        for _ in 0..1_000 {
            if let Some(held) = runtime.take_held().pop() {
                return held;
            }
            tokio::task::yield_now().await;
        }
        panic!("no tool/call reached the runtime");
    }

    #[test]
    fn tools_provider_snapshot_names_active_tools() {
        let f = fixture(true, true);
        let board = f.publish(
            "acme.board",
            "b1",
            manifest_with_tool("acme.board", "search", any_input(), None),
        );
        let jira = f.publish(
            "acme.jira",
            "j1",
            manifest_with_tool(
                "acme.jira",
                "search",
                query_input(),
                Some(json!({ "type": "object" })),
            ),
        );
        let snapshot = f.snapshot();
        let names: Vec<&str> = snapshot.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, ["ext_board__search", "ext_jira__search"]);
        let first = snapshot.get("ext_board__search").expect("board");
        assert_eq!(first.activation, board);
        assert_eq!(first.tool_id, "search");
        assert_eq!(first.description, "search of acme.board");
        assert_eq!(first.input_schema, any_input());
        assert_eq!(first.output_schema, None);
        let second = snapshot.get("ext_jira__search").expect("jira");
        assert_eq!(second.activation, jira);
        assert_eq!(second.input_schema, query_input());
        assert_eq!(second.output_schema, Some(json!({ "type": "object" })));

        // A second `jira`: both sanitized names clash, both get the suffix.
        f.publish(
            "other.jira",
            "o1",
            manifest_with_tool("other.jira", "search", any_input(), None),
        );
        let snapshot = f.snapshot();
        let names: Vec<String> = snapshot.iter().map(|tool| tool.name.clone()).collect();
        assert_eq!(
            names,
            [
                "ext_board__search".to_owned(),
                format!("ext_jira__search_{}", tool_name_hash("acme.jira/search")),
                format!("ext_jira__search_{}", tool_name_hash("other.jira/search")),
            ]
        );
        assert_eq!(snapshot.activations().len(), 3);
    }

    #[test]
    fn tools_provider_snapshot_descriptions_follow_the_interface_locale() {
        let f = fixture(true, true);
        let mut manifest = (*manifest_with_tool("acme.jira", "search", any_input(), None)).clone();
        manifest.contributes.tools[0].description =
            serde_json::from_value(json!({ "en": "Search issues", "zh-CN": "搜索问题" }))
                .expect("localized text");
        f.publish("acme.jira", "j1", Arc::new(manifest));
        let description = |f: &Fixture| {
            f.snapshot()
                .iter()
                .map(|tool| tool.description.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(description(&f), ["Search issues"]);
        *lock(&f.locale) = "zh-CN".to_owned();
        assert_eq!(description(&f), ["搜索问题"]);
        // A language the tool has no text for falls back to `en`.
        *lock(&f.locale) = "ja".to_owned();
        assert_eq!(description(&f), ["Search issues"]);
    }

    #[test]
    fn tools_provider_snapshot_empty_in_agent_sandbox_or_switch_off() {
        let on = fixture(true, true);
        on.publish(
            "acme.jira",
            "j1",
            manifest_with_tool("acme.jira", "search", any_input(), None),
        );
        assert_eq!(on.snapshot().len(), 1);
        let sandboxed = on.provider.snapshot(&ToolLaunch {
            agent: "codex".to_owned(),
            agent_sandbox: true,
        });
        assert!(sandboxed.is_empty());

        let off = fixture(false, true);
        off.publish(
            "acme.jira",
            "j1",
            manifest_with_tool("acme.jira", "search", any_input(), None),
        );
        assert!(off.snapshot().is_empty());
    }

    #[tokio::test]
    async fn tools_provider_call_validates_input_before_anything() {
        let f = fixture(true, true);
        let jira = f.publish(
            "acme.jira",
            "j1",
            manifest_with_tool("acme.jira", "search", query_input(), None),
        );
        let tool = f.tool("ext_jira__search");
        let runtime = f.lifecycle.runtime_for(&jira);

        let error = f
            .provider
            .call(&tool, request(json!({ "q": 3 }), CancellationToken::new()))
            .await
            .expect_err("invalid input");
        match error {
            ToolCallError::InvalidInput {
                tool: name,
                message,
            } => {
                assert_eq!(name, "ext_jira__search");
                assert!(message.contains("/q"), "{message}");
            }
            other => panic!("expected InvalidInput, got {other:?}"),
        }
        let missing = f
            .provider
            .call(&tool, request(json!({}), CancellationToken::new()))
            .await;
        assert!(matches!(missing, Err(ToolCallError::InvalidInput { .. })));

        // A sandboxed caller is refused before even that.
        let mut sandboxed = request(json!({ "q": 3 }), CancellationToken::new());
        sandboxed.agent_sandbox = true;
        assert_eq!(
            f.provider.call(&tool, sandboxed).await,
            Err(ToolCallError::SandboxDenied)
        );

        // Nothing started, nothing reserved, nothing in flight.
        assert!(f.lifecycle.calls().is_empty());
        assert!(runtime.requests().is_empty());
        assert_eq!(f.gate.in_flight(&jira), 0);
    }

    #[tokio::test]
    async fn tools_provider_call_reserves_inside_the_gate_and_awaits_outside() {
        let f = fixture(true, true);
        let jira = f.publish(
            "acme.jira",
            "j1",
            manifest_with_tool("acme.jira", "search", query_input(), None),
        );
        let tool = f.tool("ext_jira__search");
        let runtime = f.lifecycle.runtime_for(&jira);
        runtime.hold(TOOL_CALL);

        let task = spawn_call(
            &f.provider,
            tool,
            request(json!({ "q": "login" }), CancellationToken::new()),
        );
        let held = held_call(&runtime).await;
        assert_eq!(held.method, TOOL_CALL);
        assert_eq!(
            held.params,
            json!({ "tool": "search", "input": { "q": "login" }, "conversationId": "12" })
        );
        // Reserved inside the commit, awaited outside it: the item is in
        // flight while the call waits, and the gate is free (a revocation
        // could take its write lock right now).
        assert_eq!(f.gate.in_flight(&jira), 1);
        assert!(f.gate.is_valid(&jira));
        assert!(held.completer.complete(Ok(json!("found 3"))));

        let output = task.await.expect("call task").expect("answered");
        assert_eq!(output.text, "found 3");
        assert_eq!(output.structured, None);
        assert_eq!(f.gate.in_flight(&jira), 0);
        assert_eq!(
            f.lifecycle.calls(),
            vec![LifecycleCall::EnsureRunning {
                activation: jira.clone()
            }]
        );
        assert!(runtime.is_open());
    }

    #[tokio::test]
    async fn tools_provider_call_on_revoked_activation_is_refused() {
        // The lifecycle refuses the revoked activation (as R1's does).
        let f = fixture(true, true);
        let old = f.publish(
            "acme.jira",
            "j1",
            manifest_with_tool("acme.jira", "search", any_input(), None),
        );
        let tool = f.tool("ext_jira__search");
        f.revoke(&old);
        // Reloaded: a newer activation serves a tool of the same name.
        let new = f.publish(
            "acme.jira",
            "j2",
            manifest_with_tool("acme.jira", "search", any_input(), None),
        );
        assert_eq!(f.tool("ext_jira__search").activation, new);
        let old_runtime = f.lifecycle.runtime_for(&old);
        let new_runtime = f.lifecycle.runtime_for(&new);
        let error = f
            .provider
            .call(&tool, request(json!({}), CancellationToken::new()))
            .await
            .expect_err("revoked");
        assert_eq!(
            error,
            ToolCallError::Revoked {
                instance: old.instance.clone()
            }
        );
        assert!(error.to_string().contains("start a new session"));
        // Arguments the schema refuses do not hide that: still Revoked.
        let error = f
            .provider
            .call(
                &tool,
                request(json!("not an object"), CancellationToken::new()),
            )
            .await
            .expect_err("revoked");
        assert!(matches!(error, ToolCallError::Revoked { .. }), "{error:?}");
        assert!(old_runtime.requests().is_empty());
        assert!(new_runtime.requests().is_empty());

        // A lifecycle that would still hand out the old handle: the gate
        // refuses the call, so nothing is queued.
        let g = fixture(true, false);
        let old = g.publish(
            "acme.jira",
            "j1",
            manifest_with_tool("acme.jira", "search", any_input(), None),
        );
        let tool = g.tool("ext_jira__search");
        let runtime = g.lifecycle.runtime_for(&old);
        g.revoke(&old);
        g.publish(
            "acme.jira",
            "j2",
            manifest_with_tool("acme.jira", "search", any_input(), None),
        );
        let error = g
            .provider
            .call(&tool, request(json!({}), CancellationToken::new()))
            .await
            .expect_err("revoked");
        assert!(matches!(error, ToolCallError::Revoked { .. }));
        assert!(runtime.requests().is_empty());
        assert_eq!(g.gate.in_flight(&old), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn tools_provider_call_times_out_and_cancels() {
        let f = fixture(true, true);
        let jira = f.publish(
            "acme.jira",
            "j1",
            manifest_with_tool("acme.jira", "search", any_input(), None),
        );
        let tool = f.tool("ext_jira__search");
        let runtime = f.lifecycle.runtime_for(&jira);
        runtime.hold(TOOL_CALL);

        // No answer: Timeout after 30 s, and the pending call is cancelled
        // (the transport follows the written frame with `$/cancelRequest`).
        let started = tokio::time::Instant::now();
        let task = spawn_call(
            &f.provider,
            tool.clone(),
            request(json!({}), CancellationToken::new()),
        );
        let held = held_call(&runtime).await;
        let result = task.await.expect("call task");
        assert_eq!(
            result,
            Err(ToolCallError::Timeout {
                tool: "ext_jira__search".to_owned()
            })
        );
        assert!(started.elapsed() >= TOOL_CALL_TIMEOUT);
        assert!(held.completer.is_cancelled());
        assert_eq!(f.gate.in_flight(&jira), 0);

        // The agent cancels: Cancelled at once, the pending call cancelled.
        let cancel = CancellationToken::new();
        let task = spawn_call(&f.provider, tool, request(json!({}), cancel.clone()));
        let held = held_call(&runtime).await;
        cancel.cancel();
        assert_eq!(
            task.await.expect("call task"),
            Err(ToolCallError::Cancelled)
        );
        assert!(held.completer.is_cancelled());
        assert_eq!(f.gate.in_flight(&jira), 0);
    }

    #[tokio::test]
    async fn tools_provider_call_validates_output() {
        let f = fixture(true, true);
        let jira = f.publish(
            "acme.jira",
            "j1",
            manifest_with_tool(
                "acme.jira",
                "search",
                any_input(),
                Some(json!({
                    "type": "object",
                    "properties": { "hits": { "type": "integer" } },
                    "required": ["hits"]
                })),
            ),
        );
        let tool = f.tool("ext_jira__search");
        let runtime = f.lifecycle.runtime_for(&jira);

        runtime.reply(TOOL_CALL, json!({ "other": 1 }));
        let error = f
            .provider
            .call(&tool, request(json!({}), CancellationToken::new()))
            .await
            .expect_err("invalid output");
        assert!(
            matches!(&error, ToolCallError::InvalidOutput { tool: name, .. } if name == "ext_jira__search"),
            "{error:?}"
        );

        runtime.reply(TOOL_CALL, json!({ "hits": 2 }));
        let output = f
            .provider
            .call(&tool, request(json!({}), CancellationToken::new()))
            .await
            .expect("valid output");
        assert_eq!(output.structured, Some(json!({ "hits": 2 })));
        assert_eq!(output.text, r#"{"hits":2}"#);

        // With an output schema declared, a string result is refused too:
        // the agent was promised structured content.
        runtime.reply(TOOL_CALL, json!("two hits"));
        let error = f
            .provider
            .call(&tool, request(json!({}), CancellationToken::new()))
            .await
            .expect_err("not an object");
        assert!(
            matches!(error, ToolCallError::InvalidOutput { .. }),
            "{error:?}"
        );

        // The extension's own error is passed on.
        runtime.fail(TOOL_CALL, ExtError::not_found("no such issue"));
        let error = f
            .provider
            .call(&tool, request(json!({}), CancellationToken::new()))
            .await
            .expect_err("extension error");
        assert!(matches!(error, ToolCallError::Ext(_)), "{error:?}");
    }
}
