//! OpenCode Go's limits: `GET https://opencode.ai/zen/go/v1/usage` with a key
//! OpenCode itself would serve Go with.
//!
//! The keys come from where OpenCode keeps them, in this order: the
//! credential database's selected `opencode` (Console) and `opencode-go`
//! keys, then the `opencode-go` API entry of `auth.json` — or, without one,
//! `OPENCODE_API_KEY`. A 401 or 403 moves on to the next key; a 403 on the
//! last one means the key has no Go subscription. Keys are never refreshed:
//! they are API keys.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;

use crate::models::agent::AgentType;
use crate::usage_limits::http;
use crate::usage_limits::model::{
    NotApplicable, UsageFigures, UsageProblem, UsageWindow, WindowKind,
};
use crate::usage_limits::ownership::EffectiveEnv;

use super::{clamp_percent, digest, number, report_id, time, Attempt, Failure, Fetched};

const USAGE_URL: &str = "https://opencode.ai/zen/go/v1/usage";
const HOSTS: &[&str] = &["opencode.ai"];
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const DB_BUSY_TIMEOUT: Duration = Duration::from_millis(100);
const DB_FILE: &str = "opencode.db";
const GO_INTEGRATION: &str = "opencode-go";
/// The Console a stored key must belong to, and the retired host OpenCode maps
/// onto it.
const CONSOLE_SERVER: &str = "https://opencode.ai/console";
const RETIRED_CONSOLE_SERVER: &str = "https://console.opencode.ai";
/// The selected credential of an integration: rows without the `active` flag
/// predate it.
const SELECTED_CREDENTIAL: &str = "SELECT value FROM credential \
     WHERE integration_id = ?1 AND active IS NOT 0 \
     ORDER BY active DESC, time_created DESC, id DESC LIMIT 1";
const SESSION_MINS: u32 = 300;
const WEEK_MINS: u32 = 10_080;

/// One OpenCode data directory, as the agent is launched.
#[derive(Clone, PartialEq, Eq)]
pub struct OpenCodeLocation {
    /// `<XDG_DATA_HOME>/opencode`: `auth.json` and, by default, the database.
    pub data_dir: PathBuf,
    /// `OPENCODE_DB` — taken from the data dir when relative — else
    /// `opencode.db` there; `None` for `:memory:`.
    pub database: Option<PathBuf>,
    /// `OPENCODE_AUTH_CONTENT`: replaces `auth.json` and keeps the database's
    /// keys out, when it is JSON.
    inline_auth: Option<String>,
    /// `OPENCODE_API_KEY`: the Go key when `auth.json` holds none.
    env_key: Option<String>,
}

// Hand-written so a key never reaches a log line or a panic message.
impl std::fmt::Debug for OpenCodeLocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenCodeLocation")
            .field("data_dir", &self.data_dir)
            .field("database", &self.database)
            .field("inline_auth", &self.inline_auth.is_some())
            .field("env_key", &self.env_key.is_some())
            .finish()
    }
}

impl OpenCodeLocation {
    pub fn from_env(env: &EffectiveEnv) -> Option<Self> {
        let data_dir =
            crate::acp::file_system_runtime::agent_home_dir(AgentType::OpenCode, env.overrides())?;
        let database = match env.get("OPENCODE_DB") {
            Some(":memory:") => None,
            // `path.resolve(data, name)`: an absolute name stands on its own.
            Some(name) => Some(data_dir.join(name)),
            None => Some(data_dir.join(DB_FILE)),
        };
        let secret = |key: &str| {
            env.get(key)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        Some(Self {
            data_dir,
            database,
            inline_auth: env.get("OPENCODE_AUTH_CONTENT").map(str::to_string),
            env_key: secret("OPENCODE_API_KEY"),
        })
    }

    /// Inline auth that is not JSON is ignored, as OpenCode ignores it.
    fn inline(&self) -> Option<Value> {
        let raw = self.inline_auth.as_deref()?;
        serde_json::from_str::<Value>(raw).ok().filter(Value::is_object)
    }

    pub fn auth_file(&self) -> PathBuf {
        self.data_dir.join("auth.json")
    }

    pub fn report_id(&self) -> String {
        let database = self
            .database
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        let inline = if self.inline_auth.is_some() {
            "inline"
        } else {
            ""
        };
        report_id(
            "opencode",
            &format!("{}\0{database}\0{inline}", self.data_dir.display()),
        )
    }
}

/// Whether an OpenCode launched with `env` cannot be measured. Its env doesn't
/// tell an OpenCode Go login apart from another route: the Go key is itself an
/// API key, and which provider a session uses is its model's choice. A bound
/// codeg model provider is decided before this (`ownership::decide`).
pub fn not_subscription(_env: &EffectiveEnv) -> Option<NotApplicable> {
    None
}

/// Whether there is any key to ask with — for discovery, without a request.
pub async fn has_login(location: &OpenCodeLocation) -> bool {
    !read_keys(location).await.is_empty()
}

/// The `opencode-go` entry of an `auth.json` document, when it is an API key.
pub fn auth_go_key(document: &Value) -> Option<String> {
    let entry = document.get(GO_INTEGRATION)?;
    if entry.get("type").and_then(Value::as_str) != Some("api") {
        return None;
    }
    entry
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_string)
}

