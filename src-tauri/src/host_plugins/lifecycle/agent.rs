use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::json;

use super::{invalid, Event, HostPlugins};
use crate::acp::session_state::SessionState;
use crate::app_error::AppCommandError;
use crate::db::entities::conversation::{self, ConversationKind};
use crate::models::AgentType;
use crate::web::event_bridge::EventEmitter;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchReplacement {
    env: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TitleReplacement {
    title: String,
}

pub(crate) async fn prepare_agent_title(
    emitter: &EventEmitter,
    agent_type: AgentType,
    folder_id: Option<i32>,
    kind: ConversationKind,
    parent_conversation_id: Option<i32>,
    title: Option<String>,
) -> Result<Option<String>, AppCommandError> {
    let Some(host) = emitter.host_plugins() else {
        return Ok(title);
    };
    host.transform(
        Event::AgentCreateBefore,
        "prepare the agent",
        emitter,
        title,
        |title| {
            json!({
                "agentType": agent_type,
                "folderId": folder_id,
                "kind": kind,
                "parentConversationId": parent_conversation_id,
                "title": title,
            })
        },
        |title, source, result| {
            let bad_title = || invalid(format!("Plugin {source} returned an invalid title"));
            let replacement: TitleReplacement =
                serde_json::from_value(result).map_err(|_| bad_title())?;
            if replacement.title.trim().is_empty()
                || replacement.title.chars().count() > 200
                || replacement.title.chars().any(char::is_control)
            {
                return Err(bad_title());
            }
            *title = Some(replacement.title);
            Ok(())
        },
    )
    .await
}

pub(crate) fn observe_agent_created(emitter: &EventEmitter, agent: &conversation::Model) {
    if let Some(host) = emitter.host_plugins() {
        host.observe(
            emitter,
            Event::AgentCreated,
            json!({
                "folderId": agent.folder_id,
                "conversationId": agent.id,
                "agentType": agent.agent_type,
                "kind": agent.kind,
                "parentConversationId": agent.parent_id,
                "title": agent.title,
            }),
        );
    }
}

pub(crate) fn observe_agent_close(emitter: &EventEmitter, session: &SessionState, failed: bool) {
    let (Some(host), Some(session_id)) = (emitter.host_plugins(), session.external_id.as_ref())
    else {
        return;
    };
    host.observe(
        emitter,
        Event::AgentClosed,
        json!({
            "folderId": session.folder_id,
            "conversationId": session.conversation_id,
            "connectionId": session.connection_id,
            "agentType": session.agent_type,
            "sessionId": session_id,
            "outcome": if failed { "error" } else { "closed" },
        }),
    );
}

impl HostPlugins {
    pub(crate) async fn agent_launch_environment(
        self: &Arc<Self>,
        agent_type: AgentType,
        working_directory: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<BTreeMap<String, String>, AppCommandError> {
        self.transform(
            Event::AgentOpenBefore,
            "prepare the agent launch",
            &EventEmitter::Noop,
            BTreeMap::new(),
            |env| {
                json!({
                    "agentType": agent_type,
                    "workingDirectory": working_directory,
                    "sessionId": session_id,
                    "env": env,
                })
            },
            |env, source, result| {
                let updated: LaunchReplacement = serde_json::from_value(result).map_err(|_| {
                    invalid(format!("Plugin {source} must return {{ env }} or null"))
                })?;
                if !valid_launch_environment(&updated.env) {
                    return Err(invalid(format!(
                        "Plugin {source} returned an invalid CODEG_PLUGIN_ environment"
                    )));
                }
                *env = updated.env;
                Ok(())
            },
        )
        .await
    }
}

fn valid_launch_environment(env: &BTreeMap<String, String>) -> bool {
    env.len() <= 16
        && env.iter().all(|(name, value)| {
            name.strip_prefix("CODEG_PLUGIN_").is_some_and(|suffix| {
                !suffix.is_empty()
                    && name.len() <= 80
                    && suffix.bytes().all(|byte| {
                        byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_'
                    })
            }) && value.len() <= 1024
                && !value.chars().any(char::is_control)
        })
}
