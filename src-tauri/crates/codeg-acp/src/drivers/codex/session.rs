//! codex driver: `session` (task D2).
//!
//! What opening a thread sends (DESIGN §3.1, §16.3 "Pool and threads"):
//!
//! - **The launch split.** The whitelisted `-c` keys
//!   ([`super::pool::CONFIG_OVERRIDE_KEYS`]) stay on the process, and the
//!   pool refuses one with an invalid value by its key; every other `-c`
//!   pair of the launch is the thread's, sent in its per-thread `config`
//!   ([`split_launch`]). Provider definitions (`model_providers.<id>…`) go
//!   both ways: a thread saved with a provider is resumed (or forked) only
//!   when its `config` defines it (the 0.179.0 `provider-fallback`
//!   recordings: `modelProviderNotConfigured` without, accepted with), and
//!   no recording shows the process's own `-c` definitions to be enough.
//!   The choice of provider (`model_provider`, `modelProvider`) stays the
//!   process's.
//! - **The thread config** ([`thread_config`]): those settings, the
//!   connection's own variables (`CODEG_CLI_CALLER`, kept out of the shared
//!   process) as `shell_environment_policy.set` and in every MCP server's
//!   `env`, Codeg's MCP servers under normalized names, and the folder trust
//!   (`projects.<root>.trust_level`, D3's [`super::trust`]). A conversation
//!   also goes on by itself when a sub-agent ends ([`wake_when_agents_end`]).
//! - **Paging.** History is read with `itemsView: "full"` lists, oldest
//!   first, so message ordinals match A20b's; a page over the line limit is
//!   asked for again at half the size ([`list_turns`]).
//! - **Archived threads** are unarchived and the call retried once
//!   ([`with_unarchive`]).

use std::collections::BTreeMap;
use std::fmt;

use codeg_protocol::agent::ResolvedLaunch;
use serde_json::{json, Map, Value};

use super::options::{Mode, OptionSources, Overrides};
use super::pool;
use super::transport::{CodexTransport, RequestError};
use super::types::{
    ApprovalsReviewer, AskForApproval, CollaborationMode, ConfigOverrides, SandboxMode,
    SortDirection, ThreadIdParams, ThreadItem, ThreadItemsList, ThreadItemsListParams,
    ThreadStartParams, ThreadTurnsList, ThreadTurnsListParams, ThreadUnarchive, Turn,
    TurnItemsView, TurnStartParams,
};
use crate::driver::McpServer;
use crate::drivers::{CODEG_MCP_AUTO_ALLOWED, CODEG_MCP_CALL_LIMIT, CODEG_MCP_SERVER};

/// The first `thread/turns/list` page size; halved on an oversized page.
pub const TURNS_PAGE: u32 = 20;
/// The first `thread/items/list` page size.
pub const ITEMS_PAGE: u32 = 100;
/// Pages read at most per list, so a cursor that never ends can't spin.
const MAX_PAGES: usize = 10_000;
/// The env key MCP servers and shells get the connection's variables in.
const SHELL_ENV_SET: [&str; 2] = ["shell_environment_policy", "set"];
/// The config table of provider definitions.
const PROVIDERS_KEY: &str = "model_providers";
/// What Codex says about a call on an archived thread.
const ARCHIVED: &str = " is archived";
/// What it says about one that is open in another process (`shadow-x2-writer-lock`).
const OPEN_ELSEWHERE: &str = " already has an active writer";
/// Starts a turn when another agent writes to an idle conversation.
const WAKE: [&str; 2] = ["features", "wake_on_agent_messages"];
/// Codex warns in every thread about a feature it calls unstable.
const NO_UNSTABLE_WARNING: [&str; 1] = ["suppress_unstable_features_warning"];
/// The stand-in transport of a disabled MCP entry that named none: Codex
/// refuses an `mcp_servers` entry without one, even disabled. Never run.
const DISABLED_MCP_COMMAND: &str = "true";

/// What a turn runs with: the `turn/start` fields D3's [`Overrides`] set
/// (model, effort, speed, collaboration mode, resolved against the sources), and
/// the chosen mode (a changed one applies from the next turn).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub service_tier: Option<Option<String>>,
    pub collaboration_mode: Option<CollaborationMode>,
    pub mode: Option<Mode>,
}

