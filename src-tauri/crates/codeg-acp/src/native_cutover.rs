//! The native cut-over, the part that needs code: what was saved while Claude
//! Code, Codex and Pi ran through ACP adapters, put the way their native
//! drivers read it. The part SQL can do is the migration
//! `m20261222_000002_native_cutover`.
//!
//! - **Programs** ([`Store::Programs`]). `CLAUDE_CODE_EXECUTABLE`,
//!   `CODEX_PATH` and `PI_ACP_PI_COMMAND` in an agent's environment become the
//!   agent's Program setting ([`BinarySettings::explicit_path`]), where the
//!   program is on this computer; detection stays automatic where it isn't.
//! - **Selections** ([`to_native`]). Codex's preset ids and its effort
//!   option's id became Codex's own, and its two speed switches one choice;
//!   Pi's "mode" was its thinking level, which
//!   is an option now. Claude's ids did not change. The names saved next to a
//!   selection follow it. Every place one is stored is in [`ROWS`],
//!   [`Store::DelegationDefaults`], [`Store::TextGeneration`] and
//!   [`Store::VoicePolish`]. Not `agent_instance.default_model` (only versions
//!   with native drivers write it) and not the task board's event log (a
//!   record of what ran).
//!
//! ZCode ran through a bridge, too. Its options kept their ids; its conversations
//! didn't ([`zcode_sessions`]).
//!
//! What an existing database needs beyond that is done elsewhere: onboarding
//! marks it done as the database opens (`onboarding_service::load_or_init`),
//! and turns off agents neither installed nor used once the first readiness
//! pass knows (`settle_agents`). Adapter packages installed globally are left
//! alone.
//!
//! # When it runs
//!
//! [`run`] at startup, before any agent can launch, until it has succeeded
//! once ([`DONE_KEY`]; ZCode's conversations are looked at every time). Each
//! store is one transaction, and the marker comes last: an interrupted run
//! starts over at the next start, where what is already converted reads as
//! native and stays. No old id is also a native one with another meaning, a
//! value that isn't recognised stays as it is, and where both the old and the
//! new setting are there the new one wins.
//!
//! Old values that arrive later:
//!
//! - **a restored backup** replaces the database before it is opened, so one
//!   from before the cut-over brings no marker and [`run`] converts it;
//! - **a config-sync import** (its rollback copies too) ends with
//!   [`carry_imported`], in the import's own transaction;
//! - what a client sends or remembers outside the database is mapped where it
//!   is read, with [`to_native`].

mod zcode_sessions;

use std::ffi::OsString;

use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter,
    Statement,
};
use serde_json::{json, Map, Value};

use codeg_protocol::agent::AgentInstanceId;

use crate::db::begin_write;
use crate::db::entities::{agent_setting, app_metadata};
use crate::db::error::DbError;
use crate::db::service::app_metadata_service;
use crate::drivers::codex::options::{AUTO, AUTO_REVIEW, EFFORT, FAST, FULL_ACCESS, MODE, SPEED};
use crate::drivers::pi::THOUGHT_OPTION;
use crate::models::agent::AgentType;
use crate::models::ConversationSelection;
use crate::readiness::{BinarySettings, BINARY_SETTINGS_KEY};
use crate::runtime_store::{Cli, SourceSetting};

/// `app_metadata` key: [`run`] has converted this database.
pub const DONE_KEY: &str = "native_cutover";

/// codex-acp's id of the effort option.
const OLD_EFFORT: &str = "reasoning_effort";
/// codex-acp's second speed switch, until 2.15; its first had [`SPEED`]'s id
/// and `on` for [`FAST`].
const OLD_ULTRAFAST: &str = "ultrafast-mode";
/// codex-acp's id of a named permission profile, before the name.
const OLD_PROFILE_PREFIX: &str = "permission-profile:";
/// Codex's own, as `drivers::codex::options` reads it.
const PROFILE_PREFIX: &str = "profile:";
/// pi-acp's "modes".
const PI_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// The delegation settings' per-agent defaults (`commands::delegation`).
const DELEGATION_DEFAULTS_KEY: &str = "delegation.agent_defaults";
/// The text generators' settings; a folder's own are under `<key>:folder:<id>`.
const TEXT_GENERATION_KEYS: [&str; 2] = ["commit_message_generation", "pr_text_generation"];

