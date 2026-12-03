use std::{collections::BTreeSet, sync::Arc};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::catalog::{plugin_not_found, Invocation};
use super::common::{invalid, present, valid_id, MAX_CONTRIBUTIONS};
use super::{timeline, ByteBudget, ExecutionLane, HostPlugins, Manifest, RuntimeCallSpec};
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::web::event_bridge::EventEmitter;

const MAX_TOOL_NAMES: usize = 16;
const MAX_TOOL_NAME_BYTES: usize = 128;
const MAX_REPLACEMENTS: usize = 4;
const MAX_ITEM_BYTES: usize = 64 * 1024;
// The runtime budget also needs room for the host-generated RPC envelope.
pub(super) const MAX_INPUT_BYTES: usize = MAX_ITEM_BYTES + 1024;
pub(super) const MAX_OUTPUT_BYTES: usize = MAX_REPLACEMENTS * timeline::MAX_APPEND_BYTES + 128;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case", try_from = "String")]
#[schemars(!try_from)]
enum ItemType {
    ToolCall,
    AssistantMessage,
}

impl TryFrom<String> for ItemType {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "tool_call" => Ok(Self::ToolCall),
            "assistant_message" => Ok(Self::AssistantMessage),
            _ => Err("expected tool_call or assistant_message"),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", try_from = "String")]
enum Phase {
    Streaming,
    Complete,
}

impl TryFrom<String> for Phase {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "streaming" => Ok(Self::Streaming),
            "complete" => Ok(Self::Complete),
            _ => Err("expected streaming or complete"),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Transformer {
    id: String,
    item_type: ItemType,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    tool_names: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 16), inner(length(min = 1, max = 128)))]
    pub tool_name_prefixes: Vec<String>,
    renderer_kind: String,
    renderer_version: u32,
    method: String,
}

impl Transformer {
    fn matches(&self, item_type: ItemType, tool_name: Option<&str>) -> bool {
        self.item_type == item_type
            && ((self.tool_names.is_none() && self.tool_name_prefixes.is_empty())
                || tool_name.is_some_and(|name| {
                    self.tool_names
                        .as_ref()
                        .is_some_and(|names| names.iter().any(|exact| exact == name))
                        || self
                            .tool_name_prefixes
                            .iter()
                            .any(|prefix| name.starts_with(prefix))
                }))
    }
}

