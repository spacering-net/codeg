//! claude driver: `rewind` (task D9).
//!
//! Fork and rewind (DESIGN §3.3, §16.2), both by Claude Code's own means.
//!
//! # The transcript
//!
//! Items are named by the records of the session's transcript
//! (`codeg_history::item_ids::claude`), and so are the CLI's cut points. A
//! transcript is a tree of `parentUuid` links whose abandoned branches stay
//! in the file; [`Transcript`] is the branch the session is on: from the
//! last entry of the main chain, or from the leaf the last `last-prompt`
//! line names when that is another branch, back to the start. It is read,
//! never edited.
//!
//! # Fork
//!
//! `--resume <parent> --fork-session --session-id <new>`, with
//! `--resume-session-at <last entry of the turn>` when a turn is named. The
//! forked session is a process of its own, started in the mode, model and
//! effort the parent is in; once it is up the driver goes on with it and
//! ends the parent's process. Until then, and when it doesn't come up, the
//! driver stays with the parent. The copy keeps its entries' uuids.
//!
//! The CLI writes the fork's transcript with its first prompt. Until then
//! its conversation is its parent's up to the [`ForkPoint`] the driver leaves
//! in the fork's session directory (`fork.json`): codeg-history reads it from
//! there, a resume forks again there ([`SessionStart::resolve`]), and so do a
//! fork and a rewind of the fork. A fork whose marker can't be written fails.
//!
//! # Rewind
//!
//! To just before a prompt. Files first, when asked for: `rewind_files` as a
//! dry run, then for real; files that can't be restored leave the
//! conversation as it is too. Then the conversation: the control request
//! `rewind_conversation` where the CLI says it needs no restart after it
//! (`rewind_replaces_restart_v2`), else Claude is started again on the same
//! session at the entry before the prompt (`--resume-session-at`), after a
//! `last-prompt` line that names the entry as the session's leaf, as
//! claude-agent-acp does it. If that start fails, the session is started
//! again whole; when the line can't be taken back, the CLI opens it cut after
//! all, and the rewind has happened.
//!
//! Files restored and a conversation that wasn't cut stay so: the CLI has no
//! way to undo the files, and the same rewind again finishes it.
//!
//! `thread.truncate` goes out only once the CLI has taken the cut. Until the
//! next prompt is written, the dropped one is the transcript's newest; the
//! `rewind.json` beside the transcript (claude-agent-acp's marker, which
//! codeg-history reads) says it is gone.
//!
//! What a compaction took out of the conversation can't be rewound to: the
//! CLI refuses it in place (`stale_target`, or `target_not_found` once it was
//! resumed) and doesn't start at an entry from before it (checked with
//! 2.1.358). [`Transcript::before_prompt`] says so before any file is
//! restored. A fork there works.
//!
//! A prompt stopped before the CLI wrote it down (it does once the prompt's
//! hooks have run) is in no branch: [`DriverError::NotRecorded`]. Attachments
//! and the interrupt marker may be there in its place, and the conversation
//! goes on from them.
//!
//! Both refuse while a turn or a background task runs: the process that
//! runs it would end, or go on without the messages it came from.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use codeg_history::item_ids::claude::{is_tool_call_block, PROVIDER};
use codeg_history::parsers::claude::{
    find_session_file_in, is_interrupt_marker, is_meta_message, ForkPoint,
};
use codeg_protocol::agent::{AgentEvent, CancelCause, Failure, FailureClass, ItemId};
use serde_json::{json, Map, Value};
use tokio::sync::oneshot;

use super::idle_compaction;
use super::launch::{create_private_dir, write_private_file, SessionStart, CONFIG_DIR_VAR};
use super::turn::RunningWork;
use super::{lock, stop, ClaudeDriver, ClaudeSession, OpenAttempt};
use crate::driver::{DriverError, Forked, OpenSession};

/// The capability of a CLI whose `rewind_conversation` needs no restart.
const REPLACES_RESTART: &str = "rewind_replaces_restart_v2";

/// How long `rewind_conversation` may take (it rewrites the session's state
/// and may end background commands).
const REWIND_TIMEOUT: Duration = Duration::from_secs(60);

/// The message was compacted out of the conversation.
const COMPACTED_AWAY: &str = "Claude Code can't rewind to a message from before the conversation \
     was compacted. Fork the conversation at this message instead.";

fn refused(message: impl Into<String>) -> DriverError {
    DriverError::failed(Failure::new(FailureClass::Request, message))
}

fn gone() -> DriverError {
    refused("This message is not part of Claude Code's conversation any more.")
}

fn compacted_away() -> DriverError {
    refused(COMPACTED_AWAY)
}

/// Refuse to `what` ("fork", "rewind") while something runs.
fn ensure_idle(session: &ClaudeSession, what: &str) -> Result<(), DriverError> {
    match session.turn.running_work() {
        None => Ok(()),
        Some(RunningWork::Turn) => Err(refused(format!(
            "Claude Code can't {what} while a turn is running. Stop it, or wait for it to end."
        ))),
        Some(RunningWork::Background) => Err(refused(format!(
            "Claude Code can't {what} while a background task is running. Stop it, or wait for \
             it to end."
        ))),
    }
}

/// What a process that takes `session` over is opened with: the same, in the
/// mode, model and effort the session is in now.
fn successor(session: &ClaudeSession) -> OpenSession {
    OpenSession {
        initial_options: session.options.current_choices(),
        ..session.open.clone()
    }
}

/// `session`'s process is replaced: what it still asked needs no answer, and
/// the jobs it scheduled go with it.
fn replaced(driver: &ClaudeDriver, session: &ClaudeSession) {
    driver.ctx.events.waits_until(driver.fence, None);
    for id in session.requests.open_requests() {
        driver
            .ctx
            .requests
            .withdraw(driver.fence, &id, CancelCause::SessionEnded);
    }
}

// ---------------------------------------------------------------------------
// Fork.
// ---------------------------------------------------------------------------

