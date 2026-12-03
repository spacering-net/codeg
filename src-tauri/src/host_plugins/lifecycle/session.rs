use std::sync::Arc;

use agent_client_protocol::schema::v1::ToolKind;
use serde::Deserialize;
use serde_json::{json, Value};

use super::tool::{tool_preview, TOOL_PREVIEW_BYTES};
use super::{Event, HostPlugins, TRANSFORM_DEADLINE};
use crate::acp::agent_mentions::ROUTE_FRAME_SEPARATOR;
use crate::acp::session_state::SessionState;
use crate::acp::types::{PermissionOptionInfo, PromptInputBlock};
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::host_plugins::catalog::{invocation_plugin, Invocation};
use crate::host_plugins::common::invalid;
use crate::host_plugins::{ByteBudget, ExecutionLane, RuntimeCallSpec};
use crate::models::agent::AgentType;
use crate::web::event_bridge::EventEmitter;

const MAX_PROMPT_BYTES: usize = 128 * 1024;
const MAX_PROMPT_JSON_BYTES: usize = MAX_PROMPT_BYTES * 6 + 1024;
const MAX_REJECTION_BYTES: usize = 512;

#[derive(Clone, Copy)]
pub(crate) struct SessionHookScope {
    pub conversation_id: Option<i32>,
    pub folder_id: Option<i32>,
    pub agent_type: AgentType,
}

