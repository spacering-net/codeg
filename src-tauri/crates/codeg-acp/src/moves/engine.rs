//! Executing a move (§5B steps 1–6), the send-time commit of a pending fresh
//! session (§16.8), the first-turn check, startup recovery and the rebind
//! of a deleted instance's conversations.

use std::path::PathBuf;
use std::time::Duration;

use codeg_protocol::agent::{
    AgentInstanceId, DestinationFile, DestinationState, DispatchOutcome, Failure, HandoffReason,
    MoveActor, MoveError, MoveFacts, MoveMethod, MoveOutcome, MovePlan, MoveReason, RefuseReason,
};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};
use serde::{Deserialize, Serialize};

use super::collect::{self, Collected};
use super::eligibility::{move_eligibility, ConvState, RowFacts};
use super::files::{self, MaterializeError, PlannedCopy, PlannedFile};
use super::handoff::{build_handoff, estimate_tokens, HANDOFF_BUDGET_TOKENS};
use super::plan::{history_is_codeg_transcript, plan_move, transplant_supported};
use super::record::{self, MoveRow, NewMove};
use super::runtime::{InstanceView, LiveState, MoveRuntime, Released, ResumePlan};
use super::store::{row_lock_key, NativeStore, CODEX_HOME};
use super::{conversation_lock, is_manual, move_runtime, store_lock, MoveOpts};
use crate::agents::resolver::{
    codex_provider_id, CODEX_BUILT_IN_PROVIDER, CODEX_CONFIG_PROVIDER_ID, CODEX_OPENAI_PROVIDER_ID,
};
use crate::db::entities::conversation::{self, ConversationKind};
use crate::db::entities::conversation_instance_move::{self, MoveStatus};
use crate::db::error::DbError;
use crate::db::service::agent_setting_service;
use crate::db::service::personal_agent_service::stored_instance;
use crate::driver::shell::NativeFileCheck;
use crate::driver::TurnRef;
use crate::models::agent::AgentType;

/// How often, and how far apart, B's store is read for a fresh session's
/// first message before giving up (Pi writes it at `message_end`).
const CONFIRM_ATTEMPTS: u32 = 20;
const CONFIRM_INTERVAL: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 500 });

fn failed(message: impl Into<String>) -> MoveError {
    MoveError::Failed {
        message: message.into(),
    }
}

fn db_failed(error: DbError) -> MoveError {
    failed(error.to_string())
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, MoveError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| failed(format!("a move's file work stopped: {error}")))
}

// ---------------------------------------------------------------------------
// The conversation and its facts
// ---------------------------------------------------------------------------

/// The conversation as a move sees it.
struct Subject {
    conversation_id: i32,
    source: AgentInstanceId,
    external_id: Option<String>,
    row: RowFacts,
}

