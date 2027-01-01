use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use codeg_acp::sources::before::before_open;
use codeg_acp::sources::picker::{PickFor, PickRequest};
use codeg_acp::sources::{start, stops};
use codeg_protocol::agent::{AgentInstanceId, NoSource, PickOutcome, ResolvedLaunch};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use tokio::sync::Mutex;

use super::i18n::{self, Lang};
use super::manager::ChatChannelManager;
use super::session_bridge::{ActiveSession, SessionBridge};
use super::session_event_subscriber::move_route;
use super::types::{
    ButtonStyle, ChannelMessageTarget, InteractiveMessage, MessageButton, MessageLevel, RichMessage,
};
use crate::acp::current_connection::Settled;
use crate::acp::error::AcpError;
use crate::acp::manager::ConnectionManager;
use crate::acp::registry::all_acp_agents;
use crate::acp::types::{PermissionAnswerOrigin, PermissionOptionInfo, PromptInputBlock};
use crate::db::entities::{chat_channel_thread_binding, conversation};
use crate::db::error::DbError;
use crate::db::service::{
    conversation_service, conversation_source_service, folder_service, sender_context_service,
    thread_binding_service,
};
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::models::conversation::DbConversationSummary;
use crate::models::AgentPick;
use crate::web::event_bridge::EventEmitter;

pub struct FollowupRequest<'a> {
    pub db: &'a DatabaseConnection,
    pub text: &'a str,
    pub channel_id: i32,
    pub sender_id: &'a str,
    pub target: &'a ChannelMessageTarget,
    pub conn_mgr: &'a ConnectionManager,
    pub emitter: &'a EventEmitter,
    pub bridge: &'a Arc<Mutex<SessionBridge>>,
    pub data_dir: &'a Path,
    pub lang: Lang,
    pub prefix: &'a str,
}

pub struct CommandMessageResult {
    pub message: RichMessage,
    pub response_target: ChannelMessageTarget,
    pub extra_responses: Vec<(RichMessage, ChannelMessageTarget)>,
    pub post_action: Option<CommandPostAction>,
}

impl CommandMessageResult {
    fn current_target(message: RichMessage, target: &ChannelMessageTarget) -> Self {
        Self {
            message,
            response_target: target.clone(),
            extra_responses: Vec::new(),
            post_action: None,
        }
    }
}

pub enum CommandPostAction {
    SendLinkedPrompt {
        connection_id: String,
        folder_id: i32,
        conversation_id: i32,
        text: String,
        channel_id: i32,
        sender_id: String,
        response_target: ChannelMessageTarget,
        lang: Lang,
    },
}

pub enum SessionCommandMessage {
    Rich(RichMessage),
    Interactive(InteractiveMessage),
}

impl From<RichMessage> for SessionCommandMessage {
    fn from(message: RichMessage) -> Self {
        Self::Rich(message)
    }
}

struct CommandSessionRef {
    connection_id: String,
    binding_id: Option<i32>,
}

// ── /folder ──

pub async fn handle_folder(
    db: &DatabaseConnection,
    emitter: &EventEmitter,
    args: &str,
    channel_id: i32,
    sender_id: &str,
    lang: Lang,
    prefix: &str,
) -> RichMessage {
    if args.is_empty() {
        return list_folders(db, channel_id, sender_id, lang, prefix).await;
    }

    // Try parse as index (1-based)
    if let Ok(idx) = args.parse::<usize>() {
        return select_folder_by_index(db, idx, channel_id, sender_id, lang, prefix).await;
    }

    // Treat as path
    select_folder_by_path(db, emitter, args, channel_id, sender_id, lang).await
}

pub async fn handle_folder_picker(
    db: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    lang: Lang,
    prefix: &str,
) -> SessionCommandMessage {
    let folders = match folder_service::list_folders(db).await {
        Ok(f) => f,
        Err(e) => {
            return RichMessage::error(format!("{}{e}", i18n::failed_to_list_folders_label(lang)))
                .into();
        }
    };

    if folders.is_empty() {
        return RichMessage::info(i18n::no_folders_found(lang))
            .with_title(i18n::folder_title(lang))
            .into();
    }

    let ctx = sender_context_service::get_or_create(db, channel_id, sender_id)
        .await
        .ok();

    let mut body = String::new();
    let mut buttons = Vec::new();
    for (i, f) in folders.iter().take(10).enumerate() {
        let current = ctx
            .as_ref()
            .and_then(|c| c.current_folder_id)
            .map(|id| id == f.id)
            .unwrap_or(false);
        let marker = if current { " [*]" } else { "" };
        body.push_str(&format!("{}. {}{} ({})\n", i + 1, f.name, marker, f.path));
        buttons.push(MessageButton {
            id: format!("cfg:folder:{}", f.id),
            label: truncate_button_label(&format!("{}. {}", i + 1, f.name), 40),
            style: ButtonStyle::Default,
        });
    }

    body.push_str(&format!("\n{}", i18n::folder_select_hint(lang, prefix)));

    SessionCommandMessage::Interactive(InteractiveMessage {
        base: RichMessage::info(body.trim_end()).with_title(i18n::folder_title(lang)),
        buttons,
        callback_context: serde_json::json!({ "kind": "folder" }),
    })
}

async fn list_folders(
    db: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    lang: Lang,
    prefix: &str,
) -> RichMessage {
    let folders = match folder_service::list_folders(db).await {
        Ok(f) => f,
        Err(e) => {
            return RichMessage::error(format!("{}{e}", i18n::failed_to_list_folders_label(lang)));
        }
    };

    if folders.is_empty() {
        return RichMessage::info(i18n::no_folders_found(lang))
            .with_title(i18n::folder_title(lang));
    }

    let ctx = sender_context_service::get_or_create(db, channel_id, sender_id)
        .await
        .ok();

    let mut body = String::new();
    for (i, f) in folders.iter().take(10).enumerate() {
        let current = ctx
            .as_ref()
            .and_then(|c| c.current_folder_id)
            .map(|id| id == f.id)
            .unwrap_or(false);
        let marker = if current { " [*]" } else { "" };
        body.push_str(&format!("{}. {}{} ({})\n", i + 1, f.name, marker, f.path));
    }

    body.push_str(&format!("\n{}", i18n::folder_select_hint(lang, prefix)));

    RichMessage::info(body.trim_end()).with_title(i18n::folder_title(lang))
}

async fn select_folder_by_index(
    db: &DatabaseConnection,
    idx: usize,
    channel_id: i32,
    sender_id: &str,
    lang: Lang,
    prefix: &str,
) -> RichMessage {
    if idx == 0 {
        return RichMessage::info(i18n::index_starts_from_one(lang));
    }

    let folders = match folder_service::list_folders(db).await {
        Ok(f) => f,
        Err(e) => {
            return RichMessage::error(format!("{}{e}", i18n::failed_to_list_folders_label(lang)));
        }
    };

    let Some(folder) = folders.get(idx - 1) else {
        return RichMessage::info(i18n::folder_index_out_of_range(lang, prefix));
    };

    let _ = sender_context_service::update_folder(db, channel_id, sender_id, Some(folder.id)).await;

    RichMessage::info(format!("{} ({})", folder.name, folder.path))
        .with_title(i18n::folder_selected_title(lang))
}

async fn select_folder_by_id(
    db: &DatabaseConnection,
    folder_id: i32,
    channel_id: i32,
    sender_id: &str,
    lang: Lang,
) -> RichMessage {
    let folder = match folder_service::get_folder_by_id(db, folder_id).await {
        Ok(Some(folder)) => folder,
        _ => {
            return RichMessage::info(i18n::folder_not_found(lang));
        }
    };

    let _ = sender_context_service::update_folder(db, channel_id, sender_id, Some(folder.id)).await;

    RichMessage::info(format!("{} ({})", folder.name, folder.path))
        .with_title(i18n::folder_selected_title(lang))
}

async fn select_folder_by_path(
    db: &DatabaseConnection,
    emitter: &EventEmitter,
    path: &str,
    channel_id: i32,
    sender_id: &str,
    lang: Lang,
) -> RichMessage {
    let entry = match folder_service::add_folder(db, path).await {
        Ok(e) => e,
        Err(e) => {
            return RichMessage::error(format!("{}{e}", i18n::failed_to_add_folder_label(lang)));
        }
    };

    if let Ok(Some(detail)) = folder_service::get_folder_by_id(db, entry.id).await {
        crate::commands::folders::emit_folder_upsert(emitter, detail);
    }

    let _ = sender_context_service::update_folder(db, channel_id, sender_id, Some(entry.id)).await;

    RichMessage::info(format!("{} ({})", entry.name, entry.path))
        .with_title(i18n::folder_selected_title(lang))
}

// ── /agent ──

pub async fn handle_agent(
    db: &DatabaseConnection,
    args: &str,
    channel_id: i32,
    sender_id: &str,
    lang: Lang,
    prefix: &str,
) -> RichMessage {
    if args.is_empty() {
        return list_agents(db, channel_id, sender_id, lang, prefix).await;
    }

    // Try parse as index
    if let Ok(idx) = args.parse::<usize>() {
        return select_agent_by_index(db, idx, channel_id, sender_id, lang, prefix).await;
    }

    // Try parse as agent type name
    select_agent_by_name(db, args, channel_id, sender_id, lang).await
}

pub async fn handle_agent_picker(
    db: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    lang: Lang,
    prefix: &str,
) -> SessionCommandMessage {
    let agents = all_acp_agents();
    let ctx = sender_context_service::get_or_create(db, channel_id, sender_id)
        .await
        .ok();

    let mut body = String::new();
    let mut buttons = Vec::new();
    for (i, at) in agents.iter().enumerate() {
        let at_str = agent_type_to_string(*at);
        let current = ctx
            .as_ref()
            .and_then(|c| c.current_agent_type.as_deref())
            .map(|s| s == at_str)
            .unwrap_or(false);
        let marker = if current { " [*]" } else { "" };
        body.push_str(&format!("{}. {}{}\n", i + 1, at, marker));
        buttons.push(MessageButton {
            id: format!("cfg:agent:{at_str}"),
            label: truncate_button_label(&at.to_string(), 40),
            style: ButtonStyle::Default,
        });
    }

    body.push_str(&format!("\n{}", i18n::agent_select_hint(lang, prefix)));

    SessionCommandMessage::Interactive(InteractiveMessage {
        base: RichMessage::info(body.trim_end()).with_title(i18n::agent_title(lang)),
        buttons,
        callback_context: serde_json::json!({ "kind": "agent" }),
    })
}

async fn list_agents(
    db: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    lang: Lang,
    prefix: &str,
) -> RichMessage {
    let agents = all_acp_agents();
    let ctx = sender_context_service::get_or_create(db, channel_id, sender_id)
        .await
        .ok();

    let mut body = String::new();
    for (i, at) in agents.iter().enumerate() {
        let at_str = agent_type_to_string(*at);
        let current = ctx
            .as_ref()
            .and_then(|c| c.current_agent_type.as_deref())
            .map(|s| s == at_str)
            .unwrap_or(false);
        let marker = if current { " [*]" } else { "" };
        body.push_str(&format!("{}. {}{}\n", i + 1, at, marker));
    }

    body.push_str(&format!("\n{}", i18n::agent_select_hint(lang, prefix)));

    RichMessage::info(body.trim_end()).with_title(i18n::agent_title(lang))
}

async fn select_agent_by_index(
    db: &DatabaseConnection,
    idx: usize,
    channel_id: i32,
    sender_id: &str,
    lang: Lang,
    prefix: &str,
) -> RichMessage {
    let agents = all_acp_agents();
    if idx == 0 || idx > agents.len() {
        return RichMessage::info(i18n::agent_index_out_of_range(lang, prefix));
    }

    let at = agents[idx - 1];
    let pick = AgentPick::by_rules(at);
    let _ = sender_context_service::update_agent(db, channel_id, sender_id, Some(&pick)).await;

    RichMessage::info(at.to_string()).with_title(i18n::agent_selected_title(lang))
}

async fn select_agent_by_name(
    db: &DatabaseConnection,
    name: &str,
    channel_id: i32,
    sender_id: &str,
    lang: Lang,
) -> RichMessage {
    let at = match parse_agent_type(name) {
        Some(a) => a,
        None => {
            return RichMessage::info(format!("{}{}", i18n::unknown_agent_label(lang), name));
        }
    };

    let pick = AgentPick::by_rules(at);
    let _ = sender_context_service::update_agent(db, channel_id, sender_id, Some(&pick)).await;

    RichMessage::info(at.to_string()).with_title(i18n::agent_selected_title(lang))
}

pub async fn handle_callback(
    db: &DatabaseConnection,
    data: &str,
    channel_id: i32,
    sender_id: &str,
    lang: Lang,
    prefix: &str,
) -> RichMessage {
    if let Some(folder_id) = data.strip_prefix("cfg:folder:") {
        let Ok(folder_id) = folder_id.parse::<i32>() else {
            return RichMessage::info(callback_expired_or_invalid(lang, prefix));
        };
        return select_folder_by_id(db, folder_id, channel_id, sender_id, lang).await;
    }

    if let Some(agent) = data.strip_prefix("cfg:agent:") {
        return select_agent_by_name(db, agent, channel_id, sender_id, lang).await;
    }

    RichMessage::info(callback_expired_or_invalid(lang, prefix))
}

