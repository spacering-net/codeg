//! Executing a move (§5B steps 1–4), the send-time commit of a pending new
//! segment and startup recovery. What another agent takes beyond that is in
//! [`other_agent`].

mod other_agent;

use std::collections::HashSet;
use std::path::PathBuf;

use codeg_history::acp::types::PromptInputBlock;
use codeg_history::segments::segment_label;
use codeg_protocol::agent::{
    AgentInstanceId, DispatchOutcome, HandoffReason, Issuer, LastRoute, MoveError, MoveFacts,
    MoveMethod, MoveOutcome, MovePlan, MoveReason, RefuseReason, SwitchStart,
};
use sea_orm::DatabaseConnection;

use super::copy::{self, Copied, CopyError};
use super::eligibility::{move_eligibility, ConvState, RowFacts};
use super::handoff::{handoff, Told, FOOTER};
use super::history::{self, room_ahead_of};
use super::plan::{goes_on, plan_move, returns_to_sessions};
use super::record::{self, Commit, MoveRow, NewMove, Pick};
use super::runtime::{
    GoOnTurn, InstanceView, LiveState, MoveRuntime, NotOpened, OnModel, Released, ResumePlan,
    Resumed,
};
use super::session::{self, SessionFiles};
use super::store::{row_lock_key, NativeStore, CODEX_HOME};
use super::{conversation_lock, store_lock, MoveOpts};
use crate::acp::provider_binding::PROVIDER_ID_START;
use crate::agents::resolver::{CODEX_BUILT_IN_PROVIDER, CODEX_OPENAI_ALIAS};
use crate::db::entities::conversation::ConversationKind;
use crate::db::error::DbError;
use crate::db::service::conversation_source_service::{self, NextSource};
use crate::db::service::personal_agent_service::stored_instance;
use crate::driver::shell::NativeFileCheck;
use crate::models::agent::AgentType;
use crate::sources::route;
use crate::sources::stops::last_text;

use self::other_agent::{waiting, Arrival, Opening, Waiting};
pub use self::other_agent::{recover_agent_switches, settle_pending_handoff};

fn failed(message: impl Into<String>) -> MoveError {
    MoveError::Failed {
        message: message.into(),
    }
}

fn db_failed(error: DbError) -> MoveError {
    failed(error.to_string())
}

fn refused(reason: RefuseReason) -> MoveError {
    MoveError::Refused { reason }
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
    /// Its `selector_state`.
    selection: Option<String>,
    /// How many messages the row counts.
    messages: i32,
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
        selection: row.selector_state,
        messages: row.message_count,
        row: RowFacts {
            delegated_child: row.kind == ConversationKind::Delegate,
            pinned: row.instance_pinned,
            archived: row.deleted_at.is_some(),
        },
    })
}

/// A native session a move may go on in.
struct NativeSession {
    id: String,
    /// The source it is on, and its store.
    view: InstanceView,
    store: Option<NativeStore>,
    /// Where its last turn went.
    last_route: Option<LastRoute>,
}

/// A session a conversation left, and goes back to.
struct Earlier {
    id: String,
    /// The file it is in now, when the driver opens it by path.
    current: Option<PathBuf>,
    /// The last item the conversation had there.
    end: String,
}

/// The session of those the conversation left that it goes back to on the target:
/// the latest that goes on there ([`goes_on`]), of which is known where it is and
/// where it ended, that is as it was left ([`MoveRuntime::is_as_left`]), and that no
/// other conversation has.
async fn earlier_session(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    subject: &Subject,
    target: &InstanceView,
) -> Result<Option<Earlier>, MoveError> {
    let conversation_id = subject.conversation_id;
    let kind = target.launch.instance.kind();
    if !returns_to_sessions(kind) {
        return Ok(None);
    }
    let left = record::sessions_left(conn, conversation_id, kind)
        .await
        .map_err(db_failed)?;
    // The one it is in was looked at.
    let mut seen: HashSet<String> = subject.external_id.iter().cloned().collect();
    for row in left {
        let Some(id) = row.from_external_id.clone() else {
            continue;
        };
        // It ended where it was left last. What was refused once isn't tried again.
        let refused = record::reason_of(&row) == Some(MoveReason::HistoryRefused);
        let last_route = record::left_route(&row);
        if !seen.insert(id.clone()) || refused {
            continue;
        }
        let then = NativeStore::from_row(kind, row.from_store.as_deref());
        let on = row.from_instance.parse::<AgentInstanceId>();
        let (Some(end), Ok(on)) = (row.from_end, on) else {
            continue;
        };
        let Ok(view) = runtime.instance_view(&on).await else {
            continue;
        };
        let store = view.store().ok();
        let moved = then
            .zip(store.as_ref())
            .is_some_and(|(then, now)| then.segment != now.segment);
        if moved {
            continue;
        }
        let held = record::session_shared(conn, conversation_id, &id, kind)
            .await
            .map_err(db_failed)?;
        let session = NativeSession {
            id: id.clone(),
            view,
            store: store.clone(),
            last_route,
        };
        let target = target.clone();
        let looked = blocking(move || session.look(&target, session.files())).await?;
        let (Ok(()), Some(store)) = (goes_on(&looked.facts(held)), store) else {
            continue;
        };
        let current = looked.current;
        let left = runtime.is_as_left(kind, store.segment, id.clone(), end.clone());
        if left.await {
            return Ok(Some(Earlier { id, current, end }));
        }
    }
    Ok(None)
}

/// What [`gather`] read, beyond the facts themselves.
struct Gathered {
    facts: MoveFacts,
    live: LiveState,
    /// The file its session is in now, when the driver opens it by path.
    current: Option<PathBuf>,
    /// Both native stores, from the instances' launches; `None` when the
    /// launch can't locate one (the row then records none).
    source_store: Option<NativeStore>,
    target_store: Option<NativeStore>,
    /// The conversation has something to go on with. Without a session, or
    /// with one nothing was said in, another agent starts it.
    begun: bool,
    /// Where its session doesn't go on: the one it goes back to.
    earlier: Option<Earlier>,
}

