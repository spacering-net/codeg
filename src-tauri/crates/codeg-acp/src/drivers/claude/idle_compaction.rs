//! claude driver: compacting a long conversation nobody has written in for a
//! while.
//!
//! What a session sends stays in the prompt cache for an hour at most. Left
//! alone, Claude Code compacts a long conversation shortly before that is
//! over, while reading it still costs little: the next message then goes out
//! with a summary instead of all that was said. It only does so under its own
//! apps, so here the session is told to `/compact`, by the same rules
//! ([`verdict`]) and under the CLI's own switches ([`Switches`]).
//!
//! Each request of the root agent has one chance, [`DELAY`] after it was
//! answered ([`Cache`]). What stands in the way then loses it: the next
//! request brings the next.
//!
//! **Nobody is told.** No turn is opened for it, so nothing that waits for a
//! turn to start or end hears of it. The transcript has what the CLI's own
//! has: the command and the compaction (`TurnState::compact_unasked`).
//!
//! **Whoever uses the session comes first** ([`make_way`]): a compaction that
//! runs is given up, and none begins until they are done.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{ItemBody, ItemStatus};
use serde_json::{Map, Value};
use tokio::time::Instant;

use super::options::SETTINGS_TIMEOUT;
use super::turn::{Attended, TurnState, STOP_GRACE};
use super::ClaudeSession;
use crate::acp::connection::session_host;
use crate::driver::shell::ConnectionShell;
use crate::sources::out;

/// What the session is sent.
pub const COMMAND: &str = "/compact";

/// How long after a request the conversation is compacted: before the hour is
/// over, with time for the compaction itself.
pub const DELAY: Duration = Duration::from_secs(54 * 60);
/// Later than that the computer slept meanwhile, and the cache is gone.
pub const MAX_LATE: Duration = Duration::from_secs(60);

/// From how many tokens on a conversation is long, and the least a user can
/// make of it ([`MIN_TOKENS_VAR`]).
const DEFAULT_MIN_TOKENS: u64 = 200_000;
const LEAST_MIN_TOKENS: u64 = 100_000;
const MIN_TOKENS_VAR: &str = "CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS";
/// Settings that turn it off when `false`.
const SETTINGS: &[&str] = &["idleCompaction", "autoCompactEnabled"];
/// Variables that turn it off when set.
const DISABLING_VARS: &[&str] = &["DISABLE_AUTO_COMPACT", "DISABLE_COMPACT"];

// ---------------------------------------------------------------------------
// The rules.
// ---------------------------------------------------------------------------

/// What [`verdict`] goes by.
#[derive(Debug, Clone, Copy)]
pub(super) struct Facts {
    /// How long ago the last request was answered, by the clock timers go by.
    pub waited: Duration,
    /// The same by the clock on the wall, which goes on while the computer
    /// sleeps.
    pub passed: Duration,
    /// The cache the session writes to lasts an hour.
    pub lasts_an_hour: bool,
    /// What the context holds.
    pub tokens: u64,
    /// Someone uses the session, or something of the conversation runs or
    /// waits to go on.
    pub busy: bool,
    /// The source serves requests, and is not near a limit.
    pub served: bool,
    /// `None` when the CLI didn't say.
    pub switches: Option<Switches>,
}

/// What is known around the session, of [`Facts`].
#[derive(Debug, Clone, Copy)]
pub(super) struct Around {
    pub busy: bool,
    pub served: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    /// The last request hasn't had its time yet.
    Wait,
    Compact,
    /// Not after this request any more.
    Leave,
}

/// Whether the conversation is compacted now.
pub(super) fn verdict(facts: &Facts) -> Verdict {
    if facts.waited < DELAY {
        return Verdict::Wait;
    }
    let wanted = facts
        .switches
        .is_some_and(|switches| switches.on && facts.tokens >= switches.min_tokens);
    let cached = facts.lasts_an_hour && facts.passed <= DELAY + MAX_LATE;
    if wanted && cached && facts.served && !facts.busy {
        Verdict::Compact
    } else {
        Verdict::Leave
    }
}

/// What the user set for it, as the CLI has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Switches {
    pub on: bool,
    pub min_tokens: u64,
}