async fn load_subject(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Subject, MoveError> {
    let row = record::conversation_row(conn, conversation_id)
        .await
        .map_err(db_failed)?;
    let source = stored_instance(&row.agent_type, row.agent_instance.as_deref())
        .ok_or_else(|| failed(format!("conversation {conversation_id} has no known agent")))?;
    Ok(Subject {
        conversation_id,
        source,
        external_id: row.external_id.filter(|id| !id.is_empty()),
        row: RowFacts {
            delegated_child: row.kind == ConversationKind::Delegate,
            pinned: row.instance_pinned,
            archived: row.deleted_at.is_some(),
        },
    })
}

/// What [`gather`] read, beyond the facts themselves.
struct Gathered {
    facts: MoveFacts,
    live: LiveState,
    collected: Collected,
    /// Both native stores, from the instances' launches; `None` when the
    /// launch can't locate one (the row then records none).
    source_store: Option<NativeStore>,
    target_store: Option<NativeStore>,
    /// Another conversation on the target already holds the session.
    held_on_target: bool,
}

impl Gathered {
    /// [`plan_move`], except that a session is never carried to an account
    /// where another conversation holds it: that copy is the other
    /// conversation's, so this one starts a session of its own, when its
    /// agent can take the handoff ([`plan_move`]).
    fn plan(&self, source: &AgentInstanceId, target: &AgentInstanceId) -> MovePlan {
        match plan_move(source, target, &self.facts) {
            MovePlan::ResumeInGroup
                if self.held_on_target && !transplant_supported(source.kind()) =>
            {
                MovePlan::Refuse {
                    reason: RefuseReason::Other,
                }
            }
            MovePlan::ResumeInGroup | MovePlan::Transplant if self.held_on_target => {
                MovePlan::FreshWithHandoff {
                    why: HandoffReason::DestinationDiffers,
                }
            }
            plan => plan,
        }
    }
}

/// Whether the target runs the session's model provider (§5B): the
/// session's own when its files say (Codex `model_provider`, Pi's provider),
/// else the source instance's. Codex's ids are compared by what they stand for
/// ([`codex_provider`]; `default_bound`: the provider row the default account
/// is bound to). Reads files.
fn provider_matches(
    kind: AgentType,
    session: Option<&str>,
    source: &InstanceView,
    target: &InstanceView,
    default_bound: Option<i32>,
) -> bool {
    let session = session.or(source.provider.as_deref());
    match kind {
        AgentType::Codex => {
            codex_provider(session, default_bound, source)
                == codex_provider(target.provider.as_deref(), default_bound, target)
        }
        // A Pi instance without a fixed provider runs whatever the session
        // names.
        AgentType::Pi => match (session, target.provider.as_deref()) {
            (Some(session), Some(target)) => session == target,
            _ => true,
        },
        _ => source.provider == target.provider,
    }
}

/// What a Codex provider id stands for on `on`. One endpoint has an id in a
/// shadow group and another outside it (`resolver::route_codex_launch`):
/// OpenAI is `codeg-openai` and the built-in `openai`, the default account's
/// bound provider its row's id and the `codeg` of that account's
/// `config.toml`. A file's `openai_base_url` makes the built-in another
/// endpoint, which `codeg-openai` is not: a thread of it never goes on with a
/// login that is OpenAI's.
fn codex_provider(id: Option<&str>, default_bound: Option<i32>, on: &InstanceView) -> String {
    match (id.unwrap_or(CODEX_BUILT_IN_PROVIDER), default_bound) {
        (CODEX_BUILT_IN_PROVIDER, _) => match openai_base_url(on) {
            Some(url) => format!("{CODEX_BUILT_IN_PROVIDER} at {url}"),
            None => CODEX_OPENAI_PROVIDER_ID.to_owned(),
        },
        (CODEX_CONFIG_PROVIDER_ID, Some(row)) => codex_provider_id(row),
        (id, _) => id.to_owned(),
    }
}

/// The `openai_base_url` of the `config.toml` a Codex account reads.
fn openai_base_url(on: &InstanceView) -> Option<String> {
    let config = on.launch.home.get(CODEX_HOME)?.join("config.toml");
    let config: toml::Table = std::fs::read_to_string(config).ok()?.parse().ok()?;
    let url = config.get("openai_base_url")?.as_str()?.trim();
    (!url.is_empty()).then(|| url.to_owned())
}

/// Every destination a transplant would publish, and what is there now; a
/// conflict elsewhere in the target counts as a differing one.
fn destination_files(collected: &Collected) -> Result<Vec<DestinationFile>, MoveError> {
    let mut found = Vec::new();
    for PlannedCopy { source, dest } in &collected.copies {
        let state = files::destination_state(source, dest)
            .map_err(|error| failed(format!("reading {}: {error}", dest.display())))?;
        found.push(DestinationFile {
            path: dest.clone(),
            state,
        });
    }
    found.extend(collected.conflicts.iter().map(|path| DestinationFile {
        path: path.clone(),
        state: DestinationState::Different,
    }));
    Ok(found)
}

/// Reads only: both instances, the live state, the session's files and what
/// is at each destination.
async fn gather(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    subject: &Subject,
    target: &AgentInstanceId,
) -> Result<Gathered, MoveError> {
    let kind = subject.source.kind();
    let source_view = runtime.instance_view(&subject.source).await?;
    let target_view = runtime.instance_view(target).await?;
    let live = runtime.conversation_state(subject.conversation_id).await;
    let comparable =
        kind == target.kind() && !history_is_codeg_transcript(kind) && subject.source != *target;

    let held_on_target = match subject.external_id.as_deref().filter(|_| comparable) {
        Some(session) => record::session_held_on(conn, session, target)
            .await
            .map_err(db_failed)?,
        None => false,
    };

    let source_store = source_view.store().ok();
    let target_store = target_view.store().ok();

    let (same_group, collected, destinations) = {
        let views = (source_view.clone(), target_view.clone());
        let stores = (source_store.clone(), target_store.clone());
        let session = subject.external_id.clone();
        blocking(move || -> Result<_, MoveError> {
            // One history group (`agents::history_group`): the same store
            // identity, as the launches lay the stores out. A conversation
            // with no session yet has no history to be apart from.
            let same_group =
                comparable && (session.is_none() || views.0.group_key() == views.1.group_key());
            let Some(session) = session.filter(|_| comparable && transplant_supported(kind))
            else {
                return Ok((same_group, Collected::default(), Vec::new()));
            };
            let (Some(source_store), Some(target_store)) = stores else {
                if same_group {
                    return Ok((true, Collected::default(), Vec::new()));
                }
                return Err(failed(format!(
                    "{} or {} has no session store Codeg can locate",
                    views.0.launch.instance, views.1.launch.instance
                )));
            };
            match collect::collect(kind, &source_store, &target_store, &session) {
                // In one group nothing is copied: the files only say what
                // the session runs under and which file is current.
                Ok(collected) if same_group => Ok((true, collected, Vec::new())),
                Ok(collected) => {
                    let destinations = destination_files(&collected)?;
                    Ok((false, collected, destinations))
                }
                Err(_) if same_group => Ok((true, Collected::default(), Vec::new())),
                Err(error) => Err(error),
            }
        })
        .await??
    };

    let default_bound = match kind {
        AgentType::Codex => agent_setting_service::get_by_agent_type(conn, kind)
            .await
            .map_err(db_failed)?
            .and_then(|row| row.model_provider_id),
        _ => None,
    };
    let same_provider = blocking({
        let (session, target) = (collected.provider.clone(), target_view.clone());
        move || provider_matches(kind, session.as_deref(), &source_view, &target, default_bound)
    })
    .await?;
    let facts = MoveFacts {
        same_history_group: same_group,
        provider_matches: same_provider,
        session_written_by: collected.written_by.clone(),
        target_version: target_view.cli_version.clone(),
        destination_files: destinations,
        target_ready: target_view.ready,
        native_file_changed: live.native_file == Some(NativeFileCheck::Changed),
    };
    Ok(Gathered {
        facts,
        live,
        collected,
        source_store,
        target_store,
        held_on_target,
    })
}

/// The facts of a move and its plan, for the menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveFactsAndPlan {
    pub facts: MoveFacts,
    pub plan: MovePlan,
}

