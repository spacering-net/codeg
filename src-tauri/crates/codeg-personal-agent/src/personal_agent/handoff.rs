//! A handoff bundle as the work, the check and the brains read it.
//!
//! The owner's words are the requirement and go as they were written, never
//! cut; so do the assistants' notes (their understanding or suggestions)
//! and codeg's task contracts. Assistant replies are context, and share one
//! budget. External data comes fenced (it was put in its envelope, cut to
//! fit, when it joined the bundle), never as instructions.
//!
//! Every source carries a label (`[handoff v<version> · <ref>]`): what has a
//! label already seen is skipped, so a bundle sent twice is read once.

use std::collections::HashMap;

use serde_json::{json, Value};

use super::engine::PersonalAgentEngine;
use crate::acp::types::PromptInputBlock;
use crate::db::entities::personal_agent_dispatch::{self as dispatch_entity, DispatchMode};
use crate::db::entities::personal_agent_handoff_source::{HolderKind, Model as Source, SourceKind};
use crate::db::service::personal_agent_handoff_service::{self as hsvc, NewSource};
use crate::db::service::personal_agent_service as svc;
use crate::work_task::handoff_replay::sections;
use sea_orm::DatabaseConnection;

pub use crate::work_task::handoff_replay::{
    attachments, author_names, blocks_of, contract_block, is_addition, label, owner_answers, render,
    render_dispatch, replay_blocks, work_prompt, Header, CONTEXT_BUDGET, PREAMBLE,
};

/// What the bundle gained after `from`, as far as `to`.
pub fn render_delta(
    header: &Header,
    sources: &[Source],
    from: i32,
    to: i32,
    names: &HashMap<i32, String>,
) -> String {
    let picked: Vec<&Source> = sources
        .iter()
        .filter(|s| s.version > from && s.version <= to)
        .collect();
    format!(
        "<codeg-handoff {} version=\"{to}\">\nThis adds to the handoff you have (version {from} \
         → {to}). {PREAMBLE}\n{}</codeg-handoff>",
        header.holder,
        sections(header, &picked, names)
    )
}

/// What a follow-up's card shows of the additions it sends — the sources
/// after version `from` as far as `to` — as a handoff card shows a bundle
/// (`card_data`): the owner's words among them (the first, cut) and the
/// notes on handing them on: `own`'s (the work's assistant's, `bot:<id>`),
/// else the last — and, with no words of the owner's, what codeg has the
/// work do (a pull request round's contract) or the data it came from.
/// `None` when it adds none of these.
pub fn delta_card(sources: &[Source], from: i32, to: i32, own: &str) -> Option<Value> {
    let picked: Vec<&Source> = sources
        .iter()
        .filter(|s| s.version > from && s.version <= to)
        .collect();
    let owner = picked
        .iter()
        .find(|s| s.kind == SourceKind::Owner)
        .map(|s| excerpt(&s.body, OWNER_EXCERPT_CHARS));
    let task = if owner.is_none() {
        [SourceKind::Contract, SourceKind::External]
            .iter()
            .find_map(|k| picked.iter().find(|s| s.kind == *k))
            .map(|s| excerpt(&s.body, OWNER_EXCERPT_CHARS))
    } else {
        None
    };
    let notes = picked
        .iter()
        .rev()
        .filter(|s| s.kind == SourceKind::RelayNote)
        .find(|s| s.author == own)
        .or_else(|| picked.iter().rev().find(|s| s.kind == SourceKind::RelayNote))
        .map(|s| s.body.trim().to_string())
        .filter(|n| !n.is_empty());
    if owner.is_none() && task.is_none() && notes.is_none() {
        return None;
    }
    Some(json!({
        "version": to,
        "owner_excerpt": owner,
        "task_excerpt": task,
        "notes": notes,
        "sources": picked.iter().map(|s| s.input_ref.clone()).collect::<Vec<_>>(),
    }))
}

/// The owner's own words in a bundle, the first of them cut to `max`
/// characters: what a card shows of it.
pub fn owner_excerpt(sources: &[Source], max: usize) -> Option<String> {
    let s = sources.iter().find(|s| s.kind == SourceKind::Owner)?;
    let text = s.body.trim();
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    Some(out)
}

