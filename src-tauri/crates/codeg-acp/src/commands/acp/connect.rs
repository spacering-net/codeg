//! Connect: launch presets, connect selection, `acp_connect` and the live-session commands.

use super::*;

use codeg_protocol::agent::{AgentInstanceId, NoSource, PickOutcome, PickReason, ResolvedLaunch};

use crate::acp::account_moves::MODE_OPTION;
use crate::acp::connect_requests::Connected;
#[cfg(feature = "tauri-runtime")]
use crate::acp::connect_requests::ConnectReply;
use crate::acp::current_connection::RunsOn;
use crate::acp::delegation::instances::conversation_of_session;
#[cfg(feature = "tauri-runtime")]
use crate::acp::send_requests::{ClientPrompt, PromptDelivery};
use crate::acp::stderr_tail::sanitize_diagnostic;
use crate::db::service::{agent_instance_service, conversation_source_service};
use crate::sources::before::{self, SourceError};
use crate::sources::picker::{self, PickFor, PickRequest};
use crate::sources::{announce, start};

/// grok's real `--permission-mode` enum (docs.x.ai / verified against the
/// 0.2.99 binary). codeg historically wrote a codeg-invented
/// `permission_mode = "always-approve"` / `"ask"` into `~/.grok/config.toml`,
/// neither of which grok accepts — `grok --permission-mode always-approve`
/// errors out. `migrate_grok_permission_mode` maps those legacy markers onto the
/// real modes so the settings dropdown, the launch flag, and grok's own TUI all
/// agree.
pub(super) const GROK_PERMISSION_MODES: &[&str] = &[
    "default",
    "acceptEdits",
    "auto",
    "dontAsk",
    "bypassPermissions",
    "plan",
];

/// Pure helper: the `--permission-mode` value this Grok `config.toml` should hand
/// the ACP launch, or `None` to pass no flag. `default` (grok's own default —
/// ACP permission requests flow to codeg's UI) and unset/unrecognized values map
/// to `None`, preserving the historical "ask" behaviour where codeg prompts.
///
/// `acceptEdits` passes no flag either: since Grok 1.0.104, `grok
/// --permission-mode acceptEdits agent stdio` exits before answering
/// `initialize` ("only supported when the session runs on the daemon"), and on
/// 1.0.98 the flag was accepted but an edit still asked. Without it the session
/// starts and asks for edits; the value stays in config.toml for Grok itself.
pub(super) fn grok_config_permission_mode(config_toml: &str) -> Option<String> {
    parse_grok_settings(config_toml)
        .permission_mode
        .filter(|m| {
            !matches!(m.as_str(), "default" | "acceptEdits")
                && GROK_PERMISSION_MODES.contains(&m.as_str())
        })
}

/// The `--permission-mode <value>` Grok's ACP launch should carry, read from the
/// global `~/.grok/config.toml` `[ui].permission_mode` (legacy-migrated by
/// `parse_grok_settings`). Best-effort: a missing/unreadable/`default` config
/// yields `None`, so the default preserves codeg's ability to prompt for approvals.
pub fn grok_launch_permission_mode() -> Option<String> {
    grok_launch_permission_mode_for_env(&BTreeMap::new())
}

/// [`grok_launch_permission_mode`] read from the home the grok launched with
/// `launch_env` reads ([`agent_native_home`]), so an agent on a second home
/// never takes another home's permission mode. A home that cannot be located
/// yields no flag: a launch preset read from the wrong file is worse than none.
pub fn grok_launch_permission_mode_for_env(
    launch_env: &BTreeMap<String, String>,
) -> Option<String> {
    load_grok_config_toml_raw(launch_env).and_then(|raw| grok_config_permission_mode(&raw))
}

/// What a connect replays on the session, and which conversation row the
/// connection is bound to for persisting its selection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectSelection {
    pub mode_id: Option<String>,
    pub config_values: BTreeMap<String, String>,
    /// The conversation row resolved for this connect; `None` for a draft.
    pub row_id: Option<i32>,
    /// That row's folder; `None` without a row.
    pub folder_id: Option<i32>,
    /// The row's pending composer mode, restored onto the connection.
    pub composer_mode_id: Option<String>,
    /// The mode the user picked in Codeg: what a client or a task asks for, and
    /// of a row's own selection what that says.
    pub picked_mode: Option<String>,
}

/// The mode among `mode_id` and `config_values`: many defaults keep it there.
fn mode_among(
    mode_id: Option<&String>,
    config_values: &BTreeMap<String, String>,
) -> Option<String> {
    let mode = mode_id.filter(|mode| !mode.is_empty());
    mode.or_else(|| config_values.get(MODE_OPTION)).cloned()
}

/// Resolve the selection a connect replays (codeg#1179).
///
/// The row is `conversation_id` when it is live and runs `agent_type`, else —
/// given `session_id` — the live row holding `(session_id, agent_type)`.
///
/// - Row with a stored selection → ONLY that is replayed; the client's
///   new-conversation default never reaches an existing conversation, and an
///   option the snapshot lacks is left to the resumed agent.
/// - Row without one (legacy NULL / unparsable) → once, then frozen by the
///   persister: a to-do task's CURRENT conversation whose task names the
///   row's agent replays the task's tuple; any other task row (agent differs)
///   or an automation run's row replays nothing (the resumed agent's own
///   selection gets frozen); only an ordinary conversation takes the client's
///   default.
/// - No row (draft) → the client's default.
///
/// The row, the task binding and the automation-run link are read in ONE read
/// transaction under the persister lock, so it never mixes a pre-relink NULL
/// selection with a post-relink "no owner" and never reads mid-write.
pub async fn resolve_connect_selection(
    db: &sea_orm::DatabaseConnection,
    manager: &ConnectionManager,
    instance: &AgentInstanceId,
    conversation_id: Option<i32>,
    session_id: Option<&str>,
    client_mode_id: Option<String>,
    client_config_values: BTreeMap<String, String>,
) -> ConnectSelection {
    let client = ConnectSelection {
        picked_mode: mode_among(client_mode_id.as_ref(), &client_config_values),
        mode_id: client_mode_id,
        config_values: client_config_values,
        row_id: None,
        folder_id: None,
        composer_mode_id: None,
    };
    let _guard = manager.selection.lock().await;
    match resolve_connect_selection_tx(db, instance, conversation_id, session_id, &client).await
    {
        Ok(sel) => sel,
        Err(e) => {
            tracing::warn!(target: "codeg_lib::commands::acp", "[ACP] resolve_connect_selection failed, using the client's: {e}");
            client
        }
    }
}