/// Who wrote the session, seen from the target. Only Codex's holds what no other
/// account can read: Claude Code leaves foreign thinking out itself, the others
/// take a session over from anybody. Codex says who it was in the session
/// (`session`: its `model_provider`), else its source does. Reads files.
///
/// `last`: where its last turn went. The files say what the agent's own
/// settings are now, and a tool that swaps those keeps the provider's id. When
/// nobody saw to that, a session on the source it was on is its login's own.
fn issuer(
    kind: AgentType,
    session: Option<&str>,
    last: Option<&LastRoute>,
    source: &InstanceView,
    target: &InstanceView,
) -> Issuer {
    if kind != AgentType::Codex {
        return Issuer::Same;
    }
    let wrote = CodexEndpoint::of(session.or(source.provider.as_deref()), source);
    let goes_on = CodexEndpoint::of(target.provider.as_deref(), target);
    let routes = last.zip(target.route.as_ref());
    if wrote != goes_on || routes.is_some_and(|(last, now)| !route::same_address(last, now)) {
        return Issuer::Other;
    }
    let same = match wrote {
        CodexEndpoint::Provider(..) => {
            routes.is_none_or(|(last, now)| last.credential == now.credential)
        }
        CodexEndpoint::Login(_) => routes.map_or_else(
            || source.launch.instance == target.launch.instance,
            |(last, now)| route::same(last, now),
        ),
    };
    if same {
        Issuer::Same
    } else {
        Issuer::OtherLogin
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

/// What a native session says to a move that may go on in it.
#[derive(Default)]
struct Looked {
    same_group: bool,
    gone: bool,
    issuer: Issuer,
    compacted: bool,
    current: Option<PathBuf>,
    /// It is in another folder, and can be copied to the target's.
    copies: bool,
}

impl Looked {
    /// `held`: another conversation has the session.
    fn facts(&self, held: bool) -> MoveFacts {
        MoveFacts {
            same_history_group: self.same_group,
            issuer: self.issuer,
            compacted: self.compacted,
            held_on_target: held,
            session_gone: self.gone,
            nothing_saved: false,
            goes_back: false,
            can_copy: self.copies && !held,
            keeps_all: false,
            target_ready: true,
            native_file_changed: false,
        }
    }
}

impl NativeSession {
    /// Its files; `None`: they aren't there.
    fn files(&self) -> Option<SessionFiles> {
        match &self.store {
            Some(store) => session::find(self.view.launch.instance.kind(), store, &self.id),
            // Nobody can say where it is, only whether both read the same.
            None => Some(SessionFiles::default()),
        }
    }

    /// Look at it, whose `files` are these, from the target. In another folder all
    /// that matters is whether it can be copied there.
    fn look(&self, target: &InstanceView, files: Option<SessionFiles>) -> Looked {
        let kind = target.launch.instance.kind();
        let same_group = self.view.group_key() == target.group_key();
        let Some(files) = files else {
            return Looked {
                same_group,
                gone: true,
                ..Looked::default()
            };
        };
        if !same_group && !self.may_fit(target, &files) {
            return Looked::default();
        }
        let last = self.last_route.as_ref();
        let issuer = issuer(kind, files.provider.as_deref(), last, &self.view, target);
        // It only matters between two logins, and reads the whole session.
        let compacted = issuer == Issuer::OtherLogin && files.compacted();
        let goes_on = match issuer {
            Issuer::Same => true,
            Issuer::OtherLogin => !compacted,
            Issuer::Other => false,
        };
        Looked {
            same_group,
            gone: false,
            issuer,
            compacted,
            current: files.current,
            copies: !same_group && goes_on,
        }
    }

    /// Whether its files look as if they could be copied to where the target keeps
    /// its own.
    fn may_fit(&self, target: &InstanceView, files: &SessionFiles) -> bool {
        let kind = target.launch.instance.kind();
        match (&self.store, target.store()) {
            (Some(from), Ok(to)) => copy::may_fit(kind, from, &to, files),
            _ => false,
        }
    }
}

/// Whether another conversation goes on from the session `session_id`, or may go
/// back to it, in the folder of the target: whichever source it is on there.
async fn is_held_in_folder(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    subject: &Subject,
    session_id: &str,
    target: &InstanceView,
) -> Result<bool, MoveError> {
    let kind = target.launch.instance.kind();
    let others = record::others_on(conn, subject.conversation_id, session_id, kind)
        .await
        .map_err(db_failed)?;
    let Some(others) = others else {
        return Ok(true);
    };
    let mut views = Vec::with_capacity(others.len());
    for other in &others {
        match runtime.instance_view(other).await {
            Ok(view) => views.push(view),
            // Nobody can say where it is.
            Err(_) => return Ok(true),
        }
    }
    let target = target.clone();
    blocking(move || views.iter().any(|view| view.group_key() == target.group_key())).await
}

/// Reads only: both instances, the live state and the session's files; where the
/// session can't go on, what was said and the sessions the conversation left. The
/// account that is left is asked for nothing: it may be signed out, or its CLI
/// gone. `keep_all` as in [`MoveOpts::keep_all`].
async fn gather(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    subject: &Subject,
    target: &AgentInstanceId,
    keep_all: bool,
) -> Result<Gathered, MoveError> {
    let conversation_id = subject.conversation_id;
    let other_agent = subject.source.kind() != target.kind();
    let source_view = runtime.instance_view(&subject.source).await?;
    let target_view = runtime.instance_view(target).await?;
    let live = runtime.conversation_state(conversation_id).await;

    let source_store = source_view.store().ok();
    let target_store = target_view.store().ok();
    let session = subject.external_id.clone().filter(|_| !other_agent);
    let held_on_target = match &session {
        Some(id) if subject.source != *target => record::session_held_on(conn, id, target)
            .await
            .map_err(db_failed)?,
        _ => false,
    };
    let looked = match session.clone() {
        Some(id) => {
            let files = match &source_store {
                Some(store) => {
                    let files = runtime.session_files(target.kind(), store.clone(), id.clone());
                    files.await
                }
                // Nobody can say where it is, only whether both read the same.
                None => Some(SessionFiles::default()),
            };
            let session = NativeSession {
                id,
                view: source_view,
                store: source_store.clone(),
                last_route: subject.last_route.clone(),
            };
            let target = target_view.clone();
            blocking(move || session.look(&target, files)).await?
        }
        // No agent has another one's; a conversation without one has nothing to be
        // apart from.
        None => Looked {
            same_group: !other_agent,
            issuer: Issuer::Same,
            ..Looked::default()
        },
    };
    let mut facts = MoveFacts {
        target_ready: target_view.ready,
        native_file_changed: live.native_file == Some(NativeFileCheck::Changed),
        ..looked.facts(held_on_target)
    };
    let mut copied_before = false;
    if let Some(id) = session.filter(|_| facts.can_copy) {
        facts.can_copy = !is_held_in_folder(conn, runtime, subject, &id, &target_view).await?;
        let between = (&subject.source, target);
        copied_before =
            record::was_copied_between(conn, conversation_id, &id, between.0, between.1)
                .await
                .map_err(db_failed)?;
    }
    let mut begun = subject.external_id.is_some();
    let mut earlier = None;
    if begun && goes_on(&facts).is_err() {
        // It only goes along as what can be read of it.
        let nothing = runtime.nothing_to_tell(conversation_id).await;
        begun = !other_agent || !nothing || subject.messages > 0;
        facts.nothing_saved = nothing && begun;
        if !nothing {
            earlier = earlier_session(conn, runtime, subject, &target_view).await?;
            facts.goes_back = earlier.is_some();
        }
    }
    // The session it goes back to has all of it, but for the latest.
    facts.keeps_all = copied_before || (keep_all && !facts.goes_back);
    Ok(Gathered {
        facts,
        live,
        current: looked.current,
        source_store,
        target_store,
        begun,
        earlier,
    })
}

/// How a move would go on, as whoever chooses is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveOffer {
    pub plan: MovePlan,
    /// It would only take the latest along, for the target's folder is another one,
    /// and could take all of it ([`MoveOpts::keep_all`]).
    pub can_keep_all: bool,
}

/// How moving `conversation_id` to `target` would go on, eligibility aside,
/// from the facts of now (reads only, §5B): the session's files, the provider,
/// and ConnectionShell's external-writer check of the native file
/// (`LiveState::native_file`). A conversation with nothing said yet has nothing
/// to carry: `ResumeInGroup`, with another agent too. Whether its session can be
/// copied is told from where the files are and how long: the copy itself may find
/// that it can't.
pub async fn move_offer(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    target: &AgentInstanceId,
) -> Result<MoveOffer, MoveError> {
    let subject = load_subject(conn, conversation_id).await?;
    let gathered = gather(conn, runtime, &subject, target, false).await?;
    let mut plan = plan_move(&subject.source, target, &gathered.facts);
    if !gathered.begun && !matches!(plan, MovePlan::Refuse { .. }) {
        plan = MovePlan::ResumeInGroup;
    }
    let for_the_folder = MovePlan::FreshWithHandoff {
        why: HandoffReason::OtherFolder,
    };
    Ok(MoveOffer {
        can_keep_all: gathered.facts.can_copy && plan == for_the_folder,
        plan,
    })
}

/// [`move_offer`]'s plan.
pub async fn move_plan(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    target: &AgentInstanceId,
) -> Result<MovePlan, MoveError> {
    let offer = move_offer(conn, runtime, conversation_id, target).await?;
    Ok(offer.plan)
}

// ---------------------------------------------------------------------------
// One move's execution
// ---------------------------------------------------------------------------

/// A move in progress: its row and its target.
struct Run<'a> {
    conn: &'a DatabaseConnection,
    runtime: &'a dyn MoveRuntime,
    conversation_id: i32,
    /// The agent the conversation is with until the move commits.
    from: AgentType,
    target: AgentInstanceId,
    /// Of a held turn, which goes on there and stays open meanwhile.
    goes_on: bool,
    /// Something was said in the conversation.
    said: bool,
    /// The model it is opened with.
    model: OnModel,
    /// What another agent starts with ([`MoveOpts::start`]).
    start: SwitchStart,
    /// The pick for the conversation's next message, as the move leaves it.
    pick: Pick,
    /// Whose connection the new session waits on ([`MoveOpts::owner`]).
    owner: Option<String>,
    row_id: i32,
    seq: i32,
    /// The target store's lock key.
    store: String,
}