/// `Forking::fork`: at the end of the turn `at` belongs to, or at the tip.
pub(super) async fn fork(driver: &ClaudeDriver, at: Option<ItemId>) -> Result<Forked, DriverError> {
    let (attempt, parent, mut cancel) = driver.begin_swap()?;
    let _attended = idle_compaction::make_way(&parent).await;
    match start_fork(driver, &attempt, &parent, at.as_ref(), &mut cancel).await {
        Ok(session) => {
            let forked = Forked {
                session_id: session.session_id().to_string(),
            };
            if !attempt.settle(Some(&session)) {
                // A close took over: it ends the parent, not the fork, whose
                // marker names a session nobody was told of.
                session.shutdown().await;
                attempt.finish();
                return Err(DriverError::Closed);
            }
            attempt.finish();
            replaced(driver, &parent);
            stop(parent).await;
            Ok(forked)
        }
        Err(error) => {
            let settled = attempt.settle(Some(&parent));
            attempt.finish();
            Err(if settled { error } else { DriverError::Closed })
        }
    }
}

async fn start_fork(
    driver: &ClaudeDriver,
    attempt: &OpenAttempt<'_>,
    parent: &Arc<ClaudeSession>,
    at: Option<&ItemId>,
    cancel: &mut oneshot::Receiver<()>,
) -> Result<Arc<ClaudeSession>, DriverError> {
    ensure_idle(parent, "fork")?;
    let saved = read_saved(driver, parent).await?;
    let mut end = None;
    if let Some(item) = at {
        let item = ItemRef::parse(item).ok_or_else(gone)?;
        let saved = saved.as_ref().ok_or_else(nothing_saved)?;
        end = saved
            .transcript
            .end_of_turn(&item, |uuid| parent.turn.is_steer(uuid))?;
    }
    // Without a transcript there is nothing to take along.
    let mut parent_id = parent.turn.session_id();
    let mut point = None;
    if let Some(saved) = saved {
        let last = end.clone().or_else(|| saved.transcript.leaf());
        if let Some(origin) = saved.parent_id {
            // The parent's own conversation may have gone on: never its tip.
            parent_id = origin;
            end = last.clone();
        }
        point = last.map(|last| (saved.path, parent_id.clone(), last));
    }
    let start = SessionStart::Fork {
        parent_id,
        session_id: uuid::Uuid::new_v4().to_string(),
        at: end,
    };
    let (session, _) = driver
        .start_session(attempt, start, &successor(parent), cancel)
        .await?;
    if let Some((transcript, parent_id, last)) = point {
        let noted = write_fork_point(&transcript, session.session_id(), &parent_id, &last).await;
        if let Err(error) = noted {
            // Unprompted, it could be neither read nor opened again.
            session.shutdown().await;
            return Err(refused(format!(
                "Could not save where the conversation was forked beside {}: {error}",
                transcript.display()
            )));
        }
    }
    Ok(session)
}

/// Leave the marker of the fork `session_id`: its conversation is the one in
/// `transcript`, `parent_id`'s, up to the entry `at`.
async fn write_fork_point(
    transcript: &Path,
    session_id: &str,
    parent_id: &str,
    at: &str,
) -> io::Result<()> {
    let point = ForkPoint {
        parent_session_id: parent_id.to_string(),
        resume_session_at: at.to_string(),
    };
    let marker = ForkPoint::marker_path(transcript, session_id);
    write_marker(marker, serde_json::to_string(&point)?).await
}

/// Write a session directory's marker file, whole or not at all.
async fn write_marker(marker: PathBuf, text: String) -> io::Result<()> {
    blocking(move || {
        if let Some(dir) = marker.parent() {
            create_private_dir(dir)?;
        }
        let staged = marker.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let done =
            write_private_file(&staged, &text).and_then(|()| std::fs::rename(&staged, &marker));
        if done.is_err() {
            let _ = std::fs::remove_file(&staged);
        }
        done
    })
    .await
}

// ---------------------------------------------------------------------------
// Rewind.
// ---------------------------------------------------------------------------

/// Where a rewind cuts.
#[derive(Debug)]
struct Cut {
    transcript: PathBuf,
    /// Whose transcript that is, for a fork that has none of its own yet
    /// ([`ForkPoint`]).
    parent_id: Option<String>,
    /// The prompt that goes, with everything after it.
    prompt: String,
    /// The entry before it, the conversation's last then; `None` when the
    /// prompt is its first.
    end: Option<String>,
    /// The conversation's last entry now.
    leaf: Option<String>,
}

impl Cut {
    /// Name `last` as the last entry of the session `session_id`, so that a
    /// CLI started on it opens it there: in its transcript, or in the marker
    /// of a fork that has none. A transcript only while no process has it
    /// open.
    async fn end_at(&self, session_id: &str, last: &str) -> io::Result<()> {
        match &self.parent_id {
            None => name_leaf(&self.transcript, session_id, last).await,
            Some(parent_id) => {
                write_fork_point(&self.transcript, session_id, parent_id, last).await
            }
        }
    }
}

/// The session the driver goes on with, and how the rewind went. No session:
/// the last one's process was ended and none came up again.
type Rewound = (Option<Arc<ClaudeSession>>, Result<(), DriverError>);

/// `Rewinding::rewind`: to just before the prompt `before`.
pub(super) async fn rewind(
    driver: &ClaudeDriver,
    before: ItemId,
    restore_files: bool,
) -> Result<(), DriverError> {
    let (attempt, live, mut cancel) = driver.begin_swap()?;
    let _attended = idle_compaction::make_way(&live).await;
    let (next, outcome) =
        cut(driver, &attempt, &live, &before, restore_files, &mut cancel).await;
    let stays = next.as_ref().is_some_and(|next| Arc::ptr_eq(next, &live));
    let settled = match (&next, &outcome) {
        // `exited` ends the connection with the same words.
        (None, Err(DriverError::Failed(failure))) => attempt.lose(failure.clone()),
        _ => attempt.settle(next.as_ref()),
    };
    if !settled {
        // A close took over; what was started since is this attempt's.
        if let Some(session) = next {
            session.shutdown().await;
        }
    }
    attempt.finish();
    if !settled {
        return Err(DriverError::Closed);
    }
    if !stays {
        replaced(driver, &live);
    }
    outcome?;
    driver
        .ctx
        .events
        .emit(driver.fence, AgentEvent::ThreadTruncate { item_id: before });
    Ok(())
}