pub(super) async fn resolve_connect_selection_tx(
    db: &sea_orm::DatabaseConnection,
    instance: &AgentInstanceId,
    conversation_id: Option<i32>,
    session_id: Option<&str>,
    client: &ConnectSelection,
) -> Result<ConnectSelection, crate::db::error::DbError> {
    use crate::db::entities::{automation_run, conversation, work_task};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, TransactionTrait};

    let agent_type = instance.kind();
    let agent_str = serde_json::to_value(agent_type)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default();
    let txn = db.begin().await?;
    let mut row = match conversation_id.filter(|id| *id > 0) {
        Some(id) => conversation::Entity::find_by_id(id)
            .filter(conversation::Column::DeletedAt.is_null())
            .one(&txn)
            .await?
            .filter(|r| r.agent_type == agent_str),
        None => None,
    };
    if row.is_none() {
        if let Some(sid) = session_id.filter(|s| !s.is_empty()) {
            row = conversation_of_session(&txn, agent_type, sid, Some(instance)).await?;
        }
    }
    let Some(row) = row else {
        txn.commit().await?;
        return Ok(client.clone());
    };
    if let Some(stored) =
        crate::models::ConversationSelection::parse(row.selector_state.as_deref())
    {
        txn.commit().await?;
        return Ok(ConnectSelection {
            mode_id: stored.mode_id,
            config_values: stored.config_values,
            row_id: Some(row.id),
            folder_id: Some(row.folder_id),
            composer_mode_id: stored.composer_mode_id,
            picked_mode: stored.picked_mode,
        });
    }
    // Legacy row: no selection recorded yet.
    let task = work_task::Entity::find()
        .filter(work_task::Column::ConversationId.eq(row.id))
        .one(&txn)
        .await?;
    let selection = if let Some(task) = task {
        let cfg: crate::models::WorkTaskConfig =
            serde_json::from_str(&task.config).unwrap_or_default();
        let (agent, mode, values) =
            crate::db::service::work_task_service::resolve_agent_config(&txn, task.folder_id, &cfg)
                .await?;
        // The task's pick may name an account of the agent (`kind@slug`).
        let task_agent = agent
            .as_deref()
            .and_then(|raw| raw.parse::<AgentInstanceId>().ok())
            .map(|instance| instance.kind());
        if task_agent == Some(agent_type) {
            ConnectSelection {
                picked_mode: mode_among(mode.as_ref(), &values),
                mode_id: mode,
                config_values: values,
                row_id: Some(row.id),
                folder_id: Some(row.folder_id),
                composer_mode_id: None,
            }
        } else {
            ConnectSelection {
                row_id: Some(row.id),
                folder_id: Some(row.folder_id),
                ..Default::default()
            }
        }
    } else {
        let automation = automation_run::Entity::find()
            .filter(automation_run::Column::ConversationId.eq(row.id))
            .one(&txn)
            .await?;
        if automation.is_some() {
            ConnectSelection {
                row_id: Some(row.id),
                folder_id: Some(row.folder_id),
                ..Default::default()
            }
        } else {
            ConnectSelection {
                row_id: Some(row.id),
                folder_id: Some(row.folder_id),
                ..client.clone()
            }
        }
    };
    txn.commit().await?;
    Ok(selection)
}

/// What a client that connects asks for: the agent it takes the conversation
/// to run on, and what concerns only that one.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectWish {
    pub agent_type: AgentType,
    pub session_id: Option<String>,
    /// The source the user picked for a new conversation; one that has begun
    /// runs on its own, and another is refused ([`resolve_connect`]).
    pub agent_instance: Option<AgentInstanceId>,
    pub mode_id: Option<String>,
    pub config_values: BTreeMap<String, String>,
}

/// Where a client's connect to a conversation leads.
#[derive(Debug, Clone, PartialEq)]
pub enum ConnectBy {
    /// The conversation is open on this connection.
    Open(Connected),
    /// To an agent, asked as this says.
    Wish(ConnectWish),
}

/// What a connect to `conversation_id` opens, settled before anything of the
/// agent `asked` for is looked at: the conversation says what it runs on, not
/// the client, which may have been away while its agent changed.
///
/// A client that follows the conversation (`follow`) gets its live
/// connection, else its row's agent. Any other is refused when it asks for
/// another agent than that: it would show the one and steer the other. When
/// it asks for the right one, that is looked for by the row, unless the row
/// still names the agent the conversation is leaving.
#[codeg_macros::boxed_async]
pub async fn connect_by(
    manager: &ConnectionManager,
    db: &sea_orm::DatabaseConnection,
    conversation_id: Option<i32>,
    follow: bool,
    asked: ConnectWish,
) -> Result<ConnectBy, AcpError> {
    let Some(conversation_id) = conversation_id.filter(|id| *id > 0) else {
        return Ok(ConnectBy::Wish(asked));
    };
    let Some(runs) = runs_on(manager, db, conversation_id).await? else {
        return Ok(ConnectBy::Wish(asked));
    };
    let kind = runs.instance.kind();
    let same = kind == asked.agent_type;
    if !follow {
        if !same {
            return Err(AcpError::protocol(format!(
                "conversation {conversation_id} runs on {kind} now, not on {}: open it again to \
                 continue there",
                asked.agent_type
            )));
        }
        if runs.row.agent_type == kind.as_wire() {
            return Ok(ConnectBy::Wish(asked));
        }
        let on = &runs.instance;
        if let Some(requested) = asked.agent_instance.as_ref().filter(|it| *it != on) {
            return Err(crate::acp::manager::wrong_account(conversation_id, on, requested));
        }
    }
    if let Some(connection_id) = runs.connection_id {
        let open = Connected::new(connection_id, false, runs.instance);
        return Ok(ConnectBy::Open(open));
    }
    // A source is the client's to name only where nothing says one yet.
    let undecided = before::undecided(db, &runs.row)
        .await
        .map_err(|e| unread(conversation_id, e))?;
    let session_id = runs.row.external_id.filter(|id| !id.is_empty());
    Ok(ConnectBy::Wish(if same {
        ConnectWish {
            session_id: session_id.or(asked.session_id),
            agent_instance: asked.agent_instance.filter(|_| undecided),
            ..asked
        }
    } else {
        ConnectWish {
            agent_type: kind,
            session_id,
            agent_instance: None,
            mode_id: None,
            config_values: BTreeMap::new(),
        }
    }))
}

/// [`ConnectionManager::runs_on`] for a client that asks.
async fn runs_on(
    manager: &ConnectionManager,
    db: &sea_orm::DatabaseConnection,
    conversation_id: i32,
) -> Result<Option<RunsOn>, AcpError> {
    manager
        .runs_on(db, conversation_id)
        .await
        .map_err(|e| unread(conversation_id, e))
}

fn unread(conversation_id: i32, error: impl std::fmt::Display) -> AcpError {
    AcpError::protocol(format!(
        "conversation {conversation_id}: what it runs on could not be read: {error}"
    ))
}

/// Where a person's connect opens a conversation.
#[derive(Debug, Clone, PartialEq)]
pub enum ConnectOn {
    /// It is open on this connection.
    Open(Connected),
    New {
        instance: AgentInstanceId,
        /// Why it begins there, of one that hasn't begun
        /// ([`ConnectionManager::note_picked`]).
        reason: Option<PickReason>,
    },
}