/// Convert this database, once. Call it as soon as the database is open,
/// before anything can launch an agent. Never fails a start: what could not
/// be converted is logged and tried again at the next one.
#[codeg_macros::boxed_async]
pub async fn run(conn: &DatabaseConnection) {
    zcode_sessions::run(conn).await;
    match app_metadata_service::get_value(conn, DONE_KEY).await {
        Ok(None) => {}
        Ok(Some(_)) => return,
        Err(error) => {
            tracing::warn!(target: "codeg_lib::native_cutover", %error, "could not tell whether the agent settings were carried over");
            return;
        }
    }
    let mut complete = true;
    for store in stores() {
        match carry_store(conn, store).await {
            Ok(0) => {}
            Ok(changed) => {
                tracing::info!(target: "codeg_lib::native_cutover", store = store.name(), changed, "carried over to the native agents");
            }
            Err(error) => {
                complete = false;
                tracing::warn!(target: "codeg_lib::native_cutover", store = store.name(), %error, "not carried over to the native agents; trying again at the next start");
            }
        }
    }
    if !complete {
        return;
    }
    if let Err(error) = app_metadata_service::upsert_value(conn, DONE_KEY, "done").await {
        tracing::warn!(target: "codeg_lib::native_cutover", %error, "could not record that the agent settings were carried over");
    }
}

/// Convert what a config-sync import wrote, in its transaction: a package
/// from an older Codeg carries the old values.
pub async fn carry_imported<C: ConnectionTrait>(conn: &C) -> Result<(), DbError> {
    for store in stores() {
        store.carry(conn).await?;
    }
    Ok(())
}

/// `sel` in `kind`'s native option ids. What is native already, or not
/// recognised, comes back as it is.
pub fn to_native(kind: AgentType, mut sel: ConversationSelection) -> ConversationSelection {
    match kind {
        AgentType::Codex => {
            let modes = [
                sel.mode_id.as_mut(),
                sel.composer_mode_id.as_mut(),
                sel.config_values.get_mut(MODE),
            ];
            for mode in modes.into_iter().flatten() {
                if let Some(native) = native_codex_mode(mode) {
                    *mode = native;
                }
            }
            if let Some(effort) = sel.config_values.remove(OLD_EFFORT) {
                sel.config_values.entry(EFFORT.to_owned()).or_insert(effort);
            }
            if let Some(speed) = sel.config_values.get_mut(SPEED) {
                if speed == "on" {
                    *speed = FAST.to_owned();
                }
            }
            // Never carried over: a default keeps every option ever picked, so
            // it may be older than the speed beside it, and the standard speed
            // is the cheaper miss.
            sel.config_values.remove(OLD_ULTRAFAST);
        }
        AgentType::Pi => {
            let is_level = |mode: &String| PI_LEVELS.contains(&mode.as_str());
            if sel.mode_id.as_ref().is_some_and(is_level) {
                if let Some(level) = sel.mode_id.take() {
                    // The option was applied after the mode, so it is what ran.
                    sel.config_values
                        .entry(THOUGHT_OPTION.to_owned())
                        .or_insert(level);
                }
            }
            if sel.composer_mode_id.as_ref().is_some_and(is_level) {
                if let Some(level) = sel.composer_mode_id.take() {
                    // Picked last, waiting for the next message.
                    sel.config_values.insert(THOUGHT_OPTION.to_owned(), level);
                }
            }
        }
        _ => {}
    }
    sel
}

/// The native id of one of codex-acp's modes. `read-only` is Codex's own.
fn native_codex_mode(old: &str) -> Option<String> {
    match old {
        "workspace-write" => Some(AUTO.to_owned()),
        "agent" => Some(AUTO_REVIEW.to_owned()),
        "agent-full-access" => Some(FULL_ACCESS.to_owned()),
        // `:name` is one of Codex's built-in profiles, which the presets are.
        _ => old
            .strip_prefix(OLD_PROFILE_PREFIX)
            .filter(|name| !name.is_empty() && !name.starts_with(':'))
            .map(|name| format!("{PROFILE_PREFIX}{name}")),
    }
}