async fn cut(
    driver: &ClaudeDriver,
    attempt: &OpenAttempt<'_>,
    live: &Arc<ClaudeSession>,
    before: &ItemId,
    restore_files: bool,
    cancel: &mut oneshot::Receiver<()>,
) -> Rewound {
    let stays = |outcome: Result<(), DriverError>| (Some(Arc::clone(live)), outcome);
    let cut = match find_cut(driver, live, before).await {
        Ok(cut) => cut,
        Err(error) => return stays(Err(error)),
    };
    let in_place = live
        .initialize_response()
        .is_some_and(|answer| answer.has_capability(REPLACES_RESTART));
    if !in_place && cut.end.is_none() {
        return stays(Err(refused(
            "This version of Claude Code can't rewind to the first message. Start a new \
             conversation instead.",
        )));
    }
    if restore_files {
        if let Err(error) = restore(live, &cut.prompt).await {
            return stays(Err(error));
        }
    }
    let session_id = live.turn.session_id();
    let (next, outcome) = match (&cut.end, in_place) {
        (Some(end), false) => {
            restart_at(driver, attempt, live, &cut, end, restore_files, cancel).await
        }
        _ => stays(rewind_in_place(live, &cut.prompt).await),
    };
    match outcome {
        Ok(()) => {
            mark_dropped(&cut, &session_id).await;
            (next, Ok(()))
        }
        // Without a session, the failure says it already ([`lost`]).
        Err(error) if restore_files && next.is_some() => {
            (next, Err(files_were_restored(error)))
        }
        Err(error) => (next, Err(error)),
    }
}

async fn find_cut(
    driver: &ClaudeDriver,
    live: &ClaudeSession,
    before: &ItemId,
) -> Result<Cut, DriverError> {
    ensure_idle(live, "rewind")?;
    let Some(ItemRef::Message(prompt)) = ItemRef::parse(before) else {
        return Err(refused("Claude Code can only rewind to a message you sent."));
    };
    let saved = read_saved(driver, live)
        .await?
        .ok_or(DriverError::NotRecorded)?;
    let end = saved.transcript.before_prompt(&prompt)?;
    Ok(Cut {
        transcript: saved.path,
        parent_id: saved.parent_id,
        prompt,
        end,
        leaf: saved.transcript.leaf(),
    })
}

/// Restore the files as they were at `prompt`: a dry run first, so nothing
/// is touched when it can't be done.
async fn restore(session: &ClaudeSession, prompt: &str) -> Result<(), DriverError> {
    let not_restored = |mut failure: Failure| {
        failure.message = format!(
            "The files can't be restored: {}. The conversation was not rewound.",
            failure.message.trim_end_matches('.')
        );
        DriverError::failed(failure)
    };
    for dry_run in [true, false] {
        let reply = session
            .control
            .rewind_files(prompt, dry_run)
            .await
            .map_err(|error| not_restored(error.into_failure()))?;
        if let Some(problem) = files_problem(&reply.payload) {
            return Err(not_restored(Failure::new(FailureClass::Request, problem)));
        }
    }
    Ok(())
}

/// Why a `rewind_files` answer means the files can't all be restored.
fn files_problem(payload: &Value) -> Option<String> {
    if payload.get("canRewind").and_then(Value::as_bool) != Some(true) {
        return Some(
            payload
                .get("error")
                .and_then(Value::as_str)
                .filter(|error| !error.trim().is_empty())
                .unwrap_or("Claude Code kept no copy of them from before this message")
                .to_string(),
        );
    }
    // Files whose backup is missing: they would stay as they are.
    let lost = match payload.get("skippedForFailedBackup") {
        Some(Value::Array(files)) => files.len() as u64,
        Some(count) => count.as_u64().unwrap_or(0),
        None => 0,
    };
    (lost > 0).then(|| format!("Claude Code's copies of {lost} of them are missing"))
}

/// The files went back but the conversation wasn't cut. Restoring them again
/// changes nothing, so the same rewind can be asked for again.
fn files_were_restored(error: DriverError) -> DriverError {
    match error {
        DriverError::Failed(mut failure) => {
            failure.message = format!(
                "The files are back as they were before this message, but the conversation is \
                 unchanged: {}. Rewind to it again to finish.",
                failure.message.trim_end_matches('.')
            );
            DriverError::Failed(failure)
        }
        other => other,
    }
}

/// The CLI cuts its own conversation and goes on.
async fn rewind_in_place(session: &ClaudeSession, prompt: &str) -> Result<(), DriverError> {
    let fields = Map::from_iter([
        ("target_message_uuid".to_string(), Value::from(prompt)),
        ("replaces_restart".to_string(), Value::from(true)),
    ]);
    let reply = session
        .control
        .request("rewind_conversation", fields, REWIND_TIMEOUT)
        .await
        .map_err(|error| DriverError::failed(error.into_failure()))?;
    match rewind_refusal(&reply.payload) {
        None => Ok(()),
        Some(message) => Err(refused(message)),
    }
}

/// Why a `rewind_conversation` answer is no rewind; `None` when it is one.
fn rewind_refusal(payload: &Value) -> Option<String> {
    if payload.get("rewound").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let reason = ["reason", "error"]
        .iter()
        .find_map(|key| payload.get(*key).and_then(Value::as_str));
    Some(match reason {
        Some("turn_running") => {
            "Claude Code can't rewind while a turn is running. Stop it, or wait for it to end."
                .to_string()
        }
        Some("target_not_found") => {
            "This message is not part of Claude Code's conversation any more.".to_string()
        }
        Some("stale_target") => COMPACTED_AWAY.to_string(),
        Some(reason) => format!("Claude Code did not rewind the conversation ({reason})."),
        None => "Claude Code did not say that it rewound the conversation.".to_string(),
    })
}