impl Settings {
    pub fn of(overrides: &Overrides, sources: &OptionSources) -> Self {
        let mut params = TurnStartParams::default();
        overrides.turn_start(sources, &mut params);
        Self {
            model: params.model,
            effort: params.effort,
            service_tier: params.service_tier,
            collaboration_mode: params.collaboration_mode,
            mode: overrides.mode.clone(),
        }
    }

    /// Whether a steer with these settings may join a turn running with
    /// `running`: nothing differs.
    pub fn steers_into(&self, running: &Settings) -> bool {
        self == running
    }

    /// Put the per-turn fields on a `turn/start`.
    pub fn turn_start(&self, params: &mut TurnStartParams) {
        params.model = self.model.clone();
        params.effort = self.effort.clone();
        params.service_tier = self.service_tier.clone();
        params.collaboration_mode = self.collaboration_mode.clone();
    }
}

/// What D3's [`Overrides`] put on a new thread, kept for the calls that
/// open one again (`thread/resume`, `thread/fork`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadDefaults {
    pub model: Option<String>,
    pub approval_policy: Option<AskForApproval>,
    pub approvals_reviewer: Option<ApprovalsReviewer>,
    pub sandbox: Option<SandboxMode>,
    pub permissions: Option<String>,
}

impl ThreadDefaults {
    pub fn of(overrides: &Overrides, sources: &OptionSources) -> Self {
        let mut params = ThreadStartParams::default();
        overrides.thread_start(sources, &mut params);
        Self {
            model: params.model,
            approval_policy: params.approval_policy,
            approvals_reviewer: params.approvals_reviewer,
            sandbox: params.sandbox,
            permissions: params.permissions,
        }
    }
}

/// A launch with only the process's `-c` pairs left, and the thread's.
#[derive(Clone)]
pub struct SplitLaunch {
    /// What the pool starts (or shares).
    pub launch: ResolvedLaunch,
    /// The settings each thread sends in its `config`.
    pub config: ConfigOverrides,
}