/// A new session's first message.
#[derive(Clone, Copy)]
struct First<'a> {
    /// What tells it from any other ([`first_text`]).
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

/// What tells `message` from any other in a transcript. One without text (only an
/// image) is told by the end of the handoff ahead of it.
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

/// What becomes of the prompts that were parked while a move went on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Parked {
    /// None were: nothing was let go of.
    Nothing,
    /// They go on, where the conversation is now.
    GoOn,
    /// They wait with the move, until it is known where the conversation is.
    Wait,
}

impl Parked {
    /// Of a move whose earlier step came to `before`.
    fn after(self, before: Self) -> Self {
        match self {
            Self::Nothing => before,
            now => now,
        }
    }
}

impl<'a> Run<'a> {
    /// Of a fresh session that is open and waits.
    fn of_row(
        conn: &'a DatabaseConnection,
        runtime: &'a dyn MoveRuntime,
        row: &MoveRow,
    ) -> Result<Self, MoveError> {
        let target = target_of(row)?;
        let from = row.from_instance.parse::<AgentInstanceId>();
        Ok(Self {
            conn,
            runtime,
            conversation_id: row.conversation_id,
            from: from.map_or(target.kind(), |from| from.kind()),
            target,
            goes_on: false,
            said: true,
            model: OnModel::AsItWas,
            start: SwitchStart::default(),
            pick: Pick::Found,
            owner: None,
            row_id: row.id,
            seq: row.seq,
            store: row_lock_key(&row.to_instance, row.to_store.as_deref()),
        })
    }

    /// Roll the move back. The conversation stays on A. For a move that failed,
    /// which is what its caller hears of: a row that can't be written stays
    /// pending, for the next move or startup.
    async fn abandon(&self, code: &str) {
        let lock = store_lock(&self.store);
        let _guard = lock.lock().await;
        let _ = self.mark_rolled_back(code).await;
    }

    /// Take back a move that has B open: nobody writes there any more, then the
    /// row says so. When one of the two fails the move is as it was, and what
    /// failed is the answer.
    async fn take_back(&self, code: &str) -> Result<(), MoveError> {
        self.runtime.release(self.conversation_id, self.goes_on).await?;
        let lock = store_lock(&self.store);
        let _guard = lock.lock().await;
        self.mark_rolled_back(code).await.map_err(db_failed)
    }

    /// The row of a move that is taken back, the store lock held.
    async fn mark_rolled_back(&self, code: &str) -> Result<(), DbError> {
        let marked =
            record::mark_rolled_back(self.conn, self.row_id, Some(code), &self.pick).await;
        match &marked {
            Ok(()) => tracing::info!(target: "codeg_lib::moves::engine",
                conversation_id = self.conversation_id,
                move_id = self.row_id,
                code,
                "move rolled back"
            ),
            Err(error) => tracing::warn!(target: "codeg_lib::moves::engine",
                move_id = self.row_id,
                %error,
                "move: the rolled-back row couldn't be written"
            ),
        }
        marked
    }