impl From<&SessionState> for SessionHookScope {
    fn from(session: &SessionState) -> Self {
        Self {
            conversation_id: session.conversation_id,
            folder_id: session.folder_id,
            agent_type: session.agent_type,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum PromptResult {
    Replace { prompt: String },
    Reject { reject: String },
}

pub(crate) async fn prepare_session_prompt(
    emitter: &EventEmitter,
    scope: SessionHookScope,
    blocks: &mut Vec<PromptInputBlock>,
) -> Result<(), AppCommandError> {
    let Some(host) = emitter.host_plugins() else {
        return Ok(());
    };
    let replacement = tokio::time::timeout(TRANSFORM_DEADLINE, async {
        host.refresh_catalog().await?;
        let registry = host.hook_registry();
        let handlers = registry.handlers(Event::PromptBefore);
        if handlers.is_empty() {
            return Ok(None);
        }
        let prompt = blocks
            .iter()
            .filter_map(|block| match block {
                PromptInputBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        let mut replacement = None;
        let mut call = RuntimeCallSpec::new(ExecutionLane::Critical, scope.conversation_id);
        call.budget = ByteBudget {
            input: MAX_PROMPT_JSON_BYTES,
            output: MAX_PROMPT_JSON_BYTES,
        };
        call.reject_non_json_null = true;
        for hook in handlers {
            let output = host
                .invoke(
                    hook.clone(),
                    json!({
                        "conversationId": scope.conversation_id,
                        "folderId": scope.folder_id,
                        "agentType": scope.agent_type,
                        "prompt": replacement.as_deref().unwrap_or(prompt.as_str()),
                    }),
                    call.clone(),
                )
                .await
                .map_err(|error| {
                    AppCommandError::task_execution_failed(format!(
                        "Plugin {} could not prepare the session prompt",
                        hook.id
                    ))
                    .with_detail(error.to_string())
                })?;
            if output.value.is_null() {
                continue;
            }
            let invalid_result = || {
                invalid(format!(
                    "Plugin {} returned an invalid prompt result",
                    hook.id
                ))
            };
            match serde_json::from_value(output.value).map_err(|_| invalid_result())? {
                PromptResult::Replace { mut prompt } => {
                    if prompt.len() > MAX_PROMPT_BYTES || prompt.contains('\0') {
                        return Err(invalid_result());
                    }
                    prompt.retain(|character| character != ROUTE_FRAME_SEPARATOR);
                    if prompt.trim().is_empty() {
                        return Err(invalid_result());
                    }
                    replacement = Some(prompt);
                }
                PromptResult::Reject { reject } => {
                    if reject.trim().is_empty()
                        || reject.len() > MAX_REJECTION_BYTES
                        || reject.chars().any(char::is_control)
                    {
                        return Err(invalid_result());
                    }
                    return Err(AppCommandError::new(
                        AppErrorCode::PermissionDenied,
                        format!("Plugin {} rejected the session prompt ({reject})", hook.id),
                    ));
                }
            }
        }
        Ok(replacement)
    })
    .await
    .map_err(|_| {
        AppCommandError::task_execution_failed("Session prompt plugin hooks timed out")
    })??;
    if let Some(text) = replacement {
        let mut replacement = Some(text);
        blocks.retain_mut(|block| {
            let PromptInputBlock::Text { text } = block else {
                return true;
            };
            let Some(updated) = replacement.take() else {
                return false;
            };
            *text = updated;
            true
        });
        if let Some(text) = replacement {
            blocks.insert(0, PromptInputBlock::Text { text });
        }
    }
    Ok(())
}

pub(crate) struct PermissionHookRequest<'a> {
    pub request_id: &'a str,
    pub title: &'a str,
    pub tool_kind: Option<&'a ToolKind>,
    pub raw_input: Option<&'a Value>,
    pub options: &'a [PermissionOptionInfo],
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum PermissionHookAction {
    Select {
        #[serde(rename = "optionId")]
        option_id: String,
    },
    Cancel {},
}

pub(crate) struct PermissionHookDecision {
    pub plugin_id: String,
    pub action: PermissionHookAction,
    host: Arc<HostPlugins>,
    policy_count: usize,
    participants: Vec<Invocation>,
}

impl PermissionHookDecision {
    pub(crate) fn is_current(&self) -> bool {
        permission_policies_current(&self.host, self.policy_count, &self.participants)
    }
}

pub(crate) enum PermissionHookOutcome {
    Abstain,
    Decided(PermissionHookDecision),
    RequireHuman(String),
}

pub(crate) struct SessionPermissionHooks(Arc<HostPlugins>);

impl SessionPermissionHooks {
    pub(crate) fn for_emitter(emitter: &EventEmitter) -> Option<Self> {
        emitter.host_plugins().map(Self)
    }

    pub(crate) async fn decide(
        self,
        scope: SessionHookScope,
        request: PermissionHookRequest<'_>,
    ) -> PermissionHookOutcome {
        match tokio::time::timeout(TRANSFORM_DEADLINE, self.evaluate(scope, request)).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(reason)) => PermissionHookOutcome::RequireHuman(reason),
            Err(_) => PermissionHookOutcome::RequireHuman("Permission hooks timed out".into()),
        }
    }

    async fn evaluate(
        self,
        scope: SessionHookScope,
        request: PermissionHookRequest<'_>,
    ) -> Result<PermissionHookOutcome, String> {
        let Self(host) = self;
        host.refresh_catalog()
            .await
            .map_err(|_| "Permission policies are unavailable".to_string())?;
        let registry = host.hook_registry();
        let policies = registry.handlers(Event::PermissionBefore);
        if policies.is_empty() {
            return Ok(PermissionHookOutcome::Abstain);
        }
        let (input, raw_input_truncated) = permission_input(scope, &request);
        let mut spec = RuntimeCallSpec::new(ExecutionLane::Critical, scope.conversation_id);
        spec.reject_non_json_null = true;
        let mut decision: Option<(String, PermissionHookAction)> = None;
        let mut participants = Vec::new();
        for hook in policies {
            let output = host
                .invoke(hook.clone(), input.clone(), spec.clone())
                .await
                .map_err(|error| {
                    format!("Permission hook {} failed: {}", hook.id, error.message)
                })?;
            participants.extend(output.participants);
            if output.value.is_null() {
                continue;
            }
            let action = serde_json::from_value(output.value)
                .map_err(|_| format!("Permission hook {} returned an invalid action", hook.id))?;
            if let PermissionHookAction::Select { option_id } = &action {
                let option = request
                    .options
                    .iter()
                    .find(|option| &option.option_id == option_id)
                    .ok_or_else(|| {
                        format!("Permission hook {} selected an unknown option", hook.id)
                    })?;
                if option.kind == "allow_always" {
                    return Err(format!(
                        "Permission hook {} selected a standing approval",
                        hook.id
                    ));
                }
                if !matches!(
                    option.kind.as_str(),
                    "allow_once" | "reject_once" | "reject_always"
                ) {
                    return Err(format!(
                        "Permission hook {} selected an unknown option kind",
                        hook.id
                    ));
                }
                if raw_input_truncated && !option.kind.starts_with("reject_") {
                    return Err(format!(
                        "Permission hook {} selected a non-rejection with truncated input",
                        hook.id
                    ));
                }
            }
            if let Some((plugin_id, previous)) = &decision {
                if previous != &action {
                    return Err(format!(
                        "Permission hooks {plugin_id} and {} returned conflicting actions",
                        hook.id
                    ));
                }
            } else {
                decision = Some((hook.id.clone(), action));
            }
        }
        let policy_count = policies.len();
        let participants = crate::host_plugins::catalog::blocking({
            let host = host.clone();
            move || {
                if !permission_policies_current(&host, policy_count, &participants) {
                    return Err(invalid("Permission policies changed during evaluation"));
                }
                Ok(participants)
            }
        })
        .await
        .map_err(|error| error.message)?;
        Ok(match decision {
            Some((plugin_id, action)) => PermissionHookOutcome::Decided(PermissionHookDecision {
                plugin_id,
                action,
                host,
                policy_count,
                participants,
            }),
            None => PermissionHookOutcome::Abstain,
        })
    }
}

fn permission_policies_current(
    host: &HostPlugins,
    policy_count: usize,
    participants: &[Invocation],
) -> bool {
    host.inspect_catalog(|catalog| {
        let current = host.hook_registry();
        let current = current.handlers(Event::PermissionBefore);
        Ok(current.len() == policy_count
            && participants
                .iter()
                .all(|policy| invocation_plugin(catalog, policy).is_ok()))
    })
    .unwrap_or(false)
}

fn permission_input(scope: SessionHookScope, request: &PermissionHookRequest<'_>) -> (Value, bool) {
    let options = request
        .options
        .iter()
        .map(|option| {
            json!({
                "optionId": option.option_id, "name": option.name, "kind": option.kind,
            })
        })
        .collect::<Vec<_>>();
    let mut input = json!({
        "conversationId": scope.conversation_id,
        "folderId": scope.folder_id,
        "agentType": scope.agent_type,
        "requestId": request.request_id,
        "title": request.title,
        "options": options,
    });
    if let Some(kind) = request.tool_kind {
        input["toolKind"] = json!(kind);
    }
    let mut truncated = false;
    if let Some(raw) = request.raw_input {
        let rendered = raw.to_string();
        truncated = rendered.len() > TOOL_PREVIEW_BYTES;
        input["rawInputPreview"] = json!(tool_preview(&rendered));
        input["rawInputTruncated"] = json!(truncated);
    }
    (input, truncated)
}