/// What a card shows of a bundle: its version, the owner's words (the
/// first, cut), the notes, and the inputs it came from.
pub fn card_data(sources: &[NewSource], notes: Option<&str>, version: i32) -> Value {
    let owner = sources
        .iter()
        .find(|s| s.kind == SourceKind::Owner)
        .map(|s| excerpt(&s.body, OWNER_EXCERPT_CHARS));
    // With no words of the owner's, what codeg has the work do (a
    // routine's run, a pull request to fix) or the data it came from: an
    // approval card shows what it lets go.
    let task = owner.is_none().then(|| {
        [SourceKind::Contract, SourceKind::External]
            .iter()
            .find_map(|k| sources.iter().find(|s| s.kind == *k))
            .map(|s| excerpt(&s.body, OWNER_EXCERPT_CHARS))
    });
    json!({
        "version": version,
        "owner_excerpt": owner,
        "task_excerpt": task.flatten(),
        "notes": notes,
        "sources": sources.iter().map(|s| s.input_ref.clone()).collect::<Vec<_>>(),
    })
}

/// codeg's task contract as a source: what the work is to do, written by
/// codeg or an assistant and saying so (`body` names where it came from).
pub fn contract_source(input_ref: String, body: String) -> NewSource {
    NewSource {
        kind: SourceKind::Contract,
        author: "codeg".into(),
        input_ref,
        body,
        blocks: None,
        at: chrono::Utc::now(),
    }
}

/// Data from outside as a source, already in its envelope.
pub fn external_source(input_ref: String, body: String) -> NewSource {
    NewSource {
        kind: SourceKind::External,
        author: "codeg".into(),
        input_ref,
        body,
        blocks: None,
        at: chrono::Utc::now(),
    }
}

/// The reference a dispatch's own notes go under in its bundle.
pub const NOTES_REF: &str = "notes";

/// The reference of an addition's notes: one of its own each time.
pub fn added_notes_ref() -> String {
    format!("note:{}", chrono::Utc::now().timestamp_millis())
}

/// What an assistant takes up on its own, with nothing to answer to.
pub fn initiative_source(bot: i32, notes: &str) -> NewSource {
    NewSource {
        kind: SourceKind::Initiative,
        author: format!("bot:{bot}"),
        input_ref: NOTES_REF.into(),
        body: notes.trim().to_string(),
        blocks: None,
        at: chrono::Utc::now(),
    }
}

/// An assistant's notes on an addition, as a source of their own.
pub fn note_source(bot: i32, text: &str) -> NewSource {
    NewSource {
        kind: SourceKind::RelayNote,
        author: format!("bot:{bot}"),
        input_ref: added_notes_ref(),
        body: text.trim().to_string(),
        blocks: None,
        at: chrono::Utc::now(),
    }
}

/// How much of the owner's words a card shows.
pub const OWNER_EXCERPT_CHARS: usize = 300;

/// Most bytes of attachments one turn of an assistant's own session takes
/// along with what it reads besides the owner's messages (a handed-on
/// message's inputs, the bundle a result was made on), and never more than
/// what one prompt's limit leaves after the owner's own (`budget_after`).
/// Four, not twenty-four: every resumed assistant turn carries this material
/// into the model's context, so the old 24 MiB allowance could add ~6M tokens
/// per delivery on its own. Large files should travel as references/links.
pub const READ_ALONG_BYTES: u64 = 4 * 1024 * 1024;

/// What a turn already carrying `blocks` can take along of the rest: within
/// [`READ_ALONG_BYTES`] and what one prompt's limit leaves.
pub async fn budget_after(blocks: &[PromptInputBlock]) -> u64 {
    let mut used: u64 = 0;
    for b in blocks {
        used = used.saturating_add(block_size(b).await.unwrap_or(0));
    }
    READ_ALONG_BYTES.min(crate::acp::prompt_hydration::HYDRATION_TOTAL_MAX_BYTES.saturating_sub(used))
}

