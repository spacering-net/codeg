//! Which Pi session a process opens, and checking that it opened it
//! (DESIGN §3.2, §16.4; T5 "Sessions").
//!
//! - New: `--session-id <uuid>`. Codeg mints the uuid, so the header id and
//!   the file name agree.
//! - Resume: `--session <abs path>`. A conversation stores Pi's header id
//!   (`external_id`); the file is found in the sessions directory the way
//!   history finds it (`parsers::pi::pi_session_file`: the header id, else
//!   the uuid the file name ends with, #1068), and the live items are keyed
//!   by the header id of the file Pi opened (`get_state.sessionId`).
//! - Pi branches a file in place: what a session is, is its active branch
//!   ([`active_records`], history's rule), for the model it resumes on and
//!   the entries a fork or rewind cuts at.
//! - A file whose header has no `cwd` can't be resumed (RPC exits with an
//!   error, R11c C10): it is forked into the current folder instead.
//! - Fork / rewind: a fresh process with `--fork <file> --session-id <uuid>`.
//! - The sessions directory itself is the launch's: `--session-dir` and
//!   `PI_CODING_AGENT_SESSION_DIR` come from the resolver (B2), never from
//!   here.
//! - `--approve` / `--no-approve` only for a trust answer or an unattended
//!   run; otherwise nothing, so a saved native "Do not trust" holds.
//! - Never `--no-mcp`, but for a one-shot session ([`one_shot_args`]).
//!
//! After every resume or fork, `get_state` is compared with the plan
//! ([`check_state`]): the session file, and the model (Pi falls back to
//! another provider's model silently when the recorded one is gone,
//! `resume-model-fallback`).

use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use codeg_history::parsers::pi::pi_active_records;
use codeg_protocol::agent::{ApprovalSubject, RequestAnswer, ResolvedLaunch};
use serde_json::Value;
use tempfile::TempPath;

use super::trust;
use crate::driver::process::LaunchSpec;
use crate::driver::{OneShot, TrustDecision};

/// The flag Pi reads the sessions directory from.
pub const SESSION_DIR_FLAG: &str = "--session-dir";
/// The variable B2 sets beside it.
pub const SESSION_DIR_VAR: &str = "PI_CODING_AGENT_SESSION_DIR";
/// Pi's agent directory; sessions default to `<it>/sessions`.
pub const AGENT_DIR_VAR: &str = "PI_CODING_AGENT_DIR";
/// The flag of what is added to Pi's system prompt: a text, or a file with it.
pub const INSTRUCTIONS_FLAG: &str = "--append-system-prompt";

/// What a process opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    /// A new session with this id.
    New { session_id: String },
    /// An existing session file.
    Resume { file: PathBuf },
    /// An existing session by id alone: its file isn't where Codeg looks
    /// (never written, or in a sessions folder only Pi's own settings name).
    /// Pi resolves it, and `get_state` proves which one it opened.
    ResumeId { session_id: String },
    /// A copy of `from` (its active branch) as the new session `session_id`.
    Fork { from: PathBuf, session_id: String },
}

impl Start {
    /// The session id the plan expects `get_state.sessionId` to be, when the
    /// plan knows it.
    pub fn expected_id(&self) -> Option<&str> {
        match self {
            Self::New { session_id }
            | Self::ResumeId { session_id }
            | Self::Fork { session_id, .. } => Some(session_id),
            Self::Resume { .. } => None,
        }
    }
}