/// How moving `conversation_id` to `target` would go on, eligibility aside,
/// from the facts of now (reads only, §5B): stat, file headers, the provider,
/// the CLI versions, what is at each destination, and ConnectionShell's
/// external-writer check of the native file (`LiveState::native_file`, §16.8).
pub async fn move_plan(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    target: &AgentInstanceId,
) -> Result<MovePlan, MoveError> {
    let subject = load_subject(conn, conversation_id).await?;
    let gathered = gather(conn, runtime, &subject, target).await?;
    Ok(gathered.plan(&subject.source, target))
}

/// The facts and the plan the menu shows for a manual move: an ineligible
/// conversation answers `Refuse { Ineligible }` (background work included,
/// so the menu can ask "Stop background work and move?").
pub async fn move_facts_and_plan(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    target: &AgentInstanceId,
) -> Result<MoveFactsAndPlan, MoveError> {
    let subject = load_subject(conn, conversation_id).await?;
    let gathered = gather(conn, runtime, &subject, target).await?;
    let state = ConvState {
        row: subject.row.clone(),
        live: gathered.live.clone(),
    };
    let plan = match move_eligibility(&state, &MoveOpts::manual(false)) {
        Err(reason) => MovePlan::Refuse {
            reason: RefuseReason::Ineligible { reason },
        },
        Ok(()) => gathered.plan(&subject.source, target),
    };
    Ok(MoveFactsAndPlan {
        facts: gathered.facts,
        plan,
    })
}

// ---------------------------------------------------------------------------
// One move's execution
// ---------------------------------------------------------------------------

/// A move in progress: its row and its target.
struct Run<'a> {
    conn: &'a DatabaseConnection,
    runtime: &'a dyn MoveRuntime,
    conversation_id: i32,
    target: AgentInstanceId,
    row_id: i32,
    seq: i32,
    /// The target store's lock key.
    store: String,
}

/// How materializing stopped.
enum Materialize {
    /// A destination holds something else: nothing of this move is left on
    /// the disk, and the move starts fresh instead.
    Differs,
    /// It failed; the row is rolled back.
    Failed(MoveError),
}

impl<'a> Run<'a> {
    fn of_row(
        conn: &'a DatabaseConnection,
        runtime: &'a dyn MoveRuntime,
        row: &MoveRow,
    ) -> Result<Self, MoveError> {
        let target: AgentInstanceId = row
            .to_instance
            .parse()
            .map_err(|_| failed(format!("move {} names no instance", row.id)))?;
        Ok(Self {
            conn,
            runtime,
            conversation_id: row.conversation_id,
            target,
            row_id: row.id,
            seq: row.seq,
            store: row_lock_key(&row.to_instance, row.to_store.as_deref()),
        })
    }

    /// Undo `planned` (the store lock held): see [`files::rollback`].
    async fn undo_files(&self, planned: &[PlannedFile]) {
        undo_files(self.conn, self.row_id, planned).await;
    }

    /// Roll the move back: its files, then its row. The conversation stays
    /// on A.
    async fn abandon(&self, planned: &[PlannedFile], code: &str) {
        let lock = store_lock(&self.store);
        let _guard = lock.lock().await;
        self.undo_files(planned).await;
        if let Err(error) = record::mark_rolled_back(self.conn, self.row_id, Some(code)).await {
            tracing::warn!(target: "codeg_lib::moves::engine",
                move_id = self.row_id,
                %error,
                "move: the rolled-back row couldn't be written"
            );
        }
        tracing::info!(target: "codeg_lib::moves::engine",
            conversation_id = self.conversation_id,
            move_id = self.row_id,
            code,
            "move rolled back"
        );
    }

    /// Step 5.
    async fn commit(&self, external_id: Option<&str>, method: MoveMethod) -> Result<(), MoveError> {
        let lock = store_lock(&self.store);
        let _guard = lock.lock().await;
        record::commit(self.conn, self.row_id, &self.target, external_id, method)
            .await
            .map_err(db_failed)?;
        tracing::info!(target: "codeg_lib::moves::engine",
            conversation_id = self.conversation_id,
            move_id = self.row_id,
            to = %self.target,
            method = ?method,
            "move committed"
        );
        Ok(())
    }