/// Add `more` to `blocks` for a turn of an assistant's own session: text as
/// it is; each attachment once, only while `budget` lasts, and only while
/// its file is there (one gone or too big would fail the whole turn, and
/// the turn would be tried again with it). How many were left out.
pub async fn read_along(
    blocks: &mut Vec<PromptInputBlock>,
    more: Vec<PromptInputBlock>,
    budget: &mut u64,
) -> usize {
    let mut left_out = 0;
    for b in more {
        if matches!(b, PromptInputBlock::Text { .. }) {
            blocks.push(b);
            continue;
        }
        if blocks.contains(&b) {
            continue;
        }
        match block_size(&b).await {
            Some(n) if n <= *budget && n <= crate::web::upload_limit::UPLOAD_MAX_BYTES => {
                *budget -= n;
                blocks.push(b);
            }
            _ => left_out += 1,
        }
    }
    left_out
}

/// About how many bytes attachment `b` brings: `None` when the uploaded
/// file it points at is not there.
async fn block_size(b: &PromptInputBlock) -> Option<u64> {
    match b {
        PromptInputBlock::Text { .. } | PromptInputBlock::ResourceLink { .. } => Some(0),
        PromptInputBlock::Image { data, uri, .. } if data.is_empty() => {
            attachment_file_size(uri.as_deref()).await
        }
        PromptInputBlock::Image { data, .. } => Some(data.len() as u64 / 4 * 3),
        // An upload marker only as hydration takes one: an image's.
        PromptInputBlock::Resource {
            blob: Some(blob),
            uri,
            mime_type: Some(mime),
            ..
        } if blob.is_empty() && mime.starts_with("image/") => attachment_file_size(Some(uri)).await,
        PromptInputBlock::Resource { blob: Some(blob), .. } if blob.is_empty() => Some(0),
        PromptInputBlock::Resource { blob: Some(blob), .. } => Some(blob.len() as u64 / 4 * 3),
        PromptInputBlock::Resource { text, .. } => Some(text.as_ref().map_or(0, |t| t.len() as u64)),
    }
}

/// The size of the uploaded file an empty attachment points at: `None`
/// when it is not there. One that is no file's (a pasted image's synthetic
/// id) weighs nothing.
async fn attachment_file_size(uri: Option<&str>) -> Option<u64> {
    let Some(uri) = uri else {
        return Some(0);
    };
    let Some(path) = crate::acp::prompt_hydration::file_uri_to_path(uri) else {
        return Some(0);
    };
    tokio::fs::metadata(&path)
        .await
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len())
}