impl Switches {
    /// Asked each time: the user may have changed them since. The CLI knows
    /// which of its files wins.
    async fn read(session: &ClaudeSession) -> Option<Self> {
        let answer = session
            .control
            .request("get_settings", Map::new(), SETTINGS_TIMEOUT)
            .await;
        match answer {
            Ok(reply) => Self::of(&reply.payload, |name| {
                started_with(&session.launch.spec.env, name)
            }),
            Err(error) => {
                tracing::debug!(
                    target: "codeg_lib::drivers::claude::idle_compaction",
                    "[claude] whether to compact while idle is not known: {error}"
                );
                None
            }
        }
    }

    /// `answer`: `get_settings`', whose `effective` is every settings file in
    /// one. Its `env` goes over what the CLI was started with
    /// (`started_with`).
    fn of(answer: &Value, started_with: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let settings = answer.get("effective")?.as_object()?;
        let var = |name: &str| match settings.get("env").and_then(|env| env.get(name)) {
            None | Some(Value::Null) => started_with(name),
            Some(Value::String(value)) => Some(value.clone()),
            Some(value) => Some(value.to_string()),
        };
        let off = SETTINGS
            .iter()
            .any(|name| settings.get(*name) == Some(&Value::Bool(false)))
            || DISABLING_VARS
                .iter()
                .any(|name| var(name).is_some_and(|value| is_set(&value)));
        let set = var(MIN_TOKENS_VAR)
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|tokens| *tokens > 0);
        Some(Self {
            on: !off,
            min_tokens: set.map_or(DEFAULT_MIN_TOKENS, |set| set.max(LEAST_MIN_TOKENS)),
        })
    }
}

/// Whether a variable that turns something off does, as the CLI reads it.
fn is_set(value: &str) -> bool {
    let value = value.trim().to_ascii_lowercase();
    matches!(value.as_str(), "1" | "true" | "yes" | "on")
}

/// `name` where `env` was laid over Codeg's own environment (an empty value
/// removes it).
fn started_with(env: &[(String, String)], name: &str) -> Option<String> {
    match env.iter().rev().find(|(set, _)| set == name) {
        Some((_, value)) => Some(value.clone()).filter(|value| !value.is_empty()),
        None => std::env::var(name).ok(),
    }
}

// ---------------------------------------------------------------------------
// The cache.
// ---------------------------------------------------------------------------

/// What the root agent's answers say of the session's prompt cache.
#[derive(Debug, Default)]
pub(super) struct Cache {
    /// It lasts an hour, by the last answer that wrote to it.
    pub lasts_an_hour: bool,
    /// The answer last heard of.
    answer: Option<String>,
    /// When that began, by the clock timers go by and by the one on the wall;
    /// `None` once it had its chance.
    pub answered: Option<(Instant, DateTime<Utc>)>,
}

impl Cache {
    /// `message` is an answer, or the start or a part of one.
    pub(super) fn answered_with(&mut self, message: &Value) {
        let written = message.pointer("/usage/cache_creation");
        let wrote = |lifetime: &str| {
            let tokens = written.and_then(|written| written[lifetime].as_u64());
            tokens.is_some_and(|tokens| tokens > 0)
        };
        if wrote("ephemeral_1h_input_tokens") {
            self.lasts_an_hour = true;
        } else if wrote("ephemeral_5m_input_tokens") {
            self.lasts_an_hour = false;
        }
        let answer = message.get("id").and_then(Value::as_str);
        if answer.is_none() || self.answer.as_deref() != answer {
            self.answer = answer.map(str::to_string);
            self.answered = Some((Instant::now(), Utc::now()));
        }
    }

    /// When the conversation is to be compacted.
    pub(super) fn due(&self) -> Option<Instant> {
        self.answered.map(|(at, _)| at + DELAY)
    }

    /// How long ago the last request was answered ([`Facts::waited`],
    /// [`Facts::passed`]).
    pub(super) fn age(&self) -> Option<(Duration, Duration)> {
        self.answered.map(|(at, on_the_wall)| {
            let passed = Utc::now().signed_duration_since(on_the_wall);
            (at.elapsed(), passed.to_std().unwrap_or_default())
        })
    }

    /// Nothing is compacted before the next request.
    pub(super) fn forget(&mut self) {
        self.answered = None;
    }

