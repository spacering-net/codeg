//! codex driver: `trust` (task D3).
//!
//! Codex's folder and hook trust, kept where Codex keeps it (DESIGN §6,
//! §16.3, §16.9):
//!
//! - **Per thread.** `thread/start` writes `trusted` into config.toml by
//!   itself in a writable mode when nothing is decided for the folder. So
//!   every start in an undecided folder carries the decision as per-thread
//!   `projects.<key>.trust_level` ([`thread_trust_config`]), keyed and looked
//!   up as Codex does ([`trust_target`]: canonical spelling before the
//!   literal one, the folder before its project root before its main
//!   repository's root; saved under the repository root); "Open
//!   restricted" and unattended runs send `"untrusted"`. Either value stops
//!   the implicit write (live check). The session's approval policy is always
//!   sent alongside (`options`), so `untrusted` doesn't turn into
//!   approve-every-command. Codeg's own per-thread hooks run only with a
//!   per-thread `hooks.state.<key>.trusted_hash` ([`trusted_hooks_state`]).
//! - **Saved** (B9b's `TrustStore` over these): [`pending_card`] asks what
//!   Codex's TUI asks ("Trust this folder?", then "Hooks need review"),
//!   [`record`] writes an answer with `config/value/write` (hooks only at
//!   the hashes the card showed), [`list`] reads saved entries and [`revoke`]
//!   clears exactly one key. "Open restricted" and
//!   "Continue without trusting" write nothing, as in Codex.
//! - `disableImplicitProjectTrust` (a `thread/start` flag, 0.181+) is
//!   version-gated ([`disable_implicit_trust`]).

use std::path::{Path, PathBuf};

use codeg_protocol::agent::{
    ApprovalOption, ApprovalSubject, IntentAction, IntentScope, OptionIntent, Request,
    RequestAnswer, RequestId, RequestPayload, ResolvedLaunch, ResponseRoute, TrustRecord,
};
use semver::Version;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::limits::{pool_failure, request_failure};
use super::pool::{CodexPool, ServerLease};
use super::types::{
    ConfigRead, ConfigReadParams, ConfigValueWrite, ConfigValueWriteParams, HookMetadata,
    HookTrustStatus, HooksList, HooksListParams, HooksListResponse, MergeStrategy,
};
use crate::driver::{DriverError, TrustAnswer, TrustDecision};

/// Codex's trust levels, and the folder card's option ids.
pub const TRUSTED: &str = "trusted";
pub const UNTRUSTED: &str = "untrusted";
/// The hooks card's option ids.
pub const TRUST_HOOKS: &str = "trust";
pub const SKIP_HOOKS: &str = "skip";

/// The config keys trust lives under.
const PROJECTS: &str = "projects";
const TRUST_LEVEL: &str = "trust_level";
const HOOKS: &str = "hooks";
const HOOK_STATE: &str = "state";
const HOOK_STATE_PATH: &str = "hooks.state";
const TRUSTED_HASH: &str = "trusted_hash";
/// The layer Codex reports the hooks of `thread/start.config` under:
/// Codeg's own, trusted per thread.
const SESSION_FLAGS: &str = "sessionFlags";

/// The first app-server whose `thread/start` takes
/// `disableImplicitProjectTrust`. Alphas of 0.180.0 had it, its release
/// doesn't, and the alphas of 0.181.0 do again; the others ignore it.
pub const DISABLE_IMPLICIT_TRUST_SINCE: Version = Version::new(0, 181, 0);

/// Whether `thread/start` may send `disableImplicitProjectTrust: true`.
pub fn disable_implicit_trust(version: Option<&Version>) -> bool {
    version.is_some_and(|version| *version >= DISABLE_IMPLICIT_TRUST_SINCE)
}

/// Where Codex looks a folder's trust up and where it saves it, as Codex
/// 0.179.0 decides it (`config/src/loader/mod.rs`:
/// `ProjectTrustContext::decision_for_dir`, `project_trust_context`,
/// `normalized_project_trust_keys`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustTarget {
    /// The keys in Codex's lookup order: the folder's own, then its project
    /// root's, then its repository root's; each canonical spelling first,
    /// then the literal one ([`trust_keys`]).
    pub lookup_keys: Vec<String>,
    /// The key a decision is saved under (and the per-thread override):
    /// the main repository's root, else the project root, canonical.
    pub key: String,
}

/// The trust lookup and save key for a start in `cwd`.
pub fn trust_target(cwd: &Path) -> TrustTarget {
    let project_root = discover_project_root(cwd).unwrap_or_else(|| cwd.to_path_buf());
    let repo_root = repo_root_for_trust(cwd);
    let project_keys = trust_keys(&project_root);
    let repo_keys = repo_root.as_deref().map(trust_keys);
    let key = repo_keys
        .as_ref()
        .and_then(|keys| keys.first())
        .or_else(|| project_keys.first())
        .cloned()
        .unwrap_or_else(|| lookup_key(path_key(&project_root)));
    let mut lookup_keys = trust_keys(cwd);
    lookup_keys.extend(project_keys);
    lookup_keys.extend(repo_keys.into_iter().flatten());
    TrustTarget { lookup_keys, key }
}

/// A path's trust keys in Codex's precedence: the canonical spelling, then
/// the literal one when it differs; lowercased on Windows
/// (`normalized_project_trust_keys`).
pub fn trust_keys(path: &Path) -> Vec<String> {
    let literal = lookup_key(path_key(path));
    let canonical = lookup_key(path_key(&canonical_path(path)));
    if literal == canonical {
        vec![canonical]
    } else {
        vec![canonical, literal]
    }
}