    /// Step 4.
    async fn commit(&self, external_id: Option<&str>, method: MoveMethod) -> Result<(), MoveError> {
        let lock = store_lock(&self.store);
        let _guard = lock.lock().await;
        let commit = Commit {
            to: &self.target,
            external_id,
            method,
            pick: &self.pick,
            arrived: true,
            active_now: true,
        };
        record::commit(self.conn, self.row_id, commit)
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

    /// What a new segment's session is told ahead of its first message: the
    /// conversation, or, of an earlier session that ended with the item `end`,
    /// what happened since. `tells` tells that message from any other
    /// ([`first_text`]), `says` is all it says.
    async fn handoff(&self, end: Option<&str>, tells: &str, says: &str) -> String {
        let mut items = self.runtime.transcript_items(self.conversation_id).await;
        // What went on in the session that waits, it knows.
        let own = format!("{}:", segment_label(Some(self.seq)));
        items.retain(|item| !item.id.as_str().starts_with(&own));
        let left = match end {
            Some(end) => self.left_at(end).await,
            None => None,
        };
        let since = end.zip(left.as_ref()).and_then(|(end, left)| {
            let last = items.iter().position(|item| item.id.as_str() == end);
            // One that only the agent's own history has: from the next segment on.
            let next = format!("{}:", segment_label(Some(left.seq)));
            let begins = || items.iter().position(|item| item.id.as_str().starts_with(&next));
            last.map(|at| at + 1).or_else(begins)
        });
        if let Some(since) = since {
            items.drain(..since);
        }
        let left = left.filter(|_| since.is_some()).map(|row| row.seq);
        let by = self.told_by(left).await;
        let looks_up = self.runtime.looks_up(&self.target).await;
        let told = Told {
            by: &by,
            since: since.is_some(),
            look_up: looks_up.then_some(self.conversation_id),
        };
        // Not the message itself, when it is one nobody answered yet.
        let items = history::carried(&items, Some(tells));
        let window = self
            .runtime
            .context_window(self.conversation_id, &self.target, &self.model)
            .await;
        handoff(&items, told, room_ahead_of(says, window))
    }

    /// The move by which the conversation left the session that ended with the
    /// item `end`.
    async fn left_at(&self, end: &str) -> Option<MoveRow> {
        record::left_at(self.conn, self.conversation_id, end)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(target: "codeg_lib::moves::engine",
                    conversation_id = self.conversation_id,
                    %error,
                    "move: when the conversation left the session couldn't be read"
                );
                None
            })
    }

    /// The other agents that had what the target is told; `since`: from the move
    /// with that `seq` on.
    async fn told_by(&self, since: Option<i32>) -> Vec<AgentType> {
        let (conn, id, kind) = (self.conn, self.conversation_id, self.target.kind());
        let had = record::other_agents(conn, id, self.from, kind, since);
        had.await.unwrap_or_else(|error| {
            tracing::warn!(target: "codeg_lib::moves::engine",
                conversation_id = id,
                %error,
                "move: the agents that had the conversation couldn't be read"
            );
            (self.from != kind).then_some(self.from).into_iter().collect()
        })
    }

    /// Send the first message of a new segment with the same agent, the
    /// conversation ahead of it (of a session that ended with the item `end`, what
    /// happened since), and commit when the agent has it. `None` when committed;
    /// otherwise the move is rolled back (B's session released) and the dispatch
    /// is returned.
    async fn send_and_commit(
        &self,
        session_id: &str,
        method: MoveMethod,
        end: Option<&str>,
        first: First<'_>,
    ) -> Result<Option<DispatchOutcome>, MoveError> {
        let handoff = self.handoff(end, first.text, first.text).await;
        let dispatch = self
            .runtime
            .send_handoff(self.conversation_id, &handoff, first.text, first.turn)
            .await;
        if !matches!(dispatch, DispatchOutcome::Accepted) {
            self.release_target().await;
            self.abandon("handoff_not_accepted").await;
            return Ok(Some(dispatch));
        }
        if let Err(error) = self.commit(Some(session_id), method).await {
            tracing::warn!(target: "codeg_lib::moves::engine",
                move_id = self.row_id,
                %error,
                "move: a session that took its first message couldn't be committed"
            );
            self.release_target().await;
            self.abandon("commit_failed").await;
            return Err(MoveError::NotTaken {
                failure: None,
                sent: true,
            });
        }
        Ok(None)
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

    /// Step 3 of a move that goes on in a session there is (`plan`): open it
    /// under B. `None`: it doesn't open after all, and a new one that is told the
    /// conversation takes its place ([`Self::open_fresh`]).
    async fn reopen(&self, plan: ResumePlan) -> Result<Option<Resumed>, MoveError> {
        let NotOpened { error, session } = match self.resume(plan).await {
            Ok(resumed) => return Ok(Some(resumed)),
            Err(not_opened) => not_opened,
        };
        if !session {
            self.abandon("resume_failed").await;
            return Err(error);
        }
        tracing::info!(target: "codeg_lib::moves::engine",
            conversation_id = self.conversation_id,
            move_id = self.row_id,
            %error,
            "move: the session didn't open; opening a new one"
        );
        Ok(None)
    }

    async fn resume(&self, plan: ResumePlan) -> Result<Resumed, NotOpened> {
        self.runtime
            .resume_under(self.conversation_id, &self.target, plan, &self.model, &self.start)
            .await
    }

    /// Step 3 for `ResumeInGroup`: the session `session_id` (`store`: its file)
    /// goes on under B, which commits. `first`, `base` as for
    /// [`Self::open_fresh`], should it come to that.
    async fn go_on_in(
        &self,
        session_id: String,
        store: Option<PathBuf>,
        first: Option<First<'_>>,
        base: MoveOutcome,
    ) -> Result<MoveOutcome, MoveError> {
        let Some(resumed) = self
            .reopen(ResumePlan::Existing { session_id, store })
            .await?
        else {
            if let Err(error) = self.can_tell().await {
                self.abandon("no_history").await;
                return Err(error);
            }
            self.note_end().await;
            return self.open_fresh(first, base).await;
        };
        if let Err(error) = self.commit(Some(&resumed.session_id), base.method).await {
            self.release_target().await;
            self.abandon("commit_failed").await;
            return Err(error);
        }
        Ok(base)
    }

    /// Step 3 for `ResumeCopied`: the session `session_id` is copied from `stores.0`
    /// to `stores.1` and goes on there under B, which commits. Where either doesn't
    /// work out, a new one is told the latest, as if nobody had asked for more.
    /// `first`, `base` as for [`Self::open_fresh`].
    async fn copy_and_go_on(
        &self,
        session_id: String,
        stores: (NativeStore, NativeStore),
        first: Option<First<'_>>,
        base: MoveOutcome,
    ) -> Result<MoveOutcome, MoveError> {
        let why = match self.copy(&session_id, stores).await {
            Ok(copied) => {
                let plan = ResumePlan::Copied {
                    session_id: session_id.clone(),
                    store: copied.current,
                    ancestors: copied.ancestors,
                    owner: self.owner.clone(),
                };
                match self.resume(plan).await {
                    Ok(resumed) if resumed.session_id == session_id => {
                        let committed = self.commit(Some(&session_id), base.method).await;
                        if let Err(error) = committed {
                            self.release_target().await;
                            self.abandon("commit_failed").await;
                            return Err(error);
                        }
                        return Ok(base);
                    }
                    Ok(resumed) => {
                        self.release_target().await;
                        format!("the agent opened {} in its place", resumed.session_id)
                    }
                    Err(NotOpened { error, session }) => {
                        if !session {
                            self.abandon("resume_failed").await;
                            return Err(error);
                        }
                        error.to_string()
                    }
                }
            }
            Err(error) => error.to_string(),
        };
        tracing::info!(target: "codeg_lib::moves::engine",
            conversation_id = self.conversation_id,
            move_id = self.row_id,
            why,
            "move: the session doesn't go on as a copy; opening a new one"
        );
        if let Err(error) = self.can_tell().await {
            self.abandon("no_history").await;
            return Err(error);
        }
        self.note_end().await;
        let not_whole = true;
        self.open_fresh(first, MoveOutcome { not_whole, ..base }).await
    }

    /// Copy the session. The target's directory is locked while things are compared
    /// and put in place, not while they are written.
    async fn copy(
        &self,
        session_id: &str,
        (from, to): (NativeStore, NativeStore),
    ) -> Result<Copied, CopyError> {
        let began = std::time::Instant::now();
        let (kind, id, move_id) = (self.target.kind(), session_id.to_owned(), self.row_id);
        let stopped = |error: tokio::task::JoinError| CopyError::Stopped(error.to_string());
        let lock = store_lock(&self.store);
        let (source, session) = (from.clone(), id.clone());
        let hold = move || copy::hold(kind, &source, &session);
        let held = tokio::task::spawn_blocking(hold).await.map_err(stopped)??;
        let mut prepared = {
            let _guard = lock.lock().await;
            let prepare = move || copy::prepare(kind, &from, &to, &id, move_id, held);
            tokio::task::spawn_blocking(prepare).await.map_err(stopped)??
        };
        let write = move || prepared.write().map(|()| prepared);
        let prepared = tokio::task::spawn_blocking(write).await.map_err(stopped)??;
        let copied = {
            let _guard = lock.lock().await;
            let publish = move || prepared.publish();
            tokio::task::spawn_blocking(publish).await.map_err(stopped)??
        };
        tracing::info!(target: "codeg_lib::moves::engine",
            conversation_id = self.conversation_id,
            move_id,
            ms = began.elapsed().as_millis() as u64,
            "move: the session was copied"
        );
        Ok(copied)
    }

    /// A new session may take the place of one that didn't open: not of one that is
    /// all there is of what was said, which would be gone without a word.
    async fn can_tell(&self) -> Result<(), MoveError> {
        if self.said && self.runtime.nothing_to_tell(self.conversation_id).await {
            return Err(refused(RefuseReason::NoHistory));
        }
        Ok(())
    }

    /// Step 3 for `ResumeWithHandoff`: the conversation goes back to a session it
    /// left. `first`, `base` as for [`Self::open_fresh`].
    async fn return_to(
        &self,
        earlier: Earlier,
        first: Option<First<'_>>,
        base: MoveOutcome,
    ) -> Result<MoveOutcome, MoveError> {
        let plan = ResumePlan::Returned {
            session_id: earlier.id,
            store: earlier.current,
            segment: segment_label(Some(self.seq)),
            owner: self.owner.clone(),
        };
        let Some(resumed) = self.reopen(plan).await? else {
            return self.open_fresh(first, base).await;
        };
        let end = Some(earlier.end.as_str());
        self.begin(&resumed.session_id, end, first, base).await
    }

    /// Step 3 of a move into a new session under B; the row says `base.method`
    /// until then.
    async fn open_fresh(
        &self,
        first: Option<First<'_>>,
        base: MoveOutcome,
    ) -> Result<MoveOutcome, MoveError> {
        let method = MoveMethod::FreshWithHandoff;
        if base.method != method {
            if let Err(error) = record::start_over(self.conn, self.row_id).await {
                self.abandon("record_failed").await;
                return Err(db_failed(error));
            }
        }
        let plan = ResumePlan::NewSession {
            segment: segment_label(Some(self.seq)),
            owner: self.owner.clone(),
        };
        let resumed = match self.resume(plan).await {
            Ok(resumed) => resumed,
            Err(NotOpened { error, .. }) => {
                self.abandon("resume_failed").await;
                return Err(error);
            }
        };
        let base = MoveOutcome { method, ..base };
        self.begin(&resumed.session_id, None, first, base).await
    }

    /// The session of a new segment is open under B. With a first message it is
    /// sent and committed now; without one the row stays `pending` until the next
    /// send ([`commit_pending_handoff_on_send`]). `end` as for
    /// [`Self::send_and_commit`].
    async fn begin(
        &self,
        session_id: &str,
        end: Option<&str>,
        first: Option<First<'_>>,
        base: MoveOutcome,
    ) -> Result<MoveOutcome, MoveError> {
        self.opened(session_id).await?;
        let pending = first.is_none();
        if let Some(first) = first {
            let sent = self
                .send_and_commit(session_id, base.method, end, first)
                .await?;
            if let Some(dispatch) = sent {
                return Err(not_taken(dispatch));
            }
        }
        Ok(MoveOutcome { pending, ..base })
    }

    /// The new segment's session is open: the row names it.
    async fn opened(&self, session_id: &str) -> Result<(), MoveError> {
        let named = record::set_to_external_id(self.conn, self.row_id, session_id).await;
        if let Err(error) = named {
            self.release_target().await;
            self.abandon("record_failed").await;
            return Err(db_failed(error));
        }
        Ok(())
    }

    /// Where the session the conversation leaves ended (step 2): what is written
    /// into it later isn't the conversation's.
    async fn note_end(&self) {
        let Some(end) = self.runtime.saved_end(self.conversation_id).await else {
            return;
        };
        if let Err(error) = record::set_from_end(self.conn, self.row_id, end.as_str()).await {
            tracing::warn!(target: "codeg_lib::moves::engine",
                move_id = self.row_id,
                %error,
                "move: where the left session ends couldn't be written down"
            );
        }
    }
}