/// Where the conversation a person opens goes on, or a new one begins: on
/// `requested`, their pick, else where the rules say. An error when that is
/// theirs to choose first (`AcpError::NoSource`). `owner`: the label of the
/// connection they open.
#[allow(clippy::too_many_arguments)]
#[codeg_macros::boxed_async]
pub async fn resolve_connect(
    manager: &ConnectionManager,
    db: &AppDatabase,
    data_dir: &Path,
    emitter: &EventEmitter,
    agent_type: AgentType,
    conversation_id: Option<i32>,
    session_id: Option<&str>,
    requested: Option<AgentInstanceId>,
    working_dir: Option<&str>,
    owner: &str,
) -> Result<ConnectOn, AcpError> {
    let conn = &db.conn;
    let unread = |e: String| AcpError::protocol(e);
    let row = conversation_row_for_connect(
        conn,
        agent_type,
        conversation_id,
        session_id,
        requested.as_ref(),
    )
    .await
    .map_err(|e| unread(e.to_string()))?;
    if let Some(row) = row.as_ref().filter(|row| before::has_session(row)) {
        if let Some(open) = before::before_open(manager, row.id, owner).await? {
            let on = manager.source_of(&open).await;
            let on = on.unwrap_or_else(|| AgentInstanceId::default_for(agent_type));
            return Ok(ConnectOn::Open(Connected::new(open, false, on)));
        }
        let instance =
            resolve_connect_instance(conn, agent_type, Some(row.id), session_id, requested)
                .await?;
        return Ok(ConnectOn::New {
            instance,
            reason: None,
        });
    }

    let folder_id = match &row {
        Some(row) => Some(row.folder_id),
        None => draft_folder_id(conn, working_dir).await,
    };
    let by_hand = requested.is_some();
    let mut next = None;
    // The source it is to begin on already, and why.
    let named = match &row {
        Some(row) => {
            let remembered = conversation_source_service::get(conn, row.id)
                .await
                .map_err(|e| unread(e.to_string()))?;
            next = remembered
                .as_ref()
                .and_then(conversation_source_service::next_of);
            let undecided = before::undecided(conn, row)
                .await
                .map_err(|e| unread(e.to_string()))?;
            if let Some(next) = &next {
                Some((next.instance.clone(), Some(PickReason::ByHand)))
            } else if undecided {
                requested.map(|requested| (requested, Some(PickReason::ByHand)))
            } else {
                let instance =
                    resolve_connect_instance(conn, agent_type, Some(row.id), None, requested)
                        .await?;
                match remembered
                    .as_ref()
                    .and_then(conversation_source_service::reason_of)
                {
                    // The rules are asked again until it begins.
                    Some(PickReason::Rule { .. } | PickReason::Only) => None,
                    reason => Some((instance, reason)),
                }
            }
        }
        None => requested.map(|requested| (requested, Some(PickReason::ByHand))),
    };
    let (instance, reason) = match named {
        Some((instance, reason)) => {
            if instance.kind() != agent_type {
                return Err(AcpError::protocol(format!(
                    "{instance} is not a connection of {agent_type}"
                )));
            }
            let gone = picker::gone(db, data_dir, &instance, folder_id)
                .await
                .map_err(|e| unread(e.to_string()))?;
            if let Some(because) = gone {
                return Err(SourceError::Gone { instance, because }.into());
            }
            (instance, reason)
        }
        None => {
            let request = PickRequest {
                kind: agent_type,
                folder_id,
                for_whom: PickFor::User,
                fixed: None,
            };
            let outcome = start::pick(db, data_dir, request)
                .await
                .map_err(|e| unread(e.to_string()))?;
            match outcome {
                PickOutcome::Picked(picked) => (picked.instance, Some(picked.reason)),
                outcome => {
                    let nothing = before::nothing_picked(conn, agent_type, outcome).await;
                    return Err(nothing.into());
                }
            }
        }
    };

    let written = async {
        if let (Some(row), Some(reason)) = (&row, &reason) {
            before::write_first_source(conn, row.id, &instance, reason).await?;
            if let Some(next) = &next {
                conversation_source_service::clear_next(conn, row.id, next).await?;
            }
        }
        if by_hand || next.is_some() {
            agent_instance_service::mark_chosen(conn, &instance, chrono::Utc::now()).await?;
            announce(emitter, agent_type);
        }
        Ok::<_, crate::db::error::DbError>(())
    };
    written.await.map_err(|e| unread(e.to_string()))?;
    Ok(ConnectOn::New { instance, reason })
}

/// The instance a connection to a conversation of `agent_type` runs on: the
/// one its row was written with (NULL: the kind's default one), the row found
/// by `conversation_id` or else by the session it holds (`session_id`), as
/// [`resolve_connect_selection`] finds it. A `requested` instance (the
/// client's pick) other than the row's is refused: moving a conversation to
/// another source is not a connect. A draft with no row yet starts on
/// `requested`, else on the default one. `requested` of another kind is
/// refused.
#[codeg_macros::boxed_async]
pub async fn resolve_connect_instance(
    db: &sea_orm::DatabaseConnection,
    agent_type: AgentType,
    conversation_id: Option<i32>,
    session_id: Option<&str>,
    requested: Option<AgentInstanceId>,
) -> Result<AgentInstanceId, AcpError> {
    if let Some(requested) = requested.as_ref() {
        if requested.kind() != agent_type {
            return Err(AcpError::protocol(format!(
                "{requested} is not an instance of {agent_type}"
            )));
        }
    }
    let default = || AgentInstanceId::default_for(agent_type);
    let row = conversation_row_for_connect(
        db,
        agent_type,
        conversation_id,
        session_id,
        requested.as_ref(),
    )
    .await
    .map_err(|e| AcpError::protocol(e.to_string()))?;
    let Some(row) = row else {
        return Ok(requested.unwrap_or_else(default));
    };
    let recorded = crate::acp::delegation::instances::conversation_instance(
        agent_type,
        row.agent_instance.as_deref(),
    );
    if let Some(requested) = requested.filter(|requested| *requested != recorded) {
        return Err(crate::acp::manager::wrong_account(row.id, &recorded, &requested));
    }
    Ok(recorded)
}

/// The instance conversation `conversation_id` of `agent_type` runs on: the
/// one its row recorded, else (a NULL column, a row that is gone) the kind's
/// default instance. A failed read is an error: a session is never resumed
/// on an account it may not live in.
#[codeg_macros::boxed_async]
pub async fn instance_of_conversation(
    db: &sea_orm::DatabaseConnection,
    conversation_id: i32,
    agent_type: AgentType,
) -> Result<AgentInstanceId, AcpError> {
    use crate::acp::delegation::instances::{conversation_column, conversation_instance};
    let column = conversation_column(db, conversation_id).await.map_err(|e| {
        AcpError::protocol(format!(
            "conversation {conversation_id}: its account could not be read: {e}"
        ))
    })?;
    Ok(conversation_instance(agent_type, column.as_deref()))
}