/// Start Claude again on the same session, cut after `end`. When it doesn't
/// come up, start it again whole (or as its transcript has it by then: see
/// [`undo_cut`]); when that fails too, the session is lost ([`lost`]).
/// `files_restored`: the files went back before it.
async fn restart_at(
    driver: &ClaudeDriver,
    attempt: &OpenAttempt<'_>,
    live: &Arc<ClaudeSession>,
    cut: &Cut,
    end: &str,
    files_restored: bool,
    cancel: &mut oneshot::Receiver<()>,
) -> Rewound {
    let session_id = live.turn.session_id();
    let open = successor(live);
    // From here there is no live process to go back to.
    *lock(&attempt.keep) = None;
    live.shutdown().await;
    let named = cut.end_at(&session_id, end).await;
    let cut_written = named.is_ok();
    let started = match named {
        Ok(()) => {
            let start = SessionStart::Resume {
                session_id: session_id.clone(),
                at: Some(end.to_string()),
            };
            driver.start_session(attempt, start, &open, cancel).await
        }
        Err(error) => Err(refused(format!(
            "Could not save where the conversation is cut in or beside {}: {error}",
            cut.transcript.display()
        ))),
    };
    let error = match started {
        Ok((session, _)) => return (Some(session), Ok(())),
        Err(error) => error,
    };
    let still_cut = undo_cut(cut, &session_id, end, cut_written).await;
    let again = SessionStart::Resume {
        session_id: session_id.clone(),
        at: None,
    };
    match driver.start_session(attempt, again, &open, cancel).await {
        Ok((session, _)) if still_cut => {
            tracing::warn!(
                target: "codeg_lib::drivers::claude::rewind",
                "[claude] the session opened at the cut on the second start; the first: {error}"
            );
            (Some(session), Ok(()))
        }
        Ok((session, _)) => (Some(session), Err(error)),
        Err(again) => {
            if still_cut {
                // Whoever opens the session next finds it cut.
                mark_dropped(cut, &session_id).await;
            }
            tracing::warn!(
                target: "codeg_lib::drivers::claude::rewind",
                "[claude] a rewind failed ({error}) and the session did not start again: {again}"
            );
            (None, Err(lost(&again, files_restored, still_cut)))
        }
    }
}

/// The session is gone, `again` being why it didn't start again: what became
/// of the files and of the conversation, which the next connection opens.
fn lost(again: &DriverError, files_restored: bool, still_cut: bool) -> DriverError {
    let left = match (files_restored, still_cut) {
        (true, true) => "The files and the conversation are back as they were before this message",
        (true, false) => {
            "The files are back as they were before this message, but the conversation is \
             unchanged (rewind to it again to finish)"
        }
        (false, true) => "The conversation is back as it was before this message",
        (false, false) => "The conversation is unchanged",
    };
    DriverError::failed(Failure::new(
        FailureClass::Transport,
        format!("{left}. Claude Code did not start again: {again}"),
    ))
}

/// Name the conversation's own last entry again after a cut after `end` that
/// didn't start. Returns whether the CLI will open the session cut all the
/// same: the cut (`cut_written`) is still the last word on disk.
async fn undo_cut(cut: &Cut, session_id: &str, end: &str, cut_written: bool) -> bool {
    let Some(leaf) = &cut.leaf else {
        return false;
    };
    let Err(error) = cut.end_at(session_id, leaf).await else {
        return false;
    };
    tracing::warn!(
        target: "codeg_lib::drivers::claude::rewind",
        "[claude] could not undo the cut in {}: {error}",
        cut.transcript.display()
    );
    let (path, prompt) = (cut.transcript.clone(), cut.prompt.clone());
    let marker = cut
        .parent_id
        .is_some()
        .then(|| ForkPoint::marker_path(&path, session_id));
    let end = end.to_string();
    blocking(move || match marker {
        Some(marker) => ForkPoint::read(&marker)
            .map(|point| point.resume_session_at == end)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound)),
        None => Ok(Transcript::read(&path)?.before_prompt(&prompt).is_err()),
    })
    .await
    .unwrap_or(cut_written)
}

/// Run file work off the async runtime.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(io::Error::other(error)))
}

/// Append the line that names `leaf` as the session's last entry
/// (claude-agent-acp's own `last-prompt` line). No process has the
/// transcript open.
async fn name_leaf(transcript: &Path, session_id: &str, leaf: &str) -> io::Result<()> {
    let line = json!({
        "type": "last-prompt",
        "leafUuid": leaf,
        "explicit": true,
        "sessionId": session_id,
    });
    let path = transcript.to_path_buf();
    blocking(move || {
        use std::io::{Read, Seek, SeekFrom, Write};

        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .append(true)
            .open(&path)?;
        let mut text = format!("{line}\n");
        if file.seek(SeekFrom::End(0))? > 0 {
            let mut last = [0u8; 1];
            file.seek(SeekFrom::End(-1))?;
            file.read_exact(&mut last)?;
            if last != *b"\n" {
                // A line the last process didn't finish.
                text.insert(0, '\n');
            }
        }
        file.write_all(text.as_bytes())?;
        file.sync_all()
    })
    .await
}

/// Leave `rewind.json` beside the transcript, for whoever reads the
/// conversation before its next prompt; a fork without a transcript has its
/// own marker moved instead. Best effort: the CLI has taken the cut already.
async fn mark_dropped(cut: &Cut, session_id: &str) {
    let written = match (&cut.parent_id, &cut.end) {
        (None, Some(end)) => {
            let marker = json!({ "resumeSessionAt": end, "droppedPromptUuid": cut.prompt });
            let path = cut.transcript.with_extension("").join("rewind.json");
            write_marker(path, marker.to_string()).await
        }
        // The marker needs an entry to go on from.
        (None, None) => Ok(()),
        (Some(_), Some(end)) => cut.end_at(session_id, end).await,
        // An empty conversation, forked from nothing.
        (Some(_), None) => {
            let marker = ForkPoint::marker_path(&cut.transcript, session_id);
            blocking(move || std::fs::remove_file(marker)).await
        }
    };
    if let Err(error) = written {
        tracing::warn!(
            target: "codeg_lib::drivers::claude::rewind",
            "[claude] could not mark the rewind beside {}: {error}",
            cut.transcript.display()
        );
    }
}

// ---------------------------------------------------------------------------
// The transcript.
// ---------------------------------------------------------------------------

/// The record an item id names (`codeg_history::item_ids::claude`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum ItemRef {
    /// `u:<uuid>` or `a:<uuid>:<index>`.
    Message(String),
    /// `t:<id>`, the call itself or an item derived from it.
    Tool(String),
}