// ── /task ──

#[allow(clippy::too_many_arguments)]
pub async fn handle_task(
    db: &DatabaseConnection,
    task_description: &str,
    channel_id: i32,
    sender_id: &str,
    target: &ChannelMessageTarget,
    manager: &ChatChannelManager,
    conn_mgr: &ConnectionManager,
    emitter: &EventEmitter,
    bridge: &Arc<Mutex<SessionBridge>>,
    lang: Lang,
    prefix: &str,
    data_dir: &Path,
) -> CommandMessageResult {
    if task_description.is_empty() {
        return CommandMessageResult::current_target(
            RichMessage::info(i18n::task_usage(lang, prefix)),
            target,
        );
    }

    if has_active_topic_session(db, bridge, target).await {
        return CommandMessageResult::current_target(
            RichMessage::info(topic_has_active_session(lang, prefix)),
            target,
        );
    }

    // 1. Load sender context
    let ctx = match sender_context_service::get_or_create(db, channel_id, sender_id).await {
        Ok(c) => c,
        Err(e) => {
            return CommandMessageResult::current_target(
                RichMessage::error(format!("{}{e}", i18n::failed_to_load_context_label(lang))),
                target,
            );
        }
    };

    let folder_id = match ctx.current_folder_id {
        Some(id) => id,
        None => {
            return CommandMessageResult::current_target(
                RichMessage::info(i18n::no_folder_selected(lang, prefix)),
                target,
            );
        }
    };

    // 2. Get folder info
    let folder = match folder_service::get_folder_by_id(db, folder_id).await {
        Ok(Some(f)) => f,
        _ => {
            return CommandMessageResult::current_target(
                RichMessage::info(i18n::folder_not_found_with_hint(lang, prefix)),
                target,
            );
        }
    };

    // 3. Resolve agent type
    let agent_type = match resolve_agent_type(&ctx.current_agent_type, &folder.default_agent_type) {
        Some(at) => at,
        None => {
            return CommandMessageResult::current_target(
                RichMessage::info(i18n::no_agent_selected(lang, prefix)),
                target,
            );
        }
    };

    let pick = chat_session_pick(sender_context_service::current_agent(&ctx), agent_type);
    let request = PickRequest {
        kind: agent_type,
        folder_id: Some(folder_id),
        for_whom: PickFor::Background,
        fixed: pick.fixed.as_ref(),
    };
    let app_db = AppDatabase { conn: db.clone() };
    let picked = match start::pick(&app_db, data_dir, request).await {
        Ok(PickOutcome::Picked(picked)) => picked,
        Ok(outcome) => {
            let why = no_source_message(db, lang, agent_type, &outcome).await;
            return CommandMessageResult::current_target(RichMessage::error(why), target);
        }
        Err(e) => {
            return CommandMessageResult::current_target(
                RichMessage::error(format!("{}{e}", i18n::failed_to_start_agent_label(lang))),
                target,
            );
        }
    };
    let instance = picked.instance;
    let launch = match resolve_chat_launch(db, &instance, None, data_dir).await {
        Ok(launch) => launch,
        Err(e) => {
            return CommandMessageResult::current_target(
                RichMessage::error(format!("{}{e}", i18n::failed_to_start_agent_label(lang))),
                target,
            );
        }
    };

    let mut session_target = target.clone();
    if target.is_telegram_general_topic() {
        match manager
            .create_thread(channel_id, &truncate_topic_title(task_description))
            .await
        {
            Ok(created) => {
                session_target = created;
            }
            Err(e) => {
                return CommandMessageResult::current_target(
                    RichMessage::error(topic_create_failed(lang, &e.to_string())),
                    target,
                );
            }
        }
    }

    // 4. Create conversation record (extensions hear of it as a new
    // conversation from this chat channel), on the source it runs on: it is
    // resumed there.
    let conv = match crate::commands::conversation_ops::create_chat_channel_conversation_core(
        db,
        folder_id,
        agent_type,
        Some(&instance),
        Some(truncate_title(task_description)),
        folder.git_branch.clone(),
    )
    .await
    {
        Ok(c) => c,
        Err(e) => {
            return CommandMessageResult::current_target(
                RichMessage::error(format!(
                    "{}{e}",
                    i18n::failed_to_create_conversation_label(lang)
                )),
                target,
            );
        }
    };

    if let Err(e) =
        conversation_source_service::set_reason(db, conv.id, Some(&picked.reason)).await
    {
        tracing::warn!(
            "[chat-channel] could not keep why conversation {} is on its connection: {e}",
            conv.id
        );
    }

    // 5. Spawn ACP agent
    let owner_label = owner_label_for(channel_id, sender_id, &session_target);
    let connection_id = match conn_mgr
        .spawn_agent(
            crate::acp::ext_launch::LaunchPurpose::Session,
            instance,
            Some(folder.path.clone()),
            None,
            launch,
            owner_label,
            emitter.clone(),
            None,
            BTreeMap::new(),
        )
        .await
    {
        Ok(id) => id,
        Err(e) => {
            // Clean up the conversation record
            let _ = conversation_service::fail_turn(db, conv.id).await;
            return CommandMessageResult::current_target(
                RichMessage::error(format!("{}{e}", i18n::failed_to_start_agent_label(lang))),
                target,
            );
        }
    };

    if session_target.is_telegram_forum_topic() {
        if let Err(e) = thread_binding_service::upsert_for_target(
            db,
            &session_target,
            "telegram",
            conv.id,
            Some(connection_id.clone()),
            sender_id,
            conv.title.clone(),
        )
        .await
        {
            let _ = conn_mgr.cancel(db, &connection_id).await;
            let _ = conversation_service::fail_turn(db, conv.id).await;
            return CommandMessageResult::current_target(
                RichMessage::error(format!("Failed to bind topic: {e}")),
                target,
            );
        }
        if let Some(title) = conv.title.as_deref() {
            manager.sync_conversation_title(db, conv.id, title).await;
        }
    }

    // 6. Register in bridge (prompt will be sent after SessionStarted event)
    {
        let session = ActiveSession::new(
            channel_id,
            sender_id.to_string(),
            session_target.clone(),
            conv.id,
            connection_id.clone(),
            agent_type,
        );
        bridge.lock().await.register(connection_id.clone(), session);
    }

    // 7. Update sender context only for legacy non-topic routing.
    if !session_target.is_telegram_forum_topic() {
        let _ = sender_context_service::update_session(
            db,
            channel_id,
            sender_id,
            Some(conv.id),
            Some(connection_id.clone()),
        )
        .await;
    }

    let started_message =
        RichMessage::info(format!("[{}] #{} @ {}", agent_type, conv.id, folder.name,))
            .with_title(i18n::task_started_title(lang));
    let extra_responses = if target.is_telegram_general_topic() && session_target != *target {
        vec![(
            general_topic_task_created_message(lang, agent_type, conv.id, &folder.name),
            target.clone(),
        )]
    } else {
        Vec::new()
    };

    CommandMessageResult {
        message: started_message,
        response_target: session_target.clone(),
        extra_responses,
        post_action: Some(CommandPostAction::SendLinkedPrompt {
            connection_id,
            folder_id,
            conversation_id: conv.id,
            text: task_description.to_string(),
            channel_id,
            sender_id: sender_id.to_string(),
            response_target: session_target,
            lang,
        }),
    }
}

pub async fn handle_post_action(
    action: CommandPostAction,
    db: &DatabaseConnection,
    conn_mgr: &ConnectionManager,
    bridge: &Arc<Mutex<SessionBridge>>,
    emitter: &EventEmitter,
) -> Option<(RichMessage, ChannelMessageTarget)> {
    match action {
        CommandPostAction::SendLinkedPrompt {
            connection_id,
            folder_id,
            conversation_id,
            text,
            channel_id,
            sender_id,
            response_target,
            lang,
        } => {
            if let Err(e) = send_chat_prompt_linked(
                db,
                conn_mgr,
                &connection_id,
                folder_id,
                conversation_id,
                &text,
            )
            .await
            {
                // Somebody else was quicker in the new conversation. Their turn
                // goes on, and the user sends the task again, as a message.
                if matches!(e, AcpError::TurnInProgress) {
                    let busy = RichMessage::info(i18n::agent_busy_retry(lang).to_string());
                    return Some((busy, response_target));
                }
                // Refused by an extension: whether the session `/task` started
                // for this prompt is still untouched, read before the teardown.
                let unused = if matches!(e, AcpError::PromptDenied(_)) {
                    unused_session(conn_mgr, &connection_id).await
                } else {
                    None
                };
                bridge.lock().await.remove(&connection_id);
                if response_target.is_telegram_forum_topic() {
                    if let Ok(Some(binding)) =
                        thread_binding_service::get_by_target(db, &response_target).await
                    {
                        let _ = thread_binding_service::clear_connection(db, binding.id).await;
                    }
                } else {
                    let _ = sender_context_service::clear_session(db, channel_id, &sender_id).await;
                }
                if !matches!(e, AcpError::PromptDenied(_)) {
                    // Before the stop below, which the row would take for the
                    // user's.
                    let _ = conversation_service::fail_turn(db, conversation_id).await;
                    crate::commands::conversations::emit_conversation_upsert(
                        emitter,
                        db,
                        conversation_id,
                    )
                    .await;
                }
                let _ = conn_mgr.cancel(db, &connection_id).await;
                // Refused by an extension before anything changed (plan §7.3):
                // while nothing else used its session, the row `/task` created
                // for this prompt holds nothing, so it goes rather than staying
                // behind as an empty cancelled task, and so does the topic's
                // binding to it (the topic then asks for a new `/task`, as an
                // unbound one does). Otherwise it is cancelled, as before.
                if let AcpError::PromptDenied(reason) = &e {
                    // Checked again after the teardown's awaits: a send that
                    // took the session meanwhile keeps the row.
                    let still = match unused {
                        Some(_) => unused_session(conn_mgr, &connection_id).await,
                        None => None,
                    };
                    let discarded = match unused.filter(|before| still.as_ref() == Some(before)) {
                        Some(own_session) => {
                            crate::commands::conversations::discard_refused_conversation(
                                emitter,
                                db,
                                conversation_id,
                                own_session.as_deref(),
                            )
                            .await
                        }
                        None => false,
                    };
                    if !discarded {
                        let _ = conversation_service::update_status(
                            db,
                            conversation_id,
                            conversation::ConversationStatus::Cancelled,
                        )
                        .await;
                    } else if response_target.is_telegram_forum_topic() {
                        if let Ok(Some(binding)) =
                            thread_binding_service::get_by_target(db, &response_target).await
                        {
                            if binding.conversation_id == conversation_id {
                                let _ =
                                    chat_channel_thread_binding::Entity::delete_by_id(binding.id)
                                        .exec(db)
                                        .await;
                            }
                        }
                    }
                    return Some((prompt_denied_message(lang, reason), response_target));
                }
                return Some((
                    RichMessage::error(format!(
                        "{}{}",
                        i18n::failed_to_send_message_label(lang),
                        e
                    )),
                    response_target,
                ));
            }
            None
        }
    }
}

// ── /sessions ──

pub async fn handle_sessions(
    db: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    target: &ChannelMessageTarget,
    lang: Lang,
    prefix: &str,
) -> RichMessage {
    let ctx = match sender_context_service::get_or_create(db, channel_id, sender_id).await {
        Ok(c) => c,
        Err(e) => {
            return RichMessage::error(format!("{}{e}", i18n::failed_to_load_context_label(lang)));
        }
    };

    let topic_conversation_id = if target.is_telegram_forum_topic() {
        thread_binding_service::get_by_target(db, target)
            .await
            .ok()
            .flatten()
            .map(|b| b.conversation_id)
    } else {
        None
    };
    let current_conversation_id =
        if target.is_telegram_forum_topic() || target.is_telegram_general_topic() {
            topic_conversation_id
        } else {
            ctx.current_conversation_id
        };

    let folder_id = match ctx.current_folder_id {
        Some(id) => id,
        None => {
            return RichMessage::info(i18n::no_folder_selected(lang, prefix));
        }
    };

    let folder = match folder_service::get_folder_by_id(db, folder_id).await {
        Ok(Some(f)) => f,
        _ => {
            return RichMessage::info(i18n::folder_not_found(lang));
        }
    };

    let convs = match conversation_service::list_by_folder(
        db,
        folder_id,
        None,
        None,
        None,
        Some("in_progress".to_string()),
    )
    .await
    {
        Ok(c) => c,
        Err(e) => {
            return RichMessage::error(format!("{}{e}", i18n::failed_to_list_sessions_label(lang)));
        }
    };

    if convs.is_empty() {
        return RichMessage::info(i18n::no_active_sessions_in_folder(lang)).with_title(format!(
            "{} - {}",
            i18n::sessions_title(lang),
            folder.name
        ));
    }

    let mut body = String::new();
    for (i, c) in convs.iter().take(10).enumerate() {
        let title = c.title.as_deref().unwrap_or("(untitled)");
        let current = current_conversation_id
            .map(|id| id == c.id)
            .unwrap_or(false);
        let marker = if current { " [*]" } else { "" };
        body.push_str(&format!(
            "{}. [{}] {} (#{}){}  \n",
            i + 1,
            c.agent_type,
            title,
            c.id,
            marker,
        ));
    }

    body.push_str(&format!("\n{}", i18n::sessions_resume_hint(lang, prefix)));

    RichMessage::info(body.trim_end()).with_title(format!(
        "{} - {}",
        i18n::sessions_title(lang),
        folder.name
    ))
}