/// A credential row's value, when it is a key for opencode.ai's own Console
/// (`{"type":"key","key":…,"metadata":{"server":…}}`). OpenCode 2 tags a
/// stored key `key`; a sign-in (`oauth`) is not one.
pub fn stored_key(value: &str) -> Option<String> {
    let value: Value = serde_json::from_str(value).ok()?;
    if value.get("type").and_then(Value::as_str) != Some("key") {
        return None;
    }
    // A key for another Console never goes to opencode.ai.
    if let Some(server) = value
        .get("metadata")
        .and_then(|metadata| metadata.get("server"))
        .and_then(Value::as_str)
    {
        let url = url::Url::parse(server).ok()?;
        let normalized = format!(
            "{}{}",
            url.origin().ascii_serialization(),
            url.path().trim_end_matches('/')
        );
        if normalized != CONSOLE_SERVER && normalized != RETIRED_CONSOLE_SERVER {
            return None;
        }
    }
    value
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_string)
}

/// The database at `path`, to read: `None` when it is missing.
fn open(path: &Path) -> Option<Connection> {
    if !path.is_file() {
        return None;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags).ok()?;
    let _ = conn.busy_timeout(DB_BUSY_TIMEOUT);
    Some(conn)
}

/// The value of the credential selected for `integration`. A database that is
/// locked or of another shape has none.
fn selected(conn: &Connection, integration: &str) -> Option<String> {
    conn.query_row(SELECTED_CREDENTIAL, [integration], |row| row.get(0))
        .optional()
        .ok()
        .flatten()
}

/// The selected `opencode` and `opencode-go` keys in the database, in that
/// order.
fn stored_keys(path: &Path) -> Vec<String> {
    let Some(conn) = open(path) else {
        return Vec::new();
    };
    ["opencode", GO_INTEGRATION]
        .into_iter()
        .filter_map(|integration| stored_key(&selected(&conn, integration)?))
        .collect()
}

/// Every credential in the database that is switched on, as it is stored, or
/// those the environment hands OpenCode in their place.
pub fn credential_rows(location: &OpenCodeLocation) -> Vec<String> {
    if let Some(document) = location.inline() {
        let is_empty = document.as_object().is_none_or(|entries| entries.is_empty());
        return if is_empty { Vec::new() } else { vec![document.to_string()] };
    }
    let conn = location.database.as_deref().and_then(open);
    let read = |conn: Connection| -> rusqlite::Result<Vec<String>> {
        let query = "SELECT integration_id || ' ' || value FROM credential \
                     WHERE active IS NOT 0 ORDER BY id";
        let mut stored = conn.prepare(query)?;
        let rows = stored.query_map([], |row| row.get(0))?;
        rows.collect()
    };
    conn.and_then(|conn| read(conn).ok()).unwrap_or_default()
}

/// Whether OpenCode has a credential of its own for the provider `id`: it
/// takes that one before the key in its config.
pub fn has_credential(location: &OpenCodeLocation, id: &str) -> bool {
    match location.inline() {
        Some(document) => document.get(id).is_some(),
        None => location
            .database
            .as_deref()
            .and_then(open)
            .is_some_and(|conn| selected(&conn, id).is_some()),
    }
}

