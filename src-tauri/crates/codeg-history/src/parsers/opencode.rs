use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use codeg_protocol::agent::{
    AgentEvent, Failure, FailureClass, Item, ItemBody, ItemId, StopReason, TurnId, TurnOrigin,
    UserBlock,
};
use sea_orm::{
    ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbBackend, QueryResult,
    Statement,
};

use crate::history_events::{self, BlockCtx, ConvertHooks, ItemIdScheme, TurnCtx};
use crate::item_ids::opencode::{
    assistant_refs, history_id, output_limit_error, HistoryRef, StoredRow,
};
use crate::models::*;
use crate::parsers::acp_native::agent_turn_opener;
use crate::parsers::opencode_context_window::{database_catalog, ModelLimitSources, ModelRef};
use crate::parsers::{folder_name_from_path, truncate_str, AgentEnv, AgentParser, ParseError};

pub struct OpenCodeParser {
    /// The database OpenCode keeps its sessions in; `None` when it keeps none
    /// on disk (see [`resolve_opencode_db_path_for_env`]).
    db_path: Option<PathBuf>,
    /// Where the context window of a session's model is looked up.
    model_limits: ModelLimitSources,
}

impl Default for OpenCodeParser {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenCodeParser {
    pub fn new() -> Self {
        Self::for_env(&AgentEnv::inherited())
    }

    /// The history of the OpenCode launched with `env`, and the config files
    /// that OpenCode reads its context windows from.
    pub fn for_env(env: &AgentEnv) -> Self {
        Self {
            db_path: resolve_opencode_db_path_for_env(env),
            model_limits: ModelLimitSources::for_env(env),
        }
    }

    /// Test-only constructor that lets callers point the parser at a fixture
    /// directory containing an `opencode.db` SQLite file.
    ///
    /// It reads nothing else: no OpenCode config or catalog from the machine
    /// running the test, so a context window comes only from the model-name
    /// guess.
    #[cfg(any(test, feature = "test-utils"))]
    pub fn with_base_dir(base_dir: PathBuf) -> Self {
        Self {
            db_path: Some(base_dir.join(OPENCODE_DB_FILE)),
            model_limits: ModelLimitSources::default(),
        }
    }

    /// The database, when there is one on disk to read.
    fn existing_db(&self) -> Option<&Path> {
        self.db_path.as_deref().filter(|path| path.exists())
    }

    fn block_on<F, T>(&self, fut: F) -> Result<T, ParseError>
    where
        F: Future<Output = Result<T, ParseError>>,
    {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| ParseError::InvalidData(format!("failed to build runtime: {e}")))?;
        runtime.block_on(fut)
    }

    async fn open_sqlite_connection(&self) -> Result<DatabaseConnection, ParseError> {
        let db_path = self
            .db_path
            .as_deref()
            .ok_or_else(|| ParseError::InvalidData("OpenCode keeps no database on disk".into()))?;
        let db_url = format!(
            "sqlite:{}?mode=ro",
            urlencoding::encode(&db_path.to_string_lossy())
        );

        let mut opts = ConnectOptions::new(db_url);
        opts.max_connections(1)
            .min_connections(1)
            .connect_timeout(Duration::from_secs(5))
            .idle_timeout(Duration::from_secs(30))
            .sqlx_logging(false);

        let conn = Database::connect(opts).await?;
        conn.execute_raw(Statement::from_string(
            DbBackend::Sqlite,
            "PRAGMA busy_timeout=3000;".to_owned(),
        ))
        .await?;

        Ok(conn)
    }

    fn parse_sqlite_summary_row(row: &QueryResult) -> Result<ConversationSummary, ParseError> {
        let id: String = row.try_get("", "id")?;
        let directory: Option<String> = row.try_get("", "directory")?;
        let parent_id: Option<String> = row.try_get("", "parent_id")?;
        let title: Option<String> = row.try_get("", "title")?;
        let first_user_text: Option<String> = row.try_get("", "first_user_text")?;
        let created_ms: i64 = row.try_get("", "created_ms")?;
        let updated_ms: i64 = row.try_get("", "updated_ms")?;
        let message_count_i64: i64 = row.try_get("", "message_count")?;
        let model: Option<String> = row.try_get("", "model")?;

        let folder_path = normalize_optional_string(directory);
        let folder_name = folder_path.as_ref().map(|p| folder_name_from_path(p));

        let message_count = if message_count_i64 <= 0 {
            0
        } else {
            u32::try_from(message_count_i64).unwrap_or(u32::MAX)
        };

        Ok(ConversationSummary {
            id,
            agent_type: AgentType::OpenCode,
            folder_path,
            folder_name,
            title: resolve_title(title, first_user_text),
            started_at: millis_to_datetime(created_ms),
            ended_at: (updated_ms > 0).then(|| millis_to_datetime(updated_ms)),
            message_count,
            model: normalize_optional_string(model),
            git_branch: None,
            // A `task` tool call runs its sub-agent in its own session row,
            // linked by `parent_id`. Dropping it listed every delegated
            // sub-agent alongside the real conversations instead of nesting it
            // under the one that spawned it.
            parent_id: normalize_optional_string(parent_id),
            parent_tool_use_id: None,
            delegation_call_id: None,
        })
    }

    fn parse_stored_summary_row(
        row: &QueryResult,
        store: SessionStore,
    ) -> Result<StoredSummary, ParseError> {
        Ok(StoredSummary {
            summary: Self::parse_sqlite_summary_row(row)?,
            created_ms: row.try_get("", "created_ms")?,
            updated_ms: row.try_get("", "updated_ms")?,
            store,
        })
    }

    async fn list_conversations_from_sqlite(&self) -> Result<Vec<ConversationSummary>, ParseError> {
        let conn = self.open_sqlite_connection().await?;

        let mut copies = Vec::new();
        for store in session_stores(&conn).await? {
            let rows = conn
                .query_all_raw(Statement::from_string(
                    DbBackend::Sqlite,
                    summary_sql(store, "ORDER BY s.time_created DESC"),
                ))
                .await?;
            for row in rows {
                copies.push(Self::parse_stored_summary_row(&row, store)?);
            }
        }

        // Reconcile first, then drop empty sessions: whether a session is empty
        // is up to the copy `sqlite_summary_by_id` would open, not to whichever
        // copy happens to still hold messages.
        let migrated_at = v1_migration_completed_at(&conn).await;
        let mut conversations: Vec<ConversationSummary> =
            reconcile_session_copies(copies, migrated_at)
                .into_iter()
                .map(|copy| copy.summary)
                .filter(|summary| summary.message_count > 0)
                .collect();
        // Each store arrives newest-first; a stable sort merges the two
        // without reordering a legacy-only database.
        conversations.sort_by_key(|c| std::cmp::Reverse(c.started_at));

        Ok(conversations)
    }

    /// The summary of the copy of `conversation_id` to read, and which store it
    /// came from — chosen by the same rule as the listing
    /// ([`reconcile_session_copies`]), so a session always opens the copy it
    /// was listed from, and one the listing leaves out does not open at all.
    async fn sqlite_summary_by_id(
        &self,
        conn: &DatabaseConnection,
        conversation_id: &str,
    ) -> Result<Option<(ConversationSummary, SessionStore)>, ParseError> {
        let mut copies = Vec::with_capacity(2);
        for store in session_stores(conn).await? {
            let row = conn
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    summary_sql(store, "WHERE s.id = ? LIMIT 1"),
                    [conversation_id.into()],
                ))
                .await?;
            if let Some(row) = row {
                copies.push(Self::parse_stored_summary_row(&row, store)?);
            }
        }

        let migrated_at = v1_migration_completed_at(conn).await;
        Ok(reconcile_session_copies(copies, migrated_at)
            .into_iter()
            .next()
            .map(|copy| (copy.summary, copy.store)))
    }

    /// The copy of `conversation_id` to read (see [`Self::sqlite_summary_by_id`])
    /// and its messages, as both `get_conversation` and `read_events` read it.
    async fn load_session(
        &self,
        conn: &DatabaseConnection,
        conversation_id: &str,
    ) -> Result<(ConversationSummary, SessionStore, LoadedMessages), ParseError> {
        let (summary, store) = self
            .sqlite_summary_by_id(conn, conversation_id)
            .await?
            .ok_or_else(|| ParseError::ConversationNotFound(conversation_id.to_string()))?;

        let loaded = match store {
            SessionStore::Legacy => self.load_sqlite_messages(conn, conversation_id).await?,
            SessionStore::V2 => self.load_v2_messages(conn, conversation_id).await?,
        };
        Ok((summary, store, loaded))
    }

    /// The messages of `conversation_id` before they are grouped into turns.
    async fn session_messages_from_sqlite(
        &self,
        conversation_id: &str,
    ) -> Result<LoadedMessages, ParseError> {
        let conn = self.open_sqlite_connection().await?;
        let (_, _, loaded) = self.load_session(&conn, conversation_id).await?;
        Ok(loaded)
    }

    async fn get_conversation_from_sqlite(
        &self,
        conversation_id: &str,
    ) -> Result<ConversationDetail, ParseError> {
        let conn = self.open_sqlite_connection().await?;
        let (
            summary,
            store,
            LoadedMessages {
                mut messages,
                latest_model,
                own_turns,
                ..
            },
        ) = self.load_session(&conn, conversation_id).await?;
        messages.retain(|message| !own_turns.contains_key(&message.id));
        let mut turns = group_into_turns(messages);
        super::relocate_orphaned_tool_results(&mut turns);
        super::structurize_read_tool_output(&mut turns);
        super::resolve_patch_line_numbers(&mut turns, summary.folder_path.as_deref());
        // OpenCode stamps `time.created` / `time.completed` on assistant
        // messages itself; this only covers ones written with no completion.
        super::backfill_turn_durations(&mut turns, &[]);
        // The same reading OpenCode's own ACP adapter reports live: occupancy
        // is `input + cache.read + cache.write` of the latest reply
        // (`contextTokens`), whose output is not resident in the window that
        // produced it; the window is `limit.context` of the model that reply
        // ran on (`findContextLimit`), which OpenCode looks up rather than
        // writes down — see `opencode_context_window`. OpenCode 2 keeps the
        // catalog it looks it up in inside this very database.
        let context_window_used_tokens = super::latest_turn_prompt_usage_tokens(&turns);
        let mut cached_catalog = None;
        if let (Some(db_path), Some(_)) = (self.db_path.as_deref(), latest_model.as_ref()) {
            for key in self.model_limits.database_catalog_keys() {
                cached_catalog = database_catalog(&conn, db_path, &key).await;
                if cached_catalog.is_some() {
                    break;
                }
            }
        }
        let context_window_max_tokens = latest_model
            .as_ref()
            .and_then(|model| {
                self.model_limits.context_window(
                    summary.folder_path.as_deref().map(Path::new),
                    model,
                    cached_catalog.as_ref(),
                )
            })
            .or_else(|| {
                super::infer_context_window_max_tokens(
                    latest_model
                        .as_ref()
                        .map(|model| model.model_id.as_str())
                        .or(summary.model.as_deref()),
                )
            });
        // After the context reading, which a fork's inherited history still
        // sizes truthfully: what follows only decides whose spend it is.
        let created = session_created_ms(&conn, store, conversation_id)
            .await
            .map(millis_to_datetime);
        if let Some(created) = created {
            disown_copied_history(&mut turns, created);
        }
        for (at, usage) in self
            .spend_beyond_the_transcript(&conn, store, conversation_id, created)
            .await
        {
            super::add_usage_to_turn_current_at(&mut turns, Some(at), &usage);
        }
        let session_stats = super::merge_context_window_stats(
            super::compute_session_stats(&turns),
            context_window_used_tokens,
            context_window_max_tokens,
        );

        Ok(ConversationDetail {
            summary,
            turns,
            session_stats,
            transcript_watermark: None,
        })
    }

    /// Spend a session made that its transcript does not carry: `(when, usage)`.
    ///
    /// * Its sub-agents. The `task` tool runs each in a CHILD session
    ///   (`parentID` set), never a conversation of its own — import refuses a
    ///   session with a parent — and only its tool calls were read, never its
    ///   tokens. Every descendant counts, however deep the delegation went,
    ///   from both of its copies ([`session_spend_across_stores`]).
    /// * Its own compactions (OpenCode 2). A `compaction` row's `tokens` are
    ///   the summary request's own usage; the transcript files the divider
    ///   without them so the context gauge is not sized by what was just
    ///   dropped, but they were billed all the same. A migrated one lost its
    ///   tokens in the migration; its 1.x twin, same id, still has them. One
    ///   older than the session itself (`created`) is a fork's copy, and its
    ///   source's spend (see [`disown_copied_history`]).
    ///
    /// A failed query (an older schema) adds nothing.
    async fn spend_beyond_the_transcript(
        &self,
        conn: &DatabaseConnection,
        store: SessionStore,
        session_id: &str,
        created: Option<DateTime<Utc>>,
    ) -> Vec<(DateTime<Utc>, TurnUsage)> {
        let mut spend: Vec<(DateTime<Utc>, TurnUsage)> = Vec::new();
        if store == SessionStore::V2 {
            let compactions = stored_rows(conn, SessionStore::V2, session_id, "'compaction'").await;
            let legacy: HashMap<String, TurnUsage> =
                if compactions.iter().any(|(_, _, u)| u.is_none()) {
                    stored_rows(conn, SessionStore::Legacy, session_id, "")
                        .await
                        .into_iter()
                        .filter_map(|(id, _, usage)| Some((id, usage?)))
                        .collect()
                } else {
                    HashMap::new()
                };
            spend.extend(compactions.into_iter().filter_map(|(id, at, usage)| {
                let usage = usage.or_else(|| legacy.get(&id).cloned())?;
                created
                    .is_none_or(|created| at >= created)
                    .then_some((at, usage))
            }));
        }
        for child in descendant_session_ids(conn, session_id).await {
            spend.extend(session_spend_across_stores(conn, &child).await);
        }
        spend
    }

    async fn load_sqlite_messages(
        &self,
        conn: &DatabaseConnection,
        conversation_id: &str,
    ) -> Result<LoadedMessages, ParseError> {
        let rows = conn
            .query_all_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
                SELECT id, time_created, data
                FROM message
                WHERE session_id = ?
                ORDER BY time_created ASC, id ASC
                "#,
                [conversation_id.into()],
            ))
            .await?;

        // Pre-scan: collect all subagent session IDs from task tool parts so we
        // can batch-load their tool calls in a single query instead of N queries.
        let subagent_session_ids = self.scan_subagent_session_ids(conn, conversation_id).await;
        let subagent_tools = batch_load_subagent_tool_calls(conn, &subagent_session_ids).await;

        let mut messages = Vec::with_capacity(rows.len());
        let mut latest_model = None;
        let mut assistant_rows = HashMap::new();

        for row in rows {
            let msg_id: String = row.try_get("", "id")?;
            let row_time_created: i64 = row.try_get("", "time_created")?;
            let data_raw: String = row.try_get("", "data")?;

            let value: serde_json::Value = match serde_json::from_str(&data_raw) {
                Ok(v) => v,
                Err(_) => continue,
            };

            let role = match value.get("role").and_then(|r| r.as_str()) {
                Some("user") => MessageRole::User,
                Some("assistant") => MessageRole::Assistant,
                Some("system") => MessageRole::System,
                Some("tool") => MessageRole::Tool,
                _ => continue,
            };

            let created_ms = value
                .get("time")
                .and_then(|t| t.get("created"))
                .and_then(|c| c.as_i64())
                .unwrap_or(row_time_created);
            let timestamp = millis_to_datetime(created_ms);

            let is_assistant = matches!(role, MessageRole::Assistant);
            let msg_model = if is_assistant {
                value
                    .get("modelID")
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string())
            } else {
                None
            };
            if is_assistant {
                if let Some(model) = ModelRef::new(
                    value.get("providerID").and_then(|p| p.as_str()),
                    msg_model.as_deref(),
                ) {
                    latest_model = Some(model);
                }
            }

            let LegacyParts {
                blocks: mut content_blocks,
                usage_from_step_finish,
                reasoning,
            } = self
                .load_sqlite_parts(conn, &msg_id, &subagent_tools)
                .await?;

            // A turn the provider rejected (or the user cancelled) leaves its
            // only record in the message's `error` — the parts are empty or cut
            // off mid-write — so without this the assistant bubble was blank
            // with no hint that anything went wrong. 83 of the 2 849 messages in
            // a real 430-session library carry one (48 aborts, 25 API errors).
            if is_assistant {
                if let Some(error) = assistant_error_text(&value) {
                    content_blocks.push(ContentBlock::Text { text: error });
                }
            }

            // A user message whose every part was synthetic (a plan/build switch
            // reminder, the post-compaction continuation) is not a turn the user
            // took — OpenCode's own prompt builder makes the same exclusion
            // (`!m.parts.every(p => p.synthetic)`). Dropping it here keeps the
            // now-empty bubble out of the transcript. Assistant messages are
            // left alone: an empty one is still a turn that happened, and the
            // error text above usually fills it.
            if matches!(role, MessageRole::User) && content_blocks.is_empty() {
                continue;
            }

            // OpenCode files the compaction boundary under a synthetic USER
            // message (its continuation prompt is what resumes the turn), but a
            // compaction is the system's act, not the user's — and the shared
            // divider only hoists out of an assistant group
            // (`compactionOnlyMeta` in `message-list-view.tsx`). Left as a user
            // turn it renders as a tool card inside a user bubble instead of the
            // subtle "context compacted" row every other agent gets. Scoped to a
            // message that carries NOTHING else, which is how OpenCode writes it.
            let role = if matches!(role, MessageRole::User) && is_compaction_only(&content_blocks) {
                MessageRole::Assistant
            } else {
                role
            };

            let usage = if is_assistant {
                extract_opencode_usage(&value).or(usage_from_step_finish)
            } else {
                None
            };

            let completed_ms = if is_assistant {
                value
                    .get("time")
                    .and_then(|t| t.get("completed"))
                    .and_then(|c| c.as_i64())
            } else {
                None
            };
            let duration_ms = match completed_ms {
                Some(done) if done > created_ms => Some((done - created_ms) as u64),
                _ => None,
            };
            // OpenCode is the only parser whose `timestamp` is the message
            // creation time; for assistants the real completion is the
            // explicit `time.completed` millisecond. Reject values that
            // aren't strictly after `created_ms` (zero, partial writes,
            // clock skew) — those would render as 1970 or before the start.
            // Fall back to the creation timestamp in that case.
            let completed_at = match completed_ms {
                Some(done) if done > created_ms => Some(millis_to_datetime(done)),
                _ => Some(timestamp),
            };

            if is_assistant {
                assistant_rows.insert(msg_id.clone(), AssistantRow::new(&value, reasoning));
            }
            messages.push(UnifiedMessage {
                id: msg_id,
                role,
                content: content_blocks,
                timestamp,
                usage,
                duration_ms,
                model: msg_model,
                completed_at,
            agent_message_id: None,
            });
        }

        Ok(LoadedMessages {
            messages,
            latest_model,
            assistant_rows,
            turn_ends: HashMap::new(),
            own_turns: HashMap::new(),
        })
    }

    /// Scan all tool parts in this conversation to extract subagent session IDs.
    async fn scan_subagent_session_ids(
        &self,
        conn: &DatabaseConnection,
        conversation_id: &str,
    ) -> Vec<String> {
        let rows = match conn
            .query_all_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
                SELECT DISTINCT json_extract(p.data, '$.state.metadata.sessionId') AS sid
                FROM part p
                INNER JOIN message m ON m.id = p.message_id
                WHERE m.session_id = ?
                  AND json_extract(p.data, '$.type') = 'tool'
                  AND json_extract(p.data, '$.tool') = 'task'
                  AND json_extract(p.data, '$.state.input.subagent_type') IS NOT NULL
                  AND sid IS NOT NULL
                "#,
                [conversation_id.into()],
            ))
            .await
        {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };

        rows.iter()
            .filter_map(|row| row.try_get::<String>("", "sid").ok())
            .collect()
    }

    async fn load_sqlite_parts(
        &self,
        conn: &DatabaseConnection,
        message_id: &str,
        subagent_tools: &HashMap<String, Vec<AgentToolCall>>,
    ) -> Result<LegacyParts, ParseError> {
        let rows = conn
            .query_all_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
                SELECT id, data
                FROM part
                WHERE message_id = ?
                ORDER BY time_created ASC, id ASC
                "#,
                [message_id.into()],
            ))
            .await?;

        let mut blocks = Vec::new();
        let mut usage_from_step_finish: Option<TurnUsage> = None;
        let mut reasoning_parts = 0;
        let mut reasoning = Vec::new();

        for row in rows {
            let part_id: String = row.try_get("", "id")?;
            let data_raw: String = row.try_get("", "data")?;
            let value: serde_json::Value = match serde_json::from_str(&data_raw) {
                Ok(v) => v,
                Err(_) => continue,
            };

            let part_type = value.get("type").and_then(|t| t.as_str()).unwrap_or("");

            match part_type {
                // `synthetic` marks text OpenCode injected for the model, not
                // words anyone typed: plan/build switch reminders, the
                // post-compaction "continue" prompt, sub-agent recap requests,
                // "The following tool was executed by the user". Its ACP adapter
                // labels them `annotations.audience: ["assistant"]` and its own
                // CLI filters them out of the transcript (`!part.synthetic` in
                // `cli/cmd/run/session.shared.ts`); rendering them as the user's
                // prose put whole system prompts in the user's bubble. The
                // caller drops a user message that has nothing left.
                "text" if value.get("synthetic").and_then(|v| v.as_bool()) == Some(true) => {}
                "text" => {
                    if let Some(text) = value
                        .get("text")
                        .and_then(|t| t.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        blocks.push(ContentBlock::Text {
                            text: text.to_string(),
                        });
                    }
                }
                // A context compaction, as the provider-neutral tool pair every
                // agent's compaction renders through (`_meta.contextCompaction`
                // on a ToolUse plus its settled ToolResult — see
                // `parsers::pi::parse_compaction`). OpenCode writes it as the
                // ONLY part of a synthetic user message, so without this the
                // compaction showed up as an empty user bubble and the
                // conversation appeared to lose its middle for no reason.
                //
                // `auto` is OpenCode's own flag for "the context filled up"
                // versus a `/compact` the user ran; `overflow` (optional) marks
                // the compaction that ran because the provider rejected the
                // request outright.
                "compaction" => {
                    let mut marker = serde_json::Map::new();
                    marker.insert("version".to_string(), serde_json::Value::from(1));
                    let auto = value.get("auto").and_then(|v| v.as_bool()).unwrap_or(false);
                    marker.insert(
                        "trigger".to_string(),
                        serde_json::Value::from(if auto { "automatic" } else { "manual" }),
                    );
                    if let Some(overflow) = value.get("overflow").and_then(|v| v.as_bool()) {
                        marker.insert("overflow".to_string(), serde_json::Value::from(overflow));
                    }
                    blocks.extend(compaction_divider(part_id, marker, false));
                }
                // A slash command that targets a sub-agent is recorded as a
                // `subtask` part INSTEAD of the expanded prompt text the
                // non-sub-agent branch writes (`session/prompt.ts`'s command
                // handler), so the user's turn rendered completely blank.
                //
                // Rendered as prose rather than an Agent card on purpose: the
                // sub-agent's own run is a separate session and its work shows
                // up through the assistant side, so a card here would either sit
                // unsettled forever or duplicate one. This is the user's half —
                // which command they ran, which agent it went to, and the prompt
                // it expanded into.
                "subtask" => {
                    if let Some(line) = subtask_summary(&value) {
                        blocks.push(ContentBlock::Text { text: line });
                    }
                }
                "reasoning" => {
                    let ordinal = reasoning_parts;
                    reasoning_parts += 1;
                    if let Some(text) = value
                        .get("text")
                        .and_then(|t| t.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        blocks.push(ContentBlock::Thinking {
                            text: text.to_string(),
                        });
                        reasoning.push(ordinal);
                    }
                }
                "tool" => {
                    let raw_tool_name = value
                        .get("tool")
                        .and_then(|t| t.as_str())
                        .unwrap_or("unknown");

                    let call_id = value
                        .get("callID")
                        .and_then(|c| c.as_str())
                        .map(|s| s.to_string());

                    let state = value.get("state");
                    let status = state
                        .and_then(|s| s.get("status"))
                        .and_then(|s| s.as_str())
                        .unwrap_or("");

                    let state_input = state.and_then(|s| s.get("input"));
                    let is_agent_task = raw_tool_name == "task"
                        && state_input
                            .and_then(|i| i.get("subagent_type"))
                            .and_then(|v| v.as_str())
                            .is_some();

                    if is_agent_task {
                        // Transform task tool into Agent card
                        let subagent_type = state_input
                            .and_then(|i| i.get("subagent_type"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("agent");
                        let prompt = state_input
                            .and_then(|i| i.get("prompt"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let description = state
                            .and_then(|s| s.get("title"))
                            .and_then(|v| v.as_str())
                            .or_else(|| {
                                state_input
                                    .and_then(|i| i.get("description"))
                                    .and_then(|v| v.as_str())
                            })
                            .unwrap_or("");

                        let metadata = state.and_then(|s| s.get("metadata"));
                        let model_id = metadata
                            .and_then(|m| m.get("model"))
                            .and_then(|m| m.get("modelID"))
                            .and_then(|v| v.as_str());
                        let session_id = metadata
                            .and_then(|m| m.get("sessionId"))
                            .and_then(|v| v.as_str());

                        let mut agent_input = serde_json::json!({
                            "subagent_type": subagent_type,
                            "description": description,
                            "prompt": prompt,
                        });
                        if let Some(model) = model_id {
                            agent_input["model"] = serde_json::Value::String(model.to_string());
                        }

                        blocks.push(ContentBlock::ToolUse {
                            tool_use_id: call_id.clone(),
                            tool_name: "Agent".to_string(),
                            input_preview: Some(agent_input.to_string()),
                            status: None,
                            meta: None,
                        });

                        // A sub-agent that failed carries `state.error` and no
                        // `state.output`; without the fallback the Agent card
                        // showed nothing at all for the failure.
                        let output_preview = state
                            .and_then(|s| s.get("output"))
                            .and_then(|v| value_to_preview(Some(v)))
                            .map(|s| extract_task_result_content(&s))
                            .or_else(|| pick_str(state, &["error"]).map(str::to_string));

                        // Compute duration from time fields
                        let time = state.and_then(|s| s.get("time"));
                        let start_ms = time.and_then(|t| t.get("start")).and_then(|v| v.as_i64());
                        let end_ms = time.and_then(|t| t.get("end")).and_then(|v| v.as_i64());
                        let duration_ms = match (start_ms, end_ms) {
                            (Some(s), Some(e)) if e > s => Some((e - s) as u64),
                            _ => None,
                        };

                        // Look up pre-fetched sub-agent tool calls
                        let tool_calls = session_id
                            .and_then(|sid| subagent_tools.get(sid))
                            .cloned()
                            .unwrap_or_default();

                        let tool_count = tool_calls.len() as u32;
                        let agent_stats = Some(AgentExecutionStats {
                            agent_type: Some(subagent_type.to_string()),
                            status: Some(status.to_string()),
                            total_duration_ms: duration_ms,
                            total_tokens: None,
                            total_tool_use_count: if tool_count > 0 {
                                Some(tool_count)
                            } else {
                                None
                            },
                            read_count: None,
                            search_count: None,
                            bash_count: None,
                            edit_file_count: None,
                            lines_added: None,
                            lines_removed: None,
                            other_tool_count: None,
                            tool_calls,
                            timeline: Vec::new(),
                            recovered_result: None,
                            // OpenCode's sub-agent transcript is already folded
                            // into this stats block; there is no separate
                            // session for the card to open.
                            child_session_id: None,
                        });

                        let has_error_field = state.and_then(|s| s.get("error")).is_some();
                        blocks.push(ContentBlock::ToolResult {
                            tool_use_id: call_id,
                            output_preview,
                            is_error: is_error_status(status) || has_error_field,
                            agent_stats,
                            images: Vec::new(),
                            exit_code: None,
                        });
                    } else {
                        let normalized = normalize_tool_call(raw_tool_name, state);

                        blocks.push(ContentBlock::ToolUse {
                            tool_use_id: call_id.clone(),
                            tool_name: normalized.tool_name,
                            input_preview: normalized.input_preview,
                            status: None,
                            meta: normalized.meta,
                        });

                        blocks.push(ContentBlock::ToolResult {
                            tool_use_id: call_id,
                            output_preview: normalized.output_preview,
                            // Authoritative: `normalize_tool_call` folds the
                            // state's own status in, and a couple of tools
                            // override it in both directions (`invalid`
                            // completes "successfully" but IS a failure; a
                            // dismissed `question` unwinds through the error
                            // channel but is an outcome, not a failure).
                            is_error: normalized.is_error,
                            agent_stats: None,
                            images: Vec::new(),
                            exit_code: normalized.exit_code,
                        });
                    }
                }
                "file" => {
                    if let Some(image_block) = extract_opencode_file_image(&value) {
                        blocks.push(image_block);
                    } else if let Some(file_ref) = extract_file_reference(&value) {
                        blocks.push(ContentBlock::Text {
                            text: format!("@{}", file_ref),
                        });
                    }
                }
                // `patch` records the snapshot diff OpenCode took across a
                // step; it always restates files the `edit`/`write` calls in
                // the same turn already show, with absolute paths. OpenCode's
                // own UI filters it out of the transcript alongside
                // `step-start`/`step-finish`, so rendering it as assistant
                // prose ("Applied patch: /abs/path") was pure noise.
                "patch" => {}
                "step-finish" => {
                    // Keep the LAST step-finish: a message can contain several
                    // steps, and OpenCode restates the message's running total
                    // on each one, so the first is the least complete.
                    if let Some(usage) = value
                        .get("tokens")
                        .and_then(extract_opencode_usage_from_tokens)
                    {
                        usage_from_step_finish = Some(usage);
                    }
                }
                _ => {}
            }
        }

        Ok(LegacyParts {
            blocks,
            usage_from_step_finish,
            reasoning,
        })
    }

    /// Messages of a session in OpenCode 2's store: one `session_message` row
    /// per message, typed by its `type` column, with the whole message —
    /// text, tool calls and their results, usage — in its `data`
    /// (`Session.Message.Info` in `@opencode/schema`, minus `type` and `id`).
    ///
    /// The conversation is the `user` and `assistant` rows, plus two more that
    /// render with them: `compaction`, the context-compaction divider and the
    /// summary it kept ([`v2_compaction_blocks`]), and `shell`, a command the
    /// user ran themselves ([`v2_shell_blocks`]). `synthetic` rows are text
    /// OpenCode wrote for the model; they are read only for the results of
    /// background work, which arrive as one: a sub-agent's
    /// ([`background_subagent_child`]), and a command's or an image job's
    /// ([`background_job_notice_key`]), and for the goal cards that the
    /// `/goal` plugin's notices mark ([`V2GoalRuns`]). `idle` rows, one at the
    /// end of every turn, are read for how it ended, for the line of a run the
    /// output token limit ended ([`output_limit_error`]), and for where a turn
    /// begins that no message opens ([`LoadedMessages::own_turns`]).
    /// The rest are text for the model too (`system`, such as the "the
    /// available tools have changed" notice its 1.x migration appends to a
    /// session that called a renamed tool, or a code-mode catalog update;
    /// `skill`) or bookkeeping (`agent-switched`, `model-switched`,
    /// `location-switched`).
    ///
    /// Ordered by `seq`, the order OpenCode itself reads a session in; message
    /// times are not unique within a session.
    async fn load_v2_messages(
        &self,
        conn: &DatabaseConnection,
        conversation_id: &str,
    ) -> Result<LoadedMessages, ParseError> {
        let rows = conn
            .query_all_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
                SELECT id, type, time_created, data
                FROM session_message
                WHERE session_id = ?
                  AND type IN ('user', 'assistant', 'compaction', 'shell', 'synthetic', 'idle')
                ORDER BY seq ASC
                "#,
                [conversation_id.into()],
            ))
            .await?;

        let mut entries = Vec::with_capacity(rows.len());
        for row in rows {
            let msg_id: String = row.try_get("", "id")?;
            let msg_type: String = row.try_get("", "type")?;
            let row_time_created: i64 = row.try_get("", "time_created")?;
            let data_raw: String = row.try_get("", "data")?;
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&data_raw) else {
                continue;
            };
            entries.push((msg_id, msg_type, row_time_created, value));
        }
        let assistant_ids: Vec<&str> = entries
            .iter()
            .filter(|(_, msg_type, _, _)| msg_type == "assistant")
            .map(|(msg_id, _, _, _)| msg_id.as_str())
            .collect();
        let mut parts = load_v2_session_parts(conn, &assistant_ids).await;
        for (msg_id, msg_type, _, value) in &mut entries {
            if msg_type == "assistant" {
                splice_v2_parts(value, parts.remove(msg_id.as_str()));
            }
        }

        // Gathered up front so each loads in one query, as
        // `load_sqlite_messages` does: the sub-agent sessions this one
        // launched, the results of those it launched in the background, and the
        // media its prompts keep in the `blob` table.
        let mut subagent_session_ids: Vec<String> = Vec::new();
        let mut notes = V2RowNotes::default();
        let mut media_hashes: Vec<String> = Vec::new();
        for (_, msg_type, _, value) in &entries {
            match msg_type.as_str() {
                "assistant" => {
                    for part in v2_content(value) {
                        if let Some(session_id) =
                            v2_agent_call(part).and_then(|call| call.session_id)
                        {
                            if !subagent_session_ids.iter().any(|known| known == session_id) {
                                subagent_session_ids.push(session_id.to_string());
                            }
                        }
                    }
                }
                "synthetic" => {
                    notes.take_notice(value);
                }
                "user" => media_hashes.extend(v2_user_media_refs(value).map(str::to_string)),
                _ => {}
            }
        }
        notes.subagent_tools = batch_load_v2_subagent_tool_calls(conn, &subagent_session_ids).await;
        notes.media = load_media_blobs(conn, &media_hashes).await;
        let mut goals = V2GoalRuns::new(load_v2_goal_state(conn, conversation_id).await);

        let mut messages = Vec::with_capacity(entries.len());
        let mut latest_model = None;
        let mut assistant_rows = HashMap::new();
        let mut turn_ends = HashMap::new();
        let mut own_turns = HashMap::new();
        // Whether a turn has ended and no other begun.
        let mut is_idle = false;
        for (msg_id, msg_type, row_time_created, value) in entries {
            let timestamp = millis_to_datetime(v2_created_ms(&value).unwrap_or(row_time_created));
            let goal_notice = V2GoalRuns::notice_goal_id(&value);
            let begins_turn = match msg_type.as_str() {
                "user" | "shell" => {
                    is_idle = false;
                    false
                }
                // Other text for the model may come ahead of the user's next
                // message, as the one a fork begins with does.
                "synthetic" => goal_notice.is_some(),
                _ => true,
            };
            if is_idle && begins_turn {
                is_idle = false;
                // A goal's rounds follow each other in one turn: a notice that
                // begins one is what `/goal` sent.
                let is_asked = goal_notice.is_some()
                    || pick_str(Some(&value), &["reason"]) == Some("manual");
                let origin = if is_asked {
                    TurnOrigin::Prompt
                } else {
                    TurnOrigin::Agent
                };
                let opener = agent_turn_opener(format!("{msg_id}-turn"), timestamp);
                own_turns.insert(opener.id.clone(), origin);
                messages.push(opener);
            }
            if msg_type == "synthetic" {
                if let Some(goal_id) = goal_notice {
                    goals.on_notice(goal_id, &value, timestamp, &mut messages);
                }
                continue;
            }
            if msg_type == "idle" {
                is_idle = true;
                // Bookkeeping: `read_events` reads how the turn ended from it.
                if let (Some(end), Some(last)) = (RowEnd::of_idle(&value), messages.last()) {
                    turn_ends.insert(last.id.clone(), end);
                }
            }
            if matches!(msg_type.as_str(), "user" | "shell") {
                // The user's own message or command ends the stretch the
                // goal's rounds fill (a goal's kickoff sent as the user's
                // message too); a later round of the same goal opens a new
                // card.
                goals.end_stretch();
            }
            if msg_type == "assistant" {
                assistant_rows.insert(
                    msg_id.clone(),
                    AssistantRow::new(&value, v2_kept_reasoning(&value)),
                );
                let model = |key: &str| value.get("model")?.get(key)?.as_str();
                if let Some(model) = ModelRef::new(model("providerID"), model("id")) {
                    latest_model = Some(model);
                }
            }
            let Some(message) = v2_row_message(msg_id, &msg_type, &value, timestamp, &notes) else {
                continue;
            };
            messages.push(message);
            if msg_type == "idle" {
                continue;
            }
            goals.note_message(messages.len(), timestamp);
            // A goal set with attachments kicks off as the user's message
            // (the plugin sends it as a prompt): its card follows it.
            if let Some(goal_id) = goal_notice {
                goals.on_notice(goal_id, &value, timestamp, &mut messages);
            }
        }
        goals.finish(&mut messages);

        Ok(LoadedMessages {
            messages,
            latest_model,
            assistant_rows,
            turn_ends,
            own_turns,
        })
    }
}

/// When a 2.x row was created, as its `data` says.
fn v2_created_ms(message: &serde_json::Value) -> Option<i64> {
    message
        .get("time")
        .and_then(|t| t.get("created"))
        .and_then(|c| c.as_i64())
}

/// What the rest of a 2.x session says about one of its rows: the calls its
/// sub-agents made, what its background work reported after the call that
/// started it, and the media its prompt keeps in the `blob` table.
#[derive(Default)]
pub struct V2RowNotes {
    /// By child session.
    subagent_tools: HashMap<String, Vec<AgentToolCall>>,
    /// The `synthetic` rows a sub-agent's answer came in, by child session.
    background_results: HashMap<String, serde_json::Value>,
    /// Those that report the end of a job, by [`background_job_notice_key`].
    job_notices: HashMap<String, serde_json::Value>,
    media: MediaBlobs,
}

impl V2RowNotes {
    /// Takes the notice the `synthetic` row `data` is, when it reports the end
    /// of background work: which, as [`v2_background_work`] names it. A later
    /// notice for the same sub-agent — it was continued — is the one that
    /// stands.
    pub fn take_notice(&mut self, data: &serde_json::Value) -> Option<String> {
        if let Some(child) = background_subagent_child(data) {
            self.background_results.insert(child.to_string(), data.clone());
            return Some(v2_subagent_work(child));
        }
        let job = background_job_notice_key(data)?;
        self.job_notices.insert(job.clone(), data.clone());
        Some(job)
    }

    /// Every call that started the job `job`, as [`Self::take_notice`] names
    /// it, has been read with its notice.
    pub fn forget_notice(&mut self, job: &str) {
        self.job_notices.remove(job);
    }

    /// The sub-agent in the session `child` works again: its last answer isn't
    /// that of the call that continues it.
    pub fn forget_answer(&mut self, child: &str) {
        self.background_results.remove(child);
    }

    /// The calls the sub-agent in the session `child` has made, each as
    /// [`v2_child_call`] reads it.
    pub fn child_calls(&mut self, child: &str) -> &mut Vec<AgentToolCall> {
        self.subagent_tools.entry(child.to_string()).or_default()
    }
}

fn v2_subagent_work(child: &str) -> String {
    format!("subagent:{child}")
}

/// The child session the tool part `part` launched, once it has one.
pub fn v2_launched_session(part: &serde_json::Value) -> Option<&str> {
    v2_agent_call(part)?.session_id
}

/// The background work the tool part `part` started, each as
/// [`V2RowNotes::take_notice`] names the one that ended: the call reports it
/// then.
pub fn v2_background_work(part: &serde_json::Value) -> Vec<String> {
    if let Some(call) = v2_agent_call(part) {
        return call.session_id.map(v2_subagent_work).into_iter().collect();
    }
    let state = part.get("state");
    match part.get("name").and_then(|n| n.as_str()) {
        Some("execute") => code_mode_background_jobs(state),
        Some(tool_name) => background_job_of_call(tool_name, state)
            .into_iter()
            .collect(),
        None => Vec::new(),
    }
}

/// The message a 2.x row reads as (see
/// [`OpenCodeParser::load_v2_messages`]); `None` for a row that shows nothing.
fn v2_row_message(
    id: String,
    kind: &str,
    value: &serde_json::Value,
    timestamp: DateTime<Utc>,
    notes: &V2RowNotes,
) -> Option<UnifiedMessage> {
    let (role, content, usage, model) = match kind {
        "assistant" => {
            let mut blocks = v2_assistant_blocks(
                value,
                &notes.subagent_tools,
                &notes.background_results,
                &notes.job_notices,
            );
            // Same failure marker as a 1.x message (see `load_sqlite_messages`).
            if let Some(error) = assistant_error_text(value) {
                blocks.push(ContentBlock::Text { text: error });
            }
            let model = value
                .get("model")
                .and_then(|m| m.get("id"))
                .and_then(|m| m.as_str())
                .map(str::to_string);
            (
                MessageRole::Assistant,
                blocks,
                extract_opencode_usage(value),
                model,
            )
        }
        "user" => {
            // A goal's kickoff sent as the user's message reads as the
            // objective the user set, not the plugin's prompt around it.
            let goal_kickoff = V2GoalRuns::notice_goal_id(value).and_then(|_| {
                let objective = v2_goal_objective(value)?;
                let mut kickoff = value.clone();
                kickoff["text"] = serde_json::Value::String(objective);
                Some(kickoff)
            });
            let blocks = v2_user_blocks(goal_kickoff.as_ref().unwrap_or(value), &notes.media);
            if blocks.is_empty() {
                return None;
            }
            (MessageRole::User, blocks, None, None)
        }
        // Filed as the system's act, the way the 1.x divider is (see
        // `load_sqlite_messages`), and without the row's `tokens`: they are
        // the summary request's own usage, "not the size of the resulting
        // context" (`schema/src/session-message.ts`), and a turn carrying them
        // would size the context gauge by the whole conversation the
        // compaction just dropped.
        "compaction" => (
            MessageRole::Assistant,
            v2_compaction_blocks(&id, value)?,
            None,
            None,
        ),
        "shell" => (MessageRole::User, v2_shell_blocks(&id, value)?, None, None),
        // The one failure only an `idle` row holds.
        "idle" => {
            return output_limit_error(value)
                .and_then(|error| super::turn_error_message(id, error, timestamp));
        }
        _ => return None,
    };

    // As in `load_sqlite_messages`: only a completion strictly after the
    // creation counts.
    let created_ms = timestamp.timestamp_millis();
    let completed_ms = value
        .get("time")
        .and_then(|t| t.get("completed"))
        .and_then(|c| c.as_i64())
        .filter(|done| kind == "assistant" && *done > created_ms);
    Some(UnifiedMessage {
        id,
        role,
        content,
        timestamp,
        usage,
        duration_ms: completed_ms.map(|done| (done - created_ms) as u64),
        model,
        completed_at: Some(completed_ms.map_or(timestamp, millis_to_datetime)),
        agent_message_id: None,
    })
}

/// The items the one row `row` of `session` makes, as
/// [`OpenCodeParser::read_events`] has them, but for their turn, which only the
/// rows before it tell.
///
/// A row that is still being written may be given as it stands: its text and
/// its calls read as finished.
pub fn v2_row_items(
    segment: &str,
    session: &str,
    row: &StoredRow<'_>,
    notes: &V2RowNotes,
) -> Vec<Item> {
    let timestamp = millis_to_datetime(v2_created_ms(row.data).unwrap_or_default());
    let Some(message) = v2_row_message(row.id.to_string(), row.kind, row.data, timestamp, notes)
    else {
        return Vec::new();
    };
    let mut rows = HashMap::new();
    if row.kind == "assistant" {
        rows.insert(
            row.id.to_string(),
            AssistantRow::new(row.data, v2_kept_reasoning(row.data)),
        );
    }
    let turn_ends = HashMap::new();
    let own_turns = HashMap::new();
    let items = OpenCodeItems {
        rows: &rows,
        turn_ends: &turn_ends,
        own_turns: &own_turns,
    };
    history_events::events_from_messages(
        AgentType::OpenCode,
        segment,
        session,
        &[message],
        &items,
        &items,
    )
    .into_iter()
    .filter_map(|event| match event {
        AgentEvent::ItemUpsert { mut item } => {
            item.turn_id = None;
            Some(item)
        }
        _ => None,
    })
    .collect()
}

/// A session's messages, read from either store.
struct LoadedMessages {
    messages: Vec<UnifiedMessage>,
    /// The provider and model of the latest assistant message that names one:
    /// the model OpenCode sizes its context gauge by (`latestAssistantMessage`),
    /// and the one the session would carry on with.
    latest_model: Option<ModelRef>,
    /// What [`OpenCodeItems`] reads of each assistant message's row, by id.
    assistant_rows: HashMap<String, AssistantRow>,
    /// How a 2.x turn ended other than normally, as the `idle` row OpenCode
    /// writes when the session goes idle records it, by the id of the
    /// message before that row.
    turn_ends: HashMap<String, RowEnd>,
    /// The turns of a 2.x session that no message of the user's opens: what the
    /// agent does once its background work is done, and what the user asked for
    /// with a command (`TurnOrigin::Prompt`), a goal or a compaction. OpenCode
    /// writes an `idle` row at the end of every turn, so each begins with what
    /// follows one. By the id of the message put there to open it, which
    /// [`agent_turn_opener`] makes and only `read_events` keeps.
    own_turns: HashMap<String, TurnOrigin>,
}

/// A 1.x message's parts, as [`OpenCodeParser::load_sqlite_parts`] reads them.
struct LegacyParts {
    blocks: Vec<ContentBlock>,
    /// The usage of the message's last `step-finish` part.
    usage_from_step_finish: Option<TurnUsage>,
    /// See [`AssistantRow::reasoning`].
    reasoning: Vec<usize>,
}

/// What the item scheme ([`OpenCodeItems`]) needs of an assistant row beyond
/// the blocks it became.
struct AssistantRow {
    /// The reasoning ordinal of each of the message's `Thinking` blocks, in
    /// order: the part's index among the row's reasoning parts, counting the
    /// empty ones the blocks leave out (`item_ids::opencode`, `Reasoning`).
    reasoning: Vec<usize>,
    /// Whether the message's last block is the notice
    /// [`assistant_error_text`] adds for the row's `error`.
    notice: bool,
    end: RowEnd,
}

impl AssistantRow {
    fn new(message: &serde_json::Value, reasoning: Vec<usize>) -> Self {
        Self {
            reasoning,
            notice: assistant_error_text(message).is_some(),
            end: RowEnd::of(message),
        }
    }
}

/// How an assistant row ended.
enum RowEnd {
    /// It finished, with OpenCode's `finish` reason when it wrote one.
    Finished(Option<String>),
    /// It was interrupted (`error.type: aborted`): the turn was cancelled,
    /// and the notice is no item.
    Aborted,
    /// It failed: the row's error item, and its turn's failure.
    Failed(Failure),
}

impl RowEnd {
    fn of(message: &serde_json::Value) -> Self {
        // A failure is what `item_ids::opencode` gives an error item.
        let failed = assistant_refs("", message)
            .iter()
            .any(|reference| matches!(reference, HistoryRef::Error { .. }));
        match message.get("error").filter(|error| error.is_object()) {
            Some(error) if failed => Self::Failed(row_failure(error)),
            Some(_) => Self::Aborted,
            None => Self::Finished(pick_str(Some(message), &["finish"]).map(str::to_string)),
        }
    }

    /// How an `idle` row says the turn before it ended (its `outcome`:
    /// `succeeded`, `interrupted`, or `failed` with the turn's `error`, as
    /// OpenCode 2.6.6 writes it), when not normally. A failure no assistant
    /// row holds, such as a failed compaction's, is only recorded here.
    fn of_idle(idle: &serde_json::Value) -> Option<Self> {
        match pick_str(Some(idle), &["outcome"])? {
            "failed" => Some(Self::Failed(match idle.get("error").filter(|e| e.is_object()) {
                Some(error) => row_failure(error),
                None => Failure::new(FailureClass::Other, "The turn failed"),
            })),
            "interrupted" => Some(Self::Aborted),
            _ => None,
        }
    }

    /// The turn's stop reason when a row that ended this way is its last;
    /// `None` for a plain end of turn.
    fn stop(&self) -> Option<(StopReason, Option<Failure>)> {
        match self {
            Self::Finished(finish) => match finish.as_deref() {
                Some("length") => Some((StopReason::MaxTokens, None)),
                Some("content-filter") => Some((StopReason::Refusal, None)),
                _ => None,
            },
            Self::Aborted => Some((StopReason::Cancelled, None)),
            Self::Failed(failure) => Some((StopReason::Error, Some(failure.clone()))),
        }
    }
}

/// The failure an assistant row's `error` records, in either of its shapes
/// (see [`assistant_error_text`]).
fn row_failure(error: &serde_json::Value) -> Failure {
    let kind = pick_str(Some(error), &["type", "name"]).unwrap_or("unknown");
    let message = pick_str(error.get("data"), &["message"])
        .or_else(|| pick_str(Some(error), &["message"]))
        .unwrap_or(kind);
    let mut failure = Failure::new(failure_class(kind), truncate_str(message, 2000));
    failure.native_code = Some(kind.to_string());
    failure
}

/// The class of an OpenCode error by its 2.x `type` (`Session.StructuredError`)
/// or 1.x `name`, where one says it plainly.
fn failure_class(kind: &str) -> FailureClass {
    match kind {
        "provider.auth" | "ProviderAuthError" => FailureClass::Auth,
        "provider.rate-limit" => FailureClass::RateLimited,
        "provider.invalid-request" => FailureClass::Request,
        "provider.transport" | "provider.timeout" => FailureClass::Transport,
        "ContextOverflowError" => FailureClass::Context,
        _ => FailureClass::Other,
    }
}

/// The reasoning ordinal of each reasoning part of a 2.x assistant message
/// that [`v2_assistant_blocks`] makes a `Thinking` block of.
fn v2_kept_reasoning(message: &serde_json::Value) -> Vec<usize> {
    v2_content(message)
        .filter(|part| part.get("type").and_then(|t| t.as_str()) == Some("reasoning"))
        .enumerate()
        .filter(|(_, part)| pick_str(Some(*part), &["text"]).is_some())
        .map(|(ordinal, _)| ordinal)
        .collect()
}

/// The items of an OpenCode session read from its store, with the ids
/// [`crate::item_ids::opencode`] gives the rows they come from, and how each
/// turn ended.
///
/// - A user message (a `user` row, a 1.x user message) is one item on its
///   first text or image, holding all of them; a `shell` row, the command the
///   user ran, is one on its call. Both are `<msg>`, and each opens a turn
///   keyed by its row id. The turns nobody wrote a message for are keyed by
///   their first row's, `<msg>-turn`.
/// - A compaction (a `compaction` row, a 1.x message holding only the
///   compaction part) is `<msg>`.
/// - An assistant row: each kept reasoning part by its ordinal; one text item
///   holding all its text, on the first; each tool call, its result folded
///   in; and the error item when it failed other than by an interrupt. An
///   interrupt's notice is no item: it is the turn's `cancelled`.
/// - Goal cards (from `synthetic` rows) are tool calls under their own call
///   id. Bookkeeping rows make nothing; an `idle` row only says how the turn
///   before it ended.
struct OpenCodeItems<'a> {
    rows: &'a HashMap<String, AssistantRow>,
    /// See [`LoadedMessages::turn_ends`].
    turn_ends: &'a HashMap<String, RowEnd>,
    /// See [`LoadedMessages::own_turns`].
    own_turns: &'a HashMap<String, TurnOrigin>,
}

/// What a block is an item of.
enum BlockRef<'m> {
    /// A reference [`crate::item_ids::opencode`] defines.
    Row(HistoryRef<'m>),
    /// A block no row reference names (a tool call without an id, an image in
    /// a reply): its place in its message.
    Position { message_id: &'m str, block: usize },
}

impl OpenCodeItems<'_> {
    /// The item `cx.block` is, `None` when it makes none: a tool result, the
    /// blocks a user message's or a reply's text item already holds, an
    /// interrupt's notice.
    fn block_ref<'m>(&self, cx: &BlockCtx<'m>) -> Option<BlockRef<'m>> {
        let message: &'m UnifiedMessage = cx.message;
        let block: &'m ContentBlock = cx.block;
        let message_id = message.id.as_str();
        let before = &message.content[..cx.block_index];
        let whole_row = BlockRef::Row(HistoryRef::Message { message_id });

        if matches!(message.role, MessageRole::User) {
            let carrier = if message.content.iter().any(is_prose) {
                is_prose(block) && !before.iter().any(is_prose)
            } else {
                cx.block_index == 0
            };
            return match block {
                _ if carrier => Some(whole_row),
                ContentBlock::ToolUse { tool_use_id, .. } => Some(tool_ref(
                    tool_use_id.as_deref(),
                    message_id,
                    cx.block_index,
                )),
                _ => None,
            };
        }

        match block {
            ContentBlock::Thinking { .. } => {
                let nth = before
                    .iter()
                    .filter(|earlier| matches!(earlier, ContentBlock::Thinking { .. }))
                    .count();
                let ordinal = self
                    .rows
                    .get(message_id)
                    .and_then(|row| row.reasoning.get(nth))
                    .copied()
                    .unwrap_or(nth);
                Some(BlockRef::Row(HistoryRef::Reasoning {
                    message_id,
                    ordinal,
                }))
            }
            ContentBlock::Text { .. } if self.is_notice(message, cx.block_index) => {
                let failed = matches!(self.end_of(message_id), Some(RowEnd::Failed(_)));
                failed.then_some(BlockRef::Row(HistoryRef::Error { message_id }))
            }
            ContentBlock::Text { .. } => {
                let first = !before
                    .iter()
                    .any(|earlier| matches!(earlier, ContentBlock::Text { .. }));
                first.then_some(BlockRef::Row(HistoryRef::AssistantText { message_id }))
            }
            ContentBlock::ToolUse { .. } if is_compaction_only(&message.content) => {
                Some(whole_row)
            }
            ContentBlock::ToolUse { tool_use_id, .. } => Some(tool_ref(
                tool_use_id.as_deref(),
                message_id,
                cx.block_index,
            )),
            ContentBlock::ToolResult { .. } => None,
            // The failure an `idle` row holds (`output_limit_error`).
            ContentBlock::TurnError { .. } => {
                Some(BlockRef::Row(HistoryRef::Error { message_id }))
            }
            _ => Some(BlockRef::Position {
                message_id,
                block: cx.block_index,
            }),
        }
    }

    fn end_of(&self, message_id: &str) -> Option<&RowEnd> {
        self.rows.get(message_id).map(|row| &row.end)
    }

    /// Whether block `index` of `message` is its row's failure notice.
    fn is_notice(&self, message: &UnifiedMessage, index: usize) -> bool {
        index + 1 == message.content.len()
            && self.rows.get(&message.id).is_some_and(|row| row.notice)
    }

    /// All the text of a reply, its failure notice aside.
    fn reply_text(&self, message: &UnifiedMessage) -> String {
        message
            .content
            .iter()
            .enumerate()
            .filter(|(index, _)| !self.is_notice(message, *index))
            .filter_map(|(_, block)| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

fn is_prose(block: &ContentBlock) -> bool {
    matches!(block, ContentBlock::Text { .. } | ContentBlock::Image { .. })
}

/// A tool call's item: `tool:<call>`, or its place when it has no id.
fn tool_ref<'m>(tool_use_id: Option<&'m str>, message_id: &'m str, block: usize) -> BlockRef<'m> {
    match tool_use_id.filter(|id| !id.is_empty()) {
        Some(call_id) => BlockRef::Row(HistoryRef::ToolCall { call_id }),
        None => BlockRef::Position { message_id, block },
    }
}

/// A user message's text and images, as its item's blocks.
fn user_item_blocks(message: &UnifiedMessage) -> Vec<UserBlock> {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(UserBlock::Text { text: text.clone() }),
            ContentBlock::Image {
                data,
                mime_type,
                uri,
            } => Some(UserBlock::Image {
                data: data.clone(),
                mime_type: mime_type.clone(),
                uri: uri.clone(),
            }),
            _ => None,
        })
        .collect()
}

impl ItemIdScheme for OpenCodeItems<'_> {
    fn block_id(&self, cx: &BlockCtx<'_>) -> Option<ItemId> {
        let (segment, session) = (cx.segment, cx.session);
        Some(match self.block_ref(cx)? {
            BlockRef::Row(reference) => history_id(segment, session, reference),
            // `item_ids::opencode`'s format, for a reference it does not define.
            BlockRef::Position { message_id, block } => ItemId::new(format!(
                "{segment}:opencode:{session}:{message_id}:block:{block}"
            )),
        })
    }

    /// The row id of the prompt (or command) that opened the turn, the durable
    /// id OpenCode gives a turn's start; of a turn without one, its opener's.
    fn turn_id(&self, cx: &TurnCtx<'_>) -> TurnId {
        match cx.opener {
            Some(opener) if !opener.id.is_empty() => TurnId::new(opener.id.clone()),
            _ => TurnId::new(format!("t{}", cx.turn_ordinal)),
        }
    }
}

impl ConvertHooks for OpenCodeItems<'_> {
    fn refine(&self, cx: &BlockCtx<'_>, mut item: Item) -> Option<Item> {
        match self.block_ref(cx) {
            Some(BlockRef::Row(HistoryRef::Message { .. })) => {
                if let ItemBody::UserMessage { content, .. } = &mut item.body {
                    *content = user_item_blocks(cx.message);
                }
            }
            Some(BlockRef::Row(HistoryRef::AssistantText { .. })) => {
                if let ItemBody::AssistantText { text } = &mut item.body {
                    *text = self.reply_text(cx.message);
                }
            }
            Some(BlockRef::Row(HistoryRef::Error { message_id })) => {
                if let Some(RowEnd::Failed(failure)) = self.end_of(message_id) {
                    item.body = ItemBody::Error {
                        failure: failure.clone(),
                    };
                }
            }
            _ => {}
        }
        Some(item)
    }

    /// How the turn ended: as its `idle` row says when it failed or was
    /// interrupted (a failure the turn's last assistant row holds is taken
    /// from that row, its error item's), else as its last assistant row
    /// ended: interrupted, failed, or cut short by the model's `finish`.
    fn turn_end(
        &self,
        _cx: &TurnCtx<'_>,
        messages: &[UnifiedMessage],
    ) -> Option<(StopReason, Option<Failure>)> {
        let last_row = messages
            .iter()
            .rev()
            .find_map(|message| self.rows.get(&message.id))
            .map(|row| &row.end);
        let idle = messages
            .iter()
            .rev()
            .find_map(|message| self.turn_ends.get(&message.id));
        match (idle, last_row) {
            (Some(RowEnd::Failed(_)), Some(row @ RowEnd::Failed(_))) => row.stop(),
            (Some(idle), _) => idle.stop(),
            (None, row) => row?.stop(),
        }
    }

    fn agent_turn(&self, message: &UnifiedMessage) -> bool {
        self.own_turns.get(&message.id) == Some(&TurnOrigin::Agent)
    }

    /// What the user asked for with a command, or a `shell` row, the command
    /// they ran: a user message holding its call and no text.
    fn prompt_turn(&self, message: &UnifiedMessage) -> bool {
        if self.own_turns.contains_key(&message.id) {
            return true;
        }
        !message.content.iter().any(is_prose)
            && message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::ToolUse { .. }))
    }
}

impl AgentParser for OpenCodeParser {
    fn list_conversations(&self) -> Result<Vec<ConversationSummary>, ParseError> {
        if self.existing_db().is_none() {
            return Ok(Vec::new());
        }

        self.block_on(self.list_conversations_from_sqlite())
    }

    fn get_conversation(&self, conversation_id: &str) -> Result<ConversationDetail, ParseError> {
        if self.existing_db().is_none() {
            return Err(ParseError::ConversationNotFound(
                conversation_id.to_string(),
            ));
        }

        self.block_on(self.get_conversation_from_sqlite(conversation_id))
    }

    /// The session's items under [`crate::item_ids::opencode`]'s history ids
    /// (see [`OpenCodeItems`]). The session is the conversation itself: a
    /// sub-agent's calls come nested under its launch, from its stats.
    fn read_events(
        &self,
        conversation_id: &str,
        segment: &str,
    ) -> Result<Vec<AgentEvent>, ParseError> {
        if self.existing_db().is_none() {
            return Err(ParseError::ConversationNotFound(
                conversation_id.to_string(),
            ));
        }

        let loaded = self.block_on(self.session_messages_from_sqlite(conversation_id))?;
        let items = OpenCodeItems {
            rows: &loaded.assistant_rows,
            turn_ends: &loaded.turn_ends,
            own_turns: &loaded.own_turns,
        };
        Ok(history_events::events_from_messages(
            AgentType::OpenCode,
            segment,
            conversation_id,
            &loaded.messages,
            &items,
            &items,
        ))
    }
}

pub fn resolve_opencode_base_dir() -> PathBuf {
    resolve_opencode_base_dir_for_env(&AgentEnv::inherited())
}

/// The database file a release build of OpenCode keeps in its data dir.
pub const OPENCODE_DB_FILE: &str = "opencode.db";

/// The database the OpenCode launched with `env` keeps its sessions in:
/// `$OPENCODE_DB` — taken from the data dir when relative — else
/// [`OPENCODE_DB_FILE`] in the data dir; `None` for `:memory:`, which keeps
/// nothing on disk (`cli/src/database-path.ts`, 2.2.0). Builds from a
/// non-release channel name theirs `opencode-<channel>.db`; codeg runs
/// release builds, so that name is not looked for.
pub fn resolve_opencode_db_path_for_env(env: &AgentEnv) -> Option<PathBuf> {
    let data_dir = resolve_opencode_base_dir_for_env(env);
    match env.var_os("OPENCODE_DB").filter(|name| !name.is_empty()) {
        Some(name) if name == ":memory:" => None,
        // `path.resolve(data, name)`: an absolute name stands on its own.
        Some(name) => Some(data_dir.join(name)),
        None => Some(data_dir.join(OPENCODE_DB_FILE)),
    }
}

/// The data dir of the OpenCode launched with `env`: `<XDG_DATA_HOME>/opencode`.
pub fn resolve_opencode_base_dir_for_env(env: &AgentEnv) -> PathBuf {
    resolve_xdg_data_home(env.var_os("XDG_DATA_HOME"), dirs::home_dir())
        .map(|xdg_data_home| xdg_data_home.join("opencode"))
        .unwrap_or_else(|| PathBuf::from("opencode"))
}

fn resolve_xdg_data_home(
    xdg_data_home_env: Option<std::ffi::OsString>,
    home_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    xdg_data_home_env
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir.map(|home| home.join(".local").join("share")))
}

fn normalize_optional_string(value: Option<String>) -> Option<String> {
    value.and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

/// Where an OpenCode database keeps a session.
///
/// OpenCode 2 moved sessions out of `session` / `message` / `part` into
/// `session_v2` / `session_message`. A fresh 2.x install has only the new
/// tables. A 1.x database that 2.x opens keeps the legacy ones: its one-shot
/// `V1Migration` copies every session across (`INSERT OR IGNORE`, progress in
/// `kv` under `migration.v1-v2`) and never looks at them again
/// (`core/src/database/v1-migration.bun.ts`: `if (state?.phase ===
/// "completed") return`), while a 1.x binary still pointed at the file goes on
/// writing there. Reading both keeps a session 1.x wrote after the migration,
/// and a copy the lossy migration thinned out (see [`supersedes`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionStore {
    /// `session` + `message` + `part`.
    Legacy,
    /// `session_v2` + `session_message`.
    V2,
}

/// One store's copy of a session, before the copies are reconciled.
struct StoredSummary {
    summary: ConversationSummary,
    created_ms: i64,
    updated_ms: i64,
    store: SessionStore,
}

/// The session stores this database has, legacy first. A store counts only
/// when every table it is read from exists, so a half-present one is skipped
/// instead of failing every read with `no such table`.
async fn session_stores(conn: &DatabaseConnection) -> Result<Vec<SessionStore>, ParseError> {
    let rows = conn
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            r#"
            SELECT name
            FROM sqlite_master
            WHERE type = 'table'
              AND name IN ('session', 'message', 'part', 'session_v2', 'session_message')
            "#
            .to_owned(),
        ))
        .await?;
    let mut tables = Vec::with_capacity(rows.len());
    for row in rows {
        tables.push(row.try_get::<String>("", "name")?);
    }
    let has = |names: &[&str]| names.iter().all(|name| tables.iter().any(|t| t == name));

    let mut stores = Vec::with_capacity(2);
    if has(&["session", "message", "part"]) {
        stores.push(SessionStore::Legacy);
    }
    if has(&["session_v2", "session_message"]) {
        stores.push(SessionStore::V2);
    }
    Ok(stores)
}

/// Whether `candidate` is the copy of a session to read over `kept`.
///
/// The one written last wins: `time_updated` moves with every prompt and
/// rename, in both stores. A session continued in 2.x after the migration is
/// read from `session_v2`; one continued in 1.x from the legacy tables, which
/// are the only ones that saw it.
///
/// A tie means neither side has changed since the migration copied the
/// session — it carries `time_updated` over as-is, and every 2.x write to a
/// session (a prompt, a rename, archiving it, a revert) moves it
/// (`core/src/session/projector.ts`) — and then the legacy copy wins, because
/// the migrated one is a lossy projection of it: a compaction's divider and
/// summary merge into one record, slash-command sub-agent runs are dropped,
/// cleared tool output becomes a placeholder, and an assistant message's
/// completion is taken from its row's last write, which can stretch a
/// seconds-long reply to days.
fn supersedes(candidate: &StoredSummary, kept: &StoredSummary) -> bool {
    candidate.updated_ms > kept.updated_ms
        || (candidate.updated_ms == kept.updated_ms
            && candidate.store == SessionStore::Legacy
            && kept.store != SessionStore::Legacy)
}

/// One copy per session, picked by [`supersedes`], in the order each
/// session's first copy arrived — less the sessions OpenCode 2 deleted.
///
/// 2.x deletes a session from `session_v2` alone (`core/src/session/
/// projector.ts`: `bus.project(SessionEvent.Deleted, …)` runs
/// `db.delete(SessionTable)`), so a session it migrated and then deleted lives
/// on in the legacy tables, and listing both stores brought it back. The
/// migration copies every legacy session that exists when it runs, so a
/// legacy copy with no 2.x one that is no newer than the migration's
/// completion (`migrated_at`, see [`v1_migration_completed_at`]) is one 2.x
/// deleted. One created later is a session a 1.x binary wrote since, which
/// only the legacy tables ever held.
fn reconcile_session_copies(
    copies: Vec<StoredSummary>,
    migrated_at: Option<i64>,
) -> Vec<StoredSummary> {
    let in_v2: HashSet<String> = copies
        .iter()
        .filter(|copy| copy.store == SessionStore::V2)
        .map(|copy| copy.summary.id.clone())
        .collect();
    let deleted_in_v2 = |copy: &StoredSummary| {
        copy.store == SessionStore::Legacy
            && !in_v2.contains(&copy.summary.id)
            && migrated_at.is_some_and(|at| copy.created_ms <= at)
    };

    let mut slots: HashMap<String, usize> = HashMap::with_capacity(copies.len());
    let mut kept: Vec<StoredSummary> = Vec::with_capacity(copies.len());
    for copy in copies {
        if deleted_in_v2(&copy) {
            continue;
        }
        match slots.get(&copy.summary.id) {
            Some(&slot) => {
                if supersedes(&copy, &kept[slot]) {
                    kept[slot] = copy;
                }
            }
            None => {
                slots.insert(copy.summary.id.clone(), kept.len());
                kept.push(copy);
            }
        }
    }
    kept
}

/// When OpenCode 2 finished copying this database's 1.x sessions into its own
/// tables: the `kv` row `migration.v1-v2` it writes `{"phase":"completed"}`
/// into last (`core/src/database/v1-migration.bun.ts`), stamped with
/// `time_updated` by that write. `None` for a database it never migrated —
/// one without the `kv` table, as 1.x left it — or is still migrating.
async fn v1_migration_completed_at(conn: &DatabaseConnection) -> Option<i64> {
    conn.query_one_raw(Statement::from_string(
        DbBackend::Sqlite,
        "SELECT time_updated FROM kv \
         WHERE key = 'migration.v1-v2' \
           AND json_extract(value, '$.phase') = 'completed'"
            .to_owned(),
    ))
    .await
    .ok()??
    .try_get("", "time_updated")
    .ok()
}

/// The summary columns [`OpenCodeParser::parse_sqlite_summary_row`] reads,
/// from one store, followed by `tail` (the listing's order, or a lookup by id).
fn summary_sql(store: SessionStore, tail: &str) -> String {
    match store {
        SessionStore::Legacy => format!(
            r#"
                SELECT
                    s.id AS id,
                    s.directory AS directory,
                    s.parent_id AS parent_id,
                    s.title AS title,
                    {FIRST_USER_TEXT_SQL},
                    s.time_created AS created_ms,
                    s.time_updated AS updated_ms,
                    COALESCE((
                        SELECT COUNT(*)
                        FROM message m
                        WHERE m.session_id = s.id
                    ), 0) AS message_count,
                    (
                        SELECT json_extract(m2.data, '$.modelID')
                        FROM message m2
                        WHERE m2.session_id = s.id
                          AND json_extract(m2.data, '$.role') = 'assistant'
                        ORDER BY m2.time_created DESC
                        LIMIT 1
                    ) AS model
                FROM session s
                {tail}
                "#
        ),
        // Counted like the legacy `message` table: the user's and the
        // assistant's messages, not the bookkeeping rows around them.
        SessionStore::V2 => format!(
            r#"
                SELECT
                    s.id AS id,
                    s.directory AS directory,
                    s.parent_id AS parent_id,
                    s.title AS title,
                    {FIRST_USER_TEXT_SQL_V2},
                    s.time_created AS created_ms,
                    s.time_updated AS updated_ms,
                    COALESCE((
                        SELECT COUNT(*)
                        FROM session_message m
                        WHERE m.session_id = s.id
                          AND m.type IN ('user', 'assistant')
                    ), 0) AS message_count,
                    (
                        SELECT json_extract(m2.data, '$.model.id')
                        FROM session_message m2
                        WHERE m2.session_id = s.id
                          AND m2.type = 'assistant'
                        ORDER BY m2.seq DESC
                        LIMIT 1
                    ) AS model
                FROM session_v2 s
                {tail}
                "#
        ),
    }
}

/// The first words the user actually typed in a session, used to stand in for
/// OpenCode's placeholder title (see [`resolve_title`]).
///
/// A correlated subquery rather than a join, so the listing stays a single
/// statement; the `CASE` guard keeps it from running at all for the sessions
/// that already carry a real title — which, on a healthy install, is most of
/// them. `synthetic` parts are excluded for the same reason the transcript
/// drops them: they are text OpenCode injected for the model, not words anyone
/// typed, and a session that opens with one would otherwise be named after a
/// plan/build switch reminder.
const FIRST_USER_TEXT_SQL: &str = r#"CASE
                        WHEN s.title LIKE 'New session - %'
                          OR s.title LIKE 'Child session - %' THEN (
                            SELECT json_extract(p.data, '$.text')
                            FROM message um
                            JOIN part p ON p.message_id = um.id
                            WHERE um.session_id = s.id
                              AND json_extract(um.data, '$.role') = 'user'
                              AND json_extract(p.data, '$.type') = 'text'
                              AND COALESCE(json_extract(p.data, '$.synthetic'), 0) = 0
                              AND TRIM(COALESCE(json_extract(p.data, '$.text'), '')) <> ''
                            ORDER BY um.time_created ASC, um.id ASC,
                                     p.time_created ASC, p.id ASC
                            LIMIT 1
                        )
                    END AS first_user_text"#;

/// [`FIRST_USER_TEXT_SQL`] for OpenCode 2's store, where the prompt is one
/// `text` field on the `user` message and injected text is a message type of
/// its own (`synthetic`) rather than a flag.
///
/// 2.x also stopped writing the placeholder: a session it has not named yet
/// has no title at all (`SessionTitleFallback.isFallbackTitle` treats both
/// alike), so a missing title falls back the same way.
const FIRST_USER_TEXT_SQL_V2: &str = r#"CASE
                        WHEN s.title IS NULL
                          OR TRIM(s.title) = ''
                          OR s.title LIKE 'New session - %'
                          OR s.title LIKE 'Child session - %' THEN (
                            SELECT json_extract(um.data, '$.text')
                            FROM session_message um
                            WHERE um.session_id = s.id
                              AND um.type = 'user'
                              AND TRIM(COALESCE(json_extract(um.data, '$.text'), '')) <> ''
                            ORDER BY um.seq ASC
                            LIMIT 1
                        )
                    END AS first_user_text"#;

/// OpenCode names a session at creation time, before anyone has said anything:
/// `title: q.title ?? (q.parentID ? "Child session - " : "New session - ") +
/// new Date().toISOString()`. A real title is supposed to replace it on the
/// first turn (`SessionPrompt.ensureTitle` asks the `title` agent for one), but
/// that call is forked and its failures swallowed (`.pipe(ignore, forkIn)`), so
/// whenever the small model is unreachable the placeholder is simply what the
/// session is called forever — 243 of the 432 sessions in the author's store.
const DEFAULT_TITLE_PREFIXES: [&str; 2] = ["New session - ", "Child session - "];

/// Whether `title` is one of OpenCode's placeholders. Mirrors its own
/// `Session.isDefaultTitle`, which anchors the timestamp exactly:
/// `^(New session - |Child session - )\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$`.
/// Matching the full shape rather than just the prefix is what keeps a session
/// the user deliberately named "New session - notes" out of the fallback.
fn is_default_title(title: &str) -> bool {
    DEFAULT_TITLE_PREFIXES
        .iter()
        .any(|prefix| title.strip_prefix(prefix).is_some_and(is_iso_instant))
}

/// Whether `value` has the exact shape `new Date().toISOString()` produces.
fn is_iso_instant(value: &str) -> bool {
    // `0` stands for "any ASCII digit"; every other byte must match literally.
    const SHAPE: &[u8] = b"0000-00-00T00:00:00.000Z";
    let bytes = value.as_bytes();
    bytes.len() == SHAPE.len()
        && bytes.iter().zip(SHAPE).all(|(byte, slot)| match slot {
            b'0' => byte.is_ascii_digit(),
            _ => byte == slot,
        })
}

/// Split OpenCode's fork marker off a title. Forking renames `<title>` to
/// `<title> (fork #1)` and `<title> (fork #N)` to `<title> (fork #N+1)`, which
/// means a fork of an unnamed session inherits the placeholder with a suffix —
/// a string OpenCode's own `isDefaultTitle` no longer recognises. Peeling the
/// marker lets the fallback see the placeholder underneath, and re-attaching it
/// keeps the one genuinely meaningful part: which fork this is.
fn split_fork_suffix(title: &str) -> (&str, &str) {
    const MARKER: &str = " (fork #";
    let Some(without_paren) = title.strip_suffix(')') else {
        return (title, "");
    };
    let Some(at) = without_paren.rfind(MARKER) else {
        return (title, "");
    };
    let number = &without_paren[at + MARKER.len()..];
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return (title, "");
    }
    (&title[..at], &title[at..])
}

/// Resolve what to call a session: its own title when it has one, otherwise the
/// opening user message — the same substitution OpenCode's TUI makes
/// (`if (title && !isDefaultTitle(title)) … else first non-empty message text`).
///
/// Falling back to `None` when there is nothing to derive from is deliberate:
/// the UI's own "untitled" label reads better than a machine placeholder, and
/// it is what every other agent's untitled session already shows.
fn resolve_title(title: Option<String>, first_user_text: Option<String>) -> Option<String> {
    let Some(title) = normalize_optional_string(title) else {
        return derived_title(first_user_text, "");
    };
    let (base, fork) = split_fork_suffix(&title);
    if !is_default_title(base) {
        return Some(title);
    }
    derived_title(first_user_text, fork)
}

fn derived_title(first_user_text: Option<String>, fork_suffix: &str) -> Option<String> {
    let text = normalize_optional_string(first_user_text)?;
    let derived = super::title_from_user_text(&text);
    if derived.is_empty() {
        return None;
    }
    Some(format!("{derived}{fork_suffix}"))
}

fn value_to_preview(value: Option<&serde_json::Value>) -> Option<String> {
    let v = value?;
    if v.is_null() {
        return None;
    }

    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    } else {
        serde_json::to_string(v).ok()
    }
}

fn extract_file_reference(value: &serde_json::Value) -> Option<String> {
    value
        .get("source")
        .and_then(|s| s.get("path"))
        .and_then(|v| v.as_str())
        .or_else(|| value.get("filename").and_then(|v| v.as_str()))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn parse_data_uri_image(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    let without_prefix = trimmed.strip_prefix("data:")?;
    let marker = ";base64,";
    let marker_idx = without_prefix.find(marker)?;
    let mime_type = without_prefix.get(..marker_idx)?.trim();
    if !mime_type.starts_with("image/") {
        return None;
    }
    let data = without_prefix.get(marker_idx + marker.len()..)?.trim();
    if data.is_empty() {
        return None;
    }
    Some((mime_type.to_string(), data.to_string()))
}

fn extract_opencode_file_image(value: &serde_json::Value) -> Option<ContentBlock> {
    let mime = value
        .get("mime")
        .or_else(|| value.get("mimeType"))
        .or_else(|| value.get("mime_type"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|m| !m.is_empty() && m.starts_with("image/"))
        .map(|s| s.to_string());

    let url = value
        .get("url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(raw_url) = url {
        if let Some((mime_type, data)) = parse_data_uri_image(raw_url) {
            let uri = value
                .get("filename")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            return Some(ContentBlock::Image {
                data,
                mime_type,
                uri,
            });
        }
    }

    let mime_type = mime?;
    let data = value
        .get("data")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())?;
    let uri = value
        .get("filename")
        .and_then(|v| v.as_str())
        .or_else(|| {
            value
                .get("source")
                .and_then(|s| s.get("path"))
                .and_then(|v| v.as_str())
        })
        // A 2.x attachment (`Prompt.FileAttachment`) names itself `name`.
        .or_else(|| value.get("name").and_then(|v| v.as_str()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());

    Some(ContentBlock::Image {
        data,
        mime_type,
        uri,
    })
}

/// One OpenCode tool call rewritten into codeg's shared tool vocabulary.
struct NormalizedToolCall {
    tool_name: String,
    input_preview: Option<String>,
    output_preview: Option<String>,
    is_error: bool,
    /// The exit status a command call recorded (`state.metadata.exit`).
    exit_code: Option<i64>,
    /// What the call records only in its `metadata` and its card reads from
    /// `_meta` — an `execute` script's calls, a command's non-zero exit — the
    /// same entries the live stream writes
    /// (`acp::connection::opencode_metadata_meta`).
    meta: Option<serde_json::Value>,
}

/// First present, non-empty string among `keys`, trimmed. For labels only
/// (paths, names, error messages) — NEVER for source text, which must stay
/// byte-exact (see `pick_str_verbatim`).
fn pick_str<'a>(value: Option<&'a serde_json::Value>, keys: &[&str]) -> Option<&'a str> {
    let obj = value?;
    keys.iter().find_map(|key| {
        obj.get(*key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    })
}

/// First present string among `keys`, byte-for-byte. For source text —
/// `oldString`/`newString`/`patchText` — where trimming corrupts the payload:
/// an indentation-only edit trims both sides to the same string and renders as
/// an empty diff with zero changed-line stats. An empty string is returned
/// as-is (an empty `oldString` is OpenCode's create-file form of `edit`).
fn pick_str_verbatim<'a>(value: Option<&'a serde_json::Value>, keys: &[&str]) -> Option<&'a str> {
    let obj = value?;
    keys.iter().find_map(|key| obj.get(*key).and_then(|v| v.as_str()))
}

/// Copy `value[from]` into `out[to]` verbatim when present and not null.
fn copy_field(
    out: &mut serde_json::Map<String, serde_json::Value>,
    value: Option<&serde_json::Value>,
    from: &str,
    to: &str,
) {
    if let Some(v) = value.and_then(|o| o.get(from)) {
        if !v.is_null() {
            out.insert(to.to_string(), v.clone());
        }
    }
}

fn insert_str(out: &mut serde_json::Map<String, serde_json::Value>, key: &str, value: &str) {
    out.insert(key.to_string(), serde_json::Value::String(value.to_string()));
}

/// Start line of the first hunk in a unified diff (`@@ -12,7 +12,8 @@` → 12).
///
/// OpenCode hands us the real patch it applied, so the Edit card can label its
/// hunks with true file line numbers instead of restarting at 1. This is the
/// same `_start_line` hint the live ACP path injects by re-reading the file
/// from disk (`acp/connection.rs::inject_start_line`) — here it is exact and
/// needs no filesystem access.
fn first_hunk_start_line(diff: &str) -> Option<u64> {
    diff.lines()
        .find(|line| line.starts_with("@@ -"))
        .and_then(|line| {
            let rest = line.strip_prefix("@@ -")?;
            let end = rest.find([',', ' '])?;
            rest.get(..end)?.parse::<u64>().ok()
        })
        .filter(|n| *n > 0)
}

/// Unwrap the `<skill_content name="…">…</skill_content>` envelope the `skill`
/// tool returns, keeping only the skill body. The envelope repeats the skill
/// name three ways and appends a base-directory blurb plus a sampled
/// `<skill_files>` listing — a wall of boilerplate in front of every skill
/// load. Returns the input unchanged when the envelope is absent.
pub fn unwrap_skill_content(raw: &str) -> String {
    let Some(open_end) = raw.find("<skill_content").and_then(|start| {
        raw[start..]
            .find('>')
            .map(|offset| start + offset + 1)
            .filter(|end| *end <= raw.len())
    }) else {
        return raw.to_string();
    };
    let close = raw[open_end..]
        .find("</skill_content>")
        .map(|i| open_end + i)
        .unwrap_or(raw.len());

    let mut body = raw[open_end..close].trim();
    if let Some(files_start) = body.find("\n<skill_files>") {
        body = body[..files_start].trim_end();
    }
    // Drop the trailing "Base directory for this skill: …" preamble block,
    // which is machine guidance rather than skill content.
    if let Some(base_dir) = body.find("\nBase directory for this skill:") {
        body = body[..base_dir].trim_end();
    }

    if body.is_empty() {
        raw.to_string()
    } else {
        body.to_string()
    }
}

/// Rewrite OpenCode's tool call into the canonical names and snake_case input
/// keys every renderer in codeg dispatches on (`file_path`, `old_string`,
/// `new_string`, `pattern`, …).
///
/// OpenCode names its tool arguments in camelCase (`filePath`, `oldString`),
/// so without this pass the dedicated cards found none of the fields they look
/// for: the Edit card rendered an empty diff, the Write/Read cards lost their
/// file path, and the changed-line tallies in `session-files.ts` came up zero.
/// Doing it here rather than in the renderer follows `parsers/cursor.rs`, which
/// likewise maps its agent's wire arguments onto the shared vocabulary.
fn normalize_tool_call(raw_tool: &str, state: Option<&serde_json::Value>) -> NormalizedToolCall {
    let input = state.and_then(|s| s.get("input"));
    let metadata = state.and_then(|s| s.get("metadata"));
    let name = raw_tool.trim().to_ascii_lowercase();

    // A failed call carries `state.error` and no `state.output`. Reading only
    // `output` left every failure rendering as an empty red card with no
    // indication of what went wrong.
    let error_text = tool_error_text(state);
    // OpenCode 2 records the result as `state.content` instead (see
    // `tool_content_text`), so a 2.x call that has no `output` falls to it.
    let raw_output = state
        .and_then(|s| s.get("output"))
        .and_then(|v| value_to_preview(Some(v)))
        .or_else(|| tool_content_text(state));
    // Folded in here rather than at the call site so this function is the
    // single source of truth: the arms below override the verdict in BOTH
    // directions (`invalid` completes "successfully" but is a failure; a
    // dismissed `question` unwinds through `state.error` but is an outcome).
    let mut is_error =
        error_text.is_some() || is_error_status(pick_str(state, &["status"]).unwrap_or(""));
    let mut output_preview = raw_output.clone().or_else(|| error_text.clone());

    let mut obj = serde_json::Map::new();
    let mut tool_name = raw_tool.to_string();
    let mut input_preview: Option<String> = None;
    let mut exit_code: Option<i64> = None;

    match name.as_str() {
        "edit" => {
            // `filePath` is the long-standing argument; `path` is what the
            // rewritten (v2) edit tool takes. `metadata.filediff.file` is the
            // absolute path OpenCode resolved, used when neither is present.
            if let Some(path) = pick_str(input, &["filePath", "path", "file_path"]).or_else(|| {
                pick_str(
                    metadata.and_then(|m| m.get("filediff")),
                    &["file", "filePath"],
                )
            }) {
                insert_str(&mut obj, "file_path", path);
            }
            if let Some(old) = pick_str_verbatim(input, &["oldString", "old_string"]) {
                insert_str(&mut obj, "old_string", old);
            }
            if let Some(new) = pick_str_verbatim(input, &["newString", "new_string"]) {
                insert_str(&mut obj, "new_string", new);
            }
            copy_field(&mut obj, input, "replaceAll", "replace_all");
            copy_field(&mut obj, input, "replace_all", "replace_all");

            // 2.x reports the diff per file, under `metadata.files[].patch`.
            if let Some(start_line) = pick_str(metadata, &["diff"])
                .or_else(|| pick_str(metadata.and_then(|m| m.get("filediff")), &["patch"]))
                .or_else(|| {
                    pick_str(
                        metadata
                            .and_then(|m| m.get("files"))
                            .and_then(|files| files.get(0)),
                        &["patch"],
                    )
                })
                .and_then(first_hunk_start_line)
            {
                obj.insert("_start_line".to_string(), serde_json::json!(start_line));
            }
        }
        "write" => {
            tool_name = "write".to_string();
            if let Some(path) = pick_str(input, &["filePath", "path", "file_path"])
                .or_else(|| pick_str(metadata, &["filepath", "filePath"]))
            {
                insert_str(&mut obj, "file_path", path);
            }
            copy_field(&mut obj, input, "content", "content");
        }
        "read" => {
            tool_name = "read".to_string();
            if let Some(path) = pick_str(input, &["filePath", "path", "file_path"]) {
                insert_str(&mut obj, "file_path", path);
            }
            copy_field(&mut obj, input, "offset", "offset");
            copy_field(&mut obj, input, "limit", "limit");
            if let Some(structured) = structure_read_output(metadata).or_else(|| {
                output_preview
                    .as_deref()
                    .and_then(structure_read_output_text)
            }) {
                output_preview = Some(structured);
            }
        }
        "bash" => {
            tool_name = "bash".to_string();
            copy_field(&mut obj, input, "command", "command");
            copy_field(&mut obj, input, "description", "description");
            // A command that only writes to stderr leaves `state.output`
            // empty while `metadata.output` still holds the combined stream.
            if output_preview.is_none() {
                output_preview = pick_str(metadata, &["output"]).map(str::to_string);
            }
            exit_code = command_exit_code(metadata);
        }
        // OpenCode 2's command tool (1.x's `bash`). Its input passes through
        // as written — `command`, plus `workdir` / `timeout` / `background`
        // when the model set them; the frontend reads `shell` as `bash` — but
        // its exit status is taken from the field: the text only says
        // "Exited with code N" (2.2.7: "Exit code: N") after the output, and
        // only for a non-zero status (`core/src/shell/result.ts`, `notice`),
        // while a 1.x `bash` result never printed it at all. A command a
        // signal ended has `metadata.signal` and no `exit`; the frontend reads
        // its signal from that closing line (`extractAgentReportedExit`).
        "shell" => {
            exit_code = command_exit_code(metadata);
        }
        "grep" => {
            tool_name = "grep".to_string();
            copy_field(&mut obj, input, "pattern", "pattern");
            copy_field(&mut obj, input, "path", "path");
            // OpenCode calls the file filter `include`; every renderer and the
            // `glob`-vs-`grep` classifier read it as `glob` (see cursor.rs).
            copy_field(&mut obj, input, "include", "glob");
            copy_field(&mut obj, input, "limit", "limit");
        }
        "glob" => {
            tool_name = "glob".to_string();
            copy_field(&mut obj, input, "pattern", "pattern");
            copy_field(&mut obj, input, "path", "path");
            copy_field(&mut obj, input, "limit", "limit");
        }
        // The v1 `patch` tool and the v2 `apply_patch` tool both take one
        // freeform patch document. The Apply-Patch card takes that text
        // directly, not a JSON envelope.
        "patch" | "apply_patch" => {
            tool_name = "apply_patch".to_string();
            // Verbatim: patch text is source material — context lines begin
            // with a significant leading space.
            input_preview = pick_str_verbatim(input, &["patchText", "patch_text", "patch"])
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .or_else(|| input.and_then(|v| value_to_preview(Some(v))));
        }
        "skill" => {
            tool_name = "skill".to_string();
            // 1.x takes the skill as `name`; 2.x as `id` (`core/src/tool/
            // plugin/skill.ts`), reporting its display name in
            // `metadata.name` once loaded — which a failed load never gets to.
            if let Some(skill) = pick_str(input, &["name", "skill"])
                .or_else(|| pick_str(metadata, &["name", "skill"]))
                .or_else(|| pick_str(input, &["id"]))
            {
                // `skill` is the field the card titles itself from; `name` is
                // kept so the raw argument still shows in the generic view.
                insert_str(&mut obj, "skill", skill);
                insert_str(&mut obj, "name", skill);
            }
            if let Some(raw) = raw_output.as_deref() {
                output_preview = Some(unwrap_skill_content(raw));
            }
        }
        // OpenCode substitutes the `invalid` tool when the model calls a tool
        // with arguments that fail schema validation. It completes
        // successfully from OpenCode's point of view, so nothing downstream
        // would flag it without this.
        "invalid" => {
            tool_name = "invalid".to_string();
            copy_field(&mut obj, input, "tool", "tool");
            copy_field(&mut obj, input, "error", "error");
            is_error = true;
        }
        "webfetch" => {
            tool_name = "webfetch".to_string();
            copy_field(&mut obj, input, "url", "url");
            copy_field(&mut obj, input, "format", "format");
        }
        "websearch" => {
            tool_name = "websearch".to_string();
            copy_field(&mut obj, input, "query", "query");
        }
        "question" => {
            tool_name = "question".to_string();
            input_preview = normalize_question_input(input);
            if let Some(structured) =
                structure_question_output(input, metadata, error_text.as_deref())
            {
                output_preview = Some(structured);
                // Dismissing a question is an outcome, not a tool failure —
                // OpenCode only reports it through `state.error` because the
                // tool has to unwind. The card renders "declined" from the
                // envelope; flagging the result as an error on top of that
                // would show a red failure card instead.
                is_error = false;
            }
        }
        // Already canonical (`todowrite` → `{todos}`, MCP and `lsp_*` tools
        // carry server-defined shapes).
        _ => {
            input_preview = input.and_then(|v| value_to_preview(Some(v)));
        }
    }

    if input_preview.is_none() {
        input_preview = if obj.is_empty() {
            input.and_then(|v| value_to_preview(Some(v)))
        } else {
            Some(serde_json::Value::Object(obj).to_string())
        };
    }

    let meta = metadata
        .map(|metadata| crate::acp::connection::opencode_metadata_meta(&name, metadata))
        .filter(|extras| !extras.is_empty())
        .map(serde_json::Value::Object);

    NormalizedToolCall {
        tool_name,
        input_preview,
        output_preview,
        is_error,
        exit_code,
        meta,
    }
}

/// The exit status OpenCode recorded for a command, `state.metadata.exit` —
/// 1.x's `bash` and 2.x's `shell` alike (`core/src/shell/result.ts`,
/// `metadata`). It is a number field in both; a command a signal ended has
/// none.
fn command_exit_code(metadata: Option<&serde_json::Value>) -> Option<i64> {
    let exit = metadata?.get("exit")?;
    exit.as_i64().or_else(|| {
        exit.as_f64()
            .filter(|code| code.is_finite() && code.fract() == 0.0)
            .map(|code| code as i64)
    })
}

/// Why a tool call failed: 1.x stores `state.error` as the message itself,
/// 2.x as `{type, message}` (`Session.StructuredError`).
fn tool_error_text(state: Option<&serde_json::Value>) -> Option<String> {
    pick_str(state, &["error"])
        .or_else(|| pick_str(state.and_then(|s| s.get("error")), &["message"]))
        .map(str::to_string)
}

/// What a 2.x tool call returned. OpenCode 2 replaced the single
/// `state.output` string with `state.content`, a list of text and file items,
/// and a result can span several: the shell tool returns the command's output
/// and its exit notice as two. `None` when there is no text at all.
fn tool_content_text(state: Option<&serde_json::Value>) -> Option<String> {
    let items = state?.get("content")?.as_array()?;
    let text = items
        .iter()
        .filter(|item| item.get("type").and_then(|t| t.as_str()) == Some("text"))
        .filter_map(|item| item.get("text").and_then(|t| t.as_str()))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    (!text.is_empty()).then_some(text)
}

/// Rebuild a `read` result from `state.metadata.display`.
///
/// `state.output` wraps the file in `<path>`/`<type>`/`<content>` tags and
/// prefixes every line with `N: `. `parsers::strip_numbered_lines` only knows
/// the `→`/tab delimiters, so the envelope and the prefixes both survived into
/// the card. `display` carries the same content already clean, plus the true
/// first line number, which is exactly the `{start_line, content}` shape the
/// shared read-output structurizer produces for the other agents.
///
/// Shared with the LIVE path (`acp::connection::opencode_live_tool_output`):
/// OpenCode's completion frame ships the same `metadata` under `rawOutput`, so
/// both halves hand the Read card the identical payload and a reload no longer
/// changes how a finished `read` renders. `metadata.display` is unique to the
/// `read` tool, which is what makes it safe to key on the shape alone.
pub fn structure_read_output(metadata: Option<&serde_json::Value>) -> Option<String> {
    let display = metadata?.get("display")?;
    match display.get("type").and_then(|v| v.as_str())? {
        "file" => {
            let text = display.get("text").and_then(|v| v.as_str())?;
            let start_line = display
                .get("lineStart")
                .and_then(|v| v.as_u64())
                .filter(|n| *n > 0)
                .unwrap_or(1);
            Some(
                serde_json::json!({ "start_line": start_line, "content": text })
                    .to_string(),
            )
        }
        "directory" => {
            let entries: Vec<&str> = display
                .get("entries")?
                .as_array()?
                .iter()
                .filter_map(|e| e.as_str())
                .collect();
            (!entries.is_empty()).then(|| entries.join("\n"))
        }
        _ => None,
    }
}

/// [`structure_read_output`] for OpenCode 2, whose `read` carries no
/// `metadata.display`: the file is in the result text itself, as
/// `core/src/tool/plugin/read.ts` (`toModelContent`) renders it for the model —
/// a `Read file <path>, lines <a>-<b>` header, then each line prefixed with its
/// number and `": "`, then possibly `[Output truncated. Continue reading with
/// offset: <n>]`. Since 2.2.7 an offset past the end returns the file's last
/// lines instead of failing, the header then ending in `(offset <o> is past
/// the end; the file has <n> lines)`. A directory reads as `Read directory
/// <path>, entries <a>-<b>` followed by one entry per line.
///
/// Returns the same payload as the 1.x path (`{"start_line", "content"}` JSON
/// for a file, the entries one per line for a directory), or `None` when the
/// text is not in that shape — an image or PDF read, an error, a format a later
/// release changes — so the caller keeps the text as it came.
///
/// Shared with the live path (`acp::connection::opencode_live_tool_output`),
/// which receives the same text as the completion frame's content.
pub fn structure_read_output_text(text: &str) -> Option<String> {
    let mut lines = text.split('\n');
    let header = lines.next()?.trim_end_matches('\r');
    if header.starts_with("Read directory ") {
        let entries: Vec<&str> = lines
            .map(|line| line.trim_end_matches('\r'))
            .filter(|line| !line.starts_with("[Output truncated."))
            .filter(|line| !line.is_empty())
            .collect();
        return Some(entries.join("\n"));
    }
    let rest = header.strip_prefix("Read file ")?;
    let rest = match rest.rsplit_once(" (offset ") {
        Some((head, note)) if note.ends_with(" line)") || note.ends_with(" lines)") => head,
        _ => rest,
    };
    if rest.ends_with(", 0 lines") {
        return Some(serde_json::json!({ "start_line": 1, "content": "" }).to_string());
    }
    let range = rest.rsplit_once(", lines ")?.1;
    let (first, last) = range.split_once('-')?;
    let first: u64 = first.parse().ok().filter(|n| *n > 0)?;
    let last: u64 = last.parse().ok().filter(|n| *n >= first)?;

    let mut body: Vec<&str> = Vec::new();
    let mut expected = first;
    for line in lines {
        if expected > last {
            // Only the truncation notice may follow the last numbered line.
            if line.starts_with("[Output truncated.") {
                continue;
            }
            return None;
        }
        let prefix = format!("{expected}: ");
        // A trimmed result loses the space after the number of an empty last
        // line (`tool_content_text` trims each text item).
        let content = match line.strip_prefix(prefix.as_str()) {
            Some(content) => content,
            None if line == prefix.trim_end() => "",
            None => return None,
        };
        body.push(content);
        expected += 1;
    }
    if expected != last + 1 {
        return None;
    }
    Some(serde_json::json!({ "start_line": first, "content": body.join("\n") }).to_string())
}

/// A context compaction, as the provider-neutral tool pair every agent's
/// compaction renders through (`_meta.contextCompaction` on a ToolUse plus its
/// settled ToolResult — see `parsers::pi::parse_compaction`). The pair is
/// required: a ToolUse with no result reads as a call still running. `failed`
/// marks the compaction OpenCode gave up on, which the card shows as such.
fn compaction_divider(
    tool_use_id: String,
    marker: serde_json::Map<String, serde_json::Value>,
    failed: bool,
) -> [ContentBlock; 2] {
    [
        ContentBlock::ToolUse {
            tool_use_id: Some(tool_use_id.clone()),
            tool_name: "context_compaction".to_string(),
            input_preview: None,
            status: None,
            meta: Some(serde_json::Value::Object(
                [(
                    "contextCompaction".to_string(),
                    serde_json::Value::Object(marker),
                )]
                .into_iter()
                .collect(),
            )),
        },
        ContentBlock::ToolResult {
            tool_use_id: Some(tool_use_id),
            output_preview: None,
            is_error: failed,
            agent_stats: None,
            images: Vec::new(),
            exit_code: None,
        },
    ]
}

/// Whether `blocks` is nothing but the compaction divider pair this parser
/// synthesizes for a `compaction` part — the test that decides whether a
/// message gets re-filed from user to assistant (see the call site).
fn is_compaction_only(blocks: &[ContentBlock]) -> bool {
    let mut saw_compaction = false;
    for block in blocks {
        match block {
            ContentBlock::ToolUse { tool_name, .. } if tool_name == "context_compaction" => {
                saw_compaction = true;
            }
            // The paired result carries no name of its own; it is only ever
            // emitted beside the ToolUse above.
            ContentBlock::ToolResult { .. } => {}
            _ => return false,
        }
    }
    saw_compaction
}

/// The failure notice for an assistant message OpenCode settled with an
/// `error`, or `None` for a turn that finished normally.
///
/// OpenCode's `AssistantMessage.error` is a named-error envelope —
/// `{name, data: {message, …}}` — covering both provider failures
/// (`APIError`, `ProviderAuthError`, `ContextOverflowError`,
/// `MessageOutputLengthError`, `UnknownError`) and the user pressing stop
/// (`MessageAbortedError`). The parts of such a message are empty or
/// half-written, so the fact that it errored is itself the thing worth showing —
/// otherwise a rejected request is indistinguishable from a turn that simply
/// said nothing. Same shape as `parsers::pi::assistant_error_text`.
///
/// An abort is reported as an abort rather than an error: OpenCode fills its
/// `message` with boilerplate ("The operation was aborted.") that says less than
/// the name does.
///
/// OpenCode 2 flattened the envelope to `{type, message}`
/// (`Session.StructuredError`); its migration maps each 1.x name onto a type
/// (`MessageAbortedError` → `aborted`, `APIError` → `provider.error`, …), so
/// both shapes are read here.
fn assistant_error_text(message: &serde_json::Value) -> Option<String> {
    let error = message.get("error")?;
    let name = pick_str(Some(error), &["name", "type"]).unwrap_or("UnknownError");
    if name == "MessageAbortedError" || name == "aborted" {
        return Some("[opencode aborted]".to_string());
    }
    let detail =
        pick_str(error.get("data"), &["message"]).or_else(|| pick_str(Some(error), &["message"]));
    Some(match detail {
        Some(detail) => format!("[opencode {name}] {}", truncate_str(detail, 2000)),
        None => format!("[opencode {name}]"),
    })
}

/// One-line header plus body for a `subtask` part: the command the user ran,
/// the sub-agent it was routed to, and the prompt it expanded into.
///
/// `command` and `description` are both optional in the schema, so the header
/// degrades to whichever parts exist; with none of the three fields present
/// there is nothing worth showing and the part is dropped.
fn subtask_summary(value: &serde_json::Value) -> Option<String> {
    let agent = pick_str(Some(value), &["agent"]);
    let command = pick_str(Some(value), &["command"]);
    let description = pick_str(Some(value), &["description"]);
    let prompt = pick_str(Some(value), &["prompt"]);

    let mut header = String::new();
    if let Some(command) = command {
        header.push('/');
        header.push_str(command);
    }
    if let Some(agent) = agent {
        if !header.is_empty() {
            header.push_str(" → ");
        }
        header.push('@');
        header.push_str(agent);
    }
    if let Some(description) = description {
        if !header.is_empty() {
            header.push_str(": ");
        }
        header.push_str(description);
    }

    match (header.is_empty(), prompt) {
        (true, None) => None,
        (true, Some(prompt)) => Some(prompt.to_string()),
        (false, None) => Some(header),
        (false, Some(prompt)) => Some(format!("{header}\n\n{prompt}")),
    }
}

/// Rebuild the ask-question outcome envelope from an OpenCode `question` tool
/// call, so the read-only question card shows what the user actually picked.
///
/// OpenCode records the authoritative answers positionally in
/// `state.metadata.answers` — `[["No Claude subscription"], ["No"], …]`, one
/// inner array per question in `state.input.questions` order — and flattens the
/// same information into a one-line `state.output` sentence:
///   `User has answered your questions: "Q1"="A1", "Q2"="A2". You can now …`
/// `parseAskQuestionOutcome` reads neither: the sentence is not JSON, and its
/// line-based fallback wants the companion's numbered `1. [Header] Q` / `→ a, b`
/// layout. So every answered question rendered as "no selection" even though the
/// answers were sitting right there. Emitting the canonical
/// `{"answers":[{header,question,selected}],"declined":false}` envelope — the
/// same shape `render_ask_result` writes for codeg's own companion — routes it
/// through the parser both cards already share.
///
/// A dismissal surfaces as `state.error` carrying `Question.RejectedError`'s
/// message ("The user dismissed this question"), which has no `metadata.answers`
/// at all; it maps to `declined`.
///
/// Returns `None` for every tool that is not `question` (nothing else writes
/// `metadata.answers`), leaving the generic path untouched.
fn structure_question_output(
    input: Option<&serde_json::Value>,
    metadata: Option<&serde_json::Value>,
    error: Option<&str>,
) -> Option<String> {
    let questions = input
        .and_then(|i| i.get("questions"))
        .and_then(|q| q.as_array());

    let Some(answers) = metadata
        .and_then(|m| m.get("answers"))
        .and_then(|a| a.as_array())
    else {
        // Only claim the dismissal when this really is a question call: without
        // `questions` the error belongs to some other tool.
        let dismissed = questions.is_some()
            && error.is_some_and(|e| e.to_ascii_lowercase().contains("dismissed"));
        return dismissed
            .then(|| serde_json::json!({ "declined": true, "answers": [] }).to_string());
    };

    let entries: Vec<serde_json::Value> = answers
        .iter()
        .enumerate()
        .map(|(index, picked)| {
            let question = questions.and_then(|list| list.get(index));
            // OpenCode stores each answer as an array of chosen labels; a
            // single-select question still arrives as a one-element array.
            let selected: Vec<&str> = match picked {
                serde_json::Value::Array(items) => {
                    items.iter().filter_map(|v| v.as_str()).collect()
                }
                serde_json::Value::String(one) => vec![one.as_str()],
                _ => Vec::new(),
            };
            serde_json::json!({
                "header": pick_str(question, &["header"]).unwrap_or_default(),
                "question": pick_str(question, &["question"]).unwrap_or_default(),
                "selected": selected,
            })
        })
        .collect();

    Some(serde_json::json!({ "declined": false, "answers": entries }).to_string())
}

/// Rewrite an OpenCode `question` tool's input into the shape the question card
/// reads.
///
/// Only one key differs: OpenCode names the multi-select flag `multiple`, while
/// `parseAskQuestionInput` accepts `multiSelect` / `multi_select`. Without the
/// rename a multi-select question rendered as single-select. Everything else
/// (`question`, `header`, `options[].label/description`) already matches, so the
/// rest of the payload is passed through verbatim.
fn normalize_question_input(input: Option<&serde_json::Value>) -> Option<String> {
    let questions = input?.get("questions")?.as_array()?;
    let rewritten: Vec<serde_json::Value> = questions
        .iter()
        .map(|question| {
            let Some(obj) = question.as_object() else {
                return question.clone();
            };
            let Some(multiple) = obj.get("multiple").and_then(|v| v.as_bool()) else {
                return question.clone();
            };
            let mut out = obj.clone();
            out.entry("multiSelect".to_string())
                .or_insert(serde_json::Value::Bool(multiple));
            serde_json::Value::Object(out)
        })
        .collect();
    Some(serde_json::json!({ "questions": rewritten }).to_string())
}

fn is_error_status(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "error" | "failed" | "failure" | "cancelled" | "canceled"
    )
}

fn extract_opencode_usage(value: &serde_json::Value) -> Option<TurnUsage> {
    value
        .get("tokens")
        .and_then(extract_opencode_usage_from_tokens)
}

/// One OpenCode `tokens` record as codeg's four counters.
///
/// OpenCode splits the reply into `output` — the visible text only — and
/// `reasoning` (`core/src/session/usage.ts`: `output:
/// safe(usage?.visibleOutputTokens), reasoning: safe(usage?.reasoningTokens)`;
/// 1.x recorded the same split), while the provider bills both as output
/// (`calculateCost` prices `usage.output + usage.reasoning` at the output
/// rate). Leaving `reasoning` out under-counted every reasoning model's
/// replies: a call the provider reported as 30 completion tokens, 7 of them
/// reasoning, is stored as `{"output": 23, "reasoning": 7}`.
fn extract_opencode_usage_from_tokens(tokens: &serde_json::Value) -> Option<TurnUsage> {
    let input = tokens.get("input").and_then(|v| v.as_u64()).unwrap_or(0);
    let output = tokens
        .get("output")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        .saturating_add(
            tokens
                .get("reasoning")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
        );
    let cache = tokens.get("cache");
    let cache_write = cache
        .and_then(|c| c.get("write"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cache_read = cache
        .and_then(|c| c.get("read"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    if input == 0 && output == 0 && cache_write == 0 && cache_read == 0 {
        return None;
    }

    Some(TurnUsage {
        input_tokens: input,
        output_tokens: output,
        cache_creation_input_tokens: cache_write,
        cache_read_input_tokens: cache_read,
    })
}

/// A session's own `time_created` (ms), from the store it was read from.
async fn session_created_ms(
    conn: &DatabaseConnection,
    store: SessionStore,
    session_id: &str,
) -> Option<i64> {
    let table = match store {
        SessionStore::Legacy => "session",
        SessionStore::V2 => "session_v2",
    };
    conn.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        format!("SELECT time_created FROM {table} WHERE id = ? LIMIT 1"),
        [session_id.into()],
    ))
    .await
    .ok()
    .flatten()
    .and_then(|row| row.try_get::<i64>("", "time_created").ok())
}

/// Clear the usage of every assistant turn older than its own session: a
/// fork's copy of the history it forked from.
///
/// OpenCode forks a session (`Session.fork`) into a NEW one with no parent
/// link, cloning every message — `tokens` and `time.created` included — so a
/// fork listed as a conversation of its own billed its source's spend a second
/// time. A session cannot have produced a reply before it existed: across a
/// real 249-session library, the only sessions holding messages older than
/// themselves were its two forks, 30 and 52 s older, and the 1.x → 2 migration
/// keeps every session's creation time. The copies still render; only their
/// spend goes, counted where it was made.
fn disown_copied_history(turns: &mut [MessageTurn], created: DateTime<Utc>) {
    for turn in turns {
        if matches!(turn.role, TurnRole::Assistant) && turn.timestamp < created {
            turn.usage = None;
        }
    }
}

/// A stored message's spend: when it was created (`data.time.created`, else
/// the row's), and its usage, if it carries any.
fn stored_message_spend(row: &QueryResult) -> Option<(String, DateTime<Utc>, Option<TurnUsage>)> {
    let id: String = row.try_get("", "id").ok()?;
    let row_time: i64 = row.try_get("", "time_created").ok()?;
    let data: String = row.try_get("", "data").ok()?;
    let value: serde_json::Value = serde_json::from_str(&data).ok()?;
    let at = value
        .get("time")
        .and_then(|t| t.get("created"))
        .and_then(|c| c.as_i64())
        .unwrap_or(row_time);
    Some((id, millis_to_datetime(at), extract_opencode_usage(&value)))
}

/// One session's billed rows in one store: `(id, when, usage)`. 1.x: its
/// assistant messages. OpenCode 2: its rows of the given types. A failed
/// query (no such table) yields nothing.
async fn stored_rows(
    conn: &DatabaseConnection,
    store: SessionStore,
    session_id: &str,
    v2_types: &str,
) -> Vec<(String, DateTime<Utc>, Option<TurnUsage>)> {
    let sql = match store {
        SessionStore::Legacy => "SELECT id, time_created, data FROM message \
             WHERE session_id = ? AND json_extract(data, '$.role') = 'assistant'"
            .to_string(),
        SessionStore::V2 => format!(
            "SELECT id, time_created, data FROM session_message \
             WHERE session_id = ? AND type IN ({v2_types})"
        ),
    };
    let Ok(rows) = conn
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            sql,
            [session_id.into()],
        ))
        .await
    else {
        return Vec::new();
    };
    rows.iter().filter_map(stored_message_spend).collect()
}

/// Everything one session spent across BOTH stores, each message once.
///
/// OpenCode 2's migration copies 1.x messages under the SAME ids (every one
/// of a real library's 237 has its twin), but folds a 1.x summary reply into a
/// `compaction` row WITHOUT its tokens; and either copy can grow afterwards —
/// OpenCode 2 continuing the session, or 1.x writing after the migration. So
/// both copies are read and merged by id: a message carrying usage in either
/// counts once (the larger reading, should they ever differ), and one only
/// one copy holds counts from that copy.
async fn session_spend_across_stores(
    conn: &DatabaseConnection,
    session_id: &str,
) -> Vec<(DateTime<Utc>, TurnUsage)> {
    let mut by_id: HashMap<String, (DateTime<Utc>, TurnUsage)> = HashMap::new();
    let rows = stored_rows(conn, SessionStore::Legacy, session_id, "")
        .await
        .into_iter()
        .chain(
            stored_rows(
                conn,
                SessionStore::V2,
                session_id,
                "'assistant', 'compaction'",
            )
            .await,
        );
    for (id, at, usage) in rows {
        let Some(usage) = usage else { continue };
        match by_id.get(&id) {
            Some((_, kept)) if usage_total(kept) >= usage_total(&usage) => {}
            _ => {
                by_id.insert(id, (at, usage));
            }
        }
    }
    let mut spend: Vec<_> = by_id.into_values().collect();
    spend.sort_by_key(|(at, _)| *at);
    spend
}

fn usage_total(usage: &TurnUsage) -> u64 {
    usage
        .input_tokens
        .saturating_add(usage.output_tokens)
        .saturating_add(usage.cache_creation_input_tokens)
        .saturating_add(usage.cache_read_input_tokens)
}

/// Every session descending from `session_id` by `parent_id`, in either store
/// (a child may have a copy in one, the other, or both).
async fn descendant_session_ids(conn: &DatabaseConnection, session_id: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for table in ["session", "session_v2"] {
        let Ok(rows) = conn
            .query_all_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                format!(
                    "WITH RECURSIVE descendants(id) AS ( \
                         SELECT id FROM {table} WHERE parent_id = ? \
                         UNION \
                         SELECT s.id FROM {table} s JOIN descendants d ON s.parent_id = d.id \
                     ) SELECT id FROM descendants"
                ),
                [session_id.into()],
            ))
            .await
        else {
            continue;
        };
        for row in rows {
            if let Ok(id) = row.try_get::<String>("", "id") {
                if !found.contains(&id) {
                    found.push(id);
                }
            }
        }
    }
    found.sort();
    found
}

fn millis_to_datetime(ms: i64) -> DateTime<Utc> {
    let secs = ms / 1000;
    let nsecs = ((ms.rem_euclid(1000)) * 1_000_000) as u32;
    Utc.timestamp_opt(secs, nsecs)
        .single()
        .unwrap_or_else(Utc::now)
}

/// Group flat messages into conversation turns (same strategy as Codex).
fn group_into_turns(messages: Vec<UnifiedMessage>) -> Vec<MessageTurn> {
    let mut turns = Vec::new();
    let mut i = 0;

    while i < messages.len() {
        let msg = &messages[i];

        if matches!(msg.role, MessageRole::User) {
            turns.push(MessageTurn {
                send_id: None,
                extension_appended: Vec::new(),
                id: format!("turn-{}", turns.len()),
                role: TurnRole::User,
                blocks: msg.content.clone(),
                timestamp: msg.timestamp,
                usage: None,
                duration_ms: None,
                model: None,
                completed_at: msg.completed_at,
            agent_message_id: None,
            });
            i += 1;
        } else if matches!(msg.role, MessageRole::System) {
            turns.push(MessageTurn {
                send_id: None,
                extension_appended: Vec::new(),
                id: format!("turn-{}", turns.len()),
                role: TurnRole::System,
                blocks: msg.content.clone(),
                timestamp: msg.timestamp,
                usage: None,
                duration_ms: None,
                model: None,
                completed_at: msg.completed_at,
            agent_message_id: None,
            });
            i += 1;
        } else {
            let mut blocks: Vec<ContentBlock> = msg.content.clone();
            let mut usage = msg.usage.clone();
            let mut duration_ms = msg.duration_ms;
            let mut turn_model = msg.model.clone();
            let timestamp = msg.timestamp;
            let mut completed_at = msg.completed_at;
            i += 1;

            // Only absorb immediately following Tool messages
            // (stop at the next assistant message to keep turns small for virtualization)
            while i < messages.len() && matches!(messages[i].role, MessageRole::Tool) {
                blocks.extend(messages[i].content.clone());
                if usage.is_none() {
                    usage = messages[i].usage.clone();
                }
                if duration_ms.is_none() {
                    duration_ms = messages[i].duration_ms;
                }
                if turn_model.is_none() {
                    turn_model = messages[i].model.clone();
                }
                if messages[i].completed_at.is_some() {
                    completed_at = messages[i].completed_at;
                }
                i += 1;
            }

            turns.push(MessageTurn {
                send_id: None,
                extension_appended: Vec::new(),
                id: format!("turn-{}", turns.len()),
                role: TurnRole::Assistant,
                blocks,
                timestamp,
                usage,
                duration_ms,
                model: turn_model,
                completed_at,
            agent_message_id: None,
            });
        }
    }

    turns
}

/// Extract the content inside `<task_result>…</task_result>` tags from OpenCode
/// task output, stripping the `task_id:` preamble and the wrapper tags.
/// Returns the original string unchanged if no tags are found.
fn extract_task_result_content(raw: &str) -> String {
    if let Some(start) = raw.find("<task_result>") {
        let content_start = start + "<task_result>".len();
        let content_end = raw[content_start..]
            .find("</task_result>")
            .map(|i| content_start + i)
            .unwrap_or(raw.len());
        let extracted = raw[content_start..content_end].trim();
        if !extracted.is_empty() {
            return extracted.to_string();
        }
    }
    raw.to_string()
}

/// Batch-load tool calls from multiple sub-agent sessions in a single query.
///
/// Returns a map from session_id to its list of `AgentToolCall` records.
/// This avoids N+1 queries when a conversation has many agent tasks.
async fn batch_load_subagent_tool_calls(
    conn: &DatabaseConnection,
    session_ids: &[String],
) -> HashMap<String, Vec<AgentToolCall>> {
    if session_ids.is_empty() {
        return HashMap::new();
    }

    // Build parameterized IN clause
    let placeholders: Vec<&str> = session_ids.iter().map(|_| "?").collect();
    let sql = format!(
        r#"
        SELECT m.session_id, p.data
        FROM part p
        INNER JOIN message m ON m.id = p.message_id
        WHERE m.session_id IN ({})
          AND json_extract(p.data, '$.type') = 'tool'
        ORDER BY m.session_id, p.time_created ASC, p.id ASC
        "#,
        placeholders.join(", ")
    );
    let values: Vec<sea_orm::Value> = session_ids.iter().map(|s| s.as_str().into()).collect();

    let rows = match conn
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            &sql,
            values,
        ))
        .await
    {
        Ok(r) => r,
        Err(_) => return HashMap::new(),
    };

    let mut result: HashMap<String, Vec<AgentToolCall>> = HashMap::new();
    for row in rows {
        let sid: String = match row.try_get("", "session_id") {
            Ok(s) => s,
            Err(_) => continue,
        };
        let data_raw: String = match row.try_get("", "data") {
            Ok(d) => d,
            Err(_) => continue,
        };
        let value: serde_json::Value = match serde_json::from_str(&data_raw) {
            Ok(v) => v,
            Err(_) => continue,
        };

        let tool_name = value
            .get("tool")
            .and_then(|t| t.as_str())
            .unwrap_or("unknown")
            .to_string();

        // Skip nested task calls to avoid recursion
        let is_nested_task = tool_name == "task"
            && value
                .get("state")
                .and_then(|s| s.get("input"))
                .and_then(|i| i.get("subagent_type"))
                .is_some();
        if is_nested_task {
            continue;
        }

        // Same rewrite as top-level tool blocks (`normalize_tool_call`):
        // without it the Agent card's nested rows kept camelCase inputs, the
        // read XML envelope, the skill wrapper, and — worst — dropped
        // `state.error`, so a failed child tool showed no output at all.
        let state = value.get("state");
        let normalized = normalize_tool_call(&tool_name, state);
        let status = state
            .and_then(|s| s.get("status"))
            .and_then(|s| s.as_str())
            .unwrap_or("");

        result.entry(sid).or_default().push(AgentToolCall {
            tool_name: normalized.tool_name,
            input_preview: normalized.input_preview.map(|s| truncate_str(&s, 500)),
            output_preview: normalized.output_preview.map(|s| truncate_str(&s, 500)),
            is_error: is_error_status(status) || normalized.is_error,
        });
    }

    result
}

/// The items of a 2.x assistant message (`data.content`) — `text`,
/// `reasoning` and `tool` — in order.
fn v2_content(message: &serde_json::Value) -> impl Iterator<Item = &serde_json::Value> {
    message
        .get("content")
        .and_then(|c| c.as_array())
        .into_iter()
        .flatten()
}

/// A sub-agent launch in a 2.x assistant message.
///
/// It goes by two names. History the 1.x migration carried over keeps the 1.x
/// call verbatim: `task`, taking `subagent_type` and reporting the child in
/// `metadata.sessionId`. OpenCode 2 renamed the tool `subagent`, which takes
/// `agent` and reports `metadata.sessionID`.
struct V2AgentCall<'a> {
    agent_type: &'a str,
    /// The child session the sub-agent runs in, once it has been created.
    session_id: Option<&'a str>,
}

fn v2_agent_call(part: &serde_json::Value) -> Option<V2AgentCall<'_>> {
    if part.get("type").and_then(|t| t.as_str()) != Some("tool") {
        return None;
    }
    let state = part.get("state");
    let input = state.and_then(|s| s.get("input"));
    let agent_type = match part.get("name").and_then(|n| n.as_str())? {
        "task" => pick_str(input, &["subagent_type"]),
        "subagent" => pick_str(input, &["agent"]),
        _ => None,
    }?;
    Some(V2AgentCall {
        agent_type,
        session_id: pick_str(
            state.and_then(|s| s.get("metadata")),
            &["sessionId", "sessionID"],
        ),
    })
}

/// A 2.x user message: the prompt, then its attachments. An attachment
/// carries its content inline (`files[].data`), so an image renders as one;
/// any other file is named, unless the prompt already mentions it — its
/// `mention` is a span of the prompt text.
///
/// With `experimental.media_blob` on (2.2.0, off by default), OpenCode stores
/// an attachment's bytes once in its `blob` table and leaves the message a
/// reference, `"uri": "media:<sha256>"` with no `data`
/// (`core/src/session/stored.ts`, `FileRef`). `media` holds what that table
/// still has ([`load_media_blobs`]). A reference whose blob is gone reads as
/// the placeholder OpenCode itself substitutes (`core/src/session/blob.ts`,
/// `unavailable`), not as a file that seems to be there.
fn v2_user_blocks(message: &serde_json::Value, media: &MediaBlobs) -> Vec<ContentBlock> {
    let mut blocks = Vec::new();
    if let Some(text) = pick_str(Some(message), &["text"]) {
        blocks.push(ContentBlock::Text {
            text: text.to_string(),
        });
    }
    let files = message.get("files").and_then(|f| f.as_array());
    for file in files.into_iter().flatten() {
        if let Some(hash) = media_ref_hash(file) {
            match media.get(hash) {
                Some(MediaBlob {
                    mime,
                    image: Some(data),
                }) => {
                    blocks.push(ContentBlock::Image {
                        data: data.clone(),
                        mime_type: mime.clone(),
                        uri: pick_str(Some(file), &["name"]).map(str::to_string),
                    });
                    continue;
                }
                // Not an image: named below, like an inline attachment.
                Some(_) => {}
                None => {
                    let mime =
                        pick_str(Some(file), &["mime"]).unwrap_or("application/octet-stream");
                    let text = match pick_str(Some(file), &["name"]) {
                        Some(name) => format!("[media unavailable: {name} ({mime})]"),
                        None => format!("[media unavailable: {mime}]"),
                    };
                    blocks.push(ContentBlock::Text { text });
                    continue;
                }
            }
        } else if let Some(image) = extract_opencode_file_image(file) {
            blocks.push(image);
            continue;
        }
        if file.get("mention").is_none() {
            if let Some(name) =
                pick_str(Some(file), &["name"]).or_else(|| pick_str(file.get("source"), &["uri"]))
            {
                blocks.push(ContentBlock::Text {
                    text: format!("@{name}"),
                });
            }
        }
    }
    blocks
}

/// The `blob` hash a 2.x attachment refers to (`media:<sha256>`), when it
/// keeps its bytes there instead of inline.
fn media_ref_hash(file: &serde_json::Value) -> Option<&str> {
    file.get("uri")?
        .as_str()?
        .strip_prefix("media:")
        .filter(|hash| !hash.is_empty())
}

/// Every `blob` hash a 2.x user message's attachments refer to.
fn v2_user_media_refs(message: &serde_json::Value) -> impl Iterator<Item = &str> {
    message
        .get("files")
        .and_then(|f| f.as_array())
        .into_iter()
        .flatten()
        .filter_map(media_ref_hash)
}

/// A row of 2.x's `blob` table: its type, and its bytes as base64 when it is
/// an image — the one kind a prompt renders. Absent from [`MediaBlobs`] when
/// the row is gone.
struct MediaBlob {
    mime: String,
    image: Option<String>,
}

type MediaBlobs = HashMap<String, MediaBlob>;

/// The `blob` rows behind `hashes`, read in batches as OpenCode reads them
/// (`core/src/session/blob.ts`, `load`). A database from before 2.2.0 has no
/// `blob` table — and no references to one — so a failed read leaves every
/// reference unavailable rather than failing the session.
async fn load_media_blobs(conn: &DatabaseConnection, hashes: &[String]) -> MediaBlobs {
    use base64::{engine::general_purpose::STANDARD, Engine as _};

    let mut unique: Vec<&str> = Vec::new();
    for hash in hashes {
        if !unique.contains(&hash.as_str()) {
            unique.push(hash);
        }
    }
    let mut blobs = MediaBlobs::new();
    for batch in unique.chunks(500) {
        let placeholders = vec!["?"; batch.len()].join(", ");
        let sql = format!(
            "SELECT hash, mime, CASE WHEN mime LIKE 'image/%' THEN data END AS data \
             FROM blob WHERE hash IN ({placeholders})"
        );
        let values: Vec<sea_orm::Value> = batch.iter().map(|hash| (*hash).into()).collect();
        let Ok(rows) = conn
            .query_all_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                &sql,
                values,
            ))
            .await
        else {
            return MediaBlobs::new();
        };
        for row in rows {
            let (Ok(hash), Ok(mime)) = (
                row.try_get::<String>("", "hash"),
                row.try_get::<String>("", "mime"),
            ) else {
                continue;
            };
            let image = row
                .try_get::<Option<Vec<u8>>>("", "data")
                .ok()
                .flatten()
                .map(|bytes| STANDARD.encode(bytes));
            blobs.insert(hash, MediaBlob { mime, image });
        }
    }
    blobs
}

/// The `session_part` rows of `message_ids`, as each message's content parts in
/// `ordinal` order.
///
/// OpenCode 2.2.5 added the table and reads an assistant message's content
/// from it whenever the message has rows there (`core/src/session/history.ts`,
/// `withParts`; see [`splice_v2_parts`] for how the rows and the inline
/// `content` combine). 2.2.5 itself writes rows only for a message that
/// already has some. 2.2.6 writes every new assistant part as a row when
/// `experimental.part_rows` is on (off by default), moving a message's inline
/// parts there on its first part write and leaving `content: []` in its
/// `session_message` row. Its rows carry each part whole, `type` included, and the row's
/// `type` column says the same, so the column only fills a part that lacks one.
/// A database from before 2.2.5 has no such table, so a failed read leaves
/// every message as it is stored inline.
async fn load_v2_session_parts(
    conn: &DatabaseConnection,
    message_ids: &[&str],
) -> HashMap<String, Vec<serde_json::Value>> {
    let mut parts: HashMap<String, Vec<serde_json::Value>> = HashMap::new();
    for batch in message_ids.chunks(500) {
        let placeholders = vec!["?"; batch.len()].join(", ");
        let sql = format!(
            "SELECT message_id, type, data FROM session_part \
             WHERE message_id IN ({placeholders}) ORDER BY message_id, ordinal"
        );
        let values: Vec<sea_orm::Value> = batch.iter().map(|id| (*id).into()).collect();
        let Ok(rows) = conn
            .query_all_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                &sql,
                values,
            ))
            .await
        else {
            return HashMap::new();
        };
        for row in rows {
            let (Ok(message_id), Ok(data)) = (
                row.try_get::<String>("", "message_id"),
                row.try_get::<String>("", "data"),
            ) else {
                continue;
            };
            let Ok(mut part) = serde_json::from_str::<serde_json::Value>(&data) else {
                continue;
            };
            if let (Some(fields), Ok(kind)) =
                (part.as_object_mut(), row.try_get::<String>("", "type"))
            {
                fields
                    .entry("type")
                    .or_insert(serde_json::Value::String(kind));
            }
            parts.entry(message_id).or_default().push(part);
        }
    }
    parts
}

/// Give `message` the content parts its `session_part` rows hold, the way
/// OpenCode 2.2.6 reads it (`withParts`): only a message that has rows there,
/// whose content becomes those parts followed by any inline `content` array it
/// still carries. 2.2.5 replaced the inline array with the parts, and only when
/// the message had one. The two readings differ only for a message with both,
/// which an older build leaves when it writes inline content into a message
/// that already has rows; 2.2.6 keeps both for that case, rows first.
fn splice_v2_parts(message: &mut serde_json::Value, parts: Option<Vec<serde_json::Value>>) {
    let Some(mut parts) = parts else {
        return;
    };
    if let Some(fields) = message.as_object_mut() {
        if let Some(serde_json::Value::Array(inline)) = fields.remove("content") {
            parts.extend(inline);
        }
        fields.insert("content".to_string(), serde_json::Value::Array(parts));
    }
}

/// The child session a `synthetic` row reports the end of, when it is the
/// notice a background sub-agent's result arrives in: OpenCode delivers that
/// result to the parent session as a synthetic message tagged
/// `metadata: { source: "subagent", childID, agent, state }`, its text the
/// child's answer wrapped in `<subagent sessionID=… state=…>`, since 2.4.0 in
/// `<background-result kind="subagent" sessionID=… state=…>`
/// (`core/src/session/subagent-completion.ts`, `deliver`).
fn background_subagent_child(message: &serde_json::Value) -> Option<&str> {
    let metadata = message.get("metadata");
    if pick_str(metadata, &["source"]) != Some("subagent") {
        return None;
    }
    pick_str(metadata, &["childID"])
}

/// The background job a tool call handed its work to, keyed the way
/// [`background_job_notice_key`] keys the notice of its end. A command the
/// model sent to the background, or one moved there while it ran, completes at
/// once with `metadata: { status: "running", shellID }` and only says so
/// (`core/src/tool/plugin/shell.ts`, `backgroundResult`); an image request
/// (2.2.2 on) always does, with `metadata.jobID`
/// (`core/src/tool/plugin/image-generate.ts`), and so does a video request
/// (`generate_video`, 2.4.0 on, `video-generate.ts`). The image tool was
/// `experimental_image_generate` until 2.4.0 renamed it `generate_image`;
/// sessions written before keep the old name.
fn background_job_of_call(tool_name: &str, state: Option<&serde_json::Value>) -> Option<String> {
    let metadata = state.and_then(|s| s.get("metadata"));
    match tool_name {
        "shell" | "bash" if pick_str(metadata, &["status"]) == Some("running") => {
            pick_str(metadata, &["shellID"]).map(|id| format!("shell:{id}"))
        }
        "experimental_image_generate" | "generate_image" => {
            pick_str(metadata, &["jobID"]).map(|id| format!("image:{id}"))
        }
        "generate_video" => pick_str(metadata, &["jobID"]).map(|id| format!("video:{id}")),
        _ => None,
    }
}

/// The image and video jobs a Code Mode script started, keyed as
/// [`background_job_of_call`] keys them. 2.4.2 offers `generate_image` and
/// `generate_video` only inside Code Mode (`options.codemode: true` in
/// `image-generate.ts` / `video-generate.ts`), so the model starts a job from
/// an `execute` call: its `metadata.toolCalls` names the tool and holds no
/// `jobID`, and the tool's result, now a plain string, carries the id only in
/// its text, `Image job <id> started in the background…` / `Video job <id>
/// started in the background…`. That text is the script's result only when the
/// script returns it, so on 2.4.x a script that drops it leaves its jobs
/// unlinked. Since 2.5.0 each `toolCalls` row also carries the call's own
/// `metadata` (a `generate_image` row: `jobID`, `model`, `path`), so a job is
/// linked from its row whatever the script returned, and the text still names
/// the jobs of sessions written before.
fn code_mode_background_jobs(state: Option<&serde_json::Value>) -> Vec<String> {
    let Some(calls) = state
        .and_then(|s| s.get("metadata"))
        .and_then(|m| m.get("toolCalls"))
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    let mut keyed: Vec<String> = Vec::new();
    for call in calls {
        let Some(tool) = call.get("tool").and_then(|t| t.as_str()) else {
            continue;
        };
        if let Some(key) = background_job_of_call(tool, Some(call)) {
            if !keyed.contains(&key) {
                keyed.push(key);
            }
        }
    }
    let called = |tool: &str| {
        calls
            .iter()
            .any(|call| call.get("tool").and_then(|t| t.as_str()) == Some(tool))
    };
    let Some(text) = state
        .and_then(|s| s.get("output"))
        .and_then(|v| value_to_preview(Some(v)))
        .or_else(|| tool_content_text(state))
    else {
        return keyed;
    };
    // (where its start text is, key), so the jobs keep the order they started in.
    let mut jobs: Vec<(usize, String)> = Vec::new();
    for (tool, lead, kind) in [
        ("generate_image", "Image job ", "image"),
        ("generate_video", "Video job ", "video"),
    ] {
        if !called(tool) {
            continue;
        }
        for (at, _) in text.match_indices(lead) {
            let rest = &text[at + lead.len()..];
            let Some((id, after)) = rest.split_once(' ') else {
                continue;
            };
            let key = format!("{kind}:{id}");
            if !id.is_empty()
                && after.starts_with("started in the background")
                && !jobs.iter().any(|(_, seen)| *seen == key)
            {
                jobs.push((at, key));
            }
        }
    }
    jobs.sort_by_key(|(at, _)| *at);
    for (_, key) in jobs {
        if !keyed.contains(&key) {
            keyed.push(key);
        }
    }
    keyed
}

/// Settle the background work a call started with the notices that report its
/// end: a command, image or video call's one job (see
/// [`settle_background_job`]), or the image and video jobs a Code Mode script
/// started ([`code_mode_background_jobs`]). A script's notices come before its
/// own result (which holds the "started in the background" texts the notices
/// answer), the way a tool's own call shows its notice in place of that text,
/// so a preview cut to its first characters still says how the jobs ended; a
/// failed job marks the call failed as it would the tool's own call.
fn settle_background_jobs(
    normalized: &mut NormalizedToolCall,
    tool_name: &str,
    state: Option<&serde_json::Value>,
    job_notices: &HashMap<String, serde_json::Value>,
) {
    if let Some(job) = background_job_of_call(tool_name, state) {
        if let Some(notice) = job_notices.get(&job) {
            settle_background_job(normalized, tool_name, notice);
        }
        return;
    }
    if tool_name != "execute" {
        return;
    }
    let mut endings = Vec::new();
    for notice in code_mode_background_jobs(state)
        .iter()
        .filter_map(|job| job_notices.get(job))
    {
        endings.extend(background_job_notice_text(notice));
        let state = pick_str(notice.get("metadata"), &["state"]).unwrap_or("");
        normalized.is_error |= is_error_status(state);
    }
    if endings.is_empty() {
        return;
    }
    if let Some(output) = normalized.output_preview.take().filter(|o| !o.is_empty()) {
        endings.push(output);
    }
    normalized.output_preview = Some(endings.join("\n\n"));
}

/// The background job a `synthetic` row reports the end of, when it is the
/// notice that job's result arrives in. A command's is tagged
/// `metadata: { source: "shell", shellID, jobID, state, exit? }`, its text the
/// result wrapped in `<shell id=… state=… command=…>` (`core/src/shell/result.ts`,
/// `notification`); an image job's `metadata: { source:
/// "experimental_image_generate", jobID, state, path }`, wrapped in
/// `<image id=… state=…>` (`core/src/image/notice.ts`). A command the user ran
/// themselves gets a `shell` notice without a `jobID`, and no tool call to settle.
///
/// 2.4.0 renamed the image tool, so its notices say `source: "generate_image"`,
/// added `generate_video` (`source: "generate_video"`), and wraps every such
/// notice in one tag, `<background-result kind=… …>`
/// (`core/src/session/background-result.ts`); the metadata is unchanged.
fn background_job_notice_key(message: &serde_json::Value) -> Option<String> {
    let metadata = message.get("metadata");
    let job = pick_str(metadata, &["jobID"])?;
    match pick_str(metadata, &["source"])? {
        "shell" => pick_str(metadata, &["shellID"]).map(|id| format!("shell:{id}")),
        "experimental_image_generate" | "generate_image" => Some(format!("image:{job}")),
        "generate_video" => Some(format!("video:{job}")),
        _ => None,
    }
}

/// The `/goal` plugin's id, whose storage holds each session's goal.
const OPENCODE_GOAL_PLUGIN: &str = "opencode.goal";

/// The `kv` key OpenCode 2.4.6 keeps a session's goal under: the plugin's
/// storage namespace (`plugin:` and its id as 4-digit UTF-16 hex,
/// `storage` in `core/src/plugin/host.ts`) and the goal plugin's
/// `session:<id>` (`core/src/plugin/goal.ts`).
fn v2_goal_state_key(session_id: &str) -> String {
    let plugin: String = OPENCODE_GOAL_PLUGIN
        .encode_utf16()
        .map(|unit| format!("{unit:04x}"))
        .collect();
    format!("plugin:{plugin}:session:{session_id}")
}

/// A session's goal as OpenCode stores it now (`Goal.State`: `id`,
/// `objective`, `status` `active`/`paused`/`complete`, `reason`, `rounds`,
/// ...), or `None` when it has none — never set, or cleared — or the store
/// predates the `kv` table.
async fn load_v2_goal_state(
    conn: &DatabaseConnection,
    session_id: &str,
) -> Option<serde_json::Value> {
    let row = conn
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT value FROM kv WHERE key = ?",
            [v2_goal_state_key(session_id).into()],
        ))
        .await
        .ok()??;
    let value: String = row.try_get("", "value").ok()?;
    serde_json::from_str(&value).ok()
}

/// The objective a goal's round notice quotes, unescaped the way the goal
/// plugin escaped it (`escape` in `core/src/plugin/goal.ts`).
fn v2_goal_objective(notice: &serde_json::Value) -> Option<String> {
    let text = notice.get("text")?.as_str()?;
    let start = text.find("<untrusted_objective>")? + "<untrusted_objective>".len();
    let end = start + text[start..].find("</untrusted_objective>")?;
    let objective = text[start..end]
        .trim()
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    (!objective.is_empty()).then_some(objective)
}

/// One goal card message, the shape the Codex parser gives a goal transition
/// (a `create_goal` / `update_goal` tool call and its result, see
/// [`crate::acp::codex_goal`]).
fn goal_card_message(
    id: String,
    marker: crate::acp::codex_goal::CodexGoalMarker,
    timestamp: DateTime<Utc>,
) -> UnifiedMessage {
    let tool_use_id = format!("opencode-{id}");
    UnifiedMessage {
        id,
        role: MessageRole::Assistant,
        content: vec![
            ContentBlock::ToolUse {
                tool_use_id: Some(tool_use_id.clone()),
                tool_name: marker.tool_name.to_string(),
                input_preview: Some(marker.input_json),
                status: None,
                meta: None,
            },
            ContentBlock::ToolResult {
                tool_use_id: Some(tool_use_id),
                output_preview: Some(marker.output_json),
                is_error: false,
                agent_stats: None,
                images: Vec::new(),
                exit_code: None,
            },
        ],
        timestamp,
        usage: None,
        duration_ms: None,
        model: None,
        completed_at: Some(timestamp),
        agent_message_id: None,
    }
}

/// The goal cards of an OpenCode 2.4.6+ session's history.
///
/// OpenCode records no goal transition in the conversation: its `/goal`
/// command is not stored, and the goal itself lives in the plugin's storage,
/// overwritten on each change and removed when cleared. What the conversation
/// does hold are the plugin's notices to the model, tagged
/// `metadata: {source: "goal", goalID}`: the kickoff when a goal is set (a
/// `synthetic` row, or a `user` one when the command carried attachments), a
/// continuation per round, and one when it is resumed. So a goal's card opens
/// at its first notice and closes after the last reply of its rounds, before
/// the user's next message: with the stored goal's status when the stored goal
/// is this one and no longer active, as `complete` when a later goal replaced
/// it or it was cleared. An active stored goal leaves its card open.
///
/// A goal's rounds that come back after a message of the user's (it was
/// resumed, or worked on across the user's turn) open a card of their own
/// there, since the user's message ends the reply the first card is in; the
/// first one closes as `paused` when the notice is the resume one, and is
/// otherwise left as it was, active. Pauses that no resume followed are not
/// recorded, and are not shown.
///
/// Every card carries the goal's `id`, which tells the same objective set
/// twice apart (`groupGoalRuns` in the frontend).
struct V2GoalRuns {
    /// The session's goal as stored now.
    stored: Option<serde_json::Value>,
    /// The goal whose card is open.
    open: Option<OpenGoalCard>,
    /// Whether messages arriving now are the open goal's rounds.
    in_stretch: bool,
    /// Cards opened so far, for unique message ids.
    cards: usize,
    /// Closing cards to insert once the messages are complete, by position.
    closes: Vec<(usize, UnifiedMessage)>,
}

struct OpenGoalCard {
    goal_id: String,
    objective: String,
    /// Where the card closes: after the last message of its rounds, with that
    /// message's time.
    tail: usize,
    at: DateTime<Utc>,
}

impl V2GoalRuns {
    fn new(stored: Option<serde_json::Value>) -> Self {
        Self {
            stored,
            open: None,
            in_stretch: false,
            cards: 0,
            closes: Vec::new(),
        }
    }

    fn stored_goal_id(&self) -> Option<&str> {
        self.stored.as_ref()?.get("id")?.as_str()
    }

    /// The goal a row is a notice of, if it is one.
    fn notice_goal_id(row: &serde_json::Value) -> Option<String> {
        let metadata = row.get("metadata");
        if pick_str(metadata, &["source"]) != Some("goal") {
            return None;
        }
        pick_str(metadata, &["goalID"]).map(str::to_string)
    }

    /// A goal notice at the end of `messages` (after it, for a `user` row
    /// already pushed).
    fn on_notice(
        &mut self,
        goal_id: String,
        notice: &serde_json::Value,
        timestamp: DateTime<Utc>,
        messages: &mut Vec<UnifiedMessage>,
    ) {
        let resumed_after_break = match self.open.as_mut() {
            Some(open) if open.goal_id == goal_id => {
                if self.in_stretch {
                    open.tail = messages.len();
                    open.at = timestamp;
                    return;
                }
                // The user spoke since: this card's reply is over.
                Some(v2_goal_notice_resumes(notice))
            }
            _ => None,
        };
        self.in_stretch = true;
        match resumed_after_break {
            Some(true) => self.close_open("paused"),
            Some(false) => self.open = None,
            None => self.close_open("complete"),
        }
        // The stored goal's objective is the one the user set; the notice's
        // quotes it escaped.
        let objective = self
            .stored
            .as_ref()
            .filter(|_| self.stored_goal_id() == Some(goal_id.as_str()))
            .and_then(|goal| goal.get("objective")?.as_str())
            .map(str::to_string)
            .or_else(|| v2_goal_objective(notice));
        let Some(objective) = objective else {
            return;
        };
        let Some(marker) = v2_goal_marker(&goal_id, &objective, "active") else {
            return;
        };
        self.cards += 1;
        messages.push(goal_card_message(
            format!("goal-{goal_id}-{}", self.cards),
            marker,
            timestamp,
        ));
        self.open = Some(OpenGoalCard {
            goal_id,
            objective,
            tail: messages.len(),
            at: timestamp,
        });
    }

    /// A message was added at `len - 1`; a reply in the open goal's stretch
    /// moves where its card closes.
    fn note_message(&mut self, len: usize, timestamp: DateTime<Utc>) {
        if !self.in_stretch {
            return;
        }
        if let Some(open) = self.open.as_mut() {
            open.tail = len;
            open.at = timestamp;
        }
    }

    fn end_stretch(&mut self) {
        self.in_stretch = false;
    }

    /// Close the open card as `status`.
    fn close_open(&mut self, status: &str) {
        let Some(open) = self.open.take() else {
            return;
        };
        if let Some(marker) = v2_goal_marker(&open.goal_id, &open.objective, status) {
            self.push_close(open, marker);
        }
    }

    fn push_close(&mut self, open: OpenGoalCard, marker: crate::acp::codex_goal::CodexGoalMarker) {
        self.closes.push((
            open.tail,
            goal_card_message(
                format!("goal-{}-{}-end", open.goal_id, self.cards),
                marker,
                open.at,
            ),
        ));
    }

    fn finish(mut self, messages: &mut Vec<UnifiedMessage>) {
        let last_is_stored = matches!(
            (&self.open, self.stored_goal_id()),
            (Some(open), Some(stored_id)) if open.goal_id == stored_id
        );
        if last_is_stored {
            let open = self.open.take().expect("checked above");
            let marker = self
                .stored
                .as_ref()
                .and_then(crate::acp::codex_goal::goal_marker)
                .filter(|marker| marker.tool_name == "update_goal");
            if let Some(marker) = marker {
                self.push_close(open, marker);
            }
        } else {
            self.close_open("complete");
        }
        // Later positions first, so an insert does not move the next one.
        self.closes.sort_by_key(|close| std::cmp::Reverse(close.0));
        for (position, message) in self.closes {
            messages.insert(position.min(messages.len()), message);
        }
    }
}

/// A goal card's marker, carrying the goal's `id`.
fn v2_goal_marker(
    goal_id: &str,
    objective: &str,
    status: &str,
) -> Option<crate::acp::codex_goal::CodexGoalMarker> {
    crate::acp::codex_goal::goal_marker(&serde_json::json!({
        "id": goal_id,
        "objective": objective,
        "status": status,
    }))
}

/// Whether a goal notice is the one `/goal resume` sends: the continuation
/// with "The user resumed the goal." as its feedback (`core/src/plugin/goal.ts`).
fn v2_goal_notice_resumes(notice: &serde_json::Value) -> bool {
    notice
        .get("text")
        .and_then(|text| text.as_str())
        .is_some_and(|text| text.contains("The user resumed the goal."))
}

/// The text of a background job's notice without the tag around it: through
/// 2.3.x `<shell …>` / `<image …>`, since 2.4.0 `<background-result kind="shell"
/// …>` / `kind="image"` / `kind="video"`, with the same attributes after the
/// kind. The tag is matched whole, as OpenCode writes it, since a command's
/// `command` attribute is the command as typed, `>` and newlines included; a
/// notice in any other form is kept as it is.
fn background_job_notice_text(notice: &serde_json::Value) -> Option<String> {
    let text = pick_str_verbatim(Some(notice), &["text"])?;
    let metadata = notice.get("metadata");
    let job = pick_str(metadata, &["jobID"]).unwrap_or("");
    let state = pick_str(metadata, &["state"]).unwrap_or("");
    // (2.3.x tag name, 2.4.0 kind, the attributes after the id)
    let (tag, kind, attributes) = match pick_str(metadata, &["source"]) {
        Some("shell") => {
            let command = pick_str_verbatim(Some(notice), &["description"]).unwrap_or("");
            (
                "shell",
                "shell",
                format!(" state=\"{state}\" command=\"{command}\""),
            )
        }
        Some("generate_video") => ("video", "video", format!(" state=\"{state}\"")),
        _ => ("image", "image", format!(" state=\"{state}\"")),
    };
    // A shell notice's id is its `jobID` (2.4.0 falls back to the shell id
    // when there is none, which a keyed notice always has).
    let id = if job.is_empty() {
        pick_str(metadata, &["shellID"]).unwrap_or("")
    } else {
        job
    };
    let wrapped = [
        (
            format!("<background-result kind=\"{kind}\" id=\"{id}\"{attributes}>\n"),
            "\n</background-result>".to_string(),
        ),
        (
            format!("<{tag} id=\"{job}\"{attributes}>\n"),
            format!("\n</{tag}>"),
        ),
    ];
    let body = wrapped
        .iter()
        .find_map(|(open, close)| {
            text.strip_prefix(open.as_str())
                .and_then(|rest| rest.strip_suffix(close.as_str()))
        })
        .unwrap_or(text)
        .trim();
    (!body.is_empty()).then(|| body.to_string())
}

/// Report a background job's end on the call that started it, as OpenCode told
/// the model: the notice's text in place of the "moved to the background" /
/// "started in the background" result (none for a command that printed
/// nothing and exited 0, whose notice is empty), its state, and for a command
/// its exit status. The way [`v2_agent_blocks`] settles a background
/// sub-agent's card.
fn settle_background_job(
    normalized: &mut NormalizedToolCall,
    tool_name: &str,
    notice: &serde_json::Value,
) {
    let metadata = notice.get("metadata");
    normalized.output_preview = background_job_notice_text(notice);
    normalized.is_error = is_error_status(pick_str(metadata, &["state"]).unwrap_or(""));
    if matches!(tool_name, "shell" | "bash") {
        normalized.exit_code = command_exit_code(metadata);
        normalized.meta = metadata
            .map(|metadata| crate::acp::connection::opencode_metadata_meta("shell", metadata))
            .filter(|extras| !extras.is_empty())
            .map(serde_json::Value::Object);
    }
}

/// The blocks of a 2.x assistant message: its text, its reasoning, and each
/// tool call as a call/result pair — what `load_sqlite_parts` builds from 1.x
/// parts, through the same `normalize_tool_call`. A call whose work went to the
/// background reports how it ended once `job_notices` has its notice.
fn v2_assistant_blocks(
    message: &serde_json::Value,
    subagent_tools: &HashMap<String, Vec<AgentToolCall>>,
    background_results: &HashMap<String, serde_json::Value>,
    job_notices: &HashMap<String, serde_json::Value>,
) -> Vec<ContentBlock> {
    let mut blocks = Vec::new();
    for part in v2_content(message) {
        match part.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "text" => {
                if let Some(text) = pick_str(Some(part), &["text"]) {
                    blocks.push(ContentBlock::Text {
                        text: text.to_string(),
                    });
                }
            }
            "reasoning" => {
                if let Some(text) = pick_str(Some(part), &["text"]) {
                    blocks.push(ContentBlock::Thinking {
                        text: text.to_string(),
                    });
                }
            }
            "tool" => {
                let call_id = part.get("id").and_then(|c| c.as_str()).map(str::to_string);
                if let Some(call) = v2_agent_call(part) {
                    blocks.extend(v2_agent_blocks(
                        part,
                        &call,
                        call_id,
                        subagent_tools,
                        background_results,
                    ));
                    continue;
                }
                let tool_name = part
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("unknown");
                let mut normalized = normalize_tool_call(tool_name, part.get("state"));
                settle_background_jobs(&mut normalized, tool_name, part.get("state"), job_notices);
                blocks.push(ContentBlock::ToolUse {
                    tool_use_id: call_id.clone(),
                    tool_name: normalized.tool_name,
                    input_preview: normalized.input_preview,
                    status: None,
                    meta: normalized.meta,
                });
                blocks.push(ContentBlock::ToolResult {
                    tool_use_id: call_id,
                    output_preview: normalized.output_preview,
                    is_error: normalized.is_error,
                    agent_stats: None,
                    images: Vec::new(),
                    exit_code: normalized.exit_code,
                });
            }
            _ => {}
        }
    }
    blocks
}

/// The Agent card for a 2.x sub-agent launch — the pair `load_sqlite_parts`
/// builds for a 1.x `task` call, with the child session's tool calls folded in.
///
/// A launch with `background: true` returns at once: its result says only
/// that the work went to the background and its `metadata.status` is
/// `running` (`core/src/tool/plugin/subagent.ts`, `backgroundResult`). The
/// child's answer arrives later in a notice of its own
/// (`background_results`, see [`background_subagent_child`]), and that is
/// what the card reports once there is one.
fn v2_agent_blocks(
    part: &serde_json::Value,
    call: &V2AgentCall<'_>,
    call_id: Option<String>,
    subagent_tools: &HashMap<String, Vec<AgentToolCall>>,
    background_results: &HashMap<String, serde_json::Value>,
) -> [ContentBlock; 2] {
    let state = part.get("state");
    let input = state.and_then(|s| s.get("input"));
    let metadata = state.and_then(|s| s.get("metadata"));
    let mut status = pick_str(state, &["status"]).unwrap_or("");

    let mut agent_input = serde_json::json!({
        "subagent_type": call.agent_type,
        "description": pick_str(input, &["description"]).unwrap_or(""),
        "prompt": input
            .and_then(|i| i.get("prompt"))
            .and_then(|v| v.as_str())
            .unwrap_or(""),
    });
    // A migrated call records the model the child ran on; a 2.x call carries
    // only the `model` its caller asked for, if any.
    if let Some(model) = pick_str(metadata.and_then(|m| m.get("model")), &["modelID", "id"])
        .or_else(|| pick_str(input, &["model"]))
    {
        agent_input["model"] = serde_json::Value::String(model.to_string());
    }

    // As for a 1.x `task`: a launch that failed has no result, only an error.
    let mut output_preview = tool_content_text(state)
        .map(|raw| extract_subagent_result(&raw))
        .or_else(|| tool_error_text(state));

    // `ran` is when the call started executing, after its input streamed in;
    // a migrated call only has `created` (1.x's `state.time.start`).
    let time = part.get("time");
    let start_ms = time
        .and_then(|t| t.get("ran").or_else(|| t.get("created")))
        .and_then(|v| v.as_i64());
    let mut end_ms = time
        .and_then(|t| t.get("completed"))
        .and_then(|v| v.as_i64());

    let mut is_error = is_error_status(status) || state.and_then(|s| s.get("error")).is_some();
    if status == "completed" && pick_str(metadata, &["status"]) == Some("running") {
        // Launched into the background: until its notice arrives — and for a
        // child that never reported back — the work is still out.
        status = "running";
        if let Some(result) = call
            .session_id
            .and_then(|child| background_results.get(child))
        {
            status = pick_str(result.get("metadata"), &["state"]).unwrap_or("completed");
            output_preview = pick_str(Some(result), &["text"]).map(extract_subagent_result);
            is_error = is_error_status(status);
            end_ms = result
                .get("time")
                .and_then(|t| t.get("created"))
                .and_then(|v| v.as_i64())
                .or(end_ms);
        }
    }
    let duration_ms = match (start_ms, end_ms) {
        (Some(s), Some(e)) if e > s => Some((e - s) as u64),
        _ => None,
    };

    let tool_calls = call
        .session_id
        .and_then(|sid| subagent_tools.get(sid))
        .cloned()
        .unwrap_or_default();
    let tool_count = tool_calls.len() as u32;

    [
        ContentBlock::ToolUse {
            tool_use_id: call_id.clone(),
            tool_name: "Agent".to_string(),
            input_preview: Some(agent_input.to_string()),
            status: None,
            meta: None,
        },
        ContentBlock::ToolResult {
            tool_use_id: call_id,
            output_preview,
            is_error,
            agent_stats: Some(AgentExecutionStats {
                agent_type: Some(call.agent_type.to_string()),
                status: Some(status.to_string()),
                total_duration_ms: duration_ms,
                total_tokens: None,
                total_tool_use_count: (tool_count > 0).then_some(tool_count),
                read_count: None,
                search_count: None,
                bash_count: None,
                edit_file_count: None,
                lines_added: None,
                lines_removed: None,
                other_tool_count: None,
                tool_calls,
                timeline: Vec::new(),
                recovered_result: None,
                // As for a 1.x `task`, the child's transcript is folded into
                // this block rather than opened as a session of its own.
                child_session_id: None,
            }),
            images: Vec::new(),
            exit_code: None,
        },
    ]
}

/// A 2.x `compaction` row as the provider-neutral divider pair (see
/// [`compaction_divider`]), the summary it kept attached the way every other
/// agent's reopened divider carries its own (`super::attach_compaction_summary`).
///
/// A compaction is one row that moves from `running` to `completed` or
/// `failed` (`schema/src/session-message.ts`, `Compaction`): a completed one
/// holds the `summary` OpenCode continues from — empty for a provider-side
/// compaction, which keeps a native window instead — and a failed one its
/// `error`, shown as the divider's failed state. A row still `running`
/// belongs to a compaction that has not finished, or never will: neither has
/// anything to divide yet. `reason` is `auto` when the context filled up and
/// `manual` for a `/compact` the user ran.
fn v2_compaction_blocks(id: &str, compaction: &serde_json::Value) -> Option<Vec<ContentBlock>> {
    let failed = match pick_str(Some(compaction), &["status"])? {
        "completed" => false,
        "failed" => true,
        _ => return None,
    };
    let mut marker = serde_json::Map::new();
    marker.insert("version".to_string(), serde_json::Value::from(1));
    if let Some(reason) = pick_str(Some(compaction), &["reason"]) {
        let trigger = if reason == "auto" {
            "automatic"
        } else {
            reason
        };
        marker.insert("trigger".to_string(), serde_json::Value::from(trigger));
    }
    if failed {
        let error = tool_error_text(Some(compaction)).unwrap_or_else(|| "Compaction failed".into());
        marker.insert("error".to_string(), serde_json::Value::from(error));
    }
    let mut blocks = Vec::from(compaction_divider(id.to_string(), marker, failed));
    if let Some(summary) = pick_str(Some(compaction), &["summary"]).filter(|_| !failed) {
        super::attach_compaction_summary(&mut blocks, summary.to_string());
    }
    Some(blocks)
}

/// A command the user ran in a 2.x session themselves (`!ls` in OpenCode's
/// TUI), as a terminal call and its result in the user's turn: it is their
/// act, not the agent's.
///
/// OpenCode records it as a `shell` row of its own — `shellID`, `command`,
/// `status` (`running` until it ends as `exited`, `timeout` or `killed`), and
/// once it has ended its `exit` and an `output` page (`{output, cursor, size,
/// truncated}`) — written when the command starts and completed when it ends
/// (`core/src/session/message-updater.ts`, `session.shell.started` /
/// `session.shell.ended`; `schema/src/session-message.ts`, `Shell`). The
/// model is told of it separately, through a synthetic notice this parser
/// skips like every synthetic row.
fn v2_shell_blocks(id: &str, shell: &serde_json::Value) -> Option<Vec<ContentBlock>> {
    let command = shell.get("command").and_then(|c| c.as_str())?;
    let call_id = pick_str(Some(shell), &["shellID"])
        .unwrap_or(id)
        .to_string();
    let status = pick_str(Some(shell), &["status"]).unwrap_or("");
    // The card reads a non-zero exit from `_meta`, as for the agent's own
    // shell calls; the row keeps `exit` where their metadata does.
    let meta = crate::acp::connection::opencode_metadata_meta("shell", shell);
    Some(vec![
        ContentBlock::ToolUse {
            tool_use_id: Some(call_id.clone()),
            tool_name: "bash".to_string(),
            input_preview: Some(serde_json::json!({ "command": command }).to_string()),
            status: None,
            meta: (!meta.is_empty()).then_some(serde_json::Value::Object(meta)),
        },
        ContentBlock::ToolResult {
            tool_use_id: Some(call_id),
            output_preview: shell
                .get("output")
                .and_then(|output| value_to_preview(output.get("output"))),
            // A timeout or a kill is the command failing to finish; an exit
            // status is the command's own answer, read off `exit_code`.
            is_error: matches!(status, "timeout" | "killed"),
            agent_stats: None,
            images: Vec::new(),
            exit_code: command_exit_code(Some(shell)),
        },
    ])
}

/// The sub-agent's answer out of a 2.x launch result. A migrated `task` wraps
/// it in `<task_result>` (see `extract_task_result_content`); 2.x's
/// `subagent` in `<subagent sessionID="…" state="completed">…</subagent>`,
/// and since 2.4.0 in `<background-result kind="subagent" sessionID="…"
/// state="…" description="…">…</background-result>`
/// (`core/src/session/background-result.ts`). Anything else, such as a
/// background launch's notice, is returned as-is.
pub fn extract_subagent_result(raw: &str) -> String {
    if raw.contains("<task_result>") {
        return extract_task_result_content(raw);
    }
    let trimmed = raw.trim();
    let wrapped = trimmed
        .strip_prefix("<subagent")
        .filter(|rest| rest.starts_with([' ', '>']))
        .map(|rest| (rest, "</subagent>"))
        .or_else(|| {
            trimmed
                .strip_prefix("<background-result kind=\"subagent\"")
                .filter(|rest| rest.starts_with([' ', '>']))
                .map(|rest| (rest, "</background-result>"))
        });
    if let Some((rest, close)) = wrapped {
        // OpenCode ends the opening tag with `">` and a newline, and the
        // `description` attribute is the launch's own text, which may hold a
        // `>`; only a tag without that ending falls back to its first `>`.
        let open_end = rest
            .find("\">\n")
            .map(|at| at + 1)
            .or_else(|| rest.find('>'));
        if let Some(open_end) = open_end {
            let body = &rest[open_end + 1..];
            let body = body.strip_suffix(close).unwrap_or(body).trim();
            if !body.is_empty() {
                return body.to_string();
            }
        }
    }
    raw.to_string()
}

/// The part `part` of a sub-agent's message as the call its launch shows, when
/// it is one. Nested launches are skipped, as for 1.x, to avoid recursion.
/// `notes` has the notices of the sub-agent's own background work.
pub fn v2_child_call(part: &serde_json::Value, notes: &V2RowNotes) -> Option<AgentToolCall> {
    if part.get("type").and_then(|t| t.as_str()) != Some("tool") || v2_agent_call(part).is_some() {
        return None;
    }
    let tool_name = part
        .get("name")
        .and_then(|n| n.as_str())
        .unwrap_or("unknown");
    let state = part.get("state");
    let mut normalized = normalize_tool_call(tool_name, state);
    settle_background_jobs(&mut normalized, tool_name, state, &notes.job_notices);
    let status = pick_str(state, &["status"]).unwrap_or("");
    Some(AgentToolCall {
        tool_name: normalized.tool_name,
        input_preview: normalized.input_preview.map(|s| truncate_str(&s, 500)),
        output_preview: normalized.output_preview.map(|s| truncate_str(&s, 500)),
        is_error: is_error_status(status) || normalized.is_error,
    })
}

/// [`batch_load_subagent_tool_calls`] for sub-agents that ran in OpenCode 2's
/// store, where a child's tool calls are items of its assistant messages.
async fn batch_load_v2_subagent_tool_calls(
    conn: &DatabaseConnection,
    session_ids: &[String],
) -> HashMap<String, Vec<AgentToolCall>> {
    if session_ids.is_empty() {
        return HashMap::new();
    }

    let placeholders: Vec<&str> = session_ids.iter().map(|_| "?").collect();
    let sql = format!(
        r#"
        SELECT id, session_id, type, data
        FROM session_message
        WHERE session_id IN ({})
          AND type IN ('assistant', 'synthetic')
        ORDER BY session_id, seq ASC
        "#,
        placeholders.join(", ")
    );
    let values: Vec<sea_orm::Value> = session_ids.iter().map(|s| s.as_str().into()).collect();

    let rows = match conn
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            &sql,
            values,
        ))
        .await
    {
        Ok(r) => r,
        Err(_) => return HashMap::new(),
    };

    // The children's own background work reports to them, in notices of their own.
    let mut messages = Vec::with_capacity(rows.len());
    let mut notes = V2RowNotes::default();
    for row in rows {
        let (Ok(id), Ok(sid), Ok(kind), Ok(data_raw)) = (
            row.try_get::<String>("", "id"),
            row.try_get::<String>("", "session_id"),
            row.try_get::<String>("", "type"),
            row.try_get::<String>("", "data"),
        ) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&data_raw) else {
            continue;
        };
        if kind == "synthetic" {
            notes.take_notice(&value);
            continue;
        }
        messages.push((id, sid, value));
    }
    let ids: Vec<&str> = messages.iter().map(|(id, _, _)| id.as_str()).collect();
    let mut parts = load_v2_session_parts(conn, &ids).await;

    let mut result: HashMap<String, Vec<AgentToolCall>> = HashMap::new();
    for (id, sid, mut value) in messages {
        splice_v2_parts(&mut value, parts.remove(id.as_str()));
        for call in v2_content(&value).filter_map(|part| v2_child_call(part, &notes)) {
            result.entry(sid.clone()).or_default().push(call);
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::{extract_opencode_file_image, resolve_xdg_data_home};
    use crate::item_ids::opencode::{history_id, HistoryRef};
    use crate::models::ContentBlock;
    use codeg_protocol::agent::AgentEvent;
    use sea_orm::{ConnectionTrait, DbBackend, Statement};
    use std::path::PathBuf;

    #[test]
    fn xdg_data_home_env_overrides_home_fallback() {
        let resolved = resolve_xdg_data_home(
            Some(std::ffi::OsString::from("/tmp/xdg-data")),
            Some(PathBuf::from("/Users/default")),
        );
        assert_eq!(resolved, Some(PathBuf::from("/tmp/xdg-data")));
    }

    #[test]
    fn xdg_data_home_falls_back_to_home_local_share() {
        let resolved = resolve_xdg_data_home(None, Some(PathBuf::from("/Users/default")));
        assert_eq!(resolved, Some(PathBuf::from("/Users/default/.local/share")));
    }

    #[test]
    fn parses_opencode_user_image_file_part_from_data_uri() {
        let value = serde_json::json!({
            "type": "file",
            "mime": "image/jpeg",
            "filename": "avatar.jpg",
            "url": "data:image/jpeg;base64,QUJD"
        });

        let block = extract_opencode_file_image(&value);
        assert!(matches!(
            block,
            Some(ContentBlock::Image { data, mime_type, uri })
            if data == "QUJD" && mime_type == "image/jpeg" && uri.as_deref() == Some("avatar.jpg")
        ));
    }

    // The payloads below are verbatim `part.data` rows captured from a real
    // opencode 1.18.14 run, trimmed only where a field is irrelevant here.

    fn normalized(raw_tool: &str, state: serde_json::Value) -> super::NormalizedToolCall {
        super::normalize_tool_call(raw_tool, Some(&state))
    }

    fn input_of(call: &super::NormalizedToolCall) -> serde_json::Value {
        serde_json::from_str(call.input_preview.as_deref().expect("input preview"))
            .expect("input preview is JSON")
    }

    #[test]
    fn edit_input_becomes_canonical_and_carries_real_start_line() {
        let call = normalized(
            "edit",
            serde_json::json!({
                "status": "completed",
                "input": {
                    "filePath": "src/app.ts",
                    "oldString": "hello ${name}",
                    "newString": "Hello, ${name}!"
                },
                "output": "Edit applied successfully.",
                "metadata": {
                    "diff": "Index: /p/src/app.ts\n===\n--- /p/src/app.ts\n+++ /p/src/app.ts\n@@ -12,5 +12,5 @@\n-  return `hello ${name}`\n+  return `Hello, ${name}!`\n",
                    "filediff": {
                        "file": "/p/src/app.ts",
                        "patch": "…",
                        "additions": 1,
                        "deletions": 1
                    }
                }
            }),
        );

        assert_eq!(call.tool_name, "edit");
        assert!(!call.is_error);
        assert_eq!(
            input_of(&call),
            serde_json::json!({
                "file_path": "src/app.ts",
                "old_string": "hello ${name}",
                "new_string": "Hello, ${name}!",
                "_start_line": 12,
            })
        );
    }

    #[test]
    fn edit_falls_back_to_metadata_file_path_and_v2_path_key() {
        let from_v2 = normalized(
            "edit",
            serde_json::json!({
                "status": "completed",
                "input": { "path": "src/app.ts", "oldString": "a", "newString": "b", "replaceAll": true },
            }),
        );
        assert_eq!(
            input_of(&from_v2),
            serde_json::json!({
                "file_path": "src/app.ts",
                "old_string": "a",
                "new_string": "b",
                "replace_all": true,
            })
        );

        let from_metadata = normalized(
            "edit",
            serde_json::json!({
                "status": "completed",
                "input": { "oldString": "a", "newString": "b" },
                "metadata": { "filediff": { "file": "/abs/src/app.ts" } },
            }),
        );
        assert_eq!(
            input_of(&from_metadata)["file_path"],
            serde_json::json!("/abs/src/app.ts")
        );
    }

    #[test]
    fn edit_strings_stay_byte_exact_including_whitespace() {
        // Indentation-only change: trimming either side would collapse both
        // to "return value" — an identical pair, i.e. an empty diff.
        let call = normalized(
            "edit",
            serde_json::json!({
                "status": "completed",
                "input": {
                    "filePath": "src/app.ts",
                    "oldString": "  return value\n",
                    "newString": "    return value\n"
                },
            }),
        );

        let input = input_of(&call);
        assert_eq!(input["old_string"], serde_json::json!("  return value\n"));
        assert_eq!(input["new_string"], serde_json::json!("    return value\n"));
    }

    #[test]
    fn empty_old_string_is_kept_as_the_create_file_form() {
        let call = normalized(
            "edit",
            serde_json::json!({
                "status": "completed",
                "input": { "filePath": "src/new.ts", "oldString": "", "newString": "body\n" },
            }),
        );

        let input = input_of(&call);
        assert_eq!(input["old_string"], serde_json::json!(""));
        assert_eq!(input["new_string"], serde_json::json!("body\n"));
    }

    #[test]
    fn patch_text_keeps_significant_leading_context_spaces() {
        let patch = " context line\n-old\n+new\n";
        let call = normalized(
            "apply_patch",
            serde_json::json!({
                "status": "completed",
                "input": { "patchText": patch },
            }),
        );

        assert_eq!(call.input_preview.as_deref(), Some(patch));
    }

    #[test]
    fn failed_tool_call_reports_its_error_message() {
        let call = normalized(
            "edit",
            serde_json::json!({
                "status": "error",
                "input": { "filePath": "src/missing.ts", "oldString": "nope", "newString": "yep" },
                "error": "File /p/src/missing.ts not found",
                "time": { "start": 1, "end": 2 }
            }),
        );

        assert!(call.is_error);
        assert_eq!(
            call.output_preview.as_deref(),
            Some("File /p/src/missing.ts not found")
        );
    }

    #[test]
    fn invalid_tool_call_is_flagged_as_an_error() {
        let call = normalized(
            "invalid",
            serde_json::json!({
                "status": "completed",
                "input": { "tool": "edit", "error": "Missing key at [\"filePath\"]" },
                "output": "The arguments provided to the tool are invalid: …",
            }),
        );

        assert!(call.is_error);
        assert_eq!(input_of(&call)["tool"], serde_json::json!("edit"));
    }

    #[test]
    fn write_and_read_inputs_become_canonical() {
        let write = normalized(
            "write",
            serde_json::json!({
                "status": "completed",
                "input": { "filePath": "src/new.ts", "content": "export const A = 1\n" },
                "output": "Wrote file successfully.",
                "metadata": { "filepath": "/p/src/new.ts", "exists": false },
            }),
        );
        assert_eq!(
            input_of(&write),
            serde_json::json!({ "file_path": "src/new.ts", "content": "export const A = 1\n" })
        );

        let read = normalized(
            "read",
            serde_json::json!({
                "status": "completed",
                "input": { "filePath": "src/app.ts" },
                "output": "<path>/p/src/app.ts</path>\n<type>file</type>\n<content>\n1: export const A = 1\n</content>",
                "metadata": {
                    "display": {
                        "type": "file",
                        "path": "/p/src/app.ts",
                        "text": "export const A = 1",
                        "lineStart": 1,
                        "lineEnd": 1
                    }
                },
            }),
        );
        assert_eq!(
            input_of(&read),
            serde_json::json!({ "file_path": "src/app.ts" })
        );
        // The `<path>`/`<content>` envelope and the `N: ` prefixes are gone.
        assert_eq!(
            read.output_preview.as_deref(),
            Some(r#"{"start_line":1,"content":"export const A = 1"}"#)
        );
    }

    #[test]
    fn read_of_a_directory_lists_its_entries() {
        let call = normalized(
            "read",
            serde_json::json!({
                "status": "completed",
                "input": { "filePath": "src" },
                "output": "<path>/p/src</path>\n<type>directory</type>\n<entries>\napp.ts\n</entries>",
                "metadata": {
                    "display": { "type": "directory", "path": "/p/src", "entries": ["app.ts", "new.ts"] }
                },
            }),
        );

        assert_eq!(call.output_preview.as_deref(), Some("app.ts\nnew.ts"));
    }

    #[test]
    fn grep_include_is_renamed_to_glob() {
        let call = normalized(
            "grep",
            serde_json::json!({
                "status": "completed",
                "input": { "pattern": "VERSION", "path": ".", "include": "*.ts" },
            }),
        );

        assert_eq!(
            input_of(&call),
            serde_json::json!({ "pattern": "VERSION", "path": ".", "glob": "*.ts" })
        );
    }

    #[test]
    fn bash_falls_back_to_metadata_output() {
        let call = normalized(
            "bash",
            serde_json::json!({
                "status": "completed",
                "input": { "command": "echo probe", "description": "probe" },
                "metadata": { "output": "probe\n", "exit": 0 },
            }),
        );

        // Trimmed like every other preview (`value_to_preview`).
        assert_eq!(call.output_preview.as_deref(), Some("probe"));
        assert_eq!(input_of(&call)["command"], serde_json::json!("echo probe"));
    }

    #[test]
    fn skill_call_titles_itself_and_drops_the_envelope() {
        let call = normalized(
            "skill",
            serde_json::json!({
                "status": "completed",
                "input": { "name": "demo-skill" },
                "output": "<skill_content name=\"demo-skill\">\n# Skill: demo-skill\n\n# Demo Skill\n\n1. Read the target file.\n\nBase directory for this skill: /c/skills/demo-skill\nRelative paths in this skill (e.g., scripts/) are relative to this base directory.\nNote: file list is sampled.\n\n<skill_files>\n<file>/c/skills/demo-skill/run.sh</file>\n</skill_files>\n</skill_content>",
                "title": "Loaded skill: demo-skill",
                "metadata": { "name": "demo-skill", "dir": "/c/skills/demo-skill" },
            }),
        );

        assert_eq!(input_of(&call)["skill"], serde_json::json!("demo-skill"));
        assert_eq!(
            call.output_preview.as_deref(),
            Some("# Skill: demo-skill\n\n# Demo Skill\n\n1. Read the target file.")
        );
    }

    #[test]
    fn skill_output_without_the_envelope_is_left_alone() {
        assert_eq!(super::unwrap_skill_content("plain body"), "plain body");
    }

    #[test]
    fn apply_patch_input_is_the_patch_text_itself() {
        let call = normalized(
            "patch",
            serde_json::json!({
                "status": "completed",
                "input": { "patchText": "*** Begin Patch\n*** End Patch" },
            }),
        );

        assert_eq!(call.tool_name, "apply_patch");
        assert_eq!(
            call.input_preview.as_deref(),
            Some("*** Begin Patch\n*** End Patch")
        );
    }

    #[test]
    fn canonical_tool_inputs_pass_through_untouched() {
        let call = normalized(
            "todowrite",
            serde_json::json!({
                "status": "completed",
                "input": { "todos": [{ "content": "Probe", "status": "completed" }] },
            }),
        );

        assert_eq!(call.tool_name, "todowrite");
        assert_eq!(
            input_of(&call),
            serde_json::json!({ "todos": [{ "content": "Probe", "status": "completed" }] })
        );
    }

    #[test]
    fn ignores_non_image_file_part_for_image_parsing() {
        let value = serde_json::json!({
            "type": "file",
            "mime": "text/plain",
            "filename": "notes.txt",
            "url": "file:///tmp/notes.txt"
        });

        assert!(extract_opencode_file_image(&value).is_none());
    }

    /// Verbatim `state` of a `question` tool part captured from a real
    /// `~/.local/share/opencode/opencode.db`, trimmed to two questions.
    fn question_state() -> serde_json::Value {
        serde_json::json!({
            "status": "completed",
            "input": {
                "questions": [
                    {
                        "question": "Do you have a Claude Pro/Max subscription?",
                        "header": "Claude Subscription",
                        "options": [
                            { "label": "Yes, I'm on max20", "description": "20x mode" },
                            { "label": "No Claude subscription", "description": "None" }
                        ]
                    },
                    {
                        "question": "Pick the integrations",
                        "header": "Integrations",
                        "multiple": true,
                        "options": [
                            { "label": "Gemini", "description": "" },
                            { "label": "Copilot", "description": "" }
                        ]
                    }
                ]
            },
            "output": "User has answered your questions: \"Do you have a Claude Pro/Max subscription?\"=\"No Claude subscription\", \"Pick the integrations\"=\"Gemini, Copilot\". You can now continue with the user's answers in mind.",
            "title": "Asked 2 questions",
            "metadata": {
                "answers": [["No Claude subscription"], ["Gemini", "Copilot"]],
                "truncated": false
            }
        })
    }

    #[test]
    fn question_output_becomes_the_structured_answer_envelope() {
        // `metadata.answers` is positional against `input.questions`; the
        // one-line `output` sentence the tool also writes is what
        // `parseAskQuestionOutcome` could not read, so every answered question
        // rendered as "no selection".
        let call = normalized("question", question_state());
        assert_eq!(call.tool_name, "question");
        let outcome: serde_json::Value =
            serde_json::from_str(call.output_preview.as_deref().expect("output")).expect("json");
        assert_eq!(
            outcome,
            serde_json::json!({
                "declined": false,
                "answers": [
                    {
                        "header": "Claude Subscription",
                        "question": "Do you have a Claude Pro/Max subscription?",
                        "selected": ["No Claude subscription"],
                    },
                    {
                        "header": "Integrations",
                        "question": "Pick the integrations",
                        "selected": ["Gemini", "Copilot"],
                    },
                ],
            })
        );
    }

    #[test]
    fn question_input_gains_the_multi_select_key_the_card_reads() {
        // OpenCode spells the flag `multiple`; `parseAskQuestionInput` only
        // accepts `multiSelect` / `multi_select`, so a multi-select question
        // rendered as single-select.
        let call = normalized("question", question_state());
        let input = input_of(&call);
        assert_eq!(input["questions"][1]["multiSelect"], serde_json::json!(true));
        // Untouched where the source said nothing, and the rest is verbatim.
        assert!(input["questions"][0].get("multiSelect").is_none());
        assert_eq!(
            input["questions"][0]["options"][0]["label"],
            serde_json::json!("Yes, I'm on max20")
        );
    }

    #[test]
    fn a_dismissed_question_reports_declined() {
        let call = normalized(
            "question",
            serde_json::json!({
                "status": "error",
                "input": { "questions": [{ "question": "Continue?", "header": "Gate" }] },
                "error": "The user dismissed this question",
            }),
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(call.output_preview.as_deref().unwrap())
                .unwrap(),
            serde_json::json!({ "declined": true, "answers": [] })
        );
    }

    #[test]
    fn a_dismissal_from_another_tool_is_not_claimed_as_a_question() {
        // No `questions` in the input → not a question call, so the error text
        // stays the plain failure output the generic card renders.
        assert!(super::structure_question_output(
            Some(&serde_json::json!({ "command": "rm -rf /" })),
            None,
            Some("The user dismissed this question"),
        )
        .is_none());
    }

    /// OpenCode 2's `read` result as `read.ts` renders it: numbered lines under
    /// a header, the same payload as 1.x's `metadata.display` once structured.
    #[test]
    fn a_2x_read_result_is_structured_from_its_text() {
        let file = "Read file /p/a.rs, lines 3-5\n3: fn main() {\n4:     let x: u8 = 1;\n5: }";
        let structured: serde_json::Value =
            serde_json::from_str(&super::structure_read_output_text(file).expect("file")).unwrap();
        assert_eq!(structured["start_line"], 3);
        assert_eq!(structured["content"], "fn main() {\n    let x: u8 = 1;\n}");

        // A blank selected line and the truncation notice.
        let page = "Read file /p/b.txt, lines 1-2\n1: \n2: tail\n[Output truncated. Continue reading with offset: 3]";
        let structured: serde_json::Value =
            serde_json::from_str(&super::structure_read_output_text(page).expect("page")).unwrap();
        assert_eq!(structured["content"], "\ntail");

        // A trimmed result ends an empty last line at its number.
        let trimmed = "Read file /p/c.txt, lines 1-2\n1: a\n2:";
        let structured: serde_json::Value =
            serde_json::from_str(&super::structure_read_output_text(trimmed).expect("trimmed")).unwrap();
        assert_eq!(structured["content"], "a\n");

        let empty: serde_json::Value = serde_json::from_str(
            &super::structure_read_output_text("Read file /p/e.txt, 0 lines").expect("empty"),
        )
        .unwrap();
        assert_eq!(empty, serde_json::json!({"start_line": 1, "content": ""}));

        let dir = "Read directory /p, entries 1-2\nsrc/\nCargo.toml";
        assert_eq!(
            super::structure_read_output_text(dir).as_deref(),
            Some("src/\nCargo.toml")
        );

        // Anything else keeps its text: an image read, an error, a numbering
        // that does not match the header.
        // 2.2.7 answers an offset past the end with the file's tail and says so
        // in the header (`core/src/tool/plugin/read.ts`, `toModelContent`).
        let past_end = "Read file /p/a.txt, lines 2-3 (offset 50 is past the end; the file has 3 lines)\n2: b\n3: c";
        let structured: serde_json::Value =
            serde_json::from_str(&super::structure_read_output_text(past_end).expect("past end"))
                .unwrap();
        assert_eq!(structured["start_line"], 2);
        assert_eq!(structured["content"], "b\nc");
        assert!(super::structure_read_output_text("Image read successfully").is_none());
        assert!(super::structure_read_output_text("File not found: /p/x").is_none());
        assert!(super::structure_read_output_text("Read file /p/a, lines 1-2\n1: a\n3: b").is_none());
        assert!(super::structure_read_output_text("Read file /p/a, lines 1-3\n1: a\n2: b").is_none());
    }

    #[test]
    fn read_output_is_rebuilt_from_the_display_metadata() {
        // Same `metadata` OpenCode ships under `rawOutput` on the live wire, so
        // this is the shared half of the live/history parity fix.
        let structured = super::structure_read_output(Some(&serde_json::json!({
            "display": {
                "type": "file",
                "path": "/w/notes.txt",
                "text": "hello world\nsecond line",
                "lineStart": 40,
                "lineEnd": 41
            }
        })))
        .expect("structured read output");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&structured).unwrap(),
            serde_json::json!({ "start_line": 40, "content": "hello world\nsecond line" })
        );

        // Only the `read` tool writes `metadata.display`, which is what makes
        // the live path safe to key on the shape alone.
        assert!(super::structure_read_output(Some(&serde_json::json!({ "exit": 0 }))).is_none());
        assert!(super::structure_read_output(None).is_none());
    }

    #[test]
    fn assistant_errors_and_aborts_get_a_visible_marker() {
        // 83 of 2 849 messages in a real 430-session library carry one, and the
        // parts of such a message are empty — so without a marker the bubble is
        // blank.
        assert_eq!(
            super::assistant_error_text(&serde_json::json!({
                "role": "assistant",
                "error": { "name": "APIError", "data": { "message": "Invalid Authentication" } }
            }))
            .as_deref(),
            Some("[opencode APIError] Invalid Authentication")
        );
        // An abort's own message is boilerplate ("The operation was aborted.")
        // that says less than the name does.
        assert_eq!(
            super::assistant_error_text(&serde_json::json!({
                "error": {
                    "name": "MessageAbortedError",
                    "data": { "message": "The operation was aborted." }
                }
            }))
            .as_deref(),
            Some("[opencode aborted]")
        );
        assert_eq!(
            super::assistant_error_text(&serde_json::json!({
                "error": { "name": "UnknownError", "data": {} }
            }))
            .as_deref(),
            Some("[opencode UnknownError]")
        );
        assert!(super::assistant_error_text(&serde_json::json!({ "role": "assistant" })).is_none());

        // 2.x's flat `{type, message}` — read before, it came out as a bare
        // "[opencode UnknownError]" with the provider's message dropped.
        assert_eq!(
            super::assistant_error_text(&serde_json::json!({
                "error": {
                    "type": "provider.invalid-request",
                    "message": "fake provider rejected the request",
                    "status": 400
                }
            }))
            .as_deref(),
            Some("[opencode provider.invalid-request] fake provider rejected the request")
        );
        assert_eq!(
            super::assistant_error_text(&serde_json::json!({
                "error": { "type": "aborted", "message": "The operation was aborted." }
            }))
            .as_deref(),
            Some("[opencode aborted]")
        );
    }

    #[test]
    fn only_a_bare_compaction_message_gets_refiled_as_assistant() {
        let compaction = || ContentBlock::ToolUse {
            tool_use_id: Some("prt_1".into()),
            tool_name: "context_compaction".into(),
            input_preview: None,
            status: None,
            meta: None,
        };
        let result = || ContentBlock::ToolResult {
            tool_use_id: Some("prt_1".into()),
            output_preview: None,
            is_error: false,
            agent_stats: None,
            images: Vec::new(),
            exit_code: None,
        };

        assert!(super::is_compaction_only(&[compaction(), result()]));
        // Anything the user actually said keeps the message theirs.
        assert!(!super::is_compaction_only(&[
            ContentBlock::Text { text: "carry on".into() },
            compaction(),
        ]));
        // A different tool's pair is not a compaction, and neither is nothing.
        assert!(!super::is_compaction_only(&[
            ContentBlock::ToolUse {
                tool_use_id: Some("prt_2".into()),
                tool_name: "read".into(),
                input_preview: None,
                status: None,
                meta: None,
            },
            result(),
        ]));
        assert!(!super::is_compaction_only(&[]));
        assert!(!super::is_compaction_only(&[result()]));
    }

    #[test]
    fn subtask_parts_describe_the_delegation_they_replaced() {
        // A slash command routed to a sub-agent writes a `subtask` part INSTEAD
        // of the expanded prompt text, so the user's turn was blank.
        assert_eq!(
            super::subtask_summary(&serde_json::json!({
                "type": "subtask",
                "agent": "explore",
                "command": "review",
                "description": "review changes",
                "prompt": "Review the uncommitted diff."
            }))
            .as_deref(),
            Some("/review → @explore: review changes\n\nReview the uncommitted diff.")
        );
        // `command` and `description` are both optional in the schema.
        assert_eq!(
            super::subtask_summary(&serde_json::json!({
                "agent": "explore",
                "prompt": "Look around."
            }))
            .as_deref(),
            Some("@explore\n\nLook around.")
        );
        assert!(super::subtask_summary(&serde_json::json!({ "type": "subtask" })).is_none());
    }

    /// The placeholder test has to match the whole shape, not just the prefix:
    /// "New session - " is a legal thing for a person to call a session, and
    /// renaming one to that must not send it back to the fallback.
    #[test]
    fn only_opencodes_own_generated_name_counts_as_untitled() {
        assert!(super::is_default_title("New session - 2026-09-16T03:09:14.543Z"));
        assert!(super::is_default_title(
            "Child session - 2026-09-16T03:09:14.543Z"
        ));

        for kept in [
            "New session - notes",
            "New session - 2026-09-16",
            "New session - 2026-09-16T03:09:14.543Z ",
            "New session - 2026-09-16T03:09:14.543Z extra",
            "New session - 20X6-09-16T03:09:14.543Z",
            "Fix the login flow",
            "",
        ] {
            assert!(!super::is_default_title(kept), "{kept:?} is a real title");
        }
    }

    #[test]
    fn the_fork_marker_is_peeled_off_and_nothing_else_is() {
        assert_eq!(
            super::split_fork_suffix("New session - 2026-09-16T03:09:14.543Z (fork #12)"),
            ("New session - 2026-09-16T03:09:14.543Z", " (fork #12)")
        );
        // Forking a fork nests the count rather than the marker, so only ever
        // one suffix to peel.
        assert_eq!(
            super::split_fork_suffix("Fix login (fork #2)"),
            ("Fix login", " (fork #2)")
        );
        for untouched in [
            "Fix login",
            "Fix login (fork #)",
            "Fix login (fork #2) ",
            "Fix login (fork #two)",
            "(fork #2)",
        ] {
            assert_eq!(
                super::split_fork_suffix(untouched),
                (untouched, ""),
                "{untouched:?} should be left whole"
            );
        }
    }

    /// OpenCode names a session before anyone has spoken and is supposed to
    /// replace that name on the first turn — but the call is forked and its
    /// errors swallowed, so an unreachable small model leaves every session
    /// called "New session - <timestamp>" forever. Stand in for it the same way
    /// OpenCode's own TUI does: with the opening user message.
    #[test]
    fn a_placeholder_title_gives_way_to_what_the_user_actually_said() {
        let derived = super::resolve_title(
            Some("New session - 2026-09-16T03:09:14.543Z".into()),
            Some("执行一下 pnpm build".into()),
        );
        assert_eq!(derived.as_deref(), Some("执行一下 pnpm build"));

        // A real title always wins, even with a first message to fall back to.
        assert_eq!(
            super::resolve_title(Some("Fix the login flow".into()), Some("hi".into())).as_deref(),
            Some("Fix the login flow")
        );

        // A fork of an unnamed session inherits the placeholder plus a marker —
        // a string OpenCode's own `isDefaultTitle` no longer recognises. Keep
        // the marker (it is the only thing telling the two rows apart) and
        // replace the placeholder under it.
        assert_eq!(
            super::resolve_title(
                Some("New session - 2026-09-04T07:11:47.236Z (fork #1)".into()),
                Some("hi".into()),
            )
            .as_deref(),
            Some("hi (fork #1)")
        );

        // Nothing to derive from: report untitled and let the UI use its own
        // localized label rather than showing a machine placeholder.
        assert_eq!(
            super::resolve_title(Some("New session - 2026-09-16T03:09:14.543Z".into()), None),
            None
        );
        assert_eq!(
            super::resolve_title(
                Some("New session - 2026-09-16T03:09:14.543Z".into()),
                Some("   ".into()),
            ),
            None
        );
        assert_eq!(super::resolve_title(None, Some("hi".into())).as_deref(), Some("hi"));
    }

    /// The fallback runs the same folding and capping every other agent's
    /// derived title does, so a session opened with a file mention is named
    /// after the label rather than a truncated `file://` URL.
    #[test]
    fn a_derived_title_is_folded_and_capped_like_every_other_agents() {
        let long = "x".repeat(150);
        assert_eq!(
            super::resolve_title(
                Some("New session - 2026-09-16T03:09:14.543Z".into()),
                Some(long.clone()),
            ),
            Some(super::super::title_from_user_text(&long))
        );
        assert_eq!(
            super::resolve_title(
                Some("New session - 2026-09-16T03:09:14.543Z".into()),
                Some("look at [notes.md](file:///tmp/a/very/long/path/notes.md)".into()),
            )
            .as_deref(),
            Some("look at notes.md")
        );
    }

    /// OpenCode 2 returns a tool's result as `state.content` items and its
    /// failure as `{type, message}`; the shapes below are what 2.0.16 wrote.
    #[test]
    fn a_2x_tool_result_is_read_from_its_content_items() {
        let shell = normalized(
            "shell",
            serde_json::json!({
                "status": "completed",
                "input": { "command": "false" },
                "content": [
                    { "type": "text", "text": "boom\n" },
                    { "type": "text", "text": "Exit code 1" }
                ],
                "metadata": { "status": "completed", "truncated": false, "exit": 1 }
            }),
        );
        assert!(!shell.is_error);
        assert_eq!(shell.output_preview.as_deref(), Some("boom\n\nExit code 1"));

        // File items are not text; only the text beside them is the result.
        let image = normalized(
            "read",
            serde_json::json!({
                "status": "completed",
                "input": { "path": "/p/shot.png" },
                "content": [
                    { "type": "text", "text": "Image read successfully" },
                    { "type": "file", "uri": "data:image/png;base64,iVBORw0KGgo=", "mime": "image/png" }
                ]
            }),
        );
        assert_eq!(
            image.output_preview.as_deref(),
            Some("Image read successfully")
        );
        assert_eq!(input_of(&image)["file_path"], "/p/shot.png");

        let failed = normalized(
            "read",
            serde_json::json!({
                "status": "error",
                "input": { "path": "/p/missing.ts" },
                "error": { "type": "tool.execution", "message": "File not found: /p/missing.ts" }
            }),
        );
        assert!(failed.is_error);
        assert_eq!(
            failed.output_preview.as_deref(),
            Some("File not found: /p/missing.ts")
        );
    }

    /// 2.x reports an edit's diff per file (`metadata.files[].patch`), which
    /// carries the same first-hunk line the 1.x `metadata.diff` did.
    #[test]
    fn a_2x_edit_takes_its_start_line_from_the_per_file_patch() {
        let call = normalized(
            "edit",
            serde_json::json!({
                "status": "completed",
                "input": { "path": "/p/notes.txt", "oldString": "two", "newString": "three" },
                "content": [{ "type": "text", "text": "Edited /p/notes.txt (1 replacement)" }],
                "metadata": {
                    "files": [{
                        "file": "/p/notes.txt",
                        "patch": "--- /p/notes.txt\n+++ /p/notes.txt\n@@ -7,2 +7,2 @@\n one\n-two\n+three\n",
                        "additions": 1,
                        "deletions": 1
                    }]
                }
            }),
        );
        let input = input_of(&call);
        assert_eq!(input["file_path"], "/p/notes.txt");
        assert_eq!(input["old_string"], "two");
        assert_eq!(input["_start_line"], serde_json::json!(7));
    }

    #[test]
    fn sub_agent_launches_are_recognised_under_both_names() {
        // History the 1.x migration carried over verbatim.
        let migrated = serde_json::json!({
            "type": "tool",
            "id": "call_1",
            "name": "task",
            "state": {
                "status": "completed",
                "input": { "subagent_type": "general", "prompt": "p", "description": "d" },
                "metadata": { "sessionId": "ses_child" }
            }
        });
        let call = super::v2_agent_call(&migrated).expect("a migrated task call");
        assert_eq!(call.agent_type, "general");
        assert_eq!(call.session_id, Some("ses_child"));

        // 2.x's own tool.
        let native = serde_json::json!({
            "type": "tool",
            "id": "call_2",
            "name": "subagent",
            "state": {
                "status": "completed",
                "input": { "agent": "explore", "prompt": "p", "description": "d" },
                "metadata": { "sessionID": "ses_other", "status": "completed" }
            }
        });
        let call = super::v2_agent_call(&native).expect("a subagent call");
        assert_eq!(call.agent_type, "explore");
        assert_eq!(call.session_id, Some("ses_other"));

        // Still streaming its input (a JSON fragment), and an ordinary tool.
        let streaming = serde_json::json!({
            "type": "tool",
            "name": "subagent",
            "state": { "status": "streaming", "input": "{\"agent\":\"gen" }
        });
        assert!(super::v2_agent_call(&streaming).is_none());
        let shell = serde_json::json!({
            "type": "tool",
            "name": "shell",
            "state": { "status": "completed", "input": { "command": "ls" } }
        });
        assert!(super::v2_agent_call(&shell).is_none());
    }

    #[test]
    fn a_sub_agent_answer_is_unwrapped_from_either_envelope() {
        assert_eq!(
            super::extract_subagent_result(
                "<subagent sessionID=\"ses_1\" state=\"completed\">\nchild finished\n</subagent>"
            ),
            "child finished"
        );
        assert_eq!(
            super::extract_subagent_result(
                "task_id: ses_1 (for resuming to continue this task if needed)\n\n<task_result>\nfound it\n</task_result>"
            ),
            "found it"
        );
        // A background launch reports where the work went, not an answer.
        let background = "The subagent is working in the background (sessionID: ses_1).";
        assert_eq!(super::extract_subagent_result(background), background);
    }

    /// A scratch `opencode.db`, built from the statements queued on it.
    struct DbFixture {
        statements: Vec<Statement>,
    }

    impl DbFixture {
        fn new(schema: &[&str]) -> Self {
            let mut fixture = Self {
                statements: Vec::new(),
            };
            for ddl in schema {
                fixture.exec(ddl, []);
            }
            fixture
        }

        fn exec(&mut self, sql: &str, values: impl IntoIterator<Item = sea_orm::Value>) {
            self.statements.push(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                sql,
                values,
            ));
        }

        fn legacy_session(&mut self, id: &str, title: &str, created: i64, updated: i64) {
            self.exec(
                "INSERT INTO session (id, directory, title, time_created, time_updated) \
                 VALUES (?, '/work/app', ?, ?, ?)",
                [id.into(), title.into(), created.into(), updated.into()],
            );
        }

        /// A legacy message with one text part.
        fn legacy_text(&mut self, session: &str, id: &str, role: &str, created: i64, text: &str) {
            let data = serde_json::json!({ "role": role, "time": { "created": created } });
            self.exec(
                "INSERT INTO message (id, session_id, time_created, data) VALUES (?, ?, ?, ?)",
                [
                    id.into(),
                    session.into(),
                    created.into(),
                    data.to_string().into(),
                ],
            );
            let part = serde_json::json!({ "type": "text", "text": text });
            self.exec(
                "INSERT INTO part (id, message_id, time_created, data) VALUES (?, ?, ?, ?)",
                [
                    format!("prt_{id}").into(),
                    id.into(),
                    created.into(),
                    part.to_string().into(),
                ],
            );
        }

        fn v2_session(
            &mut self,
            id: &str,
            parent: Option<&str>,
            title: Option<&str>,
            created: i64,
            updated: i64,
        ) {
            self.exec(
                "INSERT INTO session_v2 (id, parent_id, directory, title, time_created, time_updated) \
                 VALUES (?, ?, '/work/app', ?, ?, ?)",
                [
                    id.into(),
                    parent.map(str::to_string).into(),
                    title.map(str::to_string).into(),
                    created.into(),
                    updated.into(),
                ],
            );
        }

        fn v2_message(
            &mut self,
            session: &str,
            id: &str,
            seq: i64,
            kind: &str,
            created: i64,
            data: serde_json::Value,
        ) {
            self.exec(
                "INSERT INTO session_message \
                 (id, session_id, type, seq, time_created, time_updated, data) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
                [
                    id.into(),
                    session.into(),
                    kind.into(),
                    seq.into(),
                    created.into(),
                    created.into(),
                    data.to_string().into(),
                ],
            );
        }

        /// One `session_part` row: a content part of an assistant message,
        /// typed by its `type` column (OpenCode 2.2.5's layout).
        fn v2_part(
            &mut self,
            session: &str,
            message: &str,
            ordinal: i64,
            kind: &str,
            data: serde_json::Value,
        ) {
            self.exec(
                "INSERT INTO session_part \
                 (message_id, session_id, ordinal, type, call_id, time_created, time_updated, data) \
                 VALUES (?, ?, ?, ?, ?, 0, 0, ?)",
                [
                    message.into(),
                    session.into(),
                    ordinal.into(),
                    kind.into(),
                    data.get("id")
                        .and_then(|id| id.as_str())
                        .map(str::to_string)
                        .into(),
                    data.to_string().into(),
                ],
            );
        }

        fn build(self) -> (tempfile::TempDir, super::OpenCodeParser) {
            let dir = tempfile::tempdir().expect("tempdir");
            let db_path = dir.path().join("opencode.db");
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(async {
                let conn =
                    sea_orm::Database::connect(format!("sqlite:{}?mode=rwc", db_path.display()))
                        .await
                        .expect("open sqlite");
                for statement in self.statements {
                    conn.execute_raw(statement).await.expect("fixture statement");
                }
                conn.close().await.expect("close sqlite");
            });
            let parser = super::OpenCodeParser::with_base_dir(dir.path().to_path_buf());
            (dir, parser)
        }
    }

    const LEGACY_TABLES: [&str; 3] = [
        "CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT, \
         title TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL)",
        "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
         time_created INTEGER NOT NULL, data TEXT NOT NULL)",
        "CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL, \
         time_created INTEGER NOT NULL, data TEXT NOT NULL)",
    ];

    const V2_TABLES: [&str; 2] = [
        "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL, \
         title TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL)",
        "CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
         type TEXT NOT NULL, seq INTEGER NOT NULL, time_created INTEGER NOT NULL, \
         time_updated INTEGER NOT NULL, data TEXT NOT NULL)",
    ];

    /// `session_part` as OpenCode 2.2.5 creates it (migration
    /// `20261029002625_session_part`, foreign keys left out).
    const SESSION_PART_TABLE: &str = "CREATE TABLE session_part (message_id TEXT NOT NULL, \
         session_id TEXT NOT NULL, ordinal INTEGER NOT NULL, type TEXT NOT NULL, call_id TEXT, \
         time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL, \
         PRIMARY KEY (message_id, ordinal))";

    fn text_blocks(blocks: &[ContentBlock]) -> Vec<&str> {
        blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// What OpenCode 2.6.7 stores for a run whose replies kept hitting the output
    /// token limit: finished replies with OpenCode's nudges between them, and the
    /// reason it gave up on the `idle` row that closes the run.
    #[test]
    fn a_run_the_output_limit_ended_closes_with_a_failure_line() {
        use crate::parsers::AgentParser;

        let t0: i64 = 1_798_043_698_000;
        let time = serde_json::json!({ "created": t0, "completed": t0 + 5 });
        let reply = |text: &str, finish: &str| {
            serde_json::json!({
                "time": time, "agent": "build", "finish": finish,
                "model": { "id": "test-model", "providerID": "fake" },
                "content": [{ "type": "text", "text": text }],
            })
        };
        let failed = |kind: &str, message: &str| {
            serde_json::json!({
                "time": { "created": t0 }, "outcome": "failed",
                "error": { "type": kind, "message": message },
            })
        };
        let user = |text: &str| serde_json::json!({ "time": { "created": t0 }, "text": text });
        let gave_up = "Response still truncated after two output token limit continuations";
        let mut fx = DbFixture::new(&V2_TABLES);
        fx.v2_session("ses_cut", None, None, t0, t0 + 900);
        for (seq, kind, data) in [
            (0, "user", user("do a big task")),
            (1, "assistant", reply("The answer so far is", "length")),
            (
                2,
                "synthetic",
                user("Your last response hit the output token limit."),
            ),
            (3, "assistant", reply("The answer so far is", "length")),
            (4, "idle", failed("output-limit", gave_up)),
            (5, "user", user("continue")),
            (6, "assistant", reply("REPLY OK", "stop")),
            (
                7,
                "idle",
                serde_json::json!({ "time": { "created": t0 }, "outcome": "succeeded" }),
            ),
            (8, "user", user("more")),
            (9, "idle", failed("provider", "shown by its own message")),
        ] {
            fx.v2_message("ses_cut", &format!("m{seq}"), seq, kind, t0 + seq, data);
        }
        let (_dir, parser) = fx.build();
        let detail = parser.get_conversation("ses_cut").expect("detail");
        assert_eq!(
            crate::parsers::turn_error_lines(&detail.turns),
            vec![(3, gave_up.to_string())]
        );
        assert_eq!(detail.turns.len(), 7);

        let events = parser.read_events("ses_cut", "seg").expect("events");
        assert_eq!(
            crate::parsers::error_items(&events),
            vec![(
                gave_up.to_string(),
                codeg_protocol::agent::StopReason::Error
            )]
        );
        let id = history_id("seg", "ses_cut", HistoryRef::Error { message_id: "m4" });
        assert!(events
            .iter()
            .any(|event| matches!(event, AgentEvent::ItemUpsert { item } if item.id == id)));
    }

    /// OpenCode 2.4.6 keeps no `/goal` transition in the conversation, only the
    /// plugin's notices to the model and the goal as it stands now; history
    /// shows a card per goal from its first notice to its last round's reply.
    #[test]
    fn goal_notices_read_as_goal_cards() {
        use crate::parsers::AgentParser;

        let t0: i64 = 1_796_736_981_000;
        let model = serde_json::json!({ "id": "test-model", "providerID": "test" });
        let notice = |goal: &str, objective: &str, kickoff: bool| {
            let head = if kickoff {
                "A goal is now active for this session."
            } else {
                "Continue working toward the active goal."
            };
            serde_json::json!({
                "metadata": { "source": "goal", "goalID": goal },
                "time": { "created": t0 },
                "text": format!(
                    "{head}\n\n<untrusted_objective>\n{objective}\n</untrusted_objective>\n\nStart now."
                ),
            })
        };
        let reply = |text: &str| {
            serde_json::json!({
                "time": { "created": t0, "completed": t0 + 5 },
                "agent": "build",
                "model": model,
                "content": [{ "type": "text", "text": text }],
            })
        };

        let mut fx = DbFixture::new(&V2_TABLES);
        fx.exec(
            "CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT NOT NULL, \
             time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL)",
            [],
        );
        fx.v2_session("ses_goal", None, Some("ship it"), t0, t0 + 900);
        fx.v2_message("ses_goal", "m0", 0, "synthetic", t0 + 1, notice("g1", "ship &lt;it&gt; &amp; test", true));
        fx.v2_message("ses_goal", "m1", 1, "assistant", t0 + 2, reply("round 0"));
        fx.v2_message("ses_goal", "m2", 2, "synthetic", t0 + 3, notice("g1", "ship &lt;it&gt; &amp; test", false));
        fx.v2_message("ses_goal", "m3", 3, "assistant", t0 + 4, reply("round 1"));
        fx.v2_message(
            "ses_goal",
            "m4",
            4,
            "user",
            t0 + 5,
            serde_json::json!({ "time": { "created": t0 + 5 }, "text": "say hi", "files": [] }),
        );
        fx.v2_message("ses_goal", "m5", 5, "assistant", t0 + 6, reply("hi"));
        fx.v2_message("ses_goal", "m6", 6, "synthetic", t0 + 7, notice("g2", "second", true));
        fx.v2_message("ses_goal", "m7", 7, "assistant", t0 + 8, reply("on it"));
        fx.exec(
            "INSERT INTO kv (key, value, time_created, time_updated) VALUES (?, ?, ?, ?)",
            [
                super::v2_goal_state_key("ses_goal").into(),
                serde_json::json!({
                    "id": "g2", "objective": "second", "status": "paused",
                    "reason": "Paused by the user", "rounds": 1, "maxRounds": 50,
                    "boot": "b", "updatedAt": t0 + 9
                })
                .to_string()
                .into(),
                t0.into(),
                t0.into(),
            ],
        );
        let (_dir, parser) = fx.build();

        let detail = parser.get_conversation("ses_goal").expect("detail");
        let seen: Vec<String> = detail
            .turns
            .iter()
            .flat_map(|turn| &turn.blocks)
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.clone()),
                ContentBlock::ToolUse {
                    tool_name,
                    input_preview: Some(input),
                    ..
                } => {
                    let input: serde_json::Value = serde_json::from_str(input.as_str()).ok()?;
                    Some(format!(
                        "{tool_name} {} {}",
                        input["status"].as_str().unwrap_or("-"),
                        input["objective"].as_str().unwrap_or("-")
                    ))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            seen,
            [
                "create_goal - ship <it> & test",
                "round 0",
                "round 1",
                "update_goal complete ship <it> & test",
                "say hi",
                "hi",
                "create_goal - second",
                "on it",
                "update_goal paused second",
            ],
        );
        // The stored goal's own fields reach its card.
        let paused = detail
            .turns
            .iter()
            .flat_map(|turn| &turn.blocks)
            .filter_map(|block| match block {
                ContentBlock::ToolResult {
                    output_preview: Some(output),
                    ..
                } => serde_json::from_str::<serde_json::Value>(output.as_str()).ok(),
                _ => None,
            })
            .next_back()
            .expect("closing card");
        assert_eq!(paused["goal"]["reason"], "Paused by the user");

        // Resumed after the user spoke, then the same objective set again
        // with an attachment (a `user` kickoff).
        let mut fx = DbFixture::new(&V2_TABLES);
        fx.exec(
            "CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT NOT NULL, \
             time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL)",
            [],
        );
        fx.v2_session("ses_again", None, None, t0, t0 + 900);
        let user = |text: &str| {
            serde_json::json!({ "time": { "created": t0 }, "text": text, "files": [] })
        };
        let mut resume = notice("g5", "again", false);
        resume["text"] = serde_json::Value::String(format!(
            "{}\nThe user resumed the goal.\n",
            resume["text"].as_str().unwrap()
        ));
        let mut attached = notice("g6", "again", true);
        attached["files"] = serde_json::json!([]);
        fx.v2_message("ses_again", "a0", 0, "synthetic", t0 + 1, notice("g5", "again", true));
        fx.v2_message("ses_again", "a1", 1, "assistant", t0 + 2, reply("a1"));
        fx.v2_message("ses_again", "a2", 2, "user", t0 + 3, user("hello"));
        fx.v2_message("ses_again", "a3", 3, "assistant", t0 + 4, reply("hey"));
        fx.v2_message("ses_again", "a4", 4, "synthetic", t0 + 5, resume);
        fx.v2_message("ses_again", "a5", 5, "assistant", t0 + 6, reply("a2"));
        fx.v2_message("ses_again", "a6", 6, "user", t0 + 7, attached);
        fx.v2_message("ses_again", "a7", 7, "assistant", t0 + 8, reply("a3"));
        fx.exec(
            "INSERT INTO kv (key, value, time_created, time_updated) VALUES (?, ?, ?, ?)",
            [
                super::v2_goal_state_key("ses_again").into(),
                serde_json::json!({
                    "id": "g6", "objective": "again", "status": "complete",
                    "rounds": 1, "maxRounds": 50, "boot": "b", "updatedAt": t0
                })
                .to_string()
                .into(),
                t0.into(),
                t0.into(),
            ],
        );
        let (_dir, parser) = fx.build();
        let detail = parser.get_conversation("ses_again").expect("detail");
        let seen: Vec<String> = detail
            .turns
            .iter()
            .flat_map(|turn| &turn.blocks)
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.clone()),
                ContentBlock::ToolResult {
                    output_preview: Some(output),
                    ..
                } => {
                    let output: serde_json::Value = serde_json::from_str(output.as_str()).ok()?;
                    let goal = &output["goal"];
                    Some(format!(
                        "{} {}",
                        goal["id"].as_str().unwrap_or("-"),
                        goal["status"].as_str().unwrap_or("-")
                    ))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            seen,
            [
                "g5 active",
                "a1",
                "g5 paused",
                "hello",
                "hey",
                "g5 active",
                "a2",
                "g5 complete",
                "again",
                "g6 active",
                "a3",
                "g6 complete",
            ],
        );

        // Still active: the card stays open.
        let mut fx = DbFixture::new(&V2_TABLES);
        fx.exec(
            "CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT NOT NULL, \
             time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL)",
            [],
        );
        fx.v2_session("ses_run", None, None, t0, t0 + 900);
        fx.v2_message("ses_run", "r0", 0, "synthetic", t0 + 1, notice("g9", "keep going", true));
        fx.v2_message("ses_run", "r1", 1, "assistant", t0 + 2, reply("working"));
        fx.exec(
            "INSERT INTO kv (key, value, time_created, time_updated) VALUES (?, ?, ?, ?)",
            [
                super::v2_goal_state_key("ses_run").into(),
                serde_json::json!({
                    "id": "g9", "objective": "keep going", "status": "active",
                    "rounds": 0, "maxRounds": 50, "boot": "b", "updatedAt": t0
                })
                .to_string()
                .into(),
                t0.into(),
                t0.into(),
            ],
        );
        let (_dir, parser) = fx.build();
        let detail = parser.get_conversation("ses_run").expect("detail");
        let tools: Vec<&str> = detail
            .turns
            .iter()
            .flat_map(|turn| &turn.blocks)
            .filter_map(|block| match block {
                ContentBlock::ToolUse { tool_name, .. } => Some(tool_name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(tools, ["create_goal"]);
    }

    #[test]
    fn goal_state_key_is_the_plugin_storage_key() {
        // As OpenCode 2.4.6 wrote it for a probe session.
        assert_eq!(
            super::v2_goal_state_key("ses_daa22bb5bffeasPG3LxWttpRIj"),
            "plugin:006f00700065006e0063006f00640065002e0067006f0061006c:session:ses_daa22bb5bffeasPG3LxWttpRIj"
        );
    }

    /// A fresh 2.x install has no legacy tables at all — the database every
    /// read used to fail on with `no such table: session`. The rows mirror
    /// what OpenCode 2.0.16 wrote for a real run: an unnamed session (its
    /// title request failed), a `shell` call, a `subagent` launch whose child
    /// ran a `shell` of its own, a rejected request, and the bookkeeping rows
    /// around them.
    #[test]
    fn a_2x_only_database_lists_and_reads_its_sessions() {
        use crate::models::TurnRole;
        use crate::parsers::AgentParser;

        let t0: i64 = 1_790_612_421_000;
        let model = serde_json::json!({ "id": "test-model", "providerID": "test" });
        let tokens = serde_json::json!({
            "input": 100, "output": 20, "reasoning": 0, "cache": { "read": 0, "write": 0 }
        });

        let mut fx = DbFixture::new(&V2_TABLES);
        fx.v2_session("ses_main", None, None, t0, t0 + 9_000);
        fx.v2_session(
            "ses_child",
            Some("ses_main"),
            Some("Probe child"),
            t0 + 110,
            t0 + 190,
        );

        fx.v2_message(
            "ses_main",
            "msg_01",
            4,
            "user",
            t0 + 10,
            serde_json::json!({
                "time": { "created": t0 + 10 },
                "text": "exercise the tools",
                "files": [{
                    "data": "iVBORw0KGgo=",
                    "mime": "image/png",
                    "source": { "type": "inline" },
                    "name": "shot.png"
                }]
            }),
        );
        fx.v2_message(
            "ses_main",
            "msg_02",
            5,
            "synthetic",
            t0 + 11,
            serde_json::json!({
                "time": { "created": t0 + 11 },
                "text": "Text written for the model, not by the user."
            }),
        );
        fx.v2_message(
            "ses_main",
            "msg_03",
            6,
            "assistant",
            t0 + 20,
            serde_json::json!({
                "time": { "created": t0 + 20, "completed": t0 + 90 },
                "agent": "build",
                "model": model,
                "tokens": tokens,
                "content": [
                    { "type": "reasoning", "text": "Run it first." },
                    { "type": "text", "text": "Running it." },
                    {
                        "type": "tool",
                        "id": "call_main_1",
                        "name": "shell",
                        "state": {
                            "status": "completed",
                            "input": { "command": "echo hi" },
                            "content": [
                                { "type": "text", "text": "hi\n" },
                                { "type": "text", "text": "Exit code 1" }
                            ],
                            "metadata": { "status": "completed", "truncated": false, "exit": 1 }
                        },
                        "time": { "created": t0 + 30, "ran": t0 + 31, "completed": t0 + 80 }
                    }
                ]
            }),
        );
        fx.v2_message("ses_main", "msg_04", 7, "assistant", t0 + 100, serde_json::json!({
            "time": { "created": t0 + 100, "completed": t0 + 210 },
            "agent": "build",
            "model": model,
            "tokens": tokens,
            "content": [{
                "type": "tool",
                "id": "call_main_2",
                "name": "subagent",
                "state": {
                    "status": "completed",
                    "input": { "agent": "general", "description": "Probe child", "prompt": "run echo" },
                    "content": [{
                        "type": "text",
                        "text": "<subagent sessionID=\"ses_child\" state=\"completed\">\nchild finished\n</subagent>"
                    }],
                    "metadata": { "sessionID": "ses_child", "status": "completed", "truncated": false }
                },
                "time": { "created": t0 + 101, "ran": t0 + 110, "completed": t0 + 200 }
            }]
        }));
        fx.v2_message(
            "ses_main",
            "msg_05",
            8,
            "system",
            t0 + 205,
            serde_json::json!({
                "time": { "created": t0 + 205 },
                "text": "The available tools have changed."
            }),
        );
        fx.v2_message(
            "ses_main",
            "msg_06",
            9,
            "idle",
            t0 + 211,
            serde_json::json!({
                "time": { "created": t0 + 211 },
                "outcome": "succeeded"
            }),
        );
        // Same millisecond, and ids that sort the other way round: only `seq`
        // puts the prompt before the reply it got.
        fx.v2_message(
            "ses_main",
            "msg_zz",
            10,
            "user",
            t0 + 8_000,
            serde_json::json!({
                "time": { "created": t0 + 8_000 },
                "text": "please fail now"
            }),
        );
        fx.v2_message(
            "ses_main",
            "msg_aa",
            11,
            "assistant",
            t0 + 8_000,
            serde_json::json!({
                "time": { "created": t0 + 8_000, "completed": t0 + 8_005 },
                "agent": "build",
                "model": model,
                "finish": "error",
                "content": [],
                "error": {
                    "type": "provider.invalid-request",
                    "message": "fake provider rejected the request",
                    "status": 400
                }
            }),
        );
        fx.v2_message(
            "ses_main",
            "msg_ab",
            12,
            "assistant",
            t0 + 8_010,
            serde_json::json!({
                "time": { "created": t0 + 8_010, "completed": t0 + 8_020 },
                "agent": "build",
                "model": model,
                "content": [],
                "error": { "type": "aborted", "message": "The operation was aborted." }
            }),
        );

        fx.v2_message(
            "ses_child",
            "msg_c1",
            0,
            "user",
            t0 + 111,
            serde_json::json!({
                "time": { "created": t0 + 111 },
                "text": "You are a subagent spawned by another session.\nrun echo"
            }),
        );
        fx.v2_message(
            "ses_child",
            "msg_c2",
            1,
            "assistant",
            t0 + 120,
            serde_json::json!({
                "time": { "created": t0 + 120, "completed": t0 + 160 },
                "agent": "general",
                "model": model,
                "content": [{
                    "type": "tool",
                    "id": "call_child_1",
                    "name": "shell",
                    "state": {
                        "status": "completed",
                        "input": { "command": "echo child-output" },
                        "content": [{ "type": "text", "text": "child-output\n" }]
                    },
                    "time": { "created": t0 + 121, "ran": t0 + 122, "completed": t0 + 150 }
                }]
            }),
        );
        fx.v2_message(
            "ses_child",
            "msg_c3",
            2,
            "assistant",
            t0 + 170,
            serde_json::json!({
                "time": { "created": t0 + 170, "completed": t0 + 180 },
                "agent": "general",
                "model": model,
                "content": [{ "type": "text", "text": "child finished" }]
            }),
        );
        let (_dir, parser) = fx.build();

        let listed = parser.list_conversations().expect("list");
        let ids: Vec<&str> = listed.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["ses_child", "ses_main"], "newest first");
        let main = &listed[1];
        // 2.x leaves a session it could not name untitled; the opening prompt
        // stands in, as it does for 1.x's placeholder title.
        assert_eq!(main.title.as_deref(), Some("exercise the tools"));
        // The user's and the assistant's messages only — not the synthetic,
        // system and idle rows between them.
        assert_eq!(main.message_count, 6);
        assert_eq!(main.model.as_deref(), Some("test-model"));
        assert_eq!(listed[0].parent_id.as_deref(), Some("ses_main"));
        assert_eq!(listed[0].title.as_deref(), Some("Probe child"));

        let detail = parser.get_conversation("ses_main").expect("detail");
        assert_eq!(detail.summary.title.as_deref(), Some("exercise the tools"));
        let roles: Vec<&str> = detail
            .turns
            .iter()
            .map(|t| match t.role {
                TurnRole::User => "user",
                TurnRole::Assistant => "assistant",
                TurnRole::System => "system",
            })
            .collect();
        assert_eq!(
            roles,
            [
                "user",
                "assistant",
                "assistant",
                "user",
                "assistant",
                "assistant"
            ],
            "no turn for the synthetic, system or idle rows"
        );

        match detail.turns[0].blocks.as_slice() {
            [ContentBlock::Text { text }, ContentBlock::Image { mime_type, uri, .. }] => {
                assert_eq!(text, "exercise the tools");
                assert_eq!(mime_type, "image/png");
                assert_eq!(uri.as_deref(), Some("shot.png"));
            }
            other => panic!("unexpected user blocks: {other:?}"),
        }

        let first = &detail.turns[1];
        assert_eq!(first.model.as_deref(), Some("test-model"));
        assert_eq!(first.usage.as_ref().map(|u| u.input_tokens), Some(100));
        assert_eq!(first.duration_ms, Some(70));
        match first.blocks.as_slice() {
            [ContentBlock::Thinking { text: thinking }, ContentBlock::Text { text }, ContentBlock::ToolUse {
                tool_name,
                input_preview,
                ..
            }, ContentBlock::ToolResult {
                output_preview,
                is_error,
                exit_code,
                ..
            }] => {
                assert_eq!(thinking, "Run it first.");
                assert_eq!(text, "Running it.");
                assert_eq!(tool_name, "shell");
                assert_eq!(input_preview.as_deref(), Some(r#"{"command":"echo hi"}"#));
                assert_eq!(output_preview.as_deref(), Some("hi\n\nExit code 1"));
                assert!(!is_error);
                // The status is a field of its own, whatever the text says.
                assert_eq!(*exit_code, Some(1));
            }
            other => panic!("unexpected assistant blocks: {other:?}"),
        }

        match detail.turns[2].blocks.as_slice() {
            [ContentBlock::ToolUse {
                tool_name,
                input_preview,
                ..
            }, ContentBlock::ToolResult {
                output_preview,
                agent_stats: Some(stats),
                is_error,
                ..
            }] => {
                assert_eq!(tool_name, "Agent");
                let input: serde_json::Value =
                    serde_json::from_str(input_preview.as_deref().unwrap()).unwrap();
                assert_eq!(input["subagent_type"], "general");
                assert_eq!(input["description"], "Probe child");
                assert_eq!(input["prompt"], "run echo");
                assert_eq!(output_preview.as_deref(), Some("child finished"));
                assert!(!is_error);
                assert_eq!(stats.agent_type.as_deref(), Some("general"));
                assert_eq!(stats.total_duration_ms, Some(90));
                assert_eq!(stats.tool_calls.len(), 1, "the child's own tool call");
                assert_eq!(stats.tool_calls[0].tool_name, "shell");
                assert_eq!(
                    stats.tool_calls[0].output_preview.as_deref(),
                    Some("child-output")
                );
            }
            other => panic!("unexpected agent blocks: {other:?}"),
        }

        assert_eq!(text_blocks(&detail.turns[3].blocks), ["please fail now"]);
        assert_eq!(
            text_blocks(&detail.turns[4].blocks),
            ["[opencode provider.invalid-request] fake provider rejected the request"]
        );
        assert_eq!(text_blocks(&detail.turns[5].blocks), ["[opencode aborted]"]);
    }

    /// OpenCode 2.2.5 reads an assistant message's content from its
    /// `session_part` rows whenever it has some, in `ordinal` order, while the
    /// `session_message` row keeps an empty `content`. A part is read as stored;
    /// the row's `type` column only fills a part that has no `type`. A message
    /// without rows there reads inline as before, and a sub-agent's messages
    /// read the same way, their tool calls showing on the launch.
    #[test]
    fn assistant_parts_kept_in_session_part_replace_the_inline_content() {
        use crate::parsers::AgentParser;

        let t0: i64 = 1_793_400_000_000;
        let model = serde_json::json!({ "id": "test-model", "providerID": "test" });
        let mut fx = DbFixture::new(&[V2_TABLES[0], V2_TABLES[1], SESSION_PART_TABLE]);
        fx.v2_session("ses_main", None, Some("Parts"), t0, t0 + 900);
        fx.v2_session("ses_kid", Some("ses_main"), Some("Kid"), t0 + 300, t0 + 400);
        fx.v2_message(
            "ses_main",
            "msg_u1",
            0,
            "user",
            t0,
            serde_json::json!({ "time": { "created": t0 }, "text": "go" }),
        );
        fx.v2_message(
            "ses_main",
            "msg_a1",
            1,
            "assistant",
            t0 + 10,
            serde_json::json!({
                "time": { "created": t0 + 10, "completed": t0 + 90 },
                "agent": "build",
                "model": model,
                "content": []
            }),
        );
        // Inserted out of order: `ordinal` decides, not the row order.
        fx.v2_part(
            "ses_main",
            "msg_a1",
            1,
            "text",
            // No `type` of its own: the row's column supplies it.
            serde_json::json!({ "text": "Running it." }),
        );
        fx.v2_part(
            "ses_main",
            "msg_a1",
            0,
            // The part's own `type` stands, whatever the column says.
            "text",
            serde_json::json!({ "type": "reasoning", "text": "Run it first." }),
        );
        fx.v2_part(
            "ses_main",
            "msg_a1",
            2,
            "tool",
            serde_json::json!({
                "type": "tool",
                "id": "call_1",
                "name": "shell",
                "state": {
                    "status": "completed",
                    "input": { "command": "echo hi" },
                    "content": [{ "type": "text", "text": "hi\n" }]
                }
            }),
        );
        fx.v2_message(
            "ses_main",
            "msg_a2",
            2,
            "assistant",
            t0 + 100,
            serde_json::json!({
                "time": { "created": t0 + 100, "completed": t0 + 400 },
                "agent": "build",
                "model": model,
                "content": []
            }),
        );
        fx.v2_part(
            "ses_main",
            "msg_a2",
            0,
            "tool",
            serde_json::json!({
                "type": "tool",
                "id": "call_2",
                "name": "subagent",
                "state": {
                    "status": "completed",
                    "input": { "agent": "general", "description": "Kid", "prompt": "look" },
                    "content": [{
                        "type": "text",
                        "text": "<subagent sessionID=\"ses_kid\" state=\"completed\">\nkid done\n</subagent>"
                    }],
                    "metadata": { "sessionID": "ses_kid", "status": "completed" }
                }
            }),
        );
        // No rows in `session_part`: the inline content stands.
        fx.v2_message(
            "ses_main",
            "msg_a3",
            3,
            "assistant",
            t0 + 500,
            serde_json::json!({
                "time": { "created": t0 + 500, "completed": t0 + 510 },
                "agent": "build",
                "model": model,
                "content": [{ "type": "text", "text": "Inline as before." }]
            }),
        );
        fx.v2_message(
            "ses_kid",
            "msg_k1",
            0,
            "assistant",
            t0 + 310,
            serde_json::json!({
                "time": { "created": t0 + 310, "completed": t0 + 390 },
                "agent": "general",
                "model": model,
                "content": []
            }),
        );
        fx.v2_part(
            "ses_kid",
            "msg_k1",
            0,
            "tool",
            serde_json::json!({
                "type": "tool",
                "id": "call_k",
                "name": "shell",
                "state": {
                    "status": "completed",
                    "input": { "command": "echo kid-output" },
                    "content": [{ "type": "text", "text": "kid-output\n" }]
                }
            }),
        );
        let (_dir, parser) = fx.build();

        let detail = parser.get_conversation("ses_main").expect("detail");
        assert_eq!(detail.turns.len(), 4);
        match detail.turns[1].blocks.as_slice() {
            [ContentBlock::Thinking { text: thinking }, ContentBlock::Text { text }, ContentBlock::ToolUse { tool_name, .. }, ContentBlock::ToolResult { output_preview, .. }] =>
            {
                assert_eq!(thinking, "Run it first.");
                assert_eq!(text, "Running it.");
                assert_eq!(tool_name, "shell");
                assert_eq!(output_preview.as_deref(), Some("hi"));
            }
            other => panic!("unexpected blocks from session_part: {other:?}"),
        }
        match detail.turns[2].blocks.as_slice() {
            [ContentBlock::ToolUse { tool_name, .. }, ContentBlock::ToolResult {
                output_preview,
                agent_stats: Some(stats),
                ..
            }] => {
                assert_eq!(tool_name, "Agent");
                assert_eq!(output_preview.as_deref(), Some("kid done"));
                assert_eq!(stats.tool_calls.len(), 1, "the kid's own part");
                assert_eq!(
                    stats.tool_calls[0].output_preview.as_deref(),
                    Some("kid-output")
                );
            }
            other => panic!("unexpected agent blocks: {other:?}"),
        }
        assert_eq!(text_blocks(&detail.turns[3].blocks), ["Inline as before."]);
    }

    /// A call whose work went to the background — a command (`shell` with
    /// `background: true`) or an image request — reports how it ended once
    /// OpenCode's notice of that end is in the session, its own or a
    /// sub-agent's. Shapes as OpenCode 2.2.5 (and, for commands, 2.2.0) wrote
    /// them live; the image job's ids, paths and model are shortened.
    #[test]
    fn background_jobs_report_their_end_on_the_call_that_started_them() {
        use crate::parsers::AgentParser;

        let t0: i64 = 1_793_500_000_000;
        let model = serde_json::json!({ "id": "test-model", "providerID": "test" });
        let bg_shell = |id: &str, shell: &str, command: &str| {
            serde_json::json!({
                "type": "tool",
                "id": id,
                "name": "shell",
                "state": {
                    "status": "completed",
                    "input": { "command": command, "background": true },
                    "content": [
                        { "type": "text", "text": format!("Command moved to the background (shell ID: {shell}).\nOutput is streaming to: /data/shell/{shell}.out") },
                        { "type": "text", "text": "You will be notified automatically when the command finishes." }
                    ],
                    "metadata": { "status": "running", "truncated": false, "shellID": shell }
                }
            })
        };
        let image = |id: &str, job: &str| {
            serde_json::json!({
                "type": "tool",
                "id": id,
                "name": "experimental_image_generate",
                "state": {
                    "status": "completed",
                    "input": { "prompt": "a red square" },
                    "content": [{ "type": "text", "text": format!("Image job {job} started in the background with openai/gpt-image-2.") }],
                    "metadata": { "path": format!("/tmp/images/{job}"), "model": "openai/gpt-image-2", "jobID": job, "truncated": false }
                }
            })
        };
        let shell_notice = |shell: &str, command: &str, exit: i64, text: &str| {
            serde_json::json!({
                "metadata": { "source": "shell", "shellID": shell, "jobID": shell, "state": "completed", "truncated": false, "exit": exit },
                "time": { "created": t0 + 50 },
                "text": format!("<shell id=\"{shell}\" state=\"completed\" command=\"{command}\">\n{text}\n</shell>"),
                "description": command
            })
        };
        let image_notice = |job: &str, state: &str, text: &str| {
            serde_json::json!({
                "metadata": { "source": "experimental_image_generate", "jobID": job, "state": state, "path": format!("/tmp/images/{job}") },
                "time": { "created": t0 + 60 },
                "text": format!("<image id=\"{job}\" state=\"{state}\">\n{text}\n</image>"),
                "description": "Image generation"
            })
        };

        let mut fx = DbFixture::new(&V2_TABLES);
        fx.v2_session("ses_main", None, Some("Jobs"), t0, t0 + 900);
        fx.v2_session("ses_kid", Some("ses_main"), Some("Kid"), t0 + 300, t0 + 400);
        fx.v2_message(
            "ses_main",
            "msg_u1",
            0,
            "user",
            t0,
            serde_json::json!({ "time": { "created": t0 }, "text": "go" }),
        );
        // A command with `>` and `"` in it, as the notice's tag repeats it.
        let tricky = "echo \"x>\" && exit 3";
        fx.v2_message("ses_main", "msg_a1", 1, "assistant", t0 + 10, serde_json::json!({
            "time": { "created": t0 + 10, "completed": t0 + 20 },
            "agent": "build",
            "model": model,
            "content": [
                bg_shell("call_bg", "sh_bg", "sleep 2; echo bg-done"),
                bg_shell("call_fail", "sh_fail", tricky),
                bg_shell("call_quiet", "sh_quiet", "sleep 1"),
                bg_shell("call_wait", "sh_wait", "sleep 600"),
                image("call_img", "image_ok"),
                image("call_img_err", "image_err"),
                // Ran in the foreground: a notice naming its shell is not its own.
                {
                    "type": "tool",
                    "id": "call_fg",
                    "name": "shell",
                    "state": {
                        "status": "completed",
                        "input": { "command": "echo fg" },
                        "content": [{ "type": "text", "text": "fg-out" }],
                        "metadata": { "status": "completed", "truncated": false, "exit": 0, "shellID": "sh_fg" }
                    }
                },
                {
                    "type": "tool",
                    "id": "call_kid",
                    "name": "subagent",
                    "state": {
                        "status": "completed",
                        "input": { "agent": "general", "description": "Kid", "prompt": "look" },
                        "content": [{ "type": "text", "text": "<subagent sessionID=\"ses_kid\" state=\"completed\">\nkid done\n</subagent>" }],
                        "metadata": { "sessionID": "ses_kid", "status": "completed" }
                    }
                }
            ]
        }));
        fx.v2_message(
            "ses_main",
            "msg_n1",
            2,
            "synthetic",
            t0 + 50,
            shell_notice("sh_bg", "sleep 2; echo bg-done", 0, "bg-done\n"),
        );
        fx.v2_message(
            "ses_main",
            "msg_n2",
            3,
            "synthetic",
            t0 + 51,
            shell_notice("sh_fail", tricky, 3, "oops\n\nExited with code 3"),
        );
        // Nothing printed and exit 0: the notice's body is empty
        // (`notifyWhenDone` in `core/src/tool/plugin/shell.ts`).
        fx.v2_message(
            "ses_main",
            "msg_n2q",
            4,
            "synthetic",
            t0 + 51,
            shell_notice("sh_quiet", "sleep 1", 0, ""),
        );
        fx.v2_message(
            "ses_main",
            "msg_n3",
            5,
            "synthetic",
            t0 + 52,
            shell_notice("sh_fg", "echo fg", 0, "not this"),
        );
        fx.v2_message(
            "ses_main",
            "msg_n4",
            6,
            "synthetic",
            t0 + 60,
            image_notice(
                "image_ok",
                "completed",
                "Image request finished. Saved image: /tmp/images/image_ok.png (openai/gpt-image-2).\nUse the read tool on this path to view the image.",
            ),
        );
        fx.v2_message(
            "ses_main",
            "msg_n5",
            7,
            "synthetic",
            t0 + 61,
            image_notice(
                "image_err",
                "error",
                "Image request failed for /tmp/images/image_err: openai/gpt-image-2 rejected the prompt",
            ),
        );
        fx.v2_message(
            "ses_kid",
            "msg_k1",
            0,
            "assistant",
            t0 + 310,
            serde_json::json!({
                "time": { "created": t0 + 310, "completed": t0 + 320 },
                "agent": "general",
                "model": model,
                "content": [
                    bg_shell("call_kid_bg", "sh_kid", "echo kid"),
                    bg_shell("call_kid_quiet", "sh_kid_quiet", "sleep 1")
                ]
            }),
        );
        fx.v2_message(
            "ses_kid",
            "msg_k2",
            1,
            "synthetic",
            t0 + 330,
            shell_notice("sh_kid", "echo kid", 0, "kid-bg-done"),
        );
        fx.v2_message(
            "ses_kid",
            "msg_k3",
            2,
            "synthetic",
            t0 + 331,
            shell_notice("sh_kid_quiet", "sleep 1", 0, ""),
        );
        let (_dir, parser) = fx.build();

        let detail = parser.get_conversation("ses_main").expect("detail");
        let blocks: Vec<&ContentBlock> = detail.turns.iter().flat_map(|t| &t.blocks).collect();
        let result = |id: &str| {
            blocks
                .iter()
                .find_map(|block| match block {
                    ContentBlock::ToolResult {
                        tool_use_id: Some(use_id),
                        output_preview,
                        is_error,
                        exit_code,
                        agent_stats,
                        ..
                    } if use_id == id => Some((
                        output_preview.clone().unwrap_or_default(),
                        *is_error,
                        *exit_code,
                        agent_stats.as_ref().map(|stats| {
                            stats
                                .tool_calls
                                .iter()
                                .map(|call| call.output_preview.clone())
                                .collect::<Vec<_>>()
                        }),
                    )),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no result for {id}"))
        };
        let call_meta = |id: &str| {
            blocks.iter().find_map(|block| match block {
                ContentBlock::ToolUse {
                    tool_use_id: Some(use_id),
                    meta,
                    ..
                } if use_id == id => Some(meta.clone()),
                _ => None,
            })
        };

        assert_eq!(
            result("call_bg"),
            ("bg-done".to_string(), false, Some(0), None)
        );
        assert_eq!(
            result("call_fail"),
            (
                "oops\n\nExited with code 3".to_string(),
                false,
                Some(3),
                None
            )
        );
        assert_eq!(
            call_meta("call_fail"),
            Some(Some(serde_json::json!({ "codeg.exitCode": 3 })))
        );
        // An empty notice clears the background result rather than keeping it.
        assert_eq!(result("call_quiet"), (String::new(), false, Some(0), None));
        let (waiting, waiting_error, waiting_exit, _) = result("call_wait");
        assert!(
            waiting.starts_with("Command moved to the background (shell ID: sh_wait)"),
            "{waiting}"
        );
        assert_eq!((waiting_error, waiting_exit), (false, None));
        assert_eq!(
            result("call_img"),
            (
                "Image request finished. Saved image: /tmp/images/image_ok.png (openai/gpt-image-2).\nUse the read tool on this path to view the image.".to_string(),
                false,
                None,
                None
            )
        );
        assert_eq!(
            result("call_img_err"),
            (
                "Image request failed for /tmp/images/image_err: openai/gpt-image-2 rejected the prompt".to_string(),
                true,
                None,
                None
            )
        );
        assert_eq!(result("call_fg").0, "fg-out");
        let (_, _, _, kid_calls) = result("call_kid");
        assert_eq!(kid_calls, Some(vec![Some("kid-bg-done".to_string()), None]));
        // The notices themselves are text for the model, not turns.
        assert_eq!(detail.turns.len(), 2);
    }

    /// OpenCode 2.4.0 renamed the image tool `generate_image`, added
    /// `generate_video`, and wraps every background notice in
    /// `<background-result kind=… …>`. The texts and metadata are the ones
    /// 2.4.1 stored live (ids and paths shortened); the video job's are its
    /// source's (`core/src/tool/plugin/video-generate.ts`).
    #[test]
    fn background_jobs_in_the_2_4_notice_wrapper_report_their_end() {
        use crate::parsers::AgentParser;

        let t0: i64 = 1_795_494_400_000;
        let model = serde_json::json!({ "id": "test-model", "providerID": "test" });
        let tricky = "echo \"x>\" && exit 3";
        let notice = |source: serde_json::Value, text: String, description: &str| {
            serde_json::json!({
                "metadata": source,
                "time": { "created": t0 + 50 },
                "text": text,
                "description": description
            })
        };
        let mut fx = DbFixture::new(&V2_TABLES);
        fx.v2_session("ses_main", None, Some("Jobs"), t0, t0 + 900);
        fx.v2_message(
            "ses_main",
            "msg_u1",
            0,
            "user",
            t0,
            serde_json::json!({ "time": { "created": t0 }, "text": "go" }),
        );
        fx.v2_message("ses_main", "msg_a1", 1, "assistant", t0 + 10, serde_json::json!({
            "time": { "created": t0 + 10, "completed": t0 + 20 },
            "agent": "build",
            "model": model,
            "content": [
                {
                    "type": "tool",
                    "id": "call_sh",
                    "name": "shell",
                    "state": {
                        "status": "completed",
                        "input": { "command": tricky, "background": true },
                        "content": [{ "type": "text", "text": "Command moved to the background (shell ID: sh_1)." }],
                        "metadata": { "status": "running", "truncated": false, "shellID": "sh_1" }
                    }
                },
                {
                    "type": "tool",
                    "id": "call_img",
                    "name": "generate_image",
                    "state": {
                        "status": "completed",
                        "input": { "prompt": "a red square" },
                        "content": [{ "type": "text", "text": "Image job image_1 started in the background with fake/img-model." }],
                        "metadata": { "path": "/tmp/images/image_1", "model": "fake/img-model", "jobID": "image_1", "truncated": false }
                    }
                },
                {
                    "type": "tool",
                    "id": "call_vid",
                    "name": "generate_video",
                    "state": {
                        "status": "completed",
                        "input": { "prompt": "a red square, spinning" },
                        "content": [{ "type": "text", "text": "Video job video_1 started in the background with fake/vid-model." }],
                        "metadata": { "path": "/tmp/videos/video_1", "model": "fake/vid-model", "jobID": "video_1", "truncated": false }
                    }
                }
            ]
        }));
        fx.v2_message(
            "ses_main",
            "msg_n1",
            2,
            "synthetic",
            t0 + 50,
            notice(
                serde_json::json!({ "source": "shell", "shellID": "sh_1", "jobID": "sh_1", "state": "completed", "truncated": false, "exit": 3 }),
                format!("<background-result kind=\"shell\" id=\"sh_1\" state=\"completed\" command=\"{tricky}\">\noops\n\nExit code: 3\n</background-result>"),
                tricky,
            ),
        );
        fx.v2_message(
            "ses_main",
            "msg_n2",
            3,
            "synthetic",
            t0 + 51,
            notice(
                serde_json::json!({ "source": "generate_image", "jobID": "image_1", "state": "error", "path": "/tmp/images/image_1" }),
                "<background-result kind=\"image\" id=\"image_1\" state=\"error\">\nImage request failed for /tmp/images/image_1: fake/img-model has no image API opencode can call\n</background-result>".to_string(),
                "Image generation",
            ),
        );
        fx.v2_message(
            "ses_main",
            "msg_n3",
            4,
            "synthetic",
            t0 + 52,
            notice(
                serde_json::json!({ "source": "generate_video", "jobID": "video_1", "state": "completed", "path": "/tmp/videos/video_1" }),
                "<background-result kind=\"video\" id=\"video_1\" state=\"completed\">\nSaved video: /tmp/videos/video_1.mp4\n</background-result>".to_string(),
                "Video generation",
            ),
        );
        let (_dir, parser) = fx.build();

        let detail = parser.get_conversation("ses_main").expect("detail");
        let result = |id: &str| {
            detail
                .turns
                .iter()
                .flat_map(|t| &t.blocks)
                .find_map(|block| match block {
                    ContentBlock::ToolResult {
                        tool_use_id: Some(use_id),
                        output_preview,
                        is_error,
                        exit_code,
                        ..
                    } if use_id == id => Some((
                        output_preview.clone().unwrap_or_default(),
                        *is_error,
                        *exit_code,
                    )),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no result for {id}"))
        };
        assert_eq!(
            result("call_sh"),
            ("oops\n\nExit code: 3".to_string(), false, Some(3))
        );
        assert_eq!(
            result("call_img"),
            (
                "Image request failed for /tmp/images/image_1: fake/img-model has no image API opencode can call".to_string(),
                true,
                None
            )
        );
        assert_eq!(
            result("call_vid"),
            (
                "Saved video: /tmp/videos/video_1.mp4".to_string(),
                false,
                None
            )
        );
        assert_eq!(detail.turns.len(), 2);
    }

    /// 2.4.2 offers `generate_image` and `generate_video` only inside Code
    /// Mode, so a job starts from an `execute` call that names the tool in
    /// `metadata.toolCalls` and carries the job's id only in the result text
    /// the script returns. The image call and its notice are the ones 2.4.2
    /// stored live (ids and paths shortened); the video's text is its
    /// source's (`core/src/tool/plugin/video-generate.ts`).
    #[test]
    fn jobs_a_code_mode_script_started_report_their_end_on_the_script() {
        use crate::parsers::AgentParser;

        let t0: i64 = 1_795_853_851_000;
        let model = serde_json::json!({ "id": "test-model", "providerID": "fake" });
        let image_started = "Image job image_1 started in the background with fake/img-model. It will be saved as /tmp/images/image_s1 with the extension of its real format (.png, .jpg, .webp or .gif); the notice gives the exact path.\nYou will be notified automatically when it finishes or fails.";
        let video_started = "Video job video_1 started in the background with fake/vid-model. It will be saved to /tmp/videos/video_1.mp4; if the model returns more than one video, the others are saved next to it with -1, -2, … added to the name.";
        let execute = |id: &str, code: &str, tools: &[&str], text: &str| {
            serde_json::json!({
                "type": "tool",
                "id": id,
                "name": "execute",
                "executed": false,
                "state": {
                    "status": "completed",
                    "input": { "code": code },
                    "content": [{ "type": "text", "text": text }],
                    "metadata": {
                        "toolCalls": tools
                            .iter()
                            .map(|tool| serde_json::json!({ "tool": tool, "status": "completed", "input": { "prompt": "a red square" } }))
                            .collect::<Vec<_>>(),
                        "truncated": false
                    }
                }
            })
        };
        let notice = |source: &str, job: &str, state: &str, kind: &str, body: &str| {
            serde_json::json!({
                "metadata": { "source": source, "jobID": job, "state": state, "path": "/tmp/x" },
                "time": { "created": t0 + 50 },
                "text": format!("<background-result kind=\"{kind}\" id=\"{job}\" state=\"{state}\">\n{body}\n</background-result>"),
                "description": "Image generation"
            })
        };
        let mut fx = DbFixture::new(&V2_TABLES);
        fx.v2_session("ses_main", None, Some("Jobs"), t0, t0 + 900);
        fx.v2_message(
            "ses_main",
            "msg_u1",
            0,
            "user",
            t0,
            serde_json::json!({ "time": { "created": t0 }, "text": "make an image and a video" }),
        );
        fx.v2_message("ses_main", "msg_a1", 1, "assistant", t0 + 10, serde_json::json!({
            "time": { "created": t0 + 10, "completed": t0 + 20 },
            "agent": "build",
            "model": model,
            "content": [
                execute(
                    "call_both",
                    "const a = await tools.generate_image({ prompt: 'a red square' });\nconst b = await tools.generate_video({ prompt: 'a red square' });\nreturn a + '\\n' + b",
                    &["generate_image", "generate_video"],
                    &format!("{image_started}\n{video_started}"),
                ),
                // The script dropped the tool's text: nothing links its job.
                execute(
                    "call_quiet",
                    "await tools.generate_image({ prompt: 'a red square' });\nreturn 'ok'",
                    &["generate_image"],
                    "ok",
                ),
                // Text that reads like a start, from a script that started none.
                execute(
                    "call_echo",
                    "return 'Image job image_1 started in the background'",
                    &[],
                    "Image job image_1 started in the background",
                ),
                {
                    "type": "tool",
                    "id": "call_kid",
                    "name": "subagent",
                    "state": {
                        "status": "completed",
                        "input": { "agent": "general", "description": "Kid", "prompt": "make one too" },
                        "content": [{ "type": "text", "text": "<background-result kind=\"subagent\" sessionID=\"ses_kid\" state=\"completed\">\nkid done\n</background-result>" }],
                        "metadata": { "sessionID": "ses_kid", "status": "completed" }
                    }
                },
            ]
        }));
        // The sub-agent runs the same script in its own session, where its
        // jobs' notices land too; its card's calls are cut to 500 characters.
        fx.v2_session("ses_kid", Some("ses_main"), Some("Kid"), t0 + 300, t0 + 400);
        fx.v2_message("ses_kid", "msg_k1", 0, "assistant", t0 + 310, serde_json::json!({
            "time": { "created": t0 + 310, "completed": t0 + 320 },
            "agent": "general",
            "model": model,
            "content": [execute(
                "call_kid_both",
                "const a = await tools.generate_image({ prompt: 'a red square' });\nconst b = await tools.generate_video({ prompt: 'a red square' });\nreturn a + '\\n' + b",
                &["generate_image", "generate_video"],
                &format!("{}\n{video_started}", image_started.replace("image_1", "image_k")),
            )]
        }));
        fx.v2_message(
            "ses_kid",
            "msg_k2",
            1,
            "synthetic",
            t0 + 330,
            notice(
                "generate_image",
                "image_k",
                "completed",
                "image",
                "Image request finished. Saved image: /tmp/images/image_k.png (fake/img-model).",
            ),
        );
        fx.v2_message(
            "ses_main",
            "msg_n1",
            2,
            "synthetic",
            t0 + 50,
            notice(
                "generate_image",
                "image_1",
                "error",
                "image",
                "Image request failed for /tmp/images/image_s1: fake/img-model has no image API opencode can call",
            ),
        );
        fx.v2_message(
            "ses_main",
            "msg_n2",
            3,
            "synthetic",
            t0 + 51,
            notice(
                "generate_video",
                "video_1",
                "completed",
                "video",
                "Saved video: /tmp/videos/video_1.mp4",
            ),
        );
        let (_dir, parser) = fx.build();

        let detail = parser.get_conversation("ses_main").expect("detail");
        let blocks: Vec<&ContentBlock> = detail.turns.iter().flat_map(|t| &t.blocks).collect();
        let result = |id: &str| {
            blocks
                .iter()
                .find_map(|block| match block {
                    ContentBlock::ToolResult {
                        tool_use_id: Some(use_id),
                        output_preview,
                        is_error,
                        ..
                    } if use_id == id => {
                        Some((output_preview.clone().unwrap_or_default(), *is_error))
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no result for {id}"))
        };
        // How the jobs ended comes first, in the order they started, then the
        // script's own result.
        assert_eq!(
            result("call_both"),
            (
                format!(
                    "Image request failed for /tmp/images/image_s1: fake/img-model has no image API opencode can call\n\nSaved video: /tmp/videos/video_1.mp4\n\n{image_started}\n{video_started}"
                ),
                true
            )
        );
        // The sub-agent's script, as its card lists it: the image job ended
        // (the video's notice never came), and the cut keeps that.
        let kid_calls = blocks
            .iter()
            .find_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id: Some(use_id),
                    agent_stats: Some(stats),
                    ..
                } if use_id == "call_kid" => Some(stats.tool_calls.clone()),
                _ => None,
            })
            .expect("the sub-agent's calls");
        assert_eq!(kid_calls.len(), 1);
        let kid = kid_calls[0].output_preview.clone().unwrap_or_default();
        assert!(
            kid.starts_with(
                "Image request finished. Saved image: /tmp/images/image_k.png (fake/img-model).\n\nImage job image_k started"
            ),
            "{kid}"
        );
        assert!(!kid_calls[0].is_error);
        assert_eq!(result("call_quiet"), ("ok".to_string(), false));
        assert_eq!(
            result("call_echo"),
            (
                "Image job image_1 started in the background".to_string(),
                false
            )
        );
        assert_eq!(detail.turns.len(), 2);
    }

    /// 2.5.0 keeps each Code Mode call's own metadata on its `toolCalls` row,
    /// so a job is linked from the row even when the script returned other
    /// text; a job the text names too is listed once, and a 2.4.x row (no
    /// metadata) still links only through the text.
    #[test]
    fn code_mode_jobs_link_from_the_call_rows_metadata() {
        // The row as OpenCode 2.5.1 stored it, from a script that returned "ok".
        let state = serde_json::json!({
            "status": "completed",
            "input": { "code": "await tools.generate_image({ prompt: 'a red square' });\nreturn 'ok'" },
            "output": "ok",
            "metadata": { "toolCalls": [{
                "tool": "generate_image",
                "status": "completed",
                "input": { "prompt": "a red square" },
                "metadata": {
                    "jobID": "image_262e9a3e8002S13qboQ04bsVt5",
                    "model": "fake/img-model",
                    "path": "/tmp/images/image_262e9a3e8002S13qboQ04bsVt5"
                }
            }] }
        });
        assert_eq!(
            super::code_mode_background_jobs(Some(&state)),
            vec!["image:image_262e9a3e8002S13qboQ04bsVt5".to_string()]
        );
        let mut returned = state.clone();
        returned["output"] = serde_json::json!(
            "Image job image_262e9a3e8002S13qboQ04bsVt5 started in the background with fake/img-model."
        );
        assert_eq!(
            super::code_mode_background_jobs(Some(&returned)),
            vec!["image:image_262e9a3e8002S13qboQ04bsVt5".to_string()]
        );
        let mut old = state.clone();
        old["metadata"]["toolCalls"][0]
            .as_object_mut()
            .unwrap()
            .remove("metadata");
        assert!(super::code_mode_background_jobs(Some(&old)).is_empty());
    }

    /// A sub-agent's report comes out of 2.4.0's `<background-result
    /// kind="subagent">` as out of 2.x's `<subagent>`, even when the launch's
    /// description (an attribute of the tag) holds a `>`.
    #[test]
    fn sub_agent_reports_come_out_of_either_wrapper() {
        assert_eq!(
            super::extract_subagent_result(
                "<background-result kind=\"subagent\" sessionID=\"ses_1\" state=\"completed\" description=\"Probe child task\">\nChild report: hello.txt read.\n</background-result>"
            ),
            "Child report: hello.txt read."
        );
        assert_eq!(
            super::extract_subagent_result(
                "<background-result kind=\"subagent\" sessionID=\"ses_1\" state=\"completed\" description=\"a -> b\">\nmoved\n</background-result>"
            ),
            "moved"
        );
        assert_eq!(
            super::extract_subagent_result(
                "<subagent sessionID=\"ses_1\" state=\"completed\" description=\"a -> b\">\nmoved\n</subagent>"
            ),
            "moved"
        );
        // Another kind's notice is not a report.
        let shell = "<background-result kind=\"shell\" id=\"sh_1\" state=\"completed\" command=\"ls\">\nx\n</background-result>";
        assert_eq!(super::extract_subagent_result(shell), shell);
    }

    /// Only a background job's notice is keyed: a command the user ran gets a
    /// `shell` notice without a `jobID`, and a sub-agent's has its own reader.
    #[test]
    fn background_job_notice_keys() {
        let key = |metadata: serde_json::Value| {
            super::background_job_notice_key(&serde_json::json!({ "metadata": metadata }))
        };
        assert_eq!(
            key(serde_json::json!({ "source": "shell", "shellID": "sh_1", "jobID": "sh_1" })),
            Some("shell:sh_1".to_string())
        );
        assert_eq!(
            key(serde_json::json!({ "source": "experimental_image_generate", "jobID": "image_1" })),
            Some("image:image_1".to_string())
        );
        assert_eq!(
            key(serde_json::json!({ "source": "generate_image", "jobID": "image_1" })),
            Some("image:image_1".to_string())
        );
        assert_eq!(
            key(serde_json::json!({ "source": "generate_video", "jobID": "video_1" })),
            Some("video:video_1".to_string())
        );
        assert_eq!(
            key(serde_json::json!({ "source": "shell", "shellID": "sh_u" })),
            None
        );
        assert_eq!(
            key(serde_json::json!({ "source": "subagent", "childID": "ses_1", "jobID": "j" })),
            None
        );
        // A notice in another form keeps its text whole.
        assert_eq!(
            super::background_job_notice_text(&serde_json::json!({
                "metadata": { "source": "shell", "shellID": "sh_1", "jobID": "sh_1", "state": "completed" },
                "text": "<shell id=\"sh_other\">\nout\n</shell>",
                "description": "echo"
            })),
            Some("<shell id=\"sh_other\">\nout\n</shell>".to_string())
        );
    }

    /// Parts come first and an inline `content` array the message still carries
    /// follows them, as OpenCode 2.2.6's `withParts` reads it; a message with no
    /// `content` (or a non-array one) gets the parts alone; no rows, no change.
    /// A row, or one tool part of it, reads alone as in its session: what the
    /// live driver counts on.
    #[test]
    fn a_row_makes_its_items_alone_and_a_call_reports_what_its_work_became() {
        use crate::item_ids::opencode::StoredRow;
        use codeg_protocol::agent::ItemStatus;
        use serde_json::json;

        let launch = json!({
            "type": "tool", "id": "call_1", "name": "subagent",
            "time": { "created": 20, "ran": 21, "completed": 22 },
            "state": {
                "status": "completed",
                "input": { "agent": "general", "description": "count", "prompt": "Count" },
                "content": [{ "type": "text", "text": "In the background" }],
                "metadata": { "sessionID": "ses_child", "status": "running" },
            },
        });
        let data = json!({
            "time": { "created": 10, "completed": 30 },
            "content": [
                { "type": "reasoning", "text": "" },
                { "type": "reasoning", "text": "hm" },
                { "type": "text", "text": " one " },
                { "type": "text", "text": "two" },
                launch,
            ],
            "error": { "type": "provider.auth", "message": "No key" },
        });
        let row = StoredRow {
            id: "msg_1",
            seq: 0,
            kind: "assistant",
            data: &data,
        };
        let mut notes = super::V2RowNotes::default();
        let items = |notes: &super::V2RowNotes| -> Vec<(String, ItemStatus)> {
            super::v2_row_items("s0", "ses_a", &row, notes)
                .into_iter()
                .map(|item| {
                    assert_eq!(item.turn_id, None);
                    let id = item.id.to_string();
                    let id = id.strip_prefix("s0:opencode:ses_a:").unwrap_or(&id);
                    (id.to_string(), item.status)
                })
                .collect()
        };
        let own = |status: ItemStatus| {
            vec![
                ("msg_1:reasoning:1".to_string(), ItemStatus::Completed),
                ("msg_1:text".to_string(), ItemStatus::Completed),
                ("tool:call_1".to_string(), ItemStatus::Completed),
                ("tool:call_1:subagent".to_string(), status),
            ]
        };
        let failure = ("msg_1:error".to_string(), ItemStatus::Completed);
        let mut expected = own(ItemStatus::InProgress);
        expected.push(failure.clone());
        assert_eq!(items(&notes), expected);

        // Its sub-agent made a call and reported back.
        let call = json!({
            "type": "tool", "id": "call_2", "name": "shell",
            "state": {
                "status": "completed", "input": { "command": "ls" },
                "content": [{ "type": "text", "text": "a.txt" }], "metadata": { "exit": 0 },
            },
        });
        let call = super::v2_child_call(&call, &notes).unwrap();
        notes
            .child_calls(super::v2_launched_session(&launch).unwrap())
            .push(call);
        let ended = notes.take_notice(&json!({
            "text": "3",
            "metadata": { "source": "subagent", "childID": "ses_child", "state": "completed" },
        }));
        assert_eq!(super::v2_background_work(&launch), Vec::from_iter(ended));
        let mut expected = own(ItemStatus::Completed);
        let child = "tool:call_1:child:tool:0".to_string();
        expected.extend([(child, ItemStatus::Completed), failure]);
        assert_eq!(items(&notes), expected);
        assert!(
            super::v2_child_call(&launch, &notes).is_none(),
            "a sub-agent's own launches aren't shown"
        );
    }

    #[test]
    fn session_parts_come_before_the_inline_content() {
        let part = serde_json::json!({ "type": "text", "text": "from the part" });
        let inline = serde_json::json!({ "type": "text", "text": "inline" });

        let mut with_content = serde_json::json!({ "content": [inline.clone()] });
        super::splice_v2_parts(&mut with_content, Some(vec![part.clone()]));
        assert_eq!(
            with_content["content"],
            serde_json::json!([part.clone(), inline.clone()])
        );

        let mut empty_content = serde_json::json!({ "content": [] });
        super::splice_v2_parts(&mut empty_content, Some(vec![part.clone()]));
        assert_eq!(empty_content["content"], serde_json::json!([part.clone()]));

        let mut without_content = serde_json::json!({ "error": { "type": "aborted" } });
        super::splice_v2_parts(&mut without_content, Some(vec![part.clone()]));
        assert_eq!(
            without_content,
            serde_json::json!({ "error": { "type": "aborted" }, "content": [part.clone()] })
        );

        let mut null_content = serde_json::json!({ "content": null });
        super::splice_v2_parts(&mut null_content, Some(vec![part.clone()]));
        assert_eq!(null_content["content"], serde_json::json!([part]));

        let mut untouched = serde_json::json!({ "content": [inline] });
        super::splice_v2_parts(&mut untouched, None);
        assert_eq!(untouched["content"][0]["text"], "inline");
    }

    /// History the 1.x migration carried into `session_message` keeps its 1.x
    /// tool calls verbatim — `task`, `bash`, camelCase inputs — wrapped in the
    /// 2.x tool shape. Shapes as a real migrated database holds them.
    #[test]
    fn a_migrated_task_call_keeps_its_sub_agent_rows() {
        use crate::parsers::AgentParser;

        let mut fx = DbFixture::new(&V2_TABLES);
        fx.v2_session("ses_parent", None, Some("Delegate a search"), 1_000, 40_000);
        fx.v2_session(
            "ses_kid",
            Some("ses_parent"),
            Some("Search docs"),
            1_100,
            30_000,
        );
        fx.v2_message(
            "ses_parent",
            "msg_p1",
            0,
            "user",
            1_000,
            serde_json::json!({
                "time": { "created": 1_000 },
                "text": "delegate it"
            }),
        );
        fx.v2_message("ses_parent", "msg_p2", 1, "assistant", 1_050, serde_json::json!({
            "time": { "created": 1_050, "completed": 31_000 },
            "agent": "build",
            "model": { "id": "big-pickle", "providerID": "opencode", "variant": "default" },
            "content": [{
                "type": "tool",
                "id": "call_task",
                "name": "task",
                "state": {
                    "status": "completed",
                    "input": {
                        "description": "Search docs",
                        "prompt": "find it",
                        "subagent_type": "general"
                    },
                    "content": [{
                        "type": "text",
                        "text": "task_id: ses_kid (for resuming to continue this task if needed)\n\n<task_result>\nfound it\n</task_result>"
                    }],
                    "metadata": {
                        "sessionId": "ses_kid",
                        "model": { "modelID": "big-pickle", "providerID": "opencode" },
                        "truncated": false
                    }
                },
                "time": { "created": 1_000, "completed": 29_805 }
            }]
        }));
        fx.v2_message(
            "ses_kid",
            "msg_k1",
            0,
            "assistant",
            1_200,
            serde_json::json!({
                "time": { "created": 1_200, "completed": 2_000 },
                "agent": "general",
                "model": { "id": "big-pickle", "providerID": "opencode" },
                "content": [
                    {
                        "type": "tool",
                        "id": "call_k1",
                        "name": "bash",
                        "state": {
                            "status": "completed",
                            "input": { "command": "ls", "description": "List files" },
                            "content": [{ "type": "text", "text": "a\nb" }],
                            "metadata": { "output": "a\nb", "exit": 0 }
                        },
                        "time": { "created": 1_300, "completed": 1_400 }
                    },
                    {
                        "type": "tool",
                        "id": "call_k2",
                        "name": "read",
                        "state": {
                            "status": "error",
                            "input": { "filePath": "/work/app/missing.md" },
                            "error": { "type": "tool.execution", "message": "File not found" }
                        },
                        "time": { "created": 1_500, "completed": 1_600 }
                    }
                ]
            }),
        );
        let (_dir, parser) = fx.build();

        let detail = parser.get_conversation("ses_parent").expect("detail");
        let blocks = &detail.turns[1].blocks;
        let (input, output, stats) = match blocks.as_slice() {
            [ContentBlock::ToolUse {
                tool_name,
                input_preview,
                ..
            }, ContentBlock::ToolResult {
                output_preview,
                agent_stats: Some(stats),
                ..
            }] if tool_name == "Agent" => (input_preview, output_preview, stats),
            other => panic!("expected an Agent card, got {other:?}"),
        };
        let input: serde_json::Value = serde_json::from_str(input.as_deref().unwrap()).unwrap();
        assert_eq!(input["subagent_type"], "general");
        assert_eq!(input["description"], "Search docs");
        assert_eq!(input["model"], "big-pickle");
        assert_eq!(output.as_deref(), Some("found it"));
        assert_eq!(stats.total_duration_ms, Some(28_805));

        let rows: Vec<(&str, bool)> = stats
            .tool_calls
            .iter()
            .map(|call| (call.tool_name.as_str(), call.is_error))
            .collect();
        assert_eq!(rows, [("bash", false), ("read", true)]);
        assert_eq!(
            stats.tool_calls[0].input_preview.as_deref(),
            Some(r#"{"command":"ls","description":"List files"}"#)
        );
        assert_eq!(
            stats.tool_calls[1].output_preview.as_deref(),
            Some("File not found")
        );
    }

    /// A database 2.x upgraded keeps both stores, with most sessions in each.
    /// Every session is listed once, from the copy written last; a copy
    /// neither side touched since the migration is read from the legacy
    /// tables, which the migrated copy is a lossy projection of.
    #[test]
    fn an_upgraded_database_reads_each_session_from_its_live_copy() {
        use crate::parsers::AgentParser;

        let mut fx = DbFixture::new(&[&LEGACY_TABLES[..], &V2_TABLES[..]].concat());
        let v2_text = |fx: &mut DbFixture, session: &str, seq: i64, created: i64, text: &str| {
            let (kind, data) = if seq % 2 == 0 {
                (
                    "user",
                    serde_json::json!({ "time": { "created": created }, "text": text }),
                )
            } else {
                (
                    "assistant",
                    serde_json::json!({
                        "time": { "created": created },
                        "model": { "id": "m2", "providerID": "p" },
                        "content": [{ "type": "text", "text": text }]
                    }),
                )
            };
            fx.v2_message(
                session,
                &format!("msg_{session}_{seq}"),
                seq,
                kind,
                created,
                data,
            );
        };

        // Untouched since the migration: the legacy copy is read.
        fx.legacy_session("ses_a", "Untouched (legacy copy)", 1_000, 2_000);
        fx.legacy_text("ses_a", "m_a1", "user", 1_000, "question");
        fx.legacy_text("ses_a", "m_a2", "assistant", 1_500, "answer from 1.x");
        fx.v2_session(
            "ses_a",
            None,
            Some("Untouched (migrated copy)"),
            1_000,
            2_000,
        );
        v2_text(&mut fx, "ses_a", 0, 1_000, "question");
        v2_text(&mut fx, "ses_a", 1, 1_500, "answer as migrated");

        // Continued in 2.x after the migration.
        fx.legacy_session("ses_b", "Before 2.x", 3_000, 4_000);
        fx.legacy_text("ses_b", "m_b1", "user", 3_000, "question");
        fx.v2_session("ses_b", None, Some("Continued in 2.x"), 3_000, 9_000);
        v2_text(&mut fx, "ses_b", 0, 3_000, "question");
        v2_text(&mut fx, "ses_b", 1, 8_500, "answer from 2.x");

        // Continued by a 1.x binary after the migration, which only writes
        // the legacy tables.
        fx.legacy_session("ses_c", "Continued in 1.x", 5_000, 9_500);
        fx.legacy_text("ses_c", "m_c1", "user", 5_000, "question");
        fx.legacy_text("ses_c", "m_c2", "assistant", 9_000, "later answer from 1.x");
        fx.v2_session("ses_c", None, Some("Stale migrated copy"), 5_000, 6_000);
        v2_text(&mut fx, "ses_c", 0, 5_000, "question");

        // A migrated copy that kept none of the conversation must not hide
        // the legacy one.
        fx.legacy_session("ses_d", "Only the legacy copy has messages", 6_000, 7_000);
        fx.legacy_text("ses_d", "m_d1", "user", 6_000, "question");
        fx.v2_session("ses_d", None, Some("Empty migrated copy"), 6_000, 7_000);

        // But a copy that is empty because 2.x emptied it since is the live
        // one, and an empty session is not listed.
        fx.legacy_session("ses_g", "Emptied in 2.x", 500, 600);
        fx.legacy_text("ses_g", "m_g1", "user", 500, "question");
        fx.v2_session("ses_g", None, Some("Emptied in 2.x"), 500, 9_900);

        // Only in one store.
        fx.legacy_session("ses_e", "Created by 1.x after the migration", 7_000, 7_500);
        fx.legacy_text("ses_e", "m_e1", "user", 7_000, "question");
        fx.v2_session("ses_f", None, Some("Created by 2.x"), 8_000, 8_500);
        v2_text(&mut fx, "ses_f", 0, 8_000, "question");
        let (_dir, parser) = fx.build();

        let listed = parser.list_conversations().expect("list");
        let titles: Vec<(&str, &str)> = listed
            .iter()
            .map(|s| (s.id.as_str(), s.title.as_deref().unwrap_or("")))
            .collect();
        assert_eq!(
            titles,
            [
                ("ses_f", "Created by 2.x"),
                ("ses_e", "Created by 1.x after the migration"),
                ("ses_d", "Only the legacy copy has messages"),
                ("ses_c", "Continued in 1.x"),
                ("ses_b", "Continued in 2.x"),
                ("ses_a", "Untouched (legacy copy)"),
            ]
        );

        let last_text = |id: &str| {
            let detail = parser.get_conversation(id).expect("detail");
            let last = detail.turns.last().expect("a turn");
            (
                detail.summary.title.clone().unwrap_or_default(),
                text_blocks(&last.blocks).join(""),
            )
        };
        assert_eq!(
            last_text("ses_a"),
            ("Untouched (legacy copy)".into(), "answer from 1.x".into())
        );
        assert_eq!(
            last_text("ses_b"),
            ("Continued in 2.x".into(), "answer from 2.x".into())
        );
        assert_eq!(
            last_text("ses_c"),
            ("Continued in 1.x".into(), "later answer from 1.x".into())
        );
        assert_eq!(last_text("ses_f").0, "Created by 2.x");
    }

    /// A legacy message row whose `data` is given whole, plus one text part.
    fn legacy_message(
        fx: &mut DbFixture,
        session: &str,
        id: &str,
        created: i64,
        data: serde_json::Value,
    ) {
        fx.exec(
            "INSERT INTO message (id, session_id, time_created, data) VALUES (?, ?, ?, ?)",
            [
                id.into(),
                session.into(),
                created.into(),
                data.to_string().into(),
            ],
        );
        let part = serde_json::json!({ "type": "text", "text": format!("text of {id}") });
        fx.exec(
            "INSERT INTO part (id, message_id, time_created, data) VALUES (?, ?, ?, ?)",
            [
                format!("prt_{id}").into(),
                id.into(),
                created.into(),
                part.to_string().into(),
            ],
        );
    }

    /// OpenCode's own models.dev cache, reduced to the models these tests use.
    /// Project config stays off: the fixture sessions' `/work/app` is a real
    /// path on the machine running the suite.
    fn catalog_sources(root: &std::path::Path) -> super::ModelLimitSources {
        let catalog = root.join("models.json");
        std::fs::write(
            &catalog,
            serde_json::json!({
                "opencode": { "models": {
                    "big-pickle": { "limit": { "context": 200000, "input": 160000, "output": 32000 } },
                    "small": { "limit": { "context": 32000, "output": 4096 } }
                } }
            })
            .to_string(),
        )
        .expect("write catalog");
        super::ModelLimitSources {
            catalog_file: Some(catalog),
            ..Default::default()
        }
    }

    /// The case a reopened session lost its gauge over: a model only
    /// OpenCode's catalog knows (OpenCode Zen's `big-pickle`), whose window the
    /// live view got from OpenCode's own `usage_update`.
    #[test]
    fn a_reopened_session_is_sized_like_opencode_sizes_it_live() {
        use crate::parsers::AgentParser;

        let t0: i64 = 1_790_612_421_000;
        let mut fx = DbFixture::new(&LEGACY_TABLES);
        fx.legacy_session("ses_zen", "Friendly greeting", t0, t0 + 9_000);
        fx.legacy_text("ses_zen", "msg_u1", "user", t0 + 10, "hi");
        legacy_message(
            &mut fx,
            "ses_zen",
            "msg_a1",
            t0 + 20,
            serde_json::json!({
                "role": "assistant",
                "time": { "created": t0 + 20, "completed": t0 + 90 },
                "providerID": "opencode",
                "modelID": "small",
                "tokens": { "input": 1000, "output": 50, "reasoning": 0, "cache": { "read": 0, "write": 0 } }
            }),
        );
        fx.legacy_text("ses_zen", "msg_u2", "user", t0 + 100, "and again");
        legacy_message(
            &mut fx,
            "ses_zen",
            "msg_a2",
            t0 + 110,
            serde_json::json!({
                "role": "assistant",
                "time": { "created": t0 + 110, "completed": t0 + 190 },
                "providerID": "opencode",
                "modelID": "big-pickle",
                "tokens": {
                    "total": 9348, "input": 7399, "output": 10, "reasoning": 0,
                    "cache": { "read": 1939, "write": 0 }
                }
            }),
        );
        let (dir, mut parser) = fx.build();

        // Nothing to look the window up in: `big-pickle` means nothing to the
        // name guess, so only the occupancy is known.
        let stats = parser
            .get_conversation("ses_zen")
            .expect("detail")
            .session_stats
            .expect("stats");
        assert_eq!(stats.context_window_max_tokens, None);
        // `input + cache.read + cache.write` of the latest reply: its output is
        // not resident in the window, and earlier replies are not added in.
        assert_eq!(stats.context_window_used_tokens, Some(9_338));

        parser.model_limits = catalog_sources(dir.path());
        let stats = parser
            .get_conversation("ses_zen")
            .expect("detail")
            .session_stats
            .expect("stats");
        // The latest reply's model decides, not the session's first.
        assert_eq!(stats.context_window_max_tokens, Some(200_000));
        assert_eq!(stats.context_window_used_tokens, Some(9_338));
        let percent = stats.context_window_usage_percent.expect("percent");
        assert!((percent - 4.669).abs() < 0.001, "percent was {percent}");
    }

    #[test]
    fn a_2x_session_is_sized_by_the_model_its_latest_reply_named() {
        use crate::parsers::AgentParser;

        let t0: i64 = 1_790_612_421_000;
        let mut fx = DbFixture::new(&V2_TABLES);
        fx.v2_session("ses_v2", None, Some("Sized"), t0, t0 + 9_000);
        fx.v2_message(
            "ses_v2",
            "msg_01",
            1,
            "user",
            t0 + 10,
            serde_json::json!({ "time": { "created": t0 + 10 }, "text": "hi" }),
        );
        fx.v2_message(
            "ses_v2",
            "msg_02",
            2,
            "assistant",
            t0 + 20,
            serde_json::json!({
                "time": { "created": t0 + 20, "completed": t0 + 90 },
                "model": { "id": "big-pickle", "providerID": "opencode", "variant": null },
                "tokens": { "input": 3000, "output": 400, "reasoning": 0, "cache": { "read": 1000, "write": 500 } },
                "content": [{ "type": "text", "text": "hello" }]
            }),
        );
        let (dir, mut parser) = fx.build();
        parser.model_limits = catalog_sources(dir.path());

        let stats = parser
            .get_conversation("ses_v2")
            .expect("detail")
            .session_stats
            .expect("stats");
        assert_eq!(stats.context_window_max_tokens, Some(200_000));
        assert_eq!(stats.context_window_used_tokens, Some(4_500));
    }

    fn v2_assistant(created: i64, input: u64, text: &str) -> serde_json::Value {
        serde_json::json!({
            "time": { "created": created, "completed": created + 5 },
            "model": { "id": "big-pickle", "providerID": "opencode", "variant": null },
            "tokens": { "input": input, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
            "content": [{ "type": "text", "text": text }]
        })
    }

    fn turn_input_total(detail: &crate::models::ConversationDetail) -> u64 {
        detail
            .turns
            .iter()
            .filter_map(|t| t.usage.as_ref())
            .map(|u| u.input_tokens)
            .sum()
    }

    /// A session's spend includes its sub-agents' child sessions (every
    /// generation) and its compactions' summary requests, none of which its
    /// own transcript carries.
    #[test]
    fn child_sessions_and_compactions_count_toward_the_session_that_ran_them() {
        use crate::parsers::AgentParser;

        let t0 = 1_793_110_000_000_i64;
        let mut fx = DbFixture::new(&V2_TABLES);
        fx.v2_session("ses_main", None, Some("main"), t0, t0 + 1_000);
        fx.v2_message(
            "ses_main",
            "m1",
            1,
            "user",
            t0 + 10,
            serde_json::json!({ "time": { "created": t0 + 10 }, "text": "go" }),
        );
        fx.v2_message(
            "ses_main",
            "m2",
            2,
            "assistant",
            t0 + 20,
            v2_assistant(t0 + 20, 1_000, "delegating"),
        );
        fx.v2_message("ses_main", "m3", 3, "compaction", t0 + 60, serde_json::json!({
            "time": { "created": t0 + 60 }, "auto": true,
            "tokens": { "input": 300, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } }
        }));
        fx.v2_session(
            "ses_child",
            Some("ses_main"),
            Some("child"),
            t0 + 25,
            t0 + 50,
        );
        fx.v2_message(
            "ses_child",
            "c1",
            1,
            "assistant",
            t0 + 30,
            v2_assistant(t0 + 30, 200, "child work"),
        );
        fx.v2_session(
            "ses_grand",
            Some("ses_child"),
            Some("grandchild"),
            t0 + 35,
            t0 + 45,
        );
        fx.v2_message(
            "ses_grand",
            "g1",
            1,
            "assistant",
            t0 + 40,
            v2_assistant(t0 + 40, 30, "grand work"),
        );
        // Somebody else's child adds nothing here.
        fx.v2_session("ses_other", None, Some("other"), t0, t0 + 1);
        fx.v2_session(
            "ses_stray",
            Some("ses_other"),
            Some("stray"),
            t0 + 2,
            t0 + 3,
        );
        fx.v2_message(
            "ses_stray",
            "s1",
            1,
            "assistant",
            t0 + 2,
            v2_assistant(t0 + 2, 9_000, "x"),
        );
        let (_dir, parser) = fx.build();

        let detail = parser.get_conversation("ses_main").expect("detail");
        assert_eq!(turn_input_total(&detail), 1_000 + 300 + 200 + 30);
    }

    /// A child migrated to OpenCode 2 and continued there: the migration kept
    /// every id but folded its 1.x summary into a compaction WITHOUT tokens,
    /// so each message counts once across both copies, the summary from the
    /// 1.x twin. The parent's own migrated compaction is read the same way.
    #[test]
    fn a_migrated_child_counts_each_message_once_across_both_stores() {
        use crate::parsers::AgentParser;

        let t0 = 1_793_110_000_000_i64;
        let mut tables: Vec<&str> = LEGACY_TABLES.to_vec();
        tables.extend(V2_TABLES);
        let mut fx = DbFixture::new(&tables);
        let tokens = |input: u64| serde_json::json!({ "input": input, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } });
        let legacy =
            |fx: &mut DbFixture, session: &str, id: &str, at: i64, extra: serde_json::Value| {
                let mut data =
                    serde_json::json!({ "role": "assistant", "time": { "created": at } });
                for (key, value) in extra.as_object().expect("object") {
                    data[key] = value.clone();
                }
                fx.exec(
                    "INSERT INTO message (id, session_id, time_created, data) VALUES (?, ?, ?, ?)",
                    [
                        id.into(),
                        session.into(),
                        at.into(),
                        data.to_string().into(),
                    ],
                );
            };
        // The parent, migrated: its 1.x summary carries tokens, the v2 twin not.
        fx.v2_session("ses_main", None, Some("main"), t0, t0 + 1_000);
        fx.v2_message(
            "ses_main",
            "m1",
            1,
            "user",
            t0 + 10,
            serde_json::json!({ "time": { "created": t0 + 10 }, "text": "go" }),
        );
        fx.v2_message(
            "ses_main",
            "m2",
            2,
            "assistant",
            t0 + 20,
            v2_assistant(t0 + 20, 1_000, "delegating"),
        );
        fx.v2_message("ses_main", "ms", 3, "compaction", t0 + 60, serde_json::json!({
            "time": { "created": t0 + 60 }, "status": "completed", "reason": "auto", "summary": "so far"
        }));
        legacy(
            &mut fx,
            "ses_main",
            "ms",
            t0 + 60,
            serde_json::json!({ "summary": true, "tokens": tokens(70) }),
        );
        // The child, in both stores.
        fx.exec(
            "INSERT INTO session (id, parent_id, directory, title, time_created, time_updated) \
             VALUES ('ses_child', 'ses_main', '/work/app', 'child', ?, ?)",
            [(t0 + 25).into(), (t0 + 50).into()],
        );
        fx.v2_session(
            "ses_child",
            Some("ses_main"),
            Some("child"),
            t0 + 25,
            t0 + 900,
        );
        legacy(
            &mut fx,
            "ses_child",
            "c1",
            t0 + 30,
            serde_json::json!({ "tokens": tokens(100) }),
        );
        legacy(
            &mut fx,
            "ses_child",
            "cs",
            t0 + 40,
            serde_json::json!({ "summary": true, "tokens": tokens(200) }),
        );
        fx.v2_message(
            "ses_child",
            "c1",
            1,
            "assistant",
            t0 + 30,
            v2_assistant(t0 + 30, 100, "child work"),
        );
        fx.v2_message("ses_child", "cs", 2, "compaction", t0 + 40, serde_json::json!({
            "time": { "created": t0 + 40 }, "status": "completed", "reason": "auto", "summary": "child so far"
        }));
        fx.v2_message(
            "ses_child",
            "c2",
            3,
            "assistant",
            t0 + 800,
            v2_assistant(t0 + 800, 250, "more"),
        );
        let (_dir, parser) = fx.build();

        let detail = parser.get_conversation("ses_main").expect("detail");
        assert_eq!(turn_input_total(&detail), 1_000 + 70 + 100 + 200 + 250);
    }

    /// A child only the 1.x tables hold still counts toward a parent read
    /// from OpenCode 2's.
    #[test]
    fn a_child_left_in_the_legacy_store_still_counts() {
        use crate::parsers::AgentParser;

        let t0 = 1_793_110_000_000_i64;
        let mut tables: Vec<&str> = LEGACY_TABLES.to_vec();
        tables.extend(V2_TABLES);
        let mut fx = DbFixture::new(&tables);
        fx.v2_session("ses_main", None, Some("main"), t0, t0 + 1_000);
        fx.v2_message(
            "ses_main",
            "m1",
            1,
            "user",
            t0 + 10,
            serde_json::json!({ "time": { "created": t0 + 10 }, "text": "go" }),
        );
        fx.v2_message(
            "ses_main",
            "m2",
            2,
            "assistant",
            t0 + 20,
            v2_assistant(t0 + 20, 1_000, "delegating"),
        );
        fx.exec(
            "INSERT INTO session (id, parent_id, directory, title, time_created, time_updated) \
             VALUES ('ses_old_child', 'ses_main', '/work/app', 'child', ?, ?)",
            [(t0 + 25).into(), (t0 + 50).into()],
        );
        fx.exec(
            "INSERT INTO message (id, session_id, time_created, data) VALUES ('c1', 'ses_old_child', ?, ?)",
            [
                (t0 + 30).into(),
                serde_json::json!({
                    "role": "assistant", "time": { "created": t0 + 30 },
                    "tokens": { "input": 250, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } }
                })
                .to_string()
                .into(),
            ],
        );
        let (_dir, parser) = fx.build();

        let detail = parser.get_conversation("ses_main").expect("detail");
        assert_eq!(turn_input_total(&detail), 1_000 + 250);
    }

    /// A fork clones its source's messages, tokens and creation times
    /// included, into a session with no parent link: what predates the fork
    /// renders but is the source's spend.
    #[test]
    fn a_fork_is_not_billed_for_the_messages_it_cloned() {
        use crate::parsers::AgentParser;

        let t0 = 1_793_110_000_000_i64;
        let mut fx = DbFixture::new(&V2_TABLES);
        fx.v2_session("ses_src", None, Some("Greeting"), t0, t0 + 100);
        fx.v2_message(
            "ses_src",
            "a1",
            1,
            "user",
            t0 + 10,
            serde_json::json!({ "time": { "created": t0 + 10 }, "text": "hi" }),
        );
        fx.v2_message(
            "ses_src",
            "a2",
            2,
            "assistant",
            t0 + 20,
            v2_assistant(t0 + 20, 10_000, "hello"),
        );
        fx.v2_session(
            "ses_fork",
            None,
            Some("Greeting (fork #1)"),
            t0 + 30_000,
            t0 + 40_000,
        );
        fx.v2_message(
            "ses_fork",
            "b1",
            1,
            "user",
            t0 + 10,
            serde_json::json!({ "time": { "created": t0 + 10 }, "text": "hi" }),
        );
        fx.v2_message(
            "ses_fork",
            "b2",
            2,
            "assistant",
            t0 + 20,
            v2_assistant(t0 + 20, 10_000, "hello"),
        );
        fx.v2_message(
            "ses_fork",
            "b3",
            3,
            "user",
            t0 + 31_000,
            serde_json::json!({ "time": { "created": t0 + 31_000 }, "text": "and?" }),
        );
        fx.v2_message(
            "ses_fork",
            "b4",
            4,
            "assistant",
            t0 + 32_000,
            v2_assistant(t0 + 32_000, 500, "more"),
        );
        // A compaction the source ran, copied along; and one the fork ran.
        let compaction = |created: i64, input: u64| {
            serde_json::json!({
                "time": { "created": created }, "status": "completed", "reason": "auto",
                "summary": "so far",
                "tokens": { "input": input, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } }
            })
        };
        fx.v2_message(
            "ses_fork",
            "b0",
            0,
            "compaction",
            t0 + 5,
            compaction(t0 + 5, 7_000),
        );
        fx.v2_message(
            "ses_fork",
            "b5",
            5,
            "compaction",
            t0 + 33_000,
            compaction(t0 + 33_000, 60),
        );
        let (_dir, parser) = fx.build();

        let forked = parser.get_conversation("ses_fork").expect("fork");
        assert_eq!(turn_input_total(&forked), 500 + 60);
        assert!(
            forked.turns.iter().any(|t| t
                .blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::Text { text } if text == "hello"))),
            "the cloned history still renders"
        );
        let source = parser.get_conversation("ses_src").expect("source");
        assert_eq!(turn_input_total(&source), 10_000);
    }

    /// A custom provider's window lives only in the config it was declared
    /// in, and a project's config is found from the session's own directory.
    #[test]
    fn a_custom_model_is_sized_by_the_config_of_the_sessions_project() {
        use crate::parsers::AgentParser;

        let t0: i64 = 1_790_612_421_000;
        let project = tempfile::tempdir().expect("project dir");
        std::fs::create_dir(project.path().join(".git")).expect("git dir");
        std::fs::write(
            project.path().join("opencode.jsonc"),
            r#"{
                // Declared by the project, not by the catalog.
                "provider": { "X": { "models": { "xx": { "limit": { "context": 32768, }, }, }, }, },
            }"#,
        )
        .expect("project config");

        let mut fx = DbFixture::new(&LEGACY_TABLES);
        fx.exec(
            "INSERT INTO session (id, directory, title, time_created, time_updated) \
             VALUES (?, ?, 'Custom', ?, ?)",
            [
                "ses_custom".into(),
                project.path().to_string_lossy().into_owned().into(),
                t0.into(),
                (t0 + 9_000).into(),
            ],
        );
        fx.legacy_text("ses_custom", "msg_u1", "user", t0 + 10, "hi");
        legacy_message(
            &mut fx,
            "ses_custom",
            "msg_a1",
            t0 + 20,
            serde_json::json!({
                "role": "assistant",
                "time": { "created": t0 + 20, "completed": t0 + 90 },
                "providerID": "X",
                "modelID": "xx",
                "tokens": { "input": 2000, "output": 30, "reasoning": 0, "cache": { "read": 0, "write": 0 } }
            }),
        );
        let (dir, mut parser) = fx.build();
        parser.model_limits = super::ModelLimitSources {
            project_config: true,
            walk_boundary: Some(project.path().to_path_buf()),
            ..catalog_sources(dir.path())
        };

        let stats = parser
            .get_conversation("ses_custom")
            .expect("detail")
            .session_stats
            .expect("stats");
        assert_eq!(stats.context_window_max_tokens, Some(32_768));
        assert_eq!(stats.context_window_used_tokens, Some(2_000));
    }

    /// #948: built with an agent's launch env, the parser reads where THAT
    /// env puts the agent's files, not where codeg's own environment does —
    /// by OpenCode 2's rules, where `$OPENCODE_CONFIG_DIR` replaces the XDG
    /// config directory instead of adding to it.
    #[test]
    fn for_env_reads_the_store_and_config_of_the_launch_env() {
        let env = crate::parsers::AgentEnv::with_overrides(&[
            ("XDG_DATA_HOME", "/relocated/data"),
            ("XDG_CONFIG_HOME", "/relocated/config"),
            ("XDG_CACHE_HOME", "/relocated/cache"),
            ("OPENCODE_CONFIG", "/relocated/opencode.json"),
            ("OPENCODE_CONFIG_DIR", "/relocated/opencode-dir"),
            ("OPENCODE_CONFIG_CONTENT", r#"{"providers":{}}"#),
            ("OPENCODE_CONFIG_PROJECT_DISABLE", ""),
            ("OPENCODE_DISABLE_PROJECT_CONFIG", "1"),
            ("OPENCODE_MODELS_PATH", ""),
            ("OPENCODE_MODELS_URL", "https://mirror.example"),
            ("OPENCODE_DB", ""),
        ]);
        let parser = super::OpenCodeParser::for_env(&env);
        assert_eq!(
            parser.db_path,
            Some(
                PathBuf::from("/relocated/data")
                    .join("opencode")
                    .join("opencode.db")
            )
        );
        let limits = &parser.model_limits;
        assert_eq!(
            limits.config_dir,
            Some(PathBuf::from("/relocated/opencode-dir"))
        );
        assert_eq!(
            limits.config_file,
            Some(PathBuf::from("/relocated/opencode.json"))
        );
        assert_eq!(
            limits.config_content.as_deref(),
            Some(r#"{"providers":{}}"#)
        );
        assert!(!limits.project_config);
        assert_eq!(limits.catalog_file, None);
        assert!(limits.database_catalog);
        assert_eq!(limits.models_url.as_deref(), Some("https://mirror.example"));
        assert_eq!(
            limits.legacy_catalog_file,
            Some(
                PathBuf::from("/relocated/cache")
                    .join("opencode")
                    .join("models.json")
            )
        );

        // Without `$OPENCODE_CONFIG_DIR` the global directory is the XDG one,
        // and the newer project flag wins over the older whenever it is set.
        let env = crate::parsers::AgentEnv::with_overrides(&[
            ("XDG_CONFIG_HOME", "/relocated/config"),
            ("OPENCODE_CONFIG_DIR", ""),
            ("OPENCODE_CONFIG_PROJECT_DISABLE", "0"),
            ("OPENCODE_DISABLE_PROJECT_CONFIG", "true"),
        ]);
        let limits = super::ModelLimitSources::for_env(&env);
        assert_eq!(
            limits.config_dir,
            Some(PathBuf::from("/relocated/config").join("opencode"))
        );
        assert!(limits.project_config);
    }

    /// `$OPENCODE_DB` moves OpenCode's database, and the history goes with it:
    /// an absolute path as given, a relative one inside the data dir, and
    /// `:memory:` — nothing on disk — as no history at all
    /// (`cli/src/database-path.ts`, 2.2.0).
    #[test]
    fn the_history_is_read_from_the_database_opencode_db_names() {
        use crate::parsers::AgentParser;

        let resolve = |db: &str| {
            super::resolve_opencode_db_path_for_env(&crate::parsers::AgentEnv::with_overrides(&[
                ("XDG_DATA_HOME", "/relocated/data"),
                ("OPENCODE_DB", db),
            ]))
        };
        assert_eq!(
            resolve("/elsewhere/oc.db"),
            Some(PathBuf::from("/elsewhere/oc.db"))
        );
        assert_eq!(
            resolve("work.db"),
            Some(PathBuf::from("/relocated/data/opencode/work.db"))
        );
        assert_eq!(resolve(":memory:"), None);
        assert_eq!(
            resolve(""),
            Some(PathBuf::from("/relocated/data/opencode/opencode.db"))
        );

        let sid = "ses_e8253bb00ffeCPwtpGxmR2X7JL";
        let mut fx = DbFixture::new(&V2_TABLES);
        fx.v2_session(sid, None, None, 1_793_109_804_294, 1_793_109_810_000);
        fx.v2_rows(
            sid,
            &[(
                4,
                "user",
                "msg_17dac450d00170sPzf7xJUKVeC",
                serde_json::json!({
                    "time": { "created": 1_793_109_804_368_i64 },
                    "text": "list the files",
                    "files": []
                }),
            )],
        );
        let (dir, _) = fx.build();
        let moved = dir.path().join("opencode.db");
        let data = tempfile::tempdir().expect("tempdir");
        let env = |db: &str| {
            crate::parsers::AgentEnv::with_overrides(&[
                ("XDG_DATA_HOME", data.path().to_str().unwrap()),
                ("OPENCODE_DB", db),
            ])
        };
        let parser = super::OpenCodeParser::for_env(&env(moved.to_str().unwrap()));
        let ids: Vec<String> = parser
            .list_conversations()
            .expect("list")
            .into_iter()
            .map(|summary| summary.id)
            .collect();
        assert_eq!(ids, [sid]);
        assert!(parser.get_conversation(sid).is_ok());

        let in_memory = super::OpenCodeParser::for_env(&env(":memory:"));
        assert!(in_memory.list_conversations().expect("list").is_empty());
        assert!(in_memory.get_conversation(sid).is_err());
    }

    // OpenCode 2.2.0 history. Unless a test says otherwise, every row below is
    // one a real OpenCode 2.2.0 (or 1.19.3) run wrote, copied verbatim from its
    // database and trimmed only where a field is irrelevant to the test.

    /// `kv` as OpenCode 2 creates it (`core/src/database/schema.gen.ts`).
    const KV_TABLE: &str = "CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT NOT NULL, \
         time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL)";

    /// `blob` as OpenCode 2.2.0 creates it (migration `20261025123711_blob`).
    const BLOB_TABLE: &str = "CREATE TABLE blob (hash TEXT PRIMARY KEY, mime TEXT NOT NULL, \
         bytes INTEGER NOT NULL, width INTEGER, height INTEGER, data BLOB NOT NULL, \
         time_created INTEGER NOT NULL)";

    impl DbFixture {
        fn kv(&mut self, key: &str, value: &str, created: i64, updated: i64) {
            self.exec(
                "INSERT INTO kv (key, value, time_created, time_updated) VALUES (?, ?, ?, ?)",
                [key.into(), value.into(), created.into(), updated.into()],
            );
        }

        fn v2_rows(&mut self, session: &str, rows: &[(i64, &str, &str, serde_json::Value)]) {
            for (seq, kind, id, data) in rows {
                let created = data
                    .pointer("/time/created")
                    .and_then(|v| v.as_i64())
                    .expect("time.created");
                self.v2_message(session, id, *seq, kind, created, data.clone());
            }
        }
    }

    /// Run `sql` against a built fixture's database, as OpenCode would while
    /// codeg is not looking.
    fn exec_sql(db_dir: &std::path::Path, sql: &str) {
        let db_path = db_dir.join("opencode.db");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let conn = sea_orm::Database::connect(format!("sqlite:{}?mode=rwc", db_path.display()))
                .await
                .expect("open sqlite");
            conn.execute_raw(Statement::from_string(DbBackend::Sqlite, sql.to_owned()))
                .await
                .expect("statement");
            conn.close().await.expect("close sqlite");
        });
    }

    fn roles(turns: &[crate::models::MessageTurn]) -> Vec<&'static str> {
        use crate::models::TurnRole;
        turns
            .iter()
            .map(|t| match t.role {
                TurnRole::User => "user",
                TurnRole::Assistant => "assistant",
                TurnRole::System => "system",
            })
            .collect()
    }

    /// A 1.19.3 database that 2.2.0 migrated (`kv` `migration.v1-v2` completed
    /// at …816), in which `opencode session delete` then removed the `/probe`
    /// child — from `session_v2` only — and 1.19.3 started one more session.
    #[test]
    fn a_session_2x_deleted_does_not_come_back_from_the_legacy_tables() {
        use crate::parsers::{AgentParser, ParseError};

        let schema = [&LEGACY_TABLES[..], &V2_TABLES[..], &[KV_TABLE][..]].concat();
        let build = |migration: &str| {
            let mut fx = DbFixture::new(&schema);
            // Deleted in 2.x after the migration copied it: legacy copy only.
            fx.legacy_session(
                "ses_e824d9bb5ffeXgY0TO2CHvfFtN",
                "probe command (@general subagent)",
                1_793_110_205_514,
                1_793_110_206_364,
            );
            fx.legacy_text(
                "ses_e824d9bb5ffeXgY0TO2CHvfFtN",
                "msg_17db26446001jWnSz9Oqqhn4ZD",
                "user",
                1_793_110_205_514,
                "CHILD: run echo from command",
            );
            // Untouched since the migration: both copies, the legacy one read.
            fx.legacy_session(
                "ses_e824dcad6ffem3207lUZYkcbgS",
                "Probe child (@general subagent)",
                1_793_110_193_449,
                1_793_110_193_933,
            );
            fx.legacy_text(
                "ses_e824dcad6ffem3207lUZYkcbgS",
                "msg_17db23533001aM3vsRmdNv50gG",
                "user",
                1_793_110_193_449,
                "CHILD: run echo child",
            );
            fx.v2_session(
                "ses_e824dcad6ffem3207lUZYkcbgS",
                None,
                Some("Probe child (@general subagent)"),
                1_793_110_193_449,
                1_793_110_193_933,
            );
            fx.v2_message(
                "ses_e824dcad6ffem3207lUZYkcbgS",
                "msg_17db23533001aM3vsRmdNv50gG",
                0,
                "user",
                1_793_110_193_449,
                serde_json::json!({ "text": "CHILD: run echo child", "time": { "created": 1_793_110_193_449_i64 } }),
            );
            // Started by 1.19.3 after the migration: only the legacy tables
            // ever had it.
            fx.legacy_session(
                "ses_e824bf3daffeP5zwPXrVMY5WFv",
                "Exercise tools session",
                1_793_110_314_021,
                1_793_110_314_935,
            );
            fx.legacy_text(
                "ses_e824bf3daffeP5zwPXrVMY5WFv",
                "msg_17db40c26001E6vV8V4G6Aq1BN",
                "user",
                1_793_110_314_021,
                "L6: a 1.x session created after the migration",
            );
            fx.kv(
                "migration.v1-v2",
                migration,
                1_793_110_252_738,
                1_793_110_252_816,
            );
            fx.build()
        };

        let (_dir, parser) = build(r#"{"phase":"completed"}"#);
        let ids: Vec<String> = parser
            .list_conversations()
            .expect("list")
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(
            ids,
            [
                "ses_e824bf3daffeP5zwPXrVMY5WFv",
                "ses_e824dcad6ffem3207lUZYkcbgS"
            ]
        );
        assert!(matches!(
            parser.get_conversation("ses_e824d9bb5ffeXgY0TO2CHvfFtN"),
            Err(ParseError::ConversationNotFound(_))
        ));
        assert_eq!(
            text_blocks(
                &parser
                    .get_conversation("ses_e824bf3daffeP5zwPXrVMY5WFv")
                    .expect("detail")
                    .turns[0]
                    .blocks
            ),
            ["L6: a 1.x session created after the migration"]
        );

        // Mid-migration, a session with no 2.x copy may simply not be copied
        // yet: nothing is hidden.
        let (_dir, parser) =
            build(r#"{"phase":"sessions","cursor":"ses_e824dd4a5ffeJcBumCdQ6PvgiR"}"#);
        assert_eq!(parser.list_conversations().expect("list").len(), 3);
        assert!(parser
            .get_conversation("ses_e824d9bb5ffeXgY0TO2CHvfFtN")
            .is_ok());
    }

    /// The auto compaction a 2.2.0 session ran when its context filled up:
    /// the first attempt failed, the retry completed with a summary.
    #[test]
    fn compaction_rows_render_as_the_shared_divider_carrying_their_own_spend() {
        use crate::parsers::AgentParser;

        const SUMMARY: &str = "## Objective\n- Exercise every OpenCode tool for a history probe.\n\n## Requirements\n- (none)\n\n## Decisions\n- (none)\n\n## Work State\n### Completed\n- Ran shell, read, write, edit, patch, glob, grep, subagent, skill, todowrite, execute, webfetch.\n\n### Active\n- (none)\n\n### Blocked\n- (none)\n\n## Next Move\n1. (none)\n\n## Relevant Files\n- `notes.txt`: edited by the probe\n\n## Important Context\n- (none)";
        let tokens = |input: i64| serde_json::json!({ "input": input, "output": 23, "reasoning": 7, "cache": { "read": 20, "write": 0 } });
        let model =
            serde_json::json!({ "id": "test-model", "providerID": "fake", "variant": "default" });
        let sid = "ses_e82692d2fffeJchvWdQRW6ps3p";
        let mut fx = DbFixture::new(&V2_TABLES);
        fx.v2_session(
            sid,
            None,
            Some("Exercise tools session"),
            1_793_108_398_810,
            1_793_108_615_422,
        );
        fx.v2_rows(
            sid,
            &[
                (283, "user", "msg_17d996567001M7oUnNu08TZdPG", serde_json::json!({
                    "time": { "created": 1_793_108_567_592_i64 },
                    "text": "\"T5: pretend the context is huge\"",
                    "files": []
                })),
                (284, "assistant", "msg_17d996631001bZcl6pNQ5Gx5uN", serde_json::json!({
                    "time": { "created": 1_793_108_567_605_i64, "streamed": 1_793_108_567_711_i64, "completed": 1_793_108_567_762_i64 },
                    "agent": "build",
                    "model": model,
                    "content": [{ "type": "text", "text": "All T5 steps done." }],
                    "finish": "stop",
                    "rawFinish": "stop",
                    "cost": 0.0042,
                    "tokens": tokens(59_980)
                })),
                (289, "idle", "msg_17d9966d5002dWtY1TdjlMuGP1", serde_json::json!({
                    "time": { "created": 1_793_108_567_765_i64 },
                    "outcome": "succeeded"
                })),
                (292, "user", "msg_17d996946001WE3Wct96Ishhmy", serde_json::json!({
                    "time": { "created": 1_793_108_568_646_i64 },
                    "text": "\"T6: after the big turn\"",
                    "files": []
                })),
                (293, "compaction", "msg_17d996a59001bcfxgiUImWWa3S", serde_json::json!({
                    "time": { "created": 1_793_108_568_665_i64 },
                    "status": "failed",
                    "reason": "auto",
                    "error": {
                        "type": "compaction.failed",
                        "message": "Compaction summary did not match the required template"
                    },
                    "cost": 0.0084,
                    "tokens": { "input": 200, "output": 46, "reasoning": 14, "cache": { "read": 40, "write": 0 } }
                })),
                (297, "idle", "msg_17d996aaf001ifnWLP1y9aGGwc", serde_json::json!({
                    "time": { "created": 1_793_108_568_751_i64 },
                    "outcome": "failed",
                    "error": {
                        "type": "compaction.failed",
                        "message": "Compaction summary did not match the required template"
                    }
                })),
                (300, "user", "msg_17d9a1fe1001mlCMFeFkRx18Rf", serde_json::json!({
                    "time": { "created": 1_793_108_615_289_i64 },
                    "text": "\"T6: after the big turn\"",
                    "files": []
                })),
                (301, "compaction", "msg_17d9a2082001nRcWDUV3r98oYd", serde_json::json!({
                    "metadata": { "keepID": "msg_17d9a1fe1001mlCMFeFkRx18Rf" },
                    "time": { "created": 1_793_108_615_298_i64 },
                    "status": "completed",
                    "reason": "auto",
                    "model": model,
                    "summary": SUMMARY,
                    "cost": 0.0042,
                    "tokens": tokens(100)
                })),
                (304, "assistant", "msg_17d9a20ac001vhMPBLSPNItcNf", serde_json::json!({
                    "time": { "created": 1_793_108_615_345_i64, "streamed": 1_793_108_615_397_i64, "completed": 1_793_108_615_422_i64 },
                    "agent": "build",
                    "model": model,
                    "content": [{ "type": "text", "text": "No script for this prompt." }],
                    "finish": "stop",
                    "rawFinish": "stop",
                    "cost": 0.0042,
                    "tokens": tokens(100)
                })),
                (309, "idle", "msg_17d9a2103001sP1FbzbWNgK84m", serde_json::json!({
                    "time": { "created": 1_793_108_615_427_i64 },
                    "outcome": "succeeded"
                })),
                // Not from the run: a `/compact` still in progress, as the
                // schema's `Compaction.Running` describes it.
                (310, "compaction", "msg_17d9a2200001RunningCompact", serde_json::json!({
                    "time": { "created": 1_793_108_700_000_i64 },
                    "status": "running",
                    "reason": "manual",
                    "summary": ""
                })),
            ],
        );
        let (_dir, parser) = fx.build();
        let detail = parser.get_conversation(sid).expect("detail");

        assert_eq!(
            roles(&detail.turns),
            ["user", "assistant", "user", "assistant", "user", "assistant", "assistant"],
            "a divider per finished compaction, between the prompt and the reply; none while running"
        );
        let divider = |turn: &crate::models::MessageTurn| match turn.blocks.as_slice() {
            [ContentBlock::ToolUse {
                tool_name,
                meta: Some(meta),
                ..
            }, ContentBlock::ToolResult {
                output_preview,
                is_error,
                ..
            }] if tool_name == "context_compaction" => {
                (meta.clone(), output_preview.clone(), *is_error)
            }
            other => panic!("expected a compaction divider, got {other:?}"),
        };

        let (meta, output, failed) = divider(&detail.turns[3]);
        assert_eq!(
            meta,
            serde_json::json!({ "contextCompaction": {
                "version": 1,
                "trigger": "automatic",
                "error": "Compaction summary did not match the required template"
            } })
        );
        assert_eq!(output, None);
        assert!(failed);

        let (meta, output, failed) = divider(&detail.turns[5]);
        assert_eq!(
            meta,
            serde_json::json!({
                "contextCompaction": { "version": 1, "trigger": "automatic" },
                "codeg.compactionSummary": true
            })
        );
        assert_eq!(output.as_deref(), Some(SUMMARY));
        assert!(!failed);

        // The summary request's own tokens are not the context's size (the
        // gauge below never sees them), but they were billed — the failed
        // attempt's too — and each divider carries its request's spend.
        let spend = |turn: &crate::models::MessageTurn| {
            let usage = turn.usage.as_ref().expect("summary request spend");
            (
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_input_tokens,
            )
        };
        assert_eq!(spend(&detail.turns[3]), (200, 60, 40));
        assert_eq!(spend(&detail.turns[5]), (100, 30, 20));
        let reply = detail.turns[6].usage.as_ref().expect("reply usage");
        assert_eq!(
            (
                reply.input_tokens,
                reply.output_tokens,
                reply.cache_read_input_tokens
            ),
            (100, 30, 20),
            "output counts the 7 reasoning tokens with the 23 visible ones"
        );
        let stats = detail.session_stats.expect("stats");
        assert_eq!(stats.context_window_used_tokens, Some(120));
    }

    /// `opencode run` launching a sub-agent with `background: true`, whose
    /// answer reached the parent four seconds later as a synthetic notice — and
    /// an earlier launch whose child never reported back before OpenCode quit.
    #[test]
    fn a_background_sub_agent_reports_what_its_notice_delivered() {
        use crate::parsers::AgentParser;

        let tokens = serde_json::json!({ "input": 100, "output": 23, "reasoning": 7, "cache": { "read": 20, "write": 0 } });
        let model = serde_json::json!({ "id": "test-model", "providerID": "fake" });
        let notice = "The subagent is working in the background (sessionID: {child}). You will be notified automatically when it finishes.\nDO NOT sleep, poll for progress, ask the subagent for status, or duplicate this subagent's work; avoid working with the same files or topics it is using.\nWork on non-overlapping tasks, or briefly tell the user what you launched and end your response.";
        // The assistant step that launched one: (message created, completed),
        // and the call's (created, ran, completed).
        let launch = |call: &str,
                      description: &str,
                      prompt: &str,
                      child: &str,
                      message: (i64, i64),
                      tool: (i64, i64, i64)| {
            serde_json::json!({
                "time": { "created": message.0, "completed": message.1 },
                "agent": "build",
                "model": model,
                "content": [{
                    "type": "tool",
                    "id": call,
                    "name": "subagent",
                    "executed": false,
                    "state": {
                        "status": "completed",
                        "input": { "agent": "general", "description": description, "prompt": prompt, "background": true },
                        "content": [{ "type": "text", "text": notice.replace("{child}", child) }],
                        "metadata": { "sessionID": child, "status": "running", "truncated": false }
                    },
                    "time": { "created": tool.0, "ran": tool.1, "completed": tool.2 }
                }],
                "finish": "tool-calls",
                "tokens": tokens
            })
        };

        let parent = "ses_e8246a9c1ffeUerZMRCI5JHk3n";
        let child = "ses_e8246a83bffeyPKrYEROGosNrL";
        let mut fx = DbFixture::new(&V2_TABLES);
        fx.v2_session(
            parent,
            None,
            Some("Exercise tools session"),
            1_793_110_660_691,
            1_793_110_665_243,
        );
        fx.v2_session(
            child,
            Some(parent),
            Some("Background child 2"),
            1_793_110_661_080,
            1_793_110_661_281,
        );
        fx.v2_rows(
            parent,
            &[
                (4, "user", "msg_17db95678001TCQy5xOvyK5KTL", serde_json::json!({
                    "time": { "created": 1_793_110_660_966_i64 },
                    "text": "\"T10: background subagent that finishes\"",
                    "files": []
                })),
                (7, "assistant", "msg_17db95776001NTEfSvpIiKHv7A", launch(
                    "call_1793110660988740",
                    "Background child 2",
                    "run echo bg2",
                    child,
                    (1_793_110_660_984, 1_793_110_661_105),
                    (1_793_110_661_044, 1_793_110_661_050, 1_793_110_661_084),
                )),
                (31, "synthetic", "msg_17db957db001vhSvu9y4tdRs6B", serde_json::json!({
                    "metadata": { "source": "subagent", "childID": child, "agent": "General", "state": "completed" },
                    "time": { "created": 1_793_110_665_222_i64 },
                    "text": format!("<subagent sessionID=\"{child}\" state=\"completed\" description=\"Background child 2\">\nchild finished\n</subagent>"),
                    "description": "Background child 2"
                })),
                (32, "assistant", "msg_17db96807001O3SXdP58wd2e5r", serde_json::json!({
                    "time": { "created": 1_793_110_665_224_i64, "completed": 1_793_110_665_243_i64 },
                    "agent": "build",
                    "model": model,
                    "content": [{ "type": "text", "text": "All T10 steps done." }],
                    "finish": "stop",
                    "tokens": tokens
                })),
            ],
        );
        fx.v2_rows(
            child,
            &[
                (4, "user", "msg_17db957d9002WxAeBJCyn5p3q8", serde_json::json!({
                    "time": { "created": 1_793_110_661_088_i64 },
                    "text": "You are a subagent spawned by another session.\nrun echo bg2"
                })),
                (5, "assistant", "msg_17db957e3001frOt1ZqU8pUaSB", serde_json::json!({
                    "time": { "created": 1_793_110_661_092_i64, "completed": 1_793_110_661_209_i64 },
                    "agent": "general",
                    "model": model,
                    "content": [{
                        "type": "tool",
                        "id": "call_1793110661096055",
                        "name": "shell",
                        "executed": false,
                        "state": {
                            "status": "completed",
                            "input": { "command": "echo child-output" },
                            "content": [{ "type": "text", "text": "child-output\n" }],
                            "metadata": { "status": "completed", "truncated": false, "exit": 0 }
                        },
                        "time": { "created": 1_793_110_661_140_i64, "ran": 1_793_110_661_144_i64, "completed": 1_793_110_661_199_i64 }
                    }],
                    "tokens": tokens
                })),
                (28, "assistant", "msg_17db95888001SM158BG1pfnMM1", serde_json::json!({
                    "time": { "created": 1_793_110_661_257_i64, "completed": 1_793_110_661_281_i64 },
                    "agent": "general",
                    "model": model,
                    "content": [{ "type": "text", "text": "child finished" }],
                    "tokens": tokens
                })),
            ],
        );
        // The earlier launch: OpenCode exited before its child finished.
        let stranded_parent = "ses_e82692d2fffeJchvWdQRW6ps3p";
        let stranded = "ses_e8266c543ffe203fx4x9CwqLZR";
        fx.v2_session(
            stranded_parent,
            None,
            Some("Exercise tools session"),
            1_793_108_398_810,
            1_793_108_557_208,
        );
        fx.v2_rows(
            stranded_parent,
            &[
                (
                    238,
                    "user",
                    "msg_17d99397a001S0vlrHDDqzRjEi",
                    serde_json::json!({
                        "time": { "created": 1_793_108_556_138_i64 },
                        "text": "\"T3: background subagent\"",
                        "files": []
                    }),
                ),
                (
                    239,
                    "assistant",
                    "msg_17d99398f001OlrXWivUduSQUX",
                    launch(
                        "call_1793108556198372",
                        "Background child",
                        "run echo bg",
                        stranded,
                        (1_793_108_556_179, 1_793_108_556_793),
                        (1_793_108_556_461, 1_793_108_556_466, 1_793_108_556_496),
                    ),
                ),
            ],
        );
        let (_dir, parser) = fx.build();

        let agent_card = |session: &str| {
            let detail = parser.get_conversation(session).expect("detail");
            detail
                .turns
                .iter()
                .flat_map(|turn| turn.blocks.clone())
                .find_map(|block| match block {
                    ContentBlock::ToolResult {
                        output_preview,
                        is_error,
                        agent_stats: Some(stats),
                        ..
                    } => Some((output_preview, is_error, stats)),
                    _ => None,
                })
                .expect("an Agent card")
        };

        let (output, is_error, stats) = agent_card(parent);
        assert_eq!(output.as_deref(), Some("child finished"));
        assert!(!is_error);
        assert_eq!(stats.status.as_deref(), Some("completed"));
        // From the launch to the notice, not the 34 ms the launch call took.
        assert_eq!(stats.total_duration_ms, Some(4_172));
        assert_eq!(stats.tool_calls.len(), 1);
        assert_eq!(
            stats.tool_calls[0].output_preview.as_deref(),
            Some("child-output")
        );

        let (output, is_error, stats) = agent_card(stranded_parent);
        assert!(output
            .as_deref()
            .is_some_and(|text| text.starts_with("The subagent is working in the background")));
        assert!(!is_error);
        assert_eq!(stats.status.as_deref(), Some("running"));
        assert_eq!(stats.total_duration_ms, Some(30));
    }

    /// A 2.2.0 session run with `experimental.media_blob` on: the attached
    /// image lives in the `blob` table, the message holds a `media:` reference.
    #[test]
    fn media_references_are_read_back_from_the_blob_table() {
        use crate::parsers::AgentParser;

        const PIXEL: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        const HASH: &str = "c414cd0e204de974f73753c7e28d7638e7b3691bb8b1a2bab6b25bb7fed7ce77";
        let sid = "ses_e82566d4bffeiA2OSnN7GsSPVz";
        let build = |with_blob_table: bool| {
            let mut schema = V2_TABLES.to_vec();
            if with_blob_table {
                schema.push(BLOB_TABLE);
            }
            let mut fx = DbFixture::new(&schema);
            fx.v2_session(
                sid,
                None,
                Some("Exercise tools session"),
                1_793_109_627_575,
                1_793_109_627_748,
            );
            fx.v2_rows(
                sid,
                &[
                    (4, "user", "msg_17da992be0011yrSIEox3e9B5P", serde_json::json!({
                        "time": { "created": 1_793_109_627_661_i64 },
                        "text": "\"T8: media blob session\"",
                        "files": [{
                            "mime": "image/png",
                            "source": { "type": "inline" },
                            "name": "pixel.png",
                            "uri": format!("media:{HASH}")
                        }]
                    })),
                    (18, "assistant", "msg_17da99350001IGdjx3ac3hqVFU", serde_json::json!({
                        "time": { "created": 1_793_109_627_729_i64, "completed": 1_793_109_627_748_i64 },
                        "agent": "build",
                        "model": { "id": "test-model", "providerID": "fake" },
                        "content": [{ "type": "text", "text": "All T8 steps done." }]
                    })),
                ],
            );
            if with_blob_table {
                use base64::{engine::general_purpose::STANDARD, Engine as _};
                let bytes = STANDARD.decode(PIXEL).expect("pixel");
                fx.exec(
                    "INSERT INTO blob (hash, mime, bytes, width, height, data, time_created) \
                     VALUES (?, 'image/png', 70, NULL, NULL, ?, 1793109627653)",
                    [HASH.into(), bytes.into()],
                );
            }
            fx.build()
        };
        let user_blocks = |parser: &super::OpenCodeParser| {
            parser.get_conversation(sid).expect("detail").turns[0]
                .blocks
                .clone()
        };

        let (dir, parser) = build(true);
        match user_blocks(&parser).as_slice() {
            [ContentBlock::Text { text }, ContentBlock::Image {
                data,
                mime_type,
                uri,
            }] => {
                assert_eq!(text, "\"T8: media blob session\"");
                assert_eq!(data, PIXEL);
                assert_eq!(mime_type, "image/png");
                assert_eq!(uri.as_deref(), Some("pixel.png"));
            }
            other => panic!("expected the prompt and its image, got {other:?}"),
        }

        // Once nothing references a blob OpenCode sweeps it; the reference
        // then reads as OpenCode's own placeholder.
        exec_sql(dir.path(), "DELETE FROM blob");
        let unavailable = [
            "\"T8: media blob session\"",
            "[media unavailable: pixel.png (image/png)]",
        ];
        assert_eq!(text_blocks(&user_blocks(&parser)), unavailable);

        // A database without the table at all (none before 2.2.0) reads the same.
        let (_dir, parser) = build(false);
        assert_eq!(text_blocks(&user_blocks(&parser)), unavailable);
    }

    /// The exit status of a command is a field in both generations: 2.2.0's
    /// `shell` prints "Exited with code N" after the output, 1.19.3's `bash`
    /// nothing at all.
    #[test]
    fn a_commands_exit_status_is_read_from_its_metadata() {
        let shell = normalized(
            "shell",
            serde_json::json!({
                "status": "completed",
                "input": { "command": "echo to-stderr 1>&2; exit 3" },
                "content": [
                    { "type": "text", "text": "to-stderr\n" },
                    { "type": "text", "text": "Exited with code 3" }
                ],
                "metadata": { "status": "completed", "truncated": false, "exit": 3 }
            }),
        );
        assert_eq!(shell.exit_code, Some(3));
        assert!(!shell.is_error, "a non-zero exit is the command's answer");
        assert_eq!(shell.tool_name, "shell");
        assert_eq!(
            input_of(&shell),
            serde_json::json!({ "command": "echo to-stderr 1>&2; exit 3" })
        );

        let bash = normalized(
            "bash",
            serde_json::json!({
                "status": "completed",
                "input": { "command": "echo to-stderr 1>&2; exit 3", "description": "Fail on purpose" },
                "output": "to-stderr\n",
                "metadata": { "output": "to-stderr\n", "exit": 3, "truncated": false },
                "title": "echo to-stderr 1>&2; exit 3",
                "time": { "start": 1_793_110_194_552_i64, "end": 1_793_110_194_586_i64 }
            }),
        );
        assert_eq!(bash.exit_code, Some(3));
        assert_eq!(bash.output_preview.as_deref(), Some("to-stderr"));

        // Killed: no status to report.
        let killed = normalized(
            "shell",
            serde_json::json!({
                "status": "completed",
                "input": { "command": "sleep 100" },
                "content": [{ "type": "text", "text": "Killed by SIGTERM" }],
                "metadata": { "status": "completed", "truncated": false, "signal": "SIGTERM" }
            }),
        );
        assert_eq!(killed.exit_code, None);

        // The card reads a non-zero exit from `_meta`, as the live stream
        // writes it; a command a signal ended reports none.
        let exit_meta = Some(serde_json::json!({ "codeg.exitCode": 3 }));
        assert_eq!(shell.meta, exit_meta);
        assert_eq!(bash.meta, exit_meta);
        assert_eq!(killed.meta, None);
    }

    /// A code-mode script's calls, as 2.2.0 stores an `execute` call, reach
    /// its `_meta` the way the live stream writes them, so a reopened session
    /// lists them in the Script row too.
    #[test]
    fn a_code_mode_scripts_calls_reach_its_meta() {
        let execute = normalized(
            "execute",
            serde_json::json!({
                "status": "completed",
                "input": { "code": "return await tools.demo.echo({ text: 'via code mode' })" },
                "content": [{ "type": "text", "text": "echo: via code mode" }],
                "metadata": {
                    "toolCalls": [
                        {
                            "tool": "demo.echo",
                            "status": "completed",
                            "input": { "text": "via code mode" }
                        },
                        { "status": "completed" }
                    ],
                    "truncated": false
                }
            }),
        );
        assert_eq!(
            execute.meta,
            Some(serde_json::json!({
                "codeg.codeModeCalls": [{
                    "tool": "demo.echo",
                    "status": "completed",
                    "input": { "text": "via code mode" }
                }]
            }))
        );
        assert_eq!(
            input_of(&execute),
            serde_json::json!({ "code": "return await tools.demo.echo({ text: 'via code mode' })" })
        );

        // A call whose metadata holds nothing the card reads carries no meta.
        let read = normalized(
            "read",
            serde_json::json!({
                "status": "completed",
                "input": { "filePath": "/a.txt" },
                "output": "x",
                "metadata": { "truncated": false }
            }),
        );
        assert_eq!(read.meta, None);
    }

    /// 1.19.3's `bash` call as its history reaches the card: the exit status,
    /// and the turn's output counting its reasoning tokens.
    #[test]
    fn a_1x_command_turn_carries_its_exit_status_and_reasoning_tokens() {
        use crate::parsers::AgentParser;

        let sid = "ses_e824dd4a5ffeJcBumCdQ6PvgiR";
        let mut fx = DbFixture::new(&LEGACY_TABLES);
        fx.legacy_session(
            sid,
            "Exercise tools session",
            1_793_110_190_939,
            1_793_110_213_100,
        );
        fx.legacy_text(
            sid,
            "msg_17db22b90001TcgF8L7UhFGRDF",
            "user",
            1_793_110_190_992,
            "L1: exercise every v1 tool",
        );
        legacy_message(
            &mut fx,
            sid,
            "msg_17db239350014l3hhGrlzBLJ8d",
            1_793_110_194_485,
            serde_json::json!({
                "parentID": "msg_17db22b90001TcgF8L7UhFGRDF",
                "role": "assistant",
                "mode": "build",
                "agent": "build",
                "cost": 0,
                "tokens": { "total": 150, "input": 100, "output": 23, "reasoning": 7, "cache": { "write": 0, "read": 20 } },
                "modelID": "test-model",
                "providerID": "fake",
                "time": { "created": 1_793_110_194_485_i64, "completed": 1_793_110_194_754_i64 },
                "finish": "tool-calls"
            }),
        );
        fx.exec(
            "INSERT INTO part (id, message_id, time_created, data) VALUES (?, ?, ?, ?)",
            [
                "prt_17db23976001M8D5Mh90ZXZFt5".into(),
                "msg_17db239350014l3hhGrlzBLJ8d".into(),
                1_793_110_194_552_i64.into(),
                serde_json::json!({
                    "type": "tool",
                    "tool": "bash",
                    "callID": "call_1793110194543807",
                    "state": {
                        "status": "completed",
                        "input": { "command": "echo to-stderr 1>&2; exit 3", "description": "Fail on purpose" },
                        "output": "to-stderr\n",
                        "metadata": { "output": "to-stderr\n", "exit": 3, "truncated": false },
                        "title": "echo to-stderr 1>&2; exit 3",
                        "time": { "start": 1_793_110_194_552_i64, "end": 1_793_110_194_586_i64 }
                    }
                })
                .to_string()
                .into(),
            ],
        );
        let (_dir, parser) = fx.build();

        let turn = &parser.get_conversation(sid).expect("detail").turns[1];
        assert_eq!(turn.usage.as_ref().map(|u| u.output_tokens), Some(30));
        let exit = turn.blocks.iter().find_map(|block| match block {
            ContentBlock::ToolResult { exit_code, .. } => Some(*exit_code),
            _ => None,
        });
        assert_eq!(exit, Some(Some(3)));
    }

    /// Commands the user ran themselves (`!cmd`), as OpenCode 2.2.0 writes them:
    /// not from a run — `opencode run` has no way to issue one — but built from
    /// the schema (`schema/src/session-message.ts`, `Shell`) the way
    /// `core/src/session/message-updater.ts` fills it in when one starts and
    /// ends, with the synthetic notice that tells the model about it
    /// (`core/src/shell/result.ts`, `userNotification`).
    #[test]
    fn a_command_the_user_ran_renders_as_their_terminal_call() {
        use crate::parsers::AgentParser;

        let sid = "ses_e8253bb00ffeCPwtpGxmR2X7JL";
        let mut fx = DbFixture::new(&V2_TABLES);
        fx.v2_session(sid, None, None, 1_793_109_804_294, 1_793_109_810_000);
        fx.v2_rows(
            sid,
            &[
                (4, "user", "msg_17dac450d00170sPzf7xJUKVeC", serde_json::json!({
                    "time": { "created": 1_793_109_804_368_i64 },
                    "text": "list the files",
                    "files": []
                })),
                (12, "shell", "msg_17dac4f00001aBcDeFgHiJkLmN", serde_json::json!({
                    "shellID": "sh_17dac4f00002aBcDeFgHiJkLmN",
                    "command": "ls",
                    "status": "exited",
                    "exit": 0,
                    "output": { "output": "notes.txt\npixel.png\n", "cursor": 20, "size": 20, "truncated": false },
                    "time": { "created": 1_793_109_805_000_i64, "completed": 1_793_109_805_040_i64 }
                })),
                (14, "synthetic", "msg_17dac4f30001aBcDeFgHiJkLmN", serde_json::json!({
                    "text": "The following shell command was executed by the user:\n<shell id=\"sh_17dac4f00002aBcDeFgHiJkLmN\" state=\"completed\" command=\"ls\">\nnotes.txt\npixel.png\n\n</shell>",
                    "metadata": { "source": "shell", "shellID": "sh_17dac4f00002aBcDeFgHiJkLmN", "state": "completed", "truncated": false, "exit": 0 },
                    "time": { "created": 1_793_109_805_041_i64 }
                })),
                (20, "shell", "msg_17dac5100001aBcDeFgHiJkLmN", serde_json::json!({
                    "shellID": "sh_17dac5100002aBcDeFgHiJkLmN",
                    "command": "sleep 600",
                    "status": "killed",
                    "output": { "output": "", "cursor": 0, "size": 0, "truncated": false },
                    "time": { "created": 1_793_109_806_000_i64, "completed": 1_793_109_809_000_i64 }
                })),
                (22, "shell", "msg_17dac5300001aBcDeFgHiJkLmN", serde_json::json!({
                    "shellID": "sh_17dac5300002aBcDeFgHiJkLmN",
                    "command": "ls missing",
                    "status": "exited",
                    "exit": 2,
                    "output": { "output": "ls: missing: No such file or directory\n", "cursor": 39, "size": 39, "truncated": false },
                    "time": { "created": 1_793_109_809_500_i64, "completed": 1_793_109_809_520_i64 }
                })),
            ],
        );
        let (_dir, parser) = fx.build();
        let detail = parser.get_conversation(sid).expect("detail");

        assert_eq!(
            roles(&detail.turns),
            ["user", "user", "user", "user"],
            "no turn for the synthetic notice"
        );
        match detail.turns[1].blocks.as_slice() {
            [ContentBlock::ToolUse {
                tool_use_id: use_id,
                tool_name,
                input_preview,
                meta,
                ..
            }, ContentBlock::ToolResult {
                tool_use_id: result_id,
                output_preview,
                is_error,
                exit_code,
                ..
            }] => {
                assert_eq!(tool_name, "bash");
                assert_eq!(meta, &None, "a zero exit says nothing");
                assert_eq!(input_preview.as_deref(), Some(r#"{"command":"ls"}"#));
                assert_eq!(use_id.as_deref(), Some("sh_17dac4f00002aBcDeFgHiJkLmN"));
                assert_eq!(result_id, use_id);
                assert_eq!(output_preview.as_deref(), Some("notes.txt\npixel.png"));
                assert!(!is_error);
                assert_eq!(*exit_code, Some(0));
            }
            other => panic!("expected the user's command, got {other:?}"),
        }
        match detail.turns[2].blocks.as_slice() {
            [ContentBlock::ToolUse { .. }, ContentBlock::ToolResult {
                output_preview,
                is_error,
                exit_code,
                ..
            }] => {
                assert_eq!(output_preview, &None);
                assert!(is_error, "killed before it finished");
                assert_eq!(*exit_code, None);
            }
            other => panic!("expected the killed command, got {other:?}"),
        }
        // A non-zero exit reaches the card the way the agent's own shell
        // calls' do: in `_meta`, which is what marks the call failed.
        match detail.turns[3].blocks.as_slice() {
            [ContentBlock::ToolUse { meta, .. }, ContentBlock::ToolResult {
                is_error,
                exit_code,
                ..
            }] => {
                assert_eq!(meta, &Some(serde_json::json!({ "codeg.exitCode": 2 })));
                assert!(!is_error, "the command answered for itself");
                assert_eq!(*exit_code, Some(2));
            }
            other => panic!("expected the failed command, got {other:?}"),
        }
    }

    /// 2.x loads a skill by `id` and names it in `metadata.name` once loaded;
    /// a load that failed has only the `id`. (The loaded skill's display name
    /// is changed from the run's `demo-skill` to tell the two apart.)
    #[test]
    fn a_failed_2x_skill_load_is_titled_by_its_id() {
        let call = normalized(
            "skill",
            serde_json::json!({
                "status": "error",
                "input": { "id": "demo-skill" },
                "error": { "type": "tool.execution", "message": "Unable to load skill demo-skill" }
            }),
        );
        assert_eq!(input_of(&call)["skill"], "demo-skill");
        assert!(call.is_error);

        let loaded = normalized(
            "skill",
            serde_json::json!({
                "status": "completed",
                "input": { "id": "demo-skill" },
                "content": [{ "type": "text", "text": "<skill_content name=\"demo-skill\">\n# Skill: demo-skill\n\n# Demo skill\n\nSay \"demo skill loaded\" and continue.\n</skill_content>" }],
                "metadata": { "name": "Demo Skill", "directory": "/p/skills/demo-skill", "truncated": false }
            }),
        );
        assert_eq!(input_of(&loaded)["skill"], "Demo Skill");
    }

    /// OpenCode 2 caches the models.dev catalog in its own database, and a
    /// reopened session is sized from it — the row below is the one a 2.2.0
    /// run against an `$OPENCODE_MODELS_URL` mirror wrote.
    #[test]
    fn a_2x_session_is_sized_from_the_catalog_its_database_caches() {
        use crate::parsers::AgentParser;

        const KEY: &str = "models-dev:v2:catalog:fb73518eae8e5cbcf17e14439fe08f166c8420a5";
        let value = |context: u64| {
            let body = format!(
                "{{\"fake\": {{\"models\": {{\"test-model\": {{\"id\": \"test-model\", \"type\": \"chat\", \"name\": \"Test Model\", \"release_date\": \"2026-01-01\", \"modalities\": {{\"input\": [\"text\"], \"output\": [\"text\"]}}, \"capabilities\": {{\"tools\": {{\"supported\": true}}, \"reasoning\": {{\"supported\": false}}}}, \"limit\": {{\"context\": {context}, \"output\": 4096}}, \"api\": {{\"chat-completions\": {{\"base_url\": \"http://127.0.0.1:18504/v1\", \"sdk\": {{\"aisdk\": \"@ai-sdk/openai-compatible\"}}}}}}}}}}}}}}"
            );
            serde_json::json!({
                "updatedAt": 1_793_110_332_245_i64,
                "digest": "86e035713fa1c7255f74bcf03a871cbaf9f0fe2e90a6ff996c8e52f7c2457284",
                "body": body
            })
            .to_string()
        };
        let sid = "ses_e82566d4bffeiA2OSnN7GsSPVz";
        let schema = [&V2_TABLES[..], &[KV_TABLE][..]].concat();
        let mut fx = DbFixture::new(&schema);
        fx.v2_session(sid, None, None, 1_793_109_627_575, 1_793_109_627_748);
        fx.v2_rows(
            sid,
            &[
                (4, "user", "msg_17da992be0011yrSIEox3e9B5P", serde_json::json!({
                    "time": { "created": 1_793_109_627_661_i64 },
                    "text": "hi"
                })),
                (18, "assistant", "msg_17da99350001IGdjx3ac3hqVFU", serde_json::json!({
                    "time": { "created": 1_793_109_627_729_i64, "completed": 1_793_109_627_748_i64 },
                    "agent": "build",
                    "model": { "id": "test-model", "providerID": "fake" },
                    "content": [{ "type": "text", "text": "hello" }],
                    "tokens": { "input": 100, "output": 23, "reasoning": 7, "cache": { "read": 20, "write": 0 } }
                })),
            ],
        );
        fx.kv(KEY, &value(123_456), 1_793_110_332_245, 1_793_110_332_245);
        let (dir, mut parser) = fx.build();
        let window = |parser: &super::OpenCodeParser| {
            parser
                .get_conversation(sid)
                .expect("detail")
                .session_stats
                .and_then(|stats| stats.context_window_max_tokens)
        };

        parser.model_limits = super::ModelLimitSources {
            database_catalog: true,
            models_url: Some("http://127.0.0.1:18504".to_string()),
            ..Default::default()
        };
        assert_eq!(window(&parser), Some(123_456));

        // A refresh rewrites the row, and the next read sees it.
        exec_sql(
            dir.path(),
            &format!(
                "UPDATE kv SET value = '{}', time_updated = 1793110400000 WHERE key = '{KEY}'",
                value(200_000)
            ),
        );
        assert_eq!(window(&parser), Some(200_000));

        // The default source caches under another key, which this database
        // does not have.
        parser.model_limits.models_url = None;
        assert_eq!(window(&parser), None);
    }

    /// `read_events`: the history as items, under `item_ids::opencode`'s ids.
    mod read_events {
        use super::{DbFixture, LEGACY_TABLES, SESSION_PART_TABLE, V2_TABLES};
        use crate::item_ids::opencode::{history_id, row_refs, HistoryRef, StoredRow};
        use crate::models::MessageTurn;
        use crate::parsers::opencode::OpenCodeParser;
        use crate::parsers::{AgentParser, ParseError};
        use crate::segments::Stretch;
        use codeg_protocol::agent::{
            AgentEvent, Failure, FailureClass, Item, ItemBody, ItemId, StopReason, TurnOrigin,
            UserBlock,
        };
        use serde_json::{json, Value};
        use std::path::PathBuf;

        const SEG: &str = "seg-1";

        fn items(events: &[AgentEvent]) -> Vec<&Item> {
            events
                .iter()
                .filter_map(|event| match event {
                    AgentEvent::ItemUpsert { item } => Some(item),
                    _ => None,
                })
                .collect()
        }

        /// The items' ids, in the order they were upserted.
        fn upserted_ids(events: &[AgentEvent]) -> Vec<ItemId> {
            items(events).iter().map(|item| item.id.clone()).collect()
        }

        fn item<'e>(events: &'e [AgentEvent], id: &ItemId) -> &'e Item {
            items(events)
                .into_iter()
                .find(|item| item.id == *id)
                .unwrap_or_else(|| panic!("no item {id}"))
        }

        /// One turn as read back.
        struct ReadTurn {
            id: String,
            origin: TurnOrigin,
            items: Vec<ItemId>,
            stop: StopReason,
            failure: Option<Failure>,
        }

        /// The turns, checking that each starts once and completes once, and
        /// that every item is upserted inside one.
        fn read_turns(events: &[AgentEvent]) -> Vec<ReadTurn> {
            let mut turns = Vec::new();
            let mut open: Option<(String, Vec<ItemId>)> = None;
            for event in events {
                match event {
                    AgentEvent::TurnStarted { turn_id, .. } => {
                        assert!(open.is_none(), "{turn_id} started inside another turn");
                        open = Some((turn_id.to_string(), Vec::new()));
                    }
                    AgentEvent::ItemUpsert { item } => {
                        let (_, items) = open.as_mut().expect("an item outside a turn");
                        items.push(item.id.clone());
                    }
                    AgentEvent::TurnCompleted {
                        turn_id,
                        origin,
                        stop_reason,
                        failure,
                        ..
                    } => {
                        let (id, items) = open.take().expect("a turn completed twice");
                        assert_eq!(id, turn_id.as_str());
                        turns.push(ReadTurn {
                            id,
                            origin: *origin,
                            items,
                            stop: *stop_reason,
                            failure: failure.clone(),
                        });
                    }
                    _ => {}
                }
            }
            assert!(open.is_none(), "a turn never completed");
            turns
        }

        /// A 2.6.6 recording's `opencode.db` rows
        /// (`codeg-acp/tests/recordings/opencode/2.6.6/<case>/transcript`).
        fn recording(case: &str) -> Value {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../codeg-acp/tests/recordings/opencode/2.6.6")
                .join(case)
                .join("transcript/opencode-db.json");
            let raw = std::fs::read_to_string(&path)
                .unwrap_or_else(|err| panic!("{}: {err}", path.display()));
            serde_json::from_str(&raw).expect("opencode-db.json")
        }

        fn table<'d>(dump: &'d Value, name: &str) -> &'d [Value] {
            dump[name]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| panic!("no {name}"))
        }

        /// The parser over a scratch `opencode.db` holding a recording's rows.
        fn recorded_parser(dump: &Value) -> (tempfile::TempDir, OpenCodeParser) {
            let mut fx = DbFixture::new(&[V2_TABLES[0], V2_TABLES[1], SESSION_PART_TABLE]);
            for session in table(dump, "session_v2") {
                fx.v2_session(
                    session["id"].as_str().expect("id"),
                    session["parent_id"].as_str(),
                    session["title"].as_str(),
                    session["time_created"].as_i64().expect("time_created"),
                    session["time_updated"].as_i64().expect("time_updated"),
                );
            }
            for row in table(dump, "session_message") {
                fx.v2_message(
                    row["session_id"].as_str().expect("session_id"),
                    row["id"].as_str().expect("id"),
                    row["seq"].as_i64().expect("seq"),
                    row["type"].as_str().expect("type"),
                    row["time_created"].as_i64().expect("time_created"),
                    row["data"].clone(),
                );
            }
            for part in table(dump, "session_part") {
                fx.v2_part(
                    part["session_id"].as_str().expect("session_id"),
                    part["message_id"].as_str().expect("message_id"),
                    part["ordinal"].as_i64().expect("ordinal"),
                    part["type"].as_str().expect("type"),
                    part["data"].clone(),
                );
            }
            fx.build()
        }

        /// A recorded session's rows in `seq` order, each assistant row's
        /// `session_part` rows spliced into its `data.content` the way the
        /// parser reads them.
        fn recorded_rows(dump: &Value, session: &str) -> Vec<Value> {
            let parts = table(dump, "session_part");
            let mut rows: Vec<Value> = table(dump, "session_message")
                .iter()
                .filter(|row| row["session_id"] == session)
                .cloned()
                .collect();
            rows.sort_by_key(|row| row["seq"].as_i64());
            for row in &mut rows {
                if row["type"] != "assistant" {
                    continue;
                }
                let mut own: Vec<&Value> = parts
                    .iter()
                    .filter(|part| part["message_id"] == row["id"])
                    .collect();
                own.sort_by_key(|part| part["ordinal"].as_i64());
                let mut content: Vec<Value> = own
                    .iter()
                    .map(|part| {
                        let mut data = part["data"].clone();
                        if data.get("type").is_none() {
                            data["type"] = part["type"].clone();
                        }
                        data
                    })
                    .collect();
                content.extend(
                    row["data"]["content"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default(),
                );
                row["data"]["content"] = Value::Array(content);
            }
            rows
        }

        /// The ids `item_ids::opencode` gives a recorded session's rows.
        fn recorded_history_ids(dump: &Value, session: &str) -> Vec<ItemId> {
            let rows = recorded_rows(dump, session);
            let stored: Vec<StoredRow<'_>> = rows
                .iter()
                .map(|row| StoredRow {
                    id: row["id"].as_str().expect("id"),
                    seq: row["seq"].as_i64().expect("seq"),
                    kind: row["type"].as_str().expect("type"),
                    data: &row["data"],
                })
                .collect();
            stored
                .iter()
                .flat_map(row_refs)
                .map(|reference| history_id(SEG, session, reference))
                .collect()
        }

        /// The ids of a recorded session's rows of one type, in `seq` order.
        fn recorded_ids_of(dump: &Value, session: &str, kind: &str) -> Vec<String> {
            recorded_rows(dump, session)
                .iter()
                .filter(|row| row["type"] == kind)
                .filter_map(|row| row["id"].as_str().map(str::to_string))
                .collect()
        }

        /// Every recorded session reads back as exactly the items
        /// `item_ids::opencode` names for its rows, in their order: one per
        /// user row, the non-empty reasoning by its ordinal, one text item per
        /// reply, each tool call once with its result in it, the failed row's
        /// error item, and nothing for the `model-switched`, `idle` and
        /// `synthetic` (fork notice) rows. Each user row opens a turn keyed by
        /// its id, and two reads give the same events.
        #[test]
        fn recorded_sessions_read_back_under_their_item_ids() {
            for case in [
                "resume",
                "fork",
                "repeated-prompt",
                "interrupted-stream",
                "failure",
            ] {
                let dump = recording(case);
                let (_dir, parser) = recorded_parser(&dump);
                for session in table(&dump, "session_v2") {
                    let session = session["id"].as_str().expect("session id");
                    let events = parser.read_events(session, SEG).expect("read_events");
                    assert_eq!(
                        events,
                        parser.read_events(session, SEG).expect("read again"),
                        "{case}: two reads differ"
                    );
                    assert_eq!(
                        upserted_ids(&events),
                        recorded_history_ids(&dump, session),
                        "{case}: {session}"
                    );

                    let opened: Vec<String> =
                        read_turns(&events).into_iter().map(|turn| turn.id).collect();
                    assert_eq!(opened, recorded_ids_of(&dump, session, "user"), "{case}");

                    let tool_items: Vec<&Item> = items(&events)
                        .into_iter()
                        .filter(|item| item.id.as_str().contains(":tool:"))
                        .collect();
                    let tool_parts = table(&dump, "session_part")
                        .iter()
                        .filter(|part| part["session_id"] == session && part["type"] == "tool")
                        .count();
                    assert_eq!(tool_items.len(), tool_parts, "{case}: {session}");
                    assert!(
                        tool_items
                            .iter()
                            .all(|item| matches!(item.body, ItemBody::ToolCall(_))),
                        "{case}: {session}"
                    );
                }
            }
        }

        /// A recorded session a conversation left after any of its items, and
        /// came back to, shows each of them once.
        #[test]
        fn a_session_is_cut_at_the_same_place_by_both_readers() {
            let mut compared = 0;
            for case in [
                "resume",
                "fork",
                "repeated-prompt",
                "interrupted-stream",
                "failure",
            ] {
                let dump = recording(case);
                let (_dir, parser) = recorded_parser(&dump);
                for session in table(&dump, "session_v2") {
                    let session = session["id"].as_str().expect("session id");
                    compared += crate::segments::testing::assert_cuts(case, &parser, session);
                }
            }
            assert!(compared > 0);
        }

        /// What the recordings don't hold: a compaction that failed, but was
        /// billed, then `!ls` and a `/compact` in the terminal. None of them has
        /// words to be found by.
        #[test]
        fn a_compaction_and_a_command_of_the_users_are_cut_where_their_items_are() {
            let t0: i64 = 1_797_920_000_000;
            let mut fx = DbFixture::new(&V2_TABLES);
            fx.v2_session("ses_left", None, Some("Left"), t0, t0 + 100);
            fx.v2_rows(
                "ses_left",
                &[
                    (1, "user", "msg_u1", json!({
                        "time": { "created": t0 + 1 },
                        "text": "go on"
                    })),
                    (2, "compaction", "msg_c1", json!({
                        "time": { "created": t0 + 2 },
                        "status": "failed",
                        "reason": "auto",
                        "error": { "type": "compaction.failed", "message": "no summary" },
                        "tokens": {
                            "input": 200,
                            "output": 46,
                            "reasoning": 14,
                            "cache": { "read": 40, "write": 0 }
                        }
                    })),
                    (3, "shell", "msg_sh1", json!({
                        "time": { "created": t0 + 3 },
                        "shellID": "sh_1",
                        "command": "ls",
                        "status": "exited",
                        "exit": 0,
                        "output": { "output": "a.txt\n" }
                    })),
                    (4, "compaction", "msg_c2", json!({
                        "time": { "created": t0 + 4 },
                        "status": "completed",
                        "reason": "manual",
                        "summary": "What came before."
                    })),
                ],
            );
            let (_dir, parser) = fx.build();
            let events = parser.read_events("ses_left", SEG).expect("read_events");
            let detail = parser.get_conversation("ses_left").expect("the detail");
            let turns = detail.turns;
            assert!(turns[1].usage.is_some(), "the failed compaction was billed");

            let ids_of = |turns: &[MessageTurn]| -> Vec<String> {
                turns.iter().map(|turn| turn.id.clone()).collect()
            };
            let ids = ids_of(&turns);
            let left_after = upserted_ids(&events);
            assert_eq!((left_after.len(), ids.len()), (4, 4));
            for (place, item) in left_after.into_iter().enumerate() {
                let left = Stretch {
                    until: Some(item.clone()),
                    ..Stretch::default()
                };
                let back = Stretch {
                    after: Some(item),
                    ..Stretch::default()
                };
                let (before, after) = ids.split_at(place + 1);
                assert_eq!(ids_of(&left.of_turns(&events, turns.clone())), before);
                assert_eq!(ids_of(&back.of_turns(&events, turns.clone())), after);
            }
        }

        /// The interrupted turns end `cancelled` (their abort notice is no
        /// item), the failed one `error` with its row's failure, which the
        /// row's error item carries too; the rest end normally.
        #[test]
        fn recorded_turns_end_the_way_they_ended() {
            let read = |case: &str| {
                let dump = recording(case);
                let (_dir, parser) = recorded_parser(&dump);
                let session = table(&dump, "session_v2")[0]["id"]
                    .as_str()
                    .expect("session id")
                    .to_string();
                let events = parser.read_events(&session, SEG).expect("read_events");
                (dump, session, events)
            };

            let (_, _, events) = read("interrupted-stream");
            let ended = read_turns(&events);
            let stops: Vec<StopReason> = ended.iter().map(|turn| turn.stop).collect();
            assert_eq!(
                stops,
                [
                    StopReason::Cancelled,
                    StopReason::Cancelled,
                    StopReason::EndTurn
                ]
            );
            assert!(ended.iter().all(|turn| turn.failure.is_none()));

            let (_, _, events) = read("resume");
            assert!(read_turns(&events)
                .iter()
                .all(|turn| turn.stop == StopReason::EndTurn && turn.failure.is_none()));

            let (dump, session, events) = read("failure");
            let ended = read_turns(&events);
            assert_eq!(ended.len(), 2);
            assert_eq!(ended[0].stop, StopReason::Error);
            let failure = ended[0].failure.as_ref().expect("the turn's failure");
            assert_eq!(failure.class, FailureClass::Request);
            assert_eq!(
                failure.native_code.as_deref(),
                Some("provider.invalid-request")
            );
            assert!(
                failure.message.contains("gpt-ndlive-missing"),
                "{}",
                failure.message
            );
            assert_eq!(ended[1].stop, StopReason::EndTurn);
            assert!(ended[1].failure.is_none());

            // The failed row has no parts: its error item follows the prompt.
            let failed = recorded_rows(&dump, &session)
                .into_iter()
                .find(|row| row["type"] == "assistant" && row["data"]["error"].is_object())
                .expect("the failed row");
            let error_id = history_id(
                SEG,
                &session,
                HistoryRef::Error {
                    message_id: failed["id"].as_str().expect("id"),
                },
            );
            assert_eq!(ended[0].items.len(), 2);
            assert_eq!(ended[0].items.last(), Some(&error_id));
            match &item(&events, &error_id).body {
                ItemBody::Error { failure: carried } => assert_eq!(carried, failure),
                other => panic!("the error item is {other:?}"),
            }
        }

        /// What the recordings do not hold: a prompt with an image, an empty
        /// reasoning part before a kept one, two text parts in one reply, a
        /// rate-limited row, a compaction, an interrupted reply that had
        /// streamed some text, a command the user ran, a reply cut off at its
        /// length with nothing but blank text, and the `synthetic` and `idle`
        /// rows around them, which make nothing.
        #[test]
        fn each_kind_of_row_reads_back_as_its_item() {
            fn id(reference: HistoryRef<'_>) -> ItemId {
                history_id(SEG, "ses_items", reference)
            }

            let t0: i64 = 1_797_900_000_000;
            let mut fx = DbFixture::new(&V2_TABLES);
            fx.v2_session("ses_items", None, Some("Items"), t0, t0 + 100);
            fx.v2_rows(
                "ses_items",
                &[
                    (1, "user", "msg_u1", json!({
                        "time": { "created": t0 + 1 },
                        "text": "look at this",
                        "files": [{
                            "data": "iVBORw0KGgo=",
                            "mime": "image/png",
                            "source": { "type": "inline" },
                            "name": "shot.png"
                        }]
                    })),
                    (2, "synthetic", "msg_s1", json!({
                        "time": { "created": t0 + 2 },
                        "text": "Written for the model."
                    })),
                    (3, "assistant", "msg_a1", json!({
                        "time": { "created": t0 + 3, "completed": t0 + 9 },
                        "finish": "stop",
                        "content": [
                            { "type": "reasoning", "text": "" },
                            { "type": "reasoning", "text": "Look first." },
                            { "type": "text", "text": "first" },
                            {
                                "type": "tool",
                                "id": "call_1",
                                "name": "read",
                                "state": {
                                    "status": "completed",
                                    "input": { "filePath": "/work/app/a.txt" },
                                    "content": [{ "type": "text", "text": "hello" }]
                                }
                            },
                            { "type": "text", "text": "second" }
                        ]
                    })),
                    (4, "idle", "msg_i1", json!({
                        "time": { "created": t0 + 10 },
                        "outcome": "succeeded"
                    })),
                    (5, "user", "msg_u2", json!({
                        "time": { "created": t0 + 11 },
                        "text": "again"
                    })),
                    (6, "assistant", "msg_a2", json!({
                        "time": { "created": t0 + 12, "completed": t0 + 13 },
                        "finish": "error",
                        "content": [],
                        "error": { "type": "provider.rate-limit", "message": "slow down" }
                    })),
                    (7, "compaction", "msg_c1", json!({
                        "time": { "created": t0 + 14 },
                        "status": "completed",
                        "reason": "auto",
                        "summary": "What came before."
                    })),
                    (8, "user", "msg_u3", json!({
                        "time": { "created": t0 + 15 },
                        "text": "stop that"
                    })),
                    (9, "assistant", "msg_a3", json!({
                        "time": { "created": t0 + 16, "completed": t0 + 17 },
                        "finish": "error",
                        "content": [{ "type": "text", "text": "partial" }],
                        "error": { "type": "aborted", "message": "Step interrupted" }
                    })),
                    (10, "shell", "msg_sh1", json!({
                        "time": { "created": t0 + 18 },
                        "shellID": "sh_1",
                        "command": "ls",
                        "status": "exited",
                        "exit": 0,
                        "output": { "output": "a.txt\n" }
                    })),
                    (11, "assistant", "msg_a4", json!({
                        "time": { "created": t0 + 19, "completed": t0 + 20 },
                        "finish": "length",
                        "content": [{ "type": "text", "text": "  " }]
                    })),
                ],
            );
            let (_dir, parser) = fx.build();
            let events = parser.read_events("ses_items", SEG).expect("read_events");
            assert_eq!(
                events,
                parser.read_events("ses_items", SEG).expect("read again")
            );

            let ids = [
                id(HistoryRef::Message {
                    message_id: "msg_u1",
                }),
                id(HistoryRef::Reasoning {
                    message_id: "msg_a1",
                    ordinal: 1,
                }),
                id(HistoryRef::AssistantText {
                    message_id: "msg_a1",
                }),
                id(HistoryRef::ToolCall { call_id: "call_1" }),
                id(HistoryRef::Message {
                    message_id: "msg_u2",
                }),
                id(HistoryRef::Error {
                    message_id: "msg_a2",
                }),
                id(HistoryRef::Message {
                    message_id: "msg_c1",
                }),
                id(HistoryRef::Message {
                    message_id: "msg_u3",
                }),
                id(HistoryRef::AssistantText {
                    message_id: "msg_a3",
                }),
                id(HistoryRef::Message {
                    message_id: "msg_sh1",
                }),
            ];
            assert_eq!(upserted_ids(&events), ids);
            let ended = read_turns(&events);
            let shape: Vec<(&str, &[ItemId], StopReason)> = ended
                .iter()
                .map(|turn| (turn.id.as_str(), turn.items.as_slice(), turn.stop))
                .collect();
            assert_eq!(
                shape,
                [
                    ("msg_u1", &ids[..4], StopReason::EndTurn),
                    ("msg_u2", &ids[4..7], StopReason::Error),
                    ("msg_u3", &ids[7..9], StopReason::Cancelled),
                    ("msg_sh1", &ids[9..], StopReason::MaxTokens),
                ]
            );

            // The prompt holds its image; the reply holds both its texts.
            match &item(&events, &ids[0]).body {
                ItemBody::UserMessage { content, .. } => assert_eq!(
                    *content,
                    vec![
                        UserBlock::Text {
                            text: "look at this".into()
                        },
                        UserBlock::Image {
                            data: "iVBORw0KGgo=".into(),
                            mime_type: "image/png".into(),
                            uri: Some("shot.png".into()),
                        },
                    ]
                ),
                other => panic!("the prompt is {other:?}"),
            }
            assert_eq!(
                item(&events, &ids[2]).body,
                ItemBody::AssistantText {
                    text: "first\n\nsecond".into()
                }
            );
            assert!(matches!(
                item(&events, &ids[3]).body,
                ItemBody::ToolCall(_)
            ));
            // The user's own command is a call too.
            assert!(matches!(
                item(&events, &ids[9]).body,
                ItemBody::ToolCall(_)
            ));

            // The failed row's error item, and its turn's failure.
            let failure = match &item(&events, &ids[5]).body {
                ItemBody::Error { failure } => failure.clone(),
                other => panic!("the error item is {other:?}"),
            };
            assert_eq!(failure.class, FailureClass::RateLimited);
            assert_eq!(failure.native_code.as_deref(), Some("provider.rate-limit"));
            assert_eq!(failure.message, "slow down");
            assert_eq!(ended[1].failure.as_ref(), Some(&failure));

            // What streamed before the interrupt stays; the abort notice goes.
            assert_eq!(
                item(&events, &ids[8]).body,
                ItemBody::AssistantText {
                    text: "partial".into()
                }
            );
        }

        /// The goal cards the parser derives from the `/goal` plugin's
        /// `synthetic` notices are tool calls under their card's call id; the
        /// notice itself makes nothing. Items before the first prompt make a
        /// turn of their own, keyed by its ordinal.
        #[test]
        fn goal_cards_are_tool_calls_under_their_card_ids() {
            fn id(reference: HistoryRef<'_>) -> ItemId {
                history_id(SEG, "ses_goal", reference)
            }

            let t0: i64 = 1_797_910_000_000;
            let reply = |created: i64, text: &str| {
                json!({
                    "time": { "created": created, "completed": created + 1 },
                    "content": [{ "type": "text", "text": text }]
                })
            };
            let mut fx = DbFixture::new(&V2_TABLES);
            fx.v2_session("ses_goal", None, Some("ship it"), t0, t0 + 100);
            fx.v2_rows(
                "ses_goal",
                &[
                    (0, "synthetic", "m0", json!({
                        "metadata": { "source": "goal", "goalID": "g1" },
                        "time": { "created": t0 + 1 },
                        "text": "A goal is now active for this session.\n\n<untrusted_objective>\nship it\n</untrusted_objective>\n\nStart now."
                    })),
                    (1, "assistant", "m1", reply(t0 + 2, "round 0")),
                    (2, "user", "m2", json!({ "time": { "created": t0 + 3 }, "text": "say hi" })),
                    (3, "assistant", "m3", reply(t0 + 4, "hi")),
                ],
            );
            let (_dir, parser) = fx.build();
            let events = parser.read_events("ses_goal", SEG).expect("read_events");

            let opened = id(HistoryRef::ToolCall {
                call_id: "opencode-goal-g1-1",
            });
            let closed = id(HistoryRef::ToolCall {
                call_id: "opencode-goal-g1-1-end",
            });
            let ids = [
                opened.clone(),
                id(HistoryRef::AssistantText { message_id: "m1" }),
                closed.clone(),
                id(HistoryRef::Message { message_id: "m2" }),
                id(HistoryRef::AssistantText { message_id: "m3" }),
            ];
            assert_eq!(upserted_ids(&events), ids);
            for card in [&opened, &closed] {
                assert!(matches!(item(&events, card).body, ItemBody::ToolCall(_)));
            }
            let ended: Vec<(String, Vec<ItemId>)> = read_turns(&events)
                .into_iter()
                .map(|turn| (turn.id, turn.items))
                .collect();
            assert_eq!(
                ended,
                [
                    ("t0".to_string(), ids[..3].to_vec()),
                    ("m2".to_string(), ids[3..].to_vec()),
                ]
            );
        }

        /// A turn whose auto compaction failed has no assistant row: its
        /// `idle` row says how it ended, `error` with the compaction's
        /// failure, and makes no item itself (as in the 2.2.0 run
        /// `compaction_rows_render_as_the_shared_divider_carrying_their_own_spend`
        /// is taken from).
        #[test]
        fn a_failed_compaction_fails_its_turn_as_its_idle_row_says() {
            fn id(reference: HistoryRef<'_>) -> ItemId {
                history_id(SEG, "ses_cmp", reference)
            }

            let t0: i64 = 1_797_920_000_000;
            let error = json!({
                "type": "compaction.failed",
                "message": "Compaction summary did not match the required template"
            });
            let mut fx = DbFixture::new(&V2_TABLES);
            fx.v2_session("ses_cmp", None, Some("Compaction"), t0, t0 + 100);
            fx.v2_rows(
                "ses_cmp",
                &[
                    (1, "user", "msg_u1", json!({ "time": { "created": t0 + 1 }, "text": "go on" })),
                    (2, "compaction", "msg_c1", json!({
                        "time": { "created": t0 + 2 },
                        "status": "failed",
                        "reason": "auto",
                        "error": error
                    })),
                    (3, "idle", "msg_i1", json!({
                        "time": { "created": t0 + 3 },
                        "outcome": "failed",
                        "error": error
                    })),
                    (4, "user", "msg_u2", json!({ "time": { "created": t0 + 4 }, "text": "go on" })),
                    (5, "compaction", "msg_c2", json!({
                        "time": { "created": t0 + 5 },
                        "status": "completed",
                        "reason": "auto",
                        "summary": "What came before."
                    })),
                    (6, "assistant", "msg_a2", json!({
                        "time": { "created": t0 + 6, "completed": t0 + 7 },
                        "finish": "stop",
                        "content": [{ "type": "text", "text": "done" }]
                    })),
                    (7, "idle", "msg_i2", json!({
                        "time": { "created": t0 + 8 },
                        "outcome": "succeeded"
                    })),
                ],
            );
            let (_dir, parser) = fx.build();
            let events = parser.read_events("ses_cmp", SEG).expect("read_events");

            let ids = [
                id(HistoryRef::Message {
                    message_id: "msg_u1",
                }),
                id(HistoryRef::Message {
                    message_id: "msg_c1",
                }),
                id(HistoryRef::Message {
                    message_id: "msg_u2",
                }),
                id(HistoryRef::Message {
                    message_id: "msg_c2",
                }),
                id(HistoryRef::AssistantText {
                    message_id: "msg_a2",
                }),
            ];
            assert_eq!(upserted_ids(&events), ids);
            let ended = read_turns(&events);
            assert_eq!(ended.len(), 2);
            assert_eq!(
                (ended[0].id.as_str(), ended[0].items.as_slice()),
                ("msg_u1", &ids[..2])
            );
            assert_eq!(ended[0].stop, StopReason::Error);
            let mut failure = Failure::new(
                FailureClass::Other,
                "Compaction summary did not match the required template",
            );
            failure.native_code = Some("compaction.failed".into());
            assert_eq!(ended[0].failure, Some(failure));
            assert_eq!(ended[1].id, "msg_u2");
            assert_eq!(ended[1].stop, StopReason::EndTurn);
            assert!(ended[1].failure.is_none());
        }

        /// An `idle` row ends every turn, so what follows one without a message
        /// of the user's is a turn of its own, as it was live: what the agent
        /// does once its background work is done, a goal that is set or resumed,
        /// a compaction. Its end is its own too. A text ahead of the user's next
        /// message begins none, and `get_conversation` shows no opener.
        #[test]
        fn what_follows_an_idle_row_is_a_turn_of_its_own() {
            let t0: i64 = 1_797_930_000_000;
            let at = |seq: i64| json!({ "created": t0 + seq });
            let user = |seq: i64| json!({ "time": at(seq), "text": "go on" });
            let note = |seq: i64, metadata: Value| {
                json!({ "time": at(seq), "text": "For the model.", "metadata": metadata })
            };
            let reply = |seq: i64, text: &str| {
                json!({ "time": at(seq), "content": [{ "type": "text", "text": text }] })
            };
            let compaction = |seq: i64, reason: &str| {
                json!({ "time": at(seq), "status": "completed", "reason": reason })
            };
            let idle = |seq: i64, outcome: &str| json!({ "time": at(seq), "outcome": outcome });
            let goal = json!({ "source": "goal", "goalID": "g1" });
            let mut kickoff = note(8, goal.clone());
            kickoff["text"] = json!("<untrusted_objective>\nship it\n</untrusted_objective>");

            let mut fx = DbFixture::new(&V2_TABLES);
            fx.v2_session("ses_own", None, Some("Own turns"), t0, t0 + 100);
            fx.v2_rows(
                "ses_own",
                &[
                    (1, "user", "u1", user(1)),
                    (2, "assistant", "a1", reply(2, "started")),
                    (3, "idle", "i1", idle(3, "succeeded")),
                    (4, "synthetic", "s1", note(4, json!({ "source": "shell" }))),
                    (5, "assistant", "a2", reply(5, "it is done")),
                    (6, "assistant", "a3", reply(6, "all of it")),
                    (7, "idle", "i2", idle(7, "interrupted")),
                    (8, "synthetic", "g1", kickoff),
                    (9, "assistant", "a4", reply(9, "round 1")),
                    (10, "idle", "i3", idle(10, "succeeded")),
                    (11, "synthetic", "g2", note(11, goal)),
                    (12, "compaction", "c1", compaction(12, "auto")),
                    (13, "assistant", "a5", reply(13, "round 2")),
                    (14, "idle", "i4", idle(14, "succeeded")),
                    (15, "compaction", "c2", compaction(15, "manual")),
                    (16, "idle", "i5", idle(16, "succeeded")),
                    // It failed before it wrote anything.
                    (17, "idle", "i6", idle(17, "failed")),
                    (18, "synthetic", "s2", note(18, Value::Null)),
                    (19, "user", "u2", user(19)),
                    (20, "assistant", "a6", reply(20, "bye")),
                ],
            );
            let (_dir, parser) = fx.build();

            let text = |message_id| HistoryRef::AssistantText { message_id };
            let message = |message_id| HistoryRef::Message { message_id };
            let card = |call_id| HistoryRef::ToolCall { call_id };
            let turns: [(&str, TurnOrigin, StopReason, Vec<HistoryRef<'_>>); 7] = [
                (
                    "u1",
                    TurnOrigin::Prompt,
                    StopReason::EndTurn,
                    vec![message("u1"), text("a1")],
                ),
                (
                    "a2-turn",
                    TurnOrigin::Agent,
                    StopReason::Cancelled,
                    vec![text("a2"), text("a3")],
                ),
                (
                    "g1-turn",
                    TurnOrigin::Prompt,
                    StopReason::EndTurn,
                    vec![card("opencode-goal-g1-1"), text("a4")],
                ),
                (
                    "g2-turn",
                    TurnOrigin::Prompt,
                    StopReason::EndTurn,
                    vec![message("c1"), text("a5")],
                ),
                (
                    "c2-turn",
                    TurnOrigin::Prompt,
                    StopReason::EndTurn,
                    vec![message("c2"), card("opencode-goal-g1-1-end")],
                ),
                ("i6-turn", TurnOrigin::Agent, StopReason::Error, Vec::new()),
                (
                    "u2",
                    TurnOrigin::Prompt,
                    StopReason::EndTurn,
                    vec![message("u2"), text("a6")],
                ),
            ];
            let turns = turns.map(|(id, origin, stop, items)| {
                let items = items.into_iter();
                let items = items.map(|item| history_id(SEG, "ses_own", item));
                (id.to_owned(), origin, stop, items.collect::<Vec<_>>())
            });
            let events = parser.read_events("ses_own", SEG).expect("read_events");
            let read = read_turns(&events).into_iter();
            let read = read.map(|turn| (turn.id, turn.origin, turn.stop, turn.items));
            assert_eq!(read.collect::<Vec<_>>(), turns);

            let detail = parser.get_conversation("ses_own").expect("detail");
            assert!(detail.turns.iter().all(|turn| !turn.blocks.is_empty()));
        }

        /// A 1.x session (`message` / `part`) reads under the same references:
        /// message ids, the reasoning ordinal among the message's reasoning
        /// parts, the tool part's `callID`.
        #[test]
        fn a_1x_session_reads_back_under_the_same_references() {
            fn message(fx: &mut DbFixture, id: &str, created: i64, data: Value, parts: &[Value]) {
                fx.exec(
                    "INSERT INTO message (id, session_id, time_created, data) VALUES (?, ?, ?, ?)",
                    [
                        id.into(),
                        "ses_old".into(),
                        created.into(),
                        data.to_string().into(),
                    ],
                );
                for (at, part) in parts.iter().enumerate() {
                    fx.exec(
                        "INSERT INTO part (id, message_id, time_created, data) VALUES (?, ?, ?, ?)",
                        [
                            format!("prt_{id}_{at}").into(),
                            id.into(),
                            (created + at as i64).into(),
                            part.to_string().into(),
                        ],
                    );
                }
            }
            fn id(reference: HistoryRef<'_>) -> ItemId {
                history_id(SEG, "ses_old", reference)
            }

            let t0: i64 = 1_760_000_000_000;
            let mut fx = DbFixture::new(&LEGACY_TABLES);
            fx.legacy_session("ses_old", "Old session", t0, t0 + 100);
            fx.legacy_text("ses_old", "msg_1", "user", t0 + 1, "hello");
            message(
                &mut fx,
                "msg_2",
                t0 + 2,
                json!({
                    "role": "assistant",
                    "time": { "created": t0 + 2, "completed": t0 + 9 },
                    "finish": "stop"
                }),
                &[
                    json!({ "type": "reasoning", "text": "" }),
                    json!({ "type": "reasoning", "text": "Why not." }),
                    json!({ "type": "text", "text": "answer" }),
                    json!({
                        "type": "tool",
                        "tool": "bash",
                        "callID": "call_x",
                        "state": {
                            "status": "completed",
                            "input": { "command": "ls" },
                            "output": "a.txt"
                        }
                    }),
                ],
            );
            fx.legacy_text("ses_old", "msg_3", "user", t0 + 20, "and now");
            message(
                &mut fx,
                "msg_4",
                t0 + 21,
                json!({
                    "role": "assistant",
                    "time": { "created": t0 + 21 },
                    "error": {
                        "name": "MessageAbortedError",
                        "data": { "message": "The operation was aborted." }
                    }
                }),
                &[json!({ "type": "text", "text": "partial" })],
            );
            let (_dir, parser) = fx.build();

            let events = parser.read_events("ses_old", SEG).expect("read_events");
            let ids = [
                id(HistoryRef::Message { message_id: "msg_1" }),
                id(HistoryRef::Reasoning {
                    message_id: "msg_2",
                    ordinal: 1,
                }),
                id(HistoryRef::AssistantText { message_id: "msg_2" }),
                id(HistoryRef::ToolCall { call_id: "call_x" }),
                id(HistoryRef::Message { message_id: "msg_3" }),
                id(HistoryRef::AssistantText { message_id: "msg_4" }),
            ];
            assert_eq!(upserted_ids(&events), ids);
            let ended: Vec<(String, StopReason)> = read_turns(&events)
                .into_iter()
                .map(|turn| (turn.id, turn.stop))
                .collect();
            assert_eq!(
                ended,
                [
                    ("msg_1".to_string(), StopReason::EndTurn),
                    ("msg_3".to_string(), StopReason::Cancelled),
                ]
            );

            assert!(matches!(
                parser.read_events("ses_missing", SEG),
                Err(ParseError::ConversationNotFound(_))
            ));
        }
    }
}