// ── /resume ──

#[allow(clippy::too_many_arguments)]
pub async fn handle_resume(
    db: &DatabaseConnection,
    args: &str,
    channel_id: i32,
    sender_id: &str,
    target: &ChannelMessageTarget,
    manager: &ChatChannelManager,
    conn_mgr: &ConnectionManager,
    emitter: &EventEmitter,
    bridge: &Arc<Mutex<SessionBridge>>,
    lang: Lang,
    prefix: &str,
    data_dir: &Path,
) -> RichMessage {
    if args.is_empty() {
        return list_recent_sessions(db, lang, prefix).await;
    }

    let conversation_id: i32 = match args.parse() {
        Ok(id) => id,
        Err(_) => {
            return list_recent_sessions(db, lang, prefix).await;
        }
    };

    if target.is_telegram_general_topic() {
        return RichMessage::info(no_topic_session_use_task_or_resume(lang, prefix));
    }

    let conv = match conversation_service::get_by_id(db, conversation_id).await {
        Ok(c) => c,
        Err(_) => {
            return RichMessage::info(i18n::conversation_not_found(lang));
        }
    };

    if has_active_topic_session(db, bridge, target).await {
        return RichMessage::info(topic_has_active_session(lang, prefix));
    }

    let folder = match folder_service::get_folder_by_id(db, conv.folder_id).await {
        Ok(Some(f)) => f,
        _ => {
            return RichMessage::info(i18n::folder_not_found(lang));
        }
    };

    let owner_label = owner_label_for(channel_id, sender_id, target);
    let opened = open_conversation(
        db,
        &conv,
        folder.path.clone(),
        owner_label,
        conn_mgr,
        emitter,
        data_dir,
    );
    let OpenOn {
        connection_id,
        agent_type,
        ..
    } = match opened.await {
        Ok(on) => on,
        Err(e) => {
            return RichMessage::error(format!("{}{e}", i18n::failed_to_start_agent_label(lang)));
        }
    };

    // Register in bridge (no pending prompt for resume)
    {
        let session = ActiveSession::new(
            channel_id,
            sender_id.to_string(),
            target.clone(),
            conv.id,
            connection_id.clone(),
            agent_type,
        );
        bridge.lock().await.register(connection_id.clone(), session);
    }

    if target.is_telegram_forum_topic() {
        if let Err(e) = thread_binding_service::upsert_for_target(
            db,
            target,
            "telegram",
            conv.id,
            Some(connection_id.clone()),
            sender_id,
            conv.title.clone(),
        )
        .await
        {
            let _ = conn_mgr.cancel(db, &connection_id).await;
            bridge.lock().await.remove(&connection_id);
            return RichMessage::error(format!("Failed to bind topic: {e}"));
        }
        if let Some(title) = conv.title.as_deref() {
            manager.sync_conversation_title(db, conv.id, title).await;
        }
    }

    // Update sender context only for legacy non-topic routing.
    if !target.is_telegram_forum_topic() {
        let _ = sender_context_service::update_session(
            db,
            channel_id,
            sender_id,
            Some(conv.id),
            Some(connection_id),
        )
        .await;
    }
    let _ = sender_context_service::update_folder(db, channel_id, sender_id, Some(conv.folder_id))
        .await;

    let title = conv.title.as_deref().unwrap_or("(untitled)");
    RichMessage::info(format!(
        "[{}] #{} {} @ {}",
        agent_type, conv.id, title, folder.name,
    ))
    .with_title(i18n::session_resumed_title(lang))
}

// ── /cancel ──

pub async fn handle_cancel(
    db: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    target: &ChannelMessageTarget,
    conn_mgr: &ConnectionManager,
    bridge: &Arc<Mutex<SessionBridge>>,
    lang: Lang,
) -> RichMessage {
    let current = match current_conversation(db, channel_id, sender_id, target).await {
        Ok(current) => current,
        Err(e) => {
            return RichMessage::error(format!("{}{e}", i18n::failed_to_load_context_label(lang)));
        }
    };

    let mut open = None;
    let mut anothers = false;
    if let Some(id) = current {
        let on = match conversation_service::get_by_id(db, id).await {
            Ok(conv) => open_connection(db, &conv, conn_mgr).await.ok().flatten(),
            Err(_) => None,
        };
        let bridge = bridge.lock().await;
        open = match on.map(|on| (on.connection_id, on.agent_type)) {
            // The turn there is another chat's to stop; this one only leaves.
            Some((on, _)) if bridge.is_anothers(&on, id, target, sender_id) => {
                anothers = true;
                None
            }
            Some(on) => Some(on),
            // What the chat is bound to can be one the conversation has left.
            None => bridge.connection_in(id, target, sender_id).and_then(|on| {
                let kind = bridge.get(&on)?.agent_type;
                Some((on, kind))
            }),
        };
    }

    // The agents it started may work on though its own session is closed. A
    // plain cancel of the turn leaves them at work; `/cancel` also unbinds the
    // conversation from the channel, so they stop with it.
    let mut ended_agents = false;
    if let (Some(collab), Some(id)) = (conn_mgr.collab(), current.filter(|_| !anothers)) {
        if collab.holds_open(id).await {
            collab.work_is_over(id).await;
            ended_agents = true;
        }
    }

    if let (Some(conversation_id), Some((connection_id, kind))) = (current, &open) {
        // Cancel the ACP connection (also CAS-updates the row to Cancelled and
        // emits ConversationStatusChanged when the row is still InProgress).
        let stopped = conn_mgr.stop_work(db, connection_id).await;
        if stopped.is_err() {
            // It waits without a connection: nothing is to go on with it.
            stops::moved_on(conversation_id).await;
        }

        // Remove from bridge
        let mut bridge = bridge.lock().await;
        if let Some(bound) = bridge.connection_in(conversation_id, target, sender_id) {
            bridge.remove(&bound);
        }
        bridge.remove(connection_id);
        drop(bridge);

        // One that is gone, or that the task's message hasn't reached yet, wrote
        // nothing.
        let linked = match conn_mgr.get_state(connection_id).await {
            Some(state) => state.read().await.conversation_id == Some(conversation_id),
            None => false,
        };
        if stopped.is_err() || !linked {
            let _ = conn_mgr
                .settle_status(db, conversation_id, connection_id, *kind, Settled::Stopped)
                .await;
        }
    }

    // Clear session from context
    if target.is_telegram_forum_topic() {
        if let Ok(Some(binding)) = thread_binding_service::get_by_target(db, target).await {
            let _ = thread_binding_service::clear_connection(db, binding.id).await;
        }
    } else {
        let _ = sender_context_service::clear_session(db, channel_id, sender_id).await;
    }

    if open.is_none() && !ended_agents {
        return RichMessage::info(i18n::no_active_session_to_cancel(lang));
    }
    RichMessage::info(i18n::task_cancelled_body(lang)).with_title(i18n::task_cancelled_title(lang))
}

// ── /approve, /deny ──

/// An IM `/approve` or `/deny` whose answer the connection has taken and
/// will settle. [`Self::finish`] waits for the settlement, then does what
/// depends on it and builds the reply.
///
/// The command dispatcher serves every channel and sender from one loop, so
/// it runs [`Self::finish`] on a task of its own: a connection busy awaiting
/// an agent RPC must not hold up everyone else's commands.
pub struct SubmittedPermissionResponse {
    pending: crate::acp::ext_permission::PendingSettlement,
    approve: bool,
    always: bool,
    channel_id: i32,
    sender_id: String,
    tool_description: String,
    lang: Lang,
}

/// What [`submit_permission_response`] did.
pub enum PermissionResponseStep {
    /// Nothing was sent to a connection; this is the reply.
    Replied(RichMessage),
    /// The answer was handed to the connection, in command order.
    Submitted(SubmittedPermissionResponse),
}

/// The first half of [`handle_permission_response`]: finds the pending
/// request, picks the one-time option and hands the answer to the
/// connection, without waiting for it to settle. Run it in the dispatcher's
/// own loop, so answers reach their connections in the order the commands
/// came in.
#[allow(clippy::too_many_arguments)]
pub async fn submit_permission_response(
    approve: bool,
    always: bool,
    db: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    target: &ChannelMessageTarget,
    conn_mgr: &ConnectionManager,
    bridge: &Arc<Mutex<SessionBridge>>,
    lang: Lang,
) -> PermissionResponseStep {
    let session_ref = match command_session_ref(db, bridge, channel_id, sender_id, target).await {
        Ok(Some(s)) => s,
        Ok(None) => {
            return PermissionResponseStep::Replied(RichMessage::info(i18n::no_active_session(
                lang,
            )));
        }
        Err(e) => {
            return PermissionResponseStep::Replied(RichMessage::error(format!(
                "{}{e}",
                i18n::failed_to_load_context_label(lang)
            )));
        }
    };

    let (pending, option_id) = {
        let mut bridge_guard = bridge.lock().await;
        let session = match bridge_guard.get_mut(&session_ref.connection_id) {
            Some(s) => s,
            None => {
                if let Some(binding_id) = session_ref.binding_id {
                    let _ = thread_binding_service::clear_connection(db, binding_id).await;
                }
                return PermissionResponseStep::Replied(RichMessage::info(
                    i18n::no_active_session_found(lang),
                ));
            }
        };
        let Some(pending) = session.permission_pending.take() else {
            return PermissionResponseStep::Replied(RichMessage::info(
                i18n::no_pending_permission(lang),
            ));
        };
        // A one-time answer, found by kind: see `allow_once_in`.
        let option = if approve {
            PermissionOptionInfo::allow_once_in(&pending.options)
        } else {
            PermissionOptionInfo::reject_once_in(&pending.options)
        };
        let Some(option_id) = option.map(|o| o.option_id.clone()) else {
            // Left waiting, for the card in codeg or the other command.
            session.permission_pending = Some(pending);
            return PermissionResponseStep::Replied(RichMessage::info(if approve {
                i18n::no_allow_once_option(lang)
            } else {
                i18n::no_reject_once_option(lang)
            }));
        };
        (pending, option_id)
    };

    match conn_mgr
        .submit_permission_answer(
            &session_ref.connection_id,
            &pending.request_id,
            &option_id,
            PermissionAnswerOrigin::ChatChannel,
        )
        .await
    {
        Ok(settlement) => PermissionResponseStep::Submitted(SubmittedPermissionResponse {
            pending: settlement,
            approve,
            always,
            channel_id,
            sender_id: sender_id.to_string(),
            tool_description: pending.tool_description,
            lang,
        }),
        Err(e) => PermissionResponseStep::Replied(RichMessage::error(format!(
            "{}{e}",
            i18n::failed_permission_response_label(lang)
        ))),
    }
}

impl SubmittedPermissionResponse {
    /// The second half of [`handle_permission_response`]: waits for the
    /// connection to settle the answer, saves `auto_approve` for
    /// `/approve always` only when it settled, and returns the reply.
    ///
    /// Ends when the connection settles the answer or goes away (its loop
    /// drops the reply: `ProcessExited`).
    pub async fn finish(self, db: &DatabaseConnection) -> RichMessage {
        let lang = self.lang;
        match self.pending.settled().await {
            Ok(crate::acp::ext_permission::PermissionSettlement::Settled) => {}
            // Answered first elsewhere, withdrawn, or ended with its turn: this
            // answer did nothing, so nothing that depends on it happens either.
            Ok(crate::acp::ext_permission::PermissionSettlement::NotFound) => {
                return RichMessage::info(i18n::no_pending_permission(lang));
            }
            Ok(crate::acp::ext_permission::PermissionSettlement::InvalidState { reason }) => {
                return RichMessage::error(format!(
                    "{}{reason}",
                    i18n::failed_permission_response_label(lang)
                ));
            }
            Err(e) => {
                return RichMessage::error(format!(
                    "{}{e}",
                    i18n::failed_permission_response_label(lang)
                ));
            }
        }

        // Update auto_approve if requested
        if self.always && self.approve {
            let _ = sender_context_service::update_auto_approve(
                db,
                self.channel_id,
                &self.sender_id,
                true,
            )
            .await;
        }

        let action = if self.approve {
            i18n::approved_label(lang)
        } else {
            i18n::denied_label(lang)
        };

        let mut msg = RichMessage::info(format!("{}: {}", action, self.tool_description));
        if self.always && self.approve {
            msg = msg.with_field("", i18n::auto_approve_enabled(lang));
        }
        msg.with_title(i18n::permission_response_title(lang))
    }
}

/// `/approve` and `/deny` from start to reply: [`submit_permission_response`]
/// then [`SubmittedPermissionResponse::finish`]. Waits for the settlement, so
/// do not call it from a loop shared with other connections (the command
/// dispatcher splits the two halves instead).
#[allow(clippy::too_many_arguments)]
pub async fn handle_permission_response(
    approve: bool,
    always: bool,
    db: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    target: &ChannelMessageTarget,
    conn_mgr: &ConnectionManager,
    bridge: &Arc<Mutex<SessionBridge>>,
    lang: Lang,
) -> RichMessage {
    match submit_permission_response(
        approve, always, db, channel_id, sender_id, target, conn_mgr, bridge, lang,
    )
    .await
    {
        PermissionResponseStep::Replied(message) => message,
        PermissionResponseStep::Submitted(submitted) => submitted.finish(db).await,
    }
}