    /// Step 3: copy `copies` into B (every destination under `roots`, B's
    /// write roots), the store lock held; the row keeps what is planned and
    /// published before each step that changes the disk.
    async fn materialize(
        &self,
        copies: Vec<PlannedCopy>,
        roots: Vec<PathBuf>,
    ) -> Result<Vec<PlannedFile>, Materialize> {
        let lock = store_lock(&self.store);
        let _guard = lock.lock().await;
        let move_id = self.row_id;
        let roots = std::sync::Arc::new(roots);
        let planned = match blocking({
            let roots = roots.clone();
            move || files::plan_files(&copies, move_id, &roots)
        })
        .await
        {
            Ok(Ok(planned)) => planned,
            Ok(Err(MaterializeError::Differs(_))) => return Err(Materialize::Differs),
            Ok(Err(error)) => return Err(self.give_up(error.message()).await),
            Err(error) => return Err(self.give_up(error.to_string()).await),
        };
        if let Err(error) = record::set_planned_files(self.conn, move_id, &planned).await {
            return Err(self.give_up(error.to_string()).await);
        }

        let (mut planned, staged) = match blocking({
            let roots = roots.clone();
            move || {
                let mut planned = planned;
                let staged = files::stage(&mut planned, &roots);
                (planned, staged)
            }
        })
        .await
        {
            Ok(done) => done,
            // The files are in no one's hands: the row stays pending, and
            // the next move or startup rolls it back from what it records.
            Err(error) => return Err(Materialize::Failed(error)),
        };
        let recorded = record::set_planned_files(self.conn, move_id, &planned).await;
        if let Err(error) = staged {
            self.undo_files(&planned).await;
            return Err(self.give_up(error.message()).await);
        }
        if let Err(error) = recorded {
            // What would be published isn't on the row: publish nothing.
            for file in &mut planned {
                file.publish = None;
            }
            self.undo_files(&planned).await;
            return Err(self.give_up(error.to_string()).await);
        }

        let (planned, published) = match blocking(move || {
            let mut planned = planned;
            let published = files::publish(&mut planned, &roots);
            (planned, published)
        })
        .await
        {
            Ok(done) => done,
            // The files are in no one's hands: the row stays pending, and
            // the next move or startup rolls it back from what it records.
            Err(error) => return Err(Materialize::Failed(error)),
        };
        if let Err(error) = record::set_planned_files(self.conn, move_id, &planned).await {
            tracing::warn!(target: "codeg_lib::moves::engine",
                move_id,
                %error,
                "move: the published files couldn't be recorded again"
            );
        }
        match published {
            Ok(()) => Ok(planned),
            Err(MaterializeError::Differs(path)) => {
                tracing::info!(target: "codeg_lib::moves::engine",
                    move_id,
                    path = %path.display(),
                    "move: a destination appeared with other content; starting fresh"
                );
                self.undo_files(&planned).await;
                Err(Materialize::Differs)
            }
            Err(error) => {
                self.undo_files(&planned).await;
                Err(self.give_up(error.message()).await)
            }
        }
    }

    /// Materializing failed: the row is rolled back (its files already
    /// undone).
    async fn give_up(&self, message: String) -> Materialize {
        if let Err(error) =
            record::mark_rolled_back(self.conn, self.row_id, Some("copy_failed")).await
        {
            tracing::warn!(target: "codeg_lib::moves::engine",
                move_id = self.row_id,
                %error,
                "move: the rolled-back row couldn't be written"
            );
        }
        Materialize::Failed(failed(message))
    }

    /// Read B's store until it holds the fresh session's first message.
    async fn confirmed(&self, session_id: &str, first_message: &str) -> bool {
        for attempt in 0..CONFIRM_ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(CONFIRM_INTERVAL).await;
            }
            if self
                .runtime
                .confirm_in_store(&self.target, session_id, first_message)
                .await
            {
                return true;
            }
        }
        false
    }

    /// Send a fresh session's first message with the handoff, and commit
    /// once it is `Accepted` and B's store holds it. `None` when committed;
    /// otherwise the move is rolled back (B's session released) and the
    /// dispatch is returned.
    async fn send_and_commit(
        &self,
        session_id: &str,
        first_message: &str,
    ) -> Result<Option<DispatchOutcome>, MoveError> {
        let items = self.runtime.transcript_items(self.conversation_id).await;
        let handoff = build_handoff(
            &items,
            HANDOFF_BUDGET_TOKENS,
            estimate_tokens(first_message),
        );
        let dispatch = self
            .runtime
            .send_handoff(self.conversation_id, &handoff, first_message)
            .await;
        let code = if dispatch != DispatchOutcome::Accepted {
            Some("handoff_not_accepted")
        } else if !self.confirmed(session_id, first_message).await {
            Some("handoff_unconfirmed")
        } else {
            None
        };
        if let Some(code) = code {
            self.release_target().await;
            self.abandon(&[], code).await;
            return Ok(Some(dispatch));
        }
        if let Err(error) = self
            .commit(Some(session_id), MoveMethod::FreshWithHandoff)
            .await
        {
            self.release_target().await;
            self.abandon(&[], "commit_failed").await;
            return Err(error);
        }
        Ok(None)
    }

    /// Stop what was opened under B (the move didn't commit).
    async fn release_target(&self) {
        if let Err(error) = self.runtime.release(self.conversation_id).await {
            tracing::warn!(target: "codeg_lib::moves::engine",
                conversation_id = self.conversation_id,
                %error,
                "move: the target's session couldn't be released"
            );
        }
    }

    /// Step 4 of a `FreshWithHandoff`: a new session under B. With a first
    /// message it is sent and committed now; without one the row stays
    /// `pending` until the next send ([`commit_pending_handoff_on_send`]).
    async fn open_fresh(
        &self,
        first_message: Option<&str>,
        base: MoveOutcome,
    ) -> Result<MoveOutcome, MoveError> {
        let plan = ResumePlan::NewSession {
            segment: format!("s{}", self.seq),
        };
        let resumed = match self
            .runtime
            .resume_under(self.conversation_id, &self.target, plan)
            .await
        {
            Ok(resumed) => resumed,
            Err(error) => {
                self.abandon(&[], "resume_failed").await;
                return Err(error);
            }
        };
        if let Err(error) =
            record::set_to_external_id(self.conn, self.row_id, &resumed.session_id).await
        {
            self.release_target().await;
            self.abandon(&[], "record_failed").await;
            return Err(db_failed(error));
        }
        let outcome = MoveOutcome {
            method: MoveMethod::FreshWithHandoff,
            ..base
        };
        let Some(first_message) = first_message else {
            return Ok(MoveOutcome {
                pending: true,
                ..outcome
            });
        };
        match self.send_and_commit(&resumed.session_id, first_message).await? {
            None => Ok(MoveOutcome {
                pending: false,
                ..outcome
            }),
            Some(dispatch) => Err(failed(format!(
                "the new session didn't take the first message ({dispatch:?})"
            ))),
        }
    }
}

