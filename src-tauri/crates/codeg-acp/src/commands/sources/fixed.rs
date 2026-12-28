//! What is fixed to a source: who is told of before it is removed
//! ([`names`]), and set back to picking by the rules when it goes
//! ([`release`]).

use codeg_protocol::agent::{AgentInstanceId, BackgroundRule};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, ExprTrait, QueryFilter, QuerySelect,
};
use serde_json::Value;

use crate::db::entities::{
    app_metadata, assistant, automation, chat_channel, chat_channel_sender_context, personal_agent,
    work_task, work_task_settings, work_task_template,
};
use crate::db::error::DbError;
use crate::db::service::{agent_instance_service, app_metadata_service};
use crate::models::AgentPick;
use crate::personal_agent::labels;

/// The settings that name an agent and maybe a source of it, as JSON with an
/// `agent_instance` somewhere in it: a key, and `<key>:…` for one folder's.
const SETTINGS: [&str; 4] = [
    "delegation.agent_defaults",
    "commit_message_generation",
    "pr_text_generation",
    codeg_core::voice::settings::SETTINGS_KEY,
];

/// The automations, assistants and chats fixed to `id`, by name.
pub(super) async fn names<C: ConnectionTrait>(
    conn: &C,
    id: &AgentInstanceId,
) -> Result<Vec<String>, DbError> {
    let id = id.to_string();
    let mut names: Vec<String> = automation::Entity::find()
        .select_only()
        .column(automation::Column::Name)
        .filter(automation::Column::AgentInstance.eq(id.clone()))
        .filter(automation::Column::DeletedAt.is_null())
        .into_tuple()
        .all(conn)
        .await?;
    names.extend(
        assistant::Entity::find()
            .select_only()
            .column(assistant::Column::Name)
            .filter(assistant::Column::AgentInstance.eq(id.clone()))
            .filter(assistant::Column::DeletedAt.is_null())
            .into_tuple::<String>()
            .all(conn)
            .await?,
    );
    let assistants = personal_agent::Entity::find()
        .filter(
            personal_agent::Column::AgentInstance
                .eq(id.clone())
                .or(personal_agent::Column::WorkAgentInstance.eq(id.clone())),
        )
        .filter(personal_agent::Column::DeletedAt.is_null())
        .all(conn)
        .await?;
    names.extend(assistants.iter().map(labels::display_name));
    let channels: Vec<i32> = chat_channel_sender_context::Entity::find()
        .select_only()
        .column(chat_channel_sender_context::Column::ChannelId)
        .distinct()
        .filter(chat_channel_sender_context::Column::CurrentAgentInstance.eq(id))
        .into_tuple()
        .all(conn)
        .await?;
    names.extend(
        chat_channel::Entity::find()
            .select_only()
            .column(chat_channel::Column::Name)
            .filter(chat_channel::Column::Id.is_in(channels))
            .into_tuple::<String>()
            .all(conn)
            .await?,
    );
    // One name twice says nothing more.
    let mut seen = std::collections::HashSet::new();
    names.retain(|name| seen.insert(name.clone()));
    Ok(names)
}

/// Whatever is fixed to `id` picks by the rules again. Within the caller's
/// write transaction, the one that removes the source. What a conversation's
/// next message was to go to stays picked: that message says that it is gone.
pub(super) async fn release<C: ConnectionTrait>(
    txn: &C,
    id: &AgentInstanceId,
) -> Result<(), DbError> {
    let key = id.to_string();
    let none = || Expr::value(None::<String>);
    automation::Entity::update_many()
        .col_expr(automation::Column::AgentInstance, none())
        .filter(automation::Column::AgentInstance.eq(key.clone()))
        .exec(txn)
        .await?;
    // An editor holding the revision it read must not write the source back.
    assistant::Entity::update_many()
        .col_expr(assistant::Column::AgentInstance, none())
        .col_expr(
            assistant::Column::Revision,
            Expr::col(assistant::Column::Revision).add(1),
        )
        .filter(assistant::Column::AgentInstance.eq(key.clone()))
        .exec(txn)
        .await?;
    for column in [
        personal_agent::Column::AgentInstance,
        personal_agent::Column::WorkAgentInstance,
    ] {
        personal_agent::Entity::update_many()
            .col_expr(column, none())
            .col_expr(
                personal_agent::Column::Revision,
                Expr::col(personal_agent::Column::Revision).add(1),
            )
            .filter(column.eq(key.clone()))
            .exec(txn)
            .await?;
    }
    chat_channel_sender_context::Entity::update_many()
        .col_expr(
            chat_channel_sender_context::Column::CurrentAgentInstance,
            none(),
        )
        .filter(chat_channel_sender_context::Column::CurrentAgentInstance.eq(key))
        .exec(txn)
        .await?;
    release_board(txn, id).await?;
    release_settings(txn, id).await?;
    release_policy(txn, id).await
}