/// The argument count and the config's keys only: the process's arguments
/// and the config both hold provider definitions, which may carry a token.
impl fmt::Debug for SplitLaunch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SplitLaunch")
            .field("args", &self.launch.args.len())
            .field("config", &self.config.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Move the `-c` pairs Codeg doesn't pass to the process into the thread
/// config. A whitelisted pair stays whatever its value, and so does one that
/// isn't `key=value`: the pool refuses an invalid one, naming its key. A
/// provider definition stays and is copied into the thread config too (see
/// the module docs).
pub fn split_launch(launch: &ResolvedLaunch) -> SplitLaunch {
    let mut args = Vec::new();
    let mut config = ConfigOverrides::new();
    let mut iter = launch.args.iter();
    while let Some(arg) = iter.next() {
        let (pair, spelled) = if arg == "-c" || arg == "--config" {
            match iter.next() {
                Some(next) => (next.clone(), vec![arg.clone(), next.clone()]),
                None => {
                    args.push(arg.clone());
                    continue;
                }
            }
        } else if let Some(pair) = arg.strip_prefix("--config=") {
            (pair.to_owned(), vec![arg.clone()])
        } else if let Some(pair) = arg.strip_prefix("-c").filter(|pair| !pair.is_empty()) {
            (pair.to_owned(), vec![arg.clone()])
        } else {
            args.push(arg.clone());
            continue;
        };
        let Some((key, value)) = pair.split_once('=') else {
            args.extend(spelled);
            continue;
        };
        let key = key.trim();
        if key.is_empty() || pool::listed(key) {
            args.extend(spelled);
            if !defines_provider(key) {
                continue;
            }
        }
        insert_path(&mut config, &split_key(key), toml_value(value));
    }
    let mut launch = launch.clone();
    launch.args = args;
    SplitLaunch { launch, config }
}

/// Whether `key` defines a provider (`model_providers.<id>…`), which each
/// thread's `config` repeats.
fn defines_provider(key: &str) -> bool {
    split_key(key).first().is_some_and(|first| first == PROVIDERS_KEY)
}

/// A `-c` value as Codex reads it: TOML, or a plain string when it isn't.
fn toml_value(raw: &str) -> Value {
    let parsed = format!("value = {}", raw.trim())
        .parse::<toml::Table>()
        .ok()
        .and_then(|mut table| table.remove("value"))
        .and_then(|value| serde_json::to_value(value).ok());
    parsed.unwrap_or_else(|| Value::String(raw.to_owned()))
}

/// A dotted key's segments; a `"quoted"` segment keeps its dots.
fn split_key(key: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for ch in key.chars() {
        match ch {
            '"' => quoted = !quoted,
            '.' if !quoted => {
                segments.push(std::mem::take(&mut current).trim().to_owned());
            }
            _ => current.push(ch),
        }
    }
    segments.push(current.trim().to_owned());
    segments
}

/// Set `path` in `map` to `value`, merging objects on the way.
fn insert_path(map: &mut Map<String, Value>, path: &[String], value: Value) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let mut node = map;
    for segment in parents {
        let entry = node
            .entry(segment.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        node = match entry {
            Value::Object(inner) => inner,
            _ => return,
        };
    }
    match (node.get_mut(last), value) {
        (Some(Value::Object(existing)), Value::Object(incoming)) => {
            merge_objects(existing, incoming)
        }
        (_, value) => {
            node.insert(last.clone(), value);
        }
    }
}

/// Merge `incoming` into `existing`, objects recursively.
fn merge_objects(existing: &mut Map<String, Value>, incoming: Map<String, Value>) {
    for (key, value) in incoming {
        match (existing.get_mut(&key), value) {
            (Some(Value::Object(inner)), Value::Object(value)) => merge_objects(inner, value),
            (_, value) => {
                existing.insert(key, value);
            }
        }
    }
}

/// An MCP server name as Codex accepts it in `mcp_servers.<name>`.
pub fn mcp_name(name: &str) -> String {
    let normalized: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if normalized.is_empty() {
        "mcp".to_owned()
    } else {
        normalized
    }
}

/// The per-thread `config` (see the module docs). `trust` is D3's
/// `trust::thread_trust_config`: `("projects", {…})` is merged as is, any
/// other key is the project root and its value the trust level (or the
/// root's table).
pub fn thread_config(
    base: &ConfigOverrides,
    connection_env: &BTreeMap<String, String>,
    mcp_servers: &[McpServer],
    trust: Option<(String, Value)>,
) -> ConfigOverrides {
    let mut config = base.clone();
    if !connection_env.is_empty() {
        let set: Map<String, Value> = connection_env
            .iter()
            .map(|(name, value)| (name.clone(), Value::String(value.clone())))
            .collect();
        let path: Vec<String> = SHELL_ENV_SET.iter().map(|key| (*key).to_owned()).collect();
        insert_path(&mut config, &path, Value::Object(set));
    }
    for server in mcp_servers {
        let (name, mut entry) = mcp_entry(server, connection_env);
        if name == CODEG_MCP_SERVER {
            entry["tools"] = auto_allowed_tools();
            entry["tool_timeout_sec"] = json!(CODEG_MCP_CALL_LIMIT.as_secs());
        }
        insert_path(&mut config, &["mcp_servers".to_owned(), name], entry);
    }
    keep_mcp_transports(&mut config);
    if let Some((key, value)) = trust {
        if key == "projects" {
            insert_path(&mut config, &[key], value);
        } else {
            let value = match value {
                Value::Object(table) => Value::Object(table),
                level => {
                    let mut table = Map::new();
                    table.insert("trust_level".to_owned(), level);
                    Value::Object(table)
                }
            };
            insert_path(&mut config, &["projects".to_owned(), key], value);
        }
    }
    config
}

/// Have Codex start a turn when a sub-agent ends while the conversation is
/// idle, as Claude Code does: otherwise the result waits for the user's next
/// message. The switch is in every version Codeg runs (0.166.0 and later), and
/// off by default. What the user set themselves stays, in their file (`user`:
/// the config Codex read, `config/read`) or for the launch.
pub fn wake_when_agents_end(config: &mut ConfigOverrides, user: Option<&Map<String, Value>>) {
    if says(config, user, &WAKE) {
        return;
    }
    let switches: [&[&str]; 2] = [&WAKE, &NO_UNSTABLE_WARNING];
    for switch in switches {
        if !says(config, user, switch) {
            let path: Vec<String> = switch.iter().map(|key| (*key).to_owned()).collect();
            insert_path(config, &path, Value::Bool(true));
        }
    }
}

/// Whether one of the two configs has a value at `path`.
fn says(config: &ConfigOverrides, user: Option<&Map<String, Value>>, path: &[&str]) -> bool {
    let Some((first, rest)) = path.split_first() else {
        return false;
    };
    [Some(config), user].into_iter().flatten().any(|config| {
        rest.iter()
            .try_fold(config.get(*first), |value, key| {
                value.map(|value| value.get(*key))
            })
            .flatten()
            .is_some_and(|value| !value.is_null())
    })
}

/// codeg-mcp's tools that run without a card ([`CODEG_MCP_AUTO_ALLOWED`]), as
/// its entry's `tools` says it. In Full Access none of its tools asks
/// (`requests::tool_call_allowance`).
fn auto_allowed_tools() -> Value {
    let allowed = json!({ "approval_mode": "approve" });
    CODEG_MCP_AUTO_ALLOWED
        .iter()
        .map(|tool| ((*tool).to_owned(), allowed.clone()))
        .collect::<Map<String, Value>>()
        .into()
}

fn mcp_entry(server: &McpServer, connection_env: &BTreeMap<String, String>) -> (String, Value) {
    match server {
        McpServer::Stdio {
            name,
            command,
            args,
            env,
        } => {
            let mut all_env: Map<String, Value> = env
                .iter()
                .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                .collect();
            for (key, value) in connection_env {
                all_env
                    .entry(key.clone())
                    .or_insert_with(|| Value::String(value.clone()));
            }
            let mut entry = Map::new();
            entry.insert(
                "command".to_owned(),
                Value::String(command.to_string_lossy().into_owned()),
            );
            entry.insert(
                "args".to_owned(),
                Value::Array(args.iter().cloned().map(Value::String).collect()),
            );
            if !all_env.is_empty() {
                entry.insert("env".to_owned(), Value::Object(all_env));
            }
            (mcp_name(name), Value::Object(entry))
        }
        McpServer::Http { name, url, headers } => {
            let mut entry = Map::new();
            entry.insert("url".to_owned(), Value::String(url.clone()));
            if !headers.is_empty() {
                entry.insert(
                    "http_headers".to_owned(),
                    Value::Object(
                        headers
                            .iter()
                            .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                            .collect(),
                    ),
                );
            }
            (mcp_name(name), Value::Object(entry))
        }
    }
}

/// An `mcp_servers` entry with `enabled: false` and no transport gets a
/// stand-in one (Codex refuses the entry otherwise).
fn keep_mcp_transports(config: &mut ConfigOverrides) {
    let Some(Value::Object(servers)) = config.get_mut("mcp_servers") else {
        return;
    };
    for entry in servers.values_mut() {
        let Value::Object(entry) = entry else {
            continue;
        };
        let disabled = entry.get("enabled").and_then(Value::as_bool) == Some(false);
        let has_transport = entry.contains_key("command") || entry.contains_key("url");
        if disabled && !has_transport {
            entry.insert(
                "command".to_owned(),
                Value::String(DISABLED_MCP_COMMAND.to_owned()),
            );
        }
    }
}

/// Leave a one-shot thread without MCP servers: the ones `user` (the config
/// Codex read, `config/read`) and `config` define are disabled, and so are the
/// plugins and apps that bring their own. The user's file stays as it is. A
/// disabled entry repeats its own transport: Codex 0.177.1 and later refuse
/// one without when they reload the config, and another kind of transport
/// would not merge with the user's.
pub fn without_mcp_servers(config: &mut ConfigOverrides, user: Option<&Map<String, Value>>) {
    let mut disabled = Map::new();
    let defined = [user, Some(&*config)]
        .into_iter()
        .flatten()
        .filter_map(|config| config.get("mcp_servers")?.as_object())
        .flatten();
    for (name, server) in defined {
        let mut entry = Map::from_iter([("enabled".to_owned(), Value::Bool(false))]);
        for key in ["command", "url"] {
            if let Some(transport) = server.get(key).filter(|value| value.is_string()) {
                entry.insert(key.to_owned(), transport.clone());
                disabled.insert(name.clone(), Value::Object(entry.clone()));
            }
        }
    }
    let off = [
        ("mcp_servers", disabled),
        (
            "features",
            Map::from_iter(["plugins", "apps"].map(|name| (name.to_owned(), Value::Bool(false)))),
        ),
    ];
    for (table, entries) in off {
        if !entries.is_empty() {
            insert_path(config, &[table.to_owned()], Value::Object(entries));
        }
    }
}

/// Whether Codex refused a call because the thread is archived.
pub fn is_archived(error: &RequestError) -> bool {
    error
        .rpc()
        .is_some_and(|error| error.message.contains(ARCHIVED))
}

/// Whether Codex refused to open a thread because another process has it open.
pub fn is_open_elsewhere(error: &RequestError) -> bool {
    error
        .rpc()
        .is_some_and(|error| error.message.contains(OPEN_ELSEWHERE))
}

/// Run `call`; on an "archived" refusal, `thread/unarchive` and run it once
/// more.
pub async fn with_unarchive<T, F, Fut>(
    transport: &CodexTransport,
    thread_id: &str,
    mut call: F,
) -> Result<T, RequestError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, RequestError>>,
{
    match call().await {
        Err(error) if is_archived(&error) => {
            transport
                .call::<ThreadUnarchive>(&ThreadIdParams::new(thread_id))
                .await?;
            call().await
        }
        outcome => outcome,
    }
}

/// Every turn of the thread with its items (`itemsView: "full"`, oldest
/// first). A page over the line limit is asked for at half the size; when
/// even one turn is too big, its items are read through
/// `thread/items/list`.
pub async fn list_turns(
    transport: &CodexTransport,
    thread_id: &str,
) -> Result<Vec<Turn>, RequestError> {
    let mut turns = Vec::new();
    let mut cursor: Option<String> = None;
    let mut limit = TURNS_PAGE;
    for _ in 0..MAX_PAGES {
        let params = ThreadTurnsListParams {
            thread_id: thread_id.to_owned(),
            cursor: cursor.clone(),
            limit: Some(limit),
            sort_direction: Some(SortDirection::Asc),
            items_view: Some(TurnItemsView::Full),
        };
        let listed = transport.call::<ThreadTurnsList>(&params).await;
        match listed {
            Ok(page) => {
                turns.extend(page.data);
                match page.next_cursor {
                    Some(next) if !next.is_empty() => cursor = Some(next),
                    _ => return Ok(turns),
                }
            }
            Err(RequestError::ResponseTooLarge { .. }) if limit > 1 => limit = (limit / 2).max(1),
            Err(RequestError::ResponseTooLarge { .. }) => {
                // One turn is over the limit: its shape without items, then
                // its items one page at a time.
                let mut page = transport
                    .call::<ThreadTurnsList>(&ThreadTurnsListParams {
                        items_view: Some(TurnItemsView::NotLoaded),
                        ..params
                    })
                    .await?;
                for turn in &mut page.data {
                    turn.items = list_turn_items(transport, thread_id, &turn.id).await?;
                }
                turns.extend(page.data);
                match page.next_cursor {
                    Some(next) if !next.is_empty() => cursor = Some(next),
                    _ => return Ok(turns),
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(turns)
}

/// The thread's turn `turn_id` as Codex has it now, without its items; `None`
/// when it isn't among the newest.
pub async fn find_turn(
    transport: &CodexTransport,
    thread_id: &str,
    turn_id: &str,
) -> Result<Option<Turn>, RequestError> {
    let params = ThreadTurnsListParams {
        thread_id: thread_id.to_owned(),
        cursor: None,
        limit: Some(TURNS_PAGE),
        sort_direction: Some(SortDirection::Desc),
        items_view: Some(TurnItemsView::NotLoaded),
    };
    let page = transport.call::<ThreadTurnsList>(&params).await?;
    Ok(page.data.into_iter().find(|turn| turn.id == turn_id))
}

/// Every item of one turn, oldest first (`thread/items/list{turnId}`, every
/// page).
pub async fn list_turn_items(
    transport: &CodexTransport,
    thread_id: &str,
    turn_id: &str,
) -> Result<Vec<ThreadItem>, RequestError> {
    let mut items = Vec::new();
    let mut cursor: Option<Value> = None;
    let mut limit = ITEMS_PAGE;
    for _ in 0..MAX_PAGES {
        let params = ThreadItemsListParams {
            thread_id: thread_id.to_owned(),
            turn_id: Some(turn_id.to_owned()),
            cursor: cursor.clone(),
            limit: Some(limit),
            sort_direction: Some(SortDirection::Asc),
        };
        let listed = transport.call::<ThreadItemsList>(&params).await;
        match listed {
            Ok(page) => {
                items.extend(page.data.into_iter().map(|entry| entry.item));
                match page.next_cursor {
                    Some(next) if !next.is_empty() => cursor = Some(Value::String(next)),
                    _ => return Ok(items),
                }
            }
            Err(RequestError::ResponseTooLarge { .. }) if limit > 1 => limit = (limit / 2).max(1),
            Err(error) => return Err(error),
        }
    }
    Ok(items)
}