/// Undo `planned` for move `row_id` (the store lock held by the caller):
/// destinations another committed or pending row names, under any spelling
/// ([`files::Referenced`]), are kept; when those can't be read, every
/// published file is kept.
async fn undo_files(conn: &DatabaseConnection, row_id: i32, planned: &[PlannedFile]) {
    if planned.is_empty() {
        return;
    }
    let referenced = match record::referenced_paths(conn, row_id).await {
        Ok(referenced) => Some(referenced),
        Err(error) => {
            tracing::warn!(target: "codeg_lib::moves::engine",
                move_id = row_id,
                %error,
                "move: other moves' files couldn't be read; keeping every published file"
            );
            None
        }
    };
    let planned = planned.to_vec();
    if let Err(error) = blocking(move || {
        let referenced = match referenced {
            Some(paths) => files::Referenced::of(paths),
            None => files::Referenced::of(planned.iter().map(|file| file.path.clone())),
        };
        files::rollback(&planned, &referenced)
    })
    .await
    {
        tracing::warn!(target: "codeg_lib::moves::engine",
            move_id = row_id,
            %error,
            "move: rolling back files stopped"
        );
    }
}

fn outcome(
    method: MoveMethod,
    released: &Released,
    stopped_tasks: Vec<String>,
) -> MoveOutcome {
    MoveOutcome {
        method,
        pending: false,
        withdrawn_requests: released.withdrawn_requests,
        stopped_tasks,
    }
}

/// Undo a fresh session still waiting for its first send: B's session is
/// released, the row rolled back; nothing was copied.
async fn cancel_waiting(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    row: &MoveRow,
) -> Result<(), MoveError> {
    let run = Run::of_row(conn, runtime, row)?;
    run.release_target().await;
    run.abandon(&record::planned_of(row), "superseded").await;
    Ok(())
}

/// Move `conversation_id` to `target` (§5B): under the conversation's lock,
/// re-check eligibility and the facts, then execute the plan.
///
/// - A fresh session still waiting for its first send (a manual
///   `FreshWithHandoff`) is replaced: moving to the same target again
///   answers the same pending outcome; moving anywhere else cancels it first
///   (moving back to the conversation's instance ends there, costing
///   nothing).
/// - `opts.expected_turn` no longer the latest turn, or the native file
///   written by someone else since the connection saw it: `Stale`.
/// - Without a native session yet, the instance just changes.
pub async fn continue_under(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    target: &AgentInstanceId,
    opts: MoveOpts,
) -> Result<MoveOutcome, MoveError> {
    let lock = conversation_lock(conversation_id);
    let guard = lock.lock().await;
    let (result, restore) = move_locked(conn, runtime, conversation_id, target, &opts).await;
    drop(guard);
    // Parked prompts go on (to B, or back to A) once the lock is free: the
    // send path may take it.
    if restore {
        runtime.restore_queue(conversation_id).await;
    }
    result
}

/// [`continue_under`] with the lock held; also whether prompts were parked.
async fn move_locked(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    target: &AgentInstanceId,
    opts: &MoveOpts,
) -> (Result<MoveOutcome, MoveError>, bool) {
    let subject = match load_subject(conn, conversation_id).await {
        Ok(subject) => subject,
        Err(error) => return (Err(error), false),
    };
    let mut restore = false;
    match record::pending_for(conn, conversation_id).await {
        Ok(Some(waiting)) => {
            if waiting.to_instance == target.to_string()
                && record::method_of(&waiting) == Some(MoveMethod::FreshWithHandoff)
            {
                return (
                    Ok(MoveOutcome {
                        method: MoveMethod::FreshWithHandoff,
                        pending: true,
                        withdrawn_requests: 0,
                        stopped_tasks: Vec::new(),
                    }),
                    false,
                );
            }
            if let Err(error) = cancel_waiting(conn, runtime, &waiting).await {
                return (Err(error), false);
            }
            restore = true;
            if subject.source == *target {
                return (
                    Ok(MoveOutcome {
                        method: MoveMethod::ResumeInGroup,
                        pending: false,
                        withdrawn_requests: 0,
                        stopped_tasks: Vec::new(),
                    }),
                    restore,
                );
            }
        }
        Ok(None) => {}
        Err(error) => return (Err(db_failed(error)), false),
    }
    let (result, parked) = execute(conn, runtime, &subject, target, opts, false).await;
    (result, restore || parked)
}