impl ItemRef {
    /// The segment and session are left out: a fork's copies keep their
    /// uuids, and no two sessions share one otherwise.
    fn parse(item: &ItemId) -> Option<Self> {
        let (_, keyed) = item.as_str().split_once(&format!(":{PROVIDER}:"))?;
        let mut parts = keyed.split(':').skip(1);
        let kind = parts.next()?;
        let name = parts.next().filter(|name| !name.is_empty())?.to_string();
        match kind {
            "u" | "a" => Some(Self::Message(name)),
            "t" => Some(Self::Tool(name)),
            // Still streaming: not in the transcript.
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    /// A prompt somebody sent.
    Prompt,
    /// What the CLI started a turn of its own with (a background task's
    /// notification), or another session's message.
    Injected,
    Other,
}

/// One entry of the main chain.
#[derive(Debug)]
struct Entry {
    uuid: String,
    /// `parentUuid`, or across a compaction `logicalParentUuid`.
    parent: Option<String>,
    kind: EntryKind,
    /// The uuid a steer the running turn took in was sent under.
    steer: Option<String>,
    /// The ids of the tool calls in it.
    calls: Vec<String>,
    /// At the boundary of a compaction: the entries from before it that stay
    /// in the conversation.
    kept: Option<Vec<String>>,
}

/// What a `compact_boundary` record says it kept; `None` for any other
/// record, and for a boundary that kept entries without naming them.
fn kept_by_compaction(record: &Value) -> Option<Vec<String>> {
    if text_at(record, "subtype") != Some("compact_boundary") {
        return None;
    }
    let metadata = record.get("compactMetadata");
    let part = |key: &str| metadata.and_then(|metadata| metadata.get(key));
    let Some(kept) = part("preservedMessages") else {
        return part("preservedSegment").is_none().then(Vec::new);
    };
    let uuids = ["allUuids", "uuids"]
        .iter()
        .find_map(|key| kept.get(*key)?.as_array())?;
    Some(
        uuids
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
    )
}

fn text_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool) == Some(true)
}

impl Entry {
    fn read(record: &Value) -> Option<Self> {
        let on_chain = matches!(
            text_at(record, "type"),
            Some("user" | "assistant" | "system" | "attachment")
        );
        if !on_chain || flag(record, "isSidechain") {
            return None;
        }
        let calls = record
            .pointer("/message/content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|block| text_at(block, "type").is_some_and(is_tool_call_block))
            .filter_map(|block| text_at(block, "id"))
            .map(str::to_string)
            .collect();
        Some(Self {
            uuid: text_at(record, "uuid")?.to_string(),
            parent: text_at(record, "parentUuid")
                .or_else(|| text_at(record, "logicalParentUuid"))
                .map(str::to_string),
            kind: EntryKind::of(record),
            steer: record
                .get("attachment")
                .and_then(|attachment| text_at(attachment, "source_uuid"))
                .map(str::to_string),
            calls,
            kept: kept_by_compaction(record),
        })
    }

    fn is(&self, item: &ItemRef) -> bool {
        match item {
            ItemRef::Message(uuid) => {
                self.uuid == *uuid || self.steer.as_deref() == Some(uuid.as_str())
            }
            ItemRef::Tool(id) => self.calls.iter().any(|call| call == id),
        }
    }

    fn opens_turn(&self) -> bool {
        self.kind != EntryKind::Other
    }
}

impl EntryKind {
    fn of(record: &Value) -> Self {
        if text_at(record, "type") != Some("user") || flag(record, "isCompactSummary") {
            return Self::Other;
        }
        let origin = record
            .get("origin")
            .and_then(|origin| text_at(origin, "kind"));
        if origin.is_some_and(|kind| kind != "human") {
            return Self::Injected;
        }
        let said = match record.pointer("/message/content") {
            Some(Value::String(text)) => !text.trim().is_empty(),
            Some(Value::Array(blocks)) => blocks
                .iter()
                .any(|block| text_at(block, "type") != Some("tool_result")),
            _ => false,
        };
        if said && !is_meta_message(record) && !is_interrupt_marker(record) {
            Self::Prompt
        } else {
            Self::Other
        }
    }
}

/// A session's transcript and the branch the session is on.
#[derive(Debug, Default)]
struct Transcript {
    entries: Vec<Entry>,
    by_uuid: HashMap<String, usize>,
    /// The conversation, oldest first (indexes into `entries`).
    branch: Vec<usize>,
}

impl Transcript {
    fn read(path: &Path) -> io::Result<Self> {
        Ok(Self::parse(&String::from_utf8_lossy(&std::fs::read(path)?)))
    }

    fn parse(text: &str) -> Self {
        let mut transcript = Self::default();
        // The last `last-prompt` line with no entry after it: its leaf, and
        // whether it was written to move the session there.
        let mut named: Option<(String, bool)> = None;
        for line in text.lines() {
            // The rest is bookkeeping, some of it large.
            if !line.contains("\"uuid\"") && !line.contains("\"last-prompt\"") {
                continue;
            }
            let Ok(record) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if text_at(&record, "type") == Some("last-prompt") {
                if let Some(leaf) = text_at(&record, "leafUuid") {
                    named = Some((leaf.to_string(), flag(&record, "explicit")));
                }
            } else if let Some(entry) = Entry::read(&record) {
                named = None;
                transcript
                    .by_uuid
                    .insert(entry.uuid.clone(), transcript.entries.len());
                transcript.entries.push(entry);
            }
        }
        if let Some(last) = transcript.entries.len().checked_sub(1) {
            transcript.branch = transcript.chain_to(last);
        }
        if let Some((leaf, explicit)) = named {
            if let Some(&leaf) = transcript.by_uuid.get(&leaf) {
                // The line written with every turn may name an entry a few
                // before the last one; only another branch is a move.
                if explicit || !transcript.branch.contains(&leaf) {
                    transcript.branch = transcript.chain_to(leaf);
                }
            }
        }
        transcript
    }

    /// The conversation as it ends at `leaf`; `None` when that isn't here.
    fn cut_at(mut self, leaf: &str) -> Option<Self> {
        let leaf = *self.by_uuid.get(leaf)?;
        self.branch = self.chain_to(leaf);
        Some(self)
    }

    fn parent(&self, entry: usize) -> Option<usize> {
        let parent = self.entries[entry].parent.as_deref()?;
        self.by_uuid.get(parent).copied()
    }

    /// The entries from the start of the conversation to `leaf`.
    fn chain_to(&self, leaf: usize) -> Vec<usize> {
        let mut chain = Vec::new();
        let mut seen = HashSet::new();
        let mut next = Some(leaf);
        while let Some(entry) = next.filter(|entry| seen.insert(*entry)) {
            chain.push(entry);
            next = self.parent(entry);
        }
        chain.reverse();
        chain
    }

    fn uuid_at(&self, position: usize) -> String {
        self.entries[self.branch[position]].uuid.clone()
    }

    fn leaf(&self) -> Option<String> {
        let last = self.branch.len().checked_sub(1)?;
        Some(self.uuid_at(last))
    }