/// The source a row takes its conversation to.
fn target_of(row: &MoveRow) -> Result<AgentInstanceId, MoveError> {
    row.to_instance
        .parse()
        .map_err(|_| failed(format!("move {} names no instance", row.id)))
}

fn outcome(
    method: MoveMethod,
    released: &Released,
    stopped_tasks: Vec<String>,
) -> MoveOutcome {
    MoveOutcome {
        method,
        pending: false,
        not_whole: false,
        withdrawn_requests: released.withdrawn_requests,
        stopped_tasks,
    }
}

/// Undo a session still waiting for its first send: it is released, then the row
/// rolled back. On an error it still waits. `goes_on`: a held turn does,
/// somewhere else.
async fn cancel_waiting(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    row: &MoveRow,
    goes_on: bool,
    pick: Pick,
) -> Result<(), MoveError> {
    let run = Run {
        goes_on,
        pick,
        ..Run::of_row(conn, runtime, row)?
    };
    run.take_back("superseded").await
}

/// What could keep the conversation of `subject` in the new session it waits
/// with, looked at before that is let go of; then the work beside its turns is
/// stopped, which whoever asked for the move agreed to. The names of all that
/// ends there, with its connection where that is `other_agent`'s.
async fn leave_waiting(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    subject: &Subject,
    opts: &MoveOpts,
    other_agent: bool,
) -> Result<Vec<String>, MoveError> {
    let id = subject.conversation_id;
    if !record::is_up_to_date(conn, id, opts).await.map_err(db_failed)? {
        return Err(MoveError::Stale);
    }
    let mut live = runtime.conversation_state(id).await;
    let mut ending = std::mem::take(&mut live.ends_with_connection);
    if !other_agent {
        ending.clear();
    }
    let works = !live.background_tasks.is_empty();
    live.background_tasks.extend(ending.iter().cloned());
    let state = ConvState {
        row: subject.row.clone(),
        live,
    };
    move_eligibility(&state, opts).map_err(|reason| MoveError::Ineligible { reason })?;
    let mut stopped = match works {
        true => runtime.stop_background(id).await,
        false => Vec::new(),
    };
    stopped.extend(ending);
    Ok(stopped)
}