// ── follow-up (non-command text) ──

/// A message that is no command goes to the conversation the chat is in, on the
/// connection that has it now: since the last message it can have gone to
/// another one, and to another agent. With none open it is opened again.
pub async fn handle_followup(req: FollowupRequest<'_>) -> RichMessage {
    let current = current_conversation(req.db, req.channel_id, req.sender_id, req.target).await;
    let conversation_id = match current {
        Ok(Some(id)) => id,
        Ok(None) => {
            return RichMessage::info(if req.target.is_telegram_forum_topic() {
                no_topic_session_use_task_or_resume(req.lang, req.prefix)
            } else {
                i18n::no_active_session_use_task(req.lang, req.prefix)
            });
        }
        Err(e) => {
            return RichMessage::error(format!(
                "{}{e}",
                i18n::failed_to_load_context_label(req.lang)
            ));
        }
    };

    let mut again = true;
    loop {
        let conv = match conversation_service::get_by_id(req.db, conversation_id).await {
            Ok(conv) => conv,
            Err(_) => return RichMessage::info(i18n::conversation_not_found(req.lang)),
        };
        let on = match join_conversation(&req, &conv).await {
            Ok(on) => on,
            Err(answer) => return answer,
        };
        let sent = send_chat_prompt_linked(
            req.db,
            req.conn_mgr,
            &on.connection_id,
            conv.folder_id,
            conv.id,
            req.text,
        )
        .await;
        match sent {
            Ok(()) => return RichMessage::info(i18n::message_sent(req.lang)),
            // It went on elsewhere in between, without the message.
            Err(AcpError::ConnectionReplaced { .. }) if again => again = false,
            Err(e) => return message_not_sent(&req, &on, e).await,
        }
    }
}

/// The conversation the chat at `target` is in: its topic's, else the
/// sender's. It stays that when nothing has it open.
pub async fn current_conversation(
    db: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    target: &ChannelMessageTarget,
) -> Result<Option<i32>, DbError> {
    if target.is_telegram_forum_topic() {
        let binding = thread_binding_service::get_by_target(db, target).await?;
        return Ok(binding.map(|binding| binding.conversation_id));
    }
    let ctx = sender_context_service::get_or_create(db, channel_id, sender_id).await?;
    Ok(ctx.current_conversation_id)
}

/// The connection `conv` is open on, opened when there is none, with the chat
/// listening to it; else what the chat is told. One that another chat drives is
/// left to that.
async fn join_conversation(
    req: &FollowupRequest<'_>,
    conv: &DbConversationSummary,
) -> Result<OpenOn, RichMessage> {
    let not_opened = |e: String| {
        RichMessage::error(if req.target.is_telegram_forum_topic() {
            topic_resume_failed(req.lang, conv.id, &e)
        } else {
            format!("{}{e}", i18n::failed_to_start_agent_label(req.lang))
        })
    };
    let folder = folder_service::get_folder_by_id(req.db, conv.folder_id)
        .await
        .map_err(|e| not_opened(e.to_string()))?
        .ok_or_else(|| not_opened(i18n::folder_not_found(Lang::En).to_string()))?;
    let on = open_conversation(
        req.db,
        conv,
        folder.path,
        owner_label_for(req.channel_id, req.sender_id, req.target),
        req.conn_mgr,
        req.emitter,
        req.data_dir,
    )
    .await
    .map_err(not_opened)?;

    {
        let mut bridge = req.bridge.lock().await;
        // One that was started just now is this chat's.
        if !on.started
            && bridge.is_anothers(&on.connection_id, conv.id, req.target, req.sender_id)
        {
            let refused = i18n::conversation_in_another_chat(req.lang, req.prefix, conv.id);
            return Err(RichMessage::info(refused));
        }
        if bridge.get(&on.connection_id).is_some() {
            return Ok(on);
        }
        match bridge.connection_in(conv.id, req.target, req.sender_id) {
            Some(left) => {
                bridge.follow(&left, &on.connection_id, on.agent_type);
            }
            None => {
                let session = ActiveSession::new(
                    req.channel_id,
                    req.sender_id.to_string(),
                    req.target.clone(),
                    conv.id,
                    on.connection_id.clone(),
                    on.agent_type,
                );
                bridge.register(on.connection_id.clone(), session);
            }
        }
    }

    let connection_id = Some(on.connection_id.clone());
    if req.target.is_telegram_forum_topic() {
        let _ = thread_binding_service::upsert_for_target(
            req.db,
            req.target,
            "telegram",
            conv.id,
            connection_id,
            req.sender_id,
            conv.title.clone(),
        )
        .await;
    } else {
        let _ = sender_context_service::update_session(
            req.db,
            req.channel_id,
            req.sender_id,
            Some(conv.id),
            connection_id,
        )
        .await;
    }
    let _ = sender_context_service::update_folder(
        req.db,
        req.channel_id,
        req.sender_id,
        Some(conv.folder_id),
    )
    .await;
    Ok(on)
}

/// What the chat hears of a message that wasn't taken. The conversation stays
/// the chat's; its connection may have ended, so the chat lets go of it, and
/// the next message looks again. One started for this message is cancelled:
/// nobody else has it.
async fn message_not_sent(req: &FollowupRequest<'_>, on: &OpenOn, error: AcpError) -> RichMessage {
    let mut let_go = true;
    let answer = match &error {
        // A turn is running there, maybe another client's: nothing is wrong
        // with the connection, and the user sends the message again.
        AcpError::TurnInProgress => {
            let_go = false;
            RichMessage::info(i18n::agent_busy_retry(req.lang).to_string())
        }
        // Refused by an extension before anything changed, so only a
        // connection that nothing has used is of no use any more.
        AcpError::PromptDenied(reason) => {
            let unused = unused_session(req.conn_mgr, &on.connection_id).await;
            let_go = on.started && unused.is_some();
            prompt_denied_message(req.lang, reason)
        }
        error => {
            let label = i18n::failed_to_send_message_label(req.lang);
            RichMessage::error(format!("{label}{error}"))
        }
    };
    if let_go {
        let left = req.bridge.lock().await.remove(&on.connection_id);
        if let Some(session) = left {
            move_route(req.db, &session, &on.connection_id, None).await;
        }
        if on.started {
            let _ = req.conn_mgr.cancel(req.db, &on.connection_id).await;
        }
    }
    answer
}

// ── /resume (list recent) ──

async fn list_recent_sessions(db: &DatabaseConnection, lang: Lang, prefix: &str) -> RichMessage {
    let recent = match conversation::Entity::find()
        .filter(conversation::Column::DeletedAt.is_null())
        .order_by_desc(conversation::Column::CreatedAt)
        .limit(10)
        .all(db)
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            return RichMessage {
                title: Some(i18n::query_failed_title(lang).to_string()),
                body: e.to_string(),
                fields: Vec::new(),
                level: MessageLevel::Error,
            };
        }
    };

    if recent.is_empty() {
        return RichMessage::info(i18n::no_conversations_found(lang))
            .with_title(i18n::recent_conversations_title(lang));
    }

    let mut body = String::new();
    for conv in &recent {
        let title = conv.title.as_deref().unwrap_or(i18n::untitled(lang));
        let agent = &conv.agent_type;
        let time = conv.created_at.format("%m-%d %H:%M");
        body.push_str(&format!("#{} [{}] {} ({})\n", conv.id, agent, title, time,));
    }

    body.push_str(&format!("\n{}", i18n::recent_resume_hint(lang, prefix)));

    RichMessage::info(body.trim_end()).with_title(i18n::recent_conversations_title(lang))
}

async fn has_active_topic_session(
    db: &DatabaseConnection,
    bridge: &Arc<Mutex<SessionBridge>>,
    target: &ChannelMessageTarget,
) -> bool {
    if !target.is_telegram_forum_topic() {
        return false;
    }

    let binding = thread_binding_service::get_by_target(db, target)
        .await
        .ok()
        .flatten();

    {
        let guard = bridge.lock().await;
        if guard.find_by_target(target).is_some() {
            return true;
        }
        if let Some(binding) = &binding {
            if let Some(connection_id) = binding.connection_id.as_deref() {
                if guard.get(connection_id).is_some() {
                    return true;
                }
            }
        }
    }

    false
}

async fn command_session_ref(
    db: &DatabaseConnection,
    bridge: &Arc<Mutex<SessionBridge>>,
    channel_id: i32,
    sender_id: &str,
    target: &ChannelMessageTarget,
) -> Result<Option<CommandSessionRef>, DbError> {
    if target.is_telegram_forum_topic() {
        let binding = thread_binding_service::get_by_target(db, target).await?;
        let bridge_session = {
            let guard = bridge.lock().await;
            guard
                .find_by_target(target)
                .map(|session| CommandSessionRef {
                    connection_id: session.connection_id.clone(),
                    binding_id: binding.as_ref().map(|b| b.id),
                })
        };
        if bridge_session.is_some() {
            return Ok(bridge_session);
        }

        return Ok(binding.and_then(|b| {
            let binding_id = b.id;
            b.connection_id.map(|connection_id| CommandSessionRef {
                connection_id,
                binding_id: Some(binding_id),
            })
        }));
    }

    let ctx = sender_context_service::get_or_create(db, channel_id, sender_id).await?;
    Ok(ctx
        .current_connection_id
        .map(|connection_id| CommandSessionRef {
            connection_id,
            binding_id: None,
        }))
}

fn owner_label_for(channel_id: i32, sender_id: &str, target: &ChannelMessageTarget) -> String {
    if target.is_telegram_forum_topic() {
        let thread_key = target.thread_key.as_deref().unwrap_or_default();
        format!("chat_channel:{channel_id}:{sender_id}:thread:{thread_key}")
    } else {
        format!("chat_channel:{channel_id}:{sender_id}")
    }
}

fn truncate_topic_title(task_description: &str) -> String {
    let title = truncate_title(task_description);
    format!("Codeg: {title}").chars().take(128).collect()
}

async fn resolve_chat_launch(
    db: &DatabaseConnection,
    instance: &AgentInstanceId,
    session_id: Option<&str>,
    data_dir: &Path,
) -> Result<ResolvedLaunch, AcpError> {
    crate::commands::acp::resolve_for_spawn(
        &AppDatabase { conn: db.clone() },
        instance,
        session_id,
        data_dir,
    )
    .await
}

/// What a `/task` session of `agent_type` runs on: the source the sender has
/// fixed for that agent, else by the rules (the folder's default agent always
/// is).
fn chat_session_pick(sender: Option<AgentPick>, agent_type: AgentType) -> AgentPick {
    AgentPick::new(agent_type, sender.and_then(|pick| pick.fixed))
}

/// Why nothing was picked for a `/task` session of `kind`. Someone waits for
/// the answer, so nothing starts later by itself.
async fn no_source_message(
    db: &DatabaseConnection,
    lang: Lang,
    kind: AgentType,
    outcome: &PickOutcome,
) -> String {
    let (about, at) = match outcome {
        PickOutcome::AskUser { candidates } => (candidates.first(), None),
        PickOutcome::NoSource { why } => match why {
            NoSource::AllOut { instance, earliest } => (instance.as_ref(), *earliest),
            NoSource::Fixed { instance, .. } => (Some(instance), None),
            _ => (None, None),
        },
        _ => (None, None),
    };
    let name = match about {
        Some(id) => start::name_of(db, id).await,
        None => String::new(),
    };
    let at = at.map(|at| start::clock(at, chrono::Utc::now()));
    i18n::no_source(lang, outcome, &kind.to_string(), &name, at.as_deref())
}

/// Where a conversation is open.
struct OpenOn {
    connection_id: String,
    agent_type: AgentType,
    /// The connection was started for whoever asked.
    started: bool,
}

/// The connection that has `conv` open now, whatever the chat remembers.
async fn open_connection(
    db: &DatabaseConnection,
    conv: &DbConversationSummary,
    conn_mgr: &ConnectionManager,
) -> Result<Option<OpenOn>, AcpError> {
    let runs_on = crate::commands::acp::acp_find_connection_for_conversation_core(
        conn_mgr,
        db,
        conv.id,
        conv.external_id.as_deref(),
        conv.agent_type,
        true,
    )
    .await?;
    Ok(runs_on.and_then(|on| {
        Some(OpenOn {
            connection_id: on.connection_id?,
            agent_type: on.agent_type,
            started: false,
        })
    }))
}

