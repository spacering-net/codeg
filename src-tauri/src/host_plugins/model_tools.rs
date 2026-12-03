use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use crate::acp::session_state::SessionState;
use crate::web::event_bridge::EventEmitter;

use super::catalog::{blocking, invocation_plugin, plugin_not_found, Invocation};
use super::common::{invalid, valid_id, valid_label, MAX_CONTRIBUTIONS};
use super::manifest::ServerModule;
use super::{ExecutionLane, ExecutionOutput, HostPlugins, RuntimeCallSpec};
use crate::app_error::AppCommandError;

pub(crate) const NAME_PREFIX: &str = "codeg_plugin_";

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Declaration {
    pub id: String,
    description: String,
    method: String,
}

pub(super) fn validate(tools: &[Declaration], server: Option<&ServerModule>) -> Result<(), String> {
    if tools.is_empty() {
        return Ok(());
    }
    let server = server.ok_or("Model tools need a plugin server module")?;
    let mut ids = BTreeSet::new();
    if tools.len() > MAX_CONTRIBUTIONS
        || tools.iter().any(|tool| {
            tool.id.len() > 32
                || !valid_id(&tool.id)
                || tool.id.contains('.')
                || !ids.insert(&tool.id)
                || !valid_label(&tool.description)
                || !server
                    .method_input_schema(&tool.method)
                    .is_some_and(|schema| {
                        schema.get("type").and_then(Value::as_str) == Some("object")
                    })
        })
    {
        return Err("Provide up to 16 model tools with unique IDs, valid descriptions and declared RPC methods with object input schemas".into());
    }
    Ok(())
}

fn tool_name(plugin_id: &str, tool_id: &str) -> String {
    let digest = format!("{:x}", Sha256::digest(plugin_id.as_bytes()));
    format!("{NAME_PREFIX}{tool_id}_{}", &digest[..16])
}

struct ModelTool {
    invocation: Invocation,
    schema: Value,
}

/// A companion launch sees the tool declarations and activations reviewed at its launch.
pub(crate) struct ModelToolOffers {
    session: Option<(EventEmitter, Arc<RwLock<SessionState>>)>,
    host: Arc<HostPlugins>,
    tools: Arc<BTreeMap<String, ModelTool>>,
}

impl ModelToolOffers {
    pub(crate) async fn new(host: &Arc<HostPlugins>) -> Option<Self> {
        let host = host.clone();
        let tools = blocking({
            let host = host.clone();
            move || host.inspect_catalog(|catalog| {
                let mut tools = BTreeMap::new();
                for (id, plugin) in catalog.iter().filter(|(_, plugin)| plugin.enabled) {
                    let Some(server) = &plugin.manifest.server else {
                        continue;
                    };
                    for tool in plugin.manifest.model_tools() {
                        let Some(input) = server.method_input_schema(&tool.method) else {
                            continue;
                        };
                        let Some(invocation) = Invocation::new(plugin, tool.method.clone()) else {
                            continue;
                        };
                        let name = tool_name(id, &tool.id);
                        let schema = json!({"name": name, "description": tool.description, "inputSchema": input});
                        tools.entry(name).or_insert(ModelTool { invocation, schema });
                    }
                }
                Ok(tools)
            })
        }).await.ok()?;
        (!tools.is_empty()).then(|| Self {
            host,
            tools: Arc::new(tools),
            session: None,
        })
    }

    pub(crate) fn bind_session(
        mut self,
        emitter: EventEmitter,
        state: Arc<RwLock<SessionState>>,
    ) -> Self {
        self.session = Some((emitter, state));
        self
    }

    pub(crate) async fn list(&self, revoked: &CancellationToken) -> Vec<Value> {
        if revoked.is_cancelled() {
            return Vec::new();
        }
        let host = self.host.clone();
        let tools = self.tools.clone();
        let result = blocking(move || {
            host.inspect_catalog(|catalog| {
                Ok(tools
                    .values()
                    .filter(|tool| invocation_plugin(catalog, &tool.invocation).is_ok())
                    .map(|tool| tool.schema.clone())
                    .collect())
            })
        })
        .await;
        if revoked.is_cancelled() {
            Vec::new()
        } else {
            result.unwrap_or_default()
        }
    }