/// The name the native driver shows for one of the values [`to_native`] writes.
fn value_name(option: &str, value: &str) -> String {
    if option == SPEED && value == FAST {
        return "Fast".to_owned();
    }
    if option != MODE {
        return value.to_owned();
    }
    match value {
        AUTO => "Default",
        AUTO_REVIEW => "Auto-review",
        FULL_ACCESS => "Full Access",
        other => other.strip_prefix(PROFILE_PREFIX).unwrap_or(other),
    }
    .to_owned()
}

/// One place old values are kept; converted in one transaction.
#[derive(Clone, Copy)]
enum Store {
    Programs,
    Rows(&'static Rows),
    DelegationDefaults,
    TextGeneration,
    VoicePolish,
}

fn stores() -> impl Iterator<Item = Store> {
    std::iter::once(Store::Programs)
        .chain(ROWS.iter().map(Store::Rows))
        .chain([
            Store::DelegationDefaults,
            Store::TextGeneration,
            Store::VoicePolish,
        ])
}

async fn carry_store(conn: &DatabaseConnection, store: Store) -> Result<usize, DbError> {
    let tx = begin_write(conn).await?;
    let changed = store.carry(&tx).await?;
    tx.commit().await?;
    Ok(changed)
}

impl Store {
    fn name(self) -> &'static str {
        match self {
            Store::Programs => "programs",
            Store::Rows(rows) => rows.name,
            Store::DelegationDefaults => "delegation defaults",
            Store::TextGeneration => "text generation",
            Store::VoicePolish => "voice polishing",
        }
    }

    /// Convert it; how many entries changed.
    async fn carry<C: ConnectionTrait>(self, conn: &C) -> Result<usize, DbError> {
        match self {
            Store::Programs => carry_programs(conn).await,
            Store::Rows(rows) => rows.carry(conn).await,
            Store::DelegationDefaults => {
                carry_metadata(conn, DELEGATION_DEFAULTS_KEY, carry_delegation_defaults).await
            }
            Store::TextGeneration => {
                let mut changed = 0;
                for key in TEXT_GENERATION_KEYS {
                    changed += carry_metadata(conn, key, carry_text_generation).await?;
                }
                Ok(changed)
            }
            Store::VoicePolish => {
                carry_metadata(
                    conn,
                    codeg_core::voice::settings::SETTINGS_KEY,
                    carry_voice_polish,
                )
                .await
            }
        }
    }
}

// ── programs ────────────────────────────────────────────────────────────────

/// The variable the old adapter read the agent's program from; `None` for a
/// CLI that never had an adapter.
fn old_program_var(cli: Cli) -> Option<&'static str> {
    match cli {
        Cli::Claude => Some("CLAUDE_CODE_EXECUTABLE"),
        Cli::Codex => Some("CODEX_PATH"),
        Cli::Pi => Some("PI_ACP_PI_COMMAND"),
        Cli::OpenCode => None,
    }
}

async fn carry_programs<C: ConnectionTrait>(conn: &C) -> Result<usize, DbError> {
    let mut changed = 0;
    for cli in Cli::ALL {
        let Some(var) = old_program_var(cli) else {
            continue;
        };
        let kind = cli.agent_type();
        // This table keeps the kind JSON-quoted.
        let Some(row) = agent_setting::Entity::find()
            .filter(agent_setting::Column::AgentType.eq(format!("\"{}\"", kind.as_wire())))
            .one(conn)
            .await?
        else {
            continue;
        };
        let Some(Ok(mut env)) = row
            .env_json
            .as_deref()
            .map(serde_json::from_str::<Map<String, Value>>)
        else {
            continue;
        };
        let Some(name) = env
            .keys()
            .find(|key| *key == var || (cfg!(windows) && key.eq_ignore_ascii_case(var)))
            .cloned()
        else {
            continue;
        };
        let Some(program) = env.get(&name).and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        // Codeg's own variable won over the adapter's.
        let overruled = cli
            .path_vars()
            .iter()
            .filter(|own| **own != var)
            .filter_map(|own| env.get(*own).and_then(Value::as_str))
            .any(|own| !own.trim().is_empty());
        // The CLI's bare name is what a launch looks for anyway.
        if !program.is_empty() && program != cli.name() && !overruled {
            // One from a restored or imported database can be another
            // computer's. As the Program setting it would be all a launch
            // tries, so without it detection stays automatic.
            if !is_program_here(program, std::env::var_os("PATH")) {
                tracing::warn!(target: "codeg_lib::native_cutover", agent = %kind.as_wire(), variable = %name, program, "not on this computer; dropped, the agent's program is detected");
            } else if !keep_program(conn, kind, program).await? {
                continue;
            }
        }
        env.remove(&name);
        let env_json = (!env.is_empty()).then(|| Value::Object(env).to_string());
        agent_setting::Entity::update_many()
            .col_expr(agent_setting::Column::EnvJson, Expr::value(env_json))
            .filter(agent_setting::Column::Id.eq(row.id))
            .exec(conn)
            .await?;
        changed += 1;
    }
    Ok(changed)
}