    /// The next request is another model's: nothing is kept for that yet, nor
    /// is it known for how long it will be.
    pub(super) fn model_changed(&mut self) {
        self.forget();
        self.lasts_an_hour = false;
    }
}

// ---------------------------------------------------------------------------
// The session.
// ---------------------------------------------------------------------------

/// Compact `session`'s conversation whenever it is time, as long as its
/// process runs.
pub(super) fn watch(session: &Arc<ClaudeSession>) {
    let exited = session.transport.exited();
    let watched = Arc::downgrade(session);
    session.runtime.spawn(async move {
        let looks = async move {
            while let Some(session) = watched.upgrade() {
                let due = session.turn.compaction_due();
                if due.is_some_and(|due| due <= Instant::now()) {
                    compact(&session).await;
                    continue;
                }
                drop(session);
                // What is asked from now on is due later than that.
                let look = due.unwrap_or_else(|| Instant::now() + DELAY);
                tokio::time::sleep_until(look).await;
            }
        };
        tokio::select! {
            _ = exited => {}
            () = looks => {}
        }
    });
}

async fn compact(session: &ClaudeSession) {
    let switches = Switches::read(session).await;
    let mut around = Around {
        busy: !session.control.open_requests().is_empty(),
        served: true,
    };
    // What the connection has going on may be unknown to the session.
    if let Some(host) = session_host::on_session(&session.turn.session_id()) {
        around.busy |= host.is_busy().await || delegates(host.shell());
        if let Some(route) = host.route() {
            around.served = out::find(&session.instance, Some(&route), |_| false).is_none();
        }
    }
    session
        .turn
        .compact_unasked(session.transport.outbox(), switches, around);
}

/// Whether a sub-agent of Codeg's is at work for the conversation.
fn delegates(shell: &ConnectionShell) -> bool {
    shell.read_transcript(|transcript| {
        transcript.items().any(|item| {
            item.status == ItemStatus::InProgress
                && matches!(item.body, ItemBody::Delegation { .. })
        })
    })
}

/// Someone uses the session: a compaction that runs is given up, and none
/// begins until what this returns is dropped. One the CLI doesn't end within
/// [`STOP_GRACE`] still counts as running work then
/// ([`TurnState::running_work`]).
pub(super) async fn make_way(session: &ClaudeSession) -> Attended {
    let (attended, given_up) = TurnState::attend(&session.turn);
    let Some(mut given_up) = given_up else {
        return attended;
    };
    // Until it is over: the CLI drops what else it holds with it.
    let over = async {
        if given_up.first {
            if let Err(error) = session.control.interrupt().await {
                tracing::debug!(
                    target: "codeg_lib::drivers::claude::idle_compaction",
                    "[claude] interrupt: {error}"
                );
            }
        }
        // The other end goes with the compaction.
        let _ = given_up.over.changed().await;
    };
    let _ = tokio::time::timeout(STOP_GRACE, over).await;
    attended
}

/// What the CLI says as it compacts.
#[cfg(test)]
pub(super) mod recorded {
    use std::path::Path;

    use serde_json::Value;

    /// The command and the session of the recording.
    const COMMAND: &str = "7674b463-d901-4c7c-8d4a-db9b70efeeba";
    const SESSION: &str = "4ec508c1-8958-4d8e-8e0c-314147baad76";