/// A fresh session id.
pub fn new_session_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// The argv after the program: the launch's own arguments (`--mode rpc` made
/// sure of), the session, the trust flag, the file with Codeg's instructions.
pub fn rpc_args(
    launch: &ResolvedLaunch,
    start: &Start,
    trust: &TrustDecision,
    instructions: Option<&Path>,
) -> Vec<String> {
    let mut args = launch.args.clone();
    if !args.iter().any(|arg| arg == "--mode") {
        args = ["--mode", "rpc"]
            .into_iter()
            .map(str::to_owned)
            .chain(args)
            .collect();
    }
    if !args.iter().any(|arg| arg == SESSION_DIR_FLAG) {
        // The resolver passes it for every launch it plans (§3.2); without it
        // `--session-id` and `fork` land in Pi's default folder.
        tracing::warn!(
            target: "codeg_lib::drivers::pi::session",
            instance = %launch.instance,
            "pi launch without --session-dir"
        );
    }
    match start {
        Start::New { session_id } => {
            args.extend(["--session-id".to_owned(), session_id.clone()]);
        }
        Start::Resume { file } => {
            args.extend(["--session".to_owned(), file.to_string_lossy().into_owned()]);
        }
        Start::ResumeId { session_id } => {
            args.extend(["--session".to_owned(), session_id.clone()]);
        }
        Start::Fork { from, session_id } => {
            args.extend([
                "--fork".to_owned(),
                from.to_string_lossy().into_owned(),
                "--session-id".to_owned(),
                session_id.clone(),
            ]);
        }
    }
    if let Some(flag) = trust_flag(trust) {
        args.push(flag.to_owned());
    }
    if let Some(file) = instructions {
        args.extend([
            INSTRUCTIONS_FLAG.to_owned(),
            file.to_string_lossy().into_owned(),
        ]);
    }
    args
}

/// Codeg's instructions in a file, which is gone once this is dropped. Pi takes
/// the text itself, too, but npm's Pi on Windows is a `.cmd`: no argument of one
/// may have a line break, and all of them together at most 8191 characters.
pub fn instructions_file(text: &str) -> std::io::Result<TempPath> {
    let mut file = tempfile::Builder::new()
        .prefix("codeg-pi-")
        .suffix(".md")
        .tempfile()?;
    file.write_all(text.as_bytes())?;
    Ok(file.into_temp_path())
}