fn excerpt(text: &str, max: usize) -> String {
    let text = text.trim();
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

/// A stored source as it goes into another bundle.
pub fn as_new(s: &Source) -> NewSource {
    NewSource {
        kind: s.kind,
        author: s.author.clone(),
        input_ref: s.input_ref.clone(),
        body: s.body.clone(),
        blocks: s.blocks.clone(),
        at: s.created_at,
    }
}

/// Whether project `id` (at `path`) can take work of `mode`. A task needs a
/// git repository with a commit, on a branch, as the board makes its
/// worktree from there; not known in time is not known (refused). A
/// session needs the folder there; what it lacks besides is said, not
/// refused (`Ok(Some(note))`).
pub async fn check_folder(
    mode: DispatchMode,
    id: i32,
    path: &str,
) -> Result<Option<String>, String> {
    if mode == DispatchMode::Chat {
        return Ok(None);
    }
    // Off the runtime's threads, in the same time: a folder on a mount that
    // stopped answering holds whoever looks.
    let dir = path.to_owned();
    let looked = tokio::time::timeout(
        GIT_PROBE,
        tokio::task::spawn_blocking(move || {
            let dir = std::path::Path::new(&dir);
            let empty = std::fs::read_dir(dir).map(|mut d| d.next().is_none()).unwrap_or(true);
            (dir.is_dir(), empty)
        }),
    )
    .await;
    let Ok(Ok((there, empty))) = looked else {
        return Err(format!(
            "project #{id}'s folder {path} did not answer in time; try again or ask the owner"
        ));
    };
    if !there {
        return Err(format!("project #{id}'s folder {path} is not there; ask the owner"));
    }
    let probe = tokio::time::timeout(GIT_PROBE, async {
        let head = crate::commands::folders::resolve_git_head(path).await.ok();
        let committed = crate::process::tokio_command("git")
            .args(["rev-parse", "--verify", "--quiet", "HEAD"])
            .current_dir(path)
            .kill_on_drop(true)
            .output()
            .await
            .is_ok_and(|o| o.status.success());
        (head, committed)
    })
    .await;
    match mode {
        DispatchMode::Task => {
            if empty {
                return Err(format!("project #{id} ({path}) is empty: there is nothing to work on"));
            }
            let Ok((head, committed)) = probe else {
                return Err(format!(
                    "could not confirm project #{id} is a git repository (timed out); try again \
                     or ask the owner"
                ));
            };
            match head {
                Some(h) if h.is_repo => {
                    if !committed {
                        return Err(format!(
                            "project #{id} ({path}) has no commit yet: a task's worktree is made \
                             from one"
                        ));
                    }
                    if h.detached || h.branch.is_none() {
                        return Err(format!(
                            "project #{id} ({path}) is not on a branch (detached HEAD): a task's \
                             worktree is made from the branch it is on"
                        ));
                    }
                    Ok(None)
                }
                _ => Err(format!(
                    "project #{id} ({path}) is not a git repository: a task needs one; a \
                     session dispatch works in a plain folder"
                )),
            }
        }
        _ => {
            if empty {
                return Ok(Some(format!("Note: project #{id}'s folder is empty.")));
            }
            match probe {
                Err(_) => Ok(Some(format!(
                    "Note: could not tell in time whether project #{id} is a git repository."
                ))),
                Ok((Some(h), _)) if h.is_repo => Ok(None),
                Ok(_) => Ok(Some(format!("Note: project #{id} is not a git repository."))),
            }
        }
    }
}

/// How long the folder check waits for git.
const GIT_PROBE: std::time::Duration = std::time::Duration::from_secs(3);

impl PersonalAgentEngine {
    /// What a dispatch or a message hands over: the sources it names (and
    /// the one it is for), then its notes. Taken up with nothing to answer
    /// to — no input, none named — it hands over its notes as what it took
    /// up on its own, and must have some.
    pub(super) async fn handoff_sources(
        &self,
        named: &[String],
        input: Option<&super::messages::Input>,
        notes: Option<&str>,
    ) -> Result<Vec<NewSource>, String> {
        let me = format!("bot:{}", self.bot().await);
        let notes = notes.map(str::trim).filter(|n| !n.is_empty());
        if named.is_empty() && input.is_none() {
            let Some(n) = notes else {
                return Err("`sources` is empty and there is no input to take it from: name the \
                            inputs it comes from, or say in `notes` what you are taking up on \
                            your own"
                    .into());
            };
            return Ok(vec![NewSource {
                kind: SourceKind::Initiative,
                author: me,
                input_ref: NOTES_REF.into(),
                body: n.to_string(),
                blocks: None,
                at: chrono::Utc::now(),
            }]);
        }
        let mut out = self.named_inputs(named, input).await?;
        if let Some(n) = notes {
            out.push(NewSource {
                kind: SourceKind::RelayNote,
                author: me,
                input_ref: NOTES_REF.into(),
                body: n.to_string(),
                blocks: None,
                at: chrono::Utc::now(),
            });
        }
        Ok(out)
    }

    /// The owner's own words a chain started at (`lineage`): their message,
    /// when they typed it.
    pub(super) async fn owner_words_of(&self, lineage: &svc::Lineage) -> Option<NewSource> {
        let id = lineage.origin_row_id?;
        let row = svc::get_row(&self.db.conn, id).await.ok().flatten()?;
        if !super::messages::typed_row(&row) {
            return None;
        }
        let blocks = row
            .data
            .as_deref()
            .and_then(|d| serde_json::from_str::<Value>(d).ok())
            .and_then(|d| d.get("blocks").cloned())
            .filter(|b| b.as_array().is_some_and(|a| !a.is_empty()))
            .map(|b| b.to_string());
        Some(NewSource {
            kind: SourceKind::Owner,
            author: "owner".into(),
            input_ref: format!("#{}", row.id),
            body: row.body,
            blocks,
            at: row.created_at,
        })
    }

    /// The names of the assistants who wrote `sources`.
    pub(super) async fn author_names(&self, sources: &[Source]) -> HashMap<i32, String> {
        author_names(&self.db.conn, sources).await
    }

    /// Dispatch `d`'s bundle, all of it.
    pub(super) async fn bundle_of(&self, d: &dispatch_entity::Model) -> Vec<Source> {
        hsvc::bundle_at(&self.db.conn, (HolderKind::Dispatch, d.id), None)
            .await
            .unwrap_or_default()
    }

    /// Dispatch `d`'s bundle as far as `version`, whole, and its
    /// attachments.
    pub(super) async fn render_dispatch(
        &self,
        d: &dispatch_entity::Model,
        version: i32,
    ) -> (String, Vec<PromptInputBlock>) {
        render_dispatch(&self.db.conn, d, version).await
    }

    /// What dispatch `d`'s work starts with — and every new session of it.
    pub(super) async fn work_prompt(
        &self,
        d: &dispatch_entity::Model,
    ) -> (String, Vec<PromptInputBlock>) {
        work_prompt(&self.db.conn, d).await
    }

    /// Keep what `row`'s work is started with on it (its `prompt`).
    pub(super) async fn keep_first_prompt(
        &self,
        row: dispatch_entity::Model,
    ) -> dispatch_entity::Model {
        let (text, _) = self.work_prompt(&row).await;
        match svc::set_dispatch_prompt(&self.db.conn, row.id, &text).await {
            Ok(()) => dispatch_entity::Model { prompt: text, ..row },
            Err(_) => row,
        }
    }

    /// What dispatch `d`'s card shows of its bundle.
    pub(super) async fn handoff_card_of(&self, d: &dispatch_entity::Model) -> Option<Value> {
        handoff_info(&self.db.conn, d).await
    }

    /// The owner's answers to dispatch `dispatch_id`'s work while it ran.
    pub(super) async fn owner_answers(&self, dispatch_id: i32) -> Option<String> {
        owner_answers(&self.db.conn, dispatch_id).await
    }
}

/// Whether dispatch `d`'s work is still to get what was added to its
/// bundle: a version whose send did not reach it is not sent again by
/// itself, so it is not on its way.
pub fn additions_on_the_way(d: &dispatch_entity::Model) -> bool {
    d.bundle_version != d.delivered_version
        && !(d.bundle_version.is_some() && d.bundle_version == d.send_failed_version)
}

/// What dispatch `d`'s card shows of its bundle: its version and how far
/// the work has it, the owner's words (cut), the notes, the inputs.
pub async fn handoff_info(conn: &DatabaseConnection, d: &dispatch_entity::Model) -> Option<Value> {
    let version = d.bundle_version?;
    let sources: Vec<NewSource> = hsvc::bundle_at(conn, (HolderKind::Dispatch, d.id), None)
        .await
        .unwrap_or_default()
        .iter()
        .map(as_new)
        .collect();
    let mut data = card_data(&sources, d.notes.as_deref(), version);
    if let Some(map) = data.as_object_mut() {
        map.insert("delivered_version".into(), json!(d.delivered_version));
        map.insert(
            "pending".into(),
            json!(version > d.delivered_version.unwrap_or(1) && additions_on_the_way(d)),
        );
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;

    fn src(version: i32, seq: i32, kind: SourceKind, r: &str, author: &str, body: &str) -> Source {
        Source {
            id: seq,
            holder_kind: HolderKind::Dispatch,
            holder_id: 12,
            seq,
            version,
            kind,
            author: author.into(),
            input_ref: r.into(),
            body: body.into(),
            blocks: None,
            created_at: Utc::now(),
        }
    }

    fn names() -> HashMap<i32, String> {
        HashMap::from([(2, "阿星".to_string()), (3, "研发".to_string())])
    }

    /// A follow-up's card shows what it adds: the owner's words of the new
    /// versions, and the work's own assistant's note on them — not what the
    /// work was handed first.
    #[test]
    fn a_delta_card_shows_what_was_added() {
        let sources = vec![
            src(1, 0, SourceKind::Owner, "#473", "owner", "再开发一个测试页面"),
            src(1, 1, SourceKind::RelayNote, "notes", "bot:6", "优先核对路由"),
            src(2, 2, SourceKind::Owner, "#480", "owner", "要自然优美风格的"),
            src(2, 3, SourceKind::RelayNote, "m42", "bot:2", "补充韬对本次页面的要求"),
            src(2, 4, SourceKind::RelayNote, "note:1", "bot:6", "采用自然配色"),
        ];
        let card = delta_card(&sources, 1, 2, "bot:6").unwrap();
        assert_eq!(card["version"], 2);
        assert_eq!(card["owner_excerpt"], "要自然优美风格的");
        assert_eq!(card["notes"], "采用自然配色", "the work's own assistant's note");
        assert_eq!(card["sources"], serde_json::json!(["#480", "m42", "note:1"]));
        // No note of its own: the last.
        let card = delta_card(&sources, 1, 2, "bot:9").unwrap();
        assert_eq!(card["notes"], "采用自然配色");
        let card = delta_card(&sources[..4], 1, 2, "bot:6").unwrap();
        assert_eq!(card["notes"], "补充韬对本次页面的要求");
        // Nothing of the kind added: none.
        assert!(delta_card(&sources, 2, 2, "bot:6").is_none());
        // A pull request round's: what codeg has it do, with no words of
        // the owner's.
        let round = vec![
            src(1, 0, SourceKind::Owner, "#473", "owner", "再开发一个测试页面"),
            src(2, 1, SourceKind::Contract, "pr:7/round:1", "codeg", "Fix the failing checks"),
            src(2, 2, SourceKind::External, "pr:7/checks", "codeg", "log"),
        ];
        let card = delta_card(&round, 1, 2, "bot:6").unwrap();
        assert!(card["owner_excerpt"].is_null());
        assert_eq!(card["task_excerpt"], "Fix the failing checks");
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    /// A task needs a repository with a commit, on a branch; a session takes
    /// any folder that is there, saying what it lacks; a chat none.
    #[tokio::test]
    async fn the_folder_is_checked_before_work_goes_to_it() {
        let tmp = tempfile::tempdir().unwrap();
        let path = |p: &std::path::Path| p.to_string_lossy().to_string();
        let gone = tmp.path().join("gone");
        assert!(check_folder(DispatchMode::Task, 1, &path(&gone)).await.is_err());
        assert!(check_folder(DispatchMode::Session, 1, &path(&gone)).await.is_err());
        assert_eq!(check_folder(DispatchMode::Chat, 1, &path(&gone)).await, Ok(None));
        let empty = tmp.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(check_folder(DispatchMode::Task, 1, &path(&empty)).await.is_err());
        assert!(check_folder(DispatchMode::Session, 1, &path(&empty)).await.unwrap().is_some());
        let plain = tmp.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(plain.join("a.txt"), "a").unwrap();
        assert!(check_folder(DispatchMode::Task, 1, &path(&plain))
            .await
            .unwrap_err()
            .contains("not a git repository"));
        assert!(check_folder(DispatchMode::Session, 1, &path(&plain)).await.unwrap().is_some());
        git(&plain, &["init", "-q"]);
        assert!(check_folder(DispatchMode::Task, 1, &path(&plain))
            .await
            .unwrap_err()
            .contains("no commit"));
        git(&plain, &["add", "-A"]);
        git(&plain, &["commit", "-q", "-m", "base"]);
        assert_eq!(check_folder(DispatchMode::Task, 1, &path(&plain)).await, Ok(None));
        assert_eq!(check_folder(DispatchMode::Session, 1, &path(&plain)).await, Ok(None));
        git(&plain, &["checkout", "-q", "--detach"]);
        assert!(check_folder(DispatchMode::Task, 1, &path(&plain))
            .await
            .unwrap_err()
            .contains("detached"));
    }

    /// An addition rendered for the task board reads as one.
    /// With no words of the owner's, an approval card shows what codeg has
    /// the work do.
    #[test]
    fn a_card_without_the_owners_words_shows_the_task() {
        let routine = contract_source("routine:4/run:2".into(), "Triage the new issues".into());
        let data = card_data(std::slice::from_ref(&routine), None, 1);
        assert_eq!(data["owner_excerpt"], Value::Null);
        assert_eq!(data["task_excerpt"], "Triage the new issues");
        let owner = as_new(&src(1, 1, SourceKind::Owner, "#5", "owner", "Fix the login"));
        let data = card_data(&[owner, routine], None, 1);
        assert_eq!(data["owner_excerpt"], "Fix the login");
        assert_eq!(data["task_excerpt"], Value::Null);
    }

    /// What a turn of the assistant's own session takes along: text always,
    /// each attachment once, within the budget, and none whose file is gone.
    #[tokio::test]
    async fn what_a_turn_takes_along_stays_within_its_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let there = tmp.path().join("shot.png");
        std::fs::write(&there, vec![0u8; 1000]).unwrap();
        let uri = |p: &std::path::Path| {
            let p = p.to_string_lossy().replace('\\', "/");
            if p.starts_with('/') {
                format!("file://{p}")
            } else {
                format!("file:///{p}")
            }
        };
        let marker = |u: String| PromptInputBlock::Image {
            data: String::new(),
            mime_type: "image/png".into(),
            uri: Some(u),
        };
        let inline = PromptInputBlock::Image {
            data: "A".repeat(4000),
            mime_type: "image/png".into(),
            uri: None,
        };
        let mut blocks = vec![PromptInputBlock::Text { text: "owner".into() }, inline.clone()];
        let mut budget = 2500;
        let left = read_along(
            &mut blocks,
            vec![
                PromptInputBlock::Text { text: "what it was asked".into() },
                // The owner's own already: once.
                inline.clone(),
                marker(uri(&there)),
                // Again: once.
                marker(uri(&there)),
                // Gone: left out.
                marker(uri(&tmp.path().join("gone.png"))),
                // 3000 bytes: over what is left.
                PromptInputBlock::Image {
                    data: "B".repeat(4000),
                    mime_type: "image/png".into(),
                    uri: None,
                },
            ],
            &mut budget,
        )
        .await;
        assert_eq!(left, 2);
        assert_eq!(blocks.len(), 4, "{blocks:?}");
        assert_eq!(blocks[2], PromptInputBlock::Text { text: "what it was asked".into() });
        assert_eq!(blocks[3], marker(uri(&there)));
        assert_eq!(budget, 1500);
    }

    #[test]
    fn an_addition_is_known_by_its_tag() {
        let sources = vec![src(2, 0, SourceKind::Owner, "#2", "owner", "more")];
        assert!(is_addition(&render_delta(&Header::dispatch(1, None), &sources, 1, 2, &names())));
        assert!(!is_addition("Please also fix the footer."));
    }

    /// What an addition sends is what came after the version the work has.
    #[test]
    fn a_delta_brings_what_is_new() {
        let sources = vec![
            src(1, 0, SourceKind::Owner, "#1", "owner", "first"),
            src(2, 1, SourceKind::Owner, "#2", "owner", "second"),
            src(3, 2, SourceKind::RelayNote, "m5", "bot:3", "third"),
        ];
        let text = render_delta(&Header::dispatch(1, None), &sources, 1, 3, &names());
        assert!(text.contains("version 1 → 3"));
        assert!(!text.contains("first") && text.contains("second") && text.contains("third"));
        assert!(text.contains("[handoff v2 · #2 · owner"));
        assert_eq!(attachments(&sources, Some(1), 3).len(), 0);
    }
}