/// Whether a launch would find `program`, read as the detector reads the
/// Program setting: a path, `~` included, or a bare name on `search_path`.
/// A relative path is taken from each launch's folder: it names no one file.
fn is_program_here(program: &str, search_path: Option<OsString>) -> bool {
    let path = crate::paths::expand_home_path_with(program, dirs::home_dir().as_deref());
    if path.is_absolute() {
        return path.is_file();
    }
    !program.contains(['/', '\\']) && which::which_in(program, search_path, "").is_ok()
}

/// Make `program` the kind's Program setting, unless the user has set the
/// agent's program up since. `false` when the settings can't be read: then
/// the variable stays where it is.
async fn keep_program<C: ConnectionTrait>(
    conn: &C,
    kind: AgentType,
    program: &str,
) -> Result<bool, DbError> {
    let mut stored = match app_metadata_service::get_value_conn(conn, BINARY_SETTINGS_KEY).await? {
        Some(raw) => match serde_json::from_str::<Value>(&raw) {
            Ok(stored) => stored,
            Err(_) => return Ok(false),
        },
        None => json!({}),
    };
    let Some(instances) = stored
        .as_object_mut()
        .map(|stored| stored.entry("instances").or_insert_with(|| json!({})))
        .and_then(Value::as_object_mut)
    else {
        return Ok(false);
    };
    let instance = AgentInstanceId::default_for(kind).to_string();
    if instances.contains_key(&instance) {
        return Ok(true);
    }
    let settings = BinarySettings {
        source: SourceSetting::default(),
        explicit_path: Some(program.to_owned()),
    };
    instances.insert(instance, json!(settings));
    app_metadata_service::upsert_value(conn, BINARY_SETTINGS_KEY, &stored.to_string()).await?;
    Ok(true)
}

// ── selections in tables ────────────────────────────────────────────────────

/// How a JSON column holds a selection.
#[derive(Clone, Copy)]
enum Shape {
    /// It is one; an assistant's names for it are in a column of their own.
    Selection,
    /// `agent_options` of an `AssistantRunSnapshot`.
    RunSnapshot,
    /// An `AssistantAgentConfig`: `agent_options`, `label_snapshot`.
    AgentConfig,
    /// An automation's or a task's config: the selection's fields among its
    /// own, the composer's names for them in `label_snapshot`.
    Composer,
}

struct Rows {
    name: &'static str,
    table: &'static str,
    column: &'static str,
    /// An `AssistantLabelSnapshot` naming what `column` selects.
    labels: Option<&'static str>,
    shape: Shape,
    /// The field of `column` naming the row's agent, before `kind`.
    kind_field: Option<&'static str>,
    /// SQL: the row's agent.
    kind: &'static str,
    /// SQL: the rows to look at.
    only: &'static str,
    /// Clients merge the row by its `revision`.
    revision: bool,
}