/// The whole launch: program, argv, environment (removals first, then the
/// launch's variables) and the session's folder as the process cwd.
pub fn launch_spec(
    launch: &ResolvedLaunch,
    cwd: &Path,
    start: &Start,
    trust: &TrustDecision,
    instructions: Option<&Path>,
) -> LaunchSpec {
    let mut env: Vec<(String, String)> = launch
        .env_remove
        .iter()
        .map(|name| (name.clone(), String::new()))
        .collect();
    env.extend(
        launch
            .env_set
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    LaunchSpec {
        program: launch.program.clone(),
        args: rpc_args(launch, start, trust, instructions),
        env,
        current_dir: Some(cwd.to_path_buf()),
    }
}

/// What a one-shot session adds to [`rpc_args`]: it stays in memory, under
/// the `--session-id` it is given; no tool at all, neither Pi's nor an
/// extension's; no MCP server; and a system prompt that describes no tools.
/// Pi 1.10.0's `docs/cli.md`; its floor, 1.5.1, has them all.
///
/// The user's extensions load as in any session (no `--no-extensions`):
/// they, and Pi's own `llama.cpp` one, are where custom providers and their
/// models come from, the picked model among them. A dialog one opens is
/// refused like any request.
pub fn one_shot_args(one_shot: &OneShot) -> Vec<String> {
    [
        "--no-session",
        "--no-tools",
        "--no-mcp",
        "--system-prompt",
        &one_shot.system_prompt,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// `--approve`, `--no-approve` or nothing (§16.4): the trust card's answer
/// (`trust::flag_for`), or an unattended run.
pub fn trust_flag(trust: &TrustDecision) -> Option<&'static str> {
    match trust {
        TrustDecision::NotAsked => None,
        TrustDecision::Unattended => Some("--no-approve"),
        TrustDecision::Answered(answers) => answers
            .iter()
            .filter(|answer| answer.subject == ApprovalSubject::WorkspaceTrust)
            .find_map(|answer| match &answer.answer {
                RequestAnswer::Option { option_id, .. } => trust::flag_for(option_id),
                RequestAnswer::Decline { .. } => Some("--no-approve"),
                _ => None,
            }),
    }
}

/// The sessions directory of `launch`: `--session-dir`, else
/// `PI_CODING_AGENT_SESSION_DIR`, else `<PI_CODING_AGENT_DIR>/sessions`.
pub fn sessions_dir(launch: &ResolvedLaunch) -> Option<PathBuf> {
    let flagged = launch
        .args
        .iter()
        .position(|arg| arg == SESSION_DIR_FLAG)
        .and_then(|at| launch.args.get(at + 1))
        .map(PathBuf::from);
    flagged
        .or_else(|| launch.home.get(SESSION_DIR_VAR).cloned())
        .or_else(|| launch.home.get(AGENT_DIR_VAR).map(|dir| dir.join("sessions")))
}

fn header_id_of(header: &Value) -> Option<&str> {
    header.get("id").and_then(Value::as_str).filter(|id| !id.is_empty())
}

/// A session file's records: the lines that parse as JSON, in order, blank
/// and torn ones dropped (how Pi reads it, and what `item_ids::pi` counts).
pub fn read_records(path: &Path) -> std::io::Result<Vec<Value>> {
    let text = fs::read_to_string(path)?;
    Ok(text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect())
}

/// The header record.
pub fn header(records: &[Value]) -> Option<&Value> {
    records
        .iter()
        .find(|record| record.get("type").and_then(Value::as_str) == Some("session"))
}

/// The header id: the session's id for item IDs and `external_id`.
pub fn header_id(records: &[Value]) -> Option<&str> {
    header(records).and_then(header_id_of)
}

/// Whether the header names the folder the session ran in.
pub fn header_has_cwd(records: &[Value]) -> bool {
    header(records)
        .and_then(|header| header.get("cwd"))
        .and_then(Value::as_str)
        .is_some_and(|cwd| !cwd.is_empty())
}

/// A Pi model: provider and model id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModelRef {
    pub provider: String,
    pub id: String,
}

impl ModelRef {
    /// The model of `models` (`get_available_models`) whose option value is
    /// `value`. A provider's id may hold a `/` too, so the value alone doesn't
    /// say where it ends.
    pub fn among(models: &[Value], value: &str) -> Option<Self> {
        models
            .iter()
            .filter_map(Self::of_model)
            .find(|model| model.to_string() == value)
    }

    /// `provider/id`, the option value, of a provider without a `/`
    /// ([`Self::among`]).
    pub fn parse(value: &str) -> Option<Self> {
        let (provider, id) = value.split_once('/')?;
        (!provider.is_empty() && !id.is_empty()).then(|| Self {
            provider: provider.to_owned(),
            id: id.to_owned(),
        })
    }

    /// `get_state.model` / a `get_available_models` entry.
    pub fn of_model(model: &Value) -> Option<Self> {
        let provider = model.get("provider")?.as_str()?;
        let id = model.get("id")?.as_str()?;
        Some(Self {
            provider: provider.to_owned(),
            id: id.to_owned(),
        })
    }
}

impl fmt::Display for ModelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.provider, self.id)
    }
}

/// The records of a session file history reads: its header, the entries on
/// its active branch and the entries without an id, in file order.
pub fn active_records(records: &[Value]) -> Vec<&Value> {
    records
        .iter()
        .zip(pi_active_records(records))
        .filter_map(|(record, kept)| kept.then_some(record))
        .collect()
}

/// The model the session last ran on, on its active branch: the later of
/// the last `model_change` entry and the last assistant message's
/// `provider` / `model`.
pub fn last_model(records: &[Value]) -> Option<ModelRef> {
    active_records(records).into_iter().rev().find_map(|record| {
        match record.get("type").and_then(Value::as_str) {
            Some("model_change") => Some(ModelRef {
                provider: record.get("provider")?.as_str()?.to_owned(),
                id: record.get("modelId")?.as_str()?.to_owned(),
            }),
            Some("message") => {
                let message = record.get("message")?;
                if message.get("role").and_then(Value::as_str) != Some("assistant") {
                    return None;
                }
                Some(ModelRef {
                    provider: message.get("provider")?.as_str()?.to_owned(),
                    id: message.get("model")?.as_str()?.to_owned(),
                })
            }
            _ => None,
        }
    })
}