/// The account a viewer of session `session_id`, which it knows no row of,
/// attaches on: the one the row holding it runs on; `None` with no row of
/// `agent_type`.
async fn expected_session_instance(
    db: &sea_orm::DatabaseConnection,
    agent_type: AgentType,
    session_id: Option<&str>,
) -> Result<Option<AgentInstanceId>, AcpError> {
    let row = conversation_row_for_connect(db, agent_type, None, session_id, None)
        .await
        .map_err(|e| AcpError::protocol(format!("the session's account could not be read: {e}")))?;
    Ok(row.map(|row| {
        crate::acp::delegation::instances::conversation_instance(
            agent_type,
            row.agent_instance.as_deref(),
        )
    }))
}

/// The live conversation row a connect names: by `conversation_id` when it
/// is one of `agent_type`, else the one holding session `session_id`
/// (`requested`'s, where accounts hold copies of it).
async fn conversation_row_for_connect(
    db: &sea_orm::DatabaseConnection,
    agent_type: AgentType,
    conversation_id: Option<i32>,
    session_id: Option<&str>,
    requested: Option<&AgentInstanceId>,
) -> Result<Option<crate::db::entities::conversation::Model>, sea_orm::DbErr> {
    use crate::db::entities::conversation;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    let agent_str = agent_type.as_wire().into_owned();
    if let Some(id) = conversation_id.filter(|id| *id > 0) {
        let row = conversation::Entity::find_by_id(id)
            .filter(conversation::Column::DeletedAt.is_null())
            .one(db)
            .await?
            .filter(|row| row.agent_type == agent_str);
        if row.is_some() {
            return Ok(row);
        }
    }
    let Some(sid) = session_id.filter(|sid| !sid.is_empty()) else {
        return Ok(None);
    };
    conversation_of_session(db, agent_type, sid, requested).await
}

/// [`resolve_connect_selection`] + spawn + bind: the connect path every
/// user-facing entry point (Tauri, web, chat channel) shares.
///
/// A connection that ended before it could be bound — a resume the agent
/// refused during its handshake, or a session it lost — is an error with the
/// reason it gave (`SessionNotOpened`), or, when it gave none, that of a
/// closed one (`ConnectionNotFound`): the web client's attach and the chat
/// channel's routing need a live connection, and have no other way to learn
/// it is gone. The desktop app reads such an ending from the connection's own
/// events instead (see [`spawn_and_bind_conversation_selection`]).
#[allow(clippy::too_many_arguments)]
#[codeg_macros::boxed_async]
pub async fn spawn_with_conversation_selection(
    manager: &ConnectionManager,
    db: &sea_orm::DatabaseConnection,
    instance: AgentInstanceId,
    working_dir: Option<String>,
    session_id: Option<String>,
    launch: ResolvedLaunch,
    owner_window_label: String,
    emitter: EventEmitter,
    conversation_id: Option<i32>,
    client_mode_id: Option<String>,
    client_config_values: BTreeMap<String, String>,
) -> Result<String, AcpError> {
    let spawned = spawn_and_bind_conversation_selection(
        manager,
        db,
        instance,
        working_dir,
        session_id,
        launch,
        owner_window_label,
        emitter,
        conversation_id,
        client_mode_id,
        client_config_values,
    )
    .await?;
    spawned.bound?;
    Ok(spawned.connection_id)
}

/// A spawned connection, and whether binding it to its conversation's row
/// worked (`Err` only when the connection had already ended, with its reason
/// if it gave one).
pub struct SpawnedConversationConnection {
    pub connection_id: String,
    /// It was open already.
    pub reused: bool,
    pub bound: Result<(), AcpError>,
}

/// [`spawn_with_conversation_selection`] that hands the connection back even
/// when it ended before the bind, saying so in `bound`.
///
/// For the desktop app's `acp_connect`: its client buffers every event of a
/// connection it has not routed yet and replays them once it has the id, so a
/// resume that ended during its handshake still shows why — the error with its
/// code, or `SessionLoadFailed` and its banner (a codex session another
/// process holds is `session_busy`, with Reload). Refusing the id instead
/// showed every such ending as a bare "connection not found".
#[allow(clippy::too_many_arguments)]
#[codeg_macros::boxed_async]
pub async fn spawn_and_bind_conversation_selection(
    manager: &ConnectionManager,
    db: &sea_orm::DatabaseConnection,
    instance: AgentInstanceId,
    working_dir: Option<String>,
    session_id: Option<String>,
    launch: ResolvedLaunch,
    owner_window_label: String,
    emitter: EventEmitter,
    conversation_id: Option<i32>,
    client_mode_id: Option<String>,
    client_config_values: BTreeMap<String, String>,
) -> Result<SpawnedConversationConnection, AcpError> {
    let selection = resolve_connect_selection(
        db,
        manager,
        &instance,
        conversation_id,
        session_id.as_deref(),
        client_mode_id,
        client_config_values,
    )
    .await;
    // The resolved row (and its folder) are told to `session.open.before`
    // and the extensions' session events; binding is unchanged (below). A
    // draft has no row yet: its folder is the one it is opened in, when the
    // working directory is a workspace folder's path.
    let folder_id = match selection.folder_id {
        Some(folder_id) => Some(folder_id),
        None => draft_folder_id(db, working_dir.as_deref()).await,
    };
    // The row this connect opens runs on the source it was written with
    // (NULL: the default one), checked before its agent starts: a connect on
    // another is refused, and nothing is written (`check_launch_instance`).
    if let Some(row_id) = selection.row_id {
        crate::acp::manager::check_launch_instance(db, row_id, &instance).await?;
    }
    let spawned = manager
        .spawn_agent_for_conversation(
            crate::acp::ext_launch::LaunchPurpose::Session,
            instance,
            working_dir,
            session_id,
            launch,
            owner_window_label,
            emitter,
            selection.mode_id.clone(),
            selection.config_values.clone(),
            selection.row_id,
            folder_id,
        )
        .await?;
    let connection_id = spawned.connection_id;
    let reused = spawned.reused;
    if let Some(picked) = selection.picked_mode.filter(|_| !reused) {
        manager.note_picked_mode(&connection_id, &picked).await;
    }
    // Before returning, so a setter right after connect finds the binding.
    let bound = match (spawned.failure, selection.row_id) {
        (Some(failure), _) => Err(AcpError::SessionNotOpened {
            message: sanitize_diagnostic(&failure.message),
            code: failure.code,
        }),
        (None, Some(row_id)) => {
            manager
                .bind_selection_conversation(&connection_id, row_id, selection.composer_mode_id)
                .await
        }
        (None, None) => Ok(()),
    };
    Ok(SpawnedConversationConnection {
        connection_id,
        reused,
        bound,
    })
}