/// Move `conversation_id` to `target` (§5B): under the conversation's lock,
/// re-check eligibility and the facts, then execute the plan.
///
/// - A new session still waiting for its first send (a manual move that
///   opened one) is replaced: moving to the same target again answers the same
///   pending outcome; moving anywhere else cancels it first (moving back to the
///   conversation's instance ends there, costing nothing). One that was opened
///   on what the target isn't any more ([`MoveOpts::outdated`]) is cancelled,
///   and the move starts over. Nothing of it is let go of while a turn or work
///   nobody agreed to end runs there: a slash command may have been sent.
/// - To the instance it is on, its session is opened again on what that is
///   now. One that can't go on there starts over
///   ([`MoveReason::HistoryRefused`], when the reason was only to reopen).
/// - Where its session doesn't go on, it goes back to the latest it left that
///   does, told what happened since ([`plan_move`]).
/// - A session that was to go on and doesn't open after all gives way to a new
///   one that is told the conversation. When that doesn't open either, the
///   conversation is where it was.
/// - `opts.expected_turn` no longer the latest turn, or the native file
///   written by someone else since the connection saw it: `Stale`.
/// - Without a native session yet, the instance just changes.
///
/// To another agent, only at the user's word (`Manual`, `Answered`):
///
/// - `opts.first_message` is sent as soon as the agent is open, as a turn of
///   its own: a held turn ends with the agent it was with. The move is
///   committed when the agent has it. `pending` after that: it was a command
///   and the next message brings the handoff, or the commit is made up for by
///   whatever comes next.
/// - What the agent is opened with (`opts.model`, `opts.start`) is the pick for
///   the conversation's next message until the move is settled, and on the row,
///   so whoever commits it later finds the agent's settings there. A move that
///   fails puts back what was picked before.
/// - [`MoveError::NotTaken`] with `sent`, and the move still pending: nobody
///   knows whether the agent has the message, and nothing goes on until the
///   user says ([`settle_pending_handoff`]). Every other error leaves the
///   conversation with the agent it was with, which
///   [`MoveRuntime::restore_queue`] opens again; but when the move couldn't be
///   taken back that isn't called, and the next step takes it from there.
/// - A slash command nobody knows the fate of takes the move back, and is
///   `NotTaken` with `sent` all the same: it may have run. When taking it back
///   fails, `failure` says what did.
/// - A conversation nothing was said in is only opened there with its next
///   message: `ResumeInGroup`, committed, and `opts.first_message` isn't sent.
pub async fn continue_under(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    target: &AgentInstanceId,
    opts: MoveOpts,
) -> Result<MoveOutcome, MoveError> {
    let lock = conversation_lock(conversation_id);
    let guard = lock.lock().await;
    let (result, parked) = move_locked(conn, runtime, conversation_id, target, &opts).await;
    drop(guard);
    // Parked prompts go on (to B, or back to A) once the lock is free: the
    // send path may take it.
    if parked == Parked::GoOn {
        runtime.restore_queue(conversation_id).await;
    }
    result
}

/// [`continue_under`] with the lock held; also what becomes of what was parked.
async fn move_locked(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    target: &AgentInstanceId,
    opts: &MoveOpts,
) -> (Result<MoveOutcome, MoveError>, Parked) {
    let waiting = match waiting(conn, conversation_id).await {
        Ok(waiting) => waiting,
        Err(error) => return (Err(error), Parked::Nothing),
    };
    let subject = match load_subject(conn, conversation_id).await {
        Ok(subject) => subject,
        Err(error) => return (Err(error), Parked::Nothing),
    };
    let mut before = Parked::Nothing;
    let mut stopped = Vec::new();
    match waiting {
        Waiting::Nothing => {}
        Waiting::Unsettled(_) => return (Err(refused(RefuseReason::Other)), Parked::Nothing),
        Waiting::Open(row) => {
            let other_agent = record::changes_agent(&row);
            // One that is to know only the latest is no answer to who wants it all.
            let waits_there = row.to_instance == target.to_string()
                && !opts.outdated
                && !(opts.keep_all && !other_agent)
                && (!other_agent || row.to_external_id.is_some());
            if let Some(method) = record::fresh_method_of(&row).filter(|_| waits_there) {
                let outcome = MoveOutcome {
                    method,
                    pending: true,
                    not_whole: false,
                    withdrawn_requests: 0,
                    stopped_tasks: Vec::new(),
                };
                let Some(opening) = Opening::of(opts).filter(|_| other_agent) else {
                    return (Ok(outcome), Parked::Nothing);
                };
                let run = match Run::of_row(conn, runtime, &row) {
                    Ok(run) => run,
                    Err(error) => return (Err(error), Parked::Nothing),
                };
                return run.tell(&row, &opening).await.answer(MoveOutcome {
                    pending: false,
                    ..outcome
                });
            }
            stopped = match leave_waiting(conn, runtime, &subject, opts, other_agent).await {
                Ok(stopped) => stopped,
                Err(error) => return (Err(error), Parked::Nothing),
            };
            let goes_on = opts.expected_turn.is_some() && !other_agent;
            let pick = if row.to_instance == target.to_string() {
                Pick::Found
            } else {
                Pick::Dropped
            };
            if let Err(error) = cancel_waiting(conn, runtime, &row, goes_on, pick).await {
                return (Err(error), Parked::Wait);
            }
            before = Parked::GoOn;
            if subject.source == *target && !opts.outdated {
                return (
                    Ok(MoveOutcome {
                        method: MoveMethod::ResumeInGroup,
                        pending: false,
                        not_whole: false,
                        withdrawn_requests: 0,
                        stopped_tasks: stopped,
                    }),
                    before,
                );
            }
        }
    }
    let (mut result, parked) = execute(conn, runtime, &subject, target, opts, false).await;
    if let Ok(outcome) = &mut result {
        stopped.append(&mut outcome.stopped_tasks);
        outcome.stopped_tasks = stopped;
    }
    (result, parked.after(before))
}