/// What `get_state` says the process opened.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpenedState {
    pub session_id: Option<String>,
    pub session_file: Option<PathBuf>,
    pub model: Option<ModelRef>,
    pub context_window: Option<u64>,
    pub thinking_level: Option<String>,
    pub reasoning: bool,
    pub compacting: bool,
    pub streaming: bool,
}

impl OpenedState {
    pub fn of(state: &Value) -> Self {
        let model = state.get("model");
        Self {
            session_id: state
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            session_file: state
                .get("sessionFile")
                .and_then(Value::as_str)
                .map(PathBuf::from),
            model: model.and_then(ModelRef::of_model),
            context_window: model
                .and_then(|model| model.get("contextWindow"))
                .and_then(Value::as_u64),
            thinking_level: state
                .get("thinkingLevel")
                .and_then(Value::as_str)
                .map(str::to_owned),
            reasoning: model
                .and_then(|model| model.get("reasoning"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            compacting: state.get("isCompacting").and_then(Value::as_bool) == Some(true),
            streaming: state.get("isStreaming").and_then(Value::as_bool) == Some(true),
        }
    }
}

/// One way `get_state` differs from the plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mismatch {
    /// The process opened another session than the plan's.
    Session {
        expected: String,
        got: Option<String>,
    },
    /// The process opened another file than the plan's.
    File {
        expected: PathBuf,
        got: Option<PathBuf>,
    },
    /// The model isn't the plan's: `set_model` it, or refuse.
    Model {
        expected: ModelRef,
        got: Option<ModelRef>,
    },
}

impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session { expected, got } => write!(
                f,
                "pi opened session {} instead of {expected}",
                got.as_deref().unwrap_or("(none)")
            ),
            Self::File { expected, got } => write!(
                f,
                "pi opened {} instead of {}",
                got.as_ref()
                    .map_or_else(|| "no session file".to_owned(), |got| got.display().to_string()),
                expected.display()
            ),
            Self::Model { expected, got } => write!(
                f,
                "pi runs {} instead of {expected}",
                got.as_ref()
                    .map_or_else(|| "no model".to_owned(), ToString::to_string)
            ),
        }
    }
}

/// How `state` differs from the plan: the session (`start`), the file
/// (`expected_file`) and the model (`expected_model`).
pub fn check_state(
    state: &OpenedState,
    start: &Start,
    expected_file: Option<&Path>,
    expected_model: Option<&ModelRef>,
) -> Vec<Mismatch> {
    let mut found = Vec::new();
    if let Some(expected) = start.expected_id() {
        if state.session_id.as_deref() != Some(expected) {
            found.push(Mismatch::Session {
                expected: expected.to_owned(),
                got: state.session_id.clone(),
            });
        }
    }
    if let Some(expected) = expected_file {
        let same = state
            .session_file
            .as_deref()
            .is_some_and(|got| same_path(got, expected));
        if !same {
            found.push(Mismatch::File {
                expected: expected.to_path_buf(),
                got: state.session_file.clone(),
            });
        }
    }
    if let Some(expected) = expected_model {
        if state.model.as_ref() != Some(expected) {
            found.push(Mismatch::Model {
                expected: expected.clone(),
                got: state.model.clone(),
            });
        }
    }
    found
}