    /// Where in the conversation `item` is. An entry beside the branch (one
    /// of several parallel tool calls) is where it hangs off it; one on a
    /// branch a rewind left behind is nowhere.
    fn position(&self, item: &ItemRef) -> Option<usize> {
        let mut entry = self.entries.iter().rposition(|entry| entry.is(item))?;
        for _ in 0..self.entries.len() {
            if let Some(position) = self.branch.iter().position(|&on| on == entry) {
                return Some(position);
            }
            if self.entries[entry].opens_turn() {
                return None;
            }
            entry = self.parent(entry)?;
        }
        None
    }

    /// The last entry of the turn `item` belongs to; `None` when it is the
    /// conversation's last turn. `is_steer`: a user entry sent into a
    /// running turn, which starts none.
    fn end_of_turn(
        &self,
        item: &ItemRef,
        is_steer: impl Fn(&str) -> bool,
    ) -> Result<Option<String>, DriverError> {
        let at = self.position(item).ok_or_else(gone)?;
        let next = (at + 1..self.branch.len()).find(|&position| {
            let entry = &self.entries[self.branch[position]];
            entry.opens_turn() && !is_steer(&entry.uuid)
        });
        Ok(next.map(|next| self.uuid_at(next - 1)))
    }

    /// Whether a compaction after `position` took the entry there out of the
    /// conversation.
    fn compacted_away(&self, position: usize) -> bool {
        let uuid = &self.entries[self.branch[position]].uuid;
        self.branch[position + 1..].iter().any(|&later| {
            let kept = self.entries[later].kept.as_ref();
            kept.is_some_and(|kept| !kept.contains(uuid))
        })
    }