/// The connection that has the conversation open, else its session opened on
/// its source. Why it can't be, in English.
async fn open_conversation(
    db: &DatabaseConnection,
    conv: &DbConversationSummary,
    working_dir: String,
    owner_label: String,
    conn_mgr: &ConnectionManager,
    emitter: &EventEmitter,
    data_dir: &Path,
) -> Result<OpenOn, String> {
    let open = open_connection(db, conv, conn_mgr).await;
    if let Some(on) = open.map_err(|e| e.to_string())? {
        return Ok(on);
    }
    let open = before_open(conn_mgr, conv.id, &owner_label).await;
    if let Some(connection_id) = open.map_err(|e| e.to_string())? {
        let agent_type = match conn_mgr.get_state(&connection_id).await {
            Some(state) => state.read().await.agent_type,
            None => conv.agent_type,
        };
        return Ok(OpenOn {
            connection_id,
            agent_type,
            started: false,
        });
    }
    let instance = crate::commands::acp::instance_of_conversation(db, conv.id, conv.agent_type)
        .await
        .map_err(|e| e.to_string())?;
    let launch = resolve_chat_launch(db, &instance, conv.external_id.as_deref(), data_dir)
        .await
        .map_err(|e| e.to_string())?;
    let agent_type = instance.kind();
    // The conversation's own stored selection is replayed (codeg#1179).
    let connection_id = crate::commands::acp::spawn_with_conversation_selection(
        conn_mgr,
        db,
        instance,
        Some(working_dir),
        conv.external_id.clone(),
        launch,
        owner_label,
        emitter.clone(),
        Some(conv.id),
        None,
        BTreeMap::new(),
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(OpenOn {
        connection_id,
        agent_type,
        started: true,
    })
}

/// The session `connection_id` runs, while it is still untouched: no send
/// linked the connection to a row and no turn ran or runs on it. `Some` with
/// its session id (which the subscriber may already have bound the `/task`
/// row to, `SessionStarted`), or `Some(None)` before it has one; `None` once
/// anything used it, or when the connection is gone.
async fn unused_session(
    conn_mgr: &ConnectionManager,
    connection_id: &str,
) -> Option<Option<String>> {
    let state = conn_mgr.get_state(connection_id).await?;
    let s = state.read().await;
    let unused = s.conversation_id.is_none() && !s.turn_in_flight && s.turns_completed == 0;
    let session = s.external_id.clone();
    drop(s);
    unused.then_some(session)
}

/// What the user is told when an extension refused their message (plan §7.3):
/// the refusal and its reason. Informational, like a busy turn — nothing was
/// sent and the session is untouched.
fn prompt_denied_message(lang: Lang, reason: &str) -> RichMessage {
    RichMessage::info(format!("{}{reason}", i18n::prompt_denied_label(lang)))
}

async fn send_chat_prompt_linked(
    db: &DatabaseConnection,
    conn_mgr: &ConnectionManager,
    connection_id: &str,
    folder_id: i32,
    conversation_id: i32,
    text: &str,
) -> Result<(), AcpError> {
    conn_mgr
        .send_prompt_linked_with_message_id(
            &AppDatabase { conn: db.clone() },
            connection_id,
            vec![PromptInputBlock::Text {
                text: text.to_string(),
            }],
            Some(folder_id),
            Some(conversation_id),
            None,
            crate::acp::prompt_admission::PromptSource::chat_channel(),
        )
        .await
        .and_then(crate::acp::types::PromptSendOutcome::into_result)
        .map(|_| ())
}

fn topic_has_active_session(lang: Lang, prefix: &str) -> String {
    match lang {
        Lang::ZhCn | Lang::ZhTw => {
            format!("当前 topic 已有活跃会话。请继续发送 follow-up，或先使用 {prefix}cancel。")
        }
        _ => format!(
            "This topic already has an active session. Send a follow-up or use {prefix}cancel first."
        ),
    }
}

fn no_topic_session_use_task_or_resume(lang: Lang, prefix: &str) -> String {
    match lang {
        Lang::ZhCn | Lang::ZhTw => {
            format!("当前 topic 尚未绑定会话。使用 {prefix}task <描述> 开始，或 {prefix}resume <id> 恢复。")
        }
        _ => format!(
            "This topic is not bound to a session. Use {prefix}task <description> or {prefix}resume <id>."
        ),
    }
}

fn topic_create_failed(lang: Lang, detail: &str) -> String {
    match lang {
        Lang::ZhCn | Lang::ZhTw => format!(
            "创建 Telegram topic 失败：{detail}\n请确认当前 chat 是 forum supergroup，且 bot 拥有管理 topics 权限。"
        ),
        _ => format!(
            "Failed to create Telegram topic: {detail}\nMake sure this chat is a forum supergroup and the bot can manage topics."
        ),
    }
}

fn topic_resume_failed(lang: Lang, conversation_id: i32, detail: &str) -> String {
    match lang {
        Lang::ZhCn | Lang::ZhTw => {
            format!("当前 topic 已绑定会话 #{conversation_id}，但恢复 agent 失败：{detail}")
        }
        _ => format!(
            "This topic is bound to conversation #{conversation_id}, but failed to resume the agent: {detail}"
        ),
    }
}

fn general_topic_task_created_message(
    lang: Lang,
    agent_type: AgentType,
    conversation_id: i32,
    folder_name: &str,
) -> RichMessage {
    let body = match lang {
        Lang::ZhCn | Lang::ZhTw => {
            format!(
                "已创建新 topic 并启动任务：[{}] #{} @ {}",
                agent_type, conversation_id, folder_name
            )
        }
        _ => format!(
            "Created a new topic and started task: [{}] #{} @ {}",
            agent_type, conversation_id, folder_name
        ),
    };
    RichMessage::info(body).with_title(i18n::task_started_title(lang))
}

fn callback_expired_or_invalid(lang: Lang, prefix: &str) -> String {
    match lang {
        Lang::ZhCn | Lang::ZhTw => {
            format!("这个按钮已失效。请重新发送 {prefix}folder 或 {prefix}agent。")
        }
        _ => format!("This button is no longer valid. Send {prefix}folder or {prefix}agent again."),
    }
}

fn truncate_button_label(label: &str, max_chars: usize) -> String {
    if label.chars().count() <= max_chars {
        label.to_string()
    } else {
        let mut truncated: String = label.chars().take(max_chars.saturating_sub(3)).collect();
        truncated.push_str("...");
        truncated
    }
}

// ── Helpers ──

fn agent_type_to_string(at: AgentType) -> String {
    serde_json::to_value(at)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

fn parse_agent_type(name: &str) -> Option<AgentType> {
    let trimmed = name.trim();
    // Custom agents are `custom:<registry-id>` and their ids legitimately
    // contain `-` (`custom:qwen-code`), which the built-in normalization below
    // would mangle. Accept both the full wire form and the bare id shown in the
    // agent list — but only for ids the user has actually registered:
    // `AgentType::from_wire` validates the slug's SHAPE, not its existence, so
    // without this gate any typo would resolve to a phantom agent.
    let custom_candidate = trimmed
        .strip_prefix(crate::models::agent::CUSTOM_AGENT_WIRE_PREFIX)
        .unwrap_or(trimmed);
    if crate::acp::custom_registry::is_registered(custom_candidate) {
        if let Some(custom) = AgentType::custom(custom_candidate) {
            return Some(custom);
        }
    }
    // Built-in names are snake_case; accept the spaced/dashed spellings a user
    // is likely to type ("Claude Code", "claude-code").
    let normalized = trimmed.to_lowercase().replace([' ', '-'], "_");
    match AgentType::from_wire(&normalized) {
        Some(agent) if !agent.is_custom() => Some(agent),
        _ => None,
    }
}

fn resolve_agent_type(
    sender_agent: &Option<String>,
    folder_default: &Option<AgentType>,
) -> Option<AgentType> {
    if let Some(ref at_str) = sender_agent {
        if let Some(at) = parse_agent_type(at_str) {
            return Some(at);
        }
    }
    folder_default.as_ref().copied()
}

fn truncate_title(s: &str) -> String {
    if s.chars().count() <= 80 {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(77).collect();
        format!("{truncated}...")
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use sea_orm::sea_query::Expr;

    use super::*;
    use crate::acp::connection::ConnectionCommand;
    use crate::chat_channel::session_bridge::PendingPermission;
    use crate::db::service::{agent_setting_service, chat_channel_service, sender_context_service};
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};

    /// A `/task` session runs on the source the sender fixed for its agent,
    /// and by the rules without one.
    #[test]
    fn a_task_session_runs_on_the_senders_source() {
        let sender: AgentPick = "codex@mine".parse().unwrap();
        assert_eq!(
            chat_session_pick(Some(sender.clone()), AgentType::Codex),
            sender
        );
        assert_eq!(
            chat_session_pick(None, AgentType::Codex),
            AgentPick::by_rules(AgentType::Codex)
        );
        // The folder's default is another agent than the sender's.
        assert_eq!(
            chat_session_pick(Some(sender), AgentType::ClaudeCode),
            AgentPick::by_rules(AgentType::ClaudeCode)
        );
    }

    async fn seed_chat_channel(db: &crate::db::AppDatabase) -> i32 {
        chat_channel_service::create(
            &db.conn,
            "Telegram test".to_string(),
            "telegram".to_string(),
            serde_json::json!({ "chat_id": "-100123", "topic_mode": true }).to_string(),
            true,
            false,
            None,
        )
        .await
        .expect("seed chat channel")
        .id
    }

    #[tokio::test]
    async fn callback_folder_selection_updates_sender_context() {
        let db = fresh_in_memory_db().await;
        let channel_id = seed_chat_channel(&db).await;
        let folder_id = seed_folder(&db, "/tmp/codeg-callback-folder").await;

        let message = handle_callback(
            &db.conn,
            &format!("cfg:folder:{folder_id}"),
            channel_id,
            "sender-1",
            Lang::En,
            "/",
        )
        .await;
        let ctx = sender_context_service::get_or_create(&db.conn, channel_id, "sender-1")
            .await
            .expect("context");

        assert_eq!(ctx.current_folder_id, Some(folder_id));
        assert_eq!(message.title.as_deref(), Some("Folder Selected"));
    }

    #[tokio::test]
    async fn callback_agent_selection_updates_sender_context() {
        let db = fresh_in_memory_db().await;
        let channel_id = seed_chat_channel(&db).await;

        let message = handle_callback(
            &db.conn,
            "cfg:agent:codex",
            channel_id,
            "sender-1",
            Lang::En,
            "/",
        )
        .await;
        let ctx = sender_context_service::get_or_create(&db.conn, channel_id, "sender-1")
            .await
            .expect("context");

        assert_eq!(ctx.current_agent_type.as_deref(), Some("codex"));
        assert_eq!(message.title.as_deref(), Some("Agent Selected"));
    }

    #[tokio::test]
    async fn folder_picker_button_label_separates_index_and_name() {
        let db = fresh_in_memory_db().await;
        let channel_id = seed_chat_channel(&db).await;
        seed_folder(&db, "/tmp/codeg-picker-label").await;

        let message = handle_folder_picker(&db.conn, channel_id, "sender-1", Lang::En, "/").await;
        let SessionCommandMessage::Interactive(message) = message else {
            panic!("folder picker should return interactive message");
        };

        assert_eq!(message.buttons[0].label, "1. codeg-picker-label");
    }

    #[tokio::test]
    async fn sessions_in_general_topic_do_not_mark_sender_context_session_current() {
        let db = fresh_in_memory_db().await;
        let channel_id = seed_chat_channel(&db).await;
        let folder_id = seed_folder(&db, "/tmp/codeg-topic-general").await;
        let legacy_conv = seed_conversation(&db, folder_id, AgentType::Codex).await;
        let _other_conv = seed_conversation(&db, folder_id, AgentType::OpenCode).await;
        sender_context_service::update_folder(&db.conn, channel_id, "sender-1", Some(folder_id))
            .await
            .expect("folder context");
        sender_context_service::update_session(
            &db.conn,
            channel_id,
            "sender-1",
            Some(legacy_conv),
            Some("legacy-connection".to_string()),
        )
        .await
        .expect("session context");

        let message = handle_sessions(
            &db.conn,
            channel_id,
            "sender-1",
            &ChannelMessageTarget::telegram_general(channel_id, "-100123"),
            Lang::En,
            "/",
        )
        .await;

        assert!(!message.body.contains("[*]"));
    }

    #[tokio::test]
    async fn sessions_in_forum_topic_mark_bound_conversation_not_sender_context() {
        let db = fresh_in_memory_db().await;
        let channel_id = seed_chat_channel(&db).await;
        let folder_id = seed_folder(&db, "/tmp/codeg-topic-bound").await;
        let legacy_conv = seed_conversation(&db, folder_id, AgentType::Codex).await;
        let topic_conv = seed_conversation(&db, folder_id, AgentType::OpenCode).await;
        sender_context_service::update_folder(&db.conn, channel_id, "sender-1", Some(folder_id))
            .await
            .expect("folder context");
        sender_context_service::update_session(
            &db.conn,
            channel_id,
            "sender-1",
            Some(legacy_conv),
            Some("legacy-connection".to_string()),
        )
        .await
        .expect("session context");
        let target = ChannelMessageTarget::telegram_forum_topic(channel_id, "-100123", "2");
        thread_binding_service::upsert_for_target(
            &db.conn,
            &target,
            "telegram",
            topic_conv,
            Some("topic-connection".to_string()),
            "sender-1",
            Some("Topic session".to_string()),
        )
        .await
        .expect("thread binding");

        let message =
            handle_sessions(&db.conn, channel_id, "sender-1", &target, Lang::En, "/").await;

        assert!(message.body.contains(&format!("(#{topic_conv}) [*]")));
        assert!(!message.body.contains(&format!("(#{legacy_conv}) [*]")));
    }

    #[tokio::test]
    async fn resume_rejects_active_topic_even_for_same_conversation() {
        let db = fresh_in_memory_db().await;
        let channel_id = seed_chat_channel(&db).await;
        let folder_id = seed_folder(&db, "/tmp/codeg-topic-resume-active").await;
        let conv_id = seed_conversation(&db, folder_id, AgentType::Codex).await;
        let target = ChannelMessageTarget::telegram_forum_topic(channel_id, "-100123", "2");
        let bridge = Arc::new(Mutex::new(SessionBridge::new()));
        bridge.lock().await.register(
            "active-connection".to_string(),
            ActiveSession {
                channel_id,
                sender_id: "sender-1".to_string(),
                target: target.clone(),
                conversation_id: conv_id,
                connection_id: "active-connection".to_string(),
                agent_type: AgentType::Codex,
                content_buffer: String::new(),
                tool_calls: Vec::new(),
                tool_call_inputs: std::collections::HashMap::new(),
                agents: Vec::new(),
                new_agents: Vec::new(),
                last_flushed: Instant::now(),
                pending_prompt: None,
                told_stop: None,
                permission_pending: None,
            },
        );

        let message = handle_resume(
            &db.conn,
            &conv_id.to_string(),
            channel_id,
            "sender-1",
            &target,
            &ChatChannelManager::new(),
            &ConnectionManager::new(),
            &EventEmitter::Noop,
            &bridge,
            Lang::En,
            "/",
            std::path::Path::new("/tmp/codeg-topic-resume-data"),
        )
        .await;

        assert!(message.body.contains("already has an active session"));
        assert_eq!(bridge.lock().await.all_sessions().count(), 1);
    }

    /// `/resume` of a session the agent refuses to open says why.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_load_failure_reaches_chat_channels() {
        use crate::commands::acp::connect_testing::{RefusingAgent, REFUSAL};

        let tmp = tempfile::tempdir().unwrap();
        let agent = RefusingAgent::register(tmp.path());
        let db = fresh_in_memory_db().await;
        let channel_id = seed_chat_channel(&db).await;
        let folder_id = seed_folder(&db, &tmp.path().to_string_lossy()).await;
        let conv_id = seed_conversation(&db, folder_id, agent.agent_type).await;
        conversation_service::bind_external_id(&db.conn, conv_id, "s-held", &[])
            .await
            .expect("the conversation has a session");
        let bridge = Arc::new(Mutex::new(SessionBridge::new()));

        let message = temp_env::async_with_vars(
            crate::skills::test_support::hermetic_home_vars(tmp.path()),
            handle_resume(
                &db.conn,
                &conv_id.to_string(),
                channel_id,
                "sender-1",
                &ChannelMessageTarget::channel(channel_id),
                &ChatChannelManager::new(),
                &ConnectionManager::new(),
                &EventEmitter::Noop,
                &bridge,
                Lang::En,
                "/",
                &tmp.path().join("data"),
            ),
        )
        .await;

        assert!(message.body.contains(REFUSAL), "{}", message.body);
        assert_eq!(bridge.lock().await.all_sessions().count(), 0);
    }

    #[tokio::test]
    async fn permission_response_clears_stale_topic_binding_connection() {
        let db = fresh_in_memory_db().await;
        let channel_id = seed_chat_channel(&db).await;
        let folder_id = seed_folder(&db, "/tmp/codeg-topic-stale-permission").await;
        let conv_id = seed_conversation(&db, folder_id, AgentType::Codex).await;
        let target = ChannelMessageTarget::telegram_forum_topic(channel_id, "-100123", "2");
        let binding = thread_binding_service::upsert_for_target(
            &db.conn,
            &target,
            "telegram",
            conv_id,
            Some("missing-connection".to_string()),
            "sender-1",
            Some("Topic session".to_string()),
        )
        .await
        .expect("thread binding");
        let bridge = Arc::new(Mutex::new(SessionBridge::new()));

        let message = handle_permission_response(
            true,
            false,
            &db.conn,
            channel_id,
            "sender-1",
            &target,
            &ConnectionManager::new(),
            &bridge,
            Lang::En,
        )
        .await;
        let refreshed = thread_binding_service::get_by_target(&db.conn, &target)
            .await
            .expect("load binding")
            .expect("binding exists");

        assert_eq!(refreshed.id, binding.id);
        assert!(refreshed.connection_id.is_none());
        assert!(message.body.contains("No active session"));
    }

    #[tokio::test]
    async fn task_uses_agent_settings_before_spawning() {
        let db = fresh_in_memory_db().await;
        let channel_id = seed_chat_channel(&db).await;
        let folder_id = seed_folder(&db, "/tmp/codeg-topic-disabled-agent").await;
        sender_context_service::update_folder(&db.conn, channel_id, "sender-1", Some(folder_id))
            .await
            .expect("folder context");
        sender_context_service::update_agent(
            &db.conn,
            channel_id,
            "sender-1",
            Some(&AgentPick::by_rules(AgentType::Codex)),
        )
        .await
        .expect("agent context");
        agent_setting_service::ensure_defaults(
            &db.conn,
            &[agent_setting_service::AgentDefaultInput {
                agent_type: AgentType::Codex,
                registry_id: "codex".to_string(),
                default_sort_order: 0,
            }],
        )
        .await
        .expect("agent defaults");
        agent_setting_service::update_preferences(&db.conn, AgentType::Codex, false, None)
            .await
            .expect("disable agent");
        codeg_acp::sources::testing::add(&db, AgentType::Codex, "work").await;

        let answer = task_in(&db, channel_id, Lang::En).await;
        assert!(answer.contains("disabled in settings"), "{answer}");
    }

    /// `/task` from `sender-1`: the answer. No session starts.
    async fn task_in(db: &AppDatabase, channel_id: i32, lang: Lang) -> String {
        let bridge = Arc::new(Mutex::new(SessionBridge::new()));
        let target = ChannelMessageTarget::telegram_general(channel_id, "-100123");
        let result = handle_task(
            &db.conn,
            "use saved model config",
            channel_id,
            "sender-1",
            &target,
            &ChatChannelManager::new(),
            &ConnectionManager::new(),
            &EventEmitter::Noop,
            &bridge,
            lang,
            "/",
            std::path::Path::new("/tmp/codeg-topic-no-session-data"),
        )
        .await;
        assert_eq!(bridge.lock().await.all_sessions().count(), 0);
        result.message.body
    }

    /// Without a connection the chat hears why, in its language.
    #[tokio::test]
    async fn a_task_without_a_connection_says_why() {
        use codeg_acp::sources::testing;

        let db = fresh_in_memory_db().await;
        let channel_id = seed_chat_channel(&db).await;
        let folder_id = seed_folder(&db, "/tmp/codeg-chat-no-connection").await;
        sender_context_service::update_folder(&db.conn, channel_id, "sender-1", Some(folder_id))
            .await
            .expect("folder context");
        let choose = |pick: AgentPick| {
            let conn = db.conn.clone();
            async move {
                sender_context_service::update_agent(&conn, channel_id, "sender-1", Some(&pick))
                    .await
                    .expect("agent context");
            }
        };
        choose(AgentPick::by_rules(AgentType::Codex)).await;
        let answer = task_in(&db, channel_id, Lang::En).await;
        assert!(answer.ends_with("has no connection yet"), "{answer}");

        let work = testing::add(&db, AgentType::Codex, "work").await;
        let data_dir = std::path::Path::new("/tmp/codeg-topic-no-session-data");
        testing::take_down(&db, data_dir, &work).await;
        let answer = task_in(&db, channel_id, Lang::ZhCn).await;
        assert!(answer.contains("额度都用完了 · work 最早恢复："), "{answer}");

        testing::turn_off(&db, &work).await;
        choose(AgentPick::new(AgentType::Codex, Some(work))).await;
        let answer = task_in(&db, channel_id, Lang::ZhCn).await;
        assert_eq!(answer, "「work」已关闭");
    }

    #[tokio::test]
    async fn linked_chat_prompt_enqueues_initial_task_prompt() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/codeg-topic-linked-prompt").await;
        let conv_id = seed_conversation(&db, folder_id, AgentType::OpenCode).await;
        let conn_mgr = ConnectionManager::new();
        let mut rx = conn_mgr
            .insert_test_connection_live(
                "conn-linked",
                AgentType::OpenCode,
                Some(std::path::PathBuf::from("/tmp/codeg-topic-linked-prompt")),
                EventEmitter::Noop,
            )
            .await;

        send_chat_prompt_linked(
            &db.conn,
            &conn_mgr,
            "conn-linked",
            folder_id,
            conv_id,
            "first task prompt",
        )
        .await
        .expect("linked prompt send");

        let command = rx.recv().await.expect("prompt command");
        let ConnectionCommand::Prompt { blocks, .. } = command else {
            panic!("expected prompt command");
        };
        assert!(matches!(
            &blocks[0],
            PromptInputBlock::Text { text } if text == "first task prompt"
        ));
    }

    #[tokio::test]
    async fn topic_followup_uses_active_bound_session() {
        let db = fresh_in_memory_db().await;
        let channel_id = seed_chat_channel(&db).await;
        let folder_id = seed_folder(&db, "/tmp/codeg-topic-followup-active").await;
        let conv_id = seed_conversation(&db, folder_id, AgentType::OpenCode).await;
        let target = ChannelMessageTarget::telegram_forum_topic(channel_id, "-100123", "2");
        thread_binding_service::upsert_for_target(
            &db.conn,
            &target,
            "telegram",
            conv_id,
            Some("conn-followup".to_string()),
            "sender-1",
            Some("Topic session".to_string()),
        )
        .await
        .expect("thread binding");
        let conn_mgr = ConnectionManager::new();
        let mut rx = conn_mgr
            .insert_test_connection_live(
                "conn-followup",
                AgentType::OpenCode,
                Some(std::path::PathBuf::from("/tmp/codeg-topic-followup-active")),
                EventEmitter::Noop,
            )
            .await;
        conn_mgr
            .bind_selection_conversation("conn-followup", conv_id, None)
            .await
            .expect("the conversation is open on it");
        let bridge = Arc::new(Mutex::new(SessionBridge::new()));
        bridge.lock().await.register(
            "conn-followup".to_string(),
            ActiveSession {
                channel_id,
                sender_id: "sender-1".to_string(),
                target: target.clone(),
                conversation_id: conv_id,
                connection_id: "conn-followup".to_string(),
                agent_type: AgentType::OpenCode,
                content_buffer: String::new(),
                tool_calls: Vec::new(),
                tool_call_inputs: std::collections::HashMap::new(),
                agents: Vec::new(),
                new_agents: Vec::new(),
                last_flushed: Instant::now(),
                pending_prompt: None,
                told_stop: None,
                permission_pending: None,
            },
        );

        let message = handle_followup(FollowupRequest {
            db: &db.conn,
            text: "continue task",
            channel_id,
            sender_id: "sender-1",
            target: &target,
            conn_mgr: &conn_mgr,
            emitter: &EventEmitter::Noop,
            bridge: &bridge,
            data_dir: std::path::Path::new("/tmp/codeg-topic-followup-data"),
            lang: Lang::En,
            prefix: "/",
        })
        .await;

        assert_eq!(message.body, i18n::message_sent(Lang::En));
        let command = rx.recv().await.expect("prompt command");
        let ConnectionCommand::Prompt { blocks, .. } = command else {
            panic!("expected prompt command");
        };
        assert!(matches!(
            &blocks[0],
            PromptInputBlock::Text { text } if text == "continue task"
        ));
    }

    /// A sender who was in a Claude Code conversation on "conn-left", which has
    /// gone to Codex on "conn-now" since.
    struct Gone {
        db: AppDatabase,
        channel_id: i32,
        conversation_id: i32,
        conn_mgr: ConnectionManager,
        left: tokio::sync::mpsc::Receiver<ConnectionCommand>,
        now: tokio::sync::mpsc::Receiver<ConnectionCommand>,
        bridge: Arc<Mutex<SessionBridge>>,
    }

    impl Gone {
        async fn to_codex() -> Self {
            let dir = "/tmp/codeg-chat-gone-to-codex";
            let db = fresh_in_memory_db().await;
            let channel_id = seed_chat_channel(&db).await;
            let folder_id = seed_folder(&db, dir).await;
            let conversation_id = seed_conversation(&db, folder_id, AgentType::ClaudeCode).await;
            let conn_mgr = ConnectionManager::new();
            let open = |id: &'static str, kind| {
                let conn_mgr = &conn_mgr;
                async move {
                    let dir = Some(std::path::PathBuf::from(dir));
                    let commands = conn_mgr
                        .insert_test_connection_live(id, kind, dir, EventEmitter::Noop)
                        .await;
                    conn_mgr
                        .bind_selection_conversation(id, conversation_id, None)
                        .await
                        .expect("the conversation is open on it");
                    commands
                }
            };
            let left = open("conn-left", AgentType::ClaudeCode).await;
            let codex = AgentType::Codex.as_wire().into_owned();
            conversation::Entity::update_many()
                .col_expr(conversation::Column::AgentType, Expr::value(codex))
                .filter(conversation::Column::Id.eq(conversation_id))
                .exec(&db.conn)
                .await
                .expect("written");
            let now = open("conn-now", AgentType::Codex).await;

            sender_context_service::update_session(
                &db.conn,
                channel_id,
                "sender-1",
                Some(conversation_id),
                Some("conn-left".to_string()),
            )
            .await
            .expect("sender session");
            let bridge = Arc::new(Mutex::new(SessionBridge::new()));
            let session = ActiveSession::new(
                channel_id,
                "sender-1".to_string(),
                ChannelMessageTarget::channel(channel_id),
                conversation_id,
                "conn-left".to_string(),
                AgentType::ClaudeCode,
            );
            let mut sessions = bridge.lock().await;
            sessions.register("conn-left".to_string(), session);
            drop(sessions);
            Self {
                db,
                channel_id,
                conversation_id,
                conn_mgr,
                left,
                now,
                bridge,
            }
        }

        /// Sends the message of a new task to `connection_id`: what the chat hears.
        async fn start_task(&self, connection_id: &str) -> Option<String> {
            let db = &self.db.conn;
            let row = conversation_service::get_by_id(db, self.conversation_id).await;
            let action = CommandPostAction::SendLinkedPrompt {
                connection_id: connection_id.to_string(),
                folder_id: row.expect("its row").folder_id,
                conversation_id: self.conversation_id,
                text: "the task".to_string(),
                channel_id: self.channel_id,
                sender_id: "sender-1".to_string(),
                response_target: ChannelMessageTarget::channel(self.channel_id),
                lang: Lang::En,
            };
            let emitter = EventEmitter::Noop;
            let told = handle_post_action(action, db, &self.conn_mgr, &self.bridge, &emitter);
            told.await.map(|(message, _)| message.body)
        }

        /// `sender`'s conversation, and the connection it is on.
        async fn is_on(&self, sender: &str) -> (Option<i32>, Option<String>) {
            let conn = &self.db.conn;
            let ctx = sender_context_service::get_or_create(conn, self.channel_id, sender)
                .await
                .expect("the sender");
            (ctx.current_conversation_id, ctx.current_connection_id)
        }

        async fn status(&self) -> String {
            let row = conversation_service::get_by_id(&self.db.conn, self.conversation_id).await;
            row.expect("its row").status
        }

        /// The answer to `sender`'s "go on".
        async fn go_on(&self, sender: &str) -> String {
            let answer = handle_followup(FollowupRequest {
                db: &self.db.conn,
                text: "go on",
                channel_id: self.channel_id,
                sender_id: sender,
                target: &ChannelMessageTarget::channel(self.channel_id),
                conn_mgr: &self.conn_mgr,
                emitter: &EventEmitter::Noop,
                bridge: &self.bridge,
                data_dir: std::path::Path::new("/tmp/codeg-chat-gone-data"),
                lang: Lang::En,
                prefix: "/",
            })
            .await;
            answer.body
        }

        /// The answer to `sender`'s `/cancel`.
        async fn cancel(&self, sender: &str) -> String {
            let answer = handle_cancel(
                &self.db.conn,
                self.channel_id,
                sender,
                &ChannelMessageTarget::channel(self.channel_id),
                &self.conn_mgr,
                &self.bridge,
                Lang::En,
            )
            .await;
            answer.body
        }
    }

    /// The chat was not told that the conversation went on elsewhere.
    #[tokio::test]
    async fn a_message_goes_to_the_agent_the_conversation_runs_on_now() {
        let mut gone = Gone::to_codex().await;
        assert_eq!(gone.go_on("sender-1").await, i18n::message_sent(Lang::En));
        let Ok(ConnectionCommand::Prompt { blocks, .. }) = gone.now.try_recv() else {
            panic!("the message goes to Codex");
        };
        assert!(matches!(&blocks[0], PromptInputBlock::Text { text } if text == "go on"));
        assert!(gone.left.try_recv().is_err(), "nothing for Claude Code");

        let bridge = gone.bridge.lock().await;
        assert!(bridge.get("conn-left").is_none());
        let session = bridge.get("conn-now").expect("its answers reach the chat");
        assert_eq!(session.agent_type, AgentType::Codex);
        drop(bridge);
        let there = (Some(gone.conversation_id), Some("conn-now".to_string()));
        assert_eq!(gone.is_on("sender-1").await, there);
    }

    /// `/cancel` stops the turn that runs now, and the sender is in no
    /// conversation after it, also when nothing had that open.
    #[tokio::test]
    async fn a_cancel_stops_what_the_conversation_runs_on_now() {
        let mut gone = Gone::to_codex().await;
        for answer in [
            i18n::task_cancelled_body(Lang::En),
            i18n::no_active_session_to_cancel(Lang::En),
        ] {
            assert_eq!(gone.cancel("sender-1").await, answer);
            assert_eq!(gone.is_on("sender-1").await, (None, None));
        }
        assert!(gone.now.try_recv().is_ok(), "Codex is stopped");
        assert!(gone.left.try_recv().is_err());
        assert_eq!(gone.bridge.lock().await.all_sessions().count(), 0);
        assert_eq!(gone.status().await, "cancelled");
    }

    /// Its session is closed, and the agents it started work on.
    #[tokio::test]
    async fn a_cancel_stops_the_agents_of_a_conversation_that_is_closed() {
        use crate::acp::collab::testing::{idle, start_under, works};

        let gone = Gone::to_codex().await;
        let db = &gone.db.conn;
        gone.conn_mgr.install_collab(idle(db));
        let agent = start_under(db, gone.conversation_id, "ui").await;
        gone.conn_mgr.let_go("conn-now").await.expect("closed");
        gone.bridge.lock().await.remove("conn-left");
        assert_eq!(gone.cancel("sender-1").await, i18n::task_cancelled_body(Lang::En));
        assert!(!works(db, agent).await);
    }

    /// `/cancel` after the turn takes back nothing of what became of it.
    #[tokio::test]
    async fn a_cancel_leaves_a_turn_that_is_over_as_it_ended() {
        let gone = Gone::to_codex().await;
        let completed = conversation::ConversationStatus::Completed;
        conversation_service::update_status(&gone.db.conn, gone.conversation_id, completed)
            .await
            .expect("written");
        let answer = i18n::task_cancelled_body(Lang::En);
        assert_eq!(gone.cancel("sender-1").await, answer);
        assert_eq!(gone.status().await, "completed");
    }

    /// The first sender's chat hasn't heard yet that the conversation went to
    /// Codex: it is that one's there too, and no other sender's.
    #[tokio::test]
    async fn a_conversation_is_its_chats_before_that_is_told_where_it_went() {
        let mut gone = Gone::to_codex().await;
        sender_context_service::update_session(
            &gone.db.conn,
            gone.channel_id,
            "sender-2",
            Some(gone.conversation_id),
            None,
        )
        .await
        .expect("the other sender is in it too");

        let refused = i18n::conversation_in_another_chat(Lang::En, "/", gone.conversation_id);
        assert_eq!(gone.go_on("sender-2").await, refused);
        let nothing = i18n::no_active_session_to_cancel(Lang::En);
        assert_eq!(gone.cancel("sender-2").await, nothing);
        assert!(gone.now.try_recv().is_err(), "nothing was sent or stopped");
        assert_eq!(gone.status().await, "in_progress");

        assert_eq!(gone.go_on("sender-1").await, i18n::message_sent(Lang::En));
        assert!(gone.now.try_recv().is_ok());
        let bridge = gone.bridge.lock().await;
        assert_eq!(bridge.get("conn-now").expect("its chat").sender_id, "sender-1");
    }

    /// The sender's connection ended, and another sender resumed the
    /// conversation: its answers go to that one's chat, by that one's settings.
    #[tokio::test]
    async fn a_conversation_another_chat_resumed_is_left_to_that() {
        let mut gone = Gone::to_codex().await;
        let theirs = ActiveSession::new(
            gone.channel_id,
            "sender-2".to_string(),
            ChannelMessageTarget::channel(gone.channel_id),
            gone.conversation_id,
            "conn-now".to_string(),
            AgentType::Codex,
        );
        {
            let mut bridge = gone.bridge.lock().await;
            bridge.remove("conn-left");
            bridge.register("conn-now".to_string(), theirs);
        }

        let refused = i18n::conversation_in_another_chat(Lang::En, "/", gone.conversation_id);
        assert_eq!(gone.go_on("sender-1").await, refused);
        assert_eq!(gone.is_on("sender-1").await.0, Some(gone.conversation_id));
        // Nor is the turn that runs there this sender's to stop.
        let nothing = i18n::no_active_session_to_cancel(Lang::En);
        assert_eq!(gone.cancel("sender-1").await, nothing);
        assert_eq!(gone.is_on("sender-1").await, (None, None));

        assert!(gone.now.try_recv().is_err(), "nothing was sent or stopped");
        assert_eq!(gone.status().await, "in_progress");
        let bridge = gone.bridge.lock().await;
        let session = bridge.get("conn-now").expect("still the other one's");
        assert_eq!(session.sender_id, "sender-2");
    }

    /// The connection of a new task is gone before its message is sent: the
    /// task failed, and nobody stopped it.
    #[tokio::test]
    async fn a_task_whose_message_cannot_be_sent_has_failed() {
        let gone = Gone::to_codex().await;
        gone.start_task("conn-gone").await.expect("the chat is told");
        let row = conversation_service::get_by_id(&gone.db.conn, gone.conversation_id).await;
        let row = row.expect("its row");
        assert_eq!((row.status.as_str(), row.turn_failed), ("cancelled", true));
    }

    /// Another client was quicker in the new conversation: its turn is neither
    /// stopped nor called failed, and the chat stays in the conversation.
    #[tokio::test]
    async fn a_task_that_finds_a_turn_running_leaves_that_alone() {
        let mut gone = Gone::to_codex().await;
        assert_eq!(gone.go_on("sender-1").await, i18n::message_sent(Lang::En));
        assert!(gone.now.try_recv().is_ok(), "a turn runs");

        let told = gone.start_task("conn-now").await;
        assert_eq!(told.as_deref(), Some(i18n::agent_busy_retry(Lang::En)));
        assert!(gone.now.try_recv().is_err(), "nothing was sent or stopped");
        let row = conversation_service::get_by_id(&gone.db.conn, gone.conversation_id).await;
        let row = row.expect("its row");
        assert_eq!((row.status.as_str(), row.turn_failed), ("in_progress", false));
        assert!(gone.bridge.lock().await.get("conn-now").is_some());
        let there = (Some(gone.conversation_id), Some("conn-now".to_string()));
        assert_eq!(gone.is_on("sender-1").await, there);
    }

    /// A conversation nothing has open is opened again for the next message;
    /// when that fails, the chat says why and the sender stays in it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_message_opens_the_conversation_again() {
        use crate::commands::acp::connect_testing::{RefusingAgent, REFUSAL};

        let tmp = tempfile::tempdir().unwrap();
        let agent = RefusingAgent::register(tmp.path());
        let db = fresh_in_memory_db().await;
        let channel_id = seed_chat_channel(&db).await;
        let folder_id = seed_folder(&db, &tmp.path().to_string_lossy()).await;
        let conv_id = seed_conversation(&db, folder_id, agent.agent_type).await;
        conversation_service::bind_external_id(&db.conn, conv_id, "s-held", &[])
            .await
            .expect("the conversation has a session");
        sender_context_service::update_session(
            &db.conn,
            channel_id,
            "sender-1",
            Some(conv_id),
            None,
        )
        .await
        .expect("sender session");

        let message = temp_env::async_with_vars(
            crate::skills::test_support::hermetic_home_vars(tmp.path()),
            handle_followup(FollowupRequest {
                db: &db.conn,
                text: "go on",
                channel_id,
                sender_id: "sender-1",
                target: &ChannelMessageTarget::channel(channel_id),
                conn_mgr: &ConnectionManager::new(),
                emitter: &EventEmitter::Noop,
                bridge: &Arc::new(Mutex::new(SessionBridge::new())),
                data_dir: &tmp.path().join("data"),
                lang: Lang::En,
                prefix: "/",
            }),
        )
        .await;

        assert!(message.body.contains(REFUSAL), "{}", message.body);
        let ctx = sender_context_service::get_or_create(&db.conn, channel_id, "sender-1")
            .await
            .expect("the sender");
        assert_eq!(ctx.current_conversation_id, Some(conv_id));
    }

    #[test]
    fn parses_builtin_agent_names_in_the_spellings_users_type() {
        assert_eq!(parse_agent_type("claude_code"), Some(AgentType::ClaudeCode));
        assert_eq!(parse_agent_type("claude-code"), Some(AgentType::ClaudeCode));
        assert_eq!(parse_agent_type("Claude Code"), Some(AgentType::ClaudeCode));
        assert_eq!(parse_agent_type("  codex  "), Some(AgentType::Codex));
        assert_eq!(parse_agent_type("not-an-agent"), None);
    }

    #[test]
    fn parses_custom_agents_without_mangling_dashes_in_their_ids() {
        // `hydrate` publishes a process-global map; share the registry's own
        // lock so this can't race the custom-registry tests.
        let _guard = crate::acp::custom_registry::hydrate_test_guard();
        let def = crate::acp::custom_registry::CustomAgentDef {
            registry_id: "chat-cmd-qwen-code".into(),
            name: "Qwen Code".into(),
            description: String::new(),
            version: "0.21.0".into(),
            distribution_kind: crate::acp::custom_registry::CustomDistributionKind::Npx,
            spec: crate::acp::custom_registry::CustomAgentSpec {
                npx: Some(crate::acp::custom_registry::NpxSpec {
                    package: "@qwen-code/qwen-code@0.21.0".into(),
                    cmd: Some("qwen".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            icon_url: None,
            skills_shared_store: false,
            skills_dir: None,
            source: Default::default(),
            version_probe: None,
            supports_mcp: true,
            client_capabilities: Default::default(),
        };
        crate::acp::custom_registry::hydrate(std::slice::from_ref(&def));

        let expected = AgentType::custom("chat-cmd-qwen-code").unwrap();
        // Full wire form, and the bare id as shown in the agent list. The old
        // `-` → `_` normalization would have produced an unregistered id.
        assert_eq!(
            parse_agent_type("custom:chat-cmd-qwen-code"),
            Some(expected)
        );
        assert_eq!(parse_agent_type("chat-cmd-qwen-code"), Some(expected));
        // Underscore spelling is NOT the registered id, and the built-in
        // normalization must not invent a phantom custom agent from it.
        assert_eq!(parse_agent_type("chat_cmd_qwen_code"), None);
        // An unregistered id is unknown, not a silently-accepted agent —
        // `AgentType::custom` validates a slug's shape, never its existence.
        assert_eq!(parse_agent_type("custom:never-registered"), None);
        assert_eq!(parse_agent_type("never-registered"), None);

        crate::acp::custom_registry::hydrate(&[]);
        assert_eq!(parse_agent_type("chat-cmd-qwen-code"), None);
    }

    /// One option of a permission request, as `connection.rs` passes it on:
    /// the agent's own id and name, the kind normalized.
    fn permission_option(option_id: &str, name: &str, kind: &str) -> PermissionOptionInfo {
        PermissionOptionInfo {
            option_id: option_id.into(),
            name: name.into(),
            kind: kind.into(),
            meta: None,
        }
    }

    /// claude-agent-acp 0.91.0's options for a call the Claude CLI marks
    /// `defaultToNo`: `declineFirstOptionOrder` puts the rejection first, so
    /// the first option turns the call away and the last allows it for good.
    fn decline_first_options() -> Vec<PermissionOptionInfo> {
        vec![
            permission_option("reject", "No", "reject_once"),
            permission_option("allow-once", "Yes", "allow_once"),
            permission_option(
                "allow-with-updates",
                "Yes, and don't ask again",
                "allow_always",
            ),
        ]
    }

    /// A sender whose live session has a permission request with `options`
    /// waiting on it. Returns the receiving end of the session's commands.
    async fn pending_permission_session(
        db: &crate::db::AppDatabase,
        options: Vec<PermissionOptionInfo>,
    ) -> (
        i32,
        ChannelMessageTarget,
        ConnectionManager,
        tokio::sync::mpsc::Receiver<ConnectionCommand>,
        Arc<Mutex<SessionBridge>>,
    ) {
        let channel_id = seed_chat_channel(db).await;
        let folder_id = seed_folder(db, "/tmp/codeg-chat-permission").await;
        let conv_id = seed_conversation(db, folder_id, AgentType::ClaudeCode).await;
        sender_context_service::update_session(
            &db.conn,
            channel_id,
            "sender-1",
            Some(conv_id),
            Some("conn-permission".to_string()),
        )
        .await
        .expect("sender session");
        let conn_mgr = ConnectionManager::new();
        let rx = conn_mgr
            .insert_test_connection_live(
                "conn-permission",
                AgentType::ClaudeCode,
                None,
                EventEmitter::Noop,
            )
            .await;
        let target = ChannelMessageTarget::channel(channel_id);
        let bridge = Arc::new(Mutex::new(SessionBridge::new()));
        bridge.lock().await.register(
            "conn-permission".to_string(),
            ActiveSession {
                channel_id,
                sender_id: "sender-1".to_string(),
                target: target.clone(),
                conversation_id: conv_id,
                connection_id: "conn-permission".to_string(),
                agent_type: AgentType::ClaudeCode,
                content_buffer: String::new(),
                tool_calls: Vec::new(),
                tool_call_inputs: std::collections::HashMap::new(),
                agents: Vec::new(),
                new_agents: Vec::new(),
                last_flushed: Instant::now(),
                pending_prompt: None,
                told_stop: None,
                permission_pending: Some(PendingPermission {
                    request_id: "req-1".to_string(),
                    tool_description: "Bash: rm -rf build".to_string(),
                    options,
                    sent_message_id: None,
                }),
            },
        );
        (channel_id, target, conn_mgr, rx, bridge)
    }

    /// The option the session was answered with, if it was answered.
    fn answered_option(rx: &mut tokio::sync::mpsc::Receiver<ConnectionCommand>) -> Option<String> {
        match rx.try_recv() {
            Ok(ConnectionCommand::RespondPermission {
                request_id,
                option_id,
                origin,
                reply: _,
            }) => {
                assert_eq!(origin, PermissionAnswerOrigin::ChatChannel);
                assert_eq!(request_id, "req-1");
                Some(option_id)
            }
            Ok(_) => panic!("expected a permission response"),
            Err(_) => None,
        }
    }

    /// Plays the connection for the answer `/approve` or `/deny` sends: waits
    /// for it, settles it as `settlement`, and returns its option. The command
    /// waits for the settlement, so this runs beside it (`tokio::join!`).
    async fn settle_answer(
        rx: &mut tokio::sync::mpsc::Receiver<ConnectionCommand>,
        settlement: crate::acp::ext_permission::PermissionSettlement,
    ) -> Option<String> {
        match rx.recv().await {
            Some(ConnectionCommand::RespondPermission {
                request_id,
                option_id,
                origin,
                reply,
            }) => {
                assert_eq!(origin, PermissionAnswerOrigin::ChatChannel);
                assert_eq!(request_id, "req-1");
                let _ = reply.send(settlement);
                Some(option_id)
            }
            Some(_) => panic!("expected a permission response"),
            None => None,
        }
    }

    async fn pending_request_id(bridge: &Arc<Mutex<SessionBridge>>) -> Option<String> {
        bridge
            .lock()
            .await
            .get("conn-permission")
            .and_then(|s| s.permission_pending.as_ref())
            .map(|p| p.request_id.clone())
    }

    #[tokio::test]
    async fn deny_rejects_once_when_the_rejection_leads() {
        // Picked by position, `/deny` took the last option — here the one that
        // allows the call for good, so saying no wrote a standing yes.
        let db = fresh_in_memory_db().await;
        let (channel_id, target, conn_mgr, mut rx, bridge) =
            pending_permission_session(&db, decline_first_options()).await;

        let (_, answered) = tokio::join!(
            handle_permission_response(
                false,
                false,
                &db.conn,
                channel_id,
                "sender-1",
                &target,
                &conn_mgr,
                &bridge,
                Lang::En,
            ),
            settle_answer(
                &mut rx,
                crate::acp::ext_permission::PermissionSettlement::Settled
            ),
        );

        assert_eq!(answered.as_deref(), Some("reject"));
        assert_eq!(pending_request_id(&bridge).await, None);
    }

    #[tokio::test]
    async fn approve_allows_once_when_the_rejection_leads() {
        // Picked by position, `/approve` took the first option — here the
        // rejection.
        let db = fresh_in_memory_db().await;
        let (channel_id, target, conn_mgr, mut rx, bridge) =
            pending_permission_session(&db, decline_first_options()).await;

        let (_, answered) = tokio::join!(
            handle_permission_response(
                true,
                false,
                &db.conn,
                channel_id,
                "sender-1",
                &target,
                &conn_mgr,
                &bridge,
                Lang::En,
            ),
            settle_answer(
                &mut rx,
                crate::acp::ext_permission::PermissionSettlement::Settled
            ),
        );

        assert_eq!(answered.as_deref(), Some("allow-once"));
        assert_eq!(pending_request_id(&bridge).await, None);
    }

    #[tokio::test]
    async fn approve_always_that_did_not_settle_turns_nothing_on() {
        // The request was answered first in codeg (or withdrawn) before the
        // command reached it: `/approve always` took no effect, so neither
        // does the auto-approve it would have switched on.
        let db = fresh_in_memory_db().await;
        let (channel_id, target, conn_mgr, mut rx, bridge) =
            pending_permission_session(&db, decline_first_options()).await;

        let (reply, answered) = tokio::join!(
            handle_permission_response(
                true,
                true,
                &db.conn,
                channel_id,
                "sender-1",
                &target,
                &conn_mgr,
                &bridge,
                Lang::En,
            ),
            settle_answer(
                &mut rx,
                crate::acp::ext_permission::PermissionSettlement::NotFound
            ),
        );

        assert_eq!(answered.as_deref(), Some("allow-once"));
        assert_eq!(reply.body, i18n::no_pending_permission(Lang::En));
        let ctx = sender_context_service::get_or_create(&db.conn, channel_id, "sender-1")
            .await
            .unwrap();
        assert!(!ctx.auto_approve);
    }

    #[tokio::test]
    async fn approve_always_grants_nothing_standing() {
        // `/approve always` turns on codeg's own auto-approve for this sender;
        // it never asks the agent to remember the call. With no allow-once
        // option on offer, the request stays where it was — for the card in
        // codeg, or for `/deny` — and auto-approve stays off.
        let db = fresh_in_memory_db().await;
        let options = vec![
            permission_option(
                "allow-with-updates",
                "Yes, and don't ask again",
                "allow_always",
            ),
            permission_option("reject", "No", "reject_once"),
        ];
        let (channel_id, target, conn_mgr, mut rx, bridge) =
            pending_permission_session(&db, options).await;

        let reply = handle_permission_response(
            true,
            true,
            &db.conn,
            channel_id,
            "sender-1",
            &target,
            &conn_mgr,
            &bridge,
            Lang::En,
        )
        .await;

        assert_eq!(answered_option(&mut rx), None);
        assert_eq!(pending_request_id(&bridge).await.as_deref(), Some("req-1"));
        assert_eq!(reply.body, i18n::no_allow_once_option(Lang::En));
        let ctx = sender_context_service::get_or_create(&db.conn, channel_id, "sender-1")
            .await
            .unwrap();
        assert!(!ctx.auto_approve);
    }

    #[tokio::test]
    async fn deny_sets_no_standing_rejection() {
        // A `reject_always` writes a rule into the agent's settings as surely
        // as an `allow_always`; `/deny` asked for neither.
        let db = fresh_in_memory_db().await;
        let options = vec![
            permission_option("allow-once", "Yes", "allow_once"),
            permission_option("reject-always", "No, and don't ask again", "reject_always"),
        ];
        let (channel_id, target, conn_mgr, mut rx, bridge) =
            pending_permission_session(&db, options).await;

        let reply = handle_permission_response(
            false,
            false,
            &db.conn,
            channel_id,
            "sender-1",
            &target,
            &conn_mgr,
            &bridge,
            Lang::En,
        )
        .await;

        assert_eq!(answered_option(&mut rx), None);
        assert_eq!(pending_request_id(&bridge).await.as_deref(), Some("req-1"));
        assert_eq!(reply.body, i18n::no_reject_once_option(Lang::En));
    }

    #[test]
    fn a_refused_message_is_an_info_reply_with_the_extensions_reason() {
        let reply = prompt_denied_message(Lang::En, "no tickets in prompts");
        assert_eq!(reply.level, MessageLevel::Info);
        assert_eq!(
            reply.body,
            format!(
                "{}no tickets in prompts",
                i18n::prompt_denied_label(Lang::En)
            )
        );
    }

    #[tokio::test]
    async fn handle_folder_path_broadcasts_folder_upsert() {
        use crate::web::event_bridge::{WebEventBroadcaster, FOLDER_CHANGED_EVENT};

        let db = fresh_in_memory_db().await;
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut rx = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster);

        let reply = handle_folder(
            &db.conn,
            &emitter,
            "/tmp/codeg-chat-channel-folder",
            1,
            "sender-1",
            Lang::En,
            "/",
        )
        .await;
        assert_eq!(reply.level, MessageLevel::Info);

        let evt = rx
            .try_recv()
            .expect("adding a folder by path must broadcast folder://changed");
        assert_eq!(evt.channel, FOLDER_CHANGED_EVENT);
        assert_eq!(evt.payload["kind"], "upsert");
        assert_eq!(evt.payload["folder"]["path"], "/tmp/codeg-chat-channel-folder");
    }

    #[tokio::test]
    async fn handle_folder_index_selection_does_not_broadcast_closed_folder() {
        use crate::web::event_bridge::WebEventBroadcaster;

        let db = fresh_in_memory_db().await;
        let added = folder_service::add_folder(&db.conn, "/tmp/codeg-chat-channel-closed")
            .await
            .expect("seed folder");
        folder_service::set_folder_open(&db.conn, added.id, false)
            .await
            .expect("close folder");

        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut rx = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster);

        let reply = handle_folder(&db.conn, &emitter, "1", 1, "sender-1", Lang::En, "/").await;
        assert_eq!(reply.level, MessageLevel::Info);
        assert!(
            rx.try_recv().is_err(),
            "selecting an existing closed folder by index must not reopen or broadcast it"
        );
    }
}