/// The same file, comparing canonical paths when both exist.
fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::TrustAnswer;
    use codeg_protocol::agent::{AgentInstanceId, CredentialBinding};
    use codeg_protocol::models::agent::AgentType;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn launch(args: &[&str]) -> ResolvedLaunch {
        ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::Pi),
            program: PathBuf::from("pi"),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            env_set: BTreeMap::from([(
                SESSION_DIR_VAR.to_string(),
                "/fixture/sessions".to_string(),
            )]),
            env_remove: vec!["PI_API_KEY".to_string()],
            home: BTreeMap::from([(
                SESSION_DIR_VAR.to_string(),
                PathBuf::from("/fixture/sessions"),
            )]),
            credential_binding: CredentialBinding::new("pi:fixture"),
            provider_binding: None,
        }
    }

    /// `notes/briefs`: the recorded argv shapes (`resume`, `fork` case.md).
    #[test]
    fn argv_matches_the_recorded_launches() {
        let launch = launch(&["--mode", "rpc", "--session-dir", "/fixture/sessions"]);
        let new = rpc_args(
            &launch,
            &Start::New {
                session_id: "6f4e0ae6-c52d-495e-9f28-39be4f3b4ec8".into(),
            },
            &TrustDecision::NotAsked,
            None,
        );
        assert_eq!(
            new,
            [
                "--mode",
                "rpc",
                "--session-dir",
                "/fixture/sessions",
                "--session-id",
                "6f4e0ae6-c52d-495e-9f28-39be4f3b4ec8"
            ]
        );
        let resume = rpc_args(
            &launch,
            &Start::Resume {
                file: PathBuf::from("/fixture/sessions/--p--/a_b.jsonl"),
            },
            &TrustDecision::NotAsked,
            None,
        );
        assert_eq!(&resume[4..], ["--session", "/fixture/sessions/--p--/a_b.jsonl"]);
        let fork = rpc_args(
            &launch,
            &Start::Fork {
                from: PathBuf::from("/fixture/sessions/--p--/a_b.jsonl"),
                session_id: "e2b2b93b".into(),
            },
            &TrustDecision::NotAsked,
            None,
        );
        assert_eq!(
            &fork[4..],
            [
                "--fork",
                "/fixture/sessions/--p--/a_b.jsonl",
                "--session-id",
                "e2b2b93b"
            ]
        );
        // The sessions directory is the launch's; never added, never `--no-mcp`.
        for args in [&new, &resume, &fork] {
            assert_eq!(args.iter().filter(|a| *a == SESSION_DIR_FLAG).count(), 1);
            assert!(!args.iter().any(|a| a == "--no-mcp"));
            assert!(!args.iter().any(|a| a == "--approve" || a == "--no-approve"));
        }
    }

    #[test]
    fn mode_rpc_is_added_when_the_launch_lacks_it() {
        let args = rpc_args(
            &launch(&["--session-dir", "/d"]),
            &Start::New {
                session_id: "x".into(),
            },
            &TrustDecision::NotAsked,
            None,
        );
        assert_eq!(&args[..2], ["--mode", "rpc"]);
    }

    #[test]
    fn trust_flags_only_for_an_answer_or_an_unattended_run() {
        assert_eq!(trust_flag(&TrustDecision::NotAsked), None);
        assert_eq!(trust_flag(&TrustDecision::Unattended), Some("--no-approve"));
        let answered = |answer| {
            TrustDecision::Answered(vec![TrustAnswer {
                subject: ApprovalSubject::WorkspaceTrust,
                answer,
            }])
        };
        let option = |option_id: &str| {
            answered(RequestAnswer::Option {
                option_id: option_id.into(),
                feedback: None,
            })
        };
        assert_eq!(trust_flag(&option(trust::TRUST)), Some("--approve"));
        assert_eq!(trust_flag(&option(trust::TRUST_SESSION)), Some("--approve"));
        assert_eq!(trust_flag(&option(trust::DENY)), Some("--no-approve"));
        assert_eq!(trust_flag(&option(trust::DENY_SESSION)), Some("--no-approve"));
        assert_eq!(
            trust_flag(&answered(RequestAnswer::Decline { feedback: None })),
            Some("--no-approve")
        );
        // An answer about something else sets no flag.
        let other = TrustDecision::Answered(vec![TrustAnswer {
            subject: ApprovalSubject::Hooks,
            answer: RequestAnswer::Option {
                option_id: trust::TRUST.into(),
                feedback: None,
            },
        }]);
        assert_eq!(trust_flag(&other), None);
    }

    #[test]
    fn the_launch_spec_removes_before_it_sets_and_runs_in_the_folder() {
        let spec = launch_spec(
            &launch(&["--mode", "rpc", "--session-dir", "/fixture/sessions"]),
            Path::new("/fixture/project"),
            &Start::New {
                session_id: "x".into(),
            },
            &TrustDecision::Unattended,
            Some(Path::new("/fixture/instructions.md")),
        );
        assert_eq!(spec.env[0], ("PI_API_KEY".to_string(), String::new()));
        assert_eq!(
            spec.env[1],
            (SESSION_DIR_VAR.to_string(), "/fixture/sessions".to_string())
        );
        assert_eq!(spec.current_dir.as_deref(), Some(Path::new("/fixture/project")));
        assert!(spec.args.ends_with(&[
            "--no-approve".to_string(),
            INSTRUCTIONS_FLAG.to_string(),
            "/fixture/instructions.md".to_string()
        ]));
    }

    #[test]
    fn the_sessions_dir_prefers_the_flag() {
        let flagged = launch(&["--mode", "rpc", "--session-dir", "/flag/dir"]);
        assert_eq!(sessions_dir(&flagged), Some(PathBuf::from("/flag/dir")));
        let unflagged = launch(&["--mode", "rpc"]);
        assert_eq!(
            sessions_dir(&unflagged),
            Some(PathBuf::from("/fixture/sessions"))
        );
    }

    #[test]
    fn the_last_model_is_read_from_the_recorded_resume() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "tests/recordings/pi/1.10.0/resume/transcript/2026-12-21T11-34-40-841Z_b99595c4-def2-447b-916a-9b5c81ffba13.jsonl",
        );
        let records = read_records(&path).unwrap();
        assert_eq!(header_id(&records), Some("b99595c4-def2-447b-916a-9b5c81ffba13"));
        assert!(header_has_cwd(&records));
        assert_eq!(
            last_model(&records),
            Some(ModelRef {
                provider: "gs".into(),
                id: "gpt-5.6-sol".into()
            })
        );
    }

    /// `parsers::pi`'s `abandoned_branch_is_not_rendered`, the abandoned
    /// reply on another model: Pi resumes on the kept branch's.
    #[test]
    fn the_last_model_follows_the_active_branch() {
        let records = vec![
            json!({"type": "session", "version": 3, "id": "branch-0001", "cwd": "/p"}),
            json!({"type": "message", "id": "u1", "parentId": null,
                   "message": {"role": "user", "content": "first question"}}),
            json!({"type": "message", "id": "a1", "parentId": "u1",
                   "message": {"role": "assistant", "provider": "gs", "model": "kept",
                               "content": []}}),
            json!({"type": "message", "id": "u2a", "parentId": "a1",
                   "message": {"role": "user", "content": "abandoned question"}}),
            json!({"type": "message", "id": "a2a", "parentId": "u2a",
                   "message": {"role": "assistant", "provider": "gs", "model": "abandoned",
                               "content": []}}),
            json!({"type": "message", "id": "u2b", "parentId": "a1",
                   "message": {"role": "user", "content": "kept question"}}),
        ];
        assert_eq!(last_model(&records), ModelRef::parse("gs/kept"));
        let ids: Vec<&str> = active_records(&records)
            .iter()
            .filter_map(|record| record["id"].as_str())
            .collect();
        assert_eq!(ids, ["branch-0001", "u1", "a1", "u2b"]);
    }

    #[test]
    fn a_silent_model_fallback_is_a_mismatch() {
        // `resume-model-fallback`: the file ran on gs, Pi restored gs2.
        let state = OpenedState::of(&json!({
            "model": {"id": "gpt-5.6-sol", "provider": "gs2", "contextWindow": 128000},
            "sessionId": "b99595c4",
            "sessionFile": "/fixture/sessions/a_b99595c4.jsonl",
        }));
        let start = Start::Resume {
            file: PathBuf::from("/fixture/sessions/a_b99595c4.jsonl"),
        };
        let expected = ModelRef::parse("gs/gpt-5.6-sol").unwrap();
        let found = check_state(
            &state,
            &start,
            Some(Path::new("/fixture/sessions/a_b99595c4.jsonl")),
            Some(&expected),
        );
        assert_eq!(
            found,
            [Mismatch::Model {
                expected,
                got: ModelRef::parse("gs2/gpt-5.6-sol"),
            }]
        );
        assert_eq!(state.context_window, Some(128000));
        // Another file is a mismatch too.
        let elsewhere = check_state(&state, &start, Some(Path::new("/other.jsonl")), None);
        assert!(matches!(elsewhere.as_slice(), [Mismatch::File { .. }]));
    }
}