static ROWS: [Rows; 10] = [
    Rows {
        name: "conversations",
        table: "conversation",
        column: "selector_state",
        labels: None,
        shape: Shape::Selection,
        kind_field: None,
        kind: "agent_type",
        only: "agent_type IN ('codex', 'pi')",
        revision: false,
    },
    // What a delegation child that ran as an assistant is resumed with.
    Rows {
        name: "delegated conversations",
        table: "conversation",
        column: "assistant_snapshot",
        labels: None,
        shape: Shape::RunSnapshot,
        kind_field: None,
        kind: "agent_type",
        only: "agent_type IN ('codex', 'pi')",
        revision: false,
    },
    Rows {
        name: "assistants",
        table: "assistant",
        column: "agent_options",
        labels: Some("label_snapshot"),
        shape: Shape::Selection,
        kind_field: None,
        kind: "agent_type",
        only: "TRUE",
        revision: true,
    },
    Rows {
        name: "personal assistants",
        table: "personal_agent",
        column: "agent_options",
        labels: Some("label_snapshot"),
        shape: Shape::Selection,
        kind_field: None,
        kind: "agent_type",
        only: "TRUE",
        revision: true,
    },
    Rows {
        name: "personal assistants' work",
        table: "personal_agent",
        column: "work_agent_options",
        labels: Some("work_label_snapshot"),
        shape: Shape::Selection,
        kind_field: None,
        kind: "work_agent_type",
        only: "TRUE",
        revision: true,
    },
    // The session an assistant goes on in is resumed with its own snapshot.
    Rows {
        name: "personal assistants' sessions",
        table: "personal_agent_segment",
        column: "agent_options",
        labels: None,
        shape: Shape::AgentConfig,
        kind_field: None,
        kind: "agent_type",
        only: "ended_at IS NULL",
        revision: false,
    },
    Rows {
        name: "automations",
        table: "automation",
        column: "config",
        labels: None,
        shape: Shape::Composer,
        kind_field: None,
        kind: "agent_type",
        only: "TRUE",
        revision: false,
    },
    // A task that names no agent takes its folder's settings whole.
    Rows {
        name: "tasks",
        table: "work_task",
        column: "config",
        labels: None,
        shape: Shape::Composer,
        kind_field: Some("agent_type"),
        kind: "NULL",
        only: "TRUE",
        revision: false,
    },
    Rows {
        name: "task templates",
        table: "work_task_template",
        column: "config",
        labels: None,
        shape: Shape::Composer,
        kind_field: Some("agent_type"),
        kind: "NULL",
        only: "TRUE",
        revision: false,
    },
    Rows {
        name: "task settings",
        table: "work_task_settings",
        column: "config",
        labels: None,
        shape: Shape::Composer,
        kind_field: Some("default_agent_type"),
        kind: "(SELECT default_agent_type FROM folder \
               WHERE folder.id = work_task_settings.folder_id)",
        only: "TRUE",
        revision: false,
    },
];

impl Rows {
    async fn carry<C: ConnectionTrait>(&self, conn: &C) -> Result<usize, DbError> {
        let Rows {
            table,
            column,
            kind,
            only,
            ..
        } = self;
        let labels = self.labels.unwrap_or("NULL");
        let rows = conn
            .query_all_raw(Statement::from_string(
                DbBackend::Sqlite,
                format!(
                    "SELECT id, {kind}, {column}, {labels} FROM {table} \
                     WHERE {column} IS NOT NULL AND {only}"
                ),
            ))
            .await?;
        let mut changed = 0;
        for row in rows {
            let id: i64 = row.try_get_by_index(0)?;
            let kind: Option<String> = row.try_get_by_index(1)?;
            let doc: String = row.try_get_by_index(2)?;
            let labels: Option<String> = row.try_get_by_index(3)?;
            let Some((doc, labels)) = self.convert(kind.as_deref(), &doc, labels.as_deref()) else {
                continue;
            };
            let mut set = format!("{column} = ?");
            let mut values: Vec<sea_orm::Value> = vec![doc.into()];
            if let (Some(column), Some(labels)) = (self.labels, labels) {
                set.push_str(&format!(", {column} = ?"));
                values.push(labels.into());
            }
            if self.revision {
                set.push_str(", revision = revision + 1");
            }
            values.push(id.into());
            conn.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                format!("UPDATE {table} SET {set} WHERE id = ?"),
                values,
            ))
            .await?;
            changed += 1;
        }
        Ok(changed)
    }

    /// The row's document and names with the selection converted; `None` when
    /// there is nothing to change, or something in it can't be read.
    fn convert(
        &self,
        kind: Option<&str>,
        doc: &str,
        labels: Option<&str>,
    ) -> Option<(String, Option<String>)> {
        let mut doc: Value = serde_json::from_str(doc).ok()?;
        let mut labels: Option<Value> = labels.map(serde_json::from_str).transpose().ok()?;
        let kind = self
            .kind_field
            .and_then(|field| doc.get(field))
            .and_then(Value::as_str)
            .or(kind)?;
        let kind = kind.parse::<AgentInstanceId>().ok()?.kind();
        convert_document(self.shape, kind, &mut doc, labels.as_mut())
            .then(|| (doc.to_string(), labels.map(|labels| labels.to_string())))
    }
}