pub(super) fn validate(manifest: &Manifest, renderers: &timeline::Renderers) -> Result<(), String> {
    let transformers = manifest.timeline_transformers();
    if transformers.is_empty() {
        return Ok(());
    }
    let Some(server) = manifest
        .server
        .as_ref()
        .filter(|_| manifest.client.is_some())
    else {
        return Err("Timeline transformers need both a server and a client entry".into());
    };
    if transformers.len() > MAX_CONTRIBUTIONS {
        return Err("Provide up to 16 timeline transformers".into());
    }
    let mut ids = BTreeSet::new();
    for transformer in transformers {
        let error = |reason| format!("Timeline transformer {:?}: {reason}", transformer.id);
        if !valid_id(&transformer.id) || !ids.insert(&transformer.id) {
            return Err(error("invalid or duplicate ID"));
        }
        if let Some(names) = &transformer.tool_names {
            let mut unique = BTreeSet::new();
            if transformer.item_type != ItemType::ToolCall
                || names.is_empty()
                || names.len() > MAX_TOOL_NAMES
                || names.iter().any(|name| {
                    !valid_plain_text(name, MAX_TOOL_NAME_BYTES) || !unique.insert(name)
                })
            {
                return Err(error(
                    "toolNames requires 1 to 16 distinct tool names on a tool_call transformer",
                ));
            }
        }
        if !transformer.tool_name_prefixes.is_empty() {
            let mut unique = BTreeSet::new();
            if transformer.item_type != ItemType::ToolCall
                || transformer.tool_name_prefixes.len() > MAX_TOOL_NAMES
                || transformer.tool_name_prefixes.iter().any(|prefix| {
                    !valid_plain_text(prefix, MAX_TOOL_NAME_BYTES) || !unique.insert(prefix)
                })
            {
                return Err(error("toolNamePrefixes requires 1 to 16 distinct prefixes on a tool_call transformer"));
            }
        }
        if !renderers.contains_key(&(
            transformer.renderer_kind.clone(),
            transformer.renderer_version,
        )) {
            return Err(error(
                "rendererKind and rendererVersion must match a renderer in this plugin",
            ));
        }
        if !server.has_method(&transformer.method) {
            return Err(error(
                "method must be declared in this plugin's server.methods",
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransformRequest {
    plugin_id: String,
    transformer_id: String,
    item_type: ItemType,
    phase: Phase,
    pub(crate) conversation_id: Option<i32>,
    #[serde(default, deserialize_with = "present")]
    locale: Option<String>,
    item: NativeItem,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NativeItem {
    id: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    tool_name: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    status: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    raw_input: Option<Value>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    raw_output: Option<Value>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    text: Option<String>,
}

fn valid_plain_text(value: &str, max_bytes: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max_bytes && !value.chars().any(char::is_control)
}

impl TransformRequest {
    pub(crate) fn validate(&self) -> Result<(), AppCommandError> {
        if !valid_id(&self.plugin_id) || !valid_id(&self.transformer_id) {
            return Err(invalid("Invalid plugin or timeline transformer ID"));
        }
        if self.conversation_id.is_some_and(|id| id <= 0) {
            return Err(invalid("A positive conversation ID is required"));
        }
        if !valid_plain_text(&self.item.id, MAX_ITEM_BYTES) {
            return Err(invalid("Invalid source timeline item ID"));
        }
        if self
            .locale
            .as_deref()
            .is_some_and(|locale| !valid_plain_text(locale, 128))
        {
            return Err(invalid("Invalid timeline transform locale"));
        }
        if !serde_json::to_vec(&self.item).is_ok_and(|bytes| bytes.len() <= MAX_ITEM_BYTES) {
            return Err(invalid("Timeline transform item exceeds 64 KiB"));
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum TransformResult {
    Keep {},
    Omit {},
    Replace { items: Vec<Replacement> },
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Replacement {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    id: Option<String>,
    kind: String,
    version: u32,
    data: Value,
}

impl TransformResult {
    fn validate(
        value: Value,
        renderer: &(String, u32),
        schema: Option<&super::schema::Schema>,
    ) -> Result<Self, AppCommandError> {
        if value.is_null() {
            return Ok(Self::Keep {});
        }
        if !value.is_object()
            || value
                .get("items")
                .and_then(Value::as_array)
                .is_some_and(|items| items.iter().any(|item| !item.is_object()))
        {
            return Err(failed());
        }
        let result: Self = serde_json::from_value(value).map_err(|_| failed())?;
        if let Self::Replace { items } = &result {
            let mut ids = BTreeSet::new();
            if items.is_empty() || items.len() > MAX_REPLACEMENTS {
                return Err(failed());
            }
            for item in items {
                if item.kind != renderer.0
                    || item.version != renderer.1
                    || item
                        .id
                        .as_ref()
                        .is_some_and(|id| !timeline::valid_item_id(id) || !ids.insert(id))
                    || !timeline::valid_data_size(&item.data)
                    || schema.is_some_and(|schema| !schema.matches(&item.data))
                {
                    return Err(failed());
                }
            }
        }
        Ok(result)
    }
}

fn failed() -> AppCommandError {
    AppCommandError::new(
        AppErrorCode::TaskExecutionFailed,
        "Timeline transform failed",
    )
}

impl HostPlugins {
    pub(crate) async fn timeline_transform(
        self: &Arc<Self>,
        request: TransformRequest,
        folder_id: Option<i32>,
        emitter: &EventEmitter,
    ) -> Result<TransformResult, AppCommandError> {
        let TransformRequest {
            plugin_id,
            transformer_id,
            item_type,
            phase,
            conversation_id,
            locale,
            item,
        } = request;
        let source_tool = item.tool_name.clone();
        let requested_transformer = transformer_id.clone();
        let selected = self
            .select_plugin(plugin_id, move |plugin| {
                let transformer = plugin
                    .manifest
                    .timeline_transformers()
                    .iter()
                    .find(|transformer| transformer.id == requested_transformer)
                    .ok_or_else(|| {
                        AppCommandError::not_found("Timeline transformer is not registered")
                    })?;
                if !transformer.matches(item_type, source_tool.as_deref()) {
                    return Ok(None);
                }
                let renderer = (
                    transformer.renderer_kind.clone(),
                    transformer.renderer_version,
                );
                let schema = plugin
                    .assets
                    .timeline_renderers
                    .get(&renderer)
                    .ok_or_else(plugin_not_found)?
                    .clone();
                let invocation = Invocation::new(plugin, transformer.method.clone())
                    .ok_or_else(plugin_not_found)?;
                Ok(Some((invocation, renderer, schema)))
            })
            .await?;
        let Some((invocation, renderer, schema)) = selected else {
            return Ok(TransformResult::Keep {});
        };
        let input = json!({
            "transformerId": transformer_id,
            "itemType": item_type,
            "phase": phase,
            "conversationId": conversation_id,
            "locale": locale.as_deref().unwrap_or("en"),
            "item": item,
        });
        let mut spec =
            RuntimeCallSpec::new(ExecutionLane::Rpc, conversation_id).with_folder(folder_id);
        spec.budget = ByteBudget {
            input: MAX_INPUT_BYTES,
            output: MAX_OUTPUT_BYTES,
        };
        spec.null_on_undefined = true;
        let output = self.invoke(invocation, input, spec).await?;
        let result = TransformResult::validate(output.value.clone(), &renderer, schema.as_deref())?;
        self.commit_output(output, conversation_id, Some(emitter), None)
            .await?;
        Ok(result)
    }
}