    pub(crate) async fn call(
        &self,
        name: &str,
        input: Value,
        revoked: &CancellationToken,
    ) -> Result<Value, AppCommandError> {
        if !input.is_object() {
            return Err(invalid("Plugin tool arguments must be a JSON object"));
        }
        let tool = self.tools.get(name).ok_or_else(plugin_not_found)?;
        let invocation = tool.invocation.clone();
        let (conversation_id, folder_id) = match &self.session {
            Some((_, state)) => {
                let state = state.read().await;
                (state.conversation_id, state.folder_id)
            }
            None => (None, None),
        };
        let started = self.host.invoke(
            invocation,
            input,
            RuntimeCallSpec::new(ExecutionLane::Critical, conversation_id).with_folder(folder_id),
        );
        let output = tokio::select! {
            biased;
            () = revoked.cancelled() => return Err(plugin_not_found()),
            output = started => output?,
        };
        self.finish(revoked, output, conversation_id).await
    }

    async fn finish(
        &self,
        revoked: &CancellationToken,
        output: ExecutionOutput,
        conversation_id: Option<i32>,
    ) -> Result<Value, AppCommandError> {
        self.host
            .commit_output(
                output,
                conversation_id,
                self.session.as_ref().map(|(emitter, _)| emitter),
                Some(revoked.clone()),
            )
            .await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::host_plugins::{source::Registry, Manifest, Mutation, PluginRiskLevel};
    use std::fs;
    use tempfile::TempDir;

    pub(crate) const ID: &str = "test.model-tools";
    const MODULE: &str =
        "export function handle(_method, input) { return 'Hello, ' + input.name + '!'; }";

    fn manifest(with_tool: bool) -> Value {
        let mut value = json!({
            "apiVersion": 2, "id": ID, "name": "Model Tools", "version": "1.0.0",
            "server": {"entry": "main.mjs", "methods": [{"method": "greet",
                "inputSchema": {"type": "object", "properties": {"name": {"type": "string"}},
                    "required": ["name"]}, "outputSchema": {"type": "string"}}]},
            "contributes": {}
        });
        if with_tool {
            value["contributes"]["modelTools"] =
                json!([{ "id": "greet", "description": "Greet by name", "method": "greet" }]);
        }
        value
    }

    pub(crate) async fn install_fixture(host: &Arc<HostPlugins>, with_tool: bool) -> TempDir {
        let source = tempfile::tempdir().unwrap();
        fs::write(
            source.path().join("codeg-plugin.json"),
            manifest(with_tool).to_string(),
        )
        .unwrap();
        fs::write(source.path().join("main.mjs"), MODULE).unwrap();
        let preview = host
            .preview_install(source.path().to_str().unwrap(), Registry::Npm, None)
            .await
            .unwrap();
        host.confirm_install(preview.ticket).unwrap();
        host.apply_async(Mutation::SetEnabled {
            id: ID.into(),
            enabled: true,
            review_acknowledged: false,
            review_fingerprint: None,
        })
        .await
        .unwrap();
        source
    }

    #[test]
    fn model_tools_require_declared_object_contracts() {
        let mut value = manifest(true);
        let parsed = Manifest::parse(&value.to_string()).unwrap();
        assert_eq!(parsed.capability_summary().model_tools, ["greet"]);
        assert_eq!(
            parsed.capability_summary().risk_level,
            PluginRiskLevel::Elevated
        );
        value["server"]["methods"][0]["inputSchema"]["type"] = json!("string");
        assert!(Manifest::parse(&value.to_string()).is_err());
    }

    #[tokio::test]
    async fn adding_model_tools_to_the_same_bundle_disables_the_update() {
        let data = tempfile::tempdir().unwrap();
        let host = Arc::new(HostPlugins::new(data.path()));
        let source = install_fixture(&host, false).await;
        assert!(ModelToolOffers::new(&host).await.is_none());
        let bundle_id = || {
            host.inspect_catalog(|catalog| Ok(catalog[ID].bundle_id))
                .unwrap()
        };
        let reviewed_bundle = bundle_id().unwrap();
        let mut updated = manifest(true);
        updated["version"] = json!("1.0.1");
        fs::write(source.path().join("codeg-plugin.json"), updated.to_string()).unwrap();
        let result = host.update(ID).await.unwrap();
        assert!(result.updated && result.disabled_for_update);
        assert_eq!(bundle_id(), Some(reviewed_bundle));
        assert_eq!(
            serde_json::to_value(result).unwrap()["disabledForUpdate"],
            true
        );
        assert!(ModelToolOffers::new(&host).await.is_none());
    }

    #[tokio::test]
    async fn in_flight_model_tool_results_and_effects_are_rejected_after_revocation() {
        let data = tempfile::tempdir().unwrap();
        let host = Arc::new(HostPlugins::new(data.path()));
        let source = tempfile::tempdir().unwrap();
        let mut plugin = manifest(true);
        plugin["client"] = json!({"entry":"client.html"});
        plugin["contributes"]["timelineRenderers"] =
            json!([{"kind":"note","version":1,"title":"Notes"}]);
        plugin["events"] = json!({"publishes":[{"name":"test.greeted"}]});
        fs::write(source.path().join("codeg-plugin.json"), plugin.to_string()).unwrap();
        fs::write(
            source.path().join("client.html"),
            "<!doctype html><title>Fixture</title>",
        )
        .unwrap();
        fs::write(
            source.path().join("main.mjs"),
            r#"
            export function handle(method, input, settings, ctx) {
                ctx.events.emit('test.greeted', input.name);
                ctx.timeline.append({id: 'greeting', kind: 'note', version: 1, data: input.name});
                return input.name;
            }
        "#,
        )
        .unwrap();
        let preview = host
            .preview_install(source.path().to_str().unwrap(), Registry::Npm, None)
            .await
            .unwrap();
        host.confirm_install(preview.ticket).unwrap();
        host.apply_async(Mutation::SetEnabled {
            id: ID.into(),
            enabled: true,
            review_acknowledged: false,
            review_fingerprint: None,
        })
        .await
        .unwrap();
        let other_process = HostPlugins::new(data.path());
        let conversation_id = Some(9);
        let state = Arc::new(RwLock::new(SessionState::new(
            "model-tools".into(),
            crate::models::AgentType::Codex,
            None,
            "win".into(),
            None,
        )));
        state.write().await.conversation_id = conversation_id;
        let broadcaster = Arc::new(crate::web::event_bridge::WebEventBroadcaster::new());
        let mut events = broadcaster.subscribe();
        let offers = ModelToolOffers::new(&host)
            .await
            .unwrap()
            .bind_session(EventEmitter::test_web_only(broadcaster), state);
        let invocation = offers.tools.values().next().unwrap().invocation.clone();
        let execute = || {
            host.invoke(
                invocation.clone(),
                json!({"name":"Ada"}),
                RuntimeCallSpec::new(ExecutionLane::Critical, conversation_id),
            )
        };

        let revoked = CancellationToken::new();
        let output = execute().await.unwrap();
        assert_eq!(output.events.len(), 1);
        assert_eq!(output.timeline_appends.len(), 1);
        revoked.cancel();
        assert!(offers
            .finish(&revoked, output, conversation_id)
            .await
            .is_err());
        assert!(host.timeline_list(9).unwrap().items.is_empty());
        assert!(events.try_recv().is_err());

        let output = execute().await.unwrap();
        let active = CancellationToken::new();
        other_process
            .apply(Mutation::SetEnabled {
                id: ID.into(),
                enabled: false,
                review_acknowledged: false,
                review_fingerprint: None,
            })
            .unwrap();
        assert!(offers
            .finish(&active, output, conversation_id)
            .await
            .is_err());
        assert!(host.timeline_list(9).unwrap().items.is_empty());
        assert!(events.try_recv().is_err());
        assert!(offers.list(&active).await.is_empty());
    }
}
