//! Executing a move (§5B steps 1–5), the send-time commit of a pending fresh
//! session and startup recovery.

use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;

use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    AgentInstanceId, DestinationFile, DestinationState, DispatchOutcome, Issuer, Item, LastRoute,
    MoveError, MoveFacts, MoveMethod, MoveOutcome, MovePlan, MoveReason, RefuseReason,
    SwitchStart,
};
use sea_orm::DatabaseConnection;

use super::collect::{self, Collected};
use super::eligibility::{move_eligibility, ConvState, RowFacts};
use super::files::{self, Copied, MaterializeError, PlannedCopy, PlannedFile};
use super::handoff::{build_handoff, estimate_tokens, FOOTER};
use super::history::{self, Room};
use super::plan::{
    below, history_is_codeg_transcript, plan_move, takes_history, transplant_supported,
};
use super::record::{self, MoveRow, NewMove};
use super::remember::{Remembered, Stamp};
use super::runtime::{
    GoOnTurn, InstanceView, LiveState, MoveRuntime, OnModel, Released, ResumePlan,
};
use super::store::{row_lock_key, NativeStore, CODEX_HOME};
use super::{conversation_lock, store_lock, MoveOpts};
use crate::acp::provider_binding::PROVIDER_ID_START;
use crate::agents::resolver::{CODEX_BUILT_IN_PROVIDER, CODEX_OPENAI_ALIAS};
use crate::db::entities::conversation::ConversationKind;
use crate::db::error::DbError;
use crate::db::service::conversation_source_service;
use crate::db::service::personal_agent_service::stored_instance;
use crate::driver::shell::NativeFileCheck;
use crate::models::agent::AgentType;
use crate::sources::route;
use crate::sources::stops::last_text;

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
    /// Where its last turn went, once one was seen to.
    last_route: Option<LastRoute>,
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
    let remembered = conversation_source_service::get(conn, conversation_id)
        .await
        .map_err(db_failed)?;
    Ok(Subject {
        conversation_id,
        source,
        external_id: row.external_id.filter(|id| !id.is_empty()),
        last_route: remembered
            .as_ref()
            .and_then(conversation_source_service::last_route_of),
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
}

/// Who wrote the session, seen from the target. Codex says it in the session
/// (`session`: its `model_provider`), else its source does; a kind whose
/// history anyone can read is told by its sources alone. Reads files.
///
/// `last`: where its last turn went. The files say what the agent's own
/// settings are now, and a tool that swaps those keeps the provider's id.
fn issuer(
    kind: AgentType,
    session: Option<&str>,
    last: Option<&LastRoute>,
    source: &InstanceView,
    target: &InstanceView,
) -> Issuer {
    if kind == AgentType::Codex {
        let wrote = CodexEndpoint::of(session.or(source.provider.as_deref()), source);
        let goes_on = CodexEndpoint::of(target.provider.as_deref(), target);
        if wrote != goes_on {
            return Issuer::Other;
        }
        let another_key = match last.zip(target.route.as_ref()) {
            Some((last, now)) if !route::same_address(last, now) => return Issuer::Other,
            Some((last, now)) => last.credential != now.credential,
            None => false,
        };
        return match wrote {
            CodexEndpoint::Provider(..) if !another_key => Issuer::Same,
            _ => Issuer::OtherLogin,
        };
    }
    match (&source.provider, &target.provider) {
        (None, None) => Issuer::OtherLogin,
        (source, target) if source == target => Issuer::Same,
        _ => Issuer::Other,
    }
}

/// What a Codex provider id stands for on a source.
#[derive(Debug, PartialEq)]
enum CodexEndpoint {
    /// OpenAI, where every login is its own; or, at this address, what the
    /// agent's own settings put in its place (`openai_base_url`). Under a
    /// login it always is OpenAI's (`resolver::route_codex_launch`), so a
    /// thread of another address never goes on there.
    Login(Option<String>),
    /// A provider with one address and key for whoever uses it: one of
    /// Codeg's, whose id says the address, or one the agent's own
    /// `config.toml` defines, as it does.
    Provider(String, Option<toml::Value>),
}

impl CodexEndpoint {
    fn of(id: Option<&str>, on: &InstanceView) -> Self {
        let own = on.launch.instance.is_default();
        match id.unwrap_or(CODEX_BUILT_IN_PROVIDER) {
            CODEX_BUILT_IN_PROVIDER => Self::Login(own.then(|| openai_base_url(on)).flatten()),
            CODEX_OPENAI_ALIAS => Self::Login(None),
            id => {
                let codegs = id.starts_with(PROVIDER_ID_START);
                let defined = (own && !codegs)
                    .then(|| codex_config(on))
                    .flatten()
                    .and_then(|config| config.get("model_providers")?.get(id).cloned());
                Self::Provider(id.to_owned(), defined)
            }
        }
    }
}

/// The `config.toml` a Codex account reads.
fn codex_config(on: &InstanceView) -> Option<toml::Table> {
    let config = on.launch.home.get(CODEX_HOME)?.join("config.toml");
    std::fs::read_to_string(config).ok()?.parse().ok()
}

/// Its `openai_base_url`.
fn openai_base_url(on: &InstanceView) -> Option<String> {
    let config = codex_config(on)?;
    let url = config.get("openai_base_url")?.as_str()?.trim();
    (!url.is_empty()).then(|| url.to_owned())
}

/// Every destination a transplant would publish, and what is there now; a
/// conflict elsewhere in the target counts as a differing one.
fn destination_files(
    collected: &Collected,
    copied: &Copied,
) -> Result<Vec<DestinationFile>, MoveError> {
    let there = files::destinations(&collected.copies, copied, true)
        .map_err(|error| failed(error.message()))?;
    let mut found: Vec<DestinationFile> = collected
        .copies
        .iter()
        .zip(there)
        .filter_map(|(copy, found)| {
            Some(DestinationFile {
                path: copy.dest.clone(),
                state: found?.state,
            })
        })
        .collect();
    found.extend(collected.conflicts.iter().map(|path| DestinationFile {
        path: path.clone(),
        state: DestinationState::Different,
    }));
    Ok(found)
}

/// What the session's files say to a move.
#[derive(Default)]
struct SessionFiles {
    collected: Collected,
    destinations: Vec<DestinationFile>,
    missing: bool,
}

impl SessionFiles {
    /// Of a kind whose files a move reads; `copied` before is what the
    /// conversation's moves planned. In one group nothing is copied: the files
    /// only say what the session runs under and which one is current.
    fn read(
        kind: AgentType,
        stores: (Option<NativeStore>, Option<NativeStore>),
        session: &str,
        same_group: bool,
        copied: Vec<PlannedFile>,
    ) -> Result<Self, MoveError> {
        let collected = match stores {
            (Some(source), Some(target)) => collect::collect(kind, &source, &target, session),
            // Nobody can say where they are, only that both read the same.
            _ if same_group => return Ok(Self::default()),
            _ => Err(failed("Codeg can't tell where the connection keeps its sessions")),
        };
        let collected = match collected {
            Ok(collected) => collected,
            Err(error) => {
                tracing::info!(target: "codeg_lib::moves::engine",
                    session,
                    %error,
                    "move: the session's own files can't go along"
                );
                return Ok(Self {
                    missing: true,
                    ..Self::default()
                });
            }
        };
        let destinations = if same_group {
            Vec::new()
        } else {
            destination_files(&collected, &Copied::by(copied))?
        };
        Ok(Self {
            collected,
            destinations,
            missing: false,
        })
    }
}

/// Reads only: both instances, the live state, the session's files and what
/// is at each destination. The account that is left is asked for nothing: it
/// may be signed out, or its CLI gone.
async fn gather(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    subject: &Subject,
    target: &AgentInstanceId,
    model: &OnModel,
) -> Result<Gathered, MoveError> {
    let kind = subject.source.kind();
    let source_view = runtime.instance_view(&subject.source).await?;
    let target_view = runtime.instance_view(target).await?;
    let live = runtime.conversation_state(subject.conversation_id).await;
    let elsewhere = subject.source != *target;
    let comparable = kind == target.kind() && !history_is_codeg_transcript(kind);

    let session = subject.external_id.as_deref();
    let held_on_target = match session.filter(|_| comparable && elsewhere) {
        Some(session) => record::session_held_on(conn, session, target)
            .await
            .map_err(db_failed)?,
        None => false,
    };

    let source_store = source_view.store().ok();
    let target_store = target_view.store().ok();

    let copied = match session.filter(|_| comparable && elsewhere) {
        Some(_) => record::planned_in(conn, subject.conversation_id)
            .await
            .map_err(db_failed)?,
        None => Vec::new(),
    };

    // One history group (`agents::history_group`): the same store identity, as
    // the launches lay the stores out. A conversation with no session yet has
    // no history to be apart from.
    let (same_group, files) = blocking({
        let views = (source_view.clone(), target_view.clone());
        let stores = (source_store.clone(), target_store.clone());
        let session = subject.external_id.clone();
        move || -> Result<_, MoveError> {
            let same_group =
                comparable && (session.is_none() || views.0.group_key() == views.1.group_key());
            let files = match session.filter(|_| comparable && transplant_supported(kind)) {
                Some(session) => {
                    SessionFiles::read(kind, stores, &session, same_group, copied)?
                }
                None => SessionFiles::default(),
            };
            Ok((same_group, files))
        }
    })
    .await??;

    let target_version = target_view.cli_version.clone();
    let target_ready = target_view.ready;
    let SessionFiles {
        collected,
        destinations,
        missing,
    } = files;
    let last_route = subject.last_route.clone();
    let (collected, issuer, compacted) = blocking(move || {
        let session = collected.provider.as_deref();
        let last = last_route.as_ref();
        let issuer = issuer(kind, session, last, &source_view, &target_view);
        // It only matters between two logins, and reads the whole session.
        let compacted = issuer == Issuer::OtherLogin && collected.compacted();
        (collected, issuer, compacted)
    })
    .await?;
    let mut facts = MoveFacts {
        same_history_group: same_group,
        issuer,
        compacted,
        session_written_by: collected.written_by.clone(),
        target_version,
        destination_files: destinations,
        held_on_target,
        files_missing: missing,
        nothing_saved: false,
        too_long: false,
        target_ready,
        native_file_changed: live.native_file == Some(NativeFileCheck::Changed),
    };
    let conversation_id = subject.conversation_id;
    if facts.files_missing {
        let items = runtime.transcript_items(conversation_id).await;
        facts.nothing_saved = history::carried(&items, None).is_empty();
    }
    // Only a plan that carries the whole history has to know its length.
    let plan = plan_move(&subject.source, target, &facts);
    if matches!(plan, MovePlan::FreshWithHistory { .. }) {
        let length = history_tokens(runtime, conversation_id, collected.current.clone()).await?;
        let room = Room::under(runtime, conversation_id, target, model).await;
        facts.too_long = length > room.whole;
    }
    Ok(Gathered {
        facts,
        live,
        collected,
        source_store,
        target_store,
    })
}

/// How long the conversation is as a whole, in tokens, by its session's file.
static LENGTHS: LazyLock<Remembered<Stamp, usize>> = LazyLock::new(Remembered::default);

/// About how many tokens the whole conversation is, whose session's file is
/// `file`: read once for a menu of accounts.
async fn history_tokens(
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    file: Option<PathBuf>,
) -> Result<usize, MoveError> {
    let stamp = file.as_deref().and_then(Stamp::of);
    if let Some(known) = stamp.as_ref().and_then(|stamp| LENGTHS.get(stamp)) {
        return Ok(known);
    }
    let items = runtime.transcript_items(conversation_id).await;
    let length = blocking(move || history::tokens_of(&history::carried(&items, None))).await?;
    if let Some(stamp) = stamp {
        LENGTHS.keep(stamp, length);
    }
    Ok(length)
}

/// How moving `conversation_id` to `target` would go on, eligibility aside,
/// from the facts of now (reads only, §5B): stat, file headers, the provider,
/// the CLI versions, what is at each destination, and ConnectionShell's
/// external-writer check of the native file (`LiveState::native_file`). On
/// `model` there. A conversation with nothing said yet has nothing to carry.
pub async fn move_plan(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    target: &AgentInstanceId,
    model: &OnModel,
) -> Result<MovePlan, MoveError> {
    let subject = load_subject(conn, conversation_id).await?;
    let gathered = gather(conn, runtime, &subject, target, model).await?;
    let plan = plan_move(&subject.source, target, &gathered.facts);
    if subject.external_id.is_none() && !matches!(plan, MovePlan::Refuse { .. }) {
        return Ok(MovePlan::ResumeInGroup);
    }
    Ok(plan)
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
    /// To another source, or to what the one it is on became; not a new
    /// session on one that refused what it was given.
    moves_away: bool,
    /// Of a held turn, which goes on there and stays open meanwhile.
    goes_on: bool,
    /// The model it is opened with.
    model: OnModel,
    /// What another agent starts with ([`MoveOpts::start`]).
    start: SwitchStart,
    /// The message that tells a new session's first one from any other
    /// ([`First::text`]), when it is known as the session opens.
    said_first: Option<String>,
    /// Whose connection the new session waits on ([`MoveOpts::owner`]).
    owner: Option<String>,
    row_id: i32,
    seq: i32,
    /// The target store's lock key.
    store: String,
}

/// Whether a move from `from` to `to` for `reason` leaves what the
/// conversation ran on.
fn moves_away(from: &str, to: &str, reason: Option<MoveReason>) -> bool {
    from != to || reason == Some(MoveReason::SourceChanged)
}

/// A new session's first message.
#[derive(Clone, Copy)]
struct First<'a> {
    /// What tells it from any other in the new session's history. A message
    /// without text (only an image) is told by the end of the handoff ahead of
    /// it.
    text: &'a str,
    /// Of the held turn that goes on there; `None`: the one the send gate kept.
    turn: Option<GoOnTurn<'a>>,
}