/// Every key OpenCode could serve Go with, in the order they are tried,
/// without duplicates.
async fn read_keys(location: &OpenCodeLocation) -> Vec<String> {
    let inline = location.inline();
    let mut keys = Vec::new();
    // Inline auth overrides local credentials, the Console's included.
    if inline.is_none() {
        if let Some(path) = location.database.clone() {
            keys.extend(
                tokio::task::spawn_blocking(move || stored_keys(&path))
                    .await
                    .unwrap_or_default(),
            );
        }
    }
    let document = match inline {
        Some(document) => Some(document),
        None => tokio::fs::read_to_string(location.auth_file())
            .await
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok()),
    };
    // OpenCode lays stored API keys over the environment's.
    let go_key = document
        .as_ref()
        .and_then(auth_go_key)
        .or_else(|| location.env_key.clone());
    keys.extend(go_key);
    let mut unique: Vec<String> = Vec::with_capacity(keys.len());
    for key in keys {
        if !unique.contains(&key) {
            unique.push(key);
        }
    }
    unique
}

/// The figures of key `key` belong to.
pub fn fingerprint(key: &str) -> String {
    digest(&["opencode-go", key])
}

pub async fn fetch(location: &OpenCodeLocation, now: DateTime<Utc>) -> Attempt {
    let keys = read_keys(location).await;
    if keys.is_empty() {
        return Attempt {
            fingerprint: None,
            result: Err(Failure::new(UsageProblem::NotSignedIn)),
        };
    }
    let mut last = None;
    for key in &keys {
        let (refused, result) = ask(key, now).await;
        let result = result.map_err(|failure| failure.redacted(key));
        last = Some(Attempt {
            fingerprint: Some(fingerprint(key)),
            result,
        });
        if !refused {
            break;
        }
    }
    let attempt = last.expect("at least one key was asked");
    // The keys changed while the requests were out: whatever came back is the
    // old keys', and is not kept under the new ones. The endpoint's wait is
    // the location's, whoever is signed in.
    let now_keys = read_keys(location).await;
    if now_keys != keys {
        let retry_after_secs = match &attempt.result {
            Err(failure) => failure.retry_after_secs,
            Ok(_) => 0,
        };
        // No fingerprint: which key the next read answers with is not
        // known, and the kept figures may be a key no longer there.
        return Attempt {
            fingerprint: None,
            result: Err(Failure {
                problem: UsageProblem::Failed {
                    message: "the sign-in changed during the read".into(),
                },
                retry_after_secs,
                claude_rate_limited: false,
            }),
        };
    }
    attempt
}

/// One request with `key`; `true` when the key was refused (401 / 403), so
/// the next key may be asked.
async fn ask(key: &str, now: DateTime<Utc>) -> (bool, Result<Fetched, Failure>) {
    let headers = [
        ("Authorization", format!("Bearer {key}")),
        ("Accept", "application/json".to_string()),
    ];
    let answer = match http::get(USAGE_URL, HOSTS, &headers, key, REQUEST_TIMEOUT).await {
        Ok(answer) => answer,
        Err(problem) => return (false, Err(Failure::new(problem))),
    };
    if matches!(answer.status, 401 | 403) {
        return (
            true,
            Err(Failure::new(refusal(answer.status, &answer.body))),
        );
    }
    if answer.status == 429 {
        return (
            false,
            Err(Failure {
                problem: UsageProblem::Failed {
                    message: "rate limited".into(),
                },
                retry_after_secs: http::retry_after_secs(answer.retry_after.as_deref(), now),
                claude_rate_limited: false,
            }),
        );
    }
    if let Some(problem) = http::status_problem(&answer, key) {
        return (false, Err(Failure::new(problem)));
    }
    if answer.body.trim_start().starts_with('<') {
        return (
            false,
            Err(Failure::failed("the usage endpoint answered HTML")),
        );
    }
    let result = serde_json::from_str::<Value>(&answer.body)
        .map_err(|_| Failure::failed("the usage endpoint did not answer JSON"))
        .and_then(|body| parse_usage(&body))
        .map(|figures| Fetched {
            figures,
            account_label: None,
            plan_label: Some("Go".to_string()),
        });
    (false, result)
}