    /// The entry before the prompt `uuid`; `None` when it is the first.
    /// [`DriverError::NotRecorded`] when no branch has it.
    fn before_prompt(&self, uuid: &str) -> Result<Option<String>, DriverError> {
        let at = self.branch.iter().position(|&on| {
            let entry = &self.entries[on];
            entry.uuid == uuid && entry.kind == EntryKind::Prompt
        });
        match at {
            Some(at) if self.compacted_away(at) => Err(compacted_away()),
            Some(at) => Ok(at.checked_sub(1).map(|before| self.uuid_at(before))),
            None if self
                .entries
                .iter()
                .any(|entry| entry.steer.as_deref() == Some(uuid)) =>
            {
                Err(refused(
                    "This message was sent into a running turn. Rewind to the message that \
                     started the turn instead.",
                ))
            }
            None if self.by_uuid.contains_key(uuid) => Err(gone()),
            None => Err(DriverError::NotRecorded),
        }
    }
}

/// A session's conversation as it is saved.
struct Saved {
    path: PathBuf,
    transcript: Transcript,
    /// Whose transcript `path` is, when the session is a fork that has none
    /// of its own yet ([`ForkPoint`]).
    parent_id: Option<String>,
}

fn nothing_saved() -> DriverError {
    refused("Claude Code has written no transcript of this session yet.")
}

/// The live session's conversation; `None` when nothing of it is saved (no
/// prompt was sent yet).
async fn read_saved(
    driver: &ClaudeDriver,
    session: &ClaudeSession,
) -> Result<Option<Saved>, DriverError> {
    let session_id = session.turn.session_id();
    let projects = driver
        .launch
        .home
        .get(CONFIG_DIR_VAR)
        .map(|dir| dir.join("projects"));
    let read = blocking(move || {
        let Some(projects) = projects else {
            return Ok(None);
        };
        let read = |path: &Path| {
            Transcript::read(path).map_err(|error| {
                io::Error::new(error.kind(), format!("{}: {error}", path.display()))
            })
        };
        if let Some(path) = find_session_file_in(&projects, &session_id) {
            let transcript = read(&path)?;
            return Ok(Some(Saved {
                path,
                transcript,
                parent_id: None,
            }));
        }
        let Some(point) = ForkPoint::find_in(&projects, &session_id) else {
            return Ok(None);
        };
        let parent_id = point.parent_session_id;
        let gone = || {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("the session {parent_id} no longer has the message it was forked at"),
            )
        };
        let path = find_session_file_in(&projects, &parent_id).ok_or_else(gone)?;
        let transcript = read(&path)?
            .cut_at(&point.resume_session_at)
            .ok_or_else(gone)?;
        Ok(Some(Saved {
            path,
            transcript,
            parent_id: Some(parent_id),
        }))
    })
    .await;
    read.map_err(|error| refused(format!("Could not read Claude Code's transcript: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: &str, uuid: &str, parent: Option<&str>, content: Value) -> Value {
        json!({"type": kind, "uuid": uuid, "parentUuid": parent, "isSidechain": false,
            "message": {"content": content}})
    }

    fn prompt(uuid: &str, parent: Option<&str>) -> Value {
        entry("user", uuid, parent, json!([{"type": "text", "text": "go"}]))
    }

    fn reply(uuid: &str, parent: &str) -> Value {
        entry("assistant", uuid, Some(parent), json!([{"type": "text", "text": "ok"}]))
    }

    fn call(uuid: &str, parent: &str, id: &str) -> Value {
        let block = json!({"type": "tool_use", "id": id, "name": "Bash", "input": {}});
        entry("assistant", uuid, Some(parent), json!([block]))
    }

    fn result(uuid: &str, parent: &str, id: &str) -> Value {
        let block = json!({"type": "tool_result", "tool_use_id": id, "content": "x"});
        entry("user", uuid, Some(parent), json!([block]))
    }

    fn leaf_line(leaf: &str, explicit: bool) -> Value {
        let mut line = json!({"type": "last-prompt", "leafUuid": leaf, "sessionId": "s"});
        if explicit {
            line["explicit"] = Value::from(true);
        }
        line
    }

    fn transcript(records: &[Value]) -> Transcript {
        let lines: Vec<String> = records.iter().map(Value::to_string).collect();
        Transcript::parse(&lines.join("\n"))
    }

    fn on_branch(transcript: &Transcript) -> Vec<String> {
        (0..transcript.branch.len())
            .map(|position| transcript.uuid_at(position))
            .collect()
    }

    fn message(uuid: &str) -> ItemRef {
        ItemRef::Message(uuid.to_string())
    }

    fn end_of(transcript: &Transcript, item: ItemRef) -> Option<String> {
        transcript.end_of_turn(&item, |_| false).unwrap()
    }

    #[test]
    fn an_item_id_names_its_record() {
        let parse = |id: &str| ItemRef::parse(&ItemId::new(id));
        assert_eq!(parse("s0:claude:sess:u:u1"), Some(message("u1")));
        assert_eq!(parse("s3:claude:sess:a:a1:0"), Some(message("a1")));
        let tool = Some(ItemRef::Tool("toolu_1".to_string()));
        assert_eq!(parse("s0:claude:sess:t:toolu_1"), tool);
        assert_eq!(parse("s0:claude:sess:t:toolu_1:subagent"), tool);
        assert_eq!(parse("s0:claude:sess:~s:msg_1:0"), None);
        assert_eq!(parse("s0:codex:sess:u:u1"), None);
    }

    #[test]
    fn a_turn_ends_right_before_the_next_prompt() {
        let read = transcript(&[
            prompt("p1", None),
            json!({"type": "attachment", "uuid": "x1", "parentUuid": "p1",
                "attachment": {"type": "environment"}}),
            // Two parallel calls: the second's result is beside the branch.
            call("a1", "x1", "toolu_1"),
            call("a2", "a1", "toolu_2"),
            result("r2", "a2", "toolu_2"),
            result("r1", "a1", "toolu_1"),
            reply("a3", "r1"),
            // A steer the turn took in.
            json!({"type": "attachment", "uuid": "x2", "parentUuid": "a3",
                "attachment": {"type": "queued_command", "commandMode": "prompt",
                    "source_uuid": "steer", "prompt": "and this"}}),
            reply("a4", "x2"),
            leaf_line("a3", false),
            prompt("p2", Some("a4")),
            reply("b1", "p2"),
        ]);
        for item in [
            message("p1"),
            message("a3"),
            message("steer"),
            ItemRef::Tool("toolu_1".to_string()),
            ItemRef::Tool("toolu_2".to_string()),
        ] {
            assert_eq!(end_of(&read, item.clone()).as_deref(), Some("a4"), "{item:?}");
        }
        // The last turn: the tip.
        assert_eq!(end_of(&read, message("b1")), None);
        // A user entry Codeg sent as a steer starts no turn.
        assert_eq!(
            read.end_of_turn(&message("p1"), |uuid| uuid == "p2").unwrap(),
            None
        );
        assert!(read.end_of_turn(&message("elsewhere"), |_| false).is_err());

        assert_eq!(read.before_prompt("p2").unwrap().as_deref(), Some("a4"));
        assert_eq!(read.before_prompt("p1").unwrap(), None);
        // Neither a reply nor a steer is one to rewind to.
        assert!(read.before_prompt("a1").is_err());
        let error = read.before_prompt("steer").unwrap_err();
        assert!(error.to_string().contains("running turn"), "{error}");
    }

    #[test]
    fn a_turn_the_cli_started_is_a_turn() {
        let mut notified = prompt("n1", Some("a1"));
        notified["origin"] = json!({"kind": "task-notification"});
        let interrupted = entry(
            "user",
            "i1",
            Some("n1"),
            json!([{"type": "text", "text": "[Request interrupted by user]"}]),
        );
        let read = transcript(&[
            prompt("p1", None),
            reply("a1", "p1"),
            notified,
            interrupted,
            prompt("p2", Some("i1")),
        ]);
        assert_eq!(end_of(&read, message("p1")).as_deref(), Some("a1"));
        assert_eq!(end_of(&read, message("n1")).as_deref(), Some("i1"));
        assert!(read.before_prompt("n1").is_err());
        assert!(read.before_prompt("i1").is_err());
    }

    #[test]
    fn the_branch_follows_rewinds() {
        let mut records = vec![
            prompt("p1", None),
            reply("a1", "p1"),
            prompt("p2", Some("a1")),
            reply("a2", "p2"),
            // Written with the turn, one entry early: no move.
            leaf_line("p2", false),
        ];
        let whole = ["p1", "a1", "p2", "a2"];
        assert_eq!(on_branch(&transcript(&records)), whole);

        // A cut with nothing after it yet.
        records.push(leaf_line("a1", true));
        let read = transcript(&records);
        assert_eq!(on_branch(&read), ["p1", "a1"]);
        assert_eq!(read.leaf().as_deref(), Some("a1"));
        assert!(read.before_prompt("p2").is_err(), "it was rewound already");
        assert!(read.end_of_turn(&message("a2"), |_| false).is_err());
        // The one before it can still go.
        assert_eq!(read.before_prompt("p1").unwrap(), None);

        // The conversation goes on from the cut.
        records.push(prompt("p3", Some("a1")));
        records.push(reply("a3", "p3"));
        assert_eq!(
            on_branch(&transcript(&records)),
            ["p1", "a1", "p3", "a3"]
        );
    }

    /// #1577, a live capture: an edited message stopped before the CLI wrote
    /// it down leaves attachments and the interrupt marker, and no record.
    #[test]
    fn a_prompt_stopped_before_its_record_is_not_recorded() {
        let attachment = |uuid: &str, parent: &str| {
            json!({"type": "attachment", "uuid": uuid, "parentUuid": parent,
                "isSidechain": false, "attachment": {"type": "prompt_snapshot"}})
        };
        let interrupted = |uuid: &str, parent: &str| {
            let text = json!([{"type": "text", "text": "[Request interrupted by user]"}]);
            entry("user", uuid, Some(parent), text)
        };
        let mut records = vec![
            prompt("p1", None),
            reply("a1", "p1"),
            attachment("s1", "a1"),
            prompt("p2", Some("s1")),
            interrupted("i1", "p2"),
        ];
        // Stopped before a reply, but recorded: the message alone goes.
        let read = transcript(&records);
        assert_eq!(read.before_prompt("p2").unwrap().as_deref(), Some("s1"));

        records.push(leaf_line("a1", true));
        records.push(attachment("m1", "a1"));
        records.push(interrupted("i2", "m1"));
        let read = transcript(&records);
        assert_eq!(on_branch(&read), ["p1", "a1", "m1", "i2"]);
        assert!(matches!(read.before_prompt("edited"), Err(DriverError::NotRecorded)));
        // The one it replaced is there, on the branch left behind.
        assert!(matches!(read.before_prompt("p2"), Err(DriverError::Failed(_))));

        records.push(prompt("p3", Some("i2")));
        let read = transcript(&records);
        assert_eq!(read.before_prompt("p3").unwrap().as_deref(), Some("i2"));
    }

    #[test]
    fn a_compaction_does_not_end_the_conversation() {
        let boundary = json!({"type": "system", "subtype": "compact_boundary", "uuid": "c1",
            "parentUuid": null, "logicalParentUuid": "a1"});
        let mut summary = prompt("c2", Some("c1"));
        summary["isCompactSummary"] = Value::from(true);
        let read = transcript(&[
            prompt("p1", None),
            reply("a1", "p1"),
            boundary,
            summary,
            prompt("p2", Some("c2")),
        ]);
        assert_eq!(on_branch(&read), ["p1", "a1", "c1", "c2", "p2"]);
        assert_eq!(read.before_prompt("p2").unwrap().as_deref(), Some("c2"));
    }

    /// The CLI rewinds to nothing a compaction took out (2.1.358).
    #[test]
    fn a_prompt_from_before_a_compaction_is_refused_unless_it_was_kept() {
        let compacted = |metadata: Value| {
            let mut summary = prompt("c2", Some("c1"));
            summary["isCompactSummary"] = Value::from(true);
            transcript(&[
                prompt("p1", None),
                reply("a1", "p1"),
                prompt("p2", Some("a1")),
                reply("a2", "p2"),
                json!({"type": "system", "subtype": "compact_boundary", "uuid": "c1",
                    "parentUuid": null, "logicalParentUuid": "a2",
                    "compactMetadata": metadata}),
                summary,
                prompt("p3", Some("c2")),
            ])
        };
        let refusal = |read: &Transcript, uuid: &str| match read.before_prompt(uuid) {
            Err(DriverError::Failed(failure)) => failure.message.clone(),
            other => panic!("{uuid}: {other:?}"),
        };

        // Everything went into the summary.
        let read = compacted(json!({"trigger": "manual"}));
        assert_eq!(refusal(&read, "p1"), COMPACTED_AWAY);
        assert_eq!(refusal(&read, "p2"), COMPACTED_AWAY);
        assert_eq!(read.before_prompt("p3").unwrap().as_deref(), Some("c2"));
        // A fork can still be made there.
        assert_eq!(end_of(&read, message("p1")).as_deref(), Some("a1"));

        // The last turn stayed as it was.
        let read = compacted(json!({
            "preservedSegment": {"headUuid": "p2", "anchorUuid": "c2", "tailUuid": "a2"},
            "preservedMessages": {"anchorUuid": "c2", "uuids": ["p2", "a2"],
                "allUuids": ["p2", "a2"]},
        }));
        assert_eq!(refusal(&read, "p1"), COMPACTED_AWAY);
        assert_eq!(read.before_prompt("p2").unwrap().as_deref(), Some("a1"));

        // Something stayed, but not which: the CLI answers.
        let read = compacted(json!({"preservedSegment": {"headUuid": "p2", "tailUuid": "a2"}}));
        assert_eq!(read.before_prompt("p1").unwrap(), None);
    }

    #[test]
    fn the_answers_of_the_cli_are_read_for_what_they_refuse() {
        // The recorded shape (`transplant-c1`).
        let restorable = json!({"canRewind": true, "filesChanged": ["/w/data.txt"],
            "insertions": 1, "deletions": 1});
        assert_eq!(files_problem(&restorable), None);
        let done = json!({"canRewind": true, "skippedLinks": 0});
        assert_eq!(files_problem(&done), None);
        assert_eq!(
            files_problem(&json!({"canRewind": false, "error": "No file checkpoint found"}))
                .as_deref(),
            Some("No file checkpoint found")
        );
        assert!(files_problem(&json!({})).is_some());
        assert!(files_problem(&json!({"canRewind": true, "skippedForFailedBackup": 2})).is_some());

        assert_eq!(rewind_refusal(&json!({"rewound": true})), None);
        let running = json!({"rewound": false, "reason": "turn_running"});
        assert!(rewind_refusal(&running).unwrap().contains("turn is running"));
        // The last recorded answer (2.1.358, `compaction`).
        let recorded =
            include_str!("../../../tests/recordings/claude/2.1.358/compaction/wire.ndjson");
        let answer: Value = serde_json::from_str(recorded.lines().last().unwrap()).unwrap();
        let compacted = &answer["line"]["response"]["response"];
        assert_eq!(rewind_refusal(compacted).as_deref(), Some(COMPACTED_AWAY));
        let other = json!({"rewound": false, "reason": "persist_failed"});
        assert!(rewind_refusal(&other).unwrap().contains("persist_failed"));
        assert!(rewind_refusal(&json!({})).is_some());
    }

    #[tokio::test]
    async fn naming_a_leaf_only_adds_a_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        // The last process didn't finish its line.
        let before = format!("{}\n{}", prompt("p1", None), reply("a1", "p1"));
        std::fs::write(&path, &before).unwrap();
        name_leaf(&path, "s", "p1").await.unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        let added = after.strip_prefix(&before).unwrap();
        assert!(added.starts_with('\n') && added.ends_with('\n'), "{added:?}");
        assert_eq!(on_branch(&Transcript::read(&path).unwrap()), ["p1"]);
        // A missing transcript is not created.
        assert!(name_leaf(&dir.path().join("t.jsonl"), "t", "p1").await.is_err());
        assert!(!dir.path().join("t.jsonl").exists());
    }

    #[tokio::test]
    async fn a_dropped_prompt_is_marked_where_history_looks() {
        let dir = tempfile::tempdir().unwrap();
        let mut cut = Cut {
            transcript: dir.path().join("s.jsonl"),
            parent_id: None,
            prompt: "p2".to_string(),
            end: Some("a1".to_string()),
            leaf: Some("a2".to_string()),
        };
        mark_dropped(&cut, "s").await;
        let marker = dir.path().join("s").join("rewind.json");
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&marker).unwrap()).unwrap();
        assert_eq!(
            written,
            json!({"resumeSessionAt": "a1", "droppedPromptUuid": "p2"})
        );
        // Nothing left over, and none for a conversation cut to nothing.
        assert_eq!(std::fs::read_dir(marker.parent().unwrap()).unwrap().count(), 1);
        std::fs::remove_file(&marker).unwrap();
        cut.end = None;
        mark_dropped(&cut, "s").await;
        assert!(!marker.exists());
    }
}