    /// The frames of a `/compact` (2.1.358), as an answer to the command
    /// `uuid` in `session`.
    pub fn compaction(uuid: &str, session: &str) -> Vec<Value> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/recordings/claude/2.1.358/compaction/wire.ndjson");
        std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
            .replace(COMMAND, uuid)
            .replace(SESSION, session)
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|record| record["dir"] == "a2c")
            .map(|record| record["line"].clone())
            .filter(|frame| frame["type"] != "control_response")
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ON: Switches = Switches {
        on: true,
        min_tokens: DEFAULT_MIN_TOKENS,
    };

    /// A long conversation that was left alone.
    fn left_alone() -> Facts {
        Facts {
            waited: DELAY,
            passed: DELAY,
            lasts_an_hour: true,
            tokens: 250_000,
            busy: false,
            served: true,
            switches: Some(ON),
        }
    }

    #[test]
    fn a_long_conversation_left_alone_is_compacted_before_its_cache_is_gone() {
        assert_eq!(verdict(&left_alone()), Verdict::Compact);
        let early = Facts {
            waited: DELAY - Duration::from_secs(1),
            // Not even one that will be left as it is then.
            tokens: 10,
            ..left_alone()
        };
        assert_eq!(verdict(&early), Verdict::Wait);
    }

    #[test]
    fn whatever_stands_in_the_way_leaves_it_as_it_is() {
        let slept = Facts {
            passed: DELAY + MAX_LATE + Duration::from_secs(1),
            ..left_alone()
        };
        let off = Switches { on: false, ..ON };
        for facts in [
            slept,
            Facts {
                lasts_an_hour: false,
                ..left_alone()
            },
            Facts {
                tokens: DEFAULT_MIN_TOKENS - 1,
                ..left_alone()
            },
            Facts {
                busy: true,
                ..left_alone()
            },
            Facts {
                served: false,
                ..left_alone()
            },
            Facts {
                switches: Some(off),
                ..left_alone()
            },
            Facts {
                switches: None,
                ..left_alone()
            },
        ] {
            assert_eq!(verdict(&facts), Verdict::Leave, "{facts:?}");
        }
    }

    #[test]
    fn the_switches_are_the_clis() {
        let of = |effective: Value, started: &[(&str, &str)]| {
            let started: Vec<(String, String)> = started
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect();
            let value = |name: &str| {
                let found = started.iter().find(|(set, _)| set == name);
                found.map(|(_, value)| value.clone())
            };
            Switches::of(&json!({ "effective": effective }), value).expect("an answer")
        };
        assert_eq!(of(json!({}), &[]), ON);
        assert!(!of(json!({ "idleCompaction": false }), &[]).on);
        assert!(!of(json!({ "autoCompactEnabled": false }), &[]).on);
        assert!(!of(json!({}), &[("DISABLE_COMPACT", "1")]).on);
        assert!(!of(json!({}), &[("DISABLE_AUTO_COMPACT", " True ")]).on);
        assert!(of(json!({}), &[("DISABLE_AUTO_COMPACT", "0")]).on);
        // A setting's `env` goes over the environment.
        let env = json!({ "env": { "DISABLE_COMPACT": "0" } });
        assert!(of(env, &[("DISABLE_COMPACT", "1")]).on);

        let least = |value: &str| of(json!({}), &[(MIN_TOKENS_VAR, value)]).min_tokens;
        assert_eq!(least("150000"), 150_000);
        assert_eq!(least("1"), LEAST_MIN_TOKENS);
        for ignored in ["0", "-5", "many", "1.5"] {
            assert_eq!(least(ignored), DEFAULT_MIN_TOKENS, "{ignored}");
        }
        assert_eq!(Switches::of(&json!({}), |_| None), None);
    }

    #[test]
    fn a_variable_the_launch_removes_is_not_set() {
        let env = [
            ("DISABLE_COMPACT".to_string(), "1".to_string()),
            ("DISABLE_COMPACT".to_string(), String::new()),
        ];
        let set = |env| started_with(env, "DISABLE_COMPACT");
        assert_eq!(set(&env[..1]).as_deref(), Some("1"));
        assert_eq!(set(&env[..]), None);
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_counts_from_when_it_began() {
        let part = |id: &str, hour: u64, minutes: u64| {
            json!({ "id": id, "usage": { "cache_creation": {
                "ephemeral_1h_input_tokens": hour, "ephemeral_5m_input_tokens": minutes,
            } } })
        };
        let mut cache = Cache::default();
        cache.answered_with(&part("m1", 40, 0));
        let began = cache.answered.expect("it counts").0;
        tokio::time::sleep(Duration::from_secs(90)).await;
        cache.answered_with(&part("m1", 0, 0));
        assert_eq!(cache.answered.map(|(at, _)| at), Some(began));
        // One that only read from the cache says nothing of its lifetime.
        cache.answered_with(&part("m2", 0, 0));
        assert!(cache.lasts_an_hour);
        assert!(cache.answered.is_some_and(|(at, _)| at > began));
        cache.answered_with(&part("m3", 0, 7));
        assert!(!cache.lasts_an_hour);

        // Once it had its chance, the rest of it brings no other.
        cache.forget();
        cache.answered_with(&part("m3", 0, 7));
        assert!(cache.answered.is_none());
    }
}