/// What a 401 / 403 means. The error's type is the vendor's own verdict;
/// without one a 403 is a key with no Go subscription (a valid Zen key can
/// exist without one).
pub fn refusal(status: u16, body: &str) -> UsageProblem {
    let kind = serde_json::from_str::<Value>(body).ok().and_then(|body| {
        body.get("error")
            .and_then(|error| error.get("type"))
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    match kind.as_deref() {
        Some("EntitlementError") => UsageProblem::NoSubscription { message: None },
        Some("AuthError") => UsageProblem::Rejected { status },
        _ if status == 403 => UsageProblem::NoSubscription { message: None },
        _ => UsageProblem::Rejected { status },
    }
}

/// The figures in a `zen/go/v1/usage` answer: `usage.{rolling, weekly,
/// monthly}` each `{percent, resetsAt}`. The rolling window is five hours;
/// the monthly one has no fixed length. A window that does not parse is left
/// out, not fatal.
pub fn parse_usage(body: &Value) -> Result<UsageFigures, Failure> {
    let usage = body
        .get("usage")
        .filter(|usage| usage.is_object())
        .ok_or_else(|| Failure::failed("the usage endpoint answered no usage"))?;
    let mut windows = Vec::new();
    for (field, id, kind, label, mins) in [
        (
            "rolling",
            "five_hour",
            WindowKind::Session,
            "Session",
            Some(SESSION_MINS),
        ),
        (
            "weekly",
            "weekly",
            WindowKind::Weekly,
            "Weekly",
            Some(WEEK_MINS),
        ),
        ("monthly", "monthly", WindowKind::Monthly, "Monthly", None),
    ] {
        let Some(meter) = usage.get(field).filter(|meter| meter.is_object()) else {
            continue;
        };
        let Some(percent) = number(meter.get("percent")) else {
            continue;
        };
        windows.push(UsageWindow {
            id: id.to_string(),
            kind,
            label: label.to_string(),
            scope_label: None,
            used_percent: clamp_percent(percent),
            resets_at: time(meter.get("resetsAt")),
            duration_mins: mins,
            model_scope: Vec::new(),
        });
    }
    if windows.is_empty() {
        return Err(Failure::failed("the usage endpoint answered no windows"));
    }
    Ok(UsageFigures {
        windows,
        ..UsageFigures::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::{BTreeMap, HashMap};

    fn fixture() -> Value {
        serde_json::from_str(include_str!("fixtures/opencode_go_usage.json")).unwrap()
    }

    #[test]
    fn the_three_windows_map_by_name() {
        let figures = parse_usage(&fixture()).unwrap();
        let ids: Vec<&str> = figures.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["five_hour", "weekly", "monthly"]);
        let kinds: Vec<WindowKind> = figures.windows.iter().map(|w| w.kind).collect();
        assert_eq!(
            kinds,
            [WindowKind::Session, WindowKind::Weekly, WindowKind::Monthly]
        );
        assert_eq!(figures.windows[0].used_percent, 21.0);
        assert_eq!(figures.windows[0].duration_mins, Some(300));
        assert_eq!(
            figures.windows[0].resets_at.unwrap().to_rfc3339(),
            "2026-09-26T20:00:00+00:00"
        );
        assert_eq!(figures.windows[1].used_percent, 42.0);
        assert_eq!(figures.windows[2].used_percent, 100.0);
        assert_eq!(figures.windows[2].duration_mins, None);
        assert!(figures.balances.is_empty());
    }

    #[test]
    fn a_bad_window_is_left_out_and_no_usage_is_a_failure() {
        let body = json!({"usage": {
            "rolling": {"percent": "x", "resetsAt": "2026-09-26T20:00:00Z"},
            "weekly": {"percent": 130, "resetsAt": null},
        }});
        let figures = parse_usage(&body).unwrap();
        assert_eq!(figures.windows.len(), 1);
        assert_eq!(figures.windows[0].id, "weekly");
        assert_eq!(figures.windows[0].used_percent, 100.0);
        assert_eq!(figures.windows[0].resets_at, None);
        assert!(parse_usage(&json!({"usage": {}})).is_err());
        assert!(parse_usage(&json!({"error": "x"})).is_err());
    }

    #[test]
    fn refusals_follow_the_error_type_then_the_status() {
        assert_eq!(
            refusal(403, ""),
            UsageProblem::NoSubscription { message: None }
        );
        assert_eq!(refusal(401, ""), UsageProblem::Rejected { status: 401 });
        assert_eq!(
            refusal(403, r#"{"error":{"type":"AuthError","message":"bad key"}}"#),
            UsageProblem::Rejected { status: 403 }
        );
        assert_eq!(
            refusal(401, r#"{"error":{"type":"EntitlementError"}}"#),
            UsageProblem::NoSubscription { message: None }
        );
        assert_eq!(
            refusal(403, r#"{"error":{"type":"Other"}}"#),
            UsageProblem::NoSubscription { message: None }
        );
    }

    #[test]
    fn only_an_api_entry_of_auth_json_is_a_go_key() {
        assert_eq!(
            auth_go_key(&json!({"opencode-go": {"type": "api", "key": " k1 "}})).as_deref(),
            Some("k1")
        );
        assert_eq!(
            auth_go_key(&json!({"opencode-go": {"type": "oauth", "access": "a"}})),
            None
        );
        assert_eq!(
            auth_go_key(&json!({"opencode": {"type": "api", "key": "k"}})),
            None
        );
        assert_eq!(
            auth_go_key(&json!({"opencode-go": {"type": "api", "key": " "}})),
            None
        );
    }

    #[test]
    fn a_stored_key_must_belong_to_opencodes_console() {
        assert_eq!(
            stored_key(r#"{"type":"key","key":"k"}"#).as_deref(),
            Some("k")
        );
        assert_eq!(
            stored_key(r#"{"type":"key","key":"k","metadata":null}"#).as_deref(),
            Some("k")
        );
        for server in [
            "https://opencode.ai/console",
            "https://opencode.ai/console/",
            "https://console.opencode.ai",
        ] {
            let raw = json!({"type": "key", "key": "k", "metadata": {"server": server}});
            assert_eq!(
                stored_key(&raw.to_string()).as_deref(),
                Some("k"),
                "{server}"
            );
        }
        for server in [
            "https://self-hosted.example/console",
            "http://opencode.ai/console",
            "not a url",
        ] {
            let raw = json!({"type": "key", "key": "k", "metadata": {"server": server}});
            assert_eq!(stored_key(&raw.to_string()), None, "{server}");
        }
        assert_eq!(stored_key(r#"{"type":"oauth","access":"a"}"#), None);
        assert_eq!(stored_key(r#"{"type":"api","key":"k"}"#), None);
        assert_eq!(stored_key("not json"), None);
    }

    fn env(overrides: &[(&str, &str)]) -> EffectiveEnv {
        EffectiveEnv::with_parent(
            overrides
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>(),
            HashMap::new(),
        )
    }

    #[test]
    fn the_location_follows_the_launch_env() {
        let data = std::env::temp_dir().join("codeg-usage-opencode-loc");
        let data_str = data.to_str().unwrap();
        let plain = OpenCodeLocation::from_env(&env(&[("XDG_DATA_HOME", data_str)])).unwrap();
        assert_eq!(plain.data_dir, data.join("opencode"));
        assert_eq!(
            plain.database,
            Some(data.join("opencode").join("opencode.db"))
        );
        let relative = OpenCodeLocation::from_env(&env(&[
            ("XDG_DATA_HOME", data_str),
            ("OPENCODE_DB", "other.db"),
        ]))
        .unwrap();
        assert_eq!(
            relative.database,
            Some(data.join("opencode").join("other.db"))
        );
        let elsewhere = std::env::temp_dir().join("elsewhere.db");
        let absolute = OpenCodeLocation::from_env(&env(&[
            ("XDG_DATA_HOME", data_str),
            ("OPENCODE_DB", elsewhere.to_str().unwrap()),
        ]))
        .unwrap();
        assert_eq!(absolute.database, Some(elsewhere));
        let memory = OpenCodeLocation::from_env(&env(&[
            ("XDG_DATA_HOME", data_str),
            ("OPENCODE_DB", ":memory:"),
        ]))
        .unwrap();
        assert_eq!(memory.database, None);
        assert_ne!(plain.report_id(), relative.report_id());
        // A relative data home cannot be followed.
        assert!(OpenCodeLocation::from_env(&env(&[("XDG_DATA_HOME", "rel")])).is_none());
        // Keys never show in debug output.
        let keyed = OpenCodeLocation::from_env(&env(&[
            ("XDG_DATA_HOME", data_str),
            ("OPENCODE_API_KEY", "sk-secret-key"),
        ]))
        .unwrap();
        assert!(!format!("{keyed:?}").contains("sk-secret-key"));
    }

    fn database(path: &Path, rows: &[(&str, Option<i64>, i64, &str)]) {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE credential (id TEXT PRIMARY KEY, integration_id TEXT NOT NULL, \
             active INTEGER, time_created INTEGER NOT NULL, value TEXT NOT NULL);",
        )
        .unwrap();
        for (index, (integration, active, created, value)) in rows.iter().enumerate() {
            conn.execute(
                "INSERT INTO credential (id, integration_id, active, time_created, value) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![format!("c{index}"), integration, active, created, value],
            )
            .unwrap();
        }
    }

    #[tokio::test]
    async fn keys_come_from_the_database_then_auth_json_without_repeats() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("opencode");
        std::fs::create_dir_all(&data).unwrap();
        database(
            &data.join("opencode.db"),
            &[
                // The selected Console key; an older and an unselected one lose.
                ("opencode", Some(1), 5, r#"{"type":"key","key":"console"}"#),
                ("opencode", None, 9, r#"{"type":"key","key":"older"}"#),
                ("opencode", Some(0), 10, r#"{"type":"key","key":"off"}"#),
                // A row from before the flag counts.
                ("opencode-go", None, 3, r#"{"type":"key","key":"go-db"}"#),
                ("openai", Some(1), 1, r#"{"type":"key","key":"other"}"#),
            ],
        );
        std::fs::write(
            data.join("auth.json"),
            r#"{"opencode-go":{"type":"api","key":"go-db"}}"#,
        )
        .unwrap();
        let data_home = dir.path().to_str().unwrap();
        let location = OpenCodeLocation::from_env(&env(&[
            ("XDG_DATA_HOME", data_home),
            ("OPENCODE_API_KEY", "from-env"),
        ]))
        .unwrap();
        // auth.json's key repeats the database's and the env key stands
        // behind auth.json's, so neither is added.
        assert_eq!(read_keys(&location).await, ["console", "go-db"]);
        assert!(has_credential(&location, "openai"));
        assert!(!has_credential(&location, "gw"));

        std::fs::remove_file(data.join("auth.json")).unwrap();
        assert_eq!(read_keys(&location).await, ["console", "go-db", "from-env"]);

        // Inline auth replaces auth.json and keeps the database out.
        let inline = OpenCodeLocation::from_env(&env(&[
            ("XDG_DATA_HOME", data_home),
            (
                "OPENCODE_AUTH_CONTENT",
                r#"{"opencode-go":{"type":"api","key":"inline"}}"#,
            ),
        ]))
        .unwrap();
        assert_eq!(read_keys(&inline).await, ["inline"]);
        assert!(has_credential(&inline, "opencode-go"));
        assert!(!has_credential(&inline, "openai"));
        // Inline auth that is not JSON is ignored.
        let broken = OpenCodeLocation::from_env(&env(&[
            ("XDG_DATA_HOME", data_home),
            ("OPENCODE_AUTH_CONTENT", "{"),
        ]))
        .unwrap();
        assert_eq!(read_keys(&broken).await, ["console", "go-db"]);
        assert!(has_login(&broken).await);

        let empty = tempfile::tempdir().unwrap();
        let nothing =
            OpenCodeLocation::from_env(&env(&[("XDG_DATA_HOME", empty.path().to_str().unwrap())]))
                .unwrap();
        assert!(!has_login(&nothing).await);
        let attempt = fetch(&nothing, Utc::now()).await;
        assert_eq!(attempt.fingerprint, None);
        assert_eq!(
            attempt.result.unwrap_err().problem,
            UsageProblem::NotSignedIn
        );
    }

    #[test]
    fn the_fingerprint_is_the_key() {
        assert_eq!(fingerprint("a"), fingerprint("a"));
        assert_ne!(fingerprint("a"), fingerprint("b"));
    }
}