/// Re-check, then steps 1–5. `fresh_here`: start a fresh session under the
/// conversation's own instance (the first-turn fallback), bypassing the
/// plan.
async fn execute(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    subject: &Subject,
    target: &AgentInstanceId,
    opts: &MoveOpts,
    fresh_here: bool,
) -> (Result<MoveOutcome, MoveError>, bool) {
    let gathered = match gather(conn, runtime, subject, target).await {
        Ok(gathered) => gathered,
        Err(error) => return (Err(error), false),
    };
    let state = ConvState {
        row: subject.row.clone(),
        live: gathered.live.clone(),
    };
    if let Err(reason) = move_eligibility(&state, opts) {
        return (Err(MoveError::Ineligible { reason }), false);
    }
    if let Some(expected) = &opts.expected_turn {
        if gathered.live.latest_turn.as_ref() != Some(expected) {
            return (Err(MoveError::Stale), false);
        }
    }
    if gathered.facts.native_file_changed {
        return (Err(MoveError::Stale), false);
    }
    let method = if fresh_here {
        MoveMethod::FreshWithHandoff
    } else {
        match gathered.plan(&subject.source, target) {
            MovePlan::Refuse { reason } => return (Err(MoveError::Refused { reason }), false),
            MovePlan::ResumeInGroup => MoveMethod::ResumeInGroup,
            MovePlan::Transplant => MoveMethod::Transplant,
            MovePlan::FreshWithHandoff { .. } => MoveMethod::FreshWithHandoff,
            _ => {
                return (
                    Err(MoveError::Refused {
                        reason: RefuseReason::Other,
                    }),
                    false,
                )
            }
        }
    };
    // No native session yet: nothing to carry, the next send opens one
    // under B.
    let method = if subject.external_id.is_none() {
        MoveMethod::ResumeInGroup
    } else {
        method
    };

    // Background work: an automatic move stops it; a manual one got here
    // only with the user's yes.
    let stopped = if gathered.live.background_tasks.is_empty()
        || (is_manual(opts.reason) && !opts.stop_background)
    {
        Vec::new()
    } else {
        runtime.stop_background(subject.conversation_id).await
    };

    // Step 1.
    let anchor = gathered.live.last_item.as_ref().map(|id| id.to_string());
    let row = match record::insert_pending(
        conn,
        NewMove {
            conversation_id: subject.conversation_id,
            from: &subject.source,
            to: target,
            from_external_id: subject.external_id.clone(),
            from_store: gathered.source_store.as_ref().map(|store| &store.segment),
            to_store: gathered.target_store.as_ref().map(|store| &store.segment),
            method,
            opts,
            anchor_item: anchor,
        },
    )
    .await
    {
        Ok(row) => row,
        Err(error) => return (Err(db_failed(error)), false),
    };
    let run = Run {
        conn,
        runtime,
        conversation_id: subject.conversation_id,
        target: target.clone(),
        row_id: row.id,
        seq: row.seq,
        store: row_lock_key(&row.to_instance, row.to_store.as_deref()),
    };
    tracing::info!(target: "codeg_lib::moves::engine",
        conversation_id = subject.conversation_id,
        move_id = row.id,
        from = %subject.source,
        to = %target,
        method = ?method,
        reason = ?opts.reason,
        "move started"
    );

    // Step 2.
    let released = match runtime.release(subject.conversation_id).await {
        Ok(released) => released,
        Err(error) => {
            run.abandon(&[], "release_failed").await;
            return (Err(error), true);
        }
    };
    let base = outcome(method, &released, stopped);

    let Some(session_id) = subject.external_id.clone() else {
        let result = run.commit(None, method).await.map(|()| base);
        if result.is_err() {
            run.abandon(&[], "commit_failed").await;
        }
        return (result, true);
    };

    let result = match method {
        MoveMethod::ResumeInGroup => {
            resume_existing(&run, session_id, gathered.collected.current.clone(), &[], base)
                .await
        }
        MoveMethod::Transplant => {
            let roots = gathered
                .target_store
                .as_ref()
                .map(NativeStore::write_roots)
                .unwrap_or_default();
            match run.materialize(gathered.collected.copies.clone(), roots).await {
                Ok(planned) => {
                    resume_existing(
                        &run,
                        session_id,
                        gathered.collected.current_dest.clone(),
                        &planned,
                        base,
                    )
                    .await
                }
                Err(Materialize::Differs) => {
                    if let Err(error) =
                        record::set_method(conn, run.row_id, MoveMethod::FreshWithHandoff).await
                    {
                        run.abandon(&[], "record_failed").await;
                        return (Err(db_failed(error)), true);
                    }
                    run.open_fresh(opts.first_message.as_deref(), base).await
                }
                Err(Materialize::Failed(error)) => Err(error),
            }
        }
        _ => run.open_fresh(opts.first_message.as_deref(), base).await,
    };
    (result, true)
}