/// `dunce::canonicalize`: the real path, without Windows' verbatim `\\?\`
/// prefix where a plain path says the same; the path as given when it can't
/// be resolved.
pub(crate) fn canonical_path(path: &Path) -> PathBuf {
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return path.to_path_buf();
    };
    if cfg!(windows) {
        let text = canonical.to_string_lossy();
        if let Some(plain) = text
            .strip_prefix(r"\\?\")
            .filter(|plain| !plain.starts_with(r"UNC\"))
        {
            return PathBuf::from(plain);
        }
    }
    canonical
}

fn lookup_key(key: String) -> String {
    if cfg!(windows) {
        key.to_ascii_lowercase()
    } else {
        key
    }
}

/// Codex's project root (`discover_project_root` with the default marker
/// `.git`): the nearest folder above `cwd` with a `.git` file, or a `.git`
/// directory holding `HEAD`.
fn discover_project_root(cwd: &Path) -> Option<PathBuf> {
    cwd.ancestors()
        .find(|dir| {
            let marker = dir.join(".git");
            match std::fs::metadata(&marker) {
                Ok(metadata) if metadata.is_dir() => marker.join("HEAD").exists(),
                Ok(_) => true,
                Err(_) => false,
            }
        })
        .map(Path::to_path_buf)
}

/// The largest `.git` / `gitdir` / `commondir` file Codex reads.
const MAX_GIT_METADATA_FILE_BYTES: u64 = 64 * 1024;

/// Codex's `resolve_root_git_project_for_trust` (git-utils `trust.rs`): the
/// main repository's root for `cwd`, a linked worktree resolving to the
/// repository it belongs to; `None` outside a repository or when a worktree's
/// metadata doesn't check out.
fn repo_root_for_trust(cwd: &Path) -> Option<PathBuf> {
    let mut base = if cwd.is_dir() {
        cwd.to_path_buf()
    } else {
        cwd.parent()?.to_path_buf()
    };
    // The nearest `.git`, skipping a `.git` directory without `HEAD`.
    let root = loop {
        let candidate = base
            .ancestors()
            .find(|dir| dir.join(".git").exists())?
            .to_path_buf();
        let dot_git = candidate.join(".git");
        if !dot_git.is_dir() || dot_git.join("HEAD").exists() {
            break candidate;
        }
        base = candidate.parent()?.to_path_buf();
    };
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        return Some(root);
    }
    // A linked worktree: `.git` names `<common dir>/worktrees/<name>`.
    let git_dir = read_gitdir_file(&dot_git)?;
    let git_dir_metadata = std::fs::symlink_metadata(&git_dir).ok()?;
    if !git_dir_metadata.is_dir() {
        return None;
    }
    let canonical_git_dir = std::fs::canonicalize(&git_dir).ok()?;
    let worktrees = canonical_git_dir.parent()?;
    if worktrees.file_name()? != "worktrees" {
        return None;
    }
    let common_dir = worktrees.parent()?;
    let registered = read_metadata_file(&canonical_git_dir.join("gitdir"))?;
    let registered_dot_git = canonical_git_dir.join(registered.trim());
    if registered.trim().is_empty() || registered_dot_git.file_name()? != ".git" {
        return None;
    }
    let commondir = read_metadata_file(&canonical_git_dir.join("commondir"))?;
    if commondir.trim().is_empty() {
        return None;
    }
    let linked_common_dir = canonical_git_dir.join(commondir.trim());
    let same = |a: &Path, b: &Path| {
        matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
    };
    if !same(registered_dot_git.parent()?, &root)
        || std::fs::canonicalize(&linked_common_dir).ok()? != common_dir
    {
        return None;
    }
    // The main checkout must own the common directory.
    let main_root = git_dir.parent()?.parent()?.parent()?.to_path_buf();
    let main_dot_git = main_root.join(".git");
    let main_git_dir = if main_dot_git.is_dir() {
        main_dot_git
    } else {
        read_gitdir_file(&main_dot_git)?
    };
    (std::fs::canonicalize(&main_git_dir).ok()? == common_dir).then_some(main_root)
}

/// A `.git` file's `gitdir: <path>`, relative to the file's folder.
fn read_gitdir_file(path: &Path) -> Option<PathBuf> {
    let contents = read_metadata_file(path)?;
    let target = contents.trim().strip_prefix("gitdir:")?.trim();
    if target.is_empty() {
        return None;
    }
    Some(path.parent()?.join(target))
}

/// A small git metadata file (no symlink, at most 64 KiB).
fn read_metadata_file(path: &Path) -> Option<String> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_GIT_METADATA_FILE_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// The per-thread `config` entry for a start in `cwd`: `("projects",
/// {"<key>": {"trust_level": …}})` under the key Codex itself would save
/// ([`TrustTarget::key`]). `None` when the folder is decided (nothing was
/// asked) or the answers hold no folder answer.
pub fn thread_trust_config(decision: &TrustDecision, cwd: &Path) -> Option<(String, Value)> {
    let level = match decision {
        TrustDecision::NotAsked => return None,
        TrustDecision::Unattended => UNTRUSTED,
        TrustDecision::Answered(answers) => {
            let answer = answers
                .iter()
                .find(|answer| answer.subject == ApprovalSubject::WorkspaceTrust)?;
            if chose(&answer.answer, TRUSTED) {
                TRUSTED
            } else {
                UNTRUSTED
            }
        }
    };
    let key = trust_target(cwd).key;
    Some((PROJECTS.to_owned(), json!({ key: { TRUST_LEVEL: level } })))
}

/// The per-thread `hooks.state` trusting `hooks` (Codeg's own hooks, from
/// `hooks/list{threadId}`): the value to put under `config.hooks.state`.
/// `None` when none has a hash.
pub fn trusted_hooks_state(hooks: &[HookMetadata]) -> Option<Value> {
    let state: Map<String, Value> = hooks
        .iter()
        .filter_map(|hook| {
            let hash = hook.current_hash.as_ref()?;
            Some((hook.key.clone(), json!({ TRUSTED_HASH: hash })))
        })
        .collect();
    (!state.is_empty()).then_some(Value::Object(state))
}

/// The folder's saved level in `config/read`: the first of
/// [`TrustTarget::lookup_keys`] with a `projects.<key>.trust_level`, as
/// Codex looks it up (Windows also matches a key case-insensitively,
/// `project_trust_for_lookup_key`).
pub fn saved_trust_level(config: &Map<String, Value>, cwd: &Path) -> Option<String> {
    let projects = config.get(PROJECTS)?.as_object()?;
    let level = |project: &Value| project.get(TRUST_LEVEL)?.as_str().map(str::to_owned);
    trust_target(cwd)
        .lookup_keys
        .iter()
        .find_map(|key| {
            if let Some(found) = projects.get(key).and_then(level) {
                return Some(found);
            }
            if !cfg!(windows) {
                return None;
            }
            projects
                .iter()
                .filter(|(saved, project)| {
                    saved.eq_ignore_ascii_case(key) && level(project).is_some()
                })
                .min_by_key(|(saved, _)| saved.as_str())
                .and_then(|(_, project)| level(project))
        })
        .filter(|level| level == TRUSTED || level == UNTRUSTED)
}

/// The hooks that would ask: the user's (not managed, not Codeg's own
/// per-thread ones), enabled, not trusted at their current hash.
pub fn pending_hooks(list: &HooksListResponse) -> Vec<&HookMetadata> {
    list.data
        .iter()
        .flat_map(|entry| entry.hooks.iter())
        .filter(|hook| {
            hook.enabled
                && !hook.is_managed
                && hook.source.as_deref() != Some(SESSION_FLAGS)
                && hook.current_hash.is_some()
                && matches!(
                    hook.trust_status,
                    Some(HookTrustStatus::Untrusted | HookTrustStatus::Modified) | None
                )
        })
        .collect()
}

/// "Trust this folder?", in Codex's words, for the folder saved under `key`
/// ([`TrustTarget::key`]).
pub fn workspace_card(key: &str) -> Request {
    let path = key.to_owned();
    card(
        format!("codex:trust:workspace:{path}"),
        ApprovalSubject::WorkspaceTrust,
        "Trust this folder?",
        "Codex can read, edit, and run files here, subject to your permission settings. \
         Folder settings can run code automatically, even without a model request. \
         Continue only if you trust these files. Your trust decision will be saved.",
        path,
        Vec::new(),
        vec![
            option(
                TRUSTED,
                "Trust and continue",
                None,
                IntentAction::Allow,
                IntentScope::Always,
            ),
            option(
                UNTRUSTED,
                "Open restricted",
                Some(
                    "Config, hooks, and exec policies from untrusted folders stay disabled. \
                     Opening will not change saved trust.",
                ),
                IntentAction::Reject,
                IntentScope::Once,
            ),
        ],
    )
}

/// "Hooks need review", listing the hooks that would run. The trust option
/// carries the shown set (`trust:<fingerprint>`, [`hooks_fingerprint`]):
/// [`record`] writes only that set, and a set that changed while the card
/// was open is asked again.
pub fn hooks_card(key: &str, hooks: &[&HookMetadata]) -> Request {
    let path = key.to_owned();
    let fingerprint = hooks_fingerprint(hooks);
    let entries = hooks
        .iter()
        .map(|hook| {
            let event = hook.event_name.as_deref().unwrap_or("hook");
            match hook.source_path.as_deref() {
                Some(source) => format!("{event}: {source}"),
                None => format!("{event}: {}", hook.key),
            }
        })
        .collect();
    card(
        format!("codex:trust:hooks:{path}:{fingerprint}"),
        ApprovalSubject::Hooks,
        "Hooks need review",
        "Hooks can run outside the sandbox after you trust them.",
        path,
        entries,
        vec![
            option(
                &format!("{TRUST_HOOKS}:{fingerprint}"),
                "Trust all and continue",
                None,
                IntentAction::Allow,
                IntentScope::Always,
            ),
            option(
                SKIP_HOOKS,
                "Continue without trusting (hooks won't run)",
                None,
                IntentAction::Reject,
                IntentScope::Once,
            ),
        ],
    )
}

/// The identity of a set of hooks at their hashes: SHA-256 over the sorted
/// `key`, `hash` pairs.
pub fn hooks_fingerprint(hooks: &[&HookMetadata]) -> String {
    let mut pairs: Vec<(&str, &str)> = hooks
        .iter()
        .filter_map(|hook| Some((hook.key.as_str(), hook.current_hash.as_deref()?)))
        .collect();
    pairs.sort_unstable();
    let mut hasher = Sha256::new();
    for (key, hash) in pairs {
        hasher.update(key.as_bytes());
        hasher.update(b"\0");
        hasher.update(hash.as_bytes());
        hasher.update(b"\0");
    }
    format!("{:x}", hasher.finalize())
}

/// The fingerprint a "Trust all" answer was given for; `None` for any other
/// answer.
fn trusted_hooks(answer: &RequestAnswer) -> Option<&str> {
    match answer {
        RequestAnswer::Option { option_id, .. } => option_id
            .strip_prefix(TRUST_HOOKS)?
            .strip_prefix(':')
            .filter(|fingerprint| !fingerprint.is_empty()),
        _ => None,
    }
}

/// The saved entries in a `config/read`: folders (`projects.*.trust_level`)
/// and trusted hooks (`hooks.state.*.trusted_hash`, detail = the hash).
pub fn trust_records(config: &Map<String, Value>) -> Vec<TrustRecord> {
    let mut records = Vec::new();
    if let Some(projects) = config.get(PROJECTS).and_then(Value::as_object) {
        for (path, project) in projects {
            if let Some(level) = project.get(TRUST_LEVEL).and_then(Value::as_str) {
                records.push(TrustRecord {
                    path: path.clone(),
                    subject: ApprovalSubject::WorkspaceTrust,
                    value: level.to_owned(),
                    detail: None,
                });
            }
        }
    }
    for (key, state) in hook_state(config).into_iter().flatten() {
        if let Some(hash) = state.get(TRUSTED_HASH).and_then(Value::as_str) {
            records.push(TrustRecord {
                path: key.clone(),
                subject: ApprovalSubject::Hooks,
                value: TRUSTED.to_owned(),
                detail: Some(hash.to_owned()),
            });
        }
    }
    records
}

// ---------------------------------------------------------------------------
// Over the app-server (B9b's `TrustStore`).
// ---------------------------------------------------------------------------

/// The next card before starting in `cwd`, given the cards answered so far:
/// the folder card while the folder is undecided, then the hooks card when
/// the folder is trusted and user hooks wait for review; `None` once
/// nothing (more) asks. A "Trust all" given for a set of hooks other than
/// the one waiting now (a hook changed or appeared while the card was open)
/// gets a new card for the current set. `hooks_when_restricted`: the hooks
/// are asked about in a folder answered as restricted too.
pub async fn pending_card(
    pool: &CodexPool,
    launch: &ResolvedLaunch,
    cwd: &Path,
    answered: &[TrustAnswer],
    hooks_when_restricted: bool,
) -> Result<Option<Request>, DriverError> {
    let target = trust_target(cwd);
    let lease = lease(pool, launch).await?;
    let restricted = match answer_for(answered, ApprovalSubject::WorkspaceTrust) {
        Some(answer) => !hooks_when_restricted && !chose(answer, TRUSTED),
        None => match saved_trust_level(&read_config(&lease, Some(cwd)).await?, cwd) {
            Some(level) => level != TRUSTED,
            None => return Ok(Some(workspace_card(&target.key))),
        },
    };
    // Restricted: Codex loads no hooks from the folder.
    if restricted {
        return Ok(None);
    }
    let hooks_answer = answered
        .iter()
        .rfind(|answer| answer.subject == ApprovalSubject::Hooks)
        .map(|answer| &answer.answer);
    let shown = match hooks_answer {
        // "Continue without trusting": the hooks just don't run.
        Some(answer) if trusted_hooks(answer).is_none() => return Ok(None),
        Some(answer) => trusted_hooks(answer),
        None => None,
    };
    let hooks = list_hooks(&lease, cwd).await?;
    let pending = pending_hooks(&hooks);
    if pending.is_empty() || shown == Some(hooks_fingerprint(&pending).as_str()) {
        return Ok(None);
    }
    Ok(Some(hooks_card(&target.key, &pending)))
}

/// "Open restricted" for `cwd`, unless a trust level is saved for it: that
/// one stands.
pub async fn restrict_undecided(
    pool: &CodexPool,
    launch: &ResolvedLaunch,
    cwd: &Path,
) -> Result<Option<TrustAnswer>, DriverError> {
    let lease = lease(pool, launch).await?;
    if saved_trust_level(&read_config(&lease, Some(cwd)).await?, cwd).is_some() {
        return Ok(None);
    }
    Ok(Some(TrustAnswer {
        subject: ApprovalSubject::WorkspaceTrust,
        answer: RequestAnswer::Option {
            option_id: UNTRUSTED.to_owned(),
            feedback: None,
        },
    }))
}

/// Save an answer where Codex keeps it: a trusted folder's
/// `projects."<key>".trust_level` ([`TrustTarget::key`], as Codex's own
/// `set_project_trust_level`), trusted hooks under `hooks.state."<key>"` at
/// the hashes the card showed. When the hooks waiting now aren't the set the
/// card showed, nothing is written and [`pending_card`] asks again.
/// Restricted and untrusted answers write nothing.
pub async fn record(
    pool: &CodexPool,
    launch: &ResolvedLaunch,
    cwd: &Path,
    answer: &TrustAnswer,
) -> Result<(), DriverError> {
    match answer.subject {
        ApprovalSubject::WorkspaceTrust if chose(&answer.answer, TRUSTED) => {
            let lease = lease(pool, launch).await?;
            let key_path = format!(
                "{PROJECTS}.{}.{TRUST_LEVEL}",
                quoted_key(&trust_target(cwd).key)
            );
            write(&lease, &key_path, json!(TRUSTED), MergeStrategy::Replace).await
        }
        ApprovalSubject::Hooks => {
            let Some(shown) = trusted_hooks(&answer.answer) else {
                return Ok(());
            };
            let lease = lease(pool, launch).await?;
            let hooks = list_hooks(&lease, cwd).await?;
            let pending = pending_hooks(&hooks);
            if pending.is_empty() || hooks_fingerprint(&pending) != shown {
                return Ok(());
            }
            let state: Map<String, Value> = pending
                .iter()
                .filter_map(|hook| {
                    let hash = hook.current_hash.as_ref()?;
                    Some((hook.key.clone(), json!({ TRUSTED_HASH: hash })))
                })
                .collect();
            if state.is_empty() {
                return Ok(());
            }
            write(
                &lease,
                HOOK_STATE_PATH,
                Value::Object(state),
                MergeStrategy::Upsert,
            )
            .await
        }
        _ => Ok(()),
    }
}

/// The saved entries ([`trust_records`] of the user's configuration).
pub async fn list(
    pool: &CodexPool,
    launch: &ResolvedLaunch,
) -> Result<Vec<TrustRecord>, DriverError> {
    let lease = lease(pool, launch).await?;
    Ok(trust_records(&read_config(&lease, None).await?))
}

/// Remove a saved entry: a key-scoped clear (`null`) of exactly its
/// `projects."<path>".trust_level`, or its hook's
/// `hooks.state."<key>".trusted_hash`. Sibling fields (a hook's
/// `enabled = false`), other entries and other layers stay as they are; an
/// entry that is already gone is cleared as a no-op (Codex's `clear_path`).
pub async fn revoke(
    pool: &CodexPool,
    launch: &ResolvedLaunch,
    record: &TrustRecord,
) -> Result<(), DriverError> {
    let key_path = match record.subject {
        ApprovalSubject::WorkspaceTrust => {
            format!("{PROJECTS}.{}.{TRUST_LEVEL}", quoted_key(&record.path))
        }
        ApprovalSubject::Hooks => {
            format!("{HOOK_STATE_PATH}.{}.{TRUSTED_HASH}", quoted_key(&record.path))
        }
        _ => {
            return Err(DriverError::Unsupported {
                op: "revoking this kind of Codex trust",
            })
        }
    };
    let lease = lease(pool, launch).await?;
    write(&lease, &key_path, Value::Null, MergeStrategy::Replace).await
}

// ---------------------------------------------------------------------------
// Shared.
// ---------------------------------------------------------------------------

fn path_key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// One `config/value/write` key path segment, quoted: dots inside it don't
/// split it, `\` and `"` are escaped (Codex's `parse_key_path`).
fn quoted_key(segment: &str) -> String {
    let mut quoted = String::with_capacity(segment.len() + 2);
    quoted.push('"');
    for ch in segment.chars() {
        if ch == '\\' || ch == '"' {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    quoted
}

/// Whether the answer chose `option_id`.
fn chose(answer: &RequestAnswer, option_id: &str) -> bool {
    matches!(answer, RequestAnswer::Option { option_id: chosen, .. } if chosen == option_id)
}

fn answer_for(answered: &[TrustAnswer], subject: ApprovalSubject) -> Option<&RequestAnswer> {
    answered
        .iter()
        .find(|answer| answer.subject == subject)
        .map(|answer| &answer.answer)
}

fn hook_state(config: &Map<String, Value>) -> Option<&Map<String, Value>> {
    config.get(HOOKS)?.get(HOOK_STATE)?.as_object()
}

fn option(
    id: &str,
    label: &str,
    description: Option<&str>,
    action: IntentAction,
    scope: IntentScope,
) -> ApprovalOption {
    ApprovalOption {
        option_id: id.to_owned(),
        label: label.to_owned(),
        description: description.map(str::to_owned),
        intent: Some(OptionIntent { action, scope }),
        target_mode: None,
        subject: None,
    }
}

fn card(
    id: String,
    subject: ApprovalSubject,
    title: &str,
    detail: &str,
    path: String,
    entries: Vec<String>,
    options: Vec<ApprovalOption>,
) -> Request {
    Request {
        request_id: RequestId::new(id),
        turn_id: None,
        item_id: None,
        response_route: ResponseRoute::Live,
        outlives_turn: false,
        payload: RequestPayload::Approval {
            subject,
            title: title.to_owned(),
            detail: Some(detail.to_owned()),
            path: Some(path),
            entries,
            options,
        },
    }
}

async fn lease(pool: &CodexPool, launch: &ResolvedLaunch) -> Result<ServerLease, DriverError> {
    pool.acquire(launch)
        .await
        .map_err(|error| DriverError::failed(pool_failure(&error)))
}

async fn read_config(
    lease: &ServerLease,
    cwd: Option<&Path>,
) -> Result<Map<String, Value>, DriverError> {
    let params = ConfigReadParams {
        include_layers: None,
        cwd: cwd.map(path_key),
    };
    lease
        .transport()
        .call::<ConfigRead>(&params)
        .await
        .map(|read| read.config)
        .map_err(|error| DriverError::failed(request_failure(&error)))
}

async fn list_hooks(lease: &ServerLease, cwd: &Path) -> Result<HooksListResponse, DriverError> {
    let params = HooksListParams {
        cwds: Some(vec![path_key(cwd)]),
        thread_id: None,
    };
    lease
        .transport()
        .call::<HooksList>(&params)
        .await
        .map_err(|error| DriverError::failed(request_failure(&error)))
}

/// Write into the user's config.toml (Codex's default target).
async fn write(
    lease: &ServerLease,
    key_path: &str,
    value: Value,
    merge_strategy: MergeStrategy,
) -> Result<(), DriverError> {
    let params = ConfigValueWriteParams {
        key_path: key_path.to_owned(),
        value,
        merge_strategy,
        file_path: None,
        expected_version: None,
    };
    lease
        .transport()
        .call::<ConfigValueWrite>(&params)
        .await
        .map(|_| ())
        .map_err(|error| DriverError::failed(request_failure(&error)))
}

#[cfg(test)]
mod tests {
    use super::super::auth::test_server::{self, result, Script};
    use super::*;
    use crate::driver::TrustStore;
    use crate::trust::codex::CodexTrustStore;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn trusted() -> TrustAnswer {
        TrustAnswer {
            subject: ApprovalSubject::WorkspaceTrust,
            answer: RequestAnswer::Option {
                option_id: TRUSTED.to_owned(),
                feedback: None,
            },
        }
    }

    fn restricted() -> TrustAnswer {
        TrustAnswer {
            subject: ApprovalSubject::WorkspaceTrust,
            answer: RequestAnswer::Option {
                option_id: UNTRUSTED.to_owned(),
                feedback: None,
            },
        }
    }

    /// A `.git` directory Codex counts (it holds `HEAD`).
    fn git_dir(root: &Path) {
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    }

    /// A git repository in a temp dir, and a folder inside it.
    fn repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        git_dir(dir.path());
        let inner = dir.path().join("pkg/inner");
        std::fs::create_dir_all(&inner).unwrap();
        (dir, inner)
    }

    /// The canonical key of `path` (a temp dir's real path can differ from
    /// the one it was made at, e.g. `/var` → `/private/var`).
    fn canonical_key(path: &Path) -> String {
        lookup_key(path_key(&canonical_path(path)))
    }

    #[test]
    fn thread_trust_config_is_keyed_by_the_git_root() {
        let (dir, inner) = repo();
        let root = canonical_key(dir.path());
        let level = |decision: &TrustDecision| {
            thread_trust_config(decision, &inner).map(|(key, value)| {
                assert_eq!(key, "projects");
                value[&root][TRUST_LEVEL].as_str().unwrap().to_owned()
            })
        };
        assert_eq!(level(&TrustDecision::NotAsked), None);
        assert_eq!(
            level(&TrustDecision::Answered(vec![trusted()])).as_deref(),
            Some(TRUSTED)
        );
        assert_eq!(
            level(&TrustDecision::Answered(vec![restricted()])).as_deref(),
            Some(UNTRUSTED)
        );
        let declined = TrustAnswer {
            subject: ApprovalSubject::WorkspaceTrust,
            answer: RequestAnswer::Decline { feedback: None },
        };
        assert_eq!(
            level(&TrustDecision::Answered(vec![declined])).as_deref(),
            Some(UNTRUSTED)
        );
        assert_eq!(level(&TrustDecision::Unattended).as_deref(), Some(UNTRUSTED));
        // Only the hooks were asked: no folder entry.
        let hooks_only = TrustAnswer {
            subject: ApprovalSubject::Hooks,
            answer: RequestAnswer::Option {
                option_id: TRUST_HOOKS.to_owned(),
                feedback: None,
            },
        };
        assert_eq!(level(&TrustDecision::Answered(vec![hooks_only])), None);

        // Outside a repository: the folder itself.
        let plain = tempfile::tempdir().unwrap();
        let (_, value) = thread_trust_config(&TrustDecision::Unattended, plain.path()).unwrap();
        assert_eq!(
            value,
            json!({ canonical_key(plain.path()): { "trust_level": "untrusted" } })
        );
    }

    #[test]
    fn trust_is_looked_up_folder_first_and_saved_at_the_repository_root() {
        let (dir, inner) = repo();
        let target = trust_target(&inner);
        assert_eq!(target.key, canonical_key(dir.path()));
        // The folder's own keys first, the repository root's after.
        assert_eq!(target.lookup_keys.first(), Some(&canonical_key(&inner)));
        assert_eq!(target.lookup_keys.last(), Some(&trust_keys(dir.path()).pop().unwrap()));

        let config = |projects: Value| -> Map<String, Value> {
            json!({ "projects": projects }).as_object().unwrap().clone()
        };
        // A decision for the folder itself wins over the repository's.
        let both = config(json!({
            canonical_key(&inner): {"trust_level": "untrusted"},
            canonical_key(dir.path()): {"trust_level": "trusted"}
        }));
        assert_eq!(saved_trust_level(&both, &inner).as_deref(), Some(UNTRUSTED));
        let root_only = config(json!({ canonical_key(dir.path()): {"trust_level": "trusted"} }));
        assert_eq!(saved_trust_level(&root_only, &inner).as_deref(), Some(TRUSTED));
        // An entry without a level is skipped, as Codex skips it.
        let levelless = config(json!({
            canonical_key(&inner): {"trust_level": null},
            canonical_key(dir.path()): {"trust_level": "trusted"}
        }));
        assert_eq!(saved_trust_level(&levelless, &inner).as_deref(), Some(TRUSTED));
        assert_eq!(saved_trust_level(&config(json!({})), &inner), None);

        // A `.git` directory without `HEAD` is no repository: the one above is.
        let nested = dir.path().join("vendor/lib");
        std::fs::create_dir_all(nested.join(".git")).unwrap();
        assert_eq!(trust_target(&nested).key, canonical_key(dir.path()));
    }

    #[cfg(unix)]
    #[test]
    fn the_canonical_spelling_is_looked_up_before_the_literal_one() {
        let (_dir, inner) = repo();
        let links = tempfile::tempdir().unwrap();
        let link = links.path().join("ws");
        std::os::unix::fs::symlink(&inner, &link).unwrap();
        assert_eq!(trust_keys(&link), [canonical_key(&inner), path_key(&link)]);

        let projects = json!({
            path_key(&link): {"trust_level": "untrusted"},
            canonical_key(&inner): {"trust_level": "trusted"}
        });
        let config = json!({ "projects": projects }).as_object().unwrap().clone();
        assert_eq!(saved_trust_level(&config, &link).as_deref(), Some(TRUSTED));
        // Only the literal spelling saved: still found.
        let literal = json!({"projects": {path_key(&link): {"trust_level": "untrusted"}}});
        assert_eq!(
            saved_trust_level(literal.as_object().unwrap(), &link).as_deref(),
            Some(UNTRUSTED)
        );
    }

    #[test]
    fn a_linked_worktree_is_trusted_at_its_main_repository() {
        let base = tempfile::tempdir().unwrap();
        let main = base.path().join("main");
        git_dir(&main);
        let worktree = base.path().join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        let admin = main.join(".git/worktrees/wt");
        std::fs::create_dir_all(&admin).unwrap();
        std::fs::write(admin.join("HEAD"), "ref: refs/heads/wt\n").unwrap();
        std::fs::write(
            admin.join("gitdir"),
            format!("{}\n", worktree.join(".git").display()),
        )
        .unwrap();
        std::fs::write(admin.join("commondir"), "../..\n").unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", admin.display()),
        )
        .unwrap();

        let target = trust_target(&worktree);
        assert_eq!(target.key, canonical_key(&main));
        assert_eq!(target.lookup_keys.first(), Some(&canonical_key(&worktree)));
        assert!(target.lookup_keys.contains(&canonical_key(&main)));

        // A worktree whose metadata doesn't point back is its own root.
        std::fs::write(admin.join("gitdir"), "/fixture/elsewhere/.git\n").unwrap();
        assert_eq!(trust_target(&worktree).key, canonical_key(&worktree));
    }

    #[test]
    fn key_path_segments_are_quoted_and_escaped() {
        assert_eq!(quoted_key("/a/b.c"), r#""/a/b.c""#);
        assert_eq!(quoted_key(r#"C:\x "y""#), r#""C:\\x \"y\"""#);
    }

    #[test]
    fn implicit_trust_flag_is_version_gated() {
        assert!(!disable_implicit_trust(None));
        assert!(!disable_implicit_trust(Some(&Version::new(0, 180, 0))));
        assert!(!disable_implicit_trust(Some(
            &Version::parse("0.181.0-alpha.1").unwrap()
        )));
        assert!(disable_implicit_trust(Some(&Version::new(0, 181, 0))));
    }

    /// The `hooks/list` responses and the per-thread state the live check
    /// sent (0.179.0, `hooks-trusted`).
    fn recorded_hooks() -> (HooksListResponse, Value) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/recordings/codex/0.179.0/hooks-trusted/wire.ndjson");
        let frames: Vec<Value> = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["line"].clone())
            .collect();
        let list = frames
            .iter()
            .find_map(|frame| {
                let listed = frame.get("result")?.get("data")?.get(0)?.get("hooks");
                listed.map(|_| serde_json::from_value(frame["result"].clone()).unwrap())
            })
            .expect("a hooks/list response");
        let state = frames
            .iter()
            .filter(|frame| frame["method"] == "thread/start")
            .find_map(|frame| frame["params"]["config"]["hooks"].get("state").cloned())
            .expect("a start with hooks.state");
        (list, state)
    }

    #[test]
    fn codegs_own_hooks_are_trusted_per_thread_and_never_ask() {
        let (list, recorded_state) = recorded_hooks();
        let hooks: Vec<HookMetadata> = list.data[0].hooks.clone();
        assert_eq!(trusted_hooks_state(&hooks), Some(recorded_state));
        // They are Codeg's (`sessionFlags`): no card for them.
        assert!(pending_hooks(&list).is_empty());
        assert_eq!(trusted_hooks_state(&[]), None);
    }

    const USER_HOOK: &str = "/fixture/ws/.codex/config.toml:session_start:0:0";

    fn user_hooks(trust: &str, hash: &str) -> Value {
        json!({"data": [{"cwd": "/fixture/ws", "hooks": [{
            "key": USER_HOOK,
            "eventName": "sessionStart", "sourcePath": "/fixture/ws/.codex/config.toml",
            "source": "project", "enabled": true, "isManaged": false,
            "currentHash": hash, "trustStatus": trust, "handlerType": "command"
        }], "warnings": [], "errors": []}]})
    }

    /// The hooks card's "Trust all" option for the user hook at `hash`.
    fn trust_option(hash: &str) -> String {
        let list: HooksListResponse =
            serde_json::from_value(user_hooks("untrusted", hash)).unwrap();
        format!("{TRUST_HOOKS}:{}", hooks_fingerprint(&pending_hooks(&list)))
    }

    /// "Trust all" for the user hook at `hash`, as its card offers it.
    fn trust_hooks_at(hash: &str) -> TrustAnswer {
        TrustAnswer {
            subject: ApprovalSubject::Hooks,
            answer: RequestAnswer::Option {
                option_id: trust_option(hash),
                feedback: None,
            },
        }
    }

    /// A server whose config/read has `projects` = `projects` and whose
    /// hooks/list lists one user hook in state `hook_trust`, at the next of
    /// `hashes` on each call (the last one once they run out).
    fn trust_script(
        projects: Value,
        hook_trust: &'static str,
        hashes: &'static [&'static str],
    ) -> Script {
        let listed = AtomicUsize::new(0);
        Arc::new(move |frame: &Value| {
            let reply = match frame["method"].as_str() {
                Some("config/read") => json!({
                    "config": {"projects": projects, "hooks": {"state": {
                        "/fixture/ws/.codex/config.toml:stop:0:0": {"trusted_hash": "sha256:old"}
                    }}},
                    "origins": {}
                }),
                Some("hooks/list") => {
                    let call = listed.fetch_add(1, Ordering::SeqCst);
                    user_hooks(hook_trust, hashes[call.min(hashes.len() - 1)])
                }
                Some("config/value/write") => json!({
                    "status": "ok", "version": "v2", "filePath": "/fixture/codex-home/config.toml",
                    "overriddenMetadata": null
                }),
                _ => return Vec::new(),
            };
            vec![result(frame, reply)]
        })
    }

    fn payload(request: &Request) -> (ApprovalSubject, Vec<&str>) {
        match &request.payload {
            RequestPayload::Approval {
                subject, options, ..
            } => (
                *subject,
                options.iter().map(|o| o.option_id.as_str()).collect(),
            ),
            other => panic!("not an approval: {other:?}"),
        }
    }

    fn writes(spawner: &test_server::ScriptedSpawner) -> Vec<Value> {
        spawner
            .frames()
            .into_iter()
            .filter(|frame| frame["method"] == "config/value/write")
            .map(|frame| frame["params"].clone())
            .collect()
    }

    #[tokio::test]
    async fn the_cards_follow_codexs_order() {
        let (dir, inner) = repo();
        let launch = test_server::launch("codex:trust-cards");

        // Undecided: the folder card first, for the key Codex saves.
        let script = trust_script(Value::Null, "untrusted", &["sha256:abc"]);
        let (pool, _) = test_server::pool(script);
        let card = pending_card(&pool, &launch, &inner, &[], false).await.unwrap().unwrap();
        assert_eq!(
            payload(&card),
            (ApprovalSubject::WorkspaceTrust, vec![TRUSTED, UNTRUSTED])
        );
        let RequestPayload::Approval { title, path, .. } = &card.payload else {
            unreachable!()
        };
        assert_eq!(title, "Trust this folder?");
        assert_eq!(path.as_deref(), Some(canonical_key(dir.path()).as_str()));

        // Trusted: the user's unreviewed hook, its trust bound to the set.
        let card = pending_card(&pool, &launch, &inner, &[trusted()], false)
            .await
            .unwrap()
            .unwrap();
        let option_id = trust_option("sha256:abc");
        assert_eq!(
            payload(&card),
            (ApprovalSubject::Hooks, vec![option_id.as_str(), SKIP_HOOKS])
        );
        // Answered for this set, or skipped: nothing more asks.
        for answer in [trust_hooks_at("sha256:abc"), skip_hooks()] {
            assert!(pending_card(&pool, &launch, &inner, &[trusted(), answer], false)
                .await
                .unwrap()
                .is_none());
        }

        // Restricted: hooks don't load, nothing more asks.
        assert!(pending_card(&pool, &launch, &inner, &[restricted()], false)
            .await
            .unwrap()
            .is_none());

        // Saved as trusted (under the literal spelling), hooks reviewed:
        // nothing asks.
        let saved = json!({ path_key(dir.path()): { "trust_level": "trusted" } });
        let (pool, _) = test_server::pool(trust_script(saved, "trusted", &["sha256:abc"]));
        assert!(pending_card(&pool, &launch, &inner, &[], false)
            .await
            .unwrap()
            .is_none());
    }

    fn skip_hooks() -> TrustAnswer {
        TrustAnswer {
            subject: ApprovalSubject::Hooks,
            answer: RequestAnswer::Option {
                option_id: SKIP_HOOKS.to_owned(),
                feedback: None,
            },
        }
    }

    #[tokio::test]
    async fn a_temporary_chats_folder_is_restricted_without_asking() {
        let data = tempfile::tempdir().unwrap();
        let chats = data.path().join("chat-sessions");
        let chat = chats.join("2026-12-27/abc");
        let project = data.path().join("project");
        std::fs::create_dir_all(&chat).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let launch = test_server::launch("codex:trust-chat");
        let store = |projects: Value, hooks: &'static str| {
            let (pool, spawner) = test_server::pool(trust_script(projects, hooks, &["sha256:abc"]));
            let store = CodexTrustStore::new(pool).with_chat_sessions_dir(chats.clone());
            (store, spawner)
        };

        let (undecided, spawner) = store(Value::Null, "trusted");
        let own = undecided.own_answer(&launch, &chat).await.unwrap();
        assert_eq!(own, Some(restricted()));
        let answered = [own.unwrap()];
        assert!(undecided
            .pending_card(&launch, &chat, &answered)
            .await
            .unwrap()
            .is_none());
        // The thread names the folder untrusted: Codex saves nothing for it.
        let decision = TrustDecision::Answered(answered.to_vec());
        let (_, config) = thread_trust_config(&decision, &chat).unwrap();
        assert_eq!(
            config,
            json!({ canonical_key(&chat): { "trust_level": "untrusted" } })
        );
        assert!(writes(&spawner).is_empty());
        // Any other folder is asked about.
        assert_eq!(undecided.own_answer(&launch, &project).await.unwrap(), None);
        let card = undecided.pending_card(&launch, &project, &[]).await.unwrap();
        assert_eq!(payload(&card.unwrap()).0, ApprovalSubject::WorkspaceTrust);

        // The user's hooks still wait for their review.
        let (hooks, _) = store(Value::Null, "untrusted");
        let card = hooks.pending_card(&launch, &chat, &answered).await.unwrap();
        assert_eq!(payload(&card.unwrap()).0, ApprovalSubject::Hooks);

        // A level saved for it stands.
        let saved = json!({ canonical_key(&chat): { "trust_level": "trusted" } });
        let (decided, _) = store(saved, "trusted");
        assert_eq!(decided.own_answer(&launch, &chat).await.unwrap(), None);
    }

    #[tokio::test]
    async fn answers_are_written_where_codex_keeps_them() {
        let (dir, inner) = repo();
        let launch = test_server::launch("codex:trust-record");
        let (pool, spawner) =
            test_server::pool(trust_script(Value::Null, "modified", &["sha256:abc"]));

        record(&pool, &launch, &inner, &restricted()).await.unwrap();
        record(&pool, &launch, &inner, &skip_hooks()).await.unwrap();
        assert!(writes(&spawner).is_empty(), "Open restricted and skip save nothing");

        record(&pool, &launch, &inner, &trusted()).await.unwrap();
        record(&pool, &launch, &inner, &trust_hooks_at("sha256:abc"))
            .await
            .unwrap();
        let folder = format!(
            "projects.{}.trust_level",
            quoted_key(&canonical_key(dir.path()))
        );
        assert_eq!(
            writes(&spawner),
            [
                json!({
                    "keyPath": folder,
                    "value": "trusted",
                    "mergeStrategy": "replace"
                }),
                json!({
                    "keyPath": "hooks.state",
                    "value": {USER_HOOK: {"trusted_hash": "sha256:abc"}},
                    "mergeStrategy": "upsert"
                }),
            ]
        );
    }

    #[tokio::test]
    async fn a_hook_that_changed_while_the_card_was_open_is_asked_again() {
        let (_dir, inner) = repo();
        let launch = test_server::launch("codex:trust-stale-hooks");
        // The card showed `sha256:abc`; by the answer the hook is `sha256:new`.
        let (pool, spawner) = test_server::pool(trust_script(
            Value::Null,
            "modified",
            &["sha256:abc", "sha256:new"],
        ));
        let shown = pending_card(&pool, &launch, &inner, &[trusted()], false)
            .await
            .unwrap()
            .unwrap();
        let answer = trust_hooks_at("sha256:abc");
        record(&pool, &launch, &inner, &answer).await.unwrap();
        assert!(writes(&spawner).is_empty(), "the changed hook isn't trusted blind");

        let again = pending_card(&pool, &launch, &inner, &[trusted(), answer], false)
            .await
            .unwrap()
            .expect("a new card for the current hooks");
        assert_ne!(again.request_id, shown.request_id);
        assert_eq!(payload(&again).1[0], trust_option("sha256:new"));

        // An answer that carries no set (an older card) writes nothing.
        let bare = TrustAnswer {
            subject: ApprovalSubject::Hooks,
            answer: RequestAnswer::Option {
                option_id: TRUST_HOOKS.to_owned(),
                feedback: None,
            },
        };
        record(&pool, &launch, &inner, &bare).await.unwrap();
        assert!(writes(&spawner).is_empty());
    }

    #[tokio::test]
    async fn saved_entries_are_listed_and_revoked_key_by_key() {
        let launch = test_server::launch("codex:trust-list");
        let projects = json!({
            "/fixture/a.b": {"trust_level": "trusted"},
            "/fixture/b": {"trust_level": "untrusted"}
        });
        let script = trust_script(projects, "trusted", &["sha256:abc"]);
        let (pool, spawner) = test_server::pool(script);
        let records = list(&pool, &launch).await.unwrap();
        assert_eq!(
            records,
            [
                TrustRecord {
                    path: "/fixture/a.b".to_owned(),
                    subject: ApprovalSubject::WorkspaceTrust,
                    value: TRUSTED.to_owned(),
                    detail: None,
                },
                TrustRecord {
                    path: "/fixture/b".to_owned(),
                    subject: ApprovalSubject::WorkspaceTrust,
                    value: UNTRUSTED.to_owned(),
                    detail: None,
                },
                TrustRecord {
                    path: "/fixture/ws/.codex/config.toml:stop:0:0".to_owned(),
                    subject: ApprovalSubject::Hooks,
                    value: TRUSTED.to_owned(),
                    detail: Some("sha256:old".to_owned()),
                },
            ]
        );

        revoke(&pool, &launch, &records[0]).await.unwrap();
        revoke(&pool, &launch, &records[2]).await.unwrap();
        // Exactly the one field each, quoted, cleared with null: the other
        // folder, the hook's other fields and other layers stay.
        assert_eq!(
            writes(&spawner),
            [
                json!({
                    "keyPath": r#"projects."/fixture/a.b".trust_level"#,
                    "value": null,
                    "mergeStrategy": "replace"
                }),
                json!({
                    "keyPath": r#"hooks.state."/fixture/ws/.codex/config.toml:stop:0:0".trusted_hash"#,
                    "value": null,
                    "mergeStrategy": "replace"
                }),
            ]
        );
        // Nothing was read back and replaced.
        assert_eq!(
            spawner
                .methods()
                .iter()
                .filter(|method| *method == "config/read")
                .count(),
            1
        );
    }
}