/// Re-check, then steps 1–4. `anew`: in a new session on the conversation's own
/// instance, whatever the plan says ([`start_over`]).
async fn execute(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    subject: &Subject,
    target: &AgentInstanceId,
    opts: &MoveOpts,
    anew: bool,
) -> (Result<MoveOutcome, MoveError>, Parked) {
    let other_agent = subject.source.kind() != target.kind();
    // No rule picks another agent.
    let asked_for = matches!(opts.reason, MoveReason::Manual | MoveReason::Answered);
    if other_agent && !asked_for {
        return (Err(refused(RefuseReason::DifferentKind)), Parked::Nothing);
    }
    let gathered = match gather(conn, runtime, subject, target, opts.keep_all).await {
        Ok(gathered) => gathered,
        Err(error) => return (Err(error), Parked::Nothing),
    };
    let mut state = ConvState {
        row: subject.row.clone(),
        live: gathered.live.clone(),
    };
    // The connection ends with the agent, and what hangs on it.
    let ending = if other_agent {
        std::mem::take(&mut state.live.ends_with_connection)
    } else {
        Vec::new()
    };
    state.live.background_tasks.extend(ending.iter().cloned());
    if let Err(reason) = move_eligibility(&state, opts) {
        return (Err(MoveError::Ineligible { reason }), Parked::Nothing);
    }
    if let Some(expected) = &opts.expected_turn {
        if gathered.live.latest_turn.as_ref() != Some(expected) {
            return (Err(MoveError::Stale), Parked::Nothing);
        }
    }
    if gathered.facts.native_file_changed {
        return (Err(MoveError::Stale), Parked::Nothing);
    }
    let method = match plan_move(&subject.source, target, &gathered.facts) {
        // It is on the source already, whatever is to be said of that.
        _ if anew => MoveMethod::FreshWithHandoff,
        MovePlan::Refuse { reason } => return (Err(refused(reason)), Parked::Nothing),
        // Nothing to carry, the next send opens a session under B.
        _ if !gathered.begun => MoveMethod::ResumeInGroup,
        MovePlan::ResumeInGroup => MoveMethod::ResumeInGroup,
        MovePlan::CopyThenResume => MoveMethod::ResumeCopied,
        MovePlan::FreshWithHandoff { .. } => MoveMethod::FreshWithHandoff,
        MovePlan::ResumeWithHandoff { .. } => MoveMethod::ResumeWithHandoff,
        _ => return (Err(refused(RefuseReason::Other)), Parked::Nothing),
    };

    // The same source, and yet it can't go on with the session it has.
    let mut opts = opts.clone();
    if opts.reason == MoveReason::Reopened && method.opens_segment() {
        opts.reason = MoveReason::HistoryRefused;
    }

    // Step 1.
    let session_id = subject.external_id.clone().filter(|_| gathered.begun);
    let opening = Opening::of(&opts).filter(|_| other_agent && gathered.begun);
    let earlier = gathered
        .earlier
        .filter(|_| method == MoveMethod::ResumeWithHandoff);
    let anchor = gathered.live.last_item.as_ref().map(|id| id.to_string());
    let with = other_agent.then(|| NextSource {
        start: opts.start.clone(),
        ..NextSource::new(target.clone(), opts.model.value().map(str::to_owned))
    });
    let (row, pick) = match record::insert_pending(
        conn,
        NewMove {
            conversation_id: subject.conversation_id,
            from: &subject.source,
            to: target,
            from_external_id: session_id.clone(),
            from_store: gathered.source_store.as_ref().map(|store| &store.segment),
            from_route: subject.last_route.as_ref(),
            to_store: gathered.target_store.as_ref().map(|store| &store.segment),
            method,
            opts: &opts,
            anchor_item: anchor,
            from_selection: subject.selection.clone(),
            to_start: earlier.as_ref().map(|earlier| earlier.end.clone()),
            first: opening.as_ref().and_then(Opening::settles),
            with: with.as_ref(),
        },
    )
    .await
    {
        Ok(Some(inserted)) => inserted,
        Ok(None) => return (Err(MoveError::Stale), Parked::Nothing),
        Err(error) => return (Err(db_failed(error)), Parked::Nothing),
    };
    let run = Run {
        conn,
        runtime,
        conversation_id: subject.conversation_id,
        from: subject.source.kind(),
        target: target.clone(),
        goes_on: opts.expected_turn.is_some() && !other_agent,
        said: subject.messages > 0,
        model: opts.model.clone(),
        start: opts.start.clone(),
        pick,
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

    // Background work: whoever asked for the move said to stop it.
    let mut stopped = if gathered.live.background_tasks.is_empty() {
        Vec::new()
    } else {
        runtime.stop_background(subject.conversation_id).await
    };
    stopped.extend(ending);

    // Step 2.
    let released = match runtime.release(subject.conversation_id, run.goes_on).await {
        Ok(released) => released,
        Err(error) => {
            run.abandon("release_failed").await;
            return (Err(error), Parked::GoOn);
        }
    };
    let base = MoveOutcome {
        // Something came in between since it was offered.
        not_whole: opts.keep_all
            && !gathered.facts.same_history_group
            && method == MoveMethod::FreshWithHandoff,
        ..outcome(method, &released, stopped)
    };
    if method.opens_segment() {
        run.note_end().await;
    }

    let Some(session_id) = session_id else {
        let result = run.commit(None, method).await.map(|()| base);
        if result.is_err() {
            run.abandon("commit_failed").await;
        }
        return (result, Parked::GoOn);
    };

    let first = First::of(&opts).filter(|_| !other_agent);
    let stores = gathered.source_store.zip(gathered.target_store);
    let result = match (method, earlier) {
        (MoveMethod::ResumeCopied, _) => match stores {
            Some(stores) => run.copy_and_go_on(session_id, stores, first, base).await,
            // It wouldn't have been planned.
            None => run.open_fresh(first, base).await,
        },
        (MoveMethod::ResumeInGroup, _) => {
            run.go_on_in(session_id, gathered.current, first, base).await
        }
        (_, Some(earlier)) => run.return_to(earlier, first, base).await,
        (_, None) => run.open_fresh(first, base).await,
    };
    match (result, opening) {
        (Ok(outcome), Some(opening)) => run.settle_opened(&opening, outcome).await,
        (result, _) => (result, Parked::GoOn),
    }
}

// ---------------------------------------------------------------------------
// The send path, starting over
// ---------------------------------------------------------------------------

/// What [`commit_pending_handoff_on_send`] did with a send.
#[derive(Debug, Clone, PartialEq)]
pub enum HandoffSend {
    /// No session is waiting: send as usual.
    NoPendingMove,
    /// The handoff and the message went, and the move committed. It may be
    /// `pending` still, though the message went: it was a command, which goes
    /// alone, or, with another agent, the commit is made up for next.
    Committed(MoveOutcome),
    /// The message wasn't taken (`dispatch`); the move is rolled back and
    /// the conversation is on A again.
    NotCommitted { dispatch: DispatchOutcome },
    /// Nobody knows whether the message was taken (`dispatch`): the move stays
    /// pending until the user says ([`settle_pending_handoff`]).
    Unsettled { dispatch: DispatchOutcome },
}

/// The send path (W1): a conversation with a new session waiting (a move by
/// hand) sends `first_message` to it through [`MoveRuntime::send_handoff`],
/// the conversation so far ahead of it, and commits once B has it. A slash
/// command goes alone, as the CLI reads one only at the start of a message, and
/// the session waits for the next. `send_handoff` must not come back here.
///
/// Nothing is sent while the message before it is unsettled. On an error the
/// message isn't there, but for [`MoveError::NotTaken`] with `sent`: then it may
/// be.
pub async fn commit_pending_handoff_on_send(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    first_message: &[PromptInputBlock],
) -> Result<HandoffSend, MoveError> {
    let lock = conversation_lock(conversation_id);
    let _guard = lock.lock().await;
    let row = match waiting(conn, conversation_id).await? {
        Waiting::Nothing => return Ok(HandoffSend::NoPendingMove),
        Waiting::Unsettled(_) => return Err(refused(RefuseReason::Other)),
        Waiting::Open(row) => row,
    };
    let Some(session_id) = row.to_external_id.clone() else {
        return Ok(HandoffSend::NoPendingMove);
    };
    let Some(method) = record::fresh_method_of(&row) else {
        return Ok(HandoffSend::NoPendingMove);
    };
    let run = Run::of_row(conn, runtime, &row)?;
    let committed = MoveOutcome {
        method,
        pending: false,
        not_whole: false,
        withdrawn_requests: 0,
        stopped_tasks: Vec::new(),
    };
    let opening = Opening::new(first_message, None);
    if record::changes_agent(&row) || opening.is_command() {
        return Ok(match run.tell(&row, &opening).await {
            Arrival::Committed => HandoffSend::Committed(committed),
            Arrival::Waiting => HandoffSend::Committed(MoveOutcome {
                pending: true,
                ..committed
            }),
            Arrival::RolledBack(dispatch) => HandoffSend::NotCommitted { dispatch },
            Arrival::Unsettled(dispatch) => HandoffSend::Unsettled { dispatch },
            Arrival::Failed(error, _) => return Err(error),
        });
    }
    let first = First {
        text: first_text(first_message),
        turn: None,
    };
    let end = row.to_start.as_deref();
    let sent = run.send_and_commit(&session_id, method, end, first).await?;
    Ok(match sent {
        None => HandoffSend::Committed(committed),
        Some(dispatch) => HandoffSend::NotCommitted { dispatch },
    })
}

/// Where the session of a new segment waits for its first send, if one does;
/// one whose message nobody knows the fate of too.
pub(crate) async fn waiting_handoff(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Option<AgentInstanceId>, MoveError> {
    let row = record::pending_for(conn, conversation_id)
        .await
        .map_err(db_failed)?;
    Ok(row.as_ref().and_then(waits_on))
}

/// [`waiting_handoff`], by the conversation's pending row.
pub(crate) fn waits_on(row: &MoveRow) -> Option<AgentInstanceId> {
    row.to_external_id.as_ref()?;
    record::fresh_method_of(row)?;
    row.to_instance.parse().ok()
}

/// Roll back the session waiting for its first send, if one does: its
/// connection is gone, and the session with it. Nothing is released: the
/// conversation may be open again on another connection. A move whose message
/// may have arrived isn't taken back: that is for the user to say.
pub(crate) async fn drop_waiting_handoff(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
) -> Result<(), MoveError> {
    let lock = conversation_lock(conversation_id);
    let _guard = lock.lock().await;
    if let Waiting::Open(row) = waiting(conn, conversation_id).await? {
        Run::of_row(conn, runtime, &row)?
            .abandon("connection_ended")
            .await;
    }
    Ok(())
}

/// A new session on the conversation's own instance, which couldn't read what the
/// one it is in holds; it is told the conversation as text. `None`: that is what
/// it is in already, and there is nothing else to try.
pub async fn start_over(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    opts: MoveOpts,
) -> Result<Option<MoveOutcome>, MoveError> {
    // The move that led here may still wait for the word on its first message.
    let lock = conversation_lock(conversation_id);
    let guard = lock.lock().await;
    let (result, parked) = async {
        let waiting = waiting(conn, conversation_id).await?;
        if matches!(waiting, Waiting::Unsettled(_)) {
            return Err(refused(RefuseReason::Other));
        }
        let subject = load_subject(conn, conversation_id).await?;
        let last = record::last_committed(conn, conversation_id)
            .await
            .map_err(db_failed)?;
        if last.and_then(|row| record::method_of(&row)) == Some(MoveMethod::FreshWithHandoff) {
            return Ok((Ok(None), Parked::Nothing));
        }
        if subject.messages > 0 && runtime.nothing_to_tell(conversation_id).await {
            return Err(refused(RefuseReason::NoHistory));
        }
        // Cancelling one releases its session, whatever becomes of this move.
        let mut before = Parked::Nothing;
        if let Waiting::Open(row) = waiting {
            let goes_on = opts.expected_turn.is_some();
            cancel_waiting(conn, runtime, &row, goes_on, Pick::Found).await?;
            before = Parked::GoOn;
        }
        let target = subject.source.clone();
        let (result, parked) = execute(conn, runtime, &subject, &target, &opts, true).await;
        Ok::<_, MoveError>((result.map(Some), parked.after(before)))
    }
    .await
    .unwrap_or_else(|error| (Err(error), Parked::Wait));
    drop(guard);
    if parked == Parked::GoOn {
        runtime.restore_queue(conversation_id).await;
    }
    result
}

// ---------------------------------------------------------------------------
// Startup recovery, instance removal
// ---------------------------------------------------------------------------

/// At startup, roll back the `pending` rows between sources of one agent (§5B
/// "Rollback"): a move that didn't commit before Codeg stopped, a fresh session
/// still waiting for its first send. The conversations stay where their rows say.
/// Returns how many rows were rolled back. Switches to another agent are
/// [`recover_agent_switches`]'s.
#[codeg_macros::boxed_async]
pub async fn recover_pending_moves(conn: &DatabaseConnection) -> usize {
    let mut recovered = 0;
    for row in interrupted(conn).await {
        if !record::changes_agent(&row) && roll_back_interrupted(conn, &row).await {
            recovered += 1;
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

/// The rows still pending as Codeg starts.
async fn interrupted(conn: &DatabaseConnection) -> Vec<MoveRow> {
    record::pending_rows(conn).await.unwrap_or_else(|error| {
        tracing::warn!(target: "codeg_lib::moves::engine",
            %error,
            "move recovery: pending moves couldn't be read"
        );
        Vec::new()
    })
}

/// Remove what the interrupted move `row` was copying.
async fn clear_copy(row: &MoveRow) {
    let Ok(target) = target_of(row) else {
        return;
    };
    let (kind, move_id) = (target.kind(), row.id);
    let Some(store) = NativeStore::from_row(kind, row.to_store.as_deref()) else {
        return;
    };
    if let Err(error) = blocking(move || copy::clear(kind, &store, move_id)).await {
        tracing::warn!(target: "codeg_lib::moves::engine",
            move_id, %error, "move recovery: a copy's temporary files weren't cleared");
    }
}

/// Whether the interrupted move `row` is rolled back now.
async fn roll_back_interrupted(conn: &DatabaseConnection, row: &MoveRow) -> bool {
    let lock = store_lock(&row_lock_key(&row.to_instance, row.to_store.as_deref()));
    let _guard = lock.lock().await;
    if record::method_of(row) == Some(MoveMethod::ResumeCopied) {
        clear_copy(row).await;
    }
    record::mark_rolled_back(conn, row.id, Some("interrupted"), &Pick::Found)
        .await
        .inspect_err(|error| {
            tracing::warn!(target: "codeg_lib::moves::engine",
                move_id = row.id,
                %error,
                "move recovery: the row couldn't be rolled back"
            );
        })
        .is_ok()
}