/// Convert the selection in `doc` and the names beside it; whether it changed.
fn convert_document(
    shape: Shape,
    kind: AgentType,
    doc: &mut Value,
    labels: Option<&mut Value>,
) -> bool {
    let selection = match shape {
        Shape::Selection | Shape::Composer => Some(&mut *doc),
        Shape::RunSnapshot | Shape::AgentConfig => doc.get_mut("agent_options"),
    };
    let Some(change) = selection
        .and_then(Value::as_object_mut)
        .and_then(|selection| Change::apply(kind, selection))
    else {
        return false;
    };
    match shape {
        Shape::RunSnapshot => {}
        Shape::Selection => {
            if let Some(labels) = labels {
                change.rename_assistant_labels(labels);
            }
        }
        Shape::AgentConfig => {
            if let Some(labels) = doc.get_mut("label_snapshot") {
                change.rename_assistant_labels(labels);
            }
        }
        Shape::Composer => {
            if let Some(labels) = doc.get_mut("label_snapshot") {
                change.rename_composer_labels(labels);
            }
        }
    }
    true
}

/// A selection before and after [`to_native`].
struct Change {
    before: ConversationSelection,
    after: ConversationSelection,
}

impl Change {
    /// Convert the selection among `fields`, leaving the other fields alone.
    /// `None` when it is native already or can't be read.
    fn apply(kind: AgentType, fields: &mut Map<String, Value>) -> Option<Self> {
        // A conversation's own is camelCase, all others snake_case.
        let camel = ["modeId", "composerModeId", "configValues"];
        let [mode, composer, values] = if camel.iter().any(|name| fields.contains_key(*name)) {
            camel
        } else {
            ["mode_id", "composer_mode_id", "config_values"]
        };
        let text = |name: &str| match fields.get(name) {
            None | Some(Value::Null) => Some(None),
            Some(Value::String(text)) => Some(Some(text.clone())),
            Some(_) => None,
        };
        let before = ConversationSelection {
            mode_id: text(mode)?,
            composer_mode_id: text(composer)?,
            picked_mode: None,
            config_values: match fields.get(values) {
                None | Some(Value::Null) => Default::default(),
                Some(values) => serde_json::from_value(values.clone()).ok()?,
            },
            unchosen: Default::default(),
        };
        let after = to_native(kind, before.clone());
        if after == before {
            return None;
        }
        if after.mode_id != before.mode_id {
            fields.insert(mode.to_owned(), json!(after.mode_id));
        }
        if after.composer_mode_id != before.composer_mode_id {
            fields.insert(composer.to_owned(), json!(after.composer_mode_id));
        }
        if after.config_values != before.config_values {
            fields.insert(values.to_owned(), json!(after.config_values));
        }
        Some(Self { before, after })
    }

    /// `option`'s new value, when it has another than before.
    fn new_value(&self, option: &str) -> Option<&str> {
        let after = self.after.config_values.get(option)?;
        (self.before.config_values.get(option) != Some(after)).then_some(after.as_str())
    }

    /// The effort option moved to its native id.
    fn effort_moved(&self) -> bool {
        self.before.config_values.contains_key(OLD_EFFORT)
            && !self.after.config_values.contains_key(OLD_EFFORT)
    }

    /// Follow the change in an `AssistantLabelSnapshot`, which has to list
    /// exactly what is selected (`AssistantAgentConfig::validate`).
    fn rename_assistant_labels(&self, labels: &mut Value) {
        let Some(labels) = labels.as_object_mut() else {
            return;
        };
        if self.after.mode_id != self.before.mode_id {
            let name = self.after.mode_id.as_deref().map(|id| value_name(MODE, id));
            labels.insert("mode".to_owned(), json!(name));
        }
        let Some(options) = labels
            .entry("options")
            .or_insert_with(|| json!([]))
            .as_array_mut()
        else {
            return;
        };
        let is = |option: &Value, id: &str| option.get("id").and_then(Value::as_str) == Some(id);
        if self.effort_moved() {
            if self.before.config_values.contains_key(EFFORT) {
                options.retain(|option| !is(option, OLD_EFFORT));
            } else {
                for option in options.iter_mut().filter(|option| is(option, OLD_EFFORT)) {
                    option["id"] = json!(EFFORT);
                }
            }
        }
        if !self.after.config_values.contains_key(OLD_ULTRAFAST) {
            options.retain(|option| !is(option, OLD_ULTRAFAST));
        }
        for id in [MODE, SPEED, THOUGHT_OPTION] {
            let Some(value) = self.new_value(id) else {
                continue;
            };
            let name = value_name(id, value);
            if let Some(option) = options.iter_mut().find(|option| is(option, id)) {
                option["value_label"] = json!(name);
            } else if id == THOUGHT_OPTION {
                options.push(json!({
                    "id": THOUGHT_OPTION,
                    "kind": "select",
                    "name": "Thinking",
                    "value_label": name,
                }));
            }
        }
    }