impl<'a> First<'a> {
    /// Of the held turn `opts` go on with.
    fn of(opts: &'a MoveOpts) -> Option<Self> {
        let turn = opts.expected_turn.as_ref()?;
        let message = opts.first_message.as_deref()?;
        Some(Self {
            text: first_text(message),
            turn: Some(GoOnTurn { turn, message }),
        })
    }
}

fn first_text(message: &[PromptInputBlock]) -> &str {
    last_text(message).unwrap_or(FOOTER)
}

/// The new session's first message didn't arrive.
fn not_taken(dispatch: DispatchOutcome) -> MoveError {
    match dispatch {
        DispatchOutcome::Rejected { failure } => MoveError::NotTaken {
            failure: Some(Box::new(failure)),
            sent: false,
        },
        _ => MoveError::NotTaken {
            failure: None,
            sent: true,
        },
    }
}

/// How materializing stopped.
enum Materialize {
    /// A destination holds something else: nothing of this move is left on
    /// the disk, and the move goes on one level lower instead.
    Differs,
    /// It failed; the row is rolled back.
    Failed(MoveError),
}

impl<'a> Run<'a> {
    /// Of a fresh session that is open and waits.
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
            moves_away: moves_away(
                &row.from_instance,
                &row.to_instance,
                record::reason_of(row),
            ),
            goes_on: false,
            model: OnModel::AsItWas,
            start: SwitchStart::default(),
            said_first: None,
            owner: None,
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
        let copied = match record::planned_in(self.conn, self.conversation_id).await {
            Ok(copied) => copied,
            Err(error) => return Err(self.give_up(error.to_string()).await),
        };
        let roots = std::sync::Arc::new(roots);
        let planned = match blocking({
            let roots = roots.clone();
            move || files::plan_files(&copies, &Copied::by(copied), move_id, &roots)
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
                    "move: a destination appeared with other content; opening a new session"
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

    /// Whether a new session of `method` is given the conversation before its
    /// first message, instead of a handoff ahead of it. One that starts over
    /// on its own account with only the latest gets that as text: whatever the
    /// account refused, it was in what it was given.
    fn is_given(&self, method: MoveMethod) -> bool {
        takes_history(self.target.kind())
            && (method == MoveMethod::FreshWithHistory || self.moves_away)
    }

    /// Send a new session's first message, and commit once B has it: a
    /// session that was given the conversation when it took the message, one
    /// that gets a handoff with it when B's store holds the two. `None` when
    /// committed; otherwise the move is rolled back (B's session released) and
    /// the dispatch is returned.
    async fn send_and_commit(
        &self,
        session_id: &str,
        first: First<'_>,
        method: MoveMethod,
    ) -> Result<Option<DispatchOutcome>, MoveError> {
        let given = self.is_given(method);
        let handoff = if given {
            String::new()
        } else {
            let items = self.runtime.transcript_items(self.conversation_id).await;
            // Not the message itself, when it is one nobody answered yet.
            let items = history::carried(&items, Some(first.text));
            let room = self.room().await;
            build_handoff(&items, room.recent, estimate_tokens(first.text))
        };
        let dispatch = self
            .runtime
            .send_handoff(self.conversation_id, &handoff, first.text, first.turn)
            .await;
        let taken = match dispatch {
            DispatchOutcome::Accepted => true,
            // A command the driver answers itself: the session has the
            // conversation already.
            DispatchOutcome::Handled => given,
            _ => false,
        };
        let code = if !taken {
            Some("handoff_not_accepted")
        } else if !given && !self.confirmed(session_id, first.text).await {
            Some("handoff_unconfirmed")
        } else {
            None
        };
        if let Some(code) = code {
            self.release_target().await;
            self.abandon(&[], code).await;
            return Ok(Some(dispatch));
        }
        if let Err(error) = self.commit(Some(session_id), method).await {
            tracing::warn!(target: "codeg_lib::moves::engine",
                move_id = self.row_id,
                %error,
                "move: a new session that took its first message couldn't be committed"
            );
            self.release_target().await;
            self.abandon(&[], "commit_failed").await;
            return Err(MoveError::NotTaken {
                failure: None,
                sent: true,
            });
        }
        Ok(None)
    }

    /// What the model it goes on with has room for.
    async fn room(&self) -> Room {
        Room::under(self.runtime, self.conversation_id, &self.target, &self.model).await
    }

    /// The conversation as a new session of `method` is given it, and the
    /// method that says what of it that is: one that had to be cut to fit the
    /// model is only the latest. Without the message it is told first; nothing
    /// for a session that gets a handoff.
    async fn history(&self, method: MoveMethod) -> Result<(Vec<Item>, MoveMethod), MoveError> {
        if !self.is_given(method) {
            return Ok((Vec::new(), method));
        }
        let items = self.runtime.transcript_items(self.conversation_id).await;
        let room = self.room().await;
        let first = self.said_first.clone();
        let (items, cut) = blocking(move || {
            let first = first.as_deref();
            let whole = room.whole.saturating_sub(estimate_tokens(first.unwrap_or_default()));
            history::fitted(history::carried(&items, first), whole)
        })
        .await?;
        if !cut {
            return Ok((items, MoveMethod::FreshWithHistory));
        }
        let latest = MoveMethod::FreshWithHandoff;
        Ok((if self.is_given(latest) { items } else { Vec::new() }, latest))
    }

    /// Stop what was opened under B (the move didn't commit).
    async fn release_target(&self) {
        if let Err(error) = self.runtime.release(self.conversation_id, self.goes_on).await {
            tracing::warn!(target: "codeg_lib::moves::engine",
                conversation_id = self.conversation_id,
                %error,
                "move: the target's session couldn't be released"
            );
        }
    }

    /// Step 4 of a move into a new session under B, by `method`; the row says
    /// `recorded`. With a first message it is sent and committed now; without
    /// one the row stays `pending` until the next send
    /// ([`commit_pending_handoff_on_send`]).
    async fn open_fresh(
        &self,
        method: MoveMethod,
        recorded: MoveMethod,
        first: Option<First<'_>>,
        base: MoveOutcome,
    ) -> Result<MoveOutcome, MoveError> {
        let prepared = async {
            let (history, method) = self.history(method).await?;
            if method != recorded {
                record::set_method(self.conn, self.row_id, method)
                    .await
                    .map_err(db_failed)?;
            }
            Ok::<_, MoveError>((history, method))
        };
        let (history, method) = match prepared.await {
            Ok(prepared) => prepared,
            Err(error) => {
                self.abandon(&[], "record_failed").await;
                return Err(error);
            }
        };
        let plan = ResumePlan::NewSession {
            segment: format!("s{}", self.seq),
            history,
            owner: self.owner.clone(),
        };
        let resumed = match self
            .runtime
            .resume_under(self.conversation_id, &self.target, plan, &self.model, &self.start)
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
        let outcome = MoveOutcome { method, ..base };
        let Some(first) = first else {
            return Ok(MoveOutcome {
                pending: true,
                ..outcome
            });
        };
        let sent = self
            .send_and_commit(&resumed.session_id, first, method)
            .await?;
        match sent {
            None => Ok(MoveOutcome {
                pending: false,
                ..outcome
            }),
            Some(dispatch) => Err(not_taken(dispatch)),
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
/// released, the row rolled back; nothing was copied. `goes_on`: a held turn
/// does, somewhere else.
async fn cancel_waiting(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    row: &MoveRow,
    goes_on: bool,
) -> Result<(), MoveError> {
    let run = Run {
        goes_on,
        ..Run::of_row(conn, runtime, row)?
    };
    run.release_target().await;
    run.abandon(&record::planned_of(row), "superseded").await;
    Ok(())
}

/// Move `conversation_id` to `target` (§5B): under the conversation's lock,
/// re-check eligibility and the facts, then execute the plan.
///
/// - A new session still waiting for its first send (a manual move that
///   opened one) is replaced: moving to the same target again answers the same
///   pending outcome; moving anywhere else cancels it first (moving back to the
///   conversation's instance ends there, costing nothing). One that was opened
///   on what the target isn't any more ([`MoveOpts::outdated`]) is cancelled,
///   and the move starts over.
/// - To the instance it is on, its session is opened again on what that is
///   now. One that can't go on there starts over with less
///   ([`MoveReason::HistoryRefused`], when the reason was only to reopen).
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
            let waits_there = waiting.to_instance == target.to_string() && !opts.outdated;
            if let Some(method) = record::fresh_method_of(&waiting).filter(|_| waits_there) {
                return (
                    Ok(MoveOutcome {
                        method,
                        pending: true,
                        withdrawn_requests: 0,
                        stopped_tasks: Vec::new(),
                    }),
                    false,
                );
            }
            let goes_on = opts.expected_turn.is_some();
            if let Err(error) = cancel_waiting(conn, runtime, &waiting, goes_on).await {
                return (Err(error), false);
            }
            restore = true;
            if subject.source == *target && !opts.outdated {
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
    let (result, parked) = execute(conn, runtime, &subject, target, opts, None).await;
    (result, restore || parked)
}

/// Re-check, then steps 1–5. `level`: start a new session of that method under
/// the conversation's own instance (one level down), bypassing the plan.
async fn execute(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    subject: &Subject,
    target: &AgentInstanceId,
    opts: &MoveOpts,
    level: Option<MoveMethod>,
) -> (Result<MoveOutcome, MoveError>, bool) {
    let gathered = match gather(conn, runtime, subject, target, &opts.model).await {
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
    let refused = |reason| (Err(MoveError::Refused { reason }), false);
    let method = match level {
        Some(level) => level,
        None => match plan_move(&subject.source, target, &gathered.facts) {
            MovePlan::Refuse { reason } => return refused(reason),
            MovePlan::ResumeInGroup => MoveMethod::ResumeInGroup,
            MovePlan::Transplant => MoveMethod::Transplant,
            MovePlan::FreshWithHistory { .. } => MoveMethod::FreshWithHistory,
            MovePlan::FreshWithHandoff { .. } => MoveMethod::FreshWithHandoff,
            MovePlan::ResumeWithHandoff { .. } => MoveMethod::ResumeWithHandoff,
            _ => return refused(RefuseReason::Other),
        },
    };
    // No native session yet: nothing to carry, the next send opens one
    // under B.
    let method = if subject.external_id.is_none() {
        MoveMethod::ResumeInGroup
    } else {
        method
    };

    // Kinds whose files a move doesn't look for: whether anything can go along
    // is only known from the transcript.
    if method.is_fresh() && !transplant_supported(subject.source.kind()) {
        let items = runtime.transcript_items(subject.conversation_id).await;
        if history::carried(&items, None).is_empty() {
            return refused(RefuseReason::NoHistory);
        }
    }

    // The same source, and yet it can't go on with the session it has.
    let mut opts = opts.clone();
    if opts.reason == MoveReason::Reopened && method.is_fresh() {
        opts.reason = MoveReason::HistoryRefused;
    }

    // Background work: whoever asked for the move said to stop it.
    let stopped = if gathered.live.background_tasks.is_empty() {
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
            opts: &opts,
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
        moves_away: moves_away(
            &row.from_instance,
            &row.to_instance,
            Some(opts.reason),
        ),
        goes_on: opts.expected_turn.is_some(),
        model: opts.model.clone(),
        start: opts.start.clone(),
        said_first: opts.first_message.as_deref().map(|first| first_text(first).to_owned()),
        owner: opts.owner.clone(),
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
    let released = match runtime.release(subject.conversation_id, run.goes_on).await {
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

    let first = First::of(&opts);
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
                    let next = below(target.kind(), method).unwrap_or(MoveMethod::FreshWithHandoff);
                    run.open_fresh(next, method, first, base).await
                }
                Err(Materialize::Failed(error)) => Err(error),
            }
        }
        _ => run.open_fresh(method, method, first, base).await,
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
        .resume_under(run.conversation_id, &run.target, plan, &run.model, &run.start)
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
// The send path, one level down
// ---------------------------------------------------------------------------

/// What [`commit_pending_handoff_on_send`] did with a send.
#[derive(Debug, Clone, PartialEq)]
pub enum HandoffSend {
    /// No fresh session is waiting: send as usual.
    NoPendingMove,
    /// The handoff and the message went, and the move committed.
    Committed(MoveOutcome),
    /// The message wasn't taken (`dispatch`); the move is rolled back and
    /// the conversation is on A again.
    NotCommitted { dispatch: DispatchOutcome },
    /// Nobody knows whether the message was taken (`dispatch`): the move stays
    /// pending until the user says ([`settle_pending_handoff`]).
    Unsettled { dispatch: DispatchOutcome },
}

/// The user's word on a message nobody knows the fate of
/// ([`HandoffSend::Unsettled`]). `goes_on`: the conversation goes on where the
/// message went, and the move is committed. Else it is rolled back.
pub async fn settle_pending_handoff(
    _conn: &DatabaseConnection,
    _runtime: &dyn MoveRuntime,
    _conversation_id: i32,
    _goes_on: bool,
) -> Result<(), MoveError> {
    Err(MoveError::Refused {
        reason: RefuseReason::Other,
    })
}

/// The send path (W1): a conversation with a new session waiting (a move by
/// hand) sends `first_message` to it through [`MoveRuntime::send_handoff`],
/// with the handoff when it wasn't given the conversation, and commits once B
/// has it. `send_handoff` must not come back here.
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
    let Some(method) = record::fresh_method_of(&row) else {
        return Ok(HandoffSend::NoPendingMove);
    };
    let run = Run::of_row(conn, runtime, &row)?;
    let first = First {
        text: first_message,
        turn: None,
    };
    let sent = run.send_and_commit(&session_id, first, method).await?;
    Ok(match sent {
        None => HandoffSend::Committed(MoveOutcome {
            method,
            pending: false,
            withdrawn_requests: 0,
            stopped_tasks: Vec::new(),
        }),
        Some(dispatch) => HandoffSend::NotCommitted { dispatch },
    })
}

/// Where a fresh session of the conversation waits for its first send, if one
/// does.
pub(crate) async fn waiting_handoff(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Option<AgentInstanceId>, MoveError> {
    let row = record::pending_for(conn, conversation_id)
        .await
        .map_err(db_failed)?;
    Ok(row
        .filter(|row| row.to_external_id.is_some() && record::fresh_method_of(row).is_some())
        .and_then(|row| row.to_instance.parse().ok()))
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

/// Another session under the conversation's own instance, one level below what
/// the last move carried over, or the session itself when there was none:
/// what it goes on with couldn't be read there. `None` at the bottom: every
/// level is tried once.
pub async fn one_level_down(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    opts: MoveOpts,
) -> Result<Option<MoveOutcome>, MoveError> {
    // The move that led here may still wait for the word on its first message.
    let lock = conversation_lock(conversation_id);
    let guard = lock.lock().await;
    let (result, restore) = async {
        let subject = load_subject(conn, conversation_id).await?;
        let last = record::last_committed(conn, conversation_id)
            .await
            .map_err(db_failed)?;
        let carried = last
            .as_ref()
            .and_then(record::method_of)
            .unwrap_or(MoveMethod::ResumeInGroup);
        let Some(level) = below(subject.source.kind(), carried) else {
            return Ok((Ok(None), false));
        };
        let waiting = record::pending_for(conn, conversation_id)
            .await
            .map_err(db_failed)?;
        // Cancelling one releases its session, whatever becomes of this move.
        let released = waiting.is_some();
        if let Some(waiting) = waiting {
            cancel_waiting(conn, runtime, &waiting, opts.expected_turn.is_some()).await?;
        }
        let target = subject.source.clone();
        let (result, parked) =
            execute(conn, runtime, &subject, &target, &opts, Some(level)).await;
        Ok::<_, MoveError>((result.map(Some), released || parked))
    }
    .await
    .unwrap_or_else(|error| (Err(error), false));
    drop(guard);
    if restore {
        runtime.restore_queue(conversation_id).await;
    }
    result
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