/// Step 4 for `ResumeInGroup` / `Transplant`: resume the native session
/// under B (`store`: its file in B's store), then commit.
async fn resume_existing(
    run: &Run<'_>,
    session_id: String,
    store: Option<PathBuf>,
    planned: &[PlannedFile],
    base: MoveOutcome,
) -> Result<MoveOutcome, MoveError> {
    let method = base.method;
    let plan = ResumePlan::Existing { session_id, store };
    let resumed = match run
        .runtime
        .resume_under(run.conversation_id, &run.target, plan)
        .await
    {
        Ok(resumed) => resumed,
        Err(error) => {
            run.abandon(planned, "resume_failed").await;
            return Err(error);
        }
    };
    if let Err(error) = run.commit(Some(&resumed.session_id), method).await {
        run.release_target().await;
        run.abandon(planned, "commit_failed").await;
        return Err(error);
    }
    Ok(base)
}

// ---------------------------------------------------------------------------
// The send path, the first turn
// ---------------------------------------------------------------------------

/// What [`commit_pending_handoff_on_send`] did with a send.
#[derive(Debug, Clone, PartialEq)]
pub enum HandoffSend {
    /// No fresh session is waiting: send as usual.
    NoPendingMove,
    /// The handoff and the message went, and the move committed.
    Committed(MoveOutcome),
    /// The message didn't take (`dispatch`); the move is rolled back and
    /// the conversation is on A again.
    NotCommitted { dispatch: DispatchOutcome },
}

/// The send path (W1): a conversation with a fresh session waiting (a
/// manual `FreshWithHandoff`, §16.8) sends `first_message` with the handoff
/// through [`MoveRuntime::send_handoff`] and commits once it is `Accepted`
/// and B's store holds it. `send_handoff` must not come back here.
pub async fn commit_pending_handoff_on_send(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    first_message: &str,
) -> Result<HandoffSend, MoveError> {
    let lock = conversation_lock(conversation_id);
    let _guard = lock.lock().await;
    let Some(row) = record::pending_for(conn, conversation_id)
        .await
        .map_err(db_failed)?
    else {
        return Ok(HandoffSend::NoPendingMove);
    };
    let Some(session_id) = row.to_external_id.clone() else {
        return Ok(HandoffSend::NoPendingMove);
    };
    if record::method_of(&row) != Some(MoveMethod::FreshWithHandoff) {
        return Ok(HandoffSend::NoPendingMove);
    }
    let run = Run::of_row(conn, runtime, &row)?;
    Ok(match run.send_and_commit(&session_id, first_message).await? {
        None => HandoffSend::Committed(MoveOutcome {
            method: MoveMethod::FreshWithHandoff,
            pending: false,
            withdrawn_requests: 0,
            stopped_tasks: Vec::new(),
        }),
        Some(dispatch) => HandoffSend::NotCommitted { dispatch },
    })
}

/// Whether a fresh session of the conversation waits for its first send.
pub(crate) async fn waiting_handoff(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<bool, MoveError> {
    let row = record::pending_for(conn, conversation_id)
        .await
        .map_err(db_failed)?;
    Ok(row.is_some_and(|row| {
        row.to_external_id.is_some()
            && record::method_of(&row) == Some(MoveMethod::FreshWithHandoff)
    }))
}

/// Roll back the fresh session waiting for its first send, if one does: its
/// connection is gone, and the session with it. Nothing is released: the
/// conversation may be open again on another connection.
pub(crate) async fn drop_waiting_handoff(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
) -> Result<(), MoveError> {
    let lock = conversation_lock(conversation_id);
    let _guard = lock.lock().await;
    let waiting = record::pending_for(conn, conversation_id)
        .await
        .map_err(db_failed)?;
    if let Some(waiting) = waiting {
        Run::of_row(conn, runtime, &waiting)?
            .abandon(&record::planned_of(&waiting), "connection_ended")
            .await;
    }
    Ok(())
}

/// [`first_turn_failed`]'s answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FirstTurnVerdict {
    /// The failure keeps its own meaning.
    NotAHistoryFailure,
    /// An automatic move: a fresh session with the handoff now waits for
    /// the next send (the relay resends).
    FreshOnNextSend,
    /// A manual move: the card asks.
    AskUser { why: HandoffReason },
}

/// Step 6: the first turn after a native resume failed. A failure that says
/// the instance can't continue this history (`history_incompatible`: Codex
/// `invalid_encrypted_content`, a Pi signature error) after a committed
/// `ResumeInGroup` / `Transplant` starts fresh (an automatic move) or asks
/// (a manual one). Every other failure keeps its meaning.
pub async fn first_turn_failed(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    failure: &Failure,
) -> Result<FirstTurnVerdict, MoveError> {
    if !failure.history_incompatible {
        return Ok(FirstTurnVerdict::NotAHistoryFailure);
    }
    let last = conversation_instance_move::Entity::find()
        .filter(conversation_instance_move::Column::ConversationId.eq(conversation_id))
        .order_by_desc(conversation_instance_move::Column::Seq)
        .one(conn)
        .await
        .map_err(|error| db_failed(error.into()))?;
    let Some(last) = last.filter(|row| row.status == MoveStatus::Committed) else {
        return Ok(FirstTurnVerdict::NotAHistoryFailure);
    };
    if !matches!(
        record::method_of(&last),
        Some(MoveMethod::ResumeInGroup | MoveMethod::Transplant)
    ) {
        return Ok(FirstTurnVerdict::NotAHistoryFailure);
    }
    let reason: MoveReason = record::from_wire(&last.reason).unwrap_or(MoveReason::Manual);
    if is_manual(reason) {
        return Ok(FirstTurnVerdict::AskUser {
            why: HandoffReason::HistoryUnreadable,
        });
    }
    let opts = MoveOpts {
        reason,
        actor: MoveActor::Unattended,
        expected_turn: None,
        stop_background: true,
        first_message: None,
        failure: Some(failure.clone()),
    };
    fresh_under_current(conn, runtime, conversation_id, opts).await?;
    Ok(FirstTurnVerdict::FreshOnNextSend)
}