/// `config` with the pick `from` under `field` made `to`; `None` when it
/// holds another one.
fn repicked(config: &str, field: &str, from: &str, to: &str) -> Option<String> {
    let mut config: Value = serde_json::from_str(config).ok()?;
    let pick = config.get_mut(field).filter(|pick| pick.as_str() == Some(from))?;
    *pick = Value::String(to.to_owned());
    Some(config.to_string())
}

/// The board keeps its picks as text in its configs (`AgentPick`).
async fn release_board<C: ConnectionTrait>(
    txn: &C,
    id: &AgentInstanceId,
) -> Result<(), DbError> {
    let from = AgentPick::new(id.kind(), Some(id.clone())).to_string();
    let to = AgentPick::by_rules(id.kind()).to_string();
    let quoted = format!("\"{from}\"");
    // The rows of `$entity` whose config holds it.
    macro_rules! release_in {
        ($entity:ident, $field:literal) => {
            let rows: Vec<(i32, String)> = $entity::Entity::find()
                .select_only()
                .column($entity::Column::Id)
                .column($entity::Column::Config)
                .filter($entity::Column::Config.contains(quoted.as_str()))
                .into_tuple()
                .all(txn)
                .await?;
            for (row, config) in rows {
                let Some(config) = repicked(&config, $field, &from, &to) else {
                    continue;
                };
                $entity::Entity::update_many()
                    .col_expr($entity::Column::Config, Expr::value(config))
                    .filter($entity::Column::Id.eq(row))
                    .exec(txn)
                    .await?;
            }
        };
    }
    release_in!(work_task, "agent_type");
    release_in!(work_task_template, "agent_type");
    release_in!(work_task_settings, "default_agent_type");
    Ok(())
}

/// Take every `agent_instance` that is `id` out of `value`; whether one was.
fn forget_in(value: &mut Value, id: &str) -> bool {
    match value {
        Value::Object(map) => {
            let mut changed = map.get("agent_instance").and_then(Value::as_str) == Some(id);
            if changed {
                map.remove("agent_instance");
            }
            for value in map.values_mut() {
                changed |= forget_in(value, id);
            }
            changed
        }
        Value::Array(values) => {
            let mut changed = false;
            for value in values {
                changed |= forget_in(value, id);
            }
            changed
        }
        _ => false,
    }
}

async fn release_settings<C: ConnectionTrait>(
    txn: &C,
    id: &AgentInstanceId,
) -> Result<(), DbError> {
    let id = id.to_string();
    let rows = app_metadata::Entity::find()
        .filter(app_metadata::Column::Value.contains(format!("\"{id}\"")))
        .filter(app_metadata::Column::DeletedAt.is_null())
        .all(txn)
        .await?;
    for row in rows {
        let ours = SETTINGS.iter().any(|key| {
            row.key
                .strip_prefix(key)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
        });
        let Some(mut value) = ours
            .then(|| serde_json::from_str::<Value>(&row.value).ok())
            .flatten()
        else {
            continue;
        };
        if forget_in(&mut value, &id) {
            app_metadata_service::upsert_value(txn, &row.key, &value.to_string()).await?;
        }
    }
    Ok(())
}

/// "Subagents and background work: always this one" is the default again.
async fn release_policy<C: ConnectionTrait>(
    txn: &C,
    id: &AgentInstanceId,
) -> Result<(), DbError> {
    let mut policy = agent_instance_service::policy_of(txn, id.kind()).await?;
    let fixed = matches!(&policy.background, BackgroundRule::Fixed { instance } if instance == id);
    if !fixed {
        return Ok(());
    }
    policy.background = BackgroundRule::default();
    agent_instance_service::set_policy(txn, id.kind(), &policy).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_pick_in_its_field_changes() {
        let config = r#"{"agent_type":"codex@work","display_text":"use \"codex@work\""}"#;
        let changed = repicked(config, "agent_type", "codex@work", "codex").unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&changed).unwrap(),
            json!({ "agent_type": "codex", "display_text": "use \"codex@work\"" })
        );
        for other in [
            r#"{"agent_type":"codex@home"}"#,
            r#"{"display_text":"codex@work"}"#,
            "not json",
        ] {
            assert_eq!(repicked(other, "agent_type", "codex@work", "codex"), None);
        }
    }

    #[test]
    fn a_setting_forgets_the_source_wherever_it_names_it() {
        let mut value = json!({
            "polish": { "agent": { "agent_type": "codex", "agent_instance": "codex@work" } },
            "codex": { "agent_instance": "codex@work", "mode_id": "auto" },
            "other": { "agent_instance": "codex@home" },
            "note": "codex@work",
        });
        assert!(forget_in(&mut value, "codex@work"));
        assert_eq!(
            value,
            json!({
                "polish": { "agent": { "agent_type": "codex" } },
                "codex": { "mode_id": "auto" },
                "other": { "agent_instance": "codex@home" },
                "note": "codex@work",
            })
        );
        assert!(!forget_in(&mut value, "codex@work"));
    }
}