/// The workspace folder a draft opened in `working_dir` belongs to: the live
/// folder whose path is exactly `working_dir` (a draft's working directory is
/// its folder's stored path). `None` without a working directory, when no
/// folder has that path, or when the lookup fails (only the extensions are
/// told it; the connection does not depend on it).
pub(super) async fn draft_folder_id(
    db: &sea_orm::DatabaseConnection,
    working_dir: Option<&str>,
) -> Option<i32> {
    let path = working_dir.filter(|path| !path.is_empty())?;
    match crate::db::service::folder_service::live_folder_id_by_path(db, path).await {
        Ok(folder_id) => folder_id,
        Err(error) => {
            tracing::debug!(
                target: "codeg_lib::commands::acp",
                "[ACP] draft folder lookup failed: {error}"
            );
            None
        }
    }
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
#[codeg_macros::boxed_async]
pub async fn acp_connect(
    agent_type: AgentType,
    working_dir: Option<String>,
    session_id: Option<String>,
    preferred_mode_id: Option<String>,
    preferred_config_values: Option<BTreeMap<String, String>>,
    conversation_id: Option<i32>,
    // The source the user picked for a new conversation; one that has begun
    // runs on its own, and another is refused (`resolve_connect`).
    agent_instance: Option<AgentInstanceId>,
    // Lead to what the conversation runs on, whatever `agent_type` says, and
    // tell which that is (`connect_by`).
    follow: Option<bool>,
    manager: State<'_, ConnectionManager>,
    db: State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<ConnectReply, AcpError> {
    // Resolve through the effective data dir so a custom `CODEG_DATA_DIR`
    // reaches the credential helper script the agent's git subprocess
    // will execute. `acp_connect` may be called before the app data dir
    // exists on disk (first launch); fall back to a sentinel that the
    // credential helper treats as "no credentials configured".
    let app_data_dir = app_handle
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    let follow = follow.unwrap_or(false);
    let asked = ConnectWish {
        agent_type,
        session_id,
        agent_instance,
        mode_id: preferred_mode_id,
        config_values: preferred_config_values.unwrap_or_default(),
    };
    // The window follows the connection from here on. A client over a network
    // says so as it attaches.
    let reply = |connected: Connected| {
        manager.connect_arrived(&connected.connection_id);
        Ok(ConnectReply::new(connected, follow))
    };
    let wish = match connect_by(&manager, &db.conn, conversation_id, follow, asked).await? {
        ConnectBy::Open(connected) => return reply(connected),
        ConnectBy::Wish(wish) => wish,
    };
    let ConnectWish {
        agent_type,
        session_id,
        ..
    } = wish;
    // Guard: the session page must never trigger a download or install.
    // If the agent isn't ready, return SdkNotInstalled here so the frontend
    // can prompt the user to install it from Agent Settings.
    verify_agent_installed(agent_type).await?;

    let emitter = EventEmitter::from_app(&app_handle);
    let on = resolve_connect(
        &manager,
        &db,
        &app_data_dir,
        &emitter,
        agent_type,
        conversation_id,
        session_id.as_deref(),
        wish.agent_instance,
        working_dir.as_deref(),
        window.label(),
    )
    .await?;
    let (instance, reason) = match on {
        ConnectOn::Open(connected) => return reply(connected),
        ConnectOn::New { instance, reason } => (instance, reason),
    };
    let launch = resolve_for_spawn(&db, &instance, session_id.as_deref(), &app_data_dir).await?;
    let spawned = spawn_and_bind_conversation_selection(
        &manager,
        &db.conn,
        instance.clone(),
        working_dir,
        session_id,
        launch,
        window.label().to_string(),
        emitter,
        conversation_id,
        wish.mode_id,
        wish.config_values,
    )
    .await?;
    if let Err(e) = spawned.bound {
        // Ended during its handshake: the webview replays the connection's
        // buffered events once it routes this id, which say why.
        tracing::info!(target: "codeg_lib::commands::acp", 
            "[ACP] connection {} ended before its conversation could be bound: {e}",
            spawned.connection_id
        );
    }
    if let Some(reason) = reason {
        manager.note_picked(&spawned.connection_id, reason);
    }
    let connected = Connected::new(spawned.connection_id, !spawned.reused, instance);
    reply(connected)
}

/// Shared core for `acp_prewarm` (desktop Tauri command and Axum web handler).
///
/// Silently warms a standby connection for `(agent_type, working_dir)` in the
/// background if the agent is installed, enabled, and not already warm/warming.
/// Never triggers an install or surfaces a user-facing error on failure.
#[allow(clippy::too_many_arguments)]
#[codeg_macros::boxed_async]
pub async fn acp_prewarm_core(
    manager: &ConnectionManager,
    db: &AppDatabase,
    data_dir: &std::path::Path,
    agent_type: AgentType,
    working_dir: Option<String>,
    owner_window_label: String,
    emitter: EventEmitter,
    preferred_mode_id: Option<String>,
    preferred_config_values: BTreeMap<String, String>,
) -> Result<bool, AcpError> {
    if verify_agent_installed(agent_type).await.is_err() {
        return Ok(false);
    }
    let instance = AgentInstanceId::default_for(agent_type);
    let launch = match resolve_for_spawn(db, &instance, None, data_dir).await {
        Ok(launch) => launch,
        Err(_) => return Ok(false),
    };
    Ok(manager
        .prewarm_agent(
            instance,
            working_dir,
            launch,
            owner_window_label,
            emitter,
            preferred_mode_id,
            preferred_config_values,
        )
        .await)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
#[codeg_macros::boxed_async]
pub async fn acp_prewarm(
    agent_type: AgentType,
    working_dir: Option<String>,
    preferred_mode_id: Option<String>,
    preferred_config_values: Option<BTreeMap<String, String>>,
    manager: State<'_, ConnectionManager>,
    db: State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<bool, AcpError> {
    let app_data_dir = app_handle
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    let emitter = EventEmitter::from_app(&app_handle);
    acp_prewarm_core(
        &manager,
        &db,
        &app_data_dir,
        agent_type,
        working_dir,
        window.label().to_string(),
        emitter,
        preferred_mode_id,
        preferred_config_values.unwrap_or_default(),
    )
    .await
}

/// Record the composer's pending mode pick on a connection (never sent to the
/// agent; the tab applies it at its next send). `initial` = a draft's
/// one-time hand-over at its first send. Returns whether it applied.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_set_composer_mode(
    connection_id: String,
    mode_id: Option<String>,
    initial: Option<bool>,
    manager: State<'_, ConnectionManager>,
) -> Result<bool, AcpError> {
    manager
        .set_composer_mode(&connection_id, mode_id, initial.unwrap_or(false))
        .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn acp_prompt(
    // `None`: the conversation's own, by `conversation_id`. That needs none open
    // when the message takes it to another agent.
    connection_id: Option<String>,
    blocks: Vec<PromptInputBlock>,
    folder_id: Option<i32>,
    conversation_id: Option<i32>,
    client_message_id: Option<String>,
    // An edited message: cut the session back to just before the message it
    // replaces, in the same step (see `crate::acp::rewind`).
    rewind: Option<crate::acp::rewind::RewindTarget>,
    // A queued prompt sent by the one-shot handle its admission left (plan
    // §7.3); `blocks` is then ignored.
    prompt_handle: Option<crate::acp::types::PromptHandle>,
    // An ordinary message that continues the turn codeg went away in the
    // middle of: sent only when nobody continued it before.
    continues_cut_off: Option<bool>,
    db: State<'_, crate::db::AppDatabase>,
    manager: State<'_, ConnectionManager>,
) -> Result<crate::acp::types::PromptSendOutcome, AcpError> {
    let prompt = ClientPrompt {
        connection_id,
        blocks,
        folder_id,
        conversation_id,
        client_message_id,
        rewind,
        prompt_handle,
        continues_cut_off,
    };
    manager.send_for_client(&db, prompt).await
}

/// What is known of messages by the ids they were sent under
/// (`client_message_id`), for a page that didn't hear what became of them. Sends
/// nothing.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_prompts_sent(
    ids: Vec<String>,
    db: State<'_, crate::db::AppDatabase>,
    manager: State<'_, ConnectionManager>,
) -> Result<BTreeMap<String, PromptDelivery>, AcpError> {
    manager.prompts_sent(&db, ids).await
}

/// "View original" for a prompt an extension rewrote (plan §7.3 "显示"):
/// the person's own text and the rewriting extensions, for the conversation's
/// send id (`MessageTurn::send_id`, the `prompt_rewritten` event's
/// `send_id`). Looked up exactly by `(conversation_id, send_id)`; a row that
/// is not there (never rewritten, the conversation deleted) is `None`, not an
/// error. Shared by the Tauri command and the web handler.
#[codeg_macros::boxed_async]
pub async fn acp_get_prompt_original_core(
    db: &AppDatabase,
    conversation_id: i32,
    send_id: &str,
) -> Result<Option<crate::acp::types::PromptOriginal>, AcpError> {
    let record = crate::acp::prompt_admission::load_prompt_rewrite(&db.conn, conversation_id, send_id)
        .await
        .map_err(AcpError::from)?;
    Ok(record.map(|record| crate::acp::types::PromptOriginal {
        original: record.original_text,
        extensions: record
            .extensions
            .iter()
            .map(|instance| instance.to_string())
            .collect(),
    }))
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_get_prompt_original(
    conversation_id: i32,
    send_id: String,
    db: State<'_, AppDatabase>,
) -> Result<Option<crate::acp::types::PromptOriginal>, AcpError> {
    acp_get_prompt_original_core(&db, conversation_id, &send_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_set_mode(
    connection_id: String,
    mode_id: String,
    manager: State<'_, ConnectionManager>,
) -> Result<(), AcpError> {
    manager.set_mode(&connection_id, mode_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_set_config_option(
    connection_id: String,
    config_id: String,
    value_id: String,
    manager: State<'_, ConnectionManager>,
) -> Result<bool, AcpError> {
    manager
        .set_config_option_once(None, &connection_id, config_id, value_id)
        .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_goal_control(
    connection_id: String,
    action: crate::acp::connection::GoalControlAction,
    manager: State<'_, ConnectionManager>,
) -> Result<(), AcpError> {
    manager.goal_control(&connection_id, action).await
}

/// The source an options probe of `agent_type` runs on: the one named (another
/// kind's is refused), else the one a session in `folder_id` starts on, a
/// user's new one or one nobody watches.
pub(super) async fn probed_instance(
    db: &AppDatabase,
    data_dir: &Path,
    agent_type: AgentType,
    instance: Option<AgentInstanceId>,
    folder_id: Option<i32>,
    new_session: bool,
) -> Result<AgentInstanceId, AcpError> {
    match instance {
        Some(instance) if instance.kind() != agent_type => {
            return Err(AcpError::protocol(format!(
                "{instance} is not a connection of {agent_type}"
            )))
        }
        Some(instance) => return Ok(instance),
        None => {}
    }
    let request = PickRequest {
        kind: agent_type,
        folder_id,
        for_whom: if new_session {
            PickFor::User
        } else {
            PickFor::Background
        },
        fixed: None,
    };
    let outcome = start::pick(db, data_dir, request)
        .await
        .map_err(|error| AcpError::protocol(error.to_string()))?;
    let found = match &outcome {
        PickOutcome::Picked(picked) => Some(&picked.instance),
        // What these offer can be read all the same.
        PickOutcome::AskUser { candidates } => candidates.first(),
        PickOutcome::NoSource {
            why: NoSource::AllOut { instance, .. },
        } => instance.as_ref(),
        _ => None,
    };
    match found {
        Some(instance) => Ok(instance.clone()),
        None => Err(AcpError::protocol(
            start::why_not(&db.conn, agent_type, &outcome).await,
        )),
    }
}

/// Spawn a transient ACP connection for `agent_type` with a silent emitter,
/// read whatever `SessionConfigOptions` / `SessionModes` the agent advertises,
/// and tear it down. The returned snapshot drives the delegation-settings UI
/// so the user picks from the exact option set the agent will accept when
/// codeg-mcp later spawns a subagent. `instance` is the source it runs on,
/// where one is chosen: sources can offer different models. Without one it is
/// the source a session would start on (see [`probed_instance`]).
///
/// Does NOT touch the chat-side `selectorsCache`, `localStorage` preferences,
/// or any active connection state — see `ConnectionManager::probe_agent_options`
/// for the isolation guarantees.
#[allow(clippy::too_many_arguments)]
#[codeg_macros::boxed_async]
pub async fn acp_describe_agent_options_core(
    manager: &ConnectionManager,
    db: &AppDatabase,
    data_dir: &Path,
    agent_type: AgentType,
    instance: Option<AgentInstanceId>,
    new_session: bool,
    working_dir: Option<String>,
    preferred_config_values: BTreeMap<String, String>,
) -> Result<crate::acp::types::AgentOptionsSnapshot, AcpError> {
    verify_agent_installed(agent_type).await?;
    let folder_id = draft_folder_id(&db.conn, working_dir.as_deref()).await;
    let instance =
        probed_instance(db, data_dir, agent_type, instance, folder_id, new_session).await?;
    // Build the same runtime env delegation/acp_connect would build so
    // probe sees exactly what `start_agent` will see at runtime.
    // Without this, the settings UI could show options that the agent
    // never advertises in production (settings override an API URL,
    // model_provider injects a different model list, etc.).
    let launch = resolve_for_spawn(db, &instance, None, data_dir).await?;
    manager
        .probe_agent_options(working_dir, launch, preferred_config_values)
        .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn acp_describe_agent_options(
    agent_type: AgentType,
    working_dir: Option<String>,
    // Config selections to apply on the probe session before reading the
    // snapshot — callers pass the model so per-model option lists match.
    config_values: Option<BTreeMap<String, String>>,
    agent_instance: Option<AgentInstanceId>,
    // For a session the user starts; else for work nobody watches.
    new_session: Option<bool>,
    manager: State<'_, ConnectionManager>,
    db: State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
) -> Result<crate::acp::types::AgentOptionsSnapshot, AcpError> {
    let app_data_dir = app_handle
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| PathBuf::from("."));
    acp_describe_agent_options_core(
        &manager,
        &db,
        &app_data_dir,
        agent_type,
        agent_instance,
        new_session.unwrap_or_default(),
        working_dir,
        config_values.unwrap_or_default(),
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[codeg_macros::boxed_async]
pub async fn acp_cancel(
    connection_id: String,
    db: State<'_, AppDatabase>,
    manager: State<'_, ConnectionManager>,
) -> Result<(), AcpError> {
    // A personal agent's handed-out work: the owner stopping it (D2),
    // through to its end even if this call is dropped.
    let conn = connection_id.clone();
    let stopped = crate::acp::own_task::on_own_task(async move {
        crate::acp::pa_bridge::note_owner_cancel(&conn)
            .await
            .map_err(crate::app_error::AppCommandError::task_execution_failed)
    })
    .await
    .map_err(|e| AcpError::protocol(e.message))?;
    if stopped {
        return Ok(());
    }
    manager.user_cancels(&db.conn, &connection_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_fork(
    connection_id: String,
    conversation_id: Option<i32>,
    folder_id: Option<i32>,
    // "Fork from here": the rendered turn to fork at. `None` = fork at the
    // tail, the composer's fork-send behaviour.
    fork_from_turn_id: Option<String>,
    db: State<'_, AppDatabase>,
    manager: State<'_, ConnectionManager>,
) -> Result<ForkResultInfo, AcpError> {
    manager
        .fork_session(
            &db,
            &connection_id,
            conversation_id,
            folder_id,
            fork_from_turn_id,
        )
        .await
}

/// Stop one AIR async task. `Ok(false)` = the adapter declined (unknown,
/// already terminal, or a stop already in flight) — a real answer, not a
/// failure.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_stop_async_task(
    connection_id: String,
    task_id: String,
    manager: State<'_, ConnectionManager>,
) -> Result<bool, AcpError> {
    manager.stop_async_task(&connection_id, &task_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_respond_permission(
    connection_id: String,
    request_id: String,
    option_id: String,
    manager: State<'_, ConnectionManager>,
) -> Result<crate::acp::ext_permission::PermissionSettlement, AcpError> {
    manager
        .respond_permission(&connection_id, &request_id, &option_id)
        .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_answer_question(
    connection_id: String,
    question_id: String,
    answer: crate::acp::question::QuestionAnswer,
    manager: State<'_, ConnectionManager>,
) -> Result<(), AcpError> {
    manager
        .answer_question(&connection_id, &question_id, answer)
        .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_answer_plan_approval(
    connection_id: String,
    approval_id: String,
    answer: crate::acp::plan_approval::PlanApprovalAnswer,
    manager: State<'_, ConnectionManager>,
) -> Result<(), AcpError> {
    manager
        .answer_plan_approval(&connection_id, &approval_id, answer)
        .await
}

/// Shared core for `acp_disconnect` (desktop Tauri command and Axum web handler).
///
/// Passive idle releases (`only_if_idle == true`, unless `recycle == Some(false)`)
/// and explicit recycle requests (`recycle == Some(true)`) attempt to park a
/// pristine, unused draft connection into the standby pool before falling back
/// to teardown.
#[codeg_macros::boxed_async]
pub async fn acp_disconnect_core(
    manager: &ConnectionManager,
    connection_id: &str,
    only_if_idle: bool,
    recycle: Option<bool>,
) -> Result<Option<bool>, AcpError> {
    if recycle == Some(true) || (only_if_idle && recycle != Some(false)) {
        return manager
            .recycle_or_release(connection_id, only_if_idle)
            .await
            .map(Some);
    }
    if only_if_idle {
        return manager
            .release_idle(connection_id, chrono::Utc::now())
            .await
            .map(Some);
    }
    // A client's way to open the conversation anew: what it started goes on.
    manager.let_go(connection_id).await.map(|()| None)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_disconnect(
    connection_id: String,
    only_if_idle: Option<bool>,
    recycle: Option<bool>,
    manager: State<'_, ConnectionManager>,
) -> Result<Option<bool>, AcpError> {
    acp_disconnect_core(&manager, &connection_id, only_if_idle == Some(true), recycle).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_touch_connection(
    connection_id: String,
    manager: State<'_, ConnectionManager>,
) -> Result<bool, AcpError> {
    Ok(manager.touch(&connection_id).await)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_list_connections(
    manager: State<'_, ConnectionManager>,
) -> Result<Vec<ConnectionInfo>, AcpError> {
    Ok(manager.list_connections().await)
}

pub async fn acp_get_session_snapshot_core(
    manager: &ConnectionManager,
    connection_id: &str,
) -> Result<Option<crate::acp::LiveSessionSnapshot>, AcpError> {
    let Some(state) = manager.get_state(connection_id).await else {
        return Ok(None);
    };
    let snap = state.read().await.to_snapshot();
    Ok(Some(snap))
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_get_session_snapshot(
    connection_id: String,
    manager: State<'_, ConnectionManager>,
) -> Result<Option<crate::acp::LiveSessionSnapshot>, AcpError> {
    acp_get_session_snapshot_core(&manager, &connection_id).await
}

pub async fn acp_get_session_snapshot_by_conversation_core(
    manager: &ConnectionManager,
    conversation_id: i32,
) -> Result<Option<crate::acp::LiveSessionSnapshot>, AcpError> {
    let Some(conn_id) = manager
        .find_connection_by_conversation_id(conversation_id)
        .await
    else {
        return Ok(None);
    };
    acp_get_session_snapshot_core(manager, &conn_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_get_session_snapshot_by_conversation(
    conversation_id: i32,
    manager: State<'_, ConnectionManager>,
) -> Result<Option<crate::acp::LiveSessionSnapshot>, AcpError> {
    acp_get_session_snapshot_by_conversation_core(&manager, conversation_id).await
}

/// Discover the live connection (if any) another client is currently running
/// for this conversation, returning its id plus the current `event_seq`
/// (informational). The frontend calls this when opening a conversation: if
/// `Some`, it attaches to that connection as a viewer (cross-client live
/// streaming) instead of spawning a fresh agent; if `None`, no client is live
/// and it spawns/owns one.
///
/// Matches by `conversation_id` first, then falls back to `session_id`
/// (`external_id`). The fallback is load-bearing: a connection binds its
/// `conversation_id` only on the first prompt, so a historical conversation
/// opened by a second client BEFORE any prompt is sent would miss the
/// by-conversation lookup — and then `acp_connect` would reuse the live owner's
/// connection by `external_id` and the frontend would mis-tag it as a locally
/// owned connection, tearing it down (killing the real owner's agent) on tab
/// close. Discovering it here lets the second client attach as a viewer.
///
/// A conversation the user moved to another folder only discovers connections
/// launched in the folder it is in NOW: one still running in the folder it left
/// (a client that missed the move, or a turn that was in flight) is not
/// something to attach to — the next prompt there is refused anyway.
///
/// With `follow` the conversation alone says what is looked for: `agent_type`
/// and `session_id` are what the client remembers, and it is told what the
/// conversation runs on instead, live or not. Without, a client that remembers
/// another agent than that finds nothing: it would show the one it asked for
/// and steer the other.
#[codeg_macros::boxed_async]
pub async fn acp_find_connection_for_conversation_core(
    manager: &ConnectionManager,
    db: &sea_orm::DatabaseConnection,
    conversation_id: i32,
    session_id: Option<&str>,
    agent_type: AgentType,
    follow: bool,
) -> Result<Option<crate::acp::ConversationConnectionInfo>, AcpError> {
    let runs = runs_on(manager, db, conversation_id).await?;
    let live = match &runs {
        Some(runs) if follow => {
            let session_id = runs.row.external_id.as_deref();
            let kind = runs.instance.kind();
            find_live(manager, db, conversation_id, session_id, kind, Some(runs)).await?
        }
        Some(runs) if runs.instance.kind() != agent_type => None,
        runs => {
            let runs = runs.as_ref();
            find_live(manager, db, conversation_id, session_id, agent_type, runs).await?
        }
    };
    let row = runs.filter(|_| follow);
    Ok(live.or_else(|| {
        row.map(|runs| crate::acp::ConversationConnectionInfo {
            connection_id: None,
            event_seq: 0,
            agent_type: runs.instance.kind(),
            agent_instance: runs.instance,
        })
    }))
}

/// The live connection of `conversation_id`, which `runs` tells of when it has
/// a row, or of session `session_id` of `agent_type`.
async fn find_live(
    manager: &ConnectionManager,
    db: &sea_orm::DatabaseConnection,
    conversation_id: i32,
    session_id: Option<&str>,
    agent_type: AgentType,
    runs: Option<&RunsOn>,
) -> Result<Option<crate::acp::ConversationConnectionInfo>, AcpError> {
    let fence = manager.relocation_fence(db, conversation_id).await;
    let dir = fence.as_ref().map(|(_, path)| path.as_str());
    // Only a connection on the conversation's own account is its: one
    // session id can be live on two accounts of one agent. A conversation
    // with no row yet (a draft) has no account to hold it to.
    let expected = match runs {
        Some(runs) => Some(runs.instance.clone()),
        None => expected_session_instance(db, agent_type, session_id).await?,
    };
    let bound = match runs {
        Some(runs) => runs.connection_id.clone(),
        None => {
            manager
                .find_connection_by_conversation_id_in(conversation_id, expected.as_ref(), dir)
                .await
        }
    };
    let connection_id = match bound {
        Some(id) => id,
        // The `session_id` (external_id) fallback is matched WITH `agent_type`:
        // `external_id` is unique only per agent and account, so matching it
        // alone could attach a viewer to a different agent's connection sharing
        // a session id.
        None => match session_id {
            Some(sid) if !sid.is_empty() => {
                match manager
                    .find_connection_by_external_id_in(sid, agent_type, expected.as_ref(), dir)
                    .await
                {
                    Some(id) => id,
                    None => return Ok(None),
                }
            }
            _ => return Ok(None),
        },
    };
    // The connection may be GC'd between the lookup and the state read; treat a
    // missing state as "no live connection" rather than erroring.
    let Some(state) = manager.get_state(&connection_id).await else {
        return Ok(None);
    };
    let Some(instance) = manager.source_of(&connection_id).await else {
        return Ok(None);
    };
    let s = state.read().await;
    // Discovery means "a LIVE connection a viewer can attach to". Teardown
    // writes a terminal status onto the state BEFORE the cleanup hook removes
    // the map entry (see `acp::connection`), and `find_connection_by_
    // conversation_id` only matches `conversation_id` — so without this guard
    // discovery can briefly hand back a connection that is going away, and the
    // viewer would attach to a dead stream. Treat terminal statuses as "no live
    // connection" (matching `find_connection_for_reuse`'s contract) so the
    // client reads the persisted detail instead.
    if matches!(
        s.status,
        ConnectionStatus::Disconnected | ConnectionStatus::Error
    ) {
        return Ok(None);
    }
    Ok(Some(crate::acp::ConversationConnectionInfo {
        connection_id: Some(connection_id),
        event_seq: s.client_seq(),
        agent_type: instance.kind(),
        agent_instance: instance,
    }))
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_find_connection_for_conversation(
    conversation_id: i32,
    session_id: Option<String>,
    agent_type: AgentType,
    follow: Option<bool>,
    manager: State<'_, ConnectionManager>,
    db: State<'_, AppDatabase>,
) -> Result<Option<crate::acp::ConversationConnectionInfo>, AcpError> {
    let found = acp_find_connection_for_conversation_core(
        &manager,
        &db.conn,
        conversation_id,
        session_id.as_deref(),
        agent_type,
        follow.unwrap_or(false),
    )
    .await?;
    let open = found.as_ref().and_then(|info| info.connection_id.as_ref());
    if let Some(connection_id) = open {
        manager.connect_arrived(connection_id);
    }
    Ok(found)
}

/// An agent whose saved sessions can't be opened, for the tests of the
/// connects above and their callers.
#[cfg(all(unix, any(test, feature = "test-utils")))]
pub mod testing {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::MutexGuard;

    use crate::acp::custom_registry::{
        hydrate, hydrate_test_guard, BinaryPlatformSpec, CustomAgentDef, CustomAgentSpec,
        CustomDistributionKind,
    };
    use crate::models::agent::AgentType;

    /// What [`RefusingAgent`] answers `session/load` with.
    pub const REFUSAL: &str = "This session is in use by another process of this agent.";

    /// Speaks as much ACP as it takes to refuse a session.
    const SCRIPT: &str = r#"while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | grep -oE '"id":("[^"]*"|[0-9]+)' | head -n 1)
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0",%s,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}\n' "$id" ;;
    *'"method":"session/load"'*)
      printf '{"jsonrpc":"2.0",%s,"error":{"code":-32603,"message":"%s"}}\n' "$id" "$1" ;;
  esac
done
"#;

    /// A custom agent, registered while this lives, whose sessions are always
    /// in use elsewhere.
    pub struct RefusingAgent {
        pub agent_type: AgentType,
        _registry: MutexGuard<'static, ()>,
    }

    impl RefusingAgent {
        /// `dir` holds its script.
        pub fn register(dir: &Path) -> Self {
            let registry = hydrate_test_guard();
            let script = dir.join("refusing-agent.sh");
            std::fs::write(&script, SCRIPT).expect("write the agent's script");
            let def = CustomAgentDef {
                registry_id: "refuses-sessions".into(),
                name: "Refuses sessions".into(),
                description: String::new(),
                version: "1.0.0".into(),
                distribution_kind: CustomDistributionKind::Binary,
                spec: CustomAgentSpec {
                    binary: BTreeMap::from([(
                        crate::acp::registry::current_platform().to_string(),
                        BinaryPlatformSpec {
                            archive: "https://example.invalid/refuses-sessions.tar.gz".into(),
                            // Nothing is cached under this id: `sh` on PATH.
                            cmd: "sh".into(),
                            args: vec![script.to_string_lossy().into_owned(), REFUSAL.into()],
                            env: BTreeMap::new(),
                            sha256: None,
                        },
                    )]),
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
            assert!(hydrate(std::slice::from_ref(&def)).is_empty());
            Self {
                agent_type: AgentType::custom("refuses-sessions").expect("a valid id"),
                _registry: registry,
            }
        }
    }

    impl Drop for RefusingAgent {
        fn drop(&mut self) {
            hydrate(&[]);
        }
    }
}