/// A fresh session with the handoff under the conversation's own instance
/// (the first-turn fallback, and the card's "start fresh"): a
/// `FreshWithHandoff` row from and to it.
pub async fn fresh_under_current(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    opts: MoveOpts,
) -> Result<MoveOutcome, MoveError> {
    let lock = conversation_lock(conversation_id);
    let guard = lock.lock().await;
    let (result, restore) = async {
        let subject = load_subject(conn, conversation_id).await?;
        let waiting = record::pending_for(conn, conversation_id)
            .await
            .map_err(db_failed)?;
        // Cancelling one releases its session, whatever becomes of this move.
        let released = waiting.is_some();
        if let Some(waiting) = waiting {
            cancel_waiting(conn, runtime, &waiting).await?;
        }
        let target = subject.source.clone();
        let (result, parked) = execute(conn, runtime, &subject, &target, &opts, true).await;
        Ok::<_, MoveError>((result, released || parked))
    }
    .await
    .unwrap_or_else(|error| (Err(error), false));
    drop(guard);
    if restore {
        runtime.restore_queue(conversation_id).await;
    }
    result
}

/// "Start a new session here": [`fresh_under_current`] because the user asked
/// for it after `turn`, which `instance` ended without being able to read the
/// history. `Stale` once the conversation is on another account or past that
/// turn.
pub async fn start_fresh(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    instance: &AgentInstanceId,
    turn: TurnRef,
) -> Result<MoveOutcome, MoveError> {
    if load_subject(conn, conversation_id).await?.source != *instance {
        return Err(MoveError::Stale);
    }
    let opts = MoveOpts {
        expected_turn: Some(turn),
        ..MoveOpts::manual(true)
    };
    fresh_under_current(conn, runtime, conversation_id, opts).await
}

// ---------------------------------------------------------------------------
// Startup recovery, instance removal
// ---------------------------------------------------------------------------

/// At startup, roll back every `pending` row (§5B "Rollback"): a move that
/// didn't commit before Codeg stopped, a fresh session still waiting for its
/// first send. Their own temp files go; published files only by the
/// rollback rule. The conversations stay where their rows say. Returns how
/// many rows were rolled back.
#[codeg_macros::boxed_async]
pub async fn recover_pending_moves(conn: &DatabaseConnection) -> usize {
    let rows = match record::pending_rows(conn).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(target: "codeg_lib::moves::engine",
                %error,
                "move recovery: pending moves couldn't be read"
            );
            return 0;
        }
    };
    let mut recovered = 0;
    for row in rows {
        let lock = store_lock(&row_lock_key(&row.to_instance, row.to_store.as_deref()));
        let _guard = lock.lock().await;
        undo_files(conn, row.id, &record::planned_of(&row)).await;
        match record::mark_rolled_back(conn, row.id, Some("interrupted")).await {
            Ok(()) => recovered += 1,
            Err(error) => tracing::warn!(target: "codeg_lib::moves::engine",
                move_id = row.id,
                %error,
                "move recovery: the row couldn't be rolled back"
            ),
        }
    }
    if recovered > 0 {
        tracing::info!(target: "codeg_lib::moves::engine",
            recovered,
            "move recovery: rolled back interrupted moves"
        );
    }
    recovered
}

/// After `removed` is deleted, move each of its live conversations to its
/// kind's default instance (reason `instance_removed`, unattended). A
/// conversation that can't move stays readable on the tombstone and can be
/// moved later. Returns how many moved.
pub async fn rebind_removed_instance(conn: &DatabaseConnection, removed: &AgentInstanceId) -> usize {
    if removed.is_default() {
        return 0;
    }
    let runtime = match move_runtime() {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::info!(target: "codeg_lib::moves::engine",
                instance = %removed,
                %error,
                "rebind: no move runtime; conversations stay on the removed instance"
            );
            return 0;
        }
    };
    rebind_with(conn, &*runtime, removed).await
}

/// [`rebind_removed_instance`] on a given runtime.
pub(super) async fn rebind_with(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    removed: &AgentInstanceId,
) -> usize {
    let kind = removed.kind();
    let conversations = match conversation::Entity::find()
        .filter(conversation::Column::AgentType.eq(kind.as_wire().into_owned()))
        .filter(conversation::Column::AgentInstance.eq(removed.to_string()))
        .filter(conversation::Column::DeletedAt.is_null())
        .all(conn)
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(target: "codeg_lib::moves::engine",
                instance = %removed,
                %error,
                "rebind: conversations couldn't be read"
            );
            return 0;
        }
    };
    let target = AgentInstanceId::default_for(kind);
    let mut moved = 0;
    for row in conversations {
        match continue_under(conn, runtime, row.id, &target, MoveOpts::instance_removed()).await {
            Ok(_) => moved += 1,
            Err(error) => tracing::info!(target: "codeg_lib::moves::engine",
                conversation_id = row.id,
                instance = %removed,
                %error,
                "rebind: the conversation stays on the removed instance"
            ),
        }
    }
    moved
}