    /// Follow the change in the names a composer saved for an automation or a
    /// task: `{mode_label?, config_labels?: {<option id>: <value's name>}}`.
    fn rename_composer_labels(&self, labels: &mut Value) {
        let Some(labels) = labels.as_object_mut() else {
            return;
        };
        if self.after.mode_id != self.before.mode_id {
            match self.after.mode_id.as_deref() {
                Some(id) => {
                    labels.insert("mode_label".to_owned(), json!(value_name(MODE, id)));
                }
                None => {
                    labels.remove("mode_label");
                }
            }
        }
        if self.effort_moved() {
            if let Some(names) = labels.get_mut("config_labels").and_then(Value::as_object_mut) {
                if let Some(name) = names.remove(OLD_EFFORT) {
                    names.entry(EFFORT).or_insert(name);
                }
            }
        }
        if !self.after.config_values.contains_key(OLD_ULTRAFAST) {
            if let Some(names) = labels.get_mut("config_labels").and_then(Value::as_object_mut) {
                names.remove(OLD_ULTRAFAST);
            }
        }
        for id in [MODE, SPEED, THOUGHT_OPTION] {
            let Some(value) = self.new_value(id) else {
                continue;
            };
            if let Some(names) = labels
                .entry("config_labels")
                .or_insert_with(|| json!({}))
                .as_object_mut()
            {
                names.insert(id.to_owned(), json!(value_name(id, value)));
            }
        }
    }
}

// ── selections in app_metadata ──────────────────────────────────────────────

/// Convert the values under `key` and `key:…`; `convert` tells whether it
/// changed one. An unreadable value stays.
async fn carry_metadata<C: ConnectionTrait>(
    conn: &C,
    key: &str,
    convert: fn(&mut Value) -> bool,
) -> Result<usize, DbError> {
    let scoped = format!("{key}:");
    let rows = app_metadata::Entity::find()
        .filter(app_metadata::Column::Key.starts_with(key))
        .filter(app_metadata::Column::DeletedAt.is_null())
        .all(conn)
        .await?;
    let mut changed = 0;
    for row in rows {
        if row.key != key && !row.key.starts_with(&scoped) {
            continue;
        }
        let Ok(mut value) = serde_json::from_str::<Value>(&row.value) else {
            continue;
        };
        if convert(&mut value) {
            app_metadata_service::upsert_value(conn, &row.key, &value.to_string()).await?;
            changed += 1;
        }
    }
    Ok(changed)
}

/// `{<agent>: {agent_instance?, mode_id?, config_values?}}`.
fn carry_delegation_defaults(defaults: &mut Value) -> bool {
    let Some(defaults) = defaults.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    for (kind, selection) in defaults.iter_mut() {
        if let Some(kind) = AgentType::from_wire(kind) {
            changed |= convert_document(Shape::Selection, kind, selection, None);
        }
    }
    changed
}

/// A generator's settings; `agent` is an `AssistantAgentConfig` or null.
fn carry_text_generation(settings: &mut Value) -> bool {
    let Some(agent) = settings.get_mut("agent") else {
        return false;
    };
    let Some(kind) = agent
        .get("agent_type")
        .and_then(Value::as_str)
        .and_then(AgentType::from_wire)
    else {
        return false;
    };
    convert_document(Shape::AgentConfig, kind, agent, None)
}

/// The voice input settings (v0.60.0): `polish` holds its agent as a
/// generator's settings do.
fn carry_voice_polish(settings: &mut Value) -> bool {
    settings
        .get_mut("polish")
        .is_some_and(carry_text_generation)
}

#[cfg(test)]
mod tests;
